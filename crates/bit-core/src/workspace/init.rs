//! `bitx init`: manifest mode when the directory's manifests declare packages (see `manifest`), else a
//! workspace exactly as legacy `bit init` creates it (compat mode).

use std::fs;
use std::path::Path;

use anyhow::{bail, Result};
use serde_json::json;

use super::bitmap::BitMap;
use super::{scope_path_for, Workspace, BITMAP, WORKSPACE_JSONC};

const WORKSPACE_TEMPLATE: &str = include_str!("../../templates/workspace.jsonc");
/// The legacy release this layout mirrors (recorded in scope.json, like legacy does).
pub const LEGACY_VERSION: &str = "2.2.147";

/// The env each package gets when it doesn't set one: bitdev's envs for plain JavaScript, TypeScript
/// and React packages (their versions when this bitx was released).
const DEFAULT_ENVS_BLOCK: &str = r#"  /**
   * the env a package gets when it doesn't set one ("bit": { "env": "…" } in its package.json), by its
   * source: plain JavaScript, TypeScript, or React (it uses react or has .tsx/.jsx files).
   **/
  "teambit.envs/envs": {
    "defaultEnvs": {
      "javascript": "bitdev.general/envs/js-env@0.0.8",
      "typescript": "bitdev.node/node-env@6.0.27",
      "react": "bitdev.react/react-env@6.0.34"
    }
  }
}
"#;

/// The default scope a repository's git remote implies: `github.com/apache/kafka` → `apache.kafka` (its `origin`,
/// else its first remote; any host; https, ssh and scp-like URLs), lower case, with what scope names can't hold made
/// a dash. None outside a git repository, without a remote, or when it doesn't read as `<owner>/<repo>`.
pub fn scope_from_git_remote(dir: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let url = git(&["remote", "get-url", "origin"]).or_else(|| {
        git(&["remote"])
            .and_then(|r| r.lines().next().map(String::from))
            .and_then(|r| git(&["remote", "get-url", &r]))
    })?;
    scope_of_remote_url(&url)
}

/// `https://github.com/Cocycles/bitx.git`, `git@github.com:Cocycles/bitx.git`, `ssh://git@host/owner/repo` →
/// `cocycles.bitx`. A local path isn't a remote.
pub fn scope_of_remote_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = if let Some(rest) = url.split_once("://").map(|(_, r)| r) {
        // (`host/owner/repo`, maybe `user@host:port/owner/repo`)
        rest.split_once('/')?.1.to_string()
    } else if let Some((host, p)) = url
        .split_once(':')
        .filter(|(h, _)| h.contains('@') || h.contains('.'))
    {
        let _ = host;
        p.to_string()
    } else {
        return None;
    };
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let clean = |p: &str| {
        let s: String = p
            .to_ascii_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        s.trim_matches('-').to_string()
    };
    // (a nested group - gitlab's `group/sub/repo`: the last two)
    let (owner, repo) = (clean(parts[parts.len() - 2]), clean(parts[parts.len() - 1]));
    (!owner.is_empty() && !repo.is_empty()).then(|| format!("{owner}.{repo}"))
}

