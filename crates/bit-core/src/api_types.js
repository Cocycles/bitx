// @bit-no-check - runs with the workspace's typescript (resolved from its dirs): not bit-core's own dependency
// bitx api --diff worker: TypeScript's verdict on the API changes syntax can't judge (a type that changed, or was
// inferred and is now written out). Each component's two versions go into one program; each change's export (or
// member) is looked up in both, and TypeScript's assignability answers whether the new type still fits where the
// old one was used - and, for a shape consumers also create (an interface, a type), the other way round.
// stdin: {"root", "items": [{"id", "project": path|null, "oldMain": abs, "newMain": abs, "oldRoot": abs, "newRoot": abs,
//          "changes": [{"name", "orig", "kind", "parentKind": string|null, "change": "added"|"removed"|"changed"}]}]}
//   → stdout: {"version", "results": [{"id", "name", "kind", "verdict", "reason"}], "errors": [{"id", "error"}]}
'use strict';
const { createRequire } = require('module');
const fs = require('fs');
const path = require('path');

// (`typescript` 7 is the native compiler: its package exports no compiler API - its JavaScript one beside it is used)
function loadTypeScript(root) {
  const fromRoot = createRequire(path.join(root, 'package.json'));
  for (const name of ['typescript', '@typescript/typescript6', 'typescript6']) {
    try {
      const ts = fromRoot(name);
      if (ts && typeof ts.createProgram === 'function') return ts;
    } catch {}
  }
  const bit = fs.realpathSync(path.join(root, 'node_modules', '@teambit', 'bit'));
  const tsAspect = require.resolve('@teambit/typescript', { paths: [bit] });
  return require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] }));
}

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', () => {
  const { root, items } = JSON.parse(input);
  let ts;
  try {
    ts = loadTypeScript(root);
  } catch (e) {
    process.stdout.write(JSON.stringify({ version: '', results: [], errors: [{ id: '*', error: `typescript isn't installed in the workspace: ${e.message}` }] }));
    return;
  }
  const results = [];
  const errors = [];
  // (how long creating the programs and judging in them took, for the log)
  const timings = { program: 0, judge: 0 };
  // one program for every item sharing a tsconfig: TypeScript, the lib and the dependencies' types (React's…) are
  // loaded once, not once per component
  const groups = new Map();
  for (const item of items) {
    const key = item.project || '';
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(item);
  }
  for (const [project, group] of groups) {
    let program;
    const started = Date.now();
    try {
      const opts = options(ts, project || null);
      const trees = [...new Set(group.flatMap((i) => [i.oldRoot, i.newRoot]).filter(Boolean))];
      const host = cachingHost(ts, opts, trees);
      const shared = shareIdentical(ts, opts, host, group);
      for (const item of group) item.sharedNew = shared;
      program = ts.createProgram([...new Set(group.flatMap((i) => [i.oldMain, i.newMain]))], opts, host);
    } catch (e) {
      for (const item of group) errors.push({ id: item.id, error: String((e && e.stack) || e) });
      continue;
    }
    const judging = Date.now();
    timings.program += judging - started;
    for (const item of group) {
      try {
        results.push(...judge(ts, item, program));
      } catch (e) {
        errors.push({ id: item.id, error: String((e && e.stack) || e) });
      }
    }
    timings.judge += Date.now() - judging;
  }
  process.stdout.write(JSON.stringify({ version: ts.version, results, errors, timings }));
});

// TypeScript's own compiler host, its lookups of what's on disk answered once each: resolving every file's imports
// asks about the same files and directories many times over (nothing changes on disk while the worker runs)
function cachingHost(ts, opts, trees) {
  const host = ts.createCompilerHost(opts);
  const once = (f) => {
    const answers = new Map();
    return (x) => {
      if (!answers.has(x)) answers.set(x, f(x));
      return answers.get(x);
    };
  };
  host.fileExists = once(host.fileExists.bind(host));
  host.directoryExists = host.directoryExists && once(host.directoryExists.bind(host));
  host.realpath = host.realpath && once(host.realpath.bind(host));
  // the two versions' unique symbols made one: each read as a string literal type naming where it's declared (its
  // package and file, its name) - the same in both versions
  const getSourceFile = host.getSourceFile.bind(host);
  const roots = (trees || []).map((r) => r.replace(/\\/g, '/').replace(/\/$/, ''));
  host.getSourceFile = (fileName, languageVersion, onError, shouldCreate) => {
    const sf = getSourceFile(fileName, languageVersion, onError, shouldCreate);
    const f = fileName.replace(/\\/g, '/');
    // (a file of either version: under a tree, not one of its installed packages - the old one is itself under the
    // workspace's node_modules)
    const inTree = roots.some((r) => f.startsWith(`${r}/`) && !f.slice(r.length).includes('/node_modules/')) || roots.some((r) => f.startsWith(`${r}/`) && f.includes('/.cache/'));
    if (!sf || !inTree || !/unique symbol|Symbol(\.for)?\(/.test(sf.text)) return sf;
    const text = unifyUniqueSymbols(ts, sf, declaredAt(f));
    return text === sf.text ? sf : ts.createSourceFile(fileName, text, languageVersion, true);
  };
  return host;
}

// The old trees' files that are byte for byte their workspace counterparts, as are all the files they import from the
// trees (resolved the same way from both places): the old program reads the workspace's file for each. A class (private
// members), an enum or a unique symbol declared in one is then one declaration for both versions - compared by TypeScript
// as what it is - and not two that never match. Returns the workspace files so shared (an old entry that is one of them
// becomes the new entry). Not done - nothing shared - on a TypeScript without `resolveModuleNameLiterals` (before 5.0),
// or past `MAX_SHARED_FILES` files.
const MAX_SHARED_FILES = 20000;
function shareIdentical(ts, opts, host, group) {
  const shared = new Set();
  // (the host's `resolveModuleNameLiterals` is TypeScript 5's: an older one would read the old copies anyway, while the
  // shared ones were taken as one declaration)
  if (!(parseInt(String(ts.versionMajorMinor || ts.version), 10) >= 5) || typeof ts.getModeForUsageLocation !== 'function' || typeof ts.preProcessFile !== 'function') return shared;
  const slash = (p) => p.replace(/\\/g, '/');
  const trees = group.filter((i) => i.oldRoot && i.newRoot).map((i) => [slash(i.oldRoot).replace(/\/$/, ''), slash(i.newRoot).replace(/\/$/, '')]);
  // (the longest old root first: a tree inside another's directory)
  trees.sort((a, b) => b[0].length - a[0].length);
  const realOf = (p) => {
    try {
      return slash(fs.realpathSync(p));
    } catch {
      return null;
    }
  };
  const oldTreeOf = (f) => trees.find(([o]) => f.startsWith(`${o}/`));
  const counterpart = (f) => {
    const t = oldTreeOf(f);
    return t ? realOf(t[1] + f.slice(t[0].length)) : null;
  };
  // byte for byte, but for line endings: a checkout's CRLF (git's autocrlf) and LF are one source to TypeScript - a
  // template literal's line breaks are LF either way
  const sameText = (a, b) => a.equals(b) || (a.includes(13) || b.includes(13) ? a.toString('utf8').replace(/\r\n/g, '\n') === b.toString('utf8').replace(/\r\n/g, '\n') : false);
  const read = (f) => {
    try {
      return fs.readFileSync(f);
    } catch {
      return null;
    }
  };
  // what each module name a file imports resolves to, from it: every resolution mode (a superset of what the program
  // resolves - more edges only make fewer files shared)
  const modes = [undefined, ts.ModuleKind && ts.ModuleKind.ESNext, ts.ModuleKind && ts.ModuleKind.CommonJS];
  const targets = (file, text) => {
    const info = ts.preProcessFile(text, true, true);
    const out = [];
    for (const r of info.referencedFiles || []) out.push({ key: `ref:${r.fileName}`, file: realOf(path.resolve(path.dirname(file), r.fileName)) });
    for (const m of info.importedFiles || []) {
      for (const mode of modes) {
        let resolved = null;
        try {
          const r = ts.resolveModuleName(m.fileName, file, opts, host, undefined, undefined, mode).resolvedModule;
          resolved = r ? realOf(r.resolvedFileName) : null;
        } catch {}
        out.push({ key: `${mode}:${m.fileName}`, file: resolved });
      }
    }
    return out;
  };
  // What a file adds to declarations elsewhere, read from its syntax: the modules it augments or declares (`declare
  // module './opts'`, `module './opts'` in a .d.ts, a comment between the words - any module declaration named by a
  // string), and whether it adds to the globals itself (`declare global`, or a script: its declarations are global).
  // A module it augments that a file of the trees resolves to can't be shared: the augmentation is one version's, and
  // a shared declaration would carry it into the other. (JSON adds to nothing; null: the file couldn't be read as code.)
  const additions = (file, text) => {
    if (/\.json$/i.test(file)) return { modules: [], globals: false };
    try {
      const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, false);
      const modules = [];
      let globals = !ts.isExternalModule(sf);
      for (const st of sf.statements) {
        if (!ts.isModuleDeclaration(st)) continue;
        if (st.flags & ts.NodeFlags.GlobalAugmentation) globals = true;
        else if (ts.isStringLiteral(st.name)) modules.push(st.name.text);
      }
      return { modules, globals };
    } catch {
      return null;
    }
  };
  // each module name a file augments, from that file: resolved below, once the old files and their counterparts are known
  const augmented = [];
  const note = (file, text) => {
    const a = additions(file, text);
    if (!a) return false;
    for (const name of a.modules) augmented.push({ file, name });
    return a;
  };
  // a workspace file's imports, read once: asked by the scan below and again by each augmentation's walk
  const targetsMemo = new Map();
  const newTargets = (f, text) => {
    if (!targetsMemo.has(f)) targetsMemo.set(f, targets(f, text));
    return targetsMemo.get(f);
  };
  // (the workspace's files the new entries reach, in the workspace and out of its installed packages: one added in the
  // new version may augment too)
  {
    const newRoots = trees.map(([, n]) => n);
    const inNew = (f) => newRoots.some((n) => f.startsWith(`${n}/`) && !f.slice(n.length).includes('/node_modules/'));
    const seen = new Set();
    const queue = group.map((i) => realOf(i.newMain)).filter((f) => f && inNew(f));
    while (queue.length) {
      const f = queue.pop();
      if (seen.has(f)) continue;
      if (seen.size >= MAX_SHARED_FILES) return shared;
      seen.add(f);
      const bytes = read(f);
      if (!bytes) continue;
      const text = bytes.toString('utf8');
      if (!note(f, text)) return shared;
      for (const t of newTargets(f, text)) if (t.file && inNew(t.file) && !oldTreeOf(t.file)) queue.push(t.file);
    }
  }
  // the old trees' files reached from their entries, each with its counterpart and the old tree files it imports
  const nodes = new Map();
  const bad = new Set();
  const queue = group.map((i) => realOf(i.oldMain)).filter((f) => f && oldTreeOf(f));
  while (queue.length) {
    const f = queue.pop();
    if (nodes.has(f)) continue;
    if (nodes.size >= MAX_SHARED_FILES) return shared;
    const node = { twin: counterpart(f), deps: [] };
    nodes.set(f, node);
    const bytes = read(f);
    const twinBytes = node.twin ? read(node.twin) : null;
    if (!bytes || !twinBytes || !sameText(bytes, twinBytes) || node.twin === f) {
      bad.add(f);
      if (!bytes) continue;
    }
    const text = bytes.toString('utf8');
    const added = note(f, text);
    if (!added) return shared;
    // (a file adding to the globals - `declare global`, a script - is the version's own: the globals are one scope of
    // the program, where each version's copy adds what it adds)
    if (added.globals) bad.add(f);
    const fromOld = targets(f, text);
    const fromNew = node.twin && twinBytes ? new Map(targets(node.twin, text).map((t) => [t.key, t.file])) : new Map();
    for (const t of fromOld) {
      const inOld = t.file && oldTreeOf(t.file);
      // the same import from the workspace's copy must reach that file's counterpart (or the same file outside the trees)
      const expected = inOld ? counterpart(t.file) : t.file;
      if (!bad.has(f) && fromNew.get(t.key) !== expected) bad.add(f);
      if (inOld) {
        node.deps.push(t.file);
        queue.push(t.file);
      }
    }
  }
  // the files the augmentations reach: not shared (an old one, or the old one a workspace file is the counterpart of);
  // an installed package's is the same for both versions; a name that resolves nowhere may be an ambient module both
  // versions' declarations merge into - then nothing is shared
  const oldOfTwin = new Map();
  for (const [f, n] of nodes) if (n.twin) oldOfTwin.set(n.twin, f);
  // an old file and every old file it imports or re-exports, transitively: not shared
  const unsharedOld = new Set();
  const unshareFrom = (start) => {
    const seen = unsharedOld;
    const stack = [start];
    while (stack.length) {
      const f = stack.pop();
      if (seen.has(f)) continue;
      seen.add(f);
      bad.add(f);
      const n = nodes.get(f);
      if (n) stack.push(...n.deps);
    }
  };
  // a workspace file and every workspace file it imports or re-exports, transitively: the old files they're the
  // counterparts of aren't shared (false: too many to follow - nothing is shared then)
  // (one set for every augmentation's walk, and one for every old file's: unsharing only adds, so a file walked once
  // needn't be again - many augmentations of one entry each walked it all otherwise. The cap counts what all the
  // walks reached together, on purpose: it bounds the work of the whole pass, and hitting it only turns sharing off -
  // never on. It's the cap the scan of the new trees above already holds their files to.)
  const walkedNew = new Set();
  const unshareNewFrom = (start) => {
    const seen = walkedNew;
    const stack = [start];
    while (stack.length) {
      const f = stack.pop();
      if (seen.has(f)) continue;
      if (seen.size >= MAX_SHARED_FILES) return false;
      seen.add(f);
      if (oldOfTwin.has(f)) unshareFrom(oldOfTwin.get(f));
      const bytes = targetsMemo.has(f) ? null : read(f);
      if (!targetsMemo.has(f) && !bytes) continue;
      for (const t of targetsMemo.has(f) ? targetsMemo.get(f) : newTargets(f, bytes.toString('utf8'))) if (t.file && !oldTreeOf(t.file) && !seen.has(t.file) && trees.some(([, n]) => t.file.startsWith(`${n}/`) && !t.file.slice(n.length).includes('/node_modules/'))) stack.push(t.file);
    }
    return true;
  };
  for (const { file, name } of augmented) {
    const reached = new Set();
    for (const mode of modes) {
      try {
        const r = ts.resolveModuleName(name, file, opts, host, undefined, undefined, mode).resolvedModule;
        const real = r && realOf(r.resolvedFileName);
        if (real) reached.add(real);
      } catch {}
    }
    if (!reached.size) return shared;
    // (and what it reaches depends on: an augmentation of a module that re-exports - `export *`, `export { X }` - adds
    // to the declaration where it is, in a file of its own)
    for (const t of reached) {
      if (oldTreeOf(t)) unshareFrom(t);
      else if (oldOfTwin.has(t)) unshareFrom(oldOfTwin.get(t));
      if (!oldTreeOf(t) && !unshareNewFrom(t)) return shared;
    }
  }
  // a file importing one that isn't shared isn't either
  const importers = new Map();
  for (const [f, n] of nodes) for (const d of n.deps) (importers.get(d) || importers.set(d, []).get(d)).push(f);
  const stack = [...bad];
  while (stack.length) {
    for (const i of importers.get(stack.pop()) || []) {
      if (!bad.has(i)) {
        bad.add(i);
        stack.push(i);
      }
    }
  }
  const twinOf = new Map();
  for (const [f, n] of nodes) {
    if (!bad.has(f)) {
      twinOf.set(f, n.twin);
      shared.add(n.twin);
    }
  }
  if (!twinOf.size) return shared;
  for (const item of group) {
    const main = realOf(item.oldMain);
    if (main && twinOf.has(main)) item.oldMain = twinOf.get(main);
  }
  const cache = ts.createModuleResolutionCache ? ts.createModuleResolutionCache(host.getCurrentDirectory(), (x) => (host.useCaseSensitiveFileNames() ? x : x.toLowerCase()), opts) : undefined;
  host.resolveModuleNameLiterals = (literals, containingFile, redirectedReference, options, containingSourceFile) =>
    literals.map((literal) => {
      const mode = ts.getModeForUsageLocation(containingSourceFile, literal, options);
      const r = ts.resolveModuleName(literal.text, containingFile, options, host, cache, redirectedReference, mode);
      const real = r.resolvedModule && realOf(r.resolvedModule.resolvedFileName);
      if (real && twinOf.has(real)) return { ...r, resolvedModule: { ...r.resolvedModule, resolvedFileName: twinOf.get(real), originalPath: undefined } };
      return r;
    });
  return shared;
}

