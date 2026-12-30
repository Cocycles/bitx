# cocycles.envs/rust

bitx's built-in Rust support. It makes the crates in your repository components that bitx versions, tests, builds and
exports, using cargo and the tools your repository already has: `cargo build`, `cargo test`, clippy and
`cargo package`. There's nothing to install for the env: it runs from the bitx binary. You need a Rust toolchain
(cargo, and clippy for `bitx lint`).

## What a component is

A component is a folder whose `Cargo.toml` has a `[package]`, found from your manifests:

- **A Cargo workspace**: each crate in the root `[workspace] members` (minus `exclude`) is a component. A root that
  is a crate too is one as well, and so is a crate in the repository that the root's `[patch]` points at (a vendored
  crate).
- **A single crate**: the repository root is the component.

A component is named after its crate name. Dependencies between components come from the manifests: path
dependencies, also through the workspace's own table (`workspace = true`) and the root's `[patch]` paths. Dev
dependencies count as optional, so a cycle through them is allowed, as cargo allows it. A crate with a `package.json`
next to it (a napi-rs package) is an npm package, not a Rust component.

## Getting started

In an existing repository:

```sh
bitx init       # finds the crates, one component each
bitx install    # cargo fetch
bitx build      # builds each crate on its own, and packages its .crate
bitx test       # runs cargo test
bitx tag        # new versions, written into Cargo.toml
bitx export     # sends them to bit.cloud, where its CI builds and tests each version
```

`bitx init` takes the default scope from the git remote. Without one it's `my-scope`: change it with
`bitx scope set <owner.scope>` before you export. Exporting needs `bitx login` once.

To work on a lane, run `bitx lane create <name>`, then `bitx snap` and `bitx export`. A lane's versions are built and
tested the same way.

Crates are always taken, in new and existing workspaces alike: there's no language to enable.

## What each task runs

| Task | What runs |
|---|---|
| Install | `cargo fetch`, once for the whole Cargo workspace. |
| Compile | One `cargo build` of the crates. A failure fails them all; cargo's output says which crate broke. |
| Test | `cargo test` of the crates that have tests: integration tests under `tests/`, and unit tests (`#[test]`) in `src/`. |
| Lint | `bitx lint` runs `cargo clippy`. Its lints are warnings unless your `[lints]` or `clippy.toml` deny them; a build error is an error. Lint isn't part of a build. |
| Package | The crates laid out together in an isolated workspace, built once with `cargo build` (reusing what your target directory already compiled), then each crate's `.crate` from `cargo package`. |
| API reference | The crate's public API (functions, structs, enums, traits, constants, type aliases, doc comments), read from source without a build. It's the component's API Reference page. |
| Versioning | `bitx tag` bumps by what changed in the API: removing a public item (or adding a required parameter) is breaking, adding one is a feature. The version is written into `Cargo.toml`, along with the requirements other crates have on it. |
| Overview | The crate's `README.md`, rendered as the component's Overview page. Its `description` and `keywords` (also inherited from `[workspace.package]`) become the component's description and labels. |
| Test results | `cargo test`'s output, test binary by test binary, recorded with each version for the component's Tests tab. |

## Configuration

cargo reads your repository's own config: `Cargo.toml`, `.cargo/config.toml`, `[lints]`, `clippy.toml`. For bitx,
add a `[package.metadata.bit]` table to a crate's `Cargo.toml`:

| Key | What it does |
|---|---|
| `name`, `scope` | The component's name and scope, instead of the crate name and the workspace's default scope |
| `kind` | `library`, `app` or `service`, instead of what bitx reads from the crate |
| `test = false` | Leaves the crate's tests to your own CI: it's built and versioned, but its tests don't run |

Your repository's own test command goes in the root `Cargo.toml`, as `[workspace.metadata.bit] test = "<command>"`.
bitx runs it instead of `cargo test` when every crate is tested, and records only pass or fail then.

Environment variables:

| Variable | Default | What it does |
|---|---|---|
| `BITX_API_SCHEMA_MAX_MB` | 16 | The API reference's size cap. Past it, members are left out, with a warning. |

## Versions

Each component version records the env version that built it (`cocycles.envs/rust@1.0.0`). A new component gets the
version your bitx ships. Once versioned, a component keeps the env version it recorded, so upgrading bitx never
changes how a version builds, and never marks a component as modified. A crate tagged before bitx had a Rust env
keeps the env it recorded then. A version recorded with a newer env than your bitx has is reported, with a hint to
upgrade bitx.

To move components to the env version your bitx ships:

```sh
bitx env update cocycles.envs/rust                 # every component on the env
bitx env set "crates/**" cocycles.envs/rust@1.0.0  # the components a pattern matches
```

`bitx env list` shows the env versions your components use.

## Known limits in this beta

- Rust components need bitx: the classic `bit` CLI doesn't support them.
- A crate that takes its version from the workspace (`version.workspace = true`) is shown at the version it was
  tagged at: a tag can't write that version into the crate's own `Cargo.toml`.
- A crate depending on a git crate with no version builds and tests, but isn't packaged: its build says why.
- Test results have no durations: `cargo test`'s output doesn't give them. With a repository-wide test command, only
  pass or fail is recorded.
- bitx doesn't publish to crates.io.
- What Bit Cloud's API Reference has no place for yet (an enum variant's fields, trait implementations, macros) is
  recorded but not shown.

## Learn more

The full guide to Python, Java and Rust components:
[docs/languages.md](https://github.com/Cocycles/bitx/blob/main/docs/languages.md).

## Maintainers

This env is released from the [bitx repository](https://github.com/Cocycles/bitx) (`crates/envs/rust`): tagged at its
crate version and exported to `cocycles.envs`. The bitx binary built from the same commit records that version.
