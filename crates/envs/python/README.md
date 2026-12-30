# cocycles.envs/python

bitx's built-in Python support. It makes the Python projects in your repository components that bitx versions,
tests, builds and exports, using the tools your repository already has: uv or pip, pytest, ruff, and the project's own
build backend. There's nothing to install for the env: it runs from the bitx binary. You need Python, plus uv if your
repository uses it.

## What a component is

A component is a folder whose `pyproject.toml` declares a project (`[project]`, or Poetry's `[tool.poetry]`). bitx
finds them from your manifests:

- **A uv workspace**: each member in `[tool.uv.workspace] members` (minus `exclude`) is a component. A root that
  declares a project is one too; one with no code of its own is just its `pyproject.toml`, and one marked
  `[tool.uv] package = false` is versioned and tested but gets no wheel. A root with no project of its own (only the
  workspace) isn't a component.
- **A single project**: the repository root is the component.
- **Independent projects**: with no uv workspace and no project at the root, every project git tracks (or would: a
  new, unignored one) is a component. No `uv.lock` is needed; a project with one is resolved by it. Projects under
  test, fixture and template folders (`tests`, `test`, `testing`, `fixtures`, `testdata`, `test_data`, `templates`,
  `template`), hidden folders, `node_modules`, `site-packages` and generated folders (`venv`, `*.egg-info`, …) are
  skipped.

A component is named after its project name, normalized as PyPI does (`Pydantic_AI.slim` → `pydantic-ai-slim`).
Dependencies between components come from the manifests: a requirement that names another project in the workspace.
A folder with a `package.json` is an npm package, not a Python component.

## Getting started

In an existing repository:

```sh
bitx init         # finds the projects, one component each
bitx install      # installs every project, editable, into the workspace's .venv
bitx build        # builds each component's wheel on its own
bitx test         # runs pytest
bitx tag --build  # new versions, written into pyproject.toml, each built and tested
bitx export       # sends them to bit.cloud
```

bit.cloud's CI doesn't build Python components yet, so build them yourself before the export: `bitx tag --build`
runs each component's build and stores its wheel and test results in the new version. bit.cloud building and
testing them is coming.

`bitx init` takes the default scope from the git remote. Without one it's `my-scope`: change it with
`bitx scope set <owner.scope>` before you export. Exporting needs `bitx login` once.

To work on a lane, run `bitx lane create <name>`, then `bitx snap --build` and `bitx export`.

An existing bitx workspace takes no Python components until `workspace.jsonc` lists the language, so upgrading bitx
never turns a stray `pyproject.toml` into a component. `bitx init` writes this in a new workspace:

```jsonc
"teambit.workspace/workspace": {
  "languages": ["python", "java"]
}
```

`bitx import` of a Python component and `bitx create` from a Python template add the language to the list for you.

## What each task runs

| Task | What runs |
|---|---|
| Install | Every project, editable, into the workspace's `.venv`, with its `dev`, `test` and `tests` dependency groups and extras (groups through pip need pip 25.1 or later): `uv sync --all-packages` in a uv workspace, else `uv pip install`, else pip. The venv's Python matches the projects' `requires-python` and `.python-version`. Skipped while the manifests don't change (`bitx install --force` runs it anyway). |
| Compile | `python -m compileall`. A syntax error fails its own project. Bytecode goes to bitx's cache, never into your sources. |
| Test | pytest from `.venv`, each project from its own folder, as its own `pytest` run would. Test files are pytest's defaults (`test_*.py`, `*_test.py`). pytest must be in a project's dev dependencies. |
| Lint | `bitx lint` runs ruff. When the repository configures it (`[tool.ruff]`, `ruff.toml`), findings are errors; when ruff is only installed, its default rules give warnings. Lint isn't part of a build. |
| Package | The project's wheel, from its own build backend (`uv build --wheel`, else `pip wheel --no-deps`); none for a uv workspace root with `[tool.uv] package = false`. The wheel requires the workspace components it depends on at the exact versions its version recorded. |
| API reference | The public API (functions with their parameters and defaults, classes, Protocols, constants, docstrings), read with Python's own parser: nothing is imported or run. It's the component's API Reference page. |
| Versioning | `bitx tag` bumps by what changed in the API: removing something (or adding a required parameter) is breaking, adding something is a feature. The version is written into `pyproject.toml`, along with the `==`, `~=` and Poetry `^` pins other projects have on it. |
| Overview | The project's `README.md`, rendered as the component's Overview page. The project's `description` and `keywords` become the component's description and labels. |
| Test results | pytest's JUnit report, recorded with each version for the component's Tests tab. |

## Configuration

The tools read your repository's own config: `[tool.pytest]`, `[tool.ruff]`, the build backend's settings. For bitx,
add a `[tool.bit]` table to a project's `pyproject.toml`:

| Key | What it does |
|---|---|
| `name`, `scope` | The component's name and scope, instead of the project name and the workspace's default scope |
| `kind` | `library`, `app` or `service`, instead of what bitx reads from the manifest |
| `test = false` | Leaves the project's tests to your own CI: it's built and versioned, but its tests don't run |
| `test = "<command>"` | In the root `pyproject.toml`: your repository's own test command, run instead of pytest when every project is tested. Only pass or fail is recorded then. |

Environment variables:

| Variable | Default | What it does |
|---|---|---|
| `BITX_PYTHON_API_TIMEOUT` | 60 | Seconds the API reader may take per project. Past it, a warning, never a failed build. |
| `BITX_API_SCHEMA_MAX_MB` | 16 | The API reference's size cap. Past it, members are left out, with a warning. |

## Versions

Each component version records the env version it was built with (`cocycles.envs/python@1.0.0`). A new component
gets the version your bitx ships. Once versioned, a component keeps the env version it recorded, so upgrading bitx
never marks it as modified. bitx builds with the env it ships, whatever version is recorded; today there's one env
version, `1.0.0`. A version recorded with a newer env than your bitx has is reported, with a hint to upgrade bitx.

To move components to the env version your bitx ships:

```sh
bitx env update cocycles.envs/python                  # every component on the env
bitx env set "pydantic-*" cocycles.envs/python@1.0.0  # the components a pattern matches
```

A pattern matches component ids (`<scope>/<name>`, or the name alone), not folders: `"<scope>/**"` for a whole scope,
or a list of names (`"pydantic-core, pydantic-settings"`).

`bitx env list` shows the env versions your components use.

## Known limits in this beta

- Python components need bitx: the classic `bit` CLI doesn't support them.
- Imports of third-party packages that a project doesn't declare aren't reported yet. Undeclared imports of other
  workspace components are.
- PEP 440 versions are read as semver (`2.0` → `2.0.0`, `1.0rc1` → `1.0.0-rc.1`, `1.0.dev3` → `1.0.0-dev.3`,
  `2.0.post1` → `2.0.0+post.1`), but an epoch (`1!2.0`) or a release of four parts (`1.2.3.4`) isn't: the first tag
  starts from 0.0.1, and says so. A version computed from git (hatch-vcs, setuptools-scm) is read from the newest
  version tag reachable from `HEAD`; a tag records the new version and hands it to the build, but creates no git tag.
- With a repository-wide test command, only pass or fail is recorded, not each test.
- bitx doesn't publish to PyPI.
- What Bit Cloud's API Reference has no place for yet, such as decorators, is recorded but not shown.

## Learn more

The full guide to Python, Java and Rust components:
[docs/languages.md](https://github.com/Cocycles/bitx/blob/main/docs/languages.md).

## Maintainers

This env is released from the [bitx repository](https://github.com/Cocycles/bitx) (`crates/envs/python`): tagged at
its crate version and exported to `cocycles.envs`. The bitx binary built from the same commit records that version.
