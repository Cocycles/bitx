//! The command name bitx was run as - `bitx`, or `bit` where it stands in for the classic CLI (`bitx link --as bit`,
//! a binary installed as `bit`, any link or copy named `bit`) - which every command the output tells a person to
//! run is spelled with: `bit tag` when run as `bit`, `bitx tag` when run as `bitx`. The name is the only
//! difference: behavior, files written and machine-readable output (`--json`, generated CI files, PR comments)
//! are the same either way, and the product itself is still called bitx ("bitx doesn't have X yet", `--version`).
//!
//! In a format string, `{BIT}` is the name (`bail!("run `{BIT} install`")`, with `use bit_core::program::BIT`);
//! a plain `&'static str` takes it through `cmds!("{BIT} install")`.

use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

/// The product's name, and the program name unless it was run as `bit`.
pub const PRODUCT: &str = "bitx";

/// Set by what runs bitx on a user's behalf where argv[0] can't carry the name: the Windows `bit.cmd` that
/// `bitx link --as bit` writes (it runs `bitx.exe` or npm's `bitx.cmd`), npm's launcher (it spawns the platform
/// package's `bitx` binary), and bitx running itself. Read once at startup and cleared, so what bitx runs
/// (scripts, git, a `bitx` a script calls) doesn't inherit it.
pub const INVOKED_AS_ENV: &str = "BITX_INVOKED_AS";

static NAME: OnceLock<&'static str> = OnceLock::new();

/// The command name: `bit` or `bitx`. Always `bitx` with `--json` (`-j`): machine-readable output, and the messages
/// and hints it embeds, read the same whichever name ran it.
pub fn name() -> &'static str {
    NAME.get_or_init(|| {
        if std::env::args_os()
            .skip(1)
            .any(|a| a == "--json" || a == "-j")
        {
            return PRODUCT;
        }
        resolve(
            std::env::var_os(INVOKED_AS_ENV).as_deref(),
            std::env::args_os().next().as_deref(),
        )
    })
}

/// The name, for the Node.js scripts bitx runs (an app's runner, the build pipeline): their messages name commands
/// too. Not read by bitx itself, so a `bitx` that one of them (or a script) runs still goes by its own name.
pub const COMMAND_NAME_ENV: &str = "BITX_COMMAND_NAME";

/// At startup, before any thread: resolves the name, clears `BITX_INVOKED_AS` from the environment and sets
/// `BITX_COMMAND_NAME` for the scripts bitx runs.
pub fn init() -> &'static str {
    let n = name();
    std::env::remove_var(INVOKED_AS_ENV);
    std::env::set_var(COMMAND_NAME_ENV, n);
    n
}

/// Whether bitx runs as `bit`.
pub fn is_bit() -> bool {
    name() == "bit"
}

/// A child process that is bitx itself (`current_exe()`, whose file name may be neither): it keeps the name.
pub fn pass_to(cmd: &mut std::process::Command) {
    cmd.env(INVOKED_AS_ENV, name());
}

/// `BITX_INVOKED_AS` when it names `bit` or `bitx`, else argv[0]'s file name (without `.exe`) when it's one of
/// them; anything else is `bitx`.
pub fn resolve(env: Option<&OsStr>, argv0: Option<&OsStr>) -> &'static str {
    fn known(s: &str) -> Option<&'static str> {
        match s {
            "bit" => Some("bit"),
            "bitx" => Some("bitx"),
            _ => None,
        }
    }
    if let Some(n) = env.and_then(OsStr::to_str).and_then(known) {
        return n;
    }
    argv0
        .and_then(|a| {
            let s = a.to_str()?;
            // a Windows path's last part on every platform (argv[0] is `C:\…\bit.exe` there)
            let file = Path::new(s).file_name()?.to_str()?;
            let file = file.rsplit('\\').next().unwrap_or(file);
            let stem = match file
                .len()
                .checked_sub(4)
                .filter(|&i| file.is_char_boundary(i))
            {
                Some(i) if file[i..].eq_ignore_ascii_case(".exe") => &file[..i],
                _ => file,
            };
            known(stem)
        })
        .unwrap_or(PRODUCT)
}

/// The command name in a format string: `format!("{BIT} tag")`.
pub struct Bit;

pub const BIT: Bit = Bit;

impl fmt::Display for Bit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(name())
    }
}

/// A `&'static str` with the command name in it: `cmds!("{BIT} snap · {BIT} tag")` (a format string whose only
/// argument is `BIT`; formatted once per call site).
#[macro_export]
macro_rules! cmds {
    ($s:literal) => {{
        static S: ::std::sync::OnceLock<::std::string::String> = ::std::sync::OnceLock::new();
        S.get_or_init(|| ::std::format!($s, BIT = $crate::program::name()))
            .as_str()
    }};
}

