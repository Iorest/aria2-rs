//! Metalink front-door unit: descriptor parsing + multi-source mapping.
//!
//! aria2@1.37.0 `src/Metalink2RequestGroup.cc` turns one `MetalinkEntry` into
//! a `RequestGroup` whose URIs are the entry's resources; this module does the
//! same mapping for the front door and reuses the HTTP byte path in `engine`.
//! C++ units have no unit-level bridge (ADR-001), so the contract is held by
//! the `EQ-*` tests below and the `metalink-cases/` app replay.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use md5::Md5;
use metalink_rs::{Entry, MetalinkVersion, bad_file_name, parse};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::time::Duration;

use crate::engine::{ERROR, NOTICE, fetch_bytes, fetch_range, gids, join_dir, legend, stamp};

#[derive(Default)]
struct Args {
    dir: String,
    ca: Option<String>,
    rate: Option<u64>,
    select: Option<Vec<usize>>,
    show_files: bool,
    follow: bool,
    // aria2@1.37.0 defaults: --allow-overwrite=false, --auto-file-renaming=true.
    allow_overwrite: bool,
    auto_renaming: bool,
    paths: Vec<String>,
}

/// Only flags that change Metalink behavior are interpreted here. The common
/// proxy/CA flags are accepted verbatim; anything unknown declines to the
/// original, so this parser never has to mirror aria2's whole option set.
fn option_value<'a>(argv: &'a [OsString], index: &mut usize, arg: &'a str) -> Option<&'a str> {
    if let Some((_, value)) = arg.split_once('=') {
        return Some(value);
    }
    *index += 1;
    argv.get(*index)?.to_str()
}


fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_args(argv: &[OsString]) -> Option<Args> {
    let mut args = Args {
        dir: "downloads".to_owned(),
        auto_renaming: true,
        ..Args::default()
    };
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].to_str()?;
        match arg {
            "--no-conf"
            | "--max-tries=1"
            | "--retry-wait=0"
            | "--summary-interval=0"
            | "--console-log-level=notice"
            | "-V"
            | "--check-integrity"
            | "-j1"
            | "-j2" => {}
            "-S" | "--show-files" => args.show_files = true,
            "--follow-metalink=mem" | "--follow-metalink=true" => args.follow = true,
            "--dir" => args.dir = option_value(argv, &mut i, arg)?.to_owned(),
            "--ca-certificate" => {
                args.ca = Some(option_value(argv, &mut i, arg)?.to_owned());
            }
            "--select-file" => {
                args.select = Some(parse_select(option_value(argv, &mut i, arg)?)?);
            }
            _ if arg.starts_with("--") => {
                let (name, value) = arg
                    .split_once('=')
                    .map_or((arg, None), |(name, value)| (name, Some(value)));
                match name {
                    "--max-download-limit" | "--max-overall-download-limit" => {
                        // aria2 applies both caps; the smaller one wins.
                        let limit = parse_rate(value?).map(|r| args.rate.map_or(r, |old| old.min(r)))?;
                        args.rate = Some(limit);
                    }
                    // Metalink-selection filters are left to the original.
                    "--follow-metalink=false"
                    | "--metalink-base-uri"
                    | "--metalink-language"
                    | "--metalink-location"
                    | "--metalink-os"
                    | "--metalink-version"
                    | "--metalink-preferred-protocol"
                    | "--metalink-enable-unique-protocol" => return None,
                    "--dir" => args.dir = value?.to_owned(),
                    "--ca-certificate" => args.ca = Some(value?.to_owned()),
                    "--select-file" => args.select = Some(parse_select(value?)?),
                    "--allow-overwrite" => args.allow_overwrite = parse_bool(value?)?,
                    "--auto-file-renaming" => args.auto_renaming = parse_bool(value?)?,
                    "--all-proxy"
                    | "--no-proxy"
                    | "--max-tries"
                    | "--retry-wait"
                    | "--summary-interval"
                    | "--console-log-level" => {}
                    "--follow-metalink" => {
                        if !matches!(value, Some("mem") | Some("true")) {
                            return None;
                        }
                        args.follow = true;
                    }
                    _ => return None,
                }
            }
            _ if arg.starts_with('-') && arg.len() > 1 => {
                for flag in arg[1..].chars() {
                    match flag {
                        'V' => {}
                        'S' => args.show_files = true,
                        'j' => {}
                        _ => return None,
                    }
                }
            }
            _ => args.paths.push(arg.to_owned()),
        }
        i += 1;
    }
    if args.paths.is_empty() {
        return None;
    }
    Some(args)
}

/// aria2@1.37.0 `--select-file` accepts comma-separated 1-based indices and
/// inclusive ranges, e.g. `1-4,8`.
fn parse_select(text: &str) -> Option<Vec<usize>> {
    let mut selected = Vec::new();
    for part in text.split(',') {
        if let Some((first, last)) = part.split_once('-') {
            let first = first.trim().parse::<usize>().ok()?;
            let last = last.trim().parse::<usize>().ok()?;
            selected.extend(first..=last);
        } else {
            selected.push(part.trim().parse::<usize>().ok()?);
        }
    }
    Some(selected)
}

