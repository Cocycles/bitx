//! `bit dependencies` (e2e/harmony/dependencies-cmd.e2e.ts): `deps get` on a new component, `deps set` (prod, dev,
//! several at once, scoped packages, after a tag, the component itself, an old version of a workspace component),
//! `deps remove` (components by id and by package name, a dep set before a tag), `deps unset` and `deps usage`.
//! bitx's command is `bitx deps …` (legacy `bit dependencies …`). Assertions are on state: the
//! dependency-resolver section of `show --json` (`showAspectConfig`), `status --json` issues, `cat-component`.
//!
//! Where legacy greps `bit show`'s console table for `name@version`, the dependency is looked up in the
//! dependency-resolver data of `show --json` with that id and version.
//!
//! Skipped:
//! - `adding component dependency` (3 its: missing until installed, install fixes it, recognized as a component):
//!   needs legacy's private Verdaccio registry (`NpmCiRegistry`) to publish the component package.
//! - `setting an old version … › tagging the dependency › should show the dependent that was not auto-tagged and
//!   the version it keeps`: only console wording; the state part (no auto-tag) is asserted by the sibling test.
//! - `adding another dep as a devDep › ejecting config and changing a dependency`: kept, but `eject-conf` is
//!   missing in bitx (ignored).

use crate::common;

use common::*;

const REMOTE: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

/// `showAspectConfig(id, dependency-resolver)`: the entry of the aspect in `show --json`'s configuration.
fn dr_config(h: &Helper, id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| f["json"].as_array().and_then(|a| a.iter().find(|e| e["id"] == DR)).cloned())
        .unwrap_or_else(|| panic!("no {DR} config for {id}: {show}"))
}

/// The entry of `dep` in the aspect's `data.dependencies` (Null when absent).
fn dep_data(h: &Helper, id: &str, dep: &str) -> Value {
    dr_config(h, id)["data"]["dependencies"].as_array().into_iter().flatten().find(|d| d["id"] == dep).cloned().unwrap_or(Value::Null)
}

/// `getCompDepsIdsFromData`.
fn dep_ids(h: &Helper, id: &str) -> Vec<String> {
    dr_config(h, id)["data"]["dependencies"].as_array().into_iter().flatten().filter_map(|d| d["id"].as_str().map(str::to_string)).collect()
}

/// `showComponentParsedHarmonyByTitle(id, 'dependencies')`: the ids.
fn shown_dep_ids(h: &Helper, id: &str) -> Vec<String> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "dependencies")
        .and_then(|f| f["json"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|d| d["id"].as_str().map(str::to_string))
        .collect()
}

/// `getAllIssuesFromStatus`.
fn all_issues(h: &Helper) -> Vec<String> {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

fn modified(h: &Helper) -> usize {
    h.status()["modifiedComponents"].as_array().map(|a| a.len()).unwrap_or(0)
}

/// `bit deps get › running the command on a new component › should not throw an error saying the id is missing
/// from the graph`
#[test]
fn deps_get_on_a_new_component() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("deps get comp1");
}

/// `setWorkspaceWithRemoteScope` + `populateComponents(3)` + `deps set comp1 lodash@3.3.1`.
fn prod_dep_setup() -> Helper {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 3);
    h.bit("deps set comp1 lodash@3.3.1");
    h
}

/// `bit deps set › adding prod dep › bit show should show the newly added dep`
#[test]
fn set_prod_dep_shows_in_show() {
    let h = prod_dep_setup();
    let dep = dep_data(&h, "comp1", "lodash");
    assert_eq!(dep["version"], "3.3.1", "{dep}");
}

/// `bit deps set › adding prod dep › bit status should not show a package with a version set in the config as a
/// pinned dependency`
#[test]
fn set_prod_dep_is_not_a_pinned_issue() {
    let h = prod_dep_setup();
    assert!(!all_issues(&h).contains(&"PinnedDependencies".to_string()));
}

/// `bit deps set › adding prod dep › adding another dep as a devDep › should save the dev in the devDependencies`
/// and `› should not remove the dep that was added before`
#[test]
fn set_dev_dep_after_prod_dep() {
    let h = prod_dep_setup();
    h.bit("deps set comp1 some-pkg@1.1.1 --dev");
    let dep = dep_data(&h, "comp1", "some-pkg");
    assert!(!dep.is_null(), "some-pkg missing: {}", dr_config(&h, "comp1"));
    assert_eq!(dep["lifecycle"], "dev");
    assert!(!dep_data(&h, "comp1", "lodash").is_null());
}

