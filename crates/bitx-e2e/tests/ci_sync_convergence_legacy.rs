//! `bitx ci sync`: what counts as work, and what converges (legacy's e2e/harmony/ci-sync-convergence.e2e.ts). A SPEC
//!
//! Every scenario runs against a local bare git repo as `origin` and a `file://` remote scope, with the git-host env
//! unset (legacy's PR-less path). Legacy's `it`s of one `describe` are successive states of the same workspace, so
//! each case here replays the steps before it (with their assertions) and then runs its own: one case per legacy
//! `it`, named after it. Drivers: `common/ci_sync.rs` (legacy's ci-sync-support.ts).
//!
//! Translation notes: legacy's `bit fetch --lanes` (in `laneTipFile` / `laneSideEdit`) is `lane fetch` here (the
//! driver's substitute; bitx's `fetch` isn't native, pinned in ci_sync_lane_cycle_legacy.rs). The pre-push hook runs
//! the case's `bit` wrapper (`<root>/bin/bit`, the bitx under test) where legacy runs `helper.command.bitBin`.

use crate::ci_sync;
use crate::common;

use ci_sync::*;
use common::*;
use std::fs;

fn ok(r: &Res) {
    assert_eq!(r.exit_code, 0, "bit ci sync output:\n{}", r.output);
}

fn has(r: &Res, needle: &str) {
    assert!(
        r.output.contains(needle),
        "expected {needle:?} in bit ci sync output:\n{}",
        r.output
    );
}

fn lacks(r: &Res, needle: &str) {
    assert!(
        !r.output.contains(needle),
        "unexpected {needle:?} in bit ci sync output:\n{}",
        r.output
    );
}

/// Check the branch out locally from `origin` (legacy's `git checkout -f -B <lane> origin/<lane>` after a fetch).
fn checkout_branch(s: &SyncCase, lane: &str) {
    s.git_fetch();
    s.sh(&format!("git checkout -f -B {lane} origin/{lane}"));
}

// --------------------------------------------- a rejected sync-commit push reports a benign race, not a conflict

/// `commitAllAndPush`'s rejected push means "someone pushed concurrently; re-plan rather than clobber": the caller
/// reports a race instead of halting/labeling `bit-sync-conflict`, and leaves a pair the next run converges cleanly.
#[test]
fn race_reports_a_plain_race_instead_of_halting_and_a_follow_up_run_converges_cleanly() {
    const LANE: &str = "import-race-lane";
    let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    let dev = s.create_lane_with_snap(
        LANE,
        &[("comp1/index.js", &comp1_src("import-race-v1"))],
        "v1",
        "",
    );
    // First run: plain import-lane, no race — creates the branch and its lane pointer.
    s.seed_sync(LANE);
    // Move the lane again so the next run touches the branch once more (merge-diverged: the branch tip is the import
    // ledger commit, which bundles the lane's files).
    s.lane_side_edit(&dev, "comp1/index.js", &comp1_src("import-race-v2"), "v2");
    // A second clone of this same workspace, at this same pre-race state — the run that will win.
    let winner = s.clone_workspace();

    // Fires while our own sync-commit push is in flight: a SECOND, real `bit ci sync` against the independent clone
    // completes the identical import and lands its own ledger commit on the branch first.
    let bit = s.h.root.join("bin").join("bit");
    let winner_tip;
    {
        let _disarm = arm_pre_push_hook(
            &s.h,
            &format!(
                "cd '{}' && '{}' ci sync {LANE}",
                shell_path(&winner.ws),
                shell_path(&bit)
            ),
        );
        let r = s.sync_run(LANE);
        ok(&r);
        // The rejected push is the merge path's LEDGER commit.
        has(&r, &format!("{LANE} -> raced (lane updated; branch ledger commit lost the push race — next run re-plans)"));
        lacks(&r, "HALTED");
        lacks(&r, "bit-sync-conflict");
        // Anti-clobber: the surviving remote tip is the WINNER's own pushed sha, read from the winner's own clone
        // (`origin/<LANE>`: `git push` updates the local remote-tracking ref immediately).
        let winner_own_pushed = s
            .sh_in(&winner.ws, &format!("git rev-parse origin/{LANE}"))
            .trim()
            .to_string();
        winner_tip = s.branch_tip_sha(LANE);
        assert_eq!(
            winner_tip, winner_own_pushed,
            "the surviving remote tip must be the winner's own pushed commit"
        );
    }

    // Idempotence: with no hook armed, the next run sees the winner's already-converged state and does nothing.
    let rerun = s.sync_run(LANE);
    ok(&rerun);
    has(&rerun, &format!("{LANE} -> noop (converged)"));
    assert_eq!(
        s.branch_tip_sha(LANE),
        winner_tip,
        "the follow-up run must not have pushed anything new"
    );

    // The loser's clone stays usable: the raced run dropped its unpushed sync commit, so a later branch-touching run
    // in this same clone (the lane moves again -> merge-diverged) checks the branch out cleanly instead of tripping
    // the pristine-checkout orphan guard and halting.
    s.lane_side_edit(&dev, "comp1/index.js", &comp1_src("import-race-v3"), "v3");
    let reuse = s.sync_run(LANE);
    ok(&reuse);
    has(&reuse, &format!("{LANE} -> merge-diverged"));
    lacks(&reuse, "HALTED");
}

