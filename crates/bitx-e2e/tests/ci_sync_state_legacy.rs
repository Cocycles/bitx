//! `bitx ci sync`: the state model (legacy's e2e/harmony/ci-sync-state.e2e.ts) - where the reconciler's state comes
//! from (the `.bitmap` committed on the branch), rather than the reconcile cycle itself.
//!
//! Same environment as the other ci-sync suites (drivers in common/ci_sync.rs): a local bare git repository as
//! `origin`, a `file://` remote scope, no git-host credentials (PR-less path).
//!
//! Translation notes: a legacy `describe` is a fixture (`before`) plus cells that run in order on the same state; here
//! each cell is a test that builds the fixture and replays the cells before it (with their assertions), then asserts
//! its own. legacy's `bit fetch --lanes` (in `laneTipFile` / `laneSideEdit`) is `lane fetch` (see the driver).

use crate::ci_sync;
use crate::common;

use ci_sync::*;
use common::*;

fn lanes_all() -> Value {
    json!({ "lanes": ["*"] })
}

// ---------------------------------------------------------------- a developer who snaps and exports from the branch advances the branch's own state

// The later cells guard the first: dev commits must still be detected on top of the newly advanced state, or
// "converged" would just be a synonym for "blind".
const DEV_SNAP: &str = "dev-snap";

fn dev_snap_before() -> (SyncCase, Helper) {
    let c = SyncCase::setup(Some(lanes_all()));
    let dev = c.create_lane_with_snap(
        DEV_SNAP,
        &[("comp1/index.js", &comp1_src("lane-snap-1"))],
        "lane snap 1",
        "",
    );
    c.seed_sync(DEV_SNAP);
    (c, dev)
}

fn dev_snap_cell_converged(c: &SyncCase, dev: &Helper) {
    let (lane, db) = (DEV_SNAP, &c.default_branch);
    c.git_fetch();
    c.sh(&format!("git checkout -f -B {lane} origin/{lane}"));
    c.h.write("comp2/index.js", &comp2_src("dev-snapped-on-branch"));
    c.sh("bit snap --message \"dev snaps comp2 on the branch\"");
    c.sh("bit export");
    c.sh("git add -A");
    c.sh("git commit -m \"feat: snap comp2 from the branch\"");
    c.sh(&format!("git push origin {lane}"));
    let dev_commit_sha = c.sh("git rev-parse HEAD").trim().to_string();
    c.sh(&format!("git checkout -f {db}"));
    c.git_fetch();
    let lane_after_dev_work = c.remote_lane_fingerprint(lane);
    let branch_tip_after_dev_work = c.branch_tip_sha(lane);

    // non-vacuous: the dev commit really did move `.bitmap`, and it really is the branch tip
    let changed = c.sh(&format!("git show --stat --format= origin/{lane}"));
    assert!(
        changed.contains(".bitmap"),
        "files in the dev commit:\n{changed}"
    );
    assert_eq!(branch_tip_after_dev_work, dev_commit_sha);

    let r = c.sync_run(lane);
    // The plan may name a PROBING export (export-branch), but the snap finds nothing pending and the run settles as
    // converged with zero writes - the contract here.
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> noop (converged")),
        "{}",
        r.output
    );
    assert!(
        !r.output.contains(&format!("{lane} -> merge-diverged")),
        "{}",
        r.output
    );
    assert!(
        !r.output.contains(&format!("{lane} -> import-lane")),
        "{}",
        r.output
    );
    assert_eq!(c.branch_tip_sha(lane), branch_tip_after_dev_work);
    assert_eq!(c.remote_lane_fingerprint(lane), lane_after_dev_work);
    assert!(c
        .file_on_branch(lane, "comp2/index.js")
        .contains("dev-snapped-on-branch"));
    assert!(c
        .lane_tip_file(dev, "comp2/index.js")
        .contains("dev-snapped-on-branch"));
}

