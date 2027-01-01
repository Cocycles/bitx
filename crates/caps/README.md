# Capability crates

bit-core is being split into one crate per Harmony capability area. The end state has no `bit-core`: each area is a
crate under `crates/caps/<name>`, the pure code they share is under `crates/libs/<name>`, and `crates/harmony` (the
framework) stays as it is. `docs/split-plan.md` has the dependency map of what is still in bit-core.

| Where | Crate name | What goes there |
| --- | --- | --- |
| `crates/caps/kernel` | `bitx-cap-kernel` | The plumbing every capability crate shares: the host capability (`cocycles.scope/host`) and how errors become the exposed API's codes (`code_of`, `classify`). Nothing that does work. |
| `crates/caps/<area>` | `bitx-cap-<area>` | One capability area: its logic (moved out of bit-core), its capabilities and their in-process tests (`tests/`). |
| `crates/libs/<name>` | `bitx-<name>` | Pure code: formatting, parsing, types. No capability state, no I/O-heavy "do things" logic. |
| `crates/e2e/<area>` | `bitx-e2e-<area>` | An area's end-to-end cases against a built binary (`BITX_E2E_BIN`), on the shared harness `crates/e2e/support` (`bitx-e2e-support`). |

Every new crate has `publish = false`, takes its versions from `[workspace.dependencies]` (add one there rather than
pinning a version in the crate) and `version` / `edition` / `license` from `[workspace.package]`. Nothing is published
to crates.io: the crates are linked into the one `bit` binary, so splitting costs no runtime and no release work.

## Rules

1. **A lib depends on no capability and not on bit-core.** `crates/libs/*` sit below everything; bit-core and the
   capability crates may depend on them. A lib that needs bit-core isn't a lib: it belongs to an area.
2. **A capability crate depends on another capability only through its public interface:** a trait it exports, or a
   type parameter (`Ripple<A: Capability>`, named with the concrete capability where the app is assembled:
   `pub type Ripple = bitx_cap_ripple::Ripple<Account>` in `bitx-capabilities`). Never through its internals (its
   modules, its bit-core-era helpers).
3. **Cycles between areas are broken with an interface or by inverting a hook, never by merging crates.** The lower
   area defines a trait or a hook (a slot, a `workspace-changed`-style callback) and the higher one implements or
   registers it; a helper both need moves down to the lower area or to a lib.

And, while bit-core still exists:

- bit-core never depends on a capability crate. What the rest of bit-core still uses from a module being moved out
  moves to a lib or to the bit-core area that owns it (`strip_ansi` to `bitx-ansi`, `is_loopback` to `remote`).
- `bitx-capabilities` keeps the app (`app()`) and re-exports or aliases each moved capability under its old path, so
  the CLI, the HTTP API and `harmony.capabilities` don't change.
- Behavior and CLI output stay byte-identical; a move is a move.

## Targets and order

The end-state capability crates: **store, remote, workspace, units, lanes, deps, install, env, graph, impact, api,
compile, test, quality, pipeline, sign, apps, account, ripple, change-requests, ci-sync**.

Split them leaves first, so each move only ever points down at what is still in bit-core:

1. Leaves: ripple (done, with change-requests in `crates/caps/ripple`), change-requests (own crate once something
   else needs it alone), account, apps (invert its hook first: see `docs/split-plan.md`), sign, ci-sync.
2. The middle layer: deps, install, env, compile, test, pipeline, graph, impact.
3. The foundation: store, remote, workspace, units, lanes.
4. Delete bit-core.

Areas in the same step that don't share files can be split in parallel; `docs/split-plan.md` says which do. Its data
refines this order: most cross-area edges are a helper in the wrong module (one shared "item moves" PR first), apps
needs its app discovery moved into units before it can leave, and units and lanes call env, deps and install, so in
the code they sit in the middle, under install and compile, not at the bottom.

## How to split an area

1. Create `crates/caps/<area>` (copy `crates/caps/ripple/Cargo.toml`'s shape). `git mv` its bit-core modules into it;
   rewrite `crate::` paths to `bit_core::` for what stays behind.
2. Move its capabilities out of `crates/capabilities/src/*.rs` into the crate; make a dependency on a capability that
   hasn't moved yet a type parameter, and name it in `bitx-capabilities` (rule 2).
3. Whatever the rest of bit-core used from the moved modules goes to a lib or to its owning area (rule 1, and the
   bit-core rule above).
4. Tests: the area's capability tests move with it (`tests/`, against an app of its own, stand-ins for the
   capabilities above it); its e2e cases move to `crates/e2e/<area>`, and the ones that test behavior rather than CLI
   text become in-process capability tests.
5. `cargo build -p bit-cli` with no new warnings, the moved tests, the area's e2e crate, and the CLI's output compared
   with the previous binary.
