// @bit-no-check - runs with the workspace's typescript (resolved from its dirs): not bit-core's own dependency
// bitx api --diff worker: TypeScript's verdict on the API changes syntax can't judge (a type that changed, or was
// inferred and is now written out). Each component's two versions go into one program; each change's export (or
// member) is looked up in both, and TypeScript's assignability answers whether the new type still fits where the
// old one was used - and, for a shape consumers also create (an interface, a type), the other way round.
// stdin: {"root", "items": [{"id", "project": path|null, "oldMain": abs, "newMain": abs, "oldRoot": abs, "newRoot": abs,
//          "changes": [{"name", "orig", "kind", "parentKind": string|null, "change": "added"|"removed"|"changed"}]}]}
//   → stdout: {"version", "results": [{"id", "name", "verdict", "reason"}], "errors": [{"id", "error"}]}
'use strict';
const { createRequire } = require('module');
const fs = require('fs');
const path = require('path');

function loadTypeScript(root) {
  const fromRoot = createRequire(path.join(root, 'package.json'));
  try {
    return fromRoot('typescript');
  } catch {
    const bit = fs.realpathSync(path.join(root, 'node_modules', '@teambit', 'bit'));
    const tsAspect = require.resolve('@teambit/typescript', { paths: [bit] });
    return require(require.resolve('typescript', { paths: [path.dirname(tsAspect)] }));
  }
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
    try {
      program = ts.createProgram(group.flatMap((i) => [i.oldMain, i.newMain]), options(ts, project || null));
    } catch (e) {
      for (const item of group) errors.push({ id: item.id, error: String((e && e.stack) || e) });
      continue;
    }
    for (const item of group) {
      try {
        results.push(...judge(ts, item, program));
      } catch (e) {
        errors.push({ id: item.id, error: String((e && e.stack) || e) });
      }
    }
  }
  process.stdout.write(JSON.stringify({ version: ts.version, results, errors }));
});

function options(ts, project) {
  let opts = { strict: true };
  if (project) {
    const read = ts.readConfigFile(project, ts.sys.readFile);
    if (!read.error) opts = ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(project)).options;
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
  const typeOf = (side, change) => {
    const [owner, member] = change.name.includes('.') && change.parentKind ? splitMember(change.name) : [change.name, null];
    const sym = resolve(side.map.get(owner));
    if (!sym) return null;
    if (member === null) return isValue(sym) && change.kind !== 'type' && change.kind !== 'interface' ? checker.getTypeOfSymbolAtLocation(sym, side.sf) : checker.getDeclaredTypeOfSymbol(sym);
    if (member === 'constructor') return null;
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
    return prop ? checker.getTypeOfSymbolAtLocation(prop, side.sf) : null;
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
  const inTrees = (f) => roots.some((r) => f.startsWith(r)) && !f.includes('/node_modules/typescript/');
  // (an alias or an interface is compared by shape - what's in it decides, so it's looked into, below)
  const NAMED = ts.SymbolFlags.Enum | ts.SymbolFlags.EnumMember | ts.SymbolFlags.Class;
  const namesTreeTypes = (t, seen = new Set(), depth = 0) => {
    if (!t || depth > 5 || seen.has(t)) return false;
    seen.add(t);
    // a unique symbol, or a type parameter (`V` and a renamed `Value` are two declarations' parameters: never equal)
    if (t.flags & (ts.TypeFlags.UniqueESSymbol | ts.TypeFlags.TypeParameter)) return true;
    for (const sym of [t.aliasSymbol, t.symbol]) {
      if (sym && sym.flags & NAMED && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName))) return true;
    }
    const parts = [...(t.types || []), ...(t.aliasTypeArguments || []), ...((t.target && checker.getTypeArguments) ? checker.getTypeArguments(t) : [])];
    // an object type's properties: a class inside an interface is still compared by identity
    // (only for types declared in the two trees: a lib type's - Promise's - own members aren't the change)
    const declaredInTrees = [t.aliasSymbol, t.symbol].some((sym) => sym && (sym.declarations || []).some((d) => inTrees(d.getSourceFile().fileName)));
    if (t.flags & ts.TypeFlags.Object && declaredInTrees) {
      for (const p of checker.getPropertiesOfType(t).slice(0, 50)) parts.push(checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
    }
    for (const sig of [...checker.getSignaturesOfType(t, ts.SignatureKind.Call), ...checker.getSignaturesOfType(t, ts.SignatureKind.Construct)]) {
      parts.push(checker.getReturnTypeOfSignature(sig));
      for (const p of sig.parameters) parts.push(checker.getTypeOfSymbolAtLocation(p, p.valueDeclaration || before.sf));
    }
    return parts.some((x) => namesTreeTypes(x, seen, depth + 1));
  };
  const out = [];
  for (const change of item.changes) {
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
    const fits = checker.isTypeAssignableTo(n, o); // the new type where the old one was used
    const takes = checker.isTypeAssignableTo(o, n); // an old value where the new type is expected
    const [ot, nt] = [canon(norm(text(o))), canon(norm(text(n)))];
    // an unresolved type is `any`, which fits everything: nothing can be concluded from it
    // - but the two read differently, so the type did change: left to review with both types, not dropped (an
    // inferred type with `any` in it would otherwise never be compared at all)
    const unknown = /\bany\b/.test(ot) || /\bany\b/.test(nt);
    if (unknown && ot !== nt) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'review', reason: `type changed, with \`any\` in it: assignability can't judge it (TypeScript): ${short(ot)} → ${short(nt)}`, before: short(ot), after: short(nt) });
      continue;
    }
    // the same type, written in both trees
    if (ot === nt) {
      out.push({ id: item.id, name: change.orig || change.name, verdict: 'compatible', reason: change.change === 'removed' ? 'still there, the same type: inherited or re-exported (TypeScript)' : 'same type (TypeScript)' });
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
    if (member && change.implementedBy === 'consumers') {
      const owner = member[0];
      const calls = (t) => checker.getSignaturesOfType(checker.getNonNullableType(t), ts.SignatureKind.Call);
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
    const nonVoid = (t) => (t.flags & ts.TypeFlags.Union ? t.types : [t]).filter((x) => !(x.flags & (ts.TypeFlags.Void | ts.TypeFlags.Undefined)));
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
      else if (fits) [verdict, reason] = ['review', 'narrower (TypeScript): code reading it is fine; code creating it may not fit'];
      else if (widened) [verdict, reason] = ['review', 'wider (TypeScript): code creating it is fine; code reading it may get more than it handles'];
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
