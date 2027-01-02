use anyhow::Result;
use bit_core::program::BIT;

mod agents_view;
mod api_refresh;
mod background;
mod ci_cmds;
mod clone_cmds;
mod cap_cmd;
mod commands;
mod help_view;
mod install_method;
mod upgrade_cmd;
mod remote_cmds;
mod list_view;
mod app_view;
mod pretty;
mod units_view;
mod progress_view;
mod workspace_cmds;
mod show_view;
mod diff_view;
mod lane_view;
mod component_cmds;
mod account_cmds;
mod generator_cmds;
mod system_cmds;
mod update_view;
mod link_view;
mod link_as;
mod stash_view;
mod pkg_view;
mod switch_view;
mod export_view;
mod ripple_view;
mod info_view;
mod validate_view;
mod graph_view;
mod graph_render;
mod impact_markdown;
mod ide;
mod cloud_cmds;
mod apply_cmd;
mod doctor_view;
mod script_view;
mod debug_load_view;
mod sign_view;
mod worktree_cmd;
#[cfg(feature = "dev-tools")]
mod importer_cmds;

/// Ctrl-C: the default (end the process), except while an export's request runs (uploading, or bit.cloud
/// storing it) - a running export isn't cut off: the first press says so, a second one leaves (bit.cloud still
/// completes what it received; the next `bitx export` records it).
#[cfg(unix)]
extern "C" fn on_interrupt(_: libc::c_int) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if bit_core::export::IN_FLIGHT.load(Ordering::SeqCst) && !WARNED.swap(true, Ordering::SeqCst) {
        bit_core::diag::on_signal("Ctrl-C (the export goes on)");
        let msg: &[u8] = if bit_core::program::is_bit() {
            b"\n ! the export is running and continues - leaving now won't stop bit.cloud, and the next bit export records it. Ctrl-C again to leave anyway\n"
        } else {
            b"\n ! the export is running and continues - leaving now won't stop bit.cloud, and the next bitx export records it. Ctrl-C again to leave anyway\n"
        };
        // async-signal-safe: write(2) only
        unsafe {
            libc::write(2, msg.as_ptr() as *const libc::c_void, msg.len());
        }
        return;
    }
    // the dev servers got the same Ctrl-C: their exits aren't failures to report
    bit_core::children::SHUTTING_DOWN.store(true, std::sync::atomic::Ordering::SeqCst);
    // where it was, in the log
    bit_core::diag::on_signal("Ctrl-C");
    // the dev servers it started go with it (only bitx got the signal when it came from `kill`, not the terminal)
    bit_core::children::terminate_all();
    bit_core::children::remove_temp_files();
    // as if no handler: the default action, so the shell sees the usual interrupted exit
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_DFL);
        libc::raise(libc::SIGINT);
    }
}

/// A closed terminal (SIGHUP) or a plain `kill` (SIGTERM): the dev servers bitx started are stopped first, then the
/// default action ends bitx - they used to be left building and serving on their own
#[cfg(unix)]
extern "C" fn on_terminate(sig: libc::c_int) {
    bit_core::diag::on_signal(if sig == libc::SIGHUP { "SIGHUP" } else { "SIGTERM" });
    bit_core::children::terminate_all();
    bit_core::children::remove_temp_files();
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// Windows' Ctrl-C (and Ctrl-Break): the same as on Unix - a running export isn't cut off, the first press says
/// so, a second one (or any outside an export) ends the process as usual.
#[cfg(windows)]
mod win_ctrl {
    use std::sync::atomic::{AtomicBool, Ordering};
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }
    unsafe extern "system" fn handler(ctrl: u32) -> i32 {
        static WARNED: AtomicBool = AtomicBool::new(false);
        // CTRL_C_EVENT 0, CTRL_BREAK_EVENT 1
        bit_core::diag::on_signal(if ctrl == 0 || ctrl == 1 { "Ctrl-C" } else { "console closed" });
        if (ctrl == 0 || ctrl == 1) && bit_core::export::IN_FLIGHT.load(Ordering::SeqCst) && !WARNED.swap(true, Ordering::SeqCst) {
            eprintln!("\n ! the export is running and continues - leaving now won't stop bit.cloud, and the next {} export records it. Ctrl-C again to leave anyway", bit_core::program::name());
            return 1; // handled: keep running
        }
        bit_core::children::SHUTTING_DOWN.store(true, Ordering::SeqCst);
        // (its apps and dev servers got the Ctrl-C too: a moment for their exit hooks, before the job ends them with bitx)
        bit_core::children::wait_for_contained();
        0 // the default: end the process
    }
    pub fn install() {
        unsafe {
            SetConsoleCtrlHandler(Some(handler), 1);
        }
    }
}

