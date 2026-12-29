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
      program = ts.createProgram(group.flatMap((i) => [i.oldMain, i.newMain]), opts, cachingHost(ts, opts, trees));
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
  // what the judgement needs, whatever the project says: function types compared strictly (a parameter's type
  // is contravariant), null and undefined as types, and no emit
  return { ...opts, strictFunctionTypes: true, strictNullChecks: opts.strictNullChecks !== false, noEmit: true, skipLibCheck: true, allowJs: true, declaration: false, composite: false, incremental: false, tsBuildInfoFile: undefined };
}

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
    if (t.flags & ts.TypeFlags.TypeParameter) return !t.symbol || (t.symbol.declarations || []).some((d) => inTrees(d.getSourceFile().fileName));
    for (const sym of [t.aliasSymbol, t.symbol]) {
      if (sym && sym.flags & NAMED && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName))) return true;
    }
    // (`keyof D`, `D[K]`: the type parameter inside an index or indexed-access type counts too - two declarations'
    // `keyof D` never match, `keyof D no longer accepted (now keyof D)`)
    const parts = [...(t.types || []), ...(t.aliasTypeArguments || []), ...((t.target && checker.getTypeArguments) ? checker.getTypeArguments(t) : []), ...[t.type, t.objectType, t.indexType].filter((x) => x && typeof x === 'object' && 'flags' in x)];
    // an object type's properties: a class inside an interface is still compared by identity
    // (only for types declared in the two trees: a lib type's - Promise's - own members aren't the change)
    const declaredInTrees = [t.aliasSymbol, t.symbol].some((sym) => sym && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName)));
    if (t.flags & ts.TypeFlags.Object && declaredInTrees) {
      for (const p of checker.getPropertiesOfType(t).slice(0, 50)) parts.push(checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
    }
    for (const sig of [...checker.getSignaturesOfType(t, ts.SignatureKind.Call), ...checker.getSignaturesOfType(t, ts.SignatureKind.Construct)]) {
      parts.push(checker.getReturnTypeOfSignature(sig));
      // (a type guard's type too: `obj is Observable<unknown>` returns a boolean)
      const predicate = checker.getTypePredicateOfSignature && checker.getTypePredicateOfSignature(sig);
      if (predicate && predicate.type) parts.push(predicate.type);
      for (const p of sig.parameters) parts.push(checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
    }
    return parts.some((x) => walkTreeTypes(x, seen, depth + 1));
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
          if (!newTypes.some((u) => assignable(v, u))) {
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
    // a member whose computed name's key isn't a literal or a unique symbol (`[Symbol_observable]` of a
    // `string | symbol`): TypeScript gives the class no such member in either version - nothing typed code can reach
    if (!o && !n && change.change !== 'removed' && change.name.includes('.') && change.parentKind && splitMember(change.name)[1].startsWith('[')) {
      const ownerOf = (side) => resolve(side.map.get(splitMember(change.name)[0]));
      if (ownerOf(before) && ownerOf(after)) {
        out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: 'not a member TypeScript sees: its computed key isn\'t a literal or unique symbol (TypeScript)' });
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
    const sameNamed = ot === nt && named;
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
    // the same type, written in both trees - when assignability agrees, or can't judge it (types compared by
    // identity): `(size: Size) => number` reads the same when `Size` lost a literal
    if (ot === nt && ((fits && takes) || namesTreeTypes(o) || namesTreeTypes(n))) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: change.change === 'removed' ? 'still there, the same type: inherited or re-exported (TypeScript)' : 'same type (TypeScript)' });
      continue;
    }
    // it doesn't fit, but the comparison crossed types compared by identity: not a verdict
    if (!fits && (namesTreeTypes(o) || namesTreeTypes(n))) {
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
        if (nRet.flags & ts.TypeFlags.Void || assignable(oRet, nRet)) {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: `what implementations of \`${owner}\` receive changed, what they return still fits (TypeScript)`, before: short(ot), after: short(nt) });
        } else {
          out.push({ id: item.id, name: change.orig || change.name, verdict: 'breaking', reason: `breaks code that implements \`${owner}\`: what it returns must now be narrower (TypeScript): ${pair(text(oRet), text(nRet))}`, before: short(ot), after: short(nt) });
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
