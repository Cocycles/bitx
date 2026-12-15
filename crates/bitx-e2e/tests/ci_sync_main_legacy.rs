//! `bitx ci sync`: main-scope reconciliation and `--init` onboarding (legacy's e2e/harmony/ci-sync-main.e2e.ts).
//!
//! Every scenario runs against a local bare git repository as `origin` and a `file://` remote scope, with the git-host
//! env unset (legacy's PR-less path); the drivers are in common/ci_sync.rs (legacy's ci-sync-support.ts).
//!
//! Translation notes: a legacy `describe` is a fixture (`before`) plus cells that run in order on the same state; here
//! each cell is a test that builds the fixture and replays the cells before it (with their assertions: a later cell's
//! state depends on them), then asserts its own. Regex assertions are spelled out with small matchers (`ws_seq`, …),
//! as the e2e crate has no regex dependency. `bit init` in a fresh git repository is bitx's `init` (it writes a
//! `.bitmap` workspace with defaultScope `my-scope`, as legacy's).

use crate::ci_sync;
use crate::common;

use ci_sync::*;
use common::*;
use std::fs;

const SYNC_BRANCH_MAIN: &str = "bit-sync/main";

// ---------------------------------------------------------------- matchers for legacy's regexes

/// `a\s+b\s+c…`: the parts in order, each separated by at least one whitespace character.
fn ws_seq(out: &str, parts: &[&str]) -> bool {
    out.match_indices(parts[0]).any(|(i, _)| {
        let mut rest = &out[i + parts[0].len()..];
        for p in &parts[1..] {
            let trimmed = rest.trim_start();
            if trimmed.len() == rest.len() || !trimmed.starts_with(p) {
                return false;
            }
            rest = &trimmed[p.len()..];
        }
        true
    })
}

/// `<head>\s+<tail>`: `head` (which may end in a newline), whitespace, then `tail`.
fn then_ws(out: &str, head: &str, tail: &str) -> bool {
    ws_seq(out, &[head, tail])
}

fn count(out: &str, needle: &str) -> usize {
    out.matches(needle).count()
}

// ---------------------------------------------------------------- main-scope sync and --dry-run (scenarios E, F)

// F must observe pristine remote refs WHILE drift exists - exactly the state E needs before it runs - so F comes first
// and E right after it.
const DRY_LANE: &str = "dry-lane";

fn ef_before() -> SyncCase {
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    // one clone drives a lane (so `--all` has a lane target to plan), a second moves the main scope
    c.create_lane_with_snap(
        DRY_LANE,
        &[("comp2/index.js", &comp2_src("dry-lane-snap"))],
        "dry lane snap",
        "",
    );
    let dev_main = c.clone_workspace();

    // The main scope moves ahead of the repository: comp1 and comp2 are tagged 0.0.2 and exported, but nothing is
    // committed to git. That is the drift `bit ci sync --main` proposes as a PR.
    dev_main.write("comp1/index.js", &comp1_src("main-scope-v2"));
    dev_main.write("comp2/index.js", &comp2_src("main-scope-v2"));
    c.sh_in(
        &dev_main.ws,
        "bit tag --message \"bump both components on main\"",
    );
    c.sh_in(&dev_main.ws, "bit export");

    // AND unexported source drift on the default branch: comp1 is modified relative to `.bitmap` AND its head moved in
    // the scope - the state that forces a real three-way merge.
    c.h.write("comp1/index.js", &comp1_src("unexported-git-drift"));
    c.sh("git add -A");
    c.sh("git commit -m \"chore: source drift that was never exported\"");
    c.sh(&format!("git push origin {}", c.default_branch));
    c.git_fetch();
    c
}

fn ef_cell_f(c: &SyncCase) {
    let refs_before = c.remote_refs();
    let r = c.sync_run("--all --dry-run");
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(r.output.contains("Dry-run"), "{}", r.output);
    assert!(
        r.output.contains(&format!("{DRY_LANE} -> import-lane")),
        "{}",
        r.output
    );
    assert!(r.output.contains("would open sync PR"), "{}", r.output);
    // the no-write claim is not vacuous only if the drift it would act on was really detected
    assert!(r.output.contains("main -> drift in"), "{}", r.output);
    assert_eq!(c.remote_refs(), refs_before);
    assert!(!c.remote_branch_exists(DRY_LANE));
    assert!(!c.remote_branch_exists(SYNC_BRANCH_MAIN));
}

