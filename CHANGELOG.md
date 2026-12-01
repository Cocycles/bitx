# Changelog

All notable changes to bitx. Versions follow [semver](https://semver.org); while bitx is in alpha, any release may
change commands or output. Every release has a section here before it's published: the release workflow refuses a
version this file doesn't describe, and the section becomes the GitHub release's notes.

## [Unreleased]

### Fixed

- `snap` / `tag` build each component's flattened dependencies and edges from one graph of every source, as Bit
  does: the components' own dependencies, every previous version's flattened edges and the stored edges of the
  dependencies none of those covers. A dependency an older Bit versioned (its stored graph without some edges) got
  only the edges its dependent's own previous version had.
- `snap` / `tag` record the env's descriptor in the envs aspect (type, name, icon) as the env gives it now, as Bit
  computes it on load: a component last versioned by Bit 1.x kept the env's type that Bit recorded (the env's name).
  An env component that its last version didn't record as an env gets its own descriptor and the env's preview
  support data.
- `install` on a fresh machine (a CI runner) gets Bit's runtime before its compile and config steps, which load
  the envs from it. The config step ran first, found no runtime and wrote no config files, so tests then failed on
  the missing `node_modules/.cache/tsconfig.bit.*.json` that the workspace's `tsconfig.json` extends.

### Changed

- `bitx ci run` leaves bit.cloud change requests alone unless `--change-request` is passed: a pull request's run
  exports its lane and posts its comment and check, a merge releases, a closed pull request archives its lane.
  (bit.cloud's change request API doesn't accept access tokens yet.)

## [0.1.0-alpha.9] - 2026-12-01

### Fixed

- `bitx ci run`: when bit.cloud refuses a pull request's change request ("access denied"), bitx says why: the org's
  change request permission setting and bit.cloud's reason, or that the token isn't recognized as a user.
- `snap` / `tag`: a component that depends on a dependency cycle snapped in the same run records the cycle's whole
  closure as its flattened dependencies and edges, as Bit does. Only the cycle's members got it; their dependents
  were left with part of it.
- `snap` / `tag`: a component's config policy entry with no value (`null` or `""`) is ignored, as Bit ignores it,
  and the package keeps its detected version. bitx recorded it as a forced empty version.
- `snap` / `tag` with the missing-package issue ignored: a package that isn't installed is no longer recorded as a
  dependency with an empty version (Bit leaves it out).
- `snap` / `tag`: a package the component's config lists as a dependency and its env as a peer is recorded once,
  as the config's dependency (at the end of the list, as Bit puts it). It was recorded twice.
- `snap` / `tag` record a component's config policy in Bit's order (each lifecycle's entries last-first), so a new
  version doesn't differ from what Bit makes only by that order.
- `snap` / `tag`: the dev-file patterns a workspace env defines are keyed by the env with its version, as Bit keys
  them, also when the env is versioned in the same run.
- `snap` / `tag`: with no env set on the envs aspect, the env is the first env among the component's aspects, as
  Bit decides it. A component whose last version recorded Bit's fallback env (the env didn't load then) kept that
  fallback env although its env now loads. Its env data comes from the same probe the snap asks envs with, which
  loads the env as the workspace does.
- `snap` / `tag` of a component whose last version has no schema aspect (an older Bit's, also one written with
  schema `2.0.0`) records the schema aspect's data and the env's full preview settings, as Bit does.
- `snap` / `tag`: an aspect a component's last version lists twice (an older Bit could write that) is recorded once,
  as Bit records it.
