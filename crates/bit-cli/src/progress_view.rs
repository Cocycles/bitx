//! Draws bit_core::progress on stderr while a command runs: one in-place line on a terminal
//! (`⠹ install · fetching packages 312/1016 · 4.2s`), each phase once as a plain line otherwise (CI, pipes).

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bit_core::progress;

/// a question is on the terminal: the live line stays away until it's answered
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Hold (true) or resume (false) the drawing, while the command asks the user something.
pub fn pause(on: bool) {
    PAUSED.store(on, Ordering::SeqCst);
    // (one frame may be in flight: let it land before the question is drawn)
    if on {
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub struct Progress {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Progress {
    /// Show `command`'s progress until the returned guard is finished or dropped.
    pub fn start(command: &str) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let tty = std::io::stderr().is_terminal() && std::env::var_os("CI").is_none();
        // a JSON run prints nothing but its JSON (a progress line racing the result would break a parser reading both
        // streams)
        if std::env::args().any(|a| a == "--json" || a == "-j") {
            stop.store(true, Ordering::Relaxed);
            return Progress { stop, handle: None };
        }
        let flag = stop.clone();
        let command = command.to_string();
        let handle = std::thread::spawn(move || {
            const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let started = Instant::now();
            let mut frame = 0;
            let mut last_gen = usize::MAX;
            let mut drawn = false;
            // finished steps stay, above the live line
            let print_steps = |drawn: &mut bool| {
                for (line, took) in progress::take_steps() {
                    let took = took
                        .map(|d| format!("  {}", duration(d)))
                        .unwrap_or_default();
                    if tty {
                        eprintln!("\r\x1b[2K   \x1b[32m✓\x1b[0m {line}\x1b[2m{took}\x1b[0m");
                        *drawn = false;
                    } else {
                        eprintln!("  ✓ {line}{took}");
                    }
                }
            };
            while !flag.load(Ordering::Relaxed) {
                if PAUSED.load(Ordering::SeqCst) {
                    drawn = false;
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                print_steps(&mut drawn);
                let (phase, done, total, generation) = progress::snapshot();
                // fast commands finish before anything is drawn
                if started.elapsed() < Duration::from_millis(150) {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                if tty {
                    let mut line =
                        format!("\x1b[36m{}\x1b[0m {command}", FRAMES[frame % FRAMES.len()]);
                    if let Some(p) = &phase {
                        line.push_str(&format!(" \x1b[2m·\x1b[0m {p}"));
                        if total > 0 {
                            line.push_str(&format!(" {}/{total}", done.min(total)));
                        } else if done > 0 {
                            line.push_str(&format!(" · {done}"));
                        }
                    }
                    line.push_str(&format!(
                        " \x1b[2m· {:.1}s\x1b[0m",
                        started.elapsed().as_secs_f64()
                    ));
                    eprint!("\r\x1b[2K{line}");
                    let _ = std::io::stderr().flush();
                    drawn = true;
                    frame += 1;
                } else if generation != last_gen {
                    if let Some(p) = &phase {
                        eprintln!("· {command}: {p}");
                    }
                    last_gen = generation;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            if tty && drawn {
                eprint!("\r\x1b[2K");
                let _ = std::io::stderr().flush();
            }
            print_steps(&mut drawn);
        });
        Progress {
            stop,
            handle: Some(handle),
        }
    }

    /// Stop drawing (before printing the result).
    pub fn finish(mut self) {
        self.stop_now();
    }

    fn stop_now(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        progress::clear();
    }
}

/// `0.9s`, `38s`, `2m 10s`
pub fn duration(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s < 10.0 {
        format!("{s:.1}s")
    } else if s < 60.0 {
        format!("{s:.0}s")
    } else {
        format!("{}m {:02}s", d.as_secs() / 60, d.as_secs() % 60)
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        self.stop_now();
    }
}