// The shape that used to PLAN a halt here ("cannot tell which side is newer") now plans adopt-branch: first contact,
// not a conflict. The dry run reports the plan, exits 0, and writes nothing.
fn ef_cell_f2(c: &SyncCase) {
    let refs_before = c.remote_refs();
    let db = &c.default_branch;
    c.sh(&format!("git checkout -f -b {DRY_LANE} origin/{db}"));
    c.h.write(
        "docs/plan.md",
        "dev work this repository never gave bit any state for\n",
    );
    c.sh("git add -A");
    c.sh("git commit -m \"docs: dev work on a lane-mapped branch\"");
    c.sh(&format!("git push origin {DRY_LANE}"));
    c.sh(&format!("git checkout -f {db}"));
    let r = c.sync_run(&format!("{DRY_LANE} --dry-run"));
    // leave the block's refs as F found them - the local branch too, or the next run refuses to reset it
    let cleanup = || {
        c.sh(&format!("git push origin :refs/heads/{DRY_LANE}"));
        c.sh(&format!("git branch -D {DRY_LANE}"));
        c.git_fetch();
    };
    let ok = r.exit_code == 0
        && r.output
            .contains(&format!("Dry-run: {DRY_LANE} -> adopt-branch"))
        && !r.output.contains("HALTED");
    cleanup();
    assert_eq!(
        r.exit_code, 0,
        "bit ci sync --dry-run output:\n{}",
        r.output
    );
    assert!(ok, "{}", r.output);
    assert_eq!(c.remote_refs(), refs_before);
}

fn ef_cell_e(c: &SyncCase) {
    let db = &c.default_branch;
    let r = c.sync_run("--main");
    // unexported source drift on the default branch must not halt the run
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(!r.output.contains("auto-merge-resolve"), "{}", r.output);
    assert!(
        r.output
            .contains(&format!("main -> pushed sync commit to {SYNC_BRANCH_MAIN}")),
        "{}",
        r.output
    );
    assert!(r.output.contains(NO_GIT_HOST_WARNING), "{}", r.output);
    assert!(
        r.output
            .contains("pushed sync branch, skipping PR operations"),
        "{}",
        r.output
    );
    assert!(c.remote_branch_exists(SYNC_BRANCH_MAIN));
    let message = c.branch_tip_message(SYNC_BRANCH_MAIN);
    assert!(message.contains("[bit-sync]"), "{message}");
    assert!(
        message.contains("chore(bit-sync): sync git to latest main scope versions"),
        "{message}"
    );
    assert!(c
        .file_on_branch(SYNC_BRANCH_MAIN, "comp2/index.js")
        .contains("main-scope-v2"));
    // the conflicted file is resolved in favour of the SCOPE, not the git drift
    let on_branch = c.file_on_branch(SYNC_BRANCH_MAIN, "comp1/index.js");
    assert!(
        on_branch.contains("main-scope-v2"),
        "comp1/index.js on origin/{SYNC_BRANCH_MAIN}:\n{on_branch}"
    );
    assert!(!on_branch.contains("unexported-git-drift"), "{on_branch}");
    // non-vacuous: the default branch still holds the drift, and never gained the scope's version
    assert!(c
        .file_on_branch(db, "comp1/index.js")
        .contains("unexported-git-drift"));
    assert!(c
        .file_on_branch(db, "comp2/index.js")
        .contains("comp2: initial"));
    assert_eq!(&c.current_git_branch(), db);
    let tip = c.branch_tip_sha(SYNC_BRANCH_MAIN);
    let rerun = c.sync_run("--main");
    assert_eq!(rerun.exit_code, 0, "bit ci sync output:\n{}", rerun.output);
    assert!(
        rerun.output.contains("main -> converged"),
        "{}",
        rerun.output
    );
    assert_eq!(c.branch_tip_sha(SYNC_BRANCH_MAIN), tip);
}

fn ef_cell_all(c: &SyncCase) {
    let r = c.sync_run("--all");
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{DRY_LANE} -> import-lane")),
        "{}",
        r.output
    );
    assert!(r.output.contains("main ->"), "{}", r.output);
    assert!(c.remote_branch_exists(DRY_LANE));
    assert!(c
        .file_on_branch(DRY_LANE, "comp2/index.js")
        .contains("dry-lane-snap"));
    assert!(c.branch_tip_message(DRY_LANE).contains("Bit-Lane-Head:"));
}

// The main-sync path force-checkouts the sync branch to compute the drift by diff, BEFORE the dry-run return - so before
// this guard a dry run exited 0 with the developer's edit destroyed.
fn ef_cell_dirty_dry_run(c: &SyncCase) {
    let edit = comp1_src("uncommitted-local-edit-that-must-survive");
    let untracked_dir = "scratch";
    c.h.write("comp1/index.js", &edit);
    c.h.write(&format!("{untracked_dir}/notes.txt"), "untracked scratch\n");

    let r = c.run_bit("bit ci sync --main --dry-run", None, &[]);
    assert_ne!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains("--dry-run refuses to run"),
        "{}",
        r.output
    );
    assert!(r.output.contains("comp1/index.js"), "{}", r.output);
    assert!(
        r.output.contains("Commit or stash them first"),
        "{}",
        r.output
    );
    assert_eq!(c.h.read("comp1/index.js"), edit);
    assert!(c.h.path(&format!("{untracked_dir}/notes.txt")).exists());

    // leave the block's workspace as the other cells found it
    c.sh("git checkout -- comp1/index.js");
    fs::remove_dir_all(c.h.path(untracked_dir)).unwrap();
}

#[test]
fn f_all_dry_run_plans_an_action_per_target_and_leaves_every_ref_on_the_git_remote_untouched() {
    let c = ef_before();
    ef_cell_f(&c);
}

#[test]
fn f2_a_dry_run_that_plans_a_first_contact_adoption_reports_it_and_exits_0() {
    let c = ef_before();
    ef_cell_f(&c);
    ef_cell_f2(&c);
}

