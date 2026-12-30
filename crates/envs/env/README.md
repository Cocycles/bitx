# cocycles.envs/env

The contract between bitx and an env. An env tells bitx who it is and how its components are built by giving a
`Descriptor`: its id and version, the manifest its components declare themselves in, the tool each service runs, and
which of a component's files are tests, dev files and docs. bitx's commands work from it: tests are found by its
patterns, bit.cloud shows its badge on each component, and every component version records the env's id at its
version.

Today the contract is implemented by bitx's built-in envs:
[cocycles.envs/python](https://bit.cloud/cocycles/envs/python),
[cocycles.envs/java](https://bit.cloud/cocycles/envs/java) and
[cocycles.envs/rust](https://bit.cloud/cocycles/envs/rust). Each is code in bitx and gives its descriptor as a
constant. Envs written outside bitx are a design in progress: see
[the env design](https://github.com/Cocycles/bitx/blob/main/docs/env-api.md).

## The descriptor

| Field | What it is | Python's |
|---|---|---|
| `id` | The env component's id, without a version | `cocycles.envs/python` |
| `version` | The env component's version: what component versions record with the id | `1.0.0` |
| `language` | The language, in reports | `Python` |
| `kind` | The env's type, as Bit records it on a component | `python` |
| `name` | The name on the env's badge on bit.cloud and in the workspace UI | `Python` |
| `icon` | The badge's icon | `https://static.bit.dev/extensions-icons/python.svg` |
| `description` | One line on what the env builds, and with which tools, shown beside its name | `Python projects: uv or pip, pytest, ruff, a wheel` |
| `manifests` | The files that declare a component, the one a new component gets first | `pyproject.toml` |
| `services` | The tool each service runs: `installer`, `compiler`, `tester`, `linter`, `formatter` | `uv, else pip`, `python -m compileall`, `pytest`, `ruff`, `ruff format` |
| `test_patterns` | Test files, as globs relative to a component; an empty list when bitx doesn't run the env's tests | `**/test_*.py`, `**/*_test.py` |
| `dev_patterns` | Files that aren't part of the component's product: tests, their fixtures and config | `**/test_*.py`, `**/*_test.py`, `**/conftest.py`, `tests/**` |
| `docs` | The component's docs page | `README.md` |
| `package` | What the component is published as: its `ecosystem` and the build `artifact` | `pypi`, `wheel` |

`services` describe the tools for reports and docs: bitx runs them.

In Rust:

```rust
pub const DESCRIPTOR: Descriptor = Descriptor {
    id: "cocycles.envs/python",
    version: env!("CARGO_PKG_VERSION"),
    language: "Python",
    kind: "python",
    name: "Python",
    icon: "https://static.bit.dev/extensions-icons/python.svg",
    description: "Python projects: uv or pip, pytest, ruff, a wheel",
    manifests: &["pyproject.toml"],
    services: Services { installer: "uv, else pip", compiler: "python -m compileall", tester: "pytest", linter: "ruff", formatter: "ruff format" },
    test_patterns: &["**/test_*.py", "**/*_test.py"],
    dev_patterns: &["**/test_*.py", "**/*_test.py", "**/conftest.py", "tests/**"],
    docs: &["README.md"],
    package: Package { ecosystem: "pypi", artifact: "wheel" },
};
```

`descriptor.id_at_version()` gives the id a component version records: `cocycles.envs/python@1.0.0`.

## Versions

An env's version is the version components record. A new component records the env at the version the bitx binary
ships; a versioned one keeps the version it recorded, so a bitx upgrade never marks it as modified. bitx builds with
the env it ships, whatever version is recorded. A version recorded with a newer env than the running bitx has is
reported.

## Maintainers

The contract is released from the [bitx repository](https://github.com/Cocycles/bitx) (`crates/envs/env`): tagged at
its crate version and exported to `cocycles.envs`. The built-in envs depend on it at that version.
