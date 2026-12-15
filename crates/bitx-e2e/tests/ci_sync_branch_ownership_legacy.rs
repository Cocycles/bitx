//! `bit ci sync`: branch ownership and first contact (e2e/harmony/ci-sync-branch-ownership.e2e.ts). bitx has no
//!
//! Every scenario runs on legacy's PR-less path: a local bare git repository as `origin`, a `file://` remote scope,
//! the git-host env removed (common/ci_sync.rs). Assertions are on state (remote branches and their tips, files and
//! `.bitmap` on a branch, the remote lane's per-component heads via `lane list --remote --json`, the lane's own content
//! read from a developer workspace, the local scope's object count), the exit code and the summary lines `ci sync`
//! prints (`<lane> -> <action>`, `HALTED <lane> …`), as legacy does.
//!
//! Translation notes:
//! - Legacy's `describe` blocks share state across their `it`s (one reconcile run per cell, each cell starting where
//!   the previous one left off). Here each cell is a function; the test of cell N builds the block's fixture and runs
//!   cells 1..N in order (their assertions included), so a test reproduces exactly the state legacy's cell sees.
//! - `armPrePushHook` + `finally { disarm() }`: `arm_pre_push_hook` returns a guard that disarms on drop.
//! - `bit switch <lane> --get-all`: kept as written (bitx accepts `--get-all`).
//! - `bit fetch --lanes` before reading a lane's tip: `lane fetch` (see `lane_tip_file` in common/ci_sync.rs).

use crate::ci_sync;
use crate::common;

use ci_sync::*;
use common::*;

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

/// A plain git-native branch `branch` off the current checkout with comp1 at `marker`, pushed with upstream.
fn push_feature_branch(c: &SyncCase, branch: &str, marker: &str, message: &str) {
    c.sh(&format!("git checkout -b {branch}"));
    c.h.write("comp1/index.js", &comp1_src(marker));
    c.sh("git add .");
    c.sh(&format!("git commit -m \"{message}\""));
    c.sh(&format!("git push -u origin {branch}"));
}

// ================================================================ branch ownership decides what close-pr may delete
// (walks one lane branch through all three ownership outcomes, plus the branch with inherited history that must never
// be touched)

const OWN_LANE: &str = "own-lane";
/// an ordinary developer branch, forked from a default branch that already carries a sync trailer
const PLAIN_BRANCH: &str = "feature-x";

struct Ownership {
    c: SyncCase,
    plain_branch_sha: String,
}

fn ownership_fixture() -> Ownership {
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    let db = c.default_branch.clone();
    c.create_lane_with_snap(
        OWN_LANE,
        &[("comp1/index.js", &comp1_src("own-lane-snap"))],
        "own lane snap",
        "",
    );
    // Give the lane a real branch with a real sync commit of its own, before anything else happens.
    c.seed_sync(OWN_LANE);

    // Simulate what a squash/rebase/ff-merged sync PR leaves behind: a sync-shaped commit on the default branch's
    // first-parent line. Empty on purpose, so it cannot show up as main-scope drift.
    c.sh(&format!("git checkout -f -B {db} origin/{db}"));
    c.sh(&format!(
        "git commit --allow-empty -m \"chore(bit-sync): sync lane {R}/other-lane @ abc123def\" -m \"Bit-Lane-Head: {}\" -m \"[bit-sync]\"",
        "a".repeat(40)
    ));
    c.sh(&format!("git push origin {db}"));

    // The developer branch is cut from THAT tip, so it inherits the trailer.
    c.sh(&format!("git checkout -b {PLAIN_BRANCH}"));
    c.h.write(
        "docs/plan.md",
        "unmerged developer work that must not be destroyed\n",
    );
    c.sh("git add -A");
    c.sh("git commit -m \"docs: unmerged developer work\"");
    c.sh(&format!("git push origin {PLAIN_BRANCH}"));
    let plain_branch_sha = c.sh("git rev-parse HEAD").trim().to_string();
    c.sh(&format!("git checkout -f {db}"));
    c.git_fetch();
    Ownership {
        c,
        plain_branch_sha,
    }
}

