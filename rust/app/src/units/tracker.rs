//! `bt-tracker` (DEPENDENCIES.md §4 N3): HTTP and UDP (BEP-15) announce/scrape.
//!
//! Test-environment evidence: `test-env/bt_local.py` answers both protocols on loopback
//! only. The request layout follows BEP-15 and aria2@1.37.0 `UDPTrackerClient.cc`;
//! the tracker response follows the compact peer format consumed by
//! `src/UTMetadataEx1Extension.cc`/`src/DefaultBtTrackerWatcher.cc`.

use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::time::Duration;

const UDP_PROTOCOL_ID: u64 = 0x0000_0417_2710_1980;
const CONNECT: u32 = 0;
const ANNOUNCE: u32 = 1;
const SCRAPE: u32 = 2;

#[allow(dead_code)] // Stopped/Completed are part of the BEP-15 event set
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Started,
    Stopped,
    Completed,
}

#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub info_hash: [u8; 20],
    pub peer_id: [u8; 20],
    pub port: u16,
    pub uploaded: u64,
    pub downloaded: u64,
    pub left: u64,
    pub event: Option<Event>,
    pub key: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub ip: [u8; 4],
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announce {
    pub interval: u64,
    pub peers: Vec<Peer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scrape {
    pub seeders: u32,
    pub completed: u32,
    pub leechers: u32,
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Malformed(&'static str),
}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Error::Io(value)
    }
}

fn pct_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for byte in bytes {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn event_name(event: Option<Event>) -> &'static str {
    match event {
        Some(Event::Started) => "started",
        Some(Event::Stopped) => "stopped",
        Some(Event::Completed) => "completed",
        None => "",
    }
}

/// HTTP announce. The returned interval and compact peers are the two fields the
/// engine needs; a failure is returned to the caller instead of being swallowed.
fn http_tracker_parts(url: &str) -> Result<(&str, String), Error> {
    let rest = url
        .strip_prefix("http://")
        .ok_or(Error::Malformed("http tracker scheme"))?;
    let (authority, tail) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    Ok((authority, format!("/{tail}")))
}

pub fn http_announce(url: &str, req: &Request<'_>, timeout: Duration) -> Result<Announce, Error> {
    let (authority, path) = http_tracker_parts(url)?;
    let query = format!(
        "info_hash={}&peer_id={}&port={}&uploaded={}&downloaded={}&left={}&compact=1&event={}",
        pct_encode(&req.info_hash),
        pct_encode(&req.peer_id),
        req.port,
        req.uploaded,
        req.downloaded,
        req.left,
        pct_encode(event_name(req.event).as_bytes()),
    );
    let mut stream = TcpStream::connect_timeout(
        &authority.parse().map_err(|_| Error::Malformed("tracker authority"))?,
        timeout,
    )?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET {path}?{query} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let body = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| &raw[at + 4..])
        .ok_or(Error::Malformed("tracker HTTP headers"))?;
    parse_announce(body)
}

/// Scrape on the same HTTP tracker. aria2@1.37.0 uses `d5:filesd20:<hash>...`.
pub fn http_scrape(url: &str, info_hash: &[u8; 20], timeout: Duration) -> Result<Scrape, Error> {
    let (authority, path) = http_tracker_parts(url)?;
    let path = if path == "/announce" {
        "/scrape".to_owned()
    } else {
        path
    };
    let mut stream = TcpStream::connect_timeout(
        &authority.parse().map_err(|_| Error::Malformed("tracker authority"))?,
        timeout,
    )?;
    stream.set_read_timeout(Some(timeout))?;
    write!(
        stream,
        "GET {path}?info_hash={} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n",
        pct_encode(info_hash)
    )?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let body = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| &raw[at + 4..])
        .ok_or(Error::Malformed("tracker HTTP headers"))?;
    parse_scrape(body, info_hash)
}

fn be_int(bytes: &[u8], key: &[u8]) -> Option<u64> {
    let mut needle = Vec::with_capacity(key.len() + 2);
    needle.extend_from_slice(key.len().to_string().as_bytes());
    needle.push(b':');
    needle.extend_from_slice(key);
    let at = find_bytes(bytes, &needle)? + needle.len();
    if bytes.get(at) != Some(&b'i') {
        return None;
    }
    let end = bytes[at + 1..].iter().position(|b| *b == b'e')? + at + 1;
    std::str::from_utf8(&bytes[at + 1..end]).ok()?.parse().ok()
}

fn be_token_len(bytes: &[u8], pos: usize) -> Option<(usize, &[u8])> {
    let end = bytes[pos..].iter().position(|b| *b == b':')? + pos;
    let len = std::str::from_utf8(&bytes[pos..end]).ok()?.parse().ok()?;
    Some((len, &bytes[end..]))
}

