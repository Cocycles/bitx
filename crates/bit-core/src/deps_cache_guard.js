// bitx's guard on Bit's dependencies cache, appended to every script that loads Bit's runtime on a workspace (bitx run,
// env get, the build pipeline host, the env data probes): guardDependenciesCache(<bit package dir>) before loadBit.
/**
 * Bit's dependencies cache (`.bit/cache/components/deps`) is kept per workspace, not per Bit version: any Bit that
 * loads the workspace writes it, splitting each component's imports between its own core aspects and component
 * dependencies. Another version's core aspects differ: Bit 2.3 (bvm's, run in the workspace by an IDE) no longer has
 * teambit.dependencies/yarn, so it recorded an aspect's `@teambit/yarn` import as a component dependency, at the
 * version bitx's runtime links. Bit trusts an entry until a component file or node_modules changes. So the next `bitx
 * run` put yarn and its own dependencies in the app's aspects graph (8 aspects became 76). It loaded
 * @teambit/dependency-resolver from the workspace and required its *.main.runtime.spec.js ("describe is not
 * defined"). That load gave the core aspect a versioned id, so linking core aspects into the aspect capsules failed
 * ("unable to find component@1.0.1241"). Only `bitx install` fixed it, because it changes node_modules.
 * An entry that doesn't match this runtime's core aspects is recomputed, and Bit writes it again. That is an entry
 * listing one of them (its package) as a component dependency, or one naming a core aspect this runtime doesn't have.
 * An entry for a core aspect itself is kept: Bit records its dependencies on the other core aspects as components (in
 * Bit's own workspace).
 */
function guardDependenciesCache(bitDir) {
  const path = require('path');
  const Module = require('module');
  let core;
  const coreIds = () => {
    if (core === undefined) {
      try {
        const ids = require(path.join(bitDir, 'dist', 'manifests.js')).getAllCoreAspectsIds();
        core = Array.isArray(ids) && ids.length ? new Set(ids) : null;
      } catch {
        core = null;
      }
    }
    return core;
  };
  const stale = (idStr, data) => {
    const ids = coreIds();
    if (!ids || ids.has(String(idStr).split('@')[0])) return false;
    let deps;
    try { deps = JSON.parse(data); } catch { return false; }
    const all = (deps && deps.allDependencies) || {};
    // (a core aspect's package, `@teambit/<name>`: an old component of the same id published under another package
    // name, `@teambit/scope.objects` for teambit.scope/objects, is a component dependency)
    const coreAsComponent = ['dependencies', 'devDependencies', 'peerDependencies'].some((kind) =>
      (all[kind] || []).some(
        (d) => d && d.id && ids.has(`${d.id.scope}/${d.id.name}`) && (!d.packageName || d.packageName === `@teambit/${String(d.id.name).split('/').join('.')}`)
      )
    );
    const unknownCore = ((deps && deps.coreAspects) || []).some((id) => !ids.has(String(id).split('@')[0]));
    return coreAsComponent || unknownCore;
  };
  const guarded = new WeakSet();
  const guard = (mod) => {
    const proto = mod && mod.FsCache && mod.FsCache.prototype;
    if (!proto || guarded.has(proto) || typeof proto.getDependenciesDataFromCache !== 'function') return;
    guarded.add(proto);
    const get = proto.getDependenciesDataFromCache;
    proto.getDependenciesDataFromCache = async function (idStr) {
      const cached = await get.call(this, idStr);
      return cached && stale(idStr, cached.data) ? null : cached;
    };
  };
  const load = Module._load;
  Module._load = function (request) {
    const exported = load.apply(this, arguments);
    if (request === '@teambit/workspace.modules.fs-cache') guard(exported);
    return exported;
  };
}

/**
 * The env data probes, offline (bitx found the registries unreachable: BITX_PROBE_OFFLINE=1): a capsule Bit would
 * have to install - an env (or its dependency, or an env it composes) loaded from a scope capsule that isn't there
 * yet, or never got its packages - is refused, named, instead: offline that install never ends (the probe waited, at
 * 0% CPU). Capsules already installed (Bit's isolator skips them: their package.json is there) load as always, so an
 * env whose capsules were built before loads offline too. The refusal is an error inside Bit's own loading of the
 * aspects (it reports it as the env not loading), for the env that needs the install only; bitx then sees that env
 * as unavailable, never as an answer.
 */
function refuseScopeCapsulesOffline(bitDir) {
  if (process.env.BITX_PROBE_OFFLINE !== '1') return;
  try {
    const m = require(require.resolve('@teambit/isolator/dist/isolator.main.runtime.js', { paths: [bitDir] }));
    const Isolator = m.IsolatorMain || m.default;
    const original = Isolator && Isolator.prototype.installInCapsules;
    if (typeof original !== 'function') return;
    // (called with the capsules that need their packages - nested installs: one at a time; otherwise the whole list,
    // installed ones too: those without node_modules are the ones that need the registry)
    Isolator.prototype.installInCapsules = async function (capsulesDir, capsuleList, ...rest) {
      const fs = require('fs');
      const path = require('path');
      const all = Array.from(capsuleList || []);
      const installed = (c) => Boolean(c && c.path && fs.existsSync(path.join(c.path, 'node_modules')));
      const missing = all.filter((c) => !installed(c));
      if (all.length) {
        const named = (missing.length ? missing : all).map((c) => (c && c.component && c.component.id ? c.component.id.toString() : String((c && c.path) || '')));
        // the isolator wrote their package.json before asking for the install: removed, so the next run (online)
        // doesn't take them for installed capsules and fail requiring them
        for (const c of missing) {
          try { fs.rmSync(path.join(c.path, 'package.json'), { force: true }); } catch {}
        }
        const why = `offline: ${named.join(', ')} would be loaded from a scope capsule not installed yet, which installs its packages from the registry`;
        (global.__bitxOfflineRefusals = global.__bitxOfflineRefusals || []).push(why);
        throw new Error(why);
      }
      return original.call(this, capsulesDir, capsuleList, ...rest);
    };
  } catch {}
}
