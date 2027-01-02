// Legacy's update-dependencies and tag-from-scope, run with a released legacy Bit (BITX_LEGACY_BIT: its install
// directory, the one with node_modules/@teambit/bit). Both commands left the public Bit repo (#9654, #9658); this is
// their removed code (update-dependencies.main.runtime.ts, snapping's tagFromScope) on the SnappingMain/ScopeMain
// APIs they call, which legacy still ships - without the build: the Versions as legacy records them before it.
//   node legacy_from_scope.js update-dependencies <bare-scope> '<json>' [--tag] [--lane <id>]
//   node legacy_from_scope.js tag <bare-scope> '<json>' [<release type>]
//   node legacy_from_scope.js merge-lane <bare-scope> <from-lane> <to-lane> [--pattern <p>] [--no-squash] [--include-deps]
//     [--title <t>] [--push]: `_merge-lane`'s mergeFromScope (merge-lanes.main.runtime.ts before #9658) on MergeLanesMain.mergeLane,
//     `--push` its pushToScopes; prints its `--json` data (or `{ code: 1, error }`). LEGACY_TIMING=1: the load and the
//     command's times on stderr (`LEGACY-TIME load=<ms> run=<ms>`)
const path = require('path');
const BIT = path.join(process.env.BITX_LEGACY_BIT, 'node_modules/@teambit');
const req = (m) => require(path.join(BIT, m));

async function updateDependencies(harmony, data, flags) {
  const scope = harmony.get('teambit.scope/scope');
  const snapping = harmony.get('teambit.component/snapping');
  const depResolver = harmony.get('teambit.dependencies/dependency-resolver');
  const lanes = harmony.get('teambit.lanes/lanes');
  const { ComponentID } = req('component-id');
  const { LaneId } = req('lane-id');
  const { getValidVersionOrReleaseType } = req('pkg.modules.semver-helper');
  const tag = flags.includes('--tag');
  const laneIdx = flags.indexOf('--lane');
  let laneObj;
  if (laneIdx >= 0) {
    const laneId = LaneId.parse(flags[laneIdx + 1]);
    laneObj = await lanes.importLaneObject(laneId);
    scope.legacyScope.setCurrentLaneId(laneId);
    scope.legacyScope.scopeImporter.shouldOnlyFetchFromCurrentLane = true;
  }
  const items = JSON.parse(data);
  const ids = items.map((i) => ComponentID.fromString(i.componentId));
  const depIds = items.flatMap((i) => i.dependencies.map((d) => ComponentID.fromString(d).changeVersion('latest')));
  await scope.import([...ids, ...depIds], { useCache: false, lane: laneObj, preferDependencyGraph: false, reason: 'seeders' });
  const updates = [];
  for (const item of items) {
    const component = await scope.load(ComponentID.fromString(item.componentId));
    const dependencies = await Promise.all(
      item.dependencies.map(async (d) => {
        const compId = ComponentID.fromString(d);
        const fromLane = laneObj && laneObj.getCompHeadIncludeUpdateDependents(compId);
        if (fromLane) return compId.changeVersion(fromLane.toString());
        return snapping.getCompIdWithExactVersionAccordingToSemver(compId);
      })
    );
    updates.push({ ...item, component, dependencies });
  }
  for (const u of updates) {
    const legacyComp = u.component.state._consumer;
    const modelComponent = await scope.legacyScope.getModelComponent(legacyComp.id);
    if (tag) {
      const { releaseType, exactVersion } = getValidVersionOrReleaseType(u.versionToTag || 'patch');
      legacyComp.setNewVersion(modelComponent.getVersionToAdd(releaseType, exactVersion));
    } else legacyComp.setNewVersion(u.versionToSnap);
  }
  const components = updates.map((u) => u.component);
  const currentBitIds = components.map((c) => c.id);
  for (const { component, dependencies } of updates) {
    await snapping.updateDependenciesVersionsOfComponent(component, dependencies, currentBitIds);
    const list = await depResolver.extractDepsFromLegacy(component);
    const ext = component.state._consumer.extensions.findExtension('teambit.dependencies/dependency-resolver');
    Object.assign(ext.data, { dependencies: list.serialize() });
  }
  const legacyComponents = components.map((c) => c.state._consumer);
  legacyComponents.forEach((c) => {
    c.log = { username: 'ci', email: 'ci@bit.dev', message: 'update-dependencies', date: Date.now().toString() };
  });
  await snapping._addFlattenedDependenciesToComponents(legacyComponents);
  await Promise.all(legacyComponents.map((c) => scope.legacyScope.loadDependenciesGraphForComponent(c)));
  components.forEach((c) => snapping.setBuildStatus(c, 'pending'));
  const out = [];
  for (const c of legacyComponents) {
    const { version } = await snapping._addCompFromScopeToObjects(c, laneObj);
    out.push({ id: c.id.toStringWithoutVersion(), version: c.version, hash: version.hash().toString() });
  }
  await scope.legacyScope.objects.persist();
  return out;
}

