//! `bitx start`'s terminal: a header, the URL, a live block of preview servers (on a terminal it redraws in
//! place; piped, each change is a line), and events above it (recompiles, errors). Everything the dev servers
//! print goes to a log file instead (node_modules/.cache/bitx/start.log).

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq)]
pub enum State {
    /// starts when a preview of it is first opened
    Lazy,
    Compiling(Instant),
    Ready(Duration),
    Failed(String),
}

struct Server {
    name: String,
    components: usize,
    state: State,
}

struct Inner {
    servers: Vec<Server>,
    /// lines of the live block on screen (to redraw it)
    drawn: usize,
    frame: usize,
}

pub struct Console {
    tty: bool,
    color: bool,
    log: Option<PathBuf>,
    inner: Mutex<Inner>,
}

static CONSOLE: OnceLock<Console> = OnceLock::new();

/// The console (a plain one until `init`)
pub fn get() -> &'static Console {
    CONSOLE.get_or_init(|| Console::new(None))
}

pub fn init(log: PathBuf) -> &'static Console {
    let _ = CONSOLE.set(Console::new(Some(log)));
    let c = get();
    if c.tty {
        // the spinner
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(120));
            get().tick();
        });
    }
    c
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

impl Console {
    fn new(log: Option<PathBuf>) -> Console {
        let tty = std::io::stderr().is_terminal();
        let color = tty && std::env::var_os("NO_COLOR").is_none();
        Console {
            tty,
            color,
            log,
            inner: Mutex::new(Inner {
                servers: vec![],
                drawn: 0,
                frame: 0,
            }),
        }
    }

    pub fn log_path(&self) -> Option<&PathBuf> {
        self.log.as_ref()
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    pub fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    pub fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    pub fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    pub fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    pub fn cyan(&self, s: &str) -> String {
        self.paint("36", s)
    }
    pub fn yellow(&self, s: &str) -> String {
        self.paint("33", s)
    }

    /// a line above the live block
    pub fn line(&self, s: &str) {
        let mut inner = self.inner.lock().unwrap();
        let mut err = std::io::stderr().lock();
        self.clear(&mut inner, &mut err);
        let _ = writeln!(err, "{s}");
        self.draw(&mut inner, &mut err);
    }

    /// to the log file only (details the terminal doesn't need)
    pub fn detail(&self, s: &str) {
        if let Some(p) = &self.log {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
            {
                let _ = writeln!(f, "{s}");
            }
        }
    }

    pub fn servers(&self, list: Vec<(String, usize, State)>) {
        let mut inner = self.inner.lock().unwrap();
        let mut err = std::io::stderr().lock();
        self.clear(&mut inner, &mut err);
        inner.servers = list
            .into_iter()
            .map(|(name, components, state)| Server {
                name,
                components,
                state,
            })
            .collect();
        self.draw(&mut inner, &mut err);
    }

    /// a server planned since start (a new env's), below the others
    pub fn add_server(&self, name: &str, components: usize, state: State) {
        let mut inner = self.inner.lock().unwrap();
        let mut err = std::io::stderr().lock();
        self.clear(&mut inner, &mut err);
        if !inner.servers.iter().any(|s| s.name == name) {
            inner.servers.push(Server {
                name: name.to_string(),
                components,
                state,
            });
        }
        self.draw(&mut inner, &mut err);
    }

    pub fn server(&self, name: &str, state: State) {
        let mut inner = self.inner.lock().unwrap();
        let mut err = std::io::stderr().lock();
        self.clear(&mut inner, &mut err);
        let mut line = None;
        if let Some(s) = inner.servers.iter_mut().find(|s| s.name == name) {
            if s.state != state {
                // piped: a line when a server is ready or fails; on a terminal the block shows it
                if !self.tty && matches!(state, State::Ready(_) | State::Failed(_)) {
                    line = Some(self.server_line(
                        &Server {
                            name: s.name.clone(),
                            components: s.components,
                            state: state.clone(),
                        },
                        0,
                    ));
                }
                s.state = state;
            }
        }
        if let Some(l) = line {
            let _ = writeln!(err, "{l}");
        }
        self.draw(&mut inner, &mut err);
    }

    fn tick(&self) {
        let mut inner = self.inner.lock().unwrap();
        if !inner
            .servers
            .iter()
            .any(|s| matches!(s.state, State::Compiling(_)))
        {
            return;
        }
        inner.frame += 1;
        let mut err = std::io::stderr().lock();
        self.clear(&mut inner, &mut err);
        self.draw(&mut inner, &mut err);
    }

    fn clear(&self, inner: &mut Inner, err: &mut impl Write) {
        if self.tty && inner.drawn > 0 {
            let _ = write!(err, "\x1b[{}A\x1b[0J", inner.drawn);
            inner.drawn = 0;
        }
    }

    fn server_line(&self, s: &Server, frame: usize) -> String {
        let comps = self.dim(&format!(
            "{:>4} component{}",
            s.components,
            if s.components == 1 { " " } else { "s" }
        ));
        let (mark, note) = match &s.state {
            State::Lazy => (self.dim("·"), self.dim("starts when viewed")),
            State::Compiling(t) => (
                self.cyan(SPINNER[frame % SPINNER.len()]),
                self.dim(&format!("compiling {}s", t.elapsed().as_secs())),
            ),
            State::Ready(d) => (
                self.green("✓"),
                self.dim(&format!("{:.1}s", d.as_secs_f64())),
            ),
            State::Failed(e) => (self.red("✗"), self.red(e.lines().next().unwrap_or(e))),
        };
        format!("   {mark} {:<40} {comps}   {note}", s.name)
    }

    fn draw(&self, inner: &mut Inner, err: &mut impl Write) {
        if !self.tty || inner.servers.is_empty() {
            return;
        }
        let ready = inner
            .servers
            .iter()
            .filter(|s| matches!(s.state, State::Ready(_)))
            .count();
        let compiling = inner
            .servers
            .iter()
            .filter(|s| matches!(s.state, State::Compiling(_)))
            .count();
        let lazy = inner
            .servers
            .iter()
            .filter(|s| s.state == State::Lazy)
            .count();
        let failed = inner
            .servers
            .iter()
            .filter(|s| matches!(s.state, State::Failed(_)))
            .count();
        let mut parts = vec![format!("{} ready", ready)];
        if compiling > 0 {
            parts.push(format!("{compiling} compiling"));
        }
        if failed > 0 {
            parts.push(self.red(&format!("{failed} failed")));
        }
        if lazy > 0 {
            parts.push(self.dim(&format!("{lazy} start when viewed")));
        }
        let mut lines = vec![
            String::new(),
            format!(" {} {}", self.bold("previews"), parts.join(" · ")),
        ];
        // the active ones (and failures) in full; lazy ones only counted
        for s in inner.servers.iter().filter(|s| s.state != State::Lazy) {
            lines.push(self.server_line(s, inner.frame));
        }
        for l in &lines {
            let _ = writeln!(err, "{l}");
        }
        inner.drawn = lines.len();
        let _ = err.flush();
    }
}

/// `bitdev.node/node-env@f9791c88ae09…` → `bitdev.node/node-env@f9791c8`
pub fn short_env(id: &str) -> String {
    match id.rsplit_once('@') {
        Some((base, ver)) if ver.len() > 12 && ver.chars().all(|c| c.is_ascii_hexdigit()) => {
            format!("{base}@{}", &ver[..7])
        }
        _ => id.to_string(),
    }
}
