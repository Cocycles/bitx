//! The build's preview (legacy's GeneratePreview, its component strategy), for `bitx sign`: per component, the link
//! file legacy writes into its dist (`preview-<timestamp>.js`: each preview's compiled files - compositions, then
//! the overview - with the compositions' metadata), then the env's own bundler in production from its package
//! (`ui/preview_host.js`, build mode: no Bit runtime) on legacy's targets; the bundles become the component's
//! `preview-component` artifact (`artifacts/preview/…`). Envs whose preview isn't in their own package (the core
//! envs, aspect-based envs: Bit's webpack aspect) aren't built here yet.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::models::{ext_id, ComponentId, Version};
use crate::repo::Repository;
use crate::workspace::Workspace;

/// Each component's preview artifact files (`artifacts/preview/<path>`, bytes), or why its preview failed.
pub type Built = HashMap<ComponentId, std::result::Result<Vec<(String, Vec<u8>)>, String>>;

/// Whether bitx builds this env's preview natively: an env whose preview is in its own package (a `*.bit-env.js`), not
/// a core env or an aspect-based one.
pub fn env_supported(base: &Value) -> bool {
    base["coreReactDir"].is_null()
        && base["aspectEnvDir"].is_null()
        && base["envMain"].as_str().is_some_and(|m| !m.is_empty())
}

pub fn build(
    ws: &Workspace,
    repo: &Repository,
    versions: &[(ComponentId, String)],
) -> Result<Built> {
    let bitmap = ws.bitmap()?;
    let nm = ws.root.join("node_modules");
    let mut out: Built = HashMap::new();
    let mut by_env: Vec<(String, Vec<(ComponentId, String)>)> = Vec::new();
    for (id, hash) in versions {
        let env = Version::load(repo, hash)?
            .and_then(|v| v.env())
            .unwrap_or_else(|| "teambit.harmony/node".into());
        match by_env.iter_mut().find(|(e, _)| *e == env) {
            Some((_, v)) => v.push((id.clone(), hash.clone())),
            None => by_env.push((env, vec![(id.clone(), hash.clone())])),
        }
    }
    for (env, comps) in by_env {
        let (env_id, ver) = env
            .rsplit_once('@')
            .map(|(i, v)| (i.to_string(), v.to_string()))
            .unwrap_or((env.clone(), String::new()));
        let base = crate::defender::env_job_base(ws, &nm, &bitmap, &env_id, &ver)
            .map_err(|why| anyhow!(why));
        let env_dir = match &base {
            Ok(b) if env_supported(b) => {
                package_dir_of(Path::new(b["envMain"].as_str().unwrap_or_default()))
            }
            _ => None,
        };
        // (an env whose preview isn't native yet: no result - the sign lists its GeneratePreview as not native)
        let Some(env_dir) = env_dir else { continue };
        // each component's link file, in its package's dist (legacy's writeLinkContents)
        let mut jobs = Vec::new();
        let _capsules = Scratch(
            comps
                .iter()
                .map(|(id, hash)| capsule_dir(ws, id, hash))
                .collect(),
        );
        for (id, hash) in &comps {
            match link_file(ws, repo, id, hash) {
                Ok((link, main)) => {
                    jobs.push(json!({ "id": id.to_string(), "link": link, "main": main }))
                }
                Err(e) => {
                    out.insert(id.clone(), Err(format!("{e:#}")));
                }
            }
        }
        if jobs.is_empty() {
            continue;
        }
        let output = ws.root.join(".bitx-preview").join(
            crate::hash::sha1_hex(env.as_bytes())
                .get(..12)
                .unwrap_or("env"),
        );
        let _ = std::fs::remove_dir_all(&output);
        let _cleanup = Scratch(vec![output.clone()]);
        let job = json!({ "id": env_id, "dir": env_dir, "isDefault": false, "outputPath": output, "components": jobs });
        match run_host(ws, &job) {
            Ok(r) => {
                let errors: Vec<String> = r["errors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.as_str().map(String::from))
                    .collect();
                let public = output.join("public");
                for (id, _) in &comps {
                    if out.contains_key(id) {
                        continue;
                    }
                    if !errors.is_empty() {
                        out.insert(id.clone(), Err(errors.join("\n")));
                        continue;
                    }
                    let files: Vec<PathBuf> = r["assets"][id.to_string()]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p.as_str().map(PathBuf::from))
                        .collect();
                    let mut artifact = Vec::new();
                    for f in files {
                        let rel = f
                            .strip_prefix(&public)
                            .unwrap_or(&f)
                            .to_string_lossy()
                            .replace('\\', "/");
                        artifact.push((
                            format!("artifacts/preview/{rel}"),
                            std::fs::read(&f)
                                .with_context(|| format!("reading {}", f.display()))?,
                        ));
                    }
                    out.insert(
                        id.clone(),
                        if artifact.is_empty() {
                            Err("the bundler wrote no preview for it".into())
                        } else {
                            Ok(artifact)
                        },
                    );
                }
            }
            Err(e) => {
                for (id, _) in &comps {
                    out.entry(id.clone())
                        .or_insert_with(|| Err(format!("{e:#}")));
                }
            }
        }
    }
    Ok(out)
}