// --------------------------------- a commit bundling a source edit with a .bitmap write is dev work, not convergence

/// A single commit that bundles a source edit WITH a `.bitmap` write is the state commit itself, so "commits after
/// the state commit" counts zero; the edit must still reach the lane (the conflict-halt comment's resolve-by-hand
/// recipe produces exactly this shape).
struct Bundled {
    s: SyncCase,
    dev: Helper,
}

impl Bundled {
    const LANE: &'static str = "bundled-commit";

    fn setup() -> Self {
        const LANE: &str = Bundled::LANE;
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
        let dev = s.create_lane_with_snap(
            LANE,
            &[("comp1/index.js", &comp1_src("bundled-v1"))],
            "bundled v1",
            "",
        );
        // First sync materializes the branch and converges the pair.
        let seed = s.sync_run(LANE);
        ok(&seed);
        has(&seed, &format!("{LANE} -> import-lane"));

        // The human's bundled commit: a real source edit riding in the same commit as a `.bitmap` write that leaves
        // the parsed state identical (so the fingerprints still read converged).
        checkout_branch(&s, LANE);
        s.h.write("comp1/index.js", &comp1_src("bundled-by-hand"));
        let bitmap = s.h.ws.join(".bitmap");
        let mut text = fs::read_to_string(&bitmap).unwrap();
        text.push('\n');
        fs::write(&bitmap, text).unwrap();
        s.sh("git add -A");
        s.sh("git commit -m \"fix: hand-resolved content riding with a .bitmap write\"");
        s.sh(&format!("git push origin {LANE}"));
        s.sh(&format!("git checkout -f {}", s.default_branch));
        Bundled { s, dev }
    }

    fn exports_the_bundled_edit(&self) {
        let r = self.s.sync_run(Self::LANE);
        ok(&r);
        has(&r, &format!("{} -> export-branch", Self::LANE));
        lacks(&r, "noop (converged)");
        assert!(self
            .s
            .lane_tip_file(&self.dev, "comp1/index.js")
            .contains("bundled-by-hand"));
    }

    fn second_run_converged(&self) {
        let r = self.s.sync_run(Self::LANE);
        ok(&r);
        has(&r, &format!("{} -> noop (converged)", Self::LANE));
    }
}

#[test]
fn bundled_exports_the_bundled_edit_onto_the_lane_instead_of_declaring_convergence() {
    let b = Bundled::setup();
    b.exports_the_bundled_edit();
}

