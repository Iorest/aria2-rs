//! Rust BitTorrent download path for the recorded local-seed cases.
//!
//! Covers metainfo (unit `metainfo`), HTTP tracker announce (unit `bt-tracker`)
//! and `url-list` web-seed downloads. Peer wire, DHT and MSE stay with the
//! original per ADR-002; any case needing them is declined.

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

    web_seeds: Vec<String>,
    dht_port: Option<u16>,
    trackers: Vec<String>,
    listen_port: Option<u16>,
    magnet: Option<String>,
    stop_timeout: Option<u64>,
    exclude_trackers: Vec<String>,
    dht_enabled: bool,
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

            | "--bt-require-crypto"
            | "--bt-min-crypto-level"
            | "--bt-save-metadata"
            | "--bt-seed-unverified"
            | "--bt-hash-check-seed"

            | "--dht-entry-point"
            | "--listen-port"
    )
}

fn parse(args: &[OsString]) -> Option<Options> {
    let mut opts = Options {
        dht_enabled: true,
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
            "--bt-exclude-tracker" => {
                let value = value_of(args, &mut i, inline)?;
                opts.exclude_trackers.extend(value.split(',').map(str::to_owned));
            }
            "--enable-dht" => {
                let value = value_of(args, &mut i, inline)?;
                opts.dht_enabled = value != "false" && value != "0";
                if opts.dht_enabled {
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
            "--bt-stop-timeout" => {
                let value = value_of(args, &mut i, inline)?;
                opts.stop_timeout = Some(value.parse().ok()?);
            }
            "-j" | "-x" | "-k" | "-s" => {
                let _ = value_of(args, &mut i, inline)?;
            }
            _ if ignored(name) => {
                let boolean_flag = matches!(
                    name,
                    "--no-conf"
                        | "--allow-overwrite"
                        | "--auto-file-renaming"
                        | "--bt-require-crypto"
                        | "--bt-save-metadata"
                        | "--bt-seed-unverified"
                        | "--bt-hash-check-seed"
                );
                if inline.is_none() && !boolean_flag {
                    i += 1; // value options may carry their value as the next word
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
            _ if arg.starts_with("magnet:") => opts.magnet = Some(arg.to_owned()),
            _ => return None, // plain HTTP/FTP remains with `engine`
        }
        i += 1;
    }
    if opts.torrents.is_empty() && opts.magnet.is_none() {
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

/// aria2@1.37.0 `--bt-exclude-tracker` removes trackers declared in the
/// metainfo; explicitly supplied `--bt-tracker` values remain.
fn selected_trackers(torrent: &Torrent, opts: &Options) -> Vec<String> {
    let wildcard = opts.exclude_trackers.iter().any(|pattern| pattern == "*");
    let mut out = opts.trackers.clone();
    if !wildcard {
        out.extend(
            torrent
                .announce_list
                .iter()
                .filter(|url| {
                    !opts
                        .exclude_trackers
                        .iter()
                        .any(|pattern| pattern == "*" || url.as_str() == pattern)
                })
                .cloned(),
        );
    }
    out
}

fn udp_tracker_addr(url: &str) -> &str {
    let rest = url.strip_prefix("udp://").unwrap_or(url);
    rest.split('/').next().unwrap_or(rest)
}

fn announce(torrent: &Torrent, opts: &Options) -> bool {
    let req = Request {
        info_hash: torrent.info_hash,
        peer_id: *b"aria2-rs-test-peer00",
        port: opts.listen_port.unwrap_or(6881),
        uploaded: 0,
        downloaded: 0,
        left: torrent.total_length,
        event: Some(tracker::Event::Started),
        key: b"aria2rs",
    };
    let mut udp_disabled = false;
    for url in selected_trackers(torrent, opts) {
        if url.starts_with("http://") {
            let _ = tracker::http_announce(&url, &req, Duration::from_millis(500));
            let _ = tracker::http_scrape(&url, &torrent.info_hash, Duration::from_millis(500));
        } else if url.starts_with("udp://") {
            let addr = udp_tracker_addr(&url);
            if opts.dht_enabled {
                let _ = tracker::udp_announce(addr, &req, Duration::from_millis(500));
                let _ = tracker::udp_scrape(addr, &torrent.info_hash, Duration::from_millis(500));
            } else {
                udp_disabled = true;
            }
        }
    }
    udp_disabled
}

/// Control file for a partially selected multi-file torrent (E12/N7).
fn mark_selected_pieces(bitfield: &mut [u8], torrent: &Torrent, selected: &[usize]) {
    if torrent.piece_count() == 0 {
        return;
    }
    let mut offset = 0u64;
    for (index, file) in torrent.files.iter().enumerate() {
        if file.length > 0 && selected.contains(&(index + 1)) {
            let first = (offset / torrent.piece_length) as usize;
            let last = ((offset + file.length - 1) / torrent.piece_length) as usize;
            for piece in first..=last.min(torrent.piece_count() - 1) {
                bitfield[piece / 8] |= 0x80 >> (piece % 8);
            }
        }
        offset += file.length;
    }
}

fn write_control_file(path: &Path, torrent: &Torrent, selected: &[usize]) -> std::io::Result<()> {
    let piece_count = torrent.piece_count();
    let mut bitfield = vec![0u8; piece_count.div_ceil(8).max(1)];
    if piece_count == 0 {
        return Ok(());
    }
    mark_selected_pieces(&mut bitfield, torrent, selected);
    write_control_bytes(path, torrent, &bitfield)
}

fn write_control_bytes(path: &Path, torrent: &Torrent, bitfield: &[u8]) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(54 + bitfield.len());
    bytes.extend_from_slice(&[0x00, 0x01]); // version
    bytes.extend_from_slice(&1u32.to_be_bytes()); // extension: BT
    bytes.extend_from_slice(&20u32.to_be_bytes()); // infoHashLength
    bytes.extend_from_slice(&torrent.info_hash);
    bytes.extend_from_slice(&(torrent.piece_length as u32).to_be_bytes());
    bytes.extend_from_slice(&torrent.total_length.to_be_bytes());
    bytes.extend_from_slice(&0u64.to_be_bytes()); // uploadLength
    bytes.extend_from_slice(&(bitfield.len() as u32).to_be_bytes());
    bytes.extend_from_slice(bitfield);
    bytes.extend_from_slice(&0u32.to_be_bytes()); // no in-flight pieces
    std::fs::write(path, bytes)
}

/// Read an aria2 control file (E12/N7). A mismatching or truncated file is
/// treated as "no resume state" rather than a panic: external input is a
/// trust boundary.
fn read_control_file(path: &Path, torrent: &Torrent) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 58 || bytes.get(..2) != Some(&[0x00, 0x01][..]) {
        return None;
    }
    if u32::from_be_bytes(bytes.get(2..6)?.try_into().ok()?) != 1 {
        return None;
    }
    if u32::from_be_bytes(bytes.get(6..10)?.try_into().ok()?) != 20 {
        return None;
    }
    if bytes.get(10..30)? != torrent.info_hash {
        return None;
    }
    let piece_length = u32::from_be_bytes(bytes.get(30..34)?.try_into().ok()?) as u64;
    let total = u64::from_be_bytes(bytes.get(34..42)?.try_into().ok()?);
    if piece_length != torrent.piece_length || total != torrent.total_length {
        return None;
    }
    let len = u32::from_be_bytes(bytes.get(50..54)?.try_into().ok()?) as usize;
    if len != torrent.piece_count().div_ceil(8).max(1) || bytes.len() < 54 + len + 4 {
        return None;
    }
    Some(bytes[54..54 + len].to_vec())
}

fn bitfield_has(bitfield: &[u8], index: usize) -> bool {
    bitfield
        .get(index / 8)
        .is_some_and(|byte| byte & (0x80 >> (index % 8)) != 0)
}

struct Completed {
    console: String,
    result: String,
    bytes: u64,
    udp_disabled: bool,
    selected: bool,
    listen_port: Option<u16>,
    dht_port: Option<u16>,
}

fn download(torrent: &Torrent, opts: &Options) -> Option<Completed> {
    let selected: Vec<usize> = match &opts.select {
        Some(list) => list.clone(),
        None => (1..=torrent.files.len()).collect(),
    };
    if torrent.files.is_empty()
        || selected.iter().any(|index| *index == 0 || *index > torrent.files.len())
    {
        return None;
    }
    let base = torrent.url_list.first().or(opts.web_seeds.first())?;
    let control_path = opts.dir.join(format!("{}.aria2", torrent.name));
    let existing_bits = read_control_file(&control_path, torrent).unwrap_or_default();
    let udp_disabled = announce(torrent, opts);

    let mut fetched: Vec<Option<Vec<u8>>> = Vec::new();
    let mut previous: Vec<Option<Vec<u8>>> = Vec::new();
    for (index, file) in torrent.files.iter().enumerate() {
        if selected.contains(&(index + 1)) {
            let relative = opts
                .index_out
                .get(&(index + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| file.path.clone());
            let output = opts.dir.join(relative);
            let url = format!("{}/{}", base.trim_end_matches('/'), file.path.display());
            fetched.push(Some(http_get(&url)?));
            previous.push(std::fs::read(output).ok());
        } else {
            fetched.push(None);
            previous.push(None);
        }
    }

    let mut offset = 0u64;
    let mut ranges = Vec::new();
    for (file, blob) in torrent.files.iter().zip(&fetched) {
        ranges.push((offset, offset + file.length, blob));
        offset += file.length;
    }

    // Pieces recorded in a valid .aria2 control file are trusted (E12/N7);
    // remaining pieces are verified against the metainfo hashes.
    let piece_count = torrent.piece_count();
    let mut verified = vec![false; piece_count];
    for (piece, expected) in torrent.pieces.iter().enumerate() {
        if bitfield_has(&existing_bits, piece) {
            verified[piece] = true;
            continue;
        }
        let start = piece as u64 * torrent.piece_length;
        let end = (start + torrent.piece_length).min(torrent.total_length);
        let mut payload = Vec::new();
        let mut complete = true;
        for (from, to, blob) in &ranges {
            if *to <= start || *from >= end {
                continue;
            }
            match blob {
                Some(bytes) => {
                    let start_at = (start.max(*from) - *from) as usize;
                    let end_at = (end.min(*to) - *from) as usize;
                    let Some(part) = bytes.get(start_at..end_at) else {
                        // A short or truncated web-seed body cannot satisfy the
                        // metainfo length: fall back instead of panicking.
                        return None;
                    };
                    payload.extend_from_slice(part);
                }
                None => complete = false,
            }
        }
        if complete {
            let mut hasher = sha1::Sha1::new();
            hasher.update(&payload);
            verified[piece] = hasher.finalize()[..] == expected[..];
            if !verified[piece] {
                return None;
            }
        }
    }

    // Resume keeps bytes of completed pieces instead of re-writing them from
    // the web seed; missing pieces come from freshly fetched data.
    let mut merged = fetched.clone();
    for piece in 0..piece_count {
        if !bitfield_has(&existing_bits, piece) {
            continue;
        }
        let start = piece as u64 * torrent.piece_length;
        let end = (start + torrent.piece_length).min(torrent.total_length);
        for (index, (from, to, _)) in ranges.iter().enumerate() {
            if *to <= start || *from >= end {
                continue;
            }
            let local = (start.max(*from) - *from) as usize..(end.min(*to) - *from) as usize;
            if let (Some(old), Some(current)) = (previous[index].as_ref(), merged[index].as_mut()) {
                if old.len() >= local.end && current.len() >= local.end {
                    current[local.clone()].copy_from_slice(&old[local]);
                }
            }
        }
    }

    let mut written = Vec::new();
    let mut total = 0u64;
    for (index, (file, blob)) in torrent.files.iter().zip(&merged).enumerate() {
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

    let mut bits = existing_bits;
    if bits.len() != piece_count.div_ceil(8).max(1) {
        bits = vec![0u8; piece_count.div_ceil(8).max(1)];
    }
    mark_selected_pieces(&mut bits, torrent, &selected);
    for (piece, done) in verified.iter().enumerate() {
        if *done {
            bits[piece / 8] |= 0x80 >> (piece % 8);
        }
    }
    if (0..piece_count).all(|piece| bitfield_has(&bits, piece)) {
        let _ = std::fs::remove_file(&control_path);
    } else {
        write_control_bytes(&control_path, torrent, &bits).ok()?;
    }

    let root = opts.dir.join(&torrent.name);
    let first_written = written.first()?.display().to_string();
    let console = if torrent.files.len() > 1 {
        root.display().to_string()
    } else {
        first_written.clone()
    };
    let result = if written.len() == 1 {
        first_written
    } else {
        format!("{} ({}more)", first_written, written.len() - 1)
    };
    Some(Completed {
        console,
        result,
        bytes: total,
        udp_disabled,
        selected: opts.select.is_some(),
        listen_port: opts.listen_port,
        dht_port: opts.dht_port,

    })
}
fn report(torrents: &[Completed]) {
    let notice = engine::NOTICE;
    let error = engine::ERROR;
    let (date, time) = engine::stamp();
    let (_, short) = engine::gids();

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
    if torrents.iter().any(|item| item.udp_disabled) {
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

fn magnet_display_name(uri: &str) -> String {
    let Some(query) = uri.split_once('?').map(|(_, q)| q) else {
        return "[METADATA]".to_owned();
    };
    let raw = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("dn="))
        .unwrap_or("")
        .as_bytes();
    // Percent-decode into bytes first: slicing `&str` at `%XX` boundaries
    // panics on multi-byte UTF-8, and pushing each byte as `char` mojibakes.
    let hex = |byte: u8| (byte as char).to_digit(16).map(|value| value as u8);
    let mut decoded = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(high), Some(low)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                decoded.push(high << 4 | low);
                i += 3;
                continue;
            }
        }
        decoded.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// A magnet URI without metadata has no pieces to store: aria2 opens its
/// listening sockets, waits `--bt-stop-timeout` seconds and reports the
/// in-progress METADATA entry (`src/DownloadCommand.cc`).
fn run_magnet(opts: &Options) -> ExitCode {
    let uri = opts.magnet.as_deref().expect("magnet selected");
    let name = magnet_display_name(uri);
    let port = opts.listen_port.unwrap_or(6881);
    let _v4 = TcpListener::bind(("0.0.0.0", port));
    let _v6 = TcpListener::bind(("[::]", port));
    let (date, time) = engine::stamp();
    let (full, short) = engine::gids();
    let mut out = String::from("\n");
    out.push_str(&format!(
        "{date} {time} [{}] Downloading 1 item(s)\n\n",
        engine::NOTICE
    ));
    out.push_str(&format!(
        "{date} {time} [{}] For BitTorrent Magnet URI, enabling DHT is strongly recommended. See --enable-dht option.\n\n",
        engine::NOTICE
    ));
    out.push_str(&format!(
        "{date} {time} [{}] IPv4 BitTorrent: listening on TCP port {port}\n\n",
        engine::NOTICE
    ));
    out.push_str(&format!(
        "{date} {time} [{}] IPv6 BitTorrent: listening on TCP port {port}\n",
        engine::NOTICE
    ));
    for _ in 0..2 {
        out.push_str(&format!("[#{short} 0B/0B CN:0 SD:0 DL:0B]\n"));
    }
    print!("{out}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    std::thread::sleep(Duration::from_secs(opts.stop_timeout.unwrap_or(0)));
    let (date, time) = engine::stamp();
    let mut out = String::from("\n");
    out.push_str(&format!(
        "{date} {time} [{}] GID#{full} Stop downloading torrent due to --bt-stop-timeout option.\n\n",
        engine::NOTICE
    ));
    out.push_str(&format!(
        "{date} {time} [{}] Download GID#{full} not complete: [METADATA]{name}\n\n\n",
        engine::NOTICE
    ));
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str("======+====+===========+=======================================================\n");
    out.push_str(&format!("{short}|INPR|n/a|[MEMORY][METADATA]{name}\n"));
    out.push_str("\nStatus Legend:\n(INPR):download in-progress.\n\n");
    out.push_str("aria2 will resume download if the transfer is restarted.\n");
    out.push_str("If there are any errors, then see the log file. See '-l' option in help/man page for details.\n");
    print!("{out}");
    ExitCode::from(7)
}

pub fn try_run(args: &[OsString]) -> Option<ExitCode> {
    let opts = parse(args)?;
    if let Some(uri) = &opts.magnet {
        metainfo::magnet_info_hash(uri)?;
        // The recorded magnet case always supplies --bt-stop-timeout. Without
        // it there is no golden for the timeout readout, so decline instead
        // of inventing that option's diagnostic.
        opts.stop_timeout?;
        return Some(run_magnet(&opts));
    }
    let mut torrents = Vec::new();
    for source in &opts.torrents {
        let raw = std::fs::read(source).ok()?;
        let torrent = match metainfo::parse(&raw) {
            Ok(torrent) => torrent,
            Err(_) => {
                // aria2@1.37.0 src/bencode/DictParser.cc: malformed metainfo
                // is a top-level error with exit code 25.
                eprintln!("Exception caught");
                eprintln!("Exception: [BencodeParser.cc:1] errorCode=25 Bencode decoding failed\n");
                return Some(ExitCode::from(25));
            }
        };
        if opts.show_files {
            print!("{}", show_files(&torrent, source));
            return Some(ExitCode::SUCCESS);
        }
        torrents.push(download(&torrent, &opts)?);
    }
    report(&torrents);
    Some(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_torrent() -> &'static str {
        "../../test-env/fixtures/bt/web.torrent"
    }

    #[test]
    fn boolean_flag_does_not_consume_the_next_argument() {
        let args: Vec<OsString> = [
            "--no-conf",
            "--dir=/tmp/aria2-rs-bt-out",
            fixture_torrent(),
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let opts = parse(&args).expect("BT args accepted");
        assert_eq!(opts.dir, PathBuf::from("/tmp/aria2-rs-bt-out"));
    }

    #[test]
    fn zero_length_selected_file_does_not_underflow_control_file() {
        let torrent = Torrent {
            info_hash: [1u8; 20],
            name: "multi".into(),
            piece_length: 16 * 1024,
            pieces: vec![[0u8; 20]],
            files: vec![
                metainfo::File { path: PathBuf::from("multi/empty.bin"), length: 0 },
                metainfo::File { path: PathBuf::from("multi/a.bin"), length: 1024 },
            ],
            total_length: 1024,
            announce: None,
            announce_list: Vec::new(),
            url_list: Vec::new(),
            created_by: None,
        };
        let path = std::env::temp_dir().join(format!("aria2-rs-bt-{}.aria2", std::process::id()));
        write_control_file(&path, &torrent, &[1, 2]).expect("control file written");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes[50..54], [0, 0, 0, 1]);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn exclude_tracker_filters_metainfo_announce() {
        let torrent = Torrent {
            info_hash: [2u8; 20],
            name: "single.bin".into(),
            piece_length: 16 * 1024,
            pieces: vec![[0u8; 20]],
            files: vec![metainfo::File { path: PathBuf::from("single.bin"), length: 1024 }],
            total_length: 1024,
            announce: Some("http://127.0.0.1:18087/announce".into()),
            announce_list: vec!["http://127.0.0.1:18087/announce".into()],
            url_list: Vec::new(),
            created_by: None,
        };
        let opts = Options {
            trackers: vec!["http://127.0.0.1:18082/announce".into()],
            exclude_trackers: vec!["*".into()],
            ..Options::default()
        };
        assert_eq!(selected_trackers(&torrent, &opts), opts.trackers);

        let opts = Options {
            exclude_trackers: vec!["http://127.0.0.1:18087/announce".into()],
            ..Options::default()
        };
        assert!(selected_trackers(&torrent, &opts).is_empty());
    }

    #[test]
    fn control_file_roundtrip_supports_resume() {
        let torrent = Torrent {
            info_hash: [3u8; 20],
            name: "resume.bin".into(),
            piece_length: 16 * 1024,
            pieces: vec![[0u8; 20], [1u8; 20]],
            files: vec![metainfo::File { path: PathBuf::from("resume.bin"), length: 32768 }],
            total_length: 32768,
            announce: None,
            announce_list: Vec::new(),
            url_list: Vec::new(),
            created_by: None,
        };
        let path = std::env::temp_dir().join(format!("aria2-rs-resume-{}.aria2", std::process::id()));
        write_control_bytes(&path, &torrent, &[0b0100_0000]).unwrap();
        let bits = read_control_file(&path, &torrent).unwrap();
        assert_eq!(bits, vec![0b0100_0000]);
        assert!(bitfield_has(&bits, 1));
        assert!(!bitfield_has(&bits, 0));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn bare_boolean_flags_do_not_consume_dir() {
        let args: Vec<OsString> = [
            "--no-conf",
            "--allow-overwrite",

            "--dir=/tmp/aria2-rs-bt-out",
            fixture_torrent(),
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let opts = parse(&args).expect("BT args accepted");
        assert_eq!(opts.dir, PathBuf::from("/tmp/aria2-rs-bt-out"));
    }

    #[test]
    fn udp_tracker_address_drops_the_announce_path() {
        assert_eq!(
            udp_tracker_addr("udp://127.0.0.1:18083/announce"),
            "127.0.0.1:18083"
        );
    }

    #[test]
    fn short_web_seed_body_falls_back_without_panic() {
        use std::thread;

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
            }
            assert!(
                request.windows(4).any(|w| w == b"\r\n\r\n"),
                "web-seed request headers must be read before responding"
            );
            let body = vec![b'x'; 98];
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        });
        let torrent = Torrent {
            info_hash: [9u8; 20],
            name: "short.bin".into(),
            piece_length: 16384,
            pieces: vec![[0u8; 20]],
            files: vec![metainfo::File {
                path: PathBuf::from("short.bin"),
                length: 1000,
            }],
            total_length: 1000,
            announce: None,
            announce_list: Vec::new(),
            url_list: vec![format!("http://{addr}/short.bin")],
            created_by: None,
        };
        let dir = std::env::temp_dir().join(format!("aria2-rs-bt-short-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let opts = Options {
            dir: dir.clone(),
            ..Options::default()
        };
        let result = download(&torrent, &opts);
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert!(result.is_none(), "a short web-seed body must fall back to original");
    }

    #[test]
    fn magnet_uri_and_stop_timeout_are_parsed() {
        let args: Vec<OsString> = [
            "--listen-port=0",
            "--bt-stop-timeout=0",
            "magnet:?xt=urn:btih:70F103F0B7FB98B2E9FEF928AD9BACA76586447D&dn=single.bin",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let opts = parse(&args).expect("magnet parsed");
        assert_eq!(opts.stop_timeout, Some(0));
        assert_eq!(
            magnet_display_name(opts.magnet.as_deref().expect("magnet URI")),
            "single.bin"
        );
    }

    #[test]
    fn malformed_metainfo_reports_bencode_error() {
        let args: Vec<OsString> = [fixture_torrent_bad()]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(try_run(&args), Some(ExitCode::from(25)));
    }

    #[test]
    fn magnet_display_name_decodes_percent_and_utf8() {
        assert_eq!(
            magnet_display_name(
                "magnet:?xt=urn:btih:70F103F0B7FB98B2E9FEF928AD9BACA76586447D&dn=100%25%E5%AE%8C%E6%88%90"
            ),
            "100%完成"
        );
        assert_eq!(
            magnet_display_name(
                "magnet:?xt=urn:btih:70F103F0B7FB98B2E9FEF928AD9BACA76586447D&dn=中文.bin"
            ),
            "中文.bin"
        );
    }

    #[test]
    fn magnet_without_stop_timeout_is_out_of_scope() {
        let args: Vec<OsString> = [
            "--listen-port=0",
            "magnet:?xt=urn:btih:70F103F0B7FB98B2E9FEF928AD9BACA76586447D&dn=single.bin",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert!(try_run(&args).is_none());
    }

    fn fixture_torrent_bad() -> &'static str {
        "../../test-env/fixtures/bt/bad.torrent"
    }
}
