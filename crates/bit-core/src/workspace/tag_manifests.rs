//! What a manifest-mode tag wrote into the manifests (each tagged package's version, the pins on it, Cargo.lock),
//! kept in the scope until the tag is exported, so `bitx reset` (`reset --soft` for a soft tag's) can put the files
//! back. One record per tag: the versions it made (with each package's manifest version before and after) and every
//! file it edited, before and after.
//!
//! A reset undoes exactly the lines the tag changed, and only those still as the tag left them: each file's current
//! lines are matched with the tag's `after`, and a matched line the tag changed goes back to its `before`. A line
//! changed since - a pin set on purpose, a version bumped by hand - stays, and is reported; lines added since stay.
//! A reset of part of a tag's packages undoes only the lines their version write touches (the package's version, the
//! pins on it, its lock entries). A record keeps the entries of versions already exported while any of its versions
//! isn't, so a tag's lines for an exported package are never undone with the rest.
//!
//! Reads and writes of the records file happen under [`lock`]; the files a reset puts back are handed to the
//! caller, to write in the same transaction as the reset itself.

use super::manifest_version;
use super::BitMap;
use crate::models::ComponentId;
use crate::repo::Repository;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const FILE: &str = "tag-manifests.json";
const LOCK: &str = ".tag-manifests.lock";

/// A tagged package, for its record: (component, the Version's hash - none for a soft tag -, its manifest version
/// before the tag, the tag's version)
pub struct Tagged {
    pub id: ComponentId,
    pub hash: String,
    pub from: Option<String>,
    pub to: String,
}

/// The records file's lock, held from reading the records until the transaction writing them commits (released
/// when dropped). Another bitx holding it for over a second is said on stderr. None where the filesystem can't lock.
pub fn lock(scope_path: &Path) -> Option<std::fs::File> {
    let path = scope_path.join(LOCK);
    let f = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path).ok()?;
    let what = "the tag records' lock";
    if crate::diag::lock::flock(&f, &path, what, Some(std::time::Duration::from_secs(1)), || {}).ok()? {
        return Some(f);
    }
    let pid = crate::diag::lock::holder(&path).map(|p| format!(" (pid {p})")).unwrap_or_default();
    eprintln!("waiting for another bitx{pid} to finish with {}", path.display());
    crate::diag::lock::flock(&f, &path, what, None, || {}).ok()?.then_some(f)
}

/// The versions not on their remote yet - main's and the current lane's (`export::staged`) - what a reset can still
/// undo. None when they can't be listed (nothing is pruned then).
pub fn staged_versions(repo: &Repository, bitmap: &BitMap) -> Option<HashSet<String>> {
    let mut out: HashSet<String> = crate::export::staged(repo, bitmap, None).ok()?.into_iter().flat_map(|s| s.versions).collect();
    if let Some(l) = bitmap.lane_id().and_then(|l| crate::heads::LaneId::parse(&l)) {
        if let Some(lane) = crate::heads::Lane::load(repo, &l).ok().flatten() {
            out.extend(crate::export::staged(repo, bitmap, Some(&lane)).ok()?.into_iter().flat_map(|s| s.versions));
        }
    }
    Some(out)
}

