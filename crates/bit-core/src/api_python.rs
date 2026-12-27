//! A Python project's public API: read by Python's own parser (the standard library's `ast` - nothing imported or
//! run), with the workspace's interpreter, else the machine's. The script (`api_python.py`) renders it in the form
//! bitx compares: functions `name(a: T, b?: U, ...rest): R` (a default makes a parameter optional, keyword-only ones
//! sorted - their order isn't API), classes with their methods, properties and constructor (a dataclass's from its
//! fields), a Protocol or ABC as an interface consumers implement (its concrete methods optional), enums, module
//! variables. `_names` are internal, as in TypeScript.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::api::ApiItem;

/// The interpreter: a `.venv` in `dir` or above it (the workspace's), else the machine's Python.
fn interpreter(dir: &Path) -> Option<PathBuf> {
    let venv = |d: &Path| {
        let p = if cfg!(windows) { d.join(".venv").join("Scripts").join("python.exe") } else { d.join(".venv").join("bin").join("python") };
        p.is_file().then_some(p)
    };
    dir.ancestors().find_map(venv).or_else(|| {
        let order = if cfg!(windows) { ["python", "python3"] } else { ["python3", "python"] };
        order.iter().find_map(|n| crate::platform::which(n))
    })
}

/// The API of the project in `dir`, whose entry is `main_file`; what couldn't be read goes to `problems`.
pub fn project_api(dir: &Path, main_file: &str, problems: &mut Vec<(String, String)>) -> Vec<ApiItem> {
    let Some(python) = interpreter(dir) else {
        problems.push((main_file.to_string(), "Python isn't installed: its API wasn't read".into()));
        return Vec::new();
    };
    let script = crate::platform::bitx_dir().join("api-python.py");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(include_str!("api_python.py")) {
        let _ = std::fs::create_dir_all(script.parent().unwrap());
        if let Err(e) = std::fs::write(&script, include_str!("api_python.py")) {
            problems.push((main_file.to_string(), format!("writing the API reader: {e}")));
            return Vec::new();
        }
    }
    // (-I: isolated - the project's own modules can't shadow the standard library's; -B: no bytecode written)
    let mut cmd = Command::new(&python);
    cmd.args(["-I", "-B"]).arg(&script).arg(dir).arg(main_file).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // (a tree of its own: a timeout stops what it started too)
    crate::children::own_tree(&mut cmd);
    let out = match cmd.spawn().map(|c| wait_with_timeout(c, timeout())) {
        Ok(Ok(Some(o))) if o.status.success() => o,
        Ok(Ok(Some(o))) => {
            let err = String::from_utf8_lossy(&o.stderr);
            problems.push((main_file.to_string(), format!("reading its API failed: {}", err.lines().last().unwrap_or("python exited with an error"))));
            return Vec::new();
        }
        Ok(Ok(None)) => {
            problems.push((main_file.to_string(), format!("reading its API timed out after {}s (BITX_API_TIMEOUT)", timeout().as_secs())));
            return Vec::new();
        }
        Ok(Err(e)) | Err(e) => {
            problems.push((main_file.to_string(), format!("running Python: {e}")));
            return Vec::new();
        }
    };
    let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(e) => {
            problems.push((main_file.to_string(), format!("reading its API: {e}")));
            return Vec::new();
        }
    };
    for p in v["problems"].as_array().into_iter().flatten() {
        problems.push((p[0].as_str().unwrap_or(main_file).to_string(), p[1].as_str().unwrap_or("").to_string()));
    }
    serde_json::from_value(v["items"].clone()).unwrap_or_else(|e| {
        problems.push((main_file.to_string(), format!("reading its API: {e}")));
        Vec::new()
    })
}

