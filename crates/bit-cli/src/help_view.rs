//! The top-level help. `bitx` / `bitx --help` / `bitx help`: the one flow that fits where it runs - in a Bit
//! workspace (its lane and mode), in a repository with packages that isn't one yet, or neither. `bitx help --all`:
//! every command, grouped by workflow (clap can't group subcommands under headings, so the page is rendered here
//! from clap's own command list). A command's help (`bitx help <command>`, `bitx <command> --help`) stays clap's.

use std::ffi::OsString;
use std::path::Path;

#[cfg(test)]
use clap::CommandFactory;

/// The workflow groups, in order: every visible command is in exactly one (a unit test keeps it so).
const GROUPS: &[(&str, &[&str])] = &[
    (
        "Start",
        &[
            "init", "new", "install", "status", "list", "show", "search", "login",
        ],
    ),
    (
        "Develop",
        &[
            "create",
            "templates",
            "fork",
            "add",
            "move",
            "rename",
            "remove",
            "compile",
            "build",
            "test",
            "lint",
            "format",
            "check-types",
            "validate",
            "start",
            "run",
            "app",
            "watch",
            "script",
        ],
    ),
    (
        "Version & release",
        &[
            "snap",
            "tag",
            "export",
            "api",
            "impact",
            "diff",
            "log",
            "blame",
            "log-file",
            "checkout",
            "reset",
            "revert",
            "stash",
            "import",
            "deprecate",
            "undeprecate",
            "internalize",
            "delete",
            "recover",
            "artifacts",
            "pack",
        ],
    ),
    ("Lanes & merge", &["lane", "switch", "merge"]),
    (
        "Dependencies & envs",
        &[
            "deps",
            "env",
            "aspect",
            "update",
            "uninstall",
            "link",
            "set-peer",
            "unset-peer",
            "why",
            "audit",
            "dependents",
            "graph",
            "get-deps",
            "insights",
            "use",
            "eject",
        ],
    ),
    ("CI", &["ci", "ripple", "sign"]),
    (
        "Workspace & config",
        &[
            "config",
            "scope",
            "ws-config",
            "eject-conf",
            "globals",
            "store",
            "clear-cache",
            "doctor",
            "mcp",
            "whoami",
            "logout",
            "version",
            "upgrade",
        ],
    ),
    (
        ADVANCED,
        &[
            "cat",
            "cat-object",
            "cat-component",
            "cat-version-history",
            "cat-lane",
            "verify-scope",
            "pattern",
            "refactor",
            "run-action",
            "debug-load",
            "debug-deps",
            "debug-component",
        ],
    ),
];

/// Shown only with `--all`.
const ADVANCED: &str = "Advanced & debug";

/// The top-level help asked for: `None` when the arguments are anything else (clap takes them).
#[derive(Debug, PartialEq)]
pub struct Request {
    /// the debug group too (`--all`)
    pub all: bool,
    /// no arguments at all: printed to stderr with clap's exit code for a missing command
    pub bare: bool,
}

pub fn request(args: &[OsString]) -> Option<Request> {
    if args.is_empty() {
        return Some(Request {
            all: false,
            bare: true,
        });
    }
    let mut asked = false;
    let mut all = false;
    for (i, a) in args.iter().enumerate() {
        match a.to_str()? {
            "-h" | "--help" => asked = true,
            // `bitx help` (not `bitx help <command>`, which is clap's)
            "help" if i == 0 => asked = true,
            "--all" => all = true,
            _ => return None,
        }
    }
    asked.then_some(Request { all, bare: false })
}

/// Where the help runs, which picks the flow the page shows (found cheaply: no network, no workspace loading).
pub enum Here {
    /// in a Bit workspace
    Workspace(bit_core::workspace::Peek, Ci),
    /// in a repository that isn't a Bit workspace but declares packages (what `bitx init` would discover)
    Repo {
        packages: usize,
        /// its root manifest: package.json, Cargo.toml or pyproject.toml
        manifest: &'static str,
        ci: Ci,
    },
    /// neither
    Nothing,
}

