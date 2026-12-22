//! `--reuse-capsules` (legacy's): build once, edit files in the build's capsules by hand (a component's file, a
//! dependency in node_modules, a config), then build again in those capsules as they are - no package store clone,
//! no relink, no component file rewritten, and the task cache neither read nor written. Without a build to reuse it
//! fails. `bitx sign --reuse-capsules` does the same in the workspace a `--keep-workspace` sign kept.

use crate::common;

use common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "reuse-scope";

/// One TypeScript component on the node env, with compile reuse on (so a cached compile would hide an edit).
fn ws() -> Helper {
    let h = Helper::with_remote(R);
    let text = h.read("workspace.jsonc");
    let at = "\"teambit.workspace/workspace\": {";
    let i = text.find(at).expect("teambit.workspace/workspace") + at.len();
    h.write("workspace.jsonc", &format!("{}\n    \"compileCache\": true,{}", &text[..i], &text[i..]));
    h.write("comp1/index.ts", "export const comp1 = (): string => 'from-workspace';\n");
    h.bit("add comp1");
    h.bit("env set comp1 teambit.harmony/node");
    h.bit("install");
    h
}

/// The case's capsules roots (one per workspace path).
fn capsules_roots(h: &Helper) -> Vec<PathBuf> {
    let caches = h.root.join("home").join(if cfg!(windows) { "AppData/Local" } else { "Library/Caches" }).join("bitx").join("capsules");
    fs::read_dir(&caches).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// Every file under `dir` (relative path → bytes), node_modules and symlinks left out.
fn files_under(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let r = format!("{rel}{}", e.file_name().to_string_lossy());
            let t = e.file_type().unwrap();
            if t.is_symlink() || e.file_name() == "node_modules" {
                continue;
            }
            if t.is_dir() {
                walk(&e.path(), &format!("{r}/"), out);
            } else {
                out.insert(r, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out);
    out
}

fn dist(h: &Helper) -> String {
    fs::read_to_string(h.path("out/comp1/dist/index.js")).unwrap_or_else(|e| panic!("no out/comp1/dist/index.js: {e}"))
}

#[test]
fn a_rebuild_with_reuse_capsules_runs_on_the_edited_capsules_without_the_task_cache() {
    let h = ws();
    let cache = h.root.join("task-cache");
    let env = [("BITX_TASK_CACHE_DIR", cache.to_str().unwrap()), ("BITX_BUILD_OUTPUT", "all")];
    let first = h.run_with("build -u --dir out", &env);
    assert!(first.ok, "{}", first.out);
    assert!(dist(&h).contains("from-workspace"));
    // the compile's output is in the cache now: a second build reuses it
    let warm = h.run_with("build -u --dir out", &env);
    assert!(warm.ok && warm.out.contains("TSCompiler reused its cached results"), "{}", warm.out);

    // a hand edit in the capsule (not in the workspace)
    let roots = capsules_roots(&h);
    assert_eq!(roots.len(), 1, "{roots:?}");
    let capsule_file = roots[0].join("comp1/index.ts");
    assert!(fs::read_to_string(&capsule_file).unwrap().contains("from-workspace"));
    fs::write(&capsule_file, "export const comp1 = (): string => 'edited-in-capsule';\n").unwrap();
    let cached = files_under(&cache);
    assert!(!cached.is_empty());

    let reused = h.run_with("build -u --dir out --reuse-capsules", &env);
    assert!(reused.ok, "{}", reused.out);
    let line = reused.out.lines().find(|l| l.contains("reusing the capsules in")).unwrap_or_else(|| panic!("no reuse line:\n{}", reused.out));
    assert!(line.contains(&*roots[0].file_name().unwrap().to_string_lossy()), "{line}");
    assert_eq!(reused.out.matches("reusing the capsules in").count(), 1, "{}", reused.out);
    // the edit is what the tasks ran on (a cached compile would have put the workspace's output back), and --dir
    // gets the result
    assert!(dist(&h).contains("edited-in-capsule"), "{}\n{}", dist(&h), reused.out);
    assert!(!reused.out.contains("reused its cached results"), "{}", reused.out);
    assert_eq!(fs::read_to_string(&capsule_file).unwrap(), "export const comp1 = (): string => 'edited-in-capsule';\n");
    // nothing written to the cache
    assert_eq!(files_under(&cache), cached, "--reuse-capsules wrote to the task cache");

    // without the flag the capsules are made afresh from the workspace: the edit is gone
    let fresh = h.run_with("build -u --dir out", &env);
    assert!(fresh.ok, "{}", fresh.out);
    assert!(!fresh.out.contains("reusing the capsules"), "{}", fresh.out);
    assert!(fs::read_to_string(&capsule_file).unwrap().contains("from-workspace"));
    assert!(dist(&h).contains("from-workspace") && !dist(&h).contains("edited-in-capsule"), "{}", dist(&h));
}

#[test]
fn reuse_capsules_without_an_earlier_build_fails() {
    let h = ws();
    let out = h.fails("build -u --dir out --reuse-capsules");
    assert!(out.contains("--reuse-capsules: there's no earlier build to reuse") && out.contains("build once without it first"), "{out}");
    assert!(!h.path("out/comp1").exists());
    // an id the last build didn't build
    h.bit("build -u --dir out");
    h.write("comp2/index.ts", "export const comp2 = (): string => 'comp2';\n");
    h.bit("add comp2");
    h.bit("env set comp2 teambit.harmony/node");
    let out = h.fails("build comp2 --dir out --reuse-capsules");
    assert!(out.contains(&format!("the last build didn't build {R}/comp2")), "{out}");
}

#[test]
fn reuse_capsules_is_in_the_help_of_build_sign_and_ci() {
    let h = Helper::new();
    for cmd in ["build --help", "sign --help", "ci verify --help", "ci pr --help", "ci merge --help"] {
        let out = h.bit(cmd);
        assert!(out.contains("--reuse-capsules"), "{cmd}:\n{out}");
    }
    // ci pr and ci merge take it with --build only
    let out = h.fails("ci pr --reuse-capsules");
    assert!(out.contains("--build"), "{out}");
}

// ---------------------------------------------------------------------------------------------------------------- sign

/// `bitx <line>` in `dir` as the case's user: (succeeded, stdout and stderr).
fn bitx(h: &Helper, dir: &Path, line: &str) -> (bool, String) {
    let out = Command::new(bin()).current_dir(dir).args(line.split_whitespace()).env("HOME", h.root.join("home")).env("USERPROFILE", h.root.join("home")).env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local")).env("CI", "1").envs(toolchain_env()).env_remove("BITX_DEBUG").output().unwrap();
    (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

/// A fresh bare scope connected to the remote.
fn signer(h: &Helper, name: &str) -> PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let out = bitx(h, &dir, &format!("init --bare {name}"));
    assert!(out.0, "{}", out.1);
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// The compiled files under `dir` that contain `text` (a dist's `.js`, not the source).
fn compiled_with(dir: &Path, text: &str) -> Vec<String> {
    files_under(dir).into_iter().filter(|(k, v)| k.contains("dist/") && k.ends_with(".js") && String::from_utf8_lossy(v).contains(text)).map(|(k, _)| k).collect()
}

#[test]
fn sign_reuse_capsules_builds_in_the_kept_workspace_as_it_is() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer = (): string => 'from-snap';\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    let cat = h.bit(&format!("cat-component {R}/comp1"));
    let comp: Value = serde_json::from_str(&cat[cat.find('{').unwrap_or(0)..]).unwrap_or_else(|e| panic!("{e}: {cat}"));
    let id = format!("{R}/comp1@{}", comp["head"].as_str().unwrap());

    // nothing kept yet: nothing to reuse - said, and signed in a new workspace, not kept (sign.rs covers it)
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --reuse-capsules"));
    assert!(ok && out.contains("--reuse-capsules is ignored") && out.contains("--keep-workspace"), "{out}");
    assert!(!scope.join("tmp/.bitx-last-sign").exists());

    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --keep-workspace"));
    assert!(ok, "{out}");
    let kept = PathBuf::from(fs::read_to_string(scope.join("tmp/.bitx-last-sign")).unwrap().trim());
    assert!(kept.join(".bitmap").is_file(), "{}", kept.display());
    let source = files_under(&kept).into_keys().find(|k| k.ends_with("comp1/index.ts") && !k.contains("node_modules")).unwrap_or_else(|| panic!("no comp1/index.ts in {}", kept.display()));
    fs::write(kept.join(&source), "export const answer = (): string => 'edited-in-workspace';\n").unwrap();

    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --reuse-capsules"));
    assert!(ok, "{out}");
    assert!(out.contains(&format!("reusing the sign workspace {}", kept.display())), "{out}");
    // the edit stayed (nothing checked out over it) and is what was compiled
    assert!(fs::read_to_string(kept.join(&source)).unwrap().contains("edited-in-workspace"));
    assert!(!compiled_with(&kept, "edited-in-workspace").is_empty(), "{out}");
    // the reused workspace is kept for the next edit
    assert!(kept.is_dir());
}
