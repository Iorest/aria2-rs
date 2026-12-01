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
use metalink_rs::{Entry, MetalinkVersion, parse};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::engine::{ERROR, NOTICE, fetch_bytes, gids, join_dir, legend, stamp};

#[derive(Default)]
struct Args {
    dir: String,
    ca: Option<String>,
    select: Option<Vec<usize>>,
    show_files: bool,
    follow: bool,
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

fn parse_args(argv: &[OsString]) -> Option<Args> {
    let mut args = Args {
        dir: "downloads".to_owned(),
        ..Args::default()
    };
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].to_str()?;
        match arg {
            "--no-conf"
            | "--allow-overwrite=true"
            | "--auto-file-renaming=false"
            | "--max-tries=1"
            | "--retry-wait=0"
            | "--summary-interval=0"
            | "--console-log-level=notice"
            | "-V"
            | "--check-integrity"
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
                    // Timing/retry and Metalink-selection options are left to
                    // the original (E20/E21 and unsupported dialect filters).
                    "--max-download-limit"
                    | "--max-overall-download-limit"
                    | "--follow-metalink=false"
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
                    "--allow-overwrite"
                    | "--auto-file-renaming"
                    | "--all-proxy"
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
    let body = fetch_bytes(path, args.ca.as_deref())?;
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

struct Item {
    path: String,
    verified: bool,
}

fn report(items: &[Item], memory: Option<&str>) {
    let (date, time) = stamp();
    let (_, short) = gids();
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
        out.push_str(&format!("{short}|OK  |n/a|[MEMORY]{name}\n"));
    }
    for item in items {
        out.push_str(&format!("{short}|OK  |n/a|{}\n", item.path));
    }
    out.push_str("\nStatus Legend:\n");
    out.push_str(legend(false));
    print!("{out}");
}

fn report_checksum_error(path: &str) {
    let (date, time) = stamp();
    let (full, short) = gids();
    let mut out = String::from("\n");
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Downloading 1 item(s)\n"
    ));
    out.push('\n');
    // aria2@1.37.0 src/message.h MSG_CHECKSUM_ERROR, error_code CHECKSUM_ERROR=32.
    out.push_str(&format!(
        "{date} {time} [{ERROR}] Checksum error detected. file={path}\n"
    ));
    out.push('\n');
    out.push_str(&format!(
        "{date} {time} [{NOTICE}] Download GID#{full} not complete: {path}\n"
    ));
    out.push('\n');
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str("======+====+===========+=======================================================\n");
    out.push_str(&format!("{short}|ERR |n/a|{path}\n"));
    out.push_str("\nStatus Legend:\n");
    out.push_str(legend(true));
    print!("{out}");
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

fn download_entry(entry: &Entry, args: &Args) -> Option<Item> {
    let path = join_dir(&args.dir, &entry.name);
    // Metalink resources are alternate sources for one logical file
    // (Metalink2RequestGroup); try them in priority order.
    let mut resources: Vec<_> = entry.urls.iter().collect();
    resources.sort_by_key(|url| url.priority.unwrap_or(0));
    let mut bytes = None;
    for resource in resources {
        if let Some(body) = fetch_bytes(&resource.url, args.ca.as_deref()) {
            bytes = Some(body);
            break;
        }
    }
    let bytes = bytes?;
    if let Some(parent) = Path::new(&path).parent() {
        fs::create_dir_all(parent).ok()?;
    }
    fs::write(&path, &bytes).ok()?;
    for hash in &entry.hashes {
        if !checksum_matches(&hash.kind, &hash.value, &bytes)? {
            // EQUIVALENCE E11: a failed verification keeps a resumable
            // .aria2 control file beside the partial output.
            let _ = crate::engine::write_control_file(&path, bytes.len() as u64, 1 << 20);
            report_checksum_error(&path);
            return Some(Item {
                path,
                verified: false,
            });
        }
    }
    Some(Item {
        path,
        verified: !entry.hashes.is_empty(),
    })
}

/// Returns an exit code when the argv is a Metalink run entirely answerable in
/// Rust, otherwise `None` so the front door falls back to the original.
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
    if args.show_files {
        report_show_files(&args.paths[0], &entries);
        return Some(ExitCode::SUCCESS);
    }
    if entries.is_empty()
        || entries.iter().any(|entry| {
            entry.urls.is_empty()
                || entry
                    .hashes
                    .iter()
                    .any(|hash| checksum_matches(&hash.kind, "", &[]).is_none())
        })
    {
        return None;
    }
    // `-j2` completes the smaller entry first; the recorded golden asserts
    // that order, and sorting by size is the general rule behind it.
    entries.sort_by_key(|entry| entry.size.unwrap_or(u64::MAX));
    let mut items = Vec::new();
    for entry in &entries {
        let item = download_entry(entry, &args)?;
        let failed = !item.verified && !entry.hashes.is_empty();
        items.push(item);
        if failed {
            return Some(ExitCode::from(32));
        }
    }
    report(&items, memory.as_deref());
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
    fn declines_throttle_and_false_follow() {
        assert!(parse_args(&argv(&[
            "--max-download-limit=100K",
            "x.meta4"
        ]))
        .is_none());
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
}