// a file's place by its package - its name and the path in it - the same in both versions, wherever each is
const packageNames = new Map();
function declaredAt(file) {
  let dir = path.dirname(file);
  for (let i = 0; i < 12; i++) {
    if (!packageNames.has(dir)) {
      let name = null;
      try {
        name = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8')).name || null;
      } catch {}
      packageNames.set(dir, name);
    }
    const name = packageNames.get(dir);
    if (name) return `${name}/${path.relative(dir, file).split(path.sep).join('/')}`;
    const up = path.dirname(dir);
    if (up === dir) break;
    dir = up;
  }
  return path.basename(file);
}

// The source with each unique symbol it declares - `const TypeId: unique symbol`, `const TypeId = Symbol.for(…)`, a
// readonly property's - typed as a string literal naming it (`"@@bitx-unique:<package>/<file>#TypeId"`): TypeScript
// compares unique symbols by identity, so a type with a member keyed by one is never assignable to its copy in the
// other version, unchanged or not. As literals, the two versions' keys are equal where they're declared in the same
// place, and their types are compared by shape.
function unifyUniqueSymbols(ts, sf, at) {
  const edits = [];
  const symbolCall = (e) => e && ts.isCallExpression(e) && (ts.isIdentifier(e.expression) ? e.expression.text === 'Symbol' : ts.isPropertyAccessExpression(e.expression) && ts.isIdentifier(e.expression.expression) && e.expression.expression.text === 'Symbol' && e.expression.name.text === 'for');
  // (read off the nodes themselves: the host's source files have no parent pointers)
  const readonly = (n) => (n.modifiers || []).some((m) => m.kind === ts.SyntaxKind.ReadonlyKeyword);
  const visit = (n, constList) => {
    if ((ts.isVariableDeclaration(n) || ts.isPropertyDeclaration(n) || ts.isPropertySignature(n)) && ts.isIdentifier(n.name)) {
      const lit = JSON.stringify(`${UNIQUE}${at}#${n.name.text}`);
      if (n.type && ts.isTypeOperatorNode(n.type) && n.type.operator === ts.SyntaxKind.UniqueKeyword) {
        edits.push([n.type.getStart(sf), n.type.end, lit]);
      } else if (!n.type && symbolCall(n.initializer) && (ts.isVariableDeclaration(n) ? constList : readonly(n))) {
        edits.push([n.name.end, n.name.end, `: ${lit}`]);
      }
    }
    const isConst = ts.isVariableDeclarationList(n) ? (n.flags & ts.NodeFlags.Const) !== 0 : constList;
    ts.forEachChild(n, (c) => visit(c, isConst));
  };
  visit(sf, false);
  let text = sf.text;
  for (const [from, to, s] of edits.sort((a, b) => b[0] - a[0])) text = text.slice(0, from) + s + text.slice(to);
  return text;
}

