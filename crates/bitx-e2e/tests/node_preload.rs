//! What a host preloads into every Node process bitx starts (Bit Cloud's network guard and env scrub, loaded with
//! `--require`): `NODE_OPTIONS` reaches them untouched, `BITX_NODE_OPTIONS` goes first in it, and `BITX_COMMAND`
//! names the bitx command (what the preloads read from legacy's `process.argv[2]`). A preload that records where it
//! ran shows it: the app `bitx run` starts in Bit's runtime and what that app forks, a package-script app's
//! scripts, and a package's test script under `bitx test`.

use crate::common;

use common::*;
use std::path::PathBuf;

/// A process's NODE_OPTIONS as given: without the preload bitx appends to drop the punycode deprecation (node_env.rs).
fn given(rec: &Value) -> String {
    let o = rec["nodeOptions"].as_str().unwrap_or_default();
    match o.rfind(" --require ") {
        Some(i) if o[i..].contains("no-punycode-warning.cjs") => o[..i].to_string(),
        _ => o.to_string(),
    }
}

/// A preload appending `{ preload, pid, command, script, nodeOptions }` to `$PRELOAD_LOG` (outside the workspace).
fn preload(h: &Helper, name: &str) -> PathBuf {
    let p = h.path("..").join(format!("{name}.cjs"));
    std::fs::write(
        &p,
        format!(
            "require('fs').appendFileSync(process.env.PRELOAD_LOG, JSON.stringify({{ preload: '{name}', pid: process.pid, command: process.env.BITX_COMMAND || null, script: process.argv[1] || null, nodeOptions: process.env.NODE_OPTIONS || '' }}) + '\\n');\n"
        ),
    )
    .unwrap();
    p
}

fn records(log: &PathBuf) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn has_node() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Bit's framework as a stand-in: `loadBit` forks a server process, waits for it, and ends the run.
fn stand_in_bit(h: &Helper) {
    h.write(
        "node_modules/@teambit/bit/package.json",
        &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string(),
    );
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        "const { fork } = require('child_process');\nconst path = require('path');\nexports.loadBit = async () => {\n  await new Promise((r) => fork(path.join(__dirname, 'server.js')).on('exit', r));\n  process.exit(0);\n};\n",
    );
    h.write(
        "node_modules/@teambit/bit/dist/server.js",
        "process.exit(0);\n",
    );
    h.write(
        "my-app/my-app.bit-app.js",
        "module.exports = { name: 'my-app' };\n",
    );
    h.write(
        "my-app/index.js",
        "module.exports = require('./my-app.bit-app.js');\n",
    );
    h.bit("add my-app");
}

/// `bitx run`: the app's Node process (Bit's runtime loading the app) and what it forks both run the host's preload
/// first - `BITX_NODE_OPTIONS` before the caller's own `NODE_OPTIONS`, both kept - with `BITX_COMMAND=run`.
#[test]
fn bitx_run_apps_get_the_preload_first_and_the_command() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let (guard, user) = (preload(&h, "guard"), preload(&h, "user"));
    let log = h.path("..").join("preload.log");
    let prefix = format!("--require {}", guard.display());
    let users = format!("--require {}", user.display());
    let r = h.run_with(
        "run my-app --skip-compile --no-browser",
        &[
            ("BITX_NODE_OPTIONS", &prefix),
            ("NODE_OPTIONS", &users),
            ("PRELOAD_LOG", &log.to_string_lossy()),
            ("BITX_BIT_CLOUD", "off"),
        ],
    );
    let recs = records(&log);
    let scripts: Vec<String> = recs
        .iter()
        .filter(|r| r["preload"] == "guard")
        .filter_map(|r| r["script"].as_str().map(String::from))
        .collect();
    assert!(
        scripts.iter().any(|s| s.contains("bitx-run-")),
        "the app's process: {recs:?}\n{}",
        r.out
    );
    assert!(
        scripts.iter().any(|s| s.ends_with("server.js")),
        "what the app forked: {recs:?}\n{}",
        r.out
    );
    for rec in &recs {
        assert_eq!(rec["command"], "run", "{rec}");
        assert_eq!(given(rec), format!("{prefix} {users}"), "{rec}");
    }
    // per process: the guard ran before the caller's preload
    for pid in recs
        .iter()
        .filter_map(|r| r["pid"].as_u64())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let order: Vec<&str> = recs
            .iter()
            .filter(|r| r["pid"].as_u64() == Some(pid))
            .filter_map(|r| r["preload"].as_str())
            .collect();
        assert_eq!(order, vec!["guard", "user"], "{recs:?}");
    }
}

