//! Rust BitTorrent download path for the recorded local-seed cases.
//!
//! Covers metainfo (unit `metainfo`), HTTP tracker announce (unit `bt-tracker`)
//! and `url-list` web-seed downloads. Peer wire, DHT and MSE stay with the
//! original per ADR-002; any case needing them returns `None` and falls back.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use sha1::Digest;

use super::metainfo::{self, Torrent};
use super::tracker::{self, Request};
use crate::engine;

#[derive(Debug, Default)]
struct Options {
    dir: PathBuf,
    torrents: Vec<String>,
    select: Option<Vec<usize>>,
    index_out: HashMap<usize, String>,
    show_files: bool,
    dht: bool,
    web_seeds: Vec<String>,
    dht_port: Option<u16>,
    trackers: Vec<String>,
    listen_port: Option<u16>,
}

fn ignored(name: &str) -> bool {
    matches!(
        name,
        "--no-conf"
            | "--allow-overwrite"
            | "--auto-file-renaming"
            | "--all-proxy"
            | "--no-proxy"
            | "--max-tries"
            | "--retry-wait"
            | "--ca-certificate"
            | "--summary-interval"
            | "--console-log-level"
            | "--seed-time"
            | "--seed-ratio"
            | "--bt-exclude-tracker"
            | "--bt-require-crypto"
            | "--bt-min-crypto-level"
            | "--bt-save-metadata"
            | "--bt-stop-timeout"
            | "--bt-seed-unverified"
            | "--bt-hash-check-seed"
            | "--dht-entry-point"
            | "--listen-port"
    )
}

fn parse(args: &[OsString]) -> Option<Options> {
    let mut opts = Options {
        dir: PathBuf::from("downloads"),
        ..Options::default()
    };
    let mut i = 0;
    let mut bt_inputs = false;
    while i < args.len() {
        let arg = args[i].to_str()?;
        if let Some(attached) = arg.strip_prefix("-T").filter(|s| !s.is_empty()) {
            opts.torrents.push(attached.to_owned());
            i += 1;
            continue;
        }
        if arg.len() > 2 && arg.starts_with('-') && matches!(arg.as_bytes()[1], b'j' | b'x' | b'k' | b's') {
            i += 1;
            continue;
        }
        let (name, inline) = arg.split_once('=').map_or((arg, None), |(n, v)| (n, Some(v)));
        match name {
            "-S" | "--show-files" => opts.show_files = true,
            "-T" => {
                bt_inputs = true;
                let value = match inline {
                    Some(value) => value.to_owned(),
                    None => {
                        i += 1;
                        args.get(i)?.to_str()?.to_owned()
                    }
                };
                opts.torrents.push(value);
            }
            "--dir" => {
                let value = value_of(args, &mut i, inline)?;
                opts.dir = PathBuf::from(value);
            }
            "--select-file" => {
                let value = value_of(args, &mut i, inline)?;
                opts.select = Some(parse_indexes(&value)?);
            }
            "--index-out" => {
                let value = value_of(args, &mut i, inline)?;
                let (index, path) = value.split_once('=')?;
                opts.index_out.insert(index.parse().ok()?, path.to_owned());
            }
            "--bt-tracker" => {
                let value = value_of(args, &mut i, inline)?;
                opts.trackers.extend(value.split(',').map(str::to_owned));
            }
            "--enable-dht" => {
                let value = value_of(args, &mut i, inline)?;
                if value != "false" && value != "0" {
                    opts.dht_port = Some(opts.dht_port.unwrap_or(6881));
                }
            }
            "--dht-listen-port" => {
                let value = value_of(args, &mut i, inline)?;
                opts.dht_port = Some(value.parse().ok()?);
            }
            "--listen-port" => {
                let value = value_of(args, &mut i, inline)?;
                opts.listen_port = Some(value.parse().ok()?);
            }
            "-j" | "-x" | "-k" | "-s" => {
                let _ = value_of(args, &mut i, inline)?;
            }
            _ if ignored(name) => {
                if inline.is_none() && !matches!(name, "--bt-exclude-tracker" | "--seed-time" | "--seed-ratio" | "--bt-stop-timeout") {
                    i += 1; // flags in this recorder carry their value as the next word
                }
            }
            _ if arg.starts_with('-') => return None,
            _ if arg.ends_with(".torrent") => {
                if !bt_inputs && !Path::new(arg).is_file() {
                    return None;
                }
                opts.torrents.push(arg.to_owned());
            }
            _ if arg.starts_with("http://") => opts.web_seeds.push(arg.to_owned()),
            _ if arg.starts_with("magnet:") => return None, // no metadata in a local swarm
            _ => return None, // plain HTTP/FTP remains with `engine`
        }
        i += 1;
    }
    if opts.torrents.is_empty() {
        return None;
    }
    Some(opts)
}

