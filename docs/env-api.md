# Envs for every language — design (draft)

An env decides how its components are built, tested, versioned and installed. This makes envs work for any language,
lets them run natively in bitx (no Node, no Bit runtime), and keeps every existing env working unchanged.

## What it looks like when it's done

**A Python, Java, Rust or TypeScript team, with no setup.**

```
$ bitx init          # components from pyproject.toml / pom.xml / Gradle / Cargo.toml / package.json
$ bitx install       # uv/pip, Maven/Gradle, cargo, the repo's npm dependencies
$ bitx test          # pytest, mvn/gradle test, the repo's Vitest/Jest
$ bitx tag           # versions written into the manifests; major/minor/patch from the API
$ bitx export        # Ripple builds and tests them with `bitx sign`
```

Each component records a built-in env (`cocycles.envs/python`, `…/java`, `…/rust`, `…/typescript`, `…/react`).
Nothing to install besides bitx and the language's own tools. Nothing changes about how the repo builds.

**A team that wants its own rules** writes a small env component, in its own language, extending a built-in:

```python
# envs/acme-python/acme_python.py
class AcmePythonEnv(PythonEnv):                  # as `extends ReactEnv` today
    def tester(self):
        return Pytest(args=["-q", "--maxfail=1"])
    def linter(self):
        return Ruff(select=["E", "F"])
```

bitx builds it (to WebAssembly) and uses it; teammates, CI and Ripple use the same artifact. It's versioned, exported
and extended like any component.

**Existing workspaces opt in.** Python and Java components are taken only where `workspace.jsonc` lists them
(`"teambit.workspace/workspace": { "languages": ["python", "java"] }`, which `bitx init` writes): upgrading bitx never
turns a folder with a stray pyproject.toml or pom.xml into a component.

**Existing envs** (React, Node, TypeScript, custom) work exactly as today, in bitx and in legacy Bit.

## Principles

1. **Defaults are today's behavior.** An env that declares none of the new services behaves exactly as now.
2. **No runtime to evaluate an env.** Built-in envs are code in bitx; other new envs are WebAssembly components run by
   bitx's embedded runtime. Neither needs Node or Bit's runtime.
3. **The language's own tools do the work.** Envs name tools (pytest, Maven, the repo's Vitest); bitx runs them. A
   native reimplementation replaces a tool only with proven identical output.
4. **The repo's own config first.** A built-in env uses the repo's tsconfig, test and lint config, build scripts;
   it brings something only where the repo has nothing.
5. **One engine, locally and in CI.** Ripple runs `bitx sign`, so whatever works locally works in Ripple.
6. **bit.cloud sees nothing new** unless a rollout says so: versions record the env id, as today.

## Services

An env is a set of services. Today's are kept; five are new, each defaulting to today's npm behavior.

| Service | Decides | Default (today) |
|---|---|---|
| `compiler` | how sources become what runs | the env's compiler (TypeScript, Babel…) |
| `tester` | test files and the runner | the env's tester (Jest, Vitest, Mocha) |
| `linter`, `formatter` | checks and formatting | the env's |
| `schema` | the public API (tag verdicts) | TypeScript's |
| `build` | the isolated build and its artifact | the env's build pipeline |
| `generators`, `docs`, `preview` | templates, docs page, compositions | the env's |
| **`manifest`** *(new)* | the file declaring a component; reading and writing its version and the pins on it | `package.json` |
| **`installer`** *(new)* | installing dependencies, the lockfile | bitx's npm/pnpm install |
| **`dependencies`** *(new)* | where the component graph comes from | imports |
| **`package`** *(new)* | the published artifact and its registry | npm tarball, npm registry |
| **`toolchain`** *(new)* | the tools needed, their versions | Node |

What stays outside envs: the workspace model, lanes, objects, export and the remote protocol.

## Three kinds of env, one model

Inside bitx every env becomes the same **descriptor** — which tool each service runs, its arguments, file patterns,
and which operations the env implements itself — asked once per env version and cached. Commands work from the
descriptor and don't care where it came from:

