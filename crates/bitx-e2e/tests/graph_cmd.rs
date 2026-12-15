//! `bitx graph` beyond legacy's image (graph_cmd_legacy.rs): the graph in the terminal (the layered view, one unit's
//! "uses" / "used by" trees), Mermaid and DOT text, and the options that cut the graph (`--depth`, `--dependents`,
//! `--dependencies`, a pattern, `--changed`). The workspace is a package workspace with an app, a service and three
//! libraries, so the views have kinds to group by. And the graph of a remote scope (`org.scope`) and of an org, read
//! from local scope directories standing in for bit.cloud's scopes, the org's scopes from a stand-in API.

use crate::common;

use common::Helper;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn package(h: &Helper, dir: &str, pj: Value, index: &str) {
    h.write(
        &format!("{dir}/package.json"),
        &serde_json::to_string_pretty(&pj).unwrap(),
    );
    h.write(&format!("{dir}/index.ts"), index);
}

/// web (app: next) → ui, utils; api (service: express) → utils; ui → utils, and testkit as a dev dependency;
/// committed on main
fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["apps/*", "services/*", "packages/*"] }).to_string());
    package(&h, "apps/web", json!({ "name": "web", "version": "1.0.0", "main": "index.ts", "dependencies": { "next": "14.0.0", "ui": "workspace:*", "utils": "workspace:*" } }), "import { button } from 'ui';\nimport { format } from 'utils';\nexport const page = () => button(format(1));\n");
    package(
        &h,
        "services/api",
        json!({ "name": "api", "version": "1.0.0", "main": "index.ts", "dependencies": { "express": "4.0.0", "utils": "workspace:*" } }),
        "import { format } from 'utils';\nexport const handler = () => format(2);\n",
    );
    package(&h, "packages/ui", json!({ "name": "ui", "version": "2.1.0", "main": "index.ts", "dependencies": { "utils": "workspace:*" }, "devDependencies": { "testkit": "workspace:*" } }), "import { format } from 'utils';\nexport const button = (s: string) => `[${format(s.length)}]`;\n");
    h.write(
        "packages/ui/index.spec.ts",
        "import { render } from 'testkit';\nrender();\n",
    );
    package(
        &h,
        "packages/utils",
        json!({ "name": "utils", "version": "3.0.0", "main": "index.ts" }),
        "export const format = (n: number) => String(n);\n",
    );
    package(
        &h,
        "packages/testkit",
        json!({ "name": "testkit", "version": "1.0.0", "main": "index.ts" }),
        "export const render = () => true;\n",
    );
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

/// The id a unit's label stands for in the JSON (`<scope>/<name>`, whatever scope the workspace gives it).
fn names(v: &Value) -> Vec<String> {
    v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            n.as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .split('@')
                .next()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn row<'a>(out: &'a str, name: &str) -> &'a str {
    out.lines()
        .find(|l| {
            l.trim_start()
                .trim_start_matches('●')
                .trim_start()
                .starts_with(&format!("{name} "))
        })
        .unwrap_or_else(|| panic!("no row for {name} in\n{out}"))
}

/// no id: the layered view - a header with the counts, apps and services first, then libraries (a unit above what it
/// uses), each row with its kind, what it uses (dev dependencies apart) and what uses it.
#[test]
fn the_terminal_view_is_layered() {
    let h = workspace();
    let out = h.bit("graph");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0].trim(), "ws · 5 units · 5 dependencies", "{out}");
    let pos = |s: &str| lines.iter().position(|l| *l == row(&out, s)).unwrap();
    let heading = |s: &str| {
        lines
            .iter()
            .position(|l| l.trim() == s)
            .unwrap_or_else(|| panic!("no {s} in\n{out}"))
    };
    assert!(
        heading("apps & services") < pos("api") && pos("web") < heading("libraries"),
        "{out}"
    );
    assert!(
        pos("ui") < pos("utils") && pos("ui") < pos("testkit"),
        "{out}"
    );
    assert!(
        row(&out, "web").contains("app") && row(&out, "web").contains("→ ui, utils"),
        "{out}"
    );
    assert!(row(&out, "api").contains("service"), "{out}");
    let ui = row(&out, "ui");
    assert!(
        ui.contains("library")
            && ui.contains("→ utils (dev: testkit)")
            && ui.contains("used by web"),
        "{out}"
    );
    assert!(row(&out, "utils").contains("used by api, ui, web"), "{out}");
    // not a terminal: no colors
    assert!(!h.run("graph").out.contains('\x1b'));
}

