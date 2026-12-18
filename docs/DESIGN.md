# new-bit — design

A native (Rust) reimplementation of Bit. Git-native, language-agnostic, fast, and wire-compatible with bit.cloud.
Research backing every compatibility claim lives in `docs/research/` (objects.md, protocol.md, workspace-deps.md).

## Principles
1. **bit.cloud sees nothing new.** Objects, hashes, JSON key order, tar framing and HTTP protocol match today's Bit byte-for-byte.
2. **Git is the substrate.** A workspace is a git repo. bit's own commands run natively; git's everyday commands that
   bitx doesn't define pass through to `git` (the rest: `bitx git …`). Nothing is handed to legacy Bit.
3. **Never do work twice.** A stat cache modeled on git's index finds changes (`workspace/stat_cache.rs`), cache by
   content hash, keep tools warm.
4. **Core is a library.** `bit-core` is used by the CLI now and by a server-side git gateway later.

## Workspace model
Both modes are first-class; a workspace's mode is whether it has a `.bitmap`. There is no migration step.
- **Bitmap mode (existing workspaces, or `init --bitmap`):** read/write `.bitmap`, `workspace.jsonc` and the local scope
  (`.git/bit` or `.bit`) exactly as today. Old and new CLI can share a workspace.
- **Manifest mode (new workspaces):** no central `.bitmap`. Components come from manifests (`package.json`,
  `Cargo.toml`, pnpm-workspace.yaml); versions are recorded in the generated `bit.lock`.
- Command routing (`passthrough` in `crates/bit-cli/src/commands.rs`): native command → a Bit command bitx doesn't
  have yet fails saying so → git's everyday commands (`GIT_COMMANDS`) → a command a workspace aspect registers (run in
  the env host) → an "unknown command" error. Nothing runs legacy Bit.

## Versioning
- Component = folder. Independent semver per component; snaps are unnamed versions. Lanes map to git branches through
  `ci sync` and `switch --branch`.
- Versions live in Bit's object store, as in legacy Bit: hashes are opaque 40-hex `sha1(uuidv4())`, so bit.cloud and
  legacy Bit read what bitx writes.
- **Planned, not implemented** (each would change what bit.cloud and legacy Bit see, so only behind a compatible
  rollout): git-derived version ids (the commit of the component's own split history, reproducible from git); tags as
  annotated git tags `<name>/<semver>` carrying the version record and snaps as `refs/bit/...`; per-component
  `checkout`, `revert`, `commit <component>` as path-scoped git operations plus version bookkeeping.

## Dependencies
- Native import scanners (JS/TS first; Rust, Python, Go next), cached by git blob id.
- Import → component dep (package name / crate name owned by a component) or package dep (version from lockfile/policy).
- Recorded in Version fields exactly as today (`dependencies`, `packageDependencies`, dependency-resolver extension data).
- Installer: reuse per-version stored dependency graphs (no resolution), content-addressed global store with
  clonefile/hardlinks, prefetch on checkout/import/pull, install snapshots keyed by graph hash (switch = pointer swap).

## Envs & build
- Envs stay **code**. A long-running env process speaks a protocol (LSP-style). TS SDK first (`defineEnv`).
- Core commands never execute env code: envs publish a cached static descriptor (dev patterns, policy, detectors).
- Existing envs run through an **env host** (Node) that loads them from node_modules and provides the services they need.
  Compiler/tester/linter/formatter/package/build pipelines first; preview/`bit start` fall back to legacy Bit.
- Build: changed components + dependents, topo order, parallel, cache key = folder tree id + env id@ver + dep outputs;
  remote cache = artifacts already stored with versions on bit.cloud. Isolation (`--isolated`) via hardlink sandboxes.
- Package scripts (proposed, [package-scripts.md](package-scripts.md)): in manifest mode, a package's `prebuild` /
  `build` / `postbuild` scripts run as tasks inside the env's pipeline, their output recorded as a builder artifact
  and packed into the tarball; an `app` with a `dev` script runs with `bitx run`.

## bit push (existing git repo → bit.cloud)
1. Login if needed. 2. Detect components (workspaces/package manifests/folder conventions); confirm; pick scope.
3. Recover history (per-package tags, version-field changes). 4. Detect deps.
5. Assign env: `bitEnv` in package.json, else rules, else bit.cloud's default `bitdev.general/envs/js-env`
   (same conventions as bit.cloud's `pnpm publish` → component mirroring, `bit-cloud/dot-scopes/aspects/exporter/package-to-objects.ts`).
6. Convert to Bit objects, export via today's central-hub protocol. 7. `git push`.
Subsequent pushes send only changed components (snaps by default; tags explicit or via conventional commits).

## Server (later, additive)
A Rust git gateway built on `bit-core`: accepts `git push`, validates before refs move, converts, and exports through the
existing exporter API. Existing services untouched.

## Phases
1. Core library (objects, scope, workspace compat), read commands, status, snap/tag, checkout, import/export, login, `bit push`,
   git passthrough. Side-by-side tests vs legacy Bit on real workspaces.
2. Installer, env host, native manifests, other languages, build/test.
3. Git gateway, plain-repo detection on bit.cloud, GitHub Action.

## Crate layout
- `crates/bit-core` — objects, scope repository, models, workspace (bitmap/jsonc), status, deps, remote protocol.
- `crates/bit-cli`  — the `bit` binary (clap), command routing, passthrough.
