//! Child worktrees (subagent mode, `bitx worktree … --from-current`, behind `BITX_WORKTREES=1`): a builder's own copy
//! of the parent workspace's working state, sharing its scope, whose edits come back into the parent as unsnapped
//! edits. See the design doc's "Subagent mode" (decisions a–f). bit-core keeps only the scope layout its lower layers
//! resolve scopes with (`bit_core::worktree`: the marker, `commondir`) and a commit-guard hook this crate registers.
//!
//! - [`child`]: `add --from-current`, `list`, `remove`, `prune`.
//! - [`merge`]: the three-way merge (files, `.bitmap`, `component.json`, dependency policy, `workspace.jsonc`).
//! - [`apply`]: `diff`, and the all-or-nothing journaled `apply` with its record.
//! - [`guard`]: what a child refuses (CLI, API, and the commit guard registered in bit-core).
//! - [`files`]: what's tracked (build output and state excluded, `.gitignore` applied), the stat cache, cloning.
//! - [`base`]: the base snapshot and the child's state dir.
//! - [`cap`]: the capability, `cocycles.workspace/worktree` (`workspace.worktree.*`).

pub mod apply;
pub mod base;
pub mod cap;
pub mod child;
pub mod files;
pub mod guard;
pub mod merge;

pub use cap::Worktrees;