const UNIQUE = '@@bitx-unique:';
// a type's text with the unique symbols `unifyUniqueSymbols` made literals as they're written: a key `[TypeId]`,
// elsewhere `typeof TypeId`
function unliteral(t) {
  return t.includes(UNIQUE) ? t.replace(/"@@bitx-unique:[^"#]*#([\w$]+)"(\??:)/g, '[$1]$2').replace(/\["@@bitx-unique:[^"#]*#([\w$]+)"\]/g, '[$1]').replace(/"@@bitx-unique:[^"#]*#([\w$]+)"/g, 'typeof $1') : t;
}

// whether a type names a declaration of the two trees compared by identity (`namesTreeTypes`), by the trees: a type is
// one program's, so the answers of every program's items sharing their trees are kept together
const treeTypesMemos = new Map();
function treeTypesMemo(trees) {
  if (!treeTypesMemos.has(trees)) treeTypesMemos.set(trees, new WeakMap());
  return treeTypesMemos.get(trees);
}

// whether two types of the two versions that read the same have the same shape (`equivalent` in `judge`), by type
const equivalents = new WeakMap();

function options(ts, project) {
  let opts = { strict: true };
  if (project) {
    const read = ts.readConfigFile(project, ts.sys.readFile);
    // (its options only: the files it would include aren't listed - on a large workspace, walking every directory
    // took longer than the judgement)
    if (!read.error) opts = ts.parseJsonConfigFileContent(read.config, { ...ts.sys, readDirectory: () => [] }, path.dirname(project)).options;
  }
  // (no lib and no target - no tsconfig above the component, as a workspace whose envs hold theirs: not TypeScript's
  // default ES5 lib, where `Map`, `Set` and `Iterable` don't resolve - an unresolved type is `any`, which nothing can
  // be concluded from. Only the lib: a target would change the default module resolution too.)
  if (!opts.lib && opts.target === undefined) opts = { ...opts, lib: ['lib.esnext.d.ts', 'lib.dom.d.ts', 'lib.dom.iterable.d.ts'] };
  // what the judgement needs, whatever the project says: function types compared strictly (a parameter's type
  // is contravariant), null and undefined as types, and no emit
  return { ...opts, strictFunctionTypes: true, strictNullChecks: opts.strictNullChecks !== false, noEmit: true, skipLibCheck: true, allowJs: true, declaration: false, composite: false, incremental: false, tsBuildInfoFile: undefined };
}

// how many types a look for declarations compared by identity visits before it gives up (finding none: the types are
// then compared by assignability)
const WALK_BUDGET = 4000;
// and all its looks for one item together: each type visited may be a new instantiation TypeScript keeps (a recursive
// generic's), so the item's walks share one bound - past it, a look gives up at once
const ITEM_WALK_BUDGET = 20000;

function judge(ts, item, program) {
  const checker = program.getTypeChecker();
  if (typeof checker.isTypeAssignableTo !== 'function') throw new Error(`typescript ${ts.version} has no isTypeAssignableTo`);
  const exportsOf = (file) => {
    const sf = program.getSourceFile(file);
    const mod = sf && checker.getSymbolAtLocation(sf);
    const map = new Map();
    if (!mod) return { sf, map };
    for (const s of checker.getExportsOfModule(mod)) map.set(s.escapedName === 'default' ? 'default' : String(s.escapedName), s);
    return { sf, map };
  };
  const before = exportsOf(item.oldMain);
  const after = exportsOf(item.newMain);
  const resolve = (s) => (s && s.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(s) : s);
  const isValue = (s) => (s.flags & ts.SymbolFlags.Value) !== 0;
  // the type the change is about: an export's (its value's, else the type it declares), or a member's
  const typeOf = (side, change) => memberOf(side, change).type;
  // (and the member's own symbol: whether it's optional, an enum member's value)
  const memberOf = (side, change) => {
    const [owner, member] = change.name.includes('.') && change.parentKind ? splitMember(change.name) : [change.name, null];
    const sym = resolve(side.map.get(owner));
    if (!sym) return { type: null, prop: null };
    if (member === null) return { type: isValue(sym) && change.kind !== 'type' && change.kind !== 'interface' ? checker.getTypeOfSymbolAtLocation(sym, side.sf) : checker.getDeclaredTypeOfSymbol(sym), prop: null };
    if (member === 'constructor') return { type: null, prop: null };
    // an instance member, else a static one - own or inherited (the apparent type: a base class from another
    // module or package, a mixin's)
    const instance = checker.getDeclaredTypeOfSymbol(sym);
    let prop = instance && checker.getPropertyOfType(instance, member);
    if (!prop && isValue(sym)) {
      const value = checker.getTypeOfSymbolAtLocation(sym, side.sf);
      prop = checker.getPropertyOfType(value, member);
      // a class exported as a constructor-typed const (`const Client: ClientConstructor`): its instances' members
      for (const sig of prop ? [] : checker.getSignaturesOfType(value, ts.SignatureKind.Construct)) {
        prop = checker.getPropertyOfType(checker.getReturnTypeOfSignature(sig), member);
        if (prop) break;
      }
    }
    // a computed name (`[Symbol.iterator]`): TypeScript names the member by its key (`__@iterator@12`) - found by the
    // name it's written with
    if (!prop && instance && member.startsWith('[')) {
      const written = (p) => (p.declarations || []).some((d) => d.name && ts.isComputedPropertyName(d.name) && d.name.getText().replace(/\s+/g, '') === member.replace(/\s+/g, ''));
      prop = checker.getPropertiesOfType(instance).find(written) || (isValue(sym) ? checker.getPropertiesOfType(checker.getTypeOfSymbolAtLocation(sym, side.sf)).find(written) : undefined);
    }
    return { type: prop ? checker.getTypeOfSymbolAtLocation(prop, side.sf) : null, prop: prop || null };
  };
  // whether an export is a class, or a value that constructs instances (what has members `new` gives)
  const constructs = (side, name) => {
    const sym = resolve(side.map.get(name));
    if (!sym) return false;
    if (sym.flags & ts.SymbolFlags.Class) return true;
    return isValue(sym) && checker.getSignaturesOfType(checker.getTypeOfSymbolAtLocation(sym, side.sf), ts.SignatureKind.Construct).length > 0;
  };
  // a type's text with its unions' members in one order: `("*" | keyof T)[]` and `(keyof T | "*")[]` are one type
  const canon = (t) => canonType(t);
  // (an alias written out, not named: `Status` is `Status` in both versions, whatever its union became)
  const text = (t) => unliteral(checker.typeToString(t, undefined, ts.TypeFormatFlags.NoTruncation | ts.TypeFormatFlags.UseFullyQualifiedType | ts.TypeFormatFlags.InTypeAlias));
  // both versions are whole trees: their paths mean nothing to a comparison (`import("<old tree>/x").A` is `A` there)
  const roots = [item.oldRoot, item.newRoot].filter(Boolean).map((r) => r.replace(/\\/g, '/'));
  const norm = (t) => roots.reduce((acc, r) => acc.split(`import("${r}/`).join('import("<root>/'), t);
  // a type naming a declaration of either tree that TypeScript compares by identity, not shape - an enum, a
  // class (private members), a unique symbol - or any named declaration made of them: the old one and the new one
  // never match, even unchanged. Only "it fits" can be trusted across the two copies.
  // (the old tree - under the workspace's node_modules - whole; the workspace without its installed packages: React's
  // classes are one declaration, read by both versions)
  const [oldRoot, newRoot] = [item.oldRoot, item.newRoot].map((r) => (r ? r.replace(/\\/g, '/') : null));
  // (a file both versions read - byte for byte the same, `shareIdentical` - declares one thing for both: not a tree's)
  const sharedNew = item.sharedNew || new Set();
  const inTrees = (f) => (oldRoot && f.startsWith(oldRoot) && !f.slice(oldRoot.length).includes('/node_modules/typescript/')) || (newRoot && f.startsWith(newRoot) && !f.slice(newRoot.length).includes('/node_modules/') && !sharedNew.has(f));
  // (an alias or an interface is compared by shape - what's in it decides, so it's looked into, below)
  // (an enum is compared by its name and its members' values across declarations: not by identity)
  const NAMED = ts.SymbolFlags.Class;
  // (asked of the same types over and over - each member of each export: answered once per type, for every item with
  // these two trees - the answer is the type's alone)
  const answered = treeTypesMemo(`${oldRoot}\0${newRoot}`);
  // (bounded by the types it visits, not their depth - a recursive generic's ever new instantiations: one it couldn't
  // see all of is answered by a cheaper walk, below - what it can't rule out is left to review, never a "breaking"
  // from an assignability across the two copies)
  const namesTreeTypes = (t) => {
    if (!t) return false;
    let r = answered.get(t);
    if (r === undefined) {
      const walked = walkTreeTypes(t, true);
      // (an answer the budget cut short isn't the type's: not kept - a later item asks again, and its cheap cases
      // still answer once the budget is spent. Meanwhile the classes and unique symbols it names, found by a walk
      // bounded on its own that doesn't look inside a class (a Harmony provider's tuple of a dozen aspect classes,
      // after the item's other changes spent the budget): one found is still compared by identity - not by plain
      // assignability across its two declarations, never assignable)
      // (and a type parameter of the trees' found there, or a type that walk doesn't look into - a conditional, an
      // indexed access, `output<T>`: compared by identity too, as far as it can tell - left to review, not judged by
      // an assignability that can't hold across the two copies)
      if (walked === 'exhausted') {
        const named = treeClassesOf(t);
        return named.size > 0 || named.unique || named.params || named.incomplete;
      }
      r = walked === true;
      answered.set(t, r);
    }
    return r;
  };
  // true when it finds one, false when there's none, 'exhausted' when it ran out of its budget first
  // (an explicit stack, not recursion: no depth to cap)
  const itemBudget = { left: ITEM_WALK_BUDGET };
  // (without its type parameters: a generic signature's are unified by assignability itself - only what it names
  // beyond them is compared by identity)
  const answeredNamed = new Map();
  const namesTreeClasses = (t) => {
    if (!t) return false;
    let r = answeredNamed.get(t);
    if (r === undefined) {
      const walked = walkTreeTypes(t, false);
      // (cut short: as `namesTreeTypes`, the classes and unique symbols found by the bounded walk)
      if (walked === 'exhausted') {
        const named = treeClassesOf(t);
        return named.size > 0 || named.unique || named.incomplete;
      }
      r = walked === true;
      answeredNamed.set(t, r);
    }
    return r;
  };
  const walkTreeTypes = (start, typeParameters) => {
    const seen = new Set();
    const stack = [start];
    let left = WALK_BUDGET;
    while (stack.length) {
      const t = stack.pop();
      if (!t || seen.has(t)) continue;
      seen.add(t);
      // a unique symbol, or a type parameter (`V` and a renamed `Value` are two declarations' parameters: never equal)
      if (t.flags & ts.TypeFlags.UniqueESSymbol) return true;
      // (a type parameter declared in either tree: one of an installed package - a lib's generic, a polymorphic `this` -
      // is the same declaration for both)
      if (t.flags & ts.TypeFlags.TypeParameter) {
        if (!typeParameters) continue;
        if (!t.symbol || (t.symbol.declarations || []).some((d) => inTrees(d.getSourceFile().fileName))) return true;
        continue;
      }
      for (const sym of [t.aliasSymbol, t.symbol]) {
        if (sym && sym.flags & NAMED && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName))) return true;
      }
      // (the checks above are cheap, and run before the budget is charged: only looking inside costs it)
      if (--left < 0 || --itemBudget.left < 0) return 'exhausted';
      // (`keyof D`, `D[K]`: the type parameter inside an index or indexed-access type counts too - two declarations'
      // `keyof D` never match, `keyof D no longer accepted (now keyof D)`)
      stack.push(...(t.types || []), ...(t.aliasTypeArguments || []), ...((t.target && checker.getTypeArguments) ? checker.getTypeArguments(t) : []), ...[t.type, t.objectType, t.indexType].filter((x) => x && typeof x === 'object' && 'flags' in x));
      // an object type's properties: a class inside an interface is still compared by identity
      // (only for types declared in the two trees: a lib type's - Promise's - own members aren't the change)
      const declaredInTrees = [t.aliasSymbol, t.symbol].some((sym) => sym && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName)));
      if (t.flags & ts.TypeFlags.Object && declaredInTrees) {
        for (const p of checker.getPropertiesOfType(t)) stack.push(checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
      }
      for (const sig of [...checker.getSignaturesOfType(t, ts.SignatureKind.Call), ...checker.getSignaturesOfType(t, ts.SignatureKind.Construct)]) {
        stack.push(checker.getReturnTypeOfSignature(sig));
        // (a type guard's type too: `obj is Observable<unknown>` returns a boolean)
        const predicate = checker.getTypePredicateOfSignature && checker.getTypePredicateOfSignature(sig);
        if (predicate && predicate.type) stack.push(predicate.type);
        for (const p of sig.parameters) stack.push(checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
      }
    }
    return false;
  };
  // a type as its reasons show it: by the names it's written with, no paths
  const shown = (t) => unliteral(checker.typeToString(t, undefined, ts.TypeFormatFlags.NoTruncation));
  // What assignability can't see. `{ a?: X; b?: Y }` and `{ a?: X }` are assignable both ways, yet code reading `b`
  // stops compiling, and an object literal (JSX props included) that sets `b` fails the excess-property check - so
  // members are compared by name too, and each member's type in the position it's used in.
  const typeOfProp = (p) => (checker.getTypeOfSymbol ? checker.getTypeOfSymbol(p) : checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
  const nonNull = (t) => checker.getNonNullableType(t);
  const membersOf = (t) => (t.flags & ts.TypeFlags.Union ? t.types : [t]);
  // an object whose members are what it's about (not a function: its signatures are compared, not its `call`/`bind`)
  const objectLike = (t) => {
    if (t.flags & ts.TypeFlags.Union) return t.types.some(objectLike);
    if (!(t.flags & (ts.TypeFlags.Object | ts.TypeFlags.Intersection))) return false;
    return checker.getSignaturesOfType(t, ts.SignatureKind.Call).length === 0 && checker.getSignaturesOfType(t, ts.SignatureKind.Construct).length === 0;
  };
  // any name fits (`[key: string]: T`): no member is gone by name
  const openEnded = (t) => membersOf(t).some((x) => !!checker.getIndexInfoOfType(x, ts.IndexKind.String));
  const internalName = (name) => name.startsWith('__') || name.startsWith('#');
  // Assignability across the two versions, where TypeScript's own can't be trusted: what it compares by identity - a
  // unique symbol the trees' files don't declare plainly enough for `unifyUniqueSymbols`, a class's private member -
  // makes a type holding it anywhere inside never assignable to its other version's copy, unchanged or not
  // (`SpanOptions | undefined no longer accepted (now SpanOptions | undefined)`). Two types that read the same are
  // then walked side by side, each unique symbol's key by its name: only a real difference in their shapes says they
  // don't fit.
  const assignable = (a, b) => a === b || checker.isTypeAssignableTo(a, b) || equivalent(a, b);
  const equivalent = (a, b) => {
    if (!a || !b || norm(text(a)) !== norm(text(b))) return false;
    let byB = equivalents.get(a);
    if (!byB) equivalents.set(a, (byB = new WeakMap()));
    let r = byB.get(b);
    if (r === undefined) {
      r = !shapesDiffer(a, b, 0, new Set(), { left: 4000 });
      byB.set(b, r);
    }
    return r;
  };
  // (a member's name, a unique symbol's key without the symbol's id: `__@TypeId@123` is `__@TypeId` in both versions;
  // a private name's too)
  const keyName = (p) => String(p.escapedName).replace(/^(__@.+)@\d+$/, '$1').replace(/^__#\d+@/, '__#@');
  const plain = (t) => norm(text(t));
  const isReference = (t) => !!(t.target && t.objectFlags & ts.ObjectFlags.Reference);
  // what a type is called (its alias's or declaration's name, its type arguments' count), else how it reads - a
  // literal, a primitive, an anonymous type: cheaper than printing a large type at every step of a walk
  const memberKey = (t) => {
    const sym = t.aliasSymbol || t.symbol;
    if (!sym || t.flags & (ts.TypeFlags.Literal | ts.TypeFlags.EnumLiteral) || String(sym.escapedName).startsWith('__')) return plain(t);
    const args = t.aliasSymbol ? (t.aliasTypeArguments || []).length : isReference(t) ? checker.getTypeArguments(t).length : 0;
    return `${String(sym.escapedName)}<${args}>`;
  };
  const isOptionalParam = (p) => !!(p.valueDeclaration && ts.isParameter(p.valueDeclaration) && checker.isOptionalParameter(p.valueDeclaration));
  // Whether two types differ in shape: their union members (paired by how they read), type arguments, members (by
  // name, with their `?`), signatures and index signatures, each compared in turn. A type parameter is its name (its
  // constraint is compared on its own); what reads the same and has no members to walk (a literal, a conditional or
  // indexed type) is the same. Types met again (recursive ones), and past the depth or the budget, count as the same:
  // they read the same so far.
  const shapesDiffer = (a, b, depth, seen, budget) => {
    if (a === b || depth > 8 || --budget.left < 0) return false;
    const key = `${a.id}:${b.id}`;
    if (seen.has(key)) return false;
    seen.add(key);
    const F = ts.TypeFlags;
    const walk = (x, y) => shapesDiffer(x, y, depth + 1, seen, budget);
    for (const set of [F.Union, F.Intersection]) {
      if (!(a.flags & set) && !(b.flags & set)) continue;
      if (!(a.flags & set && b.flags & set) || a.types.length !== b.types.length) return true;
      // (paired by their names - a literal, a primitive by how it reads; by how the whole member reads when names
      // repeat)
      const named = (ts0) => ts0.map(memberKey);
      let [ka, kb] = [named(a.types), named(b.types)];
      if (new Set(kb).size !== kb.length || new Set(ka).size !== ka.length) [ka, kb] = [a.types.map(plain), b.types.map(plain)];
      const others = new Map(kb.map((k, i) => [k, b.types[i]]));
      return a.types.some((x, i) => {
        const y = others.get(ka[i]);
        return !y || walk(x, y);
      });
    }
    if (a.flags & F.TypeParameter || b.flags & F.TypeParameter) {
      return !(a.flags & F.TypeParameter && b.flags & F.TypeParameter) || String(a.symbol && a.symbol.escapedName) !== String(b.symbol && b.symbol.escapedName);
    }
    // (an enum member's literal reads by its name: its value decides)
    if (a.flags & F.EnumLiteral && b.flags & F.EnumLiteral && 'value' in a && 'value' in b && a.value !== b.value) return true;
    if (!(a.flags & F.Object && b.flags & F.Object)) return plain(a) !== plain(b);
    // a generic's instance (`Option<AnySpan>`, `ReadonlyArray<SpanLink>`): its type arguments, then - the generic
    // declared in each version - the generic itself
    if (isReference(a) && isReference(b)) {
      const [xa, xb] = [checker.getTypeArguments(a), checker.getTypeArguments(b)];
      if (xa.length !== xb.length) return true;
      for (let i = 0; i < xa.length; i++) if (walk(xa[i], xb[i])) return true;
      if (a.target === b.target) return false;
      if (a.target !== a && b.target !== b) return walk(a.target, b.target);
    }
    if (memberKey(a) !== memberKey(b)) return true;
    const [pa, pb] = [checker.getPropertiesOfType(a), checker.getPropertiesOfType(b)];
    if (pa.length !== pb.length) return true;
    const props = new Map(pb.map((q) => [keyName(q), q]));
    for (const p of pa) {
      const q = props.get(keyName(p));
      if (!q || !!(p.flags & ts.SymbolFlags.Optional) !== !!(q.flags & ts.SymbolFlags.Optional)) return true;
      if (walk(typeOfProp(p), typeOfProp(q))) return true;
    }
    for (const kind of [ts.SignatureKind.Call, ts.SignatureKind.Construct]) {
      const [sa, sb] = [checker.getSignaturesOfType(a, kind), checker.getSignaturesOfType(b, kind)];
      if (sa.length !== sb.length) return true;
      for (let s = 0; s < sa.length; s++) {
        const [x, y] = [sa[s], sb[s]];
        if (x.parameters.length !== y.parameters.length || (x.typeParameters || []).length !== (y.typeParameters || []).length) return true;
        for (let i = 0; i < x.parameters.length; i++) {
          const [p, q] = [x.parameters[i], y.parameters[i]];
          if (isOptionalParam(p) !== isOptionalParam(q) || walk(typeOfProp(p), typeOfProp(q))) return true;
        }
        if (walk(checker.getReturnTypeOfSignature(x), checker.getReturnTypeOfSignature(y))) return true;
      }
    }
    if (checker.getIndexInfosOfType) {
      const [ia, ib] = [checker.getIndexInfosOfType(a), checker.getIndexInfosOfType(b)];
      if (ia.length !== ib.length) return true;
      for (let i = 0; i < ia.length; i++) {
        if (plain(ia[i].keyType) !== plain(ib[i].keyType) || walk(ia[i].type, ib[i].type)) return true;
      }
    }
    return false;
  };
  // (types written in both trees that TypeScript compares by identity can't be compared member by member)
  const comparable = (a, b) => !namesTreeTypes(a) && !namesTreeTypes(b);
  // Output: what code reading a value of the old type read that it can't on the new one - a member gone (a union's:
  // one no longer on every member), at any depth. `null` when nothing is.
  const readLoss = (o, n, path = '', depth = 0, seen = new Set()) => {
    if (o === n || depth > 3) return null;
    [o, n] = [nonNull(o), nonNull(n)];
    if (o === n || seen.has(o)) return null;
    // (a library's generic - a tuple, an array, a `Promise`: by its elements, its type arguments - never its own
    // members, `sort` or `then`)
    const lib = libraryPair(o, n);
    if (lib) {
      seen.add(o);
      if (lib.tuple) {
        const [ot, nt] = [checker.getTypeArguments(o), checker.getTypeArguments(n)];
        // (an element - or a rest's - the old one may have had, the new one can't: code reading it by index no
        // longer compiles)
        if (tupleShape(n).max < tupleShape(o).max) return `\`${path}${tupleShape(n).max}\` removed: code reading it no longer compiles`;
        for (let i = 0; i < Math.min(ot.length, nt.length); i++) {
          const inner = readLoss(ot[i], nt[i], `${path}${i}.`, depth + 1, seen);
          if (inner) return inner;
        }
        return null;
      }
      // (only when the new type doesn't fit where the old one was read: a type argument's variance is the generic's
      // - `Handler<T> { (x: T): void }` reads nothing of its `T` - and assignability of the whole type knows it)
      if (assignable(n, o)) return null;
      for (const [a, b] of lib.args) {
        const inner = readLoss(a, b, path, depth + 1, seen);
        if (inner) return inner;
      }
      return null;
    }
    if (libraryGeneric(o) || libraryGeneric(n) || !objectLike(o) || !objectLike(n) || openEnded(n)) return null;
    seen.add(o);
    for (const p of checker.getPropertiesOfType(o).slice(0, 400)) {
      const name = String(p.escapedName);
      // (a private member: no code outside reads it)
      if (internalName(name) || (ts.getDeclarationModifierFlagsFromSymbol && ts.getDeclarationModifierFlagsFromSymbol(p) & ts.ModifierFlags.Private)) continue;
      const q = checker.getPropertyOfType(n, name);
      if (!q) return `\`${path}${name}\` removed: code reading it no longer compiles`;
      const [pt, qt] = [typeOfProp(p), typeOfProp(q)];
      if (pt === qt) continue;
      const inner = readLoss(pt, qt, `${path}${name}.`, depth + 1, seen);
      if (inner) return inner;
    }
    return null;
  };
  // A library's generic: a tuple, or an instance of a generic declared outside the two trees (and the files they
  // share) - TypeScript's own `Array`, `ReadonlyArray`, `Promise`, `Map`, `Set`, a package's. Its own members
  // (`sort(compareFn?): this`, `then`) name the whole type again: they're the library's, not the export's - only what
  // it's made of (its elements, its type arguments) is compared.
  const isTuple = (t) => !!(t.objectFlags & ts.ObjectFlags.Tuple || (t.target && t.target.objectFlags & ts.ObjectFlags.Tuple));
  const libraryGeneric = (t) => {
    if (!t || !(t.flags & ts.TypeFlags.Object)) return false;
    if (isTuple(t)) return true;
    if (!isReference(t) || !t.symbol || !checker.getTypeArguments(t).length) return false;
    const decls = t.symbol.declarations || [];
    return decls.length > 0 && !decls.some((d) => ownFile(d.getSourceFile().fileName));
  };
  // (a file of either tree's own - not a package installed in the old tree's copy - or one both versions share)
  const ownFile = (f) => sharedNew.has(f) || (inTrees(f) && !(oldRoot && f.startsWith(oldRoot) && f.slice(oldRoot.length).includes('/node_modules/')));
  // (how many elements a tuple takes: `min` required, `max` at most - `Infinity` with a rest element)
  const tupleShape = (t) => {
    const target = t.target || t;
    const flags = target.elementFlags || [];
    const min = typeof target.minLength === 'number' ? target.minLength : flags.filter((f) => f & ts.ElementFlags.Required).length;
    const max = flags.some((f) => f & ts.ElementFlags.Variable) ? Infinity : (typeof target.fixedLength === 'number' ? target.fixedLength : flags.length);
    return { min, max };
  };
  // two library generics of one kind - both tuples, or one generic's instances (by its name and its type arguments'
  // count: each version may read its own copy of a package) - their elements or type arguments paired by position;
  // `null` when they aren't
  const libraryPair = (o, n) => {
    if (!libraryGeneric(o) || !libraryGeneric(n)) return null;
    if (isTuple(o) || isTuple(n)) return isTuple(o) && isTuple(n) ? { tuple: true } : null;
    const [oa, na] = [checker.getTypeArguments(o), checker.getTypeArguments(n)];
    if (String(o.symbol.escapedName) !== String(n.symbol.escapedName) || oa.length !== na.length) return null;
    return { tuple: false, args: oa.map((a, i) => [a, na[i]]) };
  };
  // an instance of a class that has a private, protected or `#private` member (TypeScript relates those by
  // declaration: only the class's own instances, or its subclasses', are one)
  const nominalInstance = (t) => {
    if (!t.symbol || !(t.symbol.flags & ts.SymbolFlags.Class) || !ts.getDeclarationModifierFlagsFromSymbol) return false;
    return checker.getPropertiesOfType(t).some((p) => {
      const flags = ts.getDeclarationModifierFlagsFromSymbol(p);
      return (flags & (ts.ModifierFlags.Private | ts.ModifierFlags.Protected)) !== 0 || String(p.escapedName).startsWith('__#') || !!(p.valueDeclaration && p.valueDeclaration.name && ts.isPrivateIdentifier && ts.isPrivateIdentifier(p.valueDeclaration.name));
    });
  };
  // Input: a value the old type accepted that the new one doesn't, judged as an object literal is (JSX props
  // included): every member the old type knew of (on any member of a union) still known, and each value it took for
  // it still taken. `null` when every one is.
  const acceptLoss = (o, n, path = '', depth = 0, seen = new Set()) => {
    if (o === n || depth > 3) return null;
    [o, n] = [nonNull(o), nonNull(n)];
    if (o === n || seen.has(o)) return null;
    // (a library's generic - a tuple, an array, a `Promise`: each element, each type argument, as a member's value is
    // - never the library's own members, `sort` or `then`)
    const lib = libraryPair(o, n);
    if (lib) {
      seen.add(o);
      if (lib.tuple) {
        const [os, ns] = [tupleShape(o), tupleShape(n)];
        if (os.max > ns.max) return `\`${path}${ns.max}\` removed: code that sets it no longer compiles`;
        if (os.min < ns.min) return `\`${path}${os.min}\` now required: code leaving it out no longer compiles`;
        const [ot, nt] = [checker.getTypeArguments(o), checker.getTypeArguments(n)];
        for (let i = 0; i < Math.min(ot.length, nt.length); i++) {
          const loss = valueLoss([ot[i]], [nt[i]], `${path}${i}`, depth, seen);
          if (loss) return loss;
        }
        return null;
      }
      // (only when an old value no longer fits the new type as a whole: a type argument's variance is the generic's -
      // `Handler<string | number>` → `Handler<string>` still takes every handler it took - and assignability of the
      // whole type knows it; across the two trees' copies, where it can't be trusted, each argument is compared)
      if (assignable(o, n)) return null;
      for (let i = 0; i < lib.args.length; i++) {
        const [a, b] = lib.args[i];
        const loss = valueLoss([a], [b], `${path}<${i + 1}>`, depth, seen);
        if (loss) return loss;
      }
      return null;
    }
    if (libraryGeneric(o) || libraryGeneric(n) || !objectLike(o) || !objectLike(n)) return null;
    // (an instance of a class with private or protected members: no object literal is one - what's passed is an
    // instance, made from the class the caller has too (a dependency's, at the same version). Its methods come with
    // it, and a member it no longer has can't be one a caller set: only its properties' values are compared.)
    const nominal = nominalInstance(o) || nominalInstance(n);
    seen.add(o);
    const known = (t) => {
      const map = new Map();
      for (const m of membersOf(t).filter(objectLike)) {
        // (a union's library generic - `string[] | Options`: its elements aren't members by name)
        if (libraryGeneric(m)) continue;
        for (const p of checker.getPropertiesOfType(m).slice(0, 400)) {
          const name = String(p.escapedName);
          if (internalName(name)) continue;
          if (!map.has(name)) map.set(name, []);
          map.get(name).push(typeOfProp(p));
        }
      }
      return map;
    };
    const [ok, nk] = [known(o), known(n)];
    const open = openEnded(n);
    for (const [name, oldTypes] of ok) {
      const newTypes = nk.get(name);
      if (!newTypes) {
        if (open || nominal) continue;
        return `\`${path}${name}\` removed: code that sets it no longer compiles`;
      }
      if (nominal && [...oldTypes, ...newTypes].some((t) => checker.getSignaturesOfType(nonNull(t), ts.SignatureKind.Call).length > 0)) continue;
      const loss = valueLoss(oldTypes, newTypes, `${path}${name}`, depth, seen);
      if (loss) return loss;
    }
    return null;
  };
  // what a member (`label`) the old type took values of (`oldTypes`, one per union member that has it) no longer
  // takes in the new type's (`newTypes`): each old value still taken, and what's inside it still taken too
  // (a member whose type names classes of the two trees - compared by identity, even unchanged - isn't compared by
  // assignability: what's inside it is, member by member)
  const valueLoss = (oldTypes, newTypes, label, depth, seen) => {
    for (const t of oldTypes) {
      if (newTypes.includes(t)) continue;
      if (!comparable(t, newTypes[0])) {
        if (oldTypes.length === 1 && newTypes.length === 1) {
          const inner = acceptLoss(t, newTypes[0], `${label}.`, depth + 1, seen);
          if (inner) return inner;
        }
        continue;
      }
      // each value the old member took (a union's members one by one: `'small' | 'xSmall'` may be spread over the new
      // type's members) is taken by one of the new type's
      for (const v of membersOf(t)) {
        if (v.flags & (ts.TypeFlags.Undefined | ts.TypeFlags.Null | ts.TypeFlags.Never)) continue;
        if (!newTypes.some((u) => assignable(v, u))) {
          return `\`${label}\`: ${short(shown(v))} no longer accepted`;
        }
      }
      if (oldTypes.length === 1 && newTypes.length === 1) {
        const inner = acceptLoss(t, newTypes[0], `${label}.`, depth + 1, seen);
        if (inner) return inner;
      }
    }
    return null;
  };
  // What a change takes from consumers that assignability alone misses, by the position the type is used in: a
  // shape consumers both create and read (an interface, a type alias, their members) both ways; a value consumers
  // read (a constant, a class's property) as an output; a function's parameters as inputs, its return as an output.
  // (`kind`: a class's construct signatures - its constructor's parameters - compared as a function's calls are)
  const memberLoss = (o, n, change, shape, readOnly, kind = ts.SignatureKind.Call) => {
    const calls = (t) => checker.getSignaturesOfType(nonNull(t), kind);
    const [oc, nc] = [calls(o), calls(n)];
    // a function, a method (an interface's too): its parameters and its return, signature by signature
    const callable = oc.length > 0 && nc.length > 0 && !objectLike(nonNull(o)) && !objectLike(nonNull(n));
    if (!callable && shape) return (readOnly ? null : acceptLoss(o, n)) || readLoss(o, n);
    if (!callable) return objectLike(nonNull(o)) ? readLoss(o, n) : null;
    if (oc.length === 1 && nc.length === 1) return signatureLoss(oc[0], nc[0]);
    // overloads (a dual API's data-first and data-last forms, in any order): each old signature's calls must still
    // match some new one - an overload added, or the overloads reordered, takes nothing away
    for (let s = 0; s < oc.length; s++) {
      const os = oc[s];
      if (nc.some((ns) => takesCalls(os, ns) && !signatureLoss(os, ns))) continue;
      // (why, from the new signature in its place when it takes the same calls, else the overload is gone)
      const ns = nc[s] && takesCalls(os, nc[s]) ? nc[s] : null;
      const loss = ns && signatureLoss(os, ns);
      return `overload ${s + 1} of ${oc.length} (\`${short(unliteral(checker.signatureToString(os)))}\`): ${loss || 'removed: its calls match no remaining overload'}`;
    }
    return null;
  };
  // Whether `a` - written with the type parameters `ap` - is assignable to `b` - written with `bp` - each `ap[i]` and
  // `bp[i]` one type (a generic class's, by position: `T` and a renamed `U` are one parameter, two swapped aren't).
  // Each is wrapped as the return type of a generic signature taking one parameter of each of its type parameters:
  // TypeScript relates two generic signatures by instantiating the source's type parameters from the target's, and
  // those parameters pin each to its position (they're inferred from them first, ahead of the return type). `null`
  // when this TypeScript can't build such a signature.
  const canUnify = typeof checker.createSignature === 'function' && typeof checker.createSymbol === 'function' && typeof checker.createAnonymousType === 'function';
  const unifiedAssignable = (a, ap, b, bp) => {
    if (!canUnify || ap.length !== bp.length) return null;
    const wrap = (t, tps) => {
      const params = tps.map((tp, i) => {
        const s = checker.createSymbol(ts.SymbolFlags.FunctionScopedVariable, `__p${i}`);
        if (s.links) s.links.type = tp;
        else s.type = tp;
        return s;
      });
      const sig = checker.createSignature(undefined, tps, undefined, params, t, undefined, params.length, 0);
      return checker.createAnonymousType(undefined, new Map(), [sig], [], []);
    };
    try {
      return checker.isTypeAssignableTo(wrap(a, ap), wrap(b, bp));
    } catch {
      return null;
    }
  };
  // What code using a generic class's member loses, its types naming the class's type parameters `otp`/`ntp` (one
  // type each, by position): a method's parameter no longer taking what it took (contravariantly: a method's own
  // assignability is bivariant), or the new member not fitting where the old one was used. `null` when nothing is -
  // or when it names anything else compared by identity (a class, a unique symbol, a polymorphic `this`): left to
  // review.
  const genericMemberLoss = (pt, otp, qt, ntp) => {
    if (!canUnify || namesTreeClasses(pt) || namesTreeClasses(qt)) return null;
    const thisTyped = (t) => /\bthis\b/.test(shown(t));
    if (thisTyped(pt) || thisTyped(qt)) return null;
    const [oc, nc] = [checker.getSignaturesOfType(nonNull(pt), ts.SignatureKind.Call), checker.getSignaturesOfType(nonNull(qt), ts.SignatureKind.Call)];
    if (oc.length === 1 && nc.length === 1) {
      const [os, ns] = [oc[0], nc[0]];
      // (a generic method's own type parameters too, by position, when both have as many)
      const [mo, mn] = [os.typeParameters || [], ns.typeParameters || []];
      if (mo.length === mn.length) {
        const [ap, bp] = [[...otp, ...mo], [...ntp, ...mn]];
        for (let i = 0; i < Math.min(os.parameters.length, ns.parameters.length); i++) {
          const [op, np] = [os.parameters[i], ns.parameters[i]];
          const [opt, npt] = [typeOfProp(op), typeOfProp(np)];
          if (unifiedAssignable(opt, ap, npt, bp) === false) {
            const pname = String(np.escapedName);
            const label = pname.startsWith('__') ? `parameter ${i + 1}` : `parameter \`${pname}\``;
            return `${label}: ${short(shown(opt))} no longer accepted (now ${short(shown(npt))})`;
          }
        }
      }
    }
    if (unifiedAssignable(qt, ntp, pt, otp) === false) return `the new type doesn't fit where the old one was used: ${pair(short(shown(pt)), short(shown(qt)))}`;
    return null;
  };
  // A class's members old and new - public and protected (a subclass's API), instance and static - and its constructor:
  // one gone, or one whose type no longer fits as a class member is judged (a method's or the constructor's parameters
  // narrowed; a property read, as the package sets it). `null` when none.
  const classLoss = (name) => classLossOf(resolve(before.map.get(name)), resolve(after.map.get(name)), name);
  // a class consumers can't subclass - not exported, extended or handed out as a constructor (`sealedLocals`, from
  // every entry point) and not one of this entry's exports: its `protected` members are no API, as its statics and
  // constructor aren't
  const sealedLocals = new Set(item.sealedLocals || []);
  let exportedSymbols = null;
  // (one of this entry's exports, in either version)
  const exportedHere = (sym) => {
    if (!exportedSymbols) exportedSymbols = new Set([...before.map.values(), ...after.map.values()].map(resolve));
    return exportedSymbols.has(sym);
  };
  const sealedClass = (os, ns) => {
    if (!sealedLocals.has(String(os.escapedName)) || !sealedLocals.has(String(ns.escapedName))) return false;
    return !exportedHere(os) && !exportedHere(ns);
  };
  const classLossOf = (os, ns, name) => {
    if (!os || !ns || !(os.flags & ts.SymbolFlags.Class) || !(ns.flags & ts.SymbolFlags.Class)) return null;
    const sealed = sealedClass(os, ns);
    const hidden = (p) => {
      const flags = ts.getDeclarationModifierFlagsFromSymbol ? ts.getDeclarationModifierFlagsFromSymbol(p) : 0;
      return internalName(String(p.escapedName)) || String(p.escapedName).startsWith('_') || (flags & ts.ModifierFlags.Private) !== 0 || (sealed && (flags & ts.ModifierFlags.Protected) !== 0) || (p.valueDeclaration && p.valueDeclaration.name && ts.isPrivateIdentifier && ts.isPrivateIdentifier(p.valueDeclaration.name));
    };
    const sides = [
      [checker.getDeclaredTypeOfSymbol(os), checker.getDeclaredTypeOfSymbol(ns), ''],
      [checker.getTypeOfSymbolAtLocation(os, before.sf), checker.getTypeOfSymbolAtLocation(ns, after.sf), 'static '],
    ];
    for (const [ot0, nt0, label] of sides) {
      // (a generic class's type parameters, by position: `Box<T>` and `Box<U>` have one - only its instance members
      // name them)
      const [otp, ntp] = label ? [[], []] : [ot0.typeParameters || [], nt0.typeParameters || []];
      for (const p of checker.getPropertiesOfType(ot0)) {
        if (hidden(p) || String(p.escapedName) === 'prototype') continue;
        const member = String(p.escapedName);
        const q = checker.getPropertyOfType(nt0, member);
        if (!q) return `${label}\`${name}.${member}\` removed`;
        const [pt, qt] = [typeOfProp(p), typeOfProp(q)];
        if (pt === qt) continue;
        const kind = p.flags & ts.SymbolFlags.Method ? 'method' : 'property';
        const loss = memberLoss(pt, qt, { kind, parentKind: 'class' }, false, true);
        if (loss) return `${label}\`${name}.${member}\`: ${loss}`;
        // (and the member as code using an instance reads or calls it: the new one must fit where the old one was -
        // not judged where it names a type compared by identity: left to review)
        if (!namesTreeTypes(pt) && !namesTreeTypes(qt)) {
          if (!assignable(qt, pt)) return `${label}\`${name}.${member}\`: the new type doesn't fit where the old one was used: ${pair(short(shown(pt)), short(shown(qt)))}`;
          continue;
        }
        // a member naming the class's type parameters (and nothing else compared by identity): compared with each of
        // them one type across the two versions, by position
        const unified = otp.length && otp.length === ntp.length ? genericMemberLoss(pt, otp, qt, ntp) : null;
        if (unified) return `${label}\`${name}.${member}\`: ${unified}`;
      }
    }
    const ctor = memberLoss(sides[1][0], sides[1][1], { kind: 'constructor', parentKind: 'class' }, false, true, ts.SignatureKind.Construct);
    return ctor ? `\`${name}\` constructor: ${ctor}` : null;
  };
  // whether a call that matched `os` passes an argument count `ns` takes: no more required parameters than `os`
  // had, and room for every parameter `os` took (a rest parameter takes any number)
  const isRest = (p) => (p.valueDeclaration && ts.isParameter(p.valueDeclaration) && !!p.valueDeclaration.dotDotDotToken);
  const optionalParam = (p) => !!(p.valueDeclaration && ts.isParameter(p.valueDeclaration) && checker.isOptionalParameter(p.valueDeclaration)) || isRest(p);
  const requiredCount = (sig) => {
    let n = 0;
    for (const p of sig.parameters) {
      if (optionalParam(p)) break;
      n++;
    }
    return n;
  };
  const takesCalls = (os, ns) => {
    const rest = ns.parameters.length > 0 && isRest(ns.parameters[ns.parameters.length - 1]);
    const oldMax = os.parameters.length > 0 && isRest(os.parameters[os.parameters.length - 1]) ? Infinity : os.parameters.length;
    return requiredCount(ns) <= requiredCount(os) && (rest || oldMax <= ns.parameters.length);
  };
  // what calls matching `os` lose against `ns`: a type parameter's constraint narrowed, a parameter's type no longer
  // taking what it took, the return no longer having what it had. `null` when nothing is.
  const signatureLoss = (os, ns) => {
    // a type parameter's constraint narrowed: a type argument (given or inferred) the old one took no longer
    // satisfies it (`K extends keyof any` → `K extends string`)
    const [otp, ntp] = [os.typeParameters || [], ns.typeParameters || []];
    if (otp.length === ntp.length) {
      for (let i = 0; i < otp.length; i++) {
        const [oc0, nc0] = [checker.getBaseConstraintOfType(otp[i]), checker.getBaseConstraintOfType(ntp[i])];
        if (!oc0 || !nc0 || namesTreeTypes(oc0) || namesTreeTypes(nc0)) continue;
        if (!assignable(oc0, nc0)) return `type parameter \`${String(ntp[i].symbol ? ntp[i].symbol.escapedName : i + 1)}\`: its constraint narrowed: ${pair(shown(oc0), shown(nc0))}`;
      }
    }
    const count = Math.min(os.parameters.length, ns.parameters.length);
    for (let i = 0; i < count; i++) {
      const [op, np] = [os.parameters[i], ns.parameters[i]];
      // (a destructured one has no name: `__0`)
      const pname = String(np.escapedName);
      const label = pname.startsWith('__') ? `parameter ${i + 1}` : `parameter \`${pname}\``;
      const [opt, npt] = [typeOfProp(op), typeOfProp(np)];
      // each parameter compared contravariantly here: TypeScript compares a method's parameters both ways (method
      // bivariance), so `forHeat(heat: Heat)` → `forHeat(heat: Heat.Low)` passes its assignability
      // (a type parameter of each signature in the same place, by the same name, is the same: compared through its
      // constraint, above)
      const sameParameter = opt.flags & ts.TypeFlags.TypeParameter && npt.flags & ts.TypeFlags.TypeParameter && otp.indexOf(opt) >= 0 && otp.indexOf(opt) === ntp.indexOf(npt) && String(opt.symbol && opt.symbol.escapedName) === String(npt.symbol && npt.symbol.escapedName);
      if (!sameParameter && !namesTreeTypes(opt) && !namesTreeTypes(npt) && !assignable(opt, npt)) {
        return `${label}: ${short(shown(opt))} no longer accepted (now ${short(shown(npt))})`;
      }
      const loss = acceptLoss(opt, npt);
      if (loss) return `${label}: ${loss}`;
    }
    const ret = [checker.getReturnTypeOfSignature(os), checker.getReturnTypeOfSignature(ns)];
    const loss = readLoss(ret[0], ret[1]);
    if (loss) return `return type: ${loss}`;
    return null;
  };
  // The classes a type names (declared in the trees, a file both versions share aside), by name: an export's type that
  // reads the same - or names a class of the same name from another file - is compared through them, member by member
  // (`outputs`: the names of those reached where code using the export gets a value - its result, a property, a
  // callback's parameter - not only where it hands one in, a parameter's; `both`: the start is read and made too, a
  // shape's)
  const treeClassesOf = (start, both = false) => {
    const found = new Map();
    found.outputs = new Set();
    const seen = new Set();
    const stack = both ? [[start, 1], [start, -1]] : [[start, 1]];
    let left = 2000;
    // (and whether it found all of them: `incomplete` when it ran out of its budget or met a type it doesn't look
    // into - a conditional, indexed or index type, an index signature; `unique` when it met a unique symbol)
    found.incomplete = false;
    found.unique = false;
    found.params = false;
    const F = ts.TypeFlags;
    while (stack.length) {
      if (left-- <= 0) {
        found.incomplete = true;
        break;
      }
      const [t, pol] = stack.pop();
      if (!t) continue;
      const key = `${t.id}:${pol}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const same = (x) => [x, pol];
      if (t.flags & F.UniqueESSymbol) found.unique = true;
      // (a type parameter declared in either tree: `namesTreeTypes`'s, when its own walk ran out)
      if (t.flags & F.TypeParameter && (!t.symbol || (t.symbol.declarations || []).some((d) => inTrees(d.getSourceFile().fileName)))) found.params = true;
      if (t.flags & (F.Conditional | F.Index | F.IndexedAccess | F.Substitution | F.TemplateLiteral | F.StringMapping)) found.incomplete = true;
      for (const sym of [t.aliasSymbol, t.symbol]) {
        // (a shared file's too: one class swapped for another of its name, each in a file both versions share)
        if (sym && sym.flags & ts.SymbolFlags.Class && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName) || sharedNew.has(d.getSourceFile().fileName))) {
          const name = String(sym.escapedName);
          if (!found.has(name)) found.set(name, sym);
          if (pol > 0) found.outputs.add(name);
        }
      }
      if (t.symbol && t.symbol.flags & ts.SymbolFlags.Class) {
        // (a generic class's instance: its type arguments, not its members - those are the class's, compared by name)
        if (t.target && checker.getTypeArguments) stack.push(...checker.getTypeArguments(t).map(same));
        continue;
      }
      stack.push(...[...(t.types || []), ...(t.aliasTypeArguments || []), ...((t.target && checker.getTypeArguments) ? checker.getTypeArguments(t) : [])].map(same));
      // (a library's generic - an array, a tuple, a `Promise` - by its type arguments alone: its own members' -
      // `push(...items: T[])` - aren't the export's)
      const declared = [t.aliasSymbol, t.symbol].find(Boolean);
      if (t.target && declared && (declared.declarations || []).length && !(declared.declarations || []).some((d) => inTrees(d.getSourceFile().fileName) || sharedNew.has(d.getSourceFile().fileName))) continue;
      if (t.objectFlags & ts.ObjectFlags.Tuple || (t.target && t.target.objectFlags & ts.ObjectFlags.Tuple)) continue;
      if (t.flags & ts.TypeFlags.Object) {
        for (const p of checker.getPropertiesOfType(t)) stack.push(same(typeOfProp(p)));
        if (checker.getIndexInfosOfType && checker.getIndexInfosOfType(t).length) found.incomplete = true;
        for (const sig of [...checker.getSignaturesOfType(t, ts.SignatureKind.Call), ...checker.getSignaturesOfType(t, ts.SignatureKind.Construct)]) {
          stack.push(same(checker.getReturnTypeOfSignature(sig)));
          for (const p of sig.parameters) stack.push([typeOfProp(p), -pol]);
          const predicate = checker.getTypePredicateOfSignature && checker.getTypePredicateOfSignature(sig);
          if (predicate && predicate.type) stack.push(same(predicate.type));
        }
      }
    }
    return found;
  };
  // Whether two versions of a class are one type to code using its instances: the same members (those `classLossOf`
  // compares, instance and static, each as optional and as readonly), each of one type both ways - a generic class's
  // with its type parameters one by position - and its constructors taking the same parameters, the same way. No
  // index signatures, no member naming anything else compared by identity (a class, a unique symbol, `this`).
  const classSame = (os, ns) => {
    if (!os || !ns || !(os.flags & ts.SymbolFlags.Class) || !(ns.flags & ts.SymbolFlags.Class)) return false;
    if (os === ns) return true;
    const sealed = sealedClass(os, ns);
    const flagsOf = (p) => (ts.getDeclarationModifierFlagsFromSymbol ? ts.getDeclarationModifierFlagsFromSymbol(p) : 0);
    const hidden = (p) => internalName(String(p.escapedName)) || String(p.escapedName).startsWith('_') || String(p.escapedName) === 'prototype' || (flagsOf(p) & ts.ModifierFlags.Private) !== 0 || (sealed && (flagsOf(p) & ts.ModifierFlags.Protected) !== 0) || !!(p.valueDeclaration && p.valueDeclaration.name && ts.isPrivateIdentifier && ts.isPrivateIdentifier(p.valueDeclaration.name));
    const thisTyped = (t) => /\bthis\b/.test(shown(t));
    // one type both ways: by assignability, or - naming the class's type parameters `ap`/`bp` - with them one type
    const same = (a, b, ap, bp) => {
      if (a === b) return true;
      if (!namesTreeTypes(a) && !namesTreeTypes(b)) return assignable(a, b) && assignable(b, a);
      if (!ap.length || ap.length !== bp.length || namesTreeClasses(a) || namesTreeClasses(b) || thisTyped(a) || thisTyped(b)) return false;
      return unifiedAssignable(a, ap, b, bp) === true && unifiedAssignable(b, bp, a, ap) === true;
    };
    const sides = [
      [checker.getDeclaredTypeOfSymbol(os), checker.getDeclaredTypeOfSymbol(ns), true],
      [checker.getTypeOfSymbolAtLocation(os, before.sf), checker.getTypeOfSymbolAtLocation(ns, after.sf), false],
    ];
    const MOD = ts.ModifierFlags.Readonly | ts.ModifierFlags.Protected | ts.ModifierFlags.Abstract;
    for (const [ot0, nt0, instance] of sides) {
      if (checker.getIndexInfosOfType && (checker.getIndexInfosOfType(ot0).length || checker.getIndexInfosOfType(nt0).length)) return false;
      const [otp, ntp] = instance ? [ot0.typeParameters || [], nt0.typeParameters || []] : [[], []];
      const [op, np] = [checker.getPropertiesOfType(ot0).filter((p) => !hidden(p)), checker.getPropertiesOfType(nt0).filter((p) => !hidden(p))];
      if (op.length !== np.length) return false;
      for (const p of op) {
        const q = checker.getPropertyOfType(nt0, String(p.escapedName));
        if (!q || hidden(q) || (p.flags & ts.SymbolFlags.Optional) !== (q.flags & ts.SymbolFlags.Optional) || (flagsOf(p) & MOD) !== (flagsOf(q) & MOD)) return false;
        if (!same(typeOfProp(p), typeOfProp(q), otp, ntp)) return false;
      }
      if (instance) continue;
      // the constructors: as many, each taking the same parameters (their own type parameters - the class's - one by
      // position)
      const [oc, nc] = [checker.getSignaturesOfType(ot0, ts.SignatureKind.Construct), checker.getSignaturesOfType(nt0, ts.SignatureKind.Construct)];
      if (oc.length !== nc.length) return false;
      for (let s0 = 0; s0 < oc.length; s0++) {
        const [x, y] = [oc[s0], nc[s0]];
        const [xp, yp] = [x.typeParameters || [], y.typeParameters || []];
        if (x.parameters.length !== y.parameters.length || xp.length !== yp.length || requiredCount(x) !== requiredCount(y)) return false;
        for (let i = 0; i < x.parameters.length; i++) {
          const [a, b] = [x.parameters[i], y.parameters[i]];
          if (isRest(a) !== isRest(b) || !same(typeOfProp(a), typeOfProp(b), xp, yp)) return false;
        }
      }
    }
    return true;
  };
  // whether an export's two types, reading the same, are one type: every class they name (by name) the same in
  // both (`classSame`), and nothing else compared by identity in them
  const classesSame = (o, n) => {
    const [oc, nc] = [treeClassesOf(o), treeClassesOf(n)];
    if (oc.incomplete || nc.incomplete || oc.unique || nc.unique || oc.size === 0 || oc.size !== nc.size) return false;
    for (const [name, os] of oc) {
      if (!classSame(os, nc.get(name))) return false;
    }
    return true;
  };
  // the first loss of a class the old type names against the new type's class of its name: `null` when none
  // (`ownListed`: leaving out a class this entry exports - its own changes are listed with their own verdicts, and an
  // export that only names it, unchanged, isn't changed again by them: `first<T>(s: Stream<T>): T` when
  // `Stream.next` narrowed is `Stream.next`'s change, not a second one of `first`'s)
  // (`shape`: the type is made by consumers as well as read - its classes are where they get them too. A class with
  // private or protected members reached only where code hands one in - a parameter - is an instance that code
  // made from the class it has: its members' changes don't change what the export takes)
  const namedClassLoss = (o, n, ownListed = false, shape = false) => {
    const [oc, nc] = [treeClassesOf(o, shape), treeClassesOf(n, shape)];
    for (const [name, os] of oc) {
      const ns = nc.get(name);
      if (!ns || ns === os) continue;
      if (ownListed && (exportedHere(os) || exportedHere(ns))) continue;
      if (!oc.outputs.has(name) && !nc.outputs.has(name) && nominalInstance(checker.getDeclaredTypeOfSymbol(os)) && nominalInstance(checker.getDeclaredTypeOfSymbol(ns))) continue;
      const loss = classLossOf(os, ns, name);
      if (loss) return loss;
    }
    return null;
  };
  // An owner's index signatures old and new (its instance type's, then its static side's), by key type: one gone, or
  // one whose values no longer fit where they're read - or, in a shape consumers make (`parentKind` interface or
  // type, not one only the package implements), no longer take what was set - is breaking; one added is a feature;
  // the same both ways is compatible. `null` when they can't be read (left to what follows).
  const indexLoss = (owner, change) => {
    if (!checker.getIndexInfosOfType) return null;
    const infos = (side) => {
      const sym = resolve(side.map.get(owner));
      if (!sym) return null;
      const out0 = [checker.getIndexInfosOfType(checker.getDeclaredTypeOfSymbol(sym))];
      out0.push(isValue(sym) ? checker.getIndexInfosOfType(checker.getTypeOfSymbolAtLocation(sym, side.sf)) : []);
      return out0;
    };
    const [oi, ni] = [infos(before), infos(after)];
    if (!oi || !ni) return null;
    const written = change.parentKind !== 'class' && change.implementedBy !== 'package';
    const keyOf = (i) => plain(i.keyType);
    let differs = false;
    for (let side = 0; side < 2; side++) {
      for (const o of oi[side]) {
        const key = short(shown(o.keyType));
        const n = ni[side].find((x) => keyOf(x) === keyOf(o));
        if (!n) return { verdict: 'breaking', reason: `the index signature for \`${key}\` keys removed: code reading or setting a member by such a key no longer compiles (TypeScript)` };
        if (!o.isReadonly && n.isReadonly && written) return { verdict: 'breaking', reason: `the index signature for \`${key}\` keys now readonly: code setting a member by such a key no longer compiles (TypeScript)` };
        if (o.type === n.type) continue;
        const identity = namesTreeTypes(o.type) || namesTreeTypes(n.type);
        const fits = assignable(n.type, o.type);
        const takes = assignable(o.type, n.type);
        const values = pair(short(shown(o.type)), short(shown(n.type)));
        if (!fits) return identity ? { verdict: 'review', reason: `the values by \`${key}\` keys: TypeScript compares the types it names by identity across the two versions (enums, classes, unique symbols, type parameters): ${values}` } : { verdict: 'breaking', reason: `the values by \`${key}\` keys no longer fit where they're read (TypeScript): ${values}` };
        if (!takes && written) return identity ? { verdict: 'review', reason: `the values by \`${key}\` keys: TypeScript compares the types it names by identity across the two versions (enums, classes, unique symbols, type parameters): ${values}` } : { verdict: 'breaking', reason: `the values by \`${key}\` keys narrowed: code setting what it set no longer compiles (TypeScript): ${values}` };
        if (!fits || !takes) differs = true;
      }
    }
    const added = [0, 1].some((side) => ni[side].some((n) => !oi[side].some((o) => keyOf(o) === keyOf(n))));
    if (added) return { verdict: 'feature', reason: 'an index signature added (TypeScript)' };
    return differs ? { verdict: 'feature', reason: 'the index signature\'s values narrowed: code reading them gets fewer (TypeScript)' } : { verdict: 'compatible', reason: 'the same index signatures (TypeScript)' };
  };
  const out = [];
  // (each result echoes its change's kind: an interface and the const of its name share the name, and each gets its
  // own verdict)
  let current = null;
  const pushResults = out.push.bind(out);
  out.push = (...rs) => pushResults(...rs.map((r) => ({ ...r, kind: current.kind })));
  for (const change of item.changes) {
    current = change;
    const o = typeOf(before, change);
    const n = typeOf(after, change);
    // a member or export syntax saw removed but couldn't rule out being inherited or re-exported: TypeScript looks
    // it up through the bases and `export *` - not there at all is a removal
    if (change.change === 'removed' && o && !n) {
      const member = change.name.includes('.') && change.parentKind ? splitMember(change.name) : null;
      const ownerThere = member ? !!resolve(after.map.get(member[0])) : true;
      // a class that became a function (a React class component turned function component): its class members -
      // state, lifecycle methods, statics - are gone, which matters to subclasses and refs, not to calls or JSX
      if (member && ownerThere && constructs(before, member[0]) && !constructs(after, member[0])) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `\`${member[0]}\` is no longer a class: its members are gone for subclasses and refs; calls and JSX are unaffected (TypeScript)` });
        continue;
      }
      if (ownerThere && after.sf) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: member ? `removed: not on \`${member[0]}\`, own or inherited (TypeScript)` : 'removed: not exported, re-exports included (TypeScript)' });
      }
      continue;
    }
    // an index signature (`[k: string]: number`, its member named `[index]`): no member TypeScript names - compared
    // through the owner's index infos, each key type's value type by position: read (the new values must fit where
    // the old ones were used) and, in a shape consumers make too, set (each old value must still be taken)
    if (change.change === 'changed' && change.name.includes('.') && change.parentKind && splitMember(change.name)[1] === '[index]') {
      const r = indexLoss(splitMember(change.name)[0], change);
      if (r) {
        out.push({ id: item.id, name: change.orig || change.name, ...r });
        continue;
      }
    }
    // a member whose computed name's key isn't a literal or a unique symbol (`[Symbol_observable]` of a
    // `string | symbol`): TypeScript gives the class no such member in either version - nothing typed code can reach
    if (!o && !n && change.change !== 'removed' && change.name.includes('.') && change.parentKind && splitMember(change.name)[1].startsWith('[')) {
      const ownerOf = (side) => resolve(side.map.get(splitMember(change.name)[0]));
      if (ownerOf(before) && ownerOf(after)) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: 'not a member TypeScript sees: its computed key isn\'t a literal or unique symbol (TypeScript)' });
        continue;
      }
    }
    // a class's constructor: compared as a class's is, its construct signatures (not a member TypeScript names)
    if (change.parentKind === 'class' && change.name.endsWith('.constructor')) {
      const owner = splitMember(change.name)[0];
      const loss = classLoss(owner);
      if (loss) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `${loss} (TypeScript)` });
        continue;
      }
    }
    if (!o || !n) continue;
    const [om, nm] = [memberOf(before, change).prop, memberOf(after, change).prop];
    // an enum member's value: its literal type prints by name (`TimeUnit.MINUTES`) in both versions, whatever its
    // value - compared by value (values persisted, sent or compared against literals change meaning)
    if (change.parentKind === 'enum' && om && nm && om.valueDeclaration && nm.valueDeclaration) {
      const [ov, nv] = [checker.getConstantValue(om.valueDeclaration), checker.getConstantValue(nm.valueDeclaration)];
      if (ov !== undefined || nv !== undefined) {
        const show = (v) => (typeof v === 'string' ? JSON.stringify(v) : String(v));
        out.push(ov === nv
          ? { id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: 'same value (TypeScript)' }
          : { id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `enum member's value changed (TypeScript): ${show(ov)} → ${show(nv)}`, before: show(ov), after: show(nv) });
        continue;
      }
    }
    // a property's `?`: compared on its own - `content?: ReactNode` and `content: ReactNode` have one type (it holds
    // `undefined` already), yet code leaving it out stops compiling
    const optional = (p) => !!(p && p.flags & ts.SymbolFlags.Optional);
    if (om && nm && om.flags & ts.SymbolFlags.Property && nm.flags & ts.SymbolFlags.Property && optional(om) !== optional(nm)) {
      const owner0 = change.name.includes('.') && change.parentKind ? splitMember(change.name)[0] : change.name;
      // (read only - a class's property, an interface only the package implements - or created by consumers too)
      const readOnly0 = change.parentKind === 'class' || change.implementedBy === 'package';
      const [verdict, reason] = optional(om)
        ? (readOnly0 ? ['feature', `now always set (TypeScript): only this package creates \`${owner0}\`, code outside reads it`] : ['breaking', 'now required (TypeScript): code creating it without it no longer compiles'])
        : (readOnly0 ? ['breaking', 'now optional (TypeScript): code reading it may get `undefined`'] : ['feature', 'now optional (TypeScript): code creating it may leave it out; code reading it may get `undefined`']);
      out.push({ id: item.id, name: change.orig || change.name, verdict, reason });
      continue;
    }
    const [ot, nt] = [canon(norm(text(o))), canon(norm(text(n)))];
    // (a type naming declarations compared by identity: the same type, below, when it reads the same; left to review
    // when it doesn't and it's large - not asked, as relating two copies of a large type (a schema's) takes TypeScript
    // seconds each)
    const named = namesTreeTypes(o) || namesTreeTypes(n);
    // (only when what it names by identity is a type parameter - unified by assignability - or declared in a file both
    // versions share: a class whose file changed may read the same through another spelling - `type C = Ctx` inlined,
    // an import renamed - and still have changed)
    const sameNamed = ot === nt && named && !namesTreeClasses(o) && !namesTreeClasses(n);
    const unasked = !sameNamed && named && Math.max(ot.length, nt.length) > 2000;
    const fits = sameNamed || (!unasked && assignable(n, o)); // the new type where the old one was used
    const takes = sameNamed || (!unasked && assignable(o, n)); // an old value where the new type is expected
    // an unresolved type is `any`, which fits everything: nothing can be concluded from it
    // - but the two read differently, so the type did change: left to review with both types, not dropped (an
    // inferred type with `any` in it would otherwise never be compared at all)
    // (by its flags, not its text: `keyof any` and React's HTML attributes print `any` without being it)
    const isAny = (t, depth = 0) => {
      if (!t || depth > 2) return false;
      if (t.flags & ts.TypeFlags.Any) return true;
      if (t.flags & (ts.TypeFlags.Union | ts.TypeFlags.Intersection)) return t.types.some((x) => isAny(x, depth + 1));
      return checker.getSignaturesOfType(t, ts.SignatureKind.Call).some((sig) => isAny(checker.getReturnTypeOfSignature(sig), depth + 1) || sig.parameters.some((p) => isAny(typeOfProp(p), depth + 1)));
    };
    // (deeper than that, `any` where the two differ: one side's type unresolved - `{initialData: any}` against the
    // type the other resolved - is no verdict either)
    const unknown = isAny(o) || isAny(n) || anyWhereDiffers(ot, nt);
    if (unknown && ot !== nt) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `type changed, with \`any\` in it: assignability can't judge it (TypeScript): ${pair(ot, nt)}`, before: short(ot), after: short(nt) });
      continue;
    }
    // a member gone, or a member's type narrowed where it's set: breaking, whatever assignability says - and checked
    // before the texts are compared (an alias's text names the aliases in it: `A | B` reads the same when `B` lost a
    // member). Not for a method of an interface consumers implement: judged from their side, below.
    const owner = change.name.includes('.') && change.parentKind ? splitMember(change.name) : null;
    const isShape = change.kind === 'type' || change.kind === 'interface' || (['property', 'method', 'getter', 'setter'].includes(change.kind) && (change.parentKind === 'interface' || change.parentKind === 'type'));
    const hasCalls = (t) => checker.getSignaturesOfType(checker.getNonNullableType(t), ts.SignatureKind.Call).length > 0;
    if (!(owner && change.implementedBy === 'consumers' && hasCalls(o) && hasCalls(n))) {
      const loss = memberLoss(o, n, change, isShape, owner && change.implementedBy === 'package');
      if (loss) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `${loss} (TypeScript)`, before: short(ot), after: short(nt) });
        continue;
      }
    }
    // a class as a whole (its text the same, a type it names changed - a `_` alias its method takes): compared by
    // identity, so not by assignability - its public members are, one by one, as a member change would be
    if (!owner && change.kind === 'class') {
      const loss = classLoss(change.name);
      if (loss) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `${loss} (TypeScript)`, before: short(ot), after: short(nt) });
        continue;
      }
    }
    // the same type, written in both trees - when assignability agrees, or can't judge it (types compared by
    // identity): `(size: Size) => number` reads the same when `Size` lost a literal
    // (not "the same text and it names a class": the class - or an alias it names - may have changed; only TypeScript's
    // assignability both ways says it's the same)
    if (ot === nt && fits && takes) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: change.change === 'removed' ? 'still there, the same type: inherited or re-exported (TypeScript)' : 'same type (TypeScript)' });
      continue;
    }
    // it doesn't fit, but the comparison crossed types compared by identity: not a verdict
    // (not for a member consumers implement that's called: judged from their side below, by the whole member's
    // assignability - which unifies a generic method's type parameters - and its own identity check, without them)
    const implementedCall = owner && change.implementedBy === 'consumers' && hasCalls(o) && hasCalls(n);
    if (!fits && !implementedCall && (namesTreeTypes(o) || namesTreeTypes(n))) {
      // (a class it names - the same class, or one of its name - compared member by member first: one lost or
      // narrowed is a break for code using what the export hands out or takes)
      // (an export only probed - it reads the same, a declaration it names changed - isn't changed by an exported
      // class's own listed changes)
      const loss = namedClassLoss(o, n, !!change.probe, isShape);
      if (loss) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `${loss} (TypeScript)`, before: short(ot), after: short(nt) });
        continue;
      }
      // (reading the same, every class it names the same type to code using it - its type parameters renamed, a
      // private member changed: the same type)
      if (ot === nt && classesSame(o, n)) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: 'same type: the classes it names have the same members (TypeScript)' });
        continue;
      }
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `TypeScript compares the types it names by identity across the two versions (enums, classes, unique symbols, type parameters): ${pair(ot, nt)}`, before: short(ot), after: short(nt) });
      continue;
    }
    // an interface consumers implement and hand to the package (a plugin, callback object, adapter, options object):
    // judged from their side - their implementations must still fit the member's type. What a method receives may
    // change (an implementation still compiles); what it returns must still fit.
    const member = change.name.includes('.') && change.parentKind ? splitMember(change.name) : null;
    // (a data member - a prop's value - is read too: judged as the shape's member it is, below)
    const consumerCalls = (t) => checker.getSignaturesOfType(checker.getNonNullableType(t), ts.SignatureKind.Call);
    if (member && change.implementedBy === 'consumers' && consumerCalls(o).length && consumerCalls(n).length) {
      const owner = member[0];
      const calls = consumerCalls;
      const [oc, nc] = [calls(o), calls(n)];
      if (oc.length && nc.length) {
        const [oRet, nRet] = [checker.getReturnTypeOfSignature(oc[0]), checker.getReturnTypeOfSignature(nc[0])];
        // (a generic signature's return names its own type parameter - the old `T` and the new one are two
        // declarations, never assignable alone: only the whole member's assignability, which unifies them, says)
        const generic = [...oc, ...nc].some((sig) => (sig.typeParameters || []).length > 0);
        // the parameters whose types read differently: what a reason names
        const paramText = (sig, i) => (sig.parameters[i] ? canon(norm(text(checker.getTypeOfSymbolAtLocation(sig.parameters[i], sig.parameters[i].valueDeclaration || before.sf)))) : null);
        const differing = [];
        for (let i = 0; i < Math.max(oc[0].parameters.length, nc[0].parameters.length); i++) {
          const [a, b] = [paramText(oc[0], i), paramText(nc[0], i)];
          if (a !== b) differing.push({ name: (nc[0].parameters[i] || oc[0].parameters[i]).name, a, b });
        }
        if (takes) {
          // an implementation written to the old member is still one of the new: what it receives got wider or
          // narrower (a method's parameters are compared both ways, as \`implements\` and an object literal are; a
          // function-typed property's strictly), what it returns still fits
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: `what implementations of \`${owner}\` receive changed, what they return still fits (TypeScript)`, before: short(ot), after: short(nt) });
        } else if (!generic && !(nRet.flags & ts.TypeFlags.Void || assignable(oRet, nRet))) {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\`: what it returns must now be narrower (TypeScript): ${pair(text(oRet), text(nRet))}`, before: short(ot), after: short(nt) });
        } else if (namesTreeClasses(o) || namesTreeClasses(n)) {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `TypeScript compares the types it names by identity across the two versions (enums, classes, unique symbols): ${pair(ot, nt)}`, before: short(ot), after: short(nt) });
        } else if (differing.length) {
          // what it receives no longer fits an implementation of the old member: unrelated (\`{a: string}\` →
          // \`{b: number}\`), a callback that now takes less, a parameter a function-typed property now passes
          // wider, or fewer arguments than an implementation needs - \`class P implements X\` and an object
          // literal stop compiling
          const [d] = differing;
          const what = d.a === null ? `parameter \`${d.name}\` added` : d.b === null ? `parameter \`${d.name}\` no longer passed` : `parameter \`${d.name}\`: ${pair(d.a, d.b)}`;
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\`: an implementation of the old member no longer fits, ${what} (TypeScript)${differing.length > 1 ? ` (+${differing.length - 1} more)` : ''}`, before: short(ot), after: short(nt) });
        } else {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\`: an implementation of the old member no longer fits (TypeScript): ${pair(ot, nt)}`, before: short(ot), after: short(nt) });
        }
      } else if (takes) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: `implementations of \`${owner}\` still fit (TypeScript)`, before: short(ot), after: short(nt) });
      } else {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\` (TypeScript): ${pair(ot, nt)}`, before: short(ot), after: short(nt) });
      }
      continue;
    }
    // an output that only got wider - more values, a `void` alternative dropped (`void | {e?: A}` → `{e?: A | B}`):
    // code reading it may get values it didn't handle - review, like a widened constant list
    const nonVoid = (t) => (t.flags & ts.TypeFlags.Union ? t.types : [t]).filter((x) => !(x.flags & (ts.TypeFlags.Void | ts.TypeFlags.Undefined)));
    // (not one that now may be missing - an optional field, `undefined`, `null`: code reading it stops compiling)
    const nullish = (t) => (t.match(/\?:|\bundefined\b|\bnull\b/g) || []).length;
    const addsNullish = nullish(nt) > nullish(ot);
    const loosely = !addsNullish && nonVoid(o).length > 0 && nonVoid(o).every((x) => assignable(x, n));
    const widened = takes || loosely;
    // (an interface's or object type's members - properties and methods: consumers both create its values, or
    // implement it, and read them)
    // a constant's value changed with its literal type (`VERSION = "1.2.7"` → `"1.2.8"`): a value consumers read, not
    // a type they write against
    const literal = (t) => /^"[^"]*"$|^'[^']*'$|^-?\d[\d.]*$/.test(t);
    if (literal(ot) && literal(nt) && (change.kind === 'variable' || change.parentKind === 'class')) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `a constant's value changed (TypeScript): ${pair(ot, nt)}`, before: short(ot), after: short(nt) });
      continue;
    }
    const shape = change.kind === 'type' || change.kind === 'interface' || (['property', 'method', 'getter', 'setter'].includes(change.kind) && (change.parentKind === 'interface' || change.parentKind === 'type'));
    // a value consumers read (a constant, a list of names), not call: one that only got wider still reads
    const noCalls = checker.getSignaturesOfType(o, ts.SignatureKind.Call).length === 0 && checker.getSignaturesOfType(n, ts.SignatureKind.Call).length === 0;
    const readValue = noCalls && change.kind === 'variable';
    // only the package implements it: code outside only reads it
    const readOnly = member && change.implementedBy === 'package';
    let verdict;
    let reason;
    if (fits && takes) {
      [verdict, reason] = ['compatible', ot === nt ? 'same type (TypeScript)' : 'equivalent type (TypeScript)'];
    } else if (shape) {
      // consumers both create values of a shape and read them
      if (fits && readOnly) [verdict, reason] = ['compatible', `narrower (TypeScript): only this package implements \`${member[0]}\`, code outside reads it`];
      // (code outside only reads it: more values than it handles)
      else if (widened && readOnly) [verdict, reason] = ['breaking', `wider (TypeScript): only this package implements \`${member[0]}\`, code outside reading it may get values it doesn't handle: ${pair(ot, nt)}`];
      // (a value code outside created - an object literal, JSX props, an argument - that the new type rejects: a
      // literal dropped from a union, a member now required)
      // (unless the old one not fitting the new crossed types compared by identity: not a verdict)
      else if (fits && (namesTreeTypes(o) || namesTreeTypes(n))) [verdict, reason] = ['review', `TypeScript compares the types it names by identity across the two versions (enums, classes, unique symbols, type parameters): ${pair(ot, nt)}`];
      else if (fits) [verdict, reason] = ['breaking', `narrower (TypeScript): code reading it is fine, code creating it no longer fits: ${pair(ot, nt)}`];
      // (code creating it - object literals, JSX props, arguments - still compiles: new values to pass)
      else if (widened) [verdict, reason] = ['feature', 'wider (TypeScript): code creating it is fine; code reading it may get more than it handles'];
      else [verdict, reason] = ['breaking', `type changed incompatibly (TypeScript): ${pair(ot, nt)}`];
    } else if (fits) {
      [verdict, reason] = ['feature', 'the new type fits everywhere the old one was used (TypeScript)'];
    } else if (widened && readValue) {
      [verdict, reason] = ['review', 'wider (TypeScript): code reading it may get values it didn\'t before'];
    } else {
      [verdict, reason] = ['breaking', `the new type doesn't fit where the old one was used (TypeScript): ${pair(ot, nt)}`];
    }
    // (by its full name: a subpath's change is `<subpath>:<export>`; the types TypeScript resolved, for a change
    // whose source reads the same - a type left to inference)
    out.push({ id: item.id, name: change.orig || change.name, verdict, reason, before: short(ot), after: short(nt) });
  }
  return out;
}

