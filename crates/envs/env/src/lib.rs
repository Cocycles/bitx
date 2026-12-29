//! The contract between bitx and an env: the descriptor an env gives, which bitx's commands work from (docs/env-api.md).
//! A core env is code in bitx and gives it as a constant; a component's version records the env's id at the version
//! that built it.

/// What an env tells bitx: who it is, the manifest its components declare themselves in, the tool each service runs,
/// and its files' patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Descriptor {
    /// `cocycles.envs/python`: the env component's id, without a version
    pub id: &'static str,
    /// the env component's version (`1.0.0`): what component versions record with the id
    pub version: &'static str,
    /// `Python`: the language in reports
    pub language: &'static str,
    /// `python`: the env's type, as Bit's envs aspect records it on a component (legacy's descriptor `type`)
    pub kind: &'static str,
    /// `Python`: the env's name on its badge in Bit Cloud and the workspace UI
    pub name: &'static str,
    /// the env's icon: its language's icon among Bit's extension icons (`https://static.bit.dev/extensions-icons/<language>.svg`)
    pub icon: &'static str,
    /// one line on what the env builds and with which tools, beside its name
    pub description: &'static str,
    /// the files that declare a component (`pyproject.toml`), first the one a new component gets
    pub manifests: &'static [&'static str],
    /// the tool each service runs
    pub services: Services,
    /// test files, globs relative to a component (none: bitx doesn't run its tests)
    pub test_patterns: &'static [&'static str],
    /// files not in the component's product: tests, their fixtures and config (globs relative to a component)
    pub dev_patterns: &'static [&'static str],
    /// the component's docs page
    pub docs: &'static [&'static str],
    /// the published artifact
    pub package: Package,
}

/// The tool each service runs (a description, for reports and docs: bitx runs them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Services {
    pub installer: &'static str,
    pub compiler: &'static str,
    pub tester: &'static str,
    pub linter: &'static str,
    pub formatter: &'static str,
}

/// What the component is published as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Package {
    /// `pypi`, `maven`, `crates`: the ecosystem versions record
    pub ecosystem: &'static str,
    /// `wheel`, `jar`, `crate`: the build artifact's name
    pub artifact: &'static str,
}

impl Descriptor {
    /// `cocycles.envs/python@1.0.0`
    pub fn id_at_version(&self) -> String {
        format!("{}@{}", self.id, self.version)
    }
}
