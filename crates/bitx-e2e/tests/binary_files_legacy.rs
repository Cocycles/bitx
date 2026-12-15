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
    h.json(&format!("list {R}"))
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .collect()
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
    assert_eq!(
        fs::metadata(h.path("bar/png_fixture.png")).unwrap().len(),
        png().len() as u64
    );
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