/// A manifest workspace with a package-script app (`predev`, `dev`) and a package with a test script.
fn manifest_workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        r#"{ "name": "root", "private": true, "workspaces": ["apps/*", "packages/*"] }"#,
    );
    h.write(
        "apps/web/package.json",
        r#"{ "name": "web", "version": "1.0.0", "main": "index.js", "dependencies": { "next": "^16.0.0" },
            "scripts": { "predev": "node -e \"console.log('predev ran')\"", "dev": "node serve.js" } }"#,
    );
    h.write("apps/web/index.js", "module.exports = {};\n");
    h.write("apps/web/serve.js", "console.log('dev ran');\n");
    h.write("packages/money/package.json", r#"{ "name": "money", "version": "1.0.0", "main": "index.js", "scripts": { "test": "node -e \"console.log('money tests ran')\"" } }"#);
    h.write("packages/money/index.js", "module.exports = {};\n");
    h.write(
        "packages/money/index.spec.js",
        "// the package's test script runs its specs\n",
    );
    h
}

/// Without `BITX_NODE_OPTIONS`, the caller's `NODE_OPTIONS` reaches the Node processes of a package-script app's
/// scripts as it was given: bitx never drops or rewrites it.
#[test]
fn node_options_reach_a_package_script_apps_processes_unchanged() {
    if !has_node() {
        return;
    }
    let h = manifest_workspace();
    let user = preload(&h, "user");
    let log = h.path("..").join("preload.log");
    let opts = format!("--require {}", user.display());
    let out = h.run_with(
        "run web --skip-compile",
        &[
            ("NODE_OPTIONS", &opts),
            ("PRELOAD_LOG", &log.to_string_lossy()),
        ],
    );
    assert!(out.ok && out.out.contains("dev ran"), "{}", out.out);
    let recs = records(&log);
    assert!(
        recs.iter().any(|r| r["script"]
            .as_str()
            .is_some_and(|s| s.ends_with("serve.js"))),
        "{recs:?}"
    );
    assert!(recs.len() >= 2, "predev's node and dev's: {recs:?}");
    for rec in &recs {
        assert_eq!(given(rec), opts, "{rec}");
        assert_eq!(rec["command"], "run", "{rec}");
    }
}

/// `bitx test` running a package's test script: the preload runs in its Node process, `BITX_COMMAND=test`.
#[test]
fn bitx_test_scripts_get_the_preload() {
    if !has_node() {
        return;
    }
    let h = manifest_workspace();
    let guard = preload(&h, "guard");
    let log = h.path("..").join("preload.log");
    let prefix = format!("--require {}", guard.display());
    let r = h.run_with(
        "test money",
        &[
            ("BITX_NODE_OPTIONS", &prefix),
            ("PRELOAD_LOG", &log.to_string_lossy()),
        ],
    );
    assert!(r.out.contains("money tests ran"), "{}", r.out);
    let recs = records(&log);
    assert!(!recs.is_empty(), "{}", r.out);
    // first in NODE_OPTIONS; the caller's own (a CI runner's --max-old-space-size) follow it
    assert!(
        recs.iter().all(|r| r["command"] == "test"
            && r["nodeOptions"]
                .as_str()
                .is_some_and(|o| o == prefix || o.starts_with(&format!("{prefix} ")))),
        "{recs:?}"
    );
}
