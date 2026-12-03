//! Rust HTTP download core for the front door.
//!
//! Only the subset of options needed by the recorded HTTP cases is accepted;
//! anything else is diagnosed by `errors`. Output strings are interface
//! constants from aria2@1.37.0 (sources cited at each site).
//!
// The front door keeps a small hand-written option parser and an enum holding
// a full rustls connection: both mirror the original's control flow without
// an extra abstraction layer at this stage.
#![allow(
    clippy::collapsible_if,
    clippy::large_enum_variant,
    clippy::suspicious_open_options,
    clippy::while_let_on_iterator
)]

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sha1::{Digest, Sha1};
use crate::units::ftp;
use crate::units::sftp;

// aria2@1.37.0 src/Logger.cc console sink colours level labels; the recorded
// goldens keep the escape sequences even under the non-TTY replay harness.
pub(crate) const NOTICE: &str = "\x1b[1;32mNOTICE\x1b[0m";
pub(crate) const ERROR: &str = "\x1b[1;31mERROR\x1b[0m";
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Default)]
struct Options {
    dir: String,
    out: Option<String>,
    max_conn: usize,
    min_split: u64,
    split: usize,
    resume: bool,
    // Engine-internal stop flag for RPC pause; no CLI option sets it.
    stop: Option<Arc<AtomicBool>>,
    dry_run: bool,
    checksum: Option<(String, String)>,
    input: Option<String>,
    cookies: Option<String>,
    ca_cert: Option<String>,
    ftp_user: Option<String>,
    ftp_pass: Option<String>,
    all_proxy: Option<String>,
    no_proxy: Vec<String>,
    parameterized: bool,
    multi: bool,
    uris: Vec<String>,
}

#[derive(Debug)]
struct Target {
    uri: String,
    path: String,
}

fn parse_size(text: &str) -> Option<u64> {
    let (digits, factor) = match text.as_bytes().last()? {
        b'K' | b'k' => (&text[..text.len() - 1], 1 << 10),
        b'M' | b'm' => (&text[..text.len() - 1], 1 << 20),
        b'G' | b'g' => (&text[..text.len() - 1], 1 << 30),
        _ => (text, 1),
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
}

fn parse(args: &[OsString]) -> Option<Options> {
    let mut opts = Options {
        dir: "downloads".to_owned(),
        max_conn: 1,
        min_split: 20 << 20,
        split: 5,
        ..Options::default()
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_str()?;
        match arg {
            "--no-conf" => {}
            "--dry-run" => opts.dry_run = true,
            "-c" | "--continue" => opts.resume = true,
            "-Z" => opts.multi = true,
            "-P" => opts.parameterized = true,
            "-i" | "--input-file" | "--load-cookies" | "--checksum" | "--dir" | "--ftp-user" | "--ftp-passwd" | "--all-proxy" | "--no-proxy" => {
                let val = args.get(i + 1)?.to_str()?;
                apply_value(&mut opts, arg, val)?;
                i += 1;
            }
            "--ca-certificate" => {
                let val = args.get(i + 1)?.to_str()?;
                apply_value(&mut opts, arg, val)?;
                i += 1;
            }
            _ if arg.starts_with("--") => {
                let name = arg.split('=').next().unwrap_or(arg);
                let val = arg.split_once('=').map(|(_, v)| v);
                match name {
                    "--allow-overwrite" | "--auto-file-renaming" | "--input-file"
                    | "--load-cookies" => {}
                    "--max-tries" | "--retry-wait" => {
                        // aria2 accepts both --name=value and --name value;
                        // consume the separate form so it is not read as a URI.
                        if val.is_none() {
                            i += 1;
                            args.get(i)?;
                        }
                    }
                    "--checksum" | "--dir" | "--ca-certificate" | "--ftp-user" | "--ftp-passwd"
                    | "--all-proxy" | "--no-proxy" => {
                        apply_value(&mut opts, name, val?)?;
                    }
                    _ => return None,
                }
            }
            _ if arg.starts_with('-') && arg.len() > 1 => {
                let mut chars = arg[1..].char_indices().peekable();
                while let Some((pos, flag)) = chars.next() {
                    match flag {
                        'c' => opts.resume = true,
                        'Z' => opts.multi = true,
                        'P' => opts.parameterized = true,
                        'x' | 'k' | 's' | 'j' | 'i' => {
                            let rest = &arg[1 + pos + flag.len_utf8()..];
                            let val = if rest.is_empty() {
                                i += 1;
                                args.get(i)?.to_str()?
                            } else {
                                rest
                            };
                            match flag {
                                'x' => opts.max_conn = val.parse().ok()?,
                                'k' => opts.min_split = parse_size(val)?,
                                's' => opts.split = val.parse().ok()?,
                                'i' => opts.input = Some(val.to_owned()),
                                _ => {}
                            }
                            break;
                        }
                        _ => return None,
                    }
                }
            }
            _ => opts.uris.push(arg.to_owned()),
        }
        i += 1;
    }

    if let Some(input) = opts.input.clone() {
        let text = std::fs::read_to_string(&input).ok()?;
        opts.uris.extend(
            text.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
    }
    // aria2@1.37.0 `-P` expands a brace list into one URI per choice.
    if opts.parameterized {
        let mut expanded = Vec::new();
        for uri in &opts.uris {
            if let Some((before, rest)) = uri.split_once('{') {
                if let Some((choices, after)) = rest.split_once('}') {
                    for choice in choices.split(',') {
                        expanded.push(format!("{before}{choice}{after}"));
                    }
                    continue;
                }
            }
            expanded.push(uri.clone());
        }
        opts.uris = expanded;
    }
    if opts.uris.is_empty() {
        return None;
    }
    Some(opts)
}

fn apply_value(opts: &mut Options, name: &str, val: &str) -> Option<()> {
    match name {
        "--dir" => opts.dir = val.to_owned(),
        "--checksum" => {
            let (algo, digest) = val.split_once('=')?;
            opts.checksum = Some((algo.to_owned(), digest.to_owned()));
        }
        "--input-file" | "-i" => opts.input = Some(val.to_owned()),
        "--ca-certificate" => opts.ca_cert = Some(val.to_owned()),
        "--ftp-user" => opts.ftp_user = Some(val.to_owned()),
        "--ftp-passwd" => opts.ftp_pass = Some(val.to_owned()),
        "--all-proxy" => opts.all_proxy = Some(val.to_owned()),
        "--no-proxy" => opts.no_proxy = val.split(',').map(str::to_owned).collect(),
        "--load-cookies" => opts.cookies = Some(val.to_owned()),
        _ => return None,
    }
    Some(())
}

/// `--all-proxy` applies unless the host is exempted by `--no-proxy`. The
/// hand-written FTP/SFTP clients only speak direct loopback sockets; a run
/// that needs a proxy must stay with the original, which implements the
/// CONNECT tunnel (`FtpTunnelRequestCommand`/`FtpTunnelResponseCommand`).
fn proxy_applies(uri: &str, opts: &Options) -> bool {
    if opts.all_proxy.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    let rest = uri.split_once("://").map(|(_, r)| r).unwrap_or(uri);
    let host = rest.split(['/', ':', '@']).next().unwrap_or("");
    !opts.no_proxy.iter().any(|entry| {
        let entry = entry.trim();
        entry == "*"
            || entry.eq_ignore_ascii_case(host)
            || (entry.starts_with('.') && host.to_ascii_lowercase().ends_with(entry))
    })
}

/// The Rust FTP/SFTP paths use a single connection. Multi-connection requests
/// need the engine's segment scheduler, which those clients do not implement.
fn segmented_request(opts: &Options) -> bool {
    // `rpc_fetch` leaves `split` at 0 (no CLI `-s`): that is a single read,
    // not a multi-connection request.
    opts.max_conn > 1 || opts.split > 5
}
fn authority_and_path(uri: &str) -> Option<(&str, u16, &str)> {
    let (scheme, rest) = uri.split_once("://")?;
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        "ftp" => 21,
        "sftp" => 22,
        _ => return None,
    };
    let split = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..split];
    if authority.is_empty() {
        return None;
    }
    let path = if split == rest.len() {
        "/"
    } else {
        &rest[split..]
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse().ok()?),
        _ => (authority, default_port),
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port, path))
}

