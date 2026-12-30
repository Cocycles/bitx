// @bit-no-check - runs with the consumer's (else the workspace's) typescript: not bit-core's own dependency
// bitx impact --repo worker: which of a consumer's files stop compiling because of the workspace's changes, and where.
// The consumer's code is type-checked twice with its own compiler options (the nearest tsconfig.json, else strict
// defaults): once against the workspace as it is now, and once with the changed components' files as they were
// (their old sources read in place of the new ones - every other file, and every module resolution, the same).
// Only the files whose imports reach a changed component are checked, and only those with errors now are checked
// against the old sources: an error at the same position under the same code is one they had too; the old errors
// left over come back, for the caller to drop the errors now they account for elsewhere (`consumers::new_errors`:
// the consumer's files are the same text in both programs, so positions compare).
// stdin: {"root", "files": [abs], "wsRoot", "outside": bool, "packages": [[name, dir, main|null]],
//         "overlays": [{"dir": abs, "files": {rel: text}}]}
//   → stdout: {"version", "checked": [abs], "diags": [{"file", "line", "code", "msg", "spec", "export", "start",
//              "norm", "statement", "node"}], "had": [{"file", "start", "code", "norm", "statement", "node"}],
//              "ms": {}}
'use strict';
const { createRequire } = require('module');
const fs = require('fs');
const path = require('path');

// TypeScript's compiler API: `typescript` 7 is the native compiler, whose package exports its version only (no
// `createProgram`, no `ScriptTarget` - "Cannot read properties of undefined (reading 'ES2022')"), so a root whose
// `typescript` is 7 gives way to its JavaScript compiler installed beside it (`@typescript/typescript6`), then to the
// next root's
const TS_API = ['typescript', '@typescript/typescript6', 'typescript6'];
// The consumer's TypeScript first - node's resolution from its root (its node_modules and those above), then pnpm's
// store (`node_modules/.pnpm/typescript@x/node_modules/typescript`: a dependency of a workspace package, or one pnpm
// didn't hoist, is only there), then its Bit's - and only then the workspace's (`fallbacks`). None found: said of the
// consumer, never as the last fallback's error (a path in the library's repository).
function loadTypeScript(root, fallbacks) {
  let tooNew;
  for (const r of [root, ...fallbacks]) {
    for (const name of TS_API) {
      try {
        const ts = createRequire(path.join(r, 'package.json'))(name);
        if (ts && typeof ts.createProgram === 'function') return ts;
        if (name === 'typescript' && r === root) tooNew = tooNew || `its typescript ${(ts && ts.version) || ''} has no compiler API (TypeScript 7 is native)`;
      } catch {}
    }
    for (const dir of pnpmTypeScripts(r)) {
      try {
        const ts = require(dir);
        if (ts && typeof ts.createProgram === 'function') return ts;
      } catch {}
    }
    try {
      const bit = fs.realpathSync(path.join(r, 'node_modules', '@teambit', 'bit'));
      const tsAspect = require.resolve('@teambit/typescript', { paths: [bit] });
      return require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] }));
    } catch {}
  }
  throw new Error(tooNew || 'not in its `node_modules`, the pnpm store (`node_modules/.pnpm`) or the directories above');
}

// The TypeScript packages in pnpm's stores at `dir` and the directories above it, the newest first: the store's own
// (`.pnpm/typescript@5.9.2/node_modules/typescript`, `.pnpm/@typescript+typescript6@…`) and its hidden hoisting
// (`.pnpm/node_modules/typescript`)
function pnpmTypeScripts(dir) {
  const found = [];
  const num = (s) => s.split('.').map((x) => parseInt(x, 10) || 0);
  for (let d = dir; ; ) {
    const store = path.join(d, 'node_modules', '.pnpm');
    let names = [];
    try {
      names = fs.readdirSync(store);
    } catch {}
    for (const n of names) {
      const m = /^(typescript|@typescript\+typescript6|typescript6)@(\d+\.\d+\.\d+)/.exec(n);
      if (m) found.push({ dir: path.join(store, n, 'node_modules', ...m[1].split('+')), v: num(m[2]) });
    }
    const hoisted = path.join(store, 'node_modules', 'typescript');
    if (names.length && fs.existsSync(path.join(hoisted, 'package.json'))) {
      let v = [0];
      try {
        v = num(JSON.parse(fs.readFileSync(path.join(hoisted, 'package.json'), 'utf8')).version || '0');
      } catch {}
      found.push({ dir: hoisted, v });
    }
    const up = path.dirname(d);
    if (up === d) break;
    d = up;
  }
  const cmp = (a, b) => {
    for (let i = 0; i < Math.max(a.length, b.length); i++) if ((a[i] || 0) !== (b[i] || 0)) return (b[i] || 0) - (a[i] || 0);
    return 0;
  };
  return found.sort((a, b) => cmp(a.v, b.v)).map((f) => f.dir);
}

