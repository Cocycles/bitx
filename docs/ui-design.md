# Workspace UI (`bitx start --next`)

bitx's own workspace UI: one app, built into the `bitx` binary, reading plain JSON from bitx's server. It replaces
the prebuilt legacy UI (`@teambit/ui`, fetched into `~/.bitx`) once it covers the pages people use.

## Principles

- **A product, not a platform.** One app with a known set of pages. No aspects, slots, runtime DI or plugin
  registry. Extending the UI means editing the app.
- **Extension points are the ones bitx already has:** envs extend how a component *looks* through their preview
  (an isolated iframe running the env's own dev server); languages extend what bitx *understands* through the
  Rust model; integrations use the CLI and the JSON API.
- **One binary.** The app is embedded at build time. Nothing is downloaded or installed for the UI, and nothing
  is added to the workspace.
- **Native data.** Every endpoint is answered from the Rust model (`ui/model.rs`), the same one the legacy UI's
  GraphQL reads. No Bit runtime.

## Layout

```
ui/workspace-ui/            the app (React + TypeScript, bundled by esbuild into dist/)
  src/shell/                layout, router, sidebar
  src/components/           component list, component page, workspace overview
  src/docs/                 overview + compositions (preview frames), README rendering
  src/code/                 files
  src/graph/                dependencies, dependents
  src/changes/              history (later: status, lanes, diffs)
crates/bit-core/build.rs    embeds ui/workspace-ui/dist into the binary (empty without a built app)
crates/bit-core/src/ui/next.rs   /api/next/* and the app's files
```

The app opens on browsing, as the legacy UI does: a unit tree beside every page, the workspace as a gallery
(a live thumbnail per unit with a composition, loaded two at a time and only on screen), and a unit page
that starts on its live Overview and Compositions. Previews hot-reload on save (the env's HMR socket goes
through bitx). Reviewing changes is one section (the rail and the changed pill), not the home page.

Feature folders are plain files. A piece becomes its own component only when something else needs it (for
example Bit Cloud reusing the graph view).

## API (`/api/next/*`)

| Endpoint | Returns |
|---|---|
| `GET workspace` | name, icon, scope, lane, component count |
| `GET components` | every component: id, version, env, language, package, main file, status (new, modified, staged, outdated, issues) |
| `GET component?id=` | the summary plus files, dev files, dependencies, dependents, compositions, preview server, README path, tags |
| `GET file?id=&path=` | a file's content (from disk, or from the scope for a stored version) |
| `GET graph?id=` | dependency graph nodes and edges (whole workspace without an id) |
| `WS events` | `{type: changed \| added \| removed, id}` as the watcher sees changes; the app refetches |

Components take data as props and never fetch themselves; only the pages call `api.*`. The legacy UI's GraphQL
keeps running for `bitx start` until the switch.

## Previews

| Part | Now | Later |
|---|---|---|
| env dev server + bundler | from the workspace's install (`preview.rs`) | unchanged |
| preview runtime (inside the iframe) | legacy's prebuilt `@teambit/preview`, from `~/.bitx` | bitx's own, embedded; uses the workspace's React instead of bundling React 19 |
| default preview (envs only Bit's runtime ran) | small project installed once into `~/.bitx` | shrinks with the own runtime |

The frame URL is the one env preview runtimes read: `<server>#<scope/name>?preview=overview|compositions[&name=…]`.

## Building

```
cd ui/workspace-ui && npm install && npm run build   # → dist/
cargo build -p bit-cli --release                     # embeds dist/
```

A plain `cargo build` without `dist/` works; `bitx start --next` then says the app isn't built. The release
workflow builds the app before cargo (to do before `--next` is announced).

## Milestones

1. **Shell + components** (this slice): workspace overview, component list, component page with overview,
   compositions, code, dependencies, history. Live updates. Behind `--next`.
2. **Own preview runtime**, embedded; no `@teambit/preview` download.
3. **Changes**: status, diffs against the stored version, lanes, snaps/tags.
4. **Graph view** (visual), impact of a change.
5. **CI**: runs, release PRs, Ripple.
6. **Parity checklist** passes on the customer workspaces → `--next` becomes the default; legacy UI stays behind
   a flag for one release, then goes (with `ui/schema.rs`, `ui/gql.rs` and the `@teambit/ui` fetch).

### Parity checklist (switch gate)

- component list with namespaces and status
- overview (env docs page), compositions, code, dependencies, changes, history
- API reference (schema)
- lanes
- live reload on change, new and removed components
- previews for every env the customer workspaces use
