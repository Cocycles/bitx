//! `bitx ci sync`: the lane/branch reconcile cycle (legacy's e2e/harmony/ci-sync-lane-cycle.e2e.ts). A SPEC for a
//!
//! Every scenario runs against a local bare git repo as `origin` and a `file://` remote scope, with the git-host env
//! unset (legacy's PR-less path). Legacy's `it`s of one `describe` are successive states of the same workspace, so
//! each case here replays the steps before it (with their assertions) and then runs its own: one case per legacy
//! `it`, named after it. Drivers: `common/ci_sync.rs` (legacy's ci-sync-support.ts).
//!
//! Translation notes: legacy's `bit fetch --lanes` (in `laneTipFile` / `laneSideEdit`) is `lane fetch` here (the driver's substitute):
//! bitx's `fetch` isn't native (pinned by `fetch_lanes_refreshes_a_developer_clone`).

use crate::ci_sync;
use crate::common;

use ci_sync::*;
use common::*;

// ------------------------------------------------- lane <-> branch reconcile cycle (A, B, C, D1, D2, lane-deleted)

const LANE: &str = "sync-cycle";

/// One lane/branch pair driven through a whole lifecycle.
struct Cycle {
    s: SyncCase,
    dev: Helper,
}

impl Cycle {
    fn setup() -> Self {
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
        // The "developer on bit.cloud" whose lane the reconciler mirrors.
        let dev = s.create_lane_with_snap(
            LANE,
            &[("comp1/index.js", &comp1_src("lane-snap-1"))],
            "lane snap 1",
            "",
        );
        Cycle { s, dev }
    }