fn dev_snap_cell_plain_commit(c: &SyncCase, dev: &Helper) {
    let lane = DEV_SNAP;
    let lane_before = c.remote_lane_fingerprint(lane);
    let dev_commit_sha = c.branch_side_commit(
        lane,
        &c.default_branch,
        "comp2/index.js",
        &comp2_src("plain-dev-edit-after-snap"),
        "feat: edit comp2 without snapping",
    );
    let r = c.sync_run(lane);
    // the developer's state commit is the baseline, not the last sync commit
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> export-branch")),
        "{}",
        r.output
    );
    assert_ne!(c.remote_lane_fingerprint(lane), lane_before);
    assert!(c
        .lane_tip_file(dev, "comp2/index.js")
        .contains("plain-dev-edit-after-snap"));
    assert!(c
        .sh(&format!("git log origin/{lane} --format=%H"))
        .contains(&dev_commit_sha));
    // the pair settles, it does not oscillate
    let tip = c.branch_tip_sha(lane);
    let rerun = c.sync_run(lane);
    assert_eq!(rerun.exit_code, 0, "bit ci sync output:\n{}", rerun.output);
    assert!(
        rerun
            .output
            .contains(&format!("{lane} -> noop (converged)")),
        "{}",
        rerun.output
    );
    assert_eq!(c.branch_tip_sha(lane), tip);
}

// The probing export snaps the unsnapped edit immediately instead of declaring a blind convergence.
fn dev_snap_cell_unsnapped_rides_along(c: &SyncCase, dev: &Helper) {
    let (lane, db) = (DEV_SNAP, &c.default_branch);
    c.git_fetch();
    c.sh(&format!("git checkout -f -B {lane} origin/{lane}"));
    // comp1 is snapped AND exported, so `.bitmap` moves and the branch's state matches the lane's ...
    c.h.write("comp1/index.js", &comp1_src("snapped-and-exported"));
    c.sh("bit snap --message \"dev snaps comp1\"");
    c.sh("bit export");
    // ... and only THEN comp2 is edited, so it is in the same git commit but in no snap.
    c.h.write("comp2/index.js", &comp2_src("never-snapped-edit"));
    c.sh("git add -A");
    c.sh("git commit -m \"feat: snap comp1, and edit comp2 without snapping it\"");
    c.sh(&format!("git push origin {lane}"));
    c.sh(&format!("git checkout -f {db}"));
    c.git_fetch();
    let lane_after_dev_work = c.remote_lane_fingerprint(lane);

    let r = c.sync_run(lane);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> export-branch (lane")),
        "{}",
        r.output
    );
    // the probe found real pending work, so the lane moved and now carries BOTH halves of the commit
    assert_ne!(c.remote_lane_fingerprint(lane), lane_after_dev_work);
    assert!(c
        .lane_tip_file(dev, "comp2/index.js")
        .contains("never-snapped-edit"));
    assert!(c
        .lane_tip_file(dev, "comp1/index.js")
        .contains("snapped-and-exported"));
}

fn dev_snap_cell_plain_non_component_commit(c: &SyncCase, dev: &Helper) {
    let lane = DEV_SNAP;
    let lane_before = c.remote_lane_fingerprint(lane);
    c.branch_side_commit(
        lane,
        &c.default_branch,
        "docs/note.md",
        "a plain commit\n",
        "docs: an ordinary commit",
    );
    let r = c.sync_run(lane);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> export-branch")),
        "{}",
        r.output
    );
    assert_eq!(c.remote_lane_fingerprint(lane), lane_before);
    assert!(c
        .lane_tip_file(dev, "comp2/index.js")
        .contains("never-snapped-edit"));
}

#[test]
fn dev_snap_should_read_the_pair_as_converged_when_the_developer_already_did_the_sync_and_write_nothing(
) {
    let (c, dev) = dev_snap_before();
    dev_snap_cell_converged(&c, &dev);
}

#[test]
fn dev_snap_should_still_export_a_plain_dev_commit_made_on_top_of_that_new_state_then_settle() {
    let (c, dev) = dev_snap_before();
    dev_snap_cell_converged(&c, &dev);
    dev_snap_cell_plain_commit(&c, &dev);
}

#[test]
fn dev_snap_should_export_an_unsnapped_edit_riding_along_with_a_bitmap_commit_immediately() {
    let (c, dev) = dev_snap_before();
    dev_snap_cell_converged(&c, &dev);
    dev_snap_cell_plain_commit(&c, &dev);
    dev_snap_cell_unsnapped_rides_along(&c, &dev);
}