/// The records file after a tag (`soft`: a soft tag, whose versions don't exist yet): its record added when it edited
/// files. A tag making a soft tag real takes over that soft tag's records (its versions get the new hashes: a reset of
/// the tag puts back what the soft tag wrote too - the tag itself writes nothing more). A record goes once none of its
/// versions can be reset any more: none is in `staged` (the versions not exported, see [`staged_versions`]; None:
/// nothing pruned) and no soft tag of it is pending. (path, content) to write with the tag; None when nothing changed.
pub fn record(scope_path: &Path, root: &Path, bitmap: &BitMap, written: &manifest_version::Written, tagged: &[Tagged], staged: Option<&HashSet<String>>, soft: bool) -> Result<Option<(PathBuf, String)>> {
    let path = scope_path.join(FILE);
    let loaded = load(&path);
    let mut records = loaded.clone();
    if !soft {
        for r in records.iter_mut() {
            for v in r["versions"].as_array_mut().into_iter().flatten() {
                if v["soft"] != true {
                    continue;
                }
                let Some(t) = tagged.iter().find(|t| same_id(v, &t.id)) else { continue };
                if let Some(o) = v.as_object_mut() {
                    o.shift_remove("soft");
                    o.insert("hash".into(), json!(t.hash));
                }
            }
        }
    }
    if let Some(staged) = staged {
        let new: HashSet<&str> = tagged.iter().map(|t| t.hash.as_str()).filter(|h| !h.is_empty()).collect();
        let soft_pending = |v: &Value| bitmap.entries.iter().any(|e| same_id(v, &e.id()) && e.next_version().is_some());
        records.retain(|r| {
            versions(r).any(|v| {
                let h = v["hash"].as_str().unwrap_or_default();
                if v["soft"] == true { soft_pending(v) } else { staged.contains(h) || new.contains(h) }
            })
        });
    }
    if !written.files.is_empty() {
        let mut files = serde_json::Map::new();
        for (p, after) in &written.files {
            let before = written.before.iter().find(|(b, _)| b == p).map(|(_, c)| c.clone()).unwrap_or_default();
            files.insert(rel(root, p), json!({ "before": before, "after": after }));
        }
        let versions: Vec<Value> = tagged
            .iter()
            .map(|t| {
                let mut v = json!({ "id": { "scope": t.id.scope, "name": t.id.name }, "hash": t.hash, "from": t.from, "to": t.to });
                if soft {
                    v["soft"] = json!(true);
                }
                v
            })
            .collect();
        records.push(json!({ "versions": versions, "files": files }));
    }
    if records == loaded {
        return Ok(None);
    }
    Ok(Some((path, render(&records)?)))
}

#[derive(Debug, Default)]
pub struct Restored {
    /// files put back (workspace-relative)
    pub files: Vec<String>,
    /// packages whose manifest version was changed since the tag, left as they are: (component, the version there)
    pub kept: Vec<(ComponentId, String)>,
    /// lines the tag wrote that were changed since, left as they are: (file, the tag's line)
    pub kept_lines: Vec<(String, String)>,
    /// what to write, in the reset's transaction: the files put back, and the records file
    pub writes: Vec<(PathBuf, String)>,
}

/// For a reset of the versions `removed` (their hashes): the manifests as before the tags that made them.
pub fn restore(scope_path: &Path, root: &Path, bitmap: &BitMap, removed: &HashSet<String>) -> Result<Restored> {
    restore_where(scope_path, root, bitmap, &|v: &Value| v["soft"] != true && removed.contains(v["hash"].as_str().unwrap_or_default()))
}

/// For `bitx reset --soft` dropping the soft tags of `ids`: the manifests as before those soft tags.
pub fn restore_soft(scope_path: &Path, root: &Path, bitmap: &BitMap, ids: &[ComponentId]) -> Result<Restored> {
    restore_where(scope_path, root, bitmap, &|v: &Value| v["soft"] == true && ids.iter().any(|id| same_id(v, id)))
}

