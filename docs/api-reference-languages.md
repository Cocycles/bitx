# API Reference for Python, Java and Rust components

`tag --build` and `sign` record an API schema for each Python, Java and Rust component. It is the same artifact that
legacy's `ExtractSchema` task records for TypeScript: `artifacts/schema.json`, an `APISchema`
(teambit.semantics/schema), under the builder's artifacts with task `teambit.semantics/schema` / `ExtractSchema`.
Bit Cloud's API Reference tab already reads that artifact, so these components get an API Reference with no change to
Bit Cloud. This page covers three things: what the schema holds, what today's tab shows from it, and what Bit Cloud
would need to show the rest.

## Where the API comes from

The API comes from the language reader that bitx's API diffs and version-bump verdicts already use. bitx doesn't run a
separate parser for the API Reference.

| Language | Reader | Public API |
|---|---|---|
| Python | the standard library's `ast` (nothing imported or run) | the entry module's `__all__`, or else its public names |
| Java (and Kotlin) | bitx's source reader | the public and protected types under `src/main/java` |
| Rust | `syn` | every `pub` item reachable from the crate root, plus `pub use` re-exports |

Doc comments are carried as `DocSchema` text: Python docstrings, Javadoc, and Rust `///` comments.

## Mapping

| Construct | Schema node |
|---|---|
| Python function, Rust `fn` | `FunctionLikeSchema` (params with defaults, return type) |
| Python class, Java class or record, Rust struct | `ClassSchema` |
| Python Protocol or ABC, Java interface or `@interface`, Rust trait | `InterfaceSchema` |
| Python `Enum`, Java enum, Rust enum | `EnumSchema`: the constants or variants as `EnumMemberSchema`, then methods and impls as for a class |
| Module variable, `const`, `static` | `VariableLikeSchema` |
| Rust `type` alias | `TypeSchema` |
| Constructor (Python `__init__` or dataclass fields, Java constructor, record components) | `ConstructorSchema` |
| Method (required or provided) | `FunctionLikeSchema` |
| Property or field | `VariableLikeSchema` |
| Python `@property` | `GetAccessorSchema` |
| Rust `impl Trait for T` | `VariableLikeSchema` whose type is the trait |
| Rust macro, re-export or submodule | `VariableLikeSchema` whose type is its kind |
| Types | `TypeRefSchema` named as written. A name that matches an export links to it. |

### Signatures

Top-level signatures are the language's own, for example:

- `def fmt(amount: int, *, sep: str='.') -> str`
- `public final class Money implements Comparable<Money>`
- `fn add(&self, other: &Money) -> Money`

The tab groups a class's members by tsserver's quick-info prefix. A member without that prefix isn't listed at all. So a
member's signature is `(kind) Owner.<name><the rest of its declaration after the name>`, on one line, for example
`(method) Money.add(other: 'Money') -> 'Money'` or `(property) Money.cents: long`. Decorators and receivers are left out of it:
Rust's `self` forms (`self`, `&self`, `&mut self`, `self: Box<Self>`), and the first parameter of a Python method,
class method or property. A Python static method's parameters, and Java's and Kotlin's, are all kept. The declaration as written stays in
`native.declaration`.

Every callable member is a `(method)`, because the tab renders parameters and return types only in its methods group.
Any other kind becomes a group of variables, which shows only a name and a type. Static methods (Java's `static`, Python's
`@staticmethod`), class methods (`@classmethod`) and Rust functions without a receiver get `modifiers: ["static"]`.
`native.kind` names which of these a member is: `static method`, `class method` or `associated function`.

**Bit Cloud cuts a member's summary at the first repeat of its name.** The tab shows `signature.split(name)[1]`: the
text between the first and second occurrence of the name, anywhere in the signature. So these show cut short:

- `name(String name)` shows as `(String `.
- `get(self, target)` shows as `(tar` (its receiver left out).
- `fn s(&self, s: &str)` shows as `(`.

Leaving out receivers avoids the most common case (`f(&self)`), but not a name that occurs again in a parameter or a
type. TypeScript members have the same problem. The full signature is always in `native.declaration`.

### Size