fn main() {
    // the name it runs as (`bit` or `bitx`), before any thread: the commands its output names are spelled with it
    bit_core::program::init();
    // the command's first lines in ~/.bitx/logs/bitx.log: version, OS, arguments (secrets masked), cwd, workspace
    bit_core::diag::start(env!("BITX_BUILD_ID"));
    #[cfg(windows)]
    win_ctrl::install();
    // (Windows: bitx's own stdin/stdout/stderr aren't handed down to every process it starts - a daemon a package
    // script leaves running would hold the caller's pipe open, and a CI step reading bitx's output waits for it)
    #[cfg(windows)]
    no_inherited_std_handles();
    // behave like other Unix tools when the reader goes away (`bitx list | head`)
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_terminate as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_terminate as *const () as libc::sighandler_t);
    }
    // the env tools bitx runs (Babel, PostCSS, …) don't nag about their browsers data - Browserslist's "caniuse-lite
    // is outdated. Please run: npx update-browserslist-db": that data is inside the env's dependencies, not the user's
    // to update (set before any thread starts; a value the user set wins)
    if std::env::var_os("BROWSERSLIST_IGNORE_OLD_DATA").is_none() {
        std::env::set_var("BROWSERSLIST_IGNORE_OLD_DATA", "1");
    }
    // NODE_OPTIONS with BITX_NODE_OPTIONS first, and BITX_COMMAND: what every Node process bitx starts inherits
    // (before any thread starts)
    bit_core::node_env::prepare(&std::env::args_os().collect::<Vec<_>>());
    mask_secrets();
    log_panics();
    // a long command writes a heartbeat line every 30 s: its phase, what's in flight
    if command_name().is_some_and(|c| bit_core::diag::long_running(&c)) {
        bit_core::diag::heartbeat();
    }
    // in a Bit Cloud cloud workspace (`_WORKSPACE_ID`): the workspace's state before the command, so its end
    // (`diag::end`, however the command ends) tells Bit Cloud when it changed
    bit_core::cloud_workspace::begin();
    let r = run();
    // (a failure shows outside any collapsed CI group)
    bit_core::ci_format::end_group();
    if let Err(e) = r {
        // the log keeps what failed - the error's whole chain - for `bitx doctor --report` and bug reports (the file
        // only: it's printed below, and `--log` would print it twice)
        bit_core::diag::end(1, Some(&e));
        // BITX_ERROR_TRACE=1 (with RUST_BACKTRACE=1): where the error came from, for bug reports
        if std::env::var_os("BITX_ERROR_TRACE").is_some() {
            eprintln!("{e:?}");
        }
        // (a `ci` run printed its error itself, with its summary)
        if e.downcast_ref::<ci_cmds::AlreadyPrinted>().is_none() {
            eprintln!("error: {e:#}");
        }
        std::process::exit(1);
    }
    bit_core::diag::end(0, None);
}

/// The command's name: the first argument that isn't a flag (`bitx --log install` → `install`).
fn command_name() -> Option<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        // (the global flags that take a value)
        if a == "--token" || a == "--log" && args.get(i + 1).is_some_and(|v| LOG_LEVELS.contains(&v.as_str())) {
            i += 2;
            continue;
        }
        if !a.starts_with('-') {
            return Some(a.clone());
        }
        i += 1;
    }
    None
}

/// A panic (on any thread) is written to `~/.bitx/logs/bitx.log` with its backtrace, then printed as Rust prints it,
/// pointing at the log: a crash leaves a report `bitx doctor --archive` collects.
fn log_panics() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // its message, where, the backtrace (and, on the main thread, the command's end)
        bit_core::diag::panicked(info);
        // (one its caller catches - a reader's - is its caller's warning: not a crash)
        if bit_core::diag::in_caught() {
            return;
        }
        print(info);
        let log = bit_core::platform::bitx_dir().join("logs").join("bitx.log");
        eprintln!("bitx crashed: this is a bug. Please report it with {} (or `{BIT} doctor --report`)", log.display());
    }));
}

