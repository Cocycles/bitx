//! `bit ci sync`: lanes whose scopes differ from this repository (e2e/harmony/ci-sync-scopes.e2e.ts). bitx has no
//!
//! Every scenario runs on legacy's PR-less path: a local bare git repository as `origin`, `file://` remote scopes
//! (bare scope directories), the git-host env removed (common/ci_sync.rs). Assertions are on state (remote branches,
//! their tip messages and trees, `.bitmap` on a branch, the remote lane's per-component heads via
//! `lane list --remote --json`, the lane's own content read from a developer workspace), the exit code and the summary
//! lines `ci sync` prints (`<lane> -> <action>`, `HALTED <lane> -> …`), as legacy does.
//!
//! Translation notes:
//! - Legacy's `describe` blocks share state across their `it`s (one reconcile run per cell, each cell starting where
//!   the previous one left off). Here each cell is a function; the test of cell N builds the block's fixture and runs
//!   cells 1..N in order (their assertions included), so a test reproduces exactly the state legacy's cell sees.
//! - `getNewBareScope('-other-scope')` / `('-lane-host')` + `addRemoteScope(...)` both ways: a second bare scope
//!   directory (`Helper::remote`), connected to the workspace and wired into the remote scope's scope.json and back
//!   (`wire_scopes`).
//! - `bit add comp2` + `bit scope set <other> comp2`: bitx has no `scope` command; the new component is added with
//!   `add comp2 --scope <other>` (the same `.bitmap` defaultScope).
//! - `tagAllWithoutBuild()`: `bit tag` (bitx doesn't build locally).
//! - `createLaneWithSnap(LANE, …, '--alias rival')`: as legacy writes it (`lane create --alias`, pinned by
//!   `lane_create_accepts_alias`).
//! - `bit fetch --lanes` before reading a lane's tip: `lane fetch` (see `lane_tip_file` in common/ci_sync.rs).

use crate::ci_sync;
use crate::common;

use ci_sync::*;
use common::*;
use std::collections::BTreeMap;

// ---------------------------------------------------------------- helpers

fn assert_ok(r: &Res, what: &str) {
    assert_eq!(r.exit_code, 0, "{what} output:\n{}", r.output);
}

fn assert_fails(r: &Res, what: &str) {
    assert_ne!(r.exit_code, 0, "{what} output:\n{}", r.output);
}

fn has(r: &Res, needle: &str) {
    assert!(
        r.output.contains(needle),
        "expected {needle:?} in the output:\n{}",
        r.output
    );
}

fn lacks(r: &Res, needle: &str) {
    assert!(
        !r.output.contains(needle),
        "unexpected {needle:?} in the output:\n{}",
        r.output
    );
}