| Kind | Which envs | How bitx gets the descriptor |
|---|---|---|
| **Built-in** | python, java, rust, typescript, react, and the wasm env (below) | code in bitx |
| **JavaScript** | every existing env | bitx's Node env host, as today |
| **WebAssembly** | new envs, written in any language | bitx's embedded Wasm runtime |
| **JVM program** | new envs written in Java, until JVM languages compile to Wasm | the team's JDK, process protocol |

JavaScript envs aren't ported: their tools (Jest, TypeScript, webpack) run on Node anyway. What a snap needs from one
is already stored on the env's version: snapping or tagging an env component records, in its envs data
(`teambit.envs/envs` → `bitxEnvData`), its answer for the components on it - their build tasks, dev patterns,
package.json props, preview settings - with the env build it was asked at. A snap of a component on that env version
reads it instead of starting Node (for a workspace env, only while its build is that one); an env version without it,
such as a legacy-tagged env, is asked through Bit's runtime as before. Later, the rest of the descriptor can be stored
the same way, so commands that only need it (status, impact, tag verdicts) don't start Node either.

## Envs as code: WebAssembly components

A new env is a component whose build output is a `.wasm` file.

1. **Source**: TypeScript (as Bit envs are today), Rust, Go, or any language compiling to a Wasm component.
2. **Build**: its env is the built-in **wasm env**, which runs the source language's compiler (`cargo component`,
   `jco`, TinyGo). The wasm env is native code in bitx, so there's no bootstrap problem. Only the env's authors and CI
   need that compiler; its users never do.
