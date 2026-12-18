// @bit-no-check - runs with the workspace's typescript (resolved from its dirs): not bit-core's own dependency
// bitx check-types worker: TypeScript diagnostics for groups of files, each group one project (a tsconfig: the
// component's own, or its env's generated one), with the workspace's typescript. Incremental: each project's
// state is kept in a .tsbuildinfo, so a re-check only re-checks what changed (and what depends on it).
// After a project, a manifest (every file of its program with mtime and size, and the diagnostics) lets the next
// run skip it without starting TypeScript when none of those files changed.
// stdin: {"root", "cacheDir", "defaultTypes": [...], "groups": [{"project": path|null, "files": [abs], "manifest": path}]}
//   → stdout: {"version", "diagnostics": [{file, line, col, category, code, text}]}
// stderr: progress lines for bitx (`BITX_PROGRESS loaded <ms> <program files>`, `… checked <n>`, `… project <ms>`)
'use strict';
const { createRequire } = require('module');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

function loadTypeScript(root, bitTsDir) {
  // Bit's own TypeScript first (legacy's tsserver is the one Bit bundles, whatever the workspace installs)
  if (bitTsDir) {
    try {
      return createRequire(path.join(bitTsDir, 'package.json'))('typescript');
    } catch {}
  }
  const fromRoot = createRequire(path.join(root, 'package.json'));
  try {
    return fromRoot('typescript');
  } catch {}
  // a workspace without @teambit packages has no Bit to take it from either
  const bitLink = path.join(root, 'node_modules', '@teambit', 'bit');
  if (fs.existsSync(bitLink)) {
    const tsAspect = require.resolve('@teambit/typescript', { paths: [fs.realpathSync(bitLink)] });
    return require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] }));
  }
  throw new Error("no TypeScript to check types with: install typescript in the workspace, or run `bitx install` to get Bit's runtime");
}

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', () => {
  const { root, cacheDir, groups, defaultTypes, defaultDeclarations = [], defaultPaths, forcedPaths = {}, salt = '', bitTsDir } = JSON.parse(input);
  // Bit's own TypeScript (what legacy checks with), else the workspace's, else the one Bit's TypeScript aspect uses
  const ts = loadTypeScript(root, bitTsDir);
  const out = [];
  const progress = (line) => process.stderr.write(`BITX_PROGRESS ${line}\n`);
  for (const { project, files, manifest, first: firstTypes } of groups) {
    const t0 = Date.now();
    // a file with no tsconfig.json: legacy's tsserver puts it in an inferred project, with tsserver's defaults (ES5,
    // JSX preserved, JS allowed) and TypeScript's for the rest - no esModuleInterop, no strict (off in 5; 6 turns it on)
    let options = { target: ts.ScriptTarget.ES5, jsx: ts.JsxEmit.Preserve, allowJs: true, allowNonTsExtensions: true, strict: false, types: defaultTypes, paths: defaultPaths && Object.keys(defaultPaths).length ? defaultPaths : undefined };
    let declarations = project ? [] : defaultDeclarations;
    if (project) {
      const parsed = ts.getParsedCommandLineOfConfigFile(project, {}, { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} });
      if (parsed) {
        options = parsed.options;
        // envs' tsconfigs are written for TypeScript 5, where an unset `strict` is off; 6 turns it on
        if (options.strict === undefined && Number(ts.versionMajorMinor.split('.')[0]) >= 6) options.strict = false;
        // the project's own declarations (global types: *.module.scss, assets) are part of every file's project
        declarations = parsed.fileNames.filter((n) => n.endsWith('.d.ts'));
      }
      // Bit's own harmony for every project (absolute targets: no baseUrl needed)
      if (Object.keys(forcedPaths).length) options = { ...options, paths: { ...(options.paths || {}), ...forcedPaths } };
    }
    // the incremental state belongs to this checker and its defaults too (a global's order isn't something
    // TypeScript's own change detection sees)
    const key = crypto.createHash('sha1').update(`${project || 'default'}\n${salt}${firstTypes ? `\n${firstTypes.join(',')}` : ''}`).digest('hex').slice(0, 16);
    const opts = { ...options, noEmit: true, incremental: true, tsBuildInfoFile: path.join(cacheDir, `${key}.tsbuildinfo`), outDir: undefined, declaration: false, declarationMap: false, sourceMap: false, composite: false, emitDeclarationOnly: false };
    // test runners' globals clash (it, expect): the first declaration wins. Bit's own aspects import mocha in
    // their typings, which a project reaches before its automatic types - so Jest's (what Bit envs test with)
    // go first, ahead of the project's files
    const first = [];
    const types = opts.types || [];
    for (const t of firstTypes || ['jest', 'testing-library__jest-dom']) {
      if (!types.length || types.includes(t)) {
        const index = path.join(root, 'node_modules', '@types', t, 'index.d.ts');
        if (fs.existsSync(index)) first.push(index);
      }
    }
    const program = ts.createIncrementalProgram({ rootNames: [...first, ...files, ...declarations], options: opts });
    // a file's cached diagnostics are only dropped when the builder walks the files a change affects (a
    // dependent of a changed shared type) - per-file getSemanticDiagnostics doesn't, so walk them first,
    // checking only this component's files
    const own = new Set(files.map((f) => program.getSourceFile(f)).filter(Boolean));
    progress(`loaded ${Date.now() - t0} ${program.getProgram().getSourceFiles().length}`);
    // progress: the component files the builder checks; the rest (unchanged since the last check) at the end
    let checked = 0;
    let pending = 0;
    for (let r; (r = program.getSemanticDiagnosticsOfNextAffectedFile(undefined, (sf) => !own.has(sf))); ) {
      if (own.has(r.affected) && ++pending === 20) {
        progress(`checked ${pending}`);
        checked += pending;
        pending = 0;
      }
    }
    progress(`checked ${files.length - checked}`);
    const mine = [];
    for (const f of files) {
      const sf = program.getSourceFile(f);
      if (!sf) continue;
      for (const d of [...program.getSyntacticDiagnostics(sf), ...program.getSemanticDiagnostics(sf)]) {
        const pos = d.file && d.start !== undefined ? d.file.getLineAndCharacterOfPosition(d.start) : { line: 0, character: 0 };
        mine.push({ file: f, line: pos.line + 1, col: pos.character + 1, category: ts.DiagnosticCategory[d.category].toLowerCase(), code: d.code, text: ts.flattenDiagnosticMessageText(d.messageText, '\n') });
      }
    }
    out.push(...mine);
    // with noEmit, emit() only writes the .tsbuildinfo
    program.emit();
    if (manifest) {
      const inputs = [];
      for (const sf of program.getProgram().getSourceFiles()) {
        try { const st = fs.statSync(sf.fileName); inputs.push([sf.fileName, Math.floor(st.mtimeMs), st.size]); } catch {}
      }
      if (project) { try { const st = fs.statSync(project); inputs.push([project, Math.floor(st.mtimeMs), st.size]); } catch {} }
      fs.writeFileSync(manifest, JSON.stringify({ version: ts.version, inputs, diagnostics: mine }));
    }
    progress(`project ${Date.now() - t0}`);
  }
  process.stdout.write(JSON.stringify({ version: ts.version, diagnostics: out }));
});
