# Worktrees (experimental, `BITX_WORKTREES=1`)

For AI agents and orchestrators: several builders work on one Bit workspace in parallel, each in a folder of its
own, and the workspace takes their work back. Turn the feature on with `BITX_WORKTREES=1` in the environment; without
it `bitx worktree` is git's, as before.

Every subcommand takes `--json`, never prompts, and exits 0 on success, 1 on a conflict or a refused precondition, 2
on invalid input. A failure with `--json` prints `{"ok": false, "error": {"code", "message", "reason", "hint",
"details"}}` on stdout; react to `error.reason`, which is stable.

## Subagent mode: builders that don't ship

One orchestrator owns the workspace (the **parent**). Each builder gets a **child**: a copy of the parent's working
state, unsnapped edits included, sharing the parent's scope (no objects are copied). The builder edits, creates
components, installs, compiles and tests in the child; the orchestrator applies the child's changes back into the
parent as unsnapped edits, then snaps and exports from the parent as usual.

```sh
export BITX_WORKTREES=1
# in the parent
bitx worktree add ui-button --from-current --json                  # ../<workspace>-ui-button
bitx worktree add api-client --from-current --path /work/api --json # any absolute path outside the workspace

# each builder, in its child (in parallel)
cd ../my-ws-ui-button
bitx create react ui/button && bitx install clsx && bitx compile && bitx test

# back in the parent: look, then take it
bitx worktree diff ui-button --json            # what apply would change (add --patch for unified diffs)
bitx worktree apply ui-button --dry-run --json # the same document apply prints, nothing written
bitx worktree apply ui-button --json           # all or nothing; runs install when needed (--no-install skips it)
bitx worktree remove ui-button --json          # applied and unchanged since: no --force needed
bitx snap -m "button and api client" && bitx export
```

What a child refuses, before any work (`error.reason: "child-worktree"`, `error.details.parent`: where to run it):
`snap`, `tag`, `export`, `sign`, `ci`, `reset`, `checkout`, `switch`, `merge`, `init`, `lane create|switch|merge|
remove|import|...`, and `worktree add|diff|apply`. Everything else works: editing, `create`, `add`, `fork`,
`rename`, `remove`, `compile`, `build`, `test`, `lint`, `check-types`, `install`, `import`, `status`, `start`, `run`.
An import in a child never touches the parent's lane; the parent's lane gets the component when the child is
applied and the parent snaps.

### apply

- Merged three ways against the child's base (the parent's state when the child was made, or at its last apply):
  files; `.bitmap` per component entry and field; `component.json` per key; dependencies per package and type;
  `workspace.jsonc` edited in place, comments kept. The same change on both sides is no change.
- A conflict writes nothing, exits 1 and prints the whole report: `ok: false`, `error.reason: "apply-conflict"`, and
  `conflicts[]` with a `reason` each (`both-modified`, `both-added`, `modify-delete`, `delete-modify`, `component-added-both`, `component-modify-delete`,
  `component-conflict`, `dependency-conflict`, `component-config-conflict`, `workspace-config-conflict`) and the
  path, component or package. Resolve in the child (or the parent) and apply again.
- Applying again is a no-op (`alreadyApplied: true`); after more work in the child, apply takes only what's new.
- Build output (`dist`, `build`, `artifacts`, `public` at the root or in a component), `node_modules`, `.bit`, `.git`,
  caches and `.gitignore`d files are never applied.
- Killed midway, an apply is finished by the next bitx command in the parent: the parent ends fully applied or
  untouched, never half.

The report (`diff`, `apply`, `apply --dry-run` share it):

```json
{
  "ok": true, "dryRun": false, "alreadyApplied": false,
  "worktree": { "name": "ui-button", "path": "/work/my-ws-ui-button", "base": "4826e0d5…" },
  "parent": { "path": "/work/my-ws", "lane": "org.scope/dev" },
  "components": [
    { "id": "org.scope/ui/button", "change": "new", "rootDir": "ui/button",
      "files": [ { "path": "ui/button/button.tsx", "change": "added", "additions": 24, "deletions": 0 } ], "config": [] }
  ],
  "workspace": { "files": [], "dependencies": [ { "package": "clsx", "type": "dependencies", "change": "added", "to": "^2.1.1" } ], "config": [] },
  "installRequired": true, "installed": true, "conflicts": [],
  "summary": { "components": 1, "files": 1, "additions": 24, "deletions": 0, "conflicts": 0 },
  "timings": { "readMs": 12, "planMs": 4, "writeMs": 40, "installMs": 2100, "totalMs": 2160 }
}
```

### list, remove, prune

`bitx worktree list --json`: each child's `name`, `path`, `state` (`clean`, `changed`, `applied`, `missing`) and, in a
child, `current: true` for itself. `remove <name|path>` refuses a child with work that wasn't applied
(`unapplied-changes`) unless `--force`. `prune [--dry-run]` removes the children that were applied and haven't changed
since, or whose folder is gone, and says why it kept the others.

### Notes

- Works in git repositories and plain folders. A child is a plain folder: no `.git`, nothing for the parent's git to
  see.
- `node_modules` is cloned copy-on-write (APFS `clonefile`, Linux reflinks), or copied where the file system has
  neither; never hard-linked, so what a builder writes there stays in its child.
- A child of a child isn't allowed; neither is a child of a manifest-mode workspace, yet.
