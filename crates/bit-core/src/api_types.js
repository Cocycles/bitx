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

// The workspace's TypeScript as a backend: TypeScript 5/6's compiler API in this process, or TypeScript 7's native
// compiler through its API (`typescript/sync`, 7.1 on: a tsc process answering over stdio). Throws `noApi` for a
// TypeScript with neither (7.0 ships no API).
function loadTypeScript(root) {
  const fromRoot = createRequire(path.join(root, 'package.json'));
  let ts;
  try {
    ts = fromRoot('typescript');
  } catch {
    const bit = fs.realpathSync(path.join(root, 'node_modules', '@teambit', 'bit'));
    const tsAspect = require.resolve('@teambit/typescript', { paths: [bit] });
    return inProcess(require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] })));
  }
  if (typeof ts.createProgram === 'function') return inProcess(ts);
  let sync = null;
  try {
    sync = fromRoot('typescript/sync');
  } catch {}
  if (sync && typeof sync.API === 'function') return native(sync, fromRoot('typescript/ast'), ts.version, root);
  const e = new Error(`the workspace's TypeScript ${ts.version} has no compiler API: 7.0 ships none, 7.1 adds one`);
  e.noApi = true;
  throw e;
}

// TypeScript 5/6: its compiler API, in this process
function inProcess(ts) {
  return {
    ts,
    version: ts.version,
    createProgram(files, project) {
      const opts = options(ts, project);
      const program = ts.createProgram(files, opts, cachingHost(ts, opts));
      const checker = program.getTypeChecker();
      if (typeof checker.isTypeAssignableTo !== 'function') throw new Error(`typescript ${ts.version} has no isTypeAssignableTo`);
      return {
        checker,
        sourceFile: (file) => program.getSourceFile(file),
        moduleExports(sf) {
          const mod = sf && checker.getSymbolAtLocation(sf);
          return mod ? checker.getExportsOfModule(mod) : null;
        },
        canon: (p) => p,
        x: {
          types: (t) => t.types,
          symbol: (t) => t.symbol,
          aliasSymbol: (t) => t.aliasSymbol,
          parts: (t) => [...(t.types || []), ...(t.aliasTypeArguments || []), ...((t.target && checker.getTypeArguments) ? checker.getTypeArguments(t) : []), ...[t.type, t.objectType, t.indexType].filter((x) => x && typeof x === 'object' && 'flags' in x)],
          declFiles: (sym) => (sym.declarations || []).map((d) => d.getSourceFile().fileName),
          params: (sig) => sig.parameters,
          typeParams: (sig) => sig.typeParameters || [],
          typeAt: (sym, fallback) => checker.getTypeOfSymbolAtLocation(sym, sym.valueDeclaration || fallback),
          typeOf: (p, fallback) => (checker.getTypeOfSymbol ? checker.getTypeOfSymbol(p) : checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || fallback)),
          constantValue: (sym) => checker.getConstantValue(sym.valueDeclaration),
        },
      };
    },
    close() {},
  };
}

