# Contributing to bitx

Thanks for your interest in bitx. Bug reports, fixes, tests and docs are all welcome. This page covers how to
build bitx, how to run its tests, where the code lives, and how to propose a change.

bitx is alpha software. Commands and output still change between releases, so for anything bigger than a fix,
please open an issue first (see [Proposing changes](#proposing-changes)).

## Building

You need a stable Rust toolchain ([rustup](https://rustup.rs)). Node.js 22 is recommended for running bitx on
real workspaces and for the e2e suite (envs run their own compilers, testers and linters).

```sh
cargo build --release -p bit-cli
```

The binary is `target/release/bit` (`bit.exe` on Windows). Its CLI name is `bitx`: the npm package installs it as
`bitx`, and bvm can install it as `bit`. You can link or copy it under either name.

To run your checkout without replacing an installed `bitx`, link it as `bitx-local` (any directory on your `PATH`
works in place of `~/.local/bin`):

```sh
ln -sf "$PWD/target/release/bit" ~/.local/bin/bitx-local
bitx-local --version
```

The link points at the build output, so each `cargo build --release -p bit-cli` updates `bitx-local`. For a faster
edit-and-run loop, link `target/debug/bit` instead and build with `cargo build -p bit-cli`. You can also skip the
link and run `cargo run -p bit-cli -- <args>`.

Optional features:

- `--features dev-tools` adds the maintainers' debug commands (CI checks that they compile).
- `--features pnpm` builds pnpm's Rust install engine in (`"installer": "pnpm"` in workspace.jsonc). It's off by
  default because it adds about 34 MB to the binary.

## Testing

### Unit tests

The crates' own tests are fast and need no setup:

```sh
cargo test -p bit-core                          # the core library
cargo test --release --workspace --exclude bitx-e2e   # everything CI runs as unit tests
```

### The end-to-end suite

`crates/bitx-e2e` holds about 300 test files (compiled into one test binary, `tests/main.rs`) that run a built bitx binary against real workspaces, local scopes
and local registries. Many are ported from legacy Bit's own e2e tests (`*_legacy.rs`), and they assert on
behavior (state read back as JSON, files, exit codes), not on output wording.

**What it needs:**

- **`BITX_E2E_BIN`:** the bitx binary under test (required). Use a release build.
- **A `HOME` with Bit's runtime installed.** Each case gets its own private `HOME` under the system temp
  directory, and links `~/.bitx/runtime/*` and `~/.bitx/store` from the `HOME` the test process runs with, so
  no case downloads Bit. That `HOME` needs Bit's runtime, the core templates and the default preview installed
  in it. Cases that need them fail without them.
- **Node.js** (22 recommended) on `PATH`, plus `npm`.
- **Git**, **Python 3** (for `scripts/e2e.sh`), a **Rust toolchain** (some cases build Cargo crates), and the
  usual POSIX tools (`sh`, `cp`, `openssl`, `shasum`). On Windows, Git for Windows provides them.
- **`BITX_BIT_CLOUD=off`:** keeps the suite offline from bit.cloud, as CI runs it.
- **`BITX_NO_KEYCHAIN=1`:** keeps the macOS Keychain and Windows Credential Manager out of the tests.
- **`CARGO_HOME` and `RUSTUP_HOME`** set to your real ones, if you point `HOME` somewhere else: otherwise cargo
  and rustup look for themselves under the new `HOME`.

**Set it up once with `scripts/test-setup.sh`.** The script prepares a dedicated `HOME` (by default
`target/e2e-home`, or a directory you pass), installs Bit's runtime into it with your built binary, and prints
the variables to export. It needs network access and downloads about 1 GB the first time:

```sh
cargo build --release -p bit-cli
./scripts/test-setup.sh                  # or: ./scripts/test-setup.sh ~/bitx-e2e-home
```

Keep that `HOME` outside `/tmp`: some systems clean `/tmp` and you would download the runtime again. The script
refuses a path under `/tmp`.

Then run the suite, or part of it, in a shell with the variables it printed. It's best to use a subshell, since
the variables include `HOME`:

```sh
(
  source target/e2e-home/env.sh
  cargo test --release -p bitx-e2e --test e2e fork_legacy::   # one test file (cases are named <file>::<case>)
  ./scripts/e2e.sh fork templates                        # files whose names contain "fork" or "templates"
)
```

`scripts/e2e.sh` runs the test files in parallel, slowest first. It writes each file's output to
`target/e2e-logs/<file>.log` and lists the failures at the end. The whole suite takes a long time (CI splits it
into 14 shards across Linux, macOS and Windows), so run the files that cover your change, and let CI run the rest.
The script's header explains its knobs (`JOBS`, `THREADS`, `SHARD`).

You can also point the suite at your own `~/.bitx` without the script, if `bitx install` has already installed
Bit's runtime there. Then set only `BITX_E2E_BIN`, `BITX_BIT_CLOUD=off` and `BITX_NO_KEYCHAIN=1`.

### CI

`.github/workflows/ci.yml` runs the unit tests, a small end-to-end smoke run, and the e2e suite on Linux, macOS
and Windows for every pull request. Windows results are reported, but don't fail the run yet.

## Code layout

| Path | What it holds |
| --- | --- |
| `crates/bit-cli` | The `bit` binary: the command line (clap definitions in `src/commands.rs`), and each command's terminal and JSON output (`*_view.rs`, `*_cmds.rs`) |
| `crates/bit-core` | The library that does the work: the object store and wire format (`object.rs`, `models.rs`, `repo.rs`), workspaces and `.bitmap` (`workspace/`), status, snap/tag/export, lanes and merge, dependency resolution and install (`deps/`, `install/`), API extraction and diff (`api*.rs`), CI integration (`ci_sync/`), the scope server, the native UI (`ui/`), and the JS harnesses that run envs in Bit's runtime (`*.js`) |
| `crates/bit-core/schema-extractor` | Legacy Bit's TypeScript schema extractor, vendored and bundled into bitx (see its README) |
| `crates/bit-core/templates` | Files bitx writes into workspaces: `workspace.jsonc` and the AI agent instructions |
| `crates/bit-pnpm` | Optional: pnpm's Rust install engine, called in process (`--features pnpm`) |
| `crates/caps/*`, `crates/libs/*` | Capabilities split out of bit-core, one crate each, and the pure libraries under them (`crates/caps/README.md`, `docs/split-plan.md`) |
| `crates/bitx-e2e` | The end-to-end suite: `tests/<area>.rs` |
| `crates/e2e/*` | The e2e harness every e2e crate shares (`support`) and the areas split out of the suite, one crate each (`ripple`) |
| `vendor/` | A patched third-party crate, `layout-rs` (see the `[patch.crates-io]` section of `Cargo.toml`) |
| `npm/` | The npm packages: the `@cocycles/bitx` launcher and one package per platform |
| `scripts/` | Release, e2e and parity scripts |
| `docs/` | The design notes, the [migration guide](docs/migration-guide.md) and reference, and `research/`: notes on legacy Bit's formats and protocol that bitx's compatibility relies on |

[ARCHITECTURE.md](ARCHITECTURE.md) explains the model behind bitx, and [docs/DESIGN.md](docs/DESIGN.md) its
principles. Compatibility matters: bitx reads and writes the same objects, `.bitmap` and `workspace.jsonc` as
legacy Bit, and talks to bit.cloud with the same protocol. A change to anything written to disk or sent over the
wire needs a test that pins the bytes.

## Proposing changes

- **Bugs:** open an issue using the bug report template. Include `bitx --version`, your OS, the command, its
  output, the relevant lines of `~/.bitx/logs/bitx.log`, and `bitx doctor` output. Describe your workspace
  generically, and never paste tokens.
- **Small fixes** (a bug with a clear cause, a docs fix, a missing test): send a pull request directly.
- **Bigger changes** (a new command or flag, a change of behavior or output, anything that touches the object
  format or the wire protocol): open an issue first, so we can agree on the approach before you write the code.

A pull request should:

- include a test: an e2e case for anything a user can see (`crates/bitx-e2e/tests`), a unit test for internals;
- pass `cargo build`, `cargo test --workspace --exclude bitx-e2e`, and the e2e files that cover the change;
- keep `--help` texts and the docs in step with the behavior it changes;
- add a line under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md) for anything a user would notice (Added,
  Changed, Fixed, Removed), written for users, not as a commit message. A release moves those lines into its own
  section, and the release workflow won't publish a version CHANGELOG.md doesn't describe.

AI-assisted contributions are welcome; much of bitx was written that way. You're responsible for what you submit:
read it, understand it, and test it as you would your own code.

### Commit messages

Many older commits have long, single-line subjects. Going forward, please use:

- a subject of at most 72 characters, in the form `area: what changed` (`install: …`, `lane merge: …`,
  `docs: …`), in the imperative or as a short description;
- a blank line, then a short body that explains **why**: the problem, what was wrong before, and anything a
  reviewer can't see from the diff.

```
status: report a component removed on the lane as removed

The lane's removal was recorded in the lane object, but status only read
the main head, so the component showed as modified. Read the lane's
removed list first, as legacy does.
```

## License

bitx is licensed under the [Apache License 2.0](LICENSE). By contributing, you agree that your contributions are
licensed under it too.

## Code of conduct

This project follows the [Contributor Covenant](CODE_OF_CONDUCT.md). By taking part, you agree to uphold it.
