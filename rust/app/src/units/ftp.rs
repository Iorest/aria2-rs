//! Hand-written FTP control/data client for the recorded loopback fixtures.
//!
//! aria2@1.37.0 drives FTP as two commands: `FtpNegotiationCommand` (USER/PASS,
//! CWD, TYPE, PASV/EPSV, SIZE, REST) then `FtpDownloadCommand` (RETR on a
//! directly connected passive socket). This unit mirrors that split: the data
//! bytes travel on their own socket and are never buffered through the control
//! connection. `suppaftp` is deliberately *not* a runtime dependency — its
//! control-channel API does not expose the direct data socket the engine needs
//! (`docs/DEPENDENCIES.md` §3, FTP row).
//!
//! No fixture, golden or case name is read here: all inputs come from the URI,
//! the two option values and an optional byte range.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

pub fn is_ftp(uri: &str) -> bool {
    uri.starts_with("ftp://")
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unsupported FTP URI")
}

/// `ftp://host[:port]/dir/name` → (host, port, dir, name).
fn parse_uri(uri: &str) -> io::Result<(String, u16, String, String)> {
    let rest = uri.strip_prefix("ftp://").ok_or_else(invalid)?;
    let split = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..split];
    let tail = if split == rest.len() { "/" } else { &rest[split..] };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => {
            (h, p.parse().map_err(|_| invalid())?)
        }
        _ => (authority, 21),
    };
    if host.is_empty() {
        return Err(invalid());
    }
    let path = tail.split(['?', '#']).next().unwrap_or(tail);
    let (dir, name) = path.rsplit_once('/').ok_or_else(invalid)?;
    if name.is_empty() {
        return Err(invalid());
    }
    Ok((
        host.to_owned(),
        port,
        dir.trim_start_matches('/').to_owned(),
        name.to_owned(),
    ))
}

/// PASV payload: `227 Entering Passive Mode (h1,h2,h3,h4,p1,p2)`.
fn parse_pasv(reply: &str) -> io::Result<u16> {
    let start = reply.find('(').ok_or_else(invalid)?;
    let end = reply[start + 1..].find(')').ok_or_else(invalid)? + start + 1;
    let fields: Vec<u32> = reply[start + 1..end]
        .split(',')
        .map(|f| f.trim().parse::<u32>().map_err(|_| invalid()))
        .collect::<io::Result<_>>()?;
    // Each PASV field is a single octet; compute in u32 so a malformed reply
    // cannot overflow u16 and panic in debug builds (review blocker 3).
    match fields.as_slice() {
        [_, _, _, _, p1, p2] if *p1 <= 255 && *p2 <= 255 => {
            u16::try_from(p1 * 256 + p2).map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

/// EPSV payload: `229 Entering Extended Passive Mode (|||port|)` (RFC 2428).
fn parse_epsv(reply: &str) -> io::Result<u16> {
    let start = reply.find("(|||").ok_or_else(invalid)? + 4;
    let end = reply[start..].find('|').ok_or_else(invalid)? + start;
    reply[start..end].parse().map_err(|_| invalid())
}

struct Control {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Control {
    fn connect(host: &str, port: u16) -> io::Result<Self> {
        let stream = TcpStream::connect((host, port))?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let writer = stream.try_clone()?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
        })
    }

    fn reply(&mut self) -> io::Result<(u16, String)> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "FTP control reply",
            ));
        }
        let code: u16 = line.get(..3).ok_or_else(invalid)?.parse().map_err(|_| invalid())?;
        // Multi-line replies repeat the code with '-' before the final line.
        while line.as_bytes().get(3) == Some(&b'-') {
            line.clear();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "FTP multiline reply",
                ));
            }
        }
        Ok((code, line.trim_end().to_owned()))
    }

    fn expect_reply(&mut self, allowed: &[u16]) -> io::Result<String> {
        let (code, reply) = self.reply()?;
        if allowed.contains(&code) {
            Ok(reply)
        } else {
            Err(io::Error::other("unexpected FTP reply"))
        }
    }

    fn send(&mut self, command: &str) -> io::Result<(u16, String)> {
        self.writer.write_all(command.as_bytes())?;
        self.writer.write_all(b"\r\n")?;
        self.writer.flush()?;
        self.reply()
    }

    fn expect(&mut self, command: &str, allowed: &[u16]) -> io::Result<String> {
        let (code, reply) = self.send(command)?;
        if allowed.contains(&code) {
            Ok(reply)
        } else {
            // Never echo the command: it carries PASS and would leak a credential.
            Err(io::Error::other("unexpected FTP reply"))
        }
    }

    fn login(&mut self, user: &str, pass: &str) -> io::Result<()> {
        let (code, _) = self.send(&format!("USER {user}"))?;
        match code {
            230 => return Ok(()),
            331 => {}
            _ => return Err(io::Error::other("FTP USER rejected")),
        }
        self.expect(&format!("PASS {pass}"), &[230])?;
        Ok(())
    }

    fn enter(&mut self, dir: &str) -> io::Result<()> {
        self.expect("TYPE I", &[200])?;
        for component in dir.split('/').filter(|c| !c.is_empty()) {
            self.expect(&format!("CWD {component}"), &[250])?;
        }
        Ok(())
    }

    /// aria2@1.37.0 `FtpNegotiationCommand.cc:635-652` sends EPSV on IPv6
    /// and PASV on IPv4; if PASV is refused we still try EPSV as a fallback.
    fn passive(&mut self, ipv6: bool) -> io::Result<u16> {
        if ipv6 {
            return match self.expect("EPSV", &[229]) {
                Ok(reply) => parse_epsv(&reply),
                Err(_) => parse_pasv(&self.expect("PASV", &[227])?),
            };
        }
        match self.expect("PASV", &[227]) {
            Ok(reply) => parse_pasv(&reply),
            Err(_) => parse_epsv(&self.expect("EPSV", &[229])?),
        }
    }
}