// TypeScript 7.1 on: the native compiler's API - the same checker, its objects' links behind methods (a type's
// symbol, a union's members), its declarations as handles (their file by its canonical path), and every call a
// request to the tsc process it starts
function native(sync, ast, version, root) {
  const api = new sync.API({ cwd: root });
  const { TypeFlags, ObjectFlags } = sync;
  const ts = { SymbolFlags: sync.SymbolFlags, TypeFlags, TypeFormatFlags: sync.TypeFormatFlags, IndexKind: sync.IndexKind, SignatureKind: sync.SignatureKind };
  return {
    ts,
    version,
    createProgram(files, project) {
      // (its options as TypeScript parses them - the API takes its enums' numbers, not their names)
      const opts = project ? api.parseConfigFile(project).options : { strict: true };
      const program = api.createProgram(files, { ...opts, strictFunctionTypes: true, strictNullChecks: opts.strictNullChecks !== false, noEmit: true, skipLibCheck: true, allowJs: true, declaration: false, composite: false, incremental: false });
      const checker = program.getProject().checker;
      const name = (s) => String(s.escapedName);
      return {
        checker,
        sourceFile: (file) => program.getSourceFile(file),
        // its exports - and those of each `export * from` (7.1's getExportsOfModule leaves them out), a name the
        // module exports itself first
        moduleExports(sf) {
          const mod = sf && checker.getSymbolAtLocation(sf);
          if (!mod) return null;
          const found = new Map();
          const seen = new Set();
          const collect = (file, symbol, star) => {
            for (const s of checker.getExportsOfModule(symbol)) {
              if (!found.has(name(s)) && !(star && name(s) === 'default')) found.set(name(s), s);
            }
            for (const st of file.statements) {
              if (st.kind !== ast.SyntaxKind.ExportDeclaration || st.exportClause || !st.moduleSpecifier) continue;
              const target = checker.getSymbolAtLocation(st.moduleSpecifier);
              const decl = target && target.declarations && target.declarations[0];
              if (!decl || seen.has(decl.path)) continue;
              seen.add(decl.path);
              const next = program.getSourceFileByPath(decl.path);
              if (next) collect(next, target, true);
            }
          };
          collect(sf, mod, false);
          return [...found.values()];
        },
        canon: (p) => program.getCanonicalFileName(p),
        x: {
          types: (t) => (t.flags & (TypeFlags.Union | TypeFlags.Intersection) ? t.getTypes() : undefined),
          symbol: (t) => (t.symbol ? t.getSymbol() : undefined),
          aliasSymbol: (t) => (t.aliasSymbol ? t.getAliasSymbol() : undefined),
          parts: (t) => [
            ...(t.flags & (TypeFlags.Union | TypeFlags.Intersection) ? t.getTypes() : []),
            ...(t.aliasTypeArguments && t.aliasTypeArguments.length ? t.getAliasTypeArguments() : []),
            ...(t.flags & TypeFlags.Object && t.objectFlags & ObjectFlags.Reference ? checker.getTypeArguments(t) : []),
            ...(t.flags & TypeFlags.Index ? [t.getTarget()] : []),
            ...(t.flags & TypeFlags.IndexedAccess ? [t.getObjectType(), t.getIndexType()] : []),
          ].filter(Boolean),
          declFiles: (sym) => (sym.declarations || []).map((d) => d.path),
          params: (sig) => sig.getParameters(),
          typeParams: (sig) => sig.getTypeParameters(),
          typeAt: (sym) => checker.getTypeOfSymbol(sym),
          typeOf: (p) => checker.getTypeOfSymbol(p),
          constantValue: (sym) => checker.getConstantValue(sym.valueDeclaration.resolve()),
        },
      };
    },
    close() {
      api.close();
    },
  };
}

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', () => {
  const { root, items } = JSON.parse(input);
  let backend;
  try {
    backend = loadTypeScript(root);
  } catch (e) {
    process.stdout.write(JSON.stringify({ version: '', results: [], errors: [{ id: '*', error: e.noApi ? e.message : `typescript isn't installed in the workspace: ${e.message}` }] }));
    return;
  }
  const ts = backend.ts;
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
      program = backend.createProgram(group.flatMap((i) => [i.oldMain, i.newMain]), project || null);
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
  try {
    backend.close();
  } catch {}
  process.stdout.write(JSON.stringify({ version: backend.version, results, errors, timings }));
});

// TypeScript's own compiler host, its lookups of what's on disk answered once each: resolving every file's imports
// asks about the same files and directories many times over (nothing changes on disk while the worker runs)
function cachingHost(ts, opts) {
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
  return host;
}

// whether a type names a declaration of the two trees compared by identity (`namesTreeTypes`), by the trees: a type is
// one program's, so the answers of every program's items sharing their trees are kept together
const treeTypesMemos = new Map();
function treeTypesMemo(trees) {
  if (!treeTypesMemos.has(trees)) treeTypesMemos.set(trees, new WeakMap());
  return treeTypesMemos.get(trees);
}

function options(ts, project) {
  let opts = { strict: true };
  if (project) {
    const read = ts.readConfigFile(project, ts.sys.readFile);
    // (its options only: the files it would include aren't listed - on a large workspace, walking every directory
    // took longer than the judgement)
    if (!read.error) opts = ts.parseJsonConfigFileContent(read.config, { ...ts.sys, readDirectory: () => [] }, path.dirname(project)).options;
  }
  // what the judgement needs, whatever the project says: function types compared strictly (a parameter's type
  // is contravariant), null and undefined as types, and no emit
  return { ...opts, strictFunctionTypes: true, strictNullChecks: opts.strictNullChecks !== false, noEmit: true, skipLibCheck: true, allowJs: true, declaration: false, composite: false, incremental: false, tsBuildInfoFile: undefined };
}

