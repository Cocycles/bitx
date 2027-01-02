# bitx migration reference

This is the reference for the [migration guide](migration-guide.md).

## Install

| Method | Command name | Commands |
| --- | --- | --- |
| bvm | `bit` (replaces the legacy CLI) | `bvm install --next`, `bvm upgrade --next`, `bvm list --next`, `bvm use --next <version>` |
| bvm, side by side | `bitx` | `bvm config set BITX_LINK bitx` before `bvm install --next` |
| npm | `bitx` | `npm i -g @cocycles/bitx` |
| installer (macOS, Linux) | `bitx` | `curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh \| sh` (`--version`, `--dir`, `--modify-path`, `--quiet`) |
| installer (Windows) | `bitx` | `irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 \| iex` (`-Version`, `-Dir`, `-ModifyPath`, `-Quiet`) |
| Homebrew | `bitx` | `brew install cocycles/tap/bitx`, `brew upgrade bitx` |
| cargo-binstall (the release's binary) | `bit` | `cargo binstall --git https://github.com/Cocycles/bitx --tag v<version> bit-cli` |
| cargo (a build from source) | `bit` | `cargo install --git https://github.com/Cocycles/bitx --tag v<version> --locked bit-cli` |

`bitx upgrade` upgrades a copy the way it was installed, with that method's own command, printed before it runs:
npm's (or pnpm's, Yarn's, Bun's) global install, Homebrew, the installer (same directory, same mirror) or cargo. It
never installs one method over another, never uses sudo (a directory you can't write is reported, with the command),
and never touches a classic `bit`. For a project's devDependency or bvm it says what to run. `--check` compares with
the latest release (npm's `latest` tag for an npm install, else GitHub's latest release), `--version <v>` pins one
(not with Homebrew, whose tap has the latest only), and `--dry-run` prints the command without running it.

cargo names the command after the crate's binary, `bit`, so put its directory after the classic CLI's on `PATH`, or
rename it. bitx isn't on crates.io (it depends on pnpm's crates from git), so `cargo binstall` and `cargo install`
take the repository (`--git`) and a release's tag; `cargo binstall bitx` would look for an unrelated crate.
`cargo binstall` downloads the same archive and checks nothing beyond HTTPS; the installers verify `SHA256SUMS`.

This page writes commands as `bitx`, as the generated CI files do. With bvm's default, type `bit`.
With bvm, `bvm link bit-legacy <legacy version>` keeps the legacy CLI available as `bit-legacy`.

Binaries are published for macOS (arm64, x64), Linux (x64, arm64; static, so musl distributions work too) and
Windows (x64). The npm package has no install scripts. Each GitHub release has the archives
(`bitx-<version>-<target>.tar.gz`, `.zip` for Windows), `SHA256SUMS`, build provenance attestations
(`gh attestation verify <archive> -R Cocycles/bitx`), and the installers. `bitx version --verbose` shows how the
running copy was installed and how to upgrade it.

| What | Needs |
| --- | --- |
| The npm launcher | Node.js 18 or newer |
| Envs' tools, `start`, `run`, `check-types`, API type checks | `node` on `PATH`: 18.12 or later (Bit 2.2.164's runtime requires it), 22 recommended, as in the generated CI |

### Bit's runtime

| When | What happens |
| --- | --- |
| The envs or aspects need Bit's core aspects | `bitx install` downloads Bit 2.2.164's runtime (~1 GB) once into `~/.bitx/runtime` |
| Only `teambit.harmony/node` or `teambit.react/react` envs | No download |
| `BITX_RUNTIME=lazy` | The first `build`, `test`, `lint`, `format`, `check-types`, `env get` or `run` downloads it instead |
| The download fails | The install still succeeds. The next install, build, test or lint retries. |
| An older runtime exists | Updated in place to Bit's release tree, only when nothing is using it, a registry is reachable and the runtime installs from bit.cloud's registry |
| A company registry is the default, or `@teambit`, `@bitdev` or `@bitdesign` is routed to a registry other than bit.cloud's (`@teambit:registry=…`) | The runtime still installs from bit.cloud's registry, from Bit's release lockfile (your proxy, TLS and credential settings still apply; the company registry's credentials, and an unscoped `_authToken`/`_auth` in a file that sets no `registry=`, are never sent to bit.cloud). If bit.cloud's registry can't be used from your network, it installs from the company registry instead, resolving its dependencies there. A runtime installed from the company registry earlier isn't updated. See [Company registries](#company-registries). |
| `BITX_RUNTIME_REGISTRY=company` | Bit's runtime, the default preview and the core templates install only from the company registry (for networks that allow no other registry, or a company that requires every npm package through its registry's scanning: otherwise their npm dependencies come through bit.cloud's proxy of npm) |

### Company registries

An Artifactory, Nexus or Verdaccio set as npm's `registry` stays the default: bitx doesn't put bit.cloud's registry in
its place, as legacy doesn't. Bit's own packages come from bit.cloud, and npm has only some of their versions (with
different tarballs for some), so the company registry has to:

- proxy `https://node-registry.bit.cloud` for `@teambit`, `@bitdev` and `@bitdesign`, and for your own bit.cloud
  scopes, with a bit.cloud token sent as a bearer token, and npm for everything else. A virtual repository that routes these scopes to bit.cloud and the rest to
  npmjs works, and so do `.npmrc` scope routes (`@teambit:registry=…`) to such a remote.
