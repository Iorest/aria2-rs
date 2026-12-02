//! Metainfo/bencode parsing (`docs/DEPENDENCIES.md` §3 bencode row).
//!
//! bendy decodes the structure; `info_hash` needs the *raw* info dictionary
//! bytes (aria2@1.37.0 `src/Metainfo.cc` hashes the unparsed slice), so a small
//! span locator keeps that slice instead of re-encoding a canonicalized value.

use std::path::PathBuf;

use bendy::decoding::FromBencode;
use bendy::value::Value;
use sha1::{Digest, Sha1};

#[derive(Debug)]
pub enum Error {
    Bencode,
    Missing(&'static str),
    Malformed(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: PathBuf,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Torrent {
    pub info_hash: [u8; 20],
    pub name: String,
    pub piece_length: u64,
    pub pieces: Vec<[u8; 20]>,
    pub files: Vec<File>,
    pub total_length: u64,
    pub announce: Option<String>,
    pub created_by: Option<String>,
    pub announce_list: Vec<String>,
    pub url_list: Vec<String>,
}

impl Torrent {
    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    /// aria2@1.37.0 MAN §EXAMPLE › Specify the output file name: indices are 1-based.
    #[allow(dead_code)] // contract surface for index-out consumers
    pub fn file_at(&self, index: usize) -> Option<&File> {
        self.files.get(index.saturating_sub(1))
    }
}

fn get<'a>(dict: &'a std::collections::BTreeMap<std::borrow::Cow<'a, [u8]>, Value<'a>>, key: &[u8]) -> Option<&'a Value<'a>> {
    dict.iter().find(|(k, _)| k.as_ref() == key).map(|(_, v)| v)
}

fn as_bytes<'a>(value: &'a Value<'a>) -> Option<&'a [u8]> {
    match value {
        Value::Bytes(bytes) => Some(bytes),
        _ => None,
    }
}

fn as_int(value: &Value<'_>) -> Option<u64> {
    match value {
        Value::Integer(number) => u64::try_from(*number).ok(),
        _ => None,
    }
}

fn as_text(value: &Value<'_>) -> Option<String> {
    String::from_utf8(as_bytes(value)?.to_vec()).ok()
}

fn value_end(raw: &[u8], at: usize) -> Option<usize> {
    match *raw.get(at)? {
        b'i' => raw[at..].iter().position(|b| *b == b'e').map(|n| at + n + 1),
        b'l' => {
            let mut pos = at + 1;
            while raw.get(pos) != Some(&b'e') {
                pos = value_end(raw, pos)?;
            }
            Some(pos + 1)
        }
        b'd' => {
            let mut pos = at + 1;
            while raw.get(pos) != Some(&b'e') {
                pos = value_end(raw, pos)?; // key
                pos = value_end(raw, pos)?; // value
            }
            Some(pos + 1)
        }
        b'0'..=b'9' => {
            let colon = raw[at..].iter().position(|b| *b == b':')? + at;
            let length = std::str::from_utf8(&raw[at..colon]).ok()?.parse::<usize>().ok()?;
            Some(colon + 1 + length)
        }
        _ => None,
    }
}

/// Raw slice of the top-level `info` entry, as hashed by aria2 (E12 infoHash).
pub fn raw_info(raw: &[u8]) -> Option<&[u8]> {
    if raw.first() != Some(&b'd') {
        return None;
    }
    let mut pos = 1;
    while pos < raw.len() && raw[pos] != b'e' {
        let key_end = value_end(raw, pos)?;
        let colon = raw[pos..key_end].iter().position(|b| *b == b':')? + pos;
        let key = &raw[colon + 1..key_end];
        let value_at = key_end;
        let end = value_end(raw, value_at)?;
        if key == b"info" {
            return Some(&raw[value_at..end]);
        }
        pos = end;
    }
    None
}

pub fn parse(raw: &[u8]) -> Result<Torrent, Error> {
    let mut decoder = bendy::decoding::Decoder::new(raw).with_max_depth(32);
    let object = decoder.next_object().map_err(|_| Error::Bencode)?;
    let value = Value::decode_bencode_object(object.ok_or(Error::Bencode)?).map_err(|_| Error::Bencode)?;
    let top = match &value {
        Value::Dict(dict) => dict,
        _ => return Err(Error::Malformed("metainfo root")),
    };
    let info = match get(top, b"info").ok_or(Error::Missing("info"))? {
        Value::Dict(dict) => dict,
        _ => return Err(Error::Malformed("info")),
    };
    let info_raw = raw_info(raw).ok_or(Error::Malformed("info span"))?;
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&Sha1::digest(info_raw));
    let name = as_text(get(info, b"name").ok_or(Error::Missing("name"))?).ok_or(Error::Malformed("name"))?;
    let piece_length = as_int(get(info, b"piece length").ok_or(Error::Missing("piece length"))?)
        .ok_or(Error::Malformed("piece length"))?;
    let pieces = as_bytes(get(info, b"pieces").ok_or(Error::Missing("pieces"))?)
        .ok_or(Error::Malformed("pieces"))?;
    if pieces.len() % 20 != 0 {
        return Err(Error::Malformed("pieces"));
    }
    let pieces = pieces
        .chunks_exact(20)
        .map(|chunk| {
            let mut piece = [0u8; 20];
            piece.copy_from_slice(chunk);
            piece
        })
        .collect();

    let (files, total_length) = match get(info, b"length") {
        Some(length) => {
            let length = as_int(length).ok_or(Error::Malformed("length"))?;
            (vec![File { path: PathBuf::from(&name), length }], length)
        }
        None => {
            let entries = match get(info, b"files").ok_or(Error::Missing("files"))? {
                Value::List(list) => list,
                _ => return Err(Error::Malformed("files")),
            };
            let mut files = Vec::new();
            let mut total = 0u64;
            for entry in entries {
                let entry = match entry {
                    Value::Dict(dict) => dict,
                    _ => return Err(Error::Malformed("file entry")),
                };
                let length = as_int(get(entry, b"length").ok_or(Error::Missing("length"))?)
                    .ok_or(Error::Malformed("length"))?;
                let parts = match get(entry, b"path").ok_or(Error::Missing("path"))? {
                    Value::List(list) => list,
                    _ => return Err(Error::Malformed("path")),
                };
                let mut path = PathBuf::from(&name);
                for part in parts {
                    path.push(as_text(part).ok_or(Error::Malformed("path part"))?);
                }
                total += length;
                files.push(File { path, length });
            }
            if files.is_empty() {
                return Err(Error::Malformed("files"));
            }
            (files, total)
        }
    };

    let urls = |key: &[u8]| -> Vec<String> {
        match get(top, key) {
            Some(Value::List(list)) => list.iter().filter_map(as_text).collect(),
            Some(Value::Bytes(bytes)) => String::from_utf8(bytes.to_vec())
                .ok()
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    };
    let announce = get(top, b"announce").and_then(as_text);
    let created_by = get(top, b"created by").and_then(as_text);
    let mut announce_list = Vec::new();
    if let Some(Value::List(list)) = get(top, b"announce-list") {
        for tier in list {
            if let Value::List(entries) = tier {
                announce_list.extend(entries.iter().filter_map(as_text));
            }
        }
    }
    if announce_list.is_empty() {
        announce_list.extend(announce.iter().cloned());
    }

    Ok(Torrent {
        info_hash: hash,
        created_by,
        name,
        piece_length,
        pieces,
        files,
        total_length,
        announce,
        announce_list,
        url_list: urls(b"url-list"),
    })
}

/// `magnet:?xt=urn:btih:<40 hex>` — aria2@1.37.0 MAN BitTorrent Magnet URI.
pub fn magnet_info_hash(uri: &str) -> Option<[u8; 20]> {
    let (_, query) = uri.split_once('?')?;
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("xt=urn:btih:"))?;
    let mut hash = [0u8; 20];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let text = std::str::from_utf8(pair).ok()?;
        hash[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("../../test-env/fixtures/bt/{name}"))
            .expect("run test-env/setup.sh before cargo test")
    }