- `compile` (and `build`'s compile) of components on an older aspect-style env that Bit 2.x can't load (one whose
  provider calls `createTask()` on its Babel compiler) compiles them the way Bit does: with the default env,
  `teambit.harmony/node` (TypeScript), the env snap already records for them. bitx ran the env's Babel config and
  failed on its plugins (`Cannot find module '@babel/plugin-syntax-class-properties'`), where Bit compiles them.
- `compile` finds the tsconfig of an env that keeps it in a property (`tsconfig: this.tsconfigPath`, set in the
  constructor or as a class field) and compiles its components with it. An env whose compiler config bitx still
  can't find is asked through the env host, and a component that can't be compiled that way fails `compile` (exit
  code 1) with the reason: before, such components were left uncompiled and the command exited 0.
- `import` of components where one's default directory is inside another's (`bar` and `bar/foo`) places them as Bit
  does, whatever order they're written in: the outer component moves to `bar_1` and `bar/foo` keeps its directory.
  bitx moved the inner one instead (`bar_1/foo`) when the outer was written first.
- `install`: a package version the registry doesn't have (a private package from another registry, HTTP 404) is
  reported under "packages the registry couldn't resolve" and the rest is installed, whether a component's dependency
  graph pins the version or a range resolves it. A pinned one failed the whole install, leaving nothing installed.
  (Bit's runtime and bitx's other own installs still fail when a package can't be fetched.)
- A command that can't reach bit.cloud (no network, a firewall or sandbox blocking it) says so: "couldn't reach
  bit.cloud (api.v2.bit.cloud) - check the network connection", not only "io: Operation not permitted".

## [0.1.0-alpha.8] - 2026-12-01

### Added

- `graph` prints the graph in the terminal: every unit in layers (apps and services first, then libraries, each
  above what it uses) with what it uses and what uses it, or for one unit its "uses" and "used by" trees.
- `graph --mermaid` (a flowchart GitHub renders in Markdown) and `graph --dot` (Graphviz text).
- `graph --depth N`, `--dependents` / `--dependencies` (one direction), `--changed` (the units the branch changed
  since it left the default branch, and everything they touch), and patterns as the id (`bitx graph "ui/**"`).
- `graph <org.scope>` draws a remote scope's components, the dependencies between them and the other scopes they
  use; `graph <org>` draws an org's scopes and which uses which. Both are read only: nothing is imported into the
  workspace.

### Fixed

- A `workspace:` dependency on a lane is recorded against the snap as `0.0.0-<hash>` (`^0.0.0-<hash>`), as Bit writes
  a snap: a lane's export was refused with `^<hash>`, which isn't semver.

### Changed

- `graph` without a format prints the graph instead of writing an SVG: `--svg` writes the image (`--png` and
  `--layout` still do). `graph --json --cycles` lists only the cycles' nodes and edges.
- `graph` writes nothing in the workspace or its local scope: it no longer syncs `.bitmap` / `bit.lock` with the
  scope or saves status caches, and the objects it fetches go to a temporary store, removed when it ends.

## [0.1.0-alpha.7] - 2026-12-01

### Fixed

- `bitx ci run` on a fresh runner fetches the objects of the versions `.bitmap` names before its first status. After a
  merge's release, a pull request's run failed with every component "objects missing (bitx import)".

## [0.1.0-alpha.6] - 2026-12-01

### Fixed

- Package workspaces: a dependency on another workspace package written with pnpm's workspace protocol
  (`"@acme/dough": "workspace:^"`) is recorded as a version (`^1.2.1`, resolved as `pnpm publish` does). bit.cloud
  validates every recorded policy version as semver, and refused the whole export with `workspace:^` in it.
- `export`: when bit.cloud fails a scope, bitx shows that scope's error. It printed only bit.cloud's closing
  "all objects were persisted successfully!", which hid why the export failed.
- `bitx ci run` installs the workspace's dependencies before its first status, so a fresh CI runner (no
  `node_modules`) passes status and builds: before, status failed with "missing packages". `--skip-install` leaves
  it to the pipeline. A `--dry-run` installs too, so it checks what the real run would.
- `snap` / `tag` of a component last versioned by an older Bit (Version schema `1.0.0`) records what Bit 2.x
  records: the current schema (`2.0.0`), the schema aspect's data, and the env's full preview settings. bitx copied
  the old version's schema and env data forward, so the new version differed from what Bit would make.
- `snap` / `tag` record every component aspect configured on a component as its dev dependency (an extension
  dependency), as Bit does, not only its env. An aspect set on a component in addition to its env was left out of
  the dependency-resolver data.
- `status` reports `RemovedDependencies` for a dependency deleted in its scope (deleted and exported from another
  workspace), and `RemovedEnv` when that dependency is the component's env, as Bit does. Both block `snap` and `tag`
  (`--ignore-issues` lifts them). Before, only dependencies deleted in the same workspace were reported.

### Changed

- `clone <org> --pattern …` that matches nothing names the org's scopes it searched.

## [0.1.0-alpha.5] - 2026-11-30

### Fixed

- Package workspaces: a package with an owner-less npm scope (`@acme/payments`) belongs to the workspace's
  `defaultScope` when that scope has an owner (`my-org.acme`), keeping its package name. Before, it was read as a
  scope named `acme`, which bit.cloud doesn't have, and the export failed.

### Changed

- Releases publish to npm's `latest` tag: `npm i -g @cocycles/bitx` installs the newest release, no `@next` needed.

## [0.1.0-alpha.4] - 2026-11-29

### Added

- Versions bitx makes record it in `bitVersion` (`2.2.164+bitx.<version>` build metadata).
- `*.preview.{ts,tsx,js,jsx}` files are compositions, and a component's `README.md` is its docs when it has no
  `*.docs.*` file.
- `reset -a` (`--all`) and `-f` (`--force`), the classic CLI's short flags across commands, and the missing flags
  that were cheap to add (`reset --never-exported`, `list --ids`, `log --one-line`, …).
- `export`: on a lane, ids with `--all` / `--all-versions` re-send only those lane components.
- `checkout` merges the local config with the checked-out version; `show` reports the configured env.

### Changed

- Snap and tag write objects byte-identical to the classic CLI's (flattened edges and dependencies in its form and
  order, the env's own policy, key order).
- Envs' own compilers and testers run through the env, as the classic CLI runs them; an env's workspace
  dependencies compile before the components that use it.
- The install writes `pnpm-lock.yaml` in the classic install's exact form, and lays every package's dependencies out
  as pnpm does (npm aliases, peer variants, a component's own version with the variants that peer on it).
- The env probe: one directory per env version, the scope's index copied in, two probes in parallel; a failed probe
  warns and keeps the previous build plan instead of failing the snap.

### Fixed

- `bitx run`: React Fast Refresh decides ESM or CommonJS per package, not once per process.
- `compile` recompiles a component whose dist output is missing.
- `status` on a lane skips components that aren't available on it.
- `snap`: a dependency deleted on the lane and pinned to main resolves to its installed main version.
- `export`: a lane forked to a new scope exports the original lane's snaps too.
- `switch` fetches the target when the local state looks stale.
- Windows: the env probe leaves its directory before removing it; `.pnpm` directory names follow pnpm's 60-character
  limit.
- `doctor`'s archive includes `bitx.log`.

## [0.1.0-alpha.3] - 2026-11-24

First release after the npm name settled on `@cocycles/bitx`. Dependency graphs in snapped versions are opt-in
(`BITX_DEPS_GRAPH=1`) until they match the classic CLI's size.

[Unreleased]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.9...HEAD
[0.1.0-alpha.9]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.8...v0.1.0-alpha.9
[0.1.0-alpha.8]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.7...v0.1.0-alpha.8
[0.1.0-alpha.7]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.6...v0.1.0-alpha.7
[0.1.0-alpha.6]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.5...v0.1.0-alpha.6
[0.1.0-alpha.5]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.4...v0.1.0-alpha.5
[0.1.0-alpha.4]: https://github.com/Cocycles/bitx/releases/tag/v0.1.0-alpha.4
[0.1.0-alpha.3]: https://www.npmjs.com/package/@cocycles/bitx/v/0.1.0-alpha.3