#[test]
fn bundled_a_second_run_reads_the_truly_converged_pair_as_converged() {
    let b = Bundled::setup();
    b.exports_the_bundled_edit();
    b.second_run_converged();
}

// ------------------------------------------------ a probe that finds nothing pending settles without writing anything

/// A file no component tracks, riding with a `.bitmap` write, plans the probe (export-branch); the probe is a status
/// READ: finding nothing pending it settles as converged and writes NOTHING, on every later run too.
struct CleanProbe {
    s: SyncCase,
    dev_tip_sha: String,
}

impl CleanProbe {
    const LANE: &'static str = "clean-probe";

    fn setup() -> Self {
        const LANE: &str = CleanProbe::LANE;
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
        s.create_lane_with_snap(
            LANE,
            &[("comp1/index.js", &comp1_src("clean-probe-v1"))],
            "clean probe v1",
            "",
        );
        let seed = s.sync_run(LANE);
        ok(&seed);

        // A file no component tracks, riding in the same commit as a `.bitmap` write — indistinguishable by name
        // from the bundled-source case above.
        checkout_branch(&s, LANE);
        s.h.write("docs/notes.md", "a note no component tracks\n");
        let bitmap = s.h.ws.join(".bitmap");
        let mut text = fs::read_to_string(&bitmap).unwrap();
        text.push('\n');
        fs::write(&bitmap, text).unwrap();
        s.sh("git add -A");
        s.sh("git commit -m \"docs: a note riding with a .bitmap write\"");
        s.sh(&format!("git push origin {LANE}"));
        s.sh(&format!("git checkout -f {}", s.default_branch));
        let dev_tip_sha = s.branch_tip_sha(LANE);
        CleanProbe { s, dev_tip_sha }
    }

    fn noop_keeps_the_tip(&self) {
        let r = self.s.sync_run(Self::LANE);
        ok(&r);
        has(&r, &format!("{} -> noop (converged)", Self::LANE));
        assert_eq!(self.s.branch_tip_sha(Self::LANE), self.dev_tip_sha);
    }
}

#[test]
fn clean_probe_exports_nothing_and_pushes_nothing_the_developer_commit_stays_the_tip() {
    let c = CleanProbe::setup();
    c.noop_keeps_the_tip();
}

#[test]
fn clean_probe_the_repeat_probe_is_just_as_write_free() {
    let c = CleanProbe::setup();
    c.noop_keeps_the_tip();
    c.noop_keeps_the_tip();
}

// ------------------------------------------- a squash commit whose body quotes the sync marker is dev work, not convergence

/// A squash rewrite concatenates the squashed commits' messages (GitHub's squash-merge does), so a developer's
/// commit wears the reconciler's signature (`Bit-Lane-Head:` trailer, `[bit-sync]` marker); reading it as ours would
/// declare convergence over content the lane never received.
struct Squash {
    s: SyncCase,
    dev: Helper,
}

impl Squash {
    const LANE: &'static str = "squash-marker";

    fn setup() -> Self {
        const LANE: &str = Squash::LANE;
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
        let dev = s.create_lane_with_snap(
            LANE,
            &[("comp1/index.js", &comp1_src("squash-v1"))],
            "squash v1",
            "",
        );
        let seed = s.sync_run(LANE);
        ok(&seed);
        has(&seed, &format!("{LANE} -> import-lane"));

        // Squash the whole branch into ONE commit that also carries a NEW source edit, the body shaped the way a
        // squash-merge shapes it: the concatenated messages include a full ledger message, trailer and marker.
        checkout_branch(&s, LANE);
        s.h.write("comp1/index.js", &comp1_src("squash-era-work"));
        s.sh(&format!(
            "git reset --soft $(git merge-base origin/{} HEAD)",
            s.default_branch
        ));
        let message_path = s.h.ws.join("..").join(format!("{LANE}-squash-msg.txt"));
        let message = [
            "feat: the squash-era work (#42)".to_string(),
            String::new(),
            "* fix: work on comp1".to_string(),
            String::new(),
            format!("* chore(bit-sync): sync lane org.scope/{LANE} @ 123abc456"),
            String::new(),
            "Bit-Lane-Head: 4e1243bd22c66e76c2ba9eddc1f91394e57f9f83".to_string(),
            "[bit-sync]".to_string(),
            String::new(),
        ]
        .join("\n");
        fs::write(&message_path, message).unwrap();
        s.sh("git add -A");
        s.sh(&format!("git commit -F \"{}\"", shell_path(&message_path)));
        s.sh(&format!("git push -f origin {LANE}"));
        s.sh(&format!("git checkout -f {}", s.default_branch));
        Squash { s, dev }
    }