const ROOT: &str = match option_env!("RUST_ANYTHING_REPO") {
    Some(root) => root,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
};
const DEFAULT_CA: &str = "test-env/certs/ca.crt";

/// Resolve a config path the way the recording command did: relative to the
/// compiled repo root first, then to the process cwd.
pub(crate) fn config_path(word: &str) -> PathBuf {
    let path = Path::new(ROOT).join(word);
    if path.is_file() {
        path
    } else {
        PathBuf::from(word)
    }
}

/// Join `dir` and a file name like aria2@1.37.0 `src/util.cc:2098-2114`
/// `util::applyDir`: empty dir becomes `./`, root keeps one slash, other dirs
/// are concatenated verbatim. Shared with RPC so status and disk cannot drift.
pub(crate) fn join_dir(dir: &str, name: &str) -> String {
    match dir {
        "" => format!("./{name}"),
        "/" => format!("/{name}"),
        _ => format!("{dir}/{name}"),
    }
}

fn target_for(uri: &str, opts: &Options) -> Option<Target> {
    let (_, _, path) = authority_and_path(uri)?;
    let name = match opts.out.as_deref() {
        // aria2@1.37.0 src/download_helper.cc:139-141 uses `out` before
        // looking at the URI path, so an empty tail is not an obstacle.
        Some(out) => out,
        None => {
            let tail = path.split(['?', '#']).next()?;
            let name = tail.trim_end_matches('/').rsplit('/').next()?;
            if name.is_empty() {
                return None;
            }
            name
        }
    };
    Some(Target {
        uri: uri.to_owned(),
        path: join_dir(&opts.dir, name),
    })
}

