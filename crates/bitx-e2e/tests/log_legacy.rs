//! The global `--log` flag (e2e/harmony/log.e2e.ts): `bit status --log` prints the command's log lines to the console.
//!
//! Translation notes: the log line legacy prints (`[*] started a new command: "status"`) is the flag's whole
//! behavior, so it is asserted as written.

#[allow(unused_imports)]
use crate::common;

use common::*;

#[test]
fn logging_with_global_log_flag_logs_successfully() {
    let h = Helper::new();
    let out = h.bit("status --log");
    assert!(
        out.contains("[*] started a new command: \"status\""),
        "{out}"
    );
}
