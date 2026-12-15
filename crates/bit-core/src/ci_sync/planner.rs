//! What reconciling one lane does (legacy sync-planner): a pure decision on the lane's head and what the branch
//! records about it.

/// What says the branch is the reconciler's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    /// a sync branch whose lane still exists (or existed until now)
    OwnLive,
    /// its sync PR was merged
    OwnMerged,
    /// another branch took over the lane
    OwnSuperseded,
    InheritedOrNone,
}

#[derive(Debug, Clone, Default)]
pub struct LaneSyncInput {
    pub lane_head: Option<String>,
    pub branch_exists: bool,
    /// the lane head the branch's .bitmap records (its last sync)
    pub last_synced_head: Option<String>,
    pub has_dev_commits: bool,
    pub state_commit_bundles_sources: bool,
    pub tip_is_sync_commit: bool,
    pub has_independent_history: bool,
    pub conflict_label_present: bool,
    pub branch_names_different_lane: bool,
    pub ownership: Option<Ownership>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepReason {
    UnmergedCommits,
    TipNotASyncCommit,
    TipAdvancedDuringRun,
    AdoptedBranch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneSyncAction {
    Noop(String),
    ImportLane,
    ExportBranch,
    MergeDiverged,
    AdoptBranch,
    ClosePr {
        delete_branch: bool,
        keep: Option<KeepReason>,
    },
    Halt(String),
}

pub fn plan_lane_sync(i: &LaneSyncInput) -> LaneSyncAction {
    use LaneSyncAction::*;
    let may_carry_work = i.has_dev_commits || i.state_commit_bundles_sources;
    let may_carry_work_for_deletion =
        i.has_dev_commits || (i.state_commit_bundles_sources && !i.tip_is_sync_commit);
    if i.conflict_label_present {
        return Noop(
            "PR is labeled bit-sync-conflict; resolve and remove the label to resume".into(),
        );
    }
    let Some(lane_head) = &i.lane_head else {
        if !i.branch_exists {
            return Noop("lane and branch both absent".into());
        }
        return match i.ownership.unwrap_or(Ownership::InheritedOrNone) {
            Ownership::OwnLive if may_carry_work_for_deletion => ClosePr {
                delete_branch: false,
                keep: Some(KeepReason::UnmergedCommits),
            },
            Ownership::OwnLive if !i.tip_is_sync_commit => ClosePr {
                delete_branch: false,
                keep: Some(KeepReason::TipNotASyncCommit),
            },
            Ownership::OwnLive if i.has_independent_history => ClosePr {
                delete_branch: false,
                keep: Some(KeepReason::AdoptedBranch),
            },
            Ownership::OwnLive => ClosePr {
                delete_branch: true,
                keep: None,
            },
            Ownership::OwnMerged => ClosePr {
                delete_branch: true,
                keep: None,
            },
            Ownership::OwnSuperseded => ClosePr {
                delete_branch: false,
                keep: Some(KeepReason::UnmergedCommits),
            },
            Ownership::InheritedOrNone => {
                Noop("branch maps to no lane and has no sync history of its own; ignoring".into())
            }
        };
    };
    if !i.branch_exists {
        return ImportLane;
    }
    let Some(last) = &i.last_synced_head else {
        if may_carry_work {
            if i.branch_names_different_lane {
                return Halt("branch has commits but its .bitmap names a different lane; cannot tell which side is newer".into());
            }
            return AdoptBranch;
        }
        return ImportLane;
    };
    let lane_moved = lane_head != last;
    match (lane_moved, may_carry_work) {
        (true, true) => MergeDiverged,
        (true, false) => ImportLane,
        (false, true) => ExportBranch,
        (false, false) => Noop("converged".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LaneSyncAction::*;

    fn input() -> LaneSyncInput {
        LaneSyncInput {
            lane_head: Some("h1".into()),
            branch_exists: true,
            last_synced_head: Some("h1".into()),
            ..Default::default()
        }
    }

    #[test]
    fn decision_table() {
        assert_eq!(plan_lane_sync(&input()), Noop("converged".into()));
        assert_eq!(
            plan_lane_sync(&LaneSyncInput {
                has_dev_commits: true,
                ..input()
            }),
            ExportBranch
        );
        assert_eq!(
            plan_lane_sync(&LaneSyncInput {
                lane_head: Some("h2".into()),
                ..input()
            }),
            ImportLane
        );
        assert_eq!(
            plan_lane_sync(&LaneSyncInput {
                lane_head: Some("h2".into()),
                has_dev_commits: true,
                ..input()
            }),
            MergeDiverged
        );
        assert_eq!(
            plan_lane_sync(&LaneSyncInput {
                branch_exists: false,
                ..input()
            }),
            ImportLane
        );
        assert_eq!(
            plan_lane_sync(&LaneSyncInput {
                last_synced_head: None,
                has_dev_commits: true,
                ..input()
            }),
            AdoptBranch
        );
        assert!(matches!(
            plan_lane_sync(&LaneSyncInput {
                last_synced_head: None,
                has_dev_commits: true,
                branch_names_different_lane: true,
                ..input()
            }),
            Halt(_)
        ));
        assert_eq!(
            plan_lane_sync(&LaneSyncInput {
                lane_head: None,
                tip_is_sync_commit: true,
                ownership: Some(Ownership::OwnLive),
                ..input()
            }),
            ClosePr {
                delete_branch: true,
                keep: None
            }
        );
        assert!(matches!(
            plan_lane_sync(&LaneSyncInput {
                lane_head: None,
                ownership: None,
                ..input()
            }),
            Noop(_)
        ));
    }
}
