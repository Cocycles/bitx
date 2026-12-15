//! A lane that mirrors a git branch (`bitx ci run`'s one lane per branch): which git commit each lane update
//! mirrored, recorded on the lane itself so the next run - on a fresh CI runner, with nothing but the remote lane -
//! can tell a fast-forward of the branch from a rewrite of it.
//!
//! The mark goes on the lane's LaneHistory: the entry of the update's snap gets a [`FIELD`] object (`commit`, the
//! branch's head commit; `base`, where it forked from its base branch; `branch`). LaneHistory travels with the lane
//! on export and a scope merges it entry by entry, keeping each entry as sent (legacy LaneHistory.merge and parse
//! keep `history` verbatim; bitx's scope directories the same), so the mark survives on bit.cloud and in a scope
//! directory alike, and legacy, which reads only an entry's `log`, `components`, `deleted` and `updateDependents`,
//! ignores it. A Version or the Lane object couldn't carry it: legacy's scope re-serializes both from their known
//! fields, and a Version's content is its hash.
//!
//! [`decide`] turns the last mark and the branch's state now into what the lane needs: nothing (it mirrors that
//! commit already), more snaps on top (a fast-forward), or a reset to the branch as it is (a force-push or a rebase,
//! or a base that moved under the branch).

use anyhow::Result;
use serde_json::{json, Value};

use crate::hash::sha1_hex;
use crate::heads::{Lane, LaneId};
use crate::object::{ObjectType, RawObject};
use crate::repo::{Repository, Transaction};

/// The LaneHistory entry field bitx marks a mirrored commit with.
pub const FIELD: &str = "gitMirror";

/// The git state a lane update mirrored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirrored {
    /// the branch's head commit (a pull request's head, not the CI's merge commit)
    pub commit: String,
    /// where that commit forked from the base branch (`git merge-base`): what a pull request's diff is against
    pub base: Option<String>,
    pub branch: String,
}

impl Mirrored {
    fn to_value(&self) -> Value {
        let mut v = json!({ "commit": self.commit, "branch": self.branch });
        if let Some(b) = &self.base {
            v["base"] = b.clone().into();
        }
        v
    }

    fn from_value(v: &Value) -> Option<Self> {
        let s = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from);
        Some(Mirrored {
            commit: s("commit")?,
            base: s("base"),
            branch: s("branch").unwrap_or_default(),
        })
    }
}

/// An entry's time (`log.date`, ms since the epoch as a string - legacy's).
fn entry_date(e: &Value) -> u128 {
    match &e["log"]["date"] {
        Value::String(s) => s.parse().unwrap_or(0),
        Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
        _ => 0,
    }
}

/// The newest mark in a LaneHistory object's value: the mark of the lane's last mirrored update. Entries without
/// one (a developer's snap on the lane, Ripple CI's dependents) don't hide it.
pub fn newest_mark(history: &Value) -> Option<Mirrored> {
    history["history"]
        .as_object()?
        .values()
        .filter(|e| e.get(FIELD).is_some())
        .max_by_key(|e| entry_date(e))
        .and_then(|e| Mirrored::from_value(&e[FIELD]))
}

/// Mark the newest entry of the local lane's LaneHistory (the entry the update's snap just wrote) as mirroring `m`.
/// False when the lane has no history to mark.
pub fn mark(repo: &Repository, lane: &LaneId, m: &Mirrored) -> Result<bool> {
    let Some(l) = Lane::load(repo, lane)? else {
        return Ok(false);
    };
    let hash = sha1_hex(format!("{}:LaneHistory", l.hash).as_bytes());
    let Some(obj) = repo.load(&hash)? else {
        return Ok(false);
    };
    let mut history = obj.json_value()?;
    let Some(entries) = history["history"].as_object_mut() else {
        return Ok(false);
    };
    let Some(key) = entries
        .iter()
        .max_by_key(|(_, e)| entry_date(e))
        .map(|(k, _)| k.clone())
    else {
        return Ok(false);
    };
    entries[&key][FIELD] = m.to_value();
    let mut txn = Transaction::new();
    txn.replace_object(RawObject::json(ObjectType::LaneHistory, hash, &history)?);
    txn.commit(repo)?;
    Ok(true)
}

/// A remote lane as a mirror: its Lane object's hash and its last mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLane {
    pub hash: String,
    pub mirrored: Option<Mirrored>,
}

/// The remote lane, by name, with its LaneHistory (`type: lane, includeLaneHistory`, as `bit lane history` asks for
/// it); None when the remote has no such lane. Nothing is written locally.
pub fn read_remote(remote: &crate::remote::Remote, lane: &LaneId) -> Result<Option<RemoteLane>> {
    let objs = match remote.fetch(
        &lane.scope,
        &[lane.to_string()],
        json!({ "type": "lane", "includeLaneHistory": true }),
    ) {
        Ok(o) => o,
        Err(e) if format!("{e:#}").contains("not found") => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(l) = objs.iter().find(|o| o.object.kind == ObjectType::Lane) else {
        return Ok(None);
    };
    let mirrored = objs
        .iter()
        .find(|o| o.object.kind == ObjectType::LaneHistory)
        .and_then(|o| o.object.json_value().ok())
        .and_then(|h| newest_mark(&h));
    Ok(Some(RemoteLane {
        hash: l.hash.clone(),
        mirrored,
    }))
}

/// Why a lane is reset to the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResetReason {
    /// the commit the lane mirrored isn't in the branch's history any more: a force-push or a rebase (or git can't
    /// show it is: a commit the checkout doesn't have)
    Rewritten { previous: String },
    /// the branch forked from a newer commit of its base (it merged or rebased onto it, or its pull request was
    /// retargeted) and the base released versions since: the lane's snaps start from the base's versions now
    BaseMoved { from: String, to: String },
}