/// put `origin/<defaultBranch>` ancestrally ahead of the lane branch without changing its content
fn merge_lane_branch_into_default(c: &SyncCase, lane: &str) {
    let db = &c.default_branch;
    c.git_fetch();
    c.sh(&format!("git checkout -f -B {db} origin/{db}"));
    // `-s ours` records the merge (all the ownership check reads) while leaving the default branch's tree — and
    // `.bitmap`, which must stay on main — exactly as it was.
    c.sh(&format!("git merge -s ours --no-edit origin/{lane}"));
    c.sh(&format!("git push origin {db}"));
    c.git_fetch();
}

/// it: should ignore a branch that INHERITED a sync trailer, on the structural evidence, twice over
fn ownership_1(x: &Ownership) {
    let c = &x.c;
    let r = c.sync_run("--all");
    assert_ok(&r, "bit ci sync");
    has(
        &r,
        &format!("{PLAIN_BRANCH} -> noop (branch maps to no lane and has no sync history"),
    );
    assert!(
        c.remote_branch_exists(PLAIN_BRANCH),
        "origin/{PLAIN_BRANCH} must still exist"
    );
    assert_eq!(c.branch_tip_sha(PLAIN_BRANCH), x.plain_branch_sha);
    assert!(c
        .file_on_branch(PLAIN_BRANCH, "docs/plan.md")
        .contains("must not be destroyed"));
    // non-vacuous: the branch really does carry the inherited trailer it is ignored despite
    let log = c.sh(&format!(
        "git log origin/{PLAIN_BRANCH} --first-parent --format=%B"
    ));
    assert!(log.contains("Bit-Lane-Head:"), "{log}");
    assert!(log.contains(&format!("sync lane {R}/other-lane")), "{log}");
    // the structural evidence that decides it: its `.bitmap` points at no lane
    assert!(!c
        .file_on_branch(PLAIN_BRANCH, ".bitmap")
        .contains("_bit_lane"));
    let rerun = c.sync_run("--all");
    assert_ok(&rerun, "bit ci sync");
    has(&rerun, &format!("{PLAIN_BRANCH} -> noop"));
    assert!(c.remote_branch_exists(PLAIN_BRANCH));
    assert_eq!(c.branch_tip_sha(PLAIN_BRANCH), x.plain_branch_sha);
}

/// it: own-superseded (sync history merged, tip is not): should close the PR but keep the branch, unmoved
fn ownership_2(x: &Ownership) {
    let c = &x.c;
    // 1. the sync commit lands in the default branch (the PR was merged) ...
    merge_lane_branch_into_default(c, OWN_LANE);
    // 2. ... and then work continues on the branch, so the tip is ahead of the default branch again.
    c.branch_side_commit(
        OWN_LANE,
        &c.default_branch,
        "comp2/index.js",
        &comp2_src("after-the-merge"),
        "feat: more work",
    );
    c.git_fetch();
    let tip_before = c.branch_tip_sha(OWN_LANE);
    // 3. the lane is retired on bit.cloud.
    remove_remote_lane(&c.h, OWN_LANE, "--force");
    let r = c.sync_run("--all");
    assert_ok(&r, "bit ci sync");
    has(
        &r,
        "lane removed remotely but branch carries unmerged commits; keeping branch",
    );
    has(&r, &format!("branch {OWN_LANE} kept"));
    assert!(
        c.remote_branch_exists(OWN_LANE),
        "origin/{OWN_LANE} must survive — its commits exist nowhere else"
    );
    assert_eq!(c.branch_tip_sha(OWN_LANE), tip_before);
    assert!(c
        .file_on_branch(OWN_LANE, "comp2/index.js")
        .contains("after-the-merge"));
}

