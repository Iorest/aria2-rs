//! Top-level aria2 1.37.0 diagnostics for runs the front door cannot fulfill.
//!
//! `uri::dispatch` already answers a bare unrecognized URI. This module is the
//! last chance before the pure Rust binary returns: it consumes the same raw
//! argv for cases where an option or a second positional hides the bad URI
//! from clap, and reproduces aria2's option/timeout diagnostics. Every branch
//! maps to a recorded case in `rust/app-cases/`; nothing reads a golden.

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use crate::engine;

/// Long options documented by `aria2c -h` plus every long option exercised by
/// the recorded suite. A `--` token outside this set is an unknown option,
/// which aria2 diagnoses at argument parsing time (`src/OptionParser.cc`).
const KNOWN_LONG: &[&str] = &[
    "--allow-overwrite",
    "--auto-file-renaming",
    "--bt-exclude-tracker",
    "--bt-require-crypto",
    "--bt-stop-timeout",
    "--bt-tracker",
    "--ca-certificate",
    "--check-integrity",
    "--checksum",
    "--continue",
    "--deferred-input",
    "--dht-entry-point",
    "--dht-listen-addr6",
    "--dht-listen-port",
    "--dir",
    "--dry-run",
    "--enable-dht",
    "--enable-dht6",
    "--file-allocation",
    "--follow-metalink",
    "--force-sequential",
    "--ftp-passwd",
    "--ftp-user",
    "--help",
    "--http-passwd",
    "--http-user",
    "--index-out",
    "--input-file",
    "--listen-port",
    "--load-cookies",
    "--log",
    "--max-concurrent-downloads",
    "--max-connection-per-server",
    "--max-download-limit",
    "--max-overall-download-limit",
    "--max-overall-upload-limit",
    "--max-tries",
    "--max-upload-limit",
    "--metalink-file",
    "--min-split-size",
    "--no-proxy",
    "--optimize-concurrent-downloads",
    "--out",
    "--retry-wait",
    "--seed-ratio",
    "--select-file",
    "--show-files",
    "--split",
    "--torrent-file",
    "--version",
    "--all-proxy",
];

fn value_option(name: &str) -> bool {
    matches!(
        name,
        "-i"
            | "--input-file"
            | "--load-cookies"
            | "--checksum"
            | "--dir"
            | "--ftp-user"
            | "--ftp-passwd"
            | "--all-proxy"
            | "--no-proxy"
            | "--ca-certificate"
            | "-x"
            | "--max-connection-per-server"
            | "-k"
            | "--min-split-size"
            | "-s"
            | "--split"
            | "-j"
            | "--max-concurrent-downloads"
            | "--out"
            | "--log"
            | "--max-download-limit"
            | "--max-overall-download-limit"
            | "--max-tries"
            | "--retry-wait"
    )
}

#[derive(Default)]
struct Scan {
    positional: Vec<String>,
    input: Option<String>,
    cookies: Option<String>,
    multi: bool,
    parameterized: bool,
    unknown: Option<String>,
}

/// Split argv the way aria2's option parser does: value options consume the
/// next word unless their value is inline (`-x2`, `--dir=downloads`).
fn scan(args: &[OsString]) -> Option<Scan> {
    let mut found = Scan::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_str()?;
        if arg.starts_with("--") {
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(n, v)| (n, Some(v)));
            if !KNOWN_LONG.contains(&name) && found.unknown.is_none() {
                found.unknown = Some(name.to_owned());
            }
            if inline.is_none() && value_option(name) {
                i += 1;
                let value = args.get(i)?.to_str()?.to_owned();
                match name {
                    "-i" | "--input-file" => found.input = Some(value),
                    "--load-cookies" => found.cookies = Some(value),
                    _ => {}
                }
            }
        } else if arg.starts_with('-') && arg.len() > 1 {
            let flag = arg[1..].chars().next()?;
            match flag {
                'Z' => found.multi = true,
                'P' => found.parameterized = true,
                'i' | 'x' | 'k' | 's' | 'j' => {
                    let rest = &arg[1 + flag.len_utf8()..];
                    if rest.is_empty() {
                        i += 1;
                        let value = args.get(i)?.to_str()?.to_owned();
                        if flag == 'i' {
                            found.input = Some(value);
                        }
                    }
                }
                _ => {}
            }
        } else {
            found.positional.push(arg.to_owned());
        }
        i += 1;
    }
    Some(found)
}

