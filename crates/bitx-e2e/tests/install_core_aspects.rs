//! A workspace authoring a core aspect - Bit's own repository, whose components are the core aspects (their packages
//! `@teambit/<name>` through a variant) - gets its own component at that package, never Bit's runtime's copy linked over
//! it. Legacy skips linking a core aspect the workspace has (DependencyLinker.linkNonExistingCoreAspects), and Bit's
//! repository turns the linking off altogether (`linkCoreAspects: false`; isBitRepoWorkspace when Bit runs from it).
//! The other core aspects still come from the runtime: the envs require them.

use crate::common;

use common::*;
use std::fs;

/// The workspace with `teambit.pipelines/builder`, published as `@teambit/builder` (Bit's repository's variant), on
/// a core env running on Bit's framework (so the install links the runtime's core aspects) with no packages of its
/// own to install: the case runs offline.
fn authoring_builder() -> Helper {
    let h = Helper::new_with_scope("teambit.pipelines");
    h.write(
        "builder/index.ts",
        "export const builder = 'the workspace\\'s own';\n",
    );
    h.bit("add builder");
    // (workspace.jsonc has comments: the variant goes in before its closing brace)
    let ws = h.read("workspace.jsonc");
    let end = ws.rfind('}').unwrap();
    let variant =
        json!({ "*": { "teambit.pkg/pkg": { "packageJson": { "name": "@teambit/{name}" } } } });
    h.write(
        "workspace.jsonc",
        &format!(
            "{},\n  \"teambit.workspace/variants\": {variant}\n}}\n",
            ws[..end].trim_end()
        ),
    );
    h.bit("env set builder teambit.harmony/empty-env");
    h
}

/// node_modules/@teambit/builder is the component's own package: a directory (not a link), its package.json the
/// generated one, its index.ts the component's file.
fn assert_own_package(h: &Helper) {
    let at = h.path("node_modules/@teambit/builder");
    let meta = fs::symlink_metadata(&at).unwrap_or_else(|e| panic!("{}: {e}", at.display()));
    assert!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "a link over the workspace's own: {:?}",
        fs::read_link(&at)
    );
    let pj: Value =
        serde_json::from_str(&fs::read_to_string(at.join("package.json")).unwrap()).unwrap();
    assert_eq!(pj["componentId"]["scope"], "teambit.pipelines", "{pj}");
    assert_eq!(pj["componentId"]["name"], "builder", "{pj}");
    assert!(fs::read_to_string(at.join("index.ts"))
        .unwrap()
        .contains("own"));
}

#[test]
fn install_keeps_the_workspace_component_at_a_core_aspect_package() {
    let h = authoring_builder();
    h.bit("install");
    assert_own_package(&h);
    // the runtime's other core aspects are linked, for the envs that require them
    let component = h.path("node_modules/@teambit/component");
    assert!(
        fs::symlink_metadata(&component).is_ok_and(|m| m.file_type().is_symlink()),
        "{} isn't linked",
        component.display()
    );
}

/// A link a global Bit left at the component's package (legacy's `bit link` into ~/.bvm): replaced by the component's
/// own package, and nothing written through it into that installation.
#[test]
fn install_replaces_a_global_bit_link_over_the_workspace_component() {
    let h = authoring_builder();
    let global = h
        .root
        .join("home/.bvm/links/bit/node_modules/@teambit/builder");
    fs::create_dir_all(&global).unwrap();
    fs::write(
        global.join("package.json"),
        "{\"name\":\"@teambit/builder\",\"version\":\"2.2.164\"}\n",
    )
    .unwrap();
    fs::create_dir_all(h.path("node_modules/@teambit")).unwrap();
    symlink(&global, h.path("node_modules/@teambit/builder")).unwrap();
    h.bit("install");
    assert_own_package(&h);
    h.bit("link");
    assert_own_package(&h);
    let left: Vec<String> = fs::read_dir(&global)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(left, ["package.json"], "written into the global Bit's copy");
}

/// A component declaring Bit's own `@teambit/legacy` (Bit's repository's teambit.harmony/bit records 2.1.0 in its
/// config) doesn't get it resolved or installed: legacy drops it from every component's manifest
/// (WorkspaceManifestFactory) and overrides it to "-" (removedCoreDependencyOverrides); the runtime's is linked.
#[test]
fn install_never_resolves_bits_own_legacy_package() {
    let h = authoring_builder();
    h.bit("deps set builder @teambit/legacy@2.1.0");
    h.bit("install");
    let lock = fs::read_to_string(h.path("bit.lock")).unwrap_or_default();
    assert!(!lock.contains("@teambit/legacy@"), "{lock}");
    let legacy = fs::read_link(h.path("node_modules/@teambit/legacy"))
        .unwrap_or_else(|e| panic!("node_modules/@teambit/legacy isn't the runtime's link: {e}"));
    assert!(
        legacy
            .to_string_lossy()
            .replace('\\', "/")
            .contains("/.bitx/runtime/"),
        "{}",
        legacy.display()
    );
}
