//! Importing a non-main file of another component (e2e/harmony/import-non-main-files.e2e.ts): the ImportNonMainFiles
//! issue for a `.js` file, none when the dependency wasn't compiled yet (it resolves to the source) or for a `.json`
//! file. Assertions are on `status --json` (`componentsWithIssues`, issue types and data).
//!
//! Translation notes:
//! - `populateComponents(n, rewire, '', compile)`: comp1 requires comp2 (`require('../comp2')` without rewire, by
//!   package name with it: legacy's `link --rewire`), each added, then `compile` unless `compile` is false.
//! - "bit status should print the path for the non-main file" (`index.js -> @<remote>/comp2/non-main.js` in the
//!   status output) is the ImportNonMainFiles issue's data in `status --json`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const NON_MAIN: &str = "ImportNonMainFiles";

/// `fixtures.populateComponents(n, rewire, '', compile)`.
fn populate(h: &Helper, n: usize, rewire: bool, compile: bool) {
    for i in 1..=n {
        let body = if i == n {
            format!("module.exports = () => 'comp{i}';")
        } else {
            let next = i + 1;
            let req = if rewire {
                format!("@{R}/comp{next}")
            } else {
                format!("../comp{next}")
            };
            format!("const comp{next} = require('{req}');\nmodule.exports = () => 'comp{i} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
        h.bit(&format!("add comp{i}"));
    }
    h.bit("link");
    if compile {
        h.bit("compile");
    }
}

/// `componentsWithIssues` of `status --json`.
fn with_issues(h: &Helper) -> Vec<Value> {
    h.status()["componentsWithIssues"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn issue_types(h: &Helper) -> Vec<String> {
    with_issues(h)
        .iter()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// comp1/index.js imports `@<remote>/comp2/<file>`, comp2 having that file.
fn non_main_setup(file: &str, content: &str, import: &str) -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 2, false, true);
    h.write(&format!("comp2/{file}"), content);
    h.write(
        "comp1/index.js",
        &format!(
            "{import} from '@{R}/comp2/{}';",
            file.trim_end_matches(".js")
        ),
    );
    h.bit("link");
    h
}

fn js_setup() -> Helper {
    non_main_setup(
        "non-main.js",
        "export function nonMain(){}",
        "import { nonMain }",
    )
}

/// importing internal files flow › importing of a non-main .js file › bit status should show it as an invalid
/// component.
#[test]
fn a_non_main_js_import_is_an_issue() {
    let h = js_setup();
    let issues = with_issues(&h);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0]["id"], format!("{R}/comp1"), "{issues:?}");
}

/// … › importing of a non-main .js file › bit status should print the path for the non-main file.
#[test]
fn the_non_main_issue_has_the_file_path() {
    let h = js_setup();
    let issues = with_issues(&h);
    let issue = issues
        .iter()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .find(|i| i["type"] == NON_MAIN)
        .unwrap_or_else(|| panic!("no {NON_MAIN}: {issues:?}"));
    assert!(
        issue["data"]
            .to_string()
            .contains(&format!("index.js -> @{R}/comp2/non-main.js")),
        "{issue}"
    );
}

/// … › importing from a main file when the dependency was not compiled yet › should not show the
/// import-non-main-file issue.
#[test]
fn an_uncompiled_dependency_is_not_a_non_main_import() {
    let h = Helper::with_remote(R);
    populate(&h, 2, true, false);
    h.bit("compile comp1");
    assert!(
        !issue_types(&h).contains(&NON_MAIN.to_string()),
        "{}",
        h.status()
    );
}

/// … › importing of a non-main json file (or any not .js(x)/.ts(x) file) › bit status should not show it as an
/// invalid component.
#[test]
fn a_non_main_json_import_is_not_an_issue() {
    let h = Helper::with_remote(R);
    populate(&h, 2, false, true);
    h.write("comp2/non-main.json", "{}");
    h.write(
        "comp1/index.js",
        &format!("import nonMain from '@{R}/comp2/non-main.json';"),
    );
    h.bit("link");
    assert!(with_issues(&h).is_empty(), "{}", h.status());
}
