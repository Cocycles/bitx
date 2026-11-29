// bitx's API schema extractor: a component's public API in Bit's schema format (what the UI's API reference and
// overview render), from the TypeScript checker - written types as their nodes, inferred ones as text.
// argv: <typescript module dir> <component dir> <main file> <component id json>; prints the APISchema JSON.
// argv: <typescript module dir> --batch: one job per stdin line ({"dir", "mainFile", "id"}), one line out for each
// ({"schema"} or {"error"}): TypeScript loaded once, and the files under node_modules (TypeScript's libs, @types/react,
// packages' declarations) parsed once for every component, as tsserver's document registry shares them.

const path = require('path');
const ts = require(process.argv[2]);

const OPTIONS = {
  allowJs: true,
  jsx: ts.JsxEmit.ReactJSX,
  esModuleInterop: true,
  skipLibCheck: true,
  noEmit: true,
  target: ts.ScriptTarget.ESNext,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.Bundler || ts.ModuleResolutionKind.NodeJs,
  resolveJsonModule: true,
  strict: false,
};
// parsed node_modules files, by path and parse options (one SourceFile serves every program, as in tsserver)
const shared = new Map();

function extract(compDir, mainFile, idJson) {
const main = path.resolve(compDir, mainFile);
const host = ts.createCompilerHost(OPTIONS);
// the component's dir, as the process's own was: where automatic @types are looked up from
host.getCurrentDirectory = () => compDir;
const parse = host.getSourceFile;
host.getSourceFile = (file, version, onError, create) => {
  if (!/[\\/]node_modules[\\/]/.test(file)) return parse.call(host, file, version, onError, create);
  const key = file + '\0' + JSON.stringify(version);
  let sf = create ? undefined : shared.get(key);
  if (!sf) {
    sf = parse.call(host, file, version, onError, create);
    if (sf) shared.set(key, sf);
  }
  return sf;
};
const program = ts.createProgram([main], OPTIONS, host);
const checker = program.getTypeChecker();
const FMT = ts.TypeFormatFlags.NoTruncation | ts.TypeFormatFlags.UseAliasDefinedOutsideCurrentScope;
const MULTILINE = FMT | ts.TypeFormatFlags.MultilineObjectLiterals;
const printer = ts.createPrinter({ removeComments: true });

function location(node) {
  const sf = node.getSourceFile();
  const { line, character } = sf.getLineAndCharacterOfPosition(node.getStart(sf));
  return { filePath: path.relative(compDir, sf.fileName).split(path.sep).join('/'), line: line + 1, character: character + 1 };
}

function doc(node) {
  const docs = ts.getJSDocCommentsAndTags ? ts.getJSDocCommentsAndTags(node).filter((d) => d.kind === ts.SyntaxKind.JSDoc) : [];
  const d = docs[docs.length - 1];
  if (!d) return undefined;
  const text = (c) => (typeof c === 'string' ? c : Array.isArray(c) ? c.map((x) => x.text || '').join('') : '') || '';
  return {
    __schema: 'DocSchema',
    location: location(d),
    raw: d.getText(),
    comment: text(d.comment),
    tags: (d.tags || []).map(tag),
  };
}

/** the JSDoc tag kinds legacy names by its TagName enum (whatever alias was written: `@returns` is `return`) */
const TAG_NAMES = {
  JSDocAugmentsTag: 'augments', JSDocAuthorTag: 'author', JSDocClassTag: 'class', JSDocCallbackTag: 'callback',
  JSDocPublicTag: 'public', JSDocPrivateTag: 'private', JSDocProtectedTag: 'protected', JSDocReadonlyTag: 'readonly',
  JSDocOverrideTag: 'override', JSDocDeprecatedTag: 'deprecated', JSDocSeeTag: 'see', JSDocEnumTag: 'enum',
  JSDocThisTag: 'this', JSDocTypeTag: 'type', JSDocTemplateTag: 'template', JSDocTypedefTag: 'typedef',
  JSDocImplementsTag: 'implements',
};
// by kind value: SyntaxKind's reverse mapping can name a kind by a range alias (FirstJSDocTagNode)
const TAG_NAME_BY_KIND = new Map(Object.entries(TAG_NAMES).filter(([k]) => ts.SyntaxKind[k] !== undefined).map(([k, v]) => [ts.SyntaxKind[k], v]));

/** a JSDoc tag as legacy's tagParser makes it: `@param`/`@property` a PropertyLikeTagSchema (tagName "parameter",
 * the name, the written type), `@returns` a ReturnTagSchema, the rest a TagSchema. Keys in legacy's toObject order;
 * an absent comment/type is left out (undefined, as JSON drops it) */
function tag(t) {
  const comment = ts.getTextOfJSDocComment ? ts.getTextOfJSDocComment(t.comment) : undefined;
  const type = t.typeExpression && t.typeExpression.type ? typeNode(t.typeExpression.type) : undefined;
  if (t.kind === ts.SyntaxKind.JSDocParameterTag || t.kind === ts.SyntaxKind.JSDocPropertyTag) {
    return { __schema: 'PropertyLikeTagSchema', location: location(t), name: t.name.getText(), tagName: 'parameter', comment, type };
  }
  if (t.kind === ts.SyntaxKind.JSDocReturnTag) {
    return { __schema: 'ReturnTagSchema', location: location(t), tagName: 'return', comment, type };
  }
  return { __schema: 'TagSchema', location: location(t), tagName: TAG_NAME_BY_KIND.get(t.kind) || t.tagName.getText(), comment };
}

/** `obj` with the node's doc where legacy's SchemaNode.toObject puts it: right after `location` */
function withDoc(obj, node) {
  const d = doc(node);
  if (!d) return obj;
  const out = {};
  for (const [k, v] of Object.entries(obj)) {
    if (k === 'doc') continue;
    out[k] = v;
    if (k === 'location') out.doc = d;
  }
  if (!('doc' in out)) out.doc = d;
  return out;
}

const fs = require('fs');
const pkgCache = new Map();
/** Bit's core aspects (`scope/name`): their ids carry no version (Bit itself provides them) */
const CORE = new Set(JSON.parse(process.env.BITX_CORE_ASPECTS || '[]'));
/** the Bit component a declaration comes from (its package's componentId), when it's another component's */
function componentIdOf(decl) {
  const file = decl && decl.getSourceFile && decl.getSourceFile().fileName;
  if (!file || !file.includes(`${path.sep}node_modules${path.sep}`)) return undefined;
  let dir = path.dirname(file);
  while (dir.includes(`${path.sep}node_modules`)) {
    if (pkgCache.has(dir)) return pkgCache.get(dir);
    const pj = path.join(dir, 'package.json');
    if (fs.existsSync(pj)) {
      let id;
      try {
        const c = JSON.parse(fs.readFileSync(pj, 'utf8')).componentId;
        if (c && c.scope && c.name) id = c.version && !CORE.has(`${c.scope}/${c.name}`) ? { scope: c.scope, name: c.name, version: c.version } : { scope: c.scope, name: c.name };
      } catch {}
      pkgCache.set(dir, id);
      return id;
    }
    dir = path.dirname(dir);
  }
  return undefined;
}

/** a reference to the component's own type: the file of one it doesn't export, and the module it was
 * imported from when that's another of its files */
function localRefInfo(nameNode, fromNode) {
  let sym;
  try {
    sym = checker.getSymbolAtLocation(nameNode);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
  } catch {}
  return declInfo(sym && sym.declarations && sym.declarations[0], fromNode);
}

function declInfo(decl, fromNode) {
  if (!decl) return {};
  const file = decl.getSourceFile().fileName;
  if (path.relative(compDir, file).startsWith('..') || file.includes(`${path.sep}node_modules${path.sep}`)) return {};
  const out = {};
  if (!exportedDeclsEarly().has(decl)) out.internalFilePath = path.relative(compDir, file).split(path.sep).join('/');
  const from = fromNode.getSourceFile().fileName;
  if (from !== file) {
    let rel = path.relative(path.dirname(from), file).split(path.sep).join('/').replace(/\.(d\.ts|tsx?|jsx?)$/, '');
    if (!rel.startsWith('.')) rel = `./${rel}`;
    out.sourceFilePath = rel;
  }
  return out;
}

let exportedEarly;
function exportedDeclsEarly() {
  if (exportedEarly) return exportedEarly;
  exportedEarly = new Set();
  const sf0 = program.getSourceFile(main);
  const ms = sf0 && checker.getSymbolAtLocation(sf0);
  for (const sym of ms ? checker.getExportsOfModule(ms) : []) {
    const target = sym.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(sym) : sym;
    for (const d of target.declarations || []) exportedEarly.add(d);
  }
  return exportedEarly;
}

function refId(nameNode) {
  try {
    let sym = checker.getSymbolAtLocation(nameNode);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
    return componentIdOf(sym && sym.declarations && sym.declarations[0]);
  } catch {
    return undefined;
  }
}

const KEYWORDS = new Set(['string', 'number', 'boolean', 'any', 'unknown', 'void', 'never', 'object', 'undefined', 'null', 'bigint', 'symbol']);

/** a written type, as its node */
function typeNode(t) {
  if (!t) return undefined;
  const loc = location(t);
  switch (t.kind) {
    case ts.SyntaxKind.TypeReference: {
      const out = { __schema: 'TypeRefSchema', location: loc, name: t.typeName.getText() };
      const cid = refId(t.typeName);
      if (cid) out.componentId = cid;
      if (!inParameter) Object.assign(out, localRefInfo(t.typeName, t));
      if (t.typeArguments && t.typeArguments.length) out.typeArgs = t.typeArguments.map(typeNode);
      return out;
    }
    case ts.SyntaxKind.IntersectionType:
      return { __schema: 'TypeIntersectionSchema', location: loc, types: t.types.map(typeNode) };
    case ts.SyntaxKind.UnionType:
      return { __schema: 'TypeUnionSchema', location: loc, types: t.types.map(typeNode) };
    case ts.SyntaxKind.TypeLiteral:
      return { __schema: 'TypeLiteralSchema', location: loc, members: t.members.map((m) => member(m)).filter(Boolean) };
    case ts.SyntaxKind.TupleType:
      return { __schema: 'TupleTypeSchema', location: loc, elements: (t.elements || t.elementTypes).map(typeNode) };
    case ts.SyntaxKind.ArrayType:
      return { __schema: 'TypeArraySchema', location: loc, type: typeNode(t.elementType) };
    case ts.SyntaxKind.LiteralType:
      return { __schema: 'LiteralTypeSchema', location: loc, name: t.getText() };
    case ts.SyntaxKind.ParenthesizedType:
      return typeNode(t.type);
    case ts.SyntaxKind.FunctionType: {
      const sig = checker.getSignatureFromDeclaration(t);
      return { __schema: 'FunctionLikeSchema', location: loc, signature: sig ? checker.signatureToString(sig, t, FMT).replace(/\{\}/g, '{  }') : t.getText(), name: '', params: t.parameters.map(param), returnType: typeNode(t.type) || inferred(t, undefined), modifiers: [] };
    }
    default: {
      const text = t.getText();
      if (KEYWORDS.has(text)) return { __schema: 'KeywordTypeSchema', location: loc, name: text };
      return { __schema: 'InferenceTypeSchema', location: loc, type: text };
    }
  }
}

function inferred(node, type, extra) {
  return { __schema: 'InferenceTypeSchema', location: location(node), ...(extra || {}), type: type ? checker.typeToString(type, node, FMT) : 'any' };
}

/** an inferred type: a reference to a named type, an array of something, else its text */
function inferredNode(node, type) {
  const sym = type.aliasSymbol || type.getSymbol();
  if (checker.isArrayType && checker.isArrayType(type)) {
    const [elem] = checker.getTypeArguments(type);
    return { __schema: 'TypeArraySchema', location: location(node), type: elem ? inferred(node, elem) : inferred(node, undefined) };
  }
  const named = sym && !(type.flags & ts.TypeFlags.Object && type.objectFlags & ts.ObjectFlags.Anonymous) && /^[A-Za-z_$][\w$]*$/.test(sym.getName()) && !['__type', '__object', 'Array'].includes(sym.getName());
  // the component's own types become references; others' stay text (as Bit shows them)
  const local = sym && sym.declarations && sym.declarations[0] && !sym.declarations[0].getSourceFile().fileName.includes(`${path.sep}node_modules${path.sep}`);
  const kinds = local ? ts.SymbolFlags.Class | ts.SymbolFlags.Interface | ts.SymbolFlags.TypeAlias | ts.SymbolFlags.Enum : ts.SymbolFlags.Class;
  if (named && sym.flags & kinds) {
    const out = { __schema: 'TypeRefSchema', location: location(node), name: checker.typeToString(type, node, FMT).replace(/<.*$/, '') };
    const cid = componentIdOf(sym.declarations && sym.declarations[0]);
    if (cid) out.componentId = cid;
    Object.assign(out, declInfo(sym.declarations && sym.declarations[0], node));
    return out;
  }
  return inferred(node, type);
}

function typeOf(node, annotation) {
  return annotation ? typeNode(annotation) : inferredNode(node, checker.getTypeAtLocation(node));
}

let inParameter = false;
function param(p) {
  const pname = ts.isArrayBindingPattern(p.name) ? `[ ${p.name.elements.map((e) => e.getText()).join(', ')} ]` : oneLine(p.name.getText());
  const was = inParameter;
  inParameter = true;
  const ptype = typeOf(p, p.type);
  inParameter = was;
  const out = { __schema: 'ParameterSchema', location: location(p), name: pname, type: ptype, isOptional: !!p.questionToken || !!p.initializer };
  if (p.initializer) out.defaultValue = p.initializer.getText();
  if (ts.isObjectBindingPattern(p.name)) {
    out.name = oneLine(p.name.getText());
    out.isOptional = !!p.questionToken;
    out.objectBindingNodes = p.name.elements.map((el) => {
      const n = { __schema: 'InferenceTypeSchema', location: location(el.name), name: el.name.getText(), type: typeText(checker.getTypeAtLocation(el), el) };
      if (el.initializer) n.defaultValue = el.initializer.getText();
      n.isSpread = !!el.dotDotDotToken;
      return n;
    });
  }
  out.isSpread = !!p.dotDotDotToken;
  return out;
}

function modifiers(node) {
  return (ts.getModifiers ? ts.getModifiers(node) || [] : node.modifiers || []).map((m) => m.getText()).filter((m) => m !== 'default');
}

/** a type as the editor shows it: object types over several lines */
function typeText(type, enclosing, inAlias) {
  // an alias shows its whole declared type; an inferred one is cut short, as the editor does
  const flags = ts.NodeBuilderFlags.MultilineObjectLiterals | ts.NodeBuilderFlags.UseAliasDefinedOutsideCurrentScope | (inAlias ? ts.NodeBuilderFlags.InTypeAlias | ts.NodeBuilderFlags.NoTruncation : 0);
  const node = checker.typeToTypeNode(type, enclosing, flags);
  return node ? printer.printNode(ts.EmitHint.Unspecified, node, enclosing ? enclosing.getSourceFile() : undefined) : checker.typeToString(type, enclosing, FMT);
}

/** source text on one line (a destructured parameter) */
const oneLine = (s) => s.replace(/\/\/[^\n]*/g, '').replace(/\/\*[\s\S]*?\*\//g, '').replace(/\s+/g, ' ').replace(/,\s*([}\]])/g, ' $1');

function quickSignature(node, name) {
  const sym = node.name ? checker.getSymbolAtLocation(node.name) : undefined;
  const type = checker.getTypeAtLocation(node);
  const sigs = type.getCallSignatures();
  if (ts.isFunctionDeclaration(node) || ((ts.isVariableDeclaration(node) || ts.isPropertyAssignment(node)) && sigs.length)) {
    return `function ${name}${checker.signatureToString(sigs[0], node, FMT)}`;
  }
  return `${name}: ${checker.typeToString(type, node, FMT)}`;
}

function fn(node, name, sigNode, owner) {
  const sig = checker.getSignatureFromDeclaration(sigNode || node);
  const fnNode = sigNode || node;
  const sigText = sig ? checker.signatureToString(sig, fnNode, FMT) : '()';
  const signature = owner ? `(method) ${owner}.${name}${sigText}` : sigNode ? `function${sigText}` : `function ${name}${sigText}`;
  let returnType;
  if (fnNode.type) returnType = typeNode(fnNode.type);
  else if (sig) {
    let rt = checker.getReturnTypeOfSignature(sig);
    // an async function's result, as Bit shows it: what the promise resolves to
    const isAsync = modifiers(fnNode).includes('async') || modifiers(node).includes('async');
    if (isAsync && rt.getSymbol() && rt.getSymbol().getName() === 'Promise') rt = checker.getTypeArguments(rt)[0] || rt;
    returnType = inferredNode(node, rt);
    returnType.location = location(node);
  } else returnType = inferred(fnNode, undefined);
  return withDoc({ __schema: 'FunctionLikeSchema', location: location(node), signature, name, params: (fnNode.parameters || []).map(param), returnType, modifiers: modifiers(node) }, node);
}

/** a class property's inferred type, as Bit shows it: an array structured, anything else as text */
function propertyType(m) {
  const t = checker.getTypeAtLocation(m);
  if (checker.isArrayType && checker.isArrayType(t)) return inferredNode(m, t);
  return inferred(m, t);
}

function member(m, owner) {
  if (ts.isPropertySignature(m) || ts.isPropertyDeclaration(m)) {
    const name = m.name.getText();
    const declared = ts.isPropertyDeclaration(m);
    return withDoc(
      {
        __schema: 'VariableLikeSchema',
        location: location(m),
        signature: `(property) ${owner && declared ? `${owner}.` : ''}${name}${m.questionToken ? '?' : ''}: ${checker.typeToString(checker.getTypeAtLocation(m), m, FMT)}`,
        name,
        type: m.type || !declared ? typeOf(m, m.type) : propertyType(m),
        isOptional: !!m.questionToken || (declared && !!m.initializer),
        ...(m.initializer ? { defaultValue: m.initializer.getText() } : {}),
      },
      m
    );
  }
  if (ts.isMethodSignature(m) || ts.isMethodDeclaration(m)) return fn(m, m.name.getText(), undefined, ts.isMethodDeclaration(m) ? owner : undefined);
  if (ts.isConstructorDeclaration(m)) return withDoc({ __schema: 'ConstructorSchema', location: location(m), signature: `constructor(${m.parameters.map((p) => p.getText()).join(', ')})`, name: 'constructor', params: m.parameters.map(param), returnType: inferred(m, undefined), modifiers: modifiers(m) }, m);
  if (ts.isGetAccessor(m)) return withDoc({ __schema: 'GetAccessorSchema', location: location(m), signature: `get ${m.name.getText()}(): ${m.type ? m.type.getText() : checker.typeToString(checker.getTypeAtLocation(m), m, FMT)}`, name: m.name.getText(), type: typeOf(m, m.type) }, m);
  if (ts.isSetAccessor(m)) return withDoc({ __schema: 'SetAccessorSchema', location: location(m), signature: `set ${m.name.getText()}(${m.parameters.map((p) => p.getText()).join(', ')})`, name: m.name.getText(), param: m.parameters[0] ? param(m.parameters[0]) : undefined }, m);
  if (ts.isIndexSignatureDeclaration(m)) return { __schema: 'IndexSignatureSchema', location: location(m), signature: m.getText(), params: m.parameters.map(param), type: typeNode(m.type) };
  return undefined;
}

/** a schema node's group, as Bit names it: its class name, pluralized (FunctionLike: Functions…) */
const GROUP_OVERRIDES = { FunctionLikeSchema: 'Functions', VariableLikeSchema: 'Variables', UnImplementedSchema: 'Unimplemented Schemas' };
function groupName(schema) {
  if (GROUP_OVERRIDES[schema]) return GROUP_OVERRIDES[schema];
  const words = schema.replace(/Schema$/, '').replace(/([A-Z])/g, ' $1').trim();
  if (/(s|x|z|ch|sh)$/i.test(words)) return `${words}es`;
  if (/[^aeiou]y$/i.test(words)) return `${words.slice(0, -1)}ies`;
  return `${words}s`;
}
function labelled(n) {
  if (Array.isArray(n)) return n.map(labelled);
  if (!n || typeof n !== 'object' || !n.__schema) return n;
  const out = { __schema: n.__schema, displaySchemaName: groupName(n.__schema) };
  for (const [k, v] of Object.entries(n)) if (k !== '__schema') out[k] = k === 'location' ? v : labelled(v);
  return out;
}

function heritage(node, token) {
  const word = token === ts.SyntaxKind.ExtendsKeyword ? 'extends' : 'implements';
  return (node.heritageClauses || [])
    .filter((h) => h.token === token)
    .flatMap((h) =>
      h.types.map((t) => {
        let expression = { __schema: 'TypeRefSchema', displaySchemaName: 'Type Refs', location: location(t), name: t.expression.getText() };
        const cid = refId(t.expression);
        if (cid) expression.componentId = cid;
        // the component's own type: expanded, every node labelled with its group (as Bit shows it)
        let sym;
        try {
          sym = checker.getSymbolAtLocation(t.expression);
          if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
        } catch {}
        const d = sym && sym.declarations && sym.declarations[0];
        if (d && (ts.isTypeAliasDeclaration(d) || ts.isInterfaceDeclaration(d)) && !path.relative(compDir, d.getSourceFile().fileName).startsWith('..') && !d.getSourceFile().fileName.includes(`${path.sep}node_modules${path.sep}`)) {
          expression = labelled(declaration(d, d.name.getText()));
        }
        return { __schema: 'ExpressionWithTypeArgumentsSchema', location: location(t), name: `${word} ${t.expression.getText()}`, typeArgs: (t.typeArguments || []).map(typeNode), expression };
      })
    );
}

/** a declaration, as its node */
function declaration(decl, name) {
  if (ts.isFunctionDeclaration(decl)) return fn(decl, name);
  if (ts.isVariableDeclaration(decl)) {
    const init = decl.initializer;
    if (init && (ts.isArrowFunction(init) || ts.isFunctionExpression(init))) return fn(decl, name, init);
    return withDoc(
      {
        __schema: 'VariableLikeSchema',
        location: location(decl),
        signature: quickSignature(decl, name).replace(/^/, decl.parent && decl.parent.flags & ts.NodeFlags.Const ? 'const ' : 'let '),
        name,
        type: typeOf(decl, decl.type),
        isOptional: false,
        ...(init && !ts.isObjectLiteralExpression(init) && !ts.isArrayLiteralExpression(init) && init.getText().length < 120 ? { defaultValue: init.getText() } : {}),
      },
      decl.parent && decl.parent.parent ? decl.parent.parent : decl
    );
  }
  if (ts.isClassDeclaration(decl)) {
    return withDoc(
      {
        __schema: 'ClassSchema',
        location: location(decl),
        signature: `class ${name}`,
        name,
        members: decl.members.map((m) => member(m, name)).filter(Boolean),
        extendsNodes: heritage(decl, ts.SyntaxKind.ExtendsKeyword),
        implementNodes: heritage(decl, ts.SyntaxKind.ImplementsKeyword),
        ...(decl.typeParameters && decl.typeParameters.length ? { typeParams: decl.typeParameters.map((t) => t.getText()) } : {}),
      },
      decl
    );
  }
  if (ts.isInterfaceDeclaration(decl)) {
    return withDoc(
      { __schema: 'InterfaceSchema', location: location(decl), signature: `interface ${name}`, name, members: decl.members.map((m) => member(m, name)).filter(Boolean), extendsNodes: heritage(decl, ts.SyntaxKind.ExtendsKeyword), ...(decl.typeParameters && decl.typeParameters.length ? { typeParams: decl.typeParameters.map((t) => t.getText()) } : {}) },
      decl
    );
  }
  if (ts.isTypeAliasDeclaration(decl)) {
    const type = checker.getTypeAtLocation(decl);
    return withDoc(
      {
        __schema: 'TypeSchema',
        location: location(decl),
        signature: `type ${name} = ${typeText(checker.getTypeFromTypeNode(decl.type), decl, true)}`,
        name,
        type: typeNode(decl.type),
      },
      decl
    );
  }
  if (ts.isEnumDeclaration(decl)) {
    return withDoc(
      {
        __schema: 'EnumSchema',
        location: location(decl),
        signature: `enum ${name}`,
        name,
        members: decl.members.map((m) => ({ __schema: 'EnumMemberSchema', location: location(m), signature: `(enum member) ${name}.${m.getText()}`, name: m.name.getText(), ...(m.initializer ? { value: m.initializer.getText() } : {}) })),
      },
      decl
    );
  }
  return { __schema: 'UnImplementedSchema', location: location(decl), name, type: ts.SyntaxKind[decl.kind] };
}

const sf = program.getSourceFile(main);
const moduleSymbol = sf && checker.getSymbolAtLocation(sf);
const exported = [];
for (const sym of moduleSymbol ? checker.getExportsOfModule(moduleSymbol) : []) {
  try {
    const target = sym.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(sym) : sym;
    const decl = (target.declarations || [])[0];
    const exportDecl = (sym.declarations || [])[0] || decl;
    if (!decl) continue;
    const name = sym.getName();
    if (name === 'default' && exportDecl && ts.isExportAssignment(exportDecl) && ts.isIdentifier(exportDecl.expression)) {
      const ref = exportDecl.expression.text;
      const alias = `${ref} (default)`;
      exported.push({ __schema: 'ExportSchema', location: location(exportDecl), signature: `export { ${ref} as ${alias} };\n\n${ref}`, name: alias, exportNode: { __schema: 'TypeRefSchema', location: location(exportDecl), name: ref }, alias });
      continue;
    }
    const node = declaration(decl, name);
    exported.push({ __schema: 'ExportSchema', location: location(exportDecl), signature: node.signature, name, exportNode: node });
  } catch (e) {
    process.stderr.write(`schema: ${sym.getName()}: ${e && e.message}\n`);
  }
}
// internals: the component's own declarations the public API refers to without exporting them, and theirs -
// one module per file, as Bit lists them
const exportedDecls = new Set();
for (const sym of moduleSymbol ? checker.getExportsOfModule(moduleSymbol) : []) {
  const target = sym.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(sym) : sym;
  for (const d of target.declarations || []) exportedDecls.add(d);
}
const internalDecls = [];
const seenDecls = new Set();
function collectRefs(root) {
  const visit = (n) => {
    if (ts.isTypeReferenceNode(n) || ts.isExpressionWithTypeArguments(n) || ts.isTypeQueryNode(n)) {
      const nameNode = n.typeName || n.expression || n.exprName;
      let sym;
      try {
        sym = checker.getSymbolAtLocation(nameNode);
        if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
      } catch {}
      for (const d of (sym && sym.declarations) || []) {
        const file = d.getSourceFile().fileName;
        const inComponent = !path.relative(compDir, file).startsWith('..') && !file.includes(`${path.sep}node_modules${path.sep}`);
        const declKind = ts.isTypeAliasDeclaration(d) || ts.isInterfaceDeclaration(d) || ts.isClassDeclaration(d) || ts.isEnumDeclaration(d);
        if (inComponent && declKind && !exportedDecls.has(d) && !seenDecls.has(d)) {
          seenDecls.add(d);
          internalDecls.push(d);
          collectRefs(d);
        }
      }
    }
    ts.forEachChild(n, visit);
  };
  visit(root);
}
for (const d of exportedDecls) {
  if (!path.relative(compDir, d.getSourceFile().fileName).startsWith('..')) collectRefs(d);
}
const byFile = new Map();
for (const d of internalDecls) {
  const f = d.getSourceFile();
  if (!byFile.has(f)) byFile.set(f, []);
  byFile.get(f).push(d);
}
const internals = [...byFile.entries()].map(([f, decls]) => ({
  __schema: 'ModuleSchema',
  location: { filePath: path.relative(compDir, f.fileName).split(path.sep).join('/'), line: 1, character: 1 },
  exports: [],
  internals: decls.sort((a, b) => a.pos - b.pos).map((d) => declaration(d, d.name ? d.name.getText() : 'default')),
}));
const loc = sf ? { filePath: path.relative(compDir, main).split(path.sep).join('/'), line: 1, character: 1 } : { filePath: '', line: 0, character: 0 };
const isReact = (n) => n && n.exportNode && n.exportNode.__schema === 'FunctionLikeSchema' && /JSX\.Element|ReactElement|ReactNode/.test((n.exportNode.returnType && (n.exportNode.returnType.type || n.exportNode.returnType.name)) || '') && /^[A-Z]/.test(n.name);
return JSON.stringify({
  __schema: 'APISchema',
  location: loc,
  module: { __schema: 'ModuleSchema', location: loc, exports: exported, internals: [] },
  internals,
  componentId: JSON.parse(idJson),
  taggedModuleExports: exported.filter(isReact),
});
}

if (process.argv[3] === '--batch') {
  const lines = require('readline').createInterface({ input: process.stdin });
  lines.on('line', (line) => {
    if (!line.trim()) return;
    let out;
    try {
      const job = JSON.parse(line);
      out = '{"schema":' + extract(job.dir, job.mainFile, JSON.stringify(job.id)) + '}';
    } catch (e) {
      out = JSON.stringify({ error: String((e && e.stack) || e) });
    }
    process.stdout.write(out + '\n');
  });
} else {
  const [compDir, mainFile, idJson] = process.argv.slice(3);
  process.stdout.write(extract(compDir, mainFile, idJson));
}
