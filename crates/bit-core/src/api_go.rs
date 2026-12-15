//! A Go module's public API: read by Go's own parser (the standard library's `go/parser` - nothing built from the
//! module, nothing run). The reader (`api_go.go`) is built once per bitx version with the machine's go command and
//! kept in bitx's directory; it renders each importable package's exported declarations in the form bitx compares:
//! functions `Name<T any>(a: T, ...rest: U): (R, error)`, structs with their exported fields and methods, interfaces
//! with their methods (one with an unexported method is sealed: only the package implements it), defined types and
//! aliases, constants and variables by their types. A package other than the root one names its items
//! `<dir>/<Name>` (`fx/Rate`); `internal/` and `main` packages aren't API.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::api::ApiItem;

const READER: &str = include_str!("api_go.go");

/// The reader's binary, built when this bitx's reader isn't yet.
fn reader() -> Result<PathBuf, String> {
    let go = crate::platform::which("go")
        .ok_or_else(|| "Go isn't installed: its API wasn't read".to_string())?;
    let hash = crate::hash::sha1_hex(READER.as_bytes());
    let dir = crate::platform::bitx_dir().join("api-go").join(&hash[..12]);
    let bin = dir.join(if cfg!(windows) {
        "api-go.exe"
    } else {
        "api-go"
    });
    if bin.is_file() {
        return Ok(bin);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("writing the API reader: {e}"))?;
    let src = dir.join("main.go");
    std::fs::write(&src, READER).map_err(|e| format!("writing the API reader: {e}"))?;
    // (built to a file of its own, then moved in place: two bitx processes building it at once each get a whole one)
    let tmp = dir.join(format!("api-go-{}.tmp", uuid::Uuid::new_v4().simple()));
    let out = Command::new(go)
        .arg("build")
        .arg("-o")
        .arg(&tmp)
        .arg(&src)
        .current_dir(&dir)
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .env("GO111MODULE", "off")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running go build: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "building the API reader failed: {}",
            err.lines()
                .last()
                .unwrap_or("go build exited with an error")
        ));
    }
    std::fs::rename(&tmp, &bin).map_err(|e| format!("writing the API reader: {e}"))?;
    Ok(bin)
}

