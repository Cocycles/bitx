//! Install repairs what an older bitx wrote: a Component object with a tag in both `versions` and `orphanedVersions`
//! (a lane merge kept an orphaned tag the remote had made a version). Legacy's runtime refuses to persist such an
//! object ("exists in orphanedVersions but it exists also in versions"), so `bitx run` crashed on it. A plain install
//! rewrites the affected objects in place, keeping each original under the scope's tmp dir, once.

use crate::common;

use common::*;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;

/// The scope's Component object of `name`: its path and its JSON.
fn component_object(h: &Helper, name: &str) -> (PathBuf, Value) {
    let index: Value = serde_json::from_str(&h.read(".bit/index.json")).unwrap();
    let hash = index["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == name)
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let path = h.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..]));
    let mut plain = Vec::new();
    flate2::read::ZlibDecoder::new(fs::File::open(&path).unwrap())
        .read_to_end(&mut plain)
        .unwrap();
    let body = &plain[plain.iter().position(|b| *b == 0).unwrap() + 1..];
    (path, serde_json::from_slice(body).unwrap())
}

/// Writes `v` as the Component object at `path`, the way objects are stored (header, zlib).
fn write_component_object(path: &PathBuf, v: &Value) {
    let hash: String = path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
        + &path.file_name().unwrap().to_string_lossy();
    let body = serde_json::to_vec(v).unwrap();
    let mut plain = format!("Component {hash} {}\0", body.len()).into_bytes();
    plain.extend_from_slice(&body);
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(&plain).unwrap();
    fs::write(path, e.finish().unwrap()).unwrap();
}

fn overlaps(v: &Value) -> bool {
    v["orphanedVersions"]
        .as_object()
        .is_some_and(|o| o.keys().any(|k| v["versions"].get(k).is_some()))
}

#[test]
fn install_repairs_component_objects_with_a_version_also_orphaned() {
    let h = Helper::new();
    h.populate(1);
    h.bit("tag -m first");
    let (path, mut v) = component_object(&h, "comp1");
    let head = v["versions"]["0.0.1"].clone();
    v["orphanedVersions"] =
        json!({ "0.0.1": head, "0.0.0": "1111111111111111111111111111111111111111" });
    write_component_object(&path, &v);
    assert!(overlaps(&component_object(&h, "comp1").1));

    let out = h.bit("install");
    assert!(
        out.contains("repaired 1 component record (duplicate orphaned versions)"),
        "{out}"
    );
    let (_, fixed) = component_object(&h, "comp1");
    assert!(!overlaps(&fixed), "{fixed}");
    assert_eq!(fixed["versions"], v["versions"]);
    assert_eq!(
        fixed["orphanedVersions"],
        json!({ "0.0.0": "1111111111111111111111111111111111111111" })
    );
    // the original is kept
    let hash = fs::read_dir(h.path(".bit/tmp/repaired-components"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect::<Vec<_>>();
    assert_eq!(hash.len(), 1);
    // once: the next install has nothing to repair, and the component is intact
    let again = h.bit("install");
    assert!(!again.contains("repaired"), "{again}");
    h.bit("status");
}