#[derive(Default)]
pub struct InitOptions {
    pub default_scope: Option<String>,
    /// the workspace's name (legacy --name; default: the directory's). Given: a .bitmap workspace, as legacy's
    pub name: Option<String>,
    /// the generator's envs, written to `teambit.generator/generator.envs` (legacy --generator, comma-separated).
    /// Given: a .bitmap workspace, as legacy's
    pub generator: Option<Vec<String>>,
    /// workspace.jsonc's defaultDirectory (legacy --default-directory)
    pub default_directory: Option<String>,
    /// write a legacy `.bitmap` (for teams mixing `bit` and `bitx`) instead of manifest mode
    pub bitmap: bool,
    /// manifest mode even when the directory has no packages yet: components are whatever its manifests declare,
    /// found again on every command (a package created later shows on the next status), and nothing of the user's is
    /// written - no package.json, no postinstall
    pub manifest: bool,
    /// the local scope in `.bit`, never inside `.git`
    pub standalone: bool,
    /// an invalid .bitmap written anew (a valid one is kept)
    pub reset: bool,
    /// .bitmap and the local scope written anew (the user's files kept)
    pub reset_hard: bool,
    /// .bitmap entries reset as if the components were newly added, the local scope's objects removed
    pub reset_new: bool,
    /// as `reset_new`, only for the components on lanes only (legacy --reset-lane-new)
    pub reset_lane_new: bool,
    /// the local scope removed and written anew, the workspace kept (legacy --reset-scope)
    pub reset_scope: bool,
    /// another package manager installs: Bit links and compiles after it (legacy --external-package-manager)
    pub external_package_manager: bool,
    /// a bitmap workspace whose .bitmap is gone while its local scope has objects: initialized anyway, with an empty
    /// .bitmap (legacy --force; without it, ObjectsWithoutConsumer)
    pub force: bool,
    /// a .bitmap workspace without the package.json init otherwise writes (legacy --no-package-json)
    pub no_package_json: bool,
}

/// The scope for a repo whose packages are all unscoped (a single app: `taxonomy`) when none is given: Bit Cloud's
/// default publish scope of the owner in its git remote (`github.com/shadcn-ui/taxonomy` → `shadcn-ui.general`), not
/// bitx's placeholder. None when any package has an npm scope - those are named by Bit Cloud's registry mapping
/// (`@slice/oven` → `slice.general/oven`), which an explicit defaultScope would override - and for a repo with no
/// remote.
fn inferred_scope(dir: &Path) -> Option<String> {
    let valid = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c))
    };
    let found = crate::workspace::manifest::discover(dir, None).unwrap_or_default();
    if found.is_empty()
        || found
            .iter()
            .any(|d| d.package.as_deref().is_some_and(|p| p.starts_with('@')))
    {
        return None;
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // https://host/owner/repo(.git), git@host:owner/repo(.git)
    let path = url
        .rsplit_once(':')
        .filter(|_| !url.contains("://"))
        .map(|(_, p)| p.to_string())
        .unwrap_or_else(|| {
            url.split("://")
                .nth(1)
                .and_then(|r| r.split_once('/'))
                .map(|(_, p)| p.to_string())
                .unwrap_or_default()
        });
    let owner = path.split('/').next()?.to_ascii_lowercase();
    valid(&owner).then(|| format!("{owner}.{}", crate::package_naming::DEFAULT_PUBLISH_SCOPE))
}

/// The test external package managers run after installing (legacy's postinstall).
pub const EXTERNAL_PM_POSTINSTALL: &str = "bit link && bit compile && bit ws-config write";