fn parse_announce(body: &[u8]) -> Result<Announce, Error> {
    let interval = be_int(body, b"interval").ok_or(Error::Malformed("interval"))?;
    let peers = match find_bytes(body, b"5:peers") {
        Some(at) => {
            let (len, _) = be_token_len(body, at + 7).ok_or(Error::Malformed("peers length"))?;
            let tail = body.get(at + 7..).ok_or(Error::Malformed("peers"))?;
            let colon = tail
                .iter()
                .position(|b| *b == b':')
                .ok_or(Error::Malformed("peers"))?;
            let start = at + 7 + colon + 1;
            let raw = body
                .get(start..start.saturating_add(len))
                .ok_or(Error::Malformed("peers"))?;
            raw.chunks_exact(6)
                .map(|chunk| Peer {
                    ip: [chunk[0], chunk[1], chunk[2], chunk[3]],
                    port: u16::from_be_bytes([chunk[4], chunk[5]]),
                })
                .collect()
        }
        None => Vec::new(),
    };
    Ok(Announce { interval, peers })
}

fn parse_scrape(body: &[u8], info_hash: &[u8; 20]) -> Result<Scrape, Error> {
    let at = find_bytes(body, info_hash)
        .ok_or(Error::Malformed("scrape info_hash"))?;
    let tail = &body[at + 20..];
    let read = |key: &[u8]| -> Option<u32> { be_int(tail, key).and_then(|v| v.try_into().ok()) };
    Ok(Scrape {
        seeders: read(b"complete").unwrap_or(0),
        completed: read(b"downloaded").unwrap_or(0),
        leechers: read(b"incomplete").unwrap_or(0),
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn udp_exchange(socket: &UdpSocket, packet: &[u8], timeout: Duration) -> Result<Vec<u8>, Error> {
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    socket.send(packet)?;
    let mut buf = [0u8; 2048];
    let (read, _) = socket.recv_from(&mut buf)?;
    Ok(buf[..read].to_vec())
}

fn udp_connect(addr: &str, timeout: Duration) -> Result<(UdpSocket, u64), Error> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.connect(addr)?;
    // BEP-15 §3: 8-byte protocol id, action, transaction id (16 bytes total).
    let mut packet = Vec::with_capacity(16);
    packet.extend_from_slice(&UDP_PROTOCOL_ID.to_be_bytes());
    packet.extend_from_slice(&CONNECT.to_be_bytes());
    packet.extend_from_slice(&0x01u32.to_be_bytes());
    let response = udp_exchange(&socket, &packet, timeout)?;
    if response.len() < 16 || read_u32(&response, 0)? != CONNECT {
        return Err(Error::Malformed("udp connect"));
    }
    let mut id = [0u8; 8];
    id.copy_from_slice(&response[8..16]);
    Ok((socket, u64::from_be_bytes(id)))
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, Error> {
    bytes
        .get(at..at + 4)
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map(u32::from_be_bytes)
        .ok_or(Error::Malformed("udp response"))
}

/// UDP announce (BEP-15 §3). The caller owns socket lifetime so a scrape can
/// reuse the connection id.
pub fn udp_announce(addr: &str, req: &Request<'_>, timeout: Duration) -> Result<Announce, Error> {
    let (socket, id) = udp_connect(addr, timeout)?;
    let mut packet = Vec::with_capacity(98);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&ANNOUNCE.to_be_bytes());
    packet.extend_from_slice(&0x02u32.to_be_bytes());
    packet.extend_from_slice(&req.info_hash);
    packet.extend_from_slice(&req.peer_id);
    for value in [req.downloaded, req.left, req.uploaded] {
        packet.extend_from_slice(&value.to_be_bytes());
    }
    let event: u32 = match req.event {
        Some(Event::Started) => 1,
        Some(Event::Stopped) => 2,
        Some(Event::Completed) => 3,
        None => 0,
    };
    packet.extend_from_slice(&event.to_be_bytes());
    packet.extend_from_slice(&[0u8; 4]); // ip: 0 = infer from sender
    packet.extend_from_slice(req.key.get(..4).unwrap_or(&[0; 4]));
    packet.extend_from_slice(&50u32.to_be_bytes());
    packet.extend_from_slice(&req.port.to_be_bytes());
    let response = udp_exchange(&socket, &packet, timeout)?;
    if read_u32(&response, 0)? != ANNOUNCE {
        return Err(Error::Malformed("udp announce action"));
    }
    let interval = read_u32(&response, 8)? as u64;
    let peers = response
        .get(20..)
        .unwrap_or_default()
        .chunks_exact(6)
        .map(|chunk| Peer {
            ip: [chunk[0], chunk[1], chunk[2], chunk[3]],
            port: u16::from_be_bytes([chunk[4], chunk[5]]),
        })
        .collect();
    Ok(Announce { interval, peers })
}

pub fn udp_scrape(
    addr: &str,
    info_hash: &[u8; 20],
    timeout: Duration,
) -> Result<Scrape, Error> {
    let (socket, id) = udp_connect(addr, timeout)?;
    let mut packet = Vec::with_capacity(36);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&SCRAPE.to_be_bytes());
    packet.extend_from_slice(&0x03u32.to_be_bytes());
    packet.extend_from_slice(info_hash);
    let response = udp_exchange(&socket, &packet, timeout)?;
    if read_u32(&response, 0)? != SCRAPE {
        return Err(Error::Malformed("udp scrape action"));
    }
    Ok(Scrape {
        seeders: read_u32(&response, 8)?,
        completed: read_u32(&response, 12)?,
        leechers: read_u32(&response, 16)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::thread;

    fn request() -> Request<'static> {
        Request {
            info_hash: [7u8; 20],
            peer_id: [7u8; 20],
            port: 6881,
            uploaded: 0,
            downloaded: 0,
            left: 65536,
            event: Some(Event::Started),
            key: b"test",
        }
    }

    #[test]
    fn http_announce_parses_interval_and_compact_peers() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 512];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8_lossy(&buf);
            assert!(request.starts_with("GET /announce?"), "{request}");
            assert!(request.contains("event=started"));
            assert!(request.contains("compact=1"));
            let mut body = b"d8:intervali60e5:peers6:".to_vec();
            body.extend_from_slice(&[127, 0, 0, 1]);
            body.extend_from_slice(&6881u16.to_be_bytes());
            body.push(b'e');
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        });
        let result = http_announce(
            &format!("http://{addr}/announce"),
            &request(),
            Duration::from_secs(2),
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(result.interval, 60);
        assert_eq!(result.peers.len(), 1);
    }
    #[test]
    fn udp_announce_and_scrape_use_bep15_wire_shape() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr: SocketAddr = socket.local_addr().unwrap();
        let server = thread::spawn(move || {
            for _ in 0..4 {
                let mut buf = [0u8; 512];
                let (read, peer) = socket.recv_from(&mut buf).unwrap();
                let packet = &buf[..read];
                let connect = &packet[..8] == &0x0000_0417_2710_1980u64.to_be_bytes();
                let (action, txid, size) = if connect {
                    assert_eq!(read, 16);
                    (read_u32(packet, 8).unwrap(), read_u32(packet, 12).unwrap(), 16)
                } else {
                    assert_eq!(&packet[..8], &42u64.to_be_bytes());
                    (read_u32(packet, 8).unwrap(), read_u32(packet, 12).unwrap(), 20)
                };
                let mut response = vec![0u8; size];
                match action {
                    CONNECT => {
                        response[..4].copy_from_slice(&CONNECT.to_be_bytes());
                        response[4..8].copy_from_slice(&txid.to_be_bytes());
                        response[8..16].copy_from_slice(&42u64.to_be_bytes());
                    }
                    ANNOUNCE => {
                        assert_eq!(read, 98);
                        assert_eq!(&packet[16..36], &[7u8; 20]);
                        response[..4].copy_from_slice(&ANNOUNCE.to_be_bytes());
                        response[4..8].copy_from_slice(&txid.to_be_bytes());
                        response[8..12].copy_from_slice(&60u32.to_be_bytes());
                        response[16..20].copy_from_slice(&1u32.to_be_bytes());
                    }
                    SCRAPE => {
                        assert_eq!(read, 36);
                        response[..4].copy_from_slice(&SCRAPE.to_be_bytes());
                        response[4..8].copy_from_slice(&txid.to_be_bytes());
                        response[8..12].copy_from_slice(&1u32.to_be_bytes());
                    }
                    _ => panic!("unexpected action"),
                }
                socket.send_to(&response, peer).unwrap();
            }
        });
        let announce = udp_announce(&addr.to_string(), &request(), Duration::from_secs(2)).unwrap();
        assert_eq!(announce.interval, 60);
        assert!(announce.peers.is_empty());
        let scrape = udp_scrape(&addr.to_string(), &[7u8; 20], Duration::from_secs(2)).unwrap();
        assert_eq!(scrape.seeders, 1);
        server.join().unwrap();
    }

    #[test]
    fn http_scrape_uses_a_leading_slash() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 512];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8_lossy(&buf);
            assert!(request.starts_with("GET /scrape?"), "{request}");
            let body = [b"d5:filesd20:".as_slice(), &[7u8; 20], b"d8:completei1ee"].concat();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        });
        let scrape = http_scrape(
            &format!("http://{addr}/announce"),
            &[7u8; 20],
            Duration::from_secs(2),
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(scrape.seeders, 1);
    }

    #[test]
    fn truncated_compact_peers_returns_error_without_panic() {
        let body = b"d8:intervali1800e5:peers100:abce";
        assert!(
            matches!(parse_announce(body), Err(Error::Malformed("peers"))),
            "a peers length longer than the body must be a parse error"
        );
    }
}
