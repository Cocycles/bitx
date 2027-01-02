## What and why

<!-- What this changes, and the problem it solves. Link the issue: "Fixes #123". -->

## How it's tested

<!-- The e2e cases (crates/bitx-e2e/tests, crates/e2e/<area>/tests) or unit tests that cover it, and what you ran locally. -->

## Checklist

- [ ] `cargo build` and `cargo test --workspace --exclude "bitx-e2e*"` pass
- [ ] The e2e files that cover this change pass (see CONTRIBUTING.md and `scripts/test-setup.sh`)
- [ ] A user-visible change has an e2e case, and its `--help` text and docs are updated
- [ ] Anything written to disk or sent to bit.cloud stays compatible with legacy Bit, or the change says why not
- [ ] No tokens, personal paths, or company or customer names in code, tests or docs