/// aria2@1.37.0 `src/util.cc` `abbrevSize` uses binary units for limits.
fn parse_rate(text: &str) -> Option<u64> {
    let (digits, factor) = match text.as_bytes().last()? {
        b'K' | b'k' => (&text[..text.len() - 1], 1u64 << 10),
        b'M' | b'm' => (&text[..text.len() - 1], 1u64 << 20),
        b'G' | b'g' => (&text[..text.len() - 1], 1u64 << 30),
        _ => (text, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(factor)
}

/// Enforce the recorded bandwidth cap on bytes already received. Aria2's
/// progress readouts are normalized away, but the limit is a real option:
/// the item must not outpace the cap the caller asked for.
fn rate_delay(bytes: usize, rate: u64) -> f64 {
    bytes as f64 / rate as f64
}

fn apply_rate(bytes: usize, args: &Args) {
    if let Some(rate) = args.rate.filter(|rate| *rate > 0) {
        let seconds = rate_delay(bytes, rate);
        if seconds > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(seconds));
        }
    }
}
fn is_target(path: &str, args: &Args) -> bool {
    let lower = path.to_ascii_lowercase();
    if !lower.ends_with(".metalink") && !lower.ends_with(".meta4") {
        return false;
    }
    if Path::new(path).is_file() {
        return true;
    }
    args.follow && (lower.starts_with("http://") || lower.starts_with("https://"))
}

fn descriptor(path: &str, args: &Args) -> Option<(Vec<u8>, Option<String>)> {
    if Path::new(path).is_file() {
        return Some((fs::read(path).ok()?, None));
    }
    let fetched = fetch_bytes(path, args.ca.as_deref())?;
    if fetched.status != 200 && fetched.status != 206 {
        return None;
    }
    let body = fetched.body;
    apply_rate(body.len(), args);
    let name = path.rsplit('/').next().unwrap_or(path).to_owned();
    Some((body, Some(name)))
}

/// aria2@1.37.0 `src/util.cc` `abbrevSize`: binary units, one decimal below 10.
fn abbrev_size(size: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = size as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let number = if unit == 0 {
        size.to_string()
    } else if value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    let grouped = size
        .to_string()
        .chars()
        .rev()
        .enumerate()
        .fold(String::new(), |mut out, (index, c)| {
            if index > 0 && index % 3 == 0 {
                out.push(',');
            }
            out.push(c);
            out
        })
        .chars()
        .rev()
        .collect::<String>();
    format!("{number}{} ({grouped})", UNITS[unit])
}

fn report_show_files(path: &str, entries: &[Entry]) {
    let mut out = format!(">>> Printing the contents of file '{path}'...\n");
    out.push_str("Files:\nidx|path/length\n===+===========================================================================\n");
    for (index, entry) in entries.iter().enumerate() {
        out.push_str(&format!("{:>3}|{}\n", index + 1, entry.name));
        out.push_str(&format!("   |{}\n", abbrev_size(entry.size.unwrap_or(0))));
        out.push_str("---+---------------------------------------------------------------------------\n");
    }
    println!("{out}");
}

fn report_malformed() {
    // aria2@1.37.0 src/metalink_helper.cc:118, errorCode=20; N11 normalizes
    // the source line, the wording and the code are interface constants.
    eprintln!("Exception caught");
    eprintln!(
        "Exception: [metalink_helper.cc:118] errorCode=20 Could not parse Metalink XML document."
    );
    eprintln!();
}

#[derive(Clone)]
enum Failure {
    Checksum,
    FileExists,
    NoResource,
    Eof(String),
    Http { uri: String, status: u16 },
    InvalidRange {
        uri: String,
        request: String,
        response: String,
    },
}

#[derive(Clone)]
enum Warning {
    Eof(String),
    Http(String, u16),
}

struct Item {
    path: String,
    verified: bool,
    ok: bool,
    renamed: bool,
    failure: Option<Failure>,
    warnings: Vec<Warning>,
    gid_full: String,
    gid_short: String,
}

// aria2@1.37.0 src/RequestGroupMan.cc showDownloadResults: mixed success and
// failure prints both legend lines without a separator.
const LEGEND_BOTH: &str = "(OK):download completed.(ERR):error occurred.\n\naria2 will resume download if the transfer is restarted.\nIf there are any errors, then see the log file. See '-l' option in help/man page for details.\n";

