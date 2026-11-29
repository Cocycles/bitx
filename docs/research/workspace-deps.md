# Bit (TS) workspace, commands, deps & status — research notes

Source: [teambit/bit](https://github.com/teambit/bit) @ 04867c1a8. Paths relative to that repo.

## .bitmap
- `components/legacy/bit-map/bit-map.ts`, `component-map.ts`.
- Banner comment + `BITMAP_PREFIX_MESSAGE` + `JSON.stringify(content, null, 4)`; parsed with comment-json.
- Top-level keys sorted. Key = full name (`ui/button`), `scope/name` only on cross-scope dup (schema 17).
- `"$schema-version": "17.0.0"`; `"_bit_lane": {id:{scope,name}, exported}` only when not on main.
- Entry fields (nil dropped): name, scope ("" if new), version ("" if new; semver or snap hash),
  defaultScope, mainFile, rootDir (linux, ws-relative), wrapDir?, exported, onLanesOnly (deprecated),
  isAvailableOnCurrentLane (only when false), localOnly, nextVersion {version, preRelease?, message?, username?, email?},
  config { aspectId: obj | "-" } (pending config; moved into Version on snap).
- Files NOT stored: discovered by scanning rootDir with .gitignore/.bitignore per-dir semantics, nested comps excluded,
  ALWAYS_IGNORE_LIST/BIT_GENERATED_IGNORE_LIST (package.json, component.json, lockfiles, node_modules) — constants.ts:264-284.
- Workspace-root component: rootDir "." versions .bitmap itself; `normalizeBitmapContentForVersioning` (bit-map.ts:1160-1265).

## workspace.jsonc
Aspect-id keyed JSONC: teambit.workspace/workspace {name, icon, defaultScope, defaultDirectory, ...},
teambit.dependencies/dependency-resolver {packageManager, policy, ...}, teambit.workspace/variants {pattern: {aspect: cfg}}, etc.

## Local scope location
`Consumer._getScopePath` (components/legacy/consumer/consumer.ts:459-470): `.git/bit` if .git is a real dir,
not --standalone, and .bit doesn't exist; else `.bit`.
Layout: objects/xx/yyyy (deflated), index.json (id -> ModelComponent hash), refs/remotes/<scope>/<lane>,
cache/components (cacache), scope.json.

## Objects (summary; see objects.md for exact spec)
- Header `"<Type> <hash> <len>\0"` + JSON, deflated (scopes/scope/objects/objects/object.ts). hash = sha1(obj.id()).
- Source: id() = raw content -> sha1(content) (NOT git blob hash).
- Version.id() (version.ts:323-376): mainFile, files, log, deps/devDeps/extensionDeps (ids), 3 package maps,
  bindingPrefix, overrides, extensions (sorted, config only); empty dropped; parents/peer/flattened NOT hashed.
- ModelComponent: {name, scope, versions{tag:ref}, head, lang, deprecated, bindingPrefix, remotes, schema, detachedHeads, orphanedVersions?, state?, local?}
- Lane: {name, scope, components[{id{scope,name}, head, isDeleted?}], log, readmeComponent, forkedFrom, updateDependents, overrideUpdateDependents, schema}

## Core VCS commands (TS locations)
init (harmony/host-initializer/init-cmd.ts), add (component/tracker), create (generator), status/mini-status (component/status),
tag/snap/reset/snap-distance (component/snapping), export (scope/export), import/fetch (scope/importer),
checkout/revert (component/checkout), merge (component/merging), lane * (lanes/lanes/lane.cmd.ts, merge-lanes, diff),
switch, log/log-file/blame (component/component-log), diff (component/component-compare), remove/delete/recover,
deprecate/undeprecate, rename, fork, move, stash, scope set, local-only, eject, clone, use/unuse, list/search, show, graph,
version-history. Debug: cat-component/object/lane/scope. Auth: login/logout/whoami/npmrc (scopes/cloud/cloud).
Deps: install/update/uninstall/link, deps *. Tooling (out of M1): envs, compile, build, test, lint, start, run, pack, publish...

## Dependency detection
- files-dependency-builder (madge/precinct fork) — JS ecosystem only. Env plug-in hook `DependencyDetector`
  {isSupported({ext, filename}), detect(content): string[], dependencyLookup?} (dependency-resolver/detector-hook.ts).
- Classification (dependencies-loader/auto-detect-deps.ts): relative path into another comp rootDir -> comp dep (issue);
  package resolving to node_modules/<pkg>/package.json with `componentId` -> comp dep; else package dep; missing -> issues.
  Dev vs runtime via devFilePatterns. Cached per component, invalidated by mtime.
- Recorded in Version: legacy dependencies/devDependencies/peerDependencies ({id, relativePaths}), package maps,
  flattenedDependenciesRef/flattenedEdgesRef/dependenciesGraphRef; modern copy in
  extensions["teambit.dependencies/dependency-resolver"].data.dependencies[] {id, version, versionRange, __type, lifecycle, source, hidden, optional, componentId?, isExtension?, packageName?}.
- Package name: `@<owner>/<scope-name>.<name with / -> .>` (component-id-to-package-name.ts:17-45).

## Git integration today
- `bit git set-merge-driver` / `merge-bitmaps` (3-way JSON merge of .bitmap). No git hooks.
- `bit ci verify|pr|merge|sync` — sync maps lanes <-> branches using committed .bitmap as state.

## Status
- Full: status.main.runtime.ts:83-200; modified = Version.calculateHash() of fs-built Version vs model (consumer.ts:306-406),
  includes deps/config/env changes.
- Fast: mini-status — compare sha1(file contents) vs Version.files[].file refs (workspace.ts:774-795).
- Rust fast path: git index stat-cache -> changed paths -> components; rehash only those; re-detect deps only on change;
  non-empty .bitmap `config` => modified; byte-exact Version.id().
