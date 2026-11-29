# The model behind bitx

## The problem

Git tracks the history of repositories. But software systems extend far beyond them. A product is dozens of
applications, services and libraries, spread across many repositories, owned by many teams, and increasingly
changed by AI agents. Their identities, contracts, versions and relationships are scattered across repositories,
registries and tools, rather than kept as one shared model of the software. Every tool reconstructs a partial
picture from the files in front of it, then throws it away.

So the questions that decide whether a change is safe have no home: *What does this change break? Who uses this?
Does this already exist somewhere?* People answer them from memory, search and Slack. Agents can't answer them
at all.

## The idea

bitx gives those answers a home: a model of the software itself, kept alongside the code.

In that model, the basic thing isn't a file or a repository. It's a **unit**: an application, service or library,
with a name of its own, a public contract, versions and dependents. Units connect into a graph, and the graph
doesn't stop at the edge of a repository.

Four principles make that work:

**A unit is somebody, not somewhere.** `acme/payments` is the same unit whichever folder or repository it lives
in, and in every repository that uses it. Location is a detail; identity is permanent.

**A version remembers.** Each version of a unit preserves its source and its exact dependency relationships,
and those never change, even as the software evolves around it (build results can be added later). The graph of
any past version can be read back, not guessed.

**The contract defines the change.** A unit's public API, read straight from its source, decides what a change means:
breaking, a new feature, or harmless. The same contract decides the version number, so versions say what really
changed rather than what someone remembered to write.

**Software travels with its identity.** Units are shared across repositories without changing who they are. A
library used in ten repositories is one node in one graph, so "who depends on this?" has one shared answer
across everything connected, for whoever is allowed to see it.

## What becomes possible

When software is modeled this way, a lot of work that teams do by hand becomes a property of the model:

- **Knowing what a change breaks**, down to the line in another repository, before it's merged.
- **Versions that are honest by construction**, because they come from the contract.
- **Coordinating changes.** A change to a library and the apps that use it can be developed as one change, its
  new versions kept together, even when the units' source lives in different repositories.
- **Reuse without ceremony.** A merged unit is already versioned, built and described, so others can discover and
  install it without a separate publishing process.
- **Agents that understand the system**, not just the file they're editing: what exists, what it promises, and
  what depends on it.

And because it starts from the repositories and manifests teams already have, none of this needs a migration.

## How it works

**Finding the units.** `bitx init` reads the workspaces a repository already declares (npm, Yarn, Bun and pnpm
workspaces, Cargo workspaces) and gives each package an identity: `@acme/payments` becomes `acme/payments`. A
package can override its identity in its manifest. Nothing moves, and the manifests stay the source of truth
for which units exist.

**What a version holds.** A version is a snapshot of one unit: its files, the exact versions of the units it
depends on, and its whole chain of dependencies below that. Versions are immutable, and identical files are
stored once however many versions share them. A version can be a hash (a *snap*, for work in progress) or a
semver number (a *tag*, for a release). Each write to the store is atomic, so an interrupted command never
leaves it half-written.

**Recorded graphs and live ones.** For anything already versioned, the dependency graph is read back exactly as
it was recorded. Only the units you're editing right now are re-read, from their imports. That's what keeps
the model fast on thousands of units: most of the graph is already known.

**Reading contracts.** A unit's public API is parsed from source, with no build: TypeScript's exports
(including re-exports and subpath entry points) and Rust's public items. Two contracts, now and then, are
compared item by item. Most changes are decided by their shape alone; when a type change can't be judged that
way, bitx asks the workspace's own TypeScript whether code written against the old type still compiles. What
it can't settle stays *review*, and anything it couldn't compare is reported rather than assumed unchanged.

**Choosing versions.** The worst verdict decides the bump: breaking → major, feature or review → minor,
compatible → patch (below 1.0, one level lower, as npm and Cargo read 0.x versions). On a unit's first release,
bitx compares against the Git tag of its previous release, so a repository's history counts from day one. The
new version is written back into the unit's manifest, and into the ranges other units in the repository have
on it.

**Following a change.** `bitx impact` finds the units that changed (since their last version, or since a
branch, tag or commit), compares their contracts, and then follows the changes outward: to the units that
depend on them in the workspace, to another repository or published package you name (read only, nothing
installed there), and, with Bit Cloud, to every dependent across teams and organizations that you're allowed to
see.

**Coordinating changes.** A Git branch is a line of history for a repository's files. bitx keeps the same idea
for units: a change made of new versions of every unit it touches, moving together, so a software change is
defined by the units and relationships it evolves, not only by the files and repositories it modifies. Work in progress is snapped,
not tagged; merging the change into main releases it, and that's when its units get their tags. The change is
shared through a scope like everything else, so another workspace (in another repository, too) can pick it up
and continue it, without losing the relationships between the versions being developed. With CI connected, it
follows your Git workflow: pushing a branch updates its change, a pull request opens a change request on Bit
Cloud showing its impact, and a merge into the default branch releases the affected units. Each repository's pull
request is still merged on its own; what stays together is the set of unit versions.

**Sharing.** A scope is a store of units and their versions. Exporting sends only the versions and files the
scope doesn't already have; importing brings a unit into another repository under the same identity. A scope
can be a plain directory, a self-hosted scope server, or Bit Cloud.

## Where it lives

Git keeps what it's good at: files, history, branches and pull requests. bitx keeps the units and their versions
next to Git (inside `.git` by default), and the repository commits one small file saying which version of each
unit it's on. Everything about understanding your own workspace runs locally. [Bit Cloud](https://bit.cloud)
connects workspaces into the shared graph across teams and organizations, for the units shared through it and the
people allowed to see them.

## Honest limits

Contracts are signatures, not behavior: a change in behavior behind the same API still needs tests and review.
Today the model reads TypeScript and Rust contracts, and dependencies from JavaScript and TypeScript code;
dependencies between Rust crates and the contracts of services (HTTP, gRPC, GraphQL) are next.

## Where it comes from

The model comes from a decade of work on [Bit](https://github.com/teambit/bit), which introduced independently
versioned components and the scopes that share them. bitx keeps that model, reimplements it natively in Rust,
starts from the repositories teams already have, and puts the public contract at its center.

Monorepo build tools compute dependency graphs within a repository, and API-diff tools compare public APIs. bitx
keeps the graph, the contracts and the versions as one lasting model of the software, across repositories,
instead of a picture rebuilt and discarded on every run.

**Git preserves the history of source code. bitx preserves the identity, versions and relationships of the
software built from it.** That model makes it possible to understand, reuse and coordinate software beyond
repository boundaries, without replacing Git.
