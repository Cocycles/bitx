//! `bitx status --json` and `bitx api --diff --json` answer the same from their caches (file hashes, detected
//! imports, extracted APIs, TypeScript's verdicts) as computed from scratch - with the caches removed, and under
//! `BITX_NO_CACHE=1` - after each kind of edit a workspace sees.

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;

/// A TypeScript package to link into a case's workspace: the one Bit's runtime installs (under `~/.bitx/runtime`).
fn typescript() -> Option<PathBuf> {
    common::typescript_package()
}

const BASE: &str = "export type BaseProps = { id: string; tone?: 'light' | 'dark' };\nexport const base = (p: BaseProps) => p.id;\n";
const CARD: &str = "import type { BaseProps } from '@my-scope/base';\nexport { helper } from './util';\nexport type CardProps = BaseProps & { title?: string };\nexport function Card(p: CardProps): string { return p.id; }\n";
const UTIL: &str = "export function helper(a: string): string { return a; }\n";

/// The command's stdout and whether it succeeded.
fn out(h: &Helper, line: &str, env: &[(&str, &str)]) -> (bool, String) {
    let o = h.command_with(line, env).output().unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).to_string())
}

/// Removes what `status` and the API checks cache in the scope.
fn remove_caches(h: &Helper) {
    for d in [".bit/cache/api", ".bit/cache/api-types", ".bit/cache/nbit"] {
        let _ = fs::remove_dir_all(h.ws.join(d));
    }
}

/// `status --json` and `api --diff --json`: warm (twice: the second all from the caches), with the caches removed,
/// and under BITX_NO_CACHE=1 - the same each time. (status never runs TypeScript: its verdicts are TypeScript's once
/// the background judging cached them - `judge_status_api` - and syntax's before that, as under BITX_NO_CACHE=1.)
fn assert_consistent(h: &Helper, after: &str) {
    for cmd in ["status --json", "api --diff --json"] {
        let status = cmd.starts_with("status");
        if status {
            h.judge_status_api();
        }
        let warm = out(h, cmd, &[]);
        let again = out(h, cmd, &[]);
        let bypassed = out(h, cmd, &[("BITX_NO_CACHE", "1")]);
        remove_caches(h);
        if status {
            let unjudged = out(h, cmd, &[]);
            assert_eq!(bypassed, unjudged, "{cmd} after {after}: BITX_NO_CACHE vs not judged yet");
            h.judge_status_api();
        }
        let cold = out(h, cmd, &[]);
        let warm_after_cold = out(h, cmd, &[]);
        assert_eq!(warm, cold, "{cmd} after {after}: warm vs cold");
        assert_eq!(again, cold, "{cmd} after {after}: cached vs cold");
        if !status {
            assert_eq!(bypassed, cold, "{cmd} after {after}: BITX_NO_CACHE vs cold");
        }
        assert_eq!(warm_after_cold, cold, "{cmd} after {after}: re-warmed vs cold");
    }
}

/// Rewrites the .bitmap entry of the component in `dir` with `f` applied to it.
fn edit_bitmap_entry(h: &Helper, dir: &str, f: impl Fn(&mut Value)) {
    let text = h.read(".bitmap");
    let start = text.find('{').unwrap();
    let mut map: Value = serde_json::from_str(&text[start..]).unwrap();
    let entry = map.as_object_mut().unwrap().values_mut().find(|e| e["rootDir"] == dir).unwrap_or_else(|| panic!("no {dir} in .bitmap"));
    f(entry);
    h.write(".bitmap", &format!("{}{}\n", &text[..start], serde_json::to_string_pretty(&map).unwrap()));
}