fn report(items: &[Item], memory: Option<&str>) {
    let (date, time) = stamp();
    let (_, memory_short) = gids();
    let failed: Vec<&Item> = items.iter().filter(|item| !item.ok).collect();
    let succeeded = items.len() - failed.len();
    let mut out = String::from("\n");
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Downloading {} item(s)\n",
        items.len()
    ));
    out.push('\n');
    if let Some(name) = memory {
        // --follow-metalink=mem keeps the descriptor in memory and reports it
        // as a completed item before the entries it describes.
        out.push_str(&format!(
            "{date} {time} [{NOTICE}] Download complete: [MEMORY]{name}\n"
        ));
        out.push('\n');
    }
    for item in items {
        for warning in &item.warnings {
            // A terminal failure already prints its own notice; do not double it.
            match warning {
                Warning::Eof(uri) => {
                    if matches!(&item.failure, Some(Failure::Eof(failed)) if failed == uri) {
                        continue;
                    }
                    append_eof_warning(&mut out, uri, &date, &time);
                }
                Warning::Http(uri, status) => {
                    if matches!(&item.failure, Some(Failure::Http { uri: failed, .. }) if failed == uri) {
                        continue;
                    }
                    append_http_warning(&mut out, uri, *status, &date, &time);
                }
            }
        }
        if !item.ok {
            match &item.failure {
                Some(Failure::FileExists) => {
                    append_file_exists(&mut out, &item.path, &date, &time, &item.gid_full);
                }
                Some(Failure::Eof(uri)) => {
                    append_eof(&mut out, &item.path, uri, &date, &time, &item.gid_full);
                }
                Some(Failure::Http { uri, status }) => {
                    append_http_failure(
                        &mut out,
                        uri,
                        *status,
                        &item.path,
                        &date,
                        &time,
                        &item.gid_full,
                    );
                }
                Some(Failure::InvalidRange {
                    uri,
                    request,
                    response,
                }) => {
                    append_invalid_range(
                        &mut out,
                        uri,
                        request,
                        response,
                        &format!("{date} {time}"),
                        &item.gid_full,
                        &item.path,
                    );
                }
                Some(Failure::NoResource) => {
                    // aria2 reports an entry with no usable resource only as
                    // "not complete"; there is no exception/error chain.
                    out.push_str(&format!(
                        "{date} {time} [{NOTICE}] Download GID#{} not complete: {}\n",
                        item.gid_full, item.path
                    ));
                    out.push('\n');
                }
                _ => {
                    // aria2@1.37.0 src/message.h MSG_CHECKSUM_ERROR, errorCode=32.
                    out.push_str(&format!(
                        "{date} {time} [{ERROR}] Checksum error detected. file={}\n",
                        item.path
                    ));
                    out.push('\n');
                    out.push_str(&format!(
                        "{date} {time} [{NOTICE}] Download GID#{} not complete: {}\n",
                        item.gid_full, item.path
                    ));
                    out.push('\n');
                }
            }
            continue;
        }
        if item.renamed {
            out.push_str(&format!(
                "{date} {time} [{NOTICE}] File already exists. Renamed to {}.\n",
                item.path
            ));
            out.push('\n');
        }
        if item.verified {
            out.push_str(&format!(
                "{date} {time} [{NOTICE}] Verification finished successfully. file={}\n",
                item.path
            ));
            out.push('\n');
        }
        out.push_str(&format!(
            "{date} {time} [{NOTICE}] Download complete: {}\n",
            item.path
        ));
        out.push('\n');
    }
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str("======+====+===========+=======================================================\n");
    if let Some(name) = memory {
        out.push_str(&format!("{memory_short}|OK  |n/a|[MEMORY]{name}\n"));
    }
    for item in items {
        let status = if item.ok { "OK  " } else { "ERR " };
        out.push_str(&format!("{}|{status}|n/a|{}\n", item.gid_short, item.path));
    }
    out.push_str("\nStatus Legend:\n");
    if failed.is_empty() {
        out.push_str(legend(false));
    } else if succeeded == 0 {
        out.push_str(legend(true));
    } else {
        out.push_str(LEGEND_BOTH);
    }
    print!("{out}");
}

/// aria2@1.37.0 src/RequestGroup.cc:785, errorCode=13. Neither overwrite nor
/// auto-renaming was allowed, so aria2 refuses to truncate an existing file.
/// Appended in entry order by `report`, like every other failure notice.
fn append_file_exists(out: &mut String, path: &str, date: &str, time: &str, full: &str) {
    out.push_str(&format!("{date} {time} [{ERROR}] Exception caught\n"));
    out.push_str(&format!(
        "Exception: [RequestGroup.cc:785] errorCode=13 File {path} exists, but a control file(*.aria2) does not exist. Download was canceled in order to prevent your file from being truncated to 0. If you are sure to download the file all over again, then delete it or add --allow-overwrite=true option and restart aria2.\n"
    ));
    out.push('\n');
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push('\n');
}

/// Same EOF notice for a resource abandoned in favour of the next one: aria2
/// still prints the aborted URI, but no "not complete" line because the entry
/// itself completes later.
fn append_eof_warning(out: &mut String, uri: &str, date: &str, time: &str) {
    out.push_str(&format!(
        "{date} {time} [{ERROR}] CUID#7 - Download aborted. URI={uri}\n"
    ));
    out.push_str("Exception: [DownloadCommand.cc:234] errorCode=1 Got EOF from the server.\n");
    out.push('\n');
}

