//! Manifest mode: what happened to a package bit.lock tracks whose directory isn't on disk. A package counts as
//! deleted only on git's positive evidence: git runs, the directory had tracked files (at HEAD, or before the commit
//! that deleted them), git has none of them now (not in the index - a sparse checkout keeps them there, skip-worktree
//! - nor on disk), it isn't inside a submodule and git doesn't ignore it. A package git saw renamed or moved, or whose
//! package name another package has now, moved. A package whose bit.lock entry records its deletion (`bitx delete`)
//! is deleted. Anything else is uncertain, and never a deletion.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

use super::manifest::Discovered;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gone {
    /// deleted from the repo: soft-removed (legacy `bit delete`)
    Deleted,
    /// at this path now (moved, its directory renamed, or renamed with it)
    Moved(String),
    /// not on disk for a reason git can't vouch for (no git, a sparse checkout, a submodule not checked out, a file
    /// deleted without git, generated output): bit.lock keeps it as it is
    Uncertain,
}

/// A key for what git knows of the repo at `root` right now: the index's and HEAD's stamps (memoized answers are
/// recomputed after a commit, a checkout, a pull or a staging change in the same process).
fn git_stamp(root: &Path) -> Option<String> {
    let dot = root
        .ancestors()
        .map(|d| d.join(".git"))
        .find(|g| g.exists())?;
    let dir = if dot.is_file() {
        let s = std::fs::read_to_string(&dot).ok()?;
        let g = s.trim().strip_prefix("gitdir:")?.trim().to_string();
        let g = Path::new(&g);
        if g.is_absolute() {
            g.to_path_buf()
        } else {
            dot.parent()?.join(g)
        }
    } else {
        dot
    };
    let stamp = |p: &Path| {
        std::fs::metadata(p)
            .ok()
            .map(|m| format!("{:?}:{}", m.modified().ok(), m.len()))
    };
    let head = std::fs::read_to_string(dir.join("HEAD")).ok();
    // the branch HEAD names moves on a commit: its ref file (in the common directory for a worktree), and packed-refs
    let common = std::fs::read_to_string(dir.join("commondir"))
        .ok()
        .map(|c| {
            let c = Path::new(c.trim());
            if c.is_absolute() {
                c.to_path_buf()
            } else {
                dir.join(c)
            }
        });
    let refs_dir = common.as_deref().unwrap_or(&dir);
    let branch = head
        .as_deref()
        .and_then(|h| h.trim().strip_prefix("ref:"))
        .map(|r| r.trim().to_string());
    let branch_stamp = branch
        .as_ref()
        .map(|r| (stamp(&dir.join(r)), stamp(&refs_dir.join(r))));
    Some(format!(
        "{}|{:?}|{:?}|{:?}|{:?}|{:?}",
        dir.display(),
        stamp(&dir.join("index")),
        stamp(&dir.join("HEAD")),
        head,
        branch_stamp,
        stamp(&refs_dir.join("packed-refs"))
    ))
}

static MEMO: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

/// `f()`, memoized for this process under `key` (with git's stamp of `root`): None when git's state can't be read.
fn memo<T: serde::Serialize + serde::de::DeserializeOwned>(
    root: &Path,
    key: &str,
    f: impl FnOnce() -> T,
) -> T {
    let Some(stamp) = git_stamp(root) else {
        return f();
    };
    let full = format!("{}\0{stamp}\0{key}", root.display());
    if let Some(hit) = MEMO
        .lock()
        .ok()
        .and_then(|m| m.as_ref().and_then(|m| m.get(&full).cloned()))
    {
        if let Ok(v) = serde_json::from_str(&hit) {
            return v;
        }
    }
    let v = f();
    if let (Ok(text), Ok(mut m)) = (serde_json::to_string(&v), MEMO.lock()) {
        m.get_or_insert_with(HashMap::new).insert(full, text);
    }
    v
}

/// Manifest files a package directory holds (one is enough to call it a package still there).
const MANIFESTS: &[&str] = &[
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "go.mod",
];

