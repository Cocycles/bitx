//! `bitx build` runs an env's own compiler with the env's own config, as legacy and Ripple CI do, and a diagnostic
//! fails what that compiler says it fails. The case: a TypeScript dependent reading a dependency's `.ts` source that
//! imports by `.ts` paths (a package for Node's type stripping, whose env doesn't compile it), with the dependent's
//! tsconfig allowing neither `rewriteRelativeImportExtensions` nor `allowImportingTsExtensions`: TypeScript reports
//! TS5097 in the dependency's file.
//!
//! - typescript-compiler 2.x (bitdev.react/react-env 6.0.36 ships 2.0.68) pins every diagnostic of a run on the first
//!   project it builds, the dependent: the build fails, as Ripple's does.
//! - typescript-compiler 5 (Bit 2.2.164's core envs, teambit.harmony/node) files a diagnostic under the capsule
//!   holding its file and keeps only its seeders' results; a file outside every capsule fails no component. The
//!   diagnostic is printed and the build passes, as legacy's does.
//!
//! bitx used to add `rewriteRelativeImportExtensions` to the dependent's capsule tsconfig, so a 2.x build passed where
//! Ripple failed - and only for a dependency built in the same run.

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

/// An env whose compile task is typescript-compiler 2.0.68's `runTscBuild` (the package is on bit.cloud's registry
/// only, which these cases don't reach): a tsconfig per seeder capsule from the env's own options (neither
/// `rewriteRelativeImportExtensions` nor `allowImportingTsExtensions`), a project-references root over the seeders,
/// TypeScript's solution builder whose host keeps the first result object - so every diagnostic of the run lands on
/// the first project built - and only the seeders' results returned.
const TS2_ENV: &str = r#"import * as fs from 'fs';
import * as path from 'path';

const ts = require(require.resolve('typescript', { paths: [path.dirname(require.resolve('@teambit/typescript'))] }));

const COMPILER_OPTIONS = { declaration: true, composite: true, outDir: 'dist', rootDir: '.', module: 'commonjs', target: 'es2019', moduleResolution: 'node', esModuleInterop: true, skipLibCheck: true, types: [] };

class Ts2Compile {
  readonly aspectId = 'teambit.compilation/compiler';
  readonly name = 'TSCompiler';
  readonly description = 'compiles as typescript-compiler 2.x does';
  async execute(context: any) {
    const network = context.capsuleNetwork;
    const seeders = [...network.seedersCapsules];
    const graph = [...network.graphCapsules];
    for (const c of seeders) {
      fs.writeFileSync(path.join(c.path, 'tsconfig.json'), JSON.stringify({ compilerOptions: COMPILER_OPTIONS, include: ['**/*.ts'], exclude: ['dist', 'node_modules'] }, null, 2));
    }
    const root = path.join(network.capsulesRootDir, 'tsconfig.ts2-env.json');
    fs.writeFileSync(root, JSON.stringify({ files: [], references: seeders.map((c: any) => ({ path: c.path })) }, null, 2));
    const formatHost = { getCanonicalFileName: (p: string) => p, getCurrentDirectory: () => '', getNewLine: () => ts.sys.newLine };
    let current: any = { errors: [] };
    const first = current;
    const reportDiagnostic = (d: any) => {
      const text = ts.formatDiagnostic(d, formatHost);
      process.stdout.write(text);
      first.errors.push(text);
    };
    const host = ts.createSolutionBuilderHost(ts.sys, undefined, reportDiagnostic, () => {});
    const builder = ts.createSolutionBuilder(host, [root], { verbose: true });
    const results: any[] = [];
    let next;
    while ((next = builder.getNextInvalidatedProject())) {
      const dir = path.resolve(next.project, '..');
      const capsule = graph.find((c: any) => path.resolve(c.path) === dir);
      if (!capsule) throw new Error(`unable to find component for ${dir}`);
      current.component = capsule.component;
      current.startTime = Date.now();
      next.done();
      current.endTime = Date.now();
      results.push({ ...current });
      current = { errors: [] };
    }
    const seederIds = new Set(seeders.map((c: any) => c.component.id.toString()));
    return { componentsResults: results.filter((r) => seederIds.has(r.component.id.toString())) };
  }
}

export class Ts2Env {
  name = 'ts2-env';
  build() {
    return { compute: () => [new Ts2Compile()] };
  }
}

export default new Ts2Env();
"#;

/// `lib` on the source env, importing its own files by `.ts` paths, and `app` on `app_env` importing it.
fn app_on_ts_source_lib(app_env: &str) -> Helper {
    let h = Helper::new_with_scope(R);
    h.write("source-env/source-env.bit-env.ts", SOURCE_ENV);
    h.write(
        "source-env/index.ts",
        "export { SourceEnv } from './source-env.bit-env';\n",
    );
    h.write("ts2-env/ts2-env.bit-env.ts", TS2_ENV);
    h.write(
        "ts2-env/index.ts",
        "export { Ts2Env } from './ts2-env.bit-env';\n",
    );
    h.bit("add source-env");
    h.bit("add ts2-env");
    h.bit("env set source-env teambit.envs/env");
    h.bit("env set ts2-env teambit.envs/env");
    h.write("lib/index.ts", "export { label } from './label.ts';\n");
    h.write(
        "lib/label.ts",
        "export function label(name: string): string {\n  return name;\n}\n",
    );
    h.write(
        "app/index.ts",
        &format!(
            "import {{ label }} from '@{R}/lib';\n\nexport const title: string = label('x');\n"
        ),
    );
    h.bit("add lib");
    h.bit("add app");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set lib {R}/source-env"));
    h.bit(&format!("env set app {app_env}"));
    h.bit("install");
    h
}

/// The build failed on the dependent with TS5097 - not on an unmatched diagnostic, and not earlier with TS5083 on the
/// dependency's capsule, which has no tsconfig.
fn assert_dependent_fails_with_ts5097(r: &Run) {
    assert!(!r.ok, "{}", r.out);
    let failure = &r.out[r
        .out
        .find("Failed task")
        .unwrap_or_else(|| panic!("{}", r.out))..];
    assert!(
        failure.contains(&format!("component: {R}/app")) && failure.contains("TS5097"),
        "{}",
        r.out
    );
    assert!(
        !failure.contains(&format!("component: {R}/lib")) && !failure.contains("matched none"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("TS5083"), "{}", r.out);
}

#[test]
fn a_typescript_compiler_2_dependent_reading_ts_extension_imports_fails_with_ts5097() {
    let h = app_on_ts_source_lib(&format!("{R}/ts2-env"));
    // the dependency built in the same run
    assert_dependent_fails_with_ts5097(&h.run("build --dir build"));
    // only the dependent
    assert_dependent_fails_with_ts5097(&h.run("build --dir build-app app"));
}

#[test]
fn a_typescript_compiler_5_dependent_reading_ts_extension_imports_passes_printing_ts5097() {
    let h = app_on_ts_source_lib("teambit.harmony/node");
    for line in ["build --dir build", "build --dir build-app app"] {
        let r = h.run(line);
        assert!(
            r.ok && r.out.contains("TS5097") && !r.out.contains("TS5083"),
            "{line}: {}",
            r.out
        );
    }
}
