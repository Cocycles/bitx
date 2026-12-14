# Python, Java, Go and Rust components

A bitx workspace can hold Python projects, Java (and Kotlin) modules, Go modules and Rust crates next to npm packages.
Each is a component built by its language's own tools — pip or uv, Maven or Gradle, the go command, cargo — with
nothing extra to install.

> **Alpha.** Not exported to bit.cloud yet: components in these languages are built and versioned locally, and
> `bitx sign` builds them, but recording their env and the files a build needs from the repo is still in progress.

## Enable the languages

`bitx init` enables them in a new workspace (`workspace.jsonc`):

```jsonc
"teambit.workspace/workspace": {
  "languages": ["python", "java", "go"]
}
```

An existing workspace takes no Python, Java or Go components until you add them to this line, so upgrading bitx never
turns a folder with a `pyproject.toml`, `pom.xml` or `go.mod` into a component. Rust crates are always taken.

## What a component is

A component is a package folder, found from the workspace's own manifests:

| Language | Components | Found from |
|---|---|---|
| Python | a folder whose `pyproject.toml` declares a project (`[project]` or `[tool.poetry]`) | a uv workspace's `[tool.uv.workspace] members` (and `exclude`); a single-project repo's root |
| Java, Kotlin | a folder with its own `pom.xml` or `build.gradle(.kts)`, or a project the Gradle settings include (even one the root build file configures, with no build file of its own) | Maven `<modules>` (through nested parents); Gradle `include`s in `settings.gradle(.kts)`, with their renames and `projectDir`s - not those inside an `if`/`else`; a single-module repo's root. A Maven parent (`<packaging>pom</packaging>`) is the workspace, not a component |
| Go | a folder with a `go.mod` | the `go.work`'s `use`s; without one, the root's module and every module nested in the repository (not under `vendor`, `testdata` or a `.` / `_` folder, as the go command skips them) |
| Rust | a folder whose `Cargo.toml` has `[package]` | the root `Cargo.toml`'s `[workspace] members` (and `exclude`); a single-crate repo's root |

A folder with a `package.json` is an npm package, whatever else it has. Globs in `workspace.jsonc`
(`"components": ["libs/*"]`) add components in any of these languages.

### Names, scopes and kinds

A component is named after what it's published as: a crate by its crate name, a Python project by its project name
(normalized as PyPI does: `Pydantic_AI.slim` → `pydantic-ai-slim`), a Maven module by its artifactId, a Gradle project
by its `archivesName`, else its project path after the settings' renames (`connect/json`), a Go module by its module
path after the root module's (`github.com/acme/shop/libs/money` → `libs/money`), else its last element, without a
major-version suffix (`/v2`). When two would get the same
name (a root Python project and a crate both called `ruff`), the one in a folder takes its path (`crates/ruff`). Ids a
workspace's `bit.lock` already records stay as they are. `bitx init` takes the default scope from the git remote
(`github.com/apache/kafka` → `apache.kafka`); without one it's `my-scope`, a placeholder to change before exporting
(`bitx scope set`). Set a name in the manifest:

| Language | Where | Example |
|---|---|---|
| Python | `[tool.bit]` in `pyproject.toml` | `name = "finance/money"`, `scope = "acme.billing"`, `kind = "service"` |
| Maven | `<properties>` in `pom.xml` | `<bit.name>finance/money</bit.name>`, `<bit.kind>service</bit.kind>` |
| Gradle | `gradle.properties` in the module | `bit.name=finance/money`, `bit.kind=service` |
| Go | `//` comments in `go.mod` (the go command keeps them) | `// bit.name = finance/money`, `// bit.kind = service` |
| Rust | `[package.metadata.bit]` in `Cargo.toml` | `name = "finance/money"`, `kind = "service"` |

Without a declared kind, `bitx status` reads one from the manifest: a web framework (FastAPI, Django, Flask, Spring
Boot, Quarkus, Micronaut, Ktor, axum…) or a war makes a service; scripts, an executable jar or the `application`
plugin, a binary-only crate or a Go `main` package make an app (a `main` package with a server framework - gin, echo,
chi, gRPC… - or `ListenAndServe` a service); anything else others import is a library.

## The commands