/// The manifests as before the tags of the record entries `undone` matches (those entries leave the records):
/// computed in memory, nothing written.
fn restore_where(scope_path: &Path, root: &Path, bitmap: &BitMap, undone: &dyn Fn(&Value) -> bool) -> Result<Restored> {
    let path = scope_path.join(FILE);
    let mut records = load(&path);
    let mut out = Restored::default();
    if records.is_empty() {
        return Ok(out);
    }
    // the files as put back so far (each record starts from what the later ones left)
    let mut overlay: BTreeMap<PathBuf, String> = BTreeMap::new();
    let current = |overlay: &BTreeMap<PathBuf, String>, p: &Path| overlay.get(p).cloned().or_else(|| std::fs::read_to_string(p).ok());
    // each package's manifest version as put back so far (read from its manifest at first)
    let mut versions_now: HashMap<ComponentId, Option<String>> = HashMap::new();
    // (a kept package's own version line: reported once, as the package's)
    let mut kept_own: Vec<(String, String)> = Vec::new();
    let mut touched = false;
    // the latest tag first: each puts its files back to what the one before it left
    for r in records.iter_mut().rev() {
        let hit = versions(r).filter(|v| undone(v)).count();
        if hit == 0 {
            continue;
        }
        touched = true;
        let whole = hit == versions(r).count();
        // each reset package whose manifest still says the tag's version (or the one before): its version write, which
        // says which lines are its own in a tag of several packages
        let mut back: Vec<(ComponentId, String)> = Vec::new();
        for v in versions(r).filter(|v| undone(v)) {
            let (Some(scope), Some(name), Some(to)) = (v["id"]["scope"].as_str(), v["id"]["name"].as_str(), v["to"].as_str()) else { continue };
            let id = ComponentId::new(scope, name);
            let Some(dir) = bitmap.entries.iter().find(|e| e.id() == id).map(|e| e.root_dir().to_string()) else { continue };
            let now = versions_now.entry(id.clone()).or_insert_with(|| manifest_version::read(root, &dir)).clone();
            let Some(from) = v["from"].as_str() else { continue };
            match now.as_deref() {
                Some(n) if n == to || n == from => {
                    if from != to {
                        back.push((id.clone(), from.to_string()));
                    }
                    versions_now.insert(id, Some(from.to_string()));
                }
                Some(n) => {
                    kept_own.push((dir.clone(), to.to_string()));
                    if !out.kept.iter().any(|(k, _)| *k == id) {
                        out.kept.push((id, n.to_string()));
                    }
                }
                None => {}
            }
        }
        // (a part of the tag: only the lines its packages' version write changes)
        let partial = if whole { None } else { Some(manifest_version::write_over(root, bitmap, &back, &overlay)?) };
        for (relp, f) in r["files"].as_object().into_iter().flatten() {
            let p = root.join(relp);
            let (Some(before), Some(after)) = (f["before"].as_str(), f["after"].as_str()) else { continue };
            let Some(now) = current(&overlay, &p) else { continue };
            let only: Option<Vec<&str>> = match &partial {
                None => None,
                Some(w) => match w.files.iter().find(|(wp, _)| *wp == p) {
                    Some((_, c)) => Some(c.split_inclusive('\n').collect()),
                    None => continue,
                },
            };
            let (undone_text, kept) = undo_lines(before, after, &now, only.as_deref());
            for line in kept {
                let k = (relp.clone(), line);
                if !out.kept_lines.contains(&k) {
                    out.kept_lines.push(k);
                }
            }
            if undone_text != now {
                overlay.insert(p, undone_text);
            }
        }
        if let Some(vs) = r["versions"].as_array_mut() {
            vs.retain(|v| !undone(v));
        }
    }
    if !touched {
        return Ok(out);
    }
    let in_dir = |f: &str, dir: &str| Path::new(f).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default() == if dir == "." { "" } else { dir };
    out.kept_lines.retain(|(f, l)| !kept_own.iter().any(|(dir, to)| in_dir(f, dir) && l.contains(to.as_str())));
    for (p, content) in overlay {
        if std::fs::read_to_string(&p).ok().as_deref() != Some(content.as_str()) {
            out.files.push(rel(root, &p));
            out.writes.push((p, content));
        }
    }
    records.retain(|r| versions(r).next().is_some());
    out.writes.push((path, render(&records)?));
    out.files.sort();
    Ok(out)
}

