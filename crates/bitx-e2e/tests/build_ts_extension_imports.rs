//! `bitx build` runs an env's own compiler with the env's own config, as legacy and Ripple CI do: it never adds
//! compiler options of its own. A TypeScript dependent reading a dependency's `.ts` source that imports by `.ts`
//! paths (a package for Node's type stripping, whose env doesn't compile it) fails with TS5097 when its env's tsconfig
//! doesn't allow such imports - as it fails in Ripple. bitx used to add `rewriteRelativeImportExtensions` to the
//! dependent's capsule tsconfig, so a full build passed where Ripple failed, and only for a dependency built in the
//! same run: `bitx build <dependent>` failed while the full build passed. Without that option, the full build still
//! passed: the TS5097 was in the dependency's capsule, another env's, and was left out as if that env's compile would
//! report it - an env that doesn't compile never does.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// An env that doesn't compile: its components' packages are their TypeScript source (`main`/`types` index.ts), as
/// a package for Node's type stripping is.
const SOURCE_ENV: &str = r#"export class SourceEnv {
  name = 'source-env';
  getPackageJsonProps() {
    return { main: 'index.ts', types: 'index.ts' };
  }
  build() {
    return { compute: () => [] };
  }
}

export default new SourceEnv();
"#;

/// `lib` on the source env, importing its own files by `.ts` paths, and `app` on teambit.harmony/node (TypeScript,
/// whose tsconfig sets neither `rewriteRelativeImportExtensions` nor `allowImportingTsExtensions`) importing it.
fn app_on_ts_source_lib() -> Helper {
    let h = Helper::new_with_scope(R);
    h.write("source-env/source-env.bit-env.ts", SOURCE_ENV);
    h.write("source-env/index.ts", "export { SourceEnv } from './source-env.bit-env';\n");
    h.bit("add source-env");
    h.bit("env set source-env teambit.envs/env");
    h.write("lib/index.ts", "export { label } from './label.ts';\n");
    h.write("lib/label.ts", "export function label(name: string): string {\n  return name;\n}\n");
    h.write("app/index.ts", &format!("import {{ label }} from '@{R}/lib';\n\nexport const title: string = label('x');\n"));
    h.bit("add lib");
    h.bit("add app");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set lib {R}/source-env"));
    h.bit("env set app teambit.harmony/node");
    h.bit("install");
    h
}

fn assert_ts5097(r: &Run) {
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("TS5097"), "{}", r.out);
    // not an earlier failure on the dependency's capsule, which has no tsconfig
    assert!(!r.out.contains("TS5083"), "{}", r.out);
}

#[test]
fn a_dependent_reading_ts_extension_imports_fails_with_ts5097_in_a_full_and_a_single_build() {
    let h = app_on_ts_source_lib();
    // the dependency built in the same run
    assert_ts5097(&h.run("build --dir build"));
    // only the dependent
    assert_ts5097(&h.run("build --dir build-app app"));
}