    fn exports_the_squashed_work(&self) {
        let r = self.s.sync_run(Self::LANE);
        ok(&r);
        has(&r, &format!("{} -> export-branch", Self::LANE));
        let on_lane = self.s.lane_tip_file(&self.dev, "comp1/index.js");
        assert!(
            on_lane.contains("squash-era-work"),
            "comp1/index.js on the lane tip:\n{on_lane}"
        );
    }

    fn second_run_converges(&self) {
        let sha_before = self.s.branch_tip_sha(Self::LANE);
        let r = self.s.sync_run(Self::LANE);
        ok(&r);
        has(&r, &format!("{} -> noop (converged", Self::LANE));
        assert_eq!(self.s.branch_tip_sha(Self::LANE), sha_before);
    }
}

#[test]
fn squash_exports_the_squashed_work_onto_the_lane_instead_of_declaring_convergence() {
    let q = Squash::setup();
    q.exports_the_squashed_work();
}

#[test]
fn squash_a_second_run_converges_without_pushing_anything_to_the_branch() {
    let q = Squash::setup();
    q.exports_the_squashed_work();
    q.second_run_converges();
}

// ------------------------------------------ a commit that touches no bit-tracked file probes without writing, run after run

/// A branch commit touching no bit-tracked file (docs) keeps `hasDevCommits` true forever (the state commit, derived
/// from `.bitmap`'s content, can't advance past it), so export-branch is re-planned on every run; the probe is a READ
/// that finds nothing to push and writes nothing.
struct DocsOnly {
    s: SyncCase,
    dev: Helper,
    docs_tip_sha: String,
}

impl DocsOnly {
    const LANE: &'static str = "docs-only-lane";

    fn setup() -> Self {
        const LANE: &str = DocsOnly::LANE;
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
        let dev = s.create_lane_with_snap(
            LANE,
            &[("comp1/index.js", &comp1_src("lane-snap-1"))],
            "lane snap 1",
            "",
        );
        s.seed_sync(LANE);
        s.branch_side_commit(
            LANE,
            &s.default_branch,
            "NOTES.md",
            "# notes\n",
            "docs: add notes",
        );
        let docs_tip_sha = s.branch_tip_sha(LANE);
        DocsOnly {
            s,
            dev,
            docs_tip_sha,
        }
    }

    fn probes_twice_without_writing(&self) {
        const LANE: &str = DocsOnly::LANE;
        let s = &self.s;
        let first = s.sync_run(LANE);
        ok(&first);
        has(&first, &format!("{LANE} -> export-branch"));
        has(&first, &format!("{LANE} -> noop (converged)"));
        assert_eq!(s.branch_tip_sha(LANE), self.docs_tip_sha);

        let second = s.sync_run(LANE);
        ok(&second);
        has(&second, &format!("{LANE} -> noop (converged)"));
        assert_eq!(s.branch_tip_sha(LANE), self.docs_tip_sha);
    }