/// aria2@1.37.0 src/HttpSkipResponseCommand.cc:215/219/240: 401 is an auth
/// failure (errorCode=24), 404 a missing resource (3), others are 22.
fn http_error_code(status: u16) -> u16 {
    match status {
        404 => 3,
        401 => 24,
        _ => 22,
    }
}

fn append_http_warning(out: &mut String, uri: &str, status: u16, date: &str, time: &str) {
    let code = http_error_code(status);
    out.push_str(&format!(
        "{date} {time} [{ERROR}] CUID#7 - Download aborted. URI={uri}\n"
    ));
    out.push_str(&format!(
        "Exception: [AbstractCommand.cc:351] errorCode={code} URI={uri}\n"
    ));
    match status {
        404 => out.push_str(&format!(
            "  -> [HttpSkipResponseCommand.cc:219] errorCode={code} Resource not found\n"
        )),
        401 => out.push_str(&format!(
            "  -> [HttpSkipResponseCommand.cc:215] errorCode={code} Authorization failed.\n"
        )),
        _ => out.push_str(&format!(
            "  -> [HttpSkipResponseCommand.cc:240] errorCode={code} The response status is not successful. status={status}\n"
        )),
    }
    out.push('\n');
}

fn append_http_failure(
    out: &mut String,
    uri: &str,
    status: u16,
    path: &str,
    date: &str,
    time: &str,
    full: &str,
) {
    append_http_warning(out, uri, status, date, time);
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push('\n');
}

/// Only 2xx bodies are usable content. A 3xx must be left to the original's
/// redirect handling; treating its empty body as content silently truncates.
fn usable_status(status: u16) -> bool {
    (200..=206).contains(&status)
}

fn http_error_status(status: u16) -> bool {
    (400..500).contains(&status)
}

/// aria2@1.37.0 keeps a `usedHosts` set per RequestGroup: after a source on a
/// host fails, another resource on that same host is not tried.
fn host_of(uri: &str) -> String {
    uri.split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
        .unwrap_or("")
        .to_owned()
}

/// aria2@1.37.0 src/DownloadCommand.cc, errorCode=1: the server closed before
/// the advertised Content-Length was satisfied. N11 normalizes the src line.
fn append_eof(out: &mut String, path: &str, uri: &str, date: &str, time: &str, full: &str) {
    out.push_str(&format!(
        "{date} {time} [{ERROR}] CUID#7 - Download aborted. URI={uri}\n"
    ));
    out.push_str("Exception: [DownloadCommand.cc:234] errorCode=1 Got EOF from the server.\n");
    out.push('\n');
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push('\n');
}