    /// A: a remote lane with no branch is imported onto a new branch, PR-less, content and pointer committed.
    fn a(&self) {
        let s = &self.s;
        let r = s.sync_run(LANE);
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains(&format!("{LANE} -> import-lane")), "{out}");
        assert!(out.contains(NO_GIT_HOST_WARNING), "{out}");
        assert!(
            out.contains(&format!("skipping PR creation for {LANE}")),
            "{out}"
        );
        assert!(s.remote_branch_exists(LANE));
        let message = s.branch_tip_message(LANE);
        assert!(message.contains("[bit-sync]"), "{message}");
        assert!(message.contains("Bit-Lane-Head:"), "{message}");
        assert_eq!(
            s.lane_head_trailer(LANE).map(|t| t.len()),
            Some(40),
            "{message}"
        );
        let on_branch = s.file_on_branch(LANE, "comp1/index.js");
        assert!(
            on_branch.contains("lane-snap-1"),
            "comp1/index.js on origin/{LANE}:\n{on_branch}"
        );
        assert!(!on_branch.contains("comp1: initial"), "{on_branch}");
        // non-vacuous: the fork point still holds the pre-lane content.
        assert!(s
            .file_on_branch(&s.default_branch, "comp1/index.js")
            .contains("comp1: initial"));
        // the lane pointer in `.bitmap` is what lets later runs merge into the branch
        assert!(s.file_on_branch(LANE, ".bitmap").contains(LANE));
        assert_eq!(s.current_git_branch(), s.default_branch);
        assert_eq!(list_lanes_parsed(&s.h, &s.h.ws)["currentLane"], "main");
    }

    /// B: re-running with nothing moved is a converged no-op that pushes nothing.
    fn b(&self) {
        let s = &self.s;
        let sha_before = s.branch_tip_sha(LANE);
        let lane_before = s.remote_lane_fingerprint(LANE);
        let r = s.sync_run(LANE);
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert!(
            out.contains(&format!("{LANE} -> noop (converged)")),
            "{out}"
        );
        assert_eq!(s.branch_tip_sha(LANE), sha_before);
        assert_eq!(s.remote_lane_fingerprint(LANE), lane_before);
    }

    /// C: a dev commit on the branch is snapped onto the lane under a fresh trailer, then converges.
    fn c(&self) {
        let s = &self.s;
        let lane_before = s.remote_lane_fingerprint(LANE);
        let trailer_before = s.lane_head_trailer(LANE);
        let dev_commit = s.branch_side_commit(
            LANE,
            &s.default_branch,
            "comp2/index.js",
            &comp2_src("branch-dev-1"),
            "feat: dev edits comp2 on the branch",
        );
        let r = s.sync_run(LANE);
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains(&format!("{LANE} -> export-branch")), "{out}");
        assert_ne!(s.remote_lane_fingerprint(LANE), lane_before);
        assert!(s
            .lane_tip_file(&self.dev, "comp2/index.js")
            .contains("branch-dev-1"));
        let tip = s.branch_tip_sha(LANE);
        assert_ne!(tip, dev_commit);
        assert!(s.branch_tip_message(LANE).contains("[bit-sync]"));
        let trailer = s.lane_head_trailer(LANE);
        assert!(
            trailer.is_some() && trailer != trailer_before,
            "{trailer:?} vs {trailer_before:?}"
        );
        // never force-pushed: the developer's commit is still in the history
        assert!(s
            .sh(&format!("git log origin/{LANE} --format=%H"))
            .contains(&dev_commit));
        let r = s.sync_run(LANE);
        let (rerun, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{rerun}");
        assert!(
            rerun.contains(&format!("{LANE} -> noop (converged)")),
            "{rerun}"
        );
        assert_eq!(s.branch_tip_sha(LANE), tip);
    }

    /// D1: both sides moved on DIFFERENT files -> merged into the branch before snapping, then converges.
    fn d1(&self) {
        let s = &self.s;
        let trailer_before = s.lane_head_trailer(LANE);
        // lane side moves comp1, the branch independently moves comp2.
        s.lane_side_edit(
            &self.dev,
            "comp1/index.js",
            &comp1_src("lane-snap-2"),
            "lane snap 2",
        );
        s.branch_side_commit(
            LANE,
            &s.default_branch,
            "comp2/index.js",
            &comp2_src("branch-dev-2"),
            "feat: dev edits comp2 again on the branch",
        );
        let r = s.sync_run(LANE);
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains(&format!("{LANE} -> merge-diverged")), "{out}");
        assert!(out.contains("Merging lane"), "{out}");
        assert!(out.contains("with no conflicts"), "{out}");
        assert!(s
            .file_on_branch(LANE, "comp1/index.js")
            .contains("lane-snap-2"));
        assert!(s
            .file_on_branch(LANE, "comp2/index.js")
            .contains("branch-dev-2"));
        // A snap-before-merge would silently revert the lane-side edit on the lane tip.
        let lane_comp1 = s.lane_tip_file(&self.dev, "comp1/index.js");
        assert!(
            lane_comp1.contains("lane-snap-2"),
            "comp1/index.js at the lane tip:\n{lane_comp1}"
        );
        assert!(!lane_comp1.contains("lane-snap-1;"), "{lane_comp1}");
        assert!(s
            .lane_tip_file(&self.dev, "comp2/index.js")
            .contains("branch-dev-2"));
        assert!(s.branch_tip_message(LANE).contains("[bit-sync]"));
        assert_ne!(s.lane_head_trailer(LANE), trailer_before);
        let tip = s.branch_tip_sha(LANE);
        let r = s.sync_run(LANE);
        let (rerun, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{rerun}");
        assert!(
            rerun.contains(&format!("{LANE} -> noop (converged)")),
            "{rerun}"
        );
        assert_eq!(s.branch_tip_sha(LANE), tip);
    }

    /// D2: both sides edited the SAME line -> halts non-zero, naming the component, writing to neither side.
    fn d2(&self) {
        let s = &self.s;
        s.lane_side_edit(
            &self.dev,
            "comp1/index.js",
            &comp1_src("lane-conflict"),
            "lane conflicting snap",
        );
        let dev_commit = s.branch_side_commit(
            LANE,
            &s.default_branch,
            "comp1/index.js",
            &comp1_src("branch-conflict"),
            "feat: dev edits the same comp1 line on the branch",
        );
        let lane_before = s.remote_lane_fingerprint(LANE);
        let r = s.sync_run(LANE);
        let (out, code) = (r.output, r.exit_code);
        assert_ne!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains("Cannot sync lane"), "{out}");
        assert!(out.contains("merge conflicts in"), "{out}");
        assert!(out.contains("comp1"), "{out}");
        assert!(
            out.contains("bit ci sync could not reconcile 1 target(s)"),
            "{out}"
        );
        assert!(out.contains("HALTED"), "{out}");
        assert!(
            out.contains(&format!("skipping conflict label/comment for {LANE}")),
            "{out}"
        );
        assert_eq!(s.branch_tip_sha(LANE), dev_commit);
        assert!(!s.branch_tip_message(LANE).contains("[bit-sync]"));
        assert_eq!(s.remote_lane_fingerprint(LANE), lane_before);
        let on_branch = s.file_on_branch(LANE, "comp1/index.js");
        assert!(on_branch.contains("branch-conflict"), "{on_branch}");
        assert!(!on_branch.contains("<<<<<<<"), "{on_branch}");
        assert_eq!(s.current_git_branch(), s.default_branch);
        assert_eq!(list_lanes_parsed(&s.h, &s.h.ws)["currentLane"], "main");
    }

    /// D2 left the tip at a dev commit whose content exists in NO other ref: close-pr keeps the branch, twice.
    fn lane_deleted(&self) {
        let s = &self.s;
        let tip_before = s.branch_tip_sha(LANE);
        // --force: the lane carries snaps never merged into main; without it the remove refuses.
        remove_remote_lane(&s.h, LANE, "--force");
        let r = s.sync_run(LANE);
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains(&format!("{LANE} -> close-pr")), "{out}");
        assert!(
            out.contains(&format!("skipping PR close for {LANE}")),
            "{out}"
        );
        assert!(
            out.contains(
                "lane removed remotely but branch carries unmerged commits; keeping branch"
            ),
            "{out}"
        );
        assert!(out.contains(&format!("branch {LANE} kept")), "{out}");
        assert!(
            s.remote_branch_exists(LANE),
            "origin/{LANE} must survive — its commits exist nowhere else"
        );
        assert_eq!(s.branch_tip_sha(LANE), tip_before);
        assert!(s
            .file_on_branch(LANE, "comp1/index.js")
            .contains("branch-conflict"));
        let r = s.sync_run(LANE);
        let (rerun, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{rerun}");
        assert!(rerun.contains(&format!("branch {LANE} kept")), "{rerun}");
        assert!(s.remote_branch_exists(LANE));
        assert_eq!(s.branch_tip_sha(LANE), tip_before);
    }
}