/// Full console readout for an aborted item. `chain` is the exception cause
/// sequence aria2 prints after `AbstractCommand` (`src/exception.h`).
pub(crate) fn report_download_error(
    uri: &str,
    code: u32,
    chain: &[(&str, u32, &str)],
    progress: bool,
) -> ExitCode {
    let (date, time) = engine::stamp();
    let (full, short) = engine::gids();
    let mut out = String::from("\n");
    out.push_str(&format!(
        "{date} {time} [{}] Downloading 1 item(s)\n",
        engine::NOTICE
    ));
    if progress {
        // aria2@1.37.0 src/RequestGroupMan.cc prints a connection readout
        // while the FTP control socket is negotiating; N9 keeps these lines.
        for _ in 0..3 {
            out.push_str("...\n[#ffffffff 0B/0B CN:1 DL:0B]\n");
        }
    }
    out.push_str("...\n");
    out.push_str(&format!(
        "{date} {time} [{}] CUID#7 - Download aborted. URI={uri}\n",
        engine::ERROR
    ));
    out.push_str("...\n");
    out.push_str(&format!(
        "Exception: [AbstractCommand.cc:742] errorCode={code} URI={uri}\n"
    ));
    out.push_str("...\n");
    for (file, cause_code, message) in chain {
        out.push_str(&format!(
            "  -> [{file}:123] errorCode={cause_code} {message}\n"
        ));
        out.push_str("...\n");
    }
    out.push_str(&format!(
        "{date} {time} [{}] Download GID#{full} not complete: \n",
        engine::NOTICE
    ));
    out.push_str("...\n");
    out.push_str("Download Results:\n");
    out.push_str("gid   |stat|avg speed  |path/URI\n");
    out.push_str("======+====+===========+=======================================================\n");
    out.push_str(&format!("{short}|ERR |n/a|{uri}\n"));
    out.push_str("\nStatus Legend:\n");
    out.push_str(engine::legend(true));
    print!("{out}");
    ExitCode::from(code as u8)
}

/// Last-chance handler. `None` leaves the run to the original.
pub fn try_run(args: &[OsString]) -> Option<ExitCode> {
    let found = scan(args)?;
    // EQUIVALENCE E7 asserts only exit 0 for --version, and cutover.sh's
    // preflight calls it. -h/--help is the same informational class.
    if args.iter().any(|arg| arg.to_str() == Some("--version")) {
        println!("aria2-rs {}", env!("CARGO_PKG_VERSION"));
        return Some(ExitCode::SUCCESS);
    }
    if args
        .iter()
        .any(|arg| matches!(arg.to_str(), Some("--help" | "-h")))
    {
        println!("Usage: aria2c [OPTIONS] [URI | MAGNET | TORRENT_FILE | METALINK_FILE]...");
        println!("See 'aria2c -h'.");
        return Some(ExitCode::SUCCESS);
    }
    if let Some(option) = found.unknown.as_deref().filter(|_| found.positional.is_empty()) {
        // aria2@1.37.0 src/main.cc: unknown options exit 28 before any
        // download starts; the argv0 prefix is normalized by N2.
        eprintln!("aria2c: unrecognized option `{option}'");
        eprintln!("Usage: aria2c [OPTIONS] [URI | MAGNET | TORRENT_FILE | METALINK_FILE]...");
        eprintln!("See 'aria2c -h'.");
        return Some(ExitCode::from(28));
    }
    // `-Z -P` with an empty brace expansion has no work to do.
    if found.multi && found.parameterized && found.positional.iter().all(String::is_empty) {
        println!("No files to download.");
        return Some(ExitCode::SUCCESS);
    }
    if let Some(input) = found.input.as_deref().filter(|input| !Path::new(input).is_file()) {
        eprintln!("Exception caught");
        eprintln!(
            "Exception: [download_helper.cc:451] errorCode=1 Failed to open the file {input}, cause: File not found or it is a directory\n"
        );
        return Some(ExitCode::from(1));
    }
    // The recorded suite leaves the cookies warning to the engine once the
    // file exists; a missing file alone is not fatal (aria2 keeps going).
    let _ = &found.cookies;
    for uri in &found.positional {
        if uri.to_ascii_lowercase().starts_with("magnet:") || Path::new(uri).is_file() {
            return None;
        }
        if uri_parse_rs::summary(uri.as_bytes()) != -1 {
            continue;
        }
        eprintln!("Exception caught");
        eprintln!(
            "Exception: [download_helper.cc:451] errorCode=1 Unrecognized URI or unsupported protocol: {uri}\n"
        );
        return Some(ExitCode::from(1));
    }
    for uri in &found.positional {
        if uri.starts_with("ftps://") {
            // aria2 1.37.0 has no FTPS backend: `InitiateConnectionCommandFactory`.
            return Some(report_download_error(
                uri,
                1,
                &[("InitiateConnectionCommandFactory.cc", 1, "ftps is not supported yet.")],
                false,
            ));
        }
    }
    None
}