/// Of bit.lock's `paths`, those not in the workspace: no directory, or only what git ignores is left in it (a
/// node_modules a package manager or a CI cache leaves behind after `git rm -r`) - no manifest, and no file git
/// tracks or would add. Without git, a directory that's there is there.
pub fn absent(root: &Path, paths: &[&String]) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    let mut check: Vec<&str> = Vec::new();
    for p in paths {
        let dir = root.join(p.as_str());
        if !dir.is_dir() {
            out.insert(p.to_string());
        } else if !MANIFESTS.iter().any(|m| dir.join(m).is_file()) {
            check.push(p.as_str());
        }
    }
    if check.is_empty() {
        return out;
    }
    let key = format!("absent\0{}", check.join("\0"));
    let left: Vec<String> = memo(root, &key, || {
        let mut args = vec![
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ];
        args.extend(check.iter());
        let Some(files) = git(root, &args) else {
            return Vec::new();
        };
        check
            .iter()
            .filter(|p| !files.split('\0').any(|f| !f.is_empty() && under(f, p)))
            .map(|p| p.to_string())
            .collect()
    });
    out.extend(left);
    out
}

/// A directory still there holding files besides node_modules (ignored ones: a package taken out of git that a build
/// regenerates, before it has): not a deletion git vouches for. A package manager's node_modules alone is.
fn holds_more_than_node_modules(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        let name = e.file_name();
        if name == "node_modules" {
            return false;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            holds_more_than_node_modules(&e.path()) || std::fs::read_dir(e.path()).is_err()
        } else {
            true
        }
    })
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn under(file: &str, dir: &str) -> bool {
    file == dir || file.starts_with(&format!("{dir}/"))
}

/// The package directory (one of `dirs`) holding `file`, the deepest.
fn owner<'a>(file: &str, dirs: &'a [String]) -> Option<&'a String> {
    dirs.iter()
        .filter(|d| file.starts_with(&format!("{d}/")))
        .max_by_key(|d| d.len())
}

/// `git diff -M --name-status -z` output: (old, new) per rename.
fn renames(out: &str) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let mut it = out.split('\0').filter(|s| !s.is_empty());
    while let Some(status) = it.next() {
        if status.starts_with('R') || status.starts_with('C') {
            let (Some(a), Some(b)) = (it.next(), it.next()) else {
                break;
            };
            if status.starts_with('R') {
                v.push((a.to_string(), b.to_string()));
            }
        } else {
            it.next();
        }
    }
    v
}

/// What happened to each of `gone` (bit.lock path → its entry; paths relative to `root`, whose directories aren't
/// there). `lock` is every tracked path: a package moves only to a path bit.lock doesn't track already.
pub fn classify(
    root: &Path,
    gone: &[(&String, &Value)],
    lock: &BTreeMap<String, Value>,
    discovered: &[Discovered],
    default_scope: &str,
) -> HashMap<String, Gone> {
    if gone.is_empty() {
        return HashMap::new();
    }
    // (memoized for the process: status, units and persist all ask, and the answers need git)
    let free: Vec<String> = discovered
        .iter()
        .filter(|d| !lock.contains_key(&d.path))
        .map(|d| format!("{}|{}|{:?}|{:?}", d.path, d.name, d.scope, d.package))
        .collect();
    let key = format!(
        "classify\0{}\0{}\0{default_scope}",
        serde_json::to_string(&gone).unwrap_or_default(),
        free.join("\0")
    );
    let found: Vec<(String, Option<String>, bool)> = memo(root, &key, || {
        classify_uncached(root, gone, lock, discovered, default_scope)
            .into_iter()
            .map(|(p, g)| match g {
                Gone::Deleted => (p, None, true),
                Gone::Moved(to) => (p, Some(to), false),
                Gone::Uncertain => (p, None, false),
            })
            .collect()
    });
    found
        .into_iter()
        .map(|(p, to, deleted)| {
            let g = match (to, deleted) {
                (Some(to), _) => Gone::Moved(to),
                (None, true) => Gone::Deleted,
                (None, false) => Gone::Uncertain,
            };
            (p, g)
        })
        .collect()
}