/// Whether a local scope holds any object.
fn scope_has_objects(scope_path: &Path) -> bool {
    fs::read_dir(scope_path.join("objects"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|d| fs::read_dir(d.path()).is_ok_and(|mut x| x.next().is_some()))
}

/// `.bit/index.json` written anew from the scope's Component and Lane objects (every object read once).
fn rebuild_index(scope_path: &Path) -> Result<()> {
    let repo = crate::repo::Repository::open(scope_path)?;
    let mut components = Vec::new();
    let mut lanes = Vec::new();
    for dir in fs::read_dir(scope_path.join("objects"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let prefix = dir.file_name().to_string_lossy().to_string();
        for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let hash = format!("{prefix}{}", f.file_name().to_string_lossy());
            let Ok(Some(obj)) = repo.load(&hash) else {
                continue;
            };
            let entry = |v: &serde_json::Value| json!({ "id": { "scope": v["scope"], "name": v["name"] }, "isSymlink": false, "hash": hash });
            match obj.kind {
                crate::object::ObjectType::Component => {
                    components.extend(obj.json_value().ok().map(|v| entry(&v)))
                }
                crate::object::ObjectType::Lane => lanes.extend(obj.json_value().ok().map(
                    |v| json!({ "id": { "scope": v["scope"], "name": v["name"] }, "hash": hash }),
                )),
                _ => {}
            }
        }
    }
    let index = json!({ "components": components, "lanes": lanes });
    fs::write(
        scope_path.join("index.json"),
        format!("{}\n", crate::json::stringify_indent(&index, 2)?),
    )?;
    Ok(())
}

/// A local scope at `scope_path` (objects, tmp, scope.json) where it's missing, as legacy rebuilds a deleted `.bit`
/// (or one whose objects directory was deleted).
pub fn ensure_scope(root: &Path, scope_path: &Path) -> Result<()> {
    // its objects deleted: every index.json entry is stale (legacy's next scope listing throws OutdatedIndexJson
    // once, pruning them); the import that follows writes the index anew
    if !scope_path.join("objects").is_dir() {
        let _ = fs::remove_file(scope_path.join("index.json"));
    }
    for sub in ["objects", "tmp"] {
        fs::create_dir_all(scope_path.join(sub))?;
    }
    if scope_path.join("scope.json").exists() {
        return Ok(());
    }
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "workspace".into());
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let v = json!({ "name": format!("{name}-local-{suffix}"), "remotes": {}, "version": LEGACY_VERSION, "lanes": { "current": "main", "tracking": [], "new": [] } });
    fs::write(
        scope_path.join("scope.json"),
        crate::json::stringify_indent(&v, 4)?,
    )?;
    Ok(())
}