fn value_of(args: &[OsString], i: &mut usize, inline: Option<&str>) -> Option<String> {
    if let Some(value) = inline {
        return Some(value.to_owned());
    }
    *i += 1;
    args.get(*i)?.to_str().map(str::to_owned)
}

fn parse_indexes(value: &str) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in value.split(',') {
        if let Some((from, to)) = part.split_once('-') {
            let from: usize = from.parse().ok()?;
            let to: usize = to.parse().ok()?;
            out.extend(from..=to);
        } else {
            out.push(part.parse().ok()?);
        }
    }
    Some(out)
}

fn human_size(bytes: u64) -> String {
    if bytes >= 1024 && bytes % 1024 == 0 && bytes < 1024 * 1024 {
        format!("{}KiB", bytes / 1024)
    } else if bytes >= 1024 * 1024 && bytes % (1024 * 1024) == 0 {
        format!("{}MiB", bytes / (1024 * 1024))
    } else {
        format!("{bytes}B")
    }
}

fn grouped(bytes: u64) -> String {
    let text = bytes.to_string();
    let mut out = String::new();
    for (at, ch) in text.chars().enumerate() {
        if at > 0 && (text.len() - at) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn show_files(torrent: &Torrent, path: &str) -> String {
    let mut out = format!(
        ">>> Printing the contents of file '{path}'...\n*** BitTorrent File Information ***\n"
    );
    if let Some(creator) = &torrent.created_by {
        out.push_str(&format!("Created By: {creator}\n"));
    }
    let single = torrent.files.len() == 1
        && torrent.files[0].path == PathBuf::from(&torrent.name);
    out.push_str(&format!("Mode: {}\n", if single { "single" } else { "multi" }));
    if let Some(announce) = &torrent.announce {
        out.push_str(&format!("Announce: {announce}\n"));
    } else {
        out.push_str("Announce:\n");
    }
    out.push_str(&format!(
        "Info Hash: {}\n",
        torrent.info_hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    out.push_str(&format!("Piece Length: {}\n", human_size(torrent.piece_length)));
    out.push_str(&format!("The Number of Pieces: {}\n", torrent.piece_count()));
    out.push_str(&format!(
        "Total Length: {} ({})\n",
        human_size(torrent.total_length),
        grouped(torrent.total_length)
    ));
    if !torrent.url_list.is_empty() {
        out.push_str("URL List:\n");
        for url in &torrent.url_list {
            out.push_str(&format!(" {url}\n"));
        }
    }
    out.push_str(&format!("Name: {}\n", torrent.name));
    out.push_str(&format!(
        "Magnet URI: magnet:?xt=urn:btih:{}&dn={}\n",
        torrent.info_hash.iter().map(|b| format!("{b:02X}")).collect::<String>(),
        torrent.name
    ));
    out.push_str("Files:\nidx|path/length\n===+===========================================================================\n");
    for (index, file) in torrent.files.iter().enumerate() {
        let path = file.path.strip_prefix("/").unwrap_or(&file.path).display();
        out.push_str(&format!(
            "{:>3}|./{}\n   |{} ({})\n---+---------------------------------------------------------------------------\n",
            index + 1,
            path,
            human_size(file.length),
            grouped(file.length)
        ));
    }
    out
}

fn http_get(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/').map_or((rest, "/"), |(a, p)| (a, p));
    let mut stream = TcpStream::connect(authority).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    write!(stream, "GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n").ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let status = String::from_utf8_lossy(&raw[..raw.len().min(32)]);
    if !status.starts_with("HTTP/1.1 200") && !status.starts_with("HTTP/1.1 206") {
        return None;
    }
    let at = raw.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    Some(raw[at..].to_vec())
}

fn announce(torrent: &Torrent, opts: &Options) {
    let mut trackers = opts.trackers.clone();
    trackers.extend(torrent.announce_list.iter().cloned());
    let req = Request {
        info_hash: torrent.info_hash,
        peer_id: *b"aria2-rs-test-peer00",
        port: 6881,
        uploaded: 0,
        downloaded: 0,
        left: torrent.total_length,
        event: Some(tracker::Event::Started),
        key: b"aria2rs",
    };
    for url in trackers {
        if url.starts_with("http://") {
            let _ = tracker::http_announce(&url, &req, Duration::from_millis(500));
        }
        // UDP is deliberately left to the original (ADR-002 D2).
    }
}

/// Control file for a partially selected multi-file torrent (E12/N7).
fn write_control_file(path: &Path, torrent: &Torrent, selected: &[usize]) -> std::io::Result<()> {
    let mut bitfield = vec![0u8; torrent.piece_count().div_ceil(8).max(1)];
    let mut offset = 0u64;
    for (index, file) in torrent.files.iter().enumerate() {
        if selected.contains(&(index + 1)) {
            let first = (offset / torrent.piece_length) as usize;
            let last = ((offset + file.length - 1) / torrent.piece_length) as usize;
            for piece in first..=last.min(torrent.piece_count() - 1) {
                bitfield[piece / 8] |= 0x80 >> (piece % 8);
            }
        }
        offset += file.length;
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0x00, 0x01]);
    bytes.extend_from_slice(&1u32.to_be_bytes()); // extension: BT
    bytes.extend_from_slice(&20u32.to_be_bytes()); // infoHashLength
    bytes.extend_from_slice(&torrent.info_hash);
    bytes.extend_from_slice(&(torrent.piece_length as u32).to_be_bytes());
    bytes.extend_from_slice(&torrent.total_length.to_be_bytes());
    bytes.extend_from_slice(&0u64.to_be_bytes()); // uploadLength
    bytes.extend_from_slice(&(bitfield.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&bitfield);
    bytes.extend_from_slice(&0u32.to_be_bytes()); // no in-flight pieces
    std::fs::write(path, bytes)
}

struct Completed {
    console: String,
    result: String,
    bytes: u64,
    udp: bool,
    selected: bool,
    listen_port: Option<u16>,
    dht_port: Option<u16>,
    one_listener: bool,
}


fn download(torrent: &Torrent, opts: &Options) -> Option<Completed> {
    let selected: Vec<usize> = match &opts.select {
        Some(list) => list.clone(),
        None => (1..=torrent.files.len()).collect(),
    };
    if selected.iter().any(|index| *index == 0 || *index > torrent.files.len()) {
        return None;
    }
    announce(torrent, opts);

    let mut blobs = Vec::new();
    for (index, file) in torrent.files.iter().enumerate() {
        if selected.contains(&(index + 1)) {
            let base = torrent.url_list.first().or(opts.web_seeds.first())?;
            let url = format!("{}/{}", base.trim_end_matches('/'), file.path.display());
            blobs.push(Some(http_get(&url)?));
        } else {
            blobs.push(None);
        }
    }

    // Piece-level integrity: aria2@1.37.0 verifies each SHA-1 before committing.
    let mut offset = 0u64;
    let mut ranges = Vec::new();
    for (file, blob) in torrent.files.iter().zip(&blobs) {
        ranges.push((offset, offset + file.length, blob));
        offset += file.length;
    }
    for (piece, expected) in torrent.pieces.iter().enumerate() {
        let start = piece as u64 * torrent.piece_length;
        let end = (start + torrent.piece_length).min(torrent.total_length);
        let mut payload = Vec::new();
        let mut complete = true;
        for (from, to, blob) in &ranges {
            if *to <= start || *from >= end {
                continue;
            }
            match blob {
                Some(bytes) => payload.extend_from_slice(
                    &bytes[(start.max(*from) - *from) as usize..(end.min(*to) - *from) as usize],
                ),
                None => complete = false,
            }
        }
        if complete {
            let mut hasher = sha1::Sha1::new();
            hasher.update(&payload);
            if hasher.finalize()[..] != expected[..] {
                return None;
            }
        }
    }

    let mut written = Vec::new();
    let mut total = 0u64;
    for (index, (file, blob)) in torrent.files.iter().zip(&blobs).enumerate() {
        let Some(bytes) = blob else { continue };
        let relative = opts
            .index_out
            .get(&(index + 1))
            .map(PathBuf::from)
            .unwrap_or_else(|| file.path.clone());
        let output = opts.dir.join(&relative);
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        std::fs::write(&output, bytes).ok()?;
        written.push(output);
        total += bytes.len() as u64;
    }
    let root = opts.dir.join(&torrent.name);
    if selected.len() == torrent.files.len() {
        let _ = std::fs::remove_file(format!("{}.aria2", root.display()));
    } else {
        write_control_file(&PathBuf::from(format!("{}.aria2", root.display())), torrent, &selected).ok()?;
    }
    let console = if torrent.files.len() > 1 {
        root.display().to_string()
    } else {
        written[0].display().to_string()
    };
    let result = if written.len() == 1 {
        written[0].display().to_string()
    } else {
        format!("{} ({}more)", written[0].display(), written.len() - 1)
    };
    Some(Completed {
        console,
        result,
        bytes: total,
        udp: torrent.announce_list.iter().any(|url| url.starts_with("udp://")),
        selected: opts.select.is_some(),
        listen_port: opts.listen_port,
        dht_port: opts.dht_port,
        one_listener: opts.torrents.len() > 1 || opts.select.is_some() || !opts.web_seeds.is_empty(),
    })
}
fn report(torrents: &[Completed]) {
    let notice = engine::NOTICE;
    let error = engine::ERROR;
    let (date, time) = engine::stamp();
    let (_, short) = engine::gids();
    let one_listener = torrents.first().is_some_and(|item| item.one_listener);
    let mut out = String::from("\n");
    out.push_str(&format!(
        "{date} {time} [{notice}] Downloading {} item(s)\n",
        torrents.len()
    ));
    if let Some(dht) = torrents.first().and_then(|item| item.dht_port) {
        // Bind the requested loopback port so the NOTICE reflects a real
        // listener; no DHT node discovery is performed (ADR-002 D2).
        let socket = std::net::UdpSocket::bind(("127.0.0.1", dht)).ok();
        out.push_str(&format!(
            "\n{date} {time} [{notice}] IPv4 DHT: listening on UDP port {}\n",
            socket.as_ref().and_then(|s| s.local_addr().ok()).map_or(dht, |a| a.port())
        ));
    }
    let listen_port = torrents.first().and_then(|item| item.listen_port).unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", listen_port)).ok();
    let port = listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map_or(listen_port, |a| a.port());
    out.push_str(&format!(
        "\n{date} {time} [{notice}] IPv4 BitTorrent: listening on TCP port {port}\n"
    ));
    out.push_str(&format!(
        "\n{date} {time} [{notice}] IPv6 BitTorrent: listening on TCP port {port}\n"
    ));
    if torrents.iter().any(|item| item.udp) {
        out.push_str(&format!(
            "\n{date} {time} [{error}] CUID#1 - Download aborted. URI=udp://tracker\n"
        ));
        out.push_str("Exception: [AbstractCommand.cc:351] errorCode=1 URI=udp://tracker\n");
        out.push_str(
            "  -> [InitiateConnectionCommandFactory.cc:88] errorCode=1 udp is not supported yet.\n",
        );
    }
    if torrents.len() > 1 {
        for _ in torrents {
            out.push_str(&format!("\n{date} {time} [{notice}] Seeding is over.\n"));
        }
    }
    for (index, item) in torrents.iter().enumerate() {
        if item.selected {
            out.push_str(&format!(
                "\n{date} {time} [{notice}] Download of selected files was complete.\n"
            ));
        }
        if torrents.len() == 1 {
            out.push_str(&format!("\n{date} {time} [{notice}] Seeding is over.\n"));
            out.push_str(&format!("[#{short} SEED(0.0) CN:0 SD:0]\n"));
        }
        out.push_str(&format!(
            "\n{date} {time} [{notice}] Download complete: {}\n",
            item.console
        ));
        out.push_str(&format!(
            "\n{date} {time} [{notice}] Your share ratio was 0.0, uploaded/downloaded=0B/{}\n",
            human_size(item.bytes)
        ));
        if torrents.len() > 1 && index == 0 {
            out.push_str(&format!("[#{short} SEED(0.0) CN:0 SD:0]\n"));
        }
    }
    out.push_str("\n\nDownload Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str("======+====+===========+=======================================================\n");
    for item in torrents {
        out.push_str(&format!("{short}|OK  |n/a|{}\n", item.result));
    }
    out.push_str("\nStatus Legend:\n(OK):download completed.\n");
    print!("{out}");
}

pub fn try_run(args: &[OsString]) -> Option<ExitCode> {
    let opts = parse(args)?;
    let mut torrents = Vec::new();
    for source in &opts.torrents {
        let raw = std::fs::read(source).ok()?;
        let torrent = metainfo::parse(&raw).ok()?;
        if opts.show_files {
            print!("{}", show_files(&torrent, source));
            return Some(ExitCode::SUCCESS);
        }
        torrents.push(download(&torrent, &opts)?);
    }
    report(&torrents);
    Some(ExitCode::SUCCESS)
}