/// In a CI that masks values on request (GitHub Actions, Azure Pipelines): the bit.cloud token bitx reads from its
/// config, `BIT_CLOUD_TOKEN` or `BIT_CONFIG_USER_TOKEN` (both, when both are set), masked before anything could echo it.
fn mask_secrets() {
    if matches!(bit_core::ci_format::format(), Some(bit_core::ci_format::Format::GitHub | bit_core::ci_format::Format::Azure)) {
        let mut tokens: Vec<String> = bit_core::remote::GlobalConfig::load().token().into_iter().collect();
        for k in [bit_core::remote::TOKEN_ENV, bit_core::remote::LEGACY_TOKEN_ENV] {
            if let Some(t) = std::env::var(k).ok().filter(|t| !t.trim().is_empty() && !tokens.contains(t)) {
                tokens.push(t);
            }
        }
        for t in &tokens {
            bit_core::ci_format::mask(t);
        }
    }
}

fn run() -> Result<()> {
    // the top-level help is bitx's own (commands grouped by workflow, the workspace's mode); a command's is clap's
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(req) = help_view::request(args.get(1..).unwrap_or_default()) {
        help_view::print(&req, bit_core::program::name());
        return Ok(());
    }
    // a child worktree refuses what would move heads: before any work, and at the scope for whatever gets through
    // (bitx_cap_worktree::guard)
    bitx_capabilities::worktree::guard::install_hooks();
    worktree_cmd::refuse_in_child(&args);
    // `bitx worktree …`: child worktrees with BITX_WORKTREES=1, else git's (the passthrough)
    if let Some(at) = args.iter().skip(1).position(|a| !a.to_string_lossy().starts_with('-')).map(|i| i + 1) {
        if worktree_cmd::handles(&args[at].to_string_lossy()) {
            return worktree_cmd::run(args[at..].to_vec());
        }
    }
    // (clap's own exits - help, version, a usage error - logged with their code)
    let matches = commands::command().try_get_matches_from(default_subcommands(args)).unwrap_or_else(|e| clap_exit(e));
    <commands::Cli as clap::FromArgMatches>::from_arg_matches(&matches).unwrap_or_else(|e| clap_exit(e)).run()
}

/// clap's `Error::exit`, the command's end logged first.
fn clap_exit(e: clap::Error) -> ! {
    let _ = e.print();
    bit_core::diag::exit(e.exit_code())
}

/// Legacy's `bit lane` without a sub-command lists the lanes, taking `lane list`'s flags (`bit lane -d`).
fn default_subcommands(mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    // legacy's `bit -v` prints the version, as `--version` and `-V` do (alone only: commands keep their own -v)
    if args.len() == 2 && args[1] == "-v" {
        args[1] = "--version".into();
    }
    args = log_flag(args);
    if args.get(1).is_some_and(|a| a == "lane") {
        let next = args.get(2).and_then(|a| a.to_str());
        if next.is_none() || next.is_some_and(|a| a.starts_with('-') && !matches!(a, "-h" | "--help")) {
            args.insert(2, "list".into());
        }
    }
    args
}

/// Legacy's log levels: what `--log <level>` takes (legacy's logger, getLevelFromArgv), and `profile`.
const LOG_LEVELS: [&str; 8] = ["fatal", "error", "warn", "info", "debug", "trace", "silly", "profile"];

/// `--log` takes the next argument only when it is a log level, as legacy's logger reads it (`--log`, `--log error`,
/// `--log=error`): `bitx build --log <id>` builds `<id>` with the log on. (Legacy's argument parser, given no type for
/// the flag, takes any next word as its value: `bit build --log <id>` loses the id and builds the default selection.)
/// The flag becomes `--log=<level>`, so clap never takes a component for it - in the global position (before the
/// command) and in bitx's own commands only. A command bitx passes on keeps its arguments as given: an external one
/// (`bitx git merge --log`), a group's catch-all (`bitx aspect <other> --log x`, an aspect's own command) and one taking
/// its arguments verbatim.
fn log_flag(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    if !args.iter().any(|a| a == "--log") {
        return args;
    }
    let root = commands::command();
    let mut out = Vec::with_capacity(args.len());
    let mut it = args.into_iter();
    out.extend(it.next());
    // the command reached so far (None: one bitx passes on), and whether a positional ended the walk down its tree
    let mut at = Some(&root);
    let mut walking = true;
    let mut it = it.peekable();
    while let Some(a) = it.next() {
        // (after `--`, everything is an argument)
        if a == "--" {
            out.push(a);
            out.extend(it);
            break;
        }
        // (the global flag taking a value: its value isn't a command)
        if a == "--token" {
            out.push(a);
            out.extend(it.next());
            continue;
        }
        if a == "--log" && at.is_some() {
            match it.peek().and_then(|n| n.to_str()).filter(|n| LOG_LEVELS.contains(n)) {
                Some(level) => {
                    out.push(format!("--log={level}").into());
                    it.next();
                }
                None => out.push("--log=info".into()),
            }
            continue;
        }
        if let (true, Some(cmd), Some(word)) = (walking, at, a.to_str().filter(|w| !w.starts_with('-'))) {
            match cmd.find_subcommand(word) {
                // (one taking its arguments verbatim: passed on as they are)
                Some(sub) => at = Some(sub).filter(|s| !s.get_arguments().any(|x| x.is_trailing_var_arg_set())),
                // a group's command bitx doesn't have (its catch-all) or one outside bitx: passed on
                None if cmd.has_subcommands() => at = None,
                // the command's own positional: its arguments follow
                None => walking = false,
            }
        }
        out.push(a);
    }
    out
}

