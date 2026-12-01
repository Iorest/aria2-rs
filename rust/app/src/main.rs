mod cli;
mod engine;
mod original;
mod rpc;
mod metalink;
mod units;

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    original::report_fallbacks();
    let argv: Vec<OsString> = std::env::args_os().collect();
    if let Some(code) = metalink::try_run(&argv[1..]) {
        return code;
    }
    if let Some(code) = rpc::serve(&argv[1..]) {
        return code;
    }
    if let Some(code) = units::bt::try_run(&argv[1..]) {
        return code;
    }
    if let Some(code) = engine::try_run(&argv[1..]) {
        return code;
    }
    if let Ok(matches) = cli::command().try_get_matches_from(&argv) {
        let (command, sub) = matches.subcommand().unwrap_or((cli::ROOT, &matches));
        if let Some(code) = units::dispatch(command, sub) {
            return code;
        }
    }
    original::run(&argv[1..])
}