// A type's text with every union's (and intersection's) members sorted, at every depth - for comparing only.
function canonType(t) {
  const s = t.trim();
  const arrow = topLevel(s, '=>');
  if (arrow >= 0) return `${canonGroups(s.slice(0, arrow))} => ${canonType(s.slice(arrow + 2))}`;
  for (const sep of ['|', '&']) {
    const parts = splitTop(s, sep).map((p) => p.trim()).filter(Boolean);
    if (parts.length > 1) return [...new Set(parts.map(canonType))].sort().join(` ${sep} `);
  }
  return canonGroups(s);
}

// `s` with what's inside each bracket canonical
function canonGroups(s) {
  let out = '';
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if ('([{<'.includes(c)) {
      const close = closing(s, i);
      if (close > i) {
        const inner = splitTop(s.slice(i + 1, close), ';').map((part) => splitTop(part, ',').map((el) => {
          const at = topLevel(el, ':');
          return at >= 0 ? `${canonGroups(el.slice(0, at).trim())}: ${canonType(el.slice(at + 1))}` : canonType(el);
        }).join(', ')).join('; ');
        out += c + inner + s[close];
        i = close;
        continue;
      }
    }
    out += c;
  }
  return out.replace(/\s+/g, ' ').trim();
}

// depth tracking shared by the helpers: brackets, quotes, and `=>`'s `>` not closing anything
function scan(s, visit) {
  let depth = 0;
  let quote = null;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (quote) {
      if (c === quote && s[i - 1] !== '\\') quote = null;
      continue;
    }
    if (visit(i, depth) === true) return;
    if (c === '"' || c === "'" || c === '`') quote = c;
    else if ('([{<'.includes(c)) depth++;
    else if (')]}'.includes(c)) depth--;
    else if (c === '>' && s[i - 1] !== '=') depth--;
  }
}

