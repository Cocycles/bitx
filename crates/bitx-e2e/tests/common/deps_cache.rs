//! A stand-in for Bit's runtime that reads Bit's dependencies cache (`.bit/cache/components/deps`) the way Bit's
//! component loader does, for the cases checking that bitx's hosts recompute what another Bit version wrote there
//! (`deps_cache_guard.js`): entries listing one of the runtime's core aspects as a component dependency (Bit 2.3,
//! without teambit.dependencies/yarn among its core aspects, recorded `@teambit/yarn` so), and entries naming a core
//! aspect the runtime doesn't have.

use super::{json, Helper, Value};

/// The workspace's `@teambit/bit` is the stand-in: `loadBit` asks its cache for each entry, writes what it got to
/// `deps-cache.json` in the workspace and exits. The cache has the entries [`assert_deps_cache_guarded`] expects.
pub fn deps_cache_stand_in(h: &Helper) {
    h.write(
        "node_modules/@teambit/bit/package.json",
        &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string(),
    );
    h.write(
        "node_modules/@teambit/bit/dist/manifests.js",
        "exports.getAllCoreAspectsIds = () => ['teambit.dependencies/dependency-resolver', 'teambit.dependencies/yarn', 'teambit.harmony/aspect-loader', 'teambit.scope/objects', 'teambit.harmony/bit'];\n",
    );
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  require('./manifests');
  const { FsCache } = require('@teambit/workspace.modules.fs-cache');
  const cache = new FsCache(ws);
  const seen = {};
  for (const id of ['acme.x/app', 'acme.x/lib', 'acme.x/newer', 'acme.x/old-objects', 'teambit.harmony/aspect-loader@1.0.5']) {
    seen[id] = (await cache.getDependenciesDataFromCache(id)) ? 'from the cache' : 'recomputed';
  }
  fs.writeFileSync(path.join(ws, 'deps-cache.json'), JSON.stringify(seen));
  process.exit(0);
};
"#,
    );
    h.write(
        "node_modules/@teambit/workspace.modules.fs-cache/package.json",
        &json!({ "name": "@teambit/workspace.modules.fs-cache", "version": "1.0.0" }).to_string(),
    );
    h.write(
        "node_modules/@teambit/workspace.modules.fs-cache/index.js",
        r#"const fs = require('fs');
const path = require('path');
class FsCache {
  constructor(ws) { this.dir = path.join(ws, '.bit', 'cache', 'components', 'deps'); }
  async getDependenciesDataFromCache(id) {
    try { return { timestamp: 1, data: fs.readFileSync(path.join(this.dir, `${id.replace(/[/@]/g, '_')}.json`), 'utf8') }; } catch { return null; }
  }
}
exports.FsCache = FsCache;
"#,
    );
    let entry = |id: &str, deps: Value, core: Value| {
        let data = json!({ "allDependencies": { "dependencies": deps, "devDependencies": [], "peerDependencies": [] }, "coreAspects": core, "allPackagesDependencies": {}, "issues": [] });
        h.write(
            &format!(
                ".bit/cache/components/deps/{}.json",
                id.replace(['/', '@'], "_")
            ),
            &data.to_string(),
        );
    };
    let pkg = |scope: &str, name: &str, package: &str| json!({ "id": { "scope": scope, "name": name, "version": "1.0.5" }, "relativePaths": [], "packageName": package });
    let dep = |scope: &str, name: &str| {
        pkg(
            scope,
            name,
            &format!("@{}/{}", scope.split('.').next().unwrap(), name),
        )
    };
    // what the other Bit wrote: a core aspect (of this runtime) as a component dependency
    entry(
        "acme.x/app",
        json!([dep("acme.x", "lib"), dep("teambit.dependencies", "yarn")]),
        json!(["teambit.harmony/aspect-loader"]),
    );
    // as this runtime writes it: core aspects apart
    entry(
        "acme.x/lib",
        json!([dep("acme.x", "other")]),
        json!(["teambit.dependencies/dependency-resolver"]),
    );
    // a core aspect of another Bit only
    entry(
        "acme.x/newer",
        json!([]),
        json!(["teambit.harmony/not-core-here"]),
    );
    // an old component with a core aspect's id, published under another package name, is a component dependency
    entry(
        "acme.x/old-objects",
        json!([pkg("teambit.scope", "objects", "@teambit/scope.objects")]),
        json!([]),
    );
    // a core aspect's own entry has the other core aspects as components (Bit's own workspace)
    entry(
        "teambit.harmony/aspect-loader@1.0.5",
        json!([dep("teambit.dependencies", "dependency-resolver")]),
        json!([]),
    );
}

/// What the stand-in runtime got from its cache: the entries another Bit wrote recomputed, the others kept.
pub fn assert_deps_cache_guarded(h: &Helper) {
    let seen: Value =
        serde_json::from_str(&h.read("deps-cache.json")).expect("the stand-in runtime didn't run");
    assert_eq!(
        seen,
        json!({
            "acme.x/app": "recomputed",
            "acme.x/lib": "from the cache",
            "acme.x/newer": "recomputed",
            "acme.x/old-objects": "from the cache",
            "teambit.harmony/aspect-loader@1.0.5": "from the cache",
        })
    );
}
