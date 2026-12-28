//! bitx: a Version bit.cloud would refuse to store (legacy's validateVersionInstance, which bit.cloud runs only when it
//! persists an export it already queued - holding the scope's export queue) is never written by snap/tag and never sent
//! by export; `export --check` validates what an export would send without contacting a remote or writing anything.
//! (Every Version a case writes is validated: `BITX_STRICT_VERSIONS`, see `common`.)

use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

/// Rewrite a JSON object of the workspace's local scope (in place, under its hash) with `edit`.
fn edit_local_object(h: &Helper, hash: &str, edit: impl FnOnce(&mut Value)) {
    use std::io::{Read, Write};
    let path = h.ws.join(".bit").join("objects").join(&hash[..2]).join(&hash[2..]);
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(fs::File::open(&path).unwrap()).read_to_end(&mut raw).unwrap();
    let nul = raw.iter().position(|b| *b == 0).unwrap();
    let kind = String::from_utf8(raw[..nul].to_vec()).unwrap().split(' ').next().unwrap().to_string();
    let mut value: Value = serde_json::from_slice(&raw[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(format!("{kind} {hash} {}\0{body}", body.len()).as_bytes()).unwrap();
    fs::write(&path, enc.finish().unwrap()).unwrap();
}

/// Two components tagged and one of them snapped again: three versions to export.
fn staged(h: &Helper) {
    h.populate_in(R, 2);
    h.bit("tag -m first");
    h.write("comp1/index.js", "const comp2 = require('@remote-scope/comp2');\nmodule.exports = () => 'comp1 v2 and ' + comp2();");
    h.bit("snap -m second");
}

/// `export --check` validates every version the export would send and says how many - with the remote gone, so it
/// can't have been contacted, and nothing in the workspace changes.
#[test]
fn check_validates_what_export_would_send_without_a_remote() {
    let h = Helper::with_remote(R);
    staged(&h);
    let bitmap = h.read(".bitmap");
    fs::remove_dir_all(h.root.join(R)).unwrap();
    let out = h.bit("export --check");
    assert!(out.contains("RESULT: ok, 3 versions checked"), "{out}");
    assert_eq!(h.read(".bitmap"), bitmap);
    // only some components
    let out = h.bit("export --check comp2");
    assert!(out.contains("RESULT: ok, 1 version checked"), "{out}");
}

/// A local version bit.cloud would refuse (as an older bitx could snap it): `export --check` names it with every rule
/// it breaks and fails; `export` refuses it before anything reaches the remote, saying how to redo it.
#[test]
fn an_invalid_version_is_reported_by_check_and_refused_by_export() {
    let h = Helper::with_remote(R);
    staged(&h);
    let hash = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    edit_local_object(&h, &hash, |v| {
        v["parents"] = json!([hash.clone()]);
        v["files"][0]["relativePath"] = json!("../index.js");
    });
    let out = h.fails("export --check");
    assert!(out.contains(&format!("{R}/comp1@{hash}:")), "{out}");
    assert!(out.contains(&format!("its parent has the same hash as itself: {hash}")), "{out}");
    assert!(out.contains("the file ../index.js is invalid"), "{out}");
    // (comp1's tag is no longer in its head's history: comp1's head and comp2's tag)
    assert!(out.contains("RESULT: failed, 1 of 2 versions invalid"), "{out}");
    let out = h.fails("export");
    assert!(out.contains("1 version bit.cloud would refuse to store, nothing was exported"), "{out}");
    assert!(out.contains(&format!("reset {R}/comp1")), "{out}");
    // nothing reached the remote, comp2's valid version neither
    let sent: usize = fs::read_dir(h.root.join(R).join("objects")).into_iter().flatten().flatten().map(|d| fs::read_dir(d.path()).map(|e| e.count()).unwrap_or(0)).sum();
    assert_eq!(sent, 0, "objects reached the remote");
}

/// A file legacy can't store (a name with `:` - not a valid path for bit.cloud): the snap is refused before anything is
/// written, naming the file.
#[cfg(unix)]
#[test]
fn a_file_bit_cloud_cant_store_blocks_the_snap() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write("comp1/notes:v2.md", "# notes");
    let out = h.fails("snap -m first");
    assert!(out.contains("the file notes:v2.md is invalid") && out.contains("nothing was snapped"), "{out}");
    assert!(h.bitmap()["comp1"]["version"].as_str().unwrap_or_default().is_empty(), "{}", h.read(".bitmap"));
    fs::remove_file(h.path("comp1/notes:v2.md")).unwrap();
    h.bit("snap -m first");
    assert!(h.bit("export --check").contains("RESULT: ok, 1 version checked"));
}
