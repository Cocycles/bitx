//! Binary files (e2e/functionalities/binary-files.e2e.ts): a PNG exported next to a .js file, and a PNG as a
//! component's only file; both round-trip byte for byte.
//!
//! Already covered by `status_deps.rs::png_files_round_trip`: "should not install a package undefined" and the PNG-only
//! component's "after importing the file › the size of the binary file should not be changed" (imported into a new
//! workspace with `--path`). This file ports the rest.
//!
//! Translation notes:
//! - `fixtures/png_fixture.png` is a generated binary (a PNG signature, then every byte value, CR/LF and NUL
//!   included), so a text-mode conversion anywhere would change its size.
//! - `listRemoteScope(false)` ("found 1 components" + the id) is `list <remote> --json`: one entry, `bar/foo`.
//! - `importComponent('bar/foo')` is `import remote-scope/bar/foo` (`-x`: legacy's helper doesn't install either way
//!   for a component without packages).

use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

/// A binary file: the PNG signature, then every byte value a few times.
fn png() -> Vec<u8> {
    let mut b = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    for _ in 0..16 {
        b.extend(0u8..=255);
    }
    b.extend([0x0d, 0x0a, 0x00, 0x0a, 0x0d]);
    b
}

fn remote_ids(h: &Helper) -> Vec<String> {
    h.json(&format!("list {R}")).as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(str::to_string)).collect()
}

/// exporting a PNG file in addition to a .js file (before): bar/foo.js + bar/png_fixture.png, tagged and exported.
fn png_and_js() -> Helper {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", FOO_FIXTURE);
    fs::write(h.path("bar/png_fixture.png"), png()).unwrap();
    h.bit("add bar -m foo.js -i bar/foo");
    h.bit("tag");
    h.bit("export");
    h
}

/// exporting a PNG file in addition to a .js file › should export it with no errors
#[test]
fn png_and_js_export_with_no_errors() {
    let h = png_and_js();
    assert_eq!(remote_ids(&h), vec![format!("{R}/bar/foo")]);
}

/// exporting a PNG file in addition to a .js file › after importing the file › the size of the binary file should not
/// be changed
#[test]
fn png_and_js_import_keeps_the_binary_size() {
    let h = png_and_js();
    h.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(fs::metadata(h.path("bar/png_fixture.png")).unwrap().len(), png().len() as u64);
    assert_eq!(fs::read(h.path("bar/png_fixture.png")).unwrap(), png());
}

/// exporting a PNG file as the only file › should export it with no errors
#[test]
fn png_only_export_with_no_errors() {
    let h = Helper::with_remote(R);
    fs::create_dir_all(h.path("bar")).unwrap();
    fs::write(h.path("bar/png_fixture.png"), png()).unwrap();
    h.bit("add bar -m png_fixture.png -i bar/foo");
    h.bit("tag");
    h.bit("export");
    assert_eq!(remote_ids(&h), vec![format!("{R}/bar/foo")]);
}

/// A PDF (an Illustrator `.ai`) whose first 512 bytes look like text - no NUL, few high bytes - with CR/LF bytes and
/// NULs past them. isbinaryfile (legacy's binary check) calls it binary by its `%PDF-` signature, so its line endings
/// stay as they are.
fn tricky_pdf() -> Vec<u8> {
    let mut b = b"%PDF-1.6\r%\xe2\xe3\xcf\xd3\r\n".to_vec();
    while b.len() < 2000 {
        b.extend_from_slice(b"1 0 obj\r\n<< /Type /Catalog /Pages 2 0 R >>\r\nendobj\r\n");
    }
    b.extend_from_slice(b"stream\r\n\x00\x01\x02\r\r\n\x0d\x0a\xff\x00endstream\r\n%%EOF\r");
    b
}

fn sha1_bytes(b: &[u8]) -> String {
    use std::io::Write;
    let mut child = std::process::Command::new(sha1_tool()).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b).unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout)[..40].to_string()
}

/// A PDF with CR/LF past its first 512 bytes keeps every byte: tagged (hashed as is, as legacy does), exported to a
/// bare scope and imported into a fresh workspace, it comes back byte-identical.
#[test]
fn a_pdf_with_crlf_round_trips_byte_for_byte() {
    let h = Helper::with_remote(R);
    h.write("bar/index.js", FOO_FIXTURE);
    h.write("bar/media/.keep", "");
    h.remove("bar/media/.keep");
    fs::write(h.path("bar/media/logo.ai"), tricky_pdf()).unwrap();
    h.bit("add bar -m index.js -i bar/foo");
    h.bit("tag");
    let cat = h.json("cat-component bar/foo@latest");
    let entry = cat["files"].as_array().unwrap().iter().find(|f| f["relativePath"] == "media/logo.ai").cloned().unwrap_or_else(|| panic!("{cat}"));
    assert_eq!(entry["file"].as_str(), Some(sha1_bytes(&tricky_pdf()).as_str()), "{entry}");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo -x"));
    let dir = b.bitmap()["bar/foo"]["rootDir"].as_str().unwrap().to_string();
    assert_eq!(fs::read(b.path(&format!("{dir}/media/logo.ai"))).unwrap(), tricky_pdf());
    let st = b.status();
    assert!(st["modifiedComponents"].as_array().is_none_or(|a| a.is_empty()), "{st}");
}