/// it: own-merged (fully merged into the default branch): should close the PR and delete the branch. Also the
/// end-to-end proof that the leased delete refspec is one a real server accepts.
fn ownership_3(x: &Ownership) {
    let c = &x.c;
    merge_lane_branch_into_default(c, OWN_LANE);
    let r = c.sync_run("--all");
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{OWN_LANE} -> close-pr"));
    has(&r, &format!("branch {OWN_LANE} deleted"));
    assert!(!c.remote_branch_exists(OWN_LANE));
    // still not the ordinary developer branch, on any of the three runs
    assert!(c.remote_branch_exists(PLAIN_BRANCH));
    assert_eq!(c.branch_tip_sha(PLAIN_BRANCH), x.plain_branch_sha);
}

const OWNERSHIP_CELLS: [fn(&Ownership); 3] = [ownership_1, ownership_2, ownership_3];

fn ownership_through(n: usize) {
    let x = ownership_fixture();
    for cell in &OWNERSHIP_CELLS[..n] {
        cell(&x);
    }
}

#[test]
fn ownership_a_branch_that_inherited_a_sync_trailer_is_ignored_twice_over() {
    ownership_through(1);
}

#[test]
fn ownership_own_superseded_closes_the_pr_but_keeps_the_branch_unmoved() {
    ownership_through(2);
}

#[test]
fn ownership_own_merged_closes_the_pr_and_deletes_the_branch() {
    ownership_through(3);
}

// ================================================================ a branch that advances between the ownership read
// and the delete is kept, not deleted (a `pre-push` hook interleaves a remote update into the command's own push)

#[test]
fn race_a_branch_advancing_before_the_delete_lands_is_kept_with_the_racing_commit_as_tip() {
    const LANE: &str = "race-lane";
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    let db = c.default_branch.clone();
    c.create_lane_with_snap(
        LANE,
        &[("comp1/index.js", &comp1_src("race-lane-snap"))],
        "race lane snap",
        "",
    );
    c.seed_sync(LANE);
    // own-merged, so the plan really is a delete: `-s ours` records the merge without moving the tree.
    c.git_fetch();
    c.sh(&format!("git checkout -f -B {db} origin/{db}"));
    c.sh(&format!("git merge -s ours --no-edit origin/{LANE}"));
    c.sh(&format!("git push origin {db}"));
    c.git_fetch();
    remove_remote_lane(&c.h, LANE, "--force");

    // it: should keep the branch, name the race, and leave the racing commit as the tip
    let raced_to = c.branch_tip_sha(&db);
    // Runs while the delete push is in flight — after the command re-read the tip, before it lands.
    let hook = arm_pre_push_hook(
        &c.h,
        &format!(
            "git --git-dir='{}' update-ref refs/heads/{LANE} {raced_to}",
            shell_path(&c.bare_repo_path)
        ),
    );
    let r = c.sync_run("--all");
    let (exists, tip) = (c.remote_branch_exists(LANE), c.branch_tip_sha(LANE));
    drop(hook);
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{LANE} -> close-pr"));
    has(&r, &format!("branch {LANE} kept"));
    has(&r, "its tip advanced after the ownership evidence was read");
    lacks(&r, &format!("branch {LANE} deleted"));
    assert!(exists, "origin/{LANE} must survive a racing update");
    assert_eq!(tip, raced_to);
}

// ================================================================ a branch adopted into an existing lane on first
// contact (bit ci pr --keep-lane, then sync): `ci pr --keep-lane` creates the lane but never commits the pointer to the
// branch's `.bitmap`, and the next `ci sync` must adopt rather than halt on the pair

const ADOPT_BRANCH: &str = "adopt-feature";

struct Adopt {
    c: SyncCase,
    dev: Helper,
}

fn adopt_fixture() -> Adopt {
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    // A plain git-native branch — no bit lane involved yet.
    push_feature_branch(
        &c,
        ADOPT_BRANCH,
        "adopt-feature-v1",
        "feat: adopt-feature work",
    );
    // Creates the cloud lane from this branch's content without committing the pointer back to it.
    c.sh("bit ci pr --keep-lane --message \"adopt via keep-lane\"");
    c.sh(&format!("git checkout -f {}", c.default_branch));
    // An independent clone on the lane, to read the LANE's own content rather than the branch's mirror.
    let dev = c.clone_workspace();
    c.sh_in(&dev.ws, &format!("bit switch {R}/{ADOPT_BRANCH} --get-all"));
    Adopt { c, dev }
}

