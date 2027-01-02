//! Child worktrees (subagent mode, `bitx worktree … --from-current`, behind `BITX_WORKTREES=1`): a builder's own copy
//! of the parent workspace's working state, sharing its scope, whose edits come back into the parent as unsnapped
//! edits. See the design doc's "Subagent mode" (decisions a–f) and `bit_core::worktree` for the scope layer.
//!
//! - [`child`]: `add --from-current`, `list`, `remove`, `prune`.
//! - [`files`]: what's tracked (build output and state excluded, `.gitignore` applied), the stat cache, cloning.
//! - [`base`]: the base snapshot and the child's state dir.
//! - [`cap`]: the capability, `cocycles.workspace/worktree` (`workspace.worktree.*`).

pub mod base;
pub mod cap;
pub mod child;
pub mod files;

pub use cap::Worktrees;