const CODE = /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs)$/;
const TYPED = /\.(ts|tsx|mts|cts)$/;
const DECL = /\.d\.(ts|mts|cts)$/;
const realCache = new Map();
function real(p) {
  let r = realCache.get(p);
  if (r === undefined) {
    try {
      r = fs.realpathSync.native(p);
    } catch {
      r = p;
    }
    realCache.set(p, r);
  }
  return r;
}
const under = (p, dir) => p === dir || p.startsWith(dir.endsWith(path.sep) ? dir : dir + path.sep);

// The source file in a package's directory that builds `sub` (a subpath of build output: `dist/esm/server/index.js`,
// `types.js`, `shared/auth`): its build folder and format folder dropped, its extension mapped back to source
// (`.js` → `.ts`/`.tsx`, `.mjs` → `.mts`, `.d.ts` → `.ts`), under `src/`, `source/` or the directory itself
function sourceOfBuilt(dir, sub) {
  const parts = sub.split('/');
  if (parts.length > 1 && /^(dist|build|lib|out|esm|cjs|distribution)$/.test(parts[0])) {
    parts.shift();
    if (parts.length > 1 && /^(esm|cjs|es|mjs|module|types|node|browser)$/.test(parts[0])) parts.shift();
  }
  const rest = parts.join('/');
  const m = /^(.*?)(\.d)?\.(js|jsx|mjs|cjs|ts|mts|cts)$/.exec(rest);
  const stem = m ? m[1] : rest;
  const exts = m && (m[3] === 'mjs' || m[3] === 'mts') ? ['.mts', '.mjs', '.d.mts'] : m && (m[3] === 'cjs' || m[3] === 'cts') ? ['.cts', '.cjs', '.d.cts'] : ['.ts', '.tsx', '.d.ts', '.js', '.jsx'];
  for (const root of ['src', 'source', '']) {
    for (const base of [stem, stem + '/index']) {
      for (const x of exts) {
        const f = path.join(dir, root, base + x);
        if (fs.existsSync(f) && fs.statSync(f).isFile()) return f;
      }
    }
  }
  return undefined;
}

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', () => {
  const req = JSON.parse(input);
  let ts;
  try {
    ts = loadTypeScript(req.root, [req.wsRoot]);
  } catch (e) {
    process.stdout.write(JSON.stringify({ error: `TypeScript isn't installed for this repository: ${e.message}` }));
    return;
  }
  try {
    process.stdout.write(JSON.stringify(run(ts, req)));
  } catch (e) {
    process.stdout.write(JSON.stringify({ version: ts.version, error: String((e && e.stack) || e) }));
  }
});