#[test]
fn cycle_a_a_remote_lane_with_no_branch_is_imported_onto_a_new_branch_pr_less() {
    let c = Cycle::setup();
    c.a();
}

#[test]
fn cycle_b_re_running_with_nothing_moved_is_a_converged_noop_that_pushes_nothing() {
    let c = Cycle::setup();
    c.a();
    c.b();
}

#[test]
fn cycle_c_a_dev_commit_on_the_branch_is_snapped_onto_the_lane_under_a_fresh_trailer() {
    let c = Cycle::setup();
    c.a();
    c.b();
    c.c();
}

#[test]
fn cycle_d1_both_sides_moved_on_different_files_merged_into_the_branch_before_snapping() {
    let c = Cycle::setup();
    c.a();
    c.b();
    c.c();
    c.d1();
}

#[test]
fn cycle_d2_both_sides_edited_the_same_line_halts_writing_to_neither_side() {
    let c = Cycle::setup();
    c.a();
    c.b();
    c.c();
    c.d1();
    c.d2();
}

#[test]
fn cycle_a_lane_removed_remotely_while_its_branch_holds_unexported_work_keeps_the_branch_twice() {
    let c = Cycle::setup();
    c.a();
    c.b();
    c.c();
    c.d1();
    c.d2();
    c.lane_deleted();
}

// ------------------------------------- --all across two lanes (deleted-lane cleanup, halt isolation, isolation)

const LANE_A: &str = "sync-a";
const LANE_B: &str = "sync-b";
/// an ordinary developer branch: no lane, no sync history, unmerged work on it
const PLAIN_BRANCH: &str = "feature-x";

/// a component that exists on lane A only — the tracer for cross-lane contamination
fn comp3_src(marker: &str) -> String {
    format!("module.exports = () => 'comp3: {marker}';\n")
}

struct TwoLanes {
    s: SyncCase,
    dev_a: Helper,
    dev_b: Helper,
    plain_branch_sha: String,
}

