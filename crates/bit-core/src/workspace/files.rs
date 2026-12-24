//! Which files belong to a component, and their Bit file hashes.
//! Mirrors `getFilesByDir` in components/legacy/bit-map/component-map.ts.

use std::path::{Path, PathBuf};

use anyhow::Result;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::hash::sha1_hex;

/// Never tracked (`ALWAYS_IGNORE_LIST`).
pub const ALWAYS_IGNORE: &[&str] =
    &["**/.DS_Store", "**/.env", "**/.env.local", "**/.env.**.local", "**/component.json", "**/node_modules/**"];
/// Files Bit generates (`BIT_GENERATED_IGNORE_LIST`), unless `trackAllFiles`.
pub const BIT_GENERATED_IGNORE: &[&str] = &["package.json", "**/package-lock.json", "**/yarn.lock"];
/// Ignored only at a component's root (`IGNORE_ROOT_ONLY_LIST`).
pub const IGNORE_ROOT_ONLY: &[&str] = &[
    "tsconfig.json",
    ".eslintrc.json",
    ".prettierrc.cjs",
    ".oxlintrc.json",
    ".oxlintrc.jsonc",
    "oxlint.config.ts",
    "oxlint.config.js",
];
/// Directories never descended into (`SCAN_IGNORE_LIST`).
const SCAN_SKIP_DIRS: &[&str] = &["node_modules", ".bit", ".git", ".bitTmp"];

/// The workspace-level ignore rules: the root .bitignore (else .gitignore), Bit's own lists and workspace.jsonc's
/// `ignoredFiles` (legacy getIgnoreListHarmony).
pub struct WorkspaceIgnore {
    matcher: Gitignore,
    root: PathBuf,
    track_all_files: bool,
}

impl WorkspaceIgnore {
    /// `track_all_files`: also the files Bit generates - asked for here, or by workspace.jsonc's
    /// `teambit.workspace/workspace.trackAllFiles`.
    pub fn new(root: &Path, track_all_files: bool) -> Result<Self> {
        let config = std::fs::read_to_string(root.join(super::WORKSPACE_JSONC)).ok().and_then(|s| super::jsonc::parse(&s).ok());
        let ws_config = config.as_ref().map(|c| &c["teambit.workspace/workspace"]);
        let track_all_files = track_all_files || ws_config.is_some_and(|c| c["trackAllFiles"] == true);
        let mut b = GitignoreBuilder::new(root);
        // a .bitignore replaces the .gitignore (legacy retrieveUserIgnoreList)
        let bitignore = root.join(".bitignore");
        let user = if bitignore.is_file() { bitignore } else { root.join(".gitignore") };
        if user.is_file() {
            if let Some(e) = b.add(&user) {
                return Err(e.into());
            }
        }
        for pat in ws_config.and_then(|c| c["ignoredFiles"].as_array()).into_iter().flatten().filter_map(|p| p.as_str()) {
            b.add_line(None, pat)?;
        }
        let bit_lists: Vec<&str> = if track_all_files {
            ALWAYS_IGNORE.to_vec()
        } else {
            ALWAYS_IGNORE.iter().chain(BIT_GENERATED_IGNORE).copied().collect()
        };
        for pat in bit_lists {
            b.add_line(None, pat)?;
        }
        Ok(Self { matcher: b.build()?, root: root.to_path_buf(), track_all_files })
    }

    fn ignored(&self, ws_rel: &str) -> bool {
        self.matcher.matched_path_or_any_parents(ws_rel, false).is_ignore()
    }

    /// `ws_rel` (a path relative to the workspace root, `/` separated) is ignored: by .gitignore, .bitignore …
    pub fn is_ignored(&self, ws_rel: &str) -> bool {
        self.ignored(ws_rel)
    }
}

#[derive(Debug, Clone)]
pub struct ComponentFile {
    /// relative to the component's rootDir, linux separators
    pub relative_path: String,
    pub abs: PathBuf,
}