- not send `X-Forwarded-For: 127.0.0.1` to bit.cloud: bit.cloud answers such requests with HTTP 400. A proxy running on
  the same host as its clients may add it (Verdaccio does; override the header in the uplink's `headers`).

Without the bit.cloud scopes, an install still succeeds, and what the registry can't serve is reported:

- `N packages the registry couldn't resolve (not installed)` lists Bit's versions that are only on bit.cloud, and
  private packages.
- `N components' envs aren't installed (<env ids>): their packages weren't found in <registry>`: envs published on
  bit.cloud (the `bitdev.*` envs). Their components aren't compiled, and can't be built or tested.
- `Bit's runtime couldn't be installed from <registry>: N packages couldn't be fetched (N not found there) - <registry> has to proxy …`: on a fresh
  machine, builds, tests and lint then have no runtime. The full list is in `~/.bitx/logs/bitx.log`.

## Files bitx adds or changes

| Path | bitx | Legacy CLI |
| --- | --- | --- |
| `.bitmap`, `workspace.jsonc`, `.git/bit` / `.bit` | Same format, read and written | Shared |
| `bit.lock` | The resolved packages. Commit it. | Ignored |
| `pnpm-lock.yaml` | Seeds the first install, then goes stale (with a warning) unless `"lockfile": "pnpm"` is set | Used by the legacy install |
| `node_modules` | A pnpm-style layout linked from `~/.bitx/store`, with `.bitx-*` state files and `.cache/bitx` | Rebuilt by the legacy install |
| `node_modules/.bit_roots` | Only with `--legacy-roots` or `"legacyRoots": true` | Legacy's layout |
| `build/` | `bitx build` output (`--dir` changes it) | n/a |
| `~/.bitx/` | `store/`, `runtime/`, `cache/tasks/`, `logs/` | n/a |
| Global config: `~/Library/Caches/Bitx` (macOS, Linux), `%LOCALAPPDATA%\Bitx` (Windows) | Copied once from legacy's config, including the login | Legacy's config is untouched |
| `~/.npmrc` | `bitx login` adds bit.cloud's registry (`--skip-config-update` skips it) | Shared |
| `AGENTS.md`, `.mcp.json`, editor rules | Only `bitx init`, `bitx new` and `bitx mcp setup` write them, and only when missing | n/a |

To keep `pnpm-lock.yaml` up to date for Renovate or audits:

```jsonc
"teambit.dependencies/dependency-resolver": { "lockfile": "pnpm" }
```

**Using both CLIs.** After a legacy install, run `bitx install` (`--force` if anything looks wrong), and run the
legacy install after `bitx install` the other way round. `BIT_GLOBALS_DIR` makes both CLIs use one config
directory.

## Command mapping

The legacy aliases work: `s`, `a`, `e`, `t`, `at`, `d`, `E`, `U`, `i`, `c`. Every command accepts `--help`.

### Commands that changed

| Legacy | bitx | Difference |
| --- | --- | --- |
| `bit status` | `bitx status` | New layout (`--classic` gives legacy's), API verdicts, `--strict` and `--fail-on-error` for CI, `--updates`, `--quick` |
| `bit install` | `bitx install` | Writes `bit.lock`, and repeat installs are no-ops. Adds `--frozen`, `--lockfile-only`, `--add-missing-deps`, `--accept-registry-integrity`. |
| `bit outdated` | `bitx update` | Choose packages interactively, or `--yes` for all |
| `bit tag` | `bitx tag` | The default bump comes from the API (`--from-api`). Builds locally only for `file://` scopes, or with `--build`. |
| `bit export` | `bitx export` | Adds `--dry-run`. Runs no checks. |
| `bit build` | `bitx build` | Into `build/`, with no capsules |
| `bit test` | `bitx test` | Runs the package's `test` script if it has one, else the env's tester. `--junit <file>`. |
| `bit start` | `bitx start` | Native UI, on the first free port from 3000 |
| `bit run`, `bit app run` | `bitx run` | Loads only the app. `--watch` recompiles while it runs. |
| `bit schema` | `bitx api` | `--diff`, `--base <rev>` |
| `bit mcp-server` | `bitx mcp setup <editor>` | Configures Bit Cloud's hosted MCP. There's no local server. |
| `bit lane switch` | `bitx switch` | |
| `bit clone` | `bitx clone` | Also clones a single component, a scope, an org, or a lane (`--lane`). A git URL is refused: use `git clone`, then `bitx init` |
| `bit fetch --lanes`, `bit remote`, `bit apply` | Same | Treated as git's command when the arguments aren't Bit's (`bitx git apply` is always git's) |

The other everyday commands (import, snap, checkout, merge, reset, lane, log, diff, show, deps, env, compile, lint,
check-types, validate, login, doctor and more) keep their names and main flags.

New in bitx: `impact`, `api --diff`, `audit`, `store prune`, `ci init`, `ci run`, `scope serve` and `scope update`.

Bit Cloud's workspace commands are native too, with the JSON their callers parse: `apply --file <f> --json`
(the cloud image's `teambit.dot-cli/apply`: files and config into components, imports, new components, forks; `--snap`,
`--tag`, `--push`), `get-deps <pattern> --json [-c]`, `mini-status --json` (`ms`), `import --json`
(`{ importDetails, missingIds }`), `log-file`, `insights` and `lane merge --build`. `show -c`, and `-c` before the ids
in `check-types`, `test` and `validate`, are accepted.

### Not available yet

| Legacy | Status |
| --- | --- |
| `cloud`, `details`, `local-only`, `npmrc`, `system` | Error: "bitx doesn't have … yet" |
| `completion`, `server`, `api-server`, `snap-distance`, `version-history`, `unuse` | Unknown command |
| `lane add-readme`, `lane remove-readme`, `lane remove-comp`, `lane eject` | Not yet |
| `aspect list`, `aspect get`, `aspect list-core`, `deps debug`, `deps diagnose` | Not yet |
| `bit git set-merge-driver` | There's no `.bitmap` merge driver yet |
| `capsule`, `ui-build`, `preview` | Not needed (bitx says why) |

Git's everyday commands (`commit`, `push`, `pull` and others) and `bitx git <anything>` run git. Any other command
bitx doesn't know fails. It never falls back to the legacy CLI.

## CI

| Legacy | bitx | Note |
| --- | --- | --- |
| `bit ci verify` | `bitx ci verify` | Status, then build and test every component |
| `bit ci pr` | `bitx ci pr` | Adds `--change-request`, `--wait`, `--keep-lane`, `--dry-run`, `--json` |
| `bit ci merge` | `bitx ci merge` | Bump: flag, else commit keyword (`BIT-BUMP-MAJOR`/`MINOR`, conventional commits) for the components its own pull request changed, else **API change** |
| none | `bitx ci run` | Reads the git event and runs the matching step |
| none | `bitx ci init` | Writes the GitHub, GitLab, Azure or Bitbucket file. `--migrate`, `--check`, `--dry-run`. |


| Provider | Secrets |
| --- | --- |
| GitHub Actions | `BIT_CLOUD_TOKEN` (`GITHUB_TOKEN` comes from the workflow) |
| GitLab CI | `BIT_CLOUD_TOKEN`, `BITX_GITLAB_TOKEN` (`api` scope), `BIT_CI_PUSH_TOKEN` |
| Azure Pipelines | `BIT_CLOUD_TOKEN`, `SYSTEM_ACCESSTOKEN` |
| Bitbucket Pipelines | `BIT_CLOUD_TOKEN`, `BITX_BITBUCKET_TOKEN` |

`BIT_CLOUD_TOKEN` is a bit.cloud access token with write access to the workspace's scopes. An existing
`BIT_CONFIG_USER_TOKEN` secret keeps working (bitx reads both; `BIT_CLOUD_TOKEN` wins, an empty one counts as unset).
Without either, `bitx ci run` stops before any work with the steps to add it.

**Output.** bitx detects GitHub Actions, GitLab, Azure Pipelines, TeamCity and Buildkite, and uses their groups,
annotations and summaries. Other CIs get `==>` headers and `path:line:col: error CODE: message` lines.
`BITX_CI_FORMAT` forces a format. JUnit: `bitx test --junit <file>`.

**With `CI` set**, there's no live progress line, builds print every task's output, and the token comes from
`BIT_CLOUD_TOKEN` (or the legacy `BIT_CONFIG_USER_TOKEN`).

**Git context.** `ci pr` and `ci merge` send the repository, branch, commit and pull request with the export.
GitHub sends it by default. GitLab, Azure and Bitbucket send it only with `BITX_GIT_CONTEXT_PROVIDERS=all`.

**Caching.** Cache `~/.bitx/store`, keyed on `bit.lock`. `node_modules` is linked from the store.

```yaml
- uses: actions/cache@v6
  with:
    path: ~/.bitx/store
    key: bitx-store-${{ runner.os }}-${{ hashFiles('bit.lock') }}
    restore-keys: bitx-store-${{ runner.os }}-
```

`bitx install --frozen` fails instead of changing `bit.lock`. Jobs that only snap and export can set
`BITX_RUNTIME=lazy`.

**Bit's runtime ahead of time.** Bit's runtime (~1 GB in `~/.bitx/runtime`) otherwise downloads on first use: during
`bitx install` when the workspace's envs need it, else on the first command that runs Bit's code. `bitx store
install-runtime` downloads it now, outside any workspace, with the default preview and the core templates. It reads
the same npm configuration as an install (`.npmrc`, `npm_config_*`, proxies), does nothing when the runtime is
current, and updates an outdated one in place. `--json` reports what it installed. Pruning never removes what it
installed: it all counts as in use by the current runtime.

In a Docker image (an import capsule, a CI image):

```dockerfile
RUN npm i -g @cocycles/bitx && bitx store install-runtime
```

To warm a CI cache in a setup step, key it on the bitx version: the runtime only changes with it. (`bitx start`'s
prebuilt UI goes to `~/.bitx/store`, which the store cache above holds.)

```yaml
- id: bitx
  run: echo "version=$(bitx --version)" >> "$GITHUB_OUTPUT"
- uses: actions/cache@v6
  with:
    path: ~/.bitx/runtime
    key: bitx-runtime-${{ runner.os }}-${{ steps.bitx.outputs.version }}
- run: bitx store install-runtime
```

The same command prepares a machine that will lose network access later.

<!-- TODO(maintainers): recommend whether to cache ~/.bitx/runtime in CI (the generated files don't). -->

### Ripple CI

What Bit Cloud's Ripple CI runs, from a new bare scope, natively (never Bit's runtime: each env's own tools run as
plain processes):

| Legacy | bitx | Note |
| --- | --- | --- |
| `bit sign <ids> --lane <id> --multiple --push --save-exit-code-file <f>` | Same | `--multiple` is legacy's default since it was deprecated (sign from a new bare scope, components of any scopes): accepted, nothing changes. `--report-dir <dir>` adds a report per component ([sign-report.md](sign-report.md)). |
| `bit update-dependencies '<json>' --lane <id>`, `--tag`, `--push` | Same | Snaps (or tags) each component's current version with the dependencies given at their exact versions (a lane's head, else the highest tag the range allows), builds it, saves and pushes it. A failed build fails the command and saves nothing. |
| `bit update-dependencies '<json>' --simulation --lane <id>` | Same | Lane simulations: the versions to snap and the dependencies taken as given, saved in the scope, never pushed |
| `bit _tag '<json>' --push --rebuild --increment <level>` | Same | Each snap becomes a tag: its build data copied when every snap was built successfully (the snaps marked hidden) and the tag pipeline run on it - the tag packed, and published with `npm publish` when its pkg config publishes to an external registry - else built again (`--rebuild`, legacy's `--rebuild-artifacts`) |
| `bit _merge-lane <source-lane> [<target-lane>] --json --pattern <ids> --push --title <msg>` | Same | Bit Cloud's change requests (merge, and `_merge-lane main <lane>` to update a lane from main): the lanes fetched into the bare scope, merged as legacy's mergeFromScope does - squashed into main (`--no-squash` keeps the history), main's newer heads taken onto the lane, `--pattern` with `--include-deps`, `--keep-readme`, `--title`/`--title-base64` (not with `--json`, as legacy) - the target lane's history recorded, and `--push` exports with legacy's `lane-merge` origin. `--json` prints legacy's object (`mergedNow`, `mergedPreviously`, `unmerged`, `conflicts`, `exportResult`, `exportedIds`), or `{ "code": 1, "error" }` with exit code 1. Conflicts are reported and nothing is exported. Diverged components without conflicts get legacy's merge snap (files, config and dependencies merged, both heads as parents) and the lane's dependents are snapped along (`snappedIds`, `autoSnappedIds`); `--build` builds them natively, as `sign`. Refused: aspects whose data changed on both sides (legacy loads the aspects to calculate it again) |

The legacy global config keys Ripple sets (`bitx config set`, or legacy's `config.json`, which bitx imports when it
has no config of its own):

| Key | bitx |
| --- | --- |
| `capsules_root_base_dir` | Where `sign`, `update-dependencies` and `_tag` build (their workspace), instead of the scope's `tmp` |
| `capsules_build_components_base_dir` | The builds' directory inside `capsules_root_base_dir` (relative to it), as legacy's build capsules |
| `package-manager.cache` | The package store (as `BITX_STORE`, which wins) |
| `use_dated_capsules`, `capsules_scopes_aspects_base_dir`, `capsules_scopes_aspects_dated_dir`, `cache_lock_only_capsules` | Ignored: they place the capsules legacy loads a scope's aspects and envs in; bitx reads envs without loading them |

## Behaviour differences

| Area | What changed |
| --- | --- |
| Aspects | One version per aspect per workspace: a workspace aspect is linked from the workspace, others get the policy's range, else their highest version. Off: `"aspectsAsPeers": false`. |
| Install | Repeat installs are no-ops. Transient registry errors are retried. Installs go through bit.cloud's registry by default, as in legacy, so packages and versions only on bit.cloud resolve without an `.npmrc`. |
| New versions | Versions published in the last 24 hours aren't picked unless `minimumReleaseAge` is set. Your own scopes are exempt. |
| API verdicts | `status`, `api --diff`, `tag` and `ci merge` share them: breaking, feature, compatible, review. `@internal` exports are ignored, and `@beta` breaks are reviews. |
| Lanes | `status` suggests snap and lists the dependents that will be auto-snapped. `lane import` and `switch` finish fetching in the background. |
| Unsnapped changes | `switch` and `checkout` save the unsnapped changes they are about to touch as a stash first (`stash load stash-<n>`), show each component's move (`⚠ older` when it goes back to an ancestor, the unsnapped files carried, conflicts, files removed), and take `--dry-run` (`--json`: the plan). Without a strategy, changes that would conflict stop them before anything is written, as in legacy, and so do unsnapped changes in a component whose head is a deletion (legacy removes them): `--json` and the API return `error.reason` `local-changes-conflict` / `local-changes-removed` with the components and files. `switch -` goes back to the previous lane with the stashed changes restored as they were. Conflict markers keep legacy's labels, with the side named: `<<<<<<< 0.0.2 modified (yours, unsnapped)`, `>>>>>>> 0.0.1 (incoming)`. |
| Build caches | Preview and lint results are reused per component (`~/.bitx/cache/tasks`); test results and compile output (`dist`, declarations, build info; TypeScript, Babel and MDX compilers) too when opted in (`BITX_TEST_CACHE=1` or `"testCache": true`, `BITX_COMPILE_CACHE=1` or `"compileCache": true`, under `teambit.workspace/workspace`; the variable at `0` turns it off for a run). A result reruns when its component's files change or the files of a component it reaches do, including a dependency outside the build that is compiled only for its declarations, when the packages the build area resolves for it change (the `@types` versions deduped over the build's components, every `node_modules` above the capsules root; with npm or yarn, the lockfile, `patches/` and each package's version; a `file:` dependency's files), or when any environment variable changes but the volatile ones. Volatile (not keyed): exact names `PWD OLDPWD SHLVL _ TERM TERM_PROGRAM TERM_PROGRAM_VERSION TERM_SESSION_ID COLORTERM COLUMNS LINES WINDOWID DISPLAY LaunchInstanceID Apple_PubSub_Socket_Render TMUX TMUX_PANE STY GPG_TTY GPG_AGENT_INFO XDG_RUNTIME_DIR INVOCATION_ID JOURNAL_STREAM SYSTEMD_EXEC_PID HOSTNAME HOST TMPDIR CLAUDECODE CURSOR_TRACE_ID ImageVersion ImageOS COMMAND_MODE EDITOR VISUAL GIT_EDITOR GIT_PAGER GIT_ASKPASS SSH_ASKPASS PAGER LESS LESSOPEN LESSCLOSE MANPATH USER LOGNAME FNM_MULTISHELL_PATH`; GitHub `GITHUB_RUN_ID GITHUB_RUN_NUMBER GITHUB_RUN_ATTEMPT GITHUB_SHA GITHUB_WORKFLOW_SHA GITHUB_ACTOR GITHUB_ACTOR_ID GITHUB_TRIGGERING_ACTOR GITHUB_ENV GITHUB_PATH GITHUB_OUTPUT GITHUB_STATE GITHUB_STEP_SUMMARY GITHUB_ACTION GITHUB_ACTION_PATH GITHUB_ACTION_REF GITHUB_ACTION_REPOSITORY GITHUB_REF GITHUB_REF_NAME GITHUB_REF_TYPE GITHUB_HEAD_REF GITHUB_BASE_REF GITHUB_WORKFLOW_REF RUNNER_NAME RUNNER_TRACKING_ID`; GitLab `CI_JOB_ID CI_JOB_URL CI_JOB_STARTED_AT CI_PIPELINE_ID CI_PIPELINE_IID CI_PIPELINE_URL CI_PIPELINE_CREATED_AT CI_COMMIT_SHA CI_COMMIT_SHORT_SHA CI_COMMIT_BEFORE_SHA CI_COMMIT_MESSAGE CI_COMMIT_TITLE CI_COMMIT_DESCRIPTION CI_COMMIT_TIMESTAMP CI_COMMIT_AUTHOR CI_COMMIT_REF_NAME CI_COMMIT_REF_SLUG CI_COMMIT_BRANCH CI_DEFAULT_BRANCH CI_REPOSITORY_URL CI_BUILDS_DIR CI_CONCURRENT_ID CI_CONCURRENT_PROJECT_ID`; Bitbucket `BITBUCKET_BUILD_NUMBER BITBUCKET_COMMIT BITBUCKET_BRANCH BITBUCKET_STEP_RUN_NUMBER BITBUCKET_PR_ID BITBUCKET_PR_DESTINATION_BRANCH BITBUCKET_PR_DESTINATION_COMMIT`; Azure `BUILD_BUILDID BUILD_BUILDNUMBER BUILD_BUILDURI BUILD_SOURCEVERSION BUILD_SOURCEVERSIONMESSAGE BUILD_SOURCEVERSIONAUTHOR BUILD_SOURCEBRANCH BUILD_SOURCEBRANCHNAME SYSTEM_JOBID SYSTEM_TIMELINEID SYSTEM_PLANID SYSTEM_JOBATTEMPT SYSTEM_STAGEATTEMPT SYSTEM_PHASEATTEMPT SYSTEM_ACCESSTOKEN AGENT_ID AGENT_NAME AGENT_MACHINENAME`; Jenkins `BUILD_ID BUILD_NUMBER BUILD_URL BUILD_TAG BUILD_DISPLAY_NAME EXECUTOR_NUMBER NODE_NAME JENKINS_SERVER_COOKIE HUDSON_SERVER_COOKIE HUDSON_COOKIE GIT_COMMIT GIT_PREVIOUS_COMMIT GIT_PREVIOUS_SUCCESSFUL_COMMIT GIT_BRANCH GIT_LOCAL_BRANCH BRANCH_NAME CHANGE_ID CHANGE_BRANCH CHANGE_TARGET CHANGE_TITLE CHANGE_URL CHANGE_AUTHOR CHANGE_AUTHOR_DISPLAY_NAME CHANGE_AUTHOR_EMAIL RUN_DISPLAY_URL RUN_CHANGES_DISPLAY_URL RUN_ARTIFACTS_DISPLAY_URL RUN_TESTS_DISPLAY_URL WORKSPACE_TMP`; Buildkite `BUILDKITE_BUILD_ID BUILDKITE_BUILD_NUMBER BUILDKITE_BUILD_URL BUILDKITE_JOB_ID BUILDKITE_STEP_ID BUILDKITE_COMMIT BUILDKITE_MESSAGE BUILDKITE_BRANCH BUILDKITE_PULL_REQUEST BUILDKITE_PULL_REQUEST_BASE_BRANCH BUILDKITE_AGENT_ID BUILDKITE_AGENT_NAME BUILDKITE_RETRY_COUNT BUILDKITE_LAST_HOOK_EXIT_STATUS`; CircleCI `CIRCLE_BUILD_NUM CIRCLE_BUILD_URL CIRCLE_WORKFLOW_ID CIRCLE_WORKFLOW_JOB_ID CIRCLE_WORKFLOW_WORKSPACE_ID CIRCLE_PIPELINE_ID CIRCLE_SHA1 CIRCLE_BRANCH CIRCLE_PULL_REQUEST CIRCLE_PULL_REQUESTS CIRCLE_PR_NUMBER CIRCLE_USERNAME CIRCLE_PREVIOUS_BUILD_NUM CIRCLE_OIDC_TOKEN_V2`; prefixes `SSH_ ITERM_ VSCODE_ KITTY_ WT_ XPC_ __CF Malloc __INTELLIJ_ GNOME_TERMINAL_ ZELLIJ WEZTERM_ ALACRITTY_ CLAUDE_ __MISE_ DIRENV_ ACTIONS_ CI_MERGE_REQUEST_ CI_EXTERNAL_PULL_REQUEST_ CI_RUNNER_ GITLAB_USER_ SYSTEM_PULLREQUEST_ BUILD_REQUESTEDFOR BUILD_QUEUEDBY BUILDKITE_BUILD_CREATOR BUILDKITE_BUILD_AUTHOR BUILDKITE_REBUILT_FROM_ BUILDKITE_TRIGGERED_FROM_ BITX_TASK_CACHE BITX_COMPILE_CACHE BITX_TEST_CACHE BITX_BUILD_OUTPUT RUST_`; suffixes `*_TOKEN *_PASSWORD *_UUID`; anywhere in the name `SESSION _SECRET ACCESS_KEY _JWT`. fnm's per-shell dir is also replaced in `PATH` (the Node binary is keyed by its resolved path). Branch refs are volatile so branches share results; tags (`CI_COMMIT_TAG` and the like), event names and version managers' install paths (`NVM_BIN`) are keyed. `BITX_TASK_CACHE_DEBUG=1` logs which variable names differ from the nearest environment seen before (the last 16 are kept, names and value digests only). Test and lint results also rerun on the files the tester's and linter's config names outside the capsules, the env and installed packages (Jest `setupFiles`, `globalSetup`, transforms, module mappers, snapshot resolver; ESLint plugins, `parserOptions.project`), by content; a config naming a pattern outside those, a function config, or a TypeScript config isn't cached (an `.mjs` config is loaded with `import()`). A compile also reruns on its env's dir, the files its config names (the tsconfig `extends` chain, absolute paths, a Babel plugin's file options), browserslist's config files and Node's version. A compile isn't reused for an env that runs code outside its dir that isn't an installed package's, however it's loaded (needs Node 22.15/23.5+ to record that; older: no compile reuse), Babel options loading a config file that is code or `.babelrc` files, a browserslist config that extends another, and project references into another env's capsule that env emits differently. An env's TypeScript build whose capsules resolve an automatic `@types` name differently (a capsule's own `node_modules/@types/<name>` against the others' or the capsules root's) is reused only for all of the wave's components together: TypeScript's build mode resolves a `/// <reference types>` in a shared package once for all its projects, so a component compiled alone could get another program. Not guarded: what an installed third-party plugin, transformer or test setup reads from disk at run time; a file a test reads at run time from outside its component (a fixture by a path from `process.cwd()`, the workspace root); the OS time zone and locale when `TZ`/`LANG` aren't set; an undeclared dependency reached only through the capsules root's `node_modules`; a spec asserting its own package.json version (test results survive a version bump, so one from before a tag can be served); and an in-place edit of an installed package that keeps its version. For any of these, `--no-cache` or `"taskCache": false` is the way out. Up to 4 results per component and task are kept, so switching back to an earlier state still hits. Compile (TypeScript without custom transformers, Babel with only `@babel` presets and plugins), lint and test results survive a version bump; lint and test results also survive a moved workspace. `clear-cache` clears them. `BITX_TASK_CACHE=0`, `--no-cache` on `build`, `ci verify` and `ci merge`, or `"taskCache": false` under `teambit.workspace/workspace` turns them off. |
| Store | Pruned daily at the end of an install: packages unused for 30 days and runtimes unused for 7. `bitx store prune [--dry-run] [--max-age-days N]`. `bitx store install-runtime` downloads Bit's runtime ahead of time. |
| Export | Runs no lint or type checks. |
| Version marker | A version bitx snaps or tags records `bitVersion` as `<Bit runtime>+bitx.<bitx version>` (`2.2.164+bitx.0.1.0-alpha.4`). The `+…` part is semver build metadata, so tools comparing versions still read 2.2.164. |
| Keychain | Opt-in (`BITX_KEYCHAIN=1`) |
| Silent builds | Stopped after 15 minutes without output or CPU use (`BITX_BUILD_IDLE_TIMEOUT`) |