#[test]
fn cached_status_and_api_diff_match_a_full_recomputation_after_every_kind_of_edit() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let h = Helper::new();
    fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("comps/base/index.ts", BASE);
    h.write("comps/card/index.ts", CARD);
    h.write("comps/card/util.ts", UTIL);
    h.bit("add comps/base comps/card");
    h.bit("link");
    h.bit("tag -m first");
    assert_consistent(&h, "a tag");

    // a source change with no API change
    h.write("comps/card/index.ts", &CARD.replace("return p.id;", "return p.id + '';"));
    assert_consistent(&h, "a source change");
    // an API change: TypeScript judges it
    h.write("comps/card/index.ts", &CARD.replace("title?: string", "title: number"));
    h.judge_status_api();
    let status = h.status();
    assert!(status["modifiedDetails"].to_string().contains("(TypeScript)"), "the API change is judged: {status}");
    assert_consistent(&h, "an API-changing edit");
    // reverted to the original: unchanged again, the earlier verdicts not reused for it
    h.write("comps/card/index.ts", CARD);
    assert_consistent(&h, "a revert");
    h.write("comps/card/index.ts", &CARD.replace("title?: string", "title: number"));
    // a dependency component's change (card's types reach through it)
    h.write("comps/base/index.ts", &BASE.replace("tone?: 'light' | 'dark'", "tone: 'light'"));
    assert_consistent(&h, "a dependency component's change");
    // bit.lock
    h.write("bit.lock", "# Generated by bitx: component versions and the packages install resolved. Do not edit; commit it.\n{\n  \"lockfileVersion\": 2,\n  \"packages\": {\n    \"roots\": {}\n  }\n}\n");
    assert_consistent(&h, "a new bit.lock");
    h.write("bit.lock", "# Generated by bitx: component versions and the packages install resolved. Do not edit; commit it.\n{\n  \"lockfileVersion\": 2,\n  \"packages\": {\n    \"roots\": { \"left-pad\": \"left-pad@1.3.0\" }\n  }\n}\n");
    assert_consistent(&h, "a bit.lock change");
    // the env's version
    edit_bitmap_entry(&h, "comps/card", |e| e["config"] = serde_json::json!({ "my-scope/envs/my-env@0.0.1": {}, "teambit.envs/envs": { "env": "my-scope/envs/my-env" } }));
    assert_consistent(&h, "an env set");
    edit_bitmap_entry(&h, "comps/card", |e| e["config"] = serde_json::json!({ "my-scope/envs/my-env@0.0.2": {}, "teambit.envs/envs": { "env": "my-scope/envs/my-env" } }));
    assert_consistent(&h, "an env version change");
    edit_bitmap_entry(&h, "comps/card", |e| {
        e.as_object_mut().unwrap().remove("config");
    });
    // workspace.jsonc
    let jsonc = h.read("workspace.jsonc");
    let open = jsonc.find("\n{").map(|i| i + 2).unwrap_or_else(|| jsonc.find('{').unwrap() + 1);
    h.write(
        "workspace.jsonc",
        &format!("{}\n  \"teambit.workspace/variants\": {{ \"comps/card\": {{ \"teambit.dependencies/dependency-resolver\": {{ \"policy\": {{ \"dependencies\": {{ \"left-pad\": \"1.3.0\" }} }} }} }} }},{}", &jsonc[..open], &jsonc[open..]),
    );
    assert_consistent(&h, "a workspace.jsonc change");
    // a file touched, its content the same (a new mtime, a new inode)
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let card = h.read("comps/card/index.ts");
    h.remove("comps/card/index.ts");
    h.write("comps/card/index.ts", &card);
    h.write("comps/base/index.ts", &h.read("comps/base/index.ts"));
    assert_consistent(&h, "files rewritten unchanged");
    // a file deleted (one the main file re-exports)
    h.remove("comps/card/util.ts");
    assert_consistent(&h, "a deleted file");
}

/// A component moved into a sub-folder of another (.bitmap mode): the outer one's stored file there is gone from it -
/// `status` reports it modified, as `diff` shows the file deleted and a tag records, and the moved one gained it.
#[test]
fn a_file_now_under_a_component_moved_inside_another_reads_as_gone_from_the_outer_one() {
    let h = Helper::new();
    h.write("comps/ui/index.ts", "export const ui = 1;\n");
    h.write("comps/ui/sub/a.ts", "export const a = 2;\n");
    h.bit("add comps/ui");
    h.bit("tag -m first --skip-build --ignore-issues *");
    h.write("comps/other/index.ts", "export const other = 4;\n");
    h.bit("add comps/other");
    h.bit("tag -m two --skip-build --ignore-issues *");
    fs::rename(h.ws.join("comps/other/index.ts"), h.ws.join("comps/ui/sub/index.ts")).unwrap();
    fs::remove_dir(h.ws.join("comps/other")).unwrap();
    edit_bitmap_entry(&h, "comps/other", |e| e["rootDir"] = Value::from("comps/ui/sub"));
    let status: Value = serde_json::from_str(&out(&h, "status --json", &[]).1).unwrap();
    let modified: Vec<String> = status["modifiedComponents"].as_array().unwrap().iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect();
    assert!(modified.iter().any(|m| m.ends_with("/ui")), "{status}");
    assert!(modified.iter().any(|m| m.ends_with("/other")), "{status}");
}