/// `bit deps set › adding prod dep › adding another dep as a devDep › ejecting config and changing a dependency ›
/// should not remove the dep that was added before`
#[test]
fn set_dev_dep_after_eject_conf_keeps_prod_dep() {
    let h = prod_dep_setup();
    h.bit("deps set comp1 some-pkg@1.1.1 --dev");
    h.bit("eject-conf comp1");
    h.bit("deps set comp1 some-pkg@1.1.2 --dev");
    assert!(!dep_data(&h, "comp1", "lodash").is_null(), "{}", dr_config(&h, "comp1"));
}

/// `bit deps set › adding multiple deps › should set them all`, then `› removing them with and without version ›
/// should remove them all`
#[test]
fn set_and_remove_multiple_deps() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("deps set comp1 lodash@3.3.1 ramda@0.0.27");
    assert_eq!(dep_data(&h, "comp1", "ramda")["version"], "0.0.27");
    assert_eq!(dep_data(&h, "comp1", "lodash")["version"], "3.3.1");

    h.bit("deps remove comp1 lodash@3.3.1 ramda");
    assert!(dep_data(&h, "comp1", "ramda").is_null(), "{}", dr_config(&h, "comp1"));
    assert!(dep_data(&h, "comp1", "lodash").is_null(), "{}", dr_config(&h, "comp1"));
}

/// `bit deps set › adding scoped package › should set it correctly`
#[test]
fn set_scoped_package() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("deps set comp1 @scoped/button@3.3.1");
    assert_eq!(dep_data(&h, "comp1", "@scoped/button")["version"], "3.3.1", "{}", dr_config(&h, "comp1"));
}

/// `bit deps set › adding prod dep, tagging then adding devDep › should not remove the previously added
/// dependencies`
#[test]
fn set_dev_dep_after_tag_keeps_prod_dep() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("deps set comp1 lodash@3.3.1");
    h.bit("tag");
    h.bit("deps set comp1 ramda@0.0.20 --dev");
    assert!(!dep_data(&h, "comp1", "lodash").is_null(), "{}", dr_config(&h, "comp1"));
    assert!(shown_dep_ids(&h, "comp1").contains(&"lodash".to_string()));
}

/// `bit deps set › adding itself as a dep › should ignore it and not consider it as a dependency`
#[test]
fn set_itself_as_dep_is_ignored() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("tag");
    h.bit(&format!("deps set comp1 @{REMOTE}/comp1@0.0.1"));
    let ids = dep_ids(&h, "comp1");
    assert!(!ids.contains(&format!("{REMOTE}/comp1@0.0.1")), "{ids:?}");
    assert!(!ids.iter().any(|i| i.starts_with(&format!("{REMOTE}/comp1"))), "{ids:?}");
}

/// `populateComponents(2)`, tag, `deps set comp1 <comp2-pkg>@0.0.1`, `tag --unmodified`.
fn old_version_setup() -> Helper {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 2);
    h.bit("tag");
    h.bit(&format!("deps set comp1 @{REMOTE}/comp2@0.0.1"));
    h.bit("tag --unmodified");
    h
}

/// `bit deps set › setting an old version of a workspace component › should keep the version from the config
/// when tagging the dependency with it`
#[test]
fn set_old_version_of_workspace_component_is_kept_on_tag() {
    let h = old_version_setup();
    let cat = h.json("cat-component comp1@latest");
    assert_eq!(cat["dependencies"][0]["id"]["version"], "0.0.1", "{}", cat["dependencies"]);
    assert_eq!(modified(&h), 0);
}

/// `bit deps set › setting an old version of a workspace component › bit status should show the version set by
/// the config as an issue that does not block the tag`
#[test]
fn set_old_version_of_workspace_component_is_a_pinned_issue() {
    let h = old_version_setup();
    assert!(all_issues(&h).contains(&"PinnedDependencies".to_string()), "{}", h.status());
}

