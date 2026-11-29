// bitx's schema extraction: legacy's TypeScriptExtractor (vendor/, teambit/bit) with the transformers Bit's TypeScript
// aspect registers (in its order) and React's API transformer, on one component - no Bit runtime. What legacy gets from
// Bit's aspects comes in the job: the component's files and id, its component dependencies (package name → id), the
// core aspects (id → version). tsserver is tsserver's own session, in this process.
// stdin: {"root", "mainFile", "files": [relative], "id": {scope,name,version}, "deps": [{"id", "packageName"}],
//         "coreAspects": [{"id", "version"}], "formatter"?: {"prettier": module path, "options"}} → stdout: the APISchema's toObject(), as legacy's ExtractSchema writes it
import * as fs from 'fs';
import * as path from 'path';
import ts from 'typescript';
import { ComponentID } from '@teambit/component-id';
import { TypeScriptExtractor } from './vendor/typescript.extractor';
import * as T from './vendor/transformers';
import { ReactAPITransformer } from './vendor/react.api.transformer';
import { TsserverClient } from './shims/ts-server';

function schemaTransformers() {
  // TypescriptMain's provider: tsMain.registerSchemaTransformer(() => [...]) - the order is the order of the match
  return [
    new T.ExportDeclarationTransformer(), new T.ExportAssignmentTransformer(), new T.FunctionLikeTransformer(),
    new T.ParameterTransformer(), new T.SetAccessorTransformer(), new T.GetAccessorTransformer(),
    new T.IndexSignatureTransformer(), new T.PropertyDeclarationTransformer(), new T.VariableStatementTransformer(),
    new T.VariableDeclaration(), new T.SourceFileTransformer(), new T.TypeAliasTransformer(),
    new T.ClassDeclarationTransformer(), new T.InterfaceDeclarationTransformer(), new T.EnumDeclarationTransformer(),
    new T.BindingElementTransformer(), new T.IntersectionTypeTransformer(), new T.UnionTypeTransformer(),
    new T.TypeReferenceTransformer(), new T.TypeLiteralTransformer(), new T.LiteralTypeTransformer(),
    new T.TypeQueryTransformer(), new T.ArrayTypeTransformer(), new T.TypeOperatorTransformer(),
    new T.KeywordTypeTransformer(), new T.TupleTypeTransformer(), new T.ParenthesizedTypeTransformer(),
    new T.TypePredicateTransformer(), new T.IndexedAccessTypeTransformer(), new T.TemplateLiteralTypeSpanTransformer(),
    new T.TemplateLiteralTypeTransformer(), new T.ThisTypeTransformer(), new T.ConditionalTypeTransformer(),
    new T.NamedTupleTransformer(), new T.ConstructorTransformer(), new T.ImportDeclarationTransformer(),
    new T.ExpressionStatementTransformer(), new T.ModuleDeclarationTransformer(), new T.DecoratorTransformer(),
    new T.ObjectLiteralExpressionTransformer(), new T.ArrayLiteralExpressionTransformer(),
    new T.PropertyAssignmentTransformer(), new T.LiteralValueTransformer(),
  ];
}

function vinyl(root: string, rel: string) {
  const p = path.join(root, rel);
  return { path: p, base: root, relative: rel, extname: path.extname(rel), basename: path.basename(rel), contents: fs.readFileSync(p) };
}

async function main() {
  const job = JSON.parse(fs.readFileSync(0, 'utf8'));
  const root: string = job.root;
  const files = (job.files as string[]).map((f) => vinyl(root, f));
  const mainFile = files.find((f) => f.relative === job.mainFile) || vinyl(root, job.mainFile);
  const id = ComponentID.fromObject(job.id);
  const component: any = { id, mainFile, filesystem: { files }, state: { filesystem: { files } } };
  const deps = (job.deps || []).map((d: any) => ({ componentId: ComponentID.fromObject(d.id), packageName: d.packageName }));
  const core: Map<string, string | undefined> = new Map((job.coreAspects || []).map((c: any) => [c.id, c.version]));
  const tsserver = new TsserverClient(ts, root);
  const resolveCore = (coreId: string) => {
    const [scope, ...name] = coreId.split('/');
    return ComponentID.fromObject({ scope, name: name.join('/'), version: core.get(coreId) });
  };
  const tsMain: any = { getTsserverClient: () => tsserver, initTsserverClient: async () => tsserver };
  const depResolver: any = { getDependencies: () => ({ getComponentDependencies: () => deps }) };
  // a sign runs from a scope: no workspace (legacy's getComponentIDByPath then knows only the core aspects)
  const scope: any = { path: root, resolveComponentId: async (i: string) => resolveCore(i) };
  const aspectLoader: any = { getCoreAspectIds: () => [...core.keys()] };
  const noop = () => {};
  const logger: any = { debug: noop, info: noop, warn: noop, error: noop, trace: noop, console: noop };
  const extractor = new TypeScriptExtractor({}, schemaTransformers() as any, [new ReactAPITransformer()] as any, tsMain, root, root, depResolver, undefined, scope, aspectLoader, logger);
  // the env's snippet formatter (legacy's PrettierFormatter.formatSnippet, no file path: the babel parser)
  const fmt = job.formatter;
  const formatter = fmt && fmt.prettier
    ? { formatSnippet: async (snippet: string) => require(fmt.prettier).format(snippet, { ...fmt.options, filepath: undefined, parser: 'babel' }) }
    : undefined;
  const schema = await extractor.extract(component, { formatter } as any);
  process.stdout.write(JSON.stringify(schema.toObject(), null, 2));
}

main().catch((e) => {
  process.stderr.write(`${(e && e.stack) || e}\n`);
  process.exit(1);
});
