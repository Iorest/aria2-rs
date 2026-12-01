//! Metalink 3/4 parser for the aria2-rs front door (DEPENDENCIES.md §4 N7).
//!
//! aria2@1.37.0 parses Metalink with a SAX state machine
//! (`src/MetalinkParserStateMachine.cc`, v3/v4 state impls); C++ units have no
//! rust-anything bridge (ADR-001), so this hand-written parser is held to the
//! contract tests below plus the `metalink-cases/` app replay.

use quick_xml::events::Event;
use quick_xml::reader::Reader;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalinkVersion {
    V3,
    V4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metalink {
    pub version: MetalinkVersion,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: Option<u64>,
    pub hashes: Vec<Hash>,
    pub urls: Vec<Resource>,
    pub metaurls: Vec<Metaurl>,
}

impl Entry {
    fn new(name: String) -> Self {
        Self {
            name,
            size: None,
            hashes: Vec::new(),
            urls: Vec::new(),
            metaurls: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hash {
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub url: String,
    pub location: Option<String>,
    pub priority: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metaurl {
    pub url: String,
    pub mediatype: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// aria2@1.37.0 src/metalink_helper.cc:118, errorCode=20.
    Malformed,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Could not parse Metalink XML document.")
    }
}

impl std::error::Error for ParseError {}


/// aria2@1.37.0 `src/util.cc:2162 detectDirTraversal` plus the empty-name
/// check in `src/MetalinkParserStateV4Impl.cc:72` / V3Impl.cc:79. A name that
/// fails this check makes aria2 reject the whole descriptor (errorCode=20).
pub fn bad_file_name(name: &str) -> bool {
    name.is_empty()
        || name
            .chars()
            .any(|c| (c as u32) <= 0x1f || c == '\u{7f}')
        || name == "."
        || name == ".."
        || name.starts_with('/')
        || name.starts_with("./")
        || name.starts_with("../")
        || name.contains("/../")
        || name.contains("/./")
        || name.ends_with('/')
        || name.ends_with("/.")
        || name.ends_with("/..")
}

enum Field {
    Name,
    Size,
    Hash(String),
    Url(Resource),
    Metaurl(Metaurl),
}
fn attr(element: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    element
        .attributes()
        .filter_map(Result::ok)
        .find(|a| a.key.as_ref() == name)
        .and_then(|a| quick_xml::escape::unescape(a.value.as_ref()).ok().map(|v| v.into_owned()))
}

fn field(element: &quick_xml::events::BytesStart<'_>) -> Option<Field> {
    match element.local_name().as_ref() {
        "name" => Some(Field::Name),
        "size" => Some(Field::Size),
        "hash" => Some(Field::Hash(
            attr(element, "type").unwrap_or_else(|| "sha-1".to_owned()),
        )),
        "url" => Some(Field::Url(Resource {
            url: String::new(),
            location: attr(element, "location"),
            priority: attr(element, "priority").and_then(|v| v.parse().ok()),
        })),
        "metaurl" => Some(Field::Metaurl(Metaurl {
            url: String::new(),
            mediatype: attr(element, "mediatype"),
        })),
        _ => None,
    }
}

fn apply(entry: &mut Entry, pending: Field, text: &str) {
    match pending {
        Field::Name => entry.name = text.to_owned(),
        Field::Size => entry.size = text.parse().ok(),
        Field::Hash(kind) => entry.hashes.push(Hash {
            kind,
            value: text.to_owned(),
        }),
        Field::Url(mut resource) => {
            resource.url = text.to_owned();
            entry.urls.push(resource);
        }
        Field::Metaurl(mut metaurl) => {
            metaurl.url = text.to_owned();
            entry.metaurls.push(metaurl);
        }
    }
}

/// Parse a Metalink 3 or Metalink 4 (RFC 5854) document. XML namespaces are
/// ignored for element matching (both dialects use the same local names), but
/// the root attributes give the dialect so callers can branch on it.
pub fn parse(input: &[u8]) -> Result<Metalink, ParseError> {
    let text = std::str::from_utf8(input).map_err(|_| ParseError::Malformed)?;
    let mut reader = Reader::from_str(text);
    let mut version = MetalinkVersion::V4;
    let mut entries = Vec::new();
    let mut current: Option<Entry> = None;
    let mut pending: Option<Field> = None;

    loop {
        let event = reader.read_event().map_err(|_| ParseError::Malformed)?;
        match event {
            Event::Eof => break,
            Event::Start(element) => {
                if element.local_name().as_ref() == "metalink" {
                    let declared = attr(&element, "version").unwrap_or_default();
                    let xmlns = attr(&element, "xmlns").unwrap_or_default();
                    if declared == "3.0" || xmlns.contains("www.metalinker.org") {
                        version = MetalinkVersion::V3;
                    }
                }
                if element.local_name().as_ref() == "file" {
                    current = Some(Entry::new(attr(&element, "name").unwrap_or_default()));
                } else if current.is_some() {
                    pending = field(&element);
                }
            }
            Event::Empty(element) => {
                if element.local_name().as_ref() == "file" {
                    entries.push(Entry::new(attr(&element, "name").unwrap_or_default()));
                } else if let (Some(entry), Some(found)) = (current.as_mut(), field(&element)) {
                    apply(entry, found, "");
                }
            }
            Event::Text(text) => {
                let raw = text.into_inner();
                let value = quick_xml::escape::unescape(&raw)
                    .map_err(|_| ParseError::Malformed)?
                    .into_owned();
                if let (Some(entry), Some(found)) = (current.as_mut(), pending.take()) {
                    apply(entry, found, &value);
                }
            }
            Event::End(element) => {
                if element.local_name().as_ref() == "file"
                    && let Some(entry) = current.take()
                    && !entry.name.is_empty()
                {
                    entries.push(entry);
                }
                pending = None;
            }
            _ => {}
        }
    }
    Ok(Metalink { version, entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_metalink4_entry_with_resources_and_checksum() {
        let xml = br#"<?xml version='1.0' encoding='UTF-8'?>
<metalink xmlns='urn:ietf:params:xml:ns:metalink'>
  <file name='1mib.bin'>
    <size>1048576</size>
    <hash type='sha-1'>ecfc8e86fdd83811f9cc9bf500993b63069923be</hash>
    <url priority='2' location='EU'>http://127.0.0.1:18080/1mib.bin</url>
    <url priority='1'>http://localhost:18080/1mib.bin</url>
  </file>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.version, MetalinkVersion::V4);
        assert_eq!(parsed.entries.len(), 1);
        let entry = &parsed.entries[0];
        assert_eq!(entry.name, "1mib.bin");
        assert_eq!(entry.size, Some(1048576));
        assert_eq!(entry.hashes[0].kind, "sha-1");
        assert_eq!(entry.hashes[0].value, "ecfc8e86fdd83811f9cc9bf500993b63069923be");
        assert_eq!(entry.urls.len(), 2);
        assert_eq!(entry.urls[0].priority, Some(2));
        assert_eq!(entry.urls[0].location.as_deref(), Some("EU"));
        assert_eq!(entry.urls[1].url, "http://localhost:18080/1mib.bin");
    }

    #[test]
    fn parses_metalink3_namespace_verification_and_resources() {
        let xml = br#"<?xml version='1.0' encoding='UTF-8'?>
<metalink version='3.0' xmlns='http://www.metalinker.org/'>
  <files>
    <file name='1kib.bin'>
      <size>1024</size>
      <verification><hash type='sha1'>5b00669c480d5cffbdfa8bdba99561160f2d1b77</hash></verification>
      <resources><url type='http'>http://127.0.0.1:18080/1kib.bin</url></resources>
    </file>
  </files>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.version, MetalinkVersion::V3);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].hashes[0].kind, "sha1");
        assert_eq!(parsed.entries[0].urls.len(), 1);
    }

    #[test]
    fn parses_multiple_files_with_md5_and_sha256_and_relative_names() {
        let xml = br#"<?xml version='1.0'?>
<metalink xmlns='urn:ietf:params:xml:ns:metalink'>
  <file name='1kib.bin'><size>1024</size><hash type='md5'>b2ea9f7fcea831a4a63b213f41a8855b</hash><url>http://127.0.0.1:18080/1kib.bin</url></file>
  <file name='sub/empty.bin'><size>0</size><hash type='sha-256'>e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855</hash><url>http://127.0.0.1:18080/empty.bin</url></file>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].hashes[0].kind, "md5");
        assert_eq!(parsed.entries[1].name, "sub/empty.bin");
        assert_eq!(parsed.entries[1].hashes[0].kind, "sha-256");
    }

    #[test]
    fn parses_metaurl_and_unescapes_entities() {
        let xml = br#"<?xml version='1.0'?>
<metalink xmlns='urn:ietf:params:xml:ns:metalink'>
  <file name='a&amp;b.bin'>
    <metaurl mediatype='torrent'>http://127.0.0.1:18080/web.torrent</metaurl>
  </file>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.entries[0].name, "a&b.bin");
        assert_eq!(parsed.entries[0].metaurls[0].url, "http://127.0.0.1:18080/web.torrent");
        assert_eq!(parsed.entries[0].metaurls[0].mediatype.as_deref(), Some("torrent"));
    }

    #[test]
    fn rejects_truncated_xml() {
        let xml = b"<?xml version='1.0'?><metalink xmlns='urn:ietf:params:xml:ns:metalink'><file name='x'";
        assert_eq!(parse(xml).unwrap_err(), ParseError::Malformed);
    }

    #[test]
    fn rejects_directory_traversal_names() {
        for bad in [
            "", ".", "..", "/abs", "./x", "../escaped.bin", "../../pwned.bin",
            "sub/../x", "sub/./x", "x/", "x/.", "x/..", "a\u{0001}b", "a\u{007f}b",
        ] {
            assert!(bad_file_name(bad), "must reject {bad:?}");
        }
        for good in ["1kib.bin", "sub/1kib.bin", "a b.bin", "a&b.bin"] {
            assert!(!bad_file_name(good), "must accept {good:?}");
        }
    }
}
