# cocycles.envs/java

bitx's built-in Java and Kotlin support. It makes the Maven and Gradle modules in your repository components that
bitx versions, tests, builds and exports, using your repository's own build: its Maven or Gradle (the wrapper first,
`./mvnw` or `./gradlew`), the linters that build applies, and a jar. There's nothing to install for the env: it runs
from the bitx binary. You need a JDK, plus Maven or Gradle on your `PATH` if the repository has no wrapper.

## What a component is

A component is a module with its own `pom.xml` or `build.gradle(.kts)`, found from your build:

- **Maven**: the modules a parent's `<modules>` lists, through nested parents. The root parent pom is a component of
  its own, the build's root: the root pom, `.mvn`, the settings and the shared files the modules build with. It's
  tagged when its own files change, not with every module, and has nothing of its own to build. An intermediate
  parent (`<packaging>pom</packaging>`) belongs to the root.
- **Gradle**: the projects `settings.gradle(.kts)` includes, with their renames and `projectDir`s, including a
  project that the root build file configures with no build file of its own. The root (its settings, root build
  file and the shared build logic) is the build's root component, as with Maven.
- **A single module**: the repository root is the component.

A Maven module is named after its artifactId, a Gradle project after its `archivesName`, else its project path
(`connect/json`). Dependencies between components come from the build files: a Maven `<dependency>` on another
module's artifactId, Gradle's `project(":libs:money")` or `projects.libs.money` in a `dependencies` block. Test-scope
dependencies count as optional, so a cycle through them is allowed, as the build tools allow it.

## Getting started

In an existing repository:

```sh
bitx init         # finds the modules, one component each
bitx install      # fetches their dependencies through the build
bitx build        # builds each module's jar on its own
bitx test         # runs mvn test or gradle test
bitx tag --build  # new versions, written into the build files, each built and tested
bitx export       # sends them to bit.cloud
```

bit.cloud's CI doesn't build Java components yet, so build them yourself before the export: `bitx tag --build` runs
each component's build and stores its jar and test results in the new version. bit.cloud building and testing them
is coming.

`bitx init` takes the default scope from the git remote (`github.com/apache/kafka` → `apache.kafka`). Without one it's
`my-scope`: change it with `bitx scope set <owner.scope>` before you export. Exporting needs `bitx login` once.

To work on a lane, run `bitx lane create <name>`, then `bitx snap --build` and `bitx export`.

An existing bitx workspace takes no Java components until `workspace.jsonc` lists the language, so upgrading bitx
never turns a stray `pom.xml` into a component. `bitx init` writes this in a new workspace:

```jsonc
"teambit.workspace/workspace": {
  "languages": ["python", "java"]
}
```

`bitx import` of a Java component and `bitx create` from a Java template add the language to the list for you.

## What each task runs

Every task runs through the build tool: the repository's wrapper when it has one, else `mvn` or `gradle`.

| Task | What runs |
|---|---|
| Install | The modules' dependencies, fetched into the build tool's cache: Maven's `dependency:go-offline`, Gradle's `dependencies` for each module. Skipped while the build files don't change (`bitx install --force` runs it anyway). |
| Compile | `mvn compile` or `gradle classes`. A failure lands on the module whose file it names. |
| Test | `mvn test` (the modules a module depends on built first) or `gradle test`. Test classes follow Surefire's and Gradle's defaults (`*Test.java`, `*Tests.java`, `Test*.java`, `*TestCase.java`, `*Test.kt`, `*Tests.kt` under `src/test`). |
| Lint | `bitx lint` runs what the module's build applies: Maven's checkstyle plugin, or Gradle's checkstyle, ktlint or detekt plugin. A module whose build applies none isn't linted, and bitx says so. Lint isn't part of a build. |
| Package | The module's jar, from the build tool's `package` or `jar`, carrying the component's version. |
| API reference | The public types of the Java sources and the declarations of the Kotlin sources, read from source without a build. It's the component's API Reference page. |
| Versioning | `bitx tag` bumps by what changed in the API: removing a public member (or adding a required parameter) is breaking, adding one is a feature. The version is written into `pom.xml`, `build.gradle(.kts)` or `gradle.properties`, along with the literal `<version>` pins between modules. |
| Overview | The module's `README.md`, rendered as the component's Overview page. A pom's `<description>` or a Gradle build's `description` becomes the component's description. |
| Test results | Surefire's or Gradle's JUnit reports, recorded with each version for the component's Tests tab. |

