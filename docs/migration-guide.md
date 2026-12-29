# Migrate from bit to bitx

bitx is a native reimplementation of the Bit CLI. It works on your existing workspace (`.bitmap`,
`workspace.jsonc`, the local scope and bit.cloud remotes), and writes the same objects, so there's nothing to
convert, and the legacy CLI can still work on the same workspace.
Python, Java and Rust components are the exception: they need bitx, and the legacy CLI doesn't support them.

> **Alpha.** Commands and output may change between releases. Try bitx on a lane before you use it on main.

Details are in the [migration reference](migration-reference.md).

## 1. Install

**With bvm (the migration path).** bvm installs bitx as the `bit` command, replacing the legacy CLI:

```sh
bvm install --next          # later: bvm upgrade --next
bit --version               # bitx 0.1.0-alpha.x
```

To try bitx side by side first, run `bvm config set BITX_LINK bitx` before `bvm install --next`. bitx is then
installed as `bitx`, and `bit` stays the legacy CLI.

**With npm.** The npm package installs a `bitx` command and never touches `bit`:

```sh
npm i -g @cocycles/bitx
bitx --version
```

**With the installer or Homebrew.** These also install a `bitx` command and never touch `bit`:

```sh
curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh   # macOS, Linux: ~/.bitx/bin
irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex        # Windows: %LOCALAPPDATA%\bitx\bin
powershell -c "irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex"  # Windows, from cmd
brew install cocycles/tap/bitx                                                          # Homebrew
```

The installer verifies the download against the release's `SHA256SUMS` and edits no shell profile: it prints the
line that adds its directory to `PATH` (`--modify-path`, or `-ModifyPath` on Windows, adds it for you). Run it
again to upgrade, and use `--version <version>` to pin a release in CI. If bitx is also installed from npm, it
leaves that copy alone and tells you which one comes first on `PATH`. `bitx version --verbose` shows how the
running copy was installed and the command that upgrades it; `bitx upgrade` runs that command (`--dry-run` prints
it, `--check` only says whether a newer release exists).