/// Command references in text written for `bitx` (`bitx tag`, `bitx --help`, `bitx <command>`) spelled with the
/// name it runs as; `commands` are the words that are commands (`tag`, `lane`, …). Product mentions (`bitx doesn't
/// …`, `bitx's`), paths and package names (`~/.bitx`, `@cocycles/bitx`) are left as they are.
pub fn command_refs<'a>(
    text: &'a str,
    commands: &dyn Fn(&str) -> bool,
) -> std::borrow::Cow<'a, str> {
    if !is_bit() || !text.contains("bitx ") {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(rewrite_refs(text, name(), commands))
}

/// `command_refs` with the name given (testable without the process's name).
pub fn rewrite_refs(text: &str, name: &str, commands: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("bitx ") {
        let before = rest[..i]
            .chars()
            .next_back()
            .or_else(|| out.chars().next_back());
        let boundary = before.is_none_or(|c| {
            !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@' | '\\'))
        });
        let after = &rest[i + 5..];
        let word: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let is_ref = after.starts_with('-')
            || after.starts_with('<')
            || (!word.is_empty()
                && commands(&word)
                && !after[word.len()..].starts_with("'s")
                && (word != "ci" || ci_step(&after[2..])));
        out.push_str(&rest[..i]);
        out.push_str(if boundary && is_ref { name } else { PRODUCT });
        out.push(' ');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `bitx ci` names a command when a step follows (`bitx ci init`, `bitx ci pr|merge|run`); alone it's the product's CI
/// (`the bitx ci block`, `migrate to bitx ci`).
fn ci_step(rest: &str) -> bool {
    let rest = rest.strip_prefix(' ').unwrap_or("");
    let step: String = rest
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || *c == '|' || *c == '-')
        .collect();
    step.starts_with('-')
        || rest.starts_with('<')
        || ["init", "run", "pr", "merge", "verify"]
            .iter()
            .any(|s| step == *s || step.starts_with(&format!("{s}|")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(env: Option<&str>, argv0: Option<&str>) -> &'static str {
        resolve(env.map(OsStr::new), argv0.map(OsStr::new))
    }

    #[test]
    fn the_name_is_argv0s_file_name_when_it_is_bit_or_bitx() {
        assert_eq!(r(None, Some("/usr/local/bin/bit")), "bit");
        assert_eq!(r(None, Some("bitx")), "bitx");
        assert_eq!(r(None, Some("bit")), "bit");
        assert_eq!(
            r(None, Some(r"C:\Users\me\AppData\Roaming\npm\bit.exe")),
            "bit"
        );
        assert_eq!(r(None, Some(r"C:\tools\bitx.EXE")), "bitx");
        assert_eq!(r(None, Some("./target/release/bit.exe")), "bit");
    }

    #[test]
    fn any_other_name_is_bitx() {
        assert_eq!(r(None, Some("/opt/bin/bit-dev")), "bitx");
        assert_eq!(r(None, Some("bit_cli-0a1b2c3d")), "bitx");
        assert_eq!(r(None, Some("node")), "bitx");
        assert_eq!(r(None, Some("")), "bitx");
        assert_eq!(r(None, None), "bitx");
    }

    #[test]
    fn the_environment_names_it_where_argv0_cannot() {
        assert_eq!(
            r(
                Some("bit"),
                Some(r"C:\npm\node_modules\@cocycles\bitx-win32-x64\bin\bitx.exe")
            ),
            "bit"
        );
        assert_eq!(r(Some("bitx"), Some("/usr/local/bin/bit")), "bitx");
        // only the two names: anything else is ignored
        assert_eq!(r(Some("rm -rf"), Some("/usr/local/bin/bit")), "bit");
        assert_eq!(r(Some(""), Some("bitx")), "bitx");
        assert_eq!(r(Some("git"), None), "bitx");
    }

    #[test]
    fn command_references_take_the_name_product_mentions_do_not() {
        let cmds = |w: &str| matches!(w, "tag" | "install" | "start" | "lane" | "help" | "ci");
        let t = "bitx doesn't have it yet: bitx tag --minor, then `bitx install`. bitx's runtime in ~/.bitx (@cocycles/bitx install) · bitx --help · bitx <command> · bitx starts · not in bitx yet · the bitx ci block · bitx ci init · bitx ci pr|merge|run · the bitx install's";
        assert_eq!(
            rewrite_refs(t, "bit", &cmds),
            "bitx doesn't have it yet: bit tag --minor, then `bit install`. bitx's runtime in ~/.bitx (@cocycles/bitx install) · bit --help · bit <command> · bitx starts · not in bitx yet · the bitx ci block · bit ci init · bit ci pr|merge|run · the bitx install's"
        );
        assert_eq!(rewrite_refs(t, "bitx", &cmds), t);
    }

    #[test]
    fn the_name_formats_and_pads() {
        assert_eq!(format!("{BIT} tag"), format!("{} tag", name()));
        assert_eq!(cmds!("{BIT} snap"), format!("{} snap", name()));
    }
}