/// it: starts with no lane pointer at all on the branch — the exact pre-adoption shape
fn adopt_1(x: &Adopt) {
    let bitmap = x.c.file_on_branch(ADOPT_BRANCH, ".bitmap");
    assert!(!bitmap.contains("\"_bit_lane\""), "{bitmap}");
}

/// it: adopts the branch instead of halting, and writes the lane pointer to it
fn adopt_2(x: &Adopt) {
    let c = &x.c;
    let r = c.sync_run(ADOPT_BRANCH);
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{ADOPT_BRANCH} -> adopt-branch"));
    lacks(&r, "HALTED");
    let bitmap_at_tip = c.file_on_branch(ADOPT_BRANCH, ".bitmap");
    assert!(bitmap_at_tip.contains("\"_bit_lane\""), "{bitmap_at_tip}");
    // Not just the branch's pointer — the LANE itself carries the adopted content.
    assert!(c
        .lane_tip_file(&x.dev, "comp1/index.js")
        .contains("adopt-feature-v1"));
}

/// it: a second run sees the pair as converged and does nothing further
fn adopt_3(x: &Adopt) {
    let r = x.c.sync_run(ADOPT_BRANCH);
    assert_ok(&r, "bit ci sync");
    has(&r, &format!("{ADOPT_BRANCH} -> noop (converged)"));
}

const ADOPT_CELLS: [fn(&Adopt); 3] = [adopt_1, adopt_2, adopt_3];

fn adopt_through(n: usize) {
    let x = adopt_fixture();
    for cell in &ADOPT_CELLS[..n] {
        cell(&x);
    }
}

#[test]
fn adopt_starts_with_no_lane_pointer_on_the_branch() {
    adopt_through(1);
}

#[test]
fn adopt_adopts_the_branch_instead_of_halting_and_writes_the_lane_pointer() {
    adopt_through(2);
}

#[test]
fn adopt_a_second_run_sees_the_pair_as_converged() {
    adopt_through(3);
}

// ================================================================ a branch whose content would change the lane at
// first contact halts instead of adopting (adoption must never be a bare export)

const CONFLICT_BRANCH: &str = "adopt-conflict";

struct Conflict {
    c: SyncCase,
    dev: Helper,
    lane_fingerprint_before_run: String,
}

fn conflict_fixture() -> Conflict {
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    push_feature_branch(
        &c,
        CONFLICT_BRANCH,
        "adopt-conflict-v1",
        "feat: adopt-conflict work",
    );
    // Creates the cloud lane from the branch's v1 content, same as the adoption block.
    c.sh("bit ci pr --keep-lane --message \"adopt via keep-lane\"");
    // A second commit lands without another `ci pr` run: the lane holds v1, the branch v2.
    c.h.write("comp1/index.js", &comp1_src("adopt-conflict-v2"));
    c.sh("git add .");
    c.sh("git commit -m \"feat: adopt-conflict v2, never re-synced\"");
    c.sh(&format!("git push origin {CONFLICT_BRANCH}"));
    c.sh(&format!("git checkout -f {}", c.default_branch));

    let dev = c.clone_workspace();
    c.sh_in(
        &dev.ws,
        &format!("bit switch {R}/{CONFLICT_BRANCH} --get-all"),
    );
    let lane_fingerprint_before_run = c.remote_lane_fingerprint(CONFLICT_BRANCH);
    Conflict {
        c,
        dev,
        lane_fingerprint_before_run,
    }
}