/// an id: its kind and version, the "uses" tree and the "used by" tree; a unit reached twice is marked.
#[test]
fn one_unit_shows_its_uses_and_used_by_trees() {
    let h = workspace();
    let out = h.bit("graph ui");
    let first = out.lines().next().unwrap();
    assert!(
        first.contains("ui · library · 2.1.0")
            && first.contains("uses 2")
            && first.contains("used by 1"),
        "{out}"
    );
    assert!(out.contains("uses") && out.contains("used by"), "{out}");
    assert!(
        out.contains("├─ testkit (dev)") && out.contains("└─ utils"),
        "{out}"
    );
    assert!(out.contains("└─ web"), "{out}");
    // web → ui → utils and web → utils: utils is shown once, then marked
    let web = h.bit("graph web");
    assert!(web.contains("└─ utils"), "{web}");
    assert!(
        !web.contains("(deduped)"),
        "utils has nothing under it to repeat:\n{web}"
    );
}

/// A package workspace whose packages are npm-scoped (`@shop/<name>`) under an owned default scope (`acme.shop`):
/// the units are `acme.shop/<name>`, and the layered view has their edges as the JSON does.
#[test]
fn npm_scoped_packages_under_an_owned_scope() {
    let h = Helper::new_with_scope("acme.shop");
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "shop", "private": true, "workspaces": ["apps/*", "packages/*"] })
            .to_string(),
    );
    package(&h, "apps/web", json!({ "name": "@shop/web", "version": "1.0.0", "main": "index.ts", "dependencies": { "next": "14.0.0", "@shop/menu": "workspace:*", "@shop/money": "workspace:*" } }), "import { menu } from '@shop/menu';\nimport { price } from '@shop/money';\nexport const page = () => menu() + price(1);\n");
    package(
        &h,
        "packages/menu",
        json!({ "name": "@shop/menu", "version": "1.0.0", "main": "index.ts", "dependencies": { "@shop/money": "workspace:^" } }),
        "import { price } from '@shop/money';\nexport const menu = () => price(2);\n",
    );
    package(
        &h,
        "packages/money",
        json!({ "name": "@shop/money", "version": "1.4.1", "main": "index.ts" }),
        "export const price = (n: number) => String(n);\n",
    );
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    let v = h.json("graph");
    let nodes: Vec<&str> = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert!(
        nodes.len() == 3 && nodes.iter().all(|n| n.starts_with("acme.shop/")),
        "{v}"
    );
    assert_eq!(v["edges"].as_array().unwrap().len(), 3, "{v}");
    let out = h.bit("graph");
    assert_eq!(
        out.lines().next().unwrap().trim(),
        "ws · 3 units · 3 dependencies",
        "{out}"
    );
    assert!(row(&out, "web").contains("→ menu, money"), "{out}");
    assert!(
        row(&out, "menu").contains("→ money") && row(&out, "menu").contains("used by web"),
        "{out}"
    );
    assert!(row(&out, "money").contains("used by menu, web"), "{out}");
    let focus = h.bit("graph money");
    assert!(
        focus.contains("money · library · 1.4.1")
            && focus.contains("├─ menu")
            && focus.contains("└─ web"),
        "{focus}"
    );
}

