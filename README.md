# bitx

**Software is a graph. Build it that way.**

Your code lives in repositories. Your software doesn't.

Applications, services and libraries connect within monorepos and across repositories. AI can generate
code faster than ever, but understanding what exists, how it connects, and what changes might break
remains hard.

**bitx makes software units and their relationships first-class.** It discovers them in your existing Git
repositories, giving each its own identity, public API and version in a connected graph. Developers and
AI agents can use that graph to understand software, see what changes affect, and build on what's
already there.

Works alongside Git and your existing tools. No migration, no account needed.

> **Beta.** Commands and output may still change between releases.

## Quick start

```sh
npm i -g @cocycles/bitx
bitx init       # discover the software units in your repo
```

Other ways to install the same binary (no Node needed to run it):

```sh
# macOS and Linux: into ~/.bitx/bin (it prints the line to add it to PATH; --modify-path does it)
curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh

# Windows (PowerShell): into %LOCALAPPDATA%\bitx\bin
irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex
# Windows (cmd): the same installer, through PowerShell
powershell -c "irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex"

# Homebrew (macOS, Linux)
brew install cocycles/tap/bitx

# cargo: the release's prebuilt binary with cargo-binstall, or a build from source
# (both name the command `bit`, the crate's binary name, not `bitx`)
cargo binstall --git https://github.com/Cocycles/bitx --tag v<version> bit-cli
cargo install --git https://github.com/Cocycles/bitx --tag v<version> --locked bit-cli
```

npm suits JS teams (pin it as a devDependency, upgrade with the rest); the installers suit everyone else, CI
included (`--version` pins one; each download is checked against the release's `SHA256SUMS`). `bitx upgrade`
upgrades the way you installed (`npm i -g @cocycles/bitx@latest`, `brew upgrade bitx`, the installer again, or
cargo), printing the command it runs; `--check` only says whether there's a newer release, and
`bitx version --verbose` says which way this copy came.

Then see them, with each unit's kind, version, API and dependents:

```
$ bitx status
 bitx status · acme · ⎇ main                                         6 units · 46 ms
   acme/admin           app       1.0.0   1 public API
   acme/billing         service   1.0.0   1 public API
   acme/checkout-flow   library   1.0.0   1 public API    used by 1
   acme/money           library   1.0.0   2 public APIs   used by 3
   acme/payments        library   1.0.0   4 public APIs   used by 3
   acme/storefront      app       1.0.0   1 public API
```

On a branch with changes, `bitx impact` shows what they do to the APIs, and to everything that uses them.

Works with TypeScript and JavaScript (pnpm, npm, Yarn and Bun workspaces) and Rust (Cargo workspaces); Python,
Java and Kotlin are in alpha ([languages](docs/languages.md)). One native binary for macOS, Linux and Windows; no
install scripts; from npm, Node 18+ only starts it.

## Understand your software

A unit is an application, service or library, with:

- **An identity:** `acme/payments`, independent of the path or the repository it lives in.
- **A contract:** its public API, read from source without a build (TypeScript, Rust, Python, Java and Kotlin today).
- **Versions of its own:** a history per unit, not per repository.
- **Dependents:** the units that use it, in your workspace, in repositories you name, and on Bit Cloud.

`bitx init` reads the units from the manifests you already have; kinds are detected from their
dependencies, or declared. Each unit's contract is one command away:

```
$ bitx api payments
 acme/payments  src/index.ts · 4 public APIs
   Functions
     charge(total: Money): PaymentStatus
     retryPayment(orderId: string): Promise<boolean>
   Interfaces
     PaymentError  1 property
   Types
     PaymentStatus = "paid" | "declined"
```

`bitx graph` shows how the units connect: apps and services, then the libraries they use, each with what it uses
and what uses it. `bitx graph payments` gives one unit's "uses" and "used by" trees, `--changed` what your
branch touches, `--mermaid` a diagram GitHub renders, and `bitx graph acme.payments` (or `bitx graph acme`) a scope's
or an org's graph on bit.cloud. Every command has `--json` output.

## See what breaks. Ship what doesn't.

Git sees lines. bitx sees contracts. `bitx impact` compares each unit's contract with its last version (or
with where your branch left `main`, or any revision with `--base`), and gives each change a verdict:

- **breaking:** callers that compiled before won't (an export removed, a parameter now required)
- **feature:** new API, and no incompatible change detected
- **compatible:** no incompatible public API change detected
- **review:** a type changed, and the source alone can't tell whether callers break

On a branch, `payments` dropped an export, gained a required parameter and widened a type, while `money`
only had an internal rewrite. bitx follows each contract change into the `storefront` repository:

```
$ bitx impact --repo ../storefront
 API CHANGES 4  since main · 1 component with no public API change
   acme/payments  breaking · major
     − PaymentError  breaking · export removed  interface PaymentError
     ~ retryPayment  breaking · required parameter `attempts` added
     ~ PaymentStatus  review · wider (TypeScript): code creating it is fine; code reading it may get more than it handles
     + refund  feature

 REPO   ../storefront
   breaks · 3 uses of what changed, in 1 file · 1 use to review · 1 other file uses the packages safely
   ✖ src/checkout/pay.ts:1,7   PaymentError  `PaymentError` was removed
   ✖ src/checkout/pay.ts:5     retryPayment  passes 1 argument: required parameter `attempts` added
   ? src/checkout/status.ts:3  PaymentStatus  wider (TypeScript): code creating it is fine; code reading it may get more than it handles
```

A verdict is about the contract; whether a consumer breaks depends on what it uses, and `--repo` shows that,
down to the line. A change in behavior behind an unchanged signature still needs your tests and review.

Across repositories, bitx works at three levels: your workspace (`bitx impact --offline`), consumers you name
(`--repo` with a Git URL or a path, `--package` with a published npm package; read only), and on Bit Cloud,
every dependent of a change that you can see, across your scope, organization and other organizations.

## Make your software available

Understanding your software is just the beginning. Connect your Git repository to
[Bit Cloud](https://bit.cloud), and the units you build become versioned, built and available for reuse
across repositories, teams and AI agents:

```sh
bitx ci init    # connect your GitHub, GitLab, Azure or Bitbucket pipeline to Bit Cloud
```

With Bit Cloud:

- **Pull requests** reveal their API changes, and what they affect in connected software.
- **Merges** version and build the changed units, each by its own API change, not by commit messages:

  ```
  ◆ acme/money  1.0.0 → 1.0.1
  ◆ acme/payments  1.0.0 → 2.0.0  breaking: `PaymentError` export removed (+3 more)
  ◆ acme/admin  1.0.0 → 1.0.1
  ```

- **Libraries** become discoverable and reusable across repositories, with their APIs, versions and docs, and
  installable without a separate publishing step, for whoever their scope allows.
- **Apps and services** can be previewed and deployed.
- **AI agents** find existing software and what depends on it through Bit Cloud's MCP server, before building
  something new (`bitx mcp setup` writes the config for Claude Code, Cursor, Windsurf or Copilot).

Without CI, `bitx tag` does the same versioning locally.

Software doesn't just get built. It becomes available for others to build on.

## For AI agents

AI agents can generate code; knowing what already exists and what a change breaks is a different problem.
bitx gives them that as structured data:

```sh
bitx status --json        # the units: kind, version, API size, dependents
bitx api --diff --json    # each API change, with its verdict and reason
bitx impact --json        # everything a change reaches, so CI or the agent tests exactly that
```

Connect your agent to Bit Cloud's MCP server, and before writing something new it can search what already exists
across your organization, see what depends on it, and reuse it:

```sh
bitx mcp setup claude-code   # or cursor, windsurf, copilot, codex
```

## Fast enough to disappear

Written in Rust: graph operations run locally, with no daemon and no server round trips. `bitx impact` takes
about 0.4 s on a 134-package workspace. Against Bit, the Node.js CLI bitx grew out of, on a generated monorepo
of 3,000 TypeScript packages:

| Operation                  | Bit (Node.js) | bitx       |
| -------------------------- | ------------: | ---------: |
| Status                     | 16.6 s        | **0.11 s** |
| Compile every package      | 41.6 s        | **2.2 s**  |
| Install                    | 92.5 s        | **2.4 s**  |
| Version all 3,000 packages | 116.6 s       | **4.6 s**  |

## Works with Git

Start with your existing workspace and tools, and adopt bitx without migrating your repository. Git keeps the history of your files; bitx adds the units, contracts, versions and relationships that span
repositories. Your branches, pull requests and hosting stay as they are.

Existing Bit workspaces are supported too, with their commands and workflows (import, snap, tag, export,
lanes). Moving from the classic Bit CLI? See the [migration guide](docs/migration-guide.md).

## Contributing

Bug reports, fixes and tests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers building, running the tests
(`scripts/test-setup.sh` prepares the e2e suite), the code layout and how to propose a change. Please report
security issues privately ([SECURITY.md](SECURITY.md)).

## Origins and prior art

bitx builds on a decade of work on [Bit](https://github.com/teambit/bit), which introduced independently
versioned components, their dependency relationships and scopes that share them across repositories. bitx
brings that model to the repositories you already have, as a native Rust implementation, with the public
contract at the center of impact and versioning.

Monorepo build tools model build dependencies and affected work within a repository, and API-diff tools compare
public APIs. bitx puts units, contracts, versions and dependents into one model that extends across
repositories.

How units are identified, stored, versioned and shared: [ARCHITECTURE.md](ARCHITECTURE.md).

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
