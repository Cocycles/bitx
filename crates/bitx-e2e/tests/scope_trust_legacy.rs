//! Workspace scope-trust gate around aspect loading (e2e/harmony/scope-trust.e2e.ts): an env exported from one
//! workspace (its module writes a marker file when `BIT_SCOPE_TRUST_TEST_MARKER` is set) and a consumer component
//! using it; a second workspace under another owner (`other-owner.app`) imports the consumer, with
//! `trustedScopes: []` (the env's scope refused: the env isn't loaded and the refusal names the scope) or with
//! `trustedScopes: [<env scope>]` while the consumer lives in another, untrusted scope (imported, the env loaded).
//! Assertions are on the marker file, the import's exit code and the identifying part of its message.
//!
//! Translation notes:
//! - Legacy runs both describes only with `supportNpmCiRegistryTesting`: the consumer workspace installs the env as a
//!   package from legacy's private Verdaccio (`NpmCiRegistry`), and that is how the env's module gets loaded. Here
//!   the bare `file://` remote builds the env on tag and serves its package, so the import installs it from there.
//! - `Helper({ scopesOptions: { remoteScopeWithDot: true } })`: the remote `ci.remote-scope`.
//! - `env.setEmptyEnv()` + the marker source: `empty-env/{empty-env.bit-env.ts,index.ts}`, added, `env set empty-env
//!   teambit.envs/env`. `populateComponents(1, false)`: one comp1 (no dependencies to rewire). `setEnv`: `env set`.
//! - `getNewBareScope('-comp-remote')` + the cross-linked `addRemoteScope` calls: a second bare scope, connected to
//!   the workspace and wired both ways with the first one (their scope.json remotes).
//! - `setScope(compRemote, 'comp1')`: bitx has no `scope` command; comp1 is added with `add comp1 --scope
//!   <compRemote>`.
//! - `addKeyValToWorkspace(key, val)`: the key under workspace.jsonc's `teambit.workspace/workspace`.
//! - `process.env[MARKER_ENV_VAR]` (inherited by every spawned bit): the variable set on each bitx run of the case.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const R: &str = "ci.remote-scope";
const COMP_REMOTE: &str = "ci.remote-scope-comp-remote";
const MARKER_ENV_VAR: &str = "BIT_SCOPE_TRUST_TEST_MARKER";

const ENV_WITH_MARKER_SOURCE: &str = r#"
import * as fs from 'fs';
const marker = process.env.BIT_SCOPE_TRUST_TEST_MARKER;
if (marker) {
  try { fs.writeFileSync(marker, 'env-module-loaded'); } catch (e) { /* best effort */ }
}
export class EmptyEnv {}
export default new EmptyEnv();
"#;

/// `bit <args>` in `h`'s workspace with the marker variable set.
fn run(h: &Helper, marker: &Path, args: &[&str]) -> Run {
    let o = Command::new(bin())
        .current_dir(&h.ws)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env(MARKER_ENV_VAR, marker)
        .output()
        .unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
        ok: o.status.success(),
    }
}

fn ok(h: &Helper, marker: &Path, args: &[&str]) -> String {
    let r = run(h, marker, args);
    assert!(r.ok, "bit {args:?} failed:\n{}", r.out);
    r.out
}

