//! Custom aspects (e2e/harmony/custom-aspects.e2e.ts): workspace aspects that depend on other aspects — external
//! ones installed as packages, ones used only as regular (non-aspect) deps, `bit use` of an external aspect, and an
//! aspect loaded from a bare scope whose dependencies pin different versions of the same aspect.
//!
//! Translation notes:
//! - Three of the four blocks run in legacy only with a local npm CI registry (`supportNpmCiRegistryTesting`): the
//!   aspects are published as `@ci/<scope>.<name>` packages and installed from it. The harness has one now
//!   (`common::npm_registry`); those cases stay ignored for what else they need (each label says), their setup
//!   stopping at `needs_registry`.
//! - "aspect with another aspect as regular dep" needs no registry: `populateExtensions(2, true)` and
//!   `createAspect('main-aspect')` are written inline; `bit use <aspect>` adds it to workspace.jsonc and
//!   `bit show main-aspect` loads the configured aspects, so their providers' `console.log`s are in its output.
//!   That output is what legacy asserts (which providers ran), so the cases keep it. bitx runs the configured
//!   aspects' main runtimes in its env host (bit-core aspect_runtime.rs), Bit's own aspects standing in.
//! - `getComponentEnv('comp1')` (envs of `bit envs`/`show`): the `env` of `show comp1 --json`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const MAIN_ASPECT_PROVIDER_TEXT: &str = "main aspect provider";
const LOADING_MSG_1: &str = "loading ext1";
const LOADING_MSG_2: &str = "loading ext2";

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.read()`.
fn workspace_jsonc(h: &Helper) -> Value {
    let s = h.read("workspace.jsonc");
    serde_json::from_str(&strip_jsonc(&s)).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = workspace_jsonc(h);
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `addExtensionToVariant(variant, ext, {})`.
fn add_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    edit_workspace_jsonc(h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        if !v["teambit.workspace/variants"][variant].is_object() {
            v["teambit.workspace/variants"][variant] = json!({});
        }
        v["teambit.workspace/variants"][variant][ext] = config;
    });
}

/// A local npm CI registry (Verdaccio) to publish the aspects as packages: not part of this harness.
fn needs_registry() -> ! {
    panic!(
        "needs a local npm CI registry (Verdaccio) to publish and install the aspects as packages"
    )
}

fn pascal(name: &str) -> String {
    name.split('-')
        .map(|p| p[..1].to_uppercase() + &p[1..])
        .collect()
}

/// `fixtures.createAspect(name)`: `<scope>/<name>/` with index.ts, `<name>.aspect.ts`, `<name>.main.runtime.ts`,
/// added as `<name>` with the `teambit.harmony/aspect` env.
fn create_aspect(h: &Helper, scope: &str, name: &str) {
    let p = pascal(name);
    h.write(
        &format!("{scope}/{name}/index.ts"),
        &format!("import {{ {p}Aspect }} from './{name}.aspect';\n\nexport type {{ {p}Main }} from './{name}.main.runtime';\nexport default {p}Aspect;\nexport {{ {p}Aspect }};\n"),
    );
    h.write(&format!("{scope}/{name}/{name}.aspect.ts"), &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const {p}Aspect = Aspect.create({{\n  id: '{scope}/{name}',\n}});\n"));
    h.write(
        &format!("{scope}/{name}/{name}.main.runtime.ts"),
        &format!(
            "import {{ MainRuntime }} from '@teambit/cli';\nimport {{ {p}Aspect }} from './{name}.aspect';\n\nexport class {p}Main {{\n  static slots = [];\n  static dependencies = [];\n  static runtime = MainRuntime;\n\n  static async provider() {{\n    return new {p}Main();\n  }}\n}}\n\n{p}Aspect.addRuntime({p}Main);\n\nexport default {p}Main;\n"
        ),
    );
    h.bit(&format!("add {scope}/{name} -i {name}"));
    h.bit(&format!("env set {name} teambit.harmony/aspect"));
}

/// `fixtures.populateExtensions(n, true)`: `extensions/extN` aspects (`my-scope/extN`) whose providers print `ext N`.
fn populate_extensions(h: &Helper, n: usize) {
    for i in 1..=n {
        h.write(
            &format!("extensions/ext{i}/ext{i}.aspect.ts"),
            &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const Ext{i}Aspect = Aspect.create({{\n  id: 'my-scope/ext{i}',\n  dependencies: [],\n  defaultConfig: {{}},\n}});\nexport default Ext{i}Aspect;\n"),
        );
        h.write(
            &format!("extensions/ext{i}/ext{i}.main.runtime.ts"),
            &format!(
                "import {{ MainRuntime }} from '@teambit/cli';\nimport {{ Ext{i}Aspect }} from './ext{i}.aspect';\n\nexport class Ext{i}Main {{\n  static runtime: any = MainRuntime;\n  static dependencies: any = [];\n\n  constructor(public config: any) {{}}\n\n  printName() {{\n    console.log('ext {i}');\n  }}\n  static async provider(_deps, config) {{\n    const extMain = new Ext{i}Main(config);\n    extMain.printName();\n    return extMain;\n  }}\n}}\nexport default Ext{i}Main;\nExt{i}Aspect.addRuntime(Ext{i}Main);\n"
            ),
        );
        h.bit(&format!("add extensions/ext{i} -m ext{i}.aspect.ts"));
    }
}

fn main_aspect_with_regular_dep(scope: &str) -> String {
    format!(
        "import {{ MainRuntime }} from '@teambit/cli';\n  import {{ Ext1Aspect, Ext1Main }} from '@{scope}/ext1';\n  import {{ Ext2Main }} from '@{scope}/ext2';\n  import {{ MainAspectAspect }} from './main-aspect.aspect';\n\n  export class MainAspectMain {{\n    static slots = [];\n    static dependencies = [Ext1Aspect];\n    static runtime = MainRuntime;\n    static async provider([ext1Aspect]: [Ext1Main]) {{\n      console.log('{MAIN_ASPECT_PROVIDER_TEXT}');\n      return new MainAspectMain();\n    }}\n  }}\n\n  MainAspectAspect.addRuntime(MainAspectMain);\n"
    )
}

// ---------------------------------------------------------------- workspace aspects using external aspects with deps

/// workspace aspects using external aspects with deps › should load the env correctly and use it for the consuming
/// component
#[test]
#[ignore = "not ported yet (body empty): publishes aspects as @ci packages (possible now: common::npm_registry, tag --build) and loads an env an aspect's main runtime registers (create react-env)"]
fn external_aspect_deps_env_loads_for_the_consuming_component() {
    needs_registry();
}

/// workspace aspects using external aspects with deps › when the aspect dependency is loaded from the workspace but
/// the main dependency is loaded from the scope › should load the env correctly and use it for the consuming component
#[test]
#[ignore = "not ported yet (body empty): publishes aspects as @ci packages (possible now: common::npm_registry, tag --build) and loads an env an aspect's main runtime registers (create react-env)"]
fn external_aspect_deps_env_loads_with_the_dep_aspect_imported() {
    needs_registry();
}

// ---------------------------------------------------------------- aspect with another aspect as regular dep

/// The block's `before`: ext1/ext2 (printing their names, prefixed with a "loading extN" log), main-aspect depending
/// on ext1 as an aspect and importing ext2 as a regular dep; install, compile, `use main-aspect`.
fn regular_dep_setup() -> Helper {
    let h = Helper::with_remote(R);
    populate_extensions(&h, 2);
    add_to_variant(&h, "extensions", "teambit.harmony/aspect", json!({}));
    create_aspect(&h, R, "main-aspect");
    h.write(
        &format!("{R}/main-aspect/main-aspect.main.runtime.ts"),
        &main_aspect_with_regular_dep(R),
    );
    for (i, msg) in [(1, LOADING_MSG_1), (2, LOADING_MSG_2)] {
        let p = format!("extensions/ext{i}/ext{i}.main.runtime.ts");
        let body = h.read(&p);
        h.write(&p, &format!("console.log('{msg}');{body}"));
    }
    h.bit("install");
    h.bit("compile");
    h.bit("use main-aspect");
    h
}

/// when the dep aspect is not configured in workspace.jsonc › should run main aspect provider
#[test]
fn not_configured_runs_the_main_aspect_provider() {
    let h = regular_dep_setup();
    let out = h.bit("show main-aspect");
    assert!(out.contains(MAIN_ASPECT_PROVIDER_TEXT), "{out}");
}

/// when the dep aspect is not configured in workspace.jsonc › should not load nor run aspect which is static dep but
/// not configured in workspace.jsonc
#[test]
fn not_configured_does_not_load_the_static_dep_aspect() {
    let h = regular_dep_setup();
    let out = h.bit("show main-aspect");
    assert!(!out.contains(LOADING_MSG_1), "{out}");
    assert!(!out.contains("ext 1"), "{out}");
}

/// when the dep aspect is not configured in workspace.jsonc › should not load nor run aspect which is regular dep
/// provider
#[test]
fn not_configured_does_not_load_the_regular_dep_aspect() {
    let h = regular_dep_setup();
    let out = h.bit("show main-aspect");
    assert!(!out.contains(LOADING_MSG_2), "{out}");
    assert!(!out.contains("ext 2"), "{out}");
}

/// when the dep aspect is configured in workspace.jsonc › should run main aspect provider
#[test]
fn configured_runs_the_main_aspect_provider() {
    let h = regular_dep_setup();
    h.bit("use ext1");
    let out = h.bit("show main-aspect");
    assert!(out.contains(MAIN_ASPECT_PROVIDER_TEXT), "{out}");
}

/// when the dep aspect is configured in workspace.jsonc › should load and run aspect dep provider
#[test]
fn configured_loads_and_runs_the_dep_aspect_provider() {
    let h = regular_dep_setup();
    h.bit("use ext1");
    let out = h.bit("show main-aspect");
    assert!(out.contains(LOADING_MSG_1), "{out}");
    assert!(out.contains("ext 1"), "{out}");
}

/// when the dep aspect is configured in workspace.jsonc › should not load nor run aspect which is regular dep provider
#[test]
fn configured_does_not_load_the_regular_dep_aspect() {
    let h = regular_dep_setup();
    h.bit("use ext1");
    let out = h.bit("show main-aspect");
    assert!(!out.contains(LOADING_MSG_2), "{out}");
    assert!(!out.contains("ext 2"), "{out}");
}

// ---------------------------------------------------------------- simple case of using an external aspect

/// simple case of using an external aspect › bit use › should save the aspect in the workspace.jsonc with a version
#[test]
#[ignore = "needs: the aspect published as a @ci package to the harness's registry (common::npm_registry); `use` itself is native (use_legacy.rs covers it from a file:// remote)"]
fn bit_use_saves_the_external_aspect_with_a_version() {
    needs_registry();
    #[allow(unreachable_code)]
    {
        let h = Helper::with_remote(R);
        h.bit(&format!("use {R}/my-aspect"));
        assert!(workspace_jsonc(&h)
            .get(format!("{R}/my-aspect@0.0.1"))
            .is_some());
    }
}

// ---------------------------------------------------------------- aspects pinning different versions of the same aspect

/// loading an aspect from the scope when its dependencies pin different versions of the same aspect › should load
/// slot-owner once, in the version app-aspect depends on
#[test]
#[ignore = "by design: legacy loads the aspect in-process from the bare scope (loadBit, Harmony's API); the registry part is the harness's (common::npm_registry)"]
fn pinned_versions_load_slot_owner_once() {
    needs_registry();
}

/// loading an aspect from the scope when its dependencies pin different versions of the same aspect › should let
/// app-aspect read what registrar registered
#[test]
#[ignore = "by design: legacy loads the aspect in-process from the bare scope (loadBit, Harmony's API); the registry part is the harness's (common::npm_registry)"]
fn pinned_versions_app_aspect_reads_the_registrar_registration() {
    needs_registry();
}

// ---------------------------------------------------------------- bitx: a configured aspect's CLI command

/// Not a legacy case (legacy's custom-aspect commands are covered by its unit tests): an aspect configured with
/// `bit use` registers a command on the CLI from its provider; bitx runs it with its arguments, flags and the
/// aspect's workspace.jsonc config, and a workspace not configuring it doesn't know the command.
#[test]
fn a_configured_aspects_command_runs() {
    let h = Helper::with_remote(R);
    create_aspect(&h, R, "greeter");
    h.write(
        &format!("{R}/greeter/greeter.main.runtime.ts"),
        "import { MainRuntime, CLIAspect } from '@teambit/cli';\nimport { GreeterAspect } from './greeter.aspect';\n\nclass HelloCmd {\n  name = 'hello <who>';\n  description = 'greets';\n  options = [['l', 'loud', 'shout'], ['', 'times <n>', 'repeat']];\n  constructor(private greeting: string) {}\n  async report([who]: [string], { loud, times }: { loud?: boolean; times?: string }) {\n    const s = `${this.greeting} ${who}`.repeat(Number(times || 1));\n    return loud ? s.toUpperCase() : s;\n  }\n}\n\nexport class GreeterMain {\n  static slots = [];\n  static dependencies = [CLIAspect];\n  static runtime = MainRuntime;\n  static defaultConfig = { greeting: 'hello' };\n  static async provider([cli]: [any], config: { greeting: string }) {\n    cli.register(new HelloCmd(config.greeting));\n    return new GreeterMain();\n  }\n}\n\nGreeterAspect.addRuntime(GreeterMain);\n\nexport default GreeterMain;\n",
    );
    h.bit("install");
    h.bit("compile");
    assert!(h.fails("hello world").contains("unknown command"));
    h.bit("use greeter");
    assert_eq!(h.bit("hello world").trim(), "hello world");
    edit_workspace_jsonc(&h, |v| {
        v[format!("{R}/greeter")] = json!({ "greeting": "hi" })
    });
    assert_eq!(
        h.bit("hello world --loud --times 2").trim(),
        "HI WORLDHI WORLD"
    );
}
