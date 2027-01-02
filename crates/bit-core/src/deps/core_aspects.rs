//! Package names of Bit's core aspects (scopes/harmony/bit/manifests.ts). Imports of these are never
//! dependencies: Bit provides them (auto-detect-deps.ts processCoreAspects).

pub const CORE_ASPECT_PACKAGES: &[&str] = &[
    "@teambit/api-reference",
    "@teambit/api-server",
    "@teambit/application",
    "@teambit/aspect",
    "@teambit/aspect-loader",
    "@teambit/babel",
    "@teambit/bit",
    "@teambit/builder",
    "@teambit/bundler",
    "@teambit/cache",
    "@teambit/changelog",
    "@teambit/checkout",
    "@teambit/ci",
    "@teambit/clear-cache",
    "@teambit/cli",
    "@teambit/cli-mcp-server",
    "@teambit/cloud",
    "@teambit/code",
    "@teambit/command-bar",
    "@teambit/community",
    "@teambit/compiler",
    "@teambit/component",
    "@teambit/component-compare",
    "@teambit/component-log",
    "@teambit/component-sizer",
    "@teambit/component-tree",
    "@teambit/component-writer",
    "@teambit/compositions",
    "@teambit/config",
    "@teambit/config-merger",
    "@teambit/config-store",
    "@teambit/dependencies",
    "@teambit/dependency-resolver",
    "@teambit/deprecation",
    "@teambit/dev-files",
    "@teambit/diagnostic",
    "@teambit/docs",
    "@teambit/doctor",
    "@teambit/eject",
    "@teambit/empty-env",
    "@teambit/env",
    "@teambit/envs",
    "@teambit/eslint",
    "@teambit/export",
    "@teambit/express",
    "@teambit/forking",
    "@teambit/formatter",
    "@teambit/generator",
    "@teambit/git",
    "@teambit/global-config",
    "@teambit/graph",
    "@teambit/graphql",
    "@teambit/harmony-ui-app",
    "@teambit/host-initializer",
    "@teambit/importer",
    "@teambit/insights",
    "@teambit/install",
    "@teambit/internalize",
    "@teambit/ipc-events",
    "@teambit/isolator",
    "@teambit/issues",
    "@teambit/jest",
    "@teambit/lanes",
    "@teambit/linter",
    "@teambit/lister",
    "@teambit/logger",
    "@teambit/mdx",
    "@teambit/merge-lanes",
    "@teambit/merging",
    "@teambit/mocha",
    "@teambit/mover",
    "@teambit/multi-compiler",
    "@teambit/multi-tester",
    "@teambit/new-component-helper",
    "@teambit/node",
    "@teambit/notifications",
    "@teambit/objects",
    "@teambit/panels",
    "@teambit/pkg",
    "@teambit/pnpm",
    "@teambit/prettier",
    "@teambit/preview",
    "@teambit/pubsub",
    "@teambit/react",
    "@teambit/react-router",
    "@teambit/readme",
    "@teambit/refactoring",
    "@teambit/remove",
    "@teambit/renaming",
    "@teambit/ripple",
    "@teambit/schema",
    "@teambit/scope",
    "@teambit/scripts",
    "@teambit/sidebar",
    "@teambit/snapping",
    "@teambit/stash",
    "@teambit/status",
    "@teambit/tester",
    "@teambit/tracker",
    "@teambit/typescript",
    "@teambit/ui",
    "@teambit/user-agent",
    "@teambit/validator",
    "@teambit/variants",
    "@teambit/version-history",
    "@teambit/vue-aspect",
    "@teambit/watcher",
    "@teambit/webpack",
    "@teambit/worker",
    "@teambit/workspace",
    "@teambit/workspace-config-files",
    "@teambit/workspace-root",
    "@teambit/workspace-starter",
    "@teambit/yarn",
];

