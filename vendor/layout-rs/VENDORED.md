layout-rs 0.1.3 (https://github.com/nadavrot/layout, MIT), as published on crates.io, with two changes:

- `src/adt/dag.rs`, `is_reachable_inner`: a searched node stays visited. Upstream un-marks it on the way back,
  which explores every path instead of every node - exponential on a dense dependency graph.
- `src/gv/parser/ast.rs`: an elided lifetime written out (`Iter<'_, …>`), for a lint path dependencies don't cap.

Used through `[patch.crates-io]` in the workspace's Cargo.toml.
