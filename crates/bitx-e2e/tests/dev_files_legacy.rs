//! Dev files of a custom env (e2e/harmony/dev-files.e2e.ts): an env (legacy aspect env: `node.compose([envs.override({
//! getTestsDevPatterns, getDocsDevPatterns, getCompositionsDevPatterns, getDevPatterns })])`) registering its own dev
//! file patterns; the component's `dev files` show fragment lists each file under the aspect that made it a dev file.
//!
//! Translation notes:
//! - `helper.env.setCustomEnv('dev-files-env')`: legacy's `dev-files-env` fixture (embedded), configured by the
//!   variant `"dev-files-env": { "teambit.envs/env": {} }`, then `link`, `install`, `compile`.
//! - `copyFixtureComponents('custom-dev-files')`: legacy's fixture component (embedded), added; the `*` variant sets
//!   the env, then `compile`; `showComponentParsedHarmony(...)`'s `dev files` entry is the `dev files` fragment of
//!   `show --json`.
//! - `workspaceJsonc.setPackageManager('teambit.dependencies/pnpm')`: bitx has its own installer (by design).

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";
const ENV: &str = "dev-files-env";
const COMP: &str = "custom-dev-files";

const ENV_EXT: &str = "// @ts-nocheck
// the e2e runs inside the bit repo, where core-aspect types (e.g. @teambit/envs) resolve to the
// repo sources while the env tree in the capsule brings the published packages. the types are
// structurally identical but nominally different - skip checking.
import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { NodeMain, NodeAspect } from '@teambit/node';

export class DevFilesEnv {
  constructor(private node: NodeMain) {}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {

    const devFilesEnv = node.compose([
      envs.override({
        getTestsDevPatterns: () => ['**/*.registered-test.spec.+(js|ts|jsx|tsx)', '**/*.registered-test.test.+(js|ts|jsx|tsx)'],
        getDocsDevPatterns: () => ['**/*.custom-docs-suffix.*'],
        getCompositionsDevPatterns: () => ['**/*.custom-composition?(s)-suffix.*'],
        getDevPatterns: () => ['**/*.custom-dev-file.*']
      }),
    ]);

    envs.registerEnv(devFilesEnv);
    return new DevFilesEnv(node);
  }
}
";
const ENV_INDEX: &str = "import { DevFilesEnv } from './dev-files-env.extension';\n\nexport default DevFilesEnv;\nexport { DevFilesEnv };\n";

const SPEC: &str = "import { expect } from 'chai';
import isString from './custom-dev-files';

describe('#isString()', () => {
  it('should return false if undefined is passed', () => {
    expect(isString()).to.equal(false);
  });
});
";

const COMP_FILES: &[(&str, &str)] = &[
    ("comp.custom-composition-suffix.tsx", "import React from 'react';\n\nexport const BasicComposition = () => {\n  return (\n    <div>hello world!</div>\n  );\n}\n"),
    ("comp.custom-docs-suffix.mdx", "My docs file\n"),
    ("custom-dev-files.js", "export default function isString(val) {\n  return typeof val === 'string';\n}\n"),
    ("custom-dev-files.registered-test.spec.js", SPEC),
    ("custom-dev-files.spec.js", SPEC),
    ("file.custom-dev-file.js", "console.log('custom-dev-file');\n"),
    ("index.js", "export { default } from './custom-dev-files';\n"),
];

/// The `dev files` fragment of custom-dev-files, using the custom env.
fn dev_files() -> Value {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    h.write(&format!("{ENV}/{ENV}.extension.ts"), ENV_EXT);
    h.write(&format!("{ENV}/index.ts"), ENV_INDEX);
    h.bit(&format!("add {ENV}"));
    add_ext_to_variant(&h, ENV, "teambit.envs/env", json!({}));
    h.bit("link");
    h.bit("install");
    h.bit("compile");
    for (f, c) in COMP_FILES {
        h.write(&format!("{COMP}/{f}"), c);
    }
    h.bit(&format!("add {COMP}"));
    add_ext_to_variant(&h, "*", &format!("{R}/{ENV}"), json!({}));
    let _ = h.run("compile");
    show_fragment(&h, COMP, "dev files")
}

fn files_of(dev: &Value, key: &str) -> Vec<String> {
    dev[key]
        .as_array()
        .unwrap_or_else(|| panic!("no {key} in dev files: {dev}"))
        .iter()
        .filter_map(|f| f.as_str().map(str::to_string))
        .collect()
}

/// dev files › custom env that changes dev files patterns › should show registered custom dev file as dev file.
#[test]
fn the_env_custom_dev_file_is_a_dev_file() {
    let dev = dev_files();
    assert!(
        files_of(&dev, &format!("{R}/{ENV}")).contains(&"file.custom-dev-file.js".to_string()),
        "{dev}"
    );
}

/// … › test files › should show registered custom test file as dev file.
#[test]
fn the_registered_test_file_is_a_dev_file() {
    let dev = dev_files();
    assert!(
        files_of(&dev, "teambit.defender/tester")
            .contains(&"custom-dev-files.registered-test.spec.js".to_string()),
        "{dev}"
    );
}

/// … › test files › should not show default test file as dev file.
#[test]
fn the_default_test_file_is_not_a_dev_file() {
    let dev = dev_files();
    assert!(
        !files_of(&dev, "teambit.defender/tester")
            .contains(&"custom-dev-files.spec.js".to_string()),
        "{dev}"
    );
}

/// … › should show registered custom docs file as dev file.
#[test]
fn the_custom_docs_file_is_a_dev_file() {
    let dev = dev_files();
    assert!(
        files_of(&dev, "teambit.docs/docs").contains(&"comp.custom-docs-suffix.mdx".to_string()),
        "{dev}"
    );
}

/// … › should show registered custom composition file as dev file.
#[test]
fn the_custom_composition_file_is_a_dev_file() {
    let dev = dev_files();
    assert!(
        files_of(&dev, "teambit.compositions/compositions")
            .contains(&"comp.custom-composition-suffix.tsx".to_string()),
        "{dev}"
    );
}