/// Add the remote `name` (at `to`) to the bare scope `from`'s scope.json.
fn wire(from: &Path, name: &str, to: &Path) {
    let p = from.join("scope.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][name] = Value::String(format!("file://{}", to.display()));
    std::fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `workspaceJsonc.addKeyValToWorkspace(key, val)`: a line under `"teambit.workspace/workspace": {`.
fn add_key_val_to_workspace(h: &Helper, key: &str, val: &str) {
    let s = h.read("workspace.jsonc");
    let anchor = "\"teambit.workspace/workspace\": {";
    let at = s.find(anchor).expect("workspace aspect in workspace.jsonc") + anchor.len();
    h.write(
        "workspace.jsonc",
        &format!("{}\n    \"{key}\": {val},{}", &s[..at], &s[at..]),
    );
}

/// `workspaceJsonc.addKeyValToWorkspace('defaultScope', v)`: the existing defaultScope replaced.
fn set_default_scope(h: &Helper, scope: &str) {
    let s = h.read("workspace.jsonc");
    let at = s.find("\"defaultScope\"").expect("defaultScope");
    let end = at + s[at..].find(',').unwrap();
    h.write(
        "workspace.jsonc",
        &format!("{}\"defaultScope\": \"{scope}\"{}", &s[..at], &s[end..]),
    );
}

/// The publisher: the marker env and comp1 on it (comp1 in `comp_scope` when given), installed, compiled, tagged
/// and exported.
fn publish(marker: &Path, comp_scope: Option<&str>) -> Helper {
    let h = Helper::with_remote(R);
    if comp_scope.is_some() {
        let comp_remote = h.remote(COMP_REMOTE);
        let env_remote = h.remote(R);
        wire(&comp_remote, R, &env_remote);
        wire(&env_remote, COMP_REMOTE, &comp_remote);
    }
    h.write("empty-env/empty-env.bit-env.ts", ENV_WITH_MARKER_SOURCE);
    h.write(
        "empty-env/index.ts",
        "export { EmptyEnv } from './empty-env.bit-env';",
    );
    ok(&h, marker, &["add", "empty-env"]);
    ok(&h, marker, &["env", "set", "empty-env", "teambit.envs/env"]);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    match comp_scope {
        Some(s) => ok(&h, marker, &["add", "comp1", "--scope", s]),
        None => ok(&h, marker, &["add", "comp1"]),
    };
    ok(&h, marker, &["env", "set", "comp1", "empty-env"]);
    ok(&h, marker, &["install"]);
    ok(&h, marker, &["compile"]);
    ok(&h, marker, &["tag"]);
    ok(&h, marker, &["export"]);
    h
}

/// The consumer workspace (defaultScope `other-owner.app`, `trustedScopes: <trusted>`), the marker cleared, then the
/// import of `id`: (publisher, consumer, marker, import run).
fn consume(comp_scope: Option<&str>, trusted: &str, id: &str) -> (Helper, Helper, PathBuf, Run) {
    // one marker per call: the tests sharing a setup run at once, and one's clear mustn't delete the other's
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    let marker = std::env::temp_dir().join(format!(
        "bit-scope-trust-marker-{}-{n}-{}.txt",
        std::process::id(),
        id.replace('/', "_")
    ));
    let _ = std::fs::remove_file(&marker);
    let h = publish(&marker, comp_scope);
    let w = h.another_workspace("consumer", "my-scope");
    set_default_scope(&w, "other-owner.app");
    add_key_val_to_workspace(&w, "trustedScopes", trusted);
    let _ = std::fs::remove_file(&marker);
    assert!(!marker.exists(), "marker should be absent before import");
    let r = run(&w, &marker, &["import", id]);
    (h, w, marker, r)
}

/// `workspace scope-trust gate around aspect loading`: `trustedScopes: []`, `import <remote>/comp1`.
fn untrusted() -> (Helper, Helper, PathBuf, Run) {
    consume(None, "[]", &format!("{R}/comp1"))
}

/// `workspace scope-trust gate: trusted env in a different scope than the consumer`: only the env's scope trusted,
/// `import <compRemote>/comp1`.
fn trusted_env_other_scope() -> (Helper, Helper, PathBuf, Run) {
    consume(
        Some(COMP_REMOTE),
        &format!("[\"{R}\"]"),
        &format!("{COMP_REMOTE}/comp1"),
    )
}

/// workspace scope-trust gate around aspect loading › does not load the env from a scope outside the trust list
#[test]
#[ignore = "bitx missing: the workspace's trustedScopes gate (the untrusted env is installed from the file scope and loaded)"]
fn an_untrusted_env_is_not_loaded() {
    let (_h, _w, marker, _r) = untrusted();
    assert!(
        !marker.exists(),
        "env module loaded; marker at {}",
        marker.display()
    );
    let _ = std::fs::remove_file(&marker);
}

/// workspace scope-trust gate around aspect loading › surfaces a refusal message naming the scope that isn't on the
/// trust list
#[test]
#[ignore = "bitx missing: the workspace's trustedScopes gate (no refusal naming the untrusted scope)"]
fn the_refusal_names_the_untrusted_scope() {
    let (_h, _w, marker, r) = untrusted();
    let _ = std::fs::remove_file(&marker);
    assert!(
        r.out
            .to_lowercase()
            .contains("isn't on the workspace's trusted list"),
        "{}",
        r.out
    );
}

/// workspace scope-trust gate: trusted env in a different scope than the consumer › imports successfully (no error
/// about untrusted scopes)
#[test]
fn imports_when_only_the_env_scope_is_trusted() {
    let (_h, w, marker, r) = trusted_env_other_scope();
    let _ = std::fs::remove_file(&marker);
    assert!(r.ok, "{}", r.out);
    assert!(
        !r.out
            .to_lowercase()
            .contains("isn't on the workspace's trusted list"),
        "{}",
        r.out
    );
    assert!(
        w.bitmap().as_object().unwrap().keys().any(|k| k == "comp1"),
        "{}",
        w.read(".bitmap")
    );
}

/// workspace scope-trust gate: trusted env in a different scope than the consumer › loads the env from the trusted
/// scope
#[test]
fn loads_the_env_from_the_trusted_scope() {
    let (_h, _w, marker, _r) = trusted_env_other_scope();
    let loaded = marker.exists();
    let _ = std::fs::remove_file(&marker);
    assert!(
        loaded,
        "env module did not load; expected marker at {}",
        marker.display()
    );
}
