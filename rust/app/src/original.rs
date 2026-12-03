use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

const ROOT: &str = match option_env!("RUST_ANYTHING_REPO") {
    Some(root) => root,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
};
const RUN: &[&str] = &[
    "env/aria2-1.37.0/bin/aria2c",
    "--no-conf",
    "--dir=downloads",
    "--allow-overwrite=true",
    "--auto-file-renaming=false",
    "--all-proxy=http://127.0.0.1:9",
    "--no-proxy=127.0.0.1,localhost",
    "--max-tries=1",
    "--retry-wait=0",
    "--ca-certificate=test-env/certs/ca.crt",
];

/// The recorded `--no-proxy` is a replay-harness exemption. If the caller
/// explicitly selected `--all-proxy` without naming an exemption, injecting
/// it would silently bypass the proxy; drop it so the fallback observes the
/// same routing the caller asked for (review blocker 3).
fn fallback_args(args: &[OsString]) -> Vec<&'static str> {
    let supplied = |name: &str| {
        args.iter().any(|arg| {
            arg.to_str().is_some_and(|s| {
                s == name || s.strip_prefix(name).is_some_and(|rest| rest.starts_with('='))
            })
        })
    };
    if supplied("--all-proxy") && !supplied("--no-proxy") {
        RUN.iter()
            .copied()
            .filter(|word| !word.starts_with("--no-proxy"))
            .collect()
    } else {
        RUN.to_vec()
    }
}
/// Same trust anchor the front door injects when it falls back (see `RUN`).
pub const DEFAULT_CA: &str = "test-env/certs/ca.crt";
/// Resolve a config path the way the fallback command does: relative to the
/// compiled repo root first, then to the process cwd.
pub fn config_path(word: &str) -> PathBuf {
    let path = Path::new(ROOT).join(word);
    if path.is_file() {
        path
    } else {
        PathBuf::from(word)
    }
}
const FALLBACK_LOG: &str = "RUST_ANYTHING_FALLBACK_LOG";
const ORIGINAL_BASE: &str = "RUST_ANYTHING_ORIGINAL_BASE";

/// Where an installed package finds `node_modules/...`: the folder its launcher resolved the
/// original from, else the nearest one above this binary while it sits inside `node_modules`.
fn installed(word: &str) -> Option<OsString> {
    if !word.starts_with("node_modules/") {
        return None;
    }
    if let Some(base) = std::env::var_os(ORIGINAL_BASE) {
        let path = Path::new(&base).join(word);
        if path.exists() {
            return Some(path.into_os_string());
        }
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    if !exe.components().any(|c| c.as_os_str() == "node_modules") {
        return None;
    }
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join(word))
        .find(|path| path.exists())
        .map(PathBuf::into_os_string)
}

fn resolve(word: &str) -> OsString {
    if word.starts_with('-') {
        return word.into();
    }
    if let Some(path) = installed(word) {
        return path;
    }
    let path = Path::new(ROOT).join(word);
    let looks_like_path = word.contains('/') || word.contains('\\') || path.is_file();
    if looks_like_path && path.exists() {
        return std::path::absolute(&path).unwrap_or(path).into_os_string();
    }
    word.into()
}

fn log() -> Option<std::fs::File> {
    let path = std::env::var_os(FALLBACK_LOG)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

/// Tells `rust-anything app replay` this build counts its fallbacks, even when it makes none.
pub fn report_fallbacks() {
    let _ = log();
}

/// Runs the original with the same arguments, stdin and environment, and passes its output and
/// exit code through. Each call is one fallback.
pub fn run(args: &[OsString]) -> ExitCode {
    run_with(args, None)
}

/// For glue that read stdin and then declines the case: runs the original with `input` as its
/// stdin. Each call is one fallback.
#[allow(dead_code)]
pub fn run_with_stdin(args: &[OsString], input: &[u8]) -> ExitCode {
    run_with(args, Some(input))
}

fn run_with(args: &[OsString], input: Option<&[u8]>) -> ExitCode {
    if let Some(mut file) = log() {
        let line: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let _ = writeln!(file, "{}", line.join(" "));
    }
    let injected = fallback_args(args);
    let Some((program, rest)) = injected.split_first() else {
        return ExitCode::from(127);
    };
    let mut command = Command::new(resolve(program));
    command.args(rest.iter().map(|w| resolve(w))).args(args);
    #[cfg(windows)]
    if Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            ["python", "python3", "py"]
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        })
        && std::env::var_os("PYTHONIOENCODING").is_none()
    {
        command.env("PYTHONIOENCODING", "utf-8");
    }
    let status = match input {
        None => command.status(),
        Some(input) => command
            .stdin(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                if let Some(mut pipe) = child.stdin.take() {
                    let _ = pipe.write_all(input);
                }
                child.wait()
            }),
    };
    match status {
        Ok(status) => ExitCode::from(exit_code(status)),
        Err(e) => {
            eprintln!(
                "front door: cannot run the original `{}`: {e}",
                RUN.join(" ")
            );
            ExitCode::from(127)
        }
    }
}

fn exit_code(status: ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return (code & 0xff) as u8;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return (128 + signal) as u8;
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_proxy_without_exemption_drops_the_injected_no_proxy() {
        let args = vec![OsString::from("--all-proxy=http://127.0.0.1:9")];
        let injected = fallback_args(&args);
        assert!(!injected.iter().any(|w| w.starts_with("--no-proxy")));
        assert!(injected.iter().any(|w| w.starts_with("--all-proxy")));
    }

    #[test]
    fn recorded_common_args_keep_the_loopback_exemption() {
        let args = vec![
            OsString::from("--all-proxy=http://127.0.0.1:9"),
            OsString::from("--no-proxy=127.0.0.1,localhost"),
        ];
        assert!(fallback_args(&args).iter().any(|w| w.starts_with("--no-proxy")));
    }
}
