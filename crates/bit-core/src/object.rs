//! Bit scope objects: `<Type> <hash> <size>\0<body>`, zlib-deflated.
//! See docs/research/objects.md for the byte-level spec this mirrors.

use std::io::{Read, Write};

use anyhow::{anyhow, bail, Context, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};

use crate::hash::sha1_hex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectType {
    Source,
    Component,
    Version,
    ScopeMeta,
    Symlink,
    Lane,
    ExportMetadata,
    VersionHistory,
    LaneHistory,
}

impl ObjectType {
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectType::Source => "Source",
            ObjectType::Component => "Component",
            ObjectType::Version => "Version",
            ObjectType::ScopeMeta => "ScopeMeta",
            ObjectType::Symlink => "Symlink",
            ObjectType::Lane => "Lane",
            ObjectType::ExportMetadata => "ExportMetadata",
            ObjectType::VersionHistory => "VersionHistory",
            ObjectType::LaneHistory => "LaneHistory",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "Source" => ObjectType::Source,
            "Component" => ObjectType::Component,
            "Version" => ObjectType::Version,
            "ScopeMeta" => ObjectType::ScopeMeta,
            "Symlink" => ObjectType::Symlink,
            "Lane" => ObjectType::Lane,
            "ExportMetadata" => ObjectType::ExportMetadata,
            "VersionHistory" => ObjectType::VersionHistory,
            "LaneHistory" => ObjectType::LaneHistory,
            other => bail!("unknown object type '{other}'"),
        })
    }

    /// Every type except Source has a JSON body.
    pub fn is_json(self) -> bool {
        self != ObjectType::Source
    }
}

/// A decoded object. `body` is the exact payload after the header.
#[derive(Debug, Clone)]
pub struct RawObject {
    pub kind: ObjectType,
    pub hash: String,
    pub body: Vec<u8>,
}

impl RawObject {
    pub fn new(kind: ObjectType, hash: String, body: Vec<u8>) -> Self {
        Self { kind, hash, body }
    }

    /// A Source object, addressed by sha1 of its raw bytes.
    pub fn source(contents: Vec<u8>) -> Self {
        let hash = sha1_hex(&contents);
        Self::new(ObjectType::Source, hash, contents)
    }

    /// A JSON object. The caller supplies the hash (content-derived per type, or random/git-derived
    /// for Version and Lane).
    /// A Component is written without tags that are both versions and orphaned versions (legacy refuses to load
    /// one), whichever path built it. A Version bit.cloud would refuse to store isn't made at all
    /// ([`crate::version_validator::check_before_write`]; unit tests build partial Versions freely).
    pub fn json(kind: ObjectType, hash: String, value: &serde_json::Value) -> Result<Self> {
        #[cfg(not(test))]
        if kind == ObjectType::Version {
            crate::version_validator::check_before_write(&hash, value)?;
        }
        Self::json_unchecked(kind, hash, value)
    }

    /// [`RawObject::json`] without the Version check: only for a Version that never leaves the workspace (a stash's,
    /// made of the workspace's files as they are).
    pub fn json_unchecked(kind: ObjectType, hash: String, value: &serde_json::Value) -> Result<Self> {
        if kind == ObjectType::Component && crate::import::has_orphans_that_are_versions(value) {
            let mut v = value.clone();
            crate::import::drop_orphans_that_are_versions(&mut v);
            return Ok(Self::new(kind, hash, crate::json::stringify(&v)?));
        }
        Ok(Self::new(kind, hash, crate::json::stringify(value)?))
    }

    pub fn json_value(&self) -> Result<serde_json::Value> {
        serde_json::from_slice(&self.body)
            .with_context(|| format!("parsing {} {} body as JSON", self.kind.as_str(), self.hash))
    }

    /// The uncompressed bytes: header + body.
    pub fn serialize(&self) -> Vec<u8> {
        let header = format!("{} {} {}\0", self.kind.as_str(), self.hash, js_string_length(&self.body));
        let mut out = Vec::with_capacity(header.len() + self.body.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    /// The bytes stored on disk and sent over the wire.
    pub fn compress(&self) -> Result<Vec<u8>> {
        // only very big objects (flattened edges run to MBs) compress fast; the rest (dependencies graphs of a few
        // hundred KB included) at zlib's default, as legacy stores them - the hash is of the content, not the bytes
        let level = if self.body.len() > 1024 * 1024 { Compression::fast() } else { Compression::new(6) };
        let mut enc = ZlibEncoder::new(Vec::new(), level);
        enc.write_all(&self.serialize())?;
        Ok(enc.finish()?)
    }

    pub fn decompress(compressed: &[u8]) -> Result<Self> {
        let mut plain = Vec::with_capacity(compressed.len() * 3);
        ZlibDecoder::new(compressed).read_to_end(&mut plain).context("inflating object")?;
        Self::parse(&plain)
    }

    /// Parse uncompressed bytes. Like Bit, the size field is ignored.
    pub fn parse(plain: &[u8]) -> Result<Self> {
        let nul = plain.iter().position(|b| *b == 0).ok_or_else(|| anyhow!("object has no header"))?;
        let header = std::str::from_utf8(&plain[..nul]).context("object header is not utf-8")?;
        let mut parts = header.split(' ');
        let kind = ObjectType::parse(parts.next().unwrap_or_default())?;
        let hash = parts.next().ok_or_else(|| anyhow!("object header has no hash"))?.to_string();
        Ok(Self::new(kind, hash, plain[nul + 1..].to_vec()))
    }

    /// Size as written in the header, for diagnostics.
    pub fn header_size(plain: &[u8]) -> Option<usize> {
        let nul = plain.iter().position(|b| *b == 0)?;
        std::str::from_utf8(&plain[..nul]).ok()?.split(' ').nth(2)?.parse().ok()
    }
}

/// Bit writes `buffer.toString().length`: the body decoded as UTF-8 (invalid sequences become
/// U+FFFD) and counted in UTF-16 code units. Rust's lossy decoding follows the same
/// maximal-subpart replacement rule as Node's.
pub fn js_string_length(body: &[u8]) -> usize {
    match std::str::from_utf8(body) {
        Ok(s) if s.is_ascii() => s.len(),
        Ok(s) => s.encode_utf16().count(),
        Err(_) => String::from_utf8_lossy(body).encode_utf16().count(),
    }
}