impl Here {
    pub fn detect(cwd: &Path) -> Self {
        if let Some(ws) = bit_core::workspace::Workspace::peek(cwd) {
            let ci = Ci::detect(&ws.root);
            return Here::Workspace(ws, ci);
        }
        match bit_core::workspace::Workspace::unmanaged_root(cwd) {
            Some(root) => Here::Repo {
                packages: bit_core::workspace::manifest::discover(&root, None)
                    .map(|d| d.len())
                    .unwrap_or(0),
                manifest: bit_core::toolchain::root_manifest(&root),
                ci: Ci::detect(&root),
            },
            None => Here::Nothing,
        }
    }
}

/// The CI already set up, from the known CI files at the workspace's (or repository's) root and its git top - read,
/// no network: what the CI row offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ci {
    /// no CI file
    None,
    /// CI files without Bit steps
    Other,
    /// the classic Bit CI: `bit ci pr|merge|verify`, bit-tasks actions, `bvm install`
    Legacy,
    /// bitx's (`bitx ci …` steps, or the block `bitx ci init` writes): nothing to offer
    Bitx,
    /// no git repository (no `.git` - a directory, or a worktree's file - from the root up): lanes are the branches,
    /// and there's no CI or pull request to offer
    NoGit,
}

/// The CI files `Ci::detect` reads, from a root.
const CI_FILES: &[&str] = &[
    ".gitlab-ci.yml",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    ".circleci/config.yml",
    "Jenkinsfile",
    ".buildkite/pipeline.yml",
];

