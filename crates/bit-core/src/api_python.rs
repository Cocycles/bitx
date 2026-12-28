//! A Python project's public API: read by Python's own parser (the standard library's `ast` - nothing imported or
//! run), with the workspace's interpreter, else the machine's. The script (`api_python.py`) renders it in the form
//! bitx compares: functions `name(a: T, b?: U, ...rest): R` (a default makes a parameter optional, keyword-only ones
//! sorted - their order isn't API), classes with their methods, properties and constructor (a dataclass's from its
//! fields), a Protocol or ABC as an interface consumers implement (its concrete methods optional), enums, module
//! variables. `_names` are internal, as in TypeScript.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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

/// How long reading a project's API may take: past it, the API isn't read (said), rather than holding up a tag or
/// `ci pr` (the reader takes well under a second on large packages). `BITX_PYTHON_API_TIMEOUT` seconds, else a minute.
fn read_limit() -> Duration {
    Duration::from_secs(std::env::var("BITX_PYTHON_API_TIMEOUT").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|s| *s > 0).unwrap_or(60))
}

/// After a read ran past its limit, how long the next ones aren't run: the rest of the command (a tag reads a
/// project's API more than once - its old revision's and its own), not a long-running process's later reads
const SKIP_AFTER_STOP: Duration = Duration::from_secs(300);

/// The problem a project's API carries when the reader was stopped (or not run, after one was): nothing read, which
/// isn't an API with nothing in it
pub const NOT_READ: &str = "its API wasn't read";