    /// The probe settles; it does not trap. A real dev commit on top must still export normally.
    fn real_dev_commit_exports_again(&self) {
        const LANE: &str = DocsOnly::LANE;
        let s = &self.s;
        s.branch_side_commit(
            LANE,
            &s.default_branch,
            "comp1/index.js",
            &comp1_src("dev-commit-after-settle"),
            "dev commit after settling",
        );
        let r = s.sync_run(LANE);
        ok(&r);
        has(&r, "Exporting branch");
        has(&r, &format!("{LANE} -> export-branch"));
        assert!(s
            .lane_tip_file(&self.dev, "comp1/index.js")
            .contains("dev-commit-after-settle"));
    }
}

#[test]
fn docs_only_finds_nothing_to_export_and_pushes_nothing_twice_the_docs_commit_staying_the_tip() {
    let d = DocsOnly::setup();
    d.probes_twice_without_writing();
}

#[test]
fn docs_only_a_real_dev_commit_on_top_of_the_settled_tip_exports_again() {
    let d = DocsOnly::setup();
    d.probes_twice_without_writing();
    d.real_dev_commit_exports_again();
}

// ------------------------------------ sync.onConflict resolves a same-line divergence without a human (git-wins / lane-wins)

/// D2 (lane-cycle) proves the default (halt); these prove the automatic policies on the same shape. The load-bearing
/// assertions are on file bytes.
struct Policy {
    s: SyncCase,
    dev: Helper,
}

impl Policy {
    const LANE: &'static str = "policy-lane";

    fn setup() -> Self {
        let s = SyncCase::setup(Some(json!({ "lanes": ["*"], "onConflict": "git-wins" })));
        let dev = s.create_lane_with_snap(
            Self::LANE,
            &[("comp1/index.js", &comp1_src("lane-snap-1"))],
            "lane snap 1",
            "",
        );
        // First sync gives the pair a shared state to diverge FROM.
        s.seed_sync(Self::LANE);
        Policy { s, dev }
    }

    /// git-wins: keep the branch's contested line, take the lane's rest, advance the lane, converge.
    fn git_wins(&self) {
        const LANE: &str = Policy::LANE;
        let s = &self.s;
        // Same-line conflict on comp1, plus a non-conflicting comp2 move the policy must not throw away.
        s.lane_side_edit(
            &self.dev,
            "comp1/index.js",
            &comp1_src("lane-take"),
            "lane conflicting snap",
        );
        s.lane_side_edit(
            &self.dev,
            "comp2/index.js",
            &comp2_src("lane-side-2"),
            "lane edits comp2",
        );
        s.branch_side_commit(
            LANE,
            &s.default_branch,
            "comp1/index.js",
            &comp1_src("branch-take"),
            "feat: dev edits the same comp1 line on the branch",
        );
        let lane_before = s.remote_lane_fingerprint(LANE);
        let r = s.sync_run(LANE);
        ok(&r);
        has(&r, &format!("{LANE} -> merge-diverged (conflicts auto-resolved: git-wins on 1 file(s); merged lane into branch, then exported;"));
        let on_branch = s.file_on_branch(LANE, "comp1/index.js");
        assert!(
            on_branch.contains("branch-take"),
            "comp1/index.js on origin/{LANE}:\n{on_branch}"
        );
        assert!(!on_branch.contains("lane-take"), "{on_branch}");
        assert!(!on_branch.contains("<<<<<<<"), "{on_branch}");
        assert!(s
            .file_on_branch(LANE, "comp2/index.js")
            .contains("lane-side-2"));
        // the resolution is a normal sync commit: the lane advances to the merged snap
        assert_ne!(s.remote_lane_fingerprint(LANE), lane_before);
        assert!(s
            .lane_tip_file(&self.dev, "comp1/index.js")
            .contains("branch-take"));
        assert!(s
            .lane_tip_file(&self.dev, "comp2/index.js")
            .contains("lane-side-2"));
        assert!(s.branch_tip_message(LANE).contains("[bit-sync]"));
        let tip = s.branch_tip_sha(LANE);
        let rerun = s.sync_run(LANE);
        ok(&rerun);
        has(&rerun, &format!("{LANE} -> noop (converged)"));
        assert_eq!(s.branch_tip_sha(LANE), tip);
    }