/// The API of the module in `dir`, whose entry is `main_file`; what couldn't be read goes to `problems`.
pub fn module_api(
    dir: &Path,
    main_file: &str,
    problems: &mut Vec<(String, String)>,
) -> Vec<ApiItem> {
    let bin = match reader() {
        Ok(b) => b,
        Err(e) => {
            problems.push((main_file.to_string(), e));
            return Vec::new();
        }
    };
    let out = match Command::new(&bin).arg(dir).stdin(Stdio::null()).output() {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            problems.push((
                main_file.to_string(),
                format!(
                    "reading its API failed: {}",
                    err.lines()
                        .last()
                        .unwrap_or("the reader exited with an error")
                ),
            ));
            return Vec::new();
        }
        Err(e) => {
            problems.push((
                main_file.to_string(),
                format!("running the API reader: {e}"),
            ));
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
        problems.push((
            p[0].as_str().unwrap_or(main_file).to_string(),
            p[1].as_str().unwrap_or("").to_string(),
        ));
    }
    serde_json::from_value(v["items"].clone()).unwrap_or_else(|e| {
        problems.push((main_file.to_string(), format!("reading its API: {e}")));
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{diff, BREAKING, COMPATIBLE, FEATURE};

    fn api(files: &[(&str, &str)]) -> Option<Vec<ApiItem>> {
        crate::platform::which("go")?;
        let dir =
            std::env::temp_dir().join(format!("bitx-api-go-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("go.mod"), "module example.com/money\n\ngo 1.22\n").unwrap();
        for (f, src) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        let mut problems = Vec::new();
        let items = module_api(&dir, "money.go", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        Some(items)
    }

    #[test]
    fn a_modules_api_and_its_verdicts() {
        let Some(items) = api(&[
            (
                "money.go",
                "package money\n\ntype Money struct {\n\tCents int64\n\tcurrency string\n}\n\nfunc (m Money) Add(o Money) Money { return m }\nfunc (m Money) raw() int64 { return m.Cents }\n\nfunc Format(m Money, opts ...string) (string, error) { return \"\", nil }\n\ntype Pricer interface {\n\tPrice(sku string) Money\n}\n\ntype sealed interface{ x() }\n\nconst Max = 10\n",
            ),
            ("fx/fx.go", "package fx\n\ntype Rate float64\n"),
            ("internal/cache/cache.go", "package cache\n\nfunc Get() {}\n"),
            ("cmd/money/main.go", "package main\n\nfunc main() {}\n"),
            ("money_test.go", "package money\n\nfunc TestX() {}\n"),
        ]) else {
            eprintln!("skipped: no Go on this machine");
            return;
        };
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Money", "Format", "Pricer", "Max", "fx/Rate"]);
        let money = items.iter().find(|i| i.name == "Money").unwrap();
        assert_eq!(money.signature, "type Money struct");
        let members: Vec<(&str, &str)> = money
            .members
            .iter()
            .map(|m| (m.kind.as_str(), m.signature.as_str()))
            .collect();
        assert_eq!(
            members,
            vec![
                ("property", "Cents: int64"),
                ("method", "Add(o: Money): Money")
            ]
        );
        assert_eq!(
            items.iter().find(|i| i.name == "Format").unwrap().signature,
            "Format(m: Money, ...opts: string): (string, error)"
        );
        assert!(
            items
                .iter()
                .find(|i| i.name == "Pricer")
                .unwrap()
                .consumer_implemented
        );

        let v = |old: &str, new: &str| {
            let a = api(&[("money.go", old)]).unwrap();
            let b = api(&[("money.go", new)]).unwrap();
            diff(&a, &b)
                .into_iter()
                .map(|c| (c.name, c.verdict))
                .collect::<Vec<_>>()
        };
        // a parameter added breaks callers; a function removed too; one added is a feature
        assert_eq!(
            v(
                "package money\nfunc F(a int) {}\n",
                "package money\nfunc F(a int, b int) {}\n"
            ),
            vec![("F".to_string(), BREAKING.to_string())]
        );
        assert_eq!(
            v(
                "package money\nfunc F() {}\nfunc G() {}\n",
                "package money\nfunc F() {}\n"
            ),
            vec![("G".to_string(), BREAKING.to_string())]
        );
        assert_eq!(
            v(
                "package money\nfunc F() {}\n",
                "package money\nfunc F() {}\nfunc G() {}\n"
            ),
            vec![("G".to_string(), FEATURE.to_string())]
        );
        // a struct field added is a feature (Go's compatibility promise), one removed breaks
        assert_eq!(
            v(
                "package money\ntype M struct{ A int }\n",
                "package money\ntype M struct{ A, B int }\n"
            ),
            vec![("M.B".to_string(), FEATURE.to_string())]
        );
        assert_eq!(
            v(
                "package money\ntype M struct{ A, B int }\n",
                "package money\ntype M struct{ A int }\n"
            ),
            vec![("M.B".to_string(), BREAKING.to_string())]
        );
        // a method added to an interface breaks the types outside implementing it - unless it's sealed
        assert_eq!(
            v(
                "package money\ntype I interface{ A() }\n",
                "package money\ntype I interface{ A(); B() }\n"
            ),
            vec![("I.B".to_string(), BREAKING.to_string())]
        );
        assert_eq!(
            v(
                "package money\ntype I interface{ A(); x() }\n",
                "package money\ntype I interface{ A(); B(); x() }\n"
            ),
            vec![("I.B".to_string(), COMPATIBLE.to_string())]
        );
        // unexported names aren't API
        assert!(v(
            "package money\nfunc f(a int) {}\n",
            "package money\nfunc f() {}\n"
        )
        .is_empty());
    }
}
