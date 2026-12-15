//! The global virtual store (`BITX_VIRTUAL_STORE`, or `BITX_GVS=1` for one inside the package store): each package,
//! wired to its exact dependencies, is built once in a directory shared by every workspace using that root - CI jobs
//! on one cache volume - and a workspace's `node_modules/.pnpm/<node>` is a symlink into it. Nothing is copied into
//! the workspace; a second workspace (another job) builds nothing new; two installing at once both succeed, leaving
//! no half-built or temporary directories behind. `BITX_GVS=0` turns it off.
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

fn registry(h: &Helper) {
    let reg = h.npm_registry(&[]);
    reg.publish(
        h,
        &Package::new("gvs-a", "1.0.0")
            .manifest(json!({ "dependencies": { "gvs-b": "1.0.0" } }))
            .file("index.js", "module.exports = require('gvs-b');"),
    );
    reg.publish(
        h,
        &Package::new("gvs-b", "1.0.0").file("index.js", "module.exports = 'b';"),
    );
    reg.route_all(h);
    h.keep(reg);
}

/// the shared cache: the package store and the virtual store on one filesystem (hard links don't cross filesystems)
fn cache(h: &Helper) -> (PathBuf, PathBuf) {
    (h.root.join("cache/store"), h.root.join("cache/virtual"))
}

fn env(h: &Helper) -> Vec<(String, String)> {
    let (store, virt) = cache(h);
    vec![
        ("BITX_STORE".into(), store.display().to_string()),
        ("BITX_VIRTUAL_STORE".into(), virt.display().to_string()),
    ]
}

fn install(h: &Helper, line: &str, env: &[(String, String)]) {
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let r = h.run_with(line, &env);
    assert!(r.ok, "{line}:\n{}", r.out);
}

/// `node_modules/.pnpm`'s entry for `name`
fn pnpm_entry(h: &Helper, name: &str) -> PathBuf {
    fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("{name}@"))
        })
        .unwrap_or_else(|| panic!("no .pnpm entry for {name}"))
}

/// the virtual store's node directories (`<2 hex>/<22 hex>`), and anything else in its shards (temporary, set aside)
fn virtual_nodes(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut nodes, mut other) = (Vec::new(), Vec::new());
    for shard in fs::read_dir(root).into_iter().flatten().flatten() {
        for e in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.len() == 22
                && n.chars().all(|c| c.is_ascii_hexdigit())
                && e.path().join(".complete").exists()
            {
                nodes.push(e.path());
            } else {
                other.push(e.path());
            }
        }
    }
    nodes.sort();
    (nodes, other)
}

#[test]
fn packages_link_into_the_shared_virtual_store_and_a_second_workspace_builds_nothing() {
    let h = Helper::new();
    registry(&h);
    let env = env(&h);
    let (_, virt) = cache(&h);
    install(&h, "install gvs-a@1.0.0", &env);
    // .pnpm's entries are links into the virtual store, whose nodes link each other
    for name in ["gvs-a", "gvs-b"] {
        let entry = pnpm_entry(&h, name);
        assert!(
            fs::symlink_metadata(&entry)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{} isn't a link",
            entry.display()
        );
        assert!(
            entry
                .canonicalize()
                .unwrap()
                .starts_with(virt.canonicalize().unwrap()),
            "{} links outside the virtual store",
            entry.display()
        );
    }
    let a = h.path("node_modules/gvs-a").canonicalize().unwrap();
    assert!(a.starts_with(virt.canonicalize().unwrap()));
    assert_eq!(
        fs::read_to_string(a.parent().unwrap().join("gvs-b/index.js")).unwrap(),
        "module.exports = 'b';",
        "gvs-a's dependency is beside it"
    );
    let (nodes, other) = virtual_nodes(&virt);
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    assert!(other.is_empty(), "left behind: {other:?}");

    // another workspace (another CI job on the same cache): the same nodes, nothing built
    let h2 = h.another_workspace("ws2", "my-scope");
    install(&h2, "install gvs-a@1.0.0", &env);
    assert_eq!(virtual_nodes(&virt).0, nodes);
    assert_eq!(
        pnpm_entry(&h2, "gvs-a").canonicalize().unwrap(),
        pnpm_entry(&h, "gvs-a").canonicalize().unwrap()
    );
}