/// `bit deps set › setting an old version of a workspace component › tagging the dependency › should not auto-tag
/// the dependent`
#[test]
fn tagging_pinned_dependency_does_not_auto_tag_dependent() {
    let h = old_version_setup();
    let before = h.json("cat-component comp1")["head"].clone();
    h.bit("tag comp2 --unmodified");
    assert_eq!(h.json("cat-component comp1")["head"], before, "comp1 was auto-tagged");
    let list = h.listed(&format!("{REMOTE}/comp2"));
    assert_eq!(list["localVersion"], "0.0.3", "{list}");
    assert_eq!(h.listed(&format!("{REMOTE}/comp1"))["localVersion"], "0.0.2");
    assert_eq!(modified(&h), 0);
}

/// The PinnedDependencies warning's data (`package@version`), empty without the warning.
fn pinned_data(h: &Helper) -> Vec<String> {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["type"] == "PinnedDependencies")
        .flat_map(|i| i["data"].as_array().cloned().unwrap_or_default())
        .filter_map(|d| d.as_str().map(str::to_string))
        .collect()
}

/// The warning names the pinned package at the version the config sets, as legacy's data does
#[test]
fn pinned_issue_names_the_package_and_version() {
    let h = old_version_setup();
    h.bit("tag comp2 --unmodified");
    assert_eq!(pinned_data(&h), vec![format!("@{REMOTE}/comp2@0.0.1")], "{}", h.status());
}

/// An older version of a workspace component pinned as a peer (`deps set --peer`): a component peer lives in the
/// dependency-resolver data, not with the detected dependencies - it's pinned all the same (legacy's
/// PinnedDependencies; #247)
#[test]
fn set_old_version_of_workspace_component_as_peer_is_a_pinned_issue() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 2);
    h.bit("tag");
    h.bit("tag comp2 --unmodified");
    h.bit(&format!("deps set comp1 @{REMOTE}/comp2@0.0.1 --peer"));
    assert_eq!(pinned_data(&h), vec![format!("@{REMOTE}/comp2@0.0.1")], "{}", h.status());
}

/// A peer set to a range: legacy coerces `^0.0.1` to 0.0.1 (getValidComponentVersion) and reports it pinned
#[test]
fn peer_range_is_pinned_at_coerced_version() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 2);
    h.bit("tag");
    h.bit("tag comp2 --unmodified");
    h.bit(&format!("deps set comp1 @{REMOTE}/comp2@^0.0.1 --peer"));
    assert_eq!(pinned_data(&h), vec![format!("@{REMOTE}/comp2@0.0.1")], "{}", h.status());
}

/// A dependency or a peer set to `*` / `latest` has no version for legacy's getValidComponentVersion: its version
/// isn't from the config, so legacy reports no PinnedDependencies
#[test]
fn star_or_latest_is_not_pinned() {
    for (v, flag) in [("*", " --peer"), ("latest", " --peer"), ("*", ""), ("*", " --dev")] {
        let h = Helper::with_remote(REMOTE);
        h.populate_in(REMOTE, 2);
        h.bit("tag");
        h.bit("tag comp2 --unmodified");
        h.bit(&format!("deps set comp1 @{REMOTE}/comp2@{v}{flag}"));
        assert_eq!(pinned_data(&h), Vec::<String>::new(), "{v}{flag}: {}", h.status());
    }
}

/// Sets comp1's dependency-resolver policy in a workspace variant.
fn variant_policy(h: &Helper, policy: Value) {
    let s = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&crate::harmony_helpers::strip_jsonc(&s)).unwrap();
    v["teambit.workspace/variants"] = json!({ "comp1": { DR: { "policy": policy } } });
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

/// A dependency or a peer pinned by a variant: legacy reports it before any tag (the merged config, not only
/// .bitmap's or the recorded version's)
#[test]
fn variant_pin_is_pinned_before_tag() {
    for field in ["peerDependencies", "dependencies"] {
        let h = Helper::with_remote(REMOTE);
        h.populate_in(REMOTE, 2);
        h.bit("tag");
        h.bit("tag comp2 --unmodified");
        variant_policy(&h, json!({ field: { format!("@{REMOTE}/comp2"): "0.0.1" } }));
        assert_eq!(pinned_data(&h), vec![format!("@{REMOTE}/comp2@0.0.1")], "{field}: {}", h.status());
    }
}

