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

/// aria2@1.37.0 pushes a skip state for any child its current parser state
/// does not recognize; the whole subtree is then ignored. Keep the element
/// path instead of matching local names globally, so a misplaced `<url>` or
/// `<hash>` is dropped exactly like the original.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Document,
    Root,
    Files,
    File,
    Verification,
    Resources,
    Leaf,
    Skip,
}

fn classify(parent: Ctx, name: &str, version: MetalinkVersion) -> Ctx {
    let is = |expected: &str| name == expected;
    match parent {
        Ctx::Document => {
            if is("metalink") { Ctx::Root } else { Ctx::Skip }
        }
        Ctx::Root => match version {
            MetalinkVersion::V4 => {
                if is("file") { Ctx::File } else { Ctx::Skip }
            }
            MetalinkVersion::V3 => {
                if is("files") { Ctx::Files } else { Ctx::Skip }
            }
        },
        Ctx::Files => {
            if is("file") { Ctx::File } else { Ctx::Skip }
        }
        Ctx::File => match version {
            MetalinkVersion::V4 if is("size") || is("hash") || is("url") || is("metaurl") => {
                Ctx::Leaf
            }
            MetalinkVersion::V3 if is("size") => Ctx::Leaf,
            MetalinkVersion::V3 if is("verification") => Ctx::Verification,
            MetalinkVersion::V3 if is("resources") => Ctx::Resources,
            _ => Ctx::Skip,
        },
        Ctx::Verification if version == MetalinkVersion::V3 && is("hash") => Ctx::Leaf,
        Ctx::Resources if version == MetalinkVersion::V3 && is("url") => Ctx::Leaf,
        Ctx::Leaf | Ctx::Verification | Ctx::Resources | Ctx::Skip => Ctx::Skip,
    }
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

/// Parse a Metalink 3 or Metalink 4 (RFC 5854) document. The element path
/// decides which children are data, matching the original's SAX state machine:
/// v4 reads `<url>`/`<hash>` only directly under `<file>`, v3 reads `<url>`
/// only under `<resources>` and `<hash>` only under `<verification>`.
pub fn parse(input: &[u8]) -> Result<Metalink, ParseError> {
    let text = std::str::from_utf8(input).map_err(|_| ParseError::Malformed)?;
    let mut reader = Reader::from_str(text);
    let mut version = MetalinkVersion::V4;
    let mut entries = Vec::new();
    let mut current: Option<Entry> = None;
    let mut pending: Option<Field> = None;
    let mut stack = vec![Ctx::Document];

    loop {
        let event = reader.read_event().map_err(|_| ParseError::Malformed)?;
        let parent = *stack.last().expect("document context is never popped");
        match event {
            Event::Eof => break,
            Event::Start(element) => {
                let name = element.local_name();
                let ctx = classify(parent, name.as_ref(), version);
                if parent == Ctx::Document {
                    let declared = attr(&element, "version").unwrap_or_default();
                    let xmlns = attr(&element, "xmlns").unwrap_or_default();
                    if declared == "3.0" || xmlns.contains("www.metalinker.org") {
                        version = MetalinkVersion::V3;
                    }
                }
                match ctx {
                    Ctx::File => current = Some(Entry::new(attr(&element, "name").unwrap_or_default())),
                    Ctx::Leaf => pending = field(&element),
                    _ => {}
                }
                stack.push(ctx);
            }
            Event::Empty(element) => {
                let name = element.local_name();
                match classify(parent, name.as_ref(), version) {
                    Ctx::File => entries.push(Entry::new(attr(&element, "name").unwrap_or_default())),
                    Ctx::Leaf => {
                        if let (Some(entry), Some(found)) = (current.as_mut(), field(&element)) {
                            apply(entry, found, "");
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(text) => {
                let raw = text.into_inner();
                let value = quick_xml::escape::unescape(&raw)
                    .map_err(|_| ParseError::Malformed)?
                    .into_owned();
                if stack.last() == Some(&Ctx::Leaf)
                    && let (Some(entry), Some(found)) = (current.as_mut(), pending.take())
                {
                    apply(entry, found, &value);
                }
            }
            Event::End(_) => {
                match stack.pop() {
                    Some(Ctx::File) => {
                        if let Some(entry) = current.take()
                            && !entry.name.is_empty()
                        {
                            entries.push(entry);
                        }
                    }
                    Some(Ctx::Leaf) => pending = None,
                    _ => {}
                }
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

    // aria2@1.37.0 MetalinkParserStateV4Impl.cc:225 and
    // MetalinkParserStateV3Impl.cc:132 push a skip state for unknown children,
    // so a misplaced element (and its whole subtree) is silently ignored.
    #[test]
    fn ignores_v4_url_nested_in_resources() {
        let xml = br#"<?xml version='1.0'?>
<metalink xmlns='urn:ietf:params:xml:ns:metalink'>
  <file name='r1.bin'>
    <size>1024</size>
    <resources><url>http://127.0.0.1:18080/1kib.bin</url></resources>
  </file>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert!(parsed.entries[0].urls.is_empty());
    }

    #[test]
    fn ignores_v3_url_direct_under_file() {
        let xml = br#"<?xml version='1.0'?>
<metalink version='3.0' xmlns='http://www.metalinker.org/'>
  <files>
    <file name='r2.bin'>
      <size>1024</size>
      <url type='http'>http://127.0.0.1:18080/1kib.bin</url>
    </file>
  </files>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert!(parsed.entries[0].urls.is_empty());
    }

    #[test]
    fn ignores_v4_hash_nested_in_verification() {
        let xml = br#"<?xml version='1.0'?>
<metalink xmlns='urn:ietf:params:xml:ns:metalink'>
  <file name='r3.bin'>
    <size>1024</size>
    <url>http://127.0.0.1:18080/1kib.bin</url>
    <verification><hash type='sha-1'>0000000000000000000000000000000000000000</hash></verification>
  </file>
</metalink>"#;
        let parsed = parse(xml).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert!(parsed.entries[0].hashes.is_empty());
    }
}