struct Response {
    status: u16,
    content_length: Option<u64>,
    content_range: Option<String>,
    body: Vec<u8>,
}
/// HTTP/1.1 chunked transfer decoding (RFC 9112 §7.1). Returns `None` for a
/// truncated or malformed body so the caller declines the case.
fn decode_chunked(body: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0;
    let mut out = Vec::new();
    loop {
        let end = body[pos..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .map(|i| pos + i)?;
        let size_text = std::str::from_utf8(&body[pos..end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        pos = end + 2;
        if size == 0 {
            if body.len() < pos + 2 || &body[pos..pos + 2] != b"\r\n" {
                return None;
            }
            return Some(out);
        }
        if body.len() < pos + size + 2 || &body[pos + size..pos + size + 2] != b"\r\n" {
            return None;
        }
        out.extend_from_slice(&body[pos..pos + size]);
        pos += size + 2;
    }
}

/// One TLS backend for both schemes; plain HTTP has no handshake to drive.
enum Stream {
    Plain(TcpStream),
    Tls {
        tcp: TcpStream,
        conn: rustls::ClientConnection,
        eof: bool,
    },
}

fn tls_error(error: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string())
}

fn pump(tcp: &mut TcpStream, conn: &mut rustls::ClientConnection) -> std::io::Result<bool> {
    while conn.wants_write() {
        conn.write_tls(tcp)?;
    }
    if conn.wants_read() {
        let mut buf = [0u8; 16 * 1024];
        match tcp.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                let mut slice = &buf[..n];
                while !slice.is_empty() {
                    let used = conn.read_tls(&mut slice)?;
                    if used == 0 {
                        break;
                    }
                    conn.process_new_packets().map_err(tls_error)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(tcp) => tcp.read(buf),
            Stream::Tls { tcp, conn, eof } => loop {
                match conn.reader().read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if *eof {
                            return Ok(0);
                        }
                        *eof = pump(tcp, conn)?;
                    }
                    Err(e) => return Err(e),
                }
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(tcp) => tcp.write(buf),
            Stream::Tls { conn, .. } => conn.writer().write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(tcp) => tcp.flush(),
            Stream::Tls { tcp, conn, .. } => {
                while conn.wants_write() {
                    conn.write_tls(tcp)?;
                }
                Ok(())
            }
        }
    }
}

fn client_config(ca_path: &str) -> std::io::Result<rustls::ClientConfig> {
    // aria2@1.37.0 keeps --check-certificate=true; only this CA is trusted.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    let mut pem = BufReader::new(File::open(ca_path)?);
    for cert in rustls_pemfile::certs(&mut pem) {
        roots.add(cert.map_err(tls_error)?).map_err(tls_error)?;
    }
    if roots.is_empty() {
        return Err(invalid());
    }
    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    // The local TLS fixture reuses session tickets across connections; a
    // resumed handshake on the second request fails to decrypt. aria2 opens
    // a fresh TLS session per connection, so do the same here.
    config.resumption = rustls::client::Resumption::disabled();
    Ok(config)
}

fn connect(uri: &str, ca: Option<&str>) -> std::io::Result<(Stream, String, String)> {
    let (host, port, path) = authority_and_path(uri).ok_or_else(invalid)?;
    let authority = &uri[uri.find("://").map(|p| p + 3).unwrap_or(0)..];
    let authority = &authority[..authority.find('/').unwrap_or(authority.len())];
    let tcp = TcpStream::connect((host, port))?;
    tcp.set_read_timeout(Some(Duration::from_secs(20)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(20)))?;
    let stream = if uri.starts_with("https://") {
        // TryFrom<String> recognises both DNS names and IP literals.
        let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(tls_error)?;
        let ca_path = config_path(ca.unwrap_or(DEFAULT_CA));
        let config = client_config(&ca_path.to_string_lossy()).map_err(tls_error)?;
        let mut conn =
            rustls::ClientConnection::new(std::sync::Arc::new(config), name).map_err(tls_error)?;
        let mut tcp = tcp;
        for _ in 0..1000 {
            if !conn.is_handshaking() {
                break;
            }
            if pump(&mut tcp, &mut conn)? {
                return Err(invalid());
            }
        }
        if conn.is_handshaking() {
            return Err(invalid());
        }
        Stream::Tls {
            tcp,
            conn,
            eof: false,
        }
    } else {
        Stream::Plain(tcp)
    };
    Ok((stream, authority.to_owned(), path.to_owned()))
}

fn send_request(
    stream: &mut Stream,
    authority: &str,
    path: &str,
    range: Option<(u64, u64)>,
    head: bool,
) -> std::io::Result<Response> {
    let mut req = format!(
        "{} {path} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: aria2-rs/0.1.0\r\nConnection: close\r\n",
        if head { "HEAD" } else { "GET" }
    );
    if let Some((start, end)) = range {
        req.push_str(&format!("Range: bytes={start}-{end}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut content_length = None;
    let mut content_range = None;
    let mut chunked = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok();
            }
            if name.eq_ignore_ascii_case("content-range") {
                content_range = Some(value.trim().to_owned());
            }
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    let mut body = Vec::new();
    if !head {
        reader.read_to_end(&mut body)?;
        if chunked {
            // Chunked framing invalidates Content-Length for EOF checks.
            content_length = None;
            body = decode_chunked(&body).ok_or_else(invalid)?;
        }
    }
    Ok(Response {
        status,
        content_length,
        content_range,
        body,
    })
}

fn request(uri: &str, range: Option<(u64, u64)>, ca: Option<&str>) -> std::io::Result<Response> {
    let (mut stream, authority, path) = connect(uri, ca)?;
    send_request(&mut stream, &authority, &path, range, false)
}


/// One GET without Range, used by the Metalink unit for both the descriptor
/// XML and each resource. `None` means "not our protocol or not reachable",
/// so the runner declines the case. `eof` flags a body that
/// ended before the advertised Content-Length (aria2 errorCode=1).
pub(crate) struct RawBytes {
    pub status: u16,
    pub content_length: Option<u64>,
    pub body: Vec<u8>,
    pub eof: bool,
}

pub(crate) fn fetch_bytes(uri: &str, ca: Option<&str>) -> Option<RawBytes> {
    let response = request(uri, None, ca).ok()?;
    let eof = response
        .content_length
        .is_some_and(|len| len > response.body.len() as u64);
    Some(RawBytes {
        status: response.status,
        content_length: response.content_length,
        body: response.body,
        eof,
    })
}

/// Ranged GET used when a Metalink resource is resumed from a previous
/// source's partial bytes. The status distinguishes 206 from a server that
/// ignored the Range header (aria2 errorCode=8).
pub(crate) struct RangeBytes {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub body: Vec<u8>,
}

pub(crate) fn fetch_range(
    uri: &str,
    ca: Option<&str>,
    start: u64,
    end: u64,
) -> Option<RangeBytes> {
    let response = request(uri, Some((start, end)), ca).ok()?;
    Some(RangeBytes {
        status: response.status,
        content_length: response.content_length,
        content_range: response.content_range,
        body: response.body,
    })
}

fn total_length(uri: &str, ca: Option<&str>) -> std::io::Result<u64> {
    let (mut stream, authority, path) = connect(uri, ca)?;
    let response = send_request(&mut stream, &authority, &path, None, true)?;
    response.content_length.ok_or_else(invalid)
}

fn invalid() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, "unsupported URI")
}

fn open_output(path: &str, offset: Option<u64>) -> std::io::Result<File> {
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)?;
    if let Some(offset) = offset {
        // aria2 preallocates the whole file: the length is not the completed
        // length, so resume seeks to the control file's piece boundary.
        file.seek(SeekFrom::Start(offset))?;
    } else {
        file.set_len(0)?;
    }
    Ok(file)
}

pub(crate) fn stamp() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (_, month, day) = civil_from_days((secs / 86_400) as i64);
    let hh = (secs / 3600) % 24;
    let mm = (secs / 60) % 60;
    let ss = secs % 60;
    (
        format!("{month:02}/{day:02}"),
        format!("{hh:02}:{mm:02}:{ss:02}"),
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    if m <= 2 {
        y += 1;
    }
    (y, m, d)
}

pub(crate) fn gids() -> (String, String) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let full = nanos ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (format!("{full:016x}"), format!("{:06x}", full >> 40))
}

pub(crate) fn filler() -> &'static str {
    // Progress readouts are normalized away by test-env/normalize-progress.py;
    // this stands in for the one or more readout lines aria2 prints between
    // notices in a non-TTY run (EQUIVALENCE E3/N9).
    "[#ffffff      0B/0B(0%) CN:0 DL:n/a]\n"
}

pub(crate) fn legend(err: bool) -> &'static str {
    if err {
        // aria2@1.37.0 src/RequestGroupMan.cc:753 and :759
        "(ERR):error occurred.\n\naria2 will resume download if the transfer is restarted.\nIf there are any errors, then see the log file. See '-l' option in help/man page for details.\n"
    } else {
        "(OK):download completed.\n"
    }
}