async function tagFromScope(harmony, data, release) {
  const scope = harmony.get('teambit.scope/scope');
  const snapping = harmony.get('teambit.component/snapping');
  const { ComponentIdList } = req('component-id');
  const tagDataPerComp = await Promise.all(
    JSON.parse(data).map(async (t) => ({
      componentId: await scope.resolveComponentId(t.componentId),
      dependencies: t.dependencies ? await scope.resolveMultipleComponentIds(t.dependencies) : [],
      versionToTag: t.versionToTag || release || 'patch',
      prereleaseId: t.prereleaseId,
      message: t.message,
    }))
  );
  const componentIds = ComponentIdList.fromArray(tagDataPerComp.map((t) => t.componentId));
  await scope.import(componentIds, { reason: 'of the seeders to tag' });
  const deps = tagDataPerComp.flatMap((t) => t.dependencies).map((d) => d.changeVersion('latest'));
  await scope.import(deps, { useCache: false, reason: 'dependencies' });
  for (const t of tagDataPerComp) {
    const filtered = t.dependencies.filter((d) => !componentIds.hasWithoutVersion(d));
    t.dependencies = await Promise.all(filtered.map((d) => snapping.getCompIdWithExactVersionAccordingToSemver(d)));
  }
  const components = await scope.getMany(componentIds);
  for (const comp of components) {
    const t = tagDataPerComp.find((x) => x.componentId.isEqual(comp.id, { ignoreVersion: true }));
    if (t.dependencies.length) await snapping.updateDependenciesVersionsOfComponent(comp, t.dependencies, componentIds);
  }
  await scope.loadManyCompsAspects(components);
  const results = await snapping.makeVersion(componentIds, components, {
    tagDataPerComp,
    copyLogFromPreviousSnap: true,
    skipAutoTag: true,
    persist: true,
    build: false,
    message: '',
  });
  return results.taggedComponents.map((c) => ({ id: c.id.toStringWithoutVersion(), version: c.version }));
}

async function mergeLaneFromScope(harmony, fromLane, toLane, flags) {
  const mergeLanes = harmony.get('teambit.lanes/merge-lanes');
  const lanes = harmony.get('teambit.lanes/lanes');
  const scope = harmony.get('teambit.scope/scope');
  const { LaneId, DEFAULT_LANE } = req('lane-id');
  const { compIsAlreadyMergedMsg } = req('merging');
  const flag = (name) => {
    const i = flags.indexOf(name);
    return i >= 0 ? flags[i + 1] : undefined;
  };
  const options = {
    pattern: flag('--pattern'),
    noSquash: flags.includes('--no-squash'),
    includeDeps: flags.includes('--include-deps'),
    keepReadme: flags.includes('--keep-readme'),
    snapMessage: flag('--title'),
  };
  try {
    const fromLaneId = await lanes.parseLaneId(fromLane);
    const toLaneId = toLane === DEFAULT_LANE ? lanes.getDefaultLaneId() : LaneId.parse(toLane);
    Object.assign(options, {
      mergeStrategy: 'manual',
      excludeNonLaneComps: true,
      skipDependencyInstallation: true,
      shouldIncludeUpdateDependents: toLaneId.isDefault(),
      throwIfNotUpToDate: !fromLaneId.isDefault(),
      fetchCurrent: true,
    });
    scope.legacyScope.setCurrentLaneId(toLaneId);
    const { mergeResults, conflicts, mergedSuccessfullyIds } = await mergeLanes.mergeLane(fromLaneId, toLaneId, options);
    const { mergeSnapResults, failedComponents, mergeSnapError } = mergeResults;
    // --push: mergeFromScope's pushToScopes (exportOrigin lane-merge), not with conflicts or a failed merge snap
    let exportResult;
    if (flags.includes('--push') && !conflicts.length && !mergeSnapError) {
      const { ComponentIdList } = req('component-id');
      const shouldSquash = toLaneId.isDefault() && !options.noSquash;
      const laneToExport = toLaneId.isDefault() ? undefined : await lanes.loadLane(toLaneId);
      exportResult = await harmony.get('teambit.scope/export').pushToScopes({
        scope: scope.legacyScope,
        ids: ComponentIdList.fromArray(mergedSuccessfullyIds.map((id) => id.changeVersion(undefined))),
        laneObject: laneToExport,
        allVersions: false,
        exportHeadsOnly: shouldSquash || fromLaneId.isDefault(),
        filterOutExistingVersions: fromLaneId.isDefault(),
        throwForMissingArtifacts: !fromLaneId.isDefault(),
        exportOrigin: 'lane-merge',
      });
    }
    const exportedIds = exportResult?.exported.map((id) => id.toString()) || [];
    return {
      mergedNow: mergedSuccessfullyIds.map((id) => id.toString()),
      mergedPreviously: (failedComponents || []).filter((c) => c.unchangedMessage === compIsAlreadyMergedMsg).map((c) => c.id.toString()),
      exportResult: {
        ...exportResult,
        exported: exportedIds,
        updatedLocally: exportResult?.updatedLocally.map((id) => id.toString()),
        newIdsOnRemote: exportResult?.newIdsOnRemote.map((id) => id.toString()),
      },
      unmerged: (failedComponents || []).map((c) => ({ id: c.id.toString(), reason: c.unchangedMessage })),
      conflicts: conflicts.map(({ id, ...rest }) => ({ id: id.toString(), ...rest })),
      snappedIds: (mergeSnapResults?.snappedComponents || []).map((c) => c.id.toString()),
      autoSnappedIds: (mergeSnapResults?.autoSnappedResults || []).map((c) => c.component.id.toString()),
      exportedIds,
    };
  } catch (err) {
    return { code: 1, error: err.message };
  }
}

(async () => {
  const [mode, scopeDir, data, ...rest] = process.argv.slice(2);
  process.chdir(scopeDir);
  const t0 = Date.now();
  const harmony = await req('bit').loadBit(scopeDir);
  const t1 = Date.now();
  let out;
  if (mode === 'tag') out = await tagFromScope(harmony, data, rest[0]);
  else if (mode === 'merge-lane') out = await mergeLaneFromScope(harmony, data, rest[0], rest.slice(1));
  else out = await updateDependencies(harmony, data, rest);
  if (process.env.LEGACY_TIMING) console.error(`LEGACY-TIME load=${t1 - t0} run=${Date.now() - t1}`);
  console.log('LEGACY-RESULT ' + JSON.stringify(out));
  process.exit(0);
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
