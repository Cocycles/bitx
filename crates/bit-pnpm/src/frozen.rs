//! pnpm mode's lockfile: bitx plans the install (its resolution, peers, overrides) and writes the plan as the
//! workspace's `pnpm-lock.yaml`, with pnpm's own writer; pnpm's engine then installs exactly that lockfile
//! (frozen), so pnpm fetches and links what bitx decided.

use std::path::Path;

use pnpm_lockfile::{Lockfile, SymlinkedLockfile};

use crate::{InstallOptions, engine_error};

/// `pnpm-lock.yaml` from its JSON form (the v9 shape), rendered by pnpm's writer.
pub fn lockfile_yaml(lockfile: serde_json::Value) -> engine_error::Result<String> {
    parse(lockfile)?
        .to_yaml_string()
        .map_err(|e| engine_error::Error::from_reason(format!("pnpm-lock.yaml: {e}")))
}

fn parse(lockfile: serde_json::Value) -> engine_error::Result<Lockfile> {
    serde_json::from_value(lockfile)
        .map_err(|e| engine_error::Error::from_reason(format!("pnpm-lock.yaml: {e}")))
}

/// Write `<dir>/pnpm-lock.yaml` when its content changes; returns whether it did.
pub fn write_lockfile(dir: &Path, lockfile: serde_json::Value) -> engine_error::Result<bool> {
    let lockfile = parse(lockfile)?;
    let yaml = lockfile
        .to_yaml_string()
        .map_err(|e| engine_error::Error::from_reason(format!("pnpm-lock.yaml: {e}")))?;
    let path = dir.join(Lockfile::FILE_NAME);
    if std::fs::read_to_string(&path).is_ok_and(|old| old == yaml) {
        return Ok(false);
    }
    lockfile
        .save_to_path(&path, SymlinkedLockfile::Refuse)
        .map_err(|e| engine_error::Error::from_reason(format!("writing pnpm-lock.yaml: {e}")))?;
    Ok(true)
}

/// Install `<dir>/pnpm-lock.yaml` as it is: the projects' manifests must match its importers.
pub fn install_frozen(mut options: InstallOptions) -> engine_error::Result<String> {
    options.frozen_lockfile = Some(true);
    options.prefer_frozen_lockfile = Some(true);
    crate::install(options)
}

/// The directory pnpm gives a lockfile package key in `node_modules/.pnpm` (its `virtualStoreDirMaxLength` default).
pub fn virtual_store_name(dep_path: &str) -> String {
    pnpm_deps_path::dep_path_to_filename(
        dep_path,
        pnpm_config::default_virtual_store_dir_max_length() as usize,
    )
}
