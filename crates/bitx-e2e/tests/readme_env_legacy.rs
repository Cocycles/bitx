//! Readme env (e2e/harmony/readme-env.e2e.ts): with `teambit.mdx/readme` as the env, the component's main file is
//! its docs file (a `*.docs.mdx` isn't); back on `teambit.mdx/mdx`, the `*.docs.mdx` file is the docs file.
//!
//! Translation notes:
//! - `showComponentParsed('comp1')` is `bit show comp1 --json --legacy` (the ConsumerComponent JSON, which bitx's
//!   `show` doesn't print); its `teambit.component/dev-files` extension data is the same aspect data as the entry in
//!   the `configuration` fragment of `show --json`, read from there.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const DEV_FILES: &str = "teambit.component/dev-files";

/// `showComponentParsed(id).extensions.find(dev-files).data.devFiles['teambit.docs/docs'][0]`.
fn docs_file(h: &Helper, id: &str) -> String {
    let show = h.json(&format!("show {id}"));
    let entry = show
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| {
            f["json"]
                .as_array()
                .and_then(|a| a.iter().find(|e| e["id"] == DEV_FILES))
                .cloned()
        })
        .unwrap_or_else(|| panic!("no {DEV_FILES} in show {id}: {show}"));
    entry["data"]["devFiles"]["teambit.docs/docs"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no docs dev-file: {entry}"))
        .to_string()
}

/// `populateComponents(1)` + an empty `comp1/comp1.docs.mdx` + `envs set comp1 teambit.mdx/readme` + tag.
fn readme_env() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write(
        "app.js",
        "const comp1 = require('./comp1');\nconsole.log(comp1())",
    );
    h.write("comp1/comp1.docs.mdx", "");
    h.bit("envs set comp1 teambit.mdx/readme");
    h.bit("tag");
    h
}

/// readme env › set readme env › should not identify the .docs. file as the docs file.
#[test]
fn readme_env_docs_file_is_not_the_docs_mdx() {
    let h = readme_env();
    let f = docs_file(&h, "comp1");
    assert!(!f.contains("comp1.docs.mdx"), "{f}");
}

/// … › should have the index as the docs file entry point.
#[test]
fn readme_env_docs_file_is_the_index() {
    let h = readme_env();
    let f = docs_file(&h, "comp1");
    assert!(f.contains("index.js"), "{f}");
}

/// … › unset readme env and set default env › should identify the .docs. file as the docs file.
#[test]
fn mdx_env_docs_file_is_the_docs_mdx() {
    let h = readme_env();
    h.bit("envs set comp1 teambit.mdx/mdx");
    let f = docs_file(&h, "comp1");
    assert!(f.contains("comp1.docs.mdx"), "{f}");
}