| Command | Python | Java, Kotlin | Go | Rust |
|---|---|---|---|---|
| `bitx status` | kind, version, dependents, issues | same | same | same |
| `bitx install` | every project, editable, into the workspace's `.venv`, with its `dev` dependency group and `dev`/`test` extras: `uv sync` in a uv workspace, else `uv pip`, else pip | dependencies fetched by the build (`dependency:go-offline`, each module's `dependencies`) | what each module's packages and tests import, into Go's module cache (`go list -deps -test ./...`: a require the `go.work` resolves isn't fetched) | `cargo fetch` |
| `bitx compile` | byte-compiles the sources (bytecode outside them); a syntax error fails its own project | `mvn compile` / `gradle classes`; a failure lands on the module whose file it names | `go build ./...` in each module | `cargo build` |
| `bitx test` | pytest from `.venv` (`test_*.py`, `*_test.py`) | `mvn test` / `gradle test` | `go test ./...` in each module with `_test.go` files | `cargo test` for crates with tests |
| `bitx tag` | the new version written into `pyproject.toml`, and the `==` / `~=` / Poetry `^` pins other projects have on it | into `pom.xml` / `build.gradle(.kts)` / `gradle.properties`, and literal `<version>` pins between modules | nothing in `go.mod` (a Go version is a git tag); the `require`s other modules have on it, where a `replace` or the `go.work` resolves them | into `Cargo.toml`, and the requirements other crates have on it |
| `bitx build` | the project's wheel | the module's jar | `go build` with only the workspace modules it requires (a `go.work` of its own); its commands' binaries | each crate built on its own |
| `bitx impact` | who uses a changed project, transitively | same | same | same |

A Go module's version is its release's git tag, as Go resolves it: `v1.2.0` for the repository's root module,
`libs/money/v1.2.0` for one in `libs/money` (of its major version: `/v2` modules take `v2.x` tags). `bitx tag` doesn't
create git tags; it says which modules have none yet, and a v2+ bump that needs the module path's `/vN` suffix.

Java commands use the repo's own `./mvnw` / `./gradlew` when it has one, else `mvn` / `gradle` on `PATH`. Installs are
skipped while the manifests don't change; `bitx install --force` runs them anyway.

### Versions from the API

`bitx tag` reads each component's public API and bumps by what changed: a function, class or method removed (or a
required parameter added) is breaking, one added is a feature. Python's API is read with Python's own parser (nothing
is imported or run); Java's and Kotlin's from their sources; Go's with Go's own parser (`go/parser`: every importable
package's exported names, `fx/Rate` for package `fx` - not `internal/` or `main` packages); Rust's from its sources. A parameter with a default
value is optional, so adding one is a feature. An interface's (a Protocol's, an ABC's) abstract members are required
of implementers; adding one is breaking. A Go interface any type can satisfy gets the same verdict; one with an
unexported method (only its package implements it) doesn't. A field added to a Go struct is a feature.

### Dependencies between components

They come from the manifests: a Python requirement naming another workspace project (and what `uv.lock` lists for
it, where a build hook computes the dependencies), a Maven `<dependency>` on another module's artifactId (not a
plugin's), Gradle's `project(":libs:money")` or `projects.libs.money` in a `dependencies` block, a Go `require` of
another module's path (or a `replace` pointing at its folder), a crate's path
dependency (also through the workspace's own table with `workspace = true`, and the root's `[patch]` paths).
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
test) imports that release. A Go module the `go.work` builds with another without requiring it is the typical case:
`go build` passes in the repository, `go get` of the module alone doesn't.

### Files a component never includes

A Python project's `.venv`, `__pycache__`, `*.egg-info`, tool caches and `build/` / `dist/`; a Java module's
`target/`, `build/` and `.gradle/` at its root; a Go module's `vendor/` — whatever its `.gitignore` says. Nor an npm project inside one (a
bundled web UI with its own `package.json`); a component's own JS files aren't read for npm imports.

A Python project's entry is where its build backend keeps its code: hatch's wheel `packages`, maturin's
`python-source`, setuptools' `package-dir` / `packages.find.where`, Poetry's `packages`, else `src/` or the project
folder; a project with no code of its own (a uv workspace's root) is its `pyproject.toml`.

## Not yet

- Recording a component's own env and its workspace dependencies on its versions (they record the default `node`
  env today; the dependency graph is recorded).
- Versions a build plugin sets (Gradle convention plugins), a VCS-derived version (hatch-vcs, setuptools-scm) or one
  that isn't semver (`2.593-SNAPSHOT`): the first tag starts from 0.0.1 and says so.
- A repo whose build checks license headers on every file (Apache RAT) flags bitx's `workspace.jsonc` and `bit.lock`:
  exclude them in its configuration.
- Building a Java module or a crate that takes settings from the repo (a parent POM, workspace inheritance) in
  `bitx sign`, where there's no repo: see the [env design](env-api.md#packages-the-workspace-and-isolated-builds).
- Imports of installed third-party packages a Python project doesn't declare aren't reported.
- Publishing Python and Java packages (PyPI, Maven Central), and Go module zips for a module proxy.
- Recording a Go module's dependency graph from `go.sum`.
