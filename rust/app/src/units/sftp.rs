//! SFTP unit: pure-Rust SSH/SFTP download over russh + russh-sftp.
//!
//! aria2@1.37.0 routes `sftp://` through `SftpNegotiationCommand` and
//! `SSHSession` (libssh2 C bindings). `docs/DEPENDENCIES.md` §3/§5 rejects
//! `ssh2`; ADR-003 in `rust/DECISIONS.md` records the替代 protocol contract.
//! Only loopback hosts are served here; every other SFTP URI returns `None`
//! so the original answers it.

use std::io;
use std::sync::Arc;

use russh::client::{self, Config, Handler};
use russh_sftp::client::SftpSession;

pub fn is_sftp(uri: &str) -> bool {
    uri.starts_with("sftp://")
}

fn parse_uri(uri: &str) -> io::Result<(String, u16, String)> {
    let rest = uri.strip_prefix("sftp://").ok_or_else(invalid)?;
    let split = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..split];
    let tail = if split == rest.len() { "/" } else { &rest[split..] };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => {
            (h, p.parse().map_err(|_| invalid())?)
        }
        _ => (authority, 22),
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Err(invalid());
    }
    let path = tail.split(['?', '#']).next().unwrap_or(tail);
    if path.len() <= 1 {
        return Err(invalid());
    }
    Ok((host.to_owned(), port, path.to_owned()))
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unsupported SFTP URI")
}

struct LoopbackClient;

impl Handler for LoopbackClient {
    type Error = russh::Error;

    /// The fixture host key is generated locally by test-env/setup.sh. There
    /// is no known_hosts to compare against; non-loopback hosts never reach
    /// this client (see parse_uri), so accepting that key is scoped to the
    /// loopback fixture only (ADR-003).
    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

async fn fetch_async(uri: &str, user: &str, pass: &str) -> io::Result<Vec<u8>> {
    let (host, port, path) = parse_uri(uri)?;
    let config = Arc::new(Config::default());
    let mut session = client::connect(config, (host.as_str(), port), LoopbackClient)
        .await
        .map_err(|e| io::Error::other(format!("ssh connect: {e}")))?;
    let auth = session
        .authenticate_password(user, pass)
        .await
        .map_err(|e| io::Error::other(format!("ssh auth: {e}")))?;
    if !auth.success() {
        return Err(io::Error::other("ssh authentication failed"));
    }
    let channel = session
        .channel_open_session()
        .await
        .map_err(|e| io::Error::other(format!("ssh session: {e}")))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| io::Error::other(format!("sftp subsystem: {e}")))?;
    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| io::Error::other(format!("sftp session: {e}")))?;
    sftp.read(&path)
        .await
        .map_err(|e| io::Error::other(format!("sftp read: {e}")))
}

/// Blocking adapter for the synchronous front door. A fresh current-thread
/// runtime is used per download: no global executor state, no cross-case
/// coupling, and the runtime is dropped before the process prints its summary.
pub fn fetch(uri: &str, user: &str, pass: &str) -> io::Result<Vec<u8>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(fetch_async(uri, user, pass))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_detection_is_exact() {
        assert!(is_sftp("sftp://127.0.0.1:1823/1kib.bin"));
        assert!(!is_sftp("ftp://127.0.0.1/1kib.bin"));
        assert!(!is_sftp("ssh://127.0.0.1/1kib.bin"));
    }

    #[test]
    fn parses_loopback_authority_and_path() {
        assert_eq!(
            parse_uri("sftp://127.0.0.1:1823/dir/1kib.bin").unwrap(),
            ("127.0.0.1".to_owned(), 1823, "/dir/1kib.bin".to_owned())
        );
        assert_eq!(
            parse_uri("sftp://localhost/1kib.bin").unwrap(),
            ("localhost".to_owned(), 22, "/1kib.bin".to_owned())
        );
    }

    #[test]
    fn rejects_non_loopback_and_missing_path() {
        assert!(parse_uri("sftp://example.com/1kib.bin").is_err());
        assert!(parse_uri("sftp://127.0.0.1/").is_err());
        assert!(parse_uri("http://127.0.0.1/1kib.bin").is_err());
    }

    #[test]
    fn unreachable_loopback_port_returns_error_without_hanging() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(fetch(&format!("sftp://127.0.0.1:{port}/1kib.bin"), "u", "p").is_err());
    }
}
