//! A snapped component compiles with the env legacy's calculateEnv loads for it - the env its config names (the envs
//! aspect's `env`), else the first env among its aspects - not the env data its Version recorded. A Version snapped
//! while its env didn't load records Bit's default env (teambit.harmony/node) in that data while its config names the
//! team's env: legacy compiles it with the team's env once that env loads, and so does bitx. Its next snap records
//! that env too.
//!
//! The env is a plain-JS workspace component with a stand-in compiler (its output tells which env compiled).

use crate::common;

use common::*;
use std::fs;
use std::io::{Read, Write};
use std::process::Command;

const S: &str = "my-scope";

/// A compiler for `.tpl` files only, the rest copied: what it wrote shows it ran.
const TPL_ENV: &str = r#"const path = require('path');
class TemplateCompiler {
  constructor() {
    this.shouldCopyNonSupportedFiles = true;
    this.distDir = 'dist';
  }
  isFileSupported(filePath) { return filePath.endsWith('.tpl'); }
  getDistPathBySrcPath(srcPath) { return path.join('dist', srcPath.replace(/\.tpl$/, '.js')); }
  async transpileFile(content, { filePath }) {
    return [{ outputPath: filePath.replace(/\.tpl$/, '.js'), outputText: `module.exports = ${JSON.stringify(content.trim().toUpperCase())};\n` }];
  }
}
class TemplateEnv {
  constructor() { this.name = 'tpl-env'; }
  compiler() {
    return () => new TemplateCompiler();
  }
}
module.exports.default = new TemplateEnv();
"#;

/// tpl-env (a workspace env) and comp1 on it, both snapped; then comp1's Version rewritten by `edit` - as an older
/// snap recorded it. None: no Node.js here.
fn snapped_on_tpl_env(edit: impl FnOnce(&mut Value)) -> Option<Helper> {
    Command::new("node").arg("--version").output().ok()?;
    let h = Helper::new();
    // (no `"type": "module"` package.json: the env and the component are CommonJS)
    h.remove("package.json");
    h.write("tpl-env/tpl-env.bit-env.js", TPL_ENV);
    h.write(
        "tpl-env/index.js",
        "module.exports = require('./tpl-env.bit-env');\n",
    );
    h.bit("add tpl-env");
    h.bit("envs set tpl-env teambit.harmony/empty-env");
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.write("comp1/greeting.tpl", "hello\n");
    h.bit("add comp1");
    h.bit(&format!("envs set comp1 {S}/tpl-env"));
    let r = h.run("snap --skip-build -m first");
    assert!(r.ok, "{}", r.out);
    let hash = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    edit_object(&h, &hash, edit);
    Some(h)
}

/// Rewrite a JSON object of the local scope (in place, under its hash) with `edit`.
fn edit_object(h: &Helper, hash: &str, edit: impl FnOnce(&mut Value)) {
    let path =
        h.ws.join(".bit")
            .join("objects")
            .join(&hash[..2])
            .join(&hash[2..]);
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(fs::File::open(&path).unwrap())
        .read_to_end(&mut raw)
        .unwrap();
    let nul = raw.iter().position(|b| *b == 0).unwrap();
    let kind = String::from_utf8(raw[..nul].to_vec())
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_string();
    let mut value: Value = serde_json::from_slice(&raw[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let mut out = format!("{kind} {hash} {}\0", body.encode_utf16().count()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&out).unwrap();
    fs::write(&path, enc.finish().unwrap()).unwrap();
}

/// The envs aspect's entry of a Version, edited by `f`.
fn on_envs_entry(v: &mut Value, f: impl FnOnce(&mut Value)) {
    let e = v["extensions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|e| e["name"] == "teambit.envs/envs")
        .expect("an envs entry");
    f(e);
}

fn compiled_by_tpl_env(h: &Helper) -> bool {
    fs::read_to_string(h.path(&format!("node_modules/@{S}/comp1/dist/greeting.js")))
        .is_ok_and(|s| s == "module.exports = \"HELLO\";\n")
}

/// The envs data the current Version of comp1 records.
fn recorded_env(h: &Helper) -> String {
    let hash = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    let out = h.bit(&format!("cat-object {hash}"));
    let v: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.envs/envs")
        .unwrap()["data"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The Version's config names tpl-env while its envs data recorded Bit's default env (the env didn't load when it was
/// snapped): compiled by tpl-env (it was compiled by TypeScript, through teambit.harmony/node, its template left
/// uncompiled), and its next snap records tpl-env.
#[test]
fn the_configured_env_compiles_over_the_fallback_env_a_version_recorded() {
    let Some(h) = snapped_on_tpl_env(|v| {
        on_envs_entry(v, |e| {
            assert_eq!(e["config"]["env"], format!("{S}/tpl-env"), "{e}");
            e["data"] = json!({ "id": "teambit.harmony/node", "type": "node" });
        })
    }) else {
        return;
    };
    let out = h.bit("compile -v");
    assert!(compiled_by_tpl_env(&h), "{out}");
    assert!(
        out.contains(&format!("{S}/tpl-env")) && !out.contains("teambit.harmony/node"),
        "{out}"
    );
    let r = h.run("snap --skip-build --unmodified -m second");
    assert!(r.ok, "{}", r.out);
    assert_eq!(recorded_env(&h), format!("{S}/tpl-env"));
}

/// Nothing on the envs aspect's config, the env kept among the Version's aspects (legacy's calculateEnv: the first
/// aspect that's an env): compiled by tpl-env too.
#[test]
fn the_env_among_the_aspects_compiles_over_the_fallback_env_a_version_recorded() {
    let Some(h) = snapped_on_tpl_env(|v| {
        assert!(
            v["extensions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["extensionId"]["name"] == "tpl-env"),
            "{v}"
        );
        on_envs_entry(v, |e| {
            e["config"] = json!({});
            e["data"] = json!({ "id": "teambit.harmony/node", "type": "node" });
        })
    }) else {
        return;
    };
    let out = h.bit("compile -v");
    assert!(compiled_by_tpl_env(&h), "{out}");
}

/// The env the config names isn't installed (an exported env no install brought): legacy can't load it and compiles
/// with the env the Version recorded - so does bitx, not failing on an env it can't find.
#[test]
fn an_env_not_installed_leaves_the_recorded_env() {
    let Some(h) = snapped_on_tpl_env(|v| {
        for e in v["extensions"].as_array_mut().unwrap() {
            if e["extensionId"]["name"] == "tpl-env" {
                e["extensionId"] =
                    json!({ "scope": "other-scope", "name": "missing-env", "version": "1.0.0" });
            }
        }
        on_envs_entry(v, |e| {
            e["config"]["env"] = json!("other-scope/missing-env");
            e["data"] = json!({ "id": "teambit.harmony/node", "type": "node" });
        })
    }) else {
        return;
    };
    let out = h.bit("compile -v");
    assert!(
        out.contains("teambit.harmony/node") && !out.contains("missing-env"),
        "{out}"
    );
    assert!(
        h.path(&format!("node_modules/@{S}/comp1/dist/index.js"))
            .is_file(),
        "{out}"
    );
}