/// The preview build's scratch dirs in the workspace (`.bitx-preview/<env>`, `.bitx-capsules`), removed when dropped -
/// their parents too once empty: a build leaves no output in the workspace (a CI job's commit-back would stage it).
struct Scratch(Vec<PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_dir_all(p);
            if let Some(parent) = p.parent() {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

/// The package directory a file is in (the nearest ancestor with a package.json).
fn package_dir_of(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|d| d.join("package.json").is_file())
        .map(Path::to_path_buf)
}

/// A component version's capsule for its preview: `.bitx-capsules/<scope>_<name>@<version>` in the workspace.
fn capsule_dir(ws: &Workspace, id: &ComponentId, hash: &str) -> PathBuf {
    let fs_id = id.to_string().replace(['/', '\\'], "_");
    ws.root
        .join(".bitx-capsules")
        .join(format!("{fs_id}@{hash}"))
}

/// The component's link file (`dist/preview-<ms>.js` in its package) and its compiled main: legacy's
/// generateComponentLink over the compositions and overview previews' compiled files.
fn link_file(
    ws: &Workspace,
    repo: &Repository,
    id: &ComponentId,
    hash: &str,
) -> Result<(PathBuf, PathBuf)> {
    let v = Version::load(repo, hash)?
        .ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
    let name = crate::install::recorded_package_name(&v)
        .unwrap_or_else(|| crate::deps::detect::component_package_name(id));
    let linked = ws.root.join("node_modules").join(&name);
    // the component as legacy's capsule holds it - its files and dist, outside node_modules (bundler rules skip
    // node_modules: an env's MDX loader wouldn't see its docs), `<scope>_<name>@<version>` as legacy names it; its
    // dependencies resolve up to the workspace's node_modules
    let pkg = capsule_dir(ws, id, hash);
    let _ = std::fs::remove_dir_all(&pkg);
    copy_deref(&linked, &pkg)
        .with_context(|| format!("copying {} into its capsule", linked.display()))?;
    let dist = pkg.join("dist");
    let bitmap = ws.bitmap()?;
    let entry = bitmap
        .entries
        .iter()
        .find(|e| e.id() == *id)
        .ok_or_else(|| anyhow!("{id} isn't checked out"))?;
    let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
    let files: Vec<String> =
        crate::workspace::files::component_files(&ignore, entry.root_dir(), &[])?
            .into_iter()
            .map(|f| f.relative_path)
            .collect();
    let compiled = |rel: &str| -> PathBuf {
        let p = Path::new(rel);
        match p.extension().and_then(|e| e.to_str()) {
            Some("ts" | "tsx" | "js" | "jsx") if !rel.ends_with(".d.ts") => {
                dist.join(p.with_extension("js"))
            }
            _ => dist.join(rel),
        }
    };
    let previews = crate::previews::Matcher::new(&crate::previews::patterns(ws.config()?.as_ref()));
    let is_composition = |f: &&String| previews.is_preview(f);
    let has_docs_file = files.iter().any(|f| {
        Path::new(f.as_str())
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .contains(".docs.")
    });
    // (no docs file: the README at the component's root is its docs, crate::previews)
    let is_docs = |f: &&String| {
        Path::new(f.as_str())
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .contains(".docs.")
            || (!has_docs_file && f.as_str() == crate::previews::README_DOCS)
    };
    let compositions: Vec<PathBuf> = files
        .iter()
        .filter(is_composition)
        .map(|f| compiled(f))
        .collect();
    let overview: Vec<PathBuf> = files
        .iter()
        .filter(is_docs)
        .map(|f| {
            if f.as_str() == crate::previews::README_DOCS {
                crate::previews::readme_docs_file(&compiled(f))
            } else {
                compiled(f)
            }
        })
        .collect();
    let metadata: Vec<Value> = v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| ext_id(e).as_deref() == Some("teambit.compositions/compositions"))
        .flat_map(|e| {
            e["data"]["compositions"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|c| {
            c["identifier"]
                .as_str()
                .map(|i| json!({ "displayName": humanize(i), "identifier": i }))
        })
        .collect();
    let content = component_link(&[
        (
            "compositions",
            &compositions,
            Some(json!({ "compositions": metadata })),
        ),
        ("overview", &overview, None),
    ]);
    let ms = crate::lane::now_ms();
    let link = dist.join(format!("preview-{ms}.js"));
    std::fs::create_dir_all(&dist)?;
    std::fs::write(&link, content)?;
    let main_rel = std::fs::read(pkg.join("package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|p| p["main"].as_str().map(String::from))
        .unwrap_or_else(|| "dist/index.js".into());
    Ok((link, pkg.join(main_rel)))
}

/// `src`'s tree at `dst`, links followed (a linked package's files are links to the component's sources), its
/// node_modules left out.
pub(crate) fn copy_deref(src: &Path, dst: &Path) -> Result<()> {
    copy_deref_in(src, dst, &mut Vec::new())
}

/// [`copy_deref`] with the real paths of the dirs being copied (`chain`): a dir link to one of them (an ancestor:
/// `up -> ..`) would copy forever - left out.
fn copy_deref_in(src: &Path, dst: &Path, chain: &mut Vec<PathBuf>) -> Result<()> {
    let real = crate::platform::Canonical::canonical(src).unwrap_or_else(|_| src.to_path_buf());
    if chain.contains(&real) {
        return Ok(());
    }
    chain.push(real);
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)?.flatten() {
        let name = e.file_name();
        if name == "node_modules" {
            continue;
        }
        let from = e.path();
        let to = dst.join(&name);
        // (a dangling link: nothing to copy)
        let Ok(meta) = std::fs::metadata(&from) else {
            continue;
        };
        if meta.is_dir() {
            let target = crate::platform::Canonical::canonical(from.as_path())
                .unwrap_or_else(|_| from.clone());
            if chain.contains(&target) {
                continue;
            }
            copy_deref_in(&from, &to, chain)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    chain.pop();
    Ok(())
}

/// legacy's generateComponentLink: an `import * as <prefix>_<n>` per file, an `export const <prefix> = [...]` per
/// preview, and `<prefix>_metadata` for the previews with metadata - joined as legacy joins them.
fn component_link(previews: &[(&str, &Vec<PathBuf>, Option<Value>)]) -> String {
    let imports: Vec<String> = previews
        .iter()
        .map(|(prefix, paths, _)| {
            paths
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    format!(
                        "import * as {prefix}_{i} from '{}'",
                        p.to_string_lossy().replace('\\', "/")
                    )
                })
                .collect::<Vec<_>>()
                .join(";\n")
        })
        .collect();
    let exports: Vec<String> = previews
        .iter()
        .map(|(prefix, paths, _)| {
            format!(
                "export const {prefix} = [{}]",
                (0..paths.len())
                    .map(|i| format!("{prefix}_{i}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    let metadata: Vec<String> = previews
        .iter()
        .filter_map(|(prefix, _, m)| {
            m.as_ref().map(|m| {
                format!(
                    "export const {prefix}_metadata = {}",
                    serde_json::to_string(m).unwrap_or_default()
                )
            })
        })
        .collect();
    format!(
        "{};\n{};\n{};\n",
        imports.join(";\n"),
        exports.join(";\n"),
        metadata.join(";\n")
    )
}

/// humanize-string, as legacy names a composition: camelCase spaced out, lowercased, the first letter capitalized
/// (`withManyItems` → `With many items`).
fn humanize(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    let mut s = String::new();
    for (i, c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1);
        if c.is_uppercase()
            && i > 0
            && (prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(char::is_uppercase) && next.is_some_and(|n| n.is_lowercase())))
        {
            s.push(' ');
        }
        s.push(if *c == '_' || *c == '-' { ' ' } else { *c });
    }
    let s = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// The preview host in build mode; its `built` line.
fn run_host(ws: &Workspace, job: &Value) -> Result<Value> {
    let node = crate::env_host::node_binary()
        .ok_or_else(|| anyhow!("Node.js is needed to build the preview"))?;
    let dir = std::env::temp_dir().join(format!("bitx-preview-build-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("preview-host.cjs");
    std::fs::write(&script, crate::ui::preview::SCRIPT)?;
    let job_file = dir.join(format!("job-{}.json", uuid::Uuid::new_v4().simple()));
    std::fs::write(&job_file, serde_json::to_string(job)?)?;
    let mut cmd = crate::env_host::node_command(node);
    cmd.arg(&script)
        .arg("build")
        .arg(&ws.root)
        .arg(&job_file)
        .current_dir(&ws.root);
    let out = crate::diag::proc::output(&mut cmd).context("starting the preview host")?;
    let _ = std::fs::remove_file(&job_file);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok())
        .ok_or_else(|| {
            anyhow!(
                "the preview host printed nothing: {}",
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .last()
                    .unwrap_or("")
            )
        })?;
    match last["event"].as_str() {
        Some("built") => Ok(last),
        _ => Err(anyhow!(
            "{}",
            last["error"]
                .as_str()
                .unwrap_or("the preview build failed")
                .lines()
                .next()
                .unwrap_or("")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_names_as_legacy_humanizes_them() {
        assert_eq!(humanize("withManyItems"), "With many items");
        assert_eq!(humanize("BasicLogin"), "Basic login");
    }

    #[test]
    fn the_link_file_is_legacys() {
        let none: Vec<PathBuf> = vec![];
        let docs = vec![PathBuf::from("/c/dist/a.docs.mdx")];
        let s = component_link(&[
            ("compositions", &none, Some(json!({ "compositions": [] }))),
            ("overview", &docs, None),
        ]);
        assert_eq!(s, ";\nimport * as overview_0 from '/c/dist/a.docs.mdx';\nexport const compositions = [];\nexport const overview = [overview_0];\nexport const compositions_metadata = {\"compositions\":[]};\n");
    }
}