/// `now` with the tag's line changes (`before` → `after`) undone where its lines are still as the tag left them. A
/// line the tag changed is found in `now` by its text (indentation and a trailing comma aside) and where it is: the
/// same enclosing section, and for a bare `version` line the same line before it (the crate in Cargo.lock, the
/// artifact in a pom) - the line a common subsequence pairs it with, else the one line of `now` like it anywhere (a
/// line moved since). Found, it goes back to its `before`; `only` (a part of a tag: `now` with that part's version
/// write applied, line for line): to that write's line, where the write changes it. Returns the text, and the lines
/// kept: the tag's changed lines not found (changed since), and for a part of the tag, the lines its write would
/// change that aren't the tag's (a pin set since).
fn undo_lines(before: &str, after: &str, now: &str, only: Option<&[&str]>) -> (String, Vec<String>) {
    let b: Vec<&str> = before.split_inclusive('\n').collect();
    let a: Vec<&str> = after.split_inclusive('\n').collect();
    let n: Vec<&str> = now.split_inclusive('\n').collect();
    // the tag edits versions within lines: its before and after line up line for line (a version write too: one that
    // doesn't line up is left alone)
    if a.len() != b.len() || only.is_some_and(|o| o.len() != n.len()) {
        return (now.to_string(), Vec::new());
    }
    let changed: Vec<usize> = (0..a.len()).filter(|&j| a[j] != b[j]).collect();
    let (ia, inow): (Vec<Place>, Vec<Place>) = ((0..a.len()).map(|k| identity(&a, k)).collect(), (0..n.len()).map(|k| identity(&n, k)).collect());
    // how many lines of a file have a line's text in its section (and block source)
    let counts = |lines: &[&str], ids: &[Place]| {
        let mut c: HashMap<(String, String, String), usize> = HashMap::new();
        for (k, l) in lines.iter().enumerate() {
            *c.entry((norm(l).to_string(), ids[k].section.clone(), ids[k].source.clone())).or_default() += 1;
        }
        c
    };
    let (ca, cn) = (counts(&a, &ia), counts(&n, &inow));
    let one = |c: &HashMap<(String, String, String), usize>, l: &str, p: &Place| c.get(&(norm(l).to_string(), p.section.clone(), p.source.clone())) == Some(&1);
    // the same text in the same section (and block source and owner), and after the same line - or, a line added
    // just above it since, the only line like it in its section in both
    let same = |j: usize, i: usize| {
        norm(a[j]) == norm(n[i])
            && ia[j].section == inow[i].section
            && ia[j].source == inow[i].source
            && ia[j].owner == inow[i].owner
            && (ia[j].prev == inow[i].prev || (one(&ca, a[j], &ia[j]) && one(&cn, n[i], &inow[i])))
    };
    // each changed line of the tag's: the line of now it is
    let mut at: Vec<Option<usize>> = vec![None; a.len()];
    let mut taken = vec![false; n.len()];
    for (i, m) in match_lines(&a, &n).into_iter().enumerate() {
        if let Some(j) = m.filter(|&j| a[j] != b[j] && same(j, i)) {
            at[j] = Some(i);
            taken[i] = true;
        }
    }
    let unfound: Vec<usize> = changed.iter().copied().filter(|&j| at[j].is_none()).collect();
    for &j in &unfound {
        let like: Vec<usize> = (0..n.len()).filter(|&i| !taken[i] && same(j, i)).collect();
        // (one only: two tag lines alike can't tell which is which)
        let twins = unfound.iter().filter(|&&k| k != j && norm(a[k]) == norm(a[j]) && ia[k] == ia[j]).count();
        if like.len() == 1 && twins == 0 {
            at[j] = Some(like[0]);
            taken[like[0]] = true;
        }
    }
    let mut lines: Vec<String> = n.iter().map(|l| l.to_string()).collect();
    let mut kept: Vec<String> = Vec::new();
    for &j in &changed {
        match (at[j], only) {
            (Some(i), Some(o)) if o[i] != n[i] => lines[i] = o[i].to_string(),
            (Some(_), Some(_)) => {}
            (Some(i), None) => lines[i] = adapt(b[j], a[j], n[i]),
            (None, None) => kept.push(norm(a[j]).to_string()),
            (None, Some(_)) => {}
        }
    }
    if let Some(o) = only {
        kept.extend((0..n.len()).filter(|&i| o[i] != n[i] && !taken[i]).map(|i| norm(n[i]).to_string()));
    }
    (lines.concat(), kept)
}

/// A line without its indentation, line end and trailing comma.
fn norm(line: &str) -> &str {
    line.trim().trim_end_matches(',').trim_end()
}

/// `before` for the tag's line `after`, as `now` has it (its indentation and trailing comma).
fn adapt(before: &str, after: &str, now: &str) -> String {
    if now == after {
        return before.to_string();
    }
    now.replacen(norm(after), norm(before), 1)
}

/// Where a line is: its enclosing section (the nearest open `{` / `[` or `[table]` above it, nested blocks skipped)
/// and, for a line setting a bare `version`, the line before it (what the version is of), its TOML block's
/// `source` line (Cargo.lock: a registry crate and a local one of the same name are different blocks) and its owner:
/// the block's `name = …` line in TOML, the element's `<artifactId>` in XML (a pom has no sections, and every
/// Cargo.lock block is in `[[package]]`: the owner tells one package's version line from another's).
#[derive(PartialEq)]
struct Place {
    section: String,
    prev: String,
    source: String,
    owner: String,
}

