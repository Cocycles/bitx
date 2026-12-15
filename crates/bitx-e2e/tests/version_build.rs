//! `bitx version --build`: the version with the build's id (`<version>+<commit>`), what tells two builds with one
//! version string apart - a build from main before the release bumps Cargo.toml, and the release. The generated CI
//! workflows key their cache of Bit's runtime on it, so such builds never share (and never stop saving) a cache.

use crate::common;

use common::*;

#[test]
fn the_build_version_is_the_version_plus_the_build_id() {
    let h = Helper::new();
    let plain = h.bit("version").trim().to_string();
    let build = h.bit("version --build").trim().to_string();
    let json = h.json("version");
    assert_eq!(json["bitx"], plain.as_str());
    let id = json["build"]
        .as_str()
        .expect("version --json has the build")
        .to_string();
    if id.is_empty() {
        // (a build from sources outside git, without BITX_BUILD_ID: the plain version)
        assert_eq!(build, plain);
    } else {
        assert_eq!(build, format!("{plain}+{id}"));
        assert!(
            id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "{id}"
        );
    }
    // --version stays the version alone (scripts read its last field)
    assert!(h.bit("--version").trim().ends_with(&format!(" {plain}")));
}

#[test]
fn the_ci_workflows_key_the_runtime_cache_on_the_build() {
    let h = Helper::new();
    h.git(&["init", "-q", "-b", "main"]);
    h.git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
    h.bit("ci init --github");
    let text = h.read(".github/workflows/bit.yml");
    assert!(
        text.contains("version=$(bitx version --build)")
            && text
                .contains("key: bitx-runtime-${{ runner.os }}-${{ steps.bitx.outputs.version }}"),
        "{text}"
    );
}