function run(ts, req) {
  const t0 = Date.now();
  const wsRoot = real(req.wsRoot);
  const overlays = req.overlays.map((o) => ({ dir: real(o.dir), files: new Map(Object.entries(o.files)) }));
  const packages = req.packages.map(([name, dir, main, subpaths]) => ({ name, dir: real(dir), main: main && path.join(real(dir), main), subpaths: new Map(Object.entries(subpaths || {}).map(([s, f]) => [s, path.join(real(dir), f)])) }));
  // a path inside a node_modules folder below `dir`: an installed package, never the code at `dir` itself (a library
  // repository's own node_modules holds older copies of it, installed for its tooling)
  const installedBelow = (p, dir) => under(p, dir) && p.slice(dir.length).split(/[\\/]/).includes('node_modules');
  // the old source of a path in a changed component: its text, null (not a file then), or undefined (not overlaid)
  const overlaid = (p) => {
    if (!CODE.test(p)) return undefined;
    for (const o of overlays) {
      let r = under(p, o.dir) ? p : undefined;
      if (r === undefined && fs.existsSync(p)) {
        const rp = real(p);
        if (under(rp, o.dir)) r = rp;
      }
      if (r !== undefined && installedBelow(r, o.dir)) r = undefined;
      if (r !== undefined) {
        const rel = path.relative(o.dir, r).split(path.sep).join('/');
        return o.files.has(rel) ? o.files.get(rel) : null;
      }
    }
    return undefined;
  };
  const inOverlay = (p) => overlays.some((o) => under(p, o.dir) && !installedBelow(p, o.dir));

  // the consumer's files by their compiler options: the nearest tsconfig.json up to its root
  const root = real(req.root);
  const configs = new Map();
  const optionsFor = (file) => {
    let d = path.dirname(file);
    for (;;) {
      const c = path.join(d, 'tsconfig.json');
      if (configs.has(c)) return configs.get(c);
      if (fs.existsSync(c)) {
        const read = ts.readConfigFile(c, ts.sys.readFile);
        const opts = read.error ? null : ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(c)).options;
        configs.set(c, opts);
        if (opts) return opts;
      }
      if (d === root || !under(d, root)) break;
      const up = path.dirname(d);
      if (up === d) break;
      d = up;
    }
    return null;
  };
  const defaults = {
    strict: true,
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler || ts.ModuleResolutionKind.NodeJs,
    jsx: ts.JsxEmit.ReactJSX,
    esModuleInterop: true,
    allowImportingTsExtensions: true,
    resolveJsonModule: true,
    types: [],
  };
  const fixed = (o) => ({ ...o, noEmit: true, skipLibCheck: true, incremental: false, composite: false, declaration: false, declarationMap: false, emitDeclarationOnly: false, sourceMap: false, tsBuildInfoFile: undefined, rootDir: undefined, outDir: undefined, configFilePath: undefined });
  const groups = new Map();
  const given = new Map();
  for (const f of req.files) {
    const rf = real(f);
    given.set(rf, f);
    let opts = fixed(optionsFor(rf) || defaults);
    // plain JavaScript (a published package's build output) checked as JavaScript - its types inferred; a declaration
    // file checked at all (`skipLibCheck` skips every one)
    if (!TYPED.test(rf)) opts = { ...opts, allowJs: true, checkJs: true };
    if (DECL.test(rf)) opts = { ...opts, skipLibCheck: false };
    const key = JSON.stringify(opts, Object.keys(opts).sort());
    if (!groups.has(key)) groups.set(key, { options: opts, files: [] });
    groups.get(key).files.push(rf);
  }

  const sourceCache = new Map();
  const unreached = new Set();
  const out = { version: ts.version, checked: [], diags: [], had: [], ms: {} };
  for (const g of groups.values()) judgeGroup(g);
  out.unreached = [...unreached].sort();
  out.ms.total = Date.now() - t0;
  return out;

  function makeHost(options, before, edges) {
    const host = ts.createCompilerHost(options, true);
    // a file parses (and binds) the same in every program with these options: one copy across the consumer's
    // tsconfig groups, not one per group - a repository with dozens of tsconfigs (nest) held @types/node dozens of
    // times over and ran out of memory
    const parseKey = [options.target, options.module, options.jsx, !!options.allowJs, !!options.checkJs, !!(options.strict || options.alwaysStrict), options.moduleDetection, !!options.verbatimModuleSyntax, !!options.experimentalDecorators].join('|');
    const fileExists = (p) => {
      if (before) {
        const o = overlaid(p);
        if (o !== undefined) return o !== null;
      }
      return ts.sys.fileExists(p);
    };
    const readFile = (p) => {
      if (before) {
        const o = overlaid(p);
        if (o !== undefined) return o === null ? undefined : o;
      }
      return ts.sys.readFile(p);
    };
    host.fileExists = fileExists;
    host.readFile = readFile;
    host.realpath = real;
    host.getSourceFile = (fileName, languageVersion, onError) => {
      const text = readFile(fileName);
      if (text === undefined) {
        if (onError) onError(`can't read ${fileName}`);
        return undefined;
      }
      const format = typeof languageVersion === 'object' ? languageVersion.impliedNodeFormat : undefined;
      // (an old source has a slot of its own: the next group's new program doesn't parse the new one again)
      const key = `${parseKey}\u0000${before && overlaid(fileName) !== undefined ? 'old' : ''}\u0000${fileName}\u0000${format}`;
      const hit = sourceCache.get(key);
      if (hit && hit.text === text) return hit.sf;
      const sf = ts.createSourceFile(fileName, text, languageVersion, true);
      sourceCache.set(key, { text, sf });
      return sf;
    };
    const cache = ts.createModuleResolutionCache(host.getCurrentDirectory(), (x) => host.getCanonicalFileName(x), options);
    const resolutionHost = { fileExists, readFile, realpath: real, directoryExists: (d) => ts.sys.directoryExists(d), getCurrentDirectory: () => host.getCurrentDirectory(), getDirectories: (d) => ts.sys.getDirectories(d), trace: undefined };
    // a workspace package, from outside the workspace (or into its build output): its source in the workspace
    const workspacePackage = (name) => packages.find((p) => name === p.name || name.startsWith(p.name + '/'));
    const node10 = ts.ModuleResolutionKind.Node10 || ts.ModuleResolutionKind.NodeJs;
    const BUILD = /[\\/](dist|build|lib|out|esm|cjs|types)[\\/]/;
    // a file of the package's build output: in its directory, or in a link of it (`node_modules/<name>/dist/…`, a
    // workspace link that's a directory of its own, its compiled files real ones there)
    const intoBuildOf = (file, pkg) => {
      if (under(file, pkg.dir)) return BUILD.test(file.slice(pkg.dir.length));
      const link = `${path.sep}node_modules${path.sep}${pkg.name.split('/').join(path.sep)}${path.sep}`;
      const at = file.lastIndexOf(link);
      return at >= 0 && BUILD.test(file.slice(at + link.length - 1));
    };
    const resolveOne = (name, containingFile, redirected, mode) => {
      let r = ts.resolveModuleName(name, containingFile, options, resolutionHost, cache, redirected, mode);
      const pkg = name.startsWith('.') ? undefined : workspacePackage(name);
      if (pkg) {
        // the workspace's own code: under its root, not build output, and not an installed copy in a node_modules
        // below it (an unbuilt library repository's node_modules often holds an older release of the library itself,
        // for its tooling - resolving to it judged a consumer against the wrong version)
        const ours = (f) => f && under(f, wsRoot) && !installedBelow(f, wsRoot) && !intoBuildOf(f, pkg);
        const got = r.resolvedModule && real(r.resolvedModule.resolvedFileName);
        if (!ours(got)) {
          let alt = ts.resolveModuleName(name, path.join(wsRoot, '__bitx_consumer__.ts'), options, resolutionHost, undefined, undefined, mode);
          const altFile = alt.resolvedModule && real(alt.resolvedModule.resolvedFileName);
          if (!ours(altFile)) {
            alt = undefined;
            const sub = name === pkg.name ? '.' : name.slice(pkg.name.length + 1);
            const file = sub === '.' ? pkg.main : pkg.subpaths.get(sub);
            if (file && fileExists(file)) {
              alt = { resolvedModule: { resolvedFileName: file, extension: extensionOf(file), isExternalLibraryImport: false } };
            } else {
              const a = ts.resolveModuleName(sub === '.' ? '.' : './' + sub, path.join(pkg.dir, '__bitx_consumer__.ts'), { ...options, moduleResolution: node10 }, resolutionHost);
              if (a.resolvedModule && ours(real(a.resolvedModule.resolvedFileName))) alt = a;
              // (a deep import of build output the package's manifest doesn't map - `pkg/dist/esm/x.js`, or `pkg/x.js`
              // built from `src/x.ts`: the source that builds it)
              const src = !alt && sub !== '.' ? sourceOfBuilt(pkg.dir, sub) : undefined;
              if (src) alt = { resolvedModule: { resolvedFileName: src, extension: extensionOf(src), isExternalLibraryImport: false } };
            }
          }
          if (alt && alt.resolvedModule) {
            r = { ...alt, resolvedModule: { ...alt.resolvedModule, isExternalLibraryImport: false } };
          } else {
            // (the changed code couldn't be reached from the consumer: what it imports is another copy, and both
            // programs read that one - said, not taken for "nothing breaks")
            unreached.add(name);
          }
        }
      }
      if (r.resolvedModule) {
        const file = real(r.resolvedModule.resolvedFileName);
        let e = edges.get(containingFile);
        if (!e) edges.set(containingFile, (e = new Map()));
        e.set(name, file);
      }
      return r;
    };
    const modeOf = (sf, lit) => {
      try {
        return ts.getModeForUsageLocation ? ts.getModeForUsageLocation(sf, lit, options) : undefined;
      } catch {
        return undefined;
      }
    };
    if (ts.versionMajorMinor >= '5.0') {
      host.resolveModuleNameLiterals = (lits, containingFile, redirected, _opts, containingSourceFile) => lits.map((lit) => resolveOne(lit.text, containingFile, redirected, modeOf(containingSourceFile, lit)));
    } else {
      host.resolveModuleNames = (names, containingFile, _reused, redirected) => names.map((n) => resolveOne(n, containingFile, redirected, undefined).resolvedModule);
    }
    host.resolveOne = resolveOne;
    return host;
  }

  function judgeGroup(g) {
    const edges = new Map();
    let t = Date.now();
    // the files whose imports reach a changed component, through any number of others: their imports read without
    // parsing (and not into installed packages), so only those files go into the programs
    const host = makeHost(g.options, false, edges);
    const seen = new Set();
    const queue = [...g.files];
    const ESM = ts.ModuleKind.ESNext;
    const CJS = ts.ModuleKind.CommonJS;
    while (queue.length) {
      const f = queue.pop();
      if (seen.has(f)) continue;
      seen.add(f);
      const text = ts.sys.readFile(f);
      if (text === undefined) continue;
      const pre = ts.preProcessFile(text, true, true);
      for (const imp of pre.importedFiles) {
        let r = host.resolveOne(imp.fileName, f, undefined, ESM);
        if (!r.resolvedModule) r = host.resolveOne(imp.fileName, f, undefined, CJS);
        const to = r.resolvedModule && real(r.resolvedModule.resolvedFileName);
        if (to && !seen.has(to) && !/[\\/]node_modules[\\/]/.test(to) && CODE.test(to) && !to.endsWith('.d.ts')) queue.push(to);
      }
    }
    const users = new Map();
    for (const [from, e] of edges) for (const to of e.values()) {
      if (!users.has(to)) users.set(to, new Set());
      users.get(to).add(from);
    }
    const affected = new Set();
    const stack = [];
    for (const f of new Set([...edges.keys(), ...users.keys()])) if (inOverlay(f)) { affected.add(f); stack.push(f); }
    while (stack.length) {
      const f = stack.pop();
      for (const u of users.get(f) || []) if (!affected.has(u)) { affected.add(u); stack.push(u); }
    }
    const candidates = g.files.filter((f) => affected.has(f) && !inOverlay(f));
    out.ms.graph = (out.ms.graph || 0) + Date.now() - t;
    if (!candidates.length) return;
    // (both programs have the same roots: what a program holds decides some errors - globals declared in its files)
    t = Date.now();
    const after = ts.createProgram(candidates, g.options, host);
    out.ms.afterProgram = (out.ms.afterProgram || 0) + Date.now() - t;
    t = Date.now();
    const now = new Map();
    for (const f of candidates) {
      const sf = after.getSourceFile(f);
      if (!sf) continue;
      out.checked.push(given.get(f) || f);
      const ds = after.getSemanticDiagnostics(sf).filter((d) => d.file && d.start !== undefined && d.category === ts.DiagnosticCategory.Error);
      if (ds.length) now.set(f, ds);
    }
    out.ms.afterCheck = (out.ms.afterCheck || 0) + Date.now() - t;
    if (!now.size) return;
    // the files with errors now, against the old sources: an error both have isn't the change's
    t = Date.now();
    const before = ts.createProgram(candidates, g.options, makeHost(g.options, true, new Map()));
    const checker = after.getTypeChecker();
    for (const [f, ds] of now) {
      const sf = before.getSourceFile(f);
      const file = given.get(f) || f;
      // the old sources' errors in the file. One at an error's position under its code is that error (whatever its
      // message: it prints the library's types, which an additive change rewords), one for one - settled here, so a
      // file full of errors it always had (types not installed) costs no attribution and sends nothing back; which
      // of the rest the old sources had too is the caller's to match (`consumers::new_errors`: the same rule first,
      // then by message, statement and node)
      const at = new Map();
      const had = [];
      for (const d of sf ? before.getSemanticDiagnostics(sf) : []) {
        if (d.start === undefined || d.category !== ts.DiagnosticCategory.Error) continue;
        const k = `${d.start}:${d.code}`;
        at.set(k, (at.get(k) || 0) + 1);
        had.push(d);
      }
      const fresh = [];
      for (const d of ds) {
        const k = `${d.start}:${d.code}`;
        if (at.get(k) > 0) at.set(k, at.get(k) - 1);
        else fresh.push(d);
      }
      if (!fresh.length) continue;
      // (the old errors left over: those no error now took)
      for (const d of had) {
        const k = `${d.start}:${d.code}`;
        if (at.get(k) > 0) {
          at.set(k, at.get(k) - 1);
          out.had.push({ file, start: d.start, code: d.code, norm: normalMessage(d), statement: statementAt(d.file, d.start), node: nodeOf(d) });
        }
      }
      for (const d of fresh) {
        const { spec, exp } = attribute(d.file, d.start, checker, edges, affected);
        const msg = ts.flattenDiagnosticMessageText(d.messageText, ' ');
        out.diags.push({
          file,
          line: d.file.getLineAndCharacterOfPosition(d.start).line + 1,
          code: d.code,
          msg: msg.slice(0, 300),
          spec,
          export: exp,
          erased: !TYPED.test(f) && erased(d.file, d.start, d.code, checker),
          start: d.start,
          norm: normalMessage(d),
          statement: statementAt(d.file, d.start),
          node: nodeOf(d),
        });
      }
    }
    out.ms.before = (out.ms.before || 0) + Date.now() - t;
  }

  // the node an error is about, as `start:end`: the call a wrong argument count is about (TypeScript reports one on
  // the first excess argument, which moves when the callee takes another optional parameter), else the assignment
  // holding it
  function nodeOf(d) {
    if (d.code !== 2554 && d.code !== 2555) return assignmentAt(d.file, d.start);
    const got = /but got (\d+)/.exec(ts.flattenDiagnosticMessageText(d.messageText, ' '));
    return callAt(d.file, d.start, got ? Number(got[1]) : undefined);
  }

  // the call or `new` whose argument count an error at a position is about: the innermost holding the position that
  // passes as many arguments as the error says it got (`got`) - in `h(f(1))` an error at `f` is f's, never h's; in
  // `f(1, g())` the excess TypeScript puts on `g()` is f's, never g's. A call spreading an argument passes a count
  // syntax can't tell: the innermost without a spread that matches, else the innermost call.
  function callAt(sf, pos, got) {
    let innermost;
    for (let n = nodeAt(sf, pos); n && n !== sf; n = n.parent) {
      if (!ts.isCallExpression(n) && !ts.isNewExpression(n)) continue;
      innermost = innermost || n;
      const args = n.arguments || [];
      if (got !== undefined && args.length === got && !args.some(ts.isSpreadElement)) return `${n.getStart(sf)}:${n.getEnd()}`;
    }
    return innermost ? `${innermost.getStart(sf)}:${innermost.getEnd()}` : assignmentAt(sf, pos);
  }

  // the assignment holding a position, as `start:end` - the declaration, property, attribute, parameter or JSX
  // element whose value TypeScript failed to assign (one failure is reported on the declaration or on a property of
  // it, by how TypeScript elaborates); the statement when none holds it
  function assignmentAt(sf, pos) {
    let n = nodeAt(sf, pos);
    while (n && n !== sf) {
      if (ts.isVariableDeclaration(n) || ts.isPropertyAssignment(n) || ts.isShorthandPropertyAssignment(n) || ts.isSpreadAssignment(n) || ts.isJsxAttribute(n) || ts.isJsxSpreadAttribute(n) || ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n) || ts.isParameter(n) || ts.isBindingElement(n) || ts.isPropertyDeclaration(n) || (ts.isBinaryExpression(n) && n.operatorToken.kind === ts.SyntaxKind.EqualsToken)) {
        return `${n.getStart(sf)}:${n.getEnd()}`;
      }
      const p = n.parent;
      if (!p || ts.isSourceFile(p) || ts.isBlock(p) || ts.isModuleBlock(p) || ts.isCaseClause(p) || ts.isDefaultClause(p) || ts.isClassElement(n) || ts.isTypeElement(n)) break;
      n = p;
    }
    return n ? `${n.getStart(sf)}:${n.getEnd()}` : '';
  }

  // the statement holding a position (a class's or an interface's member, not the whole declaration), as
  // `start:end`: the consumer's file is the same text in both programs
  function statementAt(sf, pos) {
    let n = nodeAt(sf, pos);
    while (n && n !== sf) {
      const p = n.parent;
      if (!p || ts.isSourceFile(p) || ts.isBlock(p) || ts.isModuleBlock(p) || ts.isCaseClause(p) || ts.isDefaultClause(p) || ts.isClassElement(n) || ts.isTypeElement(n)) break;
      n = p;
    }
    return n ? `${n.getStart(sf)}:${n.getEnd()}` : '';
  }

  // an error's message, for matching it against the old sources' errors: its whole chain on one line, without the
  // paths in `import("…")` types
  // (a long one - a large type printed - as its start, length and hash: compared, never read)
  function normalMessage(d) {
    const m = ts.flattenDiagnosticMessageText(d.messageText, ' ').replace(/import\("[^"]*"[^)]*\)/g, 'import(…)').replace(/\s+/g, ' ').trim();
    if (m.length <= 300) return m;
    let h = 0x811c9dc5;
    for (let i = 0; i < m.length; i++) h = Math.imul(h ^ m.charCodeAt(i), 0x01000193) >>> 0;
    return `${m.slice(0, 200)}… (${m.length}, ${h.toString(16)})`;
  }

  // Whether an error in plain JavaScript rests on a type JavaScript erased - a generic's type argument
  // (`new Observable<void>` is `new Observable`: its `T` is `unknown`, and `subscriber.next()` misses an argument
  // typed code never had to pass), a contextual type, an `unknown`/`any` inferred where typed code had one. An export
  // or module that's gone doesn't; a member gone from a type that names nothing inferred doesn't; a call short of an
  // argument doesn't when no parameter of the function it calls is typed by a type parameter.
  function erased(sf, pos, code, checker) {
    if ([2305, 2307, 2614, 2724].includes(code)) return false;
    const inferred = (s) => /\b(unknown|any)\b/.test(s);
    let n = nodeAt(sf, pos);
    try {
      if (code === 2339 || code === 2551) {
        while (n && n !== sf && !ts.isPropertyAccessExpression(n)) n = n.parent;
        if (!n || n === sf) return true;
        const t = checker.getTypeAtLocation(n.expression);
        return !t || hasTypeParameter(t, 0) || !!(t.flags & (ts.TypeFlags.Any | ts.TypeFlags.Unknown)) || inferred(checker.typeToString(t));
      }
      if (code === 2554 || code === 2555) {
        while (n && n !== sf && !ts.isCallExpression(n) && !ts.isNewExpression(n)) n = n.parent;
        if (!n || n === sf) return true;
        const sig = checker.getResolvedSignature(n);
        const decl = sig && sig.declaration;
        if (!decl || !decl.parameters) return true;
        const generic = checker.getSignatureFromDeclaration(decl);
        if (!generic) return true;
        if (generic.typeParameters && generic.typeParameters.length) return true;
        return generic.parameters.some((p) => hasTypeParameter(checker.getTypeOfSymbolAtLocation(p, decl), 0));
      }
    } catch {
      return true;
    }
    return true;
  }

  // a type parameter in a type - the type itself, a union's or intersection's member, a type argument
  function hasTypeParameter(t, depth) {
    if (!t || depth > 3) return false;
    if (t.flags & ts.TypeFlags.TypeParameter) return true;
    if (t.types && t.types.some((x) => hasTypeParameter(x, depth + 1))) return true;
    const args = t.aliasTypeArguments || t.resolvedTypeArguments || [];
    return args.some((x) => hasTypeParameter(x, depth + 1));
  }

  // what the error is a use of: the nearest import (from a module that reaches a change) named around it - the
  // element, call or access it's in, else anywhere in its statement, else the file's first such import
  function attribute(sf, pos, checker, edges, affected) {
    const resolved = edges.get(sf.fileName) || new Map();
    const importOf = (id) => {
      if (!id || !ts.isIdentifier(id)) return undefined;
      let sym;
      try {
        sym = checker.getSymbolAtLocation(id);
      } catch {
        return undefined;
      }
      const decl = sym && sym.declarations && sym.declarations[0];
      if (!decl) return undefined;
      let imp;
      let exp;
      if (ts.isImportSpecifier(decl)) {
        imp = decl.parent.parent.parent;
        exp = (decl.propertyName || decl.name).text;
      } else if (ts.isImportClause(decl)) {
        imp = decl.parent;
        exp = 'default';
      } else if (ts.isNamespaceImport(decl)) {
        imp = decl.parent.parent;
        exp = ts.isPropertyAccessExpression(id.parent) && id.parent.expression === id ? id.parent.name.text : ts.isQualifiedName(id.parent) && id.parent.left === id ? id.parent.right.text : '*';
      } else {
        return undefined;
      }
      if (!imp || !ts.isImportDeclaration(imp) || !ts.isStringLiteral(imp.moduleSpecifier)) return undefined;
      const spec = imp.moduleSpecifier.text;
      const file = resolved.get(spec);
      if (!file || !affected.has(file)) return undefined;
      return { spec, exp };
    };
    const named = (n) => {
      if (ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) return [leftmost(n.tagName)];
      if (ts.isCallExpression(n) || ts.isNewExpression(n)) return [leftmost(n.expression)];
      if (ts.isPropertyAccessExpression(n)) return [leftmost(n.expression)];
      if (ts.isTypeReferenceNode(n)) return [leftmost(n.typeName)];
      if (ts.isIdentifier(n)) return [n];
      return [];
    };
    let n = nodeAt(sf, pos);
    let statement;
    while (n && n !== sf) {
      for (const id of named(n)) {
        const hit = importOf(id);
        if (hit) return hit;
      }
      const p = n.parent;
      if (p && (ts.isSourceFile(p) || ts.isBlock(p) || ts.isModuleBlock(p) || ts.isCaseClause(p) || ts.isDefaultClause(p) || ts.isClassElement(n) || ts.isTypeElement(n))) statement = statement || n;
      if (n.parent === sf) break;
      n = n.parent;
    }
    const scan = (node) => {
      let found;
      const visit = (x) => {
        if (found) return;
        if (ts.isIdentifier(x)) found = importOf(x);
        else ts.forEachChild(x, visit);
      };
      visit(node);
      return found;
    };
    for (const s of [statement, n]) {
      const hit = s && scan(s);
      if (hit) return hit;
    }
    for (const st of sf.statements) {
      if (!ts.isImportDeclaration(st) || !ts.isStringLiteral(st.moduleSpecifier)) continue;
      const file = resolved.get(st.moduleSpecifier.text);
      if (file && affected.has(file)) {
        const c = st.importClause;
        const first = c && (c.name ? 'default' : c.namedBindings && ts.isNamedImports(c.namedBindings) && c.namedBindings.elements[0] ? (c.namedBindings.elements[0].propertyName || c.namedBindings.elements[0].name).text : '*');
        return { spec: st.moduleSpecifier.text, exp: first || '*' };
      }
    }
    return { spec: '', exp: '' };
  }

  function extensionOf(f) {
    for (const x of ['.d.ts', '.d.mts', '.d.cts', '.tsx', '.ts', '.mts', '.cts', '.jsx', '.js', '.mjs', '.cjs', '.json']) if (f.endsWith(x)) return x;
    return '.ts';
  }

  function leftmost(e) {
    while (e) {
      if (ts.isIdentifier(e)) return e;
      if (ts.isPropertyAccessExpression(e)) e = e.expression;
      else if (ts.isQualifiedName(e)) e = e.left;
      else if (ts.isJsxNamespacedName && ts.isJsxNamespacedName(e)) return undefined;
      else if (ts.isParenthesizedExpression(e) || ts.isNonNullExpression(e) || ts.isAsExpression(e)) e = e.expression;
      else return undefined;
    }
    return undefined;
  }

  function nodeAt(sf, pos) {
    let found = sf;
    const visit = (n) => {
      if (pos >= n.getStart(sf) && pos < n.getEnd()) {
        found = n;
        ts.forEachChild(n, visit);
      }
    };
    ts.forEachChild(sf, visit);
    return found;
  }
}
