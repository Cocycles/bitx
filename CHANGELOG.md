# Changelog

All notable changes to bitx. Versions follow [semver](https://semver.org); while bitx is in alpha, any release may
change commands or output. Every release has a section here before it's published: the release workflow refuses a
version this file doesn't describe, and the section becomes the GitHub release's notes.

## [Unreleased]

### Added

- In a Bit Cloud cloud workspace (`_WORKSPACE_ID` set), bitx tells Bit Cloud when the workspace changed, as legacy
  Bit's `@teambit/workspaces.workspace-events` plugin did: Bit Cloud's lane badge, component list and status no longer
  stay stale after `lane create`, `snap`, `export`, `switch` and the like. A command that changed `.bitmap`,
  `workspace.jsonc`, `bit.lock` or its last export sends one `POST <BIT_CLOUD_API>/cloud-workspaces/api/on-change`
  when it ends; read-only commands send nothing. `bitx watch`, `start` and `run -w` send one after component changes
  stop for 5 s. The bit.cloud token goes only to bit.cloud's API (`https://*.bit.cloud`) or a loopback one. The
  command's output and exit code never change: a failure is logged only, and the command's end waits for it 2 s at
  most. Outside a cloud workspace nothing is sent.
- `_merge-lane <lane> --allow-deps-only-behind` (or `BITX_MERGE_ALLOW_DEPS_ONLY_BEHIND=1`, which a capsule can set
  whatever `bit` its image runs): a lane merged into main is no longer refused for components main moved past with
  dependency-version bumps only, as another lane's merge leaves its dependents. Main's net change since the snap a
  component shares with the lane is checked: when it's only versions - of component dependencies (peers included),
  packages, the dependency-resolver policy and `deps set` overrides, each a semver version or range to another
  (anything that doesn't parse as one - an alias, URL, `file:`, `git+`, `workspace:`, a dist-tag - is a real
  change) - the component gets a merge snap on main:
  the lane's files, config and aspects, the versions (with their ranges) main bumped that the lane didn't, parents
  main's head and the lane's (squashed onto their common snap unless `--no-squash`). Components the merge moves that
  depend on it, also through a peer, are snapped along. A file, an aspect or env version, other config or data changed
  on main still refuses the merge, now saying which component and what changed, and so does a dependency both sides
  changed to different versions or ranges (to the same one, it's merged). `mergedNow` lists such a component at its
  lane head, as any component merged into main, and `snappedIds` its merge snap (a tag after the merge takes its
  version from there). The merge snap drops an npm dependency graph (`2.0`, legacy's `1.0`: a scope snap has none);
  a bitx one (`bitx/…`: a crate's Cargo.toml is in it) can't be rebuilt in a scope, so it, or a component to snap
  along with one, refuses the merge - and so does a core env component's graph that can't be read. `--build` builds the merge snaps (with `--json` too for a merge into main under this flag;
  Bit's `--json` drops `--build`); a failed build fails the merge with nothing saved or exported. Without the flag
  nothing changes.
- `_merge-lane --json`: the job's log (stdout and stderr joined) is only the JSON document, as legacy's: whatever the
  merge and the processes it runs print (a build's tasks, progress, warnings) goes to the process's own
  `~/.bitx/logs/merge-lane-output-<pid>.log` (else the temp dir's, else nowhere), removed on success; the logs dir
  keeps the last 20 failures'. A failure (exit code 1, a panic too) puts stderr back on the way out for
  `bitx _merge-lane failed: <error>` and the output's last 50 lines.
- `env update [env-id] [pattern]`: moves the components using an env to a version of it - the one given
  (`env@1.2.3`), else its latest on the remote. Without an env, every env the components use moves to its latest; the
  pattern defaults to all components. As in Bit, the new version goes to each component's own config (.bitmap or
  component.json), also when variants set its env, and the env is always written with its version. The version is
  fetched with its files, so status and build work right after. Core envs are skipped without an env; bitx's own,
  named (`env update cocycles.envs/python`), move to the version given, else this bitx's, as `env set` records it.
- `bitx impact --fail-on breaking|review|never` exits 1 when the report reaches the level: `breaking` on a breaking
  API change or a consumer (`--repo`, `--package`) that breaks; `review` also on a change or consumer to review, a
  consumer TypeScript checked none of (`not-checked`), or one that couldn't be read (`unknown`). An API that couldn't
  be worked out fails either, as in `bitx ci`. The default is `never`: the exit stays 0 for existing callers. The
  report is unchanged, with one final line on failure (`failing: 2 breaking (--fail-on breaking)`), on stderr after
  `--json` or `--markdown` so stdout stays the document. `bitx ci`'s check run reads `--impact-repo` consumers the
  same way: under `--fail-on review` a not-checked or unknown consumer fails the check, and a consumer that breaks
  fails it under `breaking`.
- A Python, Java or Rust component's Overview on Bit Cloud shows its README as docs: `tag --build` and `sign` write
  it as the component's preview, one static page rendered at build time (GitHub-flavored Markdown, highlighted code,
  images from the component's files inlined, a README's image sizes and alignment kept as GitHub shows them),
  styled like a JS component's docs (Bit's font and inset, Bit Cloud's light and dark themes), with no script from
  the README. A component without a README gets a page saying so.
- Python, Java and Rust components get Bit Cloud's API Reference: `tag --build` and `sign` record their API schema
  (`artifacts/schema.json`, legacy's ExtractSchema artifact) from the language's own API reader - functions with their
  parameters and defaults, classes, structs and records with their members, interfaces, Protocols and traits, enums,
  constants, type aliases, doc comments - with the language's own signatures. What the schema has no node for (a
  Rust variant's fields, trait impls, macros, decorators, annotations) is kept in fields Bit Cloud ignores today
  (`docs/api-reference-languages.md`). Beside it, bitx's own API model (`artifacts/api.json`, task ExtractApi), for
  JavaScript and TypeScript builds too. Both are compact and capped (`BITX_API_SCHEMA_MAX_MB`, default 16): past it,
  members are left out with a warning. A reader that fails or times out (`BITX_PYTHON_API_TIMEOUT`, default 60 s) is a
  warning, never a failed build. In a build, each component's Python API read has its own time limit: one that
  runs past it no longer skips the reads of the components after it.
- A build of Python, Java/Kotlin and Rust components (`sign`, as Ripple runs it) records each component's test results
  as Bit records them - the tester's builder data and a `junit` artifact - so the component's Tests tab on Bit Cloud
  and in `bitx start` lists its tests, file by file, with their failures. Read from each language's own tools: pytest's
  JUnit report (where the repository's pytest options write one, if they do), Maven Surefire's and Gradle's reports, and `cargo test`'s output (no durations there). A repository's
  own test command records only whether it passed.
- Python, Java/Kotlin and Rust components show their env's badge on Bit Cloud after a plain tag and export: a
  version records its core env as Bit records an env's descriptor (type, id, name, icon, description), refreshed on
  every tag. Their manifest's description and keywords (pyproject `description`/`keywords`, Cargo's, a pom's
  `<description>`, a Gradle build's `description`) become the component's description and labels, unless the
  README's frontmatter sets them; without a README the manifest is the doc. The workspace UI's env badge falls back
  to the core env's icon for versions tagged before.

### Changed

- The builds bitx runs natively - `sign`'s, the crates, Python projects and Java modules of `ci pr/merge --build` and
  `snap/tag --build`, a snap or tag's build for a `file://` scope - show their tasks' output (the env's tester, the
  TypeScript compiler's and the preview bundler's warnings, the linter's report of warnings, schema warnings) as it's
  printed, the way the build through Bit's runtime already shows its tasks': in CI and other redirected output, with
  `--log` or `BITX_BUILD_OUTPUT=all`. Each task's output is under legacy's task line
  (`[Tester: JestTest] testing components`, a collapsible group in CI) with its result after it (`✔ [Tester: JestTest]
  Completed successfully in 1.2s`), and a crate's, Python project's or Java module's build tasks get the same lines.
  A failed task's output isn't printed again with the failure. The native tasks' output now goes to
  `~/.bitx/logs/build-output.log` too, the same log as the runtime build's (a sign that builds both ways keeps both).
  In a terminal without `--log` nothing changes.
- The line `bitx install` (or a first build, test or lint) shows while it sets up Bit's runtime says
  `setting up Bit's runtime (first time only)`, without a size: most of it is linked from bitx's package store rather
  than downloaded, and it happens once per machine. The docs still give its size on disk (~1 GB).
- `rename --preserve --path <dir>` moves a new component's directory while keeping its file names and identifiers;
  `--path` used to be ignored with `--preserve`, so keeping the files meant a separate `move`. `--preserve` alone
  still keeps the directory, as in Bit. `rename --dry-run` (new) lists every file it would rename and the directory
  the component would move to, and changes nothing. A rename that moves the directory says so (`moved a → b`).

### Fixed

- `_merge-lane` merge snaps (main into a lane): a package that's both a dev dependency and a peer keeps a
  dependency-resolver entry of each, each its own version; both were rewritten from the first.
- Java (Maven) builds on Windows: compile, test, jar, `bitx run` and `bitx lint` select a module by its pom's
  `groupId:artifactId`, not its path. Maven there expands a short folder name (`RUNNER~1`) in its modules' paths but
  not in the folder it reads a path selector from, so a workspace under one failed with "Could not find the selected
  project in the reactor".
- When an install bitx runs for itself (Bit's runtime, the core templates, the default preview) stops on packages
  it couldn't fetch, the error counts the ones the registry rate-limited (HTTP 429) apart from the ones it didn't
  answer: `(2 rate-limited (HTTP 429), 1 not answered, or answered with an error)`, and when every one was
  rate-limited it says the registry is rate-limiting this machine. Before, a 429 was counted as not answered.
- `rename` no longer overwrites files. Renaming a component after a name one of its files already has
  (`card` → `tile` with a `tile.tsx` next to `card.tsx`) replaced that file; two files renamed onto one name kept
  one of them; and `--path` inside the component's own directory deleted the component's files with the old
  directory. The rename is now refused before anything changes, listing each collision
  (`card.tsx → tile.tsx (tile.tsx already exists)`): a file renamed onto another file of the
  component, onto an untracked file, or onto a name another file gets too (also differing only in case), and a
  destination that is a file, a non-empty directory, inside another component or inside the component itself -
  compared on the file system, so another case on a case-insensitive file system or a path through a symlink is
  caught too. An empty destination directory is accepted, as in Bit, and so is a deleted component's directory (a
  tracked component's missing directory is still its own). `scope rename` checks every component, and the components against one another, before renaming any (one
  going inside where another goes, as `{scope}/{name}` lays out namespaces, still works). A move still removes the
  old directory with what's left in it, as in Bit: `--dry-run` lists the untracked files that would go with it, and
  the rename says how many did. An exported component's rename no longer deletes a component nested in the
  original's directory, and the directories its files leave empty are removed (never one still holding anything).
- `status` names every issue: a warning whose type had no short name (a relative import of a directory,
  `ImportFromDirectory`) showed as just `issue`. It now reads `relative import from a directory: bar.ts -> .`, and
  every warning in `status --warnings` (and `--classic`, and `ci`'s strict verification) shows its detail - the
  files and imports, the pinned or deprecated dependencies - as blocking issues already did. An issue type without a
  short name falls back to its description, never a bare `issue`. `status --json` gives DeprecatedDependencies' data
  as the deprecated dependencies and a soft MissingPackagesDependenciesOnFs' as the missing packages per file, as
  Bit does, instead of `true`.
- `import` adds the imported Python projects' test tooling to a uv workspace root's `[dependency-groups]` as TOML
  reads the file. Before, a `#` inside a string in a group's last item (a URL's `#egg=` fragment) was taken for a
  comment, an item in another group that starts like the group's name (`"dev==1.0"`) was taken for the group's key,
  and a CRLF file got LF-only lines. Each edit is now checked against the whole document; one that would read as
  anything but the groups added isn't made, and `import` says what to add instead.

- `lane merge-abort` now puts back the Versions the merge squashed. A merge into main rewrites the lane head's
  Version in place (its parents, `squashed`, and a `modified` entry), and the abort left that rewrite behind: a
  second merge then recorded the first squash's parents as the lane's history, and the lane's export could send the
  squashed copy. The merge now keeps a copy of every object it rewrites, and the abort restores them: the squashed
  Version and its VersionHistory, and the lane's history, which loses the merge's "merge from" entry. A history the
  merge created (one the scope didn't have before) is deleted.
- A crate's version records the crates of its workspace it depends on as component dependencies, as Python
  projects' and Java modules' versions do: a path dependency (directly, through `workspace = true` or a `[patch]`
  path) on another crate tracked as a component is recorded at the version the same tag gives it, a
  dev-dependency as a dev dependency; registry crates stay packages in its dependency graph. A crate's tag moves the
  crates depending on it to its new version, Bit Cloud shows the dependency graph, and importing a crate brings the
  crates it depends on at their exported versions. Versions recorded none before (`dependencies: []`); a crate's
  version now says it recorded them (`manifestDependencies` in its dependency-resolver data). A crate whose version
  doesn't say so isn't marked modified by the new recording alone while its files are the ones it recorded; its next
  tag records them, also an auto-tag its dependency's tag takes it along in. A `[patch]` path redirect counts only
  for the dependencies from the source it patches, as in Cargo: `[patch.crates-io]` for crates.io dependencies (not
  git, path or other registries' ones), `[patch."<git url>"]` for dependencies from that repository (URLs compared as
  Cargo does: without a trailing `/` or `.git`, and case-insensitively only on github.com), a renamed entry (`util-fork
  = { package = "util", path = … }`) for the crate its `package` names. Importing a crate whose repository patched its
  dependency onto a crate of the workspace (Tokio's `[patch.crates-io]`, or a git repository's) writes that patch to
  the importing workspace's root Cargo.toml, pointed at the dependency's folder there - added as text, the file's
  comments and order kept, or left to you with a note when it can't be: Cargo builds it with the imported crate, as
  its repository did, rather than crates.io's, and status reads it as recorded.
- Importing a crate whose version has no dependency graph (cargo couldn't resolve its workspace at the tag: offline,
  an unreachable git dependency, a timeout) brings along the crates it depends on, from the component dependencies its
  version records, placed where its path dependencies have them, and what those need in turn (from their own graph,
  else their recorded dependencies). Before, only the crate came: status showed a dependency update on every run,
  importing it again was refused for local changes, and Cargo failed on the missing path. A recorded dependency that
  can't be fetched (a lane's snap, a version never exported) is named in a note, and the rest is imported. A tag in a
  Cargo workspace without a Cargo.lock now warns when cargo can't resolve one, naming the crates tagged and with
  cargo's error, as it does when a committed lock can't be brought up to date.
- The `[patch]` an import adds to the root Cargo.toml uses the file's line endings (a CRLF file stays CRLF), and a
  `[patch.…]` line inside a multi-line string is no longer taken for the table's header.
- `import` adds Python and Rust components to a uv workspace's or Cargo workspace's `members` where the root's author
  wrote them. A multi-line `members` array keeps its layout, with each new member on its own line, and the comments
  and line endings (CRLF too) stay. Before, the array was joined onto one line: a comment after its last item then
  swallowed the added members, the file no longer parsed, and `install` failed. A `#` or `]` inside a string, or a
  key's name inside another value, is no longer taken for syntax. A root `import` can't edit as text (an inline
  table) is left as it was, and the import says what to add.
- Exporting main after a `lane merge` no longer replaces a signed lane snap on the remote with the workspace's
  unbuilt copy. When a lane snap was built after its export (`sign --push`, as Ripple does) and then merged into main,
  main's export sent the workspace's old Version, and the remote lost the build status and test results, on main
  and on the lane. As in Bit, `lane merge` now takes the remote's copy of a lane head that isn't built successfully
  locally (pending, failed or never built), so a fast-forward or a squash starts from the signed Version. main's
  export, `--all-versions` too, also checks the remote's copies of the versions a lane brought: when the remote's
  build is newer (the workspace's copy has none, or the remote's last sign is later - a squash doesn't count), a
  copy that differs only in its build isn't sent again, and a squashed one goes with the remote's build. A scope
  directory or `bitx scope serve` that gets a squashed Version over a copy with a newer build keeps that build too.
- `bitx run`, `bitx build` and `bitx env get` no longer fail with "failed loading file … The Source object is missing
  from the local scope" for an env or aspect whose Version is in the local scope without its files. The self-heal
  added in 0.1.0-beta.6 never ran: it looked up `@teambit/scope/package.json`, which that package's `exports` don't
  allow, so the hook was never installed. Before it starts Bit's runtime, bitx now fetches the missing files of the
  envs and aspects that workspace.jsonc, .bitmap and component.json name, and of the env each workspace component's
  version records. The check is cached in the local scope, so it costs a few milliseconds when nothing changed. A
  version whose scope doesn't return its files is reported once and not asked again for a day. With `BITX_BIT_CLOUD=off`,
  scopes on a server aren't asked. As a fallback, Bit's runtime fetches any files it still finds missing, at the point
  every scope load goes through (`ModelComponent.toConsumerComponent`), from the component's scope and then the lane's.
  `env get` shows what it fetched. `BITX_VERSION_SOURCES=off` turns off bitx's own check, and `=check` only reports.
- A main head whose Version was already in the local scope without its files (for example, fetched as history by
  `bitx log` or a merge) is fetched with its files before the component moves to it. If the scope no longer has those
  files, `show --remote` and other head fetches no longer fail; the problem is logged to bitx.log. A lane's hidden
  `updateDependents` versions now come with their files too. If those files can't be fetched, the lane fetch no longer
  fails; the problem is logged to bitx.log.
- When fetching objects by hash, the batches that arrive are kept even when another batch fails.
- `bitx start` (and `start --next`) listens on localhost by default; `--host <addr>` or `BITX_START_HOST` to listen
  elsewhere (e.g. `0.0.0.0` in a container), which it notes when it starts. `BITX_START_BEHIND_PROXY=1` is for a UI
  served behind a proxy, and sets both the names it answers to and where it takes changes from: it answers to any Host
  name (the proxy's) and takes changes from its own page through the proxy. Use it only where the port is reachable
  through an authenticating proxy alone. The previews' dev servers listen on localhost too: `bitx start` serves them.
- uv workspace members (`[tool.uv.sources] x = { workspace = true }`) now build outside their repository. `sign` of
  members from a bare scope installs them without uv reading their sources (the recorded graph is installed as it
  is), so each member installs, its tests import the others, and the results are recorded. Before, uv refused to
  build them ("references a workspace in `tool.uv.sources` … but is not a workspace member") and every test failed
  with `ModuleNotFoundError`. `import` of such members into a workspace without a uv workspace writes one at its
  root (`pyproject.toml` with `[tool.uv.workspace] members`), as it writes a Cargo workspace or a root pom; an
  imported repository root that is a uv workspace itself isn't made a member (uv can't nest workspaces). A member's
  tag records the workspace root's default dependency groups (`dev`, or `[tool.uv] default-groups`, plus `test` /
  `tests`), what `uv sync` installs for it, as its own dev dependencies, so a member signed on its own (as Ripple
  and `ci` sign only what changed) installs its test tooling. Import adds the members' test tooling to the
  workspace's uv root, new or existing: an imported root's dependency groups (without the workspace members they
  name), else what the members' versions recorded (per package, the pins of the most recently tagged member). A
  package any of the root's groups already names isn't added, and the root's text is appended to, never rewritten:
  its comments and order stay.
- `build` and `sign` skip the wheel of a uv workspace's virtual root (`[tool.uv] package = false` beside
  `[tool.uv.workspace]`): it has nothing to package. A project on its own with `package = false` is installed and
  built as before. Before, setuptools built it from the workspace folder and failed on the members' and `node_modules`
  folders ("Multiple top-level packages discovered in a flat-layout"). Its API schema is no longer read from its
  `pyproject.toml` as if it were Python ("cannot assign to expression here").
- A component deleted on a lane by a Bit client (its lane entry marked `isDeleted`, as Bit marks every deletion
  snapped on a lane) is no longer left out when bitx fetches the lane. bitx used to skip such entries, so `checkout
  head` and `lane merge` never applied the deletion (the workspace kept the component), and a lane forked from it
  exported the component again. The deletion is now applied as it is for a lane bitx wrote.
- `compile` of a component on an env that extends another env without a `compiler()` of its own uses the parent's
  compiler with the parent's tsconfig, as legacy Bit does. Before, the env's own `config/tsconfig.json` (often there
  only for its build task) was used instead. For example, `"target": "es6"` lowered `async` and `?.`. The env's own
  tsconfig is used only when the env overrides the property that the inherited compiler reads (`tsconfigPath`, or
  whichever property the first `compiler()` up the env chain reads). A `compiler()` that names its tsconfig by path
  ignores any such property, as in legacy (#246).
- `check-types` no longer reports TS1259 ("can only be default-imported using the 'esModuleInterop' flag") on the
  files of a component on a core env that the root tsconfig.json doesn't include. With workspace config writing on
  (`init`'s default), legacy's install writes the tsconfig each core env's workspace config writer names over its
  components, and its check-types uses those options. bitx's check now does the same: the aspect env's tsconfig for
  `teambit.harmony/aspect` and `teambit.envs/env`; the React env's `tsconfig.cjs.json` (`module: CommonJS`) for
  `teambit.react/react` and the envs built on it, `teambit.harmony/node`, `teambit.mdx/mdx` and `teambit.mdx/readme`.
  With writing off, these files are still checked with TypeScript's defaults (#245).
- `snap` and `tag` no longer accept a component whose JS/TS file still holds merge conflict markers (`<<<<<<<`,
  `=======`, `>>>>>>>`, as `lane merge` or `merge --manual` leaves them), which `export` and a merge to main then
  shipped. As in classic Bit, such a file is a ParseErrors issue: `status` lists it (file and line) and it blocks
  `snap` and `tag` until the conflict is resolved, or `--ignore-issues ParseErrors`. A file with a line that looks
  like a marker is parsed to confirm it, so only code counts, as for Bit's parser: not a marker in a string, template
  literal, comment (a test fixture) or JSX text, nor markdown (a setext `=======` underline), stylesheets or files
  `@bit-no-check` opts out.
- `impact --repo`: a type error the consumer already had with the old version no longer hides a new one. Since
  beta.7 an old error with the same code and message anywhere in the file, or any old error in the same statement,
  absorbed the new error ("Expected 1 arguments, but got 0." from another call, as with rxjs 7.8.1 → 7.8.2; "Cannot
  find name 'jest'" swallowing a newly missing required member). An error is now the old version's only when one old
  error matches it one-to-one: at the same position with the same code (its message may print the library's types
  differently - a union widened), a wrong argument count on the same call passing as many arguments, the same
  message on another node of the same statement (no more of them than before), or the same failed assignment
  (one's node holding the other's), which TypeScript names by another of TS2322 / TS2375 / TS2412 / TS2719 after.
  When which error is new isn't clear, it's reported.
- An env whose config requires a file from another workspace component (an ESLint config extending
  `require.resolve('@org/scope.lint-config/eslintrc.js')`) no longer fails to load it as an ES module ("module is
  not defined in ES module scope") in a workspace with `"type": "module"`, which `init` writes. As legacy Bit's
  install injects workspace components into their dependents, `install` now gives each workspace env a real copy of
  the workspace components it runs with (dependencies and peers, not dev dependencies), in its linked package's
  `node_modules`, with the component's own package.json. Before, the env resolved a link to the component's source,
  whose nearest package.json is the workspace's. A copy's `dist` links the component's, so the env (its preview
  mounter, say, with a context provider from that component) and the components it previews load one instance of
  it, as with legacy's. `install` removes a copy of a component that was removed, ejected or renamed, and lays a copy
  out again when a source file was replaced (an editor's atomic save) or added since (#243).
- `tag --build` and `snap --build` no longer install Bit's runtime for a Maven or Gradle build's root component
  (the root pom or Gradle settings). It has nothing of its own to build, as `sign` and `build` already knew. `build`
  also skips such a root once it's imported into another workspace. If a `--build` can't run at all (its tools or
  runtime can't be installed), the new versions are now reset, as for a failed build. Before, they were kept and the
  next export sent them.
- When Maven's dependency prefetch (`dependency:go-offline`) doesn't complete, bitx prints one note naming what Maven
  couldn't resolve, not Maven's raw `[ERROR]` lines. The rest of Maven's output still shows as it downloads, and
  all of it goes to bitx's log.
- Gradle modules take the version their root build file sets in `allprojects { }` or `subprojects { }` (moshi's
  `version = "1.15.2"`). Before, they were versioned from 0.0.1 with "no version in the manifest". A tag notes that it
  doesn't rewrite that shared version, as it does for the root gradle.properties version.
- Compositions a composition file re-exports (`export { Basic } from './basic'`, `export { Local as Renamed }`,
  `export * as ns from './x'`) are recorded in the tagged or snapped version, under that file, as Bit records them
  (#240); so are `export default function X` and `export abstract class X`. `export const enum` is no longer taken
  for a composition named `enum`.
- `bitx status` reports a workspace component pinned as a peer (`deps set <comp> <pkg>@<version> --peer`) as
  PinnedDependencies, as legacy Bit does: the next tag records the pinned version, not the workspace's. Component
  peers weren't looked at, so the pin went unreported. A pin set by a workspace variant is reported right away, not
  only after the next tag, and a dependency set to `*` or `latest` is no longer reported as pinned (it follows the
  workspace version). The warning now also names each pinned `package@version`, in legacy's order (`--warnings`,
  and `--json`'s `data`), instead of just saying there is one. (#247)
- `env update cocycles.envs/python` (or `java`, `rust`) moves a component set to another version of the env back to
  this bitx's, as `env set` does, and .bitmap or bit.lock ends as it was before. It said the component was already up
  to date and kept the other version: that version loads as this bitx's, so it looked current.
- In a bit.lock workspace, a new Python, Java or Rust component set to another version of its core env keeps
  `teambit.envs/envs` in bit.lock, so it's read with that version alone, not with this bitx's beside it. `env set` to
  the env then moves it back, where it said "nothing to change: already on it" and kept the other version; a bit.lock
  an older bitx wrote that way moves back too.
- A crate's test results recorded by `sign` and `build` sometimes listed its tests under no file, or another
  binary's (the Tests tab showing them unplaced): cargo's announcement of each test binary (on its stderr) and the
  binary's results (on its stdout) were read from two pipes, in either order. A crate's tests run binary by binary
  now - cargo lists them with their source files first, the doc tests last - each one's results its own, and every
  binary runs though one fails.
- A crate's first tag records its dependency graph (and so builds, and signs) when the committed Cargo.lock doesn't
  list it yet (a crate created since the last cargo command): the lock gets the workspace's new crates first, as a
  `cargo build` would add them, offline when it can. A repository that commits no Cargo.lock, or whose crates sit in
  an enclosing Cargo workspace, is left as before: no lock is written or rewritten. `tag --soft` doesn't touch the
  lock.
- A Sass or Less file's bare `@use 'extends.scss'` or `@import 'theme'` of a file next to it (or of its partial,
  `_theme.scss`) is no longer reported as a missing package, which blocked `snap`, `tag` and `ci`, and made `install`
  request it from the registry. As legacy Bit resolves it (sass-lookup), the import names that file when it's there,
  in the importing file's directory or the component's root; one that names no local file is still a package (#239).
- A `BITX_BUILD_TOOL_TIMEOUT` or `BITX_ENV_PROBE_TIMEOUT` too big for bitx to hold (`1e18`) means no limit, instead
  of a crash. A Java build tool run whose output bitx can't write to its stderr (a pipe nobody reads) no longer
  stalls until the timeout with its output cut short: its output is always read and kept in full.
- A Maven parent pom imported with its modules builds: the modules go under the parent component's folder, where
  they were under it in their repository, so their `../pom.xml` is the parent component's own pom. They were placed
  beside it with a copy of the parent from their graphs, which a build at the components' versions didn't rewrite:
  Maven failed on a non-resolvable parent POM at the parent component's version. A module imported without its parent
  brings it along the same way, and one under an intermediate aggregator that isn't a component goes under the
  nearest component up its parent chain, the aggregator's pom laid out with that component. A module that can't go
  there (its folder taken) stays beside it, and the import says why.
- The first tag of a manifest-mode workspace's root component (a Maven parent pom, a Gradle root project) records
  only its own files. It recorded its modules' and projects' files too, before bit.lock listed them. A version tagged
  so by an earlier bitx imports without them (they're the modules' own), and status doesn't read them as the root's:
  the files under a root version's declared modules that are components (an intermediate aggregator pom stays the
  root's), Gradle projects and Cargo member crates (not those its workspace excludes).
- A root crate's (or any manifest-mode package at the workspace root's) first tag no longer records workspace.jsonc,
  which its later tags and status leave out: status read it as modified right after that tag.
- A Java build's root component beside a package.json without a version (the workspace's) is versioned from its pom
  or Gradle build, and tags write it there, as its modules. It started from 0.0.1, a version apart from the one its
  repository releases. A package.json with a version, and JS roots, are unchanged. A Maven parent tagged with the
  modules taking their version from it gets one version with them, the highest of theirs, so the pom is written: a
  root tagged on its own line before (0.0.x) rejoins its modules, said once, instead of never converging.
- An overload added to a function exported under a second name (`export { create as createProxy }`) is listed as one
  overload added under both names. Under the second name it was two overloads added and one removed, the unchanged one
  read as gone.
- A type's call signatures (`type Resolver = { (input: I): O; <T>(input: I, opts?: T): R }`) are listed as its
  overloads, under its name; construct and index signatures as `constructor` and `[index]`. All three were listed as
  `Resolver.`, a member without a name.
- `status` warns about a version recorded with a newer core env than the bitx running it (built with this bitx's
  own env until bitx is upgraded), as `sign` does. An env version deleted on its scope no longer counts for
  `export`'s check that the env is on its scope.
- `lane merge <lane> "a/x, b/y"` (or `"**, !scope/z"`) merges the components the pattern matches. It used to read the
  pattern as a single id, match nothing and report "nothing to merge … already has" its changes. Every command
  that takes a component pattern (`lane merge`, `_merge-lane`, `pattern`, `export`, `reset`, `remove`, `switch
  --pattern`, `lane diff`, `fork`, `checkout`, `test`, `lint`, …) now reads it the same way: a
  comma-separated list, with `!` exclusions (exclusions alone mean everything but them), ` AND ` between
  conditions, and `{a,b}` braces that keep their commas. A pattern that matches nothing is an error (`unable to
  find any component matching the "<p>" pattern`) in `lane merge`, `lane diff`, `switch --pattern`, `fork`,
  `export` and `test`, rather than a silent success. `remove`, `delete` and `reset` refuse a pattern of only
  exclusions (`"!x"`), which would match every component: add what to include, e.g. `"**, !x"`.
- `install` no longer resolves an aspect's pinned versions from the registry on every install. An aspect is installed
  once per workspace, at the highest version referenced; when the components pinned only older versions, the next
  install dropped that version from bit.lock's roots (no pin matched it), resolved each pin again with its whole
  dependency tree, then replaced them all with the same version. A workspace of imported components spent 10-40 s
  per install on this. bitx now keeps the aspect's version while every pin is at or below it. A newer pin, or a range,
  is still resolved.
- `install`'s summary now adds up. The packages line counts each version taken from the store, downloaded, or kept as
  an earlier install laid it out, plus the extra copies of a version linked for other peer dependencies
  (`7,409 packages` is `6,839 from the store · 570 peer variants`). Versions resolved from the registry are listed on
  the bit.lock line (`910 versions resolved from the registry`). Before, "new from the registry" sat next to the
  download counts and was added to them by readers, "from the cache" meant the package store, and packages downloaded
  while planning (to read their manifests) were counted as from the store.
- `status` shows a Maven module that takes its parent's version (or a crate taking its workspace's) at the version
  it was tagged at, not the parent's: a tag can't write that version into the module's own manifest.
- `tag <id>@<version>` no longer warns "first tag, no release to compare the API with - bumped as a patch": the
  version was given, so nothing was bumped.
- `tag --build` and `snap --build` show their new versions as pending ("kept once the build passes") rather than done,
  since a failed build resets them.
- An `import "` in JSX text (a docs page showing `bit import "<V k="id" />"`) isn't read as an import. Before, what
  followed it was taken for a package's name, and `bitx install` failed with "couldn't resolve … invalid uri character".
- `bitx impact` and `bitx api --diff` read a TypeScript function's type parameters past their modifiers and
  constraints (`const T extends X = Y`, `in out T`): a type parameter added with a default is a feature, since calls
  naming the type arguments (`f<A>(…)`) still compile. It was a run-on name (`constTextendsX`) to review. The reason
  for a TypeScript function shows how its calls name type arguments (`f<…>(…)`), not Rust's `f::<…>(…)`.
- `delete` in a bit.lock workspace: `delete --range` is recorded by the next snap or tag. Before, its pending
  deletion was taken for a recovery and cleared, leaving nothing to snap. `delete` of a package that was tagged but
  not exported yet is recorded too, as in a .bitmap workspace. Before, the package was dropped along with its
  directory. `recover` undoes a pending `delete --range` too. Before, it said the component "wasn't deleted".
- Two `bitx start`s in one workspace (`start --next` beside `start`, or on two ports) no longer break the first one's
  previews ("Module not found: Can't resolve …/compositions-….js"). Each start removed every other start's preview
  link files as an earlier run's; the files now carry the process id, so a start removes only its own earlier ones,
  ones a finished process left, and those an older bitx wrote.
- `lane merge` works in a manifest-mode workspace (bit.lock, no .bitmap). It failed with "No such file or
  directory" because it saved .bitmap for `lane merge-abort` without checking it was there. It now saves bit.lock and
  the local lane state, and `lane merge-abort` puts them back. Before writing, the merge backs up every file it
  will overwrite or delete. merge-abort puts back exactly those files, removes the files and directories the merge
  created, and touches nothing else: packages and files you added before or after the merge stay. A file changed
  since the merge, or a created directory holding files the merge didn't write, stays, and merge-abort says so. A
  merge that would overwrite files of a package Bit doesn't version here, where they differ from the merged ones
  and from the version they were checked out at, stops before writing anything.
- `reset` in a manifest-mode workspace puts back the versions the reset tags wrote into the manifests: each
  package's version in pyproject.toml, package.json, Cargo.toml or pom.xml, the pins other packages have on it, and
  Cargo.lock. It used to leave them at the tag's versions and say "your files are unchanged". A manifest still as
  the tag left it goes back whole. In a file edited since, only the lines the tag wrote that are still as it left
  them go back: versions, pins and lock entries, also when they moved or a key was added next to them. A reset of
  some of the tagged packages undoes only their versions, even on a line shared with another package. A pin or
  version changed since the tag, or a line whose twin elsewhere leaves its place unclear (Cargo.lock, where a
  registry crate of the same name is a different crate), stays as it is, and reset says so. Another package's
  version line at the tag's version (a dependency in a pom, a crate in Cargo.lock) is never taken for the reset
  package's. The files are written in the same transaction as the reset itself. The message now names the files it put back. `reset --soft` does the
  same for the versions `tag --soft` wrote. Once `tag --persist` makes a soft tag real, a reset of that tag puts
  back what the soft tag wrote.
- `sign` of a crate snapped on a lane succeeds: its Cargo version is a snap's package version, `0.0.0-<hash>` (as
  legacy publishes snaps), in the Cargo.toml and Cargo.lock it builds with, and the path dependencies on the crates laid
  out with it require their versions there. The snap's hash went into Cargo.lock, which Cargo refuses. A lane-only
  component asked at its snap is checked out too by `sign --lane` (it has no main head: the import refused it); a
  workspace's import of one is still refused, as legacy's is.
- An imported crate keeps its own Cargo.toml as exported, instead of the manifest its version's graph resolved, so
  status is clean right after the import and a snap there records the Cargo.toml its repository has. What it inherits
  from its workspace (`edition.workspace = true`, `{ workspace = true }` dependencies, `[lints]`) comes from the
  importing workspace's root Cargo.toml; a crate another depends on by a relative path (`path = "../matcher"`) is placed
  where that path has it (never one the import was given a path for, nor a folder holding other components). Only what
  can't build as it is gets rewritten, and said so: a root crate's own `[workspace]` tables (it's a member here) and a
  path into its folder. The import marks the crates it relocated or rewrote (`importedCrate` in `.bitmap`, or in
  `bit.lock` in a manifest-mode workspace: committed with the workspace) - never a repository's own crate it imported a
  newer version of where it is. For those only, status and snap derive the rewrites from the
  recorded Cargo.toml alone and read a Cargo.toml that is exactly the recorded one rewritten so as the recorded one; any
  other edit is a change, and a snap of one records it with the rewrites undone (its `[workspace]` and paths as its
  repository has them). A crate of the repository's own is never read so: a crate moved there is a change. Legacy Bit
  writes `.bitmap` entries back without the mark (a legacy tag, snap, import or install in the same workspace): the
  crate is never guessed from its recorded Cargo.toml. One whose Cargo.toml is exactly as an import rewrites its
  recorded one (its `[workspace]` out, its path dependencies pointed at the crates' folders here) is a tag/snap blocker,
  `ImportedCrateRewriteUnmarked` - recorded so, an imported crate would be exported rewritten: import it again with
  bitx (`bitx import <id> --override`) to restore the mark, or, for a change of your own that reads the same (a crate
  moved in its repository and the path to it edited, cargo-fuzz's `fuzz/` folded into the root's workspace), go on
  with `--ignore-issues ImportedCrateRewriteUnmarked`.
- Imported Maven modules keep their pom.xml as exported: the parent pom they inherit from is written where their
  `<relativePath>` (Maven's default `../pom.xml`) has it, instead of their relativePath rewritten.
- Imported Gradle projects join a Gradle build, not a Maven one: the root build script, version catalogs and
  gradle.properties their build recorded are written at the workspace root, and the settings include each project at
  its project path in its build (`project(":moshi")` resolves), its folder here; a project path another folder has
  there already is said so, not wired. A Java version's graph now records of the root gradle.properties only the keys
  its recorded build scripts and build logic, and the build scripts of the modules laid out with it, read
  (`findProperty("X")`, `property("X")`, `providers.gradleProperty("X")`, `extra["X"]`, `project.X`,
  `val X: String by project`, Groovy's `$X` and bare `compileSdkVersion COMPILE_SDK`; the scripts the root build applies
  with `apply from:` too)
  and a few common settings (`VERSION_NAME`, `GROUP`, `POM_*`, `kotlin.*`, `android.*`, Gradle's caching and
  parallel flags) - never one whose name or value may be a secret (passwords, tokens, keys, credentials, signing and
  store settings, URLs with user info, webhook and Sentry endpoints, known token formats and prefixes, JWTs, UUIDs,
  random strings, base64 keys with `+`, `/` and `=` padding - an Azure storage key, an AWS secret access key, a key
  split by `/`s that isn't a path of words, a random part of a path; a release URL, a path, a class or SDK name with digits stays), never `org.gradle.java.home`, never a gradle.properties
  outside the build (a link into Gradle's user home) - so the projects build with what their script reads from it.
- A Gradle build versioned by gradle.properties' `VERSION_NAME` (as the common publishing plugin reads it) gives its
  projects that version: a build with `VERSION_NAME` and no `version` now takes it as the base its tags bump from,
  where it had none before. A tag moving all of them to one version writes it back (a lockstep build), to `version`
  and `VERSION_NAME` both when the file has both; the graphs record the root build files as the tag writes them. A
  single-project Gradle build's version is written as before.
- `sign` from a bare scope, `snap --build` and `ci merge --build` of a Cargo workspace whose root is itself a crate
  (ripgrep's) build: the crates laid out are members of the generated workspace, their own `[workspace]`, `[patch]`,
  `[profile]` and `[replace]` tables taken out (what they inherit resolved from them first). Before, Cargo refused the
  layout ("multiple workspace roots"). A layout Cargo can't read fails every crate's tasks with Cargo's own error, and a
  crate first reached as another's dependency is still built as a target; a local build with failures says how many
  failed instead of "built N components".
- A Maven build's root component (a parent pom) takes its version from its pom, like its modules (a first tag of
  `2.19.0-SNAPSHOT` is `2.19.0`, not `0.0.1`). A tag moving the parent and every module inheriting its version to one
  version writes it back (Maven lockstep): the parent's `<version>` and each module's `<parent><version>`, so status is
  clean after the tag. When they don't all move together, the poms stay and a note says why.
- A Java component's jar artifact is its module's own jar alone (`<artifactId>-<version>.jar`, Maven's `<finalName>`
  or Gradle's `archivesName` when set, the shaded one where maven-shade-plugin replaces it): never another module's
  jar, the `original-*.jar` maven-shade-plugin keeps, sources, javadoc, tests or test-fixtures jars, nor a classifier
  jar (`-all`, `-plain`) beside the main one.
- A Maven module's jar carries its tagged version, in `sign` and in a local `--build`, also when it takes its version
  from a parent pom that a tag didn't move: where the poms don't have the components' versions, the build runs in one
  copy of the build (removed after, on failures too) with its poms rewritten there (each module's `<version>`,
  `<parent><version>` and its dependencies on the others by groupId and artifactId, `${project.version}` in
  dependencyManagement made literal) - files linked inside the build copied as files, links out of it kept links (what
  they point at not copied) and
  never written through, the workspace and the recorded files never touched. Before, the jar had the parent's version (`-SNAPSHOT`). Maven lockstep moves an aggregator between the root
  and its modules (and its modules' parent version) with them, also when the aggregator is no component - the tag lists the modules no component tracks whose version
  moved so ("also moved: …"); the pins a tag writes match groupId and artifactId. The root component no longer holds the workspace's own files (workspace.jsonc,
  bit.lock, .bitmap, .mcp.json) in a manifest-mode workspace.
- Gradle runs for imported projects use the project paths the settings give them (`:moshi:jar` for a project included
  as `:moshi` in another folder), not paths made from their folders, which Gradle didn't know: install, compile, test
  and build failed for every imported project of a nested layout. A version records the build's
  `gradle/wrapper/gradle-wrapper.properties`; where the wrapper script isn't there (an import, a sign) the Gradle it pins
  runs, from Gradle's user home, else through a wrapper the installed Gradle makes for it in bitx's cache (never in the
  workspace).
- An imported Java module with modules nested in its folder (a Gradle project and its subprojects, moshi's `moshi` and
  `moshi/japicmp`) is laid out as its build has it - the parent at `moshi/`, the nested ones inside it - instead of the
  parent moved off to `moshi_1` for them, so the settings and project paths match the build's. Only where every nested
  one is at the same path under the parent in their own repository (their versions' graphs record it).
- `sign` of Gradle projects that the build's scripts name besides their dependencies (a root `project(":x") { … }`
  block, a project a lane's snap doesn't include): a Java version's graph records every project its own script, the
  root script and theirs name, at the versions they have, and sign lays them out. Before, Gradle stopped on "Project
  with path ':x' could not be found".
- A Java build stores the jars it built, not ones an earlier build left in `build/libs` or `target` (a SNAPSHOT jar of a
  `gradle test`).
- A Python project's tests are what its own pytest runs: none in a folder of another project under it (an example
  app with its own pyproject.toml declaring a project, setup.py or setup.cfg, whose conftest imports its own
  package; a note names those folders), and only those under its configured `testpaths` - in `bitx test`,
  `ci verify` and builds - instead of every test-named file. A test file given by path runs either way.
- A Python venv is made with an interpreter the projects take: their `requires-python` and a `.python-version` (a
  project's folder, else the workspace root) - `uv venv --python`, else the default Python when it has it, else the
  newest `pythonX.Y` on PATH that does, else an error naming the requirement - in `bitx install`, imports and builds;
  a venv on another interpreter is made again. A failed Python install says it failed, and why.
- `env set <component> cocycles.envs/<lang>` (and `env replace` to it) on a versioned Python project, Java module or
  crate keeps the env configured, so the next tag records it, instead of the .bitmap write dropping it as the
  implied env of a never-versioned component and leaving the component on the env its version recorded.
- In a manifest-mode (bit.lock) workspace, a Python project, Java module or crate set to another env than its core env
  (`env set` / `env replace` to Node) keeps that choice in bit.lock across its tag, so it stays on it instead of its
  manifest implying its core env again and showing it modified. Set back to its core env (or unset), bit.lock
  configures nothing again; a version recorded on Node with nothing configured still moves to the core env.
- A tag that moves a component onto one of bitx's core envs - a versioned Python project or Java module recorded on
  Node, one set back to its core env - records the env at the version this bitx ships (`cocycles.envs/python@1.0.0`),
  as a new component does, instead of a bare id the export check can't verify; a version already pinned keeps its pin
  (also where the model's config doesn't propagate), so a bitx upgrade never marks it modified. A core env version
  asked for explicitly that this bitx doesn't ship (`env: cocycles.envs/python@0.9.0`) is told once, and the version it
  runs is recorded.
- bitx's env components (`cocycles.envs/python`, `/java`, `/rust` and the contract `cocycles.envs/env`) are on Bit's
  empty env, which adds no packages, instead of the Node env a crate falls back to: the classic CLI, which adds the Node
  env's `@types/jest` and `@types/node` to every component on it, read them all modified once it imported them. The
  python, java and rust envs record the contract they build on as a component dependency at its version, with the
  dependency policy legacy computes it from, so importing an env brings its contract and legacy sees the same graph. A
  re-tag records the contract's current version (a snap on a lane as `0.0.0-<hash>`). Importing the env components
  with the classic CLI needs Bit 2.2.164 or later, the first with the empty env.
- The env components record the empty env's own extension entry beside the envs aspect naming it, as legacy records an
  env it's set to.
- A crate built from its version (`--build`, sign) that another crate in the same build depends on is built, tested and
  packaged too: it was laid out only as the other's dependency, so its own steps were skipped and its version got no
  `.crate`. Each crate's artifact is exactly its own package, not every `.crate` its name prefixes.
- A Python wheel artifact holds the wheel only, not the `.gitignore` `uv build` writes beside it.
- A component set to an env that isn't installed (its NonLoadedEnv issue ignored) records that env in its envs data:
  the data kept the env it was on before (a Python project set to a custom env recorded `cocycles.envs/python`), so
  Bit Cloud and legacy read the old env.
- A JavaScript package in a repository adopted with `bitx init` (manifest mode) keeps its own `package.json` and
  `tsconfig.json`: they're files of its Version, exported and written back by `import` (they were left out, as Bit
  generates them for a `.bitmap` component - its scripts and its tsconfig `paths` aliases were lost). Imported into a
  `.bitmap` workspace, such a component keeps them (status clean), builds with its own build script, and an import
  its own tsconfig's `paths` / `baseUrl` maps to one of its files (`@/client`) is no longer a missing package.
  Existing manifest-mode packages show as modified once, until their next tag records these files.
- `tag`, `status` and `export` name the `.env` files git tracks in a component: they're never recorded (they may
  hold secrets, as in legacy), and now that's said instead of being silent.
- `bitx tag` says "first tag … bumped as a patch" only when it bumped one: not for the exact version given or a
  pre-release released as its version (`9.0.0-dev` → `9.0.0`).
- `bitx tag` and `bitx export` no longer say Ripple builds Python, Java and Rust components: for those they point at
  `tag --build` and `bitx sign --push`.
- `ci merge --skip-push` times its commit as "git commit", not "git push".
- `bitx ripple log --component <id>` for a component without a build summary (one that failed before its tasks ran)
  says so, with its container's status, instead of failing with "Cannot read properties of undefined".
- `bitx sign`'s native build records its builder data as legacy and Ripple do: the env's own compile task name
  (`TypescriptCompile` for an env building with TypescriptTask, not `TSCompiler`) and `bitVersion`; a build's data is
  recorded once (no duplicate artifacts, tasks or aspect data). `sign --push` names each version as it was given.
- A package that builds itself (its own build script, in manifest mode) is built the same way by every build path:
  `tag --build`, `snap --build`, `ci merge --build` and `bitx sign` run its own build and test scripts, dependencies
  first (in the component graph's order, env-built workspace packages and, for `bitx sign`, Bit-runtime and core env
  builds included; a package whose dependency failed to build isn't built), and record its build output and package
  as its artifacts. The snap/tag pipeline (PublishComponents) runs once every build passed, never before a later
  build can still fail; when it doesn't run, no version counts as built (`--ignore-build-errors` keeps them as the tag
  left them, without build data, for a later build). A plain `tag` / `snap` compiles and packs it as before (they ran the env's compiler, which failed on a
  Vite app's tsconfig `paths` aliases). `install` links it as pnpm links a `workspace:*` dependency - its own
  `package.json` entry points and version - so its dependents resolve its build output (they got Bit's generated
  layout, `dist/src/index.js`, and failed with TS2307). `tag` and `export` say Ripple doesn't run its own script.
- `bitx tag` warns when a component's recorded `tsconfig.json` extends a file outside the component (a build from
  the scope can't read it); such a config is read as missing when its base isn't there.
- `ci merge` in a repository without an `origin` remote doesn't try to pull, and takes the current branch as the
  default branch instead of assuming `master`.
- A manifest-mode package's package.json `description` and `keywords` are recorded as its docs' description and
  labels (Bit Cloud showed no description), unless its docs file sets them.
- A manifest-mode package whose package.json differs from its version's only where a release writes (its own
  `version`, the ranges on the workspace's packages; anything else, the order of `exports` conditions included, is a
  change) isn't modified: a branch forked before a release no longer
  snaps the released packages it doesn't change. `bitx recover` sets a recovered package.json's version to the
  deleted head's (on a lane, the lane's), as bit.lock records it.
- `bitx sign` through Bit's runtime records a tested component's `junit` artifact: the env's tester task writes the
  report but declares the artifact under a doubled path, so the builder never stored it.
- A test importing its own package by name (a package's type tests) is no longer a SelfReference issue once the
  package is imported into a `.bitmap` workspace with its own package.json and its `exports`; a runtime file reaching
  itself by its package name still is, and so is any other `.bitmap` component's test.
- A binary file whose first 512 bytes look like text, such as a PDF or an Illustrator `.ai` with its NULs further in,
  or a PDF with no NUL byte at all and lone CR bytes (#238), no longer has its line endings rewritten when it's
  tagged or snapped, so an import gives back the same bytes. bitx now decides
  which files are binary exactly as Bit does (isbinaryfile 4.0.6: its BOM and `%PDF-` checks, then its byte count),
  so both store the same files with the same hashes. Some files hash differently than with an older bitx, and a
  component tagged with one shows as modified once (tag it again):
  - files that now count as binary keep their CRLF/CR line endings: PDFs, and valid UTF-8 text with CRLF that is more
    than 10% "suspicious" bytes in its first 512 (about a dozen emoji, or control bytes such as ESC);
  - text that isn't valid UTF-8 but still reads as text, with CRLF/CR line endings (a Latin-1 CSV with a few accented
    letters, say), gets its invalid bytes replaced with U+FFFD, as Bit has always done. That's kept for parity with
    legacy: both CLIs share scopes, so their hashes must match.
  The stat cache from an older bitx is dropped, so this shows right after the upgrade.
- Artifact files (compiled output, previews, schemas, packages) are stored with LF line endings, as Bit stores them;
  binaries stay as they are.
- A binary file changed both locally and on the other side is a conflict, as in Bit, in `checkout`, `switch`,
  `bitx merge` and lane merges. They used to line-merge it, or keep the local file without a word. Without
  `--auto-merge-resolve` nothing is written; `manual` and `ours` leave the file as it is, reported as a "binary
  conflict", and `theirs` takes the other side's. A file is binary here by git's rule (a NUL in the first 8000 bytes
  of any side), as with `git merge-file`, which Bit calls.
- `checkout` merges a working copy with CRLF line endings as Bit does, with LF line endings, so a change on another
  line merges cleanly instead of conflicting on every line.
- `checkout --auto-merge-resolve ours` with a conflict keeps every file of the component as it is, as Bit does. It used
  to still write the clean merges and the target's changes to other files.
- `checkout` no longer treats a file deleted on one side and changed on the other as a conflict, as Bit doesn't: the
  checkout goes ahead without `--auto-merge-resolve`, and a file deleted locally but changed in the target is restored.
  A locally edited file that the target deleted is kept in every mode (with `theirs` it used to be deleted). That part
  departs from Bit on purpose: Bit is inconsistent here, deleting the file on checkout but keeping it on lane merge.
  bitx keeps it in both, so local work isn't lost.
- `install` no longer plans a package bare from a component's own peer context. When a component has its own
  version of a peer, the registry packages that peer on it are planned as variants, and those variants' dependencies
  were added to the plan wholesale. A dependency the plan had left out was planned with none of its own dependencies,
  for example another platform's binary or an id with no planned node. Now an edge target the plan left out is taken
  from its planned copy (the same package and version), another platform's binary and a workspace component's link
  stay out, and anything else, along with every variant made there, goes through the same healing as other nodes, so
  each one gets the dependencies its bit.lock entry, stored graphs or manifest declare. When the plan has no version
  of a dependency the manifest declares, healing now plans the exact version the manifest pins if that version is
  recorded; before, the dependency was left out. This targets the "N packages planned without a dependency they
  declare" warning.
- A fresh clone of a repository whose release pull request was merged keeps a clean `bit.lock`. Its soft tags
  (`nextVersion`) were already released, and the first `bitx status` (or `list`, `impact`, `import`, `install`)
  rewrote `bit.lock` to record that, so `git checkout <branch>` then failed on the modified file. Released soft tags
  are now read as the current versions in memory, and settling them is never a reason to write `bit.lock`: the next
  release pull request carries it settled, as before. A command that writes `bit.lock` for its own reasons (a tag,
  a recovery) writes the released versions with it. `bitx ci` runs still settle on disk and say so.
- `bitx test` with a Vitest tester works in a pnpm workspace whose packages point `main` or `exports` at `dist/`.
  A package's own `node_modules` links its workspace dependencies to their source folders, which Vite followed to a
  `dist/` nothing compiled there ("Failed to resolve entry for package"). Workspace components' packages now resolve
  to the packages bitx links and compiles at the workspace root, wherever they're imported from.
- `bitx run` says the port the app is served on. When the port was taken, Vite moved to the next free one while
  the app type returned the port it asked for, and bitx printed that one ("running on http://localhost:3001" for a
  server on 3002). bitx now reads the port from the servers still listening when the app has started.
- `bitx impact --offline` no longer says "nothing changed" when the versions bit.lock (or .bitmap) records aren't in
  the local scope yet, as in a fresh clone: their files couldn't be compared, so every change was missed. It now
  fails with which versions are missing and how to fetch them (`bitx impact` without `--offline`, or `bitx import`).
  When other changes were measured, it warns which components weren't, and `--json` lists them as `baseMissing`.
- `bitx tag` and `bitx api --diff` no longer find a false breaking change in a TypeScript package whose `types`
  names its own build's declarations (`"types": "./distribution/index.d.ts"`, a tsconfig `outDir`). The working
  tree's built `.d.ts` was compared with the release's source, so an unchanged API read as "`options`: Options |
  undefined no longer accepted (now Options | undefined)" and bumped a major. Both sides are now read from source
  (the build's output directory found through the tsconfig, its `extends` and its build configs too), and the
  files a version has byte for byte - with everything they import - are one declaration for both versions, so an
  unchanged class with private members compares as itself. A file that a module augmentation reaches stays each
  version's own, as does one adding to the globals; an augmentation of an installed package doesn't matter.
- API verdicts no longer miss breaking changes next to a class with private members: a type that only reads the
  same is no longer "the same type" for naming one, the members beside such a class are still compared, and a
  changed class is compared member by member - protected and static members and its constructor's parameters too.
  A non-exported `_`-named type that an export includes counts like any other, and an internal `_` export that
  narrowed is compared through the public exports naming it. A method of an interface consumers implement, its
  parameter now of an unrelated type (`run(ctx: {a: string})` → `run(ctx: {b: number})`), is breaking: their
  implementations stop compiling. With method syntax, a parameter widened or narrowed is still compatible; a member
  written as a function-typed property (`run: (x: string) => void`) is compared strictly, as TypeScript does under
  `strictFunctionTypes`, so widening what it receives is breaking. A class or enum the package doesn't export, reached
  only through an export's type (`make(): Ctx`, an interface's property), counts as part of that export: a method
  narrowed or removed, an enum member removed or revalued is a major, no longer a patch. A generic class's member
  naming its type parameter (`get(): T` → `get(): T | undefined`) is compared with the parameter matched by
  position, renamed or not, so a change that breaks callers is a major (it was a review). The `protected` members of
  such a class are ignored when consumers can't subclass it, like its statics. An enum member removed from such an
  enum that consumers only ever read (it's returned) is a feature. If an export takes it, or the enum is exported,
  the removal stays a major. A class whose constructor an export hands out (`new () => Ctx`, `abstract new`, a
  type's `new (): Ctx`) can be subclassed, so its protected members count. A numeric enum, one named through
  `typeof`, or one a parameter's default value uses is never treated as read-only. An untyped parameter whose default
  is a name or property path (`u = Unit.A`) now reaches the declaration it names, so changes to that declaration
  are compared. Its signature still reads `u?`, so switching the default to another value is no API change. A string
  enum used as a generic constraint, or wrapped in a returned type other than an array or `Promise` of it
  (`Record<Unit, number>`), also isn't read-only.
- API verdicts compare index signatures, `readonly` and dependency classes more soundly:
  - **Index signatures:** a changed value type (`[k: string]: number` → `boolean`, widened or narrowed) is compared
    through the type's index signatures, so it's a major. Before, it was a patch: "not a member TypeScript sees".
  - **Index signatures added:** adding one to a type consumers make or pass in is a major, since a class
    implementing it or a value of another type no longer fits. On a type consumers only get, it stays a minor.
  - **`readonly` added:** adding `readonly` to a property or index signature is a major when consumers can write to
    it, meaning a class's instances or an object of a type the package hands out. This includes a type literal nested
    in such a type. On a type consumers only make and pass in, it's a patch, as `readonly` removed is.
  - **Defaults:** a constant behind a default no longer counts as "only a default" when the function's return type
    is inferred. An `as const` literal default is now compared as the literal type, also when it's behind a constant
    (`const D = 'a' as const`, or a key of an `as const` object).
  - **Dependency classes:** a dependent that takes a dependency's class with private members, such as a Harmony
    `provider([logger]: [LoggerMain])`, is no longer made a major by that class losing a method. Callers pass the
    instance they already have.
  - **Tuples and library generics:** a tuple is compared element by element, and an array, `Promise`, `Map` or
    `Set` by its type arguments, only where the whole type no longer fits, so a generic that takes its argument in
    (`Handler<T> { (x: T): void }`) narrowed is no major. Their own members, such as `sort`, are never compared.
    Before, a provider taking a long tuple of classes could get a false major from them. A returned tuple's rest
    element removed is a major.
  - **No tsconfig above a component:** TypeScript's checks use a current lib instead of its default ES5 one, where
    `Map`, `Set` and `Iterable` don't resolve. Before, a dependent handing out a `Map` of a dependency's type that
    lost a field was left to review ("with `any` in it") and got a patch.
  - **Large components:** when the type walk runs out of budget, a type that may hold a type parameter, a class or a
    conditional type is left to review. Before, it could get a false major.

## [0.1.0-beta.7] - 2026-12-28

A new workspace UI, and core envs as versioned components. `bitx start --next` serves bitx's own UI from the binary:
unit pages with live docs and previews, the dependency graph, and Review, which shows what a change does to each
unit's public API, where the workspace uses it, and its type, test and lint checks. `bitx start` is unchanged. Python,
Java and Rust components record their core env at a version (`cocycles.envs/python@1.0.0`) and keep it across bitx
upgrades, and `export` checks that env is on its scope.

### Added

- `bitx start --next` serves a new workspace UI, built into the binary: nothing more to install. It has a home page
  with every unit and what changed, unit pages (docs and previews that update as you edit, API, code with images,
  dependencies, changes, history including versions only on the remote), the dependency graph, and Review: what
  changed in each unit's public API, which units in the workspace use it and where, the type, test and lint checks
  for the change, and what's snapped but not exported. A unit without docs gets a starter: how to import it, its
  exports, and a button that adds a README. The UI only accepts changes from its own page on this machine.
  `bitx start` without `--next` is unchanged.
- bitx's core envs are components: `cocycles.envs/python`, `/java` and `/rust`, each a crate in the bitx repository
  (`crates/envs`) whose version is the env's, on a small contract crate (`bitx-env`: the descriptor an env gives - its
  tools, manifest, test, dev and docs patterns). A new component records its env at the version this bitx has
  (`cocycles.envs/python@1.0.0`) - unless its component.json or a workspace variant aimed at it sets another - and keeps it: a versioned component keeps the env it recorded, so a bitx upgrade
  never changes how a version builds nor marks it modified (crates tagged before stay on their Node env). Its dev
  files are its env's (`tests/test_*.py`, `src/test/**`), not JavaScript's, and the env is never a package to install.
  The env components themselves record no core env (an env isn't its own), and their package is their Bit name
  (`@cocycles/envs.python`), never their crate's. Language components need bitx; the classic CLI doesn't support them.
- `export` of components on a core env checks that the very env version they record is on its scope (through
  any remote: a local `cocycles.envs` scope works), or goes in the same export, instead of refusing them all. `sign`
  of a version recorded with a newer core env than the bitx running it says so.

### Changed

- Repeat `bitx templates` runs read a cached list instead of starting Node to load the envs' templates each time
  (about 2 s a run on slower machines). The list is kept in the workspace's `node_modules/.cache/bitx` (outside a
  workspace, in `~/.bitx/cache/templates`) and is made again when bitx, Bit's runtime, the generator envs (their
  installed versions; a workspace env's built files and the workspace components it imports), the workspace's
  `teambit.generator/generator` config or the install changes. Only a successful, non-empty list is kept.
  `BITX_NO_TEMPLATES_CACHE=1` (or `BITX_NO_CACHE=1`) skips the cache. `create` and `new` are unchanged.

### Fixed

- `bitx init` no longer makes git ignore a repository's own files. The interactive setup appended a `# Bit` block
  whose patterns weren't anchored (`public`, `tsconfig.json`, `.eslintrc.json`, `.prettierrc.cjs`, `node_modules`),
  so a repository's `public/` folder and root configs were ignored at any depth. In a Git repository, init now writes
  one block between `# bitx (managed)` and `# end bitx` with only what bitx itself writes at the workspace root:
  `/.bit/`, `/.bitx-capsules/` and `/.bitx-preview/`. It writes the same block with or without the interactive setup,
  rewrites only the lines inside it (running init again changes nothing), and replaces the old block where it finds
  it exactly as it was written. Lines outside the block are never touched, and a path git tracks is never added.
  Init prints each pattern it adds or removes. A manifest-mode workspace only gets the old block replaced, and
  outside a Git repository nothing is written. `bitx ws-config write` adds the exact paths of the files it writes
  (not those under `node_modules`), and `ws-config clean` removes them again.
- `impact --repo` no longer reports a real break as safe in four cases:
  - An import of a subpath through a wildcard export (`@modelcontextprotocol/sdk/server/index.js`, `/types.js`, from
    `"./*": "./dist/esm/*"` or `typesVersions`) is resolved to the library's source, so TypeScript checks it. Before,
    it read "safe", "0 files reaching the changes" and "its imports find another copy".
  - The API diff includes the modules a wildcard export serves (`./types.js:isJSONRPCError`, export removed:
    breaking). A file an explicit subpath also serves (`./server/index.js` for `./server`) is listed once.
  - A repository that imports what changed, where nothing was found but TypeScript checked none of it (TypeScript
    didn't run, or couldn't reach the changed code), is "not checked", never "safe", in the terminal and markdown.
    The JSON's consumers get a `verdict` field: `breaks`, `review`, `safe`, `not-checked` or `unknown`. No existing
    field changed. Files where syntax found nothing aren't said to use the package "safely" unless TypeScript
    checked them.
  - The repository's own TypeScript is found in pnpm's store (`node_modules/.pnpm/typescript@x/…`) and in the
    directories above it. When none is found, the message names the repository, not a path in the library's
    repository. The TypeScript worker's heap scales with the repository's files and the machine's memory (8 GB at
    least, as before). `BITX_IMPACT_TS_HEAP_MB` sets it. Running out of memory says at what heap and how to raise it.
- `install` links a workspace aspect for a registry package that depends on it inside a component's own peer context
  (the component has its own version of a peer that package peers on). Before, with nothing locked, the install asked
  the registry for the aspect at its workspace version (a lane snap's raw hash, or `0.0.0` for a new component) and
  failed: "1 package couldn't be fetched … isn't published". This failed `lane import` and every `install` after it.
  A snap hash asked of a registry is now always its package version, `0.0.0-<hash>`, and a package that can't be
  fetched names what asked for it: the depending packages, components and stored dependency graphs (all of them with
  `--verbose`).
- Stopping `bitx start` with Ctrl-C no longer reports its preview servers as "✗ exited", and doesn't restart one on
  the way out.
- After a bitx upgrade, `start` plans previews from the last run's answers at once and asks the envs again in the
  background, instead of waiting for every env to answer first.
- An imported crate's Cargo.toml stays as it was recorded when it needs no change, instead of being rewritten from
  its version's graph (reordered), which made a freshly imported crate read modified.
- Importing a Python project or a Java module into a workspace that doesn't take its language yet adds the language to
  `workspace.jsonc` (as `create` does), instead of leaving the component unbuilt and unknown to `bitx run`.
- A Java module imported at the path it had in its own repository gets the root build files it inherits from (its
  parent pom, with only the modules present), and joins the workspace's build.
- The `python-service` template's server listens on `PORT` when set (what `bitx run --port` sets), else 8000.
- A crate, a Python project or a Java module in a `.bitmap` workspace gets its core env (it had none, so its
  version recorded no env).
- A crate snapped in a Cargo workspace with no `Cargo.lock` (a new one, or a library repository that commits none)
  records its dependency graph: the snap resolves the lock cargo would (offline first) and leaves the repository as
  it was. Before, its version had none, and a workspace importing it didn't add it to its Cargo build. An imported crate whose version has no graph
  joins the importing workspace's Cargo build too.
- A local build's report names the env the built versions record (`cocycles.envs/java@1.0.0`; an env's own crate or a
  crate tagged before core envs had versions: its Node env) instead of "(no env)".
- A variant aimed at a new Python project or Java module in a bit.lock workspace gives it its env; before, the bare
  core env was written over it and the version recorded that, with no version.
- `bitx env set <pattern> cocycles.envs/python` records the env at this bitx's version (or the one given), not a bare
  id.
- A crate tagged on the Node env (before core envs had versions) no longer takes the Node env's npm dev packages
  (`@types/jest`, `@types/node`): its next `tag`, `ci pr` and `ci merge` were blocked on "missing packages that were
  manually set", which `install` didn't clear. A crate, a Python project or a Java module depends on what its manifest
  says, whatever env it records.
- `ci pr --dry-run` checks that the envs its export needs are on their scopes, and fails as the real run would when
  one isn't (a Python, Java or Rust component before its env is released), instead of passing.
- A Python project a bit.lock workspace tracks outside a git repository is a Python project again, not an npm package
  with an `index.ts` it doesn't have (its env, main file and build were JavaScript's).
- `impact` and `api --diff` no longer call a type that reads the same in both versions breaking ("`SpanOptions |
  undefined` no longer accepted (now `SpanOptions | undefined`)", "`T` no longer accepted (now `T`)"). TypeScript
  compares unique symbols by identity, so a type holding a member keyed by one anywhere inside it (Effect's
  `[NodeInspectSymbol]`) never fit its other version's copy, changed or not. Each unique symbol is now one key in
  both versions, a type that reads the same is compared by its shape when TypeScript still can't relate the two
  copies, and a signature's own type parameter is matched by its position and name.
- A const typed by several call signatures (Effect's `dual` APIs: data-last and data-first) is compared as a set of
  overloads, by syntax and by TypeScript: reordered, with an overload added, or with an optional parameter split into
  overloads, it's a feature, not "required parameter `self` inserted". It's breaking only when an old signature's
  calls match no new one. Before, only the first signature of each version was compared.
- `impact --repo` reports only the type errors the change introduces. A consumer's error that the old version gives
  too is no longer a "breaks": at the same place, with the same code and message elsewhere in the file, or in the
  same statement under another code (TypeScript names one failure TS2322, TS2375 or TS2719 by how it elaborates).

## [0.1.0-beta.6] - 2026-12-27

Safety and security fixes since beta.5. `snap`, `tag` and `export` run Bit's full version validator, so bitx never
writes or sends a version bit.cloud would refuse to store (one such refusal left a scope's export queue busy), and an
env with no version is recorded at its installed version or reported, as in Bit. The bit.cloud token is saved readable
by you alone, and Bit's runtime uses bitx's login, so one `bitx login` is enough. `run` no longer fails on an env
saved without its files, after `lane merge main`, or in a sandbox that runs as root without CAP_CHOWN. `install` links
every peer at the version its package variant is named after and lists every package whose install scripts didn't
run. Apps get the right name when their file has several `name:` fields, and preparing a large export takes under a
second.

### Changed

- `install` no longer prints "N skipped (native builds for other platforms)": packages built for another operating
  system or CPU are skipped as pnpm skips them, and there's nothing to do about it. `install --verbose` still says so.
- `install`'s "install scripts not run" line names every package whose scripts didn't run, not the first three and
  "+N", so you can pick the ones to allow with `--allow-scripts`. `install --verbose` still lists their versions.

### Fixed

- `bitx run` works in a sandbox that runs as root without CAP_CHOWN (a seccomp filter or user namespace that refuses
  chown): on a new workspace it failed while Bit's runtime fetched objects, `EPERM: operation not permitted, chown
  '<workspace>/.bit/objects/…'`. Bit writes an object over an existing one keeping its owner, and ignores a refused
  chown only when the process isn't root. Every script that loads Bit's runtime (`bitx run`, `env get`, the build
  pipeline, the env probes, the env host) now takes a chown the system refuses (EPERM, EINVAL, ENOSYS) as done, as
  Node tools do for a non-root user; any other error is kept.
- `bitx run` no longer fails with "failed loading file … The Source object is missing from the local scope" after
  `env set` moved a component to an env's latest version. Commands that fetch main's heads (`env set` and `aspect set`
  without a version, `show --remote`, `status`, `import`, `checkout`, lane commands) wrote a new head's version to the
  local scope without its files. Bit's runtime loads the env from there and doesn't fetch files for a version it
  already has. A new head now comes with its files, and a head whose files don't come isn't written. In a scope an
  older bitx left like that, `run`, `build` and `env get` fetch the files Bit's runtime finds missing, and `env set`
  and `aspect set` to a latest version fetch that version's. `bitx import <id>@<version> --objects` also repairs it.
- The bit.cloud token is no longer readable by other users of the machine. Without the OS credential store
  (`BITX_KEYCHAIN=1`), `bitx login` and `bitx config set user.token` keep the token in bitx's global config, which was
  written 0644 in a 0755 directory. bitx's config, its global remotes and the signing key's file are now written
  through a temporary file created 0600 and renamed over the old one, so a file an earlier bitx left 0644 is 0600
  after the next write. A config directory bitx creates is 0700. The one-time import of the classic CLI's config,
  which copies its token, is written the same way. `bitx login` creates ~/.npmrc 0600, as npm does; an existing one
  keeps its mode unless others can read it, and then becomes 0600.
- Bit's runtime (`bitx run`, `bitx build`, `bitx env get`, the env data probes) now gets the token `bitx login`
  saved, as BIT_CONFIG_USER_TOKEN. It used to get a token only from the environment or `--token`, and otherwise read
  the classic CLI's own config, which may hold an expired token or none. bit.cloud then refused its fetches, shown
  as "the remote scope … was not found", until the user also ran `bit login`. A token from the environment still
  wins, nothing is passed with `BITX_BIT_CLOUD=off`, and the classic CLI's config is never written. When `bitx run`
  or `bitx build` fails that way (or with a 401 / 403), a hint suggests `bitx login --refresh-token`.
- `bitx login --help` said the token is saved to "Bit's global config". It says where it goes: bitx's global config,
  or the OS credential store with `BITX_KEYCHAIN=1`.
- `bitx sign --push` no longer leaves a tagged version's build "pending" on Bit Cloud: it named each component to
  bit.cloud by its Version hash (`id@<hash>`), and bit.cloud's sign step, run after it stored the objects, failed on a
  tag's. A version is named as legacy names it - as it was asked for, else its tag, a snap by its hash. When bit.cloud's
  sign step does fail, the error says the objects were stored and the sign step failed (still exit code 1, as legacy),
  instead of "0 components stored, export again".
- `snap` and `tag` no longer write a version whose env isn't core or a workspace component and has no version from
  anywhere: an env set in variants or component.json as `"env": "<scope>/<env>"`, or a `.bitmap` key with its
  `@version` dropped. As in Bit, an installed env is recorded at its installed version. One that isn't installed is
  the `ExternalEnvWithoutVersion` issue, and `bitx env set <component> <env>` pins it at its latest version. Until now
  such a version reached bit.cloud, which refused it only when storing the export it had queued, and the scope's
  export queue stayed busy for everyone.
- bitx never writes a version that bit.cloud would refuse to store. Every check of Bit's version validator runs
  before `snap` and `tag` write a version, with Bit's own error messages: component ids without a version, file
  paths and names, duplicated files, extensions and artifacts, dependencies and flattened dependencies, package names,
  overrides, parents, the env and dependency-resolver data, and the schema's fields. A refused snap names the
  component, lists every failed check and says how to fix it, and nothing is written. Every other command that writes
  a version runs the same check.
- `export` runs the same checks on every version it's about to send, before it creates a scope or uploads anything.
  This includes versions made by an earlier bitx. It lists each invalid version with its failed checks and how to
  redo it (`bitx reset <component>`, fix, snap, export). `bitx export --check` (hidden) runs only these checks. It
  contacts no remote, writes nothing, and prints `RESULT: ok, N versions checked` or the failures.
- A component no longer records itself as one of its own aspects, as in Bit. This happened to an env when a
  workspace.jsonc variant set the env as an aspect on `*`. bit.cloud refused such a version because the aspect was
  missing from its flattened dependencies.
- `export` of many interdependent components no longer spends minutes before it sends anything. It loaded each
  dependency's head once for every dependent that depends on it. With 500 components, preparing the export went from
  75 s to under 1 s.
- When bit.cloud refuses an export because a version is invalid, `export` no longer says it "can be run again".
  Exporting again would fail the same way. When a later export is queued behind this workspace's own failed export,
  `export` says so and asks you to have bit.cloud support release it. It no longer says bit.cloud will complete the
  export.
- `run` no longer fails with "unable to import the following component(s): … the remote scope … was not found" after
  `lane merge main` (or a checkout) moved the app to a newer version. The version came without its dependency graph,
  so Bit's runtime imported it again from its scope, which fails where the runtime has no token for that scope. A
  version the workspace moves to now comes with its dependency graph.
- `install` names each package variant after the peer versions it links. A variant a stored dependency graph recorded
  could keep that name after its optional peers resolved to other versions (a `vite` slot named after `@types/node` 18
  linking 22), or after its peer was laid out as another variant (a `css-loader` slot naming postcss 8.4 inside its
  webpack group, linking the webpack built with 8.5), or after its peer was laid out where nothing provides one of that
  peer's own peers (a `webpack-dev-middleware` slot naming postcss 8.4 inside its webpack group, linking the webpack
  built with no postcss). Installs made before are planned again.
- Python, Java and Rust components in real repositories:
  - `bitx build` of a Cargo workspace whose root is a crate no longer fails with "File name too long": the root
    crate's build copied the repository, its earlier build output (under `node_modules/.cache`) and the other crates
    into itself, deeper each time, and kept its own `[workspace]` table (a second workspace root). It now takes the
    crate's own files, as `cargo package` does (not `.git`, not a folder holding another crate; a link to a folder is
    reported, not copied), and every crate is a member of the workspace its build lays out (a fuzz crate's own
    `[workspace]` too).
  - `bitx build`, `ci verify` and `bitx sign` no longer send a Maven or Gradle build's root component through its
    env's pipeline (`build` loaded Bit's runtime for it, a 2 GB download on a fresh machine). It has nothing of its own
    to build: its modules' builds build with it.
  - `bitx compile` compiles a Python project, crate or Java module at the workspace's root (a single-project
    repository's), which it skipped. A root Python project's compile takes its own modules, not the repository's test
    fixtures, other projects or ignored files. A file edited within a second of the last compile is compiled again
    (compileall took it for up to date, a syntax error and all).
  - `bitx test` runs each Python project's tests from the project's own folder, as `pytest` there does: tests and
    code reading files relative to it (a settings file) failed when run from the workspace's root. A file under a
    folder named like a test file (`tests/test_apps/app.py`) is no longer taken for a test file, in Python and Java,
    and a project at the workspace's root no longer runs the tests of a project in a folder under it as its own. A
    project whose test files collect no test (fixtures only) passes when the others' tests ran.
  - `bitx install` installs a Python project's `test` and `tests` dependency groups, as it did its `dev` group and
    `dev` / `test` / `tests` extras: pytest kept in a `tests` group wasn't installed, and `bitx test` didn't run. A uv
    workspace's `uv sync` takes the ones its projects define too.
  - `bitx run` runs a Python web service that declares no script (`[project.scripts]` or Poetry's) with its
    framework's own server, by its runtime dependencies: Flask's `flask --app <package> run` (the package named after
    the project first), FastAPI's `fastapi run` (else uvicorn), Django's `manage.py runserver`.
  - A Python library that also ships a command (`[project.scripts]`), and says it's a library by its classifiers
    (`Typing :: Typed`, `Topic :: Software Development :: Libraries`), is a library, not an app.
  - bitx's own `workspace.jsonc` and `bit.lock`, not committed yet, its local scope in `.bit` and its caches in
    `node_modules` no longer show the component at the workspace's root as modified.
- `sign` now records the test results of JavaScript components it builds natively, as Bit does: each tested
  component's results go into its build data, with its JUnit report as an artifact, so the component's Tests tab on
  Bit Cloud shows them. Failing runs are recorded too. Components without tests are unchanged.
- `bitx app list` and `bitx run` took an app's name from the first `name:` anywhere in its app file, so a file with a
  named helper object above the app options (a dev-server middleware, a plugin config) registered the app under the
  helper's name and `bitx run <app>` failed with `no app named`. The name, `applicationType`, `appName` and port are
  now read from the object the file exports (`export const X = {…}`, `export default {…}`, `X.from({…})`,
  `new X({…})`), its own properties only, as Bit does; a file without one keeps the old lookup.
- Reading a Python package's API no longer takes minutes, or hangs `tag` and `ci pr`, on packages whose modules
  import from each other many times (click took over 5 minutes, flask over a minute; both now take under a tenth of a
  second). Each module is read once, and an import cycle no longer loops. If reading an API still takes over a
  minute, it stops and says so: `tag` asks for the release type (`--patch`, `--minor`, `--major`), and `impact` and
  `api --diff` say the API wasn't compared, rather than reading it as empty.
- Python versions written the PEP 440 way (`9.0.0.dev`, `1.2.3rc1`, `1.0a2`, `2.0.post1`) are understood. A project
  is no longer tagged from 0.0.1: `1.2.3rc1` reads as `1.2.3-rc.1`, `9.0.0.dev` as `9.0.0-dev`, `1.0a2` as
  `1.0.0-alpha.2`, and its first tag is the release (`9.0.0`). A post-release such as `2.0.post1` reads as `2.0.0`
  (`2.0.0+post.1`), so the next tag comes after it (`2.0.1`) rather than before it.

## [0.1.0-beta.5] - 2026-12-23

Speed and install correctness from large workspaces since beta.4. `lint` lints envs side by side, `run` starts without
loading every component, `import` writes objects and files side by side, `check-types` shares one program across
directory tsconfigs, and `tag` skips dependents whose dependencies only added exports. `bitx run` and `bitx start` idle
at a fraction of the CPU. `install` plans faster and the same way every time, keeps env peers within their envs'
ranges, re-checks the links it made before saying "already up to date", and prints a shorter summary. The first
`start` after an install no longer waits on every env. Builds stop with the reason when an env can't load, and
`--reuse-capsules` arrives on `build`, `sign` and `ci`.

### Known issues

- An env's custom build tasks (and an env's preview or an app's `build_application`) don't run in `bitx sign` yet.
- In a hoisted install, a version a component pins (different from the root's) isn't given to its build capsule.
- In release-pull-request mode, the settled bit.lock isn't committed back to the default branch; the next release pull
  request's commit carries it.

### Changed

- `lint` lints the envs side by side in several env hosts instead of one env after another.
- `run` passes Bit the workspace's component package names instead of loading every workspace component to get them:
  the app starts about 3x sooner on a workspace of 528 components.
- `run` and `start` use much less CPU while idle: bitx's backup file poll skips `node_modules` and doesn't follow
  links, and a dev server that watches by polling leaves the package store (`node_modules/.pnpm`, Bit's runtime) out
  of its watch. The workspace's component packages and sources are watched as before.
- `tag` doesn't compare the dependents of a component whose changed dependencies only added exports.
- `install` prints a concise summary, with the detail behind `--verbose`: one line for envs bitx can't load, held-back
  versions once, and peer conflicts grouped per env.
- The first `bitx start` after a `bitx install` no longer waits to ask every env how it previews (seconds per env:
  about 15 s on a workspace with 179 components and 5 envs, against under a second after). The answers are kept when
  the install resolved the same packages, and the install's background step asks the envs when it resolved others;
  a start meanwhile waits for those answers instead of asking again. `bitx.log` has each step of start's loading,
  with its time.
- `~/.bitx/logs/bitx.log` has the warnings and errors of bitx's Node hosts: the build host (an env Bit couldn't load),
  the env host, and `start`'s preview dev servers - their bundlers' compile errors, a preview that failed or an env with
  no preview server of its own, an uncaught exception with its stack. It also has a compile's errors, one line per env.
  Each is a message with the host's name, redacted, at most 2 KB and 20 lines, and at most 40 per host. A repeated
  message is logged once. A host that prints no warning adds nothing. The preview servers' output still goes to
  `node_modules/.cache/bitx/start.log`, and the env host's still goes to the terminal.
- A snap or tag on a machine with nothing cached (a fresh CI runner) no longer starts Bit's runtime to ask an env for
  its build tasks when the env's version already says: snapping or tagging an env component now stores its answer for
  the components on it (their build tasks, dev patterns, package.json props) on its version, and their snaps read it.
  An env version without it (a legacy-tagged env, an env changed since) is asked as before.
- `bitx install` asks the workspace's envs for their build tasks in the background after it finishes (not in CI), so
  the first snap doesn't wait for them; a snap started meanwhile waits for those answers instead of asking again.
- `bitx ci init` (template v8) caches `~/.bitx/env-data`, the envs' answers, between runs on every CI provider.
- `import` writes the fetched objects and the components' files side by side instead of one after the other, and
  reads `.bitmap` once instead of again for each component: importing a scope of ~150 components (3,400 objects,
  2,700 files) takes about a third of the time it did on a busy machine. What it writes is unchanged.
- `install` sweeps the components' broken links and commands (left by packages it removed) side by side, not one
  component at a time: faster linking on a large workspace under `rootComponents`.
- `install` plans faster on a large workspace again: it reads each package's manifest from the store once per pass, side
  by side (the bit.lock entries' check and the plan's own check read the same thousands of manifests one at a time),
  looks the bit.lock entries up in the store side by side, and judges each package range many components declare once
  when resolving peers and choosing what to resolve. On a workspace with about 7,000 packages, re-planning is back to
  beta.4's speed.
- `install` no longer prints "N type-only peer mismatches - nothing breaks at runtime": there's nothing to do about
  them. `install --verbose` still lists them.

### Fixed

- `install` never asks a registry for a `file:` or `link:` version.
- `install` keeps the dependencies of packages only a stored dependency graph describes.
- Stored dependency graphs are portable between machines, and a seeded mirror pin resolves again.
- `build`: the package copies made since 0.1.0-beta.4 no longer break Jest (a haste module collision) or a component's
  imports of its own package.
- `compile` loads env compilers without Bit's core aspects: no false "failed to compile" on the first import.
- `install` plans the same packages every time. Under `rootComponents`, the variant of a package that a component's env
  peers give it could be named with its peers in either order (`x(@types/node@22)(jsdom@24)` or
  `x(jsdom@24)(@types/node@22)`), depending on the order the env's peers were read in, which changed from run to run:
  the same install laid out one package twice, and the number of packages changed with no change to the workspace. A
  variant's peers are now always in pnpm's sorted order, and an env's peers are read in name order. A workspace
  installed before is planned again once.
- `sign` (and `update-dependencies` / `_tag`) no longer refuses components whose pipelines have tasks bitx doesn't run
  natively (an env's preview, an app's `build_application`, an env's custom tasks): it builds them through Bit's
  runtime, their whole pipeline as `bitx build` and `ci merge --build` run it, and records the build on each version as
  legacy's sign does: the pipeline report, artifacts and aspects data, a failed build's too. Components whose whole
  pipeline is native are still built natively; `--partial` still builds natively only, skipping the rest.
- `sign` loads the components' own aspects before it builds them through Bit's runtime, as legacy's sign does, so an
  app whose type a non-core aspect registers is built (`app-build-<name>` artifact, application data). An aspect that
  can't be loaded, or an app build_application builds nothing for, fails the sign instead of recording `succeed`.
- `sign` stops at the install when packages can't be resolved, listing them, instead of failing later in the build
  (`--partial` goes on, as before).
- Components on an old aspect env (a `*.main.runtime.js` provider calling `babelCompiler.createTask()`) build with
  their own env again, not with `teambit.harmony/node`. Bit's compilers no longer have `createTask`, so the env's
  provider threw and Bit never loaded it (`NonLoadedEnv`): its components compiled as Node TypeScript, with errors
  such as React used as a UMD global or a missing `lib`, and `bitx compile` followed on purpose. bitx now gives the
  compiler `createTask` back wherever it loads envs through Bit's runtime (build, env data, `env get`, `run`), so the
  env loads and its own Babel task runs. The Babel plugins and presets such an env names in its options object (which
  Babel resolves from the workspace root) resolve from the env's own package, then from pnpm's hidden hoist, when the
  root doesn't have them; a name the root resolves is left as it is.
- `bitx build` (and `snap`/`tag --build`, `ci`) stops before any task runs when Bit's runtime can't load a
  component's env, naming the env, its components and the error Bit's loader swallowed. It used to warn and build
  those components with `teambit.harmony/node`'s pipeline, a TypeScript compile and type check with another env's
  tsconfig and types: hundreds of errors from the wrong env, or a passing build with the wrong output.
  `BITX_BUILD_ENV_FALLBACK=1` keeps that behavior.
- `ci pr`, `ci run` and `ci init` name the CI lane (and the token's scope) after the one scope every component in
  `.bitmap` is in when workspace.jsonc has no `defaultScope` or has `bitx init`'s placeholder `my-scope`, and say so,
  instead of a `my-scope/<branch>` lane or an error. Components in several scopes still need `defaultScope` set.
- `install` links a component's own version of a package in its directory when the component starts declaring a
  version other than the root's that the install already lays out for another package (a lane switch or a manifest
  change that leaves the packages as they were). It said "already up to date", and Node resolved the root's version.
- `install`'s "already up to date" check confirms that the links the last install made (the root's, and components'
  own versions in their directories and packages, and the commands in the root's and components' `node_modules/.bin`)
  still point where it put them. A link deleted or repointed since is linked again, without planning the install again.
- `install` in a workspace of imported components no longer plans everything twice on every install: the other versions
  of a workspace component that its dependents' stored graphs record (no integrity - never laid out from the store) no
  longer wait to be read as aspects. A repeat install is "already up to date".
- `install` leaves the workspace up to date when the registry has no such package as a dependency (404, 410): the next
  install asks for only that package again - "already up to date" while it's still not there, said again; installed
  once it's published - instead of planning everything to ask once more. Other answers (a version or range not there,
  not allowed, too new for the release-age policy) still plan again.
- `install` on a fresh machine resolves a bit.lock entry recorded without a dependency its package declares, as a warm
  machine does: the entries' packages are fetched before they're judged (it was laid out without the dependency, and
  reported as "planned without a dependency they declare").
- `install` no longer links a published component package with what the component depended on in the workspace that
  snapped a dependent (its dev packages included): it gets what its package declares.
- `check-types` checks a file with the root `tsconfig.json` only when that config takes it in (its `include` or
  `files`, minus `exclude`) or an included file imports it; other files are checked as if it weren't there, as Bit's
  tsserver does. It reported strict-mode errors on components outside the config's `include`, and missed the
  `esModuleInterop` ones. Such a file is checked as in tsserver's inferred project: its types and `react` come from its
  nearest node_modules, and it doesn't see another loose file's global declarations or Bit's generated global types.
- `check-types` is faster in workspaces with Bit's directory tsconfigs: the directories whose tsconfig only extends
  their env's share one TypeScript program (a 90-component workspace: 6 programs instead of 50).

### Added

- `ci init` lists the component issues the workspace already has that would fail every CI run from the first
  (dependency cycles, relative imports between components, and the like) and, with `--ignore-existing-issues` or a yes
  on a terminal, adds them to workspace.jsonc's `teambit.component/issues` `ignoreIssues`, saying what it added.
  Nothing is ignored without one of them.
- `--reuse-capsules` on `build`, `sign`, `ci verify` and `ci pr`/`ci merge --build`, as in legacy Bit: build once, edit
  files in the build's capsules by hand (a dependency in their node_modules, an env's code, a config), then build
  again on them as they are - no package store clone, no relink, no component file rewritten, and no task cache read
  or written. It names the capsules it reuses, and fails when there's no earlier build. `sign --reuse-capsules` builds
  in the workspace the last `sign --keep-workspace` kept; with none kept, it warns that the flag is ignored and signs
  as without it.

## [0.1.0-beta.4] - 2026-12-21

Fixes found on large customer workspaces since beta.3: `snap --detach-head` keeps dependents' heads, `deps get` lists
every dependency, `check-types` runs without `@teambit` packages and with Bit's options on core envs, and `ci merge`
never tags a component's older files. Builds can reuse test and compile results for components whose inputs didn't
change (opt-in). Windows: installs retry a registry response cut off part-way, the build's cache is reused across
workspace paths, and background work holds its lock before the next command runs. Python, Java and Rust gain `run`,
`lint`, Java `sign` and `import` (alpha).

### Known issues

- An env's custom build tasks don't run in `bitx sign` or `bitx build` yet.
- In a hoisted install, a version a component pins (different from the root's) isn't given to its build capsule.
- In release-pull-request mode, the settled bit.lock isn't committed back to the default branch; the next release pull
  request's commit carries it.

### Added

- `sign` builds a Java module from its version alone, with Maven or Gradle: each version of a module records the
  workspace modules it builds with and the root build it needs (the poms above it and its parent chain; Gradle's
  settings, root script, version catalogs, included builds and `buildSrc` - never `gradle.properties`), and sign lays them
  out as they are in the repository - the settings and `<modules>` kept to what's there - and builds a jar. On
  apache/maven, its modules sign under the repository's own checks (license headers included). Paths a
  version's graph names are only laid out inside sign's workspace (a Version is a scope's data). Known limit: each
  module's graph carries its own copy of the root build files it needs (included builds and buildSrc included).
- `import` of a Java module into another workspace: the modules it builds with come along, its parent pom is
  written next to it and pointed at, and the modules join the workspace's Maven or Gradle build (an aggregator pom
  when it has none).
- A Java repository whose root is only its build (an aggregator pom, Gradle settings) tracks the root as its
  workspace-root component (legacy's `bit add . --root`): the root pom, `.mvn`, settings, build-logic and the shared
  files its modules build with (apache/maven's modello templates). Each module's version records the root's, and
  sign lays it out under the module; editing a root file tags the root, not every module.
- A Java build doesn't have to be at the workspace root: each module builds through the nearest root pom or Gradle
  settings above it (a `backend/` folder in a polyglot repository).
- `run` runs Python, Rust and Java apps with their own toolchain: a binary crate with `cargo run`, a Python project's
  `[project.scripts]` entry (`uv run`, else installed into the workspace venv first), a Java module's main class
  (Gradle's `run` with the application plugin; Maven's compile and runtime classpath, then `java`). A Java module
  with a main method nothing imports is an app. A binary
  crate is an app `run` lists in every workspace. Each runs in its own process tree, stopped with bitx.
- Kotlin Multiplatform modules: their API and the classes they provide are read from every main source set
  (`src/commonMain`, `src/jvmMain`, …), an `expect`/`actual` pair once. A Gradle module's version also comes from the
  root build script, or the one version the build's convention plugins set (okhttp's `build-logic`).
- `lint` lints crates, Python projects and Java/Kotlin modules with their languages' own linters, as the
  repository configures them: `cargo clippy`; ruff - its findings errors when the repository configures it
  (`[tool.ruff]`, `ruff.toml`), its default rules as warnings when it's only installed; the checkstyle, ktlint or
  detekt plugin the module's Maven or Gradle build applies. `--fix` runs their fixes (ruff's, clippy's). A component
  no linter ran for is named with the reason (none configured, one not installed and how to get it); a build tool
  that failed before linting shows its last lines. Nothing is installed. A tracked
  crate is linted by clippy in every workspace (Rust is always on), a JavaScript `.bitmap` one included; a linter that
  fails on its own (a manifest it can't read, a config error) fails lint, never "clean"; `lint --json` lists what
  wasn't linted under `skipped`.
- The Python, Rust and Java templates write a README (their docs page in `start` and on bit.cloud).

### Changed

- Opt-in (off by default): `bitx build` (and `ci verify`, `ci merge --build`) can run the env's tests only for the
  components whose inputs changed, with `BITX_TEST_CACHE=1` or `"testCache": true` under
  `teambit.workspace/workspace` in workspace.jsonc (`BITX_TEST_CACHE=0` turns it off for a run). Inputs: their
  files and the files of the build's components they reach. The others get the results their tests gave before,
  and legacy's tester task writes their junit reports and results from them. A failed test is never reused, and
  `--no-cache` runs every test. Lint and preview reuse stay on by default.
- Opt-in (off by default): `bitx build` can compile only the components whose inputs changed and their dependents,
  with `BITX_COMPILE_CACHE=1` or `"compileCache": true` under `teambit.workspace/workspace` in workspace.jsonc. The
  others get back what their compile wrote before (`dist`, declarations, build info), byte for byte as an uncached
  build writes it, before their dependents compile. This applies to the TypeScript, Babel and MDX compilers from
  their own `@teambit` packages. Still compiled every time:
  - another env's compiler;
  - an env that runs code outside its own dir that isn't an installed package's (a Babel plugin, a TypeScript
    transformer - another workspace component's, a file elsewhere on disk, one an installed loader loads), however
    it's loaded (require, import(), Babel by name or path); bitx records every module the build's Node resolves, which
    needs Node 22.15 or 23.5 on - with an older Node nothing is compile-cached;
  - an env whose Babel options load a config file that is code (`babel.config.js` and the like; a JSON one is an
    input) or `.babelrc` files, or name a pattern or a dir too big to hash, or whose browserslist config extends
    another;
  - a component whose project references reach another env's capsule that env's TypeScript build writes differently.

  An env's TypeScript build whose capsules resolve an automatic `@types` name differently (one capsule's own
  `@types/jest` against the capsules root's, say) is reused only for all the components it compiles together:
  TypeScript's build mode resolves a `/// <reference types>` in a package its projects share once for all of them,
  so a component compiled alone could get another program than in an uncached build.

  Inputs besides the components' files: the env's dir, the files the compiler's config names outside the capsules
  (the tsconfig `extends` chain, absolute paths, a Babel plugin's file options - by content), browserslist's config
  files (from the workspace and the capsules root up), the packages in every `node_modules` above the capsules root
  (TypeScript's automatic `@types`), and Node's version. A compile with a custom Babel plugin or TypeScript transformer
  runs again after a version bump. Not guarded: what an installed third-party plugin or transformer reads from disk
  at compile time, and an in-place edit of a package under a `node_modules` that keeps its version. A failed compile
  is never reused.
- Every task the build's cache keeps (tests, lint, preview bundles, compile output) is keyed on the whole
  environment, but for variables that change from run to run, terminal to terminal or branch to branch and can't
  change a result: another value of any other variable is a miss. Left out: a shell's, a terminal's or a coding
  agent's session (`*SESSION*`, `CLAUDE_*`, `HOSTNAME`, `TMPDIR`, terminals' own variables), an IDE's or a shell's
  interactive tools and login (`EDITOR`, `VISUAL`, `PAGER`, `LESS*`, `GIT_ASKPASS`, `GIT_EDITOR`, `GIT_PAGER`,
  `MANPATH`, `COMMAND_MODE`, `Malloc*`, `USER`, `LOGNAME`), version managers'
  per-shell state (`FNM_MULTISHELL_PATH`, also as it appears in `PATH`; `__MISE_*`, `DIRENV_*`), tokens and secrets
  (`*_TOKEN`, `*_PASSWORD`, `*_SECRET*`, `*ACCESS_KEY*`, `*_JWT*`, `CI_REPOSITORY_URL`), `*_UUID`, CI run metadata
  on GitHub, GitLab, Bitbucket, Azure Pipelines, Jenkins, Buildkite and CircleCI (run, job and pipeline ids and
  numbers, commit SHAs, messages and timestamps, runners and agents, who started it), branch refs and merge or pull
  request ids (so branches share results; tags are still keyed), and bitx's own cache and output switches. The full
  list is in docs/migration-reference.md. `BITX_TASK_CACHE_DEBUG=1` logs the names of the variables an environment
  differs in from the nearest one seen before (bitx keeps the last 16 environments' names and value digests, never
  the values). `"taskCache": false` under `teambit.workspace/workspace` turns the whole cache off for a workspace;
  with the cache off (that, `BITX_TASK_CACHE=0` or `--no-cache`) none of its work runs.
- Test and lint results are also keyed on the files the tester's and the linter's config names outside the
  capsules, the env and installed packages (a Jest config's `setupFiles`, `globalSetup`, transforms, module mappers,
  a snapshot resolver; ESLint's plugins and `parserOptions.project`), by content. A config naming a pattern
  outside those, or one that is a function or TypeScript bitx can't load, isn't cached (an `.mjs` config, as
  Vitest's often is, is loaded with `import()`). Not keyed: a file a test
  reads at run time from outside its component (a fixture by a path from `process.cwd()`), the OS time zone and
  locale when `TZ`/`LANG` aren't set, and an undeclared dependency reached only through the capsules root's
  `node_modules`. Test and lint results survive a version bump, so a spec asserting its own package.json version
  can be served from before a tag. `build --no-cache` or `"taskCache": false` is the way out for any of these.
- A missing tool says what needs it and how to get it on this OS (Node, cargo, Python, uv, Maven, Gradle, a JDK -
  checked before Maven or Gradle run, macOS's java stub not counted). Installing a uv workspace without uv says so,
  instead of pip failing on its workspace sources. A repository's `./gradlew` or `./mvnw` without its executable bit
  (checked out from a version) runs through `sh`.

### Fixed

- `build` compiles each component against one copy of each type library. A build could load two copies of
  `@types/react` in one TypeScript program (TS2786, "Element is not assignable to ReactNode" in dependencies'
  sources): the build root took the components' declared `@types` version while the packages it holds (a UI library
  peering on `@types/react`) stayed bound to the workspace's copy, a component's own package stayed bound to the
  workspace's copy, or a component kept a nested copy the install had left it while the packages it uses resolved
  the root's. Now a package whose declarations reach another copy is bound to the copy its component builds with -
  the install's variant of it, else a copy the build makes - as legacy's install binds peers; a dependency only a
  package's code uses doesn't count, and one its declarations import without depending on it gets the copy linked
  beside it. A leftover nested copy gives way to the root's, and a swap the build can't keep,
  or a declared copy another component's types conflict with, is a warning naming the versions. The build's task
  cache keys a package the build root fetched or made by its name, version and the type libraries it's bound to, so
  a build binding it differently doesn't reuse another binding's test, lint or compile results.
- Windows: a command right after one that left work running in the background (a `bitx switch`, a lean
  `bitx lane import`) could run before that work held its lock, and race its writes to the local scope; a copy of the
  workspace taken then could fail on the lock file. The command that starts background work now returns only once
  the work holds the lock, as on macOS and Linux.
- `bitx run` behind an HTTP proxy (an agent sandbox whose only way out is a proxy): Bit's runtime ignored
  `HTTPS_PROXY` and bitx's own `bitx config set https_proxy`/`proxy` for its scope requests (it passes an agent of its
  own and reads only legacy Bit's config file), so its first request to bit.cloud failed with `EPROTO … wrong version
  number`. Bit's engine - the Node processes bitx loads Bit's framework in: `run`'s app host, the env data probes,
  and the build pipeline's host of `tag`/`snap` (with the build tasks it runs in-process) - now sends its `https`
  requests through bitx's proxy - Bit's config, else `HTTPS_PROXY`/`ALL_PROXY`/`HTTP_PROXY` in either case - with the
  credentials in the proxy URL sent as Proxy-Authorization on CONNECT, `NO_PROXY` (`proxy.no_proxy`) hosts and
  loopback (`localhost`, `127.x`, `::1`, `0.0.0.0`) direct, the TLS settings of the request's own agent kept, and the
  request's abort, `destroy()` and `timeout` honoured while the proxy hasn't answered. The proxy (its credentials) is
  put only on the commands that start those processes, never in bitx's own environment, and they take it out of
  theirs: every other process - what the engine starts (your apps' servers), the env host,
  `start`'s dev servers, package-script apps, test and lifecycle scripts, toolchains - is left as it was. (Code that
  runs in-process in the engine - build tasks, in-band tests - can see the proxy and its credentials; the engine's
  child processes don't get them. With no preload to load, the engine gets no proxy either.)
  `BITX_NODE_PROXY=all` sends every Node process's through the proxy, `BITX_NODE_PROXY=off` turns it off. A request
  Bit's own proxy agent sends (legacy's config naming a proxy), or an agent that connects its own way, is left to
  it. `NO_PROXY` has no CIDR ranges (`10.*` and `192.168.` prefixes work), and a fully qualified `example.com.` is
  `example.com`, in bitx's own requests too (an entry `internal.` no longer matches every host starting with it).
  bitx's `network.ca` isn't passed on: a proxy that re-signs TLS needs its CA in `NODE_EXTRA_CA_CERTS` (or legacy's
  `ca`/`cafile`). A request the proxy refuses (a 407: the credentials) names the proxy, its password hidden, and with
  a proxy set a TLS connection answered in plain HTTP says which proxy setting to look at, instead of Bit's stack.
- `bitx dependents` of a new component (never exported) answers from the workspace graph - the workspace components
  that use it - instead of refusing with "there is no data about it in the scope".
- `bitx install` asks the registry again for a package's metadata whose response was cut off part-way (the connection
  closed or reset before the whole document came), as it already did for a tarball. Before, it failed the install
  at once with "couldn't resolve <package>: … Peer disconnected".
- On Windows, a build in a workspace at another path (another CI checkout directory, a moved or copied workspace)
  sharing `BITX_TASK_CACHE_DIR` now reuses its cached lint and test results: the workspace's path, as an install
  records it in `node_modules`, was part of every cache key there, so none were reused.
- A Java module's version no longer records the root `gradle.properties` (where a build keeps its signing and
  publishing passwords), and never a file under a `.gradle` folder or Gradle's user home: its graph was uploaded with
  the version even when the file was gitignored. Every root build file it records (settings, root build script,
  version catalogs, poms, included builds and `buildSrc`) now follows the workspace's ignore rules - its root
  .bitignore / .gitignore, `ignoredFiles`, each folder's own ignore file - in a git repository or not, as the
  workspace's file listing does. A Java repository's workspace-root component (a root that is only its build) no
  longer tracks `gradle.properties` or `.gradle/` either.
- `import` of a Java module writes its parent pom only inside the workspace: a parent artifactId that is a path
  (`..`, a root, a Windows drive like `C:\x`) is rejected. `import` also rejects a version whose file paths leave the
  component's folder (`..`, absolute, a drive) before writing any of them.
- `bitx lint` no longer reports a crate clippy didn't finish checking (its build script failed, a dependency didn't
  build) as clean when another crate in the same run had findings: each crate without a checked target in a failed
  run is reported as failed, with clippy's output.
- `bitx ci merge` no longer tags a component's older files when the committed `.bitmap` is behind the scope's heads.
  Its switch to main and checkout to main head moved such a component's `.bitmap` entry to the head and kept the
  older version's files, so the tag released them as a new version, dropping what the head had changed. A component
  behind its head now gets the head's files, merged with what the merged pull request changed; when the two conflict,
  the run stops before tagging and says which components and files.
- The Java templates name their package from the group as a Java identifier (`myscope.pricing` for the default
  scope `my-scope`, which doesn't compile as a package).
- A Python project created or added in a repository of independent projects is found before it's committed (git's
  untracked files count, its ignored ones don't), instead of being tracked with a JavaScript main file.
- `add` of a crate, a Python project or a Java module in a `.bitmap` workspace finds its main file as manifest mode
  does (`src/lib.rs`, the package's `__init__.py`, the module's main class), instead of asking for a JavaScript index.
- The build's task cache counts a dependency outside the build that's compiled only for its declarations (an
  unmodified workspace component that was never exported) as an input of its dependents, as it counts a dependency
  in the build.
- The build's task cache counts the packages the build area resolves for each component as inputs: the `@types`
  versions the build dedupes over its components (another set of components can give a component other type
  libraries) and each component's own versions. A test, lint or preview result made against other packages was
  reused. An npm or yarn install (no package store) counts by its lockfile, `patches/` and each package's version
  (without a lockfile, by each package's files), a `file:` or `link:` dependency by its files. Which other workspace
  components the build builds isn't one of them (the graph keys a component's dependencies). The env's code dir not found turns the cache off for that task.
- The build's task cache (preview bundles, lint results) keeps up to 4 results per component and task instead of one,
  so a build at other inputs (another branch, a revert, a version bump) no longer evicts everything before it. Lint
  results are reused after a version bump, and a new bitx version never reuses an older one's results.
  `BITX_TASK_CACHE_DIR` puts the cache at a stable path for CI (lint results then hit from another workspace path
  too), `BITX_TASK_CACHE_MAX_MB` caps its size over all workspaces (default 1 GB, least recently used first), and
  `--no-cache` on `build`, `ci verify` and `ci merge` turns it off.
- `bitx deps get` lists all of a component's dependencies, as Bit does. A component whose env is a workspace component
  not snapped yet listed none of the env's dependencies, and a workspace component's dependencies outside the
  workspace were expanded from their own objects only: one the local scope had no usable copy of (or an older one)
  was listed without what it depends on, so the list could be far shorter than Bit's (the env's `teambit.*` and
  `bitdev.*` components missing) and show some at a longer depth. They now come from the graph the component's last
  snap recorded, as in Bit, and an older local copy of a dependency is fetched again.
- `bitx snap --detach-head` keeps the head of the dependents it snaps along, as Bit does. A dependent the workspace
  had at an older version than its head got the new snap as its head, on top of the older version, so the versions
  after it dropped out of the head's history (and `export` then refused: "the remote has versions this workspace
  doesn't"). Now the head stays and the snap is the dependent's detached head; a dependent the workspace has at its
  head moves on as before. Detached heads are written in Bit's format (`detachedHeads: { heads, current }`); the
  format earlier bitx versions wrote is still read.
- `bitx check-types` works in a workspace with no `@teambit` packages installed: it type-checks with Bit's own
  TypeScript, as Bit does, where it failed with `ENOENT … node_modules/@teambit`.
- `bitx check-types` checks components on core envs (`teambit.react/react`, `teambit.envs/env`…) that have no
  tsconfig.json with the compiler options Bit's check-types uses for them (TypeScript's inferred-project defaults), not
  with the env's build options: it no longer reports strict-mode errors Bit doesn't (TS2322 on `null`/`undefined`,
  implicit `any`), and reports the TS1259 default-import errors Bit does.

## [0.1.0-beta.3] - 2026-12-18

Fixes found on large customer workspaces since beta.2: `ci verify` runs the tests inside the build pipeline, the
install links ESLint and Prettier plugins at the workspace root, and `ci merge` keeps the `.bitmap` config of
components created on a lane. Bit's runtime loads one copy of each `@teambit` package version.

### Known issues

- An env's custom build tasks don't run in `bitx sign` or `bitx build` yet.
- In a hoisted install, a version a component pins (different from the root's) isn't given to its build capsule.
- In release-pull-request mode, the settled bit.lock isn't committed back to the default branch; the next release pull
  request's commit carries it.

### Fixed

- `bitx ci verify` runs the build pipeline with its tester task in it, as Bit's `ci verify` does. Before, it built
  with the tester left out and ran the tests in a step after the build, so a failed task (an env's compile) no longer
  skipped the tasks after it: they ran and were counted, and one that then threw (a linter missing its plugin) stopped
  the pipeline with no summary and no tests. The tests' results are reported even when a task after them (the
  preview) fails, and a build failing on its tests only (a tester's, or a package's own test script) says which tests
  failed. The tests the build pipeline doesn't run still run after the build, the build failed or not: Python, Java
  and Rust components, and a package built by its own build script without a test script (its env's tests). A
  package's own test script wins over its env's tester, as in `bitx test`: the tester task leaves its component out,
  and its tests run once, by the script.
- Bit's runtime has one copy of each `@teambit` package version. Bit's release lockfile gives 42 core aspects several
  directories at the same version, named by their peers (`@teambit+generator@1.0.1259_…react@19.3.0` and
  `…_868f132a…`), and Bit's own packages linked a mix of them, so one process loaded several `Aspect` objects for one
  id. An app that builds its own Harmony from an aspect list (bit.cloud's `community-cloud`) then got `null` for a
  dependency whose runtime Bit had attached to the other copy: `bitx run` failed with `Cannot read properties of null
  (reading 'registerOnComponentCreate')`. Every link to another copy of a version now goes to the copy the runtime's
  root links, once per runtime, before Bit loads (`run`, `start`, build, lint, test, `env get`). Other versions and
  packages outside `@teambit` are left alone.
- `bitx install` links ESLint and Prettier plugins at the workspace root's `node_modules`, wherever they are in the
  dependency graph, as Bit's own install does (pnpm's `publicHoistPattern`: `@eslint/plugin-*`, `*eslint-plugin*`,
  `@prettier/plugin-*`, `*prettier-plugin-*`; every package with pnpm's `shamefullyHoist`, read where Bit reads it:
  `pnpm-workspace.yaml` or `PNPM_CONFIG_SHAMEFULLY_HOIST`, not `.npmrc`). An env's ESLint config that uses a plugin
  without declaring it no longer fails to load it ("Failed to load plugin"). Packages the root links itself keep their
  versions; for a plugin in several versions, the version is the one pnpm's hoisting walk reaches first. bit.lock
  doesn't change; the first install after upgrading lays out node_modules again.
- `bitx ci merge` keeps the `.bitmap` config of components created on a lane. When the workspace was on a lane, the
  merge turns the lane's components into new components on main, and it rebuilt their `.bitmap` entries without
  their config: an env or dependency set after the lane's last snap (`bitx env set`, `bitx deps set`) was lost, and
  the component was tagged on main with the lane snap's config instead, its env falling back to
  `teambit.harmony/node`, with no error.

## [0.1.0-beta.2] - 2026-12-17

Fixes found on large customer workspaces since beta.1: components' own pinned versions of component dependencies,
partial builds' type declarations, builds whose capsules took the workspace root's `@types`, a JUnit report missing a
crashed tester run, private packages bit.cloud's registry answers HTTP 400 for, and Bit's preview and templates from
bit.cloud's registry over a company registry. Installs ask the registry for each package's metadata and tarball once.

### Known issues

- An env's custom build tasks don't run in `bitx sign` or `bitx build` yet.
- In a hoisted install, a version a component pins (different from the root's) isn't given to its build capsule.
- In release-pull-request mode, the settled bit.lock isn't committed back to the default branch; the next release pull
  request's commit carries it.

### Fixed

- `bitx install` fetches each package's registry metadata once per install. Before, a package asked for in ranges
  that the first one's versions didn't cover (ansi-styles ^4, then ^3) was fetched again, and each resolve pass and
  integrity lookup fetched its own copy. The metadata is kept in the system's temporary directory while the install
  runs (on disk rather than in memory; removed when it ends, and an interrupted install's is removed by the next), and
  a registry failure that may pass (no answer, a rate limit, a server error) is still asked again.
- `bitx install` links a component's own version of a component dependency outside the workspace (runtime or dev)
  that the workspace's version doesn't satisfy, even when other packages peer on it: an old theme at 0.0.29 while the
  workspace root has 2.x. The component's dependencies that peer on it get the variant built against its version, as
  legacy's per-component install does, whatever their peer range (`~0.0.27` or `>=0.0.27`). Before, every dependency
  got the root's version and the component's preview failed on a file only the old version ships. Packages that only
  reach the theme through another package get the component's version too. In the hoisted layout those packages are
  copied into the component's folder, next to its version. The first install after upgrading lays node_modules out
  again (bit.lock doesn't change), so a workspace installed by an earlier version gets the fix without a dependency
  change.
- A first `bitx install` resolves a component's own pinned version that the other components' version doesn't
  satisfy. Before, only the next install resolved it, and updated bit.lock.
- A package variant built for a component's own peer versions no longer names one peer twice
  (`jest@29.7.0_@types+node@12.20.4_@mdx-js+react@1.6.22_@types+node@12.20.4`).
- A partial build (`bitx build <id>`, `bitx snap --build`, `bitx ci merge --build`, `bitx ci pr --build`) now type-checks
  against a dependency it doesn't build even when it can't use that dependency's published package: offline, with a
  company registry it has no credentials for, or for a dependency that is new, modified or never exported. This
  removes beta.1's first known issue. The build used the workspace copy, which has no type declarations, so a
  dependent whose types point at the dependency's `dist/*.d.ts` failed with TS2724 or TS2305. Now the build compiles
  such a dependency first, with its own env's compiler, as legacy's compiler task compiles its dependency capsules.
  Only the compile runs on it: no tests, lint, preview or packing, and it isn't packed or snapped with the build. If
  its compile fails, the build fails as legacy's does: the compile task fails with the error on that dependency, the
  tasks after it are skipped, and its dependents are still compiled, against its source. The published package is
  still used whenever it can be. Compiling these dependencies adds their compile time to the build: one compile run
  before the build's own, once per env they use (a few seconds each; on a large workspace offline, 16 dependencies
  over 4 envs took about a minute).
- `bitx build --log <id>` (and the other bitx commands, such as `test` and `snap`) builds `<id>` with the log on.
  `--log` takes the next argument only when it is a log level (`fatal`, `error`, `warn`, `info`, `debug`, `trace`,
  `silly`, `profile`), as legacy's logger reads it, so a component named like a level is taken as the level, as in
  legacy (`--log=info <id>` keeps it). Before, any next argument was taken as the level and the build ran on the
  default selection, as legacy's own argument parser still does. Commands bitx passes on (`bitx git …`, an aspect's
  own commands) keep their arguments as given.
- A workspace's links to Bit's core aspects whose directory is gone from Bit's runtime are re-pointed when Bit or the
  workspace's envs load (build, lint, test, start, compile, run, `env get`), instead of a warning that they point to a
  Bit install that isn't on this machine and envs that need those aspects failing to load. Updating the runtime to
  Bit's release lockfile names each package's directory by its peers, so another workspace's links kept the old names
  until its next `bitx install`; node_modules copied from a home whose runtime has the other layout broke the same
  way. Each link goes to the runtime's own copy of the package, as `bitx install` links it, when it's the version the
  link named. Links into an earlier bitx runtime, or at a version the runtime doesn't have, are now named as such,
  with `bitx install` as the fix.
- `bitx test --junit` reports a tester run that fails before it reports any spec file (an env's Jest config that
  throws, a Babel version check, a crash). Each of the run's spec files is now an error test case carrying the
  runner's error, or its exit code (or the signal that ended it), and the summary line counts them ("12 spec files
  couldn't run: no tests ran"). They used to be written as suites of 0 tests with no errors, so a CI reading the
  JUnit file saw no failure. `bitx sign` and a native build show the tester's last 30 lines of output with those
  errors.
- `bitx install` no longer fails on a package that bit.cloud's registry answers HTTP 400 for when its metadata answers
  404: that's how bit.cloud answers for a private package the token can't read. The package is left out and listed
  as not found, as a 404 for its tarball would be, and the rest installs; the 400 isn't retried once the metadata
  answered 404. A 400 from another registry, or for a package whose metadata bit.cloud serves, is retried and still
  fails the install. A package pinned to a host that can't be reached is never replaced by or left out for the
  registry's answer, and integrity checks are unchanged.
- `bitx install` decides "not found" from the answer of the request that counts: a package pinned to a host that
  answers 410, which the registry answers 404 for, is left out as not found instead of failing the install; a tarball
  the registry answers 404 for whose metadata names another URL that fails (a 5xx after its retries) fails the
  install with that failure instead of being left out.
- `bitx install` fetches each package's tarball once. Planning (reading which packages are aspects), the download
  before the plan reads the packages, and the install's own download each fetched a package again when an earlier
  step had failed for it: a package the registry no longer has was asked for three times, each with its retries. A
  failure the registry answered, or a package already fetched, is now reused by the rest of the install. A download
  that got no answer (a connection cut or refused, a timeout) is still tried again by the install's slower pass, and a
  404 whose metadata didn't answer is asked again by the next step. A server error (5xx, 429) after a fetch's own
  retries now fails the install rather than being tried again by a later step.
- `bitx build` compiles a component whose dependency failed to compile, rather than failing it with "not compiled: its
  dependency … failed to compile". It compiles against the dependency's source, as legacy's capsule has it, so a
  component on another env usually passes where it failed before. Legacy skips only build tasks that depend on a
  failed task, never a component of a compile task it runs. A failed component reached through one that passed (its
  declarations import it) is read from its source too.
- A component on a compiler that puts every diagnostic on the first project it builds (typescript-compiler 2.x)
  fails when its compile reports another env's component's error, as in legacy, even if that component's own
  compile reported the same error. The same holds for a dependency outside the build compiled for its declarations:
  its error is left out only on a dependent of its own env.
- `bitx build`'s capsules root (and the versions' pipeline of `snap --build`, `tag --build` and `ci merge --build`)
  holds each `@types` package at the version legacy's isolator installs there - the range most of the build's
  components agree on - when the workspace root's copy isn't in it. The workspace's install keeps one version of
  each `@types` package for the whole workspace, so a deprecated, empty stub pinned at the workspace's root was an
  implicit type library of every capsule's TypeScript compile: components that don't depend on it failed with TS2688
  and the pipeline stopped before any env compiled. The build now takes the components' version from the workspace's
  store, else the registry (offline, without it in bitx's store, the workspace's version as before); a capsule whose
  declared version the new root's isn't keeps the copy the workspace resolves for it. Other packages are as the
  workspace's root has them.
- Through a company registry, the default preview (`bitx start`, builds' previews) and the core templates (`bitx create`,
  `bitx templates`) come from bit.cloud's registry too, as Bit's runtime does since beta.1, so a company registry's
  stale copy of their packages no longer stops them; the company registry when bit.cloud's can't be used.
  Their npm dependencies then come through bit.cloud's proxy of npm, not the company registry (and whatever
  scanning it does): `BITX_RUNTIME_REGISTRY=company` keeps all three there. A generator env (`bitx new --env <id>`)
  still installs from the configured registry, which may be the only one with it.
- An unscoped credential in an `.npmrc` (`_authToken=…`, `_auth=…`, `username`/`_password` with no `//host/` prefix),
  in a file that sets no `registry=`, is no longer sent to bit.cloud's registry while Bit's runtime, the default
  preview or the core templates install from it (or from a self-hosted Bit's registry) over a company registry
  (since beta.1 for the runtime). It stays the company registry's, and goes there when they fall back to it; the
  routed registry gets only credentials set for its host.

### Changed

- Internal: the end-to-end suite reaches bit.cloud's and npm's registries through a local caching proxy, so each URL
  is fetched once per run (once per CI shard) instead of once per test.

## [0.1.0-beta.1] - 2026-12-15

Fixes found since beta.0, among them two that stopped a first install inside a company network: Bit's runtime through
a company registry (it now comes from bit.cloud's registry), and package metadata that repeats a key.

### Known issues

- A partial build in the CI job (`bitx snap --build`, `bitx ci merge --build`, `bitx build <id>`) takes a dependency it
  doesn't build from its published package. When that package can't be used (no registry access, a company registry
  without credentials, or a dependency never exported), it falls back to the workspace copy, which has no type
  declarations: a dependent whose types point at the dependency's `dist/*.d.ts` fails to type-check (TS2724). Legacy
  compiles such a dependency with its env; bitx will in a later release.
- An env's custom build tasks don't run in `bitx sign` or `bitx build` yet.
- In a hoisted install, a version a component pins (different from the root's) isn't given to its build capsule.
- In release-pull-request mode, the settled bit.lock isn't committed back to the default branch; the next release pull
  request's commit carries it.

### Fixed

- `bitx install` off a company network no longer fails on a package whose lockfile entry or component dependency
  graph records a tarball on a host it can't reach (a company registry that doesn't resolve or answer outside the
  company network), or that answers 404 or 410 for it. It downloads the same name and version from the configured
  registry and checks it against the recorded integrity. bit.lock then records no tarball for it, and the install
  summary lists each dropped pin. Legacy's install ends up the same way when it resolves the version again. A pinned
  host that refuses the request (401, 403) fails the install with a credentials hint naming it, and one answering 5xx
  is retried, then fails; neither falls back. A registry serving other bytes under that name and version is never
  installed in the pinned tarball's place. A package pinned to an unreachable host that the registry lacks fails the
  install as unreachable, rather than being left out as not found, and so does a stand-in the registry fails other
  than with 404 (a 5xx, a refused token). A package both hosts answer 404 for is left out as not found, with a hint
  that an Artifactory-style registry answers 404 to requests it isn't authorised for. When the registry refuses the
  request in the pinned host's place, the summary's headline says so. The pinned host's credentials never go to the
  registry, nor the registry's to the pinned host.
- A tarball pin recorded without an integrity is dropped once the registry's integrity is looked up, rather than kept
  beside it.
- An install that fails because a host's name doesn't resolve says so (`its name doesn't resolve (DNS lookup
  failed)`), not that connections are being cut, and a name with no DNS record isn't retried.
- Bit's runtime installs when npm's configuration names a company registry (an Artifactory): it comes from bit.cloud's
  registry, from Bit's release lockfile, so a company registry's stale copy of a package (a version it doesn't list
  yet) no longer stops it. When bit.cloud's registry can't be used from the network, it installs from the company
  registry as before; `BITX_RUNTIME_REGISTRY=company` keeps it there.
- An install reads a registry's package metadata that repeats a key (an Artifactory's copy can carry `modified` twice)
  as npm and pnpm do, keeping the last value, instead of failing with "duplicate field".
- `bitx version --build` of a published binary prints `<version>+<commit>` again, not the bare version: the release
  build passes the commit in (its sources are a `git archive` copy, not a git checkout), and the release checks every
  binary it can run, and each platform's in CI, carries it.
- `bitx ci init` run again prints "Next steps" once.
- A pull request's CI run after a release pull request's merge lists the released versions in its first import, not
  the ones bit.lock had before the release (shown as old, or as deleted): the released soft tags are settled before it.
- `bitx test` names an env it can't run the tester of once (`<env>  not run: no tester bitx can run`), not twice.
- `bitx build` of core env components or packages with their own build script ends with one line of the components,
  envs and tasks it counted, not only the time ("nothing to build" when nothing was).
- A build's progress shows a status Bit's runtime repeats (`ensuring N capsule(s) …`, once per env) once, not a line
  each time without a terminal.
- On Windows, a build error in CI (an annotation, the pull request's comment) names the file in the workspace
  (`comp2/index.js(1,1)`), not its path in the build capsule (`C:\…\capsules\…\comp2\index.js`), and a failed mocha
  test is annotated with its name and assertion rather than only "its output is in the log".
- A new component with no env configured asks for its default env's packages (`@types/jest`, `@types/node`) as soon as
  it's added: `bitx status` reports them missing and `bitx install` installs them. Before, they were only asked for
  once the component was tagged, so a later snap could stop on packages nobody had installed.

## [0.1.0-beta.0] - 2026-12-14

The first beta, on npm's `latest` tag (`npm i -g @cocycles/bitx`). macOS and Linux are supported; Windows is a preview.

### Known issues

- A partial build in the CI job (`bitx snap --build`, `bitx ci merge --build`, `bitx build <id>`) takes a dependency it
  doesn't build from its published package. When that package can't be used (no registry access, a company registry
  without credentials, or a dependency never exported), it falls back to the workspace copy, which has no type
  declarations: a dependent whose types point at the dependency's `dist/*.d.ts` fails to type-check (TS2724). Legacy
  compiles such a dependency with its env; bitx will in a later release.
- An env's custom build tasks don't run in `bitx sign` or `bitx build` yet.
- In a hoisted install, a version a component pins (different from the root's) isn't given to its build capsule.
- In release-pull-request mode, the settled bit.lock isn't committed back to the default branch; the next release pull
  request's commit carries it.

### Added

- A diagnostics log a hang, a slow command or a failure can be understood from: `~/.bitx/logs/bitx.log` now records
  each command's start (bitx's version and build, the OS, the arguments with secrets masked, the cwd and workspace)
  and end (exit code, duration, peak memory), a failure's whole error chain, and a panic's message, location and
  backtrace. Ctrl-C and SIGTERM leave a line saying which phase the command was in. HTTP requests and child processes
  are timed: failures, retries, requests over 5 s and processes running over a minute (a failing one with the last
  lines of its stderr) are always logged, with a summary per command. Every request and process gets its own line
  with `--log debug` or `BITX_LOG=debug`. Lock waits name the process holding the lock and repeat every 30 s. Long
  commands (install, build, snap, tag, export, import, sign, test, compile, ci, start) write a heartbeat every 30 s
  with their phase, elapsed time and what's in flight. pnpm's engine logs its stages, retries and failed scripts.
  The log rotates at 10 MB (keeping two older files), concurrent bitx processes never interleave within a line, and
  each line carries its process' pid. Tokens, `Authorization` headers, npmrc credentials (`_authToken`, `_auth`,
  `_password`), passwords in URLs and the environment's token variables are masked. A healthy command adds a handful
  of lines.
- `bitx ci run --wait` (and `ci pr --wait`) show a failed Ripple CI build's errors, not only which components and
  tasks failed: each failed component's errors per failed task, extracted from its build log as `bitx ripple errors`
  does. They go to the job log (outside the collapsed Ripple CI group, with the job's link), to the CI's annotations
  (an error with a file and line on its line - GitHub's annotations, GitLab's Code Quality report - and one per
  failed component), and folded into the pull request's comment and check run. A failed `--simulate` gets the same.
  The output is bounded: 25 lines per component and 150 in all in the job log, 20 and 100 in the comment, long lines
  clipped, the rest counted with a pointer to the full log. A build log that can't be fetched is said, and the
  report stays as before (the components, their failed tasks, the job's link); the run fails for the build, never
  for its log. The build log's lines can't run CI commands in the job log (GitHub's are printed between
  `::stop-commands::` markers; Azure's `##vso[` and TeamCity's `##teamcity[` are broken up), and token-shaped
  strings, `_authToken=` values and `Authorization` credentials are masked wherever its errors go.
- Release runs check Ripple CI: `ci merge`, and `ci run` on a push to the default branch (the release pull
  request's merge too), look at the Ripple CI job their export started, after the export and its `.bitmap`
  commit-back. Without `--wait`, one bounded look (about 20 s): a failed build, or a job that can't be read, is a
  warning - a GitHub or GitLab warning annotation, the job's link and its errors in the log and the job summary - and
  the run passes. With `--wait` (new on `ci merge`, with `--wait-timeout`) the run waits for the build and fails when
  it fails, its errors shown; the commit-back has landed by then, so a Ripple CI failure never leaves the repository
  behind the scope. Before, these runs didn't look at Ripple CI at all, and a release failing there stayed green.
  **This changes every repository set up with `bitx ci init`:** its CI file runs `bitx ci run --wait` on pushes to
  the default branch too, so the release job now waits for Ripple CI (up to `--wait-timeout`, 30 minutes by default)
  and fails when the build fails, when the token can't read Ripple CI, or when Ripple CI never shows the job
  bit.cloud named (given up on after 5 minutes). An export bit.cloud started no job for is never waited for. To keep
  release jobs from waiting, drop `--wait` from the push trigger's `bitx ci run` (the run then only warns), or set a
  shorter `--wait-timeout`.
- `bitx doctor --report [path]` writes one `.tar.gz` for a bug report: the last 30 commands' log lines, the versions
  (bitx, OS, Node, npm), the workspace's `workspace.jsonc`, `.bitmap` and `package.json`, the npm registry settings,
  the running bitx processes and what they started (and the workspace's Node processes) with their ages, bitx's lock
  files and their holders, and the disk space left. Of the environment, only bitx's own switches show their values;
  other variables bitx reads are listed by name. Secrets are masked (a configured registry's path and every URL's
  query too) and no source file is included. `doctor`'s other flags (`--save`, `--archive`) are unchanged.

- `bitx log <id> --remote` (`-r`), as legacy's `bit log --remote`: the history the component's remote scope has,
  printed as legacy prints it (with `--one-line`, `--parents`, `--full-hash`, `--full-message` and `--json` too). A
  component the scope doesn't have fails with "no history on <scope> for <id>".
- `bitx ripple log|errors|retry|stop` take a job's slug (`<owner>-<scope>-<name>-<hash>`) or its bit.cloud Ripple CI
  URL, not only its id: what bit.cloud's pages and a pull request's comment show no longer fails with "JobId is not
  valid".

### Changed

- `bitx install` no longer prints a line when Bit's runtime update waits because a process is using the runtime.
  The next install updates it, and the runtime in use keeps working. The deferral, with the process holding the
  runtime, goes to the diagnostics log (`~/.bitx/logs/bitx.log`).
- bit.cloud refusing the token's Ripple CI reads ("access denied") is said plainly: "the token can't read Ripple CI
  jobs for <owner>: access denied". Without `--wait` it's a warning annotation (the check run stays neutral); with
  `--wait` the run fails, saying what token it needs. Before, it read as "Ripple CI not checked" and nothing more.
- `bitx ci run --wait` (and `ci pr --wait`) fails when the export went to bit.cloud and there's no bit.cloud login
  to read its Ripple CI build, instead of passing with the build "not checked". An export to a scope directory or a
  self-hosted scope server has no Ripple CI build, and passes as before. The error says how to log in: set the `BIT_CLOUD_TOKEN`
  environment variable (a bit.cloud access token; `BIT_CONFIG_USER_TOKEN` works too) in the CI job, or run
  `bitx login`. The pull request still gets its report. Without `--wait`, nothing changes.
- The release pull request is opt-in again: `bitx ci init` writes `--release-mode pr` only when asked
  (`bitx ci init --release-mode pr`, manifest mode only); every workspace, manifest mode included, releases on merge by
  default. A CI file that already has `--release-mode pr` keeps it when `ci init` runs again (and `ci init --check`
  doesn't report it), `--release-mode on-merge` takes it out, and the templates' comments and `ci init`'s next steps
  say so. The CI templates are version 5 (their comments changed): `ci init` upgrades an unedited v4 block, and
  `ci init --check` reports it as outdated, still working.
- The `ci init` GitHub workflow is template v6. A merged pull request's `closed` event starts no job (the push to the
  default branch releases it and archives its lane), so a merge starts at most two runs instead of three. The `delete`
  trigger stays: GitHub starts no `closed` run for a pull request closed while it has conflicts, and its deleted
  branch's run archives the lane (after a merge, that run finds the lane archived already). The actions are on their
  Node 24 majors (`actions/checkout@v7`, `actions/setup-node@v7`, `actions/cache@v6`), so runs no longer get the
  "Node.js 20 is deprecated" annotation or the actions' DEP0040 and DEP0169 warnings (bitx's own processes printed
  neither). They need Actions runner 2.327.1 or newer: a self-hosted runner or GitHub Enterprise Server older than
  that should keep a v5 block. setup-node's own npm cache is off: bitx caches its store, and a `packageManager` field
  would make setup-node look for an npm lockfile. A step before `bitx ci run` removes setup-node's TypeScript and
  ESLint problem matchers, which annotated each build error a second time at a path that isn't in the repository. `ci
  init` upgrades a v4 or v5 block it wrote; `ci init --check` calls them outdated (they keep working).

### Fixed

- Manifest mode: another package in a directory bit.lock tracks a component in is a new package, not the tracked
  component changed: one put where a deleted package was, or one replacing a package (another name, and its main
  file isn't the tracked one's). It used to be adopted as the tracked component, read as a breaking change to it,
  and a tag would release its code under that id, undoing a pending deletion. A deleted component's path never
  adopts a package of another name, whatever its files. Once the deletion is released the new package is released
  as itself; while it isn't, bit.lock's entry stays as it was and a tag leaves the new package out, saying why. A tag
  that can't tell (the version isn't in the local scope) asks for `bitx import` first. A package renamed in place
  keeps its main file and its id.
- A recovery is at least a minor in every mode that bumps by API change: `bitx tag`, `ci merge` and the release pull
  request, as the pull request's report says.
- `bitx recover` whose install fails afterwards succeeds: the recovery is done, and it says to run `bitx install`.
- Status in a fresh clone no longer looks up the version of a released deletion's record in bit.lock.
- On a pull request's lane, a package is recovered only when `bitx recover` marked it so, not when an old bit.lock
  entry was checked out with its directory.
- Release-PR mode: main's recovery merged into a branch, when the branch's lane snaps it anyway (its files differ),
  is listed in the report as what the lane has.

- `bitx recover` of a component that isn't in the workspace puts it back where it was. In manifest mode bit.lock now
  keeps a record of a released deletion (its path, id and the version that recorded the deletion, marked
  `deleted`) instead of dropping the entry, and recover writes the package there. With no record, the package goes
  under the package manager's workspace globs (pnpm-workspace.yaml, package.json `workspaces`) rather than
  `{scope}/{name}`, which those globs don't list: the package then had no main file, and the pull request failed.
  `--path` still decides. The package.json it writes has the version bit.lock records (the deleted head) and keeps
  the env (`bit.env`). In pnpm mode its install updates pnpm-lock.yaml; with a pnpm-lock.yaml bitx doesn't keep, it
  says to run `pnpm install`.
- Release-PR mode: a pull request recovering a component snaps the recovery on its lane, so the pull request builds
  what merging releases. It said "a recovery has nothing to snap on a lane" and created none.
- Release-PR mode: main's recovery, merged into a branch before its release, is no longer reported as the branch's
  own recovery, nor snapped on the branch's lane; only a recovery the branch's bit.lock changed since its fork is.
- A recovery re-adds the component's API: the pull request's report shows it as a feature, as `bitx impact` does,
  and the release bumps it as one (at least a minor; below 1.0 that's a patch). The report said "No public API
  changes" while the impact report said "feature · minor".

- A Ripple CI read bit.cloud refuses now says how to fix it, in the pull request's comment, its check run and the
  job's warning: "the token can't read Ripple CI for <owner>: set BIT_CLOUD_TOKEN to a token with Ripple access".
  The reason is no longer double-parenthesised, and the old "the build itself isn't affected" is gone.
- Rerunning a release run (`GITHUB_RUN_ATTEMPT` above 1) with `--wait`, when an earlier attempt released this commit
  (its soft tags are found already released), asks Ripple CI again instead of passing without a look. A job proven
  to be that release's, because it built every released version, is judged as on the first attempt: a failed build
  fails the rerun. Any other outcome is a warning annotation and never fails or holds the run. That covers another
  release's job, an older one, and a read bit.cloud refuses. A rerun of a run that released nothing doesn't ask.
- The errors extracted from a Ripple CI build log (`bitx ripple errors`, and the `--wait` report) keep only the
  error lines and their context. The build pipeline's success and progress lines (`✔ … Succeeded`,
  `- (3/12) [Tester: …]`, `⚠ … skipped`) are dropped.
- A failed workspace verification lists its issues, one component a line (capped at 20), in the run's error and so
  in the pull request's comment, even when an issue mentions a registry, a network or a 403. It used to say only
  "Workspace status verification failed".
- `impact --repo` says "files use the package" when one package changed, not "the packages".
- A merge whose source branch never got a lane says so ("its lane … was never created, or the branch's deletion
  archived it already"), instead of saying the lane is archived.
- A build covering only some components (`snap --build`, `tag --build`, `ci pr --build`, `build <ids>`) takes an
  exported, unmodified dependency it doesn't build as its published package, as legacy's isolator does: its dist and
  declarations as its env built them. Before, it took the workspace's copy, which has no declarations; a dependent
  type-checked through an `exports` `types` condition at `dist/*.d.ts` missed the dependency's type-only exports
  (TS2724 / TS2305). Only the dependencies the build reaches are looked up, each answer is bounded (8 s) and
  remembered for the build, and a registry host that fails to answer isn't asked again. A new or modified
  dependency, one whose dependencies lead back to a component the build builds (directly or through others), or one
  published without declarations keeps the workspace's copy.
- The CI annotation for a build failure without a file kept component ids whole: `cocycles.slice/oven` was written
  `cocycles.sliceoven`, read as a path.
- An install that can't fetch the component versions bit.lock records (no access to their scope, no answer) no longer
  writes a lock without what those components need. It says so, plans them from their files and manifests as new
  components, and keeps bit.lock's entries for their envs' packages; an upgrade or a removed dependency in them is
  still recorded. The next install asks again at once, and a lookup that got no answer is remembered with the
  credentials it was asked with: a login since, or a token in the environment, asks again.
- `bitx recover` of a component whose deletion was released now works on a fresh clone. It asks the component's
  scope whether it's deleted (as `bitx import` would), instead of saying "wasn't deleted" until an explicit import.
  The recovery now sits on the deleted head, so the next release tags the version after the deletion. It used to
  stay on the version before the deletion, and every later tag on the default branch failed with "current version
  is older than the latest".
- `bitx recover` of a component that isn't in the workspace writes it back from the scope, as legacy's
  `bit recover` does: the files of its last version before the deletion, into the workspace's default directory or
  the one `--path <dir>` names, and it prints where. `--path` takes one component and a directory inside the
  workspace that's empty or new and no component uses; anything else is refused before anything is written. In
  manifest mode the package.json is made from what the version records: the name, the version, the manifest fields
  a tag keeps, `private`, and the dependencies with their declared ranges. What it can't know is said: `scripts` and
  other fields a tag doesn't keep, a `main` it didn't record, and path fields recorded in the env's build layout
  for a package whose own build uses a tsconfig `outDir`.
- A recovery that an older bitx left on the version before its deleted head no longer breaks the default branch's
  runs: status, tag and CI move it onto the deleted head, when no live version lies between, and it stays pending
  until it's released. A recovery released since (a live version past the one it's on) is done: its marker goes,
  and on a live head the entry follows it. A branch still recovering a component that was recovered and deleted
  again since doesn't undo the new deletion.
- `bitx ci run` on a pull request keeps a recovered component at its recovered version, and no longer resets it to
  the version the branch had before.
- `bitx checkout head <id>` finds a recovered component whose head is the deletion, and keeps it recovered, instead
  of "no workspace component matches". It checks out the files of the last version before the deletion, so none of
  the component's files is removed.
- Release-PR mode: a pull request behind the default branch no longer snaps main's released components on its lane
  or lists them in its report. This happened when the branch forked before a release pull request merged. A
  component the branch doesn't change since it forked is at main's released version on the lane, and isn't snapped
  for a change of its dependencies alone. It is still snapped when its files differ from that version or from the
  lane's (main's unreleased changes merged in, a change the branch reverted), when the branch changed any file
  outside the components other than docs and the like (a manifest or lockfile of any toolchain), and as a dependent of the branch's changes. Git's diff counts a file moved out of a
  component and file names it would quote. In manifest mode, a lane whose base moved with new versions in bit.lock
  is now reset as in a `.bitmap` workspace, rather than getting its stale snaps on top.
- `build` no longer patches a dependent's tsconfig to accept `.ts`-extension imports, which legacy and Ripple CI
  don't do. Since 0.1.0-alpha.19, a TypeScript compile reading a dependency's `.ts` source that imports by `.ts`
  paths got `rewriteRelativeImportExtensions`, but only when the dependency was built in the same run. A PR check
  could pass while Ripple failed with "TS5097: An import path can only end with a '.ts' extension". The env's
  compiler now runs with its own config, and its diagnostics count as they do in legacy. With typescript-compiler 2.x
  (bitdev.react/react-env 6.0.36), every diagnostic lands on the dependent, and the build fails with TS5097, as
  Ripple's does. With typescript-compiler 5 (the core envs, such as teambit.harmony/node), a diagnostic in another
  env's component or in a file outside every capsule fails no component: it's printed, and the build passes, as
  legacy's does. Before, `bitx build <dependent>` failed there, reporting the diagnostic as matching no capsule.
  Project references to a dependency's capsule without a tsconfig are still dropped, as upstream Bit does, so a
  failing build reports Ripple's TS5097 rather than "TS5083: Cannot read file".
- Manifest mode: the default `bitx status` shows a unit whose dependencies (or env version) changed since its last
  tag - `◌ dependencies` and what changed - and counts it among the changed units, as legacy's status and `--classic`
  do. It was listed with no marker, though the next tag releases it.
- Manifest mode: right after `bitx delete`, before git stages the deletion, status shows the deleted packages as
  deleted (the next snap or tag removes them), not "kept, not removed".
- An env bump is listed once in status' dependency updates, not twice (as a dev dependency and as an extension).
- A pull request that deletes a component no longer says "with no public API change": the deletion's line says its
  public API is removed, breaking anything still using it, as `bitx impact` does. The release is still a patch.
- `bitx ripple list` shows a multi-line job name (a commit with a body) by its first line, keeping the table intact.
- CI: the note on packages continuing the versions released to their scope names them. A release's summary lists a
  deletion as `id@version (deleted)`, as the tag step does. The release pull request's change column says "first
  release" for a new component instead of "patch".
- CI wording: a pull request's lane the remote doesn't have says it was never snapped or is archived already (not
  only "isn't on the remote"), the merge run's cleanup says what happened to the source branch's lane, status'
  BEHIND section says "newer versions" on main (tags, not snaps), and the peer-conflicts and vulnerable-packages
  notices of an install in CI are information (`◌`), not warnings, since they repeat on every run.
- `bitx impact --repo` no longer says a repository "doesn't import what changed" while counting files of it that reach
  the changes. A repository importing a changed package with no API change now reads as safe, with the files that
  import it counted ("4 files use the packages safely"), in the terminal, the JSON (`filesUsing`, `filesSafe`) and the
  pull request's markdown. Before, only the packages with a breaking or reviewable change were looked for. TypeScript
  now reads a changed package's source, also when the workspace's link of the package (a directory in
  `node_modules`) has compiled JavaScript in `dist` and the package's entry points go there: it had counted no files
  reaching the changes locally, and some on a fresh clone in CI. When TypeScript reaches more files than import the
  packages (through the repository's own files), both counts are shown. A subpath import (`@acme/pkg/sub`) of a
  changed package counts as importing it.
- `bitx impact`'s "within your changes" no longer lists a component as using a change it only reaches through
  another component: `dough  used by billing, oven · reached by web through menu`. The JSON has the new
  `withinThrough` (per change, each such component and the one it goes through); `withinChanges` is unchanged.
- A snap or tag to a directory scope without `--build` (bitx's own compile and pack) packs no top-level `types` field
  when the package has a `main`, as Ripple publishes it. Legacy's RemoveTypesProp runs before every snap and tag pack
  and removes it whatever the component's own `packageJson` config says, unless the env has package.json props whose
  `types` isn't `{main}.ts` (props without `types` too); an env without props has it removed.
  `--build`, `ci --build` (legacy's snap and tag pipelines) and `sign` already dropped it. The `exports` map's `types`
  conditions are kept. `bitx build`'s capsules and the workspace link keep `types`, as legacy's `bit build` does.

- A build that covers only some components no longer loads two copies of React in Jest ("Invalid hook call").
  Workspace components outside the build were copied into the build directory with their source files still linked
  into the workspace, or, when reached only through another component, linked there whole. An env's Jest mapping to
  `<package>/index.ts` then loaded the source, and its React, from the workspace. Every workspace component outside
  the build is now a copy beside the capsules (outside `node_modules`, as legacy's dependency capsules are) that holds
  its files themselves and gets its component's own dependency versions (the ones pinned in its directory) from the
  build's package store. `ci merge --build` and `ci pr --build` no longer fail and roll back on such workspaces.
  A copy no longer outside the build (built now, or removed) is pruned, and a directory link pointing at an ancestor
  is left out of a copy instead of being followed forever.
- A build no longer leaves Bit's preview bundle (`public/bit-preview`) in the workspace: it's kept beside the build
  directory and reused by the next build. The `ci` commit-back never stages that bundle, bitx's preview scratch
  directories or the CI caches (`.bitx-store`, `.bitx-runtime`), even when the workspace's `.gitignore` lacks them.
  A build killed while the bundle was in the workspace leaves it marked as the build's: the next build moves it
  out again rather than taking it for the workspace's own.
- The summary of a `--build` run counts each component once across envs: "122/115 built" is now "122/122 built". Each
  task row names its env, because a task runs once per env.
- A command that doesn't load the workspace (`cat-object --scope <dir>`, the account commands) no longer
  rebuilds the workspace's missing local scope (`.bit`). The commands that load the workspace still rebuild it, as
  legacy does.
- An export to a scope directory (`file://`) is refused when a dependency of an exported head, from the same scope,
  is neither in that scope nor in the export, as legacy refuses it ("the component dependency … required by … was
  not found"). Nothing is written.
- Release-PR mode: the run on the default branch no longer re-releases a deletion released long ago. It read the
  git history for release commits, found an older release pull request's commit on the release branch, and tagged
  that deletion again; the export failed, and so did every later merge. It no longer reads the history: a pending
  deletion stays in bit.lock until it's released, and a deletion whose component is already deleted on its scope,
  at any version, is never planned, tagged or exported again (its entry is dropped quietly). When the local scope
  can't tell (the head's Version isn't here), the deletion isn't recorded either, and the command says why.
- `bitx ci run --dry-run` no longer writes bit.lock: the run is read-only, so status no longer settles the lock.
- `bitx ci run`'s status blocks no longer show a release pull request's released versions as changed, behind and
  soft-tagged before the import: released soft tags are settled before the status.
- A recovered component whose recovery was released through the release pull request no longer shows as
  "restored" in status: bit.lock's recovery marker is dropped once the version it's on isn't a deletion and is the
  head (or the head isn't a deletion), so a recovery behind a deleted head stays pending.
- An export that bit.cloud queues behind another export of the same scope ("busy with export …") no longer fails a
  CI run at once:
  - `bitx ci` sends it again, waiting longer each time, for up to 5 minutes (`BITX_CI_EXPORT_BUSY_WAIT`, in seconds).
    It passes as soon as bit.cloud takes the export, or shows (by the scope's heads) that it completed the queued one.
  - Still queued after that, the run fails and says which export holds the scope and since when. Its advice is for
    CI: re-run the job once bit.cloud shows the queued versions (named) or the lane, since a re-run before that makes
    new versions that conflict with the queued ones. If the blocking export has held the scope for over 15 minutes,
    bit.cloud's queue looks stuck, and the advice adds to ask bit.cloud support to release that export id.
  - A merge run keeps its tags rather than rolling them back, since bit.cloud completes the queued export with those
    versions. A pull request's run is rolled back as after any other failure.
  - Once bit.cloud has completed it, the merge job's re-run (or the next merge) takes bit.cloud's versions instead of
    tagging them again, and commits them back. A run with nothing to tag used to skip the commit-back, so the
    repository's `.bitmap` stayed behind the released versions.
  - The pull request's comment no longer says "Lane … created" or "updated" when the run failed before its export:
    a new lane is "not on bit.cloud", an existing one "not updated on bit.cloud" (with the commit it still mirrors).
  - A terminal's `bitx export` still reports the queue at once, now with how long the blocking export has held the
    scope, and the stuck-queue advice when it's over 15 minutes.
- A bundler's module error in an env's preview bundle (an MDX docs file's syntax error) is listed under the component
  whose file it names, not under every component the bundle shares ("Found 5 errors in 5 components" for one error).
  An error on a file no component of the bundle owns stays under all of them.
- Release-PR mode: a component first released through the release pull request is now settled. bit.lock records it
  as new with a soft tag (nothing is committed back), and the CI import, the settle and `bitx import <id>` used to
  skip or refuse it. Now the settle records its released version and its scope, as for the other released
  components. Deleting it afterwards is detected and released through the next release pull request like any other
  exported component's deletion. A new package is settled only when the released version has its files (now, or
  in one of its last commits), never at another component's version with the same id.
- In a fresh clone after a release pull request's release, `bitx status` and `bitx install` showed the released soft
  tags as modified, even as breaking, until `bitx import` ran. This also showed in every CI run's status before its
  import. Both now fetch the released versions and settle bit.lock as the import does. The lookup is bounded (a
  short connect timeout, so an unreachable network costs seconds), an unreleased soft tag isn't looked up again
  until bit.lock's soft tags change, and a lookup that got no answer isn't repeated for 10 minutes. The IDE's
  status runs read-only (`BITX_READ_ONLY=1`) and writes nothing.
- Release-PR mode: a deletion is released however the release pull request is merged (a merge commit, a squash
  with only its title, a rebase), and by the next merge's run when the release's own run was cancelled. The release
  pull request's commit keeps the pending deletion in bit.lock with its next version (a patch), and the run on the
  default branch releases it from there like any other pending release. Once the deletion is on its scope, the
  settle drops the entry, so the next release pull request's commit leaves no entry for the directory that's gone.
- `bitx ci run --wait` no longer waits for a Ripple CI build that never starts. When an export has nothing for Ripple
  CI to build (it only deletes components, or bit.cloud's answer to the export lists no Ripple CI job), the run says
  "nothing for Ripple CI to build" and passes at once with a neutral check. It used to wait until `--wait-timeout`
  (30 minutes by default) and then fail the pull request's check. A job that bit.cloud's answer lists is always
  looked for.
- A bit.cloud scope lookup that glitches is asked again, with a growing wait: a 5xx, an empty or garbled answer, or a
  200 without the scope (bit.cloud answers like that for a moment under load). "Scope … was not found on bit.cloud"
  now appears only when bit.cloud says so, in an error or with no scope on two answers half a second apart. When
  bit.cloud never gives a usable answer, the error says it couldn't get one from bit.cloud, and the lookup host counts
  as down for 45 seconds, so the other scopes' lookups fail at once instead of retrying each. A lookup host that
  refuses the connection is still not retried, and still counts as down for 45 seconds.
- Ripple CI reads (finding the export's job, polling it while waiting) are asked again when they fail on the way: a
  dropped or reset connection, a 5xx, or an answer that isn't JSON. The waits are 1, 2, 4 and 8 seconds, with at most
  20 seconds of retrying per read and none past `--wait-timeout`. A read that hangs is cut off after 20 seconds, or
  at `--wait-timeout` if that comes first (it used to wait two minutes). One dropped connection no longer ends a
  `--wait`.
  Timeouts, refused connections (so an offline command still fails at once), answers such as access denied, and
  mutations aren't retried.
- A pull request merged while Ripple CI builds its lane no longer gets a red check that blames a component. The merge
  run archives the lane, so the build's sign fails with `lane "…" was not found`. When the lane is confirmed gone from
  its scope, bitx now reports this as "Ripple CI build superseded: the pull request was merged". The check is neutral,
  the components show as superseded, and the run passes. A failure for any other reason still fails.
- A build that fails in CI no longer ends with `the tasks' full output: ~/.bitx/logs/build-output.log`, a file that
  disappears with the runner. The build's output already goes to the job's log as it runs, so the error now says
  it's there, without printing it a second time. With `BITX_BUILD_OUTPUT=compact`, the output's last 80 lines are
  printed to the job's log in a collapsible group, and the error points there. On a developer's machine, the error
  still gives the file's path.
- A failing test's pull request comment and check name what failed, for every tester bitx runs: Vitest, Mocha and an
  env's own tester now report their per-test results, as Jest did, so the comment and check list the failed tests
  (at most 10), each with its spec file and line and its assertion's first line, instead of "their output is in the
  log above". In GitHub Actions each failed test gets one annotation (Vitest's own GitHub reporter no longer adds a
  second). `bitx test --junit` gets Vitest's, Mocha's and an env tester's results too.
- `bitx test` says a spec file that couldn't run (a missing import, a syntax error) apart from a failed test, as
  legacy's results do: `✖ <env>  1 component · 1 spec file couldn't run: no tests ran`, or `2 failed tests`. The job
  summary and the pull request's comment say the same.
- A bundler's "Module build failed" error (an MDX docs file's syntax error in the preview build) is annotated at the
  docs file's line in the workspace with the loader's message. The comment and the terminal name the loader by its
  package and the file by its workspace path and line, instead of the loader chain's capsule and `.pnpm` paths. A
  relative path in a build error (`./node_modules/…`, `../…`) is no longer mangled into `.index.js` or `..ui/…`.
- Less noise in CI runs: a merge whose lane is already gone (the branch's deletion archived it, or the branch had no
  lane) and the release pull request's merge say nothing about it. A branch behind the default branch is mentioned
  only when main has newer config of the lane's components, and the note names them. In GitHub Actions and the other
  CI services, `bitx install` doesn't repeat the `pnpm-lock.yaml` warning and lists peer conflicts on one line. The
  bit.lock line in CI says the next release commits it. Vitest no longer warns that `envFile` is deprecated (bitx
  passes `envDir: false` to Vite 6.3 and later).
- The `ci init` GitHub workflow is template v7: a deleted branch's run and an unmerged pull request's `closed` run,
  which only archive a lane, skip restoring the package store and runtime caches (about 20 s each).
- `ci init` on a CI file whose bitx block already uses the secret (a rerun, an upgrade, `--force`) no longer asks to
  `gh secret set` it: it lists the commit, with a one-line reminder that the secret must be set in the repository.
  `ci init --check` and `ci init` no longer call a hand-edited block "up to date": it's kept, and not compared with
  the template.
- `bitx ci run` on the default branch: a bump keyword (`BIT-BUMP-MINOR`, `BIT-BUMP-MAJOR`, a conventional commit)
  applies to the components its own pull request changed. A merge that changes no component, such as a README-only
  pull request titled with `BIT-BUMP-MINOR`, tags nothing and writes no commit-back. Its keyword used to stay pending
  and bump the next unrelated merge, which published the wrong version. It now bumps nothing, and the run says so.
  When one run releases several merges together, each keyword bumps only the components its pull request changed
  (the commits of a rebase-merged pull request count as one merge: grouped by the git host's pull request, else, when
  the host doesn't say, by the push that brought them). The other components bump by their API change
  or as a patch, and auto-tagged dependents bump as they always do. A keyword in a pull request that changes the
  workspace's configuration (`workspace.jsonc`, a root manifest) also bumps the changed components that no released
  merge's files touch, such as a dependency bump; lockfiles count as configuration. In a single-package repository
  the root package owns every file but the workspace's own (configuration, lockfiles). A deletion stays a patch,
  keyword or not, as the comment says. The version message (and so the Ripple CI job's name and message)
  now lists only the merges whose changes the run releases, not a README merge that released nothing.
- The pull request's comment:
  - A bump keyword in a pull request with no API change is now shown: the heading says "minor bump by keyword", and
    a **Bump** line lists each changed component with its next version.
  - A pull request whose merge tags no component, such as a move, no longer also says "1 component changed …, with
    no public API change" next to "Nothing to snap".
  - The comment says "component", not "unit", as the CLI does.
  - In release-PR mode, a deletion's note says the next release pull request records it, not merging.
  - A component that's deleted on bit.cloud and re-added by the pull request is now reported. The heading says
    "deleted on bit.cloud", and a note explains that merging releases nothing of it until `bitx recover <id>` is
    committed. Once it's recovered, the comment says so ("♻️ recovered"). Its bump is now computed from its last
    version, as the release computes it. It used to be computed from the base branch, where its files were missing,
    so the comment promised a minor bump that the release didn't tag. The lane line no longer says "the branch
    changes no component" for a branch that recovers one: it says merging releases the recovery.
- `bitx install` downloads each package's tarball from its packument's `dist.tarball`, as pnpm and legacy Bit do,
  instead of guessing the registry's standard path first. On registries that keep tarballs elsewhere (an Artifactory
  or Nexus layout such as `-/@scope/name-1.0.0.tgz`, another path prefix, port or host), an install used to pay a
  failed request plus a metadata request for every package, and failed when `dist.tarball` was on another host. It
  now makes one tarball request per package. A version bit.lock or a dependency graph records only by integrity tries
  the standard path first, then the packument's `dist.tarball` on any failure (not just a 404, and whatever its host).
  bit.lock (and pnpm-lock.yaml in pnpm mode) records tarball URLs that aren't at the standard path, as pnpm does.
  Credentials go only to a URL configured for them or on the registry's own scheme, host and port, never to another
  host. A registry configured with `user:pass@` in its URL sends them as its Basic credential to its own scheme, host
  and port, also for tarball URLs its packuments give without them. A recorded tarball URL the registry no longer
  serves is rewritten in bit.lock once the packument's one works.
- The bit.cloud token could go to another host. It was sent to any URL that merely started with Bit's registry
  address: `https://node-registry.bit.cloud.example.com/…`, `https://node-registry.bit.cloud@example.com/…`, or
  another port. Such a URL can come from a package's metadata, a bit.lock, or a dependency graph. The token now goes
  only to Bit's registry's exact scheme, host and port, at or under its path. A URL with userinfo or a backslash gets
  no credentials at all, and the npm credentials for a registry's own host go only to its own scheme and port.
- A snap no longer asks a workspace env again only because the env was snapped since. Its answer was kept by the
  version in the env's installed package.json, which every snap of the env rewrites, so each snap re-asked an env
  snapped as a dependent (~6.5 s of a 12.5 s snap of 122 components). It's now kept by what the probe loads: the
  env's exported version and its build. An env whose code changed is still asked again.
- A component on a new workspace env, such as one extending another workspace env, now records its preview settings
  and build plan when snapped, as legacy does. They came from the env's answer through Bit's runtime, which bitx read
  only for exported envs, so the Version left the preview aspect out. `bitx start` then served the fallbacks
  (`useNameParam: false`), the composition iframe got no `name=`, and switching compositions never changed the preview.
  A workspace env is now asked as installed (the batch probe), also by `start` and `show`, instead of by a version that
  a local snap can't be loaded at. An env component whose own env answered only after its Version was built gets that
  env's preview settings too. A snap records the preview settings as the env gives them now, as legacy recomputes them
  on load, not the parent's or a sibling's (a setting the env no longer gives, such as its preview strategy, is
  dropped). The env's answer is kept per build of the env (all its compiled files and
  the workspace envs it extends), so editing the env class, its preview config or a parent env is asked again. A new
  component on a workspace env takes that answer before a sibling's, whose data may be from an earlier build of the
  env (also in `start` and `show`, where no snap refreshes it). Components on one new env ask it once, not once each
  in parallel. A deletion snap adds no preview data, as legacy runs no load for a removed component.
- A new env component's Version describes the env by its bare id (`envs` data `self.services.env.id`), as legacy does,
  not by the new snap's hash. Every new env's Version, and every component on it, differed from legacy's.
- `status` no longer lists a component's whole exported history under READY TO EXPORT after `switch main` from a
  local lane while main moved ahead on the remote. The switch's background check recorded main's new heads without
  their Versions or history, so the exported versions looked local, and `export` and `reset` read the same list. Main's
  new heads now come with their Version and history (no files), written before the refs and the merged components, so
  an interrupted or failed refresh leaves the component as it was. If a head still arrives without them, only versions
  made in this workspace count as unexported: every lane snap a lane merge brings into main now counts as made here.
- `install` waits out a registry that rate-limits it (HTTP 429, or a 503 with `Retry-After`) instead of giving up after
  four tries: a rate-limited request keeps being tried until its waits add up to about two minutes, honouring
  `Retry-After` up to 60 seconds, and the host gets half as many requests at once after each 429, recovering
  gradually as it answers again. The progress line and `~/.bitx/logs/bitx.log` say it's rate-limited and waiting.
  Parallel CI jobs sharing bit.cloud's registry failed their installs on it. A host that never answered is now cut off
  only after 24 failures in a row *and* 20 seconds of them: a proxy that resets the first connections, then works,
  no longer fails the install.
- `install` retries a registry's 408, 409 and 425 answers, as it does 429 and 5xx (honouring a `Retry-After` up to 30
  seconds). A one-off `409 Conflict` from bit.cloud's registry used to leave the package out as "couldn't resolve":
  the install still passed, wrote a bit.lock without the package and its dependents, and the next `install --frozen`
  failed. Only a definitive answer - not found (404, 410) or not allowed (401, 403, and bit.cloud's 400 to a request
  without a token) - now leaves a package out. Any
  other error that outlasts the retries fails the install, naming the package and the status, and bit.lock is left as
  it was.
- An env's own code that never returns no longer hangs `install`, `compile` or workspace config writing. While it
  works on a request, the Node process running the env's code (the env host) now reports that it's alive every few
  seconds. A host that stays silent for 10 minutes is stopped, because its event loop is stuck (a compiler in an
  endless loop, say), and the request fails with an error that names the env and the request.
  `BITX_ENV_HOST_TIMEOUT` sets the limit in seconds. A long request whose host stays responsive is never cut, however
  long it takes: a big compile, a type-aware lint, a compiler awaiting its own workers.
- A dependency's install script that never finishes (it waits for input, or starts a server) no longer holds
  `install` forever. It gets the same limit as the workspace's own lifecycle scripts: `BITX_LIFECYCLE_TIMEOUT`, 10
  minutes by default. Then it's stopped along with every process it started, and the error names the package and the
  script. Its stdin is closed, as it already was. A script still running when bitx is stopped (a Ctrl-C, a `kill`)
  is stopped with it, and so is a workspace lifecycle script; both used to run on after bitx had gone.
- Installing Bit's runtime no longer waits on a process left behind by its install. Once the install step exits,
  bitx reads what's left of its output for a moment, then goes on. A daemon started by a dependency's script that
  still held the output pipe used to keep the step waiting until that daemon exited. Each step is also limited to 30
  minutes (`BITX_RUNTIME_INSTALL_TIMEOUT`), and a step stopped at that limit is stopped with every process it
  started.
- `install` in a workspace set to an external package manager no longer waits forever for an answer when there's no
  terminal (CI, a script, an agent). A piped answer (`echo y | bitx install`) still counts. With no answer, the
  install fails and says how to switch: answer yes, or remove `externalPackageManager` from workspace.jsonc.
- A command run outside a workspace and outside any git repository (in `/tmp`, say) no longer reads the whole tree
  under it looking for Python projects. A plain `bitx status` in `/tmp` took over two minutes before it said there's
  no workspace. A repository's independent Python projects come from git's list of files; without git there are none.
- Stopping `bitx run` no longer leaves the app running. An app whose startup blocks Node's event loop (a large app's
  synchronous startup work) never ran its SIGTERM handler or its parent watchdog, so a Ctrl-C or `kill` to bitx left
  it running on its own. The app now runs in a process group of its own, and bitx stops the whole group: SIGTERM
  first, so the app's exit hooks run, then SIGKILL for whatever is still there 3 seconds later. A package-script app,
  `bitx start`'s dev servers and the env host are stopped the same way. On a terminal the app keeps its keyboard:
  its group gets the terminal, as a shell's job does, so stdin, Ctrl-C and Ctrl-Z go to the app (Vite's, Expo's
  and Next's shortcuts, a CLI's prompts). bitx takes the terminal back when the app exits, and suspends itself along
  with the app on Ctrl-Z. Without a terminal the app runs detached with its stdin closed. On Windows each of them
  runs in a job object of its own: killing it stops what it started, and it ends with bitx. Only a process started
  with `CREATE_BREAKAWAY_FROM_JOB` leaves the job; a browser a dev server opens with `start` or an `open` package
  doesn't, and closes with bitx.
- `status` names circular dependencies. A component in a cycle was listed as "issue: <ids>", and the legacy-style
  view showed a bare "issue". It now reads "circular dependencies with <ids>", and the ISSUES section points to
  `bitx deps circular`. Other issues bitx has no text of its own for (untracked or missing file dependencies, a
  removed main file) also get a description now, legacy's where legacy has one.
- `bitx deps circular` exists. `status` and a tag blocked by circular dependencies pointed to it, as legacy does, but
  bitx didn't have it. Its text is legacy's: a header per cycle ("Cycle 1 of 2 - 3 components", the scope and version
  they share), and the cycle drawn as a loop, or down the page when it doesn't fit. `--json` prints the cycles as
  legacy does, and `--include-deps` includes cycles through components outside the workspace. The multiple-envs issue
  no longer points to `bit aspect list`, which bitx doesn't have.
- `BITX_BIT_CLOUD=off` keeps the everyday commands off bit.cloud. `bitx add` still looked the new components' scope
  up on bit.cloud's API (its check for a remote component with the same id): with the setting off it checks only the
  workspace's own remotes. bit.cloud's GraphQL queries (account, owner listings, impact, scope settings) check the
  setting too, and every HTTP client refuses a request to bit.cloud's registry - an npmrc route to it included - as a
  last guard, logged in `~/.bitx/logs/bitx.log`. Only bit.cloud's own registry hosts are refused: Bit's `registry`
  set to a company's registry (an Artifactory) is never refused, and it stays the default npm registry with the
  setting off, as legacy has it (bitx used npm's default registry instead). A loopback stand-in still answers, and
  components a command needs from a scope (an env to import, a remote to export to) are still fetched.

- `install` picks a transitive dependency's version the way pnpm's resolver prefers versions. A range no longer
  takes a lower version only because something elsewhere in the same install pinned it. It takes, in order: a
  direct dependency's version; the highest that fits among the versions `bit.lock` already has, the ones a repo's own
  lockfile recorded (yarn.lock, package-lock.json, on a first install), and the ones its dependent's parent and the
  ancestors above it depend on (pnpm hands those down the tree, never across branches);
  else the highest version the range allows. An env that pins an old `@babel/core` (7.13.0) got the exact
  `@babel/types` 7.15.0 that `styled-jsx` pins on another branch, not the newest 7.x its `^7.13.0` allows. A newer
  Babel plugin that peers on that core (`@babel/helper-create-class-features-plugin` 7.29.18) then called a
  `@babel/types` function the old copy doesn't have, and compiling the component failed with
  `_core.types.getAssignmentIdentifiers is not a function`. Legacy Bit's install lays out the same graph the same way
  without a lockfile. A missing peer still takes a version the install already has.
- `app list`, `run` and the other commands that find apps know an app type registered by an installed aspect: one
  that's only a package in node_modules, not a workspace component or a workspace.jsonc entry. bitx recognised only
  core types, types registered by workspace aspects and `*-app` file suffixes, so an imported app such as
  `<name>.bit-cloud.ts` wasn't an app until its aspect was added to workspace.jsonc. Now a file named
  `<name>.<type>.ts` whose type is unknown is an app when a package it imports registers that type in its compiled
  dist (`*.main.runtime.js` or `*app-type*.js`). Only those packages' dist files are read, not all of node_modules.
  `run` loads that aspect first, at its installed version, so Bit's runtime knows the type too. `snap`, `tag` and
  `install` still treat such an app as legacy does: its application data and its `.bit_roots` directory come only
  when legacy would load the aspect registering its type (a core aspect, a workspace.jsonc entry, one of the
  component's own aspects, or its env's `apps()`, including one inherited from an env it extends). The same now holds
  for a type known only from a `*-app` file suffix.
- Scope requests (import, export, fetch, heads) and bitx's other HTTP clients (Bit Cloud APIs, Ripple CI, the
  advisory lookup, `upgrade`) now honor the proxy and TLS settings legacy Bit's scope requests do, from Bit's config:
  `proxy` and `https_proxy` (http, https and socks proxies, credentials in the URL), `proxy.no_proxy` (domain
  suffixes, prefixes like `10.*`, `*`, and `host:port` entries), `network.ca` / `proxy.ca`, `network.cafile` / `proxy.cafile` (added to
  the OS's trust store), `network.strict-ssl` / `network.strict_ssl` / `proxy.strict_ssl`, and `network.cert` /
  `network.key` (`proxy.cert` / `proxy.key`) as a client certificate. They used only the environment's proxy and the
  OS's trust store, so behind a corporate proxy they couldn't reach a scope where legacy could. Without a proxy in
  Bit's config, the environment's (`HTTPS_PROXY`, `NO_PROXY`, ...) is still used: the first of its proxies that
  parses. A long-running command (`bitx start`) picks up a changed Bit config in its next request. Proxy credentials
  are never printed, logged or put in `bitx doctor --report`, also in a proxy written without a scheme
  (`user:password@host:port`) or with an unencoded `/` in its password, and `bitx doctor` lists the settings in
  effect. Package installs keep npm's precedence.
- `install` no longer sits for an hour in "loading dependency graphs" when the registry answers slowly or not at
  all. Before planning, install reads the manifest of every package that depends on two versions of one name, to find
  npm aliases. It asked the registry for each manifest missing from the store one at a time, four tries each, and
  logged nothing: with ~1,400 packages the registry couldn't serve, the phase took 70 minutes. Peer variants of one
  version no longer count as two versions, the remaining lookups run in parallel (two tries of at most 30 seconds
  each), and a line in `~/.bitx/logs/bitx.log` gives their count and time. Metadata requests now count toward cutting
  off a registry host, as downloads already did. A host that answered earlier in the install is cut off too, once at
  least 32 requests in a row (two rounds of the requests the asking pool sends at once, when that's more: 32 for
  downloads, 64 for metadata) failed below HTTP - no
  connection, a timeout, a body that never finishes - and it has answered nothing for 90 seconds. Any HTTP answer,
  a 502/503/429 included, is the registry answering: retried with backoff, never a reason to cut it off, so a registry
  overloaded for a moment doesn't fail the install. A package fetched only to see whether it's an aspect is tried once
  per install. When the first pass couldn't fetch everything, install fails instead of planning a second time. The
  slower retry of downloads that failed below HTTP no longer asks a host that was cut off again.
  all. Each step of the planning phase, the downloads, linking, dependency scripts and bit.lock writes now leave a
  timed line in the log. Waiting for another bitx installing Bit's runtime is bounded at 15 minutes
  (`BITX_RUNTIME_LOCK_TIMEOUT`), with the holder's pid logged every 30 seconds. `BITX_REGISTRY_RESPONSE_TIMEOUT` sets
  how long a registry may take to start answering (60 seconds by default).
- `compile` picks a snapped component's env as legacy does: the env its config names (or, with none named, the first
  env among its aspects), not the env data its Version recorded. A component snapped while its env didn't load records
  Bit's default env (teambit.harmony/node) there while its config names the team's env, so bitx compiled it with
  TypeScript where legacy compiles it with the team's env (Babel, say) once that env loads. `compile` now uses the env
  `status` reports and a snap records; an env that isn't installed still leaves the recorded one, as legacy falls back.
- The build pipeline's idle guard no longer stops a build that's working quietly. It stopped the build host after 5
  minutes without output, which a long compile or test run on a loaded machine can reach. CPU used by the host or any
  process it started now counts as activity, as the env probe's watchdog does. Idle means no output and no CPU for
  15 minutes (30 where CPU can't be read). `BITX_BUILD_IDLE_TIMEOUT` still sets the wait (`0` waits forever).
- A component set to another version of an env than the rest of the workspace (`bitx env set x env@<older>` and
  `bitx install`, not snapped yet) now builds with that version. The install laid out only the env roots
  (`node_modules/.bit_roots/<env>@<version>`) of the versions the components' last snaps recorded, so Bit's runtime
  couldn't load the version the component was set to, built it with teambit.harmony/node, and every task failed for
  it. The env roots, legacy roots and the envs' peer policies now follow each component's env as configured, as legacy
  loads each env version a component uses from its own root. An older or a newer version works the same way.
- `install` resolves a package again when a component's declared range no longer allows the version the workspace
  has, as pnpm does with a lockfile whose specifier changed. When components declared different ranges for a package
  their env peers, the env's peer version replaced their merged range: a component moving to `react ^19.3.0` kept the
  env's React 19.2.4, reported as a peer conflict, and on a first install it silently got a version outside its
  range. The component now gets the version its range allows, in its own copy - or as the workspace's one version
  when the env plans that peer for the whole workspace and one version fits every range and the env's
  supportedRange (React 19.3.1 there).
- On Linux, `install` tells glibc from musl the way Node's tooling does, from the ELF interpreter of the `node` it
  runs (then `/bin/sh`'s, then `/usr/bin/ldd`), never from `/lib/ld-musl-*.so.1` being there. A glibc host with
  musl-tools installed, common on CI images, got musl builds of native packages, and every env failed to load
  ("Failed to load the pnpm Rust engine", "Failed to load SWC binary"). bitx's own static musl binary isn't asked.
- The Bit runtime cache in the generated GitHub Actions and Azure Pipelines workflows is keyed on the bitx build
  (`bitx version --build`: the version plus the commit it was built from), not on the version alone. A build from
  main before a release bumps the version shared the published release's cache key, so it never saved its own
  runtime and fetched it again on every run. `bitx version --json` and `--verbose` show the build too.
- Release pull request: after a release, every later pull request snapped the released components again (and the
  released deletions), and `status` showed them modified. bit.lock keeps the released versions as soft tags (nothing
  is committed back), and only `ci merge`, the release run and `tag` settled them. A soft tag whose version the
  scope has (its Version object local) is now the current version wherever the workspace is read (status, snap,
  impact, the CI runs), and bit.lock is written settled; a pull request's run fetches the released versions first.
  `tag --soft` right after settling no longer stops with "your workspace has outdated objects": a soft tag settles
  only once its Version object is fetched too.
- Release pull request: a deletion alone was never released. The release run's pending list left deletions out, so a
  merge that only deleted a package said "nothing to release" and the package stayed live until an unrelated change
  opened a release pull request, which listed it as `0.0.2 → 0.0.3 · patch` with no word of the deletion. A deletion
  now opens or updates the release pull request, listed as `🗑️ deleted` (and `(deleted)` in its title), a patch
  as a merge on release tags it. Once released, bit.lock drops the deleted package's entry (it kept it before).
- In a `.bitmap` workspace, `bitx delete` made the pull request's CI fail: `ci verify` (and `build -u`, `test -u`)
  still built and tested the soft-removed component, whose capsule had no files, so the env's preview of the others
  failed with "Can't resolve …/dist/index.js". They now take the workspace's components as legacy does, deleted ones
  left out. Nothing else changes for a `.bitmap` workspace.
- `status` said "clean — nothing to tag or export" with a component deleted (`bitx delete`, a package removed in
  manifest mode, in CI's status view), a snap or soft tag still to tag, a component deleted on its remote, or one
  unavailable on main. Each now counts in the summary, and deletions are listed under legacy's heading,
  "soft-removed components locally", with what records them (`bitx tag` / `bitx snap`).
- A pull request's report now says what merging it does. A moved component (nothing to tag) no longer shows API
  changes and a minor bump next to "Nothing to snap"; a component the merge doesn't release gets no bump; a
  BIT-BUMP keyword (or conventional commit, when configured) in the branch's commits is every changed component's
  bump, as the merge applies it (the report says which commit); a deletion is shown as one (`🗑️ 1 deleted`, a
  patch) instead of a breaking API change with a minor or major bump. A deletion is one to review: the check is
  neutral, and fails only with `--fail-on review`. A keyword in the pull request's title is read too (a merge
  commit's message carries the title), and one only in a branch commit is said to apply with squash and rebase
  merges. In release-PR mode the Bump column says it's what the next release pull request tags.
- The release pull request, pushed with the job's token, got no checks (GitHub starts no workflow for a GITHUB_TOKEN
  push), so with "bitx" a required check, as `ci init` suggests, it could never be merged. The run that pushes it now
  posts its "bitx" status on its commit (a check run on GitHub, a commit status elsewhere): the commit is the
  default branch's head with only the versions written, each change in it already checked on its own pull request.
- `ci merge` reads the bump keywords (BIT-BUMP-MAJOR, BIT-BUMP-MINOR, conventional commits) of exactly the commits it
  releases. Merges landing together were tagged with the first run's keywords only: its `git pull` brought in the
  later merges, but their keywords were read from the history before the pull, so a BIT-BUMP-MINOR among them was
  released as a patch, and the last merge's run then said it found the keyword and tagged nothing. The keywords now
  come from the history after the pull, back to the last `.bitmap` commit-back. A merge landing while a run releases
  (after its pull) goes under that run's commit-back: the commit-back then records the commit it released up to (a
  `Bitx-Released:` line), and the next run releases the late merge with its keyword. Several merges released together
  get each one's subject as the version message. A keyword in a merged pull request's title counts too (a one-commit
  squash keeps the commit's message, not the title). - A pull request's comment and check run are posted again when
  GitHub's API fails for a moment (a failed DNS lookup, a 5xx, a rate limit): up to four tries, waiting 1, 2 and 4
  seconds. One that still fails leaves a warning annotation on the job and a line at the top of its summary, instead
  of only a log line in a green job. - A run that failed in `ci verify` says what failed in the pull request's comment and the job summary. A failing test
  shows as its spec file and line, its name and its assertion (the first 10 tests); a build failure shows the failed
  task, its component and its errors. Before, the comment had "tests failed: their output is above" or the build's
  first line only. A build's errors name the workspace's files instead of the build's capsule paths. - A
  breaking-change annotation goes on the source line that declared the removed API, not on a README's code sample or a
  test that names it. - `ci` output no longer contradicts itself or warns about nothing: "created lane" is said only
  once something is snapped on it (not before "not created: the branch changes no component"); a lane that already had
  a commit's changes says so instead of "updated: this commit's snaps on top"; a lane missing on the remote is
  "nothing to archive" instead of "already removed" (it may never have existed); closing a pull request prints no
  change request section when change requests are off; "no specific version bump in the commit message" is said only
  when something is tagged; a pull request's or push's run with nothing to do doesn't list the explicit `ci` steps; a
  branch behind the default branch is a note, not a warning; and a run that exported nothing doesn't blame the token's
  Ripple CI permissions or link to a lane page that may not exist. With `--no-bitmap-commit`, `--skip-push` or in
  manifest mode no commit-back marks the last release, so the run reads its merged commit and what its pull brought
  in: a keyword can then apply to two runs (a bump too big rather than one lost). The merge run also archives the lane
  of every merge it releases, not only its own merge's, and the commit-back's push is pulled and tried again (three
  times) when the default branch moved before it.


## [0.1.0-alpha.19] - 2026-12-09

A pre-release on npm's `next` tag (`npm i -g @cocycles/bitx@next`); `latest` stays on 0.1.0-alpha.18 until 0.1.0-beta.0.

### Fixed

- `build` passes for a TypeScript component that depends on packages shipping their TypeScript source (a no-op
  compiler, as for Node's type stripping, whose files import each other as `./a.ts`). The TypeScript compiler's
  project references named the dependency's capsule, which has no tsconfig, and the compile stopped with "TS5083:
  Cannot read file '<dep>/tsconfig.json'". Without the reference, every `.ts` import in the dependency's source was
  "TS5097: An import path can only end with a '.ts' extension". References to a capsule without a tsconfig are now
  dropped. A compile whose program reads such a source gets `rewriteRelativeImportExtensions`: only when the
  dependency resolves to its `.ts` source (not to declarations it ships or its compile wrote), with TypeScript 5.7 or
  newer, and when the tsconfig sets neither that option nor `allowImportingTsExtensions`. Without it, that compile
  always failed.
- `start` previews components whose env copies TypeScript to dist without compiling it (`.tsx` files in `dist`), and
  components their env doesn't compile at all. The preview imported the copied file from node_modules, which the dev
  server's loaders skip, and showed "Module parse failed" on `type`, `import type` and JSX. It now imports the source
  file, as legacy's `--use-source` does, and the dev server transpiles it. A README used as docs for a package
  without a dist (an app built by its own script) comes from the package's dir instead of a missing `dist/README.md`.
- In a `build`, a workspace component outside the build that a built component depends on now resolves its own
  dependencies from the build's package store. Before, the build root linked to the component's directory in the
  workspace, so its compiled code loaded packages from the workspace's store while the capsule loaded the build's
  copies. That meant two Reacts in one test ("Invalid hook call", "more than one copy of React") and a capsule's
  Jest test failing where the workspace's `bitx test` passed. Such components are now copied into the build root
  (a copy-on-write clone where the filesystem supports it), with their dependency links pointing into the build's
  store, as legacy's capsules resolve them. Only the components the build reaches are copied.

- In a workspace without a .bitmap (package.json, Cargo, Python or Java packages), a package is clean again after it's
  tagged. A tag leaves a package name Bit derives from the id out of the Version (0.1.0-alpha.18), but status still
  compared the package.json name with it, so every tagged package read as `config ~ teambit.pkg/pkg` modified. Each
  pull request's lane snapped it again, and each merge tagged it again with no change. Status, snap, tag, `ci` and
  auto-tag now compare the name the same way the tag records it. A version tagged before alpha.18, which recorded
  the derived name, still compares equal. .bitmap workspaces are unchanged.
- In a workspace without a .bitmap, a package deleted from the repo after it was exported is now soft-removed, as
  legacy's `bit delete` does. bit.lock keeps its entry until the removal is recorded. `status` lists it as deleted
  (`locallySoftRemoved` in `--json`), `impact` counts it as a change, and the next snap or tag records the removal
  (`teambit.component/remove`), on a pull request's lane and on the merge to main. Export then marks it deleted in
  its scope, and the pull request's report shows it as deleted. Before, bit.lock dropped the entry silently and the
  last version stayed live. Only git's evidence counts: the directory had tracked files, git has none of them now,
  and it isn't in a submodule or ignored. A package git shows moved or renamed (even with a new package name or a
  bit.lock id of its own) keeps its id at its new path; a move that rewrites every file and changes the package
  name too is one git can't follow, and reads as a deletion plus a new package. A directory where only what git
  ignores is left (the node_modules a package manager or a CI cache leaves behind) counts as gone. A sparse checkout, a submodule that isn't checked out, files
  deleted without git, a copy without git, and a package never exported aren't treated as deleted: bit.lock keeps
  them, and `status` lists them. A package deleted on a lane and then restored is recovered by the next snap, as
  legacy's `bit recover` does, and `ci pr` snaps that recovery onto the pull request's lane, so merging the lane
  doesn't delete it. Switching lanes in such a workspace no longer brings back an older copy of bit.lock's component
  versions with the lane's installed packages: the versions are the ones the switch checked out.
- `ci run` on a pull request branch that is behind main no longer snaps, on its existing lane, components the branch
  doesn't change. The switch to the lane checked out main's newer heads of the components the lane doesn't have,
  keeping the branch's older files, so they looked modified: the lane got snaps of the old content, reverting work
  main had merged since the branch forked, and merging the lane would have undone it. Those components now stay at
  the branch's `.bitmap` versions, as on a lane created from the branch, and the lane gets only the branch's changes.
- `ci merge` reads the BIT-BUMP-MAJOR / BIT-BUMP-MINOR keywords (and conventional commits) from the merged commit,
  before it pulls. Before, it read them from the default branch's head after the pull: when main had moved on (another
  merge, a commit-back), the keyword was lost and the release was a patch. When releases commit `.bitmap` back, a
  merge also takes the keywords of every commit merged since the last commit-back (those that changed the
  workspace): GitHub cancels a pending run when a newer one queues for the same branch, and that merge's keyword was
  lost with its run. The commit-back is told by its content (the default commit-back message, or a `[skip ci]`
  commit changing only `.bitmap` / bit.lock and lockfiles), not its author; with `--no-bitmap-commit` or
  `--skip-push`, in manifest mode (its commit-backs bump the manifests' versions too), in a workspace releasing
  through the release pull request (which commits nothing back, and bumps by API change), or when none is found in
  the history the checkout has, only the merged commit counts. A keyword in a merge that tagged nothing (and so made no
  commit-back) carries into the next release. The `ci init` GitHub workflow's comment no longer claims runs are
  never cancelled.
- The merge run's lane cleanup no longer prints "error archiving lane … was not found" when the merged branch's
  deletion archived the lane first: a lane already gone is said as such.
- A failed test in `ci verify` (and `ci run`'s verify) no longer exits the process on the spot: the pull request gets
  its comment and failed `bitx` check, and the job its summary, as for any other failure. A failed `ci` command's
  error is printed once, with its summary, not again on the way out.
- A build error on a file of another component's capsule is reported on that component, not on whichever component
  the env's compiler was compiling: a dependency's type error was shown on a component that doesn't import it (and
  twice when the dependency's own env reported it too).
- `impact` in a fresh clone whose local scope doesn't have the components' objects yet (a CI checkout, `--offline`)
  counts the dependents their files import, instead of "0 components use them" (the `ci` report and the IDE's
  impact view too). Status, tag, build and `bitx test`'s selection still treat such a component as not loaded.
- The pull request comment's wording matches its data: the headline's bump is what merging tags, as the Bump column
  says (below 1.0 a feature is a patch: "1 feature (patch, 0.x)"); the changes' own scope is labelled "your scope", as
  `impact` says, not "their scope"; a branch that changes no component says so instead of "the lane already has this
  pull request's changes".
- The `ci init` GitHub workflow (template v4) runs once per change, as legacy's template does: pushes trigger it on
  the default branch only (merges), and a pull request's branch through its `pull_request` events. A push to a
  branch without a pull request no longer runs anything and gets no lane. The `edited` event is no longer a trigger
  (it only updates change requests, which are opt-in). Workflows from an older `ci init` without the
  runtime cache download Bit's runtime on every run: `bitx ci init` upgrades them.
- The Node processes bitx starts no longer print the `punycode` deprecation (DEP0040), which Bit's runtime and the
  envs' tools trigger through their dependencies: ~140 lines of every CI run's log. A preload bitx adds to
  `NODE_OPTIONS` (`~/.bitx/node/no-punycode-warning.cjs`) drops that warning only, on every Node version; every
  other warning still shows.

- On macOS and Linux, `status` no longer waits for the workspace's TypeScript. A changed component's API verdict
  ("+ api feature", "⚠ breaking") comes from the cache of TypeScript's verdicts when nothing that decides it changed
  since, else from the syntax check, marked "(checking types…)" while TypeScript judges it in a detached background process for the
  next status. On a large workspace an edit to an exported function made every status take tens of seconds. The
  background check writes only that cache, doesn't start a second copy while one runs, and never runs in CI (`CI`
  or a CI provider's own variable) or under `BITX_NO_BACKGROUND=1`. In `--json`, a verdict TypeScript hasn't checked
  yet keeps syntax's value (often `"review"`, and always so in CI unless the cache already has the verdict), and its
  `api` object gains `"typesChecked": false`; the existing fields are unchanged. `tag`, `snap`, `ci`, `api --diff`
  and `impact` still run TypeScript, so bumps are unchanged. `BITX_STATUS_LIVE` no longer applies there: `status`
  prints once, with its verdicts. On Windows, `status` is unchanged: it still runs TypeScript itself.
- `logout` logs out of a login bitx reads from the legacy CLI's config too. bitx never writes the legacy CLI's files,
  so it stays logged in there, and bitx ignores that token from then on (it keeps only a fingerprint) until a new
  login. Before, `whoami` still reported you as logged in right after `logout`.
- `start` listens on every interface, as legacy's UI server does, instead of 127.0.0.1 only. Inside a container or a
  cloud workspace the UI couldn't be reached through the published port or the workspace's proxy.
- `install --add-missing-deps` no longer adds a package a component already records - a component dependency
  imported but not installed yet - to workspace.jsonc's policy. Legacy's install skips every package already in its
  root manifest, which holds the components' recorded dependencies. Before, the package went in at its latest tag,
  the policy overrode the recorded version (often a snap), and the next snap recorded the tag, so code built against
  the snap's API stopped compiling. It now goes in only when nothing records it, still at its latest version.
- On a lane, `import` and `install` ask the lane's scope for what a component's own scope doesn't have, as legacy
  does. A component's lane-only snaps aren't in its own scope, so a version an older .bitmap names (a git checkout)
  wasn't found, and install had no recorded dependencies to install for it. The lane scope's copy of a component
  never moves its main head or main's remote ref. In a .bitmap workspace, `install` now names the component versions
  it couldn't find in the local scope instead of skipping them silently.
- `impact --repo` reports far fewer false breaks on a change that moves a type's members into bases (measured on
  zod 3 → 4 against `tsc`). An interface declared together with a const of the same name (`interface ZodString
  extends _ZodString<…>` plus `const ZodString`) is read as the interface, so members moved into its base interface
  count as inherited instead of "method removed"; the const is still compared as an export of its own (its signature,
  its keys, removed while the interface stays). A base's namespace-qualified type arguments
  (`core.$ZodStringInternals`) are no longer read as type parameters of the type itself ("type parameter `core`
  added"), and a variance modifier (`out T`) is no longer read as a parameter's name. `Error`'s instance `message`,
  `name`, `stack` and `cause` stay inherited from an `Error` base when they were declared as lib.d.ts declares them.
- A constructor or static member of a class that became an interface plus a const, an `Error` member declared
  otherwise than lib.d.ts, and a method's or constructor's overload removed while another stays, still count as
  breaking for the bump: the const's type and the global base aren't read, and calls of the removed overload break.
  `impact --repo` reviews their uses instead of reporting them as breaks. A static `message` removed from an `Error`
  subclass stays breaking, and so does a key of an interface's const that the class replacing them has no static for.
- With TypeScript, an interface and the const of the same name get their own verdicts: the interface found
  compatible no longer hides a breaking change to the const. A const left to inference beside an interface of its
  name is compared by TypeScript too, in a subpath entry as well. A function declared beside an interface of its name
  is compared as its value, whichever comes first. A const beside an interface of its name is still compared through
  the types it names when a dependency, or a declaration they name, changed.
- `impact --repo` checks each call's arguments. A removed or retyped optional parameter breaks only the calls that
  pass it (`z.any()` and `.strict()` with no arguments compile). A type that drops type parameters breaks only the
  uses that pass more type arguments than it now takes, in `extends`, `implements` and `new` too. A method's changed
  parameters no longer count as a key left out of object literals. A parameter only widened breaks no call; a return
  type, or a callback of the same arity, that TypeScript found broken still breaks the calls the argument rule leaves
  out; and a reference that isn't a call is reviewed. Reading `.constructor`, which every object has,
  no longer counts as a use of a removed constructor; `new X(…)`, `super(…)` and subclasses do. A read through a
  changed package's internal member (`schema._def.items`) no longer counts as a read of one of its members, unless
  the consumer's own class declares that field.
- `impact --repo` reports reads of a member that is internal by naming convention (`_def`) when its type changed,
  for review instead of not at all. `api --diff` lists such changes as internal API, which never affects the bump;
  a component whose only changes are internal isn't reported as having changed API by `tag` or `ci`. Such a change
  no longer stops the component's other exports being compared through the types they name.
- An interface removed while the const of its name stays is a breaking removal, and a public const beside an
  `@internal` interface of its name is compared as public API. An `Error` subclass's `cause` (lib es2022) removed
  stays breaking.
- `install` refreshes the workspace components' remote heads first, as legacy's does (`importCurrentObjects`): a
  workspace whose local scope was behind its remote (a clone at 0.0.1 while 0.0.2 was exported elsewhere) showed
  nothing outdated, and `snap` went on top of the old version, forking the component's history. `status` now lists
  them as outdated, and `snap` and `tag` refuse with legacy's messages ("this version started from an older version
  … please run "bitx checkout head"" for a snap, "current version 0.0.1 is older than the latest 0.0.2" for a tag,
  and for a soft tag on a lane, against the lane's head, as legacy). The refresh is lean, as legacy's: each
  component is asked for with the head its remote ref has, and a scope answers nothing for those that didn't move
  (an install with nothing new fetches no objects); a lane's components come with the lane. It never stalls the
  install: connecting is bounded, a remote that can't be reached is said once and skipped, and a scope that denies
  access (or a component deleted there) doesn't keep the others from coming. `install --skip-import` skips it.
- `snap` no longer hangs offline asking envs for their build tasks: Bit's runtime installed an env's scope capsule,
  which never ended without a network (0% CPU, no error, and a killed probe was started again for the rest).
  Offline (the registries unreachable, through the configured proxy when there is one), a capsule that isn't
  installed yet isn't installed. A probe that sits idle - no answer, no output, no CPU - for 15 minutes (3 offline;
  `BITX_ENV_PROBE_TIMEOUT`, `0` waits) is stopped with every process it started, and isn't started again for the
  envs it didn't answer; a probe that crashes still is. Ctrl-C stops a probe and everything it started.
- `snap` and `tag` never record another env's build data: when an env can't be asked at all (offline, or its probe
  stopped), a component whose previous version recorded exactly that env keeps that version's build plan (said),
  and any other - a new component, a changed env - refuses the snap ("env X couldn't be loaded offline … connect and
  retry"), as legacy fails to load the env.
- `install` no longer sits silent while it checks the components' remote heads: on a terminal, a
  "checking remote heads (N scopes)" line shows while that check runs before the install starts (on a lane) or is
  still being waited on after it. Output that isn't a terminal is unchanged, without the stray "fetching files" line
  the lane's fetch left. The main heads' requests now start before the lane's sync and the .bitmap versions' fetch,
  not after them, so less of the check is left to wait on once the packages are installed.
- A .bitmap workspace's root package.json is part of its workspace policy, as in legacy: `install` installs its
  `dependencies` and `devDependencies` at the root, including packages no component imports, such as an app's native
  modules or fonts, and its `peerDependencies` are peer policy. When workspace.jsonc's policy also lists a package,
  the package.json's range wins, as in legacy, and `status`, `snap` and `tag` record that range as the components'
  dependency version. Editing the root package.json makes the next install run again instead of reporting "already
  up to date". In a workspace whose root package.json lists dependencies, components that import them may show as
  modified once after upgrading, since they now record the package.json's range; workspaces without root
  dependencies are unchanged.
- `install` links a new root dependency that the dependency graph already has (another package's dependency, such
  as react or lodash) in the install that adds it, whether it's added to workspace.jsonc's policy or the root
  package.json. It used to report "already up to date" without the root link, and only the next install laid it
  out.

### Added

- `create` templates for Python, Rust and Java, listed by `bitx templates` under their env: `python-lib`,
  `python-app`, `python-service` (FastAPI), `rust-lib`, `rust-app`, `java-lib`, `java-app` (Maven or Gradle, as the
  repository builds). The component is written as the repository writes its others and where it keeps them,
  registered with uv, Cargo, Maven or Gradle, and tracked, in bitmap and manifest mode; no Bit runtime is needed.
- `test = false` in a component's manifest (`[package.metadata.bit]`, `[tool.bit]`, a `bit.test` property): `test`,
  `ci verify` and `sign` skip its tests, for tests that need a setup only the repository's CI makes.
- **Release pull request** (`ci run --release-mode pr`, or `teambit.git/ci.release: "pr"`; manifest mode only): a
  merge to the default branch tags nothing and pushes nothing to it. CI keeps one pull request from `bitx/release`
  (`teambit.git/ci.releaseBranch`, never the default branch) with the next versions - each component's bump from its
  API change since its last release, its dependents patched - written in `bit.lock` and the manifests, and a table
  of them with their API changes; every merge regenerates it (pushed `--force-with-lease`). Merging it tags exactly
  those versions, builds with `--build`, exports and archives the merged lane. Nothing is left to release: an open
  one is closed. On GitHub, GitLab, Azure DevOps and Bitbucket. `bitx ci init` writes `--release-mode pr` into a
  manifest-mode workspace's CI file (GitHub: allow Actions to create pull requests); a CI file written before keeps
  releasing on merge until `bitx ci init` runs again (which switches a manifest-mode repository's to the release
  pull request), as does every `.bitmap` workspace. The CI templates are version 3: `ci init` upgrades an
  unedited earlier block, and `ci init --check` reports it as outdated.
  (Known gap: a dependent's own API-driven bump isn't applied in the release pull request - it's patched.)
- `ci run --no-export`: as `--dry-run` (nothing reaches bit.cloud, no tag, no release pull request), but a pull
  request still gets its comment and check - the impact, and with `--build` this job's build: a repository trying
  bitx in CI before it exports.

### Changed

- `tag --soft` in manifest mode records the exact versions the tag will make (not `patch` / `minor`, with
  `--increment-by`) and writes them into the manifests, so a release pull request shows its numbers. In manifest mode
  `tag` settles a soft tag whose version is already released (the lock wasn't committed back after its release)
  instead of tagging it again; a `.bitmap` workspace's soft tags are legacy's.
- `ci run --build` in manifest mode builds once: its verify step only checks the status, and the build pipeline
  before the export builds and tests what the run exports (it built everything twice before). With `--skip-tests`,
  in a `.bitmap` workspace, or when the run snaps nothing, verify builds and tests as before.
- `build` and `ci verify` lay a workspace's crates out together in one isolated Cargo workspace (as `sign` lays them
  out from their versions) and build it once, with the repository's feature set and target directory: its compiled
  dependencies are reused, each crate compiles once, and each is packaged (`.crate` in `build/`; one with
  unversioned git dependencies isn't). Before, each crate was copied and built on its own, its siblings again. On
  bitx's own repository: `bitx build` 5m+ to 69s, `ci verify` 7m20s to 1m21s.
- `test` and `ci verify` run the repository's own test command when its root manifest declares one
  (`[workspace.metadata.bit] test = "..."` in Cargo.toml, `[tool.bit] test` in pyproject.toml) and every component of
  that language is tested; `bitx test <id>`, or the changed components and their dependents, run their own tests.

## [0.1.0-alpha.18] - 2026-12-06

### Fixed

- `checkout` and `revert` fetch the files of a version the local scope lacks, instead of failing on them; `graph` no
  longer walks into components outside the workspace.
- `create`, `templates` and `new` load a generator env whose code imports Bit's core aspects without declaring them
  (bitdev.react/react-env's tester imports `@teambit/workspace`): they resolve from Bit's runtime, for `require` and ES
  module imports alike, as `start` and the env host load envs. When the runtime isn't installed yet, the first env
  that needs it installs it. `create react-app` right after `init --generator=bitdev.react/react-env` failed with
  `Cannot find package '@teambit/workspace'`.
- `new <starter> --env <env-id>` (or `--aspect`) runs the env's own starter when Bit's core aspects don't have it, as
  legacy does: the env is installed for it (into ~/.bitx, at the given version or the latest) and its starters get
  the env's component as `aspectComponent`. It said `template "react" was not found`.
- `create --aspect` and `templates --aspect` take the env's id with or without a version, as legacy does, and
  `templates --aspect` outside a workspace lists every starter, as legacy's does.
- `bitx apply --help` (or `-h`) alone shows Bit's apply help - its flags, and its usage as `bitx apply` - instead
  of git's `git apply` manual. `bitx git apply --help`, `apply <patch>` and git's flags stay git's.
- An install that gets a 404 (or 400) from bit.cloud's registry (node-registry.bit.cloud, or the configured bit
  registry) without a token sent says why: `not logged in to bit.cloud: its private packages answer 404 - run
  "bitx login", or set BIT_CLOUD_TOKEN`.
- The legacy CLI's login is used whenever bitx has no token of its own (no BIT_CLOUD_TOKEN or
  BIT_CONFIG_USER_TOKEN, none in bitx's config or the OS credential store): its config's `user.token` is read on
  every use, not only at the first-run import - with the credential store on too. The legacy CLI's files are only
  read.
- Two flaky tests: a `bitx start` e2e case whose picked port another process took before bitx bound it now tries
  another port, and the runtime pruning unit tests wait out a dropped lock still held for a few ms by a process
  another test thread was spawning.
- `app list --json` ids are legacy's: a new component's id without a trailing `@` (`acme.demo/apps/hello`, not
  `acme.demo/apps/hello@`), a tagged one's `id@version`.
- `status --json` reports `MissingManuallyConfiguredPackages` as legacy does: packages a forced policy entry (the
  env's, variants', or the component's config) sets that aren't installed, a `+` one too, in legacy's order, as a tag
  blocker - `snap` and `tag` stop on it. A `+` entry no file imports is no longer `MissingPackagesDependenciesOnFs`.
- `status --json` reports `MissingDists` whenever the component's env has a compiler (legacy's `getCompiler`: Bit's
  core envs and the envs built on them, not a harmony-style `*.bit-env.js` env) and its package has no dist, as legacy
  does - not only for components compiled before. Not a blocker.
- Issues the workspace or a component ignores (`teambit.component/issues` `ignoreIssues`) are left out of `status`
  and don't block `snap`/`tag`, as legacy's.
- `status --json`'s `currentLaneId` on main is legacy's default lane id, `<local scope name>/main`, which
  `LaneId.parse` accepts (it was `main`), and `workspaceIssues` is there.
- `mini-status --json` always has `compWithIssues` (empty without `--show-issues`), and with `--show-issues` lists
  every component with issues the pattern matches, not only the new and modified ones.
- `templates --json` has an env template's `installMissingDependencies` when the template sets it.
- A workspace on a lane its local scope doesn't have (cloned or pulled through git) fetches the lane from its remote
  before any command runs, as legacy does: `lane merge`, `lane show`, `lane list`, `status`, `snap`, `export`,
  `switch` and `checkout` work on the lane. `lane merge main` stopped with "lane … isn't in the local scope" and
  `lane list` showed only main. A lane .bitmap says was exported that its remote doesn't have fails the command.
- Snap and tag stopped by component issues list each component with its issues under it, a count and the first few
  names instead of every package, and say what fixes them (`bitx install --add-missing-deps` for missing packages
  and a failed env, the issue's own fix otherwise, `bitx status` for the full list). It was one line per component
  with every missing package on it.
- `lane merge` where a package of workspace.jsonc's policy is both updated (components that merged it cleanly) and
  conflicted (components that didn't) completes, with the conflict against the updated version, as legacy does. It
  stopped with "unable to find the dependency … in the workspace.jsonc" after writing part of the merge. The
  conflict markers are git merge-file's, as legacy's (close conflicts in one block), and conflicts that can't be
  written leave the updates in place and are listed in the merge's output instead of stopping it.
- `lane merge` and `merge` no longer write a configuration conflict for a component aspect whose version moved on
  the other side (an aspect that's a component of another scope, at `0.0.43` on the lane and `0.0.53` on main): its
  new version is merged in, as legacy does. Each such aspect was a `"-"` / `{}` conflict in the merge-conflict file,
  and legacy's file format puts no commas between those blocks, so the resolved entry was invalid JSON.
- `lane merge` and `merge` take a component's side of the config merge from the component as the workspace loads
  it, as legacy does: its aspects and dependency data as `bitx show` builds them now (a dependency of the workspace
  policy at its installed version), not the Version's. A component dependency whose package isn't installed comes
  from the Version after all the others, and a component that's both a dependency and an aspect at one version is
  listed once, as legacy lists them - so without node_modules an aspect that's also imported is compared at the
  aspect's version. A merge could conflict where legacy updates workspace.jsonc, or the other way around.
- A merge-conflict entry that isn't valid JSON fails status, snap and install as legacy does, and the error now
  points at the file's line and column and says what to change (`add a comma at the end of line 7 …`). It said
  only "its JSON is invalid".

## [0.1.0-alpha.17] - 2026-12-06

### Added

- `_merge-lane main <lane>` (Bit Cloud's "update from main") merges diverged components without conflicts, as
  legacy does from a bare scope: a merge snap of each (its files 3-way merged, the merged config and dependencies,
  dependencies on lane components at the lane's versions, `merge <source>` as the message, the lane's and main's
  heads as parents), and the lane's components depending on them snapped along (`bump dependencies versions`). The
  `--json` output lists them in `snappedIds` and `autoSnappedIds`, `--push` exports them with the lane, and
  `--build` builds them natively as `sign` does; a failed build keeps none of them (legacy's `mergeSnapError`, and
  nothing is exported). A merge where an aspect's data changed on both sides, which legacy calculates again by
  loading the aspects, is still refused.
- A download mirror for the release assets, served at https://get.bit.dev once it's set up: each release's archives,
  installers and SHA256SUMS uploaded to a Google Cloud Storage bucket at GitHub's layout (write-once, keyless through
  Workload Identity Federation), with `latest`, `install.sh` and `install.ps1` at its root. The installers read a
  mirror's `latest` file when there's no GitHub redirect. Until the mirror is configured, releases are unchanged.
- `bitx scope update <owner>.<name>` (`--display-name`, `--description`, `--visibility public|private`, `--json`):
  changes a bit.cloud scope's settings through the mutation its settings page uses, for scope admins; a non-admin is
  told who can. Settings the scope already has send nothing (exit 0).
- `init` takes the rest of legacy's flags: `-n/--name` (the workspace's name in workspace.jsonc), `--generator`
  (comma-separated env ids, written to `teambit.generator/generator` `envs` as legacy writes them),
  `-d/--default-directory`, `--reset-scope` and `--reset-lane-new`. `--name` or `--generator` make a `.bitmap`
  workspace, as legacy's, also in a directory whose package.json declares packages: Bit Cloud's workspace creation
  runs `bit init --default-scope=… --name=… --generator=…`.
- `test --json` prints legacy's results: per env `{ data: { components: [{ componentId, results: { testFiles, success,
  start, … }, errors }], errors } }`, the testers' output silenced, `[]` with nothing to test, exit code 1 when a test
  fails; `--summary` (with `--json`, legacy's totals object), `-e/--env` and `--scope` too. `--watch`, `--debug`,
  `--coverage` and `--update-snapshot` are accepted (the tests run once, as usual).
- `install` installs the envs workspace.jsonc lists for the generator (`teambit.generator/generator` `envs`), as
  legacy adds them to the root policy; `templates` and `create` install a missing one first.
- `bitx _merge-lane <source-lane> [<target-lane>]` (legacy's private bare-scope merge, what Bit Cloud's change
  requests run): merges a lane into main (squashed, unless `--no-squash`) or into another lane, or main into a lane,
  from a bare scope, as legacy's mergeFromScope does - the source must be up to date with the target, `--pattern`
  (with `--include-deps`), `--title` / `--title-base64`, `--keep-readme`, the target lane's history entry, and
  `--push` to the components' scopes (or the lane's) with legacy's `lane-merge` origin. `--json` prints legacy's
  object (`mergedNow`, `mergedPreviously`, `unmerged`, `conflicts`, `exportResult`, ...) and `{ "code": 1, "error" }`
  on failure. Conflicts are reported without exporting; diverged components that would need a merge snap made from
  the scope are refused for now.

### Changed

- `build` writes its output outside the workspace in a .bitmap workspace, beside the workspace's capsules in the cache
  (as legacy builds in its capsules), instead of a `build/` folder that showed in git, in searches and to tools
  scanning the workspace. The run prints where; `--dir build` keeps the old place.
- `start` shows previews sooner. An rspack env's dev server now really keeps its build cache between starts: rspack
  1.x reads a persistent cache only from `experiments.cache`, so the cache bitx asked for under `cache` was a memory
  cache and every start built everything again. The cache's version is a digest of the bundler config (loaders,
  rules, aliases, plugins), the bundler version and bitx's preview host, so a config that builds differently starts a
  fresh cache. Changed files invalidate their modules as before. Versions left unused for a day are removed. The
  servers the last start warmed now load their env while `start` compiles and loads the workspace (a process that
  loaded code `start` then recompiled, such as a workspace env, is replaced by a new one). The preview host script
  lives in `node_modules/.cache/bitx/preview` instead of a new file per run in the system's temp dir, and the env
  host's script no longer stays in the temp dir when a signal ends `start`. `BITX_PREVIEW_PREWARM=0` turns the early
  start off; `BITX_PREVIEW_CACHE=0` still turns the cache off.

### Fixed

- `test` without ids tests the new and modified components and their workspace dependents, as legacy does: a change
  in a component is tested where other components use it too. It tested only the changed components.
- `lane switch` from main with components waiting to be exported refuses with legacy's message, before its other
  checks, as legacy does.
- `run` no longer crashes a second after the app starts where there's no browser to open (a container without
  `xdg-open`): the failed open was an unhandled error event. The app keeps running, as with legacy.
- `start --use-source`, `--use-root-modules` and `--show-internal-urls`, and `run --skip-watch`: legacy's flags are
  accepted (Bit Cloud's workspaces run `bit start -p 3000 --use-source`); bitx's UI needs none of them.
- `templates` and `create` no longer fail when a generator env can't load: legacy's warning, and the other envs'
  templates (else the core ones) are listed.
- `new --agent` takes no value, as legacy's (AGENTS.md).
- `bit -v` prints the version, as in legacy (and as `--version`, `-V` and `version` do); it was refused as an
  unknown argument.
- Ripple CI builds of manifest-mode workspaces no longer fail publishing to npm. A version recorded its package.json
  name as `packageJson.name` in its pkg config, and Bit's publish task sends any component with that set to an
  external registry, so a package named the way Bit Cloud names it (`@owner/scope.name`) failed with `ENEEDAUTH`
  against npmjs.org and blocked the components after it. A snap now leaves out a name Bit derives from the id
  anyway; the workspace still names and links the package by it. A package with a name of its own records it and
  is published as before. Versions already exported keep theirs until their next snap.
- `upgrade` of a copy the installer put in from a mirror without GitHub's `releases/latest` redirect (get.bit.dev):
  the latest version is read from the mirror's `latest` file, and the installer comes from the version's own files
  (`download/v<version>/`), which every mirror has, instead of a `latest/download` path it doesn't.
- `status --json` issues have legacy's fields: `description`, `solution`, `isTagBlocker`, `data` and `dataAsString`
  (they had `isBlocker`). Tools that check `isTagBlocker`, as Bit Cloud does before a release, read every issue as
  non-blocking: a component with missing packages, e.g. one `apply -x` had just created, didn't stop the release.

## [0.1.0-alpha.16] - 2026-12-03

### Added

- `scope create --display-name <name>`: the scope's display name on bit.cloud, instead of the one generated from its
  components (or its name).
- `bitx upgrade`: upgrades bitx the way it was installed, with that method's own command, printed before it runs:
  npm's global install (into the same prefix), pnpm, Yarn or Bun's global install, Homebrew (`brew upgrade bitx`),
  the installer again (same directory, same mirror) or cargo (the latest release's tag). It never installs one method
  over another and never uses sudo: a directory you can't write is reported with the command. `--check` says whether
  a newer release exists (npm's `latest` for an npm install, else GitHub's latest release), `--version <v>` pins one,
  `--dry-run` prints the command and runs nothing. A project's dependency, bvm and other copies get what to run.
- cargo-binstall installs the release's prebuilt binary:
  `cargo binstall --git https://github.com/Cocycles/bitx --tag v<version> bit-cli` (from this release's tag on).
- A post-release workflow (`install-smoke`) installs each published release with install.sh (sh, dash), install.ps1,
  npm and Homebrew on Linux, macOS and Windows, and checks the version, the detected install method and `--help`.
- `store install-runtime`: downloads Bit's runtime ahead of time, with the default preview, the core templates and the
  prebuilt UI, outside any workspace, for Docker images, CI cache warm-up and machines that go offline. It uses the
  install's npm configuration, does nothing when the runtime is current and updates an outdated one in place.
  `--json` reports what it installed. `--version` accepts only the Bit version bitx runs on. Store pruning keeps the
  prebuilt UI, the preview runtime and the schema extractor's TypeScript as packages the runtime uses, however long
  they go unused.
- `update-dependencies '<json>'` (`--lane`, `--tag`, `--push`, `--simulation`), what Ripple CI runs to update a
  component's dependents: from a new bare scope, each component's current version (its lane head on a lane) is
  snapped or tagged with the dependencies given at their exact versions - the lane's head, else the highest tag the
  range allows - its Version recorded as legacy records it (dependency entries and the dependency-resolver data at
  the new versions, flattened dependencies and edges recomputed, the `ci` log), built natively, saved and pushed. A
  failed build fails the command and saves nothing. `--simulation` takes the versions to snap and the dependencies as
  given and never pushes.
- `_tag '<json>'` (`--push`, `--rebuild`, `--increment`), what Ripple CI runs to release after a merge: each snap
  becomes a tag with the snap's log and the dependencies at their exact versions, its build data copied from the
  snap when every snap was built successfully (the snaps marked hidden), else built again.
- `_tag` from built snaps runs legacy's tag pipeline on the copied build: each tag is packed (the snap's files and
  artifacts with the snap's package.json at the tag's version and dependency versions) and, for a component whose
  pkg config publishes to an external registry (`packageJson.publishConfig` or `packageJson.name`), published with
  `npm publish` - releases made by Ripple CI reach npm as they did with legacy. A failed publish fails the tag.
- `sign --report-dir <dir>`: a report per component build - `summary.json`, and per component its status, tasks,
  errors, artifacts and its own log (format `bitx-sign-report/1`, in `docs/sign-report.md`). One component failing
  doesn't keep the others' reports from being written.
- The legacy config keys Ripple sets: `capsules_root_base_dir` with `capsules_build_components_base_dir` is where
  `sign`, `update-dependencies` and `_tag` build, `package-manager.cache` is the package store (`BITX_STORE` wins);
  the aspect-capsule keys (`use_dated_capsules`, `capsules_scopes_aspects_base_dir`) are ignored, bitx doesn't load
  aspects into capsules.
- `search` asks bit.cloud as well as the workspace, as legacy's search does: bit.cloud's results are filtered by the
  owner of the workspace's default scope (`--owners` names others, `--skip-auto-owner` none), a failed query is listed
  while the others answer, and `BITX_BIT_CLOUD=off` searches the workspace only.

### Changed

- `install` that plans again (a changed manifest, lock or env): the package store is looked up, and the packages'
  manifests read, in parallel, and each component's directory is listed once per install instead of once per
  component depending on it.
- `bitx version --verbose`: npm's global install under a prefix of its own (a Node install's directory on Windows)
  is npm's global install, and a pnpm, Yarn or Bun global install names its own upgrade command.
- Run as `bit` (`link --as bit`, a binary installed as `bit`, any link or copy named `bit`), bitx spells the
  commands it shows with `bit`: usage lines, help, hints (`next › bit tag`), errors ("run `bit import`"), notes and
  progress; run as `bitx`, with `bitx`. The name is the only difference: behavior, exit codes and files written are
  the same, and `--json` output, generated files (CI workflows, agent instructions) and pull request comments say
  `bitx` either way, as does `--version` (the product's name). The Windows `bit.cmd` that `link --as bit` writes,
  and npm's launcher, pass the name on (`BITX_INVOKED_AS`).
- `tag` and `ci merge`, comparing the auto-tagged dependents' API through their changed dependencies: the old
  versions are written into one tree for all the dependents - each changed dependency's old version once, not once
  per dependent importing it - and written, read and removed off the way in parallel; the dependents' current APIs
  and imports are read in parallel; and the TypeScript pass answers its repeated questions about a type once. On a
  design-system workspace, a tag taking 76 dependents along went from over two minutes to about 13 seconds, one
  taking 120 from over eight minutes to about 20. The bumps, and what the tag says of them, are the same.
- `install` goes through bit.cloud's registry by default, as legacy Bit does (`installFromBitDevRegistry`, default
  `true`): when the default registry is unset or npm's, bit.cloud's registry (or the `registry` in Bit's config)
  takes its place and serves npm's packages too, with your bit.cloud token sent to it when you're logged in, and
  anonymous access otherwise. A custom default registry (an Artifactory) and an `.npmrc`'s scope routes are never
  replaced; `installFromBitDevRegistry: false` installs from npm directly. This replaces asking npm first and falling
  back to bit.cloud. A `bit.lock` that records npm's tarball of a package bit.cloud repacks still installs: that
  tarball comes from npm. `bitx doctor` and the "couldn't reach" message name bit.cloud's registry as Bit's default.

### Fixed

- `impact --repo` (and the CI report's `--impact-repo`): a consumer's code is now type-checked with TypeScript when
  node and TypeScript are there - with the consumer's own compiler options (its nearest tsconfig.json, else strict
  defaults), against the workspace now and with the changed components' old sources - so each break is reported on
  the line that no longer compiles, and what still compiles isn't flagged. Breaks that reach a consumer through
  another component's API (a theme's `Spacing` losing a key used through `<Stack spacing>`, props derived from
  another component's) are found; a narrowed parameter, a widened return or a type changed elsewhere no longer reads
  as "safe"; a workspace compiled without `strictNullChecks` isn't told `string` → `string | undefined` breaks it.
  Only the files whose imports reach a change are checked, and only those with errors against the old sources
  too. `BITX_IMPACT_TYPESCRIPT=off` judges by syntax alone.
- `impact --repo` by syntax (no TypeScript): a callable's change that isn't a required parameter added breaks its
  calls (it was "safe" when they passed enough arguments); a member's change is felt only where the member is set
  (a JSX attribute, an object key), read (`.member`, destructured) or - when it's now required - left out, not at
  every use of its owner; a value narrowed out of a union is reported where it's written (`case "basil"`); a type
  named only in an annotation that still compiles isn't flagged; an enum member's new value is to review; and a
  re-export (`export * from`) is "re-exports", not "breaks".
- `impact --repo`: "N files use the packages safely" no longer counts files with a use that breaks.
- `impact --repo`: a `.bitmap` or a changed package's package.json that can't be read is the consumer's error
  ("unknown"), not a guessed package name that made every repository read as safe.
- `api --diff`, `status`, `impact`: a member removed or changed in a declaration that isn't exported but is part of
  an exported type (`type Base = { wrap?: … }` in `export type StackProps = Base & …`) is a change of that type
  (`StackProps.wrap` removed); it was "no API change".
- `impact` on an exported lane: the API changes are computed there too (it reported none, so every `--repo` was
  safe), and bit.cloud's lane impact failing is said (`remoteError`) with the workspace's dependents instead. An API
  reading that fails is an error, no longer "no API changes".
- `tag` and `ci merge`: an auto-tagged dependent whose own API narrowed through a dependency it imports (its text
  the same: `tooltip?: Omit<TooltipProps, …>` when `TooltipProps` narrowed) is bumped by that change - against the
  dependency's old version, with the same rules as a component's own change (a major, or below 1.0 a minor: 0.0.71
  → 0.1.0). It always got a patch. The tag says which dependents' APIs changed and through what, and
  `--auto-tag-increment` still decides when given (warned about when it's less than the change).
- The same, through a chain of workspace components (theme → stack → card): the old versions of the components in
  between are compared too, reading the old versions of what they import.
- `api --diff` and the bumps by it: a generic function's parameter typed with its own type parameter (`keyof D`,
  `(keyof T)[]`) read as breaking on every comparison through a dependency ("keyof D no longer accepted (now keyof
  D)"); two declarations' type parameters are compared by identity now, as `D` alone already was. A dependent whose
  types TypeScript can't compare across the versions is bumped as a patch, and the tag lists it.
- The pull request comment's Bump column says what the merge tags: the release type applied and the versions
  (`minor · 0.1.26 → 0.2.0 (0.x: a breaking change bumps the minor)`, `minor · 2.0.88 → 2.1.0 (to review: bumped
  as a feature)`). Below 1.0 it said "major" or "minor" while the merge bumped the minor or patch. `ci merge` prints
  the note `tag` prints for type changes bumped as features.
- `ci merge` after a pull request's merge compares the API with the components' last versions, which it bumps
  from. It compared with the pull request base's merge-base - the merged commit itself - so nothing read as changed
  and every component was tagged as a patch. The comment says its changes are since the base, the Bump from each
  unit's last version.
- An API that couldn't be worked out (status failed, a version or one of its files missing from the local scope)
  was read as no API change: `tag` and `ci merge` tagged everything as a patch, the comment said "No public API
  changes", `--fail-on` passed. A tag or merge bumping by the API now stops with "API not checked: <reason>" (a
  release type given tags without it, said), and the report and `impact` say "API not checked".
- A version whose files can't all be read is an error, not an old API without those exports (minor instead of
  major); a component the TypeScript pass failed on is said ("not fully analysed") and its verdict isn't cached.
- `status`: a remote that couldn't be asked (offline, auth) no longer rewrites `.bitmap` to the local head; a
  component object that can't be read isn't treated as missing (the entry reset to new); a scope whose interrupted
  commit can't be recovered is an error, not every component pending import; a new component's dependency
  detection error is the status's, as a snapped component's is. `status --quick` stops on a scope or an object it
  can't read too, instead of listing those components as unmodified.
- An interrupted commit's journal that can't be parsed stops with an error instead of being deleted (the commit was
  left half done); journals are written whole, then renamed into place.
- `export` of a lane: a scope that couldn't be asked whether it has a new component's name stops the export
  instead of skipping the check (the lane could never be merged).
- `impact --repo`: directories that can't be read are listed as unreadable; `impact --base` errors when the
  workspace's path can't be resolved instead of finding nothing changed; a manifest-mode first tag whose release
  couldn't be compared says why instead of "no release to compare with".
- `build`, `compile`: a workspace inside a dot-directory (a `.claude/worktrees` checkout, a clone under `~/.cache`)
  builds its `*.docs.mdx` files as any other. A compiler judges a file by its path, and its glob patterns never
  match through a dot-directory: the MDX compiler's docs patterns missed, so the docs file was neither compiled nor
  copied to dist, and the preview failed with "Can't resolve …/dist/<name>.docs.mdx". The directories above the
  component are judged without their dots now; the component's own paths as they are.
- `ci merge` says why a merged pull request's lane wasn't archived (the git host's error, the branch's lane not
  found); a failed `ci run` whose pull request host can't be reached says the comment wasn't posted.
- `install`: a package directory deleted from node_modules - one only another package depends on, not just a root's -
  is laid out again. The install said "already up to date" and left the package missing. Each install records the
  package directories it laid out, and the next one checks they're all there before it says so (a few milliseconds
  for 3,000 packages); an install that plans checks every package the plan lays out, so one deleted before this
  version is repaired too.
- `install`: a workspace moved or copied to another directory is linked again: its component packages linked the
  files where it was (a renamed folder left them dangling, a copy used the original's files) while install said
  "already up to date".
- `install`: a workspace env (one of the workspace's components) is read from the workspace for its env.jsonc peers.
  It was fetched from a registry at the version its components were tagged with - a network round-trip on every
  install that plans, or, when the registry didn't have it, a second planning of the whole workspace. And an edit to
  its env.jsonc, or a component set to another env, now installs again: "already up to date" missed both.
- The pull request's comment links the lane's name to its page on Bit Cloud, on every run, a run with nothing new to
  export too (it named the lane in plain text, and linked Bit Cloud only after an export), and its change request
  when it has one (`--change-request`).
- **Python, Rust and Java/Kotlin components**, next to JavaScript ones, in manifest mode. A component is a package
  folder: a `pyproject.toml` project (a uv workspace's members, a repository of independent projects, or the root's
  own), a crate (a Cargo workspace's members and the crates its `[patch]` points at), a Maven module or a Gradle
  project. Names come from package names (crate, PyPI project, Maven artifactId, Gradle project); `bitx init` takes
  the default scope from the git remote. Python and Java are on where `workspace.jsonc` lists them in `languages`.
- `status`, `impact` and the dependency graph read each language's manifests: the workspace components a project
  depends on, imports of another component its manifest doesn't declare (only module-level Python imports; what only
  tests import becomes a dev dependency), and API changes (Python, Rust, Java and Kotlin public APIs). A cycle of
  Python projects (Python's packaging allows it) is shown, not an issue.
- `tag` writes each component's new version where its build reads it: `[project] version`, a dynamic version's file
  (hatch, pdm, setuptools, flit), `Cargo.toml`, a pom or a Gradle build, and the pins other components have on it. A
  version computed from git tags (hatch-vcs, setuptools-scm, uv-dynamic-versioning) is recorded and handed to the
  build; one that isn't semver (a release script's placeholder) isn't rewritten.
- Each version records its dependency graph (`dependenciesGraphRef`, schema `bitx/1`, packages by purl with their
  hashes), its package name and the registries its manifest publishes to - for a crate, also the `Cargo.toml` it
  builds with outside the repository.
- `sign` builds Python projects and crates from their versions alone, as Ripple runs it: exactly the packages the
  graph recorded (markers evaluated for the build's interpreter, git dependencies at their locked commit), projects
  resolved by different locks in separate environments, and a wheel or `.crate` artifact. `--tasks` runs only the
  tasks named (not for JavaScript pipelines yet).
- `import` of a crate or a Python project into another workspace: the workspace components it needs come along as
  source, and it joins that workspace's Cargo or uv members.
- Core envs `cocycles.envs/python`, `cocycles.envs/java` and `cocycles.envs/rust`; `export` refuses components on
  them until the `cocycles` scopes exist on bit.cloud (crates keep their current env for now, and export as before).
- Bit Cloud's workspace commands, native, with the JSON their callers parse: `apply --file <f> --json` (files and
  config into components from a JSON array: workspace components updated, missing ones imported, new ones created,
  forks; then install, and `--snap` / `--tag` / `--push`), `get-deps <pattern> --json [-c] [--flat]`, `mini-status
  --json` (`ms`, legacy's `{ modified, newComps }`), `import --json` (`{ importDetails, missingIds }`, the import's own
  output on stderr), `log-file <filepath>` and `insights` (circular and duplicate dependencies). `apply` stays git's
  when its arguments are git's; `bitx git apply` always is.
- `lane merge --build` runs the build pipeline on the merge snaps, as `snap --build` (a failed build resets them).
- `show -c`, and `-c` before the ids in `check-types`, `test` and `validate` (as agents write them), are accepted.
- `BITX_NODE_OPTIONS`: Node options put first in `NODE_OPTIONS` for every Node process bitx starts, so a sandbox's
  preload (a network guard, an env scrub) runs in `run`'s apps, dev servers, build tasks and tests; `BITX_COMMAND` names
  the running command. `NODE_OPTIONS` itself always reaches them unchanged.
- The installers (`install.sh`, `install.ps1`) say "already up to date" when the release asked for is the one
  installed, instead of "upgraded: X -> X".

## [0.1.0-alpha.15] - 2026-12-03

### Added

- Install without npm: `curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh` on
  macOS and Linux (into `~/.bitx/bin`), `irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 |
  iex` on Windows (into `%LOCALAPPDATA%\bitx\bin`), and `brew install cocycles/tap/bitx`. The installers check the
  download against the release's `SHA256SUMS`, upgrade in place when run again, take `--version`, `--dir`,
  `--modify-path` and `--quiet`, edit no shell profile or PATH unless asked, and leave an npm install alone.
- Each GitHub release has `bitx-<version>-<target>.tar.gz` (`.zip` for Windows) archives with build provenance
  attestations, `SHA256SUMS`, `install.sh` and `install.ps1`; a release on npm's `latest` tag is GitHub's latest
  release, so the installer URLs always serve the newest.
- `bitx version --verbose`: the binary's path, how it was installed (npm, Homebrew, the installer) and the command
  that upgrades it.
- `status --quick`, legacy's flag: the new components, and those whose files changed, from their files alone - no
  dependency, config or API check (legacy's description). Its `--json` is legacy's `{ modified, newComponents }`,
  and `--classic` prints legacy's text. On a 134-component workspace it takes about 0.1 s.

### Changed

- `status` in a terminal prints right away. A modified component whose API change the workspace's TypeScript still
  has to judge shows "checking API…", and the status is redrawn with the verdict when it's ready. When the status
  is taller than the terminal, the verdicts are added below it instead. The verdicts are the same as before.
  Redirected output and `--json` still print once, with every verdict. `BITX_STATUS_LIVE=0` or `1` turns the live
  output off or on.
- `status`, `api --diff` and the other API checks start TypeScript faster on large workspaces: reading the
  tsconfig no longer lists every file it would include. That listing took about 0.5 s on a 134-component
  workspace.
- `status` no longer reads the components a changed component imports when its verdict comes from the cache.
- `status` keeps the imports it finds in each file, by the file's content, so unchanged files aren't parsed again.
  It also reads the components' models in parallel when it checks `.bitmap` against the scope.
- `BITX_NO_CACHE=1`: `status` and the API checks skip their caches and compute everything again.

### Fixed

- `compile` writes into an env compiler's own output directory (its `getDistDir()`, e.g. `out` for an esbuild
  compiler whose package.json `main` is `out/extension.js`), as legacy does, instead of refusing anything but `dist`;
  `status` reads that output when it checks for missing builds.
- The IDE API (the VS Code extension): absolute paths in Windows form on Windows, local dates on Windows, and deleting
  components on a lane (`--lane`, `--update-main`, `--range`, as legacy's `deleteComponents`).
- `status` re-ran TypeScript after an install that rewrote the components' generated linter configs, such as
  `.eslintrc.json` pointing at a new hash after a bitx upgrade. Cached API verdicts now depend on the content of the
  files TypeScript reads (code, declarations, JSON), not on their modification times. A rewrite with the same
  content, or a change to a style, doc or linter config, keeps them.
- The file-hash cache also compares each file's change time (ctime), as git does, so a change that keeps the size
  and modification time is still seen. The cached APIs, imports and verdicts are tied to the bitx build that
  computed them.

## [0.1.0-alpha.14] - 2026-12-02

### Fixed

- `api --diff`, `status`, `impact` and the CI report: a member removed from an exported object type is breaking,
  even when the old and new types are assignable both ways (`{ a?: X; b?: Y }` and `{ a?: X }`) - code reading `b`,
  and object literals or JSX props setting it, no longer compile. It was "compatible · equivalent type". TypeScript
  now compares members by name and each member's type where it's used: a function's parameters as inputs (every
  value they took still taken - a literal dropped from a union breaks), its return as an output, an exported type
  alias or interface both ways (narrowed is breaking, not review).
- The same: the exports whose types name a changed declaration (`type ButtonProps = WithIcons | WithoutIcon`, a
  component taking `ButtonProps`) are compared too, their text unchanged - each listed with the declaration it leads
  back to ("through `WithoutIcon`: …") when its type changed.
- The same: a type that changed in another workspace component or package (`tooltip?: Omit<TooltipProps, …>` when
  `TooltipProps` narrowed) reaches the exports that name it, and the old version is now compared against the old
  versions of the components it imports - it read their edited files, so the two sides were always the same.
- TypeScript's verdicts that read a breaking change as compatible or review: a property made required when its
  type already holds `undefined` (`content?: ReactNode` → `content: ReactNode`) was "same type"; an enum member's
  value change was "same type" (its literal prints by name); a method's narrowed parameter was "equivalent"
  (methods are compared both ways by TypeScript, so each parameter is compared on its own now); a generic's
  narrowed constraint was review; and any type intersecting React's HTML attributes, or naming one of an installed
  package's classes, was "with `any` in it" or "compared by identity" review. A required prop made optional or a
  prop's values widened on a props type consumers create is a feature, no longer compatible.
- A package with its own node_modules (pnpm's isolated layout): its old version resolves its imports through them
  - they were unresolved, so types holding them read as `any`.
- `status`: a component whose API changed in a way that's safe for consumers says "· api compatible", and an API
  that couldn't be worked out says "API not checked: <reason>" instead of showing no verdict.

## [0.1.0-alpha.13] - 2026-12-02

### Fixed

- `install` reads npm's configuration wherever npm and pnpm read it, so a workspace behind an Artifactory registry
  installs from that registry. Before, bitx read only `~/.npmrc` and the workspace's `.npmrc`. A registry set
  anywhere else was missed, and every download went to registry.npmjs.org, which such networks often block. The
  sources, highest precedence first: `npm_config_*` / `NPM_CONFIG_*` (and `pnpm_config_*`) environment variables,
  the workspace's `.npmrc`, pnpm's `auth.ini`, the user's config (`$NPM_CONFIG_USERCONFIG`, else `~/.npmrc`), the
  global config (`$NPM_CONFIG_GLOBALCONFIG`, else `<prefix>/etc/npmrc` for the `node` on PATH: Homebrew, nvm,
  `%APPDATA%\npm` on Windows), npm's builtin config, and pnpm's global `rc`.
- `.npmrc` values are read as npm reads them: `${VAR}` and `${VAR?}` expand in keys and values, quotes and inline
  comments are handled, and `~/` and relative paths resolve for file settings.
- Registry credentials match npm's: `_authToken`, `_auth` (Basic) and `username` with `_password`, keyed by the
  registry's URL prefix. A tarball the registry serves from elsewhere on its host gets them too. Unscoped
  credentials, as older Artifactory setup instructions write them (`_auth=…` with `always-auth=true`), go to the
  registry their file sets, else to the default one. A token whose variable isn't set is never sent as written.
- Proxies: `https-proxy`, `proxy` (and pnpm's `http-proxy`) and `noproxy` from npm's config, `HTTPS_PROXY` /
  `HTTP_PROXY` / `NO_PROXY` in any case, as npm reads them. Also honored, as in legacy Bit: workspace.jsonc's
  dependency-resolver `proxy`, `httpsProxy` and `noProxy`, and Bit's global `proxy`, `https_proxy` and
  `proxy.no_proxy`.
- TLS: `strict-ssl=false`, and CA certificates from `cafile`, `ca`, `NODE_EXTRA_CA_CERTS`, workspace.jsonc's
  `ca` / `cafile` and Bit's `network.ca` / `network.cafile` are added to the system's trust store.
- `network-concurrency` (from npm's config, workspace.jsonc's `networkConcurrency` or Bit's `network.concurrency`)
  limits concurrent registry requests. Without it, tarballs download 16 at a time, as pnpm does. It was 48.
- A tarball whose integrity a scoped registry doesn't match is looked up on the configured default registry, no
  longer on registry.npmjs.org directly.
- When the downloads from one host fail with cut or refused connections, `install` tries them once more, a few at
  a time. If they still fail, it prints one message instead of a line per package: the host, the package count, and
  the registry and proxy bitx used, with where each was set. A host that never answered and cut a run of
  connections isn't retried for every package, so such an install fails in seconds instead of minutes.
- `doctor` has a "check npm registry config" diagnosis. It shows the registry, scoped registries, the kind of
  credentials sent (never the credentials themselves), the proxy, TLS and concurrency settings, and where each was
  set. It fails when a registry or credential setting names an unset `${VAR}`, or when a CA file can't be read.
- `sign` installs once. It read the components' envs only after installing, so a build installed three times: once
  without the envs, again once the env was in node_modules (its peers), and a third time for the env's own
  dependencies, which also left packages "planned without" some of their dependencies. The envs are now read from
  the package store before the install (fetched from the registry, bit.cloud's for a component's package), and one
  install plans the components' dependencies, the snaps they depend on and the envs' peers together. The env's peers
  are installed for an env snapped on a lane too (its version is `0.0.0-<hash>`).
- `install`, and the install of `ci run`, on a fresh machine (a CI runner, a new clone): one pass instead of two
  when the components' env comes from the registry. Its env.jsonc peers are read from the package store while the
  install plans, and the planned packages are fetched before the plan reads their manifests (whether a package is
  an aspect, which of its peers it also depends on), so the install doesn't lay out node_modules and then plan
  everything again. The plan is the same on a cold machine as on a warm one.
- `sign` reads the build pipeline of an aspect-based env written against the getter env API, whose env class calls
  the React env it was handed (`this.react.getBuildPipe(...)`): the core envs it gets now have their Bit 2.2.164
  pipelines (React's and Node's TypeScript compile and Jest, the aspect env's Babel compile too), so the env's tasks
  are known and its Jest runs, instead of "the env's build pipeline can't be read (TypeError: this.react.getBuildPipe
  is not a function)". An aspect-based env that doesn't define its own pipeline gets the React env's, as in Bit.
- `--log` printed a command's error twice.

## [0.1.0-alpha.12] - 2026-12-02

### Changed

- `ci run` / `ci pr`: the pull request's report says why it has no Ripple CI result. When bit.cloud refuses the
  token's reads of Ripple CI (an access token, until bit.cloud accepts them there), it says "Ripple CI not checked"
  with the reason and a link to the lane's builds on bit.cloud, instead of "Ripple CI unknown"; a run that exported
  nothing new says "no new build: nothing new exported". The lane line reads "updated: mirrors `<commit>`".
### Fixed

- `install`, `link`, `snap`, `ci verify` and `ci run` on a machine without Bit's runtime (a CI runner): an env whose
  code imports Bit's core aspects (bitdev's envs' tester imports `@teambit/workspace`) gets them linked from Bit's
  runtime - installed for it - and is asked again, instead of failing to load for the rest of the command. Its
  package.json props were lost: links and capsules had no `"type": "module"`, and an ES module build failed as
  CommonJS (`TS1470`). A build from a version without the env's props whose env can't be asked says so,
  once per env, and a snap says its new versions don't record them.

## [0.1.0-alpha.11] - 2026-12-02

### Added

- `impact --markdown`: the report as GitHub-flavored Markdown, for a pull request comment or a job summary. A
  verdict line (`✅ No public API changes`, `🟢 2 API changes · 2 features (minor)`, `⚠️ 2 API changes · 1 to
  review`, `🔴 3 API changes · 1 breaking (major)`), a table of the API changes with each unit's suggested bump and
  its Bit Cloud page, who's affected (each `--repo` use linked to its line at the commit that was read, Bit Cloud's
  dependents by scope), and the changed signatures as diffs. Long lists fold away.
- `ci run` and `ci pr --wait`: the pull request's comment and check run lead with the change's impact, rendered
  like `impact --markdown`: its API changes compared with the pull request's base, and who they reach (Bit Cloud's
  dependents when logged in, and the repositories named with the new `--impact-repo`). Then the build, a "Review on
  Bit Cloud" line (the lane's API changes, visual compare and impact) when the lane is on Bit Cloud, and a footer
  with the commit, the time and the job's log. When the impact can't be measured, the report says why instead.
- `ci run` / `ci pr --fail-on breaking|review|never`: the API change that fails the pull request's check run. By
  default a breaking change fails it, and a change TypeScript couldn't judge makes it neutral. The run itself
  doesn't fail on an API change.
- The check run annotates the lines a reviewer should look at: each breaking change (or one to review) at its
  declaration in the head commit, or where the diff removed it, and the build's TypeScript, lint and test failures
  when their file and line are known.
- A pull request's run writes the same report to `$GITHUB_STEP_SUMMARY`, before the run's own summary table.
- `ci run`: the branch's lane mirrors the branch through the pull request's life. Each update marks the git commit
  it mirrored on the lane's history, so the next run, on a fresh runner, can tell a push on top from a rewrite. A
  push snaps the new commit on top of the lane, and the same commit again snaps nothing. A force-push or rebase
  resets the lane to the branch as it is now: the snaps start from main's versions and components the branch no
  longer changes are dropped. When the branch merges or rebases onto main after main released new versions, the
  lane is reset onto those versions. The lane keeps its name and lane object through a reset, so its change request
  stays on it. A reopened pull request gets its lane back, re-created under the lane object its change request is
  on. The run's summary, `--json` (`laneSync`) and the pull request's comment say what happened to the lane, such as
  "reset to match the force-pushed branch".
- `link --as bit`: creates a `bit` command that runs bitx, next to the `bitx` you ran (npm's global bin directory
  for the npm package, a `.cmd` shim on Windows). An existing `bit` that isn't bitx's is left alone unless
  `--force`, which moves it aside as `bit-legacy`; `--remove` undoes it and puts `bit-legacy` back. `bit` is the same
  program: it behaves and prints exactly as `bitx`.
- Custom package names: a component whose package name Bit Cloud's registry doesn't map back to its id (e.g.
  `@slice/oven` in org `cocycles`) records its package name and target registry on its version (the pkg aspect's
  data, `customPackage`: from `publishConfig.registry`, else the .npmrc registry for its npm scope, else npmjs), and
  `bitx status` and `bitx export` say where it's published and why Bit Cloud doesn't serve it - information, never
  an error.
- `bitx export --create-scopes` (and `bitx ci pr|merge|run --create-scopes`, or `BITX_CREATE_SCOPES=1`): a bit.cloud
  scope the export needs that doesn't exist is created when you're an admin of its owner. In a terminal an admin
  is asked instead; anyone else gets a message naming who can create it (the owner's admins) and the alternatives
  (`bit.scope` / `defaultScope`), before anything is sent.
- `bitx scope create <owner>.<name>` (`--description`, `--public` / `--private`, `--json`): creates a bit.cloud scope
  when you're an admin of its owner; one that exists already exits 0 ("already exists"), so CI can run it every
  time. Anyone else gets a message naming who can create it. Bit has no such command (it creates bit.cloud scopes in
  the web UI only).
- Scopes bitx creates (`scope create`, `export --create-scopes` or its prompt) go through bit.cloud's scope
  provisioning when the server has it: the packages going into the scope (name, description, keywords) let it
  generate the scope's display name, description and icon; a given `--description` is kept. An older bit.cloud
  gets the plain scope creation.

### Changed

- `ci run` on a pull request whose CI checkout is its merge with the base branch (GitHub's default, GitLab's merged
  results, Azure's pull request builds) checks out the pull request's head first, so the lane, the build and the
  impact are the branch's changes, measured from where it forked. The push event's run and the pull request event's
  run of one push mirror the same commit, and the second one has nothing to snap.
- A lane removed from a scope directory (`lane remove --remote`, `ci run` archiving a lane) moves its lane object to
  the scope's `trash/` directory, as Bit's scope does. A lane exported later under the same name and hash starts
  over instead of being merged into the removed one.
- The pull request's comment, check run and GitLab, Azure DevOps and Bitbucket status are named `bitx` (they were
  "Bit"). A branch protection rule or merge check that requires the "Bit" check needs the new name.
- A failed build in the pull request's comment shows each failed unit and task with the first 10 lines of its
  errors, folded, and a link to the whole log. An error of the CI setup (the token, permissions, the package
  registry, the network) is one sentence pointing to the job log, and nothing posted carries the environment's
  secrets.
- Package → component ids follow Bit Cloud's registry: without a `defaultScope` set in workspace.jsonc,
  `@owner/scope.a.b` becomes `owner.scope/a/b` and `@owner/name` becomes `owner.general/name` (the org's default
  scope, as `npm publish` to Bit Cloud does), so `npm publish` and `bitx export` give a package the same id. With
  a `defaultScope` set, every package goes to that scope, named by its package name without the npm scope
  (`@slice/ui.button` → `<defaultScope>/ui/button`; a name in Bit's own form for that scope drops the scope part).
  `bit.scope` / `bit.name` in a package.json still come first, and package names are kept as they are. This is a
  behaviour change for workspaces without an explicit `defaultScope` (`bitx init`'s placeholder `my-scope` doesn't
  count): `@acme/button` was `acme/button`. Components bit.lock already tracks keep their ids.
- The bit.cloud token's environment variable is `BIT_CLOUD_TOKEN`; the legacy `BIT_CONFIG_USER_TOKEN` (Bit's
  `user.token` config) still works everywhere. `BIT_CLOUD_TOKEN` wins when both are set, an empty one (a CI secret
  that isn't set) counts as unset, and the processes bitx runs (Bit's runtime) get the token as
  `BIT_CONFIG_USER_TOKEN` too. `bitx ci init` writes `BIT_CLOUD_TOKEN` for a new setup; an existing bitx block, and
  a Bit CI `--migrate` replaces, keep the secret name they use.
- `bitx ci init`'s templates are v2: they cache Bit's runtime (`~/.bitx/runtime`, ~1 GB) across runs - GitHub keyed
  on bitx's version, GitLab, Azure and Bitbucket beside the package store - and name `BIT_CLOUD_TOKEN`. A v1 block is
  reported by `--check` as outdated (it keeps working, and `--check` doesn't fail for it); `bitx ci init` upgrades it.
- `bitx ci init`'s first next step on GitHub is the command to run, `gh secret set BIT_CLOUD_TOKEN -R <owner/repo>`,
  with the token to create (write access to the workspace's scopes) and where bit.cloud makes it.
- `bitx install` fetches the objects of the versions .bitmap names that the local scope lacks (a `git pull` of
  `bitx ci merge`'s .bitmap commit), as Bit's install imports first; `--skip-import` skips it. `bitx status` lists such
  components under "new versions to import" with `bitx import`, not as invalid.

### Fixed

- `impact` on more real releases: a renamed type parameter (`T` → `TInstance`) or one given a default is compatible; a
  Rust function's type parameter the arguments don't determine, added or removed, is breaking (every call names it);
  a callback now called with fewer arguments (or a closure with another arity) is breaking; a Rust type alias of the
  crate's own type compares through it, and an enum becoming an alias is breaking (`use E::*` stops compiling); a
  `#[derive]` counts as the impls it writes; an auto trait's impl dropped, or an item becoming `#[doc(hidden)]`, is
  no removal; enum discriminants compare by value; an exhaustive enum variant gaining a field is breaking.
- `impact` reads a `-sys` crate's `extern "C"` functions and statics, items inside `cfg_if!`, and macro bodies with
  attributes in type position; a glob of the crate's own module isn't a line of its own.
- `impact` finds a root package marked `private` that's published from a build folder (a `publishConfig`, or a
  publish, deploy, release or package script), and doesn't soften its breaking changes as unpublished; a TypeScript
  package's hand-written declarations (`"types": "types/index.d.ts"`) are its API.
- `impact`: a required member added to an interface the package itself hands out (a method's result) is to review, not
  breaking, even when consumers pass it back.
- `impact` doesn't suggest `bitx install` or TypeScript's `export *` wording for a crate's changes.
- `bitx ci run` / `ci pr` / `ci merge` without a bit.cloud token (no BIT_CLOUD_TOKEN / BIT_CONFIG_USER_TOKEN, no
  login) fail before any install or work, with the steps for the CI the job runs in: on GitHub the secret to add
  (`gh secret set BIT_CLOUD_TOKEN -R <owner/repo>`, or the one the workflow passes), the scopes it needs write access
  to, and where to create it. A dry run, and a workspace exporting only to its own remotes, need none. It ran the
  install, Bit's runtime, the build and the tag first, then failed at the export.
- An export bit.cloud refuses for the token ("please make sure that your logged in") says which token bitx sent
  (`BIT_CLOUD_TOKEN`, `BIT_CONFIG_USER_TOKEN`, `--token` or the login - never the token) and the likely fix: missing,
  invalid or expired, or without write access to the scope.
- `bitx ci merge` on a direct push to the default branch: no "merged PR" (it says "merged PR #N" for a pull request's
  merge), and no warning about the lane cleanup - there's no pull request lane to archive.

- `status` / `snap`: a crate's JavaScript (a bundled tool's sources, a fixture) isn't read for npm imports: its
  dependencies are its Cargo.toml's. A crate carrying an npm project got that project's imports as missing packages.
- `ci run`: every run of a pull request updates its comment and check run, without `--change-request` too. Since
  change requests became opt-in, a run without them didn't report to the pull request at all, so the comment kept
  an older run's outcome (such as a failure the next push had fixed). The run's summary says the action was "lane",
  not "lane + change request", when change requests are off.
- `build`, `ci verify` and `ci … --build` report a compile that fails on another env's component's source. A
  TypeScript compile that type-checks a dependency's `.ts` source through its package (a dependency on an env whose
  compiler checks nothing) put the dependency's diagnostics on the dependent; bitx dropped them, expecting the
  dependency's own compile to report them. Bit's builder still failed the task and skipped what depends on it, but
  no error was printed, the env summary showed the task as passed, the totals said `0 failed` and the build exited
  0. Those diagnostics now fail the dependent's compile, printed under it; only a diagnostic the dependency's own
  compile already reported is left out.
- A task Bit's builder fails always counts as failed: when its results carry no error (or an empty one), each of
  its components fails with a reason, so the env summary, the totals, the exit code and `ci` agree with the
  builder's "has failed". The pipeline's closing line says `Failed` instead of Bit's `Succeeded` when a task
  failed or threw.
- `tag` and `ci merge` (manifest mode) bump a package by its API change when no git tag marks its last release. CI
  never creates git tags, so a package that bit.lock didn't track yet but that was released to its scope (a fresh
  repo of released packages, a version commit that never landed) was tagged as a first version, bumped as a patch
  whatever its API change, on a history of its own. Its last released version now comes from the scope: the tag
  compares the API with it and continues its history.
- `install` in a single-package repo installs the root package's own dependencies (and its env) and links it under
  its package name. It planned only the packages below the root, found none, and said "already up to date" while
  `status` listed the dependencies as missing.

- `snap` / `tag`: a renamed package records its new name. The package name a version records was carried from the
  version before, so after a rename (package.json `name`, pkg config `packageJson.name`) install linked the
  component under its old name, looked for the new one in the registry, and dependents kept the old name. `install`
  also links a workspace component under its current name before it's snapped again.
- `tag` / `api`: an unchanged `exports` subpath isn't an added entry point. A released version's package.json isn't
  one of its files, so its subpaths were missed and every release of a package with one bumped minor.
- `snap` / `tag` record the env's package.json props (the `teambit.pkg/pkg` aspect's `packageJsonModification`, such
  as `"type": "module"` and `exports`) on every component, as Bit does, also when the env can't be asked through
  Bit's runtime (a CI runner). Such versions had no pkg aspect, so a build from them (`ci pr --build` building an
  auto-tagged dependent, Ripple, `sign`) wrote a capsule package.json without `"type": "module"`, and an ES module
  component failed as CommonJS (`TS1470`). A version already exported without the props gets them on its next
  snap, and builds and workspace links of it use the env's props meanwhile.
- `snap` / `tag` without Bit's runtime (a CI runner) record the rest of what Bit records about a component's env,
  too: the dev-file patterns from the env's env.jsonc `patterns` (its tests, compositions with `*.preview.*`, docs and
  its own fixtures; an installed env's as well as a workspace env's), so a fixture's or a preview's packages are dev
  dependencies; the schema aspect's data; the env's descriptor (type, name, icon) on a new component; and the preview
  data (the env's preview config and what the env component supports). A version an older bitx made without them
  gets them on its next snap. Bit's builder plan (`plannedTasks`) still needs Bit's runtime.
- A new version's extension entries are written as Bit 2.2.164 writes them (`extensionId`, `config`, `data`,
  `legacyId`, `name`), whatever order the parent version had them in.

## [0.1.0-alpha.10] - 2026-12-01

### Fixed

- `compile`, `build` and `check-types` use the TypeScript Bit uses. Components on Bit's core React/Node envs (and the
  envs built on them) compile with the TypeScript those envs hand their compiler, and an env that passes its own
  `typescript` compiles with that one; `check-types` checks with Bit's bundled TypeScript, as `bit check-types` does.
  bitx took the TypeScript compiler package's newer TypeScript, so some files compiled differently from Bit's (an
  added `"use strict"`, comments inside JSX dropped).
- `snap` / `tag` build each component's flattened dependencies and edges from one graph of every source, as Bit
  does: the components' own dependencies, every previous version's flattened edges and the stored edges of the
  dependencies none of those covers. A dependency an older Bit versioned (its stored graph without some edges) got
  only the edges its dependent's own previous version had.
- `snap` / `tag` record the env's descriptor in the envs aspect (type, name, icon) as the env gives it now, as Bit
  computes it on load: a component last versioned by Bit 1.x kept the env's type that Bit recorded (the env's name).
  An env component that its last version didn't record as an env gets its own descriptor and the env's preview
  support data.
- `install` on a fresh machine (a CI runner) gets Bit's runtime before its compile and config steps, which load
  the envs from it. The config step ran first, found no runtime and wrote no config files, so tests then failed on
  the missing `node_modules/.cache/tsconfig.bit.*.json` that the workspace's `tsconfig.json` extends.
- `impact`: a package whose entry is build output below its own folder (`lib/dist/es5/main/x.js`, built from
  `lib/src/index.ts`) is found, with or without `bitx init`. A workspace where no package could be read says so
  instead of "nothing changed".
- `impact`: a type parameter added without a default (a Rust struct, enum or trait, a TypeScript class, interface or
  type) is breaking: every use naming the type must pass it. One removed is breaking too.
- `impact` (Rust): a required trait item (no default) with a new signature is breaking: every implementation must
  change to match. A parameter renamed alone isn't.
- `impact` (Rust): a private field added to a struct whose fields were all public is breaking: struct literals and
  full patterns elsewhere no longer compile.
- `impact` (Rust): `impl` headers are compared with lifetimes elided, so `impl<'a> From<&'a X>` and `impl From<&X>`
  are one impl, not one removed and one added.
- `impact` (Rust): a type moved into a macro call (`define!(… I256 …)`) is reported as generated by the macro and
  not compared, not as removed, without a line per member it had.
- `impact`: a const typed by what set it (`const x = make(…)`) now written out isn't compared as if the call's
  arguments were parameters.
- `impact`: redundant parentheses around a type (`(A | B)` and `A | B`) aren't a type change.
- `impact`: a method that now returns a `Promise` where its return type was inferred is no longer "likely the same":
  code using the result must await it.
- `impact`: TypeScript's inferred-type checks and hints run for JavaScript and TypeScript packages only, not crates.
- `impact` extracts only the changed components' files at the base commit, not the whole repository: much faster
  on large repositories.

### Changed

- `bitx ci run` leaves bit.cloud change requests alone unless `--change-request` is passed: a pull request's run
  exports its lane and posts its comment and check, a merge releases, a closed pull request archives its lane.
  (bit.cloud's change request API doesn't accept access tokens yet.)

## [0.1.0-alpha.9] - 2026-12-01

### Fixed

- `bitx ci run`: when bit.cloud refuses a pull request's change request ("access denied"), bitx says why: the org's
  change request permission setting and bit.cloud's reason, or that the token isn't recognized as a user.
- `snap` / `tag`: a component that depends on a dependency cycle snapped in the same run records the cycle's whole
  closure as its flattened dependencies and edges, as Bit does. Only the cycle's members got it; their dependents
  were left with part of it.
- `snap` / `tag`: a component's config policy entry with no value (`null` or `""`) is ignored, as Bit ignores it,
  and the package keeps its detected version. bitx recorded it as a forced empty version.
- `snap` / `tag` with the missing-package issue ignored: a package that isn't installed is no longer recorded as a
  dependency with an empty version (Bit leaves it out).
- `snap` / `tag`: a package the component's config lists as a dependency and its env as a peer is recorded once,
  as the config's dependency (at the end of the list, as Bit puts it). It was recorded twice.
- `snap` / `tag` record a component's config policy in Bit's order (each lifecycle's entries last-first), so a new
  version doesn't differ from what Bit makes only by that order.
- `snap` / `tag`: the dev-file patterns a workspace env defines are keyed by the env with its version, as Bit keys
  them, also when the env is versioned in the same run.
- `snap` / `tag`: with no env set on the envs aspect, the env is the first env among the component's aspects, as
  Bit decides it. A component whose last version recorded Bit's fallback env (the env didn't load then) kept that
  fallback env although its env now loads. Its env data comes from the same probe the snap asks envs with, which
  loads the env as the workspace does.
- `snap` / `tag` of a component whose last version has no schema aspect (an older Bit's, also one written with
  schema `2.0.0`) records the schema aspect's data and the env's full preview settings, as Bit does.
- `snap` / `tag`: an aspect a component's last version lists twice (an older Bit could write that) is recorded once,
  as Bit records it.
- `compile` (and `build`'s compile) of components on an older aspect-style env that Bit 2.x can't load (one whose
  provider calls `createTask()` on its Babel compiler) compiles them the way Bit does: with the default env,
  `teambit.harmony/node` (TypeScript), the env snap already records for them. bitx ran the env's Babel config and
  failed on its plugins (`Cannot find module '@babel/plugin-syntax-class-properties'`), where Bit compiles them.
- `compile` finds the tsconfig of an env that keeps it in a property (`tsconfig: this.tsconfigPath`, set in the
  constructor or as a class field) and compiles its components with it. An env whose compiler config bitx still
  can't find is asked through the env host, and a component that can't be compiled that way fails `compile` (exit
  code 1) with the reason: before, such components were left uncompiled and the command exited 0.
- `import` of components where one's default directory is inside another's (`bar` and `bar/foo`) places them as Bit
  does, whatever order they're written in: the outer component moves to `bar_1` and `bar/foo` keeps its directory.
  bitx moved the inner one instead (`bar_1/foo`) when the outer was written first.
- `install`: a package version the registry doesn't have (a private package from another registry, HTTP 404) is
  reported under "packages the registry couldn't resolve" and the rest is installed, whether a component's dependency
  graph pins the version or a range resolves it. A pinned one failed the whole install, leaving nothing installed.
  (Bit's runtime and bitx's other own installs still fail when a package can't be fetched.)
- A command that can't reach bit.cloud (no network, a firewall or sandbox blocking it) says so: "couldn't reach
  bit.cloud (api.v2.bit.cloud) - check the network connection", not only "io: Operation not permitted".

## [0.1.0-alpha.8] - 2026-12-01

### Added

- `graph` prints the graph in the terminal: every unit in layers (apps and services first, then libraries, each
  above what it uses) with what it uses and what uses it, or for one unit its "uses" and "used by" trees.
- `graph --mermaid` (a flowchart GitHub renders in Markdown) and `graph --dot` (Graphviz text).
- `graph --depth N`, `--dependents` / `--dependencies` (one direction), `--changed` (the units the branch changed
  since it left the default branch, and everything they touch), and patterns as the id (`bitx graph "ui/**"`).
- `graph <org.scope>` draws a remote scope's components, the dependencies between them and the other scopes they
  use; `graph <org>` draws an org's scopes and which uses which. Both are read only: nothing is imported into the
  workspace.

### Fixed

- A `workspace:` dependency on a lane is recorded against the snap as `0.0.0-<hash>` (`^0.0.0-<hash>`), as Bit writes
  a snap: a lane's export was refused with `^<hash>`, which isn't semver.

### Changed

- `graph` without a format prints the graph instead of writing an SVG: `--svg` writes the image (`--png` and
  `--layout` still do). `graph --json --cycles` lists only the cycles' nodes and edges.
- `graph` writes nothing in the workspace or its local scope: it no longer syncs `.bitmap` / `bit.lock` with the
  scope or saves status caches, and the objects it fetches go to a temporary store, removed when it ends.

## [0.1.0-alpha.7] - 2026-12-01

### Fixed

- `bitx ci run` on a fresh runner fetches the objects of the versions `.bitmap` names before its first status. After a
  merge's release, a pull request's run failed with every component "objects missing (bitx import)".

## [0.1.0-alpha.6] - 2026-12-01

### Fixed

- Package workspaces: a dependency on another workspace package written with pnpm's workspace protocol
  (`"@acme/dough": "workspace:^"`) is recorded as a version (`^1.2.1`, resolved as `pnpm publish` does). bit.cloud
  validates every recorded policy version as semver, and refused the whole export with `workspace:^` in it.
- `export`: when bit.cloud fails a scope, bitx shows that scope's error. It printed only bit.cloud's closing
  "all objects were persisted successfully!", which hid why the export failed.
- `bitx ci run` installs the workspace's dependencies before its first status, so a fresh CI runner (no
  `node_modules`) passes status and builds: before, status failed with "missing packages". `--skip-install` leaves
  it to the pipeline. A `--dry-run` installs too, so it checks what the real run would.
- `snap` / `tag` of a component last versioned by an older Bit (Version schema `1.0.0`) records what Bit 2.x
  records: the current schema (`2.0.0`), the schema aspect's data, and the env's full preview settings. bitx copied
  the old version's schema and env data forward, so the new version differed from what Bit would make.
- `snap` / `tag` record every component aspect configured on a component as its dev dependency (an extension
  dependency), as Bit does, not only its env. An aspect set on a component in addition to its env was left out of
  the dependency-resolver data.
- `status` reports `RemovedDependencies` for a dependency deleted in its scope (deleted and exported from another
  workspace), and `RemovedEnv` when that dependency is the component's env, as Bit does. Both block `snap` and `tag`
  (`--ignore-issues` lifts them). Before, only dependencies deleted in the same workspace were reported.

### Changed

- `clone <org> --pattern …` that matches nothing names the org's scopes it searched.

## [0.1.0-alpha.5] - 2026-11-30

### Fixed

- Package workspaces: a package with an owner-less npm scope (`@acme/payments`) belongs to the workspace's
  `defaultScope` when that scope has an owner (`my-org.acme`), keeping its package name. Before, it was read as a
  scope named `acme`, which bit.cloud doesn't have, and the export failed.

### Changed

- Releases publish to npm's `latest` tag: `npm i -g @cocycles/bitx` installs the newest release, no `@next` needed.

## [0.1.0-alpha.4] - 2026-11-29

### Added

- Versions bitx makes record it in `bitVersion` (`2.2.164+bitx.<version>` build metadata).
- `*.preview.{ts,tsx,js,jsx}` files are compositions, and a component's `README.md` is its docs when it has no
  `*.docs.*` file.
- `reset -a` (`--all`) and `-f` (`--force`), the classic CLI's short flags across commands, and the missing flags
  that were cheap to add (`reset --never-exported`, `list --ids`, `log --one-line`, …).
- `export`: on a lane, ids with `--all` / `--all-versions` re-send only those lane components.
- `checkout` merges the local config with the checked-out version; `show` reports the configured env.

### Changed

- Snap and tag write objects byte-identical to the classic CLI's (flattened edges and dependencies in its form and
  order, the env's own policy, key order).
- Envs' own compilers and testers run through the env, as the classic CLI runs them; an env's workspace
  dependencies compile before the components that use it.
- The install writes `pnpm-lock.yaml` in the classic install's exact form, and lays every package's dependencies out
  as pnpm does (npm aliases, peer variants, a component's own version with the variants that peer on it).
- The env probe: one directory per env version, the scope's index copied in, two probes in parallel; a failed probe
  warns and keeps the previous build plan instead of failing the snap.

### Fixed

- `bitx run`: React Fast Refresh decides ESM or CommonJS per package, not once per process.
- `compile` recompiles a component whose dist output is missing.
- `status` on a lane skips components that aren't available on it.
- `snap`: a dependency deleted on the lane and pinned to main resolves to its installed main version.
- `export`: a lane forked to a new scope exports the original lane's snaps too.
- `switch` fetches the target when the local state looks stale.
- Windows: the env probe leaves its directory before removing it; `.pnpm` directory names follow pnpm's 60-character
  limit.
- `doctor`'s archive includes `bitx.log`.

## [0.1.0-alpha.3] - 2026-11-24

First release after the npm name settled on `@cocycles/bitx`. Dependency graphs in snapped versions are opt-in
(`BITX_DEPS_GRAPH=1`) until they match the classic CLI's size.

[Unreleased]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.6...HEAD
[0.1.0-beta.6]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.5...v0.1.0-beta.6
[0.1.0-beta.5]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.4...v0.1.0-beta.5
[0.1.0-beta.4]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.3...v0.1.0-beta.4
[0.1.0-beta.3]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.2...v0.1.0-beta.3
[0.1.0-beta.2]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.1...v0.1.0-beta.2
[0.1.0-beta.1]: https://github.com/Cocycles/bitx/compare/v0.1.0-beta.0...v0.1.0-beta.1
[0.1.0-beta.0]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.19...v0.1.0-beta.0
[0.1.0-alpha.19]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.18...v0.1.0-alpha.19
[0.1.0-alpha.18]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.17...v0.1.0-alpha.18
[0.1.0-alpha.17]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.16...v0.1.0-alpha.17
[0.1.0-alpha.16]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.15...v0.1.0-alpha.16
[0.1.0-alpha.15]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.14...v0.1.0-alpha.15
[0.1.0-alpha.14]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.13...v0.1.0-alpha.14
[0.1.0-alpha.13]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.12...v0.1.0-alpha.13
[0.1.0-alpha.12]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.11...v0.1.0-alpha.12
[0.1.0-alpha.11]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.10...v0.1.0-alpha.11
[0.1.0-alpha.10]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.9...v0.1.0-alpha.10
[0.1.0-alpha.9]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.8...v0.1.0-alpha.9
[0.1.0-alpha.8]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.7...v0.1.0-alpha.8
[0.1.0-alpha.7]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.6...v0.1.0-alpha.7
[0.1.0-alpha.6]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.5...v0.1.0-alpha.6
[0.1.0-alpha.5]: https://github.com/Cocycles/bitx/compare/v0.1.0-alpha.4...v0.1.0-alpha.5
[0.1.0-alpha.4]: https://github.com/Cocycles/bitx/releases/tag/v0.1.0-alpha.4
[0.1.0-alpha.3]: https://www.npmjs.com/package/@cocycles/bitx/v/0.1.0-alpha.3