pub fn init(dir: &Path, opts: &InitOptions) -> Result<Workspace> {
    // (before --reset-hard removes it: a workspace with components already, whatever init writes now)
    let had_bitmap = dir.join(BITMAP).exists();
    if dir.join(WORKSPACE_JSONC).exists() || (dir.join(BITMAP).exists() && opts.reset_hard) {
        let scope_path = scope_path_for(dir);
        if opts.reset_hard {
            // .bitmap and the local scope from scratch (legacy --reset-hard): the rest of init below writes them
            let _ = fs::remove_file(dir.join(BITMAP));
            let _ = fs::remove_dir_all(&scope_path);
            let _ = fs::remove_file(dir.join(WORKSPACE_JSONC));
        } else {
            if opts.reset_new {
                reset_new(dir, &scope_path)?;
            }
            if opts.reset_lane_new {
                reset_lane_new(dir, &scope_path)?;
            }
            // (legacy Scope.reset: the scope emptied - written anew below - and no out-of-sync check after it)
            if opts.reset_scope && scope_path.is_dir() {
                fs::remove_dir_all(&scope_path)?;
            }
            // re-initialized (legacy): a missing local scope is created again, an invalid .bitmap with --reset
            // written anew; the rest is kept
            // .bitmap deleted from a bitmap workspace (no bit.lock either: not manifest mode) whose scope has objects
            if !dir.join(BITMAP).exists()
                && !dir.join(super::manifest::LOCK).exists()
                && scope_has_objects(&scope_path)
            {
                if !opts.force {
                    bail!(
                        "error: unable to initialize a bit workspace. bit has found undeleted local objects at {}.\n1. use the --reset-hard flag to clear all data and initialize an empty workspace.\n2. if deleted by mistake, please restore .bitmap and workspace.jsonc.\n3. force workspace initialization without clearing data use the --force flag.",
                        scope_path.display()
                    );
                }
                fs::write(dir.join(BITMAP), BitMap::default().to_string()?)?;
            }
            ensure_scope(dir, &scope_path)?;
            if opts.reset && dir.join(BITMAP).exists() && BitMap::load(&dir.join(BITMAP)).is_err() {
                fs::write(dir.join(BITMAP), BitMap::default().to_string()?)?;
            }
            // --reset: index.json rebuilt from the scope's objects (legacy's scope index rebuild)
            if opts.reset {
                rebuild_index(&scope_path)?;
            }
            if opts.external_package_manager {
                set_external_package_manager(dir)?;
            }
            let ws = Workspace {
                root: dir.to_path_buf(),
                scope_path,
            };
            recreate_new_lane(&ws)?;
            return Ok(ws);
        }
    }
    fs::create_dir_all(dir)?;
    let name = opts.name.clone().unwrap_or_else(|| {
        dir.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "workspace".into())
    });
    let default_scope = opts
        .default_scope
        .clone()
        .or_else(|| inferred_scope(dir))
        .unwrap_or_else(|| "my-scope".into());

    if opts.manifest && opts.bitmap {
        anyhow::bail!("--manifest and --bitmap ask for opposite modes: pick one");
    }
    // manifest mode when the directory's manifests already declare packages, or when asked for (and no .bitmap is).
    // Legacy's workspace-creation flags (--name, --generator: what Bit Cloud's workspace creation runs) make a
    // .bitmap workspace, as legacy does, unless --manifest asks otherwise
    let legacy_creation =
        opts.name.is_some() || opts.generator.as_ref().is_some_and(|g| !g.is_empty());
    let manifest_mode = !opts.bitmap
        && !dir.join(BITMAP).exists()
        && (opts.manifest
            || (!legacy_creation
                && (super::manifest::declares_workspace(dir)
                    || !super::manifest::discover(dir, None)?.is_empty())));
    let json_str = |v: &str| serde_json::to_string(v).unwrap_or_else(|_| format!("\"{v}\""));
    let mut ws_jsonc = WORKSPACE_TEMPLATE
        .replace("\"{{NAME}}\"", &json_str(&name))
        .replace("\"{{DEFAULT_SCOPE}}\"", &json_str(&default_scope));
    if let Some(d) = opts.default_directory.as_deref().filter(|d| !d.is_empty()) {
        ws_jsonc = ws_jsonc.replacen(
            "\"defaultDirectory\": \"{scope}/{name}\"",
            &format!("\"defaultDirectory\": {}", json_str(d)),
            1,
        );
    }
    // --generator: the envs in place of the template's commented-out ones (legacy WorkspaceConfig.create:
    // `{ envs: [...] }`, comment-json's 2-space layout)
    if let Some(envs) = opts.generator.as_ref().filter(|g| !g.is_empty()) {
        ws_jsonc = with_generator_envs(&ws_jsonc, envs);
    }
    if manifest_mode {
        // packages that don't set an env get one by their source, pinned here
        let end = ws_jsonc.rfind('}').unwrap_or(ws_jsonc.len());
        ws_jsonc = format!("{},\n{DEFAULT_ENVS_BLOCK}", ws_jsonc[..end].trim_end());
    }
    if manifest_mode {
        // the languages beyond npm packages and crates this workspace takes components in (an existing workspace,
        // without the setting, takes none of them: see toolchain::languages)
        ws_jsonc = super::jsonc::set_value(
            &ws_jsonc,
            &["teambit.workspace/workspace", "languages"],
            &json!(crate::toolchain::INIT_LANGUAGES),
        )?;
    }
    // an existing repo (its manifests already declare packages): its own lint, format and TypeScript config stay its
    // own - install writes none of an env's (bitx ws-config write does, when asked)
    if manifest_mode && !super::manifest::discover(dir, None)?.is_empty() {
        ws_jsonc = super::jsonc::set_value(
            &ws_jsonc,
            &[
                "teambit.workspace/workspace-config-files",
                "enableWorkspaceConfigWrite",
            ],
            &json!(false),
        )?;
        // a Yarn or npm repo: node_modules laid out as its own tool lays it out (hoisted, a version other than the
        // root's nested under its dependent) - what its packages' builds and type checks were written against
        if !dir.join("pnpm-lock.yaml").is_file()
            && (dir.join("yarn.lock").is_file() || dir.join("package-lock.json").is_file())
        {
            ws_jsonc = super::jsonc::set_value(
                &ws_jsonc,
                &["teambit.dependencies/dependency-resolver", "nodeLinker"],
                &json!("hoisted"),
            )?;
        }
    }
    // a new .bitmap workspace reads its components' own package.json files (none of them predates bitx: nothing a
    // legacy workspace ignored starts counting); an existing workspace, without the setting, doesn't - nor one
    // init writes workspace.jsonc for again (a .bitmap without it, --reset-hard): its components' package.json files
    // would start counting, and legacy, ignoring the key, would compute other dependencies
    // (not Bit Cloud's workspace creation - legacy's --name / --generator: legacy's workspace.jsonc, as legacy writes it)
    if !manifest_mode && !legacy_creation && !had_bitmap {
        ws_jsonc = super::jsonc::set_value(
            &ws_jsonc,
            &["teambit.workspace/workspace", "componentPackageJson"],
            &json!(true),
        )?;
    }
    fs::write(dir.join(WORKSPACE_JSONC), ws_jsonc)?;
    if !manifest_mode {
        if !dir.join(BITMAP).exists() {
            fs::write(dir.join(BITMAP), BitMap::default().to_string()?)?;
        }
        if !dir.join("package.json").exists()
            && !opts.external_package_manager
            && !opts.no_package_json
        {
            fs::write(dir.join("package.json"), "{\n  \"type\": \"module\"\n}\n")?;
        }
    }
    // (not with --manifest: its postinstall runs the legacy CLI's link and compile, and --manifest writes none of the
    // user's files)
    if opts.external_package_manager && !opts.manifest {
        set_external_package_manager(dir)?;
    }

    // --standalone: `.bit`, even in a git repository
    let scope_path = if opts.standalone {
        dir.join(".bit")
    } else {
        scope_path_for(dir)
    };
    ensure_scope(dir, &scope_path)?;
    let ws = Workspace {
        root: dir.to_path_buf(),
        scope_path,
    };
    if manifest_mode {
        // bit.lock lists the discovered components right away (new until their first snap)
        ws.write_bitmap(&ws.bitmap()?)?;
    }
    Ok(ws)
}