## Configuration

The tools read your build's own config: its plugins, profiles and wrapper. For bitx, add these keys to a module's
`<properties>` in `pom.xml`, or to its `gradle.properties`:

| Key | What it does |
|---|---|
| `bit.name`, `bit.scope` | The component's name and scope, instead of the artifactId or project name and the workspace's default scope |
| `bit.kind` | `library`, `app` or `service`, instead of what bitx reads from the build |
| `bit.test` = `false` | Leaves the module's tests to your own CI: it's built and versioned, but its tests don't run |

For example, `<bit.name>finance/money</bit.name>` in a pom, or `bit.name=finance/money` in `gradle.properties`.

Environment variables:

| Variable | Default | What it does |
|---|---|---|
| `BITX_BUILD_TOOL_TIMEOUT` | 60 minutes | How long one run of Maven or Gradle may take: minutes, or with a unit (`90s`, `10m`). `0` waits forever. |
| `BITX_API_SCHEMA_MAX_MB` | 16 | The API reference's size cap. Past it, members are left out, with a warning. |

## Versions

Each module's version records the env version it was built with (`cocycles.envs/java@1.0.0`); the build's root
component records `teambit.harmony/empty-env`, as it has nothing to build. A new component gets the version your bitx
ships. Once versioned, a component keeps the env version it recorded, so upgrading bitx never marks it as modified.
bitx builds with the env it ships, whatever version is recorded; today there's one env version, `1.0.0`. A version
recorded with a newer env than your bitx has is reported, with a hint to upgrade bitx.

To move components to the env version your bitx ships:

```sh
bitx env update cocycles.envs/java                  # every component on the env
bitx env set "connect/**" cocycles.envs/java@1.0.0  # the components a pattern matches
```

A pattern matches component ids (`<scope>/<name>`, or the name alone), not folders: `"connect/**"` takes the Gradle
projects named `connect/…`, and a list of names (`"clients, streams"`) just those. `"<scope>/**"` matches the build's
root component too, and moves it onto the Java env; name the modules instead.

`bitx env list` shows the env versions your components use.

## Known limits in this beta

- Java and Kotlin components need bitx: the classic `bit` CLI doesn't support them.
- A version a build plugin sets (Gradle convention plugins), or one that isn't semver (`2.593-SNAPSHOT`), isn't
  read: the first tag starts from 0.0.1, and says so.
- A version the root Gradle build sets for every project (`allprojects { version = "…" }`) is read, but a tag
  doesn't rewrite it, and says so.
- A Maven module that takes its `<version>` from its parent isn't rewritten by a tag: it keeps the parent's, and the
  tag says so. Give it a `<version>` of its own to version it apart. A parent pom's version moves only when every
  module taking it moves to that same version.
- A version in the root `gradle.properties`, shared by the modules, is rewritten only when every module sharing it is
  tagged to the same version; otherwise it stays, and the tag says so.
- Gradle `include`s inside an `if`/`else` aren't read.
- A build that checks license headers on every file (Apache RAT) flags bitx's `workspace.jsonc` and `bit.lock`:
  exclude them in its configuration.
- bitx doesn't publish to Maven Central.
- What Bit Cloud's API Reference has no place for yet, such as annotations, is recorded but not shown.

## Learn more

The full guide to Python, Java and Rust components:
[docs/languages.md](https://github.com/Cocycles/bitx/blob/main/docs/languages.md).

## Maintainers

This env is released from the [bitx repository](https://github.com/Cocycles/bitx) (`crates/envs/java`): tagged at
its crate version and exported to `cocycles.envs`. The bitx binary built from the same commit records that version.