Bit Cloud's tab downloads the whole schema and deserializes it in the browser. So both artifacts are written as
compact JSON. Values longer than 200 characters (a constant's literal, a default) are cut with `…`. Types, parameters and
doc comments carry the empty location `{"filePath":"","line":0,"character":0}`, since their declaration has the real one.
They can't drop the location entirely: the parameter renderer reads `type.location.filePath`, and a missing location
crashes the page.

Past a size cap (`BITX_API_SCHEMA_MAX_MB`, default 16 MB per artifact), an artifact is written again with less detail,
and the task records a warning:

1. Without members. Every top-level node and its signature are kept.
2. Also without parameters, doc comments and `native` (in `api.json`: without `reference` and `doc`).

A reader that fails (a panic, or Python's reader running past `BITX_PYTHON_API_TIMEOUT`, default 60 seconds) is a warning on the
task. The component is built without the schema. In a build, each component's Python read has its own time limit:
one that runs past it doesn't skip the reads after it.

## What renders today and what waits for the UI

**Renders today:**

- Every export, with its signature, doc comment, and a "View Code" link to its file.
- Function parameters (name, type, default, required) and return types.
- Class, interface and enum members, grouped as constructors, methods, properties, getters and enum members.
- Links from a type to an export of the same name.

**Limitations today:**

- **Highlighting.** The tab highlights every top-level signature as TypeScript: `api-node-details` hard-codes
  `language="typescript"`. Python, Java and Rust read fine, but some keywords are colored wrong. Member summaries pick
  the language from the file extension. `.py`, `.java` and `.rs` aren't registered there, so those summaries show as
  plain text.
- **Lost in the resolver.** The extra fields (`language` and `native`) are recorded in the artifact. But Bit Cloud's
  resolver round-trips the schema through `APISchema.fromObject` and `toObject`, which only emit fields they know, so
  the extra fields never reach the browser.
- **Shown without their own structure:**

  | Construct | Shown today as | Missing |
  |---|---|---|
  | Rust data variants (`A(u8)`, `B { x: u32 }`) | an enum member with its name and doc | its fields |
  | Trait implementations | a property whose type is the trait | an impl node |
  | Required trait or interface members | a method or property | not marked as required |
  | Macros, re-exports, submodules | variables | their own nodes |
  | Python decorators, Java annotations | only on top-level declarations, as written | dropped from member summaries |
  | Rust modules | a path in the name (`net::send`) | no namespaces: nested `ModuleSchema` is flattened and its name dropped by the tab |

Nothing above breaks today's tab. `fromObject` reads only the fields it knows, and every node is one the tab renders.
bitx's tests check these schemas with legacy's own deserializer.

## The forward-compatible fields bitx records

**`language` on the `APISchema` and its `ModuleSchema`:** `python`, `java` or `rust`.

**`native` on each node:** what the language says that the schema node has no field for.

```json
{
  "__schema": "EnumMemberSchema",
  "name": "A",
  "signature": "(enum member) Kind.A(u8)",
  "location": { "filePath": "src/net.rs", "line": 12, "character": 1 },
  "native": { "language": "rust", "kind": "variant", "fields": "(u8)", "exhaustive": true }
}
```

| `native` field | Meaning |
|---|---|
| `language` | `python`, `java`, `kotlin` or `rust` |
| `kind` | the construct's own name: `struct`, `trait`, `record`, `@interface`, `protocol`, `variant`, `constant`, `impl`, `macro`, `re-export`, `required`, `method`, `field`, `getter` and so on |
| `declaration` | the declaration as written, including decorator lines |
| `decorators` | Python decorators or Java annotations as written (`@dataclass`, `@Override`) |
| `fields` | a Rust variant's tuple or struct fields |
| `exhaustive` | whether matches elsewhere must cover every variant (`#[non_exhaustive]` enums: `false` or absent) |
| `trait` | the trait an `impl` member implements |
| `required` | an interface or trait member that implementers must write |
| `static` | a static member |
| `implementedByConsumers` | an interface, Protocol or trait that consumers implement |
| `target` | what a re-export names |

## bitx's own API model: `api.json`

Beside `schema.json`, each build records the API in bitx's own model. The workspace UI's API tab renders this model
(`start --next`), so a scope UI can reuse that tab's components as they are.

| | |
|---|---|
| Artifact | `api` |
| File | `artifacts/api.json` |
| Task | `teambit.semantics/schema` / `ExtractApi` |
| Recorded by | `tag --build` and `sign`, for Python, Java and Rust; for JavaScript and TypeScript in builds bitx compiles itself |

`ExtractApi` is a task name of its own because legacy reads the first file of the `ExtractSchema` task's artifacts as
the schema.

```json
{
  "format": "bitx-api/1",
  "language": "python",
  "mainFile": "src/acme_ledger/__init__.py",
  "items": [
    {
      "name": "Amount", "kind": "class", "signature": "class Amount", "summary": "class Amount",
      "file": "src/acme_ledger/__init__.py", "typeOnly": false,
      "doc": "An amount of money, in cents.", "release": null,
      "members": [
        { "name": "add", "kind": "method", "signature": "add(other: 'Amount'): 'Amount'", "static": false, "internal": false,
          "from": null, "release": null, "doc": "Adds two amounts of the same currency.",
          "reference": { "declaration": "def add(self, other: 'Amount') -> 'Amount'", "line": 22,
                         "params": [{ "name": "other", "type": "'Amount'" }], "type": "'Amount'" } }
      ],
      "reference": { "declaration": "@dataclass\nclass Amount", "line": 16, "decorators": ["@dataclass"] }
    }
  ],
  "problems": []
}
```

Item fields:

- `name`, `kind`, `signature`, `summary`, `file`, `typeOnly`, `doc`, `release` and `members`: the workspace UI's
  `ApiItem`. `kind` is the reader's: `function`, `class`, `interface`, `enum`, `variable`, `type`, plus Rust's
  `struct`, `trait`, `macro` and `re-export`.
- `consumerImplemented` (optional): an interface, Protocol or trait that consumers implement.

Member fields:

- `name`, `kind`, `signature`, `static`, `internal`, `from`, `release` and `doc`: the workspace UI's `ApiMember`.
  Member kinds: `constructor`, `method`, `getter`, `property`, plus Rust's `field`, `variant`, `member`, `impl` and
  `required`.

Always present:

- `signature`: bitx's comparison form (`name(a: T, b?: U): R`). For Rust it is the declaration itself.

Optional:

- `reference.declaration`: the declaration as the language writes it.
- `reference.line`.
- `reference.params`: each with `name`, `type`, `default`, `optional` and `rest`.
- `reference.type`: a function's return type, or a field's type.
- `reference.decorators`.

## Proposal: what Bit Cloud's API Reference would need

The scope UI is being redone, so these are small additions to the schema and its renderers. All of them are backward
compatible: old schemas lack the new fields, and an old UI ignores them.

### 1. Per-language highlighting

Read `language` from the schema's module, or from a node's `native.language`, and pass it to the code blocks instead of
`"typescript"`. The tab's highlighter (Shiki) already supports python, java, kotlin and rust. Member summaries need the
same value instead of the file extension.

```json
{ "__schema": "APISchema", "language": "rust", "module": { "__schema": "ModuleSchema", "language": "rust", "exports": [] } }
```

### 2. Keep the extra fields through the resolver

Either keep unknown fields when the resolver round-trips the schema (`toObject` spreading the original object), or add
`native` and `language` to `SchemaNode` and `ModuleSchema`. Their `toObject` would then emit them.

### 3. A generic member-list / variant node

`EnumMemberSchema` has a value but no fields. A variant node would carry the fields as members, so tuple and struct
variants render as a table, as a class's properties do:

```json
{
  "__schema": "VariantSchema",
  "name": "B",
  "signature": "B { x: u32 }",
  "location": { "filePath": "src/net.rs", "line": 13, "character": 1 },
  "fields": [
    { "__schema": "VariableLikeSchema", "name": "x", "signature": "x: u32", "type": { "__schema": "TypeRefSchema", "name": "u32" }, "isOptional": false }
  ],
  "language": "rust"
}
```

The same node fits Kotlin sealed classes and Python `Enum` members with values.

### 4. Implementation nodes

A trait implementation, or a Java `implements`, as its own node under the type. The tab would list it as
"Implementations" with a link to the trait, rather than as a property:

```json
{
  "__schema": "ImplementationSchema",
  "name": "impl Display for Money",
  "signature": "impl Display for Money",
  "location": { "filePath": "src/lib.rs", "line": 40, "character": 1 },
  "trait": { "__schema": "TypeRefSchema", "name": "Display", "packageName": "core" },
  "members": [],
  "language": "rust"
}
```

`TypeRefSchema.packageName` links to npm today. A per-language registry link would make a foreign type link to crates.io,
PyPI or Maven Central: `language` decides which.

### 5. Smaller additions

- **Required members:** a `required` flag that the member tables show.
- **Annotations and decorators:** a `decorators` list on every node. `DecoratorSchema` exists, but only `ClassSchema`
  and `FunctionLikeSchema` read it.
- **Modules as namespaces:** render a nested `ModuleSchema` (with `namespace`) as a section rather than flattening it,
  so a crate's `net::send` lists under `net`.
- **Macros:** a `MacroSchema` (name, declaration, doc), or render `native.kind: "macro"` under its own heading.

## Bit Cloud follow-up

- **Member summaries.** In the member summary (`function-node-summary.tsx`), take the text after the signature's first
  `Owner.name` prefix (or after the first `) ` plus `Owner.name`) instead of `transformSignature(node).split(name)[1]`.
  That fixes cut summaries for every language, TypeScript included (`name(String name)`, `get(self, target)`).
- **Static members.** A `static methods` group rendered like the methods group (with parameters and return type) would let
  members keep their own kind in the signature. Today only `modifiers` and `native.kind` say it.

