# cocycles.envs/rust

bitx's built-in Rust env. A component is a `Cargo.toml` with `[package]`; it's built with cargo build and test, clippy, rustfmt, a `.crate` — the workspace's own tools, nothing installed
by bitx.

Its code runs from the bitx binary: there's nothing to install. Each component version records the env at the
version that built it (`cocycles.envs/rust@<version>`), and a component keeps that version until it's changed, so
upgrading bitx never changes how a version builds. A version recorded with a newer env than the bitx building it
says so.

Released from the bitx repository: `bitx tag cocycles.envs/rust --ver <the crate's version>`, then exported to
`cocycles.envs`. Components on it export once the env is on that scope.
