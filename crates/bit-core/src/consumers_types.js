// @bit-no-check - runs with the consumer's (else the workspace's) typescript: not bit-core's own dependency
// bitx impact --repo worker: which of a consumer's files stop compiling because of the workspace's changes, and where.
// The consumer's code is type-checked twice with its own compiler options (the nearest tsconfig.json, else strict
// defaults): once against the workspace as it is now, and once with the changed components' files as they were
// (their old sources read in place of the new ones - every other file, and every module resolution, the same).
// Only the files whose imports reach a changed component are checked, and only those with errors now are checked
// against the old sources; an error at a position and code the old sources have too isn't the change's.
// TypeScript 5/6 runs in this process; TypeScript 7.1 on through its API (`typescript/sync`: tsc processes answering
// over stdio), the old sources through its file system callbacks.
// stdin: {"root", "files": [abs], "wsRoot", "outside": bool, "packages": [[name, dir, main|null]],
//         "overlays": [{"dir": abs, "files": {rel: text}}]}
//   → stdout: {"version", "checked": [abs], "diags": [{"file", "line", "code", "msg", "spec", "export"}], "ms": {}}
'use strict';
const { createRequire } = require('module');
const fs = require('fs');
const path = require('path');

// The consumer's (else the workspace's) TypeScript: `{ ts }` for TypeScript 5/6's compiler API in this process, or
// `{ native }` for TypeScript 7.1 on, whose API is a tsc process. A TypeScript with neither (7.0 ships no API) is
// passed over for the next root's.
function loadTypeScript(roots) {
  let last;
  for (const root of roots) {
    try {
      const from = createRequire(path.join(root, 'package.json'));
      const ts = from('typescript');
      if (typeof ts.createProgram === 'function') return { ts };
      let sync = null;
      try {
        sync = from('typescript/sync');
      } catch {}
      if (sync && typeof sync.API === 'function') {
        return { native: { S: sync, ast: from('typescript/ast'), is: from('typescript/ast/is'), serverFS: from('typescript/fs').serverFS, version: ts.version } };
      }
      last = new Error(`TypeScript ${ts.version} has no compiler API: 7.0 ships none, 7.1 adds one`);
    } catch (e) {
      last = last || e;
    }
  }
  for (const root of roots) {
    try {
      const bit = fs.realpathSync(path.join(root, 'node_modules', '@teambit', 'bit'));
      const tsAspect = require.resolve('@teambit/typescript', { paths: [bit] });
      return { ts: require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] })) };
    } catch (e) {
      last = last || e;
    }
  }
  throw last || new Error('no typescript');
}

const CODE = /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs)$/;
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

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', () => {
  const req = JSON.parse(input);
  let loaded;
  try {
    loaded = loadTypeScript([req.root, req.wsRoot]);
  } catch (e) {
    process.stdout.write(JSON.stringify({ error: `typescript isn't installed: ${e.message}` }));
    return;
  }
  const version = loaded.ts ? loaded.ts.version : loaded.native.version;
  try {
    process.stdout.write(JSON.stringify(loaded.ts ? run(loaded.ts, req) : runNative(loaded.native, req)));
  } catch (e) {
    process.stdout.write(JSON.stringify({ version, error: String((e && e.stack) || e) }));
  }
});

// What both backends start from: the changed components' old sources by path, the workspace's packages, the
// consumer's root
function prepare(req) {
  const wsRoot = real(req.wsRoot);
  const overlays = req.overlays.map((o) => ({ dir: real(o.dir), files: new Map(Object.entries(o.files)) }));
  const packages = req.packages.map(([name, dir, main]) => ({ name, dir: real(dir), main: main && path.join(real(dir), main) }));
  // the old source of a path in a changed component: its text, null (not a file then), or undefined (not overlaid)
  const overlaid = (p) => {
    if (!CODE.test(p)) return undefined;
    for (const o of overlays) {
      let r = under(p, o.dir) ? p : undefined;
      if (r === undefined && fs.existsSync(p)) {
        const rp = real(p);
        if (under(rp, o.dir)) r = rp;
      }
      if (r !== undefined) {
        const rel = path.relative(o.dir, r).split(path.sep).join('/');
        return o.files.has(rel) ? o.files.get(rel) : null;
      }
    }
    return undefined;
  };
  const inOverlay = (p) => overlays.some((o) => under(p, o.dir));
  return { wsRoot, packages, overlaid, inOverlay, root: real(req.root) };
}