/// Upgrading from a bitx that normalized such a PDF's line endings (before isbinaryfile's `%PDF-` check): its Version
/// holds the normalized file's hash, and its stat cache maps the intact file on disk to that hash. The cache is from
/// the old hashing (format v2), so it's dropped and the file rehashed: status shows the component as modified - tag
/// it again to store the file intact - instead of serving the old hash until the file's mtime changes.
#[test]
fn an_old_hashing_stat_cache_is_dropped_so_the_damaged_version_shows_modified() {
    let h = Helper::with_remote(R);
    h.write("bar/index.js", FOO_FIXTURE);
    h.write("bar/media/.keep", "");
    h.remove("bar/media/.keep");
    // what the old bitx stored for it: every CR / CRLF byte pair made LF, as bytes
    let pdf = tricky_pdf();
    let mut old = Vec::new();
    let mut i = 0;
    while i < pdf.len() {
        if pdf[i] == b'\r' {
            old.push(b'\n');
            if pdf.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            old.push(pdf[i]);
        }
        i += 1;
    }
    let old_hash = sha1_bytes(&old);
    fs::write(h.path("bar/media/logo.ai"), &old).unwrap();
    h.bit("add bar -m index.js -i bar/foo");
    h.bit("tag");
    fs::write(h.path("bar/media/logo.ai"), &pdf).unwrap();
    let scope = if h.path(".bit").is_dir() { h.path(".bit") } else { h.path(".git/bit") };
    let cache = scope.join("cache/nbit/stat-cache");
    let meta = fs::metadata(h.path("bar/media/logo.ai")).unwrap();
    let ns = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i128;
    #[cfg(unix)]
    let (ctime, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ctime() as i128 * 1_000_000_000 + meta.ctime_nsec() as i128, meta.ino())
    };
    #[cfg(not(unix))]
    let (ctime, ino) = (0i128, 0u64);
    let written = ns(std::time::SystemTime::now()) + 60_000_000_000;
    let warm = |header: &str| {
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        let entry = format!("{}\t{ctime}\t{}\t{ino}\t{old_hash}\tbar/media/logo.ai\n", ns(meta.modified().unwrap()), meta.len());
        fs::write(&cache, format!("{header}\n{written}\n{entry}")).unwrap();
    };
    let modified = |h: &Helper| h.status()["modifiedComponents"].as_array().is_some_and(|a| a.iter().any(|c| c.to_string().contains("bar/foo")));
    // (the cache is read: one in the current format, holding the same entry, would be served)
    warm(STAT_CACHE_HEADER);
    assert!(!modified(&h), "a current-format cache entry is served");
    warm("nbit-stat-cache v2");
    assert!(modified(&h), "the old-hashing cache is dropped and the intact file rehashed");
}

/// The stat cache's current header (bit-core's `stat_cache::HEADER`).
const STAT_CACHE_HEADER: &str = "nbit-stat-cache v3";

/// Issue #238's two PDFs: `sample.pdf` has lone CR bytes and no NUL; `nul.pdf` is the same with three NULs after
/// `stream`. Both are binary to isbinaryfile (`%PDF-`), so neither has its CRs made LF.
fn issue_238_pdfs() -> (Vec<u8>, Vec<u8>) {
    let mut sample = b"%PDF-1.3\n%\xc4\xe5\xf2\xe5\n1 0 obj\n<< /Length 512 >>\nstream\n".to_vec();
    sample.extend((0..512u32).map(|i| match ((i * 37 + 11) % 256) as u8 {
        0 => 1,
        b => b,
    }));
    sample.extend_from_slice(b"\rA\rB\nendstream\nendobj\n%%EOF\n");
    let at = sample.windows(7).position(|w| w == b"stream\n").unwrap() + 7;
    let mut nul = sample.clone();
    nul.splice(at..at, [0u8, 0, 0]);
    assert!(!sample.contains(&0) && sample.contains(&b'\r'));
    (sample, nul)
}

/// Issue #238: snap and tag store a PDF without a NUL byte as is (its lone CRs kept), as the one with NULs; the stored
/// Source hashes to the raw bytes, and an export plus a fresh import brings both back byte for byte, unmodified.
#[test]
fn a_pdf_with_lone_crs_and_no_nul_is_stored_byte_for_byte_on_snap_and_tag() {
    let (sample, nul) = issue_238_pdfs();
    let h = Helper::with_remote(R);
    h.write("bar/index.js", FOO_FIXTURE);
    fs::write(h.path("bar/sample.pdf"), &sample).unwrap();
    fs::write(h.path("bar/nul.pdf"), &nul).unwrap();
    h.bit("add bar -m index.js -i bar/foo");
    let stored = |h: &Helper, at: &str| {
        let cat = h.json(&format!("cat-component bar/foo@{at}"));
        let hash = |name: &str| cat["files"].as_array().unwrap().iter().find(|f| f["relativePath"] == name).and_then(|f| f["file"].as_str()).map(str::to_string).unwrap_or_else(|| panic!("{cat}"));
        (hash("sample.pdf"), hash("nul.pdf"))
    };
    let want = (sha1_bytes(&sample), sha1_bytes(&nul));
    h.bit("snap");
    assert_eq!(stored(&h, "latest"), want, "snap");
    h.write("bar/index.js", &format!("{FOO_FIXTURE}\n// tag\n"));
    h.bit("tag");
    assert_eq!(stored(&h, "latest"), want, "tag");
    assert_eq!(fs::read(h.path("bar/sample.pdf")).unwrap(), sample, "the workspace file is untouched");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo -x"));
    let dir = b.bitmap()["bar/foo"]["rootDir"].as_str().unwrap().to_string();
    assert_eq!(fs::read(b.path(&format!("{dir}/sample.pdf"))).unwrap(), sample);
    assert_eq!(fs::read(b.path(&format!("{dir}/nul.pdf"))).unwrap(), nul);
    let st = b.status();
    assert!(st["modifiedComponents"].as_array().is_none_or(|a| a.is_empty()), "{st}");
}