impl TwoLanes {
    fn setup() -> Self {
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
        let h = &s.h;
        // Pushed before anything else so it is present for every run below.
        s.sh(&format!("git checkout -b {PLAIN_BRANCH}"));
        h.write(
            "docs/notes.md",
            "unmerged developer work that must not be destroyed\n",
        );
        s.sh("git add -A");
        s.sh("git commit -m \"docs: unmerged developer work\"");
        s.sh(&format!("git push origin {PLAIN_BRANCH}"));
        let plain_branch_sha = s.sh("git rev-parse HEAD").trim().to_string();
        s.sh(&format!("git checkout -f {}", s.default_branch));

        // lane A: an edit to comp1, plus comp3 which exists nowhere else (not on main, not on lane B).
        let dev_a = s.clone_workspace();
        s.sh_in(&dev_a.ws, &format!("bit lane create {LANE_A}"));
        dev_a.write("comp1/index.js", &comp1_src("lane-a-snap-1"));
        dev_a.write("comp3/index.js", &comp3_src("lane-a-only"));
        s.sh_in(&dev_a.ws, "bit add comp3");
        s.sh_in(&dev_a.ws, "bit snap --message \"lane a snap 1\"");
        s.sh_in(&dev_a.ws, "bit export");

        // lane B moves a different component, so any content crossing between them is contamination.
        let dev_b = s.create_lane_with_snap(
            LANE_B,
            &[("comp2/index.js", &comp2_src("lane-b-snap-1"))],
            "lane b snap 1",
            "",
        );
        TwoLanes {
            s,
            dev_a,
            dev_b,
            plain_branch_sha,
        }
    }

