//! Checks that we decode, re-encode and re-hash every object in a scope exactly like Bit does.

use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::Result;
use rayon::prelude::*;

use crate::hash::sha1_hex;
use crate::object::{js_string_length, ObjectType, RawObject};
use crate::repo::Repository;

#[derive(Debug, Default)]
pub struct VerifyReport {
    pub total: usize,
    pub by_type: BTreeMap<&'static str, usize>,
    /// re-encoded JSON body differs from what's stored
    pub json_mismatch: Vec<String>,
    /// header size differs from our computed JS string length
    pub size_mismatch: Vec<String>,
    /// content-derived hash differs from the object's address
    pub hash_mismatch: Vec<String>,
    /// header hash differs from the file name
    pub address_mismatch: Vec<String>,
    /// our compressed bytes equal the stored file byte-for-byte (informational)
    pub identical_compressed: usize,
    pub errors: Vec<String>,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.json_mismatch.is_empty()
            && self.size_mismatch.is_empty()
            && self.hash_mismatch.is_empty()
            && self.address_mismatch.is_empty()
            && self.errors.is_empty()
    }
}

pub fn verify_scope(repo: &Repository) -> Result<VerifyReport> {
    let hashes = repo.list_hashes()?;
    let report = Mutex::new(VerifyReport {
        total: hashes.len(),
        ..Default::default()
    });

    hashes.par_iter().for_each(|hash| {
        let result = (|| -> Result<()> {
            let compressed = repo.read_compressed(hash)?.unwrap();
            let mut plain = Vec::new();
            std::io::Read::read_to_end(
                &mut flate2::read::ZlibDecoder::new(&compressed[..]),
                &mut plain,
            )?;
            let obj = RawObject::parse(&plain)?;
            let header_size = RawObject::header_size(&plain);

            let mut r = report.lock().unwrap();
            *r.by_type.entry(obj.kind.as_str()).or_default() += 1;
            if &obj.hash != hash {
                r.address_mismatch.push(hash.clone());
            }
            if header_size != Some(js_string_length(&obj.body)) {
                r.size_mismatch.push(hash.clone());
            }
            drop(r);

            if obj.kind.is_json() {
                let value = obj.json_value()?;
                let again = crate::json::stringify(&value)?;
                if again != obj.body {
                    report.lock().unwrap().json_mismatch.push(hash.clone());
                }
                if let Some(expected) = content_hash(obj.kind, &value) {
                    if expected != *hash {
                        report.lock().unwrap().hash_mismatch.push(hash.clone());
                    }
                }
            } else if sha1_hex(&obj.body) != *hash {
                report.lock().unwrap().hash_mismatch.push(hash.clone());
            }

            if obj.compress()? == compressed {
                report.lock().unwrap().identical_compressed += 1;
            }
            Ok(())
        })();
        if let Err(e) = result {
            report.lock().unwrap().errors.push(format!("{hash}: {e:#}"));
        }
    });

    Ok(report.into_inner().unwrap())
}

/// Hash derived from content for the types that are content-addressed; None for Version/Lane
/// (random ids) and types we don't check.
pub(crate) fn content_hash(kind: ObjectType, v: &serde_json::Value) -> Option<String> {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let scoped = || {
        if s("scope").is_empty() {
            s("name")
        } else {
            format!("{}/{}", s("scope"), s("name"))
        }
    };
    match kind {
        ObjectType::Component => Some(sha1_hex(scoped().as_bytes())),
        ObjectType::VersionHistory => {
            Some(sha1_hex(format!("{}:VersionHistory", scoped()).as_bytes()))
        }
        ObjectType::LaneHistory => Some(sha1_hex(
            format!("{}:LaneHistory", s("laneHash")).as_bytes(),
        )),
        ObjectType::ScopeMeta | ObjectType::Symlink => Some(sha1_hex(s("name").as_bytes())),
        ObjectType::ExportMetadata => Some(sha1_hex(b"ExportMetadata")),
        _ => None,
    }
}