/// `init --reset-new` (legacy Consumer.resetNew): every .bitmap entry as a newly added component (no version, no
/// scope, its scope as the default one) and the local scope emptied (written anew by init, like Scope.reset).
fn reset_new(dir: &Path, scope_path: &Path) -> Result<()> {
    let path = dir.join(BITMAP);
    let mut bitmap = BitMap::load(&path)?;
    for e in &mut bitmap.entries {
        let default_scope = if e.scope().is_empty() {
            e.default_scope().to_string()
        } else {
            e.scope().to_string()
        };
        e.value = json!({ "name": e.name(), "scope": "", "version": "", "defaultScope": default_scope, "mainFile": e.main_file(), "rootDir": e.root_dir() });
    }
    fs::write(&path, bitmap.to_string()?)?;
    if scope_path.is_dir() {
        fs::remove_dir_all(scope_path)?;
    }
    Ok(())
}

/// `init --reset-lane-new` (legacy Consumer.resetLaneNew): the .bitmap entries not available on the current lane as
/// newly added components (main's kept), the lane left, and the local scope emptied (written anew by init, like Scope.reset).
fn reset_lane_new(dir: &Path, scope_path: &Path) -> Result<()> {
    let path = dir.join(BITMAP);
    let mut bitmap = BitMap::load(&path)?;
    // (legacy's isAvailableOnCurrentLane: on main, a component that exists on lanes only isn't)
    let on_main = bitmap.lane.is_none();
    for e in bitmap.entries.iter_mut().filter(|e| {
        !e.is_available_on_current_lane() || (on_main && e.value["onLanesOnly"] == true)
    }) {
        let default_scope = if e.scope().is_empty() {
            e.default_scope().to_string()
        } else {
            e.scope().to_string()
        };
        e.value = json!({ "name": e.name(), "scope": "", "version": "", "defaultScope": default_scope, "mainFile": e.main_file(), "rootDir": e.root_dir() });
    }
    bitmap.lane = None;
    fs::write(&path, bitmap.to_string()?)?;
    if scope_path.is_dir() {
        fs::remove_dir_all(scope_path)?;
    }
    Ok(())
}