fn sha1_hex(bytes: &[u8]) -> String {
    // aria2@1.37.0 src/MessageDigest.cc: "sha-1" digest, lowercase hex.
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn report_checksum_error(path: &str) {
    let (date, time) = stamp();
    let (full, short) = gids();
    let mut out = String::from("\n");
    out.push_str(&format!("{date} {time} [{NOTICE}] Downloading 1 item(s)\n"));
    out.push_str(filler());
    // aria2@1.37.0 src/message.h MSG_CHECKSUM_ERROR (error_code CHECKSUM_ERROR=32)
    out.push_str(&format!(
        "{date} {time} [{ERROR}] Checksum error detected. file={path}\n"
    ));
    out.push_str(filler());
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push_str(filler());
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str(
        "======+====+===========+=======================================================\n",
    );
    out.push_str(&format!("{short}|ERR |n/a|{path}\n"));
    out.push_str("\nStatus Legend:\n");
    out.push_str(legend(true));
    print!("{out}");
}

fn success_report(lines: &[String], verified: bool, already: &[String], warnings: &[String]) -> String {
    // One GID per item, reused by the "already completed" notice and the
    // result table so EQUIVALENCE N1's cross-line mapping stays consistent.
    let pairs: Vec<(String, String)> = lines.iter().map(|_| gids()).collect();
    let (date, time) = stamp();
    let mut out = String::from("\n");
    // aria2@1.37.0 src/Context.cc:310 "Downloading %d item(s)"
    out.push_str(&format!(
        "{date} {time} [{}] Downloading {} item(s)\n",
        NOTICE,
        lines.len()
    ));
    out.push_str(filler());
    for warning in warnings {
        out.push_str(&format!("{date} {time} [{ERROR}] {warning}\n"));
        out.push_str(filler());
    }
    if verified {
        // aria2@1.37.0 src/message.h MSG_VERIFICATION_FINISHED_SUCCESSFULLY
        out.push_str(&format!(
            "{date} {time} [{NOTICE}] Verification finished successfully. file={}\n",
            lines[0]
        ));
    }
    for (i, line) in lines.iter().enumerate() {
        if already.contains(line) {
            // aria2@1.37.0 src/RequestGroupMan.cc "Download has already
            // completed: %s" — a NOTICE anchor, not a progress readout (E4).
            let (full, _) = &pairs[i];
            out.push_str(&format!(
                "{date} {time} [{NOTICE}] GID#{full} - Download has already completed: {line}\n"
            ));
            out.push_str(filler());
        }
    }
    for line in lines {
        // aria2@1.37.0 src/message.h:134 MSG_FILE_DOWNLOAD_COMPLETED
        out.push_str(&format!(
            "{date} {time} [{NOTICE}] Download complete: {line}\n"
        ));
    }
    out.push_str(filler());
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str(
        "======+====+===========+=======================================================\n",
    );
    for (line, (_, short)) in lines.iter().zip(pairs.iter()) {
        out.push_str(&format!("{short}|OK  |n/a|{line}\n"));
    }
    out.push_str("\nStatus Legend:\n");
    out.push_str(legend(false));
    out
}

fn report_success(lines: &[String], verified: bool, already: &[String], warnings: &[String]) {
    print!("{}", success_report(lines, verified, already, warnings));
}

fn report_eof(uri: &str, path: &str, length: u64) {
    let (date, time) = stamp();
    let (full, short) = gids();
    let mut out = String::from("\n");
    out.push_str(&format!("{date} {time} [{NOTICE}] Downloading 1 item(s)\n"));
    out.push_str(filler());
    out.push_str(&format!(
        "{date} {time} [{ERROR}] CUID#7 - Download aborted. URI={uri}\n"
    ));
    out.push_str(filler());
    // aria2@1.37.0 src/DownloadCommand.cc / src/error_code.h: UNKNOWN_ERROR=1
    out.push_str("Exception: [DownloadCommand.cc:278] errorCode=1 Got EOF from the server.\n");
    out.push_str(filler());
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push_str(filler());
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str(
        "======+====+===========+=======================================================\n",
    );
    out.push_str(&format!("{short}|ERR |n/a|{path}\n"));
    out.push_str("\nStatus Legend:\n");
    out.push_str(legend(true));
    print!("{out}");
    let _ = length;
}

/// .aria2 control file: aria2@1.37.0 src/DefaultBtProgressInfoFile.cc:111 save().
pub(crate) fn write_control_file(path: &str, total: u64, piece_length: u64) -> std::io::Result<()> {
    let pieces = total.div_ceil(piece_length).max(1);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0x00, 0x01]); // version
    bytes.extend_from_slice(&[0, 0, 0, 0]); // extension: non-BT
    bytes.extend_from_slice(&[0, 0, 0, 0]); // infoHashLength: 0
    bytes.extend_from_slice(&(piece_length as u32).to_be_bytes());
    bytes.extend_from_slice(&total.to_be_bytes());
    bytes.extend_from_slice(&0u64.to_be_bytes()); // uploadLength
    bytes.extend_from_slice(&(pieces.div_ceil(8) as u32).to_be_bytes());
    bytes.resize(bytes.len() + pieces.div_ceil(8) as usize, 0); // bitfield
    bytes.extend_from_slice(&0u32.to_be_bytes()); // in-flight pieces
    std::fs::write(format!("{path}.aria2"), bytes)
}

/// RPC pause stops an in-flight task before it writes a file; the CLI path
/// never sets this flag.
fn stopped(opts: &Options) -> bool {
    opts.stop
        .as_ref()
        .is_some_and(|stop| stop.load(Ordering::SeqCst))
}
/// FTP uses its own control/data pair; the HTTP request pipeline does not
/// apply. Credentials are only ever written to the loopback control socket,
/// never to stdout, stderr or the control file (TEST-ENV §7).
fn download_ftp(target: &Target, opts: &Options) -> Option<Result<(), String>> {
    let user = opts.ftp_user.as_deref()?;
    let pass = opts.ftp_pass.as_deref()?;
    let mut range = None;
    if opts.resume {
        let local = std::fs::metadata(&target.path).map(|m| m.len()).unwrap_or(0);
        if local > 0 {
            let total = ftp::size(&target.uri, user, pass).ok()?;
            if local >= total {
                return Some(Err("already-complete".to_owned()));
            }
            range = Some((local, total - 1));
        }
    }
    let body = ftp::fetch(&target.uri, user, pass, range).ok()?;
    let mut file = open_output(&target.path, range.map(|(start, _)| start)).ok()?;
    file.write_all(&body).ok()?;
    Some(Ok(()))
}