/// `--mermaid`: a flowchart GitHub renders - apps and services as stadiums, dev edges dotted.
#[test]
fn mermaid() {
    let h = workspace();
    let out = h.bit("graph --mermaid");
    assert!(out.starts_with("flowchart TD\n"), "{out}");
    assert!(
        out.contains("([\"web\"])") && out.contains("([\"api\"])") && out.contains("[\"utils\"]"),
        "{out}"
    );
    assert_eq!(out.matches(" --> ").count(), 4, "{out}");
    assert_eq!(out.matches(" -.->|dev| ").count(), 1, "{out}");
    // an id: it and what it uses, marked
    let ui = h.bit("graph ui --mermaid");
    assert!(
        !ui.contains("\"web\"") && ui.contains("\"testkit\"") && ui.contains("class n"),
        "{ui}"
    );
}

/// `--dot`: Graphviz text, nodes by their full ids.
#[test]
fn dot() {
    let h = workspace();
    let out = h.bit("graph --dot");
    assert!(
        out.starts_with("digraph \"ws\" {\n") && out.trim_end().ends_with('}'),
        "{out}"
    );
    assert!(
        out.contains("/web\" [label=\"web\", style=rounded];"),
        "{out}"
    );
    assert!(
        out.contains("/ui\" -> \"") && out.contains("[style=dashed, label=\"dev\"];"),
        "{out}"
    );
    assert_eq!(out.matches(" -> ").count(), 5, "{out}");
}