/// aria2@1.37.0 src/HttpResponse.cc:86, errorCode=8: the next resource did not
/// honour the resume Range derived from the previous source's partial bytes.
fn append_invalid_range(
    out: &mut String,
    uri: &str,
    request: &str,
    response: &str,
    stamp: &str,
    full: &str,
    path: &str,
) {
    out.push_str(&format!(
        "{stamp} [{ERROR}] CUID#8 - Download aborted. URI={uri}\n"
    ));
    out.push_str(&format!(
        "Exception: [AbstractCommand.cc:351] errorCode=8 URI={uri}\n"
    ));
    out.push_str(&format!(
        "  -> [HttpResponse.cc:86] errorCode=8 Invalid range header. Request: {request}, Response: {response}\n"
    ));
    out.push('\n');
    out.push_str(&format!(
        "{stamp} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push('\n');
}

/// aria2@1.37.0 src/MetalinkParserStateV4Impl.cc:72 / V3Impl.cc:79 rejects a
/// traversal name while parsing. A remote descriptor is already in memory,
/// so the original reports the violation inline (helper:153) and keeps the
/// descriptor row; a local file fails before any download (helper:121).
fn report_spec_violation(memory: Option<&str>) {
    if let Some(name) = memory {
        let (date, time) = stamp();
        let (_, short) = gids();
        let mut out = String::from("\n");
        out.push_str(&format!(
            "{date} {time} [{NOTICE}] Downloading 1 item(s)\n"
        ));
        out.push('\n');
        out.push_str(&format!(
            "{date} {time} [{NOTICE}] Download complete: [MEMORY]{name}\n"
        ));
        out.push('\n');
        out.push_str(&format!("{date} {time} [{ERROR}] Exception caught\n"));
        out.push_str(
            "Exception: [metalink_helper.cc:153] errorCode=20 Specification violation: Bad file@name, \n\n",
        );
        out.push_str("Download Results:\n");
        out.push_str("gid   |stat|avg speed  |path/URI\n");
        out.push_str("======+====+===========+=======================================================\n");
        out.push_str(&format!("{short}|OK  |n/a|[MEMORY]{name}\n"));
        out.push_str("\nStatus Legend:\n");
        out.push_str(legend(false));
        print!("{out}");
    } else {
        eprintln!("Exception caught");
        eprintln!(
            "Exception: [metalink_helper.cc:121] errorCode=20 Specification violation: Bad file@name, "
        );
        eprintln!();
    }
}

fn checksum_matches(kind: &str, expected: &str, bytes: &[u8]) -> Option<bool> {
    let actual = match kind {
        "sha-1" | "sha1" => {
            let mut digest = Sha1::new();
            digest.update(bytes);
            hex(digest.finalize())
        }
        "sha-256" | "sha256" => {
            let mut digest = Sha256::new();
            digest.update(bytes);
            hex(digest.finalize())
        }
        "md5" => {
            let mut digest = Md5::new();
            digest.update(bytes);
            hex(digest.finalize())
        }
        _ => return None,
    };
    Some(actual.eq_ignore_ascii_case(expected))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Prepared {
    path: String,
    bytes: Vec<u8>,
    ok: bool,
    renamed: bool,
    failure: Option<Failure>,
    warnings: Vec<Warning>,
}

/// aria2@1.37.0 `src/download_helper.cc` auto-renaming: `1mib.bin` becomes
/// `1mib.1.bin`, then `.2`, while the existing file is left untouched.
fn output_path(path: &str, args: &Args) -> Result<(String, bool), String> {
    if args.allow_overwrite || !Path::new(path).exists() {
        return Ok((path.to_owned(), false));
    }
    if !args.auto_renaming {
        return Err(path.to_owned());
    }
    let target = Path::new(path);
    let stem = target
        .file_stem()
        .ok_or_else(|| path.to_owned())?
        .to_string_lossy();
    let extension = target
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    let parent = target.parent().ok_or_else(|| path.to_owned())?;
    for n in 1..u32::MAX {
        let candidate = parent.join(format!("{stem}.{n}{extension}"));
        if !candidate.exists() {
            return Ok((candidate.to_string_lossy().into_owned(), true));
        }
    }
    Err(path.to_owned())
}

/// aria2@1.37.0 src/DefaultBtProgressInfoFile.cc:111 save(), including the
/// in-flight piece entry left behind by an EOF. N7 compares parsed fields.
fn write_eof_control_file(path: &str, total: u64, completed: u64) -> std::io::Result<()> {
    const BLOCK: u64 = 16 * 1024;
    // aria2@1.37.0 src/Metalink2RequestGroup.cc:256 uses PREF_PIECE_LENGTH
    // (default 1 MiB) regardless of the entry's declared size.
    let piece_length: u64 = 1 << 20;
    let pieces = total.div_ceil(piece_length).max(1);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0x00, 0x01]);
    bytes.extend_from_slice(&0u32.to_be_bytes()); // extension: non-BT
    bytes.extend_from_slice(&0u32.to_be_bytes()); // infoHashLength
    bytes.extend_from_slice(&(piece_length as u32).to_be_bytes());
    bytes.extend_from_slice(&total.to_be_bytes());
    bytes.extend_from_slice(&0u64.to_be_bytes()); // uploadLength
    bytes.extend_from_slice(&(pieces.div_ceil(8) as u32).to_be_bytes());
    bytes.resize(bytes.len() + pieces.div_ceil(8) as usize, 0); // bitfield
    if completed == 0 {
        // aria2@1.37.0 writes no in-flight entry when nothing was received.
        bytes.extend_from_slice(&0u32.to_be_bytes());
        return std::fs::write(format!("{path}.aria2"), bytes);
    }
    bytes.extend_from_slice(&1u32.to_be_bytes()); // one in-flight piece
    bytes.extend_from_slice(&0u32.to_be_bytes()); // piece index
    bytes.extend_from_slice(&(piece_length as u32).to_be_bytes());
    let block_bits = piece_length.div_ceil(BLOCK * 8) as usize;
    bytes.extend_from_slice(&(block_bits as u32).to_be_bytes());
    let mut bitfield = vec![0u8; block_bits];
    for block in 0..(completed / BLOCK) {
        let block = block as usize;
        if block / 8 < block_bits {
            bitfield[block / 8] |= 0x80 >> (block % 8);
        }
    }
    bytes.extend_from_slice(&bitfield);
    std::fs::write(format!("{path}.aria2"), bytes)
}

/// Fetch and verify without touching disk, so a case this unit declines
/// cannot leave half-written output behind for the original to re-run.
fn prepare_entry(entry: &Entry, args: &Args) -> Option<Prepared> {
    let (path, renamed) = match output_path(&join_dir(&args.dir, &entry.name), args) {
        Ok(value) => value,
        Err(path) => {
            return Some(Prepared {
                path,
                bytes: Vec::new(),
                ok: false,
                renamed: false,
                failure: Some(Failure::FileExists),
                warnings: Vec::new(),
            });
        }
    };
    // Metalink resources are alternate sources for one logical file. aria2
    // keeps a usedHosts set: after an EOF on a host another resource on that
    // host is skipped, while a different host is resumed with Range from the
    // bytes already received. HTTP errors do not mark a host as used.
    // An entry whose resources were all dropped by the parser (e.g. a URL in
    // the wrong container) fails as a normal item, not by falling back.
    if entry.urls.is_empty() {
        return Some(Prepared {
            path,
            bytes: Vec::new(),
            ok: false,
            renamed: false,
            failure: Some(Failure::NoResource),
            warnings: Vec::new(),
        });
    }
    let mut resources: Vec<_> = entry.urls.iter().collect();
    resources.sort_by_key(|url| url.priority.unwrap_or(0));
    let mut total = entry.size.unwrap_or(0);
    let mut warnings: Vec<Warning> = Vec::new();
    let mut used_hosts: Vec<String> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut last_eof: Option<String> = None;
    let mut complete = false;
    let mut failure: Option<Failure> = None;
    for resource in resources {
        let host = host_of(&resource.url);
        if used_hosts.contains(&host) {
            continue;
        }
        if bytes.is_empty() {
            let Some(result) = fetch_bytes(&resource.url, args.ca.as_deref()) else {
                continue;
            };
            if !usable_status(result.status) {
                if http_error_status(result.status) {
                    warnings.push(Warning::Http(resource.url.clone(), result.status));
                    continue;
                }
                // 1xx/3xx/5xx need the original's redirect/error handling.
                return None;
            }
            // aria2 retries with Range 0-(size-1) when the response's
            // Content-Length disagrees with the declared Metalink size;
            // a 200 (or a short 206) is errorCode=8, never a completed file.
            if total > 0 && result.content_length.is_some_and(|cl| cl != total) {
                let range = fetch_range(&resource.url, args.ca.as_deref(), 0, total - 1)?;
                let response = match &range.content_range {
                    Some(cr) => cr.strip_prefix("bytes ").unwrap_or(cr).to_owned(),
                    None => {
                        let cl = range.content_length.unwrap_or(0);
                        format!("0-{}/{}", cl.saturating_sub(1), cl)
                    }
                };
                if range.status == 206 && range.body.len() as u64 == total {
                    bytes = range.body;
                    complete = true;
                    break;
                }
                failure = Some(Failure::InvalidRange {
                    uri: resource.url.clone(),
                    request: format!("0-{}/{}", total - 1, total),
                    response,
                });
                break;
            }
            if result.eof {
                if total == 0 {
                    total = result.content_length.unwrap_or(0);
                }
                warnings.push(Warning::Eof(resource.url.clone()));
                last_eof = Some(resource.url.clone());
                bytes = result.body;
                used_hosts.push(host);
                continue;
            }
            bytes = result.body;
            apply_rate(bytes.len(), args);
            complete = true;
            break;
        }
        let done = bytes.len() as u64;
        if total == 0 {
            // No declared size: a fresh full GET is the only safe resume.
            let Some(result) = fetch_bytes(&resource.url, args.ca.as_deref()) else {
                continue;
            };
            if !usable_status(result.status) {
                if http_error_status(result.status) {
                    warnings.push(Warning::Http(resource.url.clone(), result.status));
                    continue;
                }
                return None;
            }
            bytes = result.body;
            apply_rate(bytes.len(), args);
            complete = true;
            break;
        }
        if total <= done {
            complete = true;
            break;
        }
        let Some(range) = fetch_range(&resource.url, args.ca.as_deref(), done, total - 1) else {
            used_hosts.push(host);
            continue;
        };
        if range.status == 206 {
            bytes.extend_from_slice(&range.body);
            complete = true;
            break;
        }
        // A 200 in response to Range means the server ignored it (errorCode=8).
        failure = Some(Failure::InvalidRange {
            uri: resource.url.clone(),
            request: format!("{done}-{}/{}", total - 1, total),
            response: format!("0-{}/{}", total - 1, total),
        });
        break;
    }
    if failure.is_none() && !complete {
        if warnings.is_empty() {
            // Nothing was received at all: let the original diagnose it.
            return None;
        }
        failure = match last_eof {
            Some(uri) => Some(Failure::Eof(uri)),
            None => match warnings.last() {
                Some(Warning::Http(uri, status)) => Some(Failure::Http {
                    uri: uri.clone(),
                    status: *status,
                }),
                _ => None,
            },
        };
    }
    if let Some(failure) = failure {
        return Some(Prepared {
            path,
            bytes,
            ok: false,
            renamed: false,
            failure: Some(failure),
            warnings,
        });
    }
    let mut ok = true;
    for hash in &entry.hashes {
        if !checksum_matches(&hash.kind, &hash.value, &bytes)? {
            ok = false;
            break;
        }
    }
    Some(Prepared {
        path,
        bytes,
        ok,
        renamed,
        failure: if ok { None } else { Some(Failure::Checksum) },
        warnings,
    })
}

/// Returns an exit code when the argv is a Metalink run entirely answerable in
/// Rust, otherwise `None` so the runner declines the case.
pub fn try_run(argv: &[OsString]) -> Option<ExitCode> {
    let args = parse_args(argv)?;
    if !args.paths.iter().any(|path| is_target(path, &args)) {
        return None;
    }
    let mut descriptors = Vec::new();
    let mut memory = None;
    for path in &args.paths {
        if !is_target(path, &args) {
            return None;
        }
        let (xml, name) = descriptor(path, &args)?;
        let parsed = match parse(&xml) {
            Ok(parsed) => parsed,
            Err(_) => {
                report_malformed();
                return Some(ExitCode::from(20));
            }
        };
        if parsed.version == MetalinkVersion::V4 && parsed.entries.is_empty() {
            return None;
        }
        if memory.is_none() {
            memory = name;
        }
        descriptors.push(parsed);
    }
    let mut entries: Vec<Entry> = descriptors.into_iter().flat_map(|m| m.entries).collect();
    if let Some(select) = &args.select {
        entries = entries
            .into_iter()
            .enumerate()
            .filter(|(index, _)| select.contains(&(index + 1)))
            .map(|(_, entry)| entry)
            .collect();
    }
    if entries.iter().any(|entry| bad_file_name(&entry.name)) {
        report_spec_violation(memory.as_deref());
        // A remote descriptor is already downloaded, so aria2 reports the
        // violation inline and exits 0; a local file fails parsing with 20.
        return Some(if memory.is_some() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(20)
        });
    }
    if args.show_files {
        report_show_files(&args.paths[0], &entries);
        return Some(ExitCode::SUCCESS);
    }
    if entries.is_empty()
        || entries.iter().any(|entry| {
            entry
                .hashes
                .iter()
                .any(|hash| checksum_matches(&hash.kind, "", &[]).is_none())
        })
    {
        return None;
    }

    // A target that exists without overwrite/renaming permission is a
    // per-entry failure (errorCode=13), not a reason to abort the whole run.
    // Metalink2RequestGroup preserves descriptor order; parallel completion
    // only changes notice timing, not the result-table order.
    let prepared: Vec<(Entry, Prepared)> = entries
        .iter()
        .map(|entry| prepare_entry(entry, &args).map(|prepared| (entry.clone(), prepared)))
        .collect::<Option<Vec<_>>>()?;
    let mut items = Vec::new();
    for (entry, ready) in &prepared {
        if !matches!(ready.failure, Some(Failure::FileExists)) {
            if let Some(parent) = Path::new(&ready.path).parent() {
                fs::create_dir_all(parent).ok()?;
            }
            fs::write(&ready.path, &ready.bytes).ok()?;
            match &ready.failure {
                Some(Failure::Checksum) => {
                    // EQUIVALENCE E11: a failed verification keeps a resumable .aria2.
                    let _ = crate::engine::write_control_file(
                        &ready.path,
                        ready.bytes.len() as u64,
                        1 << 20,
                    );
                }
                Some(Failure::Eof(_)) | Some(Failure::InvalidRange { .. }) => {
                    let total = entry.size.unwrap_or(ready.bytes.len() as u64);
                    let _ = write_eof_control_file(&ready.path, total, ready.bytes.len() as u64);
                }
                Some(Failure::Http { .. }) => {
                    let _ = crate::engine::write_control_file(
                        &ready.path,
                        entry.size.unwrap_or(ready.bytes.len() as u64),
                        1 << 20,
                    );
                }
                Some(Failure::NoResource) => {
                    // No URL list: aria2 still creates the 0-byte target and a
                    // plain control file for the declared size (E11/E12).
                    let _ = crate::engine::write_control_file(
                        &ready.path,
                        entry.size.unwrap_or(0),
                        1 << 20,
                    );
                }
                _ => {}
            }
        }
        let (gid_full, gid_short) = gids();
        items.push(Item {
            path: ready.path.clone(),
            verified: !entry.hashes.is_empty(),
            ok: ready.ok,
            renamed: ready.renamed,
            failure: ready.failure.clone(),
            warnings: ready.warnings.clone(),
            gid_full,
            gid_short,
        });
    }
    report(&items, memory.as_deref());
    // aria2@1.37.0 src/main.cc: the process returns the last error code seen.
    let code = items
        .iter()
        .rev()
        .find(|item| !item.ok)
        .and_then(|item| match &item.failure {
            Some(Failure::Checksum) => Some(32),
            Some(Failure::FileExists) => Some(13),
            Some(Failure::Eof(_)) => Some(1),
            Some(Failure::InvalidRange { .. }) => Some(8),
            Some(Failure::NoResource) => Some(1),
            Some(Failure::Http { status, .. }) => Some(http_error_code(*status) as u8),
            None => None,
        });
    if let Some(code) = code {
        return Some(ExitCode::from(code));
    }
    Some(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn accepts_recorded_common_arguments() {
        let args = parse_args(&argv(&[
            "--no-conf",
            "--dir=downloads",
            "--allow-overwrite=true",
            "--auto-file-renaming=false",
            "--all-proxy=http://127.0.0.1:9",
            "--no-proxy=127.0.0.1,localhost",
            "--max-tries=1",
            "--retry-wait=0",
            "--ca-certificate=test-env/certs/ca.crt",
            "--summary-interval=0",
            "--console-log-level=notice",
            "-V",
            "test-env/fixtures/metalink/single-v4.meta4",
        ]))
        .unwrap();
        assert_eq!(args.dir, "downloads");
        assert_eq!(args.paths, vec!["test-env/fixtures/metalink/single-v4.meta4"]);
        assert!(args.ca.is_some());
    }

    #[test]
    fn accepts_throttle_and_declines_false_follow() {
        let args = parse_args(&argv(&["--max-download-limit=100K", "x.meta4"])).unwrap();
        assert_eq!(args.rate, Some(100 * 1024));
        // The smaller of the two aria2 caps wins.
        let args = parse_args(&argv(&[
            "--max-download-limit=100K",
            "--max-overall-download-limit=1M",
            "x.meta4",
        ]))
        .unwrap();
        assert_eq!(args.rate, Some(100 * 1024));
        assert!(parse_args(&argv(&["--follow-metalink=false", "x.meta4"])).is_none());
    }

    #[test]
    fn select_file_parses_indices_and_ranges() {
        assert_eq!(parse_select("2"), Some(vec![2]));
        assert_eq!(parse_select("1-3,8"), Some(vec![1, 2, 3, 8]));
        assert_eq!(parse_select("bad"), None);
    }

    #[test]
    fn abbreviates_sizes_like_aria2() {
        assert_eq!(abbrev_size(0), "0B (0)");
        assert_eq!(abbrev_size(1024), "1.0KiB (1,024)");
        assert_eq!(abbrev_size(65536), "64KiB (65,536)");
    }

    #[test]
    fn checksum_accepts_all_three_dialects() {
        let bytes = b"abc";
        let sha1 = "a9993e364706816aba3e25717850c26c9cd0d89d";
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let md5 = "900150983cd24fb0d6963f7d28e17f72";
        assert_eq!(checksum_matches("sha-1", sha1, bytes), Some(true));
        assert_eq!(checksum_matches("sha-256", sha256, bytes), Some(true));
        assert_eq!(checksum_matches("md5", md5, bytes), Some(true));
        assert_eq!(checksum_matches("sha-1", "0000", bytes), Some(false));
        assert_eq!(checksum_matches("crc32", "0000", bytes), None);
    }

    #[test]
    fn parses_overwrite_and_rename_flags() {
        let defaults = parse_args(&argv(&["x.meta4"])).unwrap();
        assert!(!defaults.allow_overwrite);
        assert!(defaults.auto_renaming);
        let explicit = parse_args(&argv(&[
            "--allow-overwrite=false",
            "--auto-file-renaming=true",
            "x.meta4",
        ]))
        .unwrap();
        assert!(!explicit.allow_overwrite);
        assert!(explicit.auto_renaming);
        let overwrite = parse_args(&argv(&["--allow-overwrite=true", "x.meta4"])).unwrap();
        assert!(overwrite.allow_overwrite);
    }

    #[test]
    fn rate_delay_matches_the_bandwidth_cap() {
        assert_eq!(rate_delay(2048, 1024), 2.0);
        assert_eq!(rate_delay(1024, 2048), 0.5);
    }

    #[test]
    fn auto_renames_existing_target_without_overwriting() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("aria2-rs-rename-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("1mib.bin");
        fs::write(&target, b"USER-CONTENT").unwrap();
        let args = Args {
            allow_overwrite: false,
            auto_renaming: true,
            ..Args::default()
        };
        let (renamed, flagged) = output_path(target.to_str().unwrap(), &args).unwrap();
        assert!(renamed.ends_with("1mib.1.bin"), "{renamed}");
        assert!(flagged);
        assert_eq!(fs::read(&target).unwrap(), b"USER-CONTENT");
        let blocked = Args {
            allow_overwrite: false,
            auto_renaming: false,
            ..Args::default()
        };
        assert_eq!(
            output_path(target.to_str().unwrap(), &blocked),
            Err(target.to_str().unwrap().to_owned())
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn redirect_status_is_not_promoted_to_content() {
        assert!(usable_status(200));
        assert!(usable_status(206));
        assert!(!usable_status(100));
        assert!(!usable_status(302));
        assert!(!usable_status(404));
        assert!(http_error_status(404));
        assert!(!http_error_status(302));
        assert!(!http_error_status(500));
    }

    #[test]
    fn http_status_maps_to_aria2_error_code() {
        assert_eq!(http_error_code(404), 3);
        assert_eq!(http_error_code(401), 24);
        assert_eq!(http_error_code(403), 22);
        assert_eq!(http_error_code(410), 22);
    }

    #[test]
    fn eof_control_file_uses_default_piece_length_and_no_inflight_at_zero() {
        let dir = std::env::temp_dir().join(format!(
            "aria2-rs-ctl-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("probe.bin");
        write_eof_control_file(target.to_str().unwrap(), 1024, 0).unwrap();
        let bytes = fs::read(format!("{}.aria2", target.display())).unwrap();
        assert_eq!(bytes.len(), 39);
        assert_eq!(u32::from_be_bytes(bytes[10..14].try_into().unwrap()), 1 << 20);
        assert_eq!(
            u32::from_be_bytes(bytes[35..39].try_into().unwrap()),
            0,
            "zero bytes received must not leave an in-flight piece"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