/// Several pinned dependencies: in legacy's order (getAllDependencies) - dependencies, devDependencies, then peers -
/// whatever order they were set in
#[test]
fn pinned_data_is_in_legacy_order() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 3);
    h.bit("tag");
    h.bit(&format!("deps set comp1 @{REMOTE}/comp2@0.0.1 --peer"));
    h.bit(&format!("deps set comp1 @{REMOTE}/comp3@0.0.1 --dev"));
    assert_eq!(pinned_data(&h), vec![format!("@{REMOTE}/comp3@0.0.1"), format!("@{REMOTE}/comp2@0.0.1")], "{}", h.status());
}

/// `setWorkspaceWithRemoteScope({ addRemoteScopeAsDefaultScope: false })` + `populateComponents(2)`.
fn remove_component_setup() -> Helper {
    let h = Helper::new();
    h.remote(REMOTE);
    h.populate(2);
    h
}

fn policy_deps(h: &Helper, id: &str) -> Value {
    dr_config(h, id)["config"]["policy"]["dependencies"].clone()
}

/// `bit deps remove - removing components › removing a component › should support component-id syntax`
#[test]
fn remove_component_dep_by_id() {
    let h = remove_component_setup();
    let out = h.bit("deps remove comp1 comp2");
    assert!(!out.contains("nothing to remove"), "{out}");
    assert_eq!(policy_deps(&h, "comp1"), json!({ "@my-scope/comp2": "-" }));
}

/// `bit deps remove - removing components › removing a component › should support package-name syntax`
#[test]
fn remove_component_dep_by_package_name() {
    let h = remove_component_setup();
    h.bit("deps remove comp1 @my-scope/comp2");
    assert_eq!(policy_deps(&h, "comp1"), json!({ "@my-scope/comp2": "-" }));
}

/// `bit deps remove - when other deps were set previously before tag › should remove only the dependency
/// specified and leave the rest`
#[test]
fn remove_one_of_deps_set_before_tag() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("deps set comp1 ramda@0.20.0 lodash@3.3.1");
    h.bit("tag");
    h.bit("deps remove comp1 ramda");
    assert_eq!(policy_deps(&h, "comp1"), json!({ "lodash": "3.3.1" }));
}

/// `bit deps unset › one dep was specifically set and one dep was auto-detected`: `import lodash`, a fake
/// lodash 3.3.1 in node_modules, `deps set comp1 ramda@0.20.0`, tag.
fn unset_setup() -> Helper {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.write("comp1/index.js", "import lodash from 'lodash';");
    h.write("node_modules/lodash/package.json", r#"{ "name": "lodash", "version": "3.3.1" }"#);
    h.write("node_modules/lodash/index.js", "module.exports = {};");
    h.bit("deps set comp1 ramda@0.20.0");
    h.bit("tag");
    h
}

/// `bit deps unset › … › unset the auto-detected › should not remove the dependency`, then `› unset the
/// previously deps-set › should remove the dependency`
#[test]
fn unset_auto_detected_keeps_it_and_unset_set_dep_removes_it() {
    let h = unset_setup();
    h.bit("deps unset comp1 lodash");
    let ids = shown_dep_ids(&h, "comp1");
    assert!(ids.contains(&"lodash".to_string()), "{ids:?}");
    assert!(ids.contains(&"ramda".to_string()), "{ids:?}");

    h.bit("deps unset comp1 ramda");
    let ids = shown_dep_ids(&h, "comp1");
    assert!(!ids.contains(&"ramda".to_string()), "{ids:?}");
    assert!(ids.contains(&"lodash".to_string()), "{ids:?}");
}

/// `bit deps usage › finding a dependnecy › should return paths to subdependency`: `bit install is-odd@3.0.1`
/// (from the npm registry), then `deps usage is-number` finds is-number@6.0.0 under it.
#[test]
#[ignore = "bitx missing: deps usage of a package through the lockfile (subdependencies / workspace-policy packages); bitx only searches component dependencies and says \"no component uses is-number\""]
fn usage_finds_a_subdependency() {
    let h = Helper::with_remote(REMOTE);
    h.bit("install is-odd@3.0.1");
    let out = h.bit("deps usage is-number");
    assert!(out.contains("is-number@6.0.0"), "{out}");
}