/// rootDir of the workspace-root component: it owns every file no other component claims (legacy WORKSPACE_ROOT_DIR)
pub const WORKSPACE_ROOT_DIR: &str = ".";

/// The workspace's own files at its root: never a package root's (they configure the workspace, not the package).
pub(crate) const WORKSPACE_OWN_FILES: &[&str] = &["workspace.jsonc", "bit.lock", ".bitmap", ".mcp.json"];

/// When bit.lock tracks a package root at "." (manifest mode), the other components' directories - the ones it
/// doesn't own: those bit.lock lists and those the manifests declare now (a package just added isn't in bit.lock
/// yet). None otherwise (no bit.lock, or "." is the workspace-root component): the legacy rules apply.
fn package_root_nested(root: &Path) -> Option<Vec<String>> {
    let lock = crate::workspace::manifest::read_lock(root).ok()?;
    lock.get(WORKSPACE_ROOT_DIR).filter(|e| e["packageRoot"] == true)?;
    Some(manifest_components_dirs(root, &lock))
}

/// In manifest mode (no .bitmap), when bit.lock tracks the workspace-root component at "." (a Java build's root):
/// the other components' directories, as for a package root - it owns what none of them does.
fn manifest_root_nested(root: &Path) -> Option<Vec<String>> {
    if root.join(".bitmap").is_file() {
        return None;
    }
    let lock = crate::workspace::manifest::read_lock(root).ok()?;
    lock.get(WORKSPACE_ROOT_DIR).filter(|e| e["packageRoot"] != true)?;
    Some(manifest_components_dirs(root, &lock))
}

fn manifest_components_dirs(root: &Path, lock: &std::collections::BTreeMap<String, serde_json::Value>) -> Vec<String> {
    let ws_config = std::fs::read_to_string(root.join("workspace.jsonc")).ok().and_then(|s| crate::workspace::jsonc::parse(&s).ok());
    let discovered = crate::workspace::manifest::discover(root, ws_config.as_ref()).unwrap_or_default();
    let mut dirs: std::collections::BTreeSet<String> = lock.keys().cloned().collect();
    dirs.extend(discovered.into_iter().map(|d| d.path));
    dirs.into_iter().filter(|d| !d.is_empty() && d.as_str() != WORKSPACE_ROOT_DIR).collect()
}