fn identity(lines: &[&str], k: usize) -> Place {
    let t = norm(lines[k]);
    let key = if t.starts_with('<') { t[1..].split(['>', ' ']).next().unwrap_or("") } else { t.split([':', '=']).next().unwrap_or("") };
    let generic = key.trim().trim_matches(|c| c == '"' || c == '\'' || c == '{').eq_ignore_ascii_case("version");
    let prev = if generic { lines[..k].iter().rev().map(|l| norm(l)).find(|l| !l.is_empty()).unwrap_or("").to_string() } else { String::new() };
    // the block's `source = …` and `name = …` (a TOML block: from its `[header]` to the next one, blank lines in it)
    let toml_key = |l: &str| l.split_once('=').map(|(key, _)| key.trim().to_string());
    let mut source = String::new();
    let mut owner = String::new();
    if generic && t.contains('=') {
        let block = lines[..k].iter().rev().map(|l| norm(l)).take_while(|l| !l.starts_with('[')).chain(lines[k + 1..].iter().map(|l| norm(l)).take_while(|l| !l.starts_with('[')));
        for l in block {
            match toml_key(l).as_deref() {
                Some("source") => source = l.to_string(),
                Some("name") if owner.is_empty() => owner = l.to_string(),
                _ => {}
            }
        }
    } else if generic && t.starts_with('<') {
        owner = xml_owner(lines, k);
    }
    let mut depth = 0usize;
    let mut section = String::new();
    for l in lines[..k].iter().rev() {
        let l = norm(l);
        if l.is_empty() {
            continue;
        }
        if l.starts_with('}') || (l.starts_with(']') && !l.ends_with('[')) {
            depth += 1;
        } else if l.ends_with('{') || l.ends_with('[') {
            if depth == 0 {
                section = l.to_string();
                break;
            }
            depth -= 1;
        } else if depth == 0 && l.starts_with('[') && l.ends_with(']') {
            section = l.to_string();
            break;
        }
    }
    Place { section, prev, source, owner }
}

/// The `<artifactId>` of the element a pom's version line `k` is directly in (nested elements skipped), before its
/// `<version>` or after it, read tag by tag (a compact pom: `<dependency><artifactId>x</artifactId>` on one line);
/// empty for none.
fn xml_owner(lines: &[&str], k: usize) -> String {
    let line = lines[k];
    let at = line.find("<version").unwrap_or(0);
    let past = line[at..].find("</version>").map(|e| at + e + "</version>".len()).unwrap_or(line.len());
    // a line's tags: where each ends, its name, and whether it opens (Some(true)), closes (Some(false)) or neither
    let tags = |l: &str| -> Vec<(usize, String, Option<bool>)> {
        let mut out = Vec::new();
        let mut rest = 0;
        while let Some(o) = l[rest..].find('<') {
            let st = rest + o;
            let Some(e) = l[st..].find('>') else { break };
            let en = st + e + 1;
            let tag = &l[st..en];
            let kind = if tag.starts_with("<?") || tag.starts_with("<!") || tag.ends_with("/>") {
                None
            } else {
                Some(!tag.starts_with("</"))
            };
            let name = tag.trim_start_matches(['<', '/']).split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().unwrap_or("").to_string();
            out.push((en, name, kind));
            rest = en;
        }
        out
    };
    let value = |l: &str, en: usize| l[en..].split('<').next().unwrap_or("").trim().to_string();
    let mut depth = 0usize;
    let before = std::iter::once(&line[..at]).chain(lines[..k].iter().rev().copied());
    // (up to the element's start: an artifactId after the version is looked for next)
    'back: for l in before {
        for (en, name, kind) in tags(l).into_iter().rev() {
            match kind {
                Some(false) => depth += 1,
                Some(true) if depth == 0 => break 'back,
                Some(true) => {
                    depth -= 1;
                    if depth == 0 && name == "artifactId" {
                        return value(l, en);
                    }
                }
                None => {}
            }
        }
    }
    let mut depth = 0usize;
    let after = std::iter::once(&line[past..]).chain(lines[k + 1..].iter().copied());
    for l in after {
        for (en, name, kind) in tags(l) {
            match kind {
                Some(true) if depth == 0 && name == "artifactId" => return value(l, en),
                Some(true) => depth += 1,
                Some(false) if depth == 0 => return String::new(),
                Some(false) => depth -= 1,
                None => {}
            }
        }
    }
    String::new()
}