/// How long the reader may run: `BITX_API_TIMEOUT` seconds, default 60.
fn timeout() -> std::time::Duration {
    std::time::Duration::from_secs(std::env::var("BITX_API_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|s: &u64| *s > 0).unwrap_or(60))
}

/// The child's output, or none when it ran past `limit` (then it and what it started - its tree: started with
/// `children::own_tree` - killed and reaped). Its pipes are read as it runs (a reader writing more than a pipe holds
/// doesn't block), and waited for no longer than a moment once it ended: a pipe a stray grandchild still holds isn't
/// waited on.
fn wait_with_timeout(mut child: std::process::Child, limit: std::time::Duration) -> std::io::Result<Option<std::process::Output>> {
    use std::io::Read;
    crate::children::register_tree(&child);
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            let _ = tx.send(b);
        });
        rx
    };
    let out = pipe(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = pipe(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let start = std::time::Instant::now();
    let stop = |child: &mut std::process::Child| {
        crate::children::kill_tree(child);
        let _ = child.wait();
        crate::children::unregister_tree(child.id());
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() >= limit => {
                stop(&mut child);
                return Ok(None);
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(e) => {
                stop(&mut child);
                return Err(e);
            }
        }
    };
    crate::children::unregister_tree(child.id());
    let grace = std::time::Duration::from_secs(2);
    Ok(Some(std::process::Output { status, stdout: out.recv_timeout(grace).unwrap_or_default(), stderr: err.recv_timeout(grace).unwrap_or_default() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{diff, BREAKING, FEATURE};

    fn api(files: &[(&str, &str)]) -> Option<Vec<ApiItem>> {
        interpreter(&std::env::temp_dir())?;
        let dir = std::env::temp_dir().join(format!("bitx-api-py-{}", uuid::Uuid::new_v4().simple()));
        for (f, src) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        let mut problems = Vec::new();
        let items = project_api(&dir, "src/money/__init__.py", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        Some(items)
    }

    #[test]
    fn a_packages_api_and_its_verdicts() {
        let Some(items) = api(&[
            (
                "src/money/__init__.py",
                "from .core import Money, fmt\nfrom .pricing import *\nimport os\n_cache = {}\nCURRENCY: str = 'USD'\n",
            ),
            (
                "src/money/core.py",
                "from dataclasses import dataclass\n\n@dataclass\nclass Money:\n    cents: int\n    currency: str = 'USD'\n\n    def add(self, other: 'Money') -> 'Money':\n        return self\n\n    def _raw(self):\n        return self.cents\n\n\ndef fmt(amount: int, *, sep: str = '.') -> str:\n    return str(amount)\n",
            ),
            ("src/money/pricing.py", "from typing import Protocol\n\n__all__ = ['Pricing']\n\nclass Pricing(Protocol):\n    def price(self, sku: str) -> int: ...\n\nclass Hidden:\n    pass\n"),
        ]) else {
            eprintln!("skipped: no Python on this machine");
            return;
        };
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Money", "fmt", "Pricing", "CURRENCY"]);
        let money = items.iter().find(|i| i.name == "Money").unwrap();
        // (its own name, not its last method's)
        assert_eq!(money.signature, "class Money");
        let ctor = money.members.iter().find(|m| m.kind == "constructor").unwrap();
        assert_eq!(ctor.signature, "constructor(cents: int, currency?: str)");
        assert!(money.members.iter().any(|m| m.name == "_raw" && m.internal));
        assert_eq!(items.iter().find(|i| i.name == "fmt").unwrap().signature, "fmt(amount: int, sep?: str): str");
        assert!(items.iter().find(|i| i.name == "Pricing").unwrap().consumer_implemented);

        let v = |old: &str, new: &str| {
            let a = api(&[("src/money/__init__.py", old)]).unwrap();
            let b = api(&[("src/money/__init__.py", new)]).unwrap();
            diff(&a, &b).into_iter().map(|c| (c.name, c.verdict)).collect::<Vec<_>>()
        };
        // a required parameter added breaks callers; an optional one doesn't
        assert_eq!(v("def f(a): ...\n", "def f(a, b): ...\n"), vec![("f".to_string(), BREAKING.to_string())]);
        assert_eq!(v("def f(a): ...\n", "def f(a, b=1): ...\n"), vec![("f".to_string(), FEATURE.to_string())]);
        // a function removed: breaking; added: a feature; a private one: nothing
        assert_eq!(v("def f(): ...\ndef g(): ...\n", "def f(): ...\n"), vec![("g".to_string(), BREAKING.to_string())]);
        assert_eq!(v("def f(): ...\n", "def f(): ...\ndef g(): ...\n"), vec![("g".to_string(), FEATURE.to_string())]);
        assert!(v("def _f(a): ...\n", "def _f(a, b): ...\n").iter().all(|(_, v)| v != BREAKING));
    }

    #[cfg(unix)]
    #[test]
    fn a_reader_past_its_timeout_is_killed() {
        // (a reader that started a child of its own: the tree is stopped, nothing waits on the pipe it holds)
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & sleep 30"]).stdout(Stdio::piped()).stderr(Stdio::piped());
        crate::children::own_tree(&mut cmd);
        let child = cmd.spawn().unwrap();
        let pgid = child.id() as i32;
        let t = std::time::Instant::now();
        assert!(wait_with_timeout(child, std::time::Duration::from_millis(300)).unwrap().is_none());
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(unsafe { libc::kill(-pgid, 0) }, -1, "the reader's group is gone");
        let child = Command::new("sh").args(["-c", "echo out; echo err >&2"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let o = wait_with_timeout(child, std::time::Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!((o.stdout.as_slice(), o.stderr.as_slice(), o.status.success()), (&b"out\n"[..], &b"err\n"[..], true));
    }
}