#[test]
fn dev_snap_should_settle_a_plain_non_component_commit_with_a_ledger_commit_moving_nothing_on_the_lane(
) {
    let (c, dev) = dev_snap_before();
    dev_snap_cell_converged(&c, &dev);
    dev_snap_cell_plain_commit(&c, &dev);
    dev_snap_cell_unsnapped_rides_along(&c, &dev);
    dev_snap_cell_plain_non_component_commit(&c, &dev);
}

// ---------------------------------------------------------------- a source edit hidden under a later .bitmap-only commit is dev work, not convergence

// The bundled-commit blindness split across TWO commits: a source edit in one commit, then a `.bitmap`-touching commit
// that leaves the parsed state identical. The newest `.bitmap` commit becomes the state commit, nothing rides above it,
// and a single-commit suspicion check would read the pair as converged.
const SPLIT: &str = "split-bundle";

fn split_before() -> (SyncCase, Helper) {
    let c = SyncCase::setup(Some(lanes_all()));
    let dev = c.create_lane_with_snap(
        SPLIT,
        &[("comp1/index.js", &comp1_src("split-v1"))],
        "split v1",
        "",
    );
    c.seed_sync(SPLIT);

    c.git_fetch();
    c.sh(&format!("git checkout -f -B {SPLIT} origin/{SPLIT}"));
    // commit A: a real source edit, no `.bitmap` change
    c.h.write("comp2/index.js", &comp2_src("edit-under-the-bitmap-commit"));
    c.sh("git add -A");
    c.sh("git commit -m \"feat: edit comp2\"");
    // commit B: `.bitmap` touched, parsed state identical - B becomes the state commit and hides A
    let mut bitmap = c.h.read(".bitmap");
    bitmap.push('\n');
    c.h.write(".bitmap", &bitmap);
    c.sh("git add -A");
    c.sh("git commit -m \"chore: touch .bitmap\"");
    c.sh(&format!("git push origin {SPLIT}"));
    c.sh(&format!("git checkout -f {}", c.default_branch));
    (c, dev)
}

fn split_cell_exports(c: &SyncCase, dev: &Helper) {
    let r = c.sync_run(SPLIT);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{SPLIT} -> export-branch")),
        "{}",
        r.output
    );
    let on_lane = c.lane_tip_file(dev, "comp2/index.js");
    assert!(
        on_lane.contains("edit-under-the-bitmap-commit"),
        "comp2/index.js on the lane tip:\n{on_lane}"
    );
}

fn split_cell_converges(c: &SyncCase) {
    let sha_before = c.branch_tip_sha(SPLIT);
    let r = c.sync_run(SPLIT);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{SPLIT} -> noop (converged")),
        "{}",
        r.output
    );
    assert_eq!(c.branch_tip_sha(SPLIT), sha_before);
}

#[test]
fn split_bundle_exports_the_hidden_edit_onto_the_lane_instead_of_declaring_convergence() {
    let (c, dev) = split_before();
    split_cell_exports(&c, &dev);
}

#[test]
fn split_bundle_a_second_run_converges_without_pushing_anything() {
    let (c, dev) = split_before();
    split_cell_exports(&c, &dev);
    split_cell_converges(&c);
}

// ---------------------------------------------------------------- a developer's own .bitmap commit must not launder a branch into deletion

// Two independent defences: deletion requires attribution AND the marker on the tip; an unexported lane pointer is not
// attribution at all.
const LAUNDER: &str = "launder";
/// a developer branch whose `.bitmap` points at a lane that was never exported anywhere
const UNEXPORTED_BRANCH: &str = "never-pushed";

fn launder_before() -> SyncCase {
    let c = SyncCase::setup(Some(lanes_all()));
    c.create_lane_with_snap(
        LAUNDER,
        &[("comp1/index.js", &comp1_src("launder-snap"))],
        "launder lane snap",
        "",
    );
    c.seed_sync(LAUNDER);
    c
}