/// `--json` keeps legacy's shape: `nodes` (sorted ids) and `edges` (`id`, `sourceId`, `targetId`, `attr`,
/// `bidirectional`), sorted by id.
#[test]
fn json_keeps_its_shape() {
    let h = workspace();
    let v = h.json("graph");
    assert_eq!(
        v.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["nodes", "edges"]
    );
    let nodes: Vec<&str> = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    let mut sorted = nodes.clone();
    sorted.sort();
    assert_eq!(nodes, sorted);
    assert_eq!(names(&v).len(), 5);
    let edges = v["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 5);
    let ids: Vec<&str> = edges.iter().map(|e| e["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
    let e = &edges[0];
    let mut fields: Vec<&String> = e.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(
        fields,
        ["attr", "bidirectional", "id", "sourceId", "targetId"]
    );
    assert_eq!(
        e["id"],
        format!(
            "{}->{}",
            e["sourceId"].as_str().unwrap(),
            e["targetId"].as_str().unwrap()
        )
    );
    assert!(edges.iter().any(|e| e["attr"] == "dev"), "{v}");
}

/// `--depth N`: at most N edges from the id; in the trees, a cut subtree ends with `…`.
#[test]
fn depth() {
    let h = workspace();
    let mut deep = names(&h.json("graph web"));
    deep.sort();
    assert_eq!(deep, ["testkit", "ui", "utils", "web"]);
    let mut one = names(&h.json("graph web --depth 1"));
    one.sort();
    assert_eq!(one, ["ui", "utils", "web"]);
    let out = h.bit("graph web --depth 1");
    assert!(out.contains("├─ ui …"), "{out}");
    assert!(!out.contains("testkit"), "{out}");
    // no id: the units nothing uses, and that many levels under them
    let mut top = names(&h.json("graph --depth 0"));
    top.sort();
    assert_eq!(top, ["api", "web"]);
}

/// `--dependents`: only what uses the id; `--dependencies`: only what it uses.
#[test]
fn one_direction() {
    let h = workspace();
    let mut users = names(&h.json("graph utils --dependents"));
    users.sort();
    assert_eq!(users, ["api", "ui", "utils", "web"]);
    let out = h.bit("graph utils --dependents");
    assert!(
        out.contains("used by") && !out.lines().any(|l| l.trim() == "uses"),
        "{out}"
    );
    assert!(
        out.contains("├─ ui") && out.contains("│  └─ web") && out.contains("api"),
        "{out}"
    );
    let out = h.bit("graph ui --dependencies");
    assert!(!out.contains("used by") && out.contains("testkit"), "{out}");
}

/// a pattern: the units it matches (marked) and what they use; one that matches nothing fails.
#[test]
fn a_pattern() {
    let h = workspace();
    let mut found = names(&h.json("graph u*"));
    found.sort();
    assert_eq!(found, ["testkit", "ui", "utils"]);
    let out = h.bit("graph u*");
    assert!(
        row(&out, "ui").contains('●')
            && row(&out, "utils").contains('●')
            && !row(&out, "testkit").contains('●'),
        "{out}"
    );
    assert!(!h.run("graph nothing-here").ok);
}

/// `--changed`: the units the branch changed since it left main, marked, with what uses them and what they use.
#[test]
fn changed() {
    let h = workspace();
    assert!(
        h.bit("graph --changed").contains("no unit changed"),
        "nothing changed yet"
    );
    git(&h, &["checkout", "-q", "-b", "feature"]);
    h.write("packages/ui/index.ts", "import { format } from 'utils';\nexport const button = (s: string) => `<${format(s.length)}>`;\n");
    git(&h, &["commit", "-qam", "ui: angle brackets"]);
    let mut v = names(&h.json("graph --changed"));
    v.sort();
    assert_eq!(v, ["testkit", "ui", "utils", "web"]);
    let out = h.bit("graph --changed");
    assert!(
        row(&out, "ui").contains('●') && !row(&out, "web").contains('●'),
        "{out}"
    );
    assert!(!out.contains("api"), "{out}");
}

/// Every file under `dir` but git's index, with its bytes: what a read-only command leaves as it was.
fn contents(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if p.is_dir() {
                stack.push(p);
            } else if rel != ".git/index" {
                out.push((rel, std::fs::read(&p).unwrap_or_default()));
            }
        }
    }
    out.sort();
    out
}

/// `bitx graph` writes nothing - every view and format - even where status would write: a bit.lock behind the
/// scope (the units tagged, then bit.lock back at its untagged state, as after checking out an older commit) is one
/// status syncs and rewrites.
#[test]
fn graph_writes_nothing() {
    let h = workspace();
    let lock = h.ws.join("bit.lock");
    let untagged = std::fs::read(&lock).ok();
    h.bit("tag --ignore-issues \"*\" -m first");
    match &untagged {
        Some(b) => std::fs::write(&lock, b).unwrap(),
        None => std::fs::remove_file(&lock).unwrap(),
    }
    let before = contents(&h.ws);
    for line in [
        "graph",
        "graph --json",
        "graph --mermaid",
        "graph --dot",
        "graph ui",
        "graph u* --depth 1",
        "graph --changed",
        "graph --cycles",
        "graph --include-dependencies",
    ] {
        h.bit(line);
        let after = contents(&h.ws);
        let changed: Vec<&String> = after
            .iter()
            .filter(|f| !before.contains(f))
            .map(|(p, _)| p)
            .chain(before.iter().filter(|f| !after.contains(f)).map(|(p, _)| p))
            .collect();
        assert!(changed.is_empty(), "bitx {line} wrote {changed:?}");
    }
    // the case is one status writes in
    h.bit("status");
    assert_ne!(
        std::fs::read(&lock).ok(),
        untagged,
        "status was expected to sync bit.lock"
    );
}

/// A stand-in for bit.cloud's API: every request answered with `listScopes` = `scopes` (as clone.rs's).
fn org_api(scopes: &[&str]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let body = json!({ "data": { "listScopes": scopes.iter().map(|s| json!({ "id": s })).collect::<Vec<_>>() } }).to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut req = vec![0; len];
            let _ = reader.read_exact(&mut req);
            let mut s = stream;
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    url
}

/// Every file under `dir`, with its size: what a read-only command must leave as it was.
fn files(dir: &std::path::Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((
                    p.strip_prefix(dir).unwrap().display().to_string(),
                    e.metadata().map(|m| m.len()).unwrap_or(0),
                ));
            }
        }
    }
    out.sort();
    out
}

