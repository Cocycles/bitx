//! Terminal text: ANSI escape sequences. A pure lib (crates/caps/README.md): no bit-core, no capability.

/// The text without ANSI escape sequences (CSI and OSC)
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' && c != '\u{9b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some(']') => {
                // OSC: up to BEL or ESC \
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {
                if c == '\u{1b}' {
                    chars.next_if(|c| *c == '[' || *c == '(' || *c == ')');
                }
                while let Some(c) = chars.next() {
                    if c.is_ascii_alphabetic() || c == '~' {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Text without terminal colour codes (`ESC[…m`): only `ESC [` sequences, anything else kept as it is - what a
/// tester's report text is stripped of (its JUnit messages, libtest's lines).
pub fn strip_csi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_csi_sequences() {
        assert_eq!(strip_csi("\x1b[31mError: bad\x1b[0m"), "Error: bad");
        assert_eq!(strip_csi("\x1b]8;;x\x07link"), "\x1b]8;;x\x07link");
        assert_eq!(strip_csi("no escapes"), "no escapes");
    }

    #[test]
    fn strips_csi_and_osc_sequences() {
        assert_eq!(strip_ansi("\x1b[31mError: bad\x1b[0m"), "Error: bad");
        assert_eq!(strip_ansi("\x1b[1;32m✔\x1b[22m done"), "✔ done");
        assert_eq!(strip_ansi("\x1b]8;;https://x\x07link\x1b]8;;\x1b\\ after"), "link after");
        assert_eq!(strip_ansi("\u{9b}2Kplain"), "plain");
        assert_eq!(strip_ansi("no escapes"), "no escapes");
    }
}