#[test]
fn e_main_pushes_the_scope_resolved_drift_onto_the_sync_branch_never_the_default_branch_then_converges(
) {
    let c = ef_before();
    ef_cell_f(&c);
    ef_cell_f2(&c);
    ef_cell_e(&c);
}

#[test]
fn all_reconciles_the_lane_and_the_main_scope_in_one_run() {
    let c = ef_before();
    ef_cell_f(&c);
    ef_cell_f2(&c);
    ef_cell_e(&c);
    ef_cell_all(&c);
}

#[test]
fn main_dry_run_over_uncommitted_work_refuses_and_leaves_that_work_exactly_as_it_was() {
    let c = ef_before();
    ef_cell_f(&c);
    ef_cell_f2(&c);
    ef_cell_e(&c);
    ef_cell_all(&c);
    ef_cell_dirty_dry_run(&c);
}

// ---------------------------------------------------------------- main sync recovers from a .bitmap entry whose main file no longer exists

// A component's main file can legitimately move (an env stops emitting `dist/`, so main goes back to source) and the
// old path is deleted in git. The repository's `.bitmap` still names the old path, so the component cannot be loaded
// at all - and one such entry used to fail the whole main-scope checkout. Healed inside the reconciler.
fn heal_before() -> SyncCase {
    let c = SyncCase::setup(Some(json!({ "lanes": [] })));
    let dev_main = c.clone_workspace();

    // comp1: the realistic shape - the new version's main file (main.js) IS in this repository, only the `.bitmap`
    // pointer is stale. comp2: nothing usable is left here at all.
    dev_main.write("comp1/main.js", &comp1_src("main-file-moved"));
    dev_main.remove("comp1/index.js");
    c.sh_in(&dev_main.ws, "bit add comp1 --main main.js --id comp1");
    dev_main.write("comp2/renamed.js", &comp2_src("main-file-moved"));
    dev_main.remove("comp2/index.js");
    c.sh_in(&dev_main.ws, "bit add comp2 --main renamed.js --id comp2");
    c.sh_in(&dev_main.ws, "bit tag --message \"move both main files\"");
    c.sh_in(&dev_main.ws, "bit export");

    // This repository: comp1 has the new main file on disk but `.bitmap` still says index.js; comp2 has neither file.
    c.h.write("comp1/main.js", &comp1_src("main-file-moved"));
    c.h.remove("comp1/index.js");
    c.h.remove("comp2/index.js");
    c.sh("git add -A");
    c.sh("git commit -m \"chore: main files moved; .bitmap still names the old ones\"");
    c.sh(&format!("git push origin {}", c.default_branch));
    c.git_fetch();
    c
}

fn heal_cell_repair(c: &SyncCase) {
    let r = c.sync_run("--main");
    assert_eq!(r.exit_code, 0, "bit ci sync --main output:\n{}", r.output);
    // the old behaviour: "main file index.js was removed from ..." and a HALTED line
    assert!(!r.output.contains("was removed from"), "{}", r.output);
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    // comp1 keeps its directory - only the pointer moved
    assert!(
        r.output.contains("Repointed 1 .bitmap entr"),
        "{}",
        r.output
    );
    assert!(r.output.contains("main.js"), "{}", r.output);
    // comp2 had nothing usable left, so it is re-imported from the scope
    assert!(
        r.output.contains("Untracked 1 component(s)"),
        "{}",
        r.output
    );
    assert!(c.remote_branch_exists(SYNC_BRANCH_MAIN));
}

fn heal_cell_loadable(c: &SyncCase) {
    let bitmap = c.file_on_branch(SYNC_BRANCH_MAIN, ".bitmap");
    // comp1: same rootDir, repaired mainFile
    assert!(bitmap.contains("\"mainFile\": \"main.js\""), "{bitmap}");
    assert!(bitmap.contains("\"rootDir\": \"comp1\""), "{bitmap}");
    // comp2: re-imported from the scope with its current main file
    assert!(bitmap.contains("\"mainFile\": \"renamed.js\""), "{bitmap}");
    assert!(!c
        .branch_paths_matching(SYNC_BRANCH_MAIN, "renamed.js")
        .is_empty());
}

fn heal_cell_converged(c: &SyncCase) {
    let r = c.sync_run("--main");
    assert_eq!(r.exit_code, 0, "bit ci sync --main output:\n{}", r.output);
    assert!(!r.output.contains("Repointed"), "{}", r.output);
    assert!(!r.output.contains("Untracked"), "{}", r.output);
}

#[test]
fn heal_should_repair_both_entries_instead_of_failing_and_open_the_sync_pr() {
    let c = heal_before();
    heal_cell_repair(&c);
}

#[test]
fn heal_should_leave_a_loadable_workspace_on_the_sync_branch_comp1_in_place_comp2_reimported() {
    let c = heal_before();
    heal_cell_repair(&c);
    heal_cell_loadable(&c);
}

#[test]
fn heal_a_second_run_is_converged_the_heal_is_not_reapplied_every_run() {
    let c = heal_before();
    heal_cell_repair(&c);
    heal_cell_loadable(&c);
    heal_cell_converged(&c);
}