fn launder_cell_keep(c: &SyncCase) {
    let (lane, db) = (LAUNDER, &c.default_branch);
    // An unexported snap whose commit carries ONLY `.bitmap` - the marker defence in isolation.
    c.git_fetch();
    c.sh(&format!("git checkout -f -B {lane} origin/{lane}"));
    c.h.write("comp2/index.js", &comp2_src("unexported-local-snap"));
    c.sh("bit snap --message \"dev snaps comp2 but never exports it\"");
    c.sh("git add .bitmap");
    c.sh("git commit -m \"chore: record a local snap that was never exported\"");
    c.sh(&format!("git push origin {lane}"));
    c.sh(&format!("git checkout -f {db}"));
    c.git_fetch();
    let tip_before = c.branch_tip_sha(lane);

    // non-vacuous: the tip really is the state commit, and it still carries the lane pointer
    let changed = c.sh(&format!("git show --stat --format= origin/{lane}"));
    assert!(
        changed.contains(".bitmap"),
        "files in the dev commit:\n{changed}"
    );
    assert!(!c.branch_tip_message(lane).contains("[bit-sync]"));
    assert!(c.file_on_branch(lane, ".bitmap").contains("_bit_lane"));

    remove_remote_lane(&c.h, lane, "--force");
    let r = c.sync_run(lane);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> close-pr")),
        "{}",
        r.output
    );
    assert!(
        r.output.contains(&format!(
            "branch {lane} kept: its tip was not written by bit ci sync"
        )),
        "{}",
        r.output
    );
    assert!(
        !r.output.contains("branch carries unmerged commits"),
        "{}",
        r.output
    );
    assert!(
        c.remote_branch_exists(lane),
        "origin/{lane} must survive - its snap exists nowhere else"
    );
    assert_eq!(c.branch_tip_sha(lane), tip_before);
    // the .bitmap-only commit is the tip: the unexported pointer is what the guard protected
    assert!(c.file_on_branch(lane, ".bitmap").contains("_bit_lane"));

    let rerun = c.sync_run("--all");
    assert_eq!(rerun.exit_code, 0, "bit ci sync output:\n{}", rerun.output);
    assert!(
        rerun.output.contains(&format!("branch {lane} kept")),
        "{}",
        rerun.output
    );
    assert!(c.remote_branch_exists(lane));
    assert_eq!(c.branch_tip_sha(lane), tip_before);
}

fn launder_cell_never_exported_lane(c: &SyncCase) {
    let (branch, db) = (UNEXPORTED_BRANCH, &c.default_branch);
    c.git_fetch();
    c.sh(&format!("git checkout -f -B {branch} origin/{db}"));
    c.sh(&format!("bit lane create {branch}"));
    c.h.write("comp1/index.js", &comp1_src("work-on-a-never-pushed-lane"));
    c.sh("git add -A");
    c.sh("git commit -m \"feat: start a lane locally, never export it\"");
    c.sh(&format!("git push origin {branch}"));
    let tip_before = c.sh("git rev-parse HEAD").trim().to_string();
    // put the workspace back the way a fresh CI checkout would find it
    c.sh("bit switch main");
    c.sh(&format!("git checkout -f {db}"));
    c.git_fetch();

    // non-vacuous: the branch really does carry an UNEXPORTED lane pointer
    let bitmap = c.file_on_branch(branch, ".bitmap");
    assert!(bitmap.contains("_bit_lane"), "{bitmap}");
    assert!(bitmap.contains(branch), "{bitmap}");
    let compact: String = bitmap.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(compact.contains("\"exported\":false"), "{bitmap}");

    let r = c.sync_run("--all");
    assert_eq!(r.exit_code, 0, "bit ci sync --all output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{branch} -> noop")),
        "{}",
        r.output
    );
    assert!(
        !r.output.contains(&format!("{branch} -> close-pr")),
        "{}",
        r.output
    );
    assert!(
        c.remote_branch_exists(branch),
        "origin/{branch} must still exist"
    );
    assert_eq!(c.branch_tip_sha(branch), tip_before);
    assert!(c
        .file_on_branch(branch, "comp1/index.js")
        .contains("work-on-a-never-pushed-lane"));
}

