//! String ordering that matches JavaScript's `a.localeCompare(b)` (ICU root collation) for ASCII ids:
//! punctuation before digits before letters, letters case-insensitive first, lowercase before uppercase.

use std::cmp::Ordering;

/// ICU root order of ASCII punctuation/symbols (primary weights).
const PUNCT: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

fn primary(c: char) -> (u8, u32) {
    if c.is_whitespace() {
        (0, c as u32)
    } else if let Some(i) = PUNCT.find(c) {
        (1, i as u32)
    } else if c.is_ascii_digit() {
        (2, c as u32)
    } else if c.is_ascii_alphabetic() {
        (3, c.to_ascii_lowercase() as u32)
    } else {
        (4, c as u32)
    }
}

pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let pa: Vec<(u8, u32)> = a.chars().map(primary).collect();
    let pb: Vec<(u8, u32)> = b.chars().map(primary).collect();
    pa.cmp(&pb).then_with(|| {
        // tertiary: lowercase before uppercase
        let ta: Vec<bool> = a.chars().map(|c| c.is_ascii_uppercase()).collect();
        let tb: Vec<bool> = b.chars().map(|c| c.is_ascii_uppercase()).collect();
        ta.cmp(&tb)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_locale_compare() {
        let mut v = vec![
            "s/accordion@6.0.5",
            "s/accordion-item@6.0.4",
            "s/alert@1",
            "s/alert-wrapper@1",
            "s/Beta@1",
            "s/beta@1",
        ];
        v.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            v,
            vec![
                "s/accordion-item@6.0.4",
                "s/accordion@6.0.5",
                "s/alert-wrapper@1",
                "s/alert@1",
                "s/beta@1",
                "s/Beta@1"
            ]
        );
    }
}