/// List a component's files. `nested_dirs` are other components' rootDirs inside this one - for the workspace-root
/// component (rootDir "."), every other component's (read from .bitmap here, whatever the caller passed).
pub fn component_files(ws: &WorkspaceIgnore, root_dir: &str, nested_dirs: &[String]) -> Result<Vec<ComponentFile>> {
    let is_root = root_dir == WORKSPACE_ROOT_DIR || root_dir.is_empty();
    // a package root (manifest mode, `packageRoot` in bit.lock) is a package, not the workspace-root: it skips the
    // other components' directories as bit.lock lists them and never owns the workspace's own files
    let package_root = if is_root { package_root_nested(&ws.root) } else { None };
    // (manifest mode's workspace-root component: bit.lock's components are the others; bitx writes bit.lock on every
    // tag - not a file of the root)
    let manifest_root = if is_root && package_root.is_none() { manifest_root_nested(&ws.root) } else { None };
    let root_nested: Vec<String>;
    let nested_dirs: &[String] = if let Some(others) = package_root.as_ref().or(manifest_root.as_ref()) {
        others
    } else if is_root {
        root_nested = crate::workspace::bitmap::BitMap::load(&ws.root.join(".bitmap"))
            .map(|b| b.entries.iter().map(|e| e.root_dir().to_string()).filter(|d| !d.is_empty() && d != WORKSPACE_ROOT_DIR).collect())
            .unwrap_or_default();
        &root_nested
    } else {
        nested_dirs
    };
    let base = if is_root { ws.root.clone() } else { ws.root.join(root_dir) };
    let own_ignore = own_ignore_file(&base)?;
    // a core env's component: never what its toolchain generates - a venv, caches, build output (whatever its
    // .gitignore says)
    let core = crate::core_envs::for_dir(&ws.root, &base);
    // the workspace-root component of a Java build whose root is only the build (not a module itself): never its
    // gradle.properties (the build's signing and publishing passwords) nor Gradle's caches - what a Java version's
    // graph never records either (java::root_build_files). (A root that is a module keeps its gradle.properties as
    // any module does: its own `version` / `bit.*` settings, unless ignored.)
    let java_root = is_root && core.is_none() && crate::java::root_tool(&ws.root).is_some();
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(&base)
        .standard_filters(false)
        .hidden(false)
        .follow_links(true)
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            let dir = e.file_type().is_some_and(|t| t.is_dir());
            // (an npm project inside it - a bundled tool's sources, a web UI - stays its files: it's often what the
            // component is built from; it just isn't read for npm imports, see fs_version)
            !(dir && (SCAN_SKIP_DIRS.contains(&name.as_ref()) || core.is_some_and(|c| c.generated_dir(&name, e.depth())) || (java_root && name == ".gradle")))
        })
        .build();
    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            // a symlink pointing nowhere (a test fixture, a stale link) isn't a file of the component (legacy skips it)
            Err(e) if e.io_error().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => continue,
            Err(e) => return Err(e.into()),
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let abs = entry.into_path();
        let ws_rel = to_linux(abs.strip_prefix(&ws.root).unwrap_or(&abs));
        let rel = to_linux(abs.strip_prefix(&base).unwrap_or(&abs));
        // .bitmap belongs to the workspace: the root tracks the one at its rootDir and no nested workspace's; any other
        // component skips only the map at its own rootDir - one deeper (a test fixture's workspace) is a file of it
        // (legacy's getScanIgnorePatterns: `*/**/.bitmap` for the root, `<rootDir>/.bitmap` otherwise)
        let skipped_map = if is_root { rel.ends_with("/.bitmap") } else { rel == ".bitmap" };
        if skipped_map || nested_dirs.iter().any(|d| ws_rel.starts_with(&format!("{d}/"))) {
            continue;
        }
        if package_root.is_some() && WORKSPACE_OWN_FILES.contains(&ws_rel.as_str()) {
            continue;
        }
        if manifest_root.is_some() && matches!(ws_rel.as_str(), "bit.lock" | ".mcp.json") {
            continue;
        }
        if ws.ignored(&ws_rel) || (java_root && crate::java::private_build_file(&rel)) {
            continue;
        }
        if core.is_some_and(|c| c.generated_file(&rel)) {
            continue;
        }
        if !ws.track_all_files && IGNORE_ROOT_ONLY.contains(&rel.as_str()) {
            continue;
        }
        if let Some(own) = &own_ignore {
            if own.matched_path_or_any_parents(&rel, false).is_ignore() {
                continue;
            }
        }
        out.push(ComponentFile { relative_path: rel, abs });
    }
    out.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(out)
}

/// The component's own `.bitignore`, else `.gitignore`, at its root.
fn own_ignore_file(base: &Path) -> Result<Option<Gitignore>> {
    for f in [".bitignore", ".gitignore"] {
        let p = base.join(f);
        if p.is_file() {
            let mut b = GitignoreBuilder::new(base);
            if let Some(e) = b.add(&p) {
                return Err(e.into());
            }
            return Ok(Some(b.build()?));
        }
    }
    Ok(None)
}

