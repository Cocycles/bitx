# Python, Java and Rust components

A bitx workspace can hold Python projects, Java (and Kotlin) modules and Rust crates next to npm packages. Each is a
component built by its language's own tools — pip or uv, Maven or Gradle, cargo — with nothing extra to install.

> **Alpha.** Components in these languages need bitx: the classic `bit` CLI doesn't support them (JavaScript
> components work with both). They export to bit.cloud once their env is on its scope (`cocycles.envs`); until then
> they're built and versioned locally. bit.cloud's CI doesn't build them yet: build them before the export with
> `bitx tag --build` (`bitx snap --build` on a lane), which stores each version's artifact and test results.

## Enable the languages

`bitx init` enables them in a new workspace (`workspace.jsonc`):

```jsonc
"teambit.workspace/workspace": {
  "languages": ["python", "java"]
}
```

An existing workspace takes no Python or Java components until you add this line, so upgrading bitx never turns a
folder with a `pyproject.toml` or `pom.xml` into a component. Rust crates are always taken.

## What a component is

A component is a package folder, found from the workspace's own manifests:

| Language | Components | Found from |
|---|---|---|
| Python | a folder whose `pyproject.toml` declares a project (`[project]` or `[tool.poetry]`) | a uv workspace's `[tool.uv.workspace] members` (and `exclude`); a single-project repo's root; with neither, every project git tracks (no `uv.lock` needed), but those under test, fixture or template folders |
| Java, Kotlin | a folder with its own `pom.xml` or `build.gradle(.kts)`, or a project the Gradle settings include (even one the root build file configures, with no build file of its own) | Maven `<modules>` (through nested parents); Gradle `include`s in `settings.gradle(.kts)`, with their renames and `projectDir`s - not those inside an `if`/`else`; a single-module repo's root. The root pom or Gradle root (with `.mvn`, the settings, shared build logic) is a component of its own, the build's root, tagged when its own files change (nothing of its own to build); an intermediate Maven parent (`<packaging>pom</packaging>`) belongs to it |
| Rust | a folder whose `Cargo.toml` has `[package]` | the root `Cargo.toml`'s `[workspace] members` (and `exclude`); a single-crate repo's root |

A folder with a `package.json` is an npm package, whatever else it has. Globs in `workspace.jsonc`
(`"components": ["libs/*"]`) add components in any of these languages.

### Names, scopes and kinds

A component is named after what it's published as: a crate by its crate name, a Python project by its project name
(normalized as PyPI does: `Pydantic_AI.slim` → `pydantic-ai-slim`), a Maven module by its artifactId, a Gradle project
by its `archivesName`, else its project path after the settings' renames (`connect/json`). When two would get the same
name (a root Python project and a crate both called `ruff`), the one in a folder takes its path (`crates/ruff`). Ids a
workspace's `bit.lock` already records stay as they are. `bitx init` takes the default scope from the git remote
(`github.com/apache/kafka` → `apache.kafka`); without one it's `my-scope`, a placeholder to change before exporting
(`bitx scope set`). Set a name in the manifest:

| Language | Where | Example |
|---|---|---|
| Python | `[tool.bit]` in `pyproject.toml` | `name = "finance/money"`, `scope = "acme.billing"`, `kind = "service"` |
| Maven | `<properties>` in `pom.xml` | `<bit.name>finance/money</bit.name>`, `<bit.kind>service</bit.kind>` |
| Gradle | `gradle.properties` in the module | `bit.name=finance/money`, `bit.kind=service` |
| Rust | `[package.metadata.bit]` in `Cargo.toml` | `name = "finance/money"`, `kind = "service"` |

Without a declared kind, `bitx status` reads one from the manifest: a web framework (FastAPI, Django, Flask, Spring
Boot, Quarkus, Micronaut, Ktor, axum…) or a war makes a service; scripts, an executable jar or the `application`
plugin, or a binary-only crate make an app; anything else others import is a library.

## The commands

