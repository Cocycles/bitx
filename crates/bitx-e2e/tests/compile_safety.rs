//! A component imported into a workspace that also has it installed as a package (a dependency of something else):
//! compiling it - `bitx compile`, the import's own install, a running `bitx watch` - writes its dist into the
//! component's own linked package only, never through the installed package's link into `node_modules/.pnpm`
//! (whose files are the package store's: hard links on Linux, clones on macOS). Removing the component links the
//! installed package back.
//!
//! Each case has a private package store (`$HOME/.bitx/store` a directory of its own, not the shared one the harness
//! links): the store's files are compared byte for byte before and after. The component package comes from the
//! case's scope directory (offline).

use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const R: &str = "remote-scope";
const PKG: &str = "node_modules/@remote-scope/comp1";

/// comp1 tagged and exported to the scope directory `remote-scope`, then a second workspace with comp1 installed as
/// the package `@remote-scope/comp1` (from the scope's tarball), in a store of the case's own.
fn installed_as_package() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    let store = h.root.join("home/.bitx/store");
    unlink(&store);
    fs::create_dir_all(&store).unwrap();
    no_bit_cloud(&h);
    populate_compiled(&h, R, 1);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("install @{R}/comp1"));
    assert!(
        fs::symlink_metadata(b.path(PKG))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the package isn't installed as a link"
    );
    (h, b)
}

/// Every file under `dir` (links not followed: a link is its target), by relative path.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let ft = e.file_type().unwrap();
            let rel = p.strip_prefix(dir).unwrap().to_path_buf();
            if ft.is_symlink() {
                out.insert(
                    rel,
                    fs::read_link(&p)
                        .unwrap()
                        .to_string_lossy()
                        .as_bytes()
                        .to_vec(),
                );
            } else if ft.is_dir() {
                stack.push(p);
            } else {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// The installed package's files in `.pnpm` and the case's whole store.
fn installed_state(b: &Helper) -> (BTreeMap<PathBuf, Vec<u8>>, BTreeMap<PathBuf, Vec<u8>>) {
    (snapshot(&installed_dir(b)), store_state(b))
}

fn installed_dir(b: &Helper) -> PathBuf {
    let pnpm = b.path("node_modules/.pnpm");
    fs::read_dir(&pnpm)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("@remote-scope+comp1@")
        })
        .expect("comp1 in .pnpm")
}

fn store_state(b: &Helper) -> BTreeMap<PathBuf, Vec<u8>> {
    snapshot(&b.root.join("home/.bitx/store"))
}

/// The component's own linked package: a real directory whose package.json is the generated one.
fn assert_component_link(b: &Helper) {
    let meta = fs::symlink_metadata(b.path(PKG)).unwrap();
    assert!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "{PKG} isn't the component's own directory"
    );
    let pj: Value = serde_json::from_str(&b.read(&format!("{PKG}/package.json"))).unwrap();
    assert_eq!(pj["_bit_local"], true, "{pj}");
}

/// Source the published build doesn't have: compiling it writes new output.
fn edit(b: &Helper, marker: &str) {
    b.write(
        "remote-scope/comp1/index.js",
        &format!("module.exports = () => '{marker}';"),
    );
}

/// (the import's install prunes the installed package - nothing needs it now: the store is what's left to compare;
/// the install fetches the component's own dependencies from npm)
#[test]
fn import_then_compile_leaves_the_store_untouched() {
    let (_h, b) = installed_as_package();
    let before = store_state(&b);
    b.bit(&format!("import {R}/comp1"));
    assert_component_link(&b);
    edit(&b, "edited-in-ws2");
    b.bit("compile");
    assert!(b
        .read(&format!("{PKG}/dist/index.js"))
        .contains("edited-in-ws2"));
    // (the install adds the component's own dependencies to the store: what was there stays as it was)
    let after = store_state(&b);
    assert!(
        before.iter().all(|(p, bytes)| after.get(p) == Some(bytes)),
        "a store file changed"
    );
}

#[test]
fn import_without_install_then_compile_leaves_the_installed_package_untouched() {
    let (_h, b) = installed_as_package();
    let before = installed_state(&b);
    b.bit(&format!("import {R}/comp1 -x"));
    assert_component_link(&b);
    edit(&b, "edited-in-ws2");
    b.bit("compile");
    assert!(b
        .read(&format!("{PKG}/dist/index.js"))
        .contains("edited-in-ws2"));
    assert!(
        before == installed_state(&b),
        "the installed package or the store changed"
    );
}

/// The race a watcher hits: it compiles a newly imported component before its link replaced the installed
/// package's. Compile links it first.
#[test]
fn compiling_while_the_installed_link_is_still_there_links_the_component_first() {
    let (_h, b) = installed_as_package();
    let installed_link = fs::read_link(b.path(PKG)).unwrap();
    let before = installed_state(&b);
    b.bit(&format!("import {R}/comp1 -x"));
    fs::remove_dir_all(b.path(PKG)).unwrap();
    symlink(&installed_link, b.path(PKG)).unwrap();
    edit(&b, "compiled-over-the-link");
    b.bit("compile");
    assert_component_link(&b);
    assert!(b
        .read(&format!("{PKG}/dist/index.js"))
        .contains("compiled-over-the-link"));
    assert!(
        before == installed_state(&b),
        "the installed package or the store changed"
    );
}