fn to_linux(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Bit stores text files with LF line endings; binary files as-is. Legacy's `eol.lf` (toolbox.string.eol): a buffer
/// `isBinaryFileSync` calls binary is kept; otherwise it's decoded as UTF-8 (invalid sequences become U+FFFD, as
/// Node's `Buffer#toString` does), every `\r\n` / `\r` becomes `\n`, and it's re-encoded - only when that changed
/// something, i.e. when there was a `\r`.
pub fn normalize_eol(contents: Vec<u8>) -> Vec<u8> {
    if !contents.contains(&b'\r') || is_binary(&contents) {
        return contents;
    }
    let text = match String::from_utf8(contents) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push(b'\n');
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    out
}

/// How many leading bytes `isbinaryfile` looks at.
const BINARY_CHECK_BYTES: usize = 512;

/// `isBinaryFileSync(buffer)` of isbinaryfile 4.0.6 - the version legacy Bit pins - ported line for line: the same
/// BOM and `%PDF-` signatures, in the same order, then the same suspicious-byte count over the first 512 bytes, with
/// its UTF-8 skipping and early exit. Hashes depend on it (a file it calls binary keeps its line endings), and legacy
/// and bitx share scopes, so keep it identical rather than "better".
pub fn is_binary(contents: &[u8]) -> bool {
    let bytes_read = contents.len();
    // empty file. no clue what it is.
    if bytes_read == 0 {
        return false;
    }
    let buf = contents;
    let total = bytes_read.min(BINARY_CHECK_BYTES);
    // UTF-8 BOM
    if bytes_read >= 3 && buf[..3] == [0xef, 0xbb, 0xbf] {
        return false;
    }
    // UTF-32 BE BOM
    if bytes_read >= 4 && buf[..4] == [0x00, 0x00, 0xfe, 0xff] {
        return false;
    }
    // UTF-32 LE BOM
    if bytes_read >= 4 && buf[..4] == [0xff, 0xfe, 0x00, 0x00] {
        return false;
    }
    // GB 18030 BOM
    if bytes_read >= 4 && buf[..4] == [0x84, 0x31, 0x95, 0x33] {
        return false;
    }
    // PDF. This is binary.
    if total >= 5 && &buf[..5] == b"%PDF-" {
        return true;
    }
    // UTF-16 BE BOM
    if bytes_read >= 2 && buf[..2] == [0xfe, 0xff] {
        return false;
    }
    // UTF-16 LE BOM
    if bytes_read >= 2 && buf[..2] == [0xff, 0xfe] {
        return false;
    }
    let continuation = |b: u8| (128..192).contains(&b);
    let mut suspicious = 0usize;
    let mut i = 0;
    while i < total {
        let b = buf[i];
        if b == 0 {
            // NULL byte--it's binary!
            return true;
        }
        if (b < 7 || b > 14) && (b < 32 || b > 127) {
            // UTF-8 detection: a lead byte with its continuation bytes isn't suspicious. Like the original, a failed
            // check still steps past the byte after the lead (even a NUL), and counts the pair once.
            if b > 193 && b < 224 && i + 1 < total {
                i += 1;
                if continuation(buf[i]) {
                    i += 1;
                    continue;
                }
            } else if b > 223 && b < 240 && i + 2 < total {
                i += 1;
                if continuation(buf[i]) && continuation(buf[i + 1]) {
                    i += 2;
                    continue;
                }
            }
            suspicious += 1;
            // Read at least 32 bytes before making a decision (`suspicious * 100 / total > 10`, without the division)
            if i > 32 && suspicious * 100 > total * 10 {
                return true;
            }
        }
        i += 1;
    }
    suspicious * 100 > total * 10
}

/// The Source hash Bit would store for this file.
pub fn file_hash(path: &Path) -> Result<String> {
    Ok(sha1_hex(&normalize_eol(std::fs::read(path)?)))
}

/// A component file's contents as they're versioned and compared (legacy fileContentsForVersioning): only the
/// workspace-root component's `.bitmap` is transformed - the map of components, without the workspace state a
/// snap, an export or a lane switch changes (versions, the lane, config, components of other lanes and deleted ones).
pub fn contents_for_versioning(root_dir: &str, relative_path: &str, contents: Vec<u8>) -> Vec<u8> {
    if root_dir != WORKSPACE_ROOT_DIR || relative_path != ".bitmap" {
        return contents;
    }
    let text = String::from_utf8_lossy(&contents).to_string();
    normalize_bitmap_for_versioning(&text).map(String::into_bytes).unwrap_or(contents)
}

/// legacy normalizeBitmapContentForVersioning.
pub fn normalize_bitmap_for_versioning(raw: &str) -> Option<String> {
    let start = raw.find('{')?;
    let mut parsed: serde_json::Value = serde_json::from_str(&raw[start..]).ok()?;
    let map = parsed.as_object_mut()?;
    map.shift_remove("_bit_lane");
    map.shift_remove("$schema-version");
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(entry) = map.get_mut(&key).and_then(|e| e.as_object_mut()) else { continue };
        let removed = entry.get("config").and_then(|c| c.get("teambit.component/remove")).is_some_and(|r| r != "-" && r["removed"] == true);
        if entry.get("isAvailableOnCurrentLane") == Some(&serde_json::Value::Bool(false)) || removed {
            map.shift_remove(&key);
            continue;
        }
        entry.shift_remove("isAvailableOnCurrentLane");
        entry.shift_remove("onLanesOnly");
        if entry.contains_key("version") {
            entry.insert("version".into(), "".into());
        }
        if entry.contains_key("scope") || entry.contains_key("defaultScope") {
            let scope = entry.get("scope").and_then(|s| s.as_str()).filter(|s| !s.is_empty()).or_else(|| entry.get("defaultScope").and_then(|s| s.as_str())).unwrap_or("").to_string();
            entry.insert("scope".into(), scope.into());
            entry.shift_remove("defaultScope");
        }
        entry.shift_remove("config");
        entry.shift_remove("nextVersion");
    }
    Some(format!("{}{}", &raw[..start], crate::json::stringify_indent(&parsed, 4).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PDF whose first 512 bytes look like text (no NUL, few high bytes), with CR/LF bytes and NULs further in.
    fn tricky_pdf() -> Vec<u8> {
        let mut b = b"%PDF-1.6\r%\xe2\xe3\xcf\xd3\r\n".to_vec();
        while b.len() < 600 {
            b.extend_from_slice(b"1 0 obj\r\n<< /Type /Catalog /Pages 2 0 R >>\r\nendobj\r\n");
        }
        b.extend_from_slice(b"stream\r\n\x00\x01\x02\r\r\n\x0d\x0a\xff\x00endstream\r\n%%EOF\r");
        b
    }

    // isbinaryfile 4.0.6's own cases (test/index.test.ts), with synthetic stand-ins for its fixtures.

    #[test]
    fn a_binary_program_is_binary() {
        let mut elf = b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x03\x00\x3e\x00".to_vec();
        elf.extend((0u8..=255).cycle().take(1000));
        assert!(is_binary(&elf));
    }

    #[test]
    fn an_extensionless_script_is_text() {
        assert!(!is_binary(b"#!/usr/bin/env perl\r\nuse strict;\r\nprint \"hello\\n\";\r\n"));
    }

    #[test]
    fn russian_text_is_text() {
        assert!(!is_binary("Привет, мир! Это текстовый файл.\r\nВторая строка.\r\n".repeat(20).as_bytes()));
    }

    #[test]
    fn a_zero_byte_file_is_text() {
        assert!(!is_binary(b""));
    }

    #[test]
    fn a_gif_is_binary() {
        let mut gif = b"GIF89a\x10\x00\x10\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00!\xf9\x04".to_vec();
        gif.extend((0u8..=255).rev().cycle().take(600));
        assert!(is_binary(&gif));
    }

    #[test]
    fn utf8_lua_is_text() {
        assert!(!is_binary("-- ¿Qué tal? «ñandú» — 日本語\r\nlocal x = 'é'\r\nreturn x\r\n".repeat(10).as_bytes()));
    }

    #[test]
    fn a_pdf_is_binary_even_when_its_head_looks_like_text() {
        let pdf = tricky_pdf();
        assert!(is_binary(&pdf));
        // only the signature makes it binary: the same bytes without it read as text
        assert!(!is_binary(&pdf[5..512]));
    }

    // the rest of the algorithm, branch by branch

    #[test]
    fn boms_win_over_everything_after_them() {
        let junk: Vec<u8> = std::iter::repeat_n(0u8, 100).collect();
        for bom in [&[0xef, 0xbb, 0xbf][..], &[0x00, 0x00, 0xfe, 0xff], &[0xff, 0xfe, 0x00, 0x00], &[0x84, 0x31, 0x95, 0x33], &[0xfe, 0xff], &[0xff, 0xfe]] {
            assert!(!is_binary(&[bom, &junk].concat()), "{bom:x?}");
        }
        // the UTF-32 LE BOM is checked before %PDF-, UTF-16 after it (they can't overlap, but keep the order)
        assert!(!is_binary(b"\xff\xfe\x00\x00%PDF-"));
    }

    #[test]
    fn a_short_buffer_does_not_match_a_longer_bom() {
        // `ff fe 00` is no UTF-32 LE BOM (4 bytes needed) but is the UTF-16 LE one
        assert!(!is_binary(&[0xff, 0xfe, 0x00]));
        // `ef bb` alone: two suspicious bytes out of two
        assert!(is_binary(&[0xef, 0xbb]));
    }

    #[test]
    fn a_nul_within_512_bytes_is_binary_beyond_is_not() {
        let mut b = vec![b'a'; 511];
        b.push(0);
        assert!(is_binary(&b));
        let mut b = vec![b'a'; 512];
        b.push(0);
        b.extend_from_slice(b"\r\n");
        assert!(!is_binary(&b));
    }

    #[test]
    fn a_nul_right_after_a_utf8_lead_byte_is_skipped_like_the_original() {
        // `c3 00`: the lead byte's failed continuation check steps over the NUL and counts one suspicious byte
        let mut b = b"\xc3\x00".to_vec();
        b.extend(vec![b'a'; 98]);
        assert!(!is_binary(&b));
    }

    #[test]
    fn the_suspicious_ratio_is_more_than_ten_percent_of_the_bytes_read() {
        // 10 non-lead high bytes in 100: exactly 10% - text; 11 - binary
        let mut b = vec![b'a'; 90];
        b.extend([0xa9; 10]);
        assert!(!is_binary(&b));
        let mut b = vec![b'a'; 89];
        b.extend([0xa9; 11]);
        assert!(is_binary(&b));
        // over 512 bytes only the first 512 count: 51 of 512 is under 10%, 52 over, whatever follows
        let mut b = vec![0x01; 51];
        b.extend(vec![b'a'; 461]);
        b.extend(vec![0x01; 1000]);
        assert!(!is_binary(&b));
        let mut b = vec![0x01; 52];
        b.extend(vec![b'a'; 460]);
        assert!(is_binary(&b));
    }

    #[test]
    fn a_short_text_with_one_odd_byte_is_binary_like_the_original() {
        // 1 suspicious byte in 6 is over 10%: legacy keeps this file as is, so must bitx
        assert!(is_binary(b"caf\xe9\r\n"));
        assert_eq!(normalize_eol(b"caf\xe9\r\n".to_vec()), b"caf\xe9\r\n");
    }

    #[test]
    fn four_byte_utf8_counts_as_suspicious_like_the_original() {
        // isbinaryfile only knows 2- and 3-byte sequences: an emoji-only file reads as binary
        assert!(is_binary("😀".repeat(50).as_bytes()));
        assert!(!is_binary(format!("{}{}", "a".repeat(400), "😀").as_bytes()));
    }

    #[test]
    fn control_characters_7_to_14_and_del_are_text() {
        let b: Vec<u8> = (7u8..=14).chain([127]).cycle().take(300).collect();
        assert!(!is_binary(&b));
    }

    // normalize_eol: legacy's eol.lf

    #[test]
    fn a_pdf_keeps_its_line_endings() {
        let pdf = tricky_pdf();
        assert_eq!(normalize_eol(pdf.clone()), pdf);
    }

    #[test]
    fn text_line_endings_become_lf() {
        assert_eq!(normalize_eol(b"a\r\nb\rc\n\r\n\r".to_vec()), b"a\nb\nc\n\n\n");
        assert_eq!(normalize_eol(b"no cr\n".to_vec()), b"no cr\n");
    }

    #[test]
    fn invalid_utf8_text_with_a_cr_is_decoded_lossily_like_node() {
        // legacy round-trips the text through a JS string, so invalid bytes become U+FFFD - only when a CR changes it
        let text = |b: &[u8]| [&b"x".repeat(100)[..], b].concat();
        assert_eq!(normalize_eol(text(b"caf\xe9\r\n")), text("caf\u{fffd}\n".as_bytes()));
        assert_eq!(normalize_eol(text(b"caf\xe9\n")), text(b"caf\xe9\n"));
    }

    #[test]
    fn ordinary_text_normalizes_as_before_but_not_all_valid_utf8() {
        // ordinary source text (ASCII, 2- and 3-byte UTF-8) normalizes as before this port, so its hashes don't change
        let src = "export const a = 1;\r\n// é — 日本語\r\nexport const b = 2;\r".repeat(30);
        assert_eq!(normalize_eol(src.clone().into_bytes()), src.replace("\r\n", "\n").replace('\r', "\n").into_bytes());
        // but valid UTF-8 can read as binary, as in legacy, and then keeps its CRLF (a new hash against an older bitx):
        // 4-byte UTF-8 counts as 4 suspicious bytes - a dozen emoji in 512 bytes are more than 10%...
        let few = format!("{}{}\r\nend\r\n", "x".repeat(400), "😀".repeat(6));
        assert_eq!(normalize_eol(few.clone().into_bytes()), few.replace("\r\n", "\n").into_bytes());
        let many = format!("{}{}\r\nend\r\n", "x".repeat(400), "😀".repeat(12));
        assert_eq!(normalize_eol(many.clone().into_bytes()), many.into_bytes());
        // ...and so are C0 control bytes other than 7-14 (ESC included): 11 in 100
        let ctl = format!("{}{}\r\n", "a".repeat(87), "\x1b".repeat(11));
        assert_eq!(normalize_eol(ctl.clone().into_bytes()), ctl.into_bytes());
        let ctl = format!("{}{}\r\n", "a".repeat(88), "\x1b".repeat(10));
        assert_eq!(normalize_eol(ctl.clone().into_bytes()), ctl.replace("\r\n", "\n").into_bytes());
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Parity with legacy, enforced: testdata/isbinaryfile-4.0.6.json holds inputs and what the real isbinaryfile 4.0.6
    /// (`isBinaryFileSync`) and legacy's `eol.lf` made of them (`out`: null when unchanged) - BOMs, `%PDF-`, NULs and
    /// UTF-8 sequences at the 512-byte boundary, the 10% threshold, emoji, control bytes, invalid UTF-8 and random
    /// buffers. To regenerate it (or extend the cases), from that directory:
    /// `node gen-isbinaryfile-fixture.cjs <legacy Bit's node_modules/isbinaryfile> > isbinaryfile-4.0.6.json`.
    #[test]
    fn matches_isbinaryfile_and_legacy_eol_lf() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("testdata/isbinaryfile-4.0.6.json")).unwrap();
        assert!(cases.len() >= 300);
        for c in &cases {
            let name = c["name"].as_str().unwrap();
            let input = unhex(c["in"].as_str().unwrap());
            assert_eq!(is_binary(&input), c["binary"].as_bool().unwrap(), "is_binary: {name}");
            let expected = c["out"].as_str().map(unhex).unwrap_or_else(|| input.clone());
            assert_eq!(normalize_eol(input), expected, "normalize_eol: {name}");
        }
    }
}
