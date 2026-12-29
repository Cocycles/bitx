# Installing bitx

Every way installs the same native binary. Only npm needs Node, and only to start it (Node 18+).

## npm

```sh
npm i -g @cocycles/bitx
```

Suits JS teams: pin it as a devDependency and upgrade it with the rest.

## Installers

```sh
# macOS and Linux: into ~/.bitx/bin (prints the line to add it to PATH; --modify-path does it)
curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh

# Windows (PowerShell): into %LOCALAPPDATA%\bitx\bin
irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex

# Windows (cmd): the same installer, through PowerShell
powershell -c "irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex"
```

Suits everyone else, CI included. `--version` pins one, and each download is checked against the release's
`SHA256SUMS`. The same installers are mirrored at [get.bit.dev](downloads.md).

## Homebrew (macOS, Linux)

```sh
brew install cocycles/tap/bitx
```

## cargo

The release's prebuilt binary with cargo-binstall, or a build from source. Both name the command `bit`, the crate's
binary name, not `bitx`.

```sh
cargo binstall --git https://github.com/Cocycles/bitx --tag v<version> bit-cli
cargo install --git https://github.com/Cocycles/bitx --tag v<version> --locked bit-cli
```

## Upgrading

`bitx upgrade` upgrades the way you installed (`npm i -g @cocycles/bitx@latest`, `brew upgrade bitx`, the installer
again, or cargo), printing the command it runs. `bitx upgrade --check` only says whether there's a newer release, and
`bitx version --verbose` says which way this copy came.
