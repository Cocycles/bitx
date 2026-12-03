# get.bit.dev

Every bitx release is also published to **https://get.bit.dev**, a download mirror of the GitHub release with the same
files and the same `SHA256SUMS`.

```sh
curl -fsSL https://get.bit.dev/install.sh | sh                        # macOS, Linux
irm https://get.bit.dev/install.ps1 | iex                             # Windows (PowerShell)
powershell -c "irm https://get.bit.dev/install.ps1 | iex"             # Windows (cmd)
curl -fsSL https://get.bit.dev/install.sh | sh -s -- --version 0.1.0  # a given version
```

## Layout

```
https://get.bit.dev/
  install.sh, install.ps1          the installers (installing from get.bit.dev)
  latest                           the latest version
  download/v<version>/
    bitx-<version>-<target>.tar.gz (.zip for Windows)
    install.sh
    install.ps1
    SHA256SUMS
```

`download/` has GitHub's layout, so the installers work against the mirror as is (`BITX_RELEASES_URL`). A version's
files never change once published; only `latest` and the installers at the root move, with each release on npm's
`latest` tag.

## Publishing

The `downloads` job of `release-npm.yml` uploads the release's assets after npm publishes them. It authenticates
without any stored credentials (GitHub's OIDC token through Google Cloud Workload Identity Federation), and only this
workflow, dispatched on `main`, can publish. Versioned files are write-once: an existing one is never replaced, and a
re-run skips the ones already published unchanged. `scripts/test-publish-downloads.sh` tests it against a fake
bucket.

The infrastructure is in `infra/downloads` (Terraform); its values are kept out of this repository.