/// workspace.jsonc's `teambit.generator/generator.envs` as `envs` (the template's commented-out examples replaced).
fn with_generator_envs(ws_jsonc: &str, envs: &[String]) -> String {
    let items: Vec<String> = envs
        .iter()
        .map(|e| format!("      {}", serde_json::to_string(e).unwrap_or_default()))
        .collect();
    let block = format!("\"envs\": [\n{}\n    ]", items.join(",\n"));
    if let Some(start) = ws_jsonc
        .find("\"teambit.generator/generator\"")
        .and_then(|g| ws_jsonc[g..].find("\"envs\": [").map(|e| g + e))
    {
        if let Some(end) = ws_jsonc[start..]
            .find("\n    ]")
            .map(|e| start + e + "\n    ]".len())
        {
            return format!("{}{block}{}", &ws_jsonc[..start], &ws_jsonc[end..]);
        }
    }
    super::jsonc::set_value(
        ws_jsonc,
        &["teambit.generator/generator", "envs"],
        &json!(envs),
    )
    .unwrap_or_else(|_| ws_jsonc.to_string())
}

/// External package manager mode (legacy): dependency-resolver's `externalPackageManager` (and no root component),
/// workspace config files written to their default directory, and a postinstall that links and compiles after the
/// other package manager installs (a new package.json is a module; an existing one keeps everything else).
fn set_external_package_manager(dir: &Path) -> Result<()> {
    let path = dir.join(WORKSPACE_JSONC);
    let mut src = fs::read_to_string(&path)?;
    for (keys, value) in [
        (
            [
                "teambit.dependencies/dependency-resolver",
                "externalPackageManager",
            ],
            json!(true),
        ),
        (
            ["teambit.dependencies/dependency-resolver", "rootComponent"],
            json!(false),
        ),
        (
            [
                "teambit.workspace/workspace-config-files",
                "enableWorkspaceConfigWrite",
            ],
            json!(true),
        ),
        (
            [
                "teambit.workspace/workspace-config-files",
                "useDefaultDirectory",
            ],
            json!(true),
        ),
    ] {
        src = super::jsonc::set_value(&src, &keys, &value)?;
    }
    fs::write(&path, src)?;
    let pj = dir.join("package.json");
    let (mut v, indent) = match fs::read_to_string(&pj) {
        Ok(s) => (
            serde_json::from_str::<serde_json::Value>(&s).unwrap_or_else(|_| json!({})),
            detect_indent(&s),
        ),
        Err(_) => (json!({ "type": "module" }), 2),
    };
    if !v["scripts"].is_object() {
        v["scripts"] = json!({});
    }
    v["scripts"]["postinstall"] = json!(EXTERNAL_PM_POSTINSTALL);
    fs::write(
        &pj,
        format!("{}\n", crate::json::stringify_indent(&v, indent)?),
    )?;
    Ok(())
}

fn detect_indent(s: &str) -> usize {
    s.lines()
        .nth(1)
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .filter(|n| *n > 0)
        .unwrap_or(2)
}