## Configuration

`teambit.dependencies/dependency-resolver` keys:

| Key | Purpose |
| --- | --- |
| `aspectsAsPeers` | `false` turns off one version per aspect |
| `lockfile` | `"pnpm"` keeps `pnpm-lock.yaml` in sync with `bit.lock`, in the legacy install's form (with `rootComponents`): a legacy `bit install` keeps it as is, and bitx keeps a legacy-written one. |
| `legacyRoots` | Also write `.bit_roots` |
| `minimumReleaseAge`, `minimumReleaseAgeExclude` | Release-age policy, in minutes (default 1440) |
| `installFromBitDevRegistry` | Default `true`: as in legacy, bit.cloud's registry replaces an unset or npm default registry and serves npm's packages too. `false` installs from npm directly. A custom default registry is never replaced. |
| `allowScripts` | Install-script policy, as in legacy |

`teambit.git/ci` keys: `useExplicitBumpKeywords`, `useConventionalCommitsForVersionBump`.

### Environment variables

| Variable | Purpose |
| --- | --- |
| `BITX_RUNTIME` | `lazy`: don't download the runtime during install. `full`: install it into the workspace. |
| `BITX_DEPS_GRAPH` | `1`: snaps record each component's dependency graph (off by default: Ripple resolves the versions, as before) |
| `BITX_API_BUMP` | `0`: `tag` and `ci merge` without a release type bump by patch, as the legacy CLI (same as `bitx config set api_bump false`) |
| `BITX_STORE` | Package store location (default `~/.bitx/store`) |
| `BITX_STORE_PRUNE=0` | Turns off daily pruning |
| `BITX_NO_SAFETY_STASH=1` | `switch` and `checkout` don't stash the unsnapped changes they touch first |
| `BITX_NO_LOCAL_CHANGES_GUARD=1` | `switch` and `checkout` without a strategy refuse conflicts with the plain "automatic merge failed" (as legacy), and remove a component deleted on the target with its unsnapped changes (as legacy) |
| `BITX_STORE_MAX_AGE_DAYS` | Pruning age (default 30) |
| `BITX_TASK_CACHE=0` | Turns off the build and lint cache (same as `--no-cache`) |
| `BITX_TASK_CACHE_DIR` | Where the build and lint cache is kept, in place of the per-workspace dir under `~/.bitx/cache/tasks`: a stable path for CI to save and restore |
| `BITX_TASK_CACHE_MAX_MB` | The build and lint cache's size cap, in MB, for all workspaces together (default 1024; `0`: no cap). Past it, the least recently used results are removed |
| `BITX_PREVIEW_CACHE=0` | Turns off `start`'s bundler cache |
| `BITX_BUILD_OUTPUT` | `all`: a build shows every task and every line its tasks print, as they print it (the default in CI, other redirected output and with `--log`), whether the task runs natively or through Bit's runtime; `compact`: one line per phase, failures in full (a terminal's default). Either way the tasks' output is in `~/.bitx/logs/build-output.log` |
| `BITX_NO_CACHE=1` | `status` and the API checks (`api --diff`, `tag`, the CI report) skip their caches: file hashes, detected imports, extracted APIs and TypeScript's verdicts are computed again (and `templates` skips its cached list) |
| `BITX_NO_TEMPLATES_CACHE=1` | `templates` doesn't read or write its cached list (`node_modules/.cache/bitx/templates-*.json`, outside a workspace `~/.bitx/cache/templates`): the envs' templates are loaded with Node each run |
| `BITX_NO_BACKGROUND=1` | macOS and Linux: `status` doesn't judge the API verdicts its cache lacks with the workspace's TypeScript in the background (it never does in CI): those keep syntax's verdict. On Windows `status` judges them itself. `install` doesn't ask the workspace's envs for their build tasks in the background either (it never does in CI): the first snap asks them |
| `BITX_STORED_ENV_DATA=off` | A snap doesn't read an env's answer (its build tasks, dev patterns, package.json props) from the env's version: it asks the env through Bit's runtime, as before |
| `BITX_STATUS_LIVE` | Windows: `0`: `status` in a terminal waits for the API verdicts before printing; `1`: shows status first and adds the verdicts when they're ready, even when redirected |
| `BITX_BUILD_IDLE_TIMEOUT` | Wait for an idle build: no output, no CPU (default `15m`; `0` waits forever) |
| `BITX_MIN_RELEASE_AGE` | Overrides `minimumReleaseAge` |
| `BITX_BIT_CLOUD=off` | Never contact bit.cloud's registry or ask its API for anything a command can do without (offline or sandboxed runs): installs use npm's registry directly. Components a command needs from a scope (an env to import) are still fetched |
| `_WORKSPACE_ID`, `BIT_CLOUD_API` | Set in a Bit Cloud cloud workspace's pod: a command that changed the workspace (`.bitmap`, `workspace.jsonc`, `bit.lock`, its last export) tells Bit Cloud when it ends, and `watch`/`start`/`run -w` after component changes (5 s debounce), as legacy's `@teambit/workspaces.workspace-events` plugin: `POST <BIT_CLOUD_API>/cloud-workspaces/api/on-change` (default bit.cloud's API), the token only to `https://*.bit.cloud` or loopback. Logged only, 2 s at most |
| `BITX_CI_FORMAT` | `github`, `gitlab`, `azure`, `teamcity`, `buildkite` or `plain` |
| `BITX_CODEQUALITY_REPORT` | GitLab Code Quality report path |
| `BITX_GIT_CONTEXT_PROVIDERS` | Send the git context from non-GitHub CIs |
| `BITX_GITLAB_TOKEN`, `BITX_BITBUCKET_TOKEN` | Tokens for the pull request comment and status |
| `BITX_KEYCHAIN=1`, `BITX_NO_KEYCHAIN=1` | Use, or never use, the OS keychain |
| `BITX_IMPORTER` | `1` fetches through bit.cloud's importer |
| `BITX_BINARY` | The binary the npm launcher runs |
| `BITX_NODE_OPTIONS` | Node options put first in `NODE_OPTIONS` for every Node process bitx starts (a preload: `--require /path/guard.cjs`). See [Sandboxes](#sandboxes-preloading-into-every-node-process). |
| `BITX_COMMAND` | Set by bitx for the processes it starts: the running command (`run`, `start`, `build`…) |
| `BIT_CLOUD_TOKEN` | The bit.cloud token (CI). Same as `--token`. |
| `BIT_CONFIG_USER_TOKEN` | The bit.cloud token, legacy name (`BIT_CLOUD_TOKEN` wins when both are set) |
| `BIT_CONFIG_<KEY>` | Overrides a global config key |
| `BIT_GLOBALS_DIR` | One global directory for both CLIs |
| `BIT_ALLOW_SCRIPTS` | A one-run `allowScripts` (JSON) |

Debugging: `BITX_TRACE=1` (shows when a command is handed to git), `BITX_DEBUG=1`,
`BITX_ERROR_TRACE=1 RUST_BACKTRACE=1`, `BITX_INSTALL_FP=1` (why an install ran again) and
`BITX_TASK_CACHE_DEBUG=1`.

### Sandboxes: preloading into every Node process

Legacy Bit is a Node script, so a host could preload code into it by editing its launcher's `node` command line
(`node --require guard.cjs --require env-scrub.cjs …/bit`), and the preload saw `process.argv[2] === 'run'`. bitx
is a native binary: there's no launcher line to edit, and the Node processes it starts (the app `bitx run` starts in
Bit's runtime and what it forks, `start`'s dev servers and previews, the env host, build tasks, testers, package
scripts and what they run) aren't `bit run`. Instead bitx guarantees:

- **`NODE_OPTIONS` is never dropped or rewritten.** bitx doesn't clear or rebuild any child's environment; every
  process it starts inherits its own (an install's lifecycle scripts don't get bitx's `BIT_*` tokens; nothing else is
  removed). A unit test fails any change that clears an environment or sets `NODE_OPTIONS`.
- **`BITX_NODE_OPTIONS` goes first.** Set it to the preloads, and bitx puts it in front of `NODE_OPTIONS` before it
  starts anything (once: a bitx started under bitx doesn't add it again). A caller's own `NODE_OPTIONS`
  (`--max-old-space-size=…`) is kept after it and can't push the preload out.
- **`BITX_COMMAND`** names the bitx command, for a preload that acts under `run` only.

For Bit Cloud's guard and env scrub:

```sh
export BITX_NODE_OPTIONS="--require /home/user/.cache/node/preload.cjs --require /home/user/.cache/node/env-scrub.cjs"
```

and in each preload, `process.argv[2] === 'run'` becomes
`process.argv[2] === 'run' || process.env.BITX_COMMAND === 'run'`. The env scrub then removes the variables from the
app's own process (bitx itself, being native, still has them, as the legacy launcher's Node did before the scrub). Set
`BITX_NODE_OPTIONS` where only bitx sees it (its wrapper, or the workspace's environment) when other Node tools on the
machine shouldn't load the preloads.

## Troubleshooting

```sh
bitx globals                                 # every directory bitx and Bit use
tail -n 200 ~/.bitx/logs/bitx.log
tail -n 200 ~/.bitx/logs/build-output.log
bitx doctor
bitx doctor --report                         # one archive to attach to an issue
```

### The log

`~/.bitx/logs/bitx.log` records every command: a header (`[<time>] bitx <args> (pid N)`), bitx's version, the OS,
the cwd and workspace, and at the end the exit code, the duration and peak memory. Each line starts with the
milliseconds since the command started and the process' pid, so the lines of commands that ran at once (an IDE's)
can be told apart. A failure's whole error chain is there, and so is a crash's backtrace.

For a command that seems stuck, look for these lines:

- `heartbeat:` every 30 s in long commands: the phase, how long it has lasted, and the HTTP requests and processes in
  flight;
- `http:` requests that failed, were retried or took over 5 s, and a summary at the end;
- `process:` processes that failed (with their last stderr lines) or ran over a minute;
- `lock: waiting for …, held by pid N` when another bitx process holds a lock.

Run the command with `--log debug` (or `BITX_LOG=debug`) to log every request and process. The log rotates at 10 MB
and keeps two older files (`bitx.log.1`, `bitx.log.2`). Tokens and passwords are masked.

`bitx doctor --report [path]` writes a `.tar.gz` with the last commands' log, the versions of bitx, the OS, Node and
npm, the workspace's `workspace.jsonc`, `.bitmap` and `package.json`, the npm registry settings, the bitx and Node
processes running, the lock files and their holders, and the free disk space. Secrets are masked and no source file
is included. It prints the archive's path and what's in it.

| Symptom | Fix |
| --- | --- |
| `Node.js is needed … (none found on PATH)` | Install Node.js 22, and put it on `PATH` in that shell or CI step |
| `Bit's runtime couldn't be installed or updated` | Run `bitx install` again. Allow npm's registry and `node-registry.bit.cloud` through any proxy. |
| `… couldn't be installed from <registry>: N packages couldn't be fetched (… not found there)` | The company registry has to proxy bit.cloud for Bit's scopes: see [Company registries](#company-registries). "Not answered, or answered with an error": the registry is unreachable or erroring; it's tried again, and the next command that needs it tries again. |
| `N components' envs aren't installed` | The envs' packages weren't found: on a company registry, see [Company registries](#company-registries) |
| "runtime … not updated while it's in use" | Stop `bitx start`, `bitx run` and running builds, then install again |
| A package only on bit.cloud doesn't resolve | `bitx whoami`, or `bitx login --refresh-token`. Check `installFromBitDevRegistry` and `BITX_BIT_CLOUD`. |
| "only versions published in the last 24 hours" | Use `minimumReleaseAgeExclude`, or lower `minimumReleaseAge` |
| Integrity mismatch | `bitx install --accept-registry-integrity` (a workspace's install: it records the registry's integrity in `bit.lock`) |
| Stale status or compile results | `bitx clear-cache` |
| `pnpm-lock.yaml isn't updated by bitx` | Expected. Set `"lockfile": "pnpm"`, or delete pnpm-lock. |
| A command ran git, or says "unknown command" | See [Not available yet](#not-available-yet) |

**Windows.** Only x64 binaries are published. Hard links from the store don't cross drives, so bitx copies files
instead. Set `BITX_STORE` to a directory on the workspace's drive to keep the links. Upgrade to the latest `next`
before you report a Windows problem.

### Reporting an issue

Open an issue in the bitx GitHub repository with:

- `bitx --version`, your OS and `node --version`;
- the full output, rerun with `BITX_ERROR_TRACE=1 RUST_BACKTRACE=1`;
- the archive `bitx doctor --report` writes (or the relevant lines of `~/.bitx/logs/bitx.log`);
- `bitx doctor --json`;
- for a status or install difference, the same command's output from the legacy CLI.

Never paste tokens. Describe your workspace generically. Report issues at
[github.com/Cocycles/bitx/issues](https://github.com/Cocycles/bitx/issues).