std::thread_local! {
    static ON_ITS_OWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`, each Python API read in it given its own limit: one that ran past it doesn't skip the next ones (a build's
/// schema of each component: one slow project doesn't blank the others' API reference).
pub fn each_read_on_its_own<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ON_ITS_OWN.with(|o| o.set(self.0));
        }
    }
    let _restore = Restore(ON_ITS_OWN.with(|o| o.replace(true)));
    f()
}

/// When a read last ran past its limit in this process
static STOPPED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// The reader's output, run by `python` on the project in `dir`; None when it failed or ran past `limit` (said in
/// `problems`; past it, `stopped_at` set: the reads within `skip` of it aren't run)
fn run_reader(python: &Path, script: &Path, dir: &Path, main_file: &str, (limit, skip): (Duration, Duration), stopped_at: &Mutex<Option<Instant>>, problems: &mut Vec<(String, String)>) -> Option<Vec<u8>> {
    // (-I: isolated - the project's own modules can't shadow the standard library's; -B: no bytecode written)
    let mut cmd = Command::new(python);
    cmd.args(["-I", "-B"]).arg(script).arg(dir).arg(main_file).stdin(Stdio::null());
    // (one read that ran past the limit: the others right after it aren't waited on too)
    if stopped_at.lock().unwrap().is_some_and(|t| t.elapsed() < skip) {
        problems.push((main_file.to_string(), format!("{NOT_READ}: reading a Python API took over {}s just before", limit.as_secs())));
        return None;
    }
    match crate::package_script::output_within(&mut cmd, Some(limit)) {
        Ok((Some(st), out, _)) if st.success() => Some(out),
        Ok((Some(_), _, err)) => {
            let err = String::from_utf8_lossy(&err);
            problems.push((main_file.to_string(), format!("reading its API failed: {}", err.lines().last().unwrap_or("python exited with an error"))));
            None
        }
        Ok((None, _, _)) => {
            // (a read on its own - a build's - doesn't skip the reads after it, the build's or a later command's)
            if !ON_ITS_OWN.with(|o| o.get()) {
                *stopped_at.lock().unwrap() = Some(Instant::now());
            }
            problems.push((main_file.to_string(), format!("{NOT_READ}: reading it took over {}s, and was stopped", limit.as_secs())));
            None
        }
        Err(e) => {
            problems.push((main_file.to_string(), format!("running Python: {e}")));
            None
        }
    }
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
    let skip = if ON_ITS_OWN.with(|o| o.get()) { Duration::ZERO } else { SKIP_AFTER_STOP };
    let Some(stdout) = run_reader(&python, &script, dir, main_file, (read_limit(), skip), &STOPPED_AT, problems) else {
        return Vec::new();
    };
    let v: serde_json::Value = match serde_json::from_slice(&stdout) {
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

    #[test]
    fn a_package_whose_modules_import_each_other_many_times_is_read_once_each() {
        // eight layers, each importing twenty names from the next one statement by statement (click's `__init__`
        // and core do): read per import, that's 20^8 module reads; read once each, nine
        let names: Vec<String> = (0..20).map(|k| format!("f{k}")).collect();
        let layer = |next: &str| names.iter().map(|n| format!("from .{next} import {n}\n")).collect::<String>();
        let mut files: Vec<(String, String)> = vec![("src/money/__init__.py".into(), layer("m1"))];
        for i in 1..8 {
            files.push((format!("src/money/m{i}.py"), layer(&format!("m{}", i + 1))));
        }
        files.push(("src/money/m8.py".into(), names.iter().map(|n| format!("def {n}(a: int) -> int: ...\n")).collect()));
        // and a cycle: a module importing from the package that imports it
        files.push(("src/money/m4.py".into(), format!("from . import m1\nfrom .m1 import f0 as again\n{}", layer("m5"))));
        let files: Vec<(&str, &str)> = files.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
        let started = std::time::Instant::now();
        let Some(items) = api(&files) else {
            eprintln!("skipped: no Python on this machine");
            return;
        };
        assert!(started.elapsed() < Duration::from_secs(20), "took {:?}", started.elapsed());
        let got: Vec<(&str, &str, &str)> = items.iter().map(|i| (i.name.as_str(), i.signature.as_str(), i.file.as_str())).collect();
        let want: Vec<(String, String)> = names.iter().map(|n| (n.clone(), format!("{n}(a: int): int"))).collect();
        assert_eq!(got.len(), 20, "{got:?}");
        for ((name, sig, file), (n, s)) in got.iter().zip(&want) {
            assert_eq!((*name, *sig, *file), (n.as_str(), s.as_str(), "src/money/m8.py"));
        }
    }

    #[test]
    fn an_import_cycle_gives_the_same_names_whatever_the_import_order() {
        // a and b import each other; the package takes a name from each. Read in either order, both names are
        // there - as the reader that re-read every import (to its depth limit) found them
        let read = |init: &str| {
            api(&[
                ("src/money/__init__.py", init),
                ("src/money/b.py", "from .a import f\ndef g(): ...\n"),
                ("src/money/a.py", "from .b import g as h\ndef f(): ...\n"),
            ])
            .map(|items| items.into_iter().map(|i| (i.name, i.signature, i.file)).collect::<Vec<_>>())
        };
        let Some(b_first) = read("from .b import g\nfrom .a import h\n") else {
            eprintln!("skipped: no Python on this machine");
            return;
        };
        let g = |n: &str| (n.to_string(), "g()".to_string(), "src/money/b.py".to_string());
        assert_eq!(b_first, vec![g("g"), g("h")]);
        assert_eq!(read("from .a import h\nfrom .b import g\n").unwrap(), vec![g("h"), g("g")]);
    }

    #[test]
    fn a_reader_past_its_limit_is_stopped_and_said() {
        let Some(python) = interpreter(&std::env::temp_dir()) else {
            eprintln!("skipped: no Python on this machine");
            return;
        };
        let dir = std::env::temp_dir().join(format!("bitx-api-py-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("slow.py");
        std::fs::write(&script, "import time\ntime.sleep(30)\n").unwrap();
        let started = std::time::Instant::now();
        let mut problems = Vec::new();
        let stopped_at = Mutex::new(None);
        let out = run_reader(&python, &script, &dir, "src/money/__init__.py", (Duration::from_secs(1), Duration::from_secs(60)), &stopped_at, &mut problems);
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(15), "took {:?}", started.elapsed());
        // the next read right after it isn't waited on
        let again = std::time::Instant::now();
        assert!(run_reader(&python, &script, &dir, "src/money/__init__.py", (Duration::from_secs(1), Duration::from_secs(60)), &stopped_at, &mut problems).is_none());
        assert!(again.elapsed() < Duration::from_millis(500), "took {:?}", again.elapsed());
        // one later is (a long-running process isn't kept from reading): no skip window left
        let fast = dir.join("fast.py");
        std::fs::write(&fast, "print('{}')\n").unwrap();
        let mut later = Vec::new();
        assert_eq!(run_reader(&python, &fast, &dir, "src/money/__init__.py", (Duration::from_secs(10), Duration::ZERO), &stopped_at, &mut later).map(|o| String::from_utf8_lossy(&o).trim().to_string()).as_deref(), Some("{}"));
        assert!(later.is_empty(), "{later:?}");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            problems,
            vec![
                ("src/money/__init__.py".to_string(), "its API wasn't read: reading it took over 1s, and was stopped".to_string()),
                ("src/money/__init__.py".to_string(), "its API wasn't read: reading a Python API took over 1s just before".to_string()),
            ]
        );
    }

    #[test]
    fn a_builds_reads_each_have_their_own_limit() {
        let Some(python) = interpreter(&std::env::temp_dir()) else {
            eprintln!("skipped: no Python on this machine");
            return;
        };
        let dir = std::env::temp_dir().join(format!("bitx-api-py-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let fast = dir.join("fast.py");
        std::fs::write(&fast, "print('{}')\n").unwrap();
        // a read that ran past its limit just before
        let stopped_at = Mutex::new(Some(Instant::now()));
        let skip = || if ON_ITS_OWN.with(|o| o.get()) { Duration::ZERO } else { SKIP_AFTER_STOP };
        let mut problems = Vec::new();
        assert!(run_reader(&python, &fast, &dir, "m/__init__.py", (Duration::from_secs(10), skip()), &stopped_at, &mut problems).is_none(), "skipped outside");
        let mut inside = Vec::new();
        let read = each_read_on_its_own(|| run_reader(&python, &fast, &dir, "m/__init__.py", (Duration::from_secs(10), skip()), &stopped_at, &mut inside));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read.map(|o| String::from_utf8_lossy(&o).trim().to_string()), Some("{}".to_string()), "{inside:?}");
        assert!(!ON_ITS_OWN.with(|o| o.get()), "restored");
    }

    #[test]
    fn a_builds_stopped_read_doesnt_skip_later_reads() {
        let Some(python) = interpreter(&std::env::temp_dir()) else {
            eprintln!("skipped: no Python on this machine");
            return;
        };
        let dir = std::env::temp_dir().join(format!("bitx-api-py-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let (slow, fast) = (dir.join("slow.py"), dir.join("fast.py"));
        std::fs::write(&slow, "import time\ntime.sleep(30)\n").unwrap();
        std::fs::write(&fast, "print('{}')\n").unwrap();
        let stopped_at = Mutex::new(None);
        let mut problems = Vec::new();
        // a build's read past its limit
        let slow_read = each_read_on_its_own(|| run_reader(&python, &slow, &dir, "m/__init__.py", (Duration::from_secs(1), Duration::ZERO), &stopped_at, &mut problems));
        assert!(slow_read.is_none() && problems.iter().any(|(_, w)| w.contains("was stopped")), "{problems:?}");
        assert!(stopped_at.lock().unwrap().is_none(), "a build's stopped read leaves no skip behind");
        // a normal read right after, with the regular skip window: run
        let mut later = Vec::new();
        let read = run_reader(&python, &fast, &dir, "m/__init__.py", (Duration::from_secs(10), SKIP_AFTER_STOP), &stopped_at, &mut later);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read.map(|o| String::from_utf8_lossy(&o).trim().to_string()), Some("{}".to_string()), "{later:?}");
    }
}
