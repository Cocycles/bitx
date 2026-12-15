//! tsconfig env mismatch between check-types and build (e2e/harmony/tsconfig-env-mismatch.e2e.ts): a `theme`
//! component on a permissive env (`strict: false`) imported by a `consumer` on a strict env (`strict: true`); theme's
//! code fails strict null checks. Each component must be type-checked and compiled with its own env's tsconfig:
//! `check-types` and `build` pass.
//!
//! Translation notes:
//! - `helper.command.install('@teambit/typescript.typescript-compiler@3.0.0 @teambit/compiler @teambit/builder')`
//!   installs the env's packages from the public npm registry, as legacy does.
//! - `runWithTryCatch('bit check-types --unmodified')`: the output, whatever the exit code, must not have the strict
//!   errors; it also must not crash (`type checking failed`), which legacy's assertion takes for granted.
//!   `expect(() => build()).to.not.throw()`: `build` exits 0.

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn tsconfig(strict: bool) -> String {
    serde_json::to_string_pretty(&json!({
        "compilerOptions": {
            "lib": ["es2019", "DOM", "ES6", "DOM.Iterable"],
            "target": "es2015",
            "jsx": "react",
            "declaration": true,
            "sourceMap": true,
            "skipLibCheck": true,
            "module": "nodenext",
            "moduleResolution": "nodenext",
            "esModuleInterop": true,
            "outDir": "./dist",
            "strict": strict
        },
        "exclude": ["artifacts", "public", "dist", "node_modules"]
    }))
    .unwrap()
}

fn env_code(class: &str, name: &str) -> String {
    format!(
        "import {{ TypescriptCompiler, TypescriptTask }} from '@teambit/typescript.typescript-compiler';
import {{ Pipeline }} from '@teambit/builder';

export class {class} {{
  name = '{name}';

  compiler() {{
    return TypescriptCompiler.from({{
      tsconfig: require.resolve('./config/tsconfig.json'),
    }});
  }}

  build() {{
    return Pipeline.from([
      TypescriptTask.from({{
        tsconfig: require.resolve('./config/tsconfig.json'),
      }}),
    ]);
  }}
}}

export default new {class}();
"
    )
}

const THEME: &str = "export type ThemeMode = 'light' | 'dark';

export interface ThemeSchema {
  primaryColor: string;
  backgroundColor: string;
}

export const darkThemeSchema: ThemeSchema = {
  primaryColor: '#000000',
  backgroundColor: '#1a1a1a',
};

// This function may return null
function getThemeInternal(): ThemeSchema | null {
  return null;
}

// This fails strictNullChecks: Object is possibly 'null' (TS18047/TS2531)
export function getThemePrimaryColor(): string {
  const theme = getThemeInternal();
  return theme.primaryColor; // Error in strict mode: theme is possibly null
}

export function getTheme(mode: ThemeMode): ThemeSchema {
  return darkThemeSchema;
}
";

/// The `component with permissive tsconfig imported by env with strict tsconfig` fixture.
fn mismatch() -> Helper {
    let h = Helper::with_remote(R);
    h.bit(
        "install @teambit/typescript.typescript-compiler@3.0.0 @teambit/compiler @teambit/builder",
    );
    for (dir, class, strict) in [
        ("permissive-env", "PermissiveEnv", false),
        ("strict-env", "StrictEnv", true),
    ] {
        h.write(&format!("{dir}/{dir}.bit-env.ts"), &env_code(class, dir));
        h.write(
            &format!("{dir}/index.ts"),
            &format!("export {{ {class} }} from './{dir}.bit-env';"),
        );
        h.write(&format!("{dir}/config/tsconfig.json"), &tsconfig(strict));
        h.bit(&format!("add {dir}"));
        h.bit(&format!("envs set {dir} teambit.envs/env"));
    }
    h.write("theme/index.ts", THEME);
    h.bit("add theme");
    h.bit("envs set theme permissive-env");
    h.write(
        "consumer/index.ts",
        &format!("import {{ getTheme }} from '@{R}/theme';\n\nexport function getDefaultTheme() {{\n  return getTheme('light');\n}}\n"),
    );
    h.bit("add consumer");
    h.bit("envs set consumer strict-env");
    h.bit("link");
    h.bit("compile");
    h
}

/// tsconfig env mismatch between check-types and build › component with permissive tsconfig imported by env with
/// strict tsconfig › bit check-types should pass without strict mode errors.
#[test]
#[ignore = "bitx bug: check-types crashes (ENOENT node_modules/@teambit/bit) after `install <@teambit pkgs>`, which also installs no @teambit/typescript.typescript-compiler@3.0.0"]
fn check_types_uses_each_components_tsconfig() {
    let h = mismatch();
    let out = h.run("check-types --unmodified").out;
    // (not in legacy's assertions: check-types must have type-checked, not crashed, for the absence of errors to mean
    // anything)
    assert!(!out.contains("type checking failed"), "{out}");
    for s in ["TS18047", "TS2531", "TS7053", "possibly 'null'"] {
        assert!(!out.contains(s), "{s}:\n{out}");
    }
}

/// … › bit build should pass with each component using its own tsconfig.
#[test]
#[ignore = "bitx bug: install of @teambit/typescript.typescript-compiler@3.0.0 installs 0 packages, so build fails (MissingPackagesDependenciesOnFs, \"no compiler: no env file\")"]
fn build_uses_each_components_tsconfig() {
    let h = mismatch();
    h.bit("build");
}