3. **Tag and export**: `env.wasm` is stored as the version's build artifact, like `dist` or a preview bundle.
4. **Use**: bitx loads the env's `env.wasm` — a workspace env's own build (rebuilt when it's edited), else the
   version's artifact, fetched once — asks it for its descriptor, and caches it.

The contract is one language-neutral file, `bit:env` (WIT):

```wit
package bit:env@0.1.0;

world env {
  import host;                                    // what bitx provides
  export describe: func() -> descriptor;          // asked once per env version
  export api: func(dir: string, main-file: string) -> result<list<api-item>, string>;  // optional
  export write-versions: func(tags: list<tag>) -> result<list<file-edit>, string>;     // optional
}

interface host {
  read-file: func(path: string) -> result<string, string>;
  list-files: func(dir: string, globs: list<string>) -> list<string>;
  builtin: func(name: string, input: string) -> result<string, string>;  // pytest, python-api, pyproject…
  base: func(op: string, input: string) -> result<string, string>;       // the parent env's operation
  log: func(message: string);
}
```

Envs never run anything themselves: they return instructions ("run pytest with these args", "write this version
into this file") and bitx carries them out. Envs stay sandboxed and reproducible, and every side effect is bitx's.
The building blocks — tool runners, manifest readers and writers, API readers — are host functions, so an env in any
language gets the same behavior without reimplementing it.

**Write an env in the language of the components it builds**, where that language compiles to Wasm components:

| Components in | Env written in | Compiler (authors and CI only) |
|---|---|---|
| TypeScript / React | TypeScript | `jco` (the team has Node anyway) |
| Python | Python | `componentize-py` |
| Rust | Rust | `cargo component` |
| Go | Go | TinyGo / Go 1.24+ |
| Java / Kotlin | Java, as a small JVM program (below) | Maven / Gradle |

JVM languages can't yet compile to Wasm components reliably, so a Java env is a small Java program bitx runs with the
JDK the team has anyway, answering the same operations over the process protocol (JSON lines on stdin/stdout); its
artifact is `env.jar`. When JVM Wasm support matures, the same code compiles to `env.wasm` instead. The process
protocol is also the fallback for anything else Wasm can't do yet.

## Core envs

Built into bitx, nothing to install: `typescript`, `react`, `python`, `java` (Maven, Gradle), `rust`, the `wasm` env
(builds env components), and the npm default for existing envs. In the bitx repo each is its own crate — a component,
tagged like any other; its version (`cocycles.envs/python@1.2.0`) is what component versions record, and bitx
keeps old behaviors available (or warns), so a bitx upgrade never silently changes how a version builds. They're also
published to the `teambit.bitx` scope, for docs and as the bases custom envs extend; the code runs from the binary.

**Releasing a core env** (in place: `crates/envs/{python,java,rust}` on the `bitx-env` contract crate,
`cocycles.envs/env`). The bitx repo tags the env crate at its crate version (`bitx tag cocycles.envs/python --ver
1.0.0`) and exports it to `cocycles.envs`; the binary built from that commit records the same version. An env
component isn't its own env - the env crates are on Bit's empty env (`teambit.harmony/empty-env`, which adds no
packages; a core env of the classic CLI from 2.2.164, so importing them needs classic Bit 2.2.164 or later) - the
python, java and rust envs depend on the contract at its version, and an env's package is its Bit name (`@cocycles/envs.python`), never its crate's: the crates are `publish = false`. `bitx export` of components
on a core env checks that the very version they record is on the env's scope (or goes in the same export). A new
component records the env at the binary's version and keeps it once versioned; a version recorded with a newer env
than the bitx building it is reported. The env is never a package dependency. Language components need bitx: the
classic CLI doesn't support them.

**They use the workspace's own tools by default** — pytest and ruff from the repo's `.venv`, TypeScript, Vitest and
lint tools from its `node_modules`, `./mvnw` / `./gradlew`, cargo — and report a missing tool rather than install it.

**Extensible at three levels:**

1. **The repo's own config** — tsconfig, Vitest config, `[tool.pytest]` / `[tool.ruff]` in pyproject.toml, the
   Maven/Gradle build. Most teams stop here.
2. **Options in `workspace.jsonc`**, as Bit configures aspects today: choosing among the tools the env supports and
   setting their options, no logic.
   ```jsonc
   "cocycles.envs/python": { "tester": { "args": ["-q", "--maxfail=1"] }, "linter": "ruff" }
   ```
3. **An env component that extends a core env**, for logic or a shared team standard (next section).

**Tool versions**: the workspace's by default. A core env option (`"toolchain": { "typescript": "5.6.3" }`) or a
custom env's `tools` pins its own version, installed apart from the repo's dependencies (bitx's package store), so two
envs in one workspace can use different TypeScript versions. Tools that don't run the component's code (TypeScript,
tsgo, ruff, ESLint, formatters) are fully isolated; test runners (pytest, Vitest, Jest) are pinned but installed next
to the component's own dependencies, since they import its code. A Java env pins Maven/Gradle through the wrapper and
the JDK through toolchains. Pinned versions are recorded with the env's version, so `bitx sign` uses the same ones.

## Extending an env, step by step

**1. Create it**: `bitx create env acme-python --extends cocycles.envs/python` makes a component:

```python
# envs/acme-python/acme_python.py
from bitx_env import PythonEnv, Pytest, Ruff

class AcmePythonEnv(PythonEnv):                  # extends cocycles.envs/python@1.2.0
    def tester(self):
        return Pytest(args=["-q"], markers=["not slow"])
    def linter(self):
        return Ruff(select=["E", "F"])
```

`PythonEnv` holds no Python logic: a method it doesn't override means "the core env's". A Java team writes the same
in Java (`class AcmeJavaEnv extends JavaEnv`), built to `env.jar`.

**2. Build**: its env is the core wasm env, which compiles it to `env.wasm` (on `bitx compile`, or when a component
using it runs a command, and after each edit). Tagged, `env.wasm` is the version's artifact.

**3. Use**: `"teambit.envs/envs": { "defaultEnvs": { "python": "acme.envs/acme-python" } }`, or `bitx env set`.

**4. On a command**, bitx loads the env, calls `describe()` — only the overrides — and merges them over the core env
it names, service by service: tester and linter from acme-python; installer, manifest, schema, build from core
python 1.2.0. The merged descriptor is cached by the env version's hash; bitx then runs pytest with those settings
through the core env's own runner.

**5. Logic** beyond settings overrides an operation, reaching the parent's through the host:

```python
def api(self, dir, main_file):
    items = host.base("api", dir=dir, main_file=main_file)   # the parent env's reader
    return [i for i in items if not i.name.startswith("legacy_")]
```

**6. Extension is by reference, not by source**: a child names its parent by id and version; bitx merges core →
parent → child and runs a parent's operations from its own artifact. So envs extend each other across languages (a
TypeScript env can extend a Python-written one), each compiled alone, parents pinned.

**7. In Ripple**, `bitx sign` fetches the env's artifact, merges it over the pinned core env, and builds with the
same descriptor the developer had.

## Installing envs and the SDK

- **A core env**: nothing to install.
- **A shared env** (`acme.envs/acme-python@0.1.0` in `workspace.jsonc`): `bitx install` fetches the version's
  artifact from its scope into bitx's cache, checks its hash and pins version and hash in `bit.lock`. Nothing goes
  into `node_modules` or `.venv`; it works offline once cached.
- **An env developed in the workspace**: compiled from source; nothing fetched.
- **The tools an env needs**: its `env.jsonc` policy (as Bit envs add React or Jest today) — `bitx install` adds them
  to the components' install (`.venv`, `node_modules`).
- **The SDK** is provided by the env's own env: the core wasm env's policy gives a Python env component `bitx-env`
  (PyPI), a TypeScript one `@teambit/bitx.env-sdk` (npm), a Rust one `bitx-env-sdk` (crates.io), a Java one
  `bitx-env` (Maven Central), at the version matching the contract bitx supports. `bitx install` installs it like any
  dependency (editor support), and the build bundles it into the artifact. Users of the env, and Ripple, never
  install it. `describe()` declares its contract version; bitx supports old ones, or says the env needs a rebuild.

## Where envs and SDKs live

| What | Where |
|---|---|
| Env components | Bit Cloud scopes: source, versions, `env.wasm` / `env.jar` artifacts, access control, which components use them |
| Core envs | inside bitx (each a crate in the bitx workspace); also published to `teambit.bitx` for docs and extending |
| The `bit:env` contract and the SDKs | components in the bitx workspace, exported to `teambit.bitx`; packages published to npm (Bit Cloud's registry), PyPI, crates.io and Maven Central |

The bitx repo is itself a multi-language workspace: a contract change shows all SDKs affected in `bitx impact`, a tag
auto-tags them with API verdicts, and Ripple's `bitx sign` builds, tests and publishes each to its registry.
Publishing to PyPI, crates.io and Maven Central is the `package` service, not built yet; until then a CI step.

## The built-in TypeScript and React envs

The default for TypeScript repos in manifest mode (new workspaces); existing workspaces and configured envs keep
theirs. React is TypeScript plus JSX, React peers, previews and component templates.

| Service | The repo's own, first | Else |
|---|---|---|
| compiler | the package's `build` script (tsup, vite, `tsc -b`), output where `exports` point | the repo's `tsc` / tsgo with its tsconfig; swc for a fast dev transpile |
| type-check | the repo's `tsc --noEmit` / tsgo | a minimal default tsconfig |
| tester | the package's `test` script, the repo's Vitest, then Jest config | `node --test` |
| linter, formatter | the repo's oxlint / ESLint / Biome, Prettier | none (reported, not imposed) |
| schema | bitx's TypeScript API reader | same |
| docs, preview | `*.docs.mdx` else `README.md`; `*.preview.tsx` bundled with the repo's Vite | today's React env preview |
| package | `package.json` as written plus the built output | same |

Its `dist` isn't byte-identical to teambit's React/TypeScript envs, so it never silently replaces an existing
workspace's env.

## Packages, the workspace, and isolated builds

> **Draft, pending a spike.** The model below was worked out against seven open-source repos (Ruff, Tokio,
> pydantic-ai, Apache Maven, Jenkins, OkHttp, Kafka). A spike (`bitx sign` building one real component per pattern
> from scope objects) checks it before the languages are built on it: see "Risks and the spike" at the end.

Ripple builds and tests exported components with `bitx sign`, from the scope's objects, with no repo. And a component
imported into another workspace must build there. So a version must carry everything its build needs, the way a
legacy Bit version does: config resolved into the version, build logic in a component it depends on by version,
dependencies at exact versions. Nothing implicit from the repo it came from.

**1. A component is a package folder**, identified by its manifest, as a JavaScript package by its package.json:

| Language | Package folder |
|---|---|
| JavaScript | has `package.json` |
| Python | has `pyproject.toml` declaring a project (`[project]` or `[tool.poetry]`) |
| Maven | has `pom.xml` with a packaging other than `pom` |
| Gradle | has `build.gradle(.kts)`, or is included in `settings.gradle` |
| Rust | has `Cargo.toml` with `[package]` |
| Go | has `go.mod` |

Its files are what's in its folder (minus nested components and generated output). Code can't import across
packages in these languages except through declared dependencies (undeclared ones are the `UndeclaredDependencies`
issue); files can be reached, and that's rule 5.

**2. Declarative repo config is resolved into each version at snap.** The repo's files never change; the version keeps
the component's files as they are, and records the resolved manifest as its core env's data. Sign writes that manifest
out.

| Language | Resolved at snap |
|---|---|
| Rust | `[workspace.package]` fields, `[workspace.dependencies]` (third-party versions and features; workspace crates as component dependencies), `[workspace.lints]`, `[patch]` paths (component dependencies) and git sources (graph sources) - what `cargo package` does. Also recorded: the toolchain channel (`rust-toolchain.toml`), rustflags and target settings (`.cargo/config.toml`), `[profile.*]`; `clippy.toml` / `rustfmt.toml` as lint config |
| Python | workspace sources (`[tool.uv.sources] … workspace = true`) as component dependencies; a version computed from git (hatch-vcs, setuptools-scm, uv-dynamic-versioning) pinned; the root's `[tool.pytest]`, `[tool.ruff]`, `[tool.mypy]` recorded as test and lint config |
| Maven | `${properties}` (`${revision}${changelist}` included) and versions from dependency management; the parent itself is a component (rule 3) |
| Gradle | version-catalog entries: each alias with its coordinates, the versions from the graph |

Rust and Python need nothing more: their versions are self-contained.

**3. Shared build logic is a component**, discovered from the build files like any package - no Bit-specific files:

| Build logic | Becomes |
|---|---|
| a `pom.xml` some module names as its `<parent>` (through `relativePath`) | a build component: that pom (and `.mvn/` for the root one), not the folders under it. Its own parent in the repo is its build dependency; a parent from Maven Central stays an ordinary dependency. An aggregator pom that's nobody's parent isn't a component; a `pom`-packaged module that's neither (a distribution assembly, a BOM) is a regular one |
| a Gradle included build (`includeBuild(...)`, OkHttp's `build-logic/`) or `buildSrc/` | a build component: the whole project, convention plugins and all |
| a root build script configuring subprojects (`allprojects`, `subprojects`, `project(':x') { … }`, Kafka's) | the fallback: the root's build files (`build.gradle`, `settings.gradle`, `gradle.properties`, `gradle/`) as one build component, and a non-blocking warning: Gradle itself discourages cross-project configuration (its Isolated Projects mode forbids it); the fix is a convention plugin |

They show in `bitx status` with the kind `build`. Named like any component (a parent's artifactId, the included
build's `rootProject.name`); versioned and exported like any component.

**4. A module depends on its build component as a peer**, like a JS component on React: its version records a range
(`^1.2.0` when snapped with 1.2.0), in the dependency graph and the core env's data with the kind `build` - not in the
legacy `dependencies` list, so legacy clients never install it.
- A workspace has one version of each build component; two imports whose ranges both fit it share it, and ranges that
  don't overlap are a warning (like a peer mismatch). Gradle can't hold two versions of an included build anyway.
- Sign builds with the exact version recorded at snap: Ripple builds stay reproducible.
- A compatible change to build logic (minor, patch) doesn't auto-tag its users; a breaking one (major) makes their
  ranges warn.
- Maven pins a parent's exact version in each child pom (`<parent><version>`), so in a repo it's one version anyway;
  repos on `${revision}` don't pin it.

**5. Files reached across components are an issue**, like legacy's relative imports: a `build.rs` or
`include_str!("../../x")`, a test reading `../other/…`, a manifest naming `../README.md`. Blocking in main source, a
warning in tests and docs (the cases found were all tests and docs). The fix is declaring the other component and
reading through it, or making the shared folder a component (a `proto` schema component).

**6. Dependencies: each version's graph, built from the language's own lock.** The language's tool resolves (uv,
cargo, Maven, Gradle, Go): its lock (`uv.lock`, `Cargo.lock`, `gradle.lockfile`; Maven's resolution) is the repo's
source of truth, and bit.lock stays npm's. At snap, each version gets `dependenciesGraphRef`: its graph, read from
that lock - packages by purl (`pkg:pypi/fastapi@0.115.6`, `pkg:cargo/itoa@1.0.19`, `pkg:maven/…`), their hashes,
edges with their kind (dev, build, optional) and conditions (Python markers, Cargo targets), the toolchains used, and
workspace components as component nodes at their versions. Its `schemaVersion` (`bitx/1`) isn't legacy Bit's `2.0`,
so legacy skips it. A repo without a lock (Tokio commits no `Cargo.lock`) gets one generated at snap.

**7. `bitx sign`** rebuilds a small repo from versions and runs the real tool at its root:
1. the component and the components it depends on, at their repo paths (relative paths resolve as in the repo), each
   with its resolved manifest;
2. its build components at their paths, at the recorded versions;
3. what the tool needs, generated: a root `Cargo.toml` and `Cargo.lock` from the graph; `settings.gradle` (the
   projects needed, `includeBuild` for build components) and a version catalog; a requirements file with hashes;
   component dependencies' jars and wheels from their versions' artifacts in a local repository;
4. the recorded toolchain (Rust channel, Python version; Java through the build's own toolchain config), failing
   clearly on a major mismatch;
5. its core env's compile, tests and package; the version records the pipeline report and the artifact (wheel, jar,
   `.crate`).

**8. The isolated `bitx build`** is sign's mechanism on the developer's machine: anything a build reaches outside the
component and its build components fails there, before export, with the build tool's own error.

**9. Importing** a component into another workspace brings its component and build dependencies like any
dependency, wired in with the tool's own mechanism: a Maven parent next to it through `relativePath`; a Gradle build
component as an `includeBuild` in the importer's settings (plugin ids are namespaced, so several repos' conventions
coexist); Rust and Python need nothing. bitx writes those edits and reports them, as it writes package.json
dependencies for JS imports. Until Bit Cloud serves native registries (a PyPI index, a Cargo registry, a Maven
repository for the artifacts sign records), an imported component's component dependencies come as source too.

**10. Publishing** (PyPI, Maven Central, crates.io) uses the resolved manifest: a POM without a repo parent, a
Cargo.toml without workspace inheritance.

### The repos it was checked against

| Repo | Resolved at snap | Build components | Notes |
|---|---|---|---|
| Tokio (10 crates) | one inherited field per crate, `[patch]` paths | none | no `Cargo.lock` committed: generated at snap |
| Ruff (55 crates) | up to 68 inherited fields per crate; toolchain 1.100.0, a Windows rustflag | none | two test helpers read another component's files (warnings) |
| pydantic-ai (8 projects) | workspace sources; versions from git pinned | none | |
| Apache Maven (40 modules) | properties, managed versions | `maven`, `maven-api`, `maven-impl-modules`, `maven-compat-modules` | the root pom's plugin config names repo files (license headers, RAT excludes) |
| Jenkins (6 modules) | `${revision}${changelist}` | `jenkins-parent` (with `.mvn/`) | |
| OkHttp (28 modules) | catalog aliases | `build-logic` (six convention plugins) | |
| Kafka (66 modules) | - | `build`: the root build files (the fallback) | no module has a build file; the root script references across projects |

### Risks and the spike

Before the languages are built on this, a spike makes `bitx sign` build one real component per pattern from scope
objects, on sandboxed copies (nothing exported): a Ruff crate, a Jenkins module, an OkHttp module, a Kafka module. It
answers:
- **Files a build component references**: parent poms and root scripts point at repo files (license templates,
  lint configs, exclude lists). Which ones, and how to find them, so a build component carries them.
- **Kafka's fallback**: whether a module builds with its root script while most other projects are absent (settings
  listing every project, empty folders for the ones not needed, one task run). If not, such repos get a clear
  "convention plugins needed" instead of a broken build.
- **Recording Java graphs**: Maven and Gradle have no lock by default, so the graph needs the tool's resolution -
  possibly minutes at snap on large repos. If too slow, it's recorded in sign instead.

Separate from builds, and still open: repos that release every module at one version (Maven, Jenkins, Kafka, OkHttp)
need tagging to move them together (a fixed group), or bitx breaks their release process.

### Worked example: an OkHttp module

`okhttp-logging-interceptor` applies `okhttp.jvm-conventions` (from `build-logic/`) and depends on `okhttp` and
`libs.kotlin.stdlib`. Its version records its files, `build-logic ^1.0.0` (build, peer), `okhttp` (component), the
graph (kotlin-stdlib's exact version), and the catalog alias. Sign writes `okhttp-logging-interceptor/`, `okhttp/`
and `build-logic/` (at the recorded version), generates `settings.gradle.kts` (`includeBuild("build-logic")`, the two
projects) and the catalog, and runs `gradle :okhttp-logging-interceptor:build`. Imported into another Gradle repo,
`build-logic` comes along and bitx adds the `includeBuild` to that repo's settings.

The tools themselves (Python, a JDK, Go, cargo) must be on Ripple's machines: the Ripple team's call.

## Compatibility

- Existing envs: unchanged, in bitx and legacy Bit; they get the defaults for the new services.
- Versions record the env id. Today Python and Java components record `teambit.harmony/node` and its dev
  dependencies, which is wrong; with built-in envs they record their own. **To verify** with one export to a test
  scope: bit.cloud and legacy Bit (for users still on it) accept a component whose env isn't a JavaScript aspect.
- No compatibility build for legacy Bit: Ripple runs bitx.

## Rollout

1. **Services as a Rust trait** in bitx: npm as the default, python, java and rust as built-ins (today's code). No
   behavior change.
2. **Built-in env ids recorded on versions**, at the env's version (done; export checks the env's scope).
3. **`bitx sign` for built-in envs**: routing (done), the per-version dependency graph (done for Python and Rust),
   then the spike, then per language: Rust (resolved manifests), Maven (parents as build components), Gradle (build
   components, catalogs), with the isolated `bitx build`.
4. **The built-in TypeScript and React envs** for manifest-mode repos.
5. **Wasm envs**: the `bit:env` WIT, the embedded runtime, the wasm env; prototype with one Rust-written env and
   measure binary size and speed; then a TypeScript env through `jco`, measuring its artifact; then the SDKs.
6. **Stored descriptors** for JavaScript envs (commands that don't need Node).

## Open questions

- Fixed groups: tagging modules that release at one version together (Maven, Jenkins, Kafka, OkHttp), detected from
  a shared parent version or `${revision}`, or configured.
- Env ids for the built-in envs: most likely the `cocycles` org (`cocycles.envs/python`, …), not final yet. Ids are
  permanent once versions record them, so they're recorded only once the name is final and the org exists on bit.cloud.
- The Wasm runtime: an interpreter (wasmi, small) or a compiler (wasmtime, larger, faster). Env code runs rarely, so
  probably the interpreter: to measure.
- TypeScript to Wasm (`jco`/ComponentizeJS) artifact size and startup.
- Previews in repos without Vite: today's React env preview, or a bundler bitx brings (an install step, which
  bitx avoids).
- Whether `toolchain` installs a missing pinned tool (e.g. Python via uv) or only reports it. Default: never adds an
  install step; maybe allowed in CI.