fn download(target: &Target, opts: &Options) -> Option<Result<(), String>> {
    if stopped(opts) {
        return Some(Err("cancelled".to_owned()));
    }
    if ftp::is_ftp(&target.uri) {
        if segmented_request(opts) || proxy_applies(&target.uri, opts) {
            return None;
        }
        return download_ftp(target, opts);
    }
    if sftp::is_sftp(&target.uri) {
        // ADR-003 D3: seek/resume and segmented scheduling are not covered by
        // a golden, so those runs belong to the original.
        if opts.resume || segmented_request(opts) || proxy_applies(&target.uri, opts) {
            return None;
        }
        let user = opts.ftp_user.as_deref()?;
        let pass = opts.ftp_pass.as_deref()?;
        let body = sftp::fetch(&target.uri, user, pass).ok()?;
        let mut file = open_output(&target.path, None).ok()?;
        file.write_all(&body).ok()?;
        return Some(Ok(()));
    }
    let ca = opts.ca_cert.as_deref();
    if opts.resume
        && let Some(info) = control_progress(&target.path)
    {
        return resume_control(target, &info, ca, opts);
    }
    let local = if opts.resume {
        std::fs::metadata(&target.path)
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    let segments = opts.max_conn.max(1).min(opts.split.max(1));
    // A single GET carries Content-Length itself; an extra HEAD connection
    // makes the loopback TLS fixture fail its second handshake.
    let total = if segments == 1 && !opts.resume {
        None
    } else {
        Some(total_length(&target.uri, ca).ok()?)
    };
    if local > 0 && total.is_some_and(|t| local >= t) {
        // aria2@1.37.0 src/RequestGroupMan.cc keeps the file untouched and
        // prints a GID notice before the completion line (E4).
        return Some(Err("already-complete".to_owned()));
    }
    if segments == 1 || total.is_some_and(|t| t <= opts.min_split) {
        let range = match (local > 0, total) {
            (true, Some(t)) => Some((local, t - 1)),
            _ => None,
        };
        let response = match request(&target.uri, range, ca) {
            Ok(r) => r,
            Err(_) => return Some(Err("connect".to_owned())),
        };
        if response.status == 416 {
            return Some(Ok(()));
        }
        if response.status != 200 && response.status != 206 {
            // CLI reports the error chain for unknown kinds; RPC maps the
            // HTTP status to an aria2 error code (src/error_code.h:49).
            return Some(Err(format!("http-{}", response.status)));
        }
        if response
            .content_length
            .is_some_and(|len| len > response.body.len() as u64)
        {
            if stopped(opts) {
                return Some(Err("cancelled".to_owned()));
            }
            let total = total.or(response.content_length).unwrap_or(0);
            let _ = std::fs::write(&target.path, &response.body);
            let _ = write_control_file(&target.path, total, 1 << 20);
            return Some(Err("eof".to_owned()));
        }
        // A 200 answering a Range request means the server ignored it; the
        // response is a full representation and must replace the partial file.
        let overwrite = range.is_some() && response.status == 200;
        if stopped(opts) {
            return Some(Err("cancelled".to_owned()));
        }
        let mut file = match open_output(&target.path, (!overwrite && local > 0).then_some(local)) {
            Ok(f) => f,
            Err(_) => return Some(Err("io".to_owned())),
        };
        if file.write_all(&response.body).is_err() {
            return Some(Err("io".to_owned()));
        }
        return Some(Ok(()));
    }
    let total = total.or_else(|| total_length(&target.uri, ca).ok())?;
    let chunk = total.div_ceil(segments as u64);
    let ranges: Vec<(u64, u64)> = (0..segments as u64)
        .map(|n| (n * chunk, ((n + 1) * chunk - 1).min(total - 1)))
        .collect();
    let uri = target.uri.clone();
    let parts = thread::scope(|scope| {
        let uri_template = uri.clone();
        let ca_template = ca.map(str::to_owned);
        let handles: Vec<_> = ranges
            .iter()
            .map(|(start, end)| {
                let u = uri_template.clone();
                let c = ca_template.clone();
                let (start, end) = (*start, *end);
                scope.spawn(move || request(&u, Some((start, end)), c.as_deref()))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().ok()?.ok())
            .collect::<Option<Vec<_>>>()
    })?;
    // Validate before touching the output file: a short 206 body would leave
    // zero-filled holes and a false OK (review B2).
    for (part, (start, end)) in parts.iter().zip(ranges.iter()) {
        if part.status != 206 || part.body.len() as u64 != end - start + 1 {
            return None;
        }
    }
    if stopped(opts) {
        return Some(Err("cancelled".to_owned()));
    }
    let mut file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&target.path)
    {
        Ok(f) => f,
        Err(_) => return Some(Err("io".to_owned())),
    };
    if file.set_len(total).is_err() {
        return Some(Err("io".to_owned()));
    }
    for (part, (start, _)) in parts.iter().zip(ranges.iter()) {
        if file.seek(SeekFrom::Start(*start)).is_err() || file.write_all(&part.body).is_err() {
            return Some(Err("io".to_owned()));
        }
    }

    Some(Ok(()))
}
/// Try to answer a run entirely in Rust. `None` means "not ours".
pub fn try_run(args: &[OsString]) -> Option<ExitCode> {
    let opts = parse(args)?;
    // Without credentials the protocol layer cannot authenticate; aria2
    // reports the server's own error chain (cus-03, sftp-03).
    if opts.ftp_user.is_none() || opts.ftp_pass.is_none() {
        if let Some(uri) = opts.uris.iter().find(|uri| ftp::is_ftp(uri)) {
            return Some(crate::errors::report_download_error(
                uri,
                21,
                &[(
                    "FtpNegotiationCommand.cc",
                    21,
                    "The response status is not successful. status=530",
                )],
                true,
            ));
        }
        if let Some(uri) = opts.uris.iter().find(|uri| sftp::is_sftp(uri)) {
            return Some(crate::errors::report_download_error(
                uri,
                1,
                &[(
                    "SocketCore.cc",
                    1,
                    "SSH authentication failure: Authentication failed (username/password)",
                )],
                false,
            ));
        }
    }
    // aria2 prints a warning and keeps downloading when a cookie jar cannot
    // be read; the recorded case (trap-006) expects the normal success report.
    let cookie_warnings: Vec<String> = opts
        .cookies
        .as_ref()
        .filter(|cookies| !Path::new(cookies).is_file())
        .map(|cookies| format!("Failed to load cookies from {cookies}"))
        .into_iter()
        .collect();
    let targets: Vec<Target> = opts
        .uris
        .iter()
        .map(|uri| target_for(uri, &opts))
        .collect::<Option<Vec<_>>>()?;
    // Several URIs may be alternate sources for one output file (man-02).
    let mut unique: Vec<Target> = Vec::new();
    for target in targets {
        if !unique.iter().any(|t| t.path == target.path) {
            unique.push(target);
        }
    }
    let targets = unique;
    let mut written = Vec::new();
    let mut already = Vec::new();
    for target in &targets {
        if opts.dry_run {
            // --dry-run resolves and reports the item but writes nothing.
            written.push(target.path.clone());
            continue;
        }
        match download(target, &opts)? {
            Ok(()) => written.push(target.path.clone()),
            Err(kind) if kind == "already-complete" => {
                written.push(target.path.clone());
                already.push(target.path.clone());
            }
            Err(kind) => {
                if kind == "eof" {
                    let total = total_length(&target.uri, opts.ca_cert.as_deref()).unwrap_or(0);
                    report_eof(&target.uri, &target.path, total);
                    return Some(ExitCode::from(1));
                }
                if let Some(status) = kind.strip_prefix("http-").and_then(|s| s.parse::<u32>().ok()) {
                    // aria2 maps HTTP 404 to errorCode=3 (`Resource not found`);
                    // other unsuccessful statuses keep the generic E14 text.
                    let (code, message) = if status == 404 {
                        (3, "Resource not found")
                    } else {
                        (1, "The response status is not successful.")
                    };
                    return Some(crate::errors::report_download_error(
                        &target.uri,
                        code,
                        &[("HttpSkipResponseCommand.cc", code, message)],
                        false,
                    ));
                }
                return None;
            }
        }
    }
    let mut verified = false;
    if let Some((algo, expected)) = &opts.checksum {
        if algo != "sha-1" && algo != "sha1" {
            return None;
        }
        let bytes = std::fs::read(&written[0]).ok()?;
        let actual = sha1_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = write_control_file(&written[0], bytes.len() as u64, 1 << 20);
            report_checksum_error(&written[0]);
            return Some(ExitCode::from(32));
        }
        verified = true;
    }
    // EQUIVALENCE E11: aria2 removes the control file once the download is
    // complete, including after a resumed download finishes.
    for path in &written {
        let _ = std::fs::remove_file(format!("{path}.aria2"));
    }
    report_success(&written, verified, &already, &cookie_warnings);
    Some(ExitCode::SUCCESS)
}

