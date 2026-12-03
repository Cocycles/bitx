//! `ci merge` bumping by the API after a pull request's merge: it compares with the components' last versions (what
//! it bumps from), not with the pull request base's merge-base - after the merge that's the merged commit itself, so
//! nothing read as changed and every component was tagged as a patch. Its auto-tagged dependents are bumped by their
//! API change through their dependencies, as `bitx tag` bumps them.

mod common;

use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

fn typescript() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var("HOME").ok()?).join(".bitx").join("runtime");
    for r in std::fs::read_dir(runtime).ok()?.flatten() {
        let pnpm = r.path().join("node_modules").join(".pnpm");
        for e in std::fs::read_dir(&pnpm).into_iter().flatten().flatten() {
            let ts = e.path().join("node_modules").join("typescript");
            if e.file_name().to_string_lossy().starts_with("typescript@") && ts.join("lib").join("typescript.js").is_file() {
                return Some(ts);
            }
        }
    }
    None
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const TOOLTIP: &str = "export interface TooltipProps { placement?: 'top' | 'right' | 'bottom' | 'left'; content?: string }\n";
const TOOLTIP_NARROWED: &str = "export interface TooltipProps { placement?: 'top' | 'right' | 'bottom'; content?: string }\n";

/// A merged pull request narrowing the tooltip (the button's props name the tooltip's), merged into main, then
/// `ci merge` in a GitHub job for that pull request's merge.
#[test]
fn ci_merge_after_a_pull_request_bumps_by_the_api_since_the_last_versions() {
    let Some(ts) = typescript() else {
        eprintln!("skipped: no TypeScript under ~/.bitx/runtime");
        return;
    };
    let h = Helper::with_remote(R);
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("ui/tooltip/index.ts", TOOLTIP);
    h.write("ui/button/index.ts", &format!("import type {{ TooltipProps }} from '@{R}/tooltip';\nexport interface ButtonProps {{ label: string; tooltip?: Omit<TooltipProps, 'content'> }}\nexport function Button(p: ButtonProps): string {{ return p.label; }}\n"));
    h.bit("add ui/tooltip");
    h.bit("add ui/button");
    h.bit("link");
    h.bit("tag tooltip --ver 1.0.0 -m first --skip-build");
    h.bit("tag button --ver 1.0.0 -m first --skip-build");
    h.bit("export");
    // the workspace in git, main pushed to a bare origin
    let bare = h.root.join("origin.git");
    git(&h.root, &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
    git(&h.ws, &["init", "-q", "-b", "main"]);
    git(&h.ws, &["remote", "add", "origin", bare.to_str().unwrap()]);
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h.ws, &["add", "."]);
    git(&h.ws, &["commit", "-q", "-m", "initial commit"]);
    git(&h.ws, &["push", "-q", "-u", "origin", "main"]);
    // the pull request's branch, merged into main and pushed
    git(&h.ws, &["checkout", "-q", "-b", "feature/narrow"]);
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    git(&h.ws, &["commit", "-q", "-am", "narrow the tooltip"]);
    let head = git(&h.ws, &["rev-parse", "HEAD"]);
    git(&h.ws, &["checkout", "-q", "main"]);
    git(&h.ws, &["merge", "-q", "--no-ff", "-m", "Merge pull request #7 from acme/feature/narrow", "feature/narrow"]);
    git(&h.ws, &["push", "-q", "origin", "main"]);
    let sha = git(&h.ws, &["rev-parse", "HEAD"]);
    let event = h.root.join("event.json");
    std::fs::write(&event, serde_json::json!({ "pull_request": { "number": 7, "merged": true, "head": { "ref": "feature/narrow", "sha": head }, "base": { "ref": "main" } } }).to_string()).unwrap();
    let out = h.run_with(
        "ci merge --skip-push",
        &[("GITHUB_REPOSITORY", "acme/shop"), ("GITHUB_EVENT_NAME", "pull_request"), ("GITHUB_EVENT_PATH", event.to_str().unwrap()), ("GITHUB_SHA", &sha), ("GITHUB_SERVER_URL", "https://github.com"), ("GITHUB_TOKEN", "")],
    );
    assert!(out.ok, "{}", out.out);
    let b = h.bitmap();
    assert_eq!(b["tooltip"]["version"].as_str().unwrap_or_default(), "2.0.0", "breaking since its last version: {}", out.out);
    assert_eq!(b["button"]["version"].as_str().unwrap_or_default(), "2.0.0", "narrowed through the tooltip: {}", out.out);
    assert!(out.out.contains("API changed through its dependencies"), "{}", out.out);
}