fn classify_uncached(
    root: &Path,
    gone: &[(&String, &Value)],
    lock: &BTreeMap<String, Value>,
    discovered: &[Discovered],
    default_scope: &str,
) -> HashMap<String, Gone> {
    let mut out: HashMap<String, Gone> = HashMap::new();
    if gone.is_empty() {
        return out;
    }
    // where a package can have moved: a discovered package bit.lock doesn't track yet
    let free: Vec<&Discovered> = discovered
        .iter()
        .filter(|d| !lock.contains_key(&d.path))
        .collect();
    let free_dirs: Vec<String> = free.iter().map(|d| d.path.clone()).collect();
    let mut taken: HashSet<String> = HashSet::new();
    let moved_to = |path: &str,
                    to: &str,
                    out: &mut HashMap<String, Gone>,
                    taken: &mut HashSet<String>|
     -> bool {
        if taken.insert(to.to_string()) {
            out.insert(path.to_string(), Gone::Moved(to.to_string()));
            true
        } else {
            false
        }
    };
    // the same id discovered elsewhere: moved (no git needed)
    let mut pending: Vec<(&String, &Value)> = Vec::new();
    for (path, l) in gone {
        // its entry records the deletion (`bitx delete`, which removes the files but leaves git's index to the
        // user): deleted, whatever git still has
        if l["config"]["teambit.component/remove"]["removed"] == true {
            out.insert(path.to_string(), Gone::Deleted);
            continue;
        }
        let id = l["id"].as_str().unwrap_or_default();
        let same_id = id.split_once('/').and_then(|(scope, name)| {
            free.iter()
                .find(|d| d.name == name && d.scope.as_deref().unwrap_or(default_scope) == scope)
        });
        match same_id {
            Some(d) if moved_to(path, &d.path, &mut out, &mut taken) => {}
            _ => pending.push((*path, *l)),
        }
    }
    if pending.is_empty() {
        return out;
    }
    let uncertain = |pending: &[(&String, &Value)], out: &mut HashMap<String, Gone>| {
        for (p, _) in pending {
            out.entry(p.to_string()).or_insert(Gone::Uncertain);
        }
    };
    // git runs, in a work tree
    if git(root, &["rev-parse", "--is-inside-work-tree"]).is_none_or(|s| s.trim() != "true") {
        uncertain(&pending, &mut out);
        return out;
    }
    let paths: Vec<&str> = pending.iter().map(|(p, _)| p.as_str()).collect();
    // submodules: gitlinks in the index, and .gitmodules' paths (relative to the repo's top)
    let mut submodules: Vec<String> = Vec::new();
    if let Some(s) = git(root, &["ls-files", "-s"]) {
        submodules.extend(
            s.lines()
                .filter(|l| l.starts_with("160000 "))
                .filter_map(|l| l.split('\t').nth(1))
                .map(String::from),
        );
    }
    if let (Some(top), Some(prefix)) = (
        git(root, &["rev-parse", "--show-toplevel"]),
        git(root, &["rev-parse", "--show-prefix"]),
    ) {
        let prefix = prefix.trim().to_string();
        let gm = Path::new(top.trim()).join(".gitmodules");
        if gm.is_file() {
            if let Some(cfg) = git(
                root,
                &[
                    "config",
                    "-f",
                    &gm.to_string_lossy(),
                    "--get-regexp",
                    r"\.path$",
                ],
            ) {
                for p in cfg
                    .lines()
                    .filter_map(|l| l.split_once(' ').map(|x| x.1.trim().to_string()))
                {
                    match p.strip_prefix(&prefix) {
                        Some(rel) if !prefix.is_empty() => submodules.push(rel.to_string()),
                        _ if prefix.is_empty() => submodules.push(p),
                        // (a submodule outside the workspace's directory: none of its packages)
                        _ => {}
                    }
                }
            }
        }
    }
    // files still in the index (a sparse checkout's skip-worktree ones, files deleted without git)
    let mut args = vec!["ls-files", "-z", "--"];
    args.extend(paths.iter());
    let indexed: Vec<String> = git(root, &args)
        .map(|s| {
            s.split('\0')
                .filter(|f| !f.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    // ignored by git (a generated package)
    let mut args = vec!["check-ignore", "--no-index", "--"];
    args.extend(paths.iter());
    let ignored: HashSet<String> = git(root, &args)
        .map(|s| {
            s.lines()
                .map(|l| l.trim_end_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default();
    // the staged changes' renames (an uncommitted move)
    let staged_renames = git(
        root,
        &[
            "diff",
            "-M",
            "--cached",
            "--name-status",
            "--relative",
            "-z",
            "HEAD",
        ],
    )
    .map(|s| renames(&s))
    .unwrap_or_default();
    for (path, _) in &pending {
        let path = path.as_str();
        let in_submodule = submodules.iter().any(|s| under(path, s) || under(s, path));
        if in_submodule
            || indexed.iter().any(|f| under(f, path))
            || ignored.contains(path)
            || holds_more_than_node_modules(&root.join(path))
        {
            out.insert(path.to_string(), Gone::Uncertain);
            continue;
        }
        // where its files were last tracked: HEAD (deleted, not committed yet), else before the commit deleting them
        let at_head = git(root, &["ls-tree", "--name-only", "HEAD", "--", path])
            .is_some_and(|s| !s.trim().is_empty());
        let (rev, renamed) = if at_head {
            ("HEAD".to_string(), staged_renames.clone())
        } else {
            let Some(commit) = git(
                root,
                &["log", "-1", "--format=%H", "--diff-filter=D", "--", path],
            )
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()) else {
                // never tracked here, or the history doesn't reach the deletion (a shallow clone)
                out.insert(path.to_string(), Gone::Uncertain);
                continue;
            };
            let r = git(
                root,
                &[
                    "diff",
                    "-M",
                    "--name-status",
                    "--relative",
                    "-z",
                    &format!("{commit}^"),
                    &commit,
                ],
            )
            .map(|s| renames(&s))
            .unwrap_or_default();
            (format!("{commit}^"), r)
        };
        // git saw its files renamed into another package: moved (its package.json first)
        let mut dests: Vec<(&String, bool)> = renamed
            .iter()
            .filter(|(a, _)| under(a, path))
            .filter_map(|(a, b)| {
                owner(b, &free_dirs).map(|d| {
                    (
                        d,
                        a.ends_with("/package.json")
                            || a.ends_with("/Cargo.toml")
                            || a.ends_with("/pyproject.toml"),
                    )
                })
            })
            .collect();
        dests.sort_by_key(|(_, manifest)| !*manifest);
        if let Some((to, _)) = dests.first() {
            if moved_to(path, to, &mut out, &mut taken) {
                continue;
            }
        }
        // its package name (as it was when git last had it) on a package bit.lock doesn't track: moved
        let old_name = git(root, &["show", &format!("{rev}:./{path}/package.json")])
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["name"].as_str().map(String::from));
        if let Some(d) = old_name.and_then(|n| {
            free.iter()
                .find(|d| d.package.as_deref() == Some(n.as_str()))
        }) {
            if moved_to(path, &d.path, &mut out, &mut taken) {
                continue;
            }
        }
        out.insert(path.to_string(), Gone::Deleted);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn renames_parse_name_status_z() {
        let out = "R100\0packages/a/package.json\0libs/a/package.json\0D\0packages/b/index.js\0M\0x.js\0C75\0p/q\0r/s\0";
        assert_eq!(
            super::renames(out),
            vec![(
                "packages/a/package.json".to_string(),
                "libs/a/package.json".to_string()
            )]
        );
    }
}