/// Windows: every inheritable handle of a process goes to each child it starts (Rust spawns with handle inheritance
/// on), its own stdout among them - a grandchild that outlives bitx (a daemon a lifecycle script starts) then keeps the
/// caller's pipe open after bitx exits. Clearing the flag on bitx's standard handles stops that; a child meant to share
/// them (`Stdio::inherit`, the default) still gets them - Rust duplicates an inheritable copy for exactly that child.
#[cfg(windows)]
fn no_inherited_std_handles() {
    use std::ffi::c_void;
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 0x1;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE
    for which in [-10i32, -11, -12] {
        unsafe {
            let h = GetStdHandle(which as u32);
            if !h.is_null() && h as isize != -1 {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    fn args(line: &str) -> Vec<std::ffi::OsString> {
        line.split(' ').map(Into::into).collect()
    }

    /// `f` on a thread with a stack the size of a release build's needs: bitx's command tree (clap's builder for
    /// hundreds of commands) overflows a test thread's default stack in a debug build.
    fn with_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new().stack_size(64 * 1024 * 1024).spawn(f).unwrap().join().unwrap()
    }

    fn parsed(line: &'static str) -> String {
        with_stack(move || super::log_flag(args(line)).iter().map(|a| a.to_string_lossy().to_string()).collect::<Vec<_>>().join(" "))
    }

    /// `--log` takes a log level only, as legacy's logger reads it: a component after it stays the command's.
    #[test]
    fn log_takes_only_a_level() {
        assert_eq!(parsed("bit build --log comp1"), "bit build --log=info comp1");
        assert_eq!(parsed("bit build comp1 --log"), "bit build comp1 --log=info");
        assert_eq!(parsed("bit build --log error comp1"), "bit build --log=error comp1");
        assert_eq!(parsed("bit test --log=debug comp1"), "bit test --log=debug comp1");
        assert_eq!(parsed("bit snap --log --build"), "bit snap --log=info --build");
        assert_eq!(parsed("bit --log build comp1"), "bit --log=info build comp1");
        assert_eq!(parsed("bit --token t0k build --log comp1"), "bit --token t0k build --log=info comp1");
        assert_eq!(parsed("bit lane list --log x"), "bit lane list --log=info x");
        assert_eq!(parsed("bit run app -- --log x"), "bit run app -- --log x");
    }

    /// A command bitx passes on keeps its arguments as given: an external one (`bitx git …`), a group's catch-all (an
    /// aspect's own command) - their `--log` and the value after it are theirs.
    #[test]
    fn a_command_passed_on_keeps_its_log() {
        for line in ["bit git merge --log", "bit git rev-parse --sq-quote --log 5 foo", "bit aspect my-command --log 5 foo", "bit env other-cmd --log x", "bit lane other-cmd --log x"] {
            assert_eq!(parsed(line), line);
        }
    }

    /// The commands taking ids parse them past `--log`: `bitx build --log <id>` builds `<id>` only.
    #[test]
    fn a_component_after_log_is_the_commands() {
        with_stack(|| {
            use clap::FromArgMatches;
            for line in ["bit build --log comp1", "bit test --log comp1", "bit snap --log comp1 -m msg"] {
                let m = crate::commands::command().try_get_matches_from(super::default_subcommands(args(line))).unwrap_or_else(|e| panic!("{line}: {e}"));
                let (_, sub) = m.subcommand().unwrap();
                let ids: Vec<String> = sub.ids().filter_map(|id| sub.try_get_many::<String>(id.as_str()).ok().flatten().map(|v| v.cloned().collect::<Vec<_>>())).flatten().collect();
                assert!(ids.contains(&"comp1".to_string()), "{line}: {ids:?}");
                assert!(crate::commands::Cli::from_arg_matches(&m).is_ok(), "{line}");
            }
        });
    }
}
