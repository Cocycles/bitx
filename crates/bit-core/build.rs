//! Embeds bitx's workspace UI (ui/workspace-ui/dist, `npm run build` there) for `bitx start --next`: a list of
//! (relative path, include_bytes!) in OUT_DIR. Without a built app the list is empty and `--next` says so - a
//! plain `cargo build` needs no Node.

use std::path::{Path, PathBuf};

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, base, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p.clone()));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let app = manifest.join("../../ui/workspace-ui");
    let dist = app.join("dist");
    // the app's directory always exists (its sources are committed): a new or removed dist changes its mtime
    println!("cargo:rerun-if-changed={}", app.display());
    let mut files = Vec::new();
    if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        walk(&dist, &dist, &mut files);
        files.sort();
    }
    let mut src = String::from("&[\n");
    for (rel, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let abs = path.canonicalize().unwrap_or(path.clone());
        src.push_str(&format!("    ({rel:?}, include_bytes!({:?})),\n", abs.to_string_lossy()));
    }
    src.push(']');
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("workspace_ui_assets.rs");
    std::fs::write(out, src).unwrap();
}