impl Ci {
    pub fn detect(root: &Path) -> Self {
        let Some(top) = root.ancestors().find(|d| d.join(".git").exists()) else {
            return Ci::NoGit;
        };
        let mut dirs = vec![root.to_path_buf()];
        if top != root {
            dirs.push(top.to_path_buf());
        }
        let mut texts: Vec<String> = Vec::new();
        for d in &dirs {
            let workflows = std::fs::read_dir(d.join(".github/workflows"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"));
            for p in workflows.chain(CI_FILES.iter().map(|f| d.join(f))) {
                if let Ok(t) = std::fs::read_to_string(&p) {
                    texts.push(t);
                }
            }
        }
        Self::of(&texts)
    }

    fn of(texts: &[String]) -> Self {
        if texts.is_empty() {
            return Ci::None;
        }
        // `bit ci <step>` as a word (not `bitx ci`, not `rabbit ci`)
        let step = |t: &str, tool: &str, steps: &[&str]| {
            t.match_indices(&format!("{tool} ci ")).any(|(i, m)| {
                let word = i == 0
                    || !t[..i].ends_with(|c: char| {
                        c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '/' || c == '.'
                    });
                word && steps.iter().any(|s| t[i + m.len()..].starts_with(s))
            })
        };
        if texts.iter().any(|t| {
            t.contains("# >>> bitx ci") || step(t, "bitx", &["pr", "merge", "verify", "run"])
        }) {
            return Ci::Bitx;
        }
        if texts.iter().any(|t| {
            step(t, "bit", &["pr", "merge", "verify"])
                || t.contains("bit-tasks/")
                || t.contains("bvm install")
        }) {
            return Ci::Legacy;
        }
        Ci::Other
    }

    /// The CI row (`None`: none), its note after `init` in a repository that isn't a workspace yet.
    fn row(self, name: &str, after_init: bool) -> Option<(&'static str, Vec<Cell>)> {
        let (cmd, note) = match self {
            Ci::Bitx | Ci::NoGit => return None,
            Ci::None => ("ci init", "checks every pull request"),
            Ci::Other => ("ci init", "adds checks to your existing pipeline"),
            Ci::Legacy => ("ci init --migrate", "move your Bit CI to bitx"),
        };
        // (ci init needs the workspace: the CI it writes runs `bitx ci run`)
        let note = if after_init {
            format!("{note} (after {name} init)")
        } else {
            note.to_string()
        };
        Some((
            "CI",
            vec![Cell::Cmd(format!("{name} {cmd}")), Cell::Note(note)],
        ))
    }
}

pub fn print(req: &Request, name: &str) {
    let st = crate::pretty::Style::detect();
    let page = if req.all {
        render_all(name, &st)
    } else {
        let here = std::env::current_dir()
            .ok()
            .map(|d| Here::detect(&d))
            .unwrap_or(Here::Nothing);
        render(name, &here, &st)
    };
    if req.bare {
        eprint!("{page}");
        bit_core::diag::exit(2);
    }
    print!("{page}");
}

/// A cell of a flow row: a command to run, or a note.
enum Cell {
    Cmd(String),
    Note(String),
}

/// The default page: the title, where this is, and the one flow that fits here.
fn render(name: &str, here: &Here, st: &crate::pretty::Style) -> String {
    let cmd = |c: &str| Cell::Cmd(format!("{name} {c}"));
    let note = |s: &str| Cell::Note(s.to_string());
    let mut out = format!("{}\n", title(st));
    // outside a workspace, what bitx is for
    if !matches!(here, Here::Workspace(..)) {
        out += "Understand and manage your software: every app, service and library, how they connect, and what each change breaks.\n";
    }
    out += "\n";
    let rows: Vec<(&str, Vec<Cell>)> = match here {
        Here::Workspace(ws, ci) => {
            let ws_name = ws
                .root
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let mut head = st.bold(&ws_name);
            if let Some(lane) = &ws.lane {
                head += &format!(" · lane {}", st.cyan(lane));
            }
            if ws.manifest_mode {
                head += " · manifest mode";
            }
            out += &format!("{head}\n");
            if ws.manifest_mode {
                out += "New packages in the workspace are picked up automatically.\n";
            }
            out += "\n";
            let on_lane = ws.lane.is_some();
            // validate's steps one by one; without the repeated name when that would pass ~100 columns (the
            // label and first columns take ~36)
            let steps = ["lint", "check-types", "test", "build"]
                .map(|c| format!("{name} {c}"))
                .join(" · ");
            let steps = if steps.chars().count() + 36 > 100 {
                "lint · check-types · test · build".to_string()
            } else {
                steps
            };
            // shipping never defaults to tagging straight to main: on main, a change starts on a lane (or, with
            // bitx's CI, on a git branch whose pull request CI snaps to a lane and tags on merge)
            let bitx_ci = *ci == Ci::Bitx;
            let mut rows: Vec<(&str, Vec<Cell>)> = vec![
                ("Get going", vec![cmd("install"), cmd("start")]),
                (
                    "Run an app",
                    vec![cmd("run <app>"), Cell::Cmd(format!("({name} app list)"))],
                ),
                (
                    "Check changes",
                    vec![
                        cmd("status"),
                        cmd("impact"),
                        note("what changed and what it breaks"),
                    ],
                ),
                ("Check it works", vec![cmd("validate"), Cell::Cmd(steps)]),
            ];
            if on_lane {
                rows.push(("Ship", vec![cmd("snap"), cmd("export")]));
                if bitx_ci {
                    rows.push((
                        "When ready",
                        vec![
                            Cell::Cmd("open a pull request".into()),
                            note("CI merges and tags"),
                        ],
                    ));
                }
                rows.push(("Stay in sync", vec![cmd("lane merge main")]));
            } else if bitx_ci {
                rows.push((
                    "Start a change",
                    vec![Cell::Cmd("git checkout -b <branch>".into())],
                ));
                rows.push((
                    "Ship",
                    vec![
                        Cell::Cmd("push and open a pull request".into()),
                        note("CI snaps it to a lane; merging tags it"),
                    ],
                ));
                rows.push(("Stay in sync", vec![cmd("checkout head")]));
            } else if ws.manifest_mode {
                let manifest = bit_core::toolchain::root_manifest(&ws.root);
                rows.push((
                    "Ship",
                    vec![
                        cmd("tag"),
                        cmd("export"),
                        Cell::Cmd(format!("(versions written to your {manifest})")),
                    ],
                ));
                rows.push(("Stay in sync", vec![cmd("checkout head")]));
            } else {
                rows.push(("Start a change", vec![cmd("lane create <name>")]));
                rows.push((
                    "Ship",
                    vec![
                        cmd("snap"),
                        cmd("export"),
                        Cell::Cmd(format!("(or straight to main: {name} tag  {name} export)")),
                    ],
                ));
                rows.push(("Stay in sync", vec![cmd("checkout head")]));
            }
            rows.into_iter().chain(ci.row(name, false)).collect()
        }
        Here::Repo {
            packages,
            manifest,
            ci,
        } => {
            let found = match packages {
                0 => String::new(),
                1 => format!(" {} found 1 package.", bit_core::program::PRODUCT),
                n => format!(" {} found {n} packages.", bit_core::program::PRODUCT),
            };
            out += &format!("This repo isn't a Bit workspace yet.{found}\n\n");
            vec![
                (
                    "See what your changes break",
                    vec![cmd("impact"), note("(no setup needed)")],
                ),
                (
                    "Make it a Bit workspace",
                    vec![cmd("init"), note(&format!("keeps your {manifest}"))],
                ),
            ]
            .into_iter()
            .chain(ci.row(name, true))
            .collect()
        }
        Here::Nothing => {
            out += "No workspace here.\n\n";
            vec![
                (
                    "Start a workspace",
                    vec![cmd("init"), note("(here, in this folder)")],
                ),
                (
                    "Start from a template",
                    vec![cmd("new"), Cell::Cmd(format!("({name} templates)"))],
                ),
                (
                    "Clone from bit.cloud",
                    vec![cmd("clone <workspace | component | scope | org>")],
                ),
                ("", vec![cmd("clone --lane <org.scope/lane>")]),
            ]
        }
    };
    out += &table(&rows, st);
    out += &format!("\n{}\n", footer(name, st));
    out
}

/// The rows as columns: each column as wide as its widest cell that isn't the last of its row (a trailing note
/// doesn't push the others apart).
fn table(rows: &[(&str, Vec<Cell>)], st: &crate::pretty::Style) -> String {
    let text = |c: &Cell| match c {
        Cell::Cmd(s) => s.clone(),
        Cell::Note(s) => s.clone(),
    };
    let label_w = rows
        .iter()
        .map(|(l, _)| l.chars().count())
        .max()
        .unwrap_or(0)
        + 3;
    let cols = rows.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cols)
        .map(|i| {
            rows.iter()
                .filter(|(_, c)| i + 1 < c.len())
                .map(|(_, c)| text(&c[i]).chars().count())
                .max()
                .unwrap_or(0)
                + 3
        })
        .collect();
    let mut out = String::new();
    for (label, cells) in rows {
        let mut line = format!("  {label}{}", " ".repeat(label_w - label.chars().count()));
        for (i, c) in cells.iter().enumerate() {
            let t = text(c);
            line += &match c {
                Cell::Cmd(_) => st.bold(&t),
                Cell::Note(_) => st.dim(&t),
            };
            if i + 1 < cells.len() {
                line += &" ".repeat(widths[i].saturating_sub(t.chars().count()));
            }
        }
        out += &format!("{line}\n");
    }
    out
}

/// The product's name, whichever name it runs as.
fn title(st: &crate::pretty::Style) -> String {
    format!(
        "{}: software is a graph. Build it that way.",
        st.bold(bit_core::program::PRODUCT)
    )
}

fn footer(name: &str, st: &crate::pretty::Style) -> String {
    st.dim(&format!(
        "{name} <command> --help · {name} help --all for every command"
    ))
}

/// `help --all`: every command, grouped by workflow.
fn render_all(name: &str, st: &crate::pretty::Style) -> String {
    let heading = |s: &str| st.paint("1;4", s);
    let mut out = format!(
        "{}\n\n{} {name} <COMMAND> [OPTIONS]\n",
        title(st),
        heading("Usage:")
    );
    let groups = grouped();
    let width = groups
        .iter()
        .flat_map(|(_, cmds)| cmds)
        .map(|c| c.0.len())
        .max()
        .unwrap_or(0)
        + 2;
    for (group, cmds) in &groups {
        out += &format!("\n{}\n", heading(&format!("{group}:")));
        for (cmd, about) in cmds {
            let pad = " ".repeat(width - cmd.len());
            out += &format!("  {}{pad}{about}\n", st.bold(cmd));
        }
    }
    out += &format!(
        "\n{}\n  {}      Print help\n  {}   Print version\n\n",
        heading("Options:"),
        st.bold("-h, --help"),
        st.bold("-V, --version")
    );
    out += &format!("{}\n", st.dim(&format!("{name} <command> --help for a command's options · {name} --help for the flow that fits here")));
    out
}

/// Every visible command with its one-line description (visible aliases appended, as clap shows them), in
/// [`GROUPS`]' order; a command no group names goes under "Other" (before the advanced ones).
fn grouped() -> Vec<(&'static str, Vec<(String, String)>)> {
    let cli = crate::commands::command();
    let line = |c: &clap::Command| {
        let about = c.get_about().map(|a| a.to_string()).unwrap_or_default();
        let aliases: Vec<&str> = c.get_visible_aliases().collect();
        let about = if aliases.is_empty() {
            about
        } else {
            format!("{about} [alias: {}]", aliases.join(", "))
        };
        (c.get_name().to_string(), about)
    };
    let visible: Vec<&clap::Command> = cli
        .get_subcommands()
        .filter(|c| !c.is_hide_set() && c.get_name() != "help")
        .collect();
    let mut out: Vec<(&'static str, Vec<(String, String)>)> = GROUPS
        .iter()
        .map(|(g, names)| {
            (
                *g,
                names
                    .iter()
                    .filter_map(|n| visible.iter().find(|c| c.get_name() == *n))
                    .map(|c| line(c))
                    .collect(),
            )
        })
        .collect();
    let other: Vec<_> = visible
        .iter()
        .filter(|c| {
            !GROUPS
                .iter()
                .any(|(_, names)| names.contains(&c.get_name()))
        })
        .map(|c| line(c))
        .collect();
    if !other.is_empty() {
        let at = out.len() - 1;
        out.insert(at, ("Other", other));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// clap's full command tree is deep: building it overflows a test thread's default 2 MB stack in debug builds
    fn on_big_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e));
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn every_visible_command_is_in_exactly_one_group() {
        on_big_stack(|| {
            let cli = crate::commands::Cli::command();
            for c in cli
                .get_subcommands()
                .filter(|c| !c.is_hide_set() && c.get_name() != "help")
            {
                let n = GROUPS
                    .iter()
                    .filter(|(_, names)| names.contains(&c.get_name()))
                    .count();
                assert_eq!(
                    n,
                    1,
                    "`{}` is in {n} help groups (GROUPS in help_view.rs)",
                    c.get_name()
                );
            }
            for (g, names) in GROUPS {
                for n in *names {
                    assert!(
                        cli.find_subcommand(n).is_some_and(|c| !c.is_hide_set()),
                        "help group {g} names `{n}`, not a visible command"
                    );
                }
            }
        });
    }

    #[test]
    fn one_line_descriptions_stay_short() {
        on_big_stack(|| {
            for c in crate::commands::Cli::command()
                .get_subcommands()
                .filter(|c| !c.is_hide_set())
            {
                let about = c.get_about().map(|a| a.to_string()).unwrap_or_default();
                assert!(!about.is_empty(), "`{}` has no description", c.get_name());
                assert!(about.chars().count() <= 90, "`{}`'s description is {} chars (keep the first line ≤ 90, details after a blank `///` line): {about}", c.get_name(), about.chars().count());
            }
        });
    }

    #[test]
    fn top_level_help_requests() {
        assert_eq!(
            request(&os(&[])),
            Some(Request {
                all: false,
                bare: true
            })
        );
        assert_eq!(
            request(&os(&["--help"])),
            Some(Request {
                all: false,
                bare: false
            })
        );
        assert_eq!(
            request(&os(&["-h"])),
            Some(Request {
                all: false,
                bare: false
            })
        );
        assert_eq!(
            request(&os(&["help"])),
            Some(Request {
                all: false,
                bare: false
            })
        );
        assert_eq!(
            request(&os(&["help", "--all"])),
            Some(Request {
                all: true,
                bare: false
            })
        );
        assert_eq!(
            request(&os(&["--help", "--all"])),
            Some(Request {
                all: true,
                bare: false
            })
        );
        assert_eq!(request(&os(&["help", "status"])), None);
        assert_eq!(request(&os(&["status", "--help"])), None);
        assert_eq!(request(&os(&["--all"])), None);
        assert_eq!(request(&os(&["status"])), None);
    }

    #[test]
    fn debug_group_only_with_all() {
        on_big_stack(|| {
            let st = crate::pretty::Style {
                color: false,
                width: 100,
            };
            let short = render("bitx", &Here::Nothing, &st);
            let all = render_all("bitx", &st);
            assert!(!short.contains("cat-object") && !short.contains("\nAdvanced & debug:\n"));
            assert!(all.contains("\nStart:\n") && all.contains("\nVersion & release:\n"));
            assert!(all.contains("\nAdvanced & debug:\n") && all.contains("cat-object"));
            assert!(
                short.contains("No workspace here.")
                    && short.contains("bitx help --all for every command")
            );
            assert!(short.starts_with("bitx: software is a graph. Build it that way.\nUnderstand and manage your software: every app, service and library, how they connect, and what each change breaks.\n\n"), "{short}");
        });
    }

    #[test]
    fn ship_follows_lane_mode_and_ci() {
        let st = crate::pretty::Style {
            color: false,
            width: 100,
        };
        let ws = |lane: Option<&str>, manifest_mode, ci| {
            render(
                "bit",
                &Here::Workspace(
                    bit_core::workspace::Peek {
                        root: "/x/app".into(),
                        manifest_mode,
                        lane: lane.map(String::from),
                    },
                    ci,
                ),
                &st,
            )
        };
        // a lane, no bitx CI
        let lane = ws(Some("org.s/dev"), false, Ci::None);
        assert!(
            lane.contains("app · lane org.s/dev\n")
                && lane.contains("bit snap")
                && lane.contains("bit lane merge main")
                && !lane.contains("bit tag")
                && !lane.contains("When ready"),
            "{lane}"
        );
        // a lane, bitx CI
        let lane_ci = ws(Some("org.s/dev"), false, Ci::Bitx);
        assert!(
            lane_ci.contains("When ready")
                && lane_ci.contains("open a pull request")
                && lane_ci.contains("CI merges and tags")
                && !lane_ci.contains("\n  CI "),
            "{lane_ci}"
        );
        // main, no bitx CI: a lane first; tagging main only as the alternative
        let main = ws(None, false, Ci::None);
        assert!(
            main.contains("\napp\n")
                && main.contains("Start a change   bit lane create <name>")
                && main.contains("bit snap")
                && main.contains("(or straight to main: bit tag  bit export)"),
            "{main}"
        );
        // main, bitx CI: a git branch and a pull request
        let main_ci = ws(None, false, Ci::Bitx);
        assert!(
            main_ci.contains("git checkout -b <branch>")
                && main_ci.contains("push and open a pull request")
                && main_ci.contains("CI snaps it to a lane; merging tags it")
                && !main_ci.contains("bit snap")
                && !main_ci.contains("bit tag"),
            "{main_ci}"
        );
        // manifest mode: the root's own manifest named (a Cargo workspace's Cargo.toml; a root without one: package.json)
        let cargo_root =
            std::env::temp_dir().join(format!("bitx-help-cargo-{}", std::process::id()));
        std::fs::create_dir_all(&cargo_root).unwrap();
        std::fs::write(cargo_root.join("Cargo.toml"), "[workspace]\n").unwrap();
        let cargo = render(
            "bit",
            &Here::Workspace(
                bit_core::workspace::Peek {
                    root: cargo_root.clone(),
                    manifest_mode: true,
                    lane: None,
                },
                Ci::None,
            ),
            &st,
        );
        std::fs::remove_dir_all(&cargo_root).ok();
        assert!(
            cargo.contains("(versions written to your Cargo.toml)"),
            "{cargo}"
        );
        let manifest = ws(None, true, Ci::None);
        assert!(
            manifest.contains(
                "app · manifest mode\nNew packages in the workspace are picked up automatically."
            ) && manifest.contains("bit tag")
                && manifest.contains("(versions written to your package.json)")
                && !manifest.contains("bit snap"),
            "{manifest}"
        );
        assert!(ws(None, true, Ci::Bitx).contains("push and open a pull request"));
        assert!(
            manifest.contains("bit validate")
                && manifest.contains("bit lint · bit check-types · bit test · bit build"),
            "{manifest}"
        );
    }

    #[test]
    fn ci_row_follows_what_is_set_up() {
        let t = |s: &[&str]| Ci::of(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(t(&[]), Ci::None);
        assert_eq!(
            t(&["jobs:\n  test:\n    steps:\n      - run: npm test\n"]),
            Ci::Other
        );
        assert_eq!(t(&["      - run: bit ci pr --message x\n"]), Ci::Legacy);
        assert_eq!(t(&["      - uses: bit-tasks/init@v2\n"]), Ci::Legacy);
        assert_eq!(t(&["      - run: npx @teambit/bvm install\n"]), Ci::Legacy);
        assert_eq!(t(&["      - run: bitx ci run\n"]), Ci::Bitx);
        assert_eq!(
            t(&["  # >>> bitx ci (managed, template v1) sha1:abc\n"]),
            Ci::Bitx
        );
        assert_eq!(t(&["      - run: rabbit ci pr\n"]), Ci::Other);
        let st = crate::pretty::Style {
            color: false,
            width: 100,
        };
        let ws = |ci| {
            render(
                "bit",
                &Here::Workspace(
                    bit_core::workspace::Peek {
                        root: "/x/app".into(),
                        manifest_mode: false,
                        lane: None,
                    },
                    ci,
                ),
                &st,
            )
        };
        assert!(
            ws(Ci::None).contains("bit ci init")
                && ws(Ci::None).contains("checks every pull request")
        );
        assert!(ws(Ci::Other).contains("adds checks to your existing pipeline"));
        assert!(
            ws(Ci::Legacy).contains("bit ci init --migrate")
                && ws(Ci::Legacy).contains("move your Bit CI to bitx")
        );
        assert!(!ws(Ci::Bitx).contains("\n  CI "));
    }

    #[test]
    fn without_git_lanes_and_no_ci() {
        let st = crate::pretty::Style {
            color: false,
            width: 100,
        };
        let ws = |lane: Option<&str>| {
            render(
                "bit",
                &Here::Workspace(
                    bit_core::workspace::Peek {
                        root: "/x/app".into(),
                        manifest_mode: false,
                        lane: lane.map(String::from),
                    },
                    Ci::NoGit,
                ),
                &st,
            )
        };
        let main = ws(None);
        assert!(
            main.contains("bit lane create <name>")
                && main.contains("(or straight to main: bit tag  bit export)")
                && !main.contains("git checkout")
                && !main.contains("\n  CI "),
            "{main}"
        );
        assert!(
            !main.contains("git init") && !main.contains("pull request"),
            "{main}"
        );
        let lane = ws(Some("s/dev"));
        assert!(
            lane.contains("bit lane merge main") && !lane.contains("When ready"),
            "{lane}"
        );
    }
}
