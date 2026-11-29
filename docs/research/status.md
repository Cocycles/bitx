# Legacy `bit status` — exact semantics

Source: [teambit/bit](https://github.com/teambit/bit), scopes/component/status/status.main.runtime.ts (`status()`), traced by reading code.

## Inputs
- Workspace comps = .bitmap entries `!removed && isAvailableOnCurrentLane` (bit-map.ts:537).
- Model comps = `scope.listIncludeRemoteHead(currentLane)` → every model comp gets populateLocalAndRemoteHeads.
- Sorting: `a.toString().localeCompare(b.toString())` (full id incl. version).
- Upstream bug: invalidComponents filter uses `c.error` (should be `c.err`) → import-pending comps also appear in invalid.

## Staged (listExportPendingComponents)
All model comps. In bitmap → isLocallyChanged(lane, wsId): diverge(source = bitmap version on main (detached head) else local head, target = lane ? calculatedRemoteHeadWhenOnLane : remoteHead).sourceAhead.
Not in bitmap → on lane & comp in lane/updateDependents ? isLocallyChanged(lane) : `state.versions` has local entries.
updateDependents ids → "pending update-dependents" instead of staged. Versions shown = getLocalTagsOrHashes with lean-lane filter, oldest first.

## Auto-tag pending (workspace.ts:425, auto-tag.ts)
Seeds = modified() only. Graph over workspace-LOADED comps: deps + devDeps + peerDeps + extensionDependencies, edges only to loaded comps,
skip edges whose version came from config (`deps set`). C is pending if a transitive dep (preorder) is a seed and C isn't a seed
(semver gte check ~always true). Exclude new and localOnly from output.

## Merge pending (merging.main.runtime.ts:854)
Ids = available incl. removed; skip no-model / unmerged. diverge(source = onLane ? laneHeadLocal : head, target = laneId ? laneHeadRemote : remoteHead) (no detached-head).
Diverged = both sides have uncommon snaps.

## Outdated (components-list.ts:63)
Skip: no model, new, unmerged, merge-pending, on lane & not in lane.components.
latestLocally = tagOrHash(laneHeadLocal || head). headIncludeRemote: remote = laneHeadRemote || remoteHead; none → latestLocally;
no local head → remote; on lane w/o laneHeadRemote → latestLocally; else diverge (cached; source may be bitmap version on main) targetAhead ? remote : latestLocally.
Outdated if headIncludeRemote != latestLocally OR isLatestGreaterThan(bitmapVersion) (both tags → semver.gt; equal → false; else ref compare).
Output headVersion = headIncludeRemote, latestVersion = max semver tag.

## Filters
softTagged: all bitmap entries with nextVersion. snappedOnMain: on main only; available, non-unmerged, non-localOnly, head exists and isn't a tag → id@head.

## Soft-removed
Locally: bitmap config `teambit.component/remove` (not "-") with `.removed` truthy, available. Remotely: merged extensions `teambit.component/remove.config.removed` (from Version/variants); exclude unmerged.

## Unavailable on main / during merge
Unavailable: main only; all bitmap ids minus available, minus locally removed(available); keep ids whose model has `head`.
During merge: every entry in `<scope>/unmerged.json` (no filtering).

## Invalid
Load errors: MainFileRemoved (bitmap mainFile not in rescanned files), ComponentNotFoundInPath (dir missing), ComponentOutOfSync,
ComponentsPendingImport (scope set, Version missing, no model), IgnoredDirectory. Removed entry w/o model → invalid.
Diverge errors (NoCommonSnap, VersionNotFoundOnFS, missing local head) → invalid. TargetHeadNotFound/LocalHeadNotFound crash status.

## Modified (consumer.ts:306-406, Version.id() version.ts:323-372)
Short-circuits: no model head → not modified; removed → not modified. Compare against Version at the BITMAP version.
Hash keys (pickBy; empty arrays/objects omitted for dev/ext/devPkg/peerPkg/overrides/extensions):
- mainFile: bitmap mainFile (linux).
- files: set (relativePath, sha1(LF-normalized content)); name/test copied from model.
- log, bindingPrefix: copied from model (always equal).
- dependencies/devDependencies: `scope/name@ver` sorted; fs dep without version takes model's.
  Version resolution: config pin → force policy → bitmap version → lane.updateDependents → dep package.json if in ws policy →
  merge-config → package.json if in auto-detect overrides → model Version's dep version → node_modules package.json.
- extensionDependencies: non-core extension ids with versions (env included).
- package deps {name: range}: detected; version = model's if not in ws policy `dependencies`; dev by test files; @types/X added to dev for TS imports;
  then: overrides ignore, dev∩regular removed, model peers, component package.json, ws policy (peer moves / version replaces),
  @teambit/legacy→peer, auto-detect overrides (force:false env/variants/config, only for detected pkgs; "-" removes), env self-peers,
  force:true adds, comp deps removed from packages.
- overrides: force:true entries of merged policy (env + env self + slots + dependency-resolver config policy).
- extensions: [{id, config}] sorted, config without __specific, empty-config dropped, "-" → {}; DATA NOT COMPARED.
  Config merge priority (first wins per key): bitmap config → merge-config/unmerged mergedConfig → component.json →
  model __specific → variants (byRootDirAndName) → model non-specific. "-" anywhere removes; first env only; self-ref removed.

## Issues
Load: MissingPackagesDependenciesOnFs, MissingDependenciesOnFs, UntrackedDependencies, RelativeComponentsAuthored, ImportNonMainFiles,
SelfReference, ImportFromDirectory(non-blocker), ParseErrors, ResolveErrors, MissingManuallyConfiguredPackages, LegacyInsideHarmony,
MultipleEnvs, MergeConfigHasConflict, LoadFailures(nb), MissingLinksFromNodeModulesToSrc(nb).
Slots: DuplicateComponentAndPackage, PinnedDependencies(nb), RemovedDependencies/RemovedEnv, DeprecatedDependencies(nb),
CircularDependencies, NonLoadedEnv/ExternalEnvWithoutVersion, MissingDists(nb). Ignorable via teambit.component/issues.ignoreIssues.

## Text format (status-formatter.ts)
item = "   " + sym + " " + text; sym: › (dim), ⚠ yellow, ✖ red. section = bold "<title> (<n>)" \n dim "  <desc>" \n items; sections joined "\n\n".
Order: pending updates, pending merge, [lanes sections], components in merge state, local-only, new, modified, snapped (tag pending), staged,
pending update-dependents, soft-tagged, unavailable on main, pending auto-tag, with issues, invalid, soft-removed locally, deleted on remote.
Staged row: " - versions: …". Outdated row: "<id> current: <bitmapVer> head: <head>[ latest: <latest>]". Merge row: "<id> local and remote have diverged and have X and Y uncommon snaps respectively".
Empty: "✔ nothing to tag or export (use "bit create <template> <component>" to generate a new component)". Lane footer: "current lane <id>".
Auto-tag / update-dependents collapse to "scope (n) · …  — use --expand to list" unless --expand.
