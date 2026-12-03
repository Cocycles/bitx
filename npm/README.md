# bitx on npm

`npm i -g @cocycles/bitx` installs one native binary and nothing else: no install scripts, no postinstall
download.

- `npm/bitx`: the `@cocycles/bitx` package (its README, the npm page, is the repo's `README.md`, copied in at release). `bin/bitx.js` is a small Node launcher that runs this platform's
  binary and passes argv, stdio, the exit code and signals through. It's exposed as `bitx` only (a `bit`
  command would shadow the classic Bit CLI). `BITX_BINARY=<path>` overrides the binary.
- `npm/bitx-<platform>`: `@cocycles/bitx-darwin-arm64`, `-darwin-x64`, `-linux-x64`, `-linux-arm64`,
  `-win32-x64`. Each holds `bin/bitx[.exe]` and a README pointing to the launcher, and declares `os`/`cpu`. The launcher lists all five as
  `optionalDependencies` at its own exact version, and npm installs only the one that matches the
  machine. Binaries are copied in at release time and never committed.

The templates carry version `0.0.0-dev`. The release stamps the workspace version (`version` in the root
`Cargo.toml`) into staging copies under `target/npm-stage/`.

## Release

```sh
scripts/release-npm.sh                  # build from HEAD, stamp, pack into dist/npm/ (publishes nothing)
scripts/release-npm.sh --targets darwin-arm64 --version 0.2.0-rc.1
```

Binaries are built from the commit (`git archive HEAD`), not from the working tree. Which platforms can be
built where:

| platform     | builds on                                                        |
|--------------|------------------------------------------------------------------|
| darwin-arm64 | macOS (Apple toolchain)                                          |
| darwin-x64   | macOS (Apple toolchain)                                          |
| linux-x64    | a linux x64 host (musl-tools), or anywhere with cargo-zigbuild   |
| linux-arm64  | a linux arm64 host (musl-tools), or anywhere with cargo-zigbuild |
| win32-x64    | Windows (Git Bash, MSVC), or anywhere with cargo-zigbuild        |

Linux binaries are static (musl), so one build covers every distro. On a Mac without zig, the linux and
windows packages come from CI: `.github/workflows/release-npm.yml` builds each platform on its own runner,
packs all six packages, and test-installs them.

## Publish

Publishing is a separate, explicit step, and needs all six tarballs of the version in `dist/npm/`:

```sh
npm login
scripts/release-npm.sh --publish --version <version>               # asks you to type the version
scripts/release-npm.sh --publish --version <version> --npm-dry-run  # shows what would go, sends nothing
```

It verifies `SHA256SUMS`, then publishes the five platform packages and finally `@cocycles/bitx`, so the
launcher never points at packages that aren't there yet. A version with a `-` goes to the `next` dist-tag,
anything else to `latest`.

From CI: run the `release-npm` workflow by hand with `publish: true` and `version: <version>`. The publish
job runs in the `npm-publish` environment, which should require a reviewer's approval and hold the
`NPM_TOKEN` secret. Pushing a `v*` tag builds and packs without publishing.

After npm, the workflow's `github-release` job creates the GitHub release from the same binaries
(`scripts/release-archives.sh`): `bitx-<version>-<target>.tar.gz` (`.zip` for Windows) with LICENSE, NOTICE and
README.md, `install.sh`, `install.ps1` and `SHA256SUMS`, with a build provenance attestation per archive. A release on
the `latest` dist-tag is GitHub's latest release, so `releases/latest/download/install.sh` serves it. The
`homebrew-tap` job then renders `Formula/bitx.rb` (`scripts/homebrew-formula.sh`) and pushes it to
`Cocycles/homebrew-tap`; it needs the `HOMEBREW_TAP_TOKEN` secret (contents: write on that repository) and is
skipped without it.
