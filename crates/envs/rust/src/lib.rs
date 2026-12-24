//! `cocycles.envs/rust`: crates (a `Cargo.toml` with `[package]`), built with cargo; clippy; rustfmt; a `.crate`.

pub use bitx_env::Descriptor;

/// integration tests (unit tests live in the sources)
pub const TEST_PATTERNS: &[&str] = &["tests/**/*.rs"];

pub const DESCRIPTOR: Descriptor = Descriptor {
    id: "cocycles.envs/rust",
    version: env!("CARGO_PKG_VERSION"),
    language: "Rust",
    kind: "rust",
    name: "Rust",
    icon: "https://static.bit.dev/extensions-icons/rust-lang.svg",
    description: "Rust crates: cargo build and test, clippy, rustfmt, a .crate",
    manifests: &["Cargo.toml"],
    services: bitx_env::Services { installer: "cargo fetch", compiler: "cargo build", tester: "cargo test", linter: "cargo clippy", formatter: "cargo fmt" },
    test_patterns: TEST_PATTERNS,
    dev_patterns: &["tests/**", "benches/**", "examples/**"],
    docs: &["README.md"],
    package: bitx_env::Package { ecosystem: "crates", artifact: "crate" },
};