#[test]
fn workspaces_installing_at_once_share_one_build() {
    let h = Helper::new();
    registry(&h);
    let env = env(&h);
    let (_, virt) = cache(&h);
    // the store filled first, so both installs reach the virtual store together
    install(
        &h,
        "install gvs-a@1.0.0",
        &[env[0].clone(), ("BITX_GVS".into(), "0".into())],
    );
    let workspaces: Vec<Helper> = (0..4)
        .map(|i| h.another_workspace(&format!("ws{i}"), "my-scope"))
        .collect();
    std::thread::scope(|s| {
        for w in &workspaces {
            let env = env.clone();
            s.spawn(move || install(w, "install gvs-a@1.0.0", &env));
        }
    });
    let (nodes, other) = virtual_nodes(&virt);
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    assert!(other.is_empty(), "left behind: {other:?}");
    let target = pnpm_entry(&workspaces[0], "gvs-a").canonicalize().unwrap();
    for w in &workspaces {
        assert_eq!(pnpm_entry(w, "gvs-a").canonicalize().unwrap(), target);
        assert!(w.path("node_modules/gvs-a/index.js").exists());
    }
}

#[test]
fn bitx_gvs_0_turns_it_off() {
    let h = Helper::new();
    registry(&h);
    let mut env = env(&h);
    env.push(("BITX_GVS".into(), "0".into()));
    install(&h, "install gvs-a@1.0.0", &env);
    assert!(
        fs::symlink_metadata(pnpm_entry(&h, "gvs-a"))
            .unwrap()
            .is_dir(),
        "a real directory in the workspace"
    );
    assert!(!cache(&h).1.exists());
}

#[test]
fn bitx_gvs_1_puts_it_inside_the_package_store() {
    let h = Helper::new();
    registry(&h);
    let (store, _) = cache(&h);
    install(
        &h,
        "install gvs-a@1.0.0",
        &[
            ("BITX_STORE".into(), store.display().to_string()),
            ("BITX_GVS".into(), "1".into()),
        ],
    );
    let target = pnpm_entry(&h, "gvs-a").canonicalize().unwrap();
    assert!(
        target.starts_with(store.join("virtual").canonicalize().unwrap()),
        "{}",
        target.display()
    );
}

/// A package whose install script runs writes into its own directory: it stays in the workspace, never in the shared
/// store (where it would rewrite what other workspaces - other jobs - are reading), and so do the packages linking it.
#[test]
fn a_package_that_runs_install_scripts_stays_out_of_the_shared_store() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    reg.publish(&h, &Package::new("gvs-built", "1.0.0").manifest(json!({ "scripts": { "postinstall": "node -e \"require('fs').writeFileSync('built.txt', 'x')\"" } })));
    reg.publish(
        &h,
        &Package::new("gvs-uses-built", "1.0.0")
            .manifest(json!({ "dependencies": { "gvs-built": "1.0.0" } })),
    );
    reg.publish(&h, &Package::new("gvs-b", "1.0.0"));
    reg.route_all(&h);
    h.keep(reg);
    let mut env = env(&h);
    env.push(("BIT_ALLOW_SCRIPTS".into(), r#"{"gvs-built": true}"#.into()));
    let (_, virt) = cache(&h);
    install(&h, "install gvs-uses-built@1.0.0 gvs-b@1.0.0", &env);
    assert!(
        h.path("node_modules/gvs-uses-built/node_modules/gvs-built/built.txt")
            .exists()
            || pnpm_entry(&h, "gvs-built")
                .join("node_modules/gvs-built/built.txt")
                .exists(),
        "the script ran"
    );
    for name in ["gvs-built", "gvs-uses-built"] {
        let entry = pnpm_entry(&h, name);
        assert!(
            !fs::symlink_metadata(&entry)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{name} is linked into the shared store"
        );
    }
    assert!(
        fs::symlink_metadata(pnpm_entry(&h, "gvs-b"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "gvs-b, with no scripts, is shared"
    );
    let (nodes, other) = virtual_nodes(&virt);
    assert!(other.is_empty(), "left behind: {other:?}");
    for n in nodes {
        assert!(
            !n.join("node_modules/gvs-built").exists(),
            "gvs-built in the shared store: {}",
            n.display()
        );
    }
}