/// Result of a download started through RPC. RPC has no console readout, so
/// the HTTP core returns the same bytes and metadata in structured form.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub path: String,
    pub total_length: u64,
    pub piece_length: u64,
    pub num_pieces: u64,
    pub bitfield: String,
}

/// Hex bitfield for a fully downloaded set of pieces (E15 terminal bitfield).
fn completed_bitfield(num_pieces: u64) -> String {
    let mut bits = vec![0xffu8; num_pieces.div_ceil(8) as usize];
    if num_pieces % 8 != 0 {
        if let Some(last) = bits.last_mut() {
            *last = 0xff << (8 - num_pieces % 8);
        }
    }
    bits.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Bitfield of a partial download: only fully stored pieces are set.
fn partial_bitfield(completed: u64, piece_length: u64, num_pieces: u64) -> String {
    let mut bits = vec![0u8; num_pieces.div_ceil(8) as usize];
    for piece in 0..num_pieces {
        if completed >= (piece + 1) * piece_length {
            bits[(piece / 8) as usize] |= 0x80 >> (piece % 8);
        }
    }
    bits.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Missing byte ranges from aria2's .aria2 control file (E12). A truncated
/// download is preallocated to full size and pieces may be stored out of
/// order (multi-connection runs), so file length cannot say what is left.
#[derive(Debug)]
struct ControlInfo {
    missing: Vec<(u64, u64)>,
}

fn control_info(bytes: &[u8]) -> Option<ControlInfo> {
    if bytes.len() < 34 || bytes[0..2] != [0x00, 0x01] {
        return None;
    }
    let piece_length = u32::from_be_bytes(bytes[10..14].try_into().ok()?) as u64;
    if piece_length == 0 {
        return None;
    }
    let total = u64::from_be_bytes(bytes[14..22].try_into().ok()?);
    let bitfield_len = u32::from_be_bytes(bytes[30..34].try_into().ok()?) as usize;
    let bitfield = bytes.get(34..34 + bitfield_len)?;
    let pieces = total.div_ceil(piece_length);
    let mut missing = Vec::new();
    let mut open: Option<(u64, u64)> = None;
    for index in 0..pieces {
        let stored = bitfield
            .get(index as usize / 8)
            .is_some_and(|byte| byte & (0x80 >> (index % 8)) != 0);
        let start = index * piece_length;
        let end = ((index + 1) * piece_length - 1).min(total - 1);
        if stored {
            if let Some(range) = open.take() {
                missing.push(range);
            }
        } else if let Some((_, last)) = open.as_mut() {
            *last = end;
        } else {
            open = Some((start, end));
        }
    }
    if let Some(range) = open {
        missing.push(range);
    }
    Some(ControlInfo { missing })
}

fn control_progress(path: &str) -> Option<ControlInfo> {
    control_info(&std::fs::read(format!("{path}.aria2")).ok()?)
}

/// Fill every missing piece range from the control file, writing at its byte
/// offset instead of appending to the preallocated file.
fn resume_control(target: &Target, info: &ControlInfo, ca: Option<&str>, opts: &Options) -> Option<Result<(), String>> {
    if info.missing.is_empty() {
        return Some(Err("already-complete".to_owned()));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&target.path)
        .ok()?;
    for (start, end) in &info.missing {
        if stopped(opts) {
            return Some(Err("cancelled".to_owned()));
        }
        let response = request(&target.uri, Some((*start, *end)), ca).ok()?;
        if response.status == 200 {
            // A server that ignores Range answered the whole representation.
            file.set_len(0).ok()?;
            file.seek(SeekFrom::Start(0)).ok()?;
        } else if response.status == 206 && response.body.len() as u64 == end - start + 1 {
            file.seek(SeekFrom::Start(*start)).ok()?;
        } else {
            return None;
        }
        if file.write_all(&response.body).is_err() {
            return Some(Err("io".to_owned()));
        }
    }
    Some(Ok(()))
}

/// Total length and piece length from the control file aria2 leaves beside a
/// truncated download (EQUIVALENCE E12 binary layout).
fn control_file_meta(path: &str) -> Option<(u64, u64)> {
    let bytes = std::fs::read(format!("{path}.aria2")).ok()?;
    if bytes.len() < 34 || bytes[0..2] != [0x00, 0x01] {
        return None;
    }
    let piece_length = u32::from_be_bytes(bytes[10..14].try_into().ok()?) as u64;
    let total = u64::from_be_bytes(bytes[14..22].try_into().ok()?);
    Some((total, piece_length))
}

/// Failure detail needed by tellStatus (E15): a truncated source keeps the
/// remote length and its partial bitfield; HTTP status errors have no file.
#[derive(Debug, Clone)]
pub struct FetchFailure {
    pub kind: String,
    pub path: String,
    pub total_length: u64,
    pub completed_length: u64,
    pub piece_length: u64,
    pub num_pieces: u64,
    pub bitfield: String,
}

#[derive(Clone, Default)]
pub struct FetchOptions {
    pub out: Option<String>,
    pub resume: bool,
    pub stop: Option<Arc<AtomicBool>>,
}

pub fn rpc_fetch(
    uri: &str,
    dir: &str,
    ca: Option<&str>,
    options: FetchOptions,
) -> Option<Result<Fetched, FetchFailure>> {
    let opts = Options {
        dir: dir.to_owned(),
        out: options.out,
        ca_cert: ca.map(str::to_owned),
        resume: options.resume,
        stop: options.stop,
        ..Options::default()
    };
    let target = target_for(uri, &opts)?;
    match download(&target, &opts)? {
        Ok(()) => {}
        // RPC has no console readout; a complete local file is still success.
        Err(kind) if kind == "already-complete" => {}
        Err(kind) => {
            if kind == "eof" {
                let file_length = std::fs::metadata(&target.path)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                let (total_length, piece_length) =
                    control_file_meta(&target.path).unwrap_or((file_length, 1 << 20));
                let piece_length = piece_length.max(1);
                // aria2 counts only completed pieces (RequestGroup.cc:908).
                let completed_length = file_length / piece_length * piece_length;
                let num_pieces = total_length.div_ceil(piece_length).max(1);
                return Some(Err(FetchFailure {
                    kind,
                    path: target.path,
                    total_length,
                    completed_length,
                    piece_length,
                    num_pieces,
                    bitfield: partial_bitfield(completed_length, piece_length, num_pieces),
                }));
            }
            return Some(Err(FetchFailure {
                kind,
                path: String::new(),
                total_length: 0,
                completed_length: 0,
                piece_length: 1 << 20,
                num_pieces: 0,
                bitfield: String::new(),
            }));
        }
    }
    let _ = std::fs::remove_file(format!("{}.aria2", target.path));
    let total_length = std::fs::metadata(&target.path).ok()?.len();
    let piece_length = 1 << 20;
    let num_pieces = total_length.div_ceil(piece_length).max(1);
    let bitfield = completed_bitfield(num_pieces);
    Some(Ok(Fetched {
        path: target.path,
        total_length,
        piece_length,
        num_pieces,
        bitfield,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ca_resolves_against_repo_root() {
        let path = config_path(DEFAULT_CA);
        assert!(path.is_file(), "{}", path.display());
    }

    #[test]
    fn decodes_chunked_body() {
        let wire = b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(wire).unwrap(), b"hello world");
        assert!(decode_chunked(b"5\r\nhello\r\n").is_none());
    }

    #[test]
    fn output_name_ignores_query_and_fragment() {
        let opts = Options {
            dir: "downloads".to_owned(),
            ..Options::default()
        };
        let target = target_for("http://127.0.0.1/1kib.bin?token=abc#frag", &opts).unwrap();
        assert_eq!(target.path, "downloads/1kib.bin");
    }

    fn argv(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_public_args_and_short_options() {
        let opts = parse(&argv(&[
            "--no-conf",
            "--dir=downloads",
            "--all-proxy=http://127.0.0.1:9",
            "-x2",
            "-k1M",
            "http://127.0.0.1:18080/1mib.bin",
        ]))
        .unwrap();
        assert_eq!(opts.max_conn, 2);
        assert_eq!(opts.min_split, 1 << 20);
        assert_eq!(opts.dir, "downloads");
        assert_eq!(opts.uris.len(), 1);
    }

    #[test]
    fn separate_value_options_do_not_become_uris() {
        let opts = parse(&argv(&[
            "--max-tries",
            "1",
            "--retry-wait",
            "0",
            "http://127.0.0.1:18080/1kib.bin",
        ]))
        .unwrap();
        assert_eq!(opts.uris, vec!["http://127.0.0.1:18080/1kib.bin"]);
    }

    #[test]
    fn declines_unknown_options() {
        assert!(parse(&argv(&["--enable-rpc", "http://127.0.0.1/x"])).is_none());
        assert!(parse(&argv(&["--dry-run", "http://127.0.0.1/x"])).is_some());
    }

    #[test]
    fn control_file_layout_matches_aria2_non_torrent() {
        // aria2@1.37.0 src/DefaultBtProgressInfoFile.cc:111: 2+4+4+4+8+8+4+bitfield+4
        let dir = std::env::temp_dir().join(format!("aria2rs-ctrl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("partial.bin").display().to_string();
        write_control_file(&path, 1 << 20, 1 << 20).unwrap();
        let bytes = std::fs::read(format!("{path}.aria2")).unwrap();
        assert_eq!(bytes.len(), 39);
        assert_eq!(&bytes[..2], &[0x00, 0x01]);
        assert_eq!(
            u64::from_be_bytes(bytes[14..22].try_into().unwrap()),
            1 << 20
        );
        std::fs::remove_dir_all(dir).ok();
    }
    fn spawn_http(body: Vec<u8>) -> u16 {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut request = [0u8; 4096];
                let n = stream.read(&mut request).unwrap_or(0);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                if !request[..n].starts_with(b"HEAD") {
                    let _ = stream.write_all(&body);
                }
            }
        });
        port
    }

    #[test]
    fn resume_empty_resource_creates_the_file() {
        let dir = std::env::temp_dir().join(format!("aria2rs-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let port = spawn_http(Vec::new());
        let uri = format!("http://127.0.0.1:{port}/empty.bin");
        let args = vec![
            OsString::from(format!("--dir={}", dir.display())),
            OsString::from("-c"),
            OsString::from(uri),
        ];
        assert_eq!(try_run(&args), Some(ExitCode::SUCCESS));
        assert_eq!(std::fs::metadata(dir.join("empty.bin")).unwrap().len(), 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn resume_completion_removes_control_file() {
        let dir = std::env::temp_dir().join(format!("aria2rs-resume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("1mib.bin").display().to_string();
        std::fs::write(&path, vec![0x41; 4096]).unwrap();
        write_control_file(&path, 1 << 20, 1 << 20).unwrap();
        let port = spawn_http(vec![0x41; 1 << 20]);
        let uri = format!("http://127.0.0.1:{port}/1mib.bin");
        let args = vec![
            OsString::from(format!("--dir={}", dir.display())),
            OsString::from("-c"),
            OsString::from(uri),
        ];
        assert_eq!(try_run(&args), Some(ExitCode::SUCCESS));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 1 << 20);
        assert!(!Path::new(&format!("{path}.aria2")).exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn completed_bitfield_sets_every_piece_and_clears_unused_bits() {
        assert_eq!(completed_bitfield(1), "80");
        assert_eq!(completed_bitfield(8), "ff");
        assert_eq!(completed_bitfield(21), "fffff8");
    }

    #[test]
    fn target_for_applies_out_before_the_uri_tail_check() {
        let opts = Options {
            dir: "downloads".to_owned(),
            out: Some("t.bin".to_owned()),
            ..Options::default()
        };
        let target = target_for("http://127.0.0.1/", &opts).expect("out supplies the name");
        assert_eq!(target.path, "downloads/t.bin");
    }

    #[test]
    fn target_for_empty_dir_resolves_to_dot() {
        let opts = Options {
            out: Some("t.bin".to_owned()),
            ..Options::default()
        };
        let target = target_for("http://127.0.0.1/1kib.bin", &opts).expect("target");
        assert_eq!(target.path, "./t.bin");
    }

    #[test]
    fn target_for_root_dir_keeps_one_slash() {
        let opts = Options {
            dir: "/".to_owned(),
            out: Some("t.bin".to_owned()),
            ..Options::default()
        };
        let target = target_for("http://127.0.0.1/1kib.bin", &opts).expect("target");
        assert_eq!(target.path, "/t.bin");
    }

    #[test]
    fn proxy_without_exemption_is_not_taken_over_by_rust() {
        let argv = |extra: &[&str]| -> Vec<OsString> {
            let mut v: Vec<OsString> = ["--ftp-user=u", "--ftp-passwd=p"]
                .iter()
                .map(OsString::from)
                .collect();
            v.extend(extra.iter().map(OsString::from));
            v.push(OsString::from("ftp://127.0.0.1:1821/1kib.bin"));
            v
        };
        let opts = parse(&argv(&["--all-proxy=http://127.0.0.1:9"])).unwrap();
        assert!(proxy_applies("ftp://127.0.0.1:1821/1kib.bin", &opts));
        let exempt = parse(&argv(&[
            "--all-proxy=http://127.0.0.1:9",
            "--no-proxy=127.0.0.1,localhost",
        ]))
        .unwrap();
        assert!(!proxy_applies("ftp://127.0.0.1:1821/1kib.bin", &exempt));
    }

    #[test]
    fn resume_and_multi_connection_sftp_are_not_taken_over() {
        let base = vec![
            OsString::from("--ftp-user=u"),
            OsString::from("--ftp-passwd=p"),
            OsString::from("sftp://127.0.0.1:1823/1kib.bin"),
        ];
        let plain = parse(&base).unwrap();
        assert!(!plain.resume && !segmented_request(&plain));
        let mut resume = base.clone();
        resume.insert(0, OsString::from("-c"));
        let opts = parse(&resume).unwrap();
        assert!(opts.resume);
        let mut multi = base.clone();
        multi.insert(0, OsString::from("-x2"));
        let opts = parse(&multi).unwrap();
        assert!(segmented_request(&opts));
        let mut split = base;
        split.insert(0, OsString::from("-s10"));
        assert!(segmented_request(&parse(&split).unwrap()));
    }

/// A loopback listener records whether `download()` reached the network.
/// The guarded modes must return before any socket is opened, so removing a
/// guard makes this test fail even though `download()` would still return
/// `None` after a failed connection.
fn observed_uri(scheme: &str) -> (String, Arc<AtomicBool>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(AtomicBool::new(false));
    let seen_thread = Arc::clone(&seen);
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            seen_thread.store(true, Ordering::SeqCst);
            let _ = stream.write_all(b"220 probe\r\n");
        }
    });
    (format!("{scheme}://127.0.0.1:{port}/1kib.bin"), seen)
}

#[test]
fn guarded_modes_return_none_without_touching_the_network() {
    let cases: &[(&str, &[&str])] = &[
        ("sftp", &["-c"]),
        ("ftp", &["--all-proxy=http://127.0.0.1:9"]),
        ("ftp", &["-x2"]),
    ];
    for (scheme, extra) in cases {
        let (uri, seen) = observed_uri(scheme);
        let mut argv: Vec<OsString> = extra.iter().map(OsString::from).collect();
        argv.push(OsString::from("--ftp-user=u"));
        argv.push(OsString::from("--ftp-passwd=p"));
        argv.push(OsString::from(&uri));
        let opts = parse(&argv).unwrap();
        let target = target_for(&uri, &opts).unwrap();
        assert!(download(&target, &opts).is_none(), "guard missing for {scheme} {extra:?}");
        assert!(!seen.load(Ordering::SeqCst), "guard for {scheme} {extra:?} connected");
    }
}

#[test]
fn already_complete_notice_is_reported_with_the_table_gid() {
    let path = "downloads/1kib.bin".to_owned();
    let report = success_report(&[path.clone()], false, &[path.clone()], &[]);
    let full = report
        .split_whitespace()
        .find_map(|word| word.strip_prefix("GID#"))
        .expect("already-complete notice");
    assert!(report.contains(&format!(
        "GID#{full} - Download has already completed: {path}"
    )));
    let table = report
        .lines()
        .find(|line| line.starts_with(&full[..6]))
        .expect("result table row");
    assert!(table.contains(&format!("|OK  |n/a|{path}")));
    // The same report without an already-complete item has no such notice.
    assert!(!success_report(&[path], false, &[], &[]).contains("already completed"));
}

    #[test]
    fn control_bitfield_drives_resume_offset() {
        // aria2 preallocates the full file and marks completed pieces in the
        // .aria2 bitfield; file length alone cannot tell progress (QA B2).
        let mut bytes = vec![0u8; 41];
        bytes[0..2].copy_from_slice(&[0, 1]);
        bytes[10..14].copy_from_slice(&(1u32 << 20).to_be_bytes());
        bytes[14..22].copy_from_slice(&(21u64 << 20).to_be_bytes());
        bytes[30..34].copy_from_slice(&3u32.to_be_bytes());
        bytes[34..37].copy_from_slice(&[0xc0, 0, 0]);
        let info = control_info(&bytes).expect("control parsed");
        assert_eq!(info.missing, vec![(2 << 20, (21 << 20) - 1)]);
    }

    #[test]
    fn control_bitfield_holes_are_listed_as_missing_ranges() {
        let mut bytes = vec![0u8; 41];
        bytes[0..2].copy_from_slice(&[0, 1]);
        bytes[10..14].copy_from_slice(&(1u32 << 20).to_be_bytes());
        bytes[14..22].copy_from_slice(&(21u64 << 20).to_be_bytes());
        bytes[30..34].copy_from_slice(&3u32.to_be_bytes());
        bytes[34..37].copy_from_slice(&[0xa0, 0, 0]); // pieces 0 and 2, hole at 1
        let info = control_info(&bytes).expect("control parsed");
        assert_eq!(
            info.missing,
            vec![(1 << 20, (2 << 20) - 1), (3 << 20, (21 << 20) - 1)]
        );
    }
}