// ---------------------------------------------------------------- main-scope direct push (mainSync: direct-push)

// The load-bearing half is the negative: `bit-sync/main` is never created or touched, checked both on the run that
// pushes and on the converged rerun.
#[test]
fn direct_push_should_push_the_drift_onto_the_default_branch_itself_never_creating_the_sync_branch_then_converge(
) {
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"], "mainSync": "direct-push" })));
    let db = c.default_branch.clone();
    // the same drift recipe as scenario E
    let dev_main = c.clone_workspace();
    dev_main.write("comp1/index.js", &comp1_src("direct-push-v2"));
    c.sh_in(&dev_main.ws, "bit tag --message \"bump comp1 on main\"");
    c.sh_in(&dev_main.ws, "bit export");

    let r = c.sync_run("--main");
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    // /main -> direct-push \(pushed (\S+) @ ([0-9a-f]{7,40})\)/
    let summary = r.output.find("main -> direct-push (pushed ").and_then(|i| {
        let rest = &r.output[i + "main -> direct-push (pushed ".len()..];
        let branch_end = rest.find(char::is_whitespace)?;
        let (branch, rest) = rest.split_at(branch_end);
        let rest = rest.strip_prefix(" @ ")?;
        let sha_end = rest.find(')')?;
        let sha = &rest[..sha_end];
        let valid = (7..=40).contains(&sha.len())
            && sha
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase());
        (!branch.is_empty() && valid).then(|| (branch.to_string(), sha.to_string()))
    });
    let (branch, sha) =
        summary.unwrap_or_else(|| panic!("expected a direct-push summary in:\n{}", r.output));
    assert_eq!(branch, db);
    // the sha in the summary is the tip that was actually pushed
    assert!(c.branch_tip_sha(&db).starts_with(&sha));
    let message = c.branch_tip_message(&db);
    assert!(message.contains("[bit-sync]"), "{message}");
    assert!(
        message.contains("chore(bit-sync): sync git to latest main scope versions"),
        "{message}"
    );
    assert!(c
        .file_on_branch(&db, "comp1/index.js")
        .contains("direct-push-v2"));
    assert!(!c.remote_branch_exists(SYNC_BRANCH_MAIN));
    assert!(!r.output.contains("skipping PR operations"), "{}", r.output);
    assert!(!r.output.contains("sync PR"), "{}", r.output);
    assert_eq!(c.current_git_branch(), db);
    assert_eq!(list_lanes_parsed(&c.h, &c.h.ws)["currentLane"], "main");
    let tip = c.branch_tip_sha(&db);
    let rerun = c.sync_run("--main");
    assert_eq!(rerun.exit_code, 0, "bit ci sync output:\n{}", rerun.output);
    assert!(
        rerun.output.contains("main -> converged"),
        "{}",
        rerun.output
    );
    assert_eq!(c.branch_tip_sha(&db), tip);
    assert!(!c.remote_branch_exists(SYNC_BRANCH_MAIN));
}

// ---------------------------------------------------------------- a stale bit-sync/main that conflicts with the default branch

fn stale_before() -> (SyncCase, Helper) {
    let c = SyncCase::setup(Some(json!({})));
    let db = c.default_branch.clone();
    let dev = c.clone_workspace();
    // the scope moves ahead: both components tag 0.0.2; the sync branch proposes that drift
    dev.write("comp1/index.js", &comp1_src("main-scope-v2"));
    dev.write("comp2/index.js", &comp2_src("main-scope-v2"));
    c.sh_in(&dev.ws, "bit tag --message \"bump to 0.0.2\"");
    c.sh_in(&dev.ws, "bit export");
    c.seed_sync("--main");
    // the default branch adopts comp1@0.0.3 while the sync branch recorded 0.0.2 - the same `.bitmap` line on both
    // sides, so the catch-up merge conflicts
    dev.write("comp1/index.js", &comp1_src("main-scope-v3"));
    c.sh_in(
        &dev.ws,
        "bit tag comp1 --message \"bump comp1 to 0.0.3\" --unmodified",
    );
    c.sh_in(&dev.ws, "bit export");
    c.sh("bit checkout head comp1 -x");
    c.sh("git add -A");
    c.sh("git commit -m \"chore: adopt comp1 0.0.3\"");
    c.sh(&format!("git push origin {db}"));
    c.git_fetch();
    (c, dev)
}