/// Back to Bit's package manager from external package manager mode (legacy install's "yes"): Bit installs and
/// owns the root component again; the postinstall it added is dropped.
pub fn unset_external_package_manager(dir: &Path) -> Result<()> {
    let path = dir.join(WORKSPACE_JSONC);
    let src = fs::read_to_string(&path)?;
    let (src, _) = super::jsonc::remove_key(
        &src,
        &[
            "teambit.dependencies/dependency-resolver",
            "externalPackageManager",
        ],
    )?;
    let src = super::jsonc::set_value(
        &src,
        &["teambit.dependencies/dependency-resolver", "rootComponent"],
        &json!(true),
    )?;
    fs::write(&path, src)?;
    let pj = dir.join("package.json");
    if let Ok(s) = fs::read_to_string(&pj) {
        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&s) {
            if v["scripts"]["postinstall"] == EXTERNAL_PM_POSTINSTALL {
                v["scripts"]
                    .as_object_mut()
                    .map(|o| o.shift_remove("postinstall"));
                fs::write(
                    &pj,
                    format!(
                        "{}\n",
                        crate::json::stringify_indent(&v, detect_indent(&s))?
                    ),
                )?;
            }
        }
    }
    Ok(())
}

/// `bitx init --bare [name]` (legacy): an empty bare scope in `dir` - objects/, components/, tmp/ and scope.json,
/// named `name` or after the directory. A scope already there is kept (re-initialized, like legacy).
/// `shared`: a group whose members share the scope (legacy `--shared <group>`): recorded in scope.json, an export
/// into the scope gives the group its objects.
pub fn init_bare(dir: &Path, name: Option<&str>, shared: Option<&str>) -> Result<()> {
    if dir.join(WORKSPACE_JSONC).exists() || dir.join(BITMAP).exists() {
        bail!(
            "{} is a bit workspace; a bare scope goes in a directory of its own",
            dir.display()
        );
    }
    for sub in ["objects", "components", "tmp"] {
        fs::create_dir_all(dir.join(sub))?;
    }
    let scope_json = dir.join("scope.json");
    if !scope_json.exists() {
        let name = name
            .filter(|n| !n.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                dir.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "scope".into())
            });
        let mut v = json!({ "name": name, "remotes": {}, "version": LEGACY_VERSION, "lanes": { "current": "main", "tracking": [], "new": [] } });
        if let Some(group) = shared {
            v["groupName"] = group.into();
        }
        fs::write(scope_json, crate::json::stringify_indent(&v, 4)?)?;
    }
    Ok(())
}

/// A new (unexported) lane .bitmap is on that the local scope doesn't have (its scope deleted, re-initialized):
/// created again, empty - legacy re-creates it rather than leave the workspace on a lane that doesn't exist.
fn recreate_new_lane(ws: &Workspace) -> Result<()> {
    if !ws.root.join(BITMAP).exists() {
        return Ok(());
    }
    let mut bitmap = ws.bitmap()?;
    let Some(id) = bitmap
        .lane_id()
        .and_then(|l| crate::heads::LaneId::parse(&l))
    else {
        return Ok(());
    };
    if bitmap.lane.as_ref().is_some_and(|l| l["exported"] != false) {
        return Ok(());
    }
    let repo = crate::repo::Repository::open(&ws.scope_path)?;
    if crate::heads::Lane::load(&repo, &id)?.is_some() {
        return Ok(());
    }
    bitmap.lane = None;
    ws.write_bitmap(&bitmap)?;
    crate::lane::create(ws, &id.name, Some(&id.scope))?;
    Ok(())
}

#[cfg(test)]
mod scope_tests {
    #[test]
    fn a_remote_url_reads_as_owner_dot_repo() {
        assert_eq!(
            super::scope_of_remote_url("https://github.com/Cocycles/bitx.git").as_deref(),
            Some("cocycles.bitx")
        );
        assert_eq!(
            super::scope_of_remote_url("git@github.com:apache/kafka.git").as_deref(),
            Some("apache.kafka")
        );
        assert_eq!(
            super::scope_of_remote_url("ssh://git@gitlab.example.com:2222/group/sub/my.repo")
                .as_deref(),
            Some("sub.my-repo")
        );
        assert_eq!(super::scope_of_remote_url("/tmp/clones/kafka"), None);
        assert_eq!(super::scope_of_remote_url("https://github.com/only"), None);
    }
}
