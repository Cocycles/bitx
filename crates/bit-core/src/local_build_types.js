// @bit-no-check - runs with the workspace's typescript (or Bit runtime's): not bit-core's own dependency
// bitx local build, declarations step: what legacy's TypescriptCompiler build() emits besides the JS - `.d.ts` files,
// from a TypeScript program of each component's files with its env's compiler options, the workspace's node_modules
// resolving its dependencies' types.
// With "emit": "all" (a build that compiles with the env's own TypeScript, as legacy's TypescriptCompiler does): the
// JS, declarations and source maps as the env's options ask, from the same program - no option of the env's is changed
// but where the output goes.
// stdin: {"dirs": [where to load typescript from], "emit"?: "all", "jobs": [{"id", "rootDir", "outDir", "files": [abs], "options"}]}
//   → stdout: {"results": [{"id", "errors": [text], "typescript": version}]}
'use strict';
const { createRequire } = require('module');
const fs = require('fs');
const path = require('path');

/** the TypeScript an env's TypescriptCompiler takes: the env's own `typescript` (own), else the compiler package's */
function envTypescriptFrom(dir, own) {
  const req = createRequire(path.join(dir, 'package.json'));
  if (!own) {
    try {
      return createRequire(req.resolve('@teambit/typescript.typescript-compiler'))('typescript');
    } catch {}
  }
  try {
    return req('typescript');
  } catch {
    return null;
  }
}

function loadTypeScript(dirs, compilerFirst) {
  for (const dir of dirs) {
    const req = createRequire(path.join(dir, 'package.json'));
    // an env compiles with the TypeScript its compiler package resolves (legacy's TypescriptCompiler requires
    // `typescript` itself unless the env hands it one), not the env's own
    if (compilerFirst) {
      for (const pkg of ['@teambit/typescript.typescript-compiler', '@teambit/typescript']) {
        try {
          return createRequire(req.resolve(pkg))('typescript');
        } catch {}
      }
    }
    try {
      return req('typescript');
    } catch {}
    try {
      const bit = fs.realpathSync(path.join(dir, 'node_modules', '@teambit', 'bit'));
      const tsAspect = require.resolve('@teambit/typescript', { paths: [bit] });
      return require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] }));
    } catch {}
  }
  throw new Error(`no TypeScript to emit declarations with (looked in ${dirs.join(', ')}): ${process.env.BITX_COMMAND_NAME === 'bit' ? 'bit' : 'bitx'} install typescript in the workspace`);
}

// A source map's `sources` as legacy's capsule has them: there the component's files are the capsule's root and its
// output `<root>/dist`, so a map points back with `../<file>`; here the output is the package's dist elsewhere.
function capsuleSources(job, file, text) {
  let map;
  try {
    map = JSON.parse(text);
  } catch {
    return text;
  }
  if (!Array.isArray(map.sources)) return text;
  const asInCapsule = path.join(job.rootDir, 'dist', path.relative(job.outDir, path.dirname(file)));
  map.sources = map.sources.map((s) => path.relative(asInCapsule, path.resolve(path.dirname(file), s)).split(path.sep).join('/'));
  return JSON.stringify(map);
}

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', () => {
  const { dirs, jobs, emit, envTypescript, tsDir, tsOwn } = JSON.parse(input);
  // envTypescript: the env hands its compiler its own TypeScript (Bit's core react/node envs pass the `typescript`
  // @teambit/react requires), so that one - not the compiler package's. tsDir: where the env's compiler takes its
  // TypeScript from, as compile picks it (tsOwn: the env's own `typescript`, else the compiler package's)
  const ts = (tsDir && envTypescriptFrom(tsDir, tsOwn)) || loadTypeScript(dirs, emit === 'all' && !envTypescript);
  const results = [];
  for (const job of jobs) {
    const { options } = ts.convertCompilerOptionsFromJson(job.options || {}, job.rootDir);
    // everything the env's options emit, only placed in the package's dist
    const all = { ...options, noEmit: false, incremental: false, composite: false, tsBuildInfoFile: undefined, outDir: job.outDir, rootDir: job.rootDir };
    // declarations only (the JS is bitx's compile), into the package's dist, mirroring the component's tree
    const opts = emit === 'all' ? all : {
      ...options,
      declaration: true,
      emitDeclarationOnly: true,
      noEmit: false,
      noEmitOnError: false,
      declarationMap: false,
      sourceMap: false,
      inlineSourceMap: false,
      incremental: false,
      composite: false,
      tsBuildInfoFile: undefined,
      skipLibCheck: true,
      outDir: job.outDir,
      rootDir: job.rootDir,
    };
    const program = ts.createProgram(job.files, opts);
    const r = program.emit(undefined, (file, text) => {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, emit === 'all' && file.endsWith('.map') ? capsuleSources(job, file, text) : text);
    });
    // the component's own errors fail its build (legacy's compiler task); its dependencies' don't
    const own = new Set(job.files.map((f) => path.resolve(f)));
    const errors = [...ts.getPreEmitDiagnostics(program), ...r.diagnostics]
      .filter((d) => d.category === ts.DiagnosticCategory.Error && (!d.file || own.has(path.resolve(d.file.fileName))))
      .map((d) => {
        const msg = ts.flattenDiagnosticMessageText(d.messageText, '\n');
        if (!d.file || d.start === undefined) return `TS${d.code}: ${msg}`;
        const { line, character } = d.file.getLineAndCharacterOfPosition(d.start);
        return `${path.relative(job.rootDir, d.file.fileName)}:${line + 1}:${character + 1} TS${d.code}: ${msg}`;
      });
    if (r.emitSkipped && !errors.length) errors.push(emit === 'all' ? 'TypeScript emitted nothing' : 'TypeScript emitted no declarations');
    results.push({ id: job.id, errors, typescript: ts.version });
  }
  process.stdout.write(JSON.stringify({ results }));
});