/// For each line of `n`, the line of `a` it's matched with (a longest common subsequence; the common start and end
/// first). A middle too large to compare is left unmatched.
fn match_lines(a: &[&str], n: &[&str]) -> Vec<Option<usize>> {
    let mut out = vec![None; n.len()];
    let mut pre = 0;
    while pre < a.len() && pre < n.len() && a[pre] == n[pre] {
        out[pre] = Some(pre);
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < n.len() - pre && a[a.len() - 1 - suf] == n[n.len() - 1 - suf] {
        out[n.len() - 1 - suf] = Some(a.len() - 1 - suf);
        suf += 1;
    }
    let (am, nm) = (&a[pre..a.len() - suf], &n[pre..n.len() - suf]);
    if am.is_empty() || nm.is_empty() || am.len().saturating_mul(nm.len()) > 4_000_000 {
        return out;
    }
    // lcs[i][j]: the longest common subsequence of am[i..] and nm[j..]
    let w = nm.len() + 1;
    let mut lcs = vec![0u32; (am.len() + 1) * w];
    for i in (0..am.len()).rev() {
        for j in (0..nm.len()).rev() {
            lcs[i * w + j] = if am[i] == nm[j] { lcs[(i + 1) * w + j + 1] + 1 } else { lcs[(i + 1) * w + j].max(lcs[i * w + j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < am.len() && j < nm.len() {
        if am[i] == nm[j] {
            out[pre + j] = Some(pre + i);
            i += 1;
            j += 1;
        } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}


fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

fn render(records: &[Value]) -> Result<String> {
    Ok(format!("{}\n", crate::json::stringify_indent(&Value::Array(records.to_vec()), 2)?))
}

fn same_id(v: &Value, id: &ComponentId) -> bool {
    v["id"]["scope"] == id.scope.as_str() && v["id"]["name"] == id.name.as_str()
}

fn load(path: &Path) -> Vec<Value> {
    crate::repo::read_json_opt(path).ok().flatten().and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn versions(r: &Value) -> impl Iterator<Item = &Value> {
    r["versions"].as_array().into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::undo_lines;

    #[test]
    fn a_tag_line_still_as_written_goes_back() {
        let (t, kept) = undo_lines("v = 1\npin = 1\n", "v = 2\npin = 2\n", "v = 2\npin = 2\nnew = 1\n", None);
        assert_eq!(t, "v = 1\npin = 1\nnew = 1\n");
        assert!(kept.is_empty());
    }

    #[test]
    fn a_line_changed_since_stays_and_is_reported() {
        let (t, kept) = undo_lines("v = 1\npin = 1\n", "v = 2\npin = 2\n", "v = 2\npin = 0\n", None);
        assert_eq!(t, "v = 1\npin = 0\n");
        assert_eq!(kept, vec!["pin = 2".to_string()]);
    }

    #[test]
    fn a_part_of_the_tag_keeps_another_packages_version_on_a_shared_line() {
        // money reset, tax still tagged: the write's line, not the whole line from before the tag
        let only = ["deps = [\"money==1.2.0\", \"tax==0.1.1\"]\n"];
        let (t, _) = undo_lines("deps = [\"money==1.2.0\", \"tax==0.1.0\"]\n", "deps = [\"money==1.2.1\", \"tax==0.1.1\"]\n", "deps = [\"money==1.2.1\", \"tax==0.1.1\"]\n", Some(&only));
        assert_eq!(t, "deps = [\"money==1.2.0\", \"tax==0.1.1\"]\n");
    }

    #[test]
    fn a_version_line_with_a_twin_elsewhere_is_only_undone_in_its_place() {
        let before = "[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n\n[[package]]\nname = \"zz\"\nversion = \"0.3.2\"\n";
        let after = "[[package]]\nname = \"x\"\nversion = \"0.3.2\"\n\n[[package]]\nname = \"zz\"\nversion = \"0.3.2\"\n";
        // x bumped by hand since
        let now = "[[package]]\nname = \"x\"\nversion = \"0.4.0\"\n\n[[package]]\nname = \"zz\"\nversion = \"0.3.2\"\n";
        let (t, kept) = undo_lines(before, after, now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["version = \"0.3.2\"".to_string()]);
    }

    #[test]
    fn a_line_moved_since_still_goes_back() {
        let before = "{\n  \"deps\": {\n    \"a\": \"1.4.2\",\n    \"c\": \"3.0.0\"\n  }\n}\n";
        let after = "{\n  \"deps\": {\n    \"a\": \"1.4.3\",\n    \"c\": \"3.0.1\"\n  }\n}\n";
        let now = "{\n  \"deps\": {\n    \"c\": \"3.0.1\",\n    \"a\": \"1.4.3\"\n  }\n}\n";
        let (t, kept) = undo_lines(before, after, now, None);
        assert_eq!(t, "{\n  \"deps\": {\n    \"c\": \"3.0.0\",\n    \"a\": \"1.4.2\"\n  }\n}\n");
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn a_key_added_above_a_version_line_since_still_lets_it_go_back() {
        let before = "{\n  \"name\": \"a\",\n  \"version\": \"1.4.2\"\n}\n";
        let after = "{\n  \"name\": \"a\",\n  \"version\": \"1.4.3\"\n}\n";
        let now = "{\n  \"name\": \"a\",\n  \"description\": \"the a\",\n  \"version\": \"1.4.3\"\n}\n";
        let (t, kept) = undo_lines(before, after, now, None);
        assert_eq!(t, "{\n  \"name\": \"a\",\n  \"description\": \"the a\",\n  \"version\": \"1.4.2\"\n}\n");
        assert!(kept.is_empty(), "{kept:?}");
        // a TOML dependency table, features added between its path and version
        let before = "[dependencies.x]\npath = \"../x\"\nversion = \"0.3.1\"\n";
        let after = "[dependencies.x]\npath = \"../x\"\nversion = \"0.3.2\"\n";
        let now = "[dependencies.x]\npath = \"../x\"\nfeatures = [\"f\"]\nversion = \"0.3.2\"\n";
        let (t, kept) = undo_lines(before, after, now, None);
        assert_eq!(t, "[dependencies.x]\npath = \"../x\"\nfeatures = [\"f\"]\nversion = \"0.3.1\"\n");
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn a_crate_of_the_same_name_from_another_source_is_left_alone() {
        let reg = "[[package]]\nname = \"x\"\nversion = \"0.3.2\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        let before = format!("[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n\n{reg}");
        let after = format!("[[package]]\nname = \"x\"\nversion = \"0.3.2\"\n\n{reg}");
        // the local x bumped by hand since, and reordered after the registry one
        let now = format!("{reg}\n[[package]]\nname = \"x\"\nversion = \"0.4.0\"\n");
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["version = \"0.3.2\"".to_string()]);
    }

    #[test]
    fn another_artifacts_version_line_in_a_pom_is_left_alone() {
        let dep = |a: &str, v: &str| format!("<dependency>\n<artifactId>{a}</artifactId>\n<version>{v}</version>\n</dependency>\n");
        let pom = |deps: &str| format!("<project>\n<dependencies>\n{deps}</dependencies>\n</project>\n");
        let (before, after) = (pom(&dep("money", "0.3.1")), pom(&dep("money", "0.3.2")));
        // money set by hand since, and guava added at the tag's version
        let now = pom(&format!("{}{}", dep("money", "0.4.0"), dep("guava", "0.3.2")));
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["<version>0.3.2</version>".to_string()]);
        // a line added above the version since still lets it go back
        let now = pom("<dependency>\n<artifactId>money</artifactId>\n<scope>test</scope>\n<version>0.3.2</version>\n</dependency>\n");
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now.replace("0.3.2", "0.3.1"));
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn another_artifacts_version_line_in_a_compact_pom_is_left_alone() {
        let pom = |deps: &str| format!("<project>\n<dependencies>\n{deps}</dependencies>\n</project>\n");
        let dep = |a: &str, v: &str| format!("<dependency><artifactId>{a}</artifactId>\n<version>{v}</version>\n</dependency>\n");
        let (before, after) = (pom(&dep("money", "0.3.1")), pom(&dep("money", "0.3.2")));
        let now = pom(&format!("{}{}", dep("money", "0.4.0"), dep("guava", "0.3.2")));
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["<version>0.3.2</version>".to_string()]);
        // the version and its element's end on one line
        let dep = |a: &str, v: &str| format!("<dependency><artifactId>{a}</artifactId>\n<version>{v}</version></dependency>\n");
        let (before, after) = (pom(&dep("money", "0.3.1")), pom(&dep("money", "0.3.2")));
        let now = pom(&format!("{}{}", dep("money", "0.4.0"), dep("guava", "0.3.2")));
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["<version>0.3.2</version></dependency>".to_string()]);
        // a dependency on one line: its artifact is in the line itself
        let dep = |a: &str, v: &str| format!("<dependency><artifactId>{a}</artifactId><version>{v}</version></dependency>\n");
        let (before, after) = (pom(&dep("money", "0.3.1")), pom(&dep("money", "0.3.2")));
        let now = pom(&format!("{}{}", dep("money", "0.4.0"), dep("guava", "0.3.2")));
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now);
        assert_eq!(kept.len(), 1, "{kept:?}");
        // still as the tag left it, with a dependency added since: back
        let now = pom(&format!("{}{}", dep("money", "0.3.2"), dep("guava", "0.3.2")));
        let (t, _) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, pom(&format!("{}{}", dep("money", "0.3.1"), dep("guava", "0.3.2"))));
    }

    #[test]
    fn a_pom_artifact_after_its_version_owns_it() {
        let pom = |deps: &str| format!("<project>\n<artifactId>billing</artifactId>\n<dependencies>\n{deps}</dependencies>\n</project>\n");
        let dep = |a: &str, v: &str| format!("<dependency>\n<version>{v}</version>\n<exclusions>\n<exclusion><artifactId>junit</artifactId></exclusion>\n</exclusions>\n<artifactId>{a}</artifactId>\n</dependency>\n");
        let (before, after) = (pom(&dep("money", "0.3.1")), pom(&dep("money", "0.3.2")));
        let now = pom(&format!("{}{}", dep("money", "0.4.0"), dep("guava", "0.3.2")));
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["<version>0.3.2</version>".to_string()]);
        // unedited, with a dependency added since: back
        let now = pom(&format!("{}{}", dep("money", "0.3.2"), dep("guava", "0.3.2")));
        let (t, kept) = undo_lines(&before, &after, &now, None);
        assert_eq!(t, pom(&format!("{}{}", dep("money", "0.3.1"), dep("guava", "0.3.2"))));
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn a_blank_line_between_a_packages_name_and_version_keeps_its_owner() {
        let before = "[package]\nname = \"x\"\n\nversion = \"0.3.1\"\nedition = \"2021\"\n";
        let after = before.replace("0.3.1", "0.3.2");
        // the blank line gone since
        let now = after.replace("\n\nversion", "\nversion");
        let (t, kept) = undo_lines(before, &after, &now, None);
        assert_eq!(t, now.replace("0.3.2", "0.3.1"));
        assert!(kept.is_empty(), "{kept:?}");
        let before = "[project]\nname = \"acme\"\n\nversion = \"1.2.0\"\n";
        let after = before.replace("1.2.0", "1.2.1");
        // a key in place of the blank line since
        let now = after.replace("\n\nversion", "\nreadme = \"README.md\"\nversion");
        let (t, kept) = undo_lines(before, &after, &now, None);
        assert_eq!(t, now.replace("1.2.1", "1.2.0"));
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn another_crates_version_line_in_a_cargo_lock_is_left_alone() {
        let before = "[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n";
        let after = "[[package]]\nname = \"x\"\nversion = \"0.3.2\"\n";
        let now = "[[package]]\nname = \"w\"\nversion = \"0.3.2\"\n\n[[package]]\nname = \"x\"\nversion = \"0.4.0\"\n";
        let (t, kept) = undo_lines(before, after, now, None);
        assert_eq!(t, now);
        assert_eq!(kept, vec!["version = \"0.3.2\"".to_string()]);
    }

    #[test]
    fn a_part_of_the_tag_undoes_only_the_lines_its_write_changes() {
        // the part's write changes line 0 back; line 1 is another package's
        let only = ["v = 1\n", "pin = 2\n"];
        let (t, _) = undo_lines("v = 1\npin = 1\n", "v = 2\npin = 2\n", "v = 2\npin = 2\n", Some(&only));
        assert_eq!(t, "v = 1\npin = 2\n");
    }
}