// a file's nearest tsconfig.json, up to the consumer's root - its options as `read` parses them (null: it can't)
function nearestConfig(file, root, configs, read) {
  let d = path.dirname(file);
  for (;;) {
    const c = path.join(d, 'tsconfig.json');
    if (configs.has(c)) return configs.get(c);
    if (fs.existsSync(c)) {
      const opts = read(c);
      configs.set(c, opts);
      if (opts) return opts;
    }
    if (d === root || !under(d, root)) break;
    const up = path.dirname(d);
    if (up === d) break;
    d = up;
  }
  return null;
}

// the consumer's files by their compiler options (`optionsFor` a file, else `defaults`), made fit for checking only
function groupFiles(req, optionsFor, defaults) {
  const fixed = (o) => ({ ...o, noEmit: true, skipLibCheck: true, incremental: false, composite: false, declaration: false, declarationMap: false, emitDeclarationOnly: false, sourceMap: false, tsBuildInfoFile: undefined, rootDir: undefined, outDir: undefined, configFilePath: undefined });
  const groups = new Map();
  const given = new Map();
  for (const f of req.files) {
    const rf = real(f);
    given.set(rf, f);
    const opts = fixed(optionsFor(rf) || defaults);
    const key = JSON.stringify(opts, Object.keys(opts).sort());
    if (!groups.has(key)) groups.set(key, { options: opts, files: [] });
    groups.get(key).files.push(rf);
  }
  return { groups, given };
}

// the files whose imports reach a changed component, through any number of others (`edges`: a file → its imports,
// each to the file it resolved to)
function affectedBy(edges, inOverlay) {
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
  return affected;
}

// a workspace package an import names (`name`, `name/sub`)
const workspacePackageOf = (packages, name) => packages.find((p) => name === p.name || name.startsWith(p.name + '/'));
const BUILD = /[\\/](dist|build|lib|out|esm|cjs|types)[\\/]/;
// a file of the package's build output: in its directory, or in a link of it (`node_modules/<name>/dist/…`, a
// workspace link that's a directory of its own, its compiled files real ones there)
function intoBuildOf(file, pkg) {
  if (under(file, pkg.dir)) return BUILD.test(file.slice(pkg.dir.length));
  const link = `${path.sep}node_modules${path.sep}${pkg.name.split('/').join(path.sep)}${path.sep}`;
  const at = file.lastIndexOf(link);
  return at >= 0 && BUILD.test(file.slice(at + link.length - 1));
}

