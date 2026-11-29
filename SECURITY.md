# Security policy

## Reporting a vulnerability

Please don't report security vulnerabilities in public issues, pull requests or discussions.

Report them privately instead:

- **On GitHub:** use [private vulnerability reporting](https://github.com/Cocycles/bitx/security/advisories/new)
  (the repository's **Security** tab, then **Report a vulnerability**).
- **By email:** security@cocycles.com

Please include:

- the bitx version (`bitx --version`) and your OS;
- what an attacker can do, and the steps or a proof of concept to reproduce it;
- whether it involves bit.cloud, a self-hosted scope server (`bitx scope serve`), or only the local CLI.

Don't include real tokens, credentials or private source code.

We'll acknowledge your report within a few working days, keep you updated while we work on a fix, and credit you
in the advisory if you'd like. Please give us a reasonable time to release a fix before you disclose the issue
publicly.

Vulnerabilities in the bit.cloud service itself, rather than in this CLI, are also welcome through the same
channels. We'll forward them to the right team.

## Supported versions

bitx is in alpha. Security fixes go into the **latest alpha release** only (the `next` tag on npm,
`@cocycles/bitx@next`), so please upgrade before you report. Older alphas don't get fixes.

| Version | Supported |
| --- | --- |
| Latest `0.1.0-alpha.x` | Yes |
| Earlier alphas | No |