fn stale_cell_refork(c: &SyncCase) {
    let tip_before = c.branch_tip_sha(SYNC_BRANCH_MAIN);
    let r = c.sync_run("--main");
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(r.output.contains("re-forking"), "{}", r.output);
    assert!(
        r.output
            .contains(&format!("main -> pushed sync commit to {SYNC_BRANCH_MAIN}")),
        "{}",
        r.output
    );
    assert_ne!(c.branch_tip_sha(SYNC_BRANCH_MAIN), tip_before);
    // the re-forked branch carries the default branch's comp1 and the scope's comp2 drift
    assert!(c
        .file_on_branch(SYNC_BRANCH_MAIN, "comp1/index.js")
        .contains("main-scope-v3"));
    assert!(c
        .file_on_branch(SYNC_BRANCH_MAIN, "comp2/index.js")
        .contains("main-scope-v2"));
    assert!(c
        .file_on_branch(SYNC_BRANCH_MAIN, ".bitmap")
        .contains("0.0.3"));
    // non-vacuous: the default branch never gained the scope's comp2
    assert!(c
        .file_on_branch(&c.default_branch, "comp2/index.js")
        .contains("comp2: initial"));
    // the re-run is a converged no-op
    let rerun = c.sync_run("--main");
    assert_eq!(rerun.exit_code, 0, "bit ci sync output:\n{}", rerun.output);
    assert!(
        rerun.output.contains("main -> converged"),
        "{}",
        rerun.output
    );
}

fn stale_cell_human_commit_halts(c: &SyncCase, dev: &Helper) {
    let db = &c.default_branch;
    // a human pushes straight to the sync branch, and the default branch conflicts with the edit
    c.sh(&format!("git fetch origin {SYNC_BRANCH_MAIN}"));
    c.sh(&format!(
        "git checkout -B {SYNC_BRANCH_MAIN} origin/{SYNC_BRANCH_MAIN}"
    ));
    c.h.write("comp1/index.js", &comp1_src("human-edit-on-sync-branch"));
    c.sh("git add -A");
    c.sh("git commit -m \"fix: a human edit on the sync branch\"");
    c.sh(&format!("git push origin {SYNC_BRANCH_MAIN}"));
    c.sh(&format!("git checkout {db}"));
    dev.write("comp1/index.js", &comp1_src("main-scope-v4"));
    c.sh_in(
        &dev.ws,
        "bit tag comp1 --message \"bump comp1 to 0.0.4\" --unmodified",
    );
    c.sh_in(&dev.ws, "bit export");
    c.sh("bit checkout head comp1 -x");
    c.sh("git add -A");
    c.sh("git commit -m \"chore: adopt comp1 0.0.4\"");
    c.sh(&format!("git push origin {db}"));
    c.git_fetch();

    let tip_before = c.branch_tip_sha(SYNC_BRANCH_MAIN);
    let r = c.sync_run("--main");
    assert_ne!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains("could not bring the sync branch"),
        "{}",
        r.output
    );
    assert!(!r.output.contains("re-forking"), "{}", r.output);
    // the human commit survives
    assert_eq!(c.branch_tip_sha(SYNC_BRANCH_MAIN), tip_before);
    assert!(c
        .file_on_branch(SYNC_BRANCH_MAIN, "comp1/index.js")
        .contains("human-edit-on-sync-branch"));
}

#[test]
fn stale_sync_branch_reforks_the_machine_owned_branch_from_the_default_branch_and_pushes_the_remaining_drift(
) {
    let (c, _dev) = stale_before();
    stale_cell_refork(&c);
}

#[test]
fn stale_sync_branch_keeps_the_halt_when_a_human_commit_sits_on_the_sync_branch() {
    let (c, dev) = stale_before();
    stale_cell_refork(&c);
    stale_cell_human_commit_halts(&c, &dev);
}

// ---------------------------------------------------------------- bit ci sync --init (onboarding scaffolding)

fn workflow_path(c: &SyncCase, name: &str) -> std::path::PathBuf {
    c.h.ws.join(".github").join("workflows").join(name)
}

fn init_cell_scaffold(c: &SyncCase) {
    let db = &c.default_branch;
    let r = c.run_bit("bit ci sync --init", None, &[]);
    let out = &r.output;
    assert_eq!(r.exit_code, 0, "bit ci sync --init output:\n{out}");
    assert!(
        workflow_path(c, "bit-sync.yml").exists(),
        "bit-sync.yml should have been written"
    );
    assert!(
        workflow_path(c, "bit-release.yml").exists(),
        "bit-release.yml should have been written"
    );

    let sync_yml = fs::read_to_string(workflow_path(c, "bit-sync.yml")).unwrap();
    let release_yml = fs::read_to_string(workflow_path(c, "bit-release.yml")).unwrap();
    // single-quoted (legacy's `yamlSingleQuoted` in init-scaffold.ts)
    assert!(
        sync_yml.contains(&format!("branches-ignore: ['{db}', 'bit-sync/**']")),
        "{sync_yml}"
    );
    assert!(
        release_yml.contains(&format!("branches: ['{db}']")),
        "{release_yml}"
    );
    // the mainSyncBranch default must survive the substitution untouched
    assert!(
        sync_yml.contains("main-sync-branch: bit-sync/main"),
        "{sync_yml}"
    );
    assert!(
        release_yml.contains("github.event.pull_request.head.ref != 'bit-sync/main'"),
        "{release_yml}"
    );

    assert!(
        ws_seq(
            out,
            &[".github/workflows/bit-sync.yml", "syncs lanes and branches"]
        ),
        "{out}"
    );
    assert!(
        ws_seq(
            out,
            &[".github/workflows/bit-release.yml", "releases the scope"]
        ),
        "{out}"
    );
    assert!(
        ws_seq(
            out,
            &[
                "workspace.jsonc",
                "added \"teambit.git/ci\": { \"sync\": {} }"
            ]
        ),
        "{out}"
    );
    assert_eq!(
        read_workspace_jsonc(&c.h.ws)["teambit.git/ci"]["sync"],
        json!({})
    );

    // one report, no reconcile banner, the branch the remote names
    assert_eq!(count(out, "Scaffolded bit ci sync"), 1, "{out}");
    assert_eq!(count(out, "steps to go live"), 1, "{out}");
    assert!(!out.contains("Initializing sync command"), "{out}");
    assert!(out.contains(&format!("(default branch: {db})")), "{out}");
    assert!(!out.contains("didn't name its default branch"), "{out}");
    // origin is a bare repository on disk: no server to suggest, no placeholder command
    assert!(!out.contains("GITHUB_SERVER_URL"), "{out}");
    assert!(out.contains("git push -u origin HEAD"), "{out}");
    assert!(out.contains("Run bit ci sync --init again"), "{out}");
}