#[test]
fn launder_should_keep_a_branch_whose_tip_is_a_developers_bitmap_commit_when_the_lane_is_removed_twice(
) {
    let c = launder_before();
    launder_cell_keep(&c);
}

#[test]
fn launder_should_ignore_a_branch_whose_bitmap_points_at_a_never_exported_lane_not_read_it_as_removed(
) {
    let c = launder_before();
    launder_cell_keep(&c);
    launder_cell_never_exported_lane(&c);
}

// ---------------------------------------------------------------- a cold runner (fresh clone, empty local scope) reconciles a diverged pair

// The value of these cells is entirely in the `make_local_scope_cold()` call: run the same fixtures warm and they pass
// against broken code too.
const COLD: &str = "cold-start";

fn cold_before() -> (SyncCase, Helper) {
    let c = SyncCase::setup(Some(lanes_all()));
    let dev = c.create_lane_with_snap(
        COLD,
        &[("comp1/index.js", &comp1_src("cold-lane-snap-1"))],
        "cold lane snap 1",
        "",
    );
    c.seed_sync(COLD);
    (c, dev)
}

fn cold_cell_merge_diverged(c: &SyncCase, dev: &Helper) {
    let lane = COLD;
    // Diverge on DIFFERENT files, so a correct merge is conflict-free and only the cold-start machinery can fail.
    c.lane_side_edit(
        dev,
        "comp1/index.js",
        &comp1_src("cold-lane-snap-2"),
        "cold lane snap 2",
    );
    c.branch_side_commit(
        lane,
        &c.default_branch,
        "comp2/index.js",
        &comp2_src("cold-branch-dev"),
        "feat: dev edits comp2",
    );
    c.make_local_scope_cold();
    let objects_when_cold = c.scope_object_count();
    let bitmap_on_branch = c.file_on_branch(lane, ".bitmap");

    let r = c.sync_run(lane);
    // non-vacuous: the scope really was cold, and the branch really does name the lane
    assert_eq!(
        objects_when_cold, 0,
        "the local scope must hold no objects at all when the run starts"
    );
    assert!(
        bitmap_on_branch.contains(lane),
        ".bitmap on origin/{lane}:\n{bitmap_on_branch}"
    );
    assert!(bitmap_on_branch.contains("_bit_lane"), "{bitmap_on_branch}");
    // it had to fetch everything it used, which is what "cold" costs
    assert!(
        c.scope_object_count() > 0,
        "the run must have imported objects into the empty scope"
    );

    // the guard must read the branch, not the scope cache
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> merge-diverged")),
        "{}",
        r.output
    );
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(
        !r.output.contains("the branch's .bitmap points at \"main\""),
        "{}",
        r.output
    );
    assert!(r.output.contains("with no conflicts"), "{}", r.output);
    assert!(c
        .file_on_branch(lane, "comp1/index.js")
        .contains("cold-lane-snap-2"));
    assert!(c
        .file_on_branch(lane, "comp2/index.js")
        .contains("cold-branch-dev"));
    assert!(c
        .lane_tip_file(dev, "comp1/index.js")
        .contains("cold-lane-snap-2"));
    assert!(c
        .lane_tip_file(dev, "comp2/index.js")
        .contains("cold-branch-dev"));

    // cold and warm agree on the state
    let tip = c.branch_tip_sha(lane);
    let rerun = c.sync_run(lane);
    assert_eq!(rerun.exit_code, 0, "bit ci sync output:\n{}", rerun.output);
    assert!(
        rerun
            .output
            .contains(&format!("{lane} -> noop (converged)")),
        "{}",
        rerun.output
    );
    assert_eq!(c.branch_tip_sha(lane), tip);
}

fn cold_cell_lane_moves(c: &SyncCase, dev: &Helper) {
    let lane = COLD;
    // Only the lane moves - but the branch tip is the previous merge's ledger commit, which bundles sources, so the
    // plan is merge-diverged: the merge brings the lane's edit in, and the snap finds nothing of the branch's own.
    c.lane_side_edit(
        dev,
        "comp1/index.js",
        &comp1_src("cold-lane-snap-3"),
        "cold lane snap 3",
    );
    c.make_local_scope_cold();
    let r = c.sync_run(lane);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> merge-diverged")),
        "{}",
        r.output
    );
    assert!(r.output.contains("nothing new to export"), "{}", r.output);
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(
        !r.output
            .contains("reported success but the workspace is on"),
        "{}",
        r.output
    );
    assert!(c
        .file_on_branch(lane, "comp1/index.js")
        .contains("cold-lane-snap-3"));
}