/// What a lane needs to mirror the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// its last update mirrored this very commit, on the same base: nothing to snap
    AlreadyMirrors,
    /// the branch moved forward from what the lane mirrored: this commit's snaps on top of the lane's
    /// (`unmarked`: the lane has no mark - an older bitx, legacy's `bit ci pr --keep-lane` - and is taken as is)
    FastForward { unmarked: bool },
    /// the lane starts over from the branch as it is: its snaps on the base's versions, what the branch no longer
    /// changes dropped
    Reset(ResetReason),
}

/// The lane's next step, from its last mark and the branch now. `is_ancestor(a, b)`: whether commit `a` is in
/// `b`'s history (None: git can't tell); `released_between(a, b)`: whether the base released versions between its
/// commits `a` and `b` (`.bitmap` changed: the lane's snaps take their parents from it; None: can't tell).
pub fn decide(
    previous: Option<&Mirrored>,
    now: &Mirrored,
    is_ancestor: &dyn Fn(&str, &str) -> Option<bool>,
    released_between: &dyn Fn(&str, &str) -> Option<bool>,
) -> Decision {
    let Some(prev) = previous else {
        return Decision::FastForward { unmarked: true };
    };
    if prev.commit == now.commit
        && (prev.base == now.base || prev.base.is_none() || now.base.is_none())
    {
        return Decision::AlreadyMirrors;
    }
    // a lane whose commit can't be shown to be in the branch's history is reset: an exact mirror of the branch
    // either way, at the cost of the lane's snap history
    if prev.commit != now.commit && is_ancestor(&prev.commit, &now.commit) != Some(true) {
        return Decision::Reset(ResetReason::Rewritten {
            previous: prev.commit.clone(),
        });
    }
    if let (Some(from), Some(to)) = (&prev.base, &now.base) {
        if from != to && released_between(from, to) != Some(false) {
            return Decision::Reset(ResetReason::BaseMoved {
                from: from.clone(),
                to: to.clone(),
            });
        }
    }
    Decision::FastForward { unmarked: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(commit: &str, base: Option<&str>) -> Mirrored {
        Mirrored {
            commit: commit.into(),
            base: base.map(String::from),
            branch: "fix/cart".into(),
        }
    }

    // a linear history c1 → c2 → c3; r1 is a rewritten c2
    fn ancestor(a: &str, b: &str) -> Option<bool> {
        let order = ["c1", "c2", "c3"];
        match (
            order.iter().position(|x| *x == a),
            order.iter().position(|x| *x == b),
        ) {
            (Some(i), Some(j)) => Some(i <= j),
            _ if a == "gone" => None,
            _ => Some(false),
        }
    }

    #[test]
    fn decisions() {
        let released = |_: &str, _: &str| Some(true);
        let not_released = |_: &str, _: &str| Some(false);
        assert_eq!(
            decide(None, &m("c1", Some("b1")), &ancestor, &released),
            Decision::FastForward { unmarked: true }
        );
        assert_eq!(
            decide(
                Some(&m("c2", Some("b1"))),
                &m("c2", Some("b1")),
                &ancestor,
                &released
            ),
            Decision::AlreadyMirrors
        );
        assert_eq!(
            decide(
                Some(&m("c1", Some("b1"))),
                &m("c3", Some("b1")),
                &ancestor,
                &released
            ),
            Decision::FastForward { unmarked: false }
        );
        // force-pushed: c2 isn't in r1's history; a commit git doesn't know can't be shown to be
        assert_eq!(
            decide(
                Some(&m("c2", Some("b1"))),
                &m("r1", Some("b1")),
                &ancestor,
                &released
            ),
            Decision::Reset(ResetReason::Rewritten {
                previous: "c2".into()
            })
        );
        assert_eq!(
            decide(
                Some(&m("gone", Some("b1"))),
                &m("c3", Some("b1")),
                &ancestor,
                &released
            ),
            Decision::Reset(ResetReason::Rewritten {
                previous: "gone".into()
            })
        );
        // merged its base: reset when the base released versions in between, else on top
        assert_eq!(
            decide(
                Some(&m("c1", Some("b1"))),
                &m("c3", Some("b2")),
                &ancestor,
                &released
            ),
            Decision::Reset(ResetReason::BaseMoved {
                from: "b1".into(),
                to: "b2".into()
            })
        );
        assert_eq!(
            decide(
                Some(&m("c1", Some("b1"))),
                &m("c3", Some("b2")),
                &ancestor,
                &not_released
            ),
            Decision::FastForward { unmarked: false }
        );
        // an unknown base on either side: the commit decides
        assert_eq!(
            decide(
                Some(&m("c1", None)),
                &m("c3", Some("b2")),
                &ancestor,
                &released
            ),
            Decision::FastForward { unmarked: false }
        );
        assert_eq!(
            decide(
                Some(&m("c3", None)),
                &m("c3", Some("b2")),
                &ancestor,
                &released
            ),
            Decision::AlreadyMirrors
        );
    }

    #[test]
    fn the_newest_mark_wins_and_unmarked_entries_dont_hide_it() {
        let h = json!({ "history": {
            "a": { "log": { "date": "100" }, "components": [], "gitMirror": { "commit": "c1", "base": "b1", "branch": "fix/cart" } },
            "b": { "log": { "date": "300" }, "components": [] },
            "c": { "log": { "date": "200" }, "components": [], "gitMirror": { "commit": "c2", "branch": "fix/cart" } },
        } });
        assert_eq!(newest_mark(&h), Some(m("c2", None)));
        assert_eq!(
            newest_mark(&json!({ "history": { "a": { "log": { "date": "1" } } } })),
            None
        );
        assert_eq!(newest_mark(&Value::Null), None);
    }
}