fn init_cell_idempotent(c: &SyncCase) {
    let sync_before = fs::read_to_string(workflow_path(c, "bit-sync.yml")).unwrap();
    let release_before = fs::read_to_string(workflow_path(c, "bit-release.yml")).unwrap();
    let r = c.run_bit("bit ci sync --init", None, &[]);
    let out = &r.output;
    assert_eq!(r.exit_code, 0, "bit ci sync --init output:\n{out}");
    assert!(
        ws_seq(
            out,
            &[
                ".github/workflows/bit-sync.yml",
                "already exists, left unchanged"
            ]
        ),
        "{out}"
    );
    assert!(
        ws_seq(
            out,
            &[
                ".github/workflows/bit-release.yml",
                "already exists, left unchanged"
            ]
        ),
        "{out}"
    );
    assert!(
        ws_seq(
            out,
            &["workspace.jsonc", "already configures sync, left unchanged"]
        ),
        "{out}"
    );
    assert_eq!(count(out, "Scaffolded bit ci sync"), 1, "{out}");
    assert_eq!(
        fs::read_to_string(workflow_path(c, "bit-sync.yml")).unwrap(),
        sync_before
    );
    assert_eq!(
        fs::read_to_string(workflow_path(c, "bit-release.yml")).unwrap(),
        release_before
    );
}

/// `/git add -- \S*bit-sync\.yml \S*bit-release\.yml \S*workspace\.jsonc/`
fn stages_the_three(out: &str) -> bool {
    out.match_indices("git add -- ").any(|(i, m)| {
        let rest = &out[i + m.len()..];
        let mut tokens = rest.split(' ');
        let (Some(a), Some(b), Some(cc)) = (tokens.next(), tokens.next(), tokens.next()) else {
            return false;
        };
        let third = cc.split(char::is_whitespace).next().unwrap_or("");
        !a.contains(char::is_whitespace)
            && !b.contains(char::is_whitespace)
            && a.ends_with("bit-sync.yml")
            && b.ends_with("bit-release.yml")
            && third.contains("workspace.jsonc")
    })
}

fn init_cell_stages(c: &SyncCase) {
    let before = c.run_bit("bit ci sync --init", None, &[]);
    assert_eq!(before.exit_code, 0, "{}", before.output);
    // the two runs above left the workflows and workspace.jsonc uncommitted: a re-run must still stage them
    assert!(stages_the_three(&before.output), "{}", before.output);
    c.sh("git add -A && git -c user.email=e2e@bit.dev -c user.name=e2e commit -q -m \"mirror the scope\"");
    let after = c.run_bit("bit ci sync --init", None, &[]);
    assert_eq!(after.exit_code, 0, "{}", after.output);
    assert!(
        after.output.contains("nothing to commit"),
        "{}",
        after.output
    );
    assert!(!after.output.contains("git commit"), "{}", after.output);
    assert!(
        after.output.contains("git push -u origin HEAD"),
        "{}",
        after.output
    );
}

#[test]
fn init_scaffolds_both_workflow_files_adds_the_sync_config_block_prints_the_report_once_and_exits_0(
) {
    let c = SyncCase::setup(None);
    init_cell_scaffold(&c);
}

#[test]
fn init_is_idempotent_a_second_run_skips_both_files_and_the_config_block_and_still_exits_0() {
    let c = SyncCase::setup(None);
    init_cell_scaffold(&c);
    init_cell_idempotent(&c);
}

#[test]
fn init_stages_files_that_exist_but_were_never_committed_and_prints_no_commit_once_they_are_committed(
) {
    let c = SyncCase::setup(None);
    init_cell_scaffold(&c);
    init_cell_idempotent(&c);
    init_cell_stages(&c);
}

/// `git init` + `bit init --skip-interactive` in a new directory of the case, with `.github/` git-ignored.
fn ignored_github_repo(c: &SyncCase) -> std::path::PathBuf {
    let repo = new_directory(&c.h);
    c.sh_in(&repo, "git init");
    c.sh_in(&repo, "bit init --skip-interactive");
    let gi = repo.join(".gitignore");
    let mut s = fs::read_to_string(&gi).unwrap_or_default();
    s.push_str("\n.github/\n");
    fs::write(&gi, s).unwrap();
    repo
}