function topLevel(s, pat) {
  let found = -1;
  scan(s, (i, depth) => {
    if (depth === 0 && s.startsWith(pat, i)) {
      found = i;
      return true;
    }
  });
  return found;
}

function splitTop(s, sep) {
  const out = [];
  let last = 0;
  scan(s, (i, depth) => {
    if (depth === 0 && s[i] === sep) {
      out.push(s.slice(last, i));
      last = i + 1;
    }
  });
  out.push(s.slice(last));
  return out;
}

function closing(s, open) {
  let found = -1;
  let depth = 0;
  scan(s.slice(open), (i, d) => {
    const c = s[open + i];
    // (the depth before this character: an opener raises it, a closer at depth 1 closes the group)
    if (')]}'.includes(c) || (c === '>' && s[open + i - 1] !== '=')) {
      if (d === 1) {
        found = open + i;
        return true;
      }
    }
    depth = d;
  });
  return found;
}

// `Owner.member`, the owner's name never holding a dot
function splitMember(name) {
  const i = name.indexOf('.');
  return [name.slice(0, i), name.slice(i + 1)];
}

function short(t) {
  return t.length > 80 ? `${t.slice(0, 77)}…` : t;
}

// whether `any` is in what differs between two types' texts (their common start and end cut, at word boundaries)
function anyWhereDiffers(a, b) {
  if (a === b) return false;
  let p = 0;
  while (p < a.length && p < b.length && a[p] === b[p]) p++;
  let s = 0;
  while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
  const word = /[\w$]/;
  while (p > 0 && word.test(a[p - 1])) p--;
  while (s > 0 && word.test(a[a.length - s])) s--;
  // (not `keyof any`: a key type, not an unresolved one)
  const any = /(^|[^\w$.])any(?![\w$])/;
  const has = (t) => any.test(t.replace(/\bkeyof\s+any\b/g, 'PropertyKey'));
  return has(a.slice(p, a.length - s)) || has(b.slice(p, b.length - s));
}

// `old → new` for a reason: long ones cut around the part that differs (two long types sharing their start read the
// same cut at 80 characters), and one that reads the same said so - never the same text on both sides
function pair(a, b) {
  if (a === b) return `${short(a)} (reads the same: a type it names changed)`;
  if (a.length <= 80 && b.length <= 80) return `${a} → ${b}`;
  let p = 0;
  while (p < a.length && p < b.length && a[p] === b[p]) p++;
  let s = 0;
  while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
  const cut = (t) => {
    const from = Math.max(0, p - 20);
    const to = Math.min(t.length, t.length - s + 20);
    return short(`${from > 0 ? '…' : ''}${t.slice(from, to)}${to < t.length ? '…' : ''}`);
  };
  return `${cut(a)} → ${cut(b)}`;
}
