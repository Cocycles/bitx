//! `cocycles.envs/python`: Python projects (a `pyproject.toml` declaring a project), built with the project's own
//! tools - uv when the repository uses it, else pip into the workspace venv; pytest; ruff; a wheel.

pub use bitx_env::Descriptor;

/// pytest's default test files
pub const TEST_PATTERNS: &[&str] = &["**/test_*.py", "**/*_test.py"];

pub const DESCRIPTOR: Descriptor = Descriptor {
    id: "cocycles.envs/python",
    version: env!("CARGO_PKG_VERSION"),
    language: "Python",
    kind: "python",
    name: "Python",
    icon: "https://static.bit.dev/extensions-icons/python.svg",
    description: "Python projects: uv or pip, pytest, ruff, a wheel",
    manifests: &["pyproject.toml"],
    services: bitx_env::Services { installer: "uv, else pip", compiler: "python -m compileall", tester: "pytest", linter: "ruff", formatter: "ruff format" },
    test_patterns: TEST_PATTERNS,
    dev_patterns: &["**/test_*.py", "**/*_test.py", "**/conftest.py", "tests/**"],
    docs: &["README.md"],
    package: bitx_env::Package { ecosystem: "pypi", artifact: "wheel" },
};