/// `my-org.beta` with b1; `my-org.alpha` with a1 → a2 and a1 → beta's b1, exported from a second workspace (ws2).
fn two_scopes() -> (Helper, Helper) {
    let h = Helper::with_remote("my-org.beta");
    h.write("b1/index.js", "module.exports = () => 'b1';\n");
    h.bit("add b1 -i b1");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    h.remote("my-org.alpha");
    let a = h.another_workspace("ws2", "my-org.alpha");
    a.bit("import my-org.beta/b1 -x");
    a.write("a2/index.js", "module.exports = () => 'a2';\n");
    a.write("a1/index.js", "const a2 = require('@my-org/alpha.a2');\nconst b1 = require('@my-org/beta.b1');\nmodule.exports = () => a2() + b1();\n");
    a.bit("add a1 -i a1");
    a.bit("add a2 -i a2");
    a.bit("link");
    a.bit("snap --ignore-issues *");
    a.bit("export");
    (h, a)
}

/// `bitx graph <org.scope>`: the scope's components at their heads and the dependencies between them, the other
/// scopes they use summed up; read only - the workspace, its scope and the remote scopes are left as they were.
#[test]
fn a_remote_scope() {
    let (h, a) = two_scopes();
    let before = (
        files(&a.ws),
        files(&h.root.join("my-org.alpha")),
        files(&h.root.join("my-org.beta")),
    );
    let out = a.bit("graph my-org.alpha");
    assert_eq!(
        out.lines().next().unwrap().trim(),
        "my-org.alpha · 2 components · 1 dependency",
        "{out}"
    );
    assert!(
        row(&out, "a1").contains("→ a2") && row(&out, "a2").contains("used by a1"),
        "{out}"
    );
    assert!(
        out.contains("uses 1 other scope: my-org.beta (1 component)"),
        "{out}"
    );
    let v = a.json("graph my-org.alpha");
    assert_eq!(
        v["nodes"],
        json!(["my-org.alpha/a1", "my-org.alpha/a2"]),
        "{v}"
    );
    assert_eq!(
        v["edges"][0]["id"], "my-org.alpha/a1->my-org.alpha/a2",
        "{v}"
    );
    assert_eq!(
        v["outsideScopes"],
        json!([{ "scope": "my-org.beta", "dependents": ["my-org.alpha/a1"] }]),
        "{v}"
    );
    let all = a.json("graph my-org.alpha --include-dependencies");
    assert_eq!(all["nodes"].as_array().unwrap().len(), 3, "{all}");
    assert!(a.bit("graph my-org.alpha --mermaid").contains("n0 --> n1"));
    assert_eq!(
        before,
        (
            files(&a.ws),
            files(&h.root.join("my-org.alpha")),
            files(&h.root.join("my-org.beta"))
        ),
        "graph wrote something"
    );
    // the workspace's own options don't apply
    assert!(!a.run("graph my-org.alpha --changed").ok);
}

/// `bitx graph <org>`: the org's scopes (bit.cloud lists them) and which uses which.
#[test]
fn an_org() {
    let (h, a) = two_scopes();
    let api = org_api(&["my-org.alpha", "my-org.beta"]);
    a.bit(&format!("config set symphony_url {api}"));
    let before = (
        files(&a.ws),
        files(&h.root.join("my-org.alpha")),
        files(&h.root.join("my-org.beta")),
    );
    let out = a.bit("graph my-org");
    assert_eq!(
        out.lines().next().unwrap().trim(),
        "my-org · 2 scopes · 1 dependency",
        "{out}"
    );
    assert!(
        row(&out, "alpha").contains("2 components") && row(&out, "alpha").contains("→ beta"),
        "{out}"
    );
    assert!(
        row(&out, "beta").contains("1 component") && row(&out, "beta").contains("used by alpha"),
        "{out}"
    );
    let v = a.json("graph my-org");
    assert_eq!(v["nodes"], json!(["my-org.alpha", "my-org.beta"]), "{v}");
    assert_eq!(v["edges"][0]["id"], "my-org.alpha->my-org.beta", "{v}");
    assert_eq!(v["failed"], json!([]), "{v}");
    assert_eq!(
        before,
        (
            files(&a.ws),
            files(&h.root.join("my-org.alpha")),
            files(&h.root.join("my-org.beta"))
        ),
        "graph wrote something"
    );
}
