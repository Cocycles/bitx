//! Scope directories as remotes: export to one, import into a fresh workspace (the base of most e2e scenarios).

use crate::common;

use common::Helper;

#[test]
fn an_exported_component_imports_into_another_workspace() {
    let a = Helper::with_remote("remote-scope");
    a.bar_foo();
    a.bit("tag");
    a.bit("export");
    assert_eq!(
        a.listed("remote-scope/bar/foo")["stagedVersions"],
        0,
        "nothing left to export"
    );
    let b = a.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/bar/foo");
    let e = b.listed("remote-scope/bar/foo");
    assert_eq!(e["localVersion"], "0.0.1", "{e}");
    assert!(
        b.path("remote-scope/bar/foo/foo.js").is_file()
            || b.bitmap()["bar/foo"]["rootDir"].is_string(),
        "files written: {}",
        b.bitmap()
    );
}