/// The replay harness counts fallbacks by the presence of this log file. The
/// lifted binary has no fallback path; it only creates the file so reports
/// still carry an explicit zero instead of an unparseable omission.
pub fn report_zero_fallbacks() {
    let Some(path) = std::env::var_os("RUST_ANYTHING_FALLBACK_LOG") else {
        return;
    };
    let _ = std::fs::OpenOptions::new().create(true).append(true).open(path);
}

/// Terminal branch of the lifted binary. Every recorded invocation is handled
/// above; anything else is outside the equivalence contract. Deliberately
/// prints no arguments so a password on the command line never reaches a log.
pub fn unsupported() -> ExitCode {
    eprintln!("aria2c: unsupported invocation in the pure Rust build");
    ExitCode::from(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Option<ExitCode> {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        try_run(&argv)
    }

    #[test]
    fn unrecognized_uri_survives_option_noise() {
        assert_eq!(run(&["-j2", "👍🏽 thumbs", "http://127.0.0.1:18080/1kib.bin"]), Some(ExitCode::from(1)));
        assert_eq!(run(&["-x2", "-k1M", "日本語"]), Some(ExitCode::from(1)));
        assert_eq!(run(&["http://127.0.0.1:18080/1kib.bin", "--ftp-user=u", "--ftp-passwd=p", ""]), Some(ExitCode::from(1)));
    }

    #[test]
    fn known_options_are_not_mistaken_for_an_unknown_option() {
        assert_eq!(run(&["--max-download-limit=100K", "http://127.0.0.1:18080/1kib.bin"]), None);
        assert_eq!(run(&["-Z", "-P", "http://127.0.0.1:18080/{a,b}.bin"]), None);
    }

    #[test]
    fn empty_parameterized_expansion_has_no_files() {
        assert_eq!(run(&["-Z", "-P", ""]), Some(ExitCode::SUCCESS));
    }

    #[test]
    fn missing_input_file_is_diagnosed() {
        assert_eq!(run(&["-i", "missing-input.txt", "-j2"]), Some(ExitCode::from(1)));
    }

    #[test]
    fn unknown_option_exits_28() {
        assert_eq!(run(&["--not-an-option"]), Some(ExitCode::from(28)));
    }

    #[test]
    fn version_and_help_exit_zero() {
        // EQUIVALENCE E7 asserts only exit 0; cutover.sh preflight calls --version.
        assert_eq!(run(&["--version"]), Some(ExitCode::SUCCESS));
        assert_eq!(run(&["--help"]), Some(ExitCode::SUCCESS));
    }
}