function run(ts, req) {
  const t0 = Date.now();
  const { wsRoot, packages, overlaid, inOverlay, root } = prepare(req);
  const configs = new Map();
  const optionsFor = (file) => nearestConfig(file, root, configs, (c) => {
    const read = ts.readConfigFile(c, ts.sys.readFile);
    return read.error ? null : ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(c)).options;
  });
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
  const { groups, given } = groupFiles(req, optionsFor, defaults);
  const guards = inProcessGuards(ts);

  const sourceCache = new Map();
  const out = { version: ts.version, checked: [], diags: [], ms: {} };
  for (const [k, g] of groups) judgeGroup(g, k);
  out.ms.total = Date.now() - t0;
  return out;

  function makeHost(options, before, edges, gkey) {
    const host = ts.createCompilerHost(options, true);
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
      const key = `${gkey}\u0000${fileName}\u0000${format}`;
      const hit = sourceCache.get(key);
      if (hit && hit.text === text) return hit.sf;
      const sf = ts.createSourceFile(fileName, text, languageVersion, true);
      sourceCache.set(key, { text, sf });
      return sf;
    };
    const cache = ts.createModuleResolutionCache(host.getCurrentDirectory(), (x) => host.getCanonicalFileName(x), options);
    const resolutionHost = { fileExists, readFile, realpath: real, directoryExists: (d) => ts.sys.directoryExists(d), getCurrentDirectory: () => host.getCurrentDirectory(), getDirectories: (d) => ts.sys.getDirectories(d), trace: undefined };
    // a workspace package, from outside the workspace (or into its build output): its source in the workspace
    const node10 = ts.ModuleResolutionKind.Node10 || ts.ModuleResolutionKind.NodeJs;
    const resolveOne = (name, containingFile, redirected, mode) => {
      let r = ts.resolveModuleName(name, containingFile, options, resolutionHost, cache, redirected, mode);
      const pkg = name.startsWith('.') ? undefined : workspacePackageOf(packages, name);
      if (pkg) {
        const got = r.resolvedModule && real(r.resolvedModule.resolvedFileName);
        const intoBuild = got && intoBuildOf(got, pkg);
        if (!got || !under(got, wsRoot) || intoBuild) {
          let alt = ts.resolveModuleName(name, path.join(wsRoot, '__bitx_consumer__.ts'), options, resolutionHost, undefined, undefined, mode);
          const altFile = alt.resolvedModule && real(alt.resolvedModule.resolvedFileName);
          if (!altFile || !under(altFile, wsRoot) || intoBuildOf(altFile, pkg)) {
            alt = undefined;
            if (name === pkg.name && pkg.main && fileExists(pkg.main)) {
              alt = { resolvedModule: { resolvedFileName: pkg.main, extension: extensionOf(pkg.main), isExternalLibraryImport: false } };
            } else {
              const sub = name === pkg.name ? '.' : './' + name.slice(pkg.name.length + 1);
              const a = ts.resolveModuleName(sub, path.join(pkg.dir, '__bitx_consumer__.ts'), { ...options, moduleResolution: node10 }, resolutionHost);
              if (a.resolvedModule) alt = a;
            }
          }
          if (alt && alt.resolvedModule) {
            r = { ...alt, resolvedModule: { ...alt.resolvedModule, isExternalLibraryImport: false } };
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

  function judgeGroup(g, gkey) {
    const edges = new Map();
    let t = Date.now();
    // the files whose imports reach a changed component, through any number of others: their imports read without
    // parsing (and not into installed packages), so only those files go into the programs
    const host = makeHost(g.options, false, edges, gkey);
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
    const affected = affectedBy(edges, inOverlay);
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
    const before = ts.createProgram(candidates, g.options, makeHost(g.options, true, new Map(), gkey));
    const checker = after.getTypeChecker();
    for (const [f, ds] of now) {
      const sf = before.getSourceFile(f);
      const had = new Map();
      for (const d of sf ? before.getSemanticDiagnostics(sf) : []) {
        if (d.start === undefined) continue;
        const k = `${d.start}:${d.code}`;
        had.set(k, (had.get(k) || 0) + 1);
      }
      for (const d of ds) {
        const k = `${d.start}:${d.code}`;
        if (had.get(k) > 0) {
          had.set(k, had.get(k) - 1);
          continue;
        }
        const { spec, exp } = attribute(guards, d.file, d.start, checker, edges, affected);
        out.diags.push({
          file: given.get(f) || f,
          line: d.file.getLineAndCharacterOfPosition(d.start).line + 1,
          code: d.code,
          msg: ts.flattenDiagnosticMessageText(d.messageText, ' ').slice(0, 300),
          spec,
          export: exp,
        });
      }
    }
    out.ms.before = (out.ms.before || 0) + Date.now() - t;
  }
}

// TypeScript 7.1 on, through its API. Three tsc processes: the workspace as it is, the same with the changed
// components' old sources read in place of theirs (its file system callbacks), and one that resolves modules for the
// other two's resolution callbacks (a process can't be asked while it waits on its own callback). The programs hold
// the consumer's files (TypeScript 7 parses and checks them natively), their imports read from the programs.
function runNative(N, req) {
  const t0 = Date.now();
  const { S, ast, is, serverFS } = N;
  const { wsRoot, packages, overlaid, inOverlay, root } = prepare(req);
  const apis = [];
  const open = (opts) => {
    const api = new S.API({ cwd: root, ...opts });
    apis.push(api);
    return api;
  };
  try {
    const now = open({});
    const old = open({
      fs: {
        readFile: (f) => {
          const o = overlaid(f);
          return o === undefined ? serverFS.useOS : o === null ? undefined : o;
        },
        fileExists: (f) => {
          const o = overlaid(f);
          return o === undefined ? serverFS.useOS : o !== null;
        },
        // (an old source that's no file now: a stat that doesn't ask the disk)
        stat: (f) => (overlaid(f) ? serverFS.fakeStat : serverFS.useOS),
        directoryExists: serverFS.useOS,
        getAccessibleEntries: serverFS.useOS,
        realpath: serverFS.useOS,
        writeFile: serverFS.noop,
        removeFile: serverFS.noop,
      },
    });
    const helper = open({});
    const configs = new Map();
    const optionsFor = (file) => nearestConfig(file, root, configs, (c) => {
      try {
        return now.parseConfigFile(c).options;
      } catch {
        return null;
      }
    });
    // (the API takes its enums' numbers: the defaults as TypeScript parses them)
    const defaults = now.parseJsonConfigFileContent({ compilerOptions: { strict: true, target: 'es2022', module: 'esnext', moduleResolution: 'bundler', jsx: 'react-jsx', esModuleInterop: true, allowImportingTsExtensions: true, resolveJsonModule: true, types: [] } }, { configDirectory: root }).options;
    const { groups, given } = groupFiles(req, optionsFor, defaults);
    const guards = nativeGuards(is, ast);
    const out = { version: N.version, checked: [], diags: [], ms: {} };
    for (const g of groups.values()) judgeGroup(g);
    out.ms.total = Date.now() - t0;
    return out;

    function judgeGroup(g) {
      let t = Date.now();
      const plain = helper.createModuleResolver(g.options);
      // TypeScript's resolution - but a workspace package's build output, or its copy outside the workspace, is its
      // source in the workspace (as the in-process host's resolveOne). A callback resolves every import: one it leaves
      // out is unresolved.
      const resolver = (api, before) => api.createModuleResolver(g.options, {
        resolveModuleName: (name, dir, mode) => {
          const exists = (f) => {
            const o = before ? overlaid(f) : undefined;
            return o !== undefined ? o !== null : fs.existsSync(f);
          };
          let r = plain.resolveModuleName(name, dir, mode).resolvedModule;
          const pkg = name.startsWith('.') ? undefined : workspacePackageOf(packages, name);
          if (pkg) {
            const got = r && real(r.resolvedFileName);
            if (!got || !under(got, wsRoot) || intoBuildOf(got, pkg)) {
              let alt = plain.resolveModuleName(name, wsRoot, mode).resolvedModule;
              const altFile = alt && real(alt.resolvedFileName);
              if (!altFile || !under(altFile, wsRoot) || intoBuildOf(altFile, pkg)) {
                alt = undefined;
                if (name === pkg.name && pkg.main && exists(pkg.main)) alt = { resolvedFileName: pkg.main };
                else alt = plain.resolveModuleName(name === pkg.name ? '.' : './' + name.slice(pkg.name.length + 1), pkg.dir, mode).resolvedModule;
              }
              if (alt) r = alt;
            }
          }
          return r ? { resolvedFileName: r.resolvedFileName, ...(r.packageId ? { packageId: r.packageId } : {}) } : undefined;
        },
      });
      const after = now.createProgram(g.files, g.options, { moduleResolver: resolver(now, false) });
      out.ms.afterProgram = (out.ms.afterProgram || 0) + Date.now() - t;
      t = Date.now();
      // each of the consumer's files' imports (not an installed package's), to the files the program resolved them to
      const edges = new Map();
      for (const f of after.getSourceFileNames()) {
        if (/[\\/]node_modules[\\/]/.test(f) || !CODE.test(f) || f.endsWith('.d.ts')) continue;
        const sf = after.getSourceFile(f);
        if (!sf) continue;
        const e = new Map();
        const visit = (n) => {
          const spec = specifierOf(guards, n);
          if (spec) {
            let r;
            try {
              r = after.getResolvedModuleFromModuleSpecifier(spec);
            } catch {}
            if (r && r.resolvedFileName) e.set(spec.text, real(r.resolvedFileName));
          }
          n.forEachChild(visit);
        };
        sf.forEachChild(visit);
        for (const key of new Set([sf.fileName, real(sf.fileName)])) edges.set(key, e);
      }
      const affected = affectedBy(edges, inOverlay);
      const candidates = g.files.filter((f) => affected.has(f) && !inOverlay(f));
      out.ms.graph = (out.ms.graph || 0) + Date.now() - t;
      if (!candidates.length) return;
      t = Date.now();
      const errors = (program, f) => program.getSemanticDiagnostics(f).filter((d) => d.category === S.DiagnosticCategory.Error && d.pos !== undefined);
      const nowErrors = new Map();
      for (const f of candidates) {
        const sf = after.getSourceFile(f);
        if (!sf) continue;
        out.checked.push(given.get(f) || f);
        const ds = errors(after, f);
        if (ds.length) nowErrors.set(f, { sf, ds });
      }
      out.ms.afterCheck = (out.ms.afterCheck || 0) + Date.now() - t;
      if (!nowErrors.size) return;
      // the files with errors now, against the old sources (the same roots): an error both have isn't the change's
      t = Date.now();
      const before = old.createProgram(g.files, g.options, { moduleResolver: resolver(old, true) });
      const checker = after.getProject().checker;
      for (const [f, { sf, ds }] of nowErrors) {
        const had = new Map();
        for (const d of errors(before, f)) {
          const k = `${d.pos}:${d.code}`;
          had.set(k, (had.get(k) || 0) + 1);
        }
        for (const d of ds) {
          const k = `${d.pos}:${d.code}`;
          if (had.get(k) > 0) {
            had.set(k, had.get(k) - 1);
            continue;
          }
          const { spec, exp } = attribute(guards, sf, d.pos, checker, edges, affected);
          out.diags.push({ file: given.get(f) || f, line: d.startPosition.line + 1, code: d.code, msg: String(d.text).slice(0, 300), spec, export: exp });
        }
      }
      out.ms.before = (out.ms.before || 0) + Date.now() - t;
    }
  } finally {
    for (const api of apis) {
      try {
        api.close();
      } catch {}
    }
  }
}

// a module specifier a node holds: an import's or export's, `import x = require(…)`'s, `import(…)`'s, `require(…)`'s
function specifierOf(ts, n) {
  if ((ts.isImportDeclaration(n) || ts.isExportDeclaration(n)) && n.moduleSpecifier && ts.isStringLiteral(n.moduleSpecifier)) return n.moduleSpecifier;
  if (ts.isExternalModuleReference(n) && n.expression && ts.isStringLiteral(n.expression)) return n.expression;
  if (ts.isCallExpression(n) && n.arguments && n.arguments.length === 1 && ts.isStringLiteral(n.arguments[0])) {
    const callee = n.expression;
    if (callee.kind === ts.SyntaxKind.ImportKeyword || (ts.isIdentifier(callee) && callee.text === 'require')) return n.arguments[0];
  }
  return undefined;
}

// TypeScript 5/6's node tests and walk, for `attribute`
function inProcessGuards(ts) {
  return Object.assign(Object.create(ts), { declarationOf: (sym) => sym && sym.declarations && sym.declarations[0] });
}

// TypeScript 7's: its node tests (`typescript/ast/is`), the two it has none for by their kinds, its nodes' own walk,
// and a symbol's declaration from its handle
function nativeGuards(is, ast) {
  const K = ast.SyntaxKind;
  const kinds = (...names) => {
    const set = new Set(names.map((n) => K[n]).filter((k) => k !== undefined));
    return (n) => !!n && set.has(n.kind);
  };
  return {
    ...is,
    SyntaxKind: K,
    isClassElement: kinds('PropertyDeclaration', 'MethodDeclaration', 'Constructor', 'GetAccessor', 'SetAccessor', 'IndexSignature', 'ClassStaticBlockDeclaration', 'SemicolonClassElement'),
    isTypeElement: kinds('PropertySignature', 'MethodSignature', 'CallSignature', 'ConstructSignature', 'IndexSignature', 'GetAccessor', 'SetAccessor'),
    forEachChild: (n, f) => n.forEachChild(f),
    declarationOf: (sym) => {
      const handle = sym && sym.declarations && sym.declarations[0];
      return handle ? handle.resolve() : undefined;
    },
  };
}

// what the error is a use of: the nearest import (from a module that reaches a change) named around it - the
// element, call or access it's in, else anywhere in its statement, else the file's first such import
// (`ts`: a backend's node tests and walk)
function attribute(ts, sf, pos, checker, edges, affected) {
  const resolved = edges.get(sf.fileName) || new Map();
  const importOf = (id) => {
    if (!id || !ts.isIdentifier(id)) return undefined;
    let sym;
    try {
      sym = checker.getSymbolAtLocation(id);
    } catch {
      return undefined;
    }
    let decl;
    try {
      decl = ts.declarationOf(sym);
    } catch {
      return undefined;
    }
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
    if (ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) return [leftmost(ts, n.tagName)];
    if (ts.isCallExpression(n) || ts.isNewExpression(n)) return [leftmost(ts, n.expression)];
    if (ts.isPropertyAccessExpression(n)) return [leftmost(ts, n.expression)];
    if (ts.isTypeReferenceNode(n)) return [leftmost(ts, n.typeName)];
    if (ts.isIdentifier(n)) return [n];
    return [];
  };
  let n = nodeAt(ts, sf, pos);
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

function leftmost(ts, e) {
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

function nodeAt(ts, sf, pos) {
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