/// Run the negotiation on one control connection, then stream the requested
/// bytes from a separate passive data socket.
pub fn fetch(uri: &str, user: &str, pass: &str, range: Option<(u64, u64)>) -> io::Result<Vec<u8>> {
    let (host, port, dir, name) = parse_uri(uri)?;
    let peer = Control::connect(&host, port)?;
    let peer_ip = peer.reader.get_ref().peer_addr()?.ip();
    let mut control = peer;
    control.expect_reply(&[220])?;
    control.login(user, pass)?;
    control.enter(&dir)?;
    if let Some((start, _)) = range {
        if start > 0 {
            control.expect(&format!("REST {start}"), &[350])?;
        }
    }
    let data_port = control.passive(peer_ip.is_ipv6())?;
    let mut data = TcpStream::connect(SocketAddr::new(peer_ip, data_port))?;
    data.set_read_timeout(Some(TIMEOUT))?;
    control.expect(&format!("RETR {name}"), &[150, 125])?;
    let mut body = Vec::new();
    data.read_to_end(&mut body)?;
    control.expect_reply(&[226])?;
    if let Some((start, end)) = range {
        let want = (end.saturating_sub(start) + 1) as usize;
        body.truncate(want);
    }
    Ok(body)
}

/// `SIZE` after `TYPE I`, used when a segmented plan needs the total length.
pub fn size(uri: &str, user: &str, pass: &str) -> io::Result<u64> {
    let (host, port, dir, name) = parse_uri(uri)?;
    let mut control = Control::connect(&host, port)?;
    control.expect_reply(&[220])?;
    control.login(user, pass)?;
    control.enter(&dir)?;
    let reply = control.expect(&format!("SIZE {name}"), &[213])?;
    reply
        .split_whitespace()
        .nth(1)
        .ok_or_else(invalid)?
        .parse()
        .map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Sender};
    use std::thread;

    const PAYLOAD: &[u8] = b"aria2-rs ftp unit payload";

    /// Minimal loopback FTP control server. It never touches fixtures, golden
    /// files or credential constants: the expected user/pass are passed
    /// explicitly by each test, so a wrong value is a deterministic failure.
    fn server(user: &'static str, pass: &'static str, seen: Sender<String>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            writer.write_all(b"220 test ftp\r\n").unwrap();
            let mut offset = 0usize;
            for line in reader.lines() {
                let line = line.unwrap();
                seen.send(line.clone()).unwrap();
                let (verb, arg) = line.split_once(' ').unwrap_or((&line, ""));
                let reply = match verb {
                    "USER" if arg == user => "331 need credential".to_owned(),
                    "PASS" if arg == pass => "230 logged in".to_owned(),
                    "TYPE" => "200 type set".to_owned(),
                    "CWD" => "250 directory changed".to_owned(),
                    "PASV" => {
                        let data = TcpListener::bind(("127.0.0.1", 0)).unwrap();
                        let data_port = data.local_addr().unwrap().port();
                        let start = offset;
                        thread::spawn(move || {
                            let (mut socket, _) = data.accept().unwrap();
                            socket.write_all(&PAYLOAD[start..]).unwrap();
                        });
                        format!(
                            "227 Entering Passive Mode (127,0,0,1,{},{})",
                            data_port / 256,
                            data_port % 256
                        )
                    }
                    "REST" => {
                        offset = arg.parse().unwrap();
                        "350 restart accepted".to_owned()
                    }
                    "SIZE" => format!("213 {}", PAYLOAD.len()),
                    "RETR" => "150 opening data connection".to_owned(),
                    "QUIT" => "221 bye".to_owned(),
                    _ => "530 not allowed".to_owned(),
                };
                writer.write_all(reply.as_bytes()).unwrap();
                writer.write_all(b"\r\n").unwrap();
                writer.flush().unwrap();
                if verb == "RETR" {
                    thread::sleep(Duration::from_millis(20));
                    writer.write_all(b"226 transfer complete\r\n").unwrap();
                    break;
                }
                if reply.starts_with("221") {
                    break;
                }
            }
        });
        port
    }

    fn uri(port: u16) -> String {
        format!("ftp://127.0.0.1:{port}/dir/name.bin")
    }

    #[test]
    fn scheme_detection_is_exact() {
        assert!(is_ftp("ftp://127.0.0.1:1821/1kib.bin"));
        assert!(!is_ftp("ftps://127.0.0.1/1kib.bin"));
        assert!(!is_ftp("http://127.0.0.1/1kib.bin"));
    }

    #[test]
    fn pasv_parsing_handles_high_and_low_bytes() {
        assert_eq!(parse_pasv("227 Entering Passive Mode (127,0,0,1,4,7)").unwrap(), 1031);
        assert!(parse_pasv("227 bad reply").is_err());
        assert_eq!(parse_epsv("229 Entering Extended Passive Mode (|||1031|)").unwrap(), 1031);
        assert!(parse_epsv("229 malformed").is_err());
    }

    #[test]
    fn pasv_port_overflow_is_an_error_not_a_panic() {
        assert_eq!(parse_pasv("227 Entering Passive Mode (127,0,0,1,255,255)").unwrap(), 65535);
        assert!(parse_pasv("227 Entering Passive Mode (127,0,0,1,4,65535)").is_err());
    }

    #[test]
    fn fetch_negotiates_and_streams_data_channel() {
        let (tx, rx) = mpsc::channel();
        let port = server("test-user", "test-pass", tx);
        let body = fetch(&uri(port), "test-user", "test-pass", None).unwrap();
        assert_eq!(body, PAYLOAD);
        let commands: Vec<String> = rx.try_iter().collect();
        assert!(commands.iter().any(|c| c == "USER test-user"));
        assert!(commands.iter().any(|c| c == "PASS test-pass"));
        assert!(commands.iter().any(|c| c == "CWD dir"));
        assert!(commands.iter().any(|c| c == "PASV"));
        assert!(commands.iter().any(|c| c == "RETR name.bin"));
        assert!(!commands.iter().any(|c| c.contains("dir/name.bin")));
    }

    #[test]
    fn fetch_resumes_with_rest_and_truncates_to_range() {
        let (tx, rx) = mpsc::channel();
        let port = server("test-user", "test-pass", tx);
        let body = fetch(&uri(port), "test-user", "test-pass", Some((5, 9))).unwrap();
        assert_eq!(body, &PAYLOAD[5..10]);
        let commands: Vec<String> = rx.try_iter().collect();
        assert!(commands.iter().any(|c| c == "REST 5"));
    }

    #[test]
    fn rejects_wrong_credential_is_an_error_not_a_download() {
        let (tx, _rx) = mpsc::channel();
        let port = server("test-user", "test-pass", tx);
        assert!(fetch(&uri(port), "test-user", "wrong", None).is_err());
    }

    #[test]
    fn size_uses_type_i_and_size() {
        let (tx, rx) = mpsc::channel();
        let port = server("test-user", "test-pass", tx);
        assert_eq!(size(&uri(port), "test-user", "test-pass").unwrap(), PAYLOAD.len() as u64);
        let commands: Vec<String> = rx.try_iter().collect();
        assert!(commands.iter().any(|c| c == "SIZE name.bin"));
    }
}