fn cold_cell_branch_moves(c: &SyncCase, dev: &Helper) {
    let lane = COLD;
    // Only the branch moves, so the plan is export-branch: snap the dev commit onto the lane.
    let dev_commit_sha = c.branch_side_commit(
        lane,
        &c.default_branch,
        "comp2/index.js",
        &comp2_src("cold-branch-dev-2"),
        "feat: comp2 again",
    );
    let tip_before_sync = c.branch_tip_sha(lane);
    c.make_local_scope_cold();
    let r = c.sync_run(lane);
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(
        r.output.contains(&format!("{lane} -> export-branch")),
        "{}",
        r.output
    );
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(
        !r.output.contains("Refusing destructive recovery"),
        "{}",
        r.output
    );
    assert!(c
        .lane_tip_file(dev, "comp2/index.js")
        .contains("cold-branch-dev-2"));
    assert_ne!(c.branch_tip_sha(lane), tip_before_sync);
    assert!(c.branch_tip_message(lane).contains("[bit-sync]"));
    // never force-pushed: the developer's commit is still in the history
    assert!(c
        .sh(&format!("git log origin/{lane} --format=%H"))
        .contains(&dev_commit_sha));
}

#[test]
fn cold_should_merge_both_sides_on_a_scope_that_had_never_seen_the_lane_then_converge_warm() {
    let (c, dev) = cold_before();
    cold_cell_merge_diverged(&c, &dev);
}

#[test]
fn cold_should_bring_the_lane_onto_the_existing_branch_also_cold_instead_of_halting() {
    let (c, dev) = cold_before();
    cold_cell_merge_diverged(&c, &dev);
    cold_cell_lane_moves(&c, &dev);
}

#[test]
fn cold_should_export_the_branch_also_cold_instead_of_halting_on_a_phantom_failed_switch() {
    let (c, dev) = cold_before();
    cold_cell_merge_diverged(&c, &dev);
    cold_cell_lane_moves(&c, &dev);
    cold_cell_branch_moves(&c, &dev);
}

// ---------------------------------------------------------------- a single-branch clone reconciles a lane branch its refspec never tracked