    #[test]
    fn parses_single_file_torrent_and_hashes_raw_info() {
        let raw = fixture("web.torrent");
        let torrent = parse(&raw).unwrap();
        assert_eq!(torrent.name, "single.bin");
        assert_eq!(torrent.piece_length, 16 * 1024);
        assert_eq!(torrent.total_length, 65536);
        assert_eq!(torrent.pieces.len(), 4);
        assert_eq!(torrent.url_list, vec!["http://127.0.0.1:18080/"]);
        assert_eq!(
            torrent.info_hash,
            <[u8; 20]>::from(Sha1::digest(raw_info(&raw).unwrap()))
        );
        assert_eq!(
            torrent.info_hash.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "70f103f0b7fb98b2e9fef928ad9baca76586447d"
        );
    }

    #[test]
    fn parses_multi_file_torrent_and_rejects_truncated_info() {
        let raw = fixture("multi-web.torrent");
        let torrent = parse(&raw).unwrap();
        assert_eq!(torrent.name, "multi");
        assert_eq!(torrent.files.len(), 2);
        assert_eq!(torrent.files[1].path, PathBuf::from("multi/b.bin"));
        assert_eq!(torrent.total_length, 49152);
        assert!(parse(&raw[..raw.len() - 3]).is_err());
    }

    #[test]
    fn magnet_hash_matches_original_hex() {
        let hash = magnet_info_hash(
            "magnet:?xt=urn:btih:70F103F0B7FB98B2E9FEF928AD9BACA76586447D&dn=single.bin",
        )
        .unwrap();
        assert_eq!(
            hash,
            [
                0x70, 0xf1, 0x03, 0xf0, 0xb7, 0xfb, 0x98, 0xb2, 0xe9, 0xfe, 0xf9, 0x28, 0xad,
                0x9b, 0xac, 0xa7, 0x65, 0x86, 0x44, 0x7d
            ]
        );
    }

    #[test]
    fn empty_file_list_is_rejected() {
        let raw = b"d4:infod5:filesle4:name5:empty12:piece lengthi16384e6:pieces0:ee";
        assert!(parse(raw).is_err());
    }
}