/// it: halts instead of adopting, and leaves the lane content untouched
fn conflict_1(x: &Conflict) {
    let c = &x.c;
    let r = c.sync_run(CONFLICT_BRANCH);
    assert_fails(&r, "bit ci sync");
    has(&r, "HALTED");
    has(&r, "cannot tell which side is newer");
    has(&r, "adopting would change");
    // Nothing was exported: the lane's content is exactly what it was before this run.
    assert_eq!(
        c.remote_lane_fingerprint(CONFLICT_BRANCH),
        x.lane_fingerprint_before_run
    );
    assert!(c
        .lane_tip_file(&x.dev, "comp1/index.js")
        .contains("adopt-conflict-v1"));
}

/// it: leaves the local scope byte-clean — a repeat halt attempt creates no additional objects (a snap-based probe
/// would grow the local scope on every attempt; the status-based decision never snaps)
fn conflict_2(x: &Conflict) {
    let c = &x.c;
    let after_first_halt = c.scope_object_count();
    let r = c.sync_run(CONFLICT_BRANCH);
    assert_fails(&r, "bit ci sync");
    has(&r, "HALTED");
    assert_eq!(
        c.scope_object_count(),
        after_first_halt,
        "a residue-free halt must not grow the local scope on a repeat attempt"
    );
}

const CONFLICT_CELLS: [fn(&Conflict); 2] = [conflict_1, conflict_2];

fn conflict_through(n: usize) {
    let x = conflict_fixture();
    for cell in &CONFLICT_CELLS[..n] {
        cell(&x);
    }
}

#[test]
fn adopt_conflict_halts_instead_of_adopting_and_leaves_the_lane_untouched() {
    conflict_through(1);
}

#[test]
fn adopt_conflict_a_repeat_halt_creates_no_additional_local_objects() {
    conflict_through(2);
}

// ================================================================ one lane halting during adoption does not affect a
// healthy lane in the same --all run (the halting lane sorts first: any adoption residue would poison the next one)

const HALTING_LANE: &str = "adopt-conflict-blast";
const HEALTHY_LANE: &str = "healthy-blast";

fn blast_fixture() -> SyncCase {
    let c = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    push_feature_branch(&c, HALTING_LANE, "blast-v1", "feat: blast work");
    c.sh("bit ci pr --keep-lane --message \"adopt via keep-lane\"");
    c.h.write("comp1/index.js", &comp1_src("blast-v2"));
    c.sh("git add .");
    c.sh("git commit -m \"feat: blast v2, never re-synced\"");
    c.sh(&format!("git push origin {HALTING_LANE}"));
    c.sh(&format!("git checkout -f {}", c.default_branch));

    // The healthy lane: created and moved independently — an ordinary import-lane target.
    c.create_lane_with_snap(
        HEALTHY_LANE,
        &[("comp2/index.js", &comp2_src("healthy-v1"))],
        "healthy v1",
        "",
    );
    c
}

/// it: the healthy lane converges and the halting one is left untouched, in the same run
fn blast_1(c: &SyncCase) {
    let r = c.sync_run("--all");
    assert_fails(&r, "bit ci sync");
    has(&r, &format!("HALTED {HALTING_LANE}"));
    has(&r, "adopting would change");
    has(&r, &format!("{HEALTHY_LANE} -> import-lane"));
    assert!(c
        .file_on_branch(HEALTHY_LANE, "comp2/index.js")
        .contains("healthy-v1"));
}

/// it: a follow-up targeted run confirms the healthy lane converged cleanly — no residue tripped it
fn blast_2(c: &SyncCase) {
    let rerun = c.sync_run(HEALTHY_LANE);
    assert_ok(&rerun, "bit ci sync");
    has(&rerun, &format!("{HEALTHY_LANE} -> noop (converged)"));
}

#[test]
fn blast_the_healthy_lane_converges_while_the_halting_one_is_left_untouched() {
    let c = blast_fixture();
    blast_1(&c);
}

#[test]
fn blast_a_follow_up_targeted_run_sees_the_healthy_lane_converged() {
    let c = blast_fixture();
    blast_1(&c);
    blast_2(&c);
}