// The value of this cell is entirely in the `--single-branch` flag: run the same fixture off a normal clone and it
// passes against broken code too. Shallow clones remain unsupported.
#[test]
fn single_branch_clone_should_converge_on_a_remote_tracking_ref_the_refspec_omitted_populating_it_and_carrying_the_move(
) {
    const LANE: &str = "narrow-clone";
    let c = SyncCase::setup(Some(lanes_all()));
    let db = c.default_branch.clone();
    // Seed from a normal checkout: the lane branch must pre-exist for its absence to be observable.
    let dev = c.create_lane_with_snap(
        LANE,
        &[("comp1/index.js", &comp1_src("narrow-snap-1"))],
        "narrow snap 1",
        "",
    );
    c.seed_sync(LANE);
    // Move the lane on, so the narrowed run has real work to do rather than a converged no-op that could pass without
    // ever resolving `origin/<lane>`.
    c.lane_side_edit(
        &dev,
        "comp1/index.js",
        &comp1_src("narrow-snap-2"),
        "narrow snap 2",
    );

    let clone_path = c.h.root.join("narrow-clone");
    c.sh(&format!(
        "git clone --single-branch --branch {db} {} {}",
        shell_path(&c.bare_repo_path),
        shell_path(&clone_path)
    ));
    // node_modules is copied rather than installed: ref availability is what is under test.
    let modules = c.h.ws.join("node_modules");
    if modules.exists() {
        let ok = std::process::Command::new(posix_tool("cp"))
            .arg("-a")
            .arg(&modules)
            .arg(clone_path.join("node_modules"))
            .status()
            .unwrap()
            .success();
        assert!(ok, "cp -a node_modules");
    }
    c.sh_in(&clone_path, "bit init");
    add_remote_scope(&c.h, &clone_path);

    // non-vacuous: the clone is really narrowed, and really cannot see the lane branch
    let configured_refspec = c
        .sh_in(&clone_path, "git config --get-all remote.origin.fetch")
        .trim()
        .to_string();
    let remote_tracking_before = c.sh_in(&clone_path, "git branch -r");
    let lane_visible_to_ls_remote = c
        .sh_in(&clone_path, &format!("git ls-remote --heads origin {LANE}"))
        .trim()
        .to_string();
    assert_eq!(
        configured_refspec,
        format!("+refs/heads/{db}:refs/remotes/origin/{db}")
    );
    assert!(
        !remote_tracking_before.contains(LANE),
        "git branch -r in the clone:\n{remote_tracking_before}"
    );
    assert!(
        !lane_visible_to_ls_remote.is_empty(),
        "the remote really does have the lane branch"
    );

    let r = c.run_bit(&format!("bit ci sync {LANE}"), Some(&clone_path), &[]);
    c.git_fetch();
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(r.output.contains(&format!("{LANE} ->")), "{}", r.output);
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(
        !r.output.to_lowercase().contains("unknown revision"),
        "{}",
        r.output
    );
    assert!(
        !r.output.to_lowercase().contains("ambiguous argument"),
        "{}",
        r.output
    );
    let remote_branches = c.sh_in(&clone_path, "git branch -r");
    assert!(
        remote_branches.contains(LANE),
        "git branch -r after the run:\n{remote_branches}"
    );
    assert!(c
        .file_on_branch(LANE, "comp1/index.js")
        .contains("narrow-snap-2"));
}

// ---------------------------------------------------------------- untracked files in the workspace are discarded rather than pushed onto the branch

// Exercises the import-lane path: the junk is planted BEFORE the run so it is untracked when the lane is checked out,
// and the startup-warning assertion keeps the cell non-vacuous.
#[test]
fn untracked_should_discard_the_planted_paths_from_the_branch_and_the_working_tree_keeping_the_local_scope(
) {
    const LANE: &str = "no-contamination";
    const JUNK_FILE: &str = "leftover-note.txt";
    const JUNK_DIR_FILE: &str = "leftover-residue/from-a-previous-lane.js";
    // the default `branchPrefix` is '', so the branch is named exactly after the lane
    let branch = LANE;
    let c = SyncCase::setup(Some(lanes_all()));
    c.create_lane_with_snap(
        LANE,
        &[("comp1/index.js", &comp1_src("contamination-guard"))],
        "contamination guard",
        "",
    );

    // Two shapes: a loose file, and a directory of the kind a halted lane leaves behind. Neither is ignored and neither
    // is under `.bit/` or `node_modules/`.
    c.h.write(JUNK_FILE, "not part of any lane state\n");
    c.h.write(JUNK_DIR_FILE, "export const stale = true;\n");

    let r = c.sync_run(LANE);
    // non-vacuous: git really saw the planted files as uncommitted when the run started
    assert!(r.output.contains("uncommitted change"), "{}", r.output);
    assert!(r.output.contains(JUNK_FILE), "{}", r.output);
    // the guard is not just a broken run, and the clean did not eat the sync itself
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
    assert!(r.output.contains(&format!("{LANE} ->")), "{}", r.output);
    assert!(!r.output.contains("HALTED"), "{}", r.output);
    assert!(c
        .file_on_branch(branch, "comp1/index.js")
        .contains("contamination-guard"));

    let tree = c.sh(&format!("git ls-tree -r --name-only origin/{branch}"));
    assert!(
        c.branch_paths_matching(branch, "leftover-note").is_empty(),
        "branch tree:\n{tree}"
    );
    assert!(
        c.branch_paths_matching(branch, "leftover-residue")
            .is_empty(),
        "branch tree:\n{tree}"
    );
    assert!(!c.h.path(JUNK_FILE).exists());
    assert!(!c.h.path(JUNK_DIR_FILE).exists());
    // the clean is scoped, never -x: the local scope survives
    assert!(c.h.path(".bit").is_dir());
}