#[test]
fn init_force_adds_workflow_files_that_gitignore_matches_so_the_rest_of_step_1_still_runs() {
    // the describe's fixture (a synced workspace) isn't used by this cell: a fresh repository is
    let c = SyncCase::bare_case();
    let repo = ignored_github_repo(&c);
    c.sh_in(
        &repo,
        "git add -A && git -c user.email=e2e@bit.dev -c user.name=e2e commit -q -m \"workspace\"",
    );
    // a change the user staged before: the printed commit must leave it out
    fs::write(repo.join("unrelated.txt"), "staged before --init\n").unwrap();
    c.sh_in(&repo, "git add unrelated.txt");
    let r = c.run_bit("bit ci sync --init", Some(&repo), &[]);
    let out = &r.output;
    assert_eq!(r.exit_code, 0, "{out}");
    let add = "git add -- workspace.jsonc AGENTS.md";
    let force_add =
        "git add -f -- .github/workflows/bit-sync.yml .github/workflows/bit-release.yml";
    let commit = "git commit -m 'Mirror my-scope' -- workspace.jsonc AGENTS.md .github/workflows/bit-sync.yml .github/workflows/bit-release.yml";
    assert!(out.contains(add), "{out}");
    assert!(out.contains(force_add), "{out}");
    assert!(out.contains(".gitignore matches these"), "{out}");
    // printed with the paths on a continuation line
    assert!(
        then_ws(
            out,
            "git commit -m 'Mirror my-scope' -- \\\n",
            "workspace.jsonc AGENTS.md .github/workflows/bit-sync.yml .github/workflows/bit-release.yml\n"
        ),
        "{out}"
    );
    // the printed commands really work: both workflows are committed, the unrelated file stays staged
    c.sh_in(
        &repo,
        &format!(
            "{add} && {force_add} && git -c user.email=e2e@bit.dev -c user.name=e2e {}",
            &commit["git ".len()..]
        ),
    );
    let committed = c.sh_in(&repo, "git show --name-only --format= HEAD");
    assert!(
        committed.contains(".github/workflows/bit-sync.yml"),
        "{committed}"
    );
    assert!(
        committed.contains(".github/workflows/bit-release.yml"),
        "{committed}"
    );
    assert!(committed.contains("workspace.jsonc"), "{committed}");
    assert!(committed.contains("AGENTS.md"), "{committed}");
    assert!(!committed.contains("unrelated.txt"), "{committed}");
    assert!(c
        .sh_in(&repo, "git diff --cached --name-only")
        .contains("unrelated.txt"));
}

#[test]
fn init_force_adds_ignored_workflow_files_also_before_the_first_commit_which_git_add_a_would_skip()
{
    let c = SyncCase::bare_case();
    let repo = ignored_github_repo(&c);
    let r = c.run_bit("bit ci sync --init", Some(&repo), &[]);
    let out = &r.output;
    assert_eq!(r.exit_code, 0, "{out}");
    assert!(
        then_ws(
            out,
            "git add -A\n",
            "git add -f -- .github/workflows/bit-sync.yml .github/workflows/bit-release.yml\n"
        ),
        "{out}"
    );
    c.sh_in(&repo, "git add -A && git add -f -- .github/workflows/bit-sync.yml .github/workflows/bit-release.yml");
    let staged = c.sh_in(&repo, "git diff --cached --name-only");
    assert!(
        staged.contains(".github/workflows/bit-sync.yml"),
        "{staged}"
    );
    assert!(
        staged.contains(".github/workflows/bit-release.yml"),
        "{staged}"
    );
}

/// `/^\s+\S+ \.github[/\\]workflows[/\\]bit-sync\.yml/m`
fn cwd_relative_workflow_line(out: &str) -> bool {
    let lines: Vec<&str> = out.split('\n').collect();
    lines.iter().enumerate().any(|(i, line)| {
        let stripped = line.trim_start();
        let leading_ws = stripped.len() < line.len() || (i > 0 && lines[i - 1].trim().is_empty());
        if !leading_ws {
            return false;
        }
        let Some((token, rest)) = stripped.split_once(' ') else {
            return false;
        };
        !token.is_empty()
            && rest
                .replace('\\', "/")
                .starts_with(".github/workflows/bit-sync.yml")
    })
}

