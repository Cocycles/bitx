//! What a component with no version yet gets from its env (env_aspects.rs `for_new_component`): the env's own
//! answer when it can be asked (here: its cached answer in `~/.bitx/env-data`), else what legacy records on every
//! component whatever its env - the tester, compositions and docs aspects' default dev patterns (dev-files
//! computeDevPatternsFromSlot), so compositions and docs are still found.

use crate::common;

use common::*;

const ENV: &str = "acme.envs/custom@0.0.1";

/// A workspace with `button` (a composition, a docs file, a spec) on [`ENV`], an env that isn't installed.
fn on_custom_env() -> Helper {
    let h = Helper::new();
    h.write("button/index.ts", "export const Button = () => 1;\n");
    h.write(
        "button/button.composition.tsx",
        "import { Button } from './index';\nexport const BasicButton = () => Button();\n",
    );
    h.write(
        "button/button.docs.mdx",
        "---\ndescription: a button\n---\nhi\n",
    );
    h.write("button/button.spec.ts", "it('works', () => {});\n");
    h.write("button/button.custom-docs.mdx", "custom\n");
    h.bit("add button");
    let text = h.read(".bitmap");
    let at = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    bitmap["button"]["config"] =
        json!({ ENV: {}, "teambit.envs/envs": { "env": "acme.envs/custom" } });
    h.write(
        ".bitmap",
        &format!(
            "{}{}",
            &text[..at],
            serde_json::to_string_pretty(&bitmap).unwrap()
        ),
    );
    h
}

fn dev_files(h: &Helper) -> Value {
    let show = h.json("show button");
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "dev files")
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

/// An env bitx can't ask (no Bit runtime in the workspace, not installed, nothing cached): its component still
/// gets the compositions, docs and tester dev files legacy records for any env.
#[test]
fn an_env_that_cant_be_asked_still_records_compositions_and_docs() {
    let h = on_custom_env();
    let dev = dev_files(&h);
    assert_eq!(
        dev["teambit.compositions/compositions"],
        json!(["button.composition.tsx"]),
        "{dev}"
    );
    assert_eq!(
        dev["teambit.docs/docs"],
        json!(["button.docs.mdx"]),
        "{dev}"
    );
    assert_eq!(
        dev["teambit.defender/tester"],
        json!(["button.spec.ts"]),
        "{dev}"
    );
    // the fallback isn't cached as the env's answer
    assert!(!h
        .root
        .join("home/.bitx/env-data/acme.envs_custom_0.0.1.v2.json")
        .exists());
}

/// An env that answered (its cached answer) keeps its own patterns, not the fallback's.
#[test]
fn an_env_that_answered_keeps_its_patterns() {
    let h = on_custom_env();
    let answer = json!({ "aspects": { "teambit.component/dev-files": { "devPatterns": {
        "config": [],
        "teambit.defender/tester": ["**/*.never.spec.*"],
        "teambit.compositions/compositions": ["**/*.composition?(s).*"],
        "teambit.docs/docs": ["**/*.custom-docs.*"],
        ENV: [],
    } } }, "plannedTasks": [] });
    let cache = h.root.join("home/.bitx/env-data");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        cache.join("acme.envs_custom_0.0.1.v2.json"),
        answer.to_string(),
    )
    .unwrap();
    let dev = dev_files(&h);
    assert_eq!(
        dev["teambit.docs/docs"],
        json!(["button.custom-docs.mdx"]),
        "{dev}"
    );
    assert_eq!(dev["teambit.defender/tester"], json!([]), "{dev}");
    assert_eq!(dev[ENV], json!([]), "{dev}");
}
