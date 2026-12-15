//! Commands that install as a side effect, when the package manager fails (e2e/harmony/pkg-manager-errors.e2e.ts):
//! comp1 depends on a package that doesn't exist on the registry (`bit-non-exist-pkg@1.0.0`); `checkout`, `switch`
//! and `import` must not throw, and surface the package manager's error (the registry's 404).
//!
//! Translation notes: `populateComponents(1, false)` = comp1 written and added without linking. Each case builds
//! its own fixture instead of `cloneWorkspace`/`getClonedWorkspace`. "should not throw" = the command exits 0 and
//! its work is done (the component at the version/lane asked for); legacy's "Installation Error" + "404" = the
//! registry's `404` in the output. The install goes to the public registry (registry.npmjs.org returns 404 for the
//! package); legacy's goes to node-registry.bit.cloud, same answer.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// The describe's `before`: comp1 with the missing package, tagged twice (0.0.1, 0.0.2) and exported.
fn after_export() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("deps set comp1 bit-non-exist-pkg@1.0.0");
    h.bit("tag --ignore-issues *");
    h.bit("tag --unmodified --ignore-issues *");
    h.bit("export");
    h
}

fn bitmap_version(h: &Helper) -> String {
    h.bitmap()["comp1"]["version"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// 'bit checkout' > 'should not throw, instead, should show the error in the output'
#[test]
fn checkout_does_not_throw_and_shows_the_install_error() {
    let h = after_export();
    let r = h.run("checkout 0.0.1 comp1");
    assert!(r.ok, "checkout threw:\n{}", r.out);
    assert_eq!(bitmap_version(&h), "0.0.1");
    assert!(
        r.out.contains("404"),
        "the package manager's error isn't shown:\n{}",
        r.out
    );
}

/// 'bit switch' > 'should not throw'
#[test]
fn switch_does_not_throw_and_shows_the_install_error() {
    let h = after_export();
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    let r = h.run("switch main");
    assert!(r.ok, "switch threw:\n{}", r.out);
    assert_eq!(bitmap_version(&h), "0.0.2");
    assert!(
        r.out.contains("404"),
        "the package manager's error isn't shown:\n{}",
        r.out
    );
}

/// 'bit import' > 'should not throw'
#[test]
fn import_does_not_throw_and_shows_the_install_error() {
    let h = after_export();
    let h2 = h.another_workspace("ws2", R);
    let r = h2.run(&format!("import {R}/comp1"));
    assert!(r.ok, "import threw:\n{}", r.out);
    assert!(
        h2.bitmap()["comp1"].is_object(),
        "comp1 isn't imported: {}",
        h2.bitmap()
    );
    assert!(
        r.out.contains("404"),
        "the package manager's error isn't shown:\n{}",
        r.out
    );
}
