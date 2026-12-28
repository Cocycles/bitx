//! A component's dependency graph recorded an integrity the registry doesn't serve for that version (the component
//! was snapped against a company mirror that repacked an old package: thenify-all@1.6.0 recorded as
//! `sha512-rbjkfo2g…` where npm serves `sha512-RNxQH…`). Legacy hands pnpm such graphs and pnpm resolves them again
//! from the registry, so `bit install` installs what the registry publishes; so does `bitx install`, saying so and
//! recording the registry's integrity in bit.lock. The workspace's own lockfile stays strict: a bit.lock integrity
//! no tarball matches still needs `--accept-registry-integrity`.

use crate::common;

use common::*;
use std::fs;
use std::io::{Read, Write};

const PKG: &str = "@gi/pkg";
/// an integrity no tarball has
const BOGUS: &str = "sha512-rbjkfo2g96LfZu27yDrB/JXQUxj/zl9cpxSkhTzaE21MxmYAlc27AiyKrkIWS8l0DJZOon/tNneDe0BI3EKPmg==";

/// Every scope object containing `from`, rewritten with `to` in its place (header length updated, same hash/path);
/// how many.
fn replace_in_objects(h: &Helper, from: &str, to: &str) -> usize {
    let mut n = 0;
    for dir in fs::read_dir(h.path(".bit/objects")).unwrap().flatten() {
        for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let mut plain = Vec::new();
            if flate2::read::ZlibDecoder::new(fs::File::open(f.path()).unwrap()).read_to_end(&mut plain).is_err() {
                continue;
            }
            let Some(nul) = plain.iter().position(|b| *b == 0) else { continue };
            let body = String::from_utf8_lossy(&plain[nul + 1..]).to_string();
            if !body.contains(from) {
                continue;
            }
            let header = String::from_utf8_lossy(&plain[..nul]).to_string();
            let body = body.replace(from, to);
            let prefix = header.rsplit_once(' ').unwrap().0;
            let mut out = format!("{prefix} {}\0", body.len()).into_bytes();
            out.extend_from_slice(body.as_bytes());
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&out).unwrap();
            fs::write(f.path(), e.finish().unwrap()).unwrap();
            n += 1;
        }
    }
    n
}

/// A workspace whose comp1 uses @gi/pkg, tagged (its graph recorded), then that graph's integrity for @gi/pkg made
/// one the registry doesn't serve; node_modules gone. The registry's own integrity.
fn tagged_with_a_foreign_graph_integrity() -> (Helper, String) {
    let h = Helper::new();
    let reg = h.npm_registry(&["@gi", "@types"]);
    reg.publish(&h, &Package::new(PKG, "1.0.0"));
    // the default env's dev packages: a component's graph is recorded only when its whole tree is installed
    for (name, version) in [("@types/jest", "26.0.20"), ("@types/node", "22.10.5")] {
        reg.publish(&h, &Package::new(name, version));
    }
    let published = reg.packument(PKG).unwrap()["versions"]["1.0.0"]["dist"]["integrity"].as_str().unwrap().to_string();
    h.keep(reg);
    h.write("comp1/index.js", &format!("module.exports = require('{PKG}');\n"));
    h.bit("add comp1");
    h.bit(&format!("install {PKG} @types/jest@26.0.20 @types/node@22.10.5"));
    h.bit("tag -m first");
    assert!(replace_in_objects(&h, &published, BOGUS) >= 1, "no stored graph records {PKG}'s integrity");
    fs::remove_dir_all(h.path("node_modules")).unwrap();
    (h, published)
}

#[test]
fn a_graph_integrity_the_registry_does_not_serve_is_replaced_by_the_registrys() {
    let (h, published) = tagged_with_a_foreign_graph_integrity();
    let _ = fs::remove_file(h.path("bit.lock"));
    let out = h.bit("install");
    // one line, naming the package
    assert!(out.contains(&format!("1 package's locked integrity replaced by the registry's ({PKG}@1.0.0)")) && out.contains("review bit.lock"), "{out}");
    assert!(h.path(&format!("node_modules/{PKG}/package.json")).exists());
    // recorded in bit.lock: the next install has nothing to accept
    assert!(h.read("bit.lock").contains(&published), "{}", h.read("bit.lock"));
    let again = h.bit("install");
    assert!(!again.contains("locked integrity replaced"), "{again}");
}

#[test]
fn a_bit_lock_integrity_the_registry_does_not_serve_still_needs_the_flag() {
    let (h, published) = tagged_with_a_foreign_graph_integrity();
    // the workspace's own lockfile records the bogus one: strict
    let lock = h.read("bit.lock");
    assert!(lock.contains(&published), "{lock}");
    h.write("bit.lock", &lock.replace(&published, BOGUS));
    let out = h.fails("install");
    // said plainly, without the URLs and digests (--verbose has them)
    assert!(
        out.contains("integrity check failed: the locked tarball isn't the registry's; the registry's copy verifies against its published integrity; run `")
            && out.contains(" install --accept-registry-integrity` to use the registry's (recorded in bit.lock)"),
        "{out}"
    );
    assert!(!out.contains("the registry publishes"), "{out}");
    let verbose = h.fails("install --verbose");
    assert!(verbose.contains("the registry publishes sha512 ") && verbose.contains("got "), "{verbose}");
    let out = h.bit("install --accept-registry-integrity");
    assert!(out.contains(&format!("1 package's locked integrity replaced by the registry's ({PKG}@1.0.0)")), "{out}");
}
