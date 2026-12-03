# `bitx sign --report-dir`: a report per component build

`bitx sign <ids> --report-dir <dir>` writes, besides the usual output, one report per component build, so a CI can
show and store each component's result separately. The format is versioned: every JSON file has
`"schema": "bitx-sign-report/1"`. Fields may be added within version 1; a field's meaning never changes, and a
breaking change gets `bitx-sign-report/2`.

```
<dir>/
  summary.json                  the run
  sign.log                      the run's whole build output (legacy's lines: task progress, errors), shared
  components/
    <id>.json                   one component's build
    <id>.log                    one component's own build output
```

`<id>` is the component id without its version, with `/` written as `__`: `acme.design/ui/button` →
`components/acme.design__ui__button.json`.

The directory is written whatever happens: a component whose build fails doesn't keep the others' reports from being
written, and a run that fails before building (an import or install error) writes `summary.json` with the error and a
report per component asked for, each `failed` with that error.

## `summary.json`

| Field | |
| --- | --- |
| `schema` | `"bitx-sign-report/1"` |
| `bitxVersion` | The bitx that ran |
| `result` | `succeeded`, `failed`, `nothing-to-sign` (everything was signed already or skipped), or `error` (the run failed before or outside the build) |
| `buildStatus` | What the signed Versions record: `succeed` or `failed`, decided for the whole run as legacy decides it; `null` when nothing was built |
| `exitCode` | The command's exit code: the same as `--save-exit-code-file` writes (`--always-succeed` makes a failed build 0) |
| `startedAt`, `finishedAt` | ISO 8601, UTC |
| `durationMs`, `buildMs` | The whole run, and its build |
| `lane` | `--lane`, else `null` |
| `phases` | The steps before the build: `name` (`import`, `install`), `durationMs`, `detail` |
| `components` | Per component: `id`, `version` (the hash or tag signed), `env`, `status`, `durationMs`, `report` (the path of its JSON, relative to the directory) |
| `error` | The build's error (legacy's formatted pipeline error), or the run's error; else `null` |
| `sharedLog` | `"sign.log"` when the build ran, else `null` |

## `components/<id>.json`

| Field | |
| --- | --- |
| `schema` | `"bitx-sign-report/1"` |
| `id`, `version`, `env` | The component, the version signed, its env |
| `status` | `succeeded` (none of its tasks failed), `failed` (a task failed for it, or one of its tasks wasn't run natively under `--partial`), or `skipped` (already signed successfully, or a version marked skipped) |
| `buildStatus` | What its Version records. Legacy decides it for the whole run, so a component that `succeeded` in a run where another one failed records `failed` |
| `durationMs` | The sum of its tasks' durations |
| `tasks` | Each build task it went through, in order: `id` (`<aspect>:<name>`), `name`, `aspect`, `status` (`succeeded`, `failed`, `skipped`), `startTime`, `endTime` (epoch ms), `durationMs`, `errors` (lines), `warnings` (lines), `sharedRun`, `skippedReason` |
| `notNative` | Tasks of its pipeline bitx didn't run (only with `--partial`) |
| `artifacts` | What its Version records as the build's artifacts: `name`, `generatedBy`, `task` (`id`, `name`), `files` (`path`, `hash`: the object holding the file) |
| `log` | `path` (its `.log`), `attribution`, `shared` |
| `error`, `reason` | When the run failed before building it (`error`), or why it was skipped (`reason`) |

**Per-component output.** Tasks that run once for several components (a TypeScript program, a test runner, a
Python environment) have `sharedRun: true`. Their `errors` and the component's `.log` hold the lines the pipeline
attributes to that component (the task's diagnostics are split per component, as legacy's build pipeline reports
them); the tool's whole output for every component is in the shared `sign.log` (`log.attribution` is
`per-component`, `log.shared` is `sign.log`).

## Reading it in a CI

Pass a directory next to the exit-code file, for example
`bitx sign <ids> --lane <id> --multiple --push --save-exit-code-file /tmp/exit-code.json --report-dir /tmp/sign-report`,
keep the exit-code handling as it is, and read `summary.json` for the list of components; each `report` path then
gives a component's tasks, artifacts and log to show or store on its own.