    /// lane-wins: take the LANE's version of the contested line onto the branch, with no markers.
    fn lane_wins(&self) {
        const LANE: &str = Policy::LANE;
        let s = &self.s;
        s.set_sync_config(json!({ "lanes": ["*"], "onConflict": "lane-wins" }));
        // Must be committed: the run reads the DEFAULT branch's committed config, never a working-tree edit (which
        // the forced checkout discards).
        s.sh("git add workspace.jsonc");
        s.sh("git commit -m \"config: onConflict lane-wins\"");
        s.sh(&format!("git push origin {}", s.default_branch));
        s.lane_side_edit(
            &self.dev,
            "comp1/index.js",
            &comp1_src("lane-take-2"),
            "lane conflicting snap 2",
        );
        s.branch_side_commit(
            LANE,
            &s.default_branch,
            "comp1/index.js",
            &comp1_src("branch-take-2"),
            "feat: dev edits the same comp1 line again",
        );
        let r = s.sync_run(LANE);
        ok(&r);
        has(&r, "conflicts auto-resolved: lane-wins on 1 file(s)");
        let on_branch = s.file_on_branch(LANE, "comp1/index.js");
        assert!(
            on_branch.contains("lane-take-2"),
            "comp1/index.js on origin/{LANE}:\n{on_branch}"
        );
        assert!(!on_branch.contains("branch-take-2"), "{on_branch}");
        assert!(!on_branch.contains("<<<<<<<"), "{on_branch}");
        assert!(s
            .lane_tip_file(&self.dev, "comp1/index.js")
            .contains("lane-take-2"));
    }
}

#[test]
fn on_conflict_git_wins_keeps_the_branch_contested_line_takes_the_lane_rest_advances_the_lane_converges(
) {
    let p = Policy::setup();
    p.git_wins();
}

#[test]
fn on_conflict_lane_wins_takes_the_lane_version_of_the_contested_line_onto_the_branch_with_no_markers(
) {
    let p = Policy::setup();
    p.git_wins();
    p.lane_wins();
}

// ---------------------------------- a lane component that the workspace tracks as new and unexported (first lane export)

/// `bit add` + a committed versionless `.bitmap` entry + the component's first export on a lane: the onboarding
/// quickstart's state, and the one the adoption retry exists for.
#[test]
fn first_lane_export_imports_the_lane_instead_of_halting_on_the_component_was_not_found() {
    const LANE: &str = "first-lane-export";
    let s = SyncCase::setup(Some(json!({ "lanes": ["*"] })));
    // commit the versionless `.bitmap` entry, as the onboarding step does
    s.h.write(
        "comp3/index.js",
        "module.exports = () => \"comp3: initial\";",
    );
    s.sh("bit add comp3");
    s.sh("git add .");
    s.sh("git commit -m \"track comp3 as a new component\"");
    s.sh(&format!("git push origin {}", s.default_branch));
    // the clone carries the same versionless entry
    s.create_lane_with_snap(
        LANE,
        &[(
            "comp3/index.js",
            "module.exports = () => \"comp3: lane-snap-1\";",
        )],
        "comp3 first snap",
        "",
    );

    let r = s.sync_run(LANE);
    ok(&r);
    has(&r, &format!("{LANE} -> import-lane"));
    assert!(s.remote_branch_exists(LANE));
    let on_branch = s.file_on_branch(LANE, "comp3/index.js");
    assert!(
        on_branch.contains("comp3: lane-snap-1"),
        "comp3/index.js on origin/{LANE}:\n{on_branch}"
    );
    // the branch `.bitmap` must record the lane version, not the versionless entry
    assert!(s.file_on_branch(LANE, ".bitmap").contains(LANE));
    // the workspace is restored: back on the default branch, on main
    assert_eq!(s.current_git_branch(), s.default_branch);
    assert_eq!(list_lanes_parsed(&s.h, &s.h.ws)["currentLane"], "main");
}