fn is_sha1(s: &str) -> bool {
    s.len() == 40
        && s.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// `addRemoteScope(<dir of a>, <dir of b>)`: the scope directory `b` knows the scope `a` (its scope.json `remotes`).
fn wire_scopes(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    std::fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `getNewBareScope(suffix)` + `addRemoteScope(path)` + `addRemoteScope(path, remotePath)` +
/// `addRemoteScope(remotePath, path)`: a second bare scope, mutually reachable with `R`, connected to the workspace.
fn second_scope(c: &SyncCase, name: &str) {
    c.h.remote(name);
    wire_scopes(&c.h, name, R);
    wire_scopes(&c.h, R, name);
}

/// The remote lane's `<id> -> head` map, for asserting what an export did and did not move.
fn remote_lane_heads(c: &SyncCase, lane_name: &str) -> BTreeMap<String, String> {
    let parsed = list_remote_lanes_parsed(&c.h);
    let lanes = parsed["lanes"].as_array().cloned().unwrap_or_default();
    let lane = lanes
        .iter()
        .find(|l| l["id"]["name"].as_str().or(l["name"].as_str()) == Some(lane_name));
    let mut heads = BTreeMap::new();
    for comp in lane
        .and_then(|l| l["components"].as_array())
        .into_iter()
        .flatten()
    {
        let id = match &comp["id"] {
            Value::String(s) => s.clone(),
            other => format!(
                "{}/{}",
                other["scope"].as_str().unwrap_or(""),
                other["name"].as_str().unwrap_or("")
            ),
        };
        heads.insert(id, comp["head"].as_str().unwrap_or("").to_string());
    }
    heads
}

// ================================================================ a lane whose components span two scopes is mirrored
// over its own-scope slice

const OTHER: &str = "sync-other-scope";
const CROSS: &str = "cross-scope";
const FOREIGN_ONLY: &str = "foreign-only";

struct Cross {
    c: SyncCase,
    dev: Helper,
}

fn cross_fixture() -> Cross {
    let mut c = SyncCase::bare_case();
    // A second remote scope, mutually reachable, so one lane can carry components of both.
    second_scope(&c, OTHER);
    c.bare_repo_path = c.setup_git_remote();
    c.set_sync_config(json!({ "lanes": ["*"] }));

    // The CI repository tracks ONLY comp1 — comp2 belongs to the other scope, and its source never lived here.
    c.h.write("comp1/index.js", &comp1_src("initial"));
    c.sh("bit add comp1");
    c.sh("bit tag");
    c.sh("bit export");

    c.h.write(".gitignore", "node_modules/\n.bit/\n");
    c.sh("git add .");
    c.sh("git commit -m \"initial commit\"");
    c.default_branch = c.current_git_branch();
    c.sh(&format!("git push -u origin {}", c.default_branch));

    // The "developer on bit.cloud" snaps BOTH components on one lane hosted by this scope: comp1 (this repository's)
    // and comp2, added under the OTHER scope.
    let dev = c.clone_workspace();
    c.sh_in(&dev.ws, &format!("bit lane create {CROSS}"));
    dev.write("comp1/index.js", &comp1_src("cross-scope-snap"));
    dev.write("comp2/index.js", &comp2_src("cross-scope-snap"));
    // legacy: `bit add comp2` + `bit scope set <other> comp2`
    c.sh_in(&dev.ws, &format!("bit add comp2 --scope {OTHER}"));
    c.sh_in(&dev.ws, "bit snap --message \"cross-scope lane snap\"");
    c.sh_in(&dev.ws, "bit export");
    Cross { c, dev }
}

/// it: targeted explicitly: mirrors the own-scope slice onto a branch and leaves the foreign component out
fn cross_1(x: &Cross) {
    let c = &x.c;
    // setup sanity: the lane really does span two scopes
    let ids = remote_lane_heads(c, CROSS)
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(ids.contains(&format!("{OTHER}/comp2")), "{ids}");
    assert!(ids.contains(&format!("{R}/comp1")), "{ids}");

    let r = c.sync_run(CROSS);
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{CROSS} -> import-lane"));
    assert!(c.remote_branch_exists(CROSS));
    // comp1's lane content landed on the branch…
    assert!(c
        .file_on_branch(CROSS, "comp1/index.js")
        .contains("cross-scope-snap"));
    // …and comp2 never entered this repository: no file on the tree, no `.bitmap` entry.
    assert_eq!(
        c.branch_paths_matching(CROSS, "comp2"),
        Vec::<String>::new()
    );
    assert!(!c.file_on_branch(CROSS, ".bitmap").contains(OTHER));
    let trailer = c.lane_head_trailer(CROSS).unwrap_or_default();
    assert!(
        is_sha1(&trailer),
        "Bit-Lane-Head trailer: {trailer:?}\n{}",
        c.branch_tip_message(CROSS)
    );
}

/// it: a lane change that touches only the foreign component leaves the mirror untouched, converged and green
fn cross_2(x: &Cross) {
    let c = &x.c;
    let sha_before = c.branch_tip_sha(CROSS);
    c.lane_side_edit(
        &x.dev,
        "comp2/index.js",
        &comp2_src("foreign-only-move"),
        "foreign-only snap",
    );
    let r = c.sync_run(CROSS);
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{CROSS} -> noop (converged)"));
    assert_eq!(c.branch_tip_sha(CROSS), sha_before);
}

/// it: a lane change to an own component moves the mirror, still leaving the foreign component out
fn cross_3(x: &Cross) {
    let c = &x.c;
    c.lane_side_edit(&x.dev, "comp1/index.js", &comp1_src("own-move"), "own snap");
    let r = c.sync_run(CROSS);
    assert_ok(&r, "bit ci sync");
    // import-lane or merge-diverged (a previous sync commit that bundled sources reads as suspected work) — what
    // matters is the outcome: the own edit landed and the foreign component still never entered the repository.
    lacks(&r, "skipped");
    lacks(&r, "HALTED");
    assert!(c
        .file_on_branch(CROSS, "comp1/index.js")
        .contains("own-move"));
    assert_eq!(
        c.branch_paths_matching(CROSS, "comp2"),
        Vec::<String>::new()
    );
    assert!(!c.file_on_branch(CROSS, ".bitmap").contains(OTHER));
}

/// it: a dev commit on the branch exports only own components; the foreign lane entry keeps its head
fn cross_4(x: &Cross) {
    let c = &x.c;
    let before = remote_lane_heads(c, CROSS);
    c.branch_side_commit(
        CROSS,
        &c.default_branch,
        "comp1/index.js",
        &comp1_src("branch-edit"),
        "feat: branch edit",
    );
    let r = c.sync_run(CROSS);
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{CROSS} -> export-branch"));
    let after = remote_lane_heads(c, CROSS);
    let own = format!("{R}/comp1");
    let foreign = format!("{OTHER}/comp2");
    assert_ne!(
        after.get(&own),
        before.get(&own),
        "before {before:?}, after {after:?}"
    );
    assert_eq!(
        after.get(&foreign),
        before.get(&foreign),
        "before {before:?}, after {after:?}"
    );
    // the lane's comp1 content really is the branch's edit (not just a head that moved)
    assert!(c
        .lane_tip_file(&x.dev, "comp1/index.js")
        .contains("branch-edit"));
}

/// it: a lane with NO own-scope components, targeted explicitly: refused, nothing written
fn cross_5(x: &Cross) {
    let c = &x.c;
    // A fresh dev clone: comp1 untouched (so it never joins the lane), comp3 under the other scope.
    let foreign_dev = c.clone_workspace();
    c.sh_in(&foreign_dev.ws, &format!("bit lane create {FOREIGN_ONLY}"));
    foreign_dev.write("comp3/index.js", "module.exports = () => 'comp3';\n");
    // legacy: `bit add comp3` + `bit scope set <other> comp3`
    c.sh_in(&foreign_dev.ws, &format!("bit add comp3 --scope {OTHER}"));
    c.sh_in(
        &foreign_dev.ws,
        "bit snap --message \"foreign-only lane snap\"",
    );
    c.sh_in(&foreign_dev.ws, "bit export");

    let refs_before = c.remote_refs();
    let r = c.sync_run(FOREIGN_ONLY);
    assert_fails(&r, "bit ci sync");
    has(&r, "nothing to mirror");
    has(&r, &format!("this repo maps scope {R}"));
    has(&r, &format!("{OTHER}/comp3"));
    has(&r, "No branch was created and nothing was written");
    // not a halt: no bit-sync-conflict machinery is involved
    lacks(&r, "HALTED");
    lacks(&r, "bit-sync-conflict");
    assert!(!c.remote_branch_exists(FOREIGN_ONLY));
    assert_eq!(c.remote_refs(), refs_before);
}

/// it: an --all run: the mirrored lane converges, the foreign-only one is skipped, and the run stays green
fn cross_6(x: &Cross) {
    let c = &x.c;
    let r = c.sync_run("--all");
    assert_ok(&r, "bit ci sync --all");
    has(&r, &format!("{CROSS} -> noop (converged)"));
    has(
        &r,
        &format!("{FOREIGN_ONLY} -> skipped (nothing to mirror:"),
    );
    lacks(&r, "HALTED");
    assert!(!c.remote_branch_exists(FOREIGN_ONLY));
    has(&r, "main ->");
}

/// it: a lane whose configured branch is the default branch: should be skipped before it is even read (`--all`
/// reaches the per-lane reconciler without the command layer's name checks, so the reserved-branch guard has to live
/// in the reconciler itself)
fn cross_7(x: &Cross) {
    let c = &x.c;
    c.git_fetch();
    let sha_before = c.branch_tip_sha(&c.default_branch);
    c.set_sync_config(json!({ "lanes": ["*"], "branches": { CROSS: c.default_branch } }));
    let r = c.sync_run("--all");
    has(&r, &format!("{CROSS} -> skipped"));
    has(&r, &format!("maps to {}", c.default_branch));
    has(&r, "the main scope is reconciled by \"bit ci sync --main\"");
    // refused before even reading the lane, so the empty-slice check never gets a say
    lacks(&r, &format!("{CROSS} -> skipped (nothing to mirror:"));
    assert_eq!(c.branch_tip_sha(&c.default_branch), sha_before);
    assert_ok(&r, "bit ci sync --all");
    c.set_sync_config(json!({ "lanes": ["*"] }));
}

const CROSS_CELLS: [fn(&Cross); 7] = [
    cross_1, cross_2, cross_3, cross_4, cross_5, cross_6, cross_7,
];

/// The block's fixture, then its cells 1..=n.
fn cross_through(n: usize) {
    let x = cross_fixture();
    for cell in &CROSS_CELLS[..n] {
        cell(&x);
    }
}

#[test]
fn cross_scope_targeted_explicitly_mirrors_the_own_scope_slice_and_leaves_the_foreign_component_out(
) {
    cross_through(1);
}

#[test]
fn cross_scope_a_lane_change_touching_only_the_foreign_component_leaves_the_mirror_converged() {
    cross_through(2);
}

#[test]
fn cross_scope_a_lane_change_to_an_own_component_moves_the_mirror_still_without_the_foreign_one() {
    cross_through(3);
}

#[test]
fn cross_scope_a_dev_commit_on_the_branch_exports_only_own_components() {
    cross_through(4);
}

#[test]
fn cross_scope_a_lane_with_no_own_scope_components_targeted_explicitly_is_refused() {
    cross_through(5);
}

#[test]
fn cross_scope_all_converges_the_mirrored_lane_and_skips_the_foreign_only_one() {
    cross_through(6);
}

#[test]
fn cross_scope_a_lane_configured_onto_the_default_branch_is_skipped_before_it_is_read() {
    cross_through(7);
}

// ================================================================ a lane hosted on another scope, with content in
// this repo scope, syncs when targeted by its id

const HOST: &str = "sync-lane-host";
const HOSTED: &str = "hosted-elsewhere";

struct Hosted {
    c: SyncCase,
    dev: Helper,
}

fn hosted_fixture() -> Hosted {
    let mut c = SyncCase::bare_case();
    second_scope(&c, HOST);
    c.bare_repo_path = c.setup_git_remote();
    c.set_sync_config(json!({ "lanes": ["*"] }));
    c.default_branch = c.setup_components_and_initial_commit();

    // `--scope` puts the lane OBJECT on another scope; the components on it are still this workspace's, so the
    // lane's content is entirely this repository's business.
    let dev = c.create_lane_with_snap(
        HOSTED,
        &[("comp1/index.js", &comp1_src("hosted-elsewhere-snap"))],
        "snap on a foreign-hosted lane",
        &format!("--scope {HOST}"),
    );
    Hosted { c, dev }
}

/// it: targeted by its scope-qualified id: should mirror onto the branch its NAME maps to, id and all
fn hosted_1(x: &Hosted) {
    let c = &x.c;
    let r = c.sync_run(&format!("{HOST}/{HOSTED}"));
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{HOSTED} -> import-lane"));
    assert!(c.remote_branch_exists(HOSTED));
    assert!(!c.remote_branch_exists(&format!("{HOST}/{HOSTED}")));
    // A pointer at `<defaultScope>/<name>` would name a lane that does not exist.
    let bitmap = c.file_on_branch(HOSTED, ".bitmap");
    assert!(bitmap.contains("_bit_lane"), "{bitmap}");
    assert!(bitmap.contains(HOST), "{bitmap}");
    let message = c.branch_tip_message(HOSTED);
    assert!(
        message.contains(&format!("sync lane {HOST}/{HOSTED}")),
        "{message}"
    );
    assert!(message.contains("[bit-sync]"), "{message}");
    assert_eq!(
        c.lane_head_trailer(HOSTED).map(|t| t.len()),
        Some(40),
        "{message}"
    );
    let on_branch = c.file_on_branch(HOSTED, "comp1/index.js");
    assert!(
        on_branch.contains("hosted-elsewhere-snap"),
        "comp1/index.js on origin/{HOSTED}:\n{on_branch}"
    );
    assert!(c
        .file_on_branch(&c.default_branch, "comp1/index.js")
        .contains("comp1: initial"));
    // the real lane id has to round-trip through the commit subject for this to re-read as converged
    let tip = c.branch_tip_sha(HOSTED);
    let rerun = c.sync_run(&format!("{HOST}/{HOSTED}"));
    assert_ok(&rerun, "bit ci sync");
    has(&rerun, &format!("{HOSTED} -> noop (converged)"));
    assert_eq!(c.branch_tip_sha(HOSTED), tip);
}

/// it: a dev commit pushed to the branch (--branch): should export it to the lane on the host scope
fn hosted_2(x: &Hosted) {
    let c = &x.c;
    c.branch_side_commit(
        HOSTED,
        &c.default_branch,
        "comp2/index.js",
        &comp2_src("pushed-to-branch"),
        "feat: dev edits comp2",
    );
    let r = c.sync_run(&format!("--branch {HOSTED}"));
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{HOSTED} -> export-branch"));
    assert!(c
        .lane_tip_file(&x.dev, "comp2/index.js")
        .contains("pushed-to-branch"));
}

/// it: a branch cut from the lane branch under another name (--branch): should not reconcile the lane
fn hosted_3(x: &Hosted) {
    let c = &x.c;
    let feature = "cut-from-lane";
    c.sh(&format!(
        "git push origin origin/{HOSTED}:refs/heads/{feature}"
    ));
    let r = c.sync_run(&format!("--branch {feature}"));
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{feature} -> noop"));
    lacks(&r, &format!("{HOSTED} ->"));
}

/// it: origin cannot be fetched (--branch): should halt the lane instead of failing the command
fn hosted_4(x: &Hosted) {
    let c = &x.c;
    let origin_url = c.sh("git remote get-url origin").trim().to_string();
    c.sh("git remote set-url origin /no-such-origin");
    let r = c.run_bit(&format!("bit ci sync --branch {HOSTED}"), None, &[]);
    // legacy's `finally`: put origin back before asserting
    c.sh(&format!("git remote set-url origin {origin_url}"));
    assert_fails(&r, "bit ci sync");
    has(&r, &format!("HALTED {HOSTED} ->"));
}

/// it: a same-named lane in THIS scope: should halt under --dry-run and for real, leaving the owner's branch
fn hosted_5(x: &Hosted) {
    let c = &x.c;
    let sha_before = c.branch_tip_sha(HOSTED);
    // Same lane NAME, this repository's own scope; `--alias` because the workspace already tracks the
    // foreign-hosted lane under that name locally.
    c.create_lane_with_snap(
        HOSTED,
        &[("comp2/index.js", &comp2_src("rival-lane-snap"))],
        "rival lane snap",
        "--alias rival",
    );

    // The dry run goes FIRST: run after the real halt, the label would already be there and the no-write claim
    // would prove nothing.
    let refs_before_dry_run = c.remote_refs();
    let dry = c.sync_run(&format!("{HOSTED} --dry-run"));
    assert_fails(&dry, "bit ci sync --dry-run");
    has(
        &dry,
        &format!("HALTED {HOSTED} -> branch {HOSTED} mirrors lane {HOST}/{HOSTED}"),
    );
    // Proof the PR-writing branch was skipped rather than merely having had no PR to write to.
    has(&dry, "Dry-run: the PR is not labelled or commented on");
    assert_eq!(c.remote_refs(), refs_before_dry_run);

    // Bare name => this workspace's defaultScope, i.e. the rival lane.
    let r = c.sync_run(HOSTED);
    assert_fails(&r, "bit ci sync");
    has(
        &r,
        &format!("HALTED {HOSTED} -> branch {HOSTED} mirrors lane {HOST}/{HOSTED}"),
    );
    has(&r, &format!("refusing to plan for {R}/{HOSTED}"));
    assert_eq!(c.branch_tip_sha(HOSTED), sha_before);
    assert!(c
        .file_on_branch(HOSTED, "comp1/index.js")
        .contains("hosted-elsewhere-snap"));
    // The rival lane's content never reached the branch.
    assert!(!c
        .file_on_branch(HOSTED, "comp2/index.js")
        .contains("rival-lane-snap"));
}

/// it: the host removes the lane: --all should close its PR, found through the branch alone
fn hosted_6(x: &Hosted) {
    let c = &x.c;
    // the same-named lane of this scope, from the previous cell, would halt the run
    c.sh(&format!(
        "bit lane remove {R}/{HOSTED} --remote --force --silent"
    ));
    c.sh(&format!(
        "bit lane remove {HOST}/{HOSTED} --remote --force --silent"
    ));
    let r = c.sync_run("--all");
    assert_ok(&r, "bit ci sync --all");
    has(&r, &format!("{HOSTED} -> close-pr"));
}

const HOSTED_CELLS: [fn(&Hosted); 6] = [hosted_1, hosted_2, hosted_3, hosted_4, hosted_5, hosted_6];

fn hosted_through(n: usize) {
    let x = hosted_fixture();
    for cell in &HOSTED_CELLS[..n] {
        cell(&x);
    }
}

#[test]
fn hosted_elsewhere_targeted_by_its_scope_qualified_id_mirrors_onto_the_branch_its_name_maps_to() {
    hosted_through(1);
}

#[test]
fn hosted_elsewhere_a_dev_commit_pushed_to_the_branch_is_exported_to_the_lane_on_the_host_scope() {
    hosted_through(2);
}

#[test]
fn hosted_elsewhere_a_branch_cut_from_the_lane_branch_under_another_name_does_not_reconcile_the_lane(
) {
    hosted_through(3);
}

#[test]
fn hosted_elsewhere_origin_cannot_be_fetched_halts_the_lane_instead_of_failing_the_command() {
    hosted_through(4);
}

#[test]
fn hosted_elsewhere_a_same_named_lane_in_this_scope_halts_under_dry_run_and_for_real() {
    hosted_through(5);
}

#[test]
fn hosted_elsewhere_the_host_removes_the_lane_all_closes_its_pr_through_the_branch_alone() {
    hosted_through(6);
}

// ---------------------------------------------------------------- pins of setup steps bitx lacks

/// `bit lane create <name> --alias <alias>` (hosted-elsewhere cell 5): a new lane with a local alias, for a lane name
/// the workspace already tracks from another scope.
#[test]
fn lane_create_accepts_alias() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", &comp1_src("initial"));
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev --alias rival");
    let lanes = h.json("lane list");
    let dev = lanes["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["id"]["name"] == "dev")
        .cloned();
    let dev = dev.unwrap_or_else(|| panic!("no lane dev: {lanes}"));
    assert_eq!(dev["alias"], "rival", "{lanes}");
}
