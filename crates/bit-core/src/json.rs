//! JSON output that matches JavaScript's `JSON.stringify`.
//!
//! serde_json (with `preserve_order` + `arbitrary_precision`) already matches JS for compact
//! output: insertion key order, the same short escapes, lowercase `\u00xx` for other control
//! characters, and numbers kept verbatim. The pretty variants differ only in indentation.

use anyhow::Result;
use serde::Serialize;
use serde_json::{ser::PrettyFormatter, Serializer, Value};

/// `JSON.stringify(value)`
pub fn stringify(value: &Value) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(value)?)
}

/// `JSON.stringify(value, null, indent)`
pub fn stringify_indent(value: &Value, indent: usize) -> Result<String> {
    let pad = " ".repeat(indent);
    let mut out = Vec::new();
    let mut ser =
        Serializer::with_formatter(&mut out, PrettyFormatter::with_indent(pad.as_bytes()));
    value.serialize(&mut ser)?;
    Ok(String::from_utf8(out)?)
}
