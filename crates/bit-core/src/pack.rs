//! `bitx pack <id>` (legacy `bit pack`): a workspace component's package as an npm tarball - the package
//! directory the workspace links in node_modules (its package.json, files and compiled output), under
//! `package/` like `npm pack`, named `<scope>-<name>-<version>.tgz` (npm's naming for scoped packages).

use crate::program::BIT;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use crate::workspace::Workspace;

pub struct Packed {
    pub id: String,
    pub tar_path: PathBuf,
    /// the packed package.json
    pub package_json: Value,
    pub package_name: String,
    pub version: String,
}

/// The package.json keys only a workspace link has: bitx's link marker, and what legacy adds to the link alone -
/// `exported` (PackageJsonFile's addExportProperty) and `source` (node-modules-linker). A capsule's and a packed
/// package's package.json have none of them.
pub const WORKSPACE_LINK_ONLY: [&str; 3] = ["_bit_local", "exported", "source"];

/// Packs the component `id_str` (optionally `@<version>`, which must be the workspace's) into `out_dir` (default:
/// the current directory); an existing tarball is replaced only with `override_existing`.
pub fn pack(
    ws: &Workspace,
    id_str: &str,
    out_dir: Option<&Path>,
    override_existing: bool,
) -> Result<Packed> {
    let bitmap = ws.bitmap()?;
    let entry = crate::show::find_entry(ws, &bitmap.entries, id_str).ok_or_else(|| {
        anyhow!("component \"{id_str}\" isn't in the workspace ({BIT} import it to pack it)")
    })?;
    let (_, wanted) = crate::models::ComponentId::parse(id_str);
    if let Some(v) = wanted.filter(|v| v != entry.version()) {
        bail!("bitx packs a component at its workspace version ({}), not {v}: {BIT} checkout {v} {} first", if entry.version().is_empty() { "new" } else { entry.version() }, entry.id());
    }
    let id = entry.id();
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let package_name = crate::rename::package_name_for(&ws_config, &id, entry.root_dir());
    let pkg_dir = ws.root.join("node_modules").join(&package_name);
    let pj_path = pkg_dir.join("package.json");
    let mut pj: Value = serde_json::from_slice(&std::fs::read(&pj_path).with_context(|| {
        format!(
            "{} isn't linked in node_modules: run {BIT} link (or {BIT} install) first",
            package_name
        )
    })?)?;
    // the workspace link's own markers aren't part of the published package
    if let Some(o) = pj.as_object_mut() {
        for k in WORKSPACE_LINK_ONLY {
            o.shift_remove(k);
        }
    }
    let version = pj["version"].as_str().unwrap_or_default().to_string();
    let out_dir = match out_dir {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir()?,
    };
    std::fs::create_dir_all(&out_dir)?;
    let tar_path = out_dir.join(format!(
        "{}-{version}.tgz",
        package_name.trim_start_matches('@').replace('/', "-")
    ));
    if tar_path.exists() && !override_existing {
        bail!(
            "{} already exists: use --override to replace it",
            tar_path.display()
        );
    }
    let file = std::fs::File::create(&tar_path)?;
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::default(),
    ));
    tar.follow_symlinks(true);
    let pj_bytes = format!("{}\n", serde_json::to_string_pretty(&pj)?).into_bytes();
    let mut header = tar::Header::new_gnu();
    header.set_size(pj_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "package/package.json", pj_bytes.as_slice())?;
    add_dir(&mut tar, &pkg_dir, &pkg_dir)?;
    tar.into_inner()?.finish()?;
    Ok(Packed {
        id: id.to_string(),
        tar_path,
        package_json: pj,
        package_name,
        version,
    })
}

/// Every file under `dir` into the tarball as `package/<relative path>` (symlinks followed), but the package's own
/// node_modules and the package.json written already.
fn add_dir<W: std::io::Write>(tar: &mut tar::Builder<W>, root: &Path, dir: &Path) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let rel = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "node_modules" || rel == "package.json" {
            continue;
        }
        let meta = std::fs::metadata(&path)?;
        if meta.is_dir() {
            add_dir(tar, root, &path)?;
        } else {
            tar.append_path_with_name(&path, format!("package/{rel}"))?;
        }
    }
    Ok(())
}