function judge(ts, item, program) {
  const checker = program.checker;
  // (what differs between the backends: how a type's links, a signature's parts and a declaration's file are read)
  const x = program.x;
  const exportsOf = (file) => {
    const sf = program.sourceFile(file);
    const map = new Map();
    for (const s of program.moduleExports(sf) || []) map.set(s.escapedName === 'default' ? 'default' : String(s.escapedName), s);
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
  const text = (t) => checker.typeToString(t, undefined, ts.TypeFormatFlags.NoTruncation | ts.TypeFormatFlags.UseFullyQualifiedType | ts.TypeFormatFlags.InTypeAlias);
  // both versions are whole trees: their paths mean nothing to a comparison (`import("<old tree>/x").A` is `A` there)
  const roots = [item.oldRoot, item.newRoot].filter(Boolean).map((r) => r.replace(/\\/g, '/'));
  const norm = (t) => roots.reduce((acc, r) => acc.split(`import("${r}/`).join('import("<root>/'), t);
  // a type naming a declaration of either tree that TypeScript compares by identity, not shape - an enum, a
  // class (private members), a unique symbol - or any named declaration made of them: the old one and the new one
  // never match, even unchanged. Only "it fits" can be trusted across the two copies.
  // (the old tree - under the workspace's node_modules - whole; the workspace without its installed packages: React's
  // classes are one declaration, read by both versions)
  // (in the form the backend gives a declaration's file: TypeScript 7's canonical path)
  const [oldRoot, newRoot] = [item.oldRoot, item.newRoot].map((r) => (r ? program.canon(r.replace(/\\/g, '/')) : null));
  const inTrees = (f) => (oldRoot && f.startsWith(oldRoot) && !f.slice(oldRoot.length).includes('/node_modules/typescript/')) || (newRoot && f.startsWith(newRoot) && !f.slice(newRoot.length).includes('/node_modules/'));
  // (an alias or an interface is compared by shape - what's in it decides, so it's looked into, below)
  // (an enum is compared by its name and its members' values across declarations: not by identity)
  const NAMED = ts.SymbolFlags.Class;
  // (asked of the same types over and over - each member of each export: answered once per type, for every item with
  // these two trees - the answer is the type's alone)
  const answered = treeTypesMemo(`${oldRoot}\0${newRoot}`);
  const namesTreeTypes = (t) => {
    if (!t) return false;
    let r = answered.get(t);
    if (r === undefined) {
      r = walkTreeTypes(t, new Set(), 0);
      answered.set(t, r);
    }
    return r;
  };
  const walkTreeTypes = (t, seen, depth) => {
    if (!t || depth > 5 || seen.has(t)) return false;
    seen.add(t);
    // a unique symbol, or a type parameter (`V` and a renamed `Value` are two declarations' parameters: never equal)
    if (t.flags & ts.TypeFlags.UniqueESSymbol) return true;
    // (a type parameter declared in either tree: one of an installed package - a lib's generic, a polymorphic `this` -
    // is the same declaration for both)
    if (t.flags & ts.TypeFlags.TypeParameter) return !x.symbol(t) || x.declFiles(x.symbol(t)).some(inTrees);
    for (const sym of [x.aliasSymbol(t), x.symbol(t)]) {
      if (sym && sym.flags & NAMED && x.declFiles(sym).some(inTrees)) return true;
    }
    // (`keyof D`, `D[K]`: the type parameter inside an index or indexed-access type counts too - two declarations'
    // `keyof D` never match, `keyof D no longer accepted (now keyof D)`)
    const parts = x.parts(t);
    // an object type's properties: a class inside an interface is still compared by identity
    // (only for types declared in the two trees: a lib type's - Promise's - own members aren't the change)
    const declaredInTrees = [x.aliasSymbol(t), x.symbol(t)].some((sym) => sym && x.declFiles(sym).some(inTrees));
    if (t.flags & ts.TypeFlags.Object && declaredInTrees) {
      for (const p of checker.getPropertiesOfType(t).slice(0, 50)) parts.push(x.typeAt(p, before.sf));
    }
    for (const sig of [...checker.getSignaturesOfType(t, ts.SignatureKind.Call), ...checker.getSignaturesOfType(t, ts.SignatureKind.Construct)]) {
      parts.push(checker.getReturnTypeOfSignature(sig));
      for (const p of x.params(sig)) parts.push(x.typeAt(p, before.sf));
    }
    return parts.some((x) => walkTreeTypes(x, seen, depth + 1));
  };
  // a type as its reasons show it: by the names it's written with, no paths
  const shown = (t) => checker.typeToString(t, undefined, ts.TypeFormatFlags.NoTruncation);
  // What assignability can't see. `{ a?: X; b?: Y }` and `{ a?: X }` are assignable both ways, yet code reading `b`
  // stops compiling, and an object literal (JSX props included) that sets `b` fails the excess-property check - so
  // members are compared by name too, and each member's type in the position it's used in.
  const typeOfProp = (p) => x.typeOf(p, before.sf);
  const nonNull = (t) => checker.getNonNullableType(t);
  const membersOf = (t) => (t.flags & ts.TypeFlags.Union ? x.types(t) : [t]);
  // an object whose members are what it's about (not a function: its signatures are compared, not its `call`/`bind`)
  const objectLike = (t) => {
    if (t.flags & ts.TypeFlags.Union) return x.types(t).some(objectLike);
    if (!(t.flags & (ts.TypeFlags.Object | ts.TypeFlags.Intersection))) return false;
    return checker.getSignaturesOfType(t, ts.SignatureKind.Call).length === 0 && checker.getSignaturesOfType(t, ts.SignatureKind.Construct).length === 0;
  };
  // any name fits (`[key: string]: T`): no member is gone by name
  const openEnded = (t) => membersOf(t).some((x) => !!checker.getIndexInfoOfType(x, ts.IndexKind.String));
  const internalName = (name) => name.startsWith('__') || name.startsWith('#');
  // (types written in both trees that TypeScript compares by identity can't be compared member by member)
  const comparable = (a, b) => !namesTreeTypes(a) && !namesTreeTypes(b);
  // Output: what code reading a value of the old type read that it can't on the new one - a member gone (a union's:
  // one no longer on every member), at any depth. `null` when nothing is.
  const readLoss = (o, n, path = '', depth = 0, seen = new Set()) => {
    if (o === n || depth > 3) return null;
    [o, n] = [nonNull(o), nonNull(n)];
    if (o === n || !objectLike(o) || !objectLike(n) || openEnded(n) || seen.has(o)) return null;
    seen.add(o);
    for (const p of checker.getPropertiesOfType(o).slice(0, 400)) {
      const name = String(p.escapedName);
      if (internalName(name)) continue;
      const q = checker.getPropertyOfType(n, name);
      if (!q) return `\`${path}${name}\` removed: code reading it no longer compiles`;
      const [pt, qt] = [typeOfProp(p), typeOfProp(q)];
      if (pt === qt) continue;
      const inner = readLoss(pt, qt, `${path}${name}.`, depth + 1, seen);
      if (inner) return inner;
    }
    return null;
  };
  // Input: a value the old type accepted that the new one doesn't, judged as an object literal is (JSX props
  // included): every member the old type knew of (on any member of a union) still known, and each value it took for
  // it still taken. `null` when every one is.
  const acceptLoss = (o, n, path = '', depth = 0, seen = new Set()) => {
    if (o === n || depth > 3) return null;
    [o, n] = [nonNull(o), nonNull(n)];
    if (o === n || !objectLike(o) || !objectLike(n) || seen.has(o)) return null;
    seen.add(o);
    const known = (t) => {
      const map = new Map();
      for (const m of membersOf(t).filter(objectLike)) {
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
    // (a type naming classes of the two trees - compared by identity, even unchanged: only its members' names are)
    const byName = !comparable(o, n);
    for (const [name, oldTypes] of ok) {
      const newTypes = nk.get(name);
      if (!newTypes) {
        if (open) continue;
        return `\`${path}${name}\` removed: code that sets it no longer compiles`;
      }
      if (byName) continue;
      for (const t of oldTypes) {
        if (newTypes.includes(t)) continue;
        if (!comparable(t, newTypes[0])) continue;
        // each value the old member took (a union's members one by one: `'small' | 'xSmall'` may be spread over the new
        // type's members) is taken by one of the new type's
        for (const v of membersOf(t)) {
          if (v.flags & (ts.TypeFlags.Undefined | ts.TypeFlags.Null | ts.TypeFlags.Never)) continue;
          if (!newTypes.some((u) => u === v || checker.isTypeAssignableTo(v, u))) {
            return `\`${path}${name}\`: ${short(shown(v))} no longer accepted`;
          }
        }
        if (oldTypes.length === 1 && newTypes.length === 1) {
          const inner = acceptLoss(t, newTypes[0], `${path}${name}.`, depth + 1, seen);
          if (inner) return inner;
        }
      }
    }
    return null;
  };
  // What a change takes from consumers that assignability alone misses, by the position the type is used in: a
  // shape consumers both create and read (an interface, a type alias, their members) both ways; a value consumers
  // read (a constant, a class's property) as an output; a function's parameters as inputs, its return as an output.
  const memberLoss = (o, n, change, shape, readOnly) => {
    const calls = (t) => checker.getSignaturesOfType(nonNull(t), ts.SignatureKind.Call);
    const [oc, nc] = [calls(o), calls(n)];
    // a function, a method (an interface's too): its parameters and its return, signature by signature
    const callable = oc.length > 0 && nc.length > 0 && !objectLike(nonNull(o)) && !objectLike(nonNull(n));
    if (!callable && shape) return (readOnly ? null : acceptLoss(o, n)) || readLoss(o, n);
    if (!callable) return objectLike(nonNull(o)) ? readLoss(o, n) : null;
    // (overloads: compared signature by signature when they pair up one to one)
    if (oc.length !== nc.length) return null;
    for (let s = 0; s < oc.length; s++) {
      const [os, ns] = [oc[s], nc[s]];
      // a type parameter's constraint narrowed: a type argument (given or inferred) the old one took no longer
      // satisfies it (`K extends keyof any` → `K extends string`)
      const [otp, ntp] = [x.typeParams(os), x.typeParams(ns)];
      if (otp.length === ntp.length) {
        for (let i = 0; i < otp.length; i++) {
          const [oc0, nc0] = [checker.getBaseConstraintOfType(otp[i]), checker.getBaseConstraintOfType(ntp[i])];
          if (!oc0 || !nc0 || namesTreeTypes(oc0) || namesTreeTypes(nc0)) continue;
          if (!checker.isTypeAssignableTo(oc0, nc0)) return `type parameter \`${String(x.symbol(ntp[i]) ? x.symbol(ntp[i]).escapedName : i + 1)}\`: its constraint narrowed: ${short(shown(oc0))} → ${short(shown(nc0))}`;
        }
      }
      const [ops, nps] = [x.params(os), x.params(ns)];
      const count = Math.min(ops.length, nps.length);
      for (let i = 0; i < count; i++) {
        const [op, np] = [ops[i], nps[i]];
        // (a destructured one has no name: `__0`)
        const pname = String(np.escapedName);
        const label = pname.startsWith('__') ? `parameter ${i + 1}` : `parameter \`${pname}\``;
        const [opt, npt] = [typeOfProp(op), typeOfProp(np)];
        // each parameter compared contravariantly here: TypeScript compares a method's parameters both ways (method
        // bivariance), so `forHeat(heat: Heat)` → `forHeat(heat: Heat.Low)` passes its assignability
        if (opt !== npt && !namesTreeTypes(opt) && !namesTreeTypes(npt) && !checker.isTypeAssignableTo(opt, npt)) {
          return `${label}: ${short(shown(opt))} no longer accepted (now ${short(shown(npt))})`;
        }
        const loss = acceptLoss(opt, npt);
        if (loss) return `${label}: ${loss}`;
      }
      const ret = [checker.getReturnTypeOfSignature(os), checker.getReturnTypeOfSignature(ns)];
      const loss = readLoss(ret[0], ret[1]);
      if (loss) return `return type: ${loss}`;
    }
    return null;
  };
  // the names of a declaration's own type parameters (an interface's or class's are its declared type's arguments, a
  // type alias's its alias arguments)
  // (asked for each member of an owner: once per owner and side)
  const typeParamsOf = new Map();
  const typeParamNames = (side, name) => {
    const key = `${side === before ? 'old' : 'new'}\0${name}`;
    if (!typeParamsOf.has(key)) {
      const sym = resolve(side.map.get(name));
      const names = sym && new Set();
      for (const p of sym ? x.parts(checker.getDeclaredTypeOfSymbol(sym)) : []) {
        const ps = p.flags & ts.TypeFlags.TypeParameter && x.symbol(p);
        if (ps) names.add(String(ps.escapedName));
      }
      typeParamsOf.set(key, names);
    }
    return typeParamsOf.get(key);
  };
  // whether `n` is `o` but for a type parameter `owner` gained - not one it had (code passing it would get another
  // type) - whose default is `o`'s type, `undefined`/`null` alongside it as `o` has them
  // (the cheap checks first: each is a request to the compiler on TypeScript 7)
  const defaultsToOld = (o, n, owner) => {
    const nullish = ts.TypeFlags.Undefined | ts.TypeFlags.Null;
    const [om, nm] = [membersOf(o), membersOf(n)];
    const others = nm.filter((u) => !(u.flags & nullish));
    const param = others.length === 1 && others[0].flags & ts.TypeFlags.TypeParameter ? others[0] : null;
    const nullishOf = (members) => members.reduce((acc, u) => acc | (u.flags & nullish), 0);
    if (!param || nullishOf(om) !== nullishOf(nm)) return false;
    // (the old type without its `undefined`/`null`: a union's other members as one type)
    const rest = om.filter((u) => !(u.flags & nullish));
    const old = rest.length === 1 ? rest[0] : nonNull(o);
    if (old.flags & ts.TypeFlags.TypeParameter) return false;
    const sym = x.symbol(param);
    if (!sym || !x.declFiles(sym).some((f) => newRoot && f.startsWith(newRoot))) return false;
    const fallback = checker.getDefaultFromTypeParameter(param);
    if (!fallback) return false;
    const pname = String(sym.escapedName);
    const [had, has] = [typeParamNames(before, owner), typeParamNames(after, owner)];
    if (!had || !has || had.has(pname) || !has.has(pname)) return false;
    if (comparable(old, fallback)) return checker.isTypeAssignableTo(old, fallback) && checker.isTypeAssignableTo(fallback, old);
    return canon(norm(text(old))) === canon(norm(text(fallback)));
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
    if (!o || !n) continue;
    const [om, nm] = [memberOf(before, change).prop, memberOf(after, change).prop];
    // an enum member's value: its literal type prints by name (`TimeUnit.MINUTES`) in both versions, whatever its
    // value - compared by value (values persisted, sent or compared against literals change meaning)
    if (change.parentKind === 'enum' && om && nm && om.valueDeclaration && nm.valueDeclaration) {
      const [ov, nv] = [x.constantValue(om), x.constantValue(nm)];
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
    const fits = checker.isTypeAssignableTo(n, o); // the new type where the old one was used
    const takes = checker.isTypeAssignableTo(o, n); // an old value where the new type is expected
    const [ot, nt] = [canon(norm(text(o))), canon(norm(text(n)))];
    // an unresolved type is `any`, which fits everything: nothing can be concluded from it
    // - but the two read differently, so the type did change: left to review with both types, not dropped (an
    // inferred type with `any` in it would otherwise never be compared at all)
    // (by its flags, not its text: `keyof any` and React's HTML attributes print `any` without being it)
    const isAny = (t, depth = 0) => {
      if (!t || depth > 2) return false;
      if (t.flags & ts.TypeFlags.Any) return true;
      if (t.flags & (ts.TypeFlags.Union | ts.TypeFlags.Intersection)) return x.types(t).some((u) => isAny(u, depth + 1));
      return checker.getSignaturesOfType(t, ts.SignatureKind.Call).some((sig) => isAny(checker.getReturnTypeOfSignature(sig), depth + 1) || x.params(sig).some((p) => isAny(typeOfProp(p), depth + 1)));
    };
    const unknown = isAny(o) || isAny(n);
    if (unknown && ot !== nt) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `type changed, with \`any\` in it: assignability can't judge it (TypeScript): ${short(ot)} → ${short(nt)}`, before: short(ot), after: short(nt) });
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
    // the same type, written in both trees - when assignability agrees, or can't judge it (types compared by
    // identity): `(size: Size) => number` reads the same when `Size` lost a literal
    if (ot === nt && ((fits && takes) || namesTreeTypes(o) || namesTreeTypes(n))) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: change.change === 'removed' ? 'still there, the same type: inherited or re-exported (TypeScript)' : 'same type (TypeScript)' });
      continue;
    }
    // a member now typed by a type parameter its owner gained with a default of the type it had (`context?:
    // ClientContext` → `context?: TContext`, `TContext extends object = ClientContext`): code not naming the
    // parameter gets the default - the same type
    if (!fits && owner && defaultsToOld(o, n, owner[0])) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: 'now a type parameter added with a default of the type it had: code not naming the parameter gets the same type (TypeScript)', before: short(ot), after: short(nt) });
      continue;
    }
    // it doesn't fit, but the comparison crossed types compared by identity: not a verdict
    if (!fits && (namesTreeTypes(o) || namesTreeTypes(n))) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `TypeScript compares the types it names by identity across the two versions (enums, classes, unique symbols, type parameters): ${short(ot)} → ${short(nt)}`, before: short(ot), after: short(nt) });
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
        if (nRet.flags & ts.TypeFlags.Void || checker.isTypeAssignableTo(oRet, nRet)) {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: `what implementations of \`${owner}\` receive changed, what they return still fits (TypeScript)`, before: short(ot), after: short(nt) });
        } else {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\`: what it returns must now be narrower (TypeScript): ${short(text(oRet))} → ${short(text(nRet))}`, before: short(ot), after: short(nt) });
        }
      } else if (takes) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: `implementations of \`${owner}\` still fit (TypeScript)`, before: short(ot), after: short(nt) });
      } else {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\` (TypeScript): ${short(ot)} → ${short(nt)}`, before: short(ot), after: short(nt) });
      }
      continue;
    }
    // an output that only got wider - more values, a `void` alternative dropped (`void | {e?: A}` → `{e?: A | B}`):
    // code reading it may get values it didn't handle - review, like a widened constant list
    const nonVoid = (t) => (t.flags & ts.TypeFlags.Union ? x.types(t) : [t]).filter((u) => !(u.flags & (ts.TypeFlags.Void | ts.TypeFlags.Undefined)));
    // (not one that now may be missing - an optional field, `undefined`, `null`: code reading it stops compiling)
    const nullish = (t) => (t.match(/\?:|\bundefined\b|\bnull\b/g) || []).length;
    const addsNullish = nullish(nt) > nullish(ot);
    const loosely = !addsNullish && nonVoid(o).length > 0 && nonVoid(o).every((x) => checker.isTypeAssignableTo(x, n));
    const widened = takes || loosely;
    // (an interface's or object type's members - properties and methods: consumers both create its values, or
    // implement it, and read them)
    // a constant's value changed with its literal type (`VERSION = "1.2.7"` → `"1.2.8"`): a value consumers read, not
    // a type they write against
    const literal = (t) => /^"[^"]*"$|^'[^']*'$|^-?\d[\d.]*$/.test(t);
    if (literal(ot) && literal(nt) && (change.kind === 'variable' || change.parentKind === 'class')) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `a constant's value changed (TypeScript): ${short(ot)} → ${short(nt)}`, before: short(ot), after: short(nt) });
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
      else if (widened && readOnly) [verdict, reason] = ['breaking', `wider (TypeScript): only this package implements \`${member[0]}\`, code outside reading it may get values it doesn't handle: ${short(ot)} → ${short(nt)}`];
      // (a value code outside created - an object literal, JSX props, an argument - that the new type rejects: a
      // literal dropped from a union, a member now required)
      else if (fits) [verdict, reason] = ['breaking', `narrower (TypeScript): code reading it is fine, code creating it no longer fits: ${short(ot)} → ${short(nt)}`];
      // (code creating it - object literals, JSX props, arguments - still compiles: new values to pass)
      else if (widened) [verdict, reason] = ['feature', 'wider (TypeScript): code creating it is fine; code reading it may get more than it handles'];
      else [verdict, reason] = ['breaking', `type changed incompatibly (TypeScript): ${short(ot)} → ${short(nt)}`];
    } else if (fits) {
      [verdict, reason] = ['feature', 'the new type fits everywhere the old one was used (TypeScript)'];
    } else if (widened && readValue) {
      [verdict, reason] = ['review', 'wider (TypeScript): code reading it may get values it didn\'t before'];
    } else {
      [verdict, reason] = ['breaking', `the new type doesn't fit where the old one was used (TypeScript): ${short(ot)} → ${short(nt)}`];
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
