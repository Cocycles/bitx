//! `bit use` (e2e/harmony/use.e2e.ts): using a new (unexported) workspace aspect. Asserted on the exit code and the
//! aspect's entry in workspace.jsonc (legacy's `use` adds the aspect id as a root key). Also from legacy's source
//! (workspace-aspects-loader.ts `use`) and custom-aspects.e2e.ts "simple case of using an external aspect": an aspect
//! that isn't in the workspace is added with its version (here from a file:// remote, without the npm registry legacy's
//! case publishes to), and an id configured already fails (ExtensionAlreadyConfigured).
//!
//! Translation notes:
//! - `fixtures.createAspect('my-aspect')`: legacy's aspect fixture (index.ts, `<name>.aspect.ts`,
//!   `<name>.main.runtime.ts`) under `<scope>/<name>`, added with `bit add -i <name>`, its env set to
//!   `teambit.harmony/aspect`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// `fixtures.createAspect(name)` (e2e-fixtures-helper.ts).
fn create_aspect(h: &Helper, name: &str) {
    let pascal = "MyAspect";
    let dir = format!("{R}/{name}");
    h.write(&format!("{dir}/index.ts"), &format!("import {{ {pascal}Aspect }} from './{name}.aspect';\n\nexport type {{ {pascal}Main }} from './{name}.main.runtime';\nexport default {pascal}Aspect;\nexport {{ {pascal}Aspect }};\n"));
    h.write(&format!("{dir}/{name}.aspect.ts"), &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const {pascal}Aspect = Aspect.create({{\n  id: '{R}/{name}',\n}});\n"));
    h.write(
        &format!("{dir}/{name}.main.runtime.ts"),
        &format!("import {{ MainRuntime }} from '@teambit/cli';\nimport {{ {pascal}Aspect }} from './{name}.aspect';\n\nexport class {pascal}Main {{\n  static slots = [];\n  static dependencies = [];\n  static runtime = MainRuntime;\n  static async provider() {{\n    return new {pascal}Main();\n  }}\n}}\n\n{pascal}Aspect.addRuntime({pascal}Main);\n\nexport default {pascal}Main;\n"),
    );
    h.bit(&format!("add {dir} -i {name}"));
    h.bit(&format!("env set {name} teambit.harmony/aspect"));
}

/// bit use command › when the aspect is new › should not throw an error
#[test]
fn using_a_new_aspect_does_not_throw() {
    let h = Helper::with_remote(R);
    create_aspect(&h, "my-aspect");
    h.bit(&format!("use {R}/my-aspect"));
    assert!(
        h.read("workspace.jsonc")
            .contains(&format!("\"{R}/my-aspect\"")),
        "{}",
        h.read("workspace.jsonc")
    );
}

/// custom-aspects.e2e.ts › simple case of using an external aspect › bit use › should save the aspect in the
/// workspace.jsonc with a version (the aspect exported to the file:// remote; no package install involved)
#[test]
fn an_external_aspect_is_saved_with_its_version() {
    let h = Helper::with_remote(R);
    create_aspect(&h, "my-aspect");
    h.bit("install");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    let out = b.bit(&format!("use {R}/my-aspect"));
    assert!(
        out.contains(&format!(
            "features and extensions from \"{R}/my-aspect@0.0.1\" are now available"
        )),
        "{out}"
    );
    assert!(
        b.read("workspace.jsonc")
            .contains(&format!("\"{R}/my-aspect@0.0.1\": {{}}")),
        "{}",
        b.read("workspace.jsonc")
    );
}

/// legacy WorkspaceConfig.setExtension (overrideExisting: false): using an aspect configured already throws
/// ExtensionAlreadyConfigured.
#[test]
fn an_aspect_configured_already_fails() {
    let h = Helper::with_remote(R);
    create_aspect(&h, "my-aspect");
    h.bit(&format!("use {R}/my-aspect"));
    let out = h.fails(&format!("use {R}/my-aspect"));
    assert!(
        out.contains(&format!(
            "the extension {R}/my-aspect is already configured in the config file"
        )),
        "{out}"
    );
}