// Built by hand because bit refuses to `init` a workspace inside another workspace - the repo root must be a plain git
// repo that is NOT itself a workspace, exactly how a monorepo looks.
#[test]
fn init_should_write_the_workflows_at_the_repository_root_when_the_workspace_is_in_a_subdirectory()
{
    let c = SyncCase::bare_case();
    let repo_root = new_directory(&c.h);
    let ws_dir = repo_root.join("packages").join("app");
    fs::create_dir_all(&ws_dir).unwrap();
    c.sh_in(&repo_root, "git init");
    c.sh_in(&ws_dir, "bit init");
    let r = c.run_bit("bit ci sync --init", Some(&ws_dir), &[]);
    let out = &r.output;

    // non-vacuous: the run really used the SUBDIRECTORY workspace
    assert_eq!(r.exit_code, 0, "bit ci sync --init output:\n{out}");
    assert!(
        ws_dir.join("workspace.jsonc").exists(),
        "the subdir must be its own workspace"
    );
    assert!(
        ws_seq(out, &["workspace.jsonc", "added \"teambit.git/ci\""]),
        "{out}"
    );
    assert!(fs::read_to_string(ws_dir.join("workspace.jsonc"))
        .unwrap()
        .contains("teambit.git/ci"));
    assert!(!repo_root.join("workspace.jsonc").exists());

    assert!(
        repo_root.join(".github/workflows/bit-sync.yml").exists(),
        "bit-sync.yml belongs at the repo root, where GitHub looks for it"
    );
    assert!(repo_root.join(".github/workflows/bit-release.yml").exists());
    // the actions must chdir into the workspace
    for file in ["bit-sync.yml", "bit-release.yml"] {
        let yml = fs::read_to_string(repo_root.join(".github/workflows").join(file)).unwrap();
        assert!(yml.contains("ws-dir: 'packages/app'"), "{file}:\n{yml}");
    }
    assert!(!ws_dir.join(".github").exists(), "no .github may be created under the subdirectory workspace - GitHub would never discover it");
    // the reported path resolves from where the user is standing (with '/', as git prints paths, on Windows too)
    assert!(
        out.contains("../../.github/workflows/bit-sync.yml "),
        "{out}"
    );
    assert!(
        !cwd_relative_workflow_line(out),
        "a cwd-relative path that misses the repository root:\n{out}"
    );
    // no remote: the branch is a guess, and the repository is created from its root, not the subdirectory
    assert!(out.contains("no remote names the default branch"), "{out}");
    assert!(
        out.contains("--source ../.. --remote origin --push"),
        "{out}"
    );
}

/// A repository with a GitHub `origin`, never contacted: `origin/HEAD` is set by hand, so the default branch is detected
/// locally. `env` pins the server, so the host's own GITHUB_* variables don't leak in.
fn init_with_github_origin(
    c: &SyncCase,
    origin_url: &str,
    env: &[(&str, &str)],
) -> (String, String) {
    let repo = new_directory(&c.h);
    c.sh_in(&repo, "git init");
    c.sh_in(&repo, "bit init --skip-interactive");
    c.sh_in(&repo, &format!("git remote add origin {origin_url}"));
    c.sh_in(
        &repo,
        "git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/trunk",
    );
    let r = c.run_bit("bit ci sync --init", Some(&repo), env);
    assert_eq!(r.exit_code, 0, "bit ci sync --init output:\n{}", r.output);
    let sync_yml = fs::read_to_string(repo.join(".github/workflows/bit-sync.yml")).unwrap();
    (r.output, sync_yml)
}

#[test]
fn init_prints_the_github_com_steps_as_commands_for_the_origin_repository() {
    let c = SyncCase::bare_case();
    let (out, sync_yml) = init_with_github_origin(
        &c,
        "https://github.com/acme/shop.git",
        &[
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_API_URL", "https://api.github.com"),
        ],
    );
    assert!(
        sync_yml.contains("branches-ignore: ['trunk', 'bit-sync/**']"),
        "{sync_yml}"
    );
    // a workspace at the repository root leaves ws-dir commented out
    assert!(
        sync_yml.contains("# ws-dir: packages/my-workspace"),
        "{sync_yml}"
    );
    assert!(
        out.contains("mirrored to acme/shop (default branch: trunk)"),
        "{out}"
    );
    assert!(out.contains("Next: 3 steps to go live"), "{out}");
    assert!(
        out.contains("gh secret set BIT_CONFIG_ACCESS_TOKEN -R acme/shop"),
        "{out}"
    );
    assert!(
        out.contains("gh secret set BIT_SYNC_GH_TOKEN -R acme/shop"),
        "{out}"
    );
    // the instant sync: the repository's dispatch API, no relay service or app
    assert!(
        out.contains("https://api.github.com/repos/acme/shop/dispatches"),
        "{out}"
    );
    assert!(!out.contains("github.com/apps/bit-git-sync"), "{out}");
}

#[test]
fn init_prints_the_dispatch_webhook_on_the_server_api_for_a_github_enterprise_server_origin() {
    let c = SyncCase::bare_case();
    let (out, _) = init_with_github_origin(
        &c,
        "https://ghe.corp.example/acme/store.git",
        &[
            ("GITHUB_SERVER_URL", "https://ghe.corp.example"),
            ("GITHUB_API_URL", "https://ghe.corp.example/api/v3"),
        ],
    );
    assert!(
        out.contains("mirrored to ghe.corp.example/acme/store (default branch: trunk)"),
        "{out}"
    );
    assert!(
        out.contains("gh secret set BIT_CONFIG_ACCESS_TOKEN -R ghe.corp.example/acme/store"),
        "{out}"
    );
    assert!(
        out.contains("https://ghe.corp.example/api/v3/repos/acme/store/dispatches"),
        "{out}"
    );
    assert!(out.contains("Authorization: Bearer"), "{out}");
    assert!(out.contains("drops its custom headers"), "{out}");
    assert!(!out.contains("github.com/apps/bit-git-sync"), "{out}");
}