/// The same, the moved component with a file at the path the outer one recorded there: still gone from the outer
/// one - `status` reports it modified and it can be tagged (only a Maven, Gradle or Cargo build root's version leaves
/// its modules' folders to them).
#[test]
fn a_file_the_moved_component_has_too_still_reads_as_gone_from_the_outer_one() {
    let h = Helper::new();
    h.write("comps/ui/index.ts", "export const ui = 1;\n");
    h.write("comps/ui/sub/a.ts", "export const a = 2;\n");
    h.bit("add comps/ui");
    h.bit("tag -m first --skip-build --ignore-issues *");
    h.write("comps/inner/a.ts", "export const a = 2;\n");
    h.bit("add comps/inner");
    h.bit("tag -m two --skip-build --ignore-issues *");
    fs::remove_file(h.ws.join("comps/ui/sub/a.ts")).unwrap();
    fs::rename(h.ws.join("comps/inner/a.ts"), h.ws.join("comps/ui/sub/a.ts")).unwrap();
    fs::remove_dir(h.ws.join("comps/inner")).unwrap();
    edit_bitmap_entry(&h, "comps/inner", |e| e["rootDir"] = Value::from("comps/ui/sub"));
    let status: Value = serde_json::from_str(&out(&h, "status --json", &[]).1).unwrap();
    let modified: Vec<String> = status["modifiedComponents"].as_array().unwrap().iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect();
    assert!(modified.iter().any(|m| m.ends_with("/ui")), "{status}");
    let (ok, tagged) = out(&h, "tag -m three --skip-build --ignore-issues *", &[]);
    assert!(ok && !tagged.contains("nothing to tag"), "{tagged}");
}

/// A component with a Cargo.toml or a pom.xml at its top that declares no module there (a JS wrapper of a native
/// library): a stale file under a component moved inside it still reads as gone from it - only a folder its
/// manifests declare a module is left to the component there.
#[test]
fn a_manifest_that_declares_no_module_there_leaves_the_outer_ones_stale_file_its_own() {
    for (manifest, text) in [("Cargo.toml", "[package]\nname = \"ui\"\nversion = \"0.1.0\"\n"), ("pom.xml", "<project><modelVersion>4.0.0</modelVersion><groupId>a</groupId><artifactId>ui</artifactId><version>1</version></project>\n")] {
        let h = Helper::new();
        h.write("comps/ui/index.ts", "export const ui = 1;\n");
        h.write(&format!("comps/ui/{manifest}"), text);
        h.write("comps/ui/sub/old.ts", "export const old = 2;\n");
        h.bit("add comps/ui");
        h.bit("tag -m first --skip-build --ignore-issues *");
        h.write("comps/inner/a.ts", "export const a = 2;\n");
        h.bit("add comps/inner");
        h.bit("tag -m two --skip-build --ignore-issues *");
        fs::remove_file(h.ws.join("comps/ui/sub/old.ts")).unwrap();
        fs::rename(h.ws.join("comps/inner/a.ts"), h.ws.join("comps/ui/sub/a.ts")).unwrap();
        fs::remove_dir(h.ws.join("comps/inner")).unwrap();
        edit_bitmap_entry(&h, "comps/inner", |e| e["rootDir"] = Value::from("comps/ui/sub"));
        let status: Value = serde_json::from_str(&out(&h, "status --json", &[]).1).unwrap();
        let modified: Vec<String> = status["modifiedComponents"].as_array().unwrap().iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect();
        assert!(modified.iter().any(|m| m.ends_with("/ui")), "{manifest}: {status}");
    }
}