struct Watcher(Child);

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// No compile writing the package (`<pkg>/.dist-*`) for 1.5 s straight: longer than the watcher's poll interval.
fn wait_until_quiet(b: &Helper) {
    let (start, mut quiet_since) = (Instant::now(), Instant::now());
    while quiet_since.elapsed() < Duration::from_millis(1500)
        && start.elapsed() < Duration::from_secs(30)
    {
        if fs::read_dir(b.path(PKG))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".dist-"))
        {
            quiet_since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `relative` has `needle`, and the compile that wrote it is done: its temporary output (`<pkg>/.dist-*`, synced into
/// dist file by file and removed last) is gone - the package dir isn't still being written when the test changes it.
fn wait_for(b: &Helper, relative: &str, needle: &str) -> bool {
    let start = Instant::now();
    let compiling = || {
        fs::read_dir(b.path(PKG))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".dist-"))
    };
    while start.elapsed() < Duration::from_secs(30) {
        if fs::read_to_string(b.path(relative)).is_ok_and(|s| s.contains(needle)) && !compiling() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn a_watcher_compiling_an_imported_component_leaves_the_installed_package_untouched() {
    let (_h, b) = installed_as_package();
    let installed_link = fs::read_link(b.path(PKG)).unwrap();
    let before = installed_state(&b);
    let log = fs::File::create(b.root.join("watch.log")).unwrap();
    let child = Command::new(bin())
        .current_dir(&b.ws)
        .arg("watch")
        .env("HOME", b.root.join("home"))
        .env("USERPROFILE", b.root.join("home"))
        .env(
            "LOCALAPPDATA",
            b.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    let _w = Watcher(child);
    std::thread::sleep(Duration::from_secs(3));
    b.bit(&format!("import {R}/comp1 -x"));
    edit(&b, "watched-once");
    assert!(
        wait_for(&b, &format!("{PKG}/dist/index.js"), "watched-once"),
        "{}",
        fs::read_to_string(b.root.join("watch.log")).unwrap_or_default()
    );
    assert_component_link(&b);
    // (a late duplicate of the change - the watcher's once-a-second poll backs the OS events up - may still be
    // compiling: the package is swapped once it's done)
    wait_until_quiet(&b);
    // the installed package's link back (the race), then a change: the watcher links the component first
    fs::remove_dir_all(b.path(PKG)).unwrap();
    symlink(&installed_link, b.path(PKG)).unwrap();
    edit(&b, "watched-twice");
    assert!(
        wait_for(&b, &format!("{PKG}/dist/index.js"), "watched-twice"),
        "{}",
        fs::read_to_string(b.root.join("watch.log")).unwrap_or_default()
    );
    assert_component_link(&b);
    assert!(
        before == installed_state(&b),
        "the installed package or the store changed"
    );
}

/// The installed package at the component's name again: a link into .pnpm, its published package.json.
fn assert_installed_link(b: &Helper) {
    assert!(
        fs::symlink_metadata(b.path(PKG))
            .unwrap()
            .file_type()
            .is_symlink(),
        "{PKG} isn't the installed package's link"
    );
    let pj: Value = serde_json::from_str(&b.read(&format!("{PKG}/package.json"))).unwrap();
    assert_ne!(pj["_bit_local"], true, "{pj}");
    assert_eq!(pj["version"], "0.0.1", "{pj}");
}

#[test]
fn remove_links_the_installed_package_back() {
    let (_h, b) = installed_as_package();
    let before = installed_state(&b);
    // (-x: an install would prune the installed package, nothing needing it any more - nothing to link back)
    b.bit(&format!("import {R}/comp1 -x"));
    edit(&b, "edited");
    b.bit("compile");
    // (--force: the edit made it modified)
    b.bit(&format!("remove {R}/comp1 --silent --force"));
    assert_installed_link(&b);
    assert!(
        before == installed_state(&b),
        "the installed package or the store changed"
    );
}

#[test]
fn delete_links_the_installed_package_back() {
    let (_h, b) = installed_as_package();
    b.bit(&format!("import {R}/comp1 -x"));
    b.bit(&format!("delete {R}/comp1 --silent"));
    assert_installed_link(&b);
}

/// Repairing an installed package something wrote into: `install --force` materializes every package from the
/// store again (a plain install, with nothing changed, leaves node_modules as it is).
#[test]
fn install_force_repairs_a_package_copy_written_into() {
    let (_h, b) = installed_as_package();
    let before = installed_state(&b);
    let file = installed_dir(&b).join("node_modules/@remote-scope/comp1/dist/index.js");
    // (a new file in its place: the store's own stays as it was, whatever links it)
    fs::remove_file(&file).unwrap();
    fs::write(&file, "corrupted").unwrap();
    b.bit("install");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "corrupted",
        "a plain install repaired it: update this case"
    );
    b.bit("install --force");
    assert!(
        before == installed_state(&b),
        "install --force didn't restore the package from the store"
    );
}
