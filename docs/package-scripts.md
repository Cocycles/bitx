# Package scripts in the build — design

**Status:** proposed, not implemented.

A package in a manifest-mode workspace already says how it builds: its `package.json` scripts. Today bitx uses only
`test` from them (the package's test script wins over the env's tester, `test_runner.rs`). `build` and `sign` run the
env's pipeline and ignore the package's own `build`, so a Next.js app gets its `page.tsx` compiled by the default
env's TypeScript compiler instead of `next build`. And `bitx app list` finds no app unless it has a Bit app file
(`*.bit-app.*`, `*.react-app.*`…), even when `status` labels it an app.

This design runs the package's scripts **inside** the env's build pipeline, as tasks of their own, in `bitx build`,
`snap --build` / `tag --build` and `sign` alike.

## The pipeline

The env's pipeline is unchanged. The package's scripts run at fixed points, following npm's `pre`/`post` convention:

```
prebuild     package script   codegen (prisma generate, graphql-codegen…)
compile      env task         the env's compiler, as today
build        package script   bundling (next build, vite build…)
postbuild    package script
test         env task         or the package's test script, as today
lint, preview, …              env tasks, as today
pack         bitx             after the scripts, so the tarball holds their output
```

A package without a script gets no task for it: the pipeline is the env's, exactly as today.

## Running a script

- **Where:** the component's own directory in the build workspace (the capsule locally; the checked-out component in
  `sign`'s workspace), with its dependencies installed.
- **How:** as `npm run` does: the script's shell command, `node_modules/.bin` on `PATH`, the `npm_package_*`
  variables, `CI=true`, no TTY. The script's output goes to the task's log in the pipeline report.
- **Order:** dependencies before dependents, like the env's tasks.
- **Failure:** a non-zero exit fails the task. The run's `buildStatus` follows legacy's rule: `failed` for all of the
  run's components when any task failed.
- **Selection:** they're tasks like the env's: `--tasks build`, `--skip-tasks build` and the build task cache apply
  (cache key: the component's files, its env, its dependencies' outputs).

## Artifacts

What a script produces becomes a builder artifact of the Version, recorded and stored the way the compiler's `dist`
already is (each file a content-addressed object in the scope, pushed with the Version):

```json
{ "name": "build", "generatedBy": "package-scripts", "storage": "default",
  "task": { "id": "package-scripts", "name": "build" },
  "files": [{ "relativePath": ".next/server/app/page.js", "file": "<object hash>" }] }
```

- **Which files:** by default, the files the script created or changed in the component's directory (a snapshot
  before and after), excluding `node_modules` and known caches (`.next/cache`, `node_modules/.cache`, `.turbo`).
  A package can be exact: `"bit": { "artifacts": [".next", "!.next/cache"] }`.
- **Size:** a warning above a threshold; the explicit list is the fix.
- **The package tarball:** pack runs after the scripts and applies the package's `files` field / `.npmignore` as npm
  does, so a library installed from Bit Cloud ships its built code, not its TypeScript source.
- **Apps:** the full build output (`.next/`, `build/`) stays in the `build` artifact, for a preview or deploy step to
  use.

## In `sign`

`sign` builds in a workspace of its own on Bit Cloud (`<scope>/tmp/sign-<id>`) and records the builder data on each
Version (`sign.rs`). The script tasks run there like the env's tasks; their artifacts are recorded with the others and
pushed with the signed Versions. Script tasks are always runnable natively (bitx runs a process), so they never show up
among `sign`'s unsupported tasks.

`sign` already runs env code, which is arbitrary code, so running the repository's own scripts isn't a new kind of
risk. It does mean Bit Cloud's build runs whatever the repository's scripts do, so its build sandbox must isolate it.

## Running apps

A unit labeled `app` with a `dev` script (else `start`) is an app: it shows in `bitx app list` and `bitx run <name>`
runs that script the same way (its directory, `node_modules/.bin` on `PATH`). Bit app files keep working as today.

## The default env: script-driven packages

`bitdev.general/envs/js-env` has a no-op compiler (sources copied to `dist`), a pipeline with only that compile task,
React previews (so `*.preview.*` files and README docs work) and TypeScript-based API extraction. With script tasks,
it's the env for packages whose build is their own.

Its `env.jsonc` peers (`react`, `react-dom`, `@vitejs/plugin-react`) are what its preview needs. They aren't forced
(no `"force": true`), so they don't become dependencies of the packages using it: a non-forced peer only sets the
range for a package that imports it (`env_policy.rs`; checked: a library on js-env records only its own
dependencies). They're installed in the workspace for the preview, like any env's tooling, and stay out of the
packages' published dependencies.

## Modes

- **Manifest mode:** on by default. A package opts out with `"bit": { "scripts": false }`.
- **`.bitmap` mode:** off unless the workspace opts in (`teambit.workspace/workspace`: `"packageScripts": true`).
  Legacy doesn't run package scripts, so a default build there stays identical to legacy's.

## Open questions

1. **A TypeScript package with no build script.** With a no-op compiler it would ship raw TypeScript. Proposed: the
   default env is chosen per package: js-env when the package has a `build` script or is plain JavaScript, the
   TypeScript env (as today) when it's TypeScript without one. Alternative: js-env always, with a warning.
2. **`.bitmap` mode default.** Proposed opt-in (above). On by default would make existing workspaces' packages with a
   `build` script run it, and their builds differ from legacy's.
3. **Artifacts: detected or declared.** Proposed: detected by default, declared when the package says so.
4. **Bit Cloud's use of the `build` artifact.** Bit Cloud's UI and deploy know Bit's own artifact names (`dist`, the
   package tarball, `preview-component`). Serving or deploying an app from a `build` artifact is Bit Cloud's side.

## Order of work

1. `bitx run` and `app list` for script-based apps (small; makes a plain Next.js app runnable).
2. Script tasks and their artifacts in `bitx build` and `snap --build` / `tag --build`, pack after the scripts.
3. The same in `sign`.
4. js-env as the default env for script-driven packages.