| Command | Python | Java, Kotlin | Rust |
|---|---|---|---|
| `bitx status` | kind, version, dependents, issues | same | same |
| `bitx install` | every project, editable, into the workspace's `.venv`, with its `dev`, `test` and `tests` dependency groups and extras: `uv sync` in a uv workspace, else `uv pip`, else pip | dependencies fetched by the build (`dependency:go-offline`, each module's `dependencies`) | `cargo fetch` |
| `bitx compile` | byte-compiles the sources (bytecode outside them); a syntax error fails its own project | `mvn compile` / `gradle classes`; a failure lands on the module whose file it names | `cargo build` |
| `bitx test` | pytest from `.venv` (`test_*.py`, `*_test.py`) | `mvn test` / `gradle test` | `cargo test` for crates with tests |
| `bitx tag` | the new version written into `pyproject.toml`, and the `==` / `~=` / Poetry `^` pins other projects have on it | into `pom.xml` / `build.gradle(.kts)` / `gradle.properties`, and literal `<version>` pins between modules | into `Cargo.toml`, and the requirements other crates have on it |
| `bitx build` | the project's wheel (none for a uv workspace root with `package = false`) | the module's jar | one `cargo build --workspace`, then each crate's `.crate` |
| `bitx impact` | who uses a changed project, transitively | same | same |

Java commands use the repo's own `./mvnw` / `./gradlew` when it has one, else `mvn` / `gradle` on `PATH`. Installs are
skipped while the manifests don't change; `bitx install --force` runs them anyway.

### Versions from the API

`bitx tag` reads each component's public API and bumps by what changed: a function, class or method removed (or a
required parameter added) is breaking, one added is a feature. Python's API is read with Python's own parser (nothing
is imported or run); Java's and Kotlin's from their sources; Rust's from its sources. A parameter with a default
value is optional, so adding one is a feature. An interface's (a Protocol's, an ABC's) abstract members are required
of implementers; adding one is breaking.

### Dependencies between components

They come from the manifests: a Python requirement naming another workspace project (and what `uv.lock` lists for
it, where a build hook computes the dependencies), a Maven `<dependency>` on another module's artifactId (not a
plugin's), Gradle's `project(":libs:money")` or `projects.libs.money` in a `dependencies` block, a crate's path
dependency (also through the workspace's own table with `workspace = true`, and the root's `[patch]` paths, each
applying as cargo applies it: `[patch.crates-io]` to crates.io dependencies).
`bitx status` lists dependents, `bitx impact` and `bitx graph` follow them, and a tag takes the dependents of what
changed along.

A cycle is a blocking `CircularDependencies` issue unless one of its edges is optional: a dev or test dependency
(Cargo's `[dev-dependencies]`, Maven's test scope, Gradle's `test…` configurations and test source sets, Python's
dependency groups) or a Python extra - the build tools allow those.

An import of another workspace component that the manifest doesn't declare is the `UndeclaredDependencies` issue
(`file -> import (component)`): it works in the workspace and breaks wherever the component is installed on its own.
Like a missing npm package, it blocks `snap` and `tag` until the manifest declares it. A component a declared
dependency brings along (transitively) is fine; a Java import resolves by class, so a package split across modules
goes to the module that has the class, and a class no module has (generated) isn't pinned on one. Imports in
docstrings don't count, and a Gradle project depending on a published release of the build's own group (an upgrade
test) imports that release.

### Files a component never includes

A Python project's `.venv`, `__pycache__`, `*.egg-info`, tool caches and `build/` / `dist/`; a Java module's
`target/`, `build/` and `.gradle/` at its root — whatever its `.gitignore` says. Nor an npm project inside one (a
bundled web UI with its own `package.json`); a component's own JS files aren't read for npm imports.

A Python project's entry is where its build backend keeps its code: hatch's wheel `packages`, maturin's
`python-source`, setuptools' `package-dir` / `packages.find.where`, Poetry's `packages`, else `src/` or the project
folder; a project with no code of its own (a uv workspace's root) is its `pyproject.toml`.

## Not yet

- Versions a build plugin sets (Gradle convention plugins), or one that isn't semver (`2.593-SNAPSHOT`) or PEP 440
  bitx can say in semver (an epoch, a four-part release): the first tag starts from 0.0.1 and says so.
- A repo whose build checks license headers on every file (Apache RAT) flags bitx's `workspace.jsonc` and `bit.lock`:
  exclude them in its configuration.
- Imports of installed third-party packages a Python project doesn't declare aren't reported.
- Publishing Python and Java packages (PyPI, Maven Central).
- Go.