    /// should import both lanes onto their own branches, leaving an ordinary developer branch alone
    fn import_both(&self) {
        let s = &self.s;
        let r = s.sync_run("--all");
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains(&format!("{LANE_A} -> import-lane")), "{out}");
        assert!(out.contains(&format!("{LANE_B} -> import-lane")), "{out}");
        assert!(s
            .file_on_branch(LANE_A, "comp1/index.js")
            .contains("lane-a-snap-1"));
        assert!(s
            .file_on_branch(LANE_B, "comp2/index.js")
            .contains("lane-b-snap-1"));
        // `feature-x` reaches the planner with the same input as a deleted lane's branch; only the absence of a lane
        // pointer in its committed `.bitmap` makes it a no-op.
        assert!(
            out.contains(&format!(
                "{PLAIN_BRANCH} -> noop (branch maps to no lane and has no sync history"
            )),
            "bit ci sync output:\n{out}"
        );
        assert!(
            s.remote_branch_exists(PLAIN_BRANCH),
            "origin/{PLAIN_BRANCH} must still exist"
        );
        assert_eq!(s.branch_tip_sha(PLAIN_BRANCH), self.plain_branch_sha);
        assert!(s
            .file_on_branch(PLAIN_BRANCH, "docs/notes.md")
            .contains("must not be destroyed"));
        // Lane A runs first; without the restore cleaning up, lane B's `add -A` would commit comp3.
        let on_a = s.branch_paths_matching(LANE_A, "comp3");
        assert!(
            !on_a.is_empty(),
            "paths mentioning comp3 on origin/{LANE_A}"
        );
        let index = on_a
            .iter()
            .find(|p| p.ends_with("index.js"))
            .expect("comp3's index.js on lane A's branch");
        assert!(s.file_on_branch(LANE_A, index).contains("lane-a-only"));
        assert!(
            s.branch_paths_matching(LANE_B, "comp3").is_empty(),
            "comp3 must not exist on origin/{LANE_B}"
        );
        assert_eq!(s.current_git_branch(), s.default_branch);
        assert_eq!(list_lanes_parsed(&s.h, &s.h.ws)["currentLane"], "main");
    }

    /// should halt the conflicting lane, leave it untouched, and still reconcile the lane after it
    fn halt_isolation(&self) {
        let s = &self.s;
        // lane A diverges irreconcilably: both sides edit the same comp1 line.
        s.lane_side_edit(
            &self.dev_a,
            "comp1/index.js",
            &comp1_src("lane-a-conflict"),
            "lane a conflicting snap",
        );
        let dev_commit_a = s.branch_side_commit(
            LANE_A,
            &s.default_branch,
            "comp1/index.js",
            &comp1_src("branch-a-conflict"),
            "feat: dev edits the same comp1 line on lane A branch",
        );
        // lane B, meanwhile, has ordinary work to mirror.
        s.lane_side_edit(
            &self.dev_b,
            "comp2/index.js",
            &comp2_src("lane-b-snap-2"),
            "lane b snap 2",
        );
        let r = s.sync_run("--all");
        let (out, code) = (r.output, r.exit_code);
        assert_ne!(code, 0, "bit ci sync output:\n{out}");
        assert!(out.contains("HALTED"), "{out}");
        assert!(out.contains("merge conflicts in"), "{out}");
        assert!(
            out.contains("bit ci sync could not reconcile 1 target(s)"),
            "{out}"
        );
        assert_eq!(s.branch_tip_sha(LANE_A), dev_commit_a);
        assert!(!s.branch_tip_message(LANE_A).contains("[bit-sync]"));
        // the halt is per-lane, not per-run — and it must not leak files onto the surviving branch. merge-diverged,
        // not import-lane: lane B's tip is its import ledger commit, which bundles the lane's files, and a
        // source-bundling tip plus a moved lane takes the merge path.
        assert!(
            out.contains(&format!("{LANE_B} -> merge-diverged")),
            "{out}"
        );
        assert!(s
            .file_on_branch(LANE_B, "comp2/index.js")
            .contains("lane-b-snap-2"));
        assert_eq!(s.lane_head_trailer(LANE_B).map(|t| t.len()), Some(40));
        assert!(s.branch_paths_matching(LANE_B, "comp3").is_empty());
        assert!(!s
            .file_on_branch(LANE_B, "comp1/index.js")
            .contains("lane-a-conflict"));
    }

    /// should retire a lane deleted on bit.cloud, keep the rest of the run, and drop it from the next run
    fn retire_deleted(&self) {
        let s = &self.s;
        // Resolve lane A's halted divergence and converge the pair, leaving the tip a sync commit with nothing above
        // it — so the deletion below exercises close-pr's genuine delete path.
        s.branch_side_commit(
            LANE_A,
            &s.default_branch,
            "comp1/index.js",
            &comp1_src("lane-a-snap-1"),
            "revert comp1 to the last synced content",
        );
        s.branch_side_commit(
            LANE_A,
            &s.default_branch,
            "comp2/index.js",
            &comp2_src("branch-a-export"),
            "feat: dev edits comp2 on lane A branch",
        );
        s.seed_sync(LANE_A);
        assert!(
            s.branch_tip_message(LANE_A).contains("[bit-sync]"),
            "the converge run must leave a sync commit at the tip"
        );

        remove_remote_lane(&s.h, LANE_A, "--force");
        let r = s.sync_run("--all");
        let (out, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        // 3 = lane A (branch only), lane B (lane), and the ordinary developer branch.
        assert!(
            out.contains("Reconciling 3 mapped lane(s)"),
            "bit ci sync output:\n{out}"
        );
        assert!(out.contains(&format!("{LANE_A} -> close-pr")), "{out}");
        assert!(out.contains(&format!("branch {LANE_A} deleted")), "{out}");
        assert!(!s.remote_branch_exists(LANE_A));
        assert!(
            out.contains(&format!("skipping PR close for {LANE_A}")),
            "{out}"
        );
        assert!(
            out.contains(&format!("{LANE_B} -> noop (converged)")),
            "{out}"
        );
        assert!(s.remote_branch_exists(LANE_B));
        assert!(s
            .file_on_branch(LANE_B, "comp2/index.js")
            .contains("lane-b-snap-2"));
        assert!(s.remote_branch_exists(PLAIN_BRANCH));
        assert_eq!(s.branch_tip_sha(PLAIN_BRANCH), self.plain_branch_sha);

        let r = s.sync_run("--all");
        let (rerun, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{rerun}");
        // 2 = lane B plus the ordinary developer branch; lane A is gone from both enumeration sources.
        assert!(rerun.contains("Reconciling 2 mapped lane(s)"), "{rerun}");
        assert!(!rerun.contains(&format!("{LANE_A} ->")), "{rerun}");
        assert!(
            rerun.contains(&format!("{LANE_B} -> noop (converged)")),
            "{rerun}"
        );
    }

    /// should read the branch's OWN sync commit when a Bit-Lane-Head commit is merged in from elsewhere: message
    /// text is not state (the decoy's forged trailer is never read), and the state walk is `--first-parent`.
    fn first_parent_state(&self) {
        let s = &self.s;
        let h = &s.h;
        s.git_fetch();
        // The decoy: a sync-shaped commit off the default branch, plus a real component edit so the export the
        // reconciler plans has something to snap.
        s.sh(&format!(
            "git checkout -f -B decoy-src origin/{}",
            s.default_branch
        ));
        h.write("comp1/index.js", &comp1_src("post-merge-dev"));
        s.sh("git add -A");
        s.sh(&format!(
            "git commit -m \"chore(bit-sync): decoy from another pair\" -m \"Bit-Lane-Head: {}\" -m \"[bit-sync]\"",
            "f".repeat(40)
        ));
        // --no-ff guarantees the decoy stays on the SECOND parent — where `--first-parent` refuses to look and
        // default ordering happily looks.
        s.sh(&format!("git checkout -f -B {LANE_B} origin/{LANE_B}"));
        s.sh("git merge --no-ff --no-edit decoy-src");
        s.sh(&format!("git push origin {LANE_B}"));
        s.sh(&format!("git checkout -f {}", s.default_branch));
        let r = s.sync_run("--all");
        let (out, code) = (r.output, r.exit_code);
        // Only the branch moved => export-branch; reading the decoy yields merge-diverged.
        assert!(
            out.contains(&format!("{LANE_B} -> export-branch")),
            "bit ci sync output:\n{out}"
        );
        assert!(
            !out.contains(&format!("{LANE_B} -> merge-diverged")),
            "{out}"
        );
        assert!(!out.contains(&format!("{LANE_B} -> import-lane")), "{out}");
        assert_eq!(code, 0, "bit ci sync output:\n{out}");
        assert_ne!(s.lane_head_trailer(LANE_B), Some("f".repeat(40)));
        let r = s.sync_run("--all");
        let (rerun, code) = (r.output, r.exit_code);
        assert_eq!(code, 0, "bit ci sync output:\n{rerun}");
        assert!(
            rerun.contains(&format!("{LANE_B} -> noop (converged)")),
            "{rerun}"
        );
    }
}

#[test]
fn all_should_import_both_lanes_onto_their_own_branches_leaving_an_ordinary_branch_alone() {
    let t = TwoLanes::setup();
    t.import_both();
}

#[test]
fn all_should_halt_the_conflicting_lane_and_still_reconcile_the_lane_after_it() {
    let t = TwoLanes::setup();
    t.import_both();
    t.halt_isolation();
}

#[test]
fn all_should_retire_a_lane_deleted_on_bit_cloud_and_drop_it_from_the_next_run() {
    let t = TwoLanes::setup();
    t.import_both();
    t.halt_isolation();
    t.retire_deleted();
}

#[test]
fn all_should_read_the_branch_own_sync_commit_when_a_bit_lane_head_commit_is_merged_in() {
    let t = TwoLanes::setup();
    t.import_both();
    t.halt_isolation();
    t.retire_deleted();
    t.first_parent_state();
}

// ------------------------------------------------------------------------------------------ setup gaps

/// Legacy's `laneTipFile` / `laneSideEdit` refresh a developer clone with `bit fetch --lanes`; bitx's `fetch` isn't
/// native (it falls through to `git fetch`: "error: unknown option `lanes'"), so the drivers use `lane fetch`.
#[test]
fn fetch_lanes_refreshes_a_developer_clone() {
    let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    let dev = s.create_lane_with_snap(LANE, &[("comp1/index.js", &comp1_src("v1"))], "v1", "");
    let other = s.clone_workspace();
    s.sh_in(&other.ws, &format!("bit lane import {R}/{LANE} -x"));
    other.write("comp1/index.js", &comp1_src("v2"));
    s.sh_in(&other.ws, "bit snap --message v2");
    s.sh_in(&other.ws, "bit export");
    s.sh_in(&dev.ws, "bit fetch --lanes");
    s.sh_in(&dev.ws, "bit checkout head -x");
    assert!(
        dev.read("comp1/index.js").contains("v2"),
        "{}",
        dev.read("comp1/index.js")
    );
}