**With cargo.** `cargo binstall --git https://github.com/Cocycles/bitx --tag v<version> bit-cli` installs the
release's prebuilt binary, and `cargo install --git https://github.com/Cocycles/bitx --tag v<version> --locked bit-cli`
builds it from source. Both name the command `bit` (the crate's binary name), so keep `~/.cargo/bin` after the
classic CLI on `PATH` if you use both.

To type `bit` for bitx too (your scripts and habits say `bit`), link it next to npm's `bitx`:

```sh
bitx link --as bit          # creates bit in npm's global bin directory (a .cmd shim on Windows)
bit --version               # bitx 0.1.0-alpha.x
```

If a `bit` is already there (the legacy CLI installed by npm), bitx leaves it alone and says so.
`bitx link --as bit --force` moves it aside as `bit-legacy`. `bitx link --as bit --remove` removes bitx's `bit`
and puts back what `--force` moved aside. A plain bitx binary gets `bit` in the directory of the `bitx` on your
`PATH`; `--dir <dir>` puts it somewhere else. A legacy `bit` that comes earlier on `PATH` (bvm's, for example)
still runs first, and bitx tells you when that's the case.

Run as `bit`, bitx spells the commands it shows with `bit`: `Usage: bit status`, `next › bit tag`, "run `bit
import`". That's the only difference: it behaves the same, and `--json` output, the CI files `bitx ci init` writes
and the pull request comments it posts are byte for byte the same (they say `bitx`, which CI installs). Any `bit`
works this way: the link above, a binary installed as `bit`, or a copy named `bit`.

The commands below are written `bitx`, as the CI files bitx generates use it. If you run bitx as `bit`, type `bit`
instead.

You need Node.js on `PATH`, because envs run their own compilers, testers and linters. Node.js 22 is
recommended.

## 2. First commands in a workspace

Run these from the workspace root. You don't need `bitx init`.

```sh
bitx install        # node_modules, bit.lock (commit it), and Bit's runtime if the envs need it
bitx status         # compare with the legacy status (--classic uses legacy's layout)
bitx build          # outside the workspace (it prints where; --dir build for a folder in it)
bitx test
bitx validate       # check-types, lint and test
```

Both CLIs should show the same new, modified and staged components, with the same issues. If they don't, stop
and [report it](migration-reference.md#reporting-an-issue). With bvm, `bvm link bit-legacy <legacy version>`
keeps the legacy CLI available as `bit-legacy` for this comparison (`bvm list` shows installed versions).

**Check before you export.** As with the classic CLI, export doesn't run checks: `bitx validate` runs check-types,
lint and test in one command.

Then try a release on a lane:

```sh
bitx lane create try-bitx
bitx snap -m "first bitx snap"
bitx export --dry-run
bitx export
bitx ripple log
```

## 3. Before your first export

- **Version bumps follow the API.** When you don't pass `--patch`, `--minor`, `--major` or `--ver`, `bitx tag`
  bumps each component by its API change: breaking gives a major, new API gives a minor, and anything else gives a
  patch. `bitx ci merge` does the same when the commit message has no bump keyword. Legacy defaults to patch. Run
  `bitx api --diff` to see the verdicts. To keep legacy's behaviour:
  - for one tag: pass `--patch` (or `--minor`, `--major`, `--ver`);
  - for a workspace: `bitx config set api_bump false --local-track` (saved in workspace.jsonc, so the whole team
    and CI get it);
  - for your machine: `bitx config set api_bump false`;
  - for one CI job or run: `BITX_API_BUMP=0`.
- **Aspects are installed once, as peers.** Each aspect gets one version per workspace. To turn this off, set
  `"aspectsAsPeers": false` under `teambit.dependencies/dependency-resolver`.
- **Bit's runtime is a one-time download.** When the workspace's envs need Bit 2.2.164's runtime, the first
  `bitx install` downloads it (~1 GB) into `~/.bitx/runtime`. `BITX_RUNTIME=lazy` defers the download until the
  first build, test or lint.

## 4. Switch CI

```sh
bitx ci init --dry-run     # shows the CI file it would write, or a diff against the existing one
bitx ci init --migrate     # replaces bit-tasks workflows and `bit ci` steps with `bitx ci run`
```

The pipeline needs the bit.cloud token as a secret: `BIT_CLOUD_TOKEN` for a new setup; an existing
`BIT_CONFIG_USER_TOKEN` secret keeps working, and `--migrate` keeps its name. If you edit your pipeline by hand
instead, the minimal change is to install bitx, then replace `bit ci pr` / `bit ci merge` with `bitx ci pr` /
`bitx ci merge`, and cache `~/.bitx/store` keyed on `bit.lock` (and `~/.bitx/runtime`, Bit's runtime, keyed on bitx's
version). More options are in [CI](migration-reference.md#ci).


## What's different (top 5)

1. **`bit.lock` replaces `pnpm-lock.yaml` for bitx.** The first install starts from your pnpm-lock's versions.
   After that, bitx doesn't update pnpm-lock unless you set `"lockfile": "pnpm"`.
2. **Repeat installs are no-ops.** A version that exists only on bit.cloud resolves without an `.npmrc`.
3. **`bitx status` shows API verdicts** (breaking, feature, compatible, review), and on a lane it suggests snap.
4. **Builds are cached** (`~/.bitx/cache`), and the package store prunes itself daily (`bitx store prune` prunes
   it on demand).
5. **Logins and config are copied from legacy once.** After that, `bitx login` and `bitx config` change bitx's
   config only.

Some legacy commands aren't available yet. See the [command mapping](migration-reference.md#command-mapping).

## Rollback

**With bvm**, give `bit` back to the legacy CLI. bvm 3.2.2 has no single command for this. First delete bitx's
claim on the name, then link the legacy version:

```sh
bvm config del bitx_links.bit
bvm use <legacy version>              # a version from `bvm list`
bit --version                         # the legacy version again
bvm remove --next <bitx version>      # optional (bvm list --next)
```

<!-- TODO(maintainers): bvm defines delBitxLink but no command calls it. Until one does, `bvm use` and `bvm link`
refuse the name "bit" while bitx holds it ("the link name "bit" is used by bitx"), hence the `config del`. -->

**With npm:** `bitx link --as bit --remove` if you linked `bit` (it puts back a legacy `bit` it moved aside),
then `npm uninstall -g @cocycles/bitx`.

**With Homebrew:** `brew uninstall bitx`.

**With the installer:** delete its directory, `rm -rf ~/.bitx/bin` (Windows: `%LOCALAPPDATA%\bitx\bin`, and its
`PATH` entry if you used `-ModifyPath`). The `rm -rf ~/.bitx` below removes it too.

Then reinstall each workspace with the legacy CLI, and optionally delete bitx's store, runtime and caches:

```sh
rm -rf node_modules && bit install
rm -rf ~/.bitx
```

Snaps and tags made with bitx are ordinary Bit versions, and the legacy CLI can export them. Its config and login
were never changed. You can delete `bit.lock` once nobody on the team uses bitx.