/// The ids of Bit's core aspects (`getCoreAspectIds`: the manifests' aspect ids plus the reserved
/// teambit.harmony/bit and teambit.harmony/config). An id isn't always its package's name: the
/// `@teambit/clear-cache` aspect is teambit.bit/clear-cache.
pub const CORE_ASPECT_IDS: &[&str] = &[
    "teambit.api-reference/api-reference",
    "teambit.bit/clear-cache",
    "teambit.cloud/cloud",
    "teambit.cloud/ripple",
    "teambit.community/community",
    "teambit.compilation/babel",
    "teambit.compilation/bundler",
    "teambit.compilation/compiler",
    "teambit.compilation/multi-compiler",
    "teambit.component/changelog",
    "teambit.component/checkout",
    "teambit.component/code",
    "teambit.component/component",
    "teambit.component/component-compare",
    "teambit.component/component-log",
    "teambit.component/component-sizer",
    "teambit.component/component-tree",
    "teambit.component/component-writer",
    "teambit.component/deprecation",
    "teambit.component/dev-files",
    "teambit.component/forking",
    "teambit.component/graph",
    "teambit.component/internalize",
    "teambit.component/isolator",
    "teambit.component/issues",
    "teambit.component/lister",
    "teambit.component/merging",
    "teambit.component/mover",
    "teambit.component/new-component-helper",
    "teambit.component/refactoring",
    "teambit.component/remove",
    "teambit.component/renaming",
    "teambit.component/snapping",
    "teambit.component/stash",
    "teambit.component/status",
    "teambit.component/tracker",
    "teambit.compositions/compositions",
    "teambit.defender/eslint",
    "teambit.defender/formatter",
    "teambit.defender/jest",
    "teambit.defender/linter",
    "teambit.defender/mocha",
    "teambit.defender/multi-tester",
    "teambit.defender/prettier",
    "teambit.defender/tester",
    "teambit.defender/validator",
    "teambit.dependencies/dependencies",
    "teambit.dependencies/dependency-resolver",
    "teambit.dependencies/pnpm",
    "teambit.dependencies/yarn",
    "teambit.docs/docs",
    "teambit.envs/env",
    "teambit.envs/envs",
    "teambit.explorer/command-bar",
    "teambit.explorer/insights",
    "teambit.generator/generator",
    "teambit.generator/workspace-starter",
    "teambit.git/ci",
    "teambit.git/git",
    "teambit.harmony/api-server",
    "teambit.harmony/application",
    "teambit.harmony/aspect",
    "teambit.harmony/aspect-loader",
    "teambit.harmony/bit",
    "teambit.harmony/cache",
    "teambit.harmony/cli",
    "teambit.harmony/config",
    "teambit.harmony/config-store",
    "teambit.harmony/diagnostic",
    "teambit.harmony/doctor",
    "teambit.harmony/empty-env",
    "teambit.harmony/express",
    "teambit.harmony/global-config",
    "teambit.harmony/graphql",
    "teambit.harmony/host-initializer",
    "teambit.harmony/ipc-events",
    "teambit.harmony/logger",
    "teambit.harmony/node",
    "teambit.harmony/pubsub",
    "teambit.harmony/worker",
    "teambit.lanes/lanes",
    "teambit.lanes/merge-lanes",
    "teambit.mcp/cli-mcp-server",
    "teambit.mdx/mdx",
    "teambit.mdx/readme",
    "teambit.pipelines/builder",
    "teambit.pkg/pkg",
    "teambit.preview/preview",
    "teambit.react/react",
    "teambit.scope/export",
    "teambit.scope/importer",
    "teambit.scope/objects",
    "teambit.scope/scope",
    "teambit.scope/version-history",
    "teambit.semantics/schema",
    "teambit.typescript/typescript",
    "teambit.ui-foundation/harmony-ui-app",
    "teambit.ui-foundation/notifications",
    "teambit.ui-foundation/panels",
    "teambit.ui-foundation/react-router",
    "teambit.ui-foundation/sidebar",
    "teambit.ui-foundation/ui",
    "teambit.ui-foundation/user-agent",
    "teambit.vue/vue-aspect",
    "teambit.webpack/webpack",
    "teambit.workspace/config-merger",
    "teambit.workspace/eject",
    "teambit.workspace/install",
    "teambit.workspace/scripts",
    "teambit.workspace/variants",
    "teambit.workspace/watcher",
    "teambit.workspace/workspace",
    "teambit.workspace/workspace-config-files",
    "teambit.workspace/workspace-root",
];

pub fn is_core_aspect_id(id: &str) -> bool {
    CORE_ASPECT_IDS.binary_search(&id.split('@').next().unwrap_or(id)).is_ok()
}

pub fn is_core_aspect_package(name: &str) -> bool {
    CORE_ASPECT_PACKAGES.binary_search(&name).is_ok()
}

pub const ENVS_ASPECT: &str = "teambit.envs/envs";
pub const DEP_RESOLVER_ASPECT: &str = "teambit.dependencies/dependency-resolver";
pub const DEV_FILES_ASPECT: &str = "teambit.component/dev-files";

pub(crate) const WORKSPACE_ROOT_ASPECT: &str = "teambit.workspace/workspace-root";

/// The env of a workspace-root component no env was configured for (legacy WORKSPACE_ROOT_ENV).
pub const WORKSPACE_ROOT_ENV: &str = "teambit.harmony/empty-env";

/// `EnvsMain.getCoreEnvsIds()`: envs that ship with Bit and are never installed as packages.
pub const CORE_ENVS: &[&str] = &[
    "teambit.harmony/aspect",
    "teambit.react/react",
    "teambit.harmony/node",
    "teambit.react/react-native",
    "teambit.html/html",
    "teambit.mdx/mdx",
    "teambit.envs/env",
    "teambit.mdx/readme",
    "teambit.harmony/bit-custom-aspect",
    "teambit.harmony/empty-env",
];

/// Bit's empty env (2.2.164 on): no compiler, tester, preview nor dependency policy - bitx's env crates are on it.
pub const EMPTY_ENV: &str = "teambit.harmony/empty-env";

pub fn is_core_env(id: &str) -> bool {
    let bare = id.split('@').next().unwrap_or(id);
    CORE_ENVS.contains(&bare) || is_bitx_env(bare)
}

/// The scope of the envs built into bitx (Python, Java, Rust): `cocycles.envs/<lang>`. Recorded on every version of
/// such a component, so permanent: one constant. Not on Bit Cloud yet - `bitx export` refuses their components until
/// it is (see `export::bitx_env_guard`).
pub const BITX_ENVS_SCOPE: &str = "cocycles.envs";

/// Whether `id` is one of bitx's built-in envs (`cocycles.envs/python`): built in, never loaded as a package.
pub fn is_bitx_env(id: &str) -> bool {
    id.split('@').next().unwrap_or(id).strip_prefix(BITX_ENVS_SCOPE).is_some_and(|r| r.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sorted_for_binary_search() {
        assert!(CORE_ASPECT_PACKAGES.windows(2).all(|w| w[0] < w[1]));
        assert!(CORE_ASPECT_IDS.windows(2).all(|w| w[0] < w[1]));
        assert!(is_core_aspect_id("teambit.bit/clear-cache"));
        assert!(!is_core_aspect_id("teambit.workspace/clear-cache"));
        assert!(!is_core_aspect_id("teambit.legacy/logger"));
        assert!(is_core_aspect_id("teambit.harmony/logger@1.0.0"));
    }
}
