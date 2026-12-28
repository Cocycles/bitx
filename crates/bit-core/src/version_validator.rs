//! Legacy's Version validator (`validateVersionInstance`, components/legacy/scope/version-validator.ts, with what it
//! calls: `Dependencies.validate`, `validate-npm-package-name`, the package.json validator's npm types, the envs and
//! dependency-resolver aspects' `validateBeforePersistHook`) and what `Version.parse` itself refuses, over a Version's
//! JSON. bit.cloud runs it whenever it persists a Version: an export it already queued fails there, and the scope's
//! export queue stays held by that export - so bitx runs it before it writes a Version and before it sends one.
//!
//! Every failure is reported (legacy throws at the first), each in legacy's words: `unable to save Version object of
//! "<id>@<version>", …` (or `… hash <hash>, …` when the component isn't known - bit.cloud's form).
//!
//! Where legacy's check depends on the `bitVersion` that made the Version (a bug fixed in that release), it's gated the
//! same way, so a Version an older Bit made isn't refused for it.

use serde_json::{Map, Value};

/// The component a Version is of, when known: its id without a version (`scope/name`) and its version (tag or hash).
#[derive(Debug, Clone, Copy)]
pub struct Of<'a> {
    pub id: &'a str,
    pub version: &'a str,
}

/// The Version `v` (its JSON, as stored) whose hash is `hash`, as legacy validates it before persisting it. `of`: its
/// component, when known (the messages name it, and its version must be a tag or a snap). Each failed rule, in
/// legacy's words.
pub fn validate_version(v: &Value, hash: &str, of: Option<Of>) -> Result<(), Vec<String>> {
    let errors = version_errors(v, hash, of);
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// [`validate_version`]'s failures (empty: valid).
pub fn version_errors(v: &Value, hash: &str, of: Option<Of>) -> Vec<String> {
    let mut c = Checker {
        v,
        hash,
        of,
        message: match of {
            Some(o) => format!("unable to save Version object of \"{}@{}\"", o.id, o.version),
            None => format!("unable to save Version object hash {hash}"),
        },
        errors: Vec::new(),
    };
    c.run();
    c.errors
}

/// Every Version bitx serializes passes through here ([`crate::object::RawObject::json`]): one bit.cloud would refuse
/// is never written (snap and export check first, with what to do about it - this is the backstop for every other
/// writer). `BITX_STRICT_VERSIONS=1` (the e2e suite) makes it a panic, recorded in `BITX_STRICT_VERSIONS_LOG` when set:
/// a case producing an invalid Version fails loudly whatever it expected of the command.
pub fn check_before_write(hash: &str, v: &Value) -> anyhow::Result<()> {
    let errors = version_errors(v, hash, None);
    if errors.is_empty() {
        return Ok(());
    }
    if std::env::var("BITX_STRICT_VERSIONS").is_ok_and(|s| s == "1") {
        if let Some(log) = std::env::var_os("BITX_STRICT_VERSIONS_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
                let _ = writeln!(f, "{hash} ({}):\n{}", std::env::args().skip(1).collect::<Vec<_>>().join(" "), bullet_list(&errors, "  "));
            }
        }
        panic!("BITX_STRICT_VERSIONS: bitx was about to write the Version {hash}, which bit.cloud would refuse:\n{}\n{v:#}", bullet_list(&errors, "  "));
    }
    anyhow::bail!("unable to write the Version {hash}: bit.cloud would refuse to store it:\n{}", bullet_list(&errors, "  "))
}

/// The failures as a list: `<indent>- <failure>`, a failure's further lines indented under it.
pub fn bullet_list(errors: &[String], indent: &str) -> String {
    errors.iter().map(|e| format!("{indent}- {}", e.replace('\n', &format!("\n{indent}  ")))).collect::<Vec<_>>().join("\n")
}

/// The component aspects (`extensionId`, e.g. a custom env) a Version records without a version, as `scope/name`.
pub fn unversioned_aspects(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for x in v["extensions"].as_array().into_iter().flatten().filter_map(|e| e.get("extensionId")).filter(|x| x.is_object()) {
        let version = x.get("version").and_then(Value::as_str).unwrap_or_default();
        if version.is_empty() || version == "latest" {
            let id = match x["scope"].as_str().filter(|s| !s.is_empty()) {
                Some(s) => format!("{s}/{}", x["name"].as_str().unwrap_or_default()),
                None => x["name"].as_str().unwrap_or_default().to_string(),
            };
            out.push(id);
        }
    }
    out
}

const BUILDER: &str = "teambit.pipelines/builder";
const ENVS: &str = "teambit.envs/envs";
const DEPENDENCY_RESOLVER: &str = "teambit.dependencies/dependency-resolver";
const DEFAULT_ENV: &str = "teambit.harmony/node";
const LEGACY_SCHEMA: &str = "0.0.0";
/// legacy's DEPENDENCIES_FIELDS
const DEPENDENCIES_FIELDS: &[&str] = &["dependencies", "devDependencies", "peerDependencies"];
/// legacy's overridesBitInternalFields
const OVERRIDES_BIT_INTERNAL_FIELDS: &[&str] = &["propagate", "exclude", "env", "defaultScope", "extensions"];
/// legacy's componentOverridesForbiddenFields: overridesForbiddenFields + overridesBitInternalFields
const OVERRIDES_FORBIDDEN_FIELDS: &[&str] = &["name", "main", "version", "bit", "propagate", "exclude", "env", "defaultScope", "extensions"];
/// legacy's PackageJsonFile.propsNonUserChangeable()
const PACKAGE_JSON_NON_USER_CHANGEABLE: &[&str] = &["name", "version", "main", "dependencies", "devDependencies", "peerDependencies", "license", "bit"];

struct Checker<'a> {
    v: &'a Value,
    hash: &'a str,
    of: Option<Of<'a>>,
    message: String,
    errors: Vec<String>,
}

/// A component id as legacy's ComponentID reads it from a Version (`{ scope, name, version }`).
#[derive(Debug, Clone, PartialEq)]
struct Cid {
    scope: Option<String>,
    name: String,
    version: Option<String>,
}

impl Cid {
    /// legacy's BitId: a version that's empty or `latest` is no version
    fn has_version(&self) -> bool {
        self.version.as_deref().is_some_and(|v| !v.is_empty() && v != "latest")
    }
    fn without_version(&self) -> String {
        match &self.scope {
            Some(s) => format!("{s}/{}", self.name),
            None => self.name.clone(),
        }
    }
    fn display(&self) -> String {
        match (&self.version, self.has_version()) {
            (Some(v), true) => format!("{}@{v}", self.without_version()),
            _ => self.without_version(),
        }
    }
    /// ComponentIdList.search / filterExact: same name and scope, and the same version (or neither has one)
    fn same_exact(&self, other: &Cid) -> bool {
        self.name == other.name && self.scope == other.scope && self.same_version(other)
    }
    fn same_version(&self, other: &Cid) -> bool {
        match (self.has_version(), other.has_version()) {
            (true, true) => self.version == other.version,
            (false, false) => true,
            _ => false,
        }
    }
}

/// A JSON scalar as JS prints it in a template string.
fn js_str(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Array(a)) => a.iter().map(|x| if x.is_null() { String::new() } else { js_str(Some(x)) }).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JS truthiness of a JSON value (a missing one is undefined, falsy)
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `typeof`, with an array as "array" where an array or an object is expected (legacy's validateType)
fn js_type(v: Option<&Value>, expected: &str) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "object",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) if expected == "array" || expected == "object" => "array",
        Some(Value::Array(_)) | Some(Value::Object(_)) => "object",
    }
}

impl<'a> Checker<'a> {
    fn fail(&mut self, rule: impl std::fmt::Display) {
        self.errors.push(format!("{}, {rule}", self.message));
    }
    /// legacy's validateType: `<message>, expected <field> to be <type>, got <type>`. Whether it passed.
    fn validate_type(&mut self, v: Option<&Value>, field: &str, expected: &str) -> bool {
        let got = js_type(v, expected);
        if got != expected {
            self.fail(format!("expected {field} to be {expected}, got {got}"));
            return false;
        }
        true
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.v.get(key)
    }

    fn bit_version(&self) -> Option<&'a str> {
        self.get("bitVersion").and_then(Value::as_str).filter(|s| !s.is_empty())
    }

    /// `!bitVersion || lt(bitVersion, min)`: a Version made before `min` is exempt (an invalid bitVersion throws in
    /// semver - reported)
    fn made_before(&mut self, min: &str) -> bool {
        let Some(bv) = self.bit_version() else { return true };
        match semver_cmp(bv, min) {
            Some(o) => o == std::cmp::Ordering::Less,
            None => {
                self.invalid_bit_version(bv);
                true
            }
        }
    }
    /// `bitVersion && gt(bitVersion, min)`
    fn made_after(&mut self, min: &str) -> bool {
        let Some(bv) = self.bit_version() else { return false };
        match semver_cmp(bv, min) {
            Some(o) => o == std::cmp::Ordering::Greater,
            None => {
                self.invalid_bit_version(bv);
                false
            }
        }
    }
    fn invalid_bit_version(&mut self, bv: &str) {
        let e = format!("Invalid Version: {bv}");
        if !self.errors.contains(&e) {
            self.errors.push(e);
        }
    }

    fn is_legacy(&self) -> bool {
        match self.get("schema") {
            None | Some(Value::Null) => true,
            Some(s) => !truthy(Some(s)) || s.as_str() == Some(LEGACY_SCHEMA),
        }
    }
    fn schema(&self) -> String {
        self.get("schema").filter(|s| truthy(Some(s))).map(|s| js_str(Some(s))).unwrap_or_else(|| LEGACY_SCHEMA.into())
    }

    /// A component id object as Version.parse builds a ComponentID from it: one without a name or a scope can't be
    /// read at all (legacy's InvalidName / MissingScope).
    fn cid(&mut self, v: &Value, require_scope: bool) -> Option<Cid> {
        let Some(o) = v.as_object() else {
            self.fail(format!("expected a component id to be object, got {}", js_type(Some(v), "object")));
            return None;
        };
        let name = match o.get("name") {
            Some(n) if truthy(Some(n)) => js_str(Some(n)),
            n => {
                self.fail(format!("error: \"{}\" is invalid, component names can only contain alphanumeric, lowercase characters, and the following [\"-\", \"_\", \"$\", \"!\", \"/\"]", js_str(n)));
                return None;
            }
        };
        let name = match o.get("box").filter(|b| truthy(Some(b))) {
            Some(b) => format!("{}/{name}", js_str(Some(b))),
            None => name,
        };
        let scope = o.get("scope").filter(|s| truthy(Some(s))).map(|s| js_str(Some(s)));
        let version = o.get("version").filter(|s| truthy(Some(s))).map(|s| js_str(Some(s)));
        let id = Cid { scope, name, version };
        if require_scope && id.scope.is_none() {
            self.fail(format!("scope is missing from a component-id \"{}\"", id.display()));
            return None;
        }
        Some(id)
    }

    /// A flattened dependency: an id string (`scope/name@version`) or an id object.
    fn flattened_cid(&mut self, v: &Value) -> Option<Cid> {
        let Some(s) = v.as_str() else { return self.cid(v, true) };
        let (id, version) = match s.rfind('@') {
            Some(i) if i > 0 => (&s[..i], Some(s[i + 1..].to_string())),
            _ => (s, None),
        };
        match id.split_once('/') {
            Some((scope, name)) if !scope.is_empty() && !name.is_empty() => Some(Cid { scope: Some(scope.into()), name: name.into(), version: version.filter(|v| !v.is_empty()) }),
            _ => {
                self.fail(format!("scope is missing from a component-id \"{s}\""));
                None
            }
        }
    }

    fn run(&mut self) {
        // what Version.parse and its constructor refuse before the validator runs
        let files = self.get("files");
        let main_file = self.get("mainFile");
        if !truthy(main_file) {
            self.fail("the mainFile is missing");
        } else if !is_valid_path(main_file) {
            self.fail(format!("the mainFile {} is invalid", js_str(main_file)));
        }
        let mut files_paths: Vec<String> = Vec::new();
        match files {
            None | Some(Value::Null) => self.fail("the files are missing"),
            Some(Value::Array(a)) if a.is_empty() => self.fail("the files are missing"),
            Some(Value::Array(a)) => {
                let mut found_main = false;
                for f in a {
                    self.validate_file(f, "file");
                    let rp = f.get("relativePath");
                    if let Some(p) = rp.and_then(Value::as_str) {
                        files_paths.push(p.to_string());
                    } else {
                        files_paths.push(js_str(rp));
                    }
                    if rp.is_some() && rp == main_file {
                        found_main = true;
                    }
                }
                if truthy(main_file) && !found_main {
                    self.fail(format!("unable to find the mainFile {} in the following files list: {}", js_str(main_file), files_paths.join(", ")));
                }
                let dups = case_insensitive_duplicates(&files_paths);
                if !dups.is_empty() {
                    self.errors.push(format!("{} the following files are duplicated {}", self.message, dups.join(", ")));
                }
            }
            Some(other) => {
                self.validate_type(Some(other), "files", "array");
            }
        }
        for key in ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"] {
            self.validate_package_dependencies(self.get(key));
        }
        self.validate_extensions();
        let deps = self.validate_dependencies("dependencies");
        let dev_deps = self.validate_dependencies("devDependencies");
        self.validate_flattened(&deps);
        self.validate_duplicated_dependencies(&deps, &dev_deps);
        if self.get("log").is_none_or(Value::is_null) {
            // (a log that isn't an object - or whose message isn't a string - is read as an empty log by Version.parse)
            self.fail("the log object is missing");
        }
        if let Some(bp) = self.get("bindingPrefix").filter(|b| truthy(Some(b))) {
            self.validate_type(Some(bp), "bindingPrefix", "string");
        }
        self.validate_overrides();
        self.validate_package_json_changed_props();
        self.validate_parents();
        self.validate_schema_fields();
        if let Some(o) = self.of {
            if !o.version.is_empty() && !is_snap(o.version) && !is_tag(o.version) {
                self.fail(format!("the version \"{}\" is invalid. it's not a hash (snap) nor a tag", o.version));
            }
        }
        if self.is_legacy() && self.extensions().iter().any(|e| e.get("name").and_then(Value::as_str) == Some(BUILDER)) {
            self.fail(format!("the extensions should not include \"{BUILDER}\" as of the schema \"{}\"", self.schema()));
        }
    }

    /// legacy's validateFile: a file of `files` (`file`, its hash in `file`) or a builder artifact (`artifact`, its
    /// hash in `file` too in the stored JSON).
    fn validate_file(&mut self, f: &Value, field: &str) {
        if !f.is_object() {
            self.validate_type(Some(f), field, "object");
            if f.is_null() {
                self.fail(format!("expected {field} to be object, got null"));
            }
            return;
        }
        let rp = f.get("relativePath");
        if !is_valid_path(rp) {
            self.fail(format!("the {field} {} is invalid", js_str(rp)));
        }
        let name = f.get("name");
        if !truthy(name) && field != "artifact" {
            self.fail(format!("the {field} {} is missing the name attribute", js_str(rp)));
        }
        let hash = f.get("file");
        if !truthy(hash) {
            self.fail(format!("the {field} {} is missing the hash", js_str(rp)));
            return;
        }
        if field != "artifact" && truthy(name) {
            self.validate_type(name, &format!("{field}.name"), "string");
        }
        self.validate_type(hash, &format!("{field}.file.hash"), "string");
    }

    fn validate_package_dependencies(&mut self, deps: Option<&Value>) {
        // (`|| {}`: a missing or falsy value is an empty object)
        let Some(deps) = deps.filter(|d| truthy(Some(d))) else { return };
        if !self.validate_type(Some(deps), "packageDependencies", "object") {
            return;
        }
        for (name, version) in deps.as_object().into_iter().flatten() {
            let errors = npm_package_name_errors(name);
            if !errors.is_empty() {
                // (legacy's own wording: no "unable to save" prefix)
                self.errors.push(format!("{name} is invalid package name, errors:  {}", errors.join(",")));
            }
            self.validate_type(Some(version), &format!("version of \"{name}\""), "string");
        }
    }

    fn extensions(&self) -> Vec<&'a Value> {
        self.get("extensions").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default()
    }

    /// The component aspects' ids (`extensionId`), readable ones only.
    fn extension_ids(&mut self) -> Vec<Cid> {
        let mut out = Vec::new();
        for e in self.extensions() {
            if let Some(x) = e.get("extensionId").filter(|x| truthy(Some(x))) {
                // (unreadable ids are reported by validate_extensions)
                let mut quiet = Checker { v: self.v, hash: self.hash, of: self.of, message: String::new(), errors: Vec::new() };
                if let Some(id) = quiet.cid(x, true) {
                    out.push(id);
                }
            }
        }
        out
    }

    fn validate_extensions(&mut self) {
        // (extensions that aren't a list are read as none by Version.parse)
        let exts = self.extensions();
        if exts.is_empty() {
            return;
        }
        // duplicated entries (by legacy's stringId: the id with its version, else the name, else the legacy id)
        let mut seen = std::collections::HashSet::new();
        let mut dups: Vec<String> = Vec::new();
        let mut ids: Vec<Option<Cid>> = Vec::new();
        for e in &exts {
            let id = match e.get("extensionId").filter(|x| truthy(Some(x))) {
                Some(x) => self.cid(x, true),
                None => None,
            };
            let string_id = match &id {
                Some(id) => id.display(),
                None if e.get("extensionId").is_some_and(|x| truthy(Some(x))) => String::new(),
                None => [e.get("name"), e.get("id")].into_iter().find(|v| truthy(*v)).map(js_str).unwrap_or_default(),
            };
            if !string_id.is_empty() && !seen.insert(string_id.clone()) {
                dups.push(string_id);
            }
            ids.push(id);
        }
        // a bug causing duplicate aspects was fixed in 0.0.882: Versions made before it may have them
        if !dups.is_empty() && !self.made_before("0.0.882") {
            self.errors.push(format!("{} the following extensions entries are duplicated {}", self.message, dups.join(", ")));
        }
        for (e, id) in exts.iter().zip(&ids) {
            if let Some(id) = id {
                if !id.has_version() {
                    let s = id.display();
                    self.fail(format!("the extensions.{s} {s} does not have a version"));
                }
            }
            // (the remove sign "-" reads as an empty config)
            if let Some(config) = e.get("config").filter(|c| truthy(Some(c)) && c.as_str() != Some("-")) {
                self.validate_type(Some(config), "extension.config", "object");
            }
        }
        // the builder's artifacts: valid files, none duplicated
        let builder = exts.iter().find(|e| e.get("name").and_then(Value::as_str) == Some(BUILDER));
        for artifact in builder.and_then(|b| b["data"]["artifacts"].as_array()).into_iter().flatten() {
            let files: Vec<&Value> = artifact["files"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
            for f in &files {
                self.validate_file(f, "artifact");
            }
            let paths: Vec<String> = files.iter().map(|f| js_str(f.get("relativePath"))).collect();
            let dups = case_insensitive_duplicates(&paths);
            if !dups.is_empty() {
                self.errors.push(format!("{} the following artifact files are duplicated {}", self.message, dups.join(", ")));
            }
        }
        // the aspects' own checks (ExtensionDataList.validateBeforePersistHook: the envs aspect, then the
        // dependency-resolver), each from the Bit version that introduced it
        let envs = exts.iter().find(|e| e.get("name").and_then(Value::as_str) == Some(ENVS));
        if let Some(msg) = envs.and_then(|e| env_id_mismatch(e)) {
            if !self.made_before("1.9.82") {
                self.errors.push(format!("{} {msg}", self.message));
            }
            return;
        }
        let dr = exts.iter().find(|e| e.get("name").and_then(Value::as_str) == Some(DEPENDENCY_RESOLVER));
        let dr_errors = dr.map(|e| dependency_resolver_data_errors(&e["data"])).unwrap_or_default();
        if !dr_errors.is_empty() && !self.made_before("1.9.107") {
            for msg in dr_errors {
                self.errors.push(format!("{} {msg}", self.message));
            }
        }
    }

    /// legacy's Dependencies.validate of `dependencies` / `devDependencies`, and what Version.parse requires of them.
    /// The ids read.
    fn validate_dependencies(&mut self, key: &str) -> Vec<Cid> {
        let message = match self.of {
            Some(o) => format!("failed validating the dependencies of {}@{}.", o.id, o.version),
            None => "failed validating the dependencies.".to_string(),
        };
        let deps = match self.get(key) {
            None | Some(Value::Null) => return Vec::new(),
            Some(Value::Array(a)) => a,
            Some(other) => {
                self.errors.push(format!("{message}, expected dependencies to be array, got {}", js_type(Some(other), "array")));
                return Vec::new();
            }
        };
        let mut ids: Vec<(Cid, &Value)> = Vec::new();
        for d in deps {
            if !d.is_object() {
                self.errors.push(format!("{message}, expected dependency to be object, got {}", js_type(Some(d), "object")));
                continue;
            }
            let Some(raw_id) = d.get("id").filter(|i| truthy(Some(i))) else {
                self.errors.push("one of the dependencies is missing ID".to_string());
                continue;
            };
            // Version.parse: a dependency id without a scope is from a Bit before ids had scopes
            if raw_id.get("scope").is_none_or(|s| !truthy(Some(s))) && raw_id.is_object() {
                self.errors.push(format!(
                    "components in your workspace (e.g. \"{}\") were tagged/snapped with older bit version (before v14.8.0), please bit-export with the same bit version.",
                    js_str(raw_id.get("name"))
                ));
                continue;
            }
            if let Some(id) = self.cid(raw_id, true) {
                ids.push((id, d));
            }
        }
        let field = if key == "dependencies" { "dependency" } else { "devDependency" };
        let self_id = self.of.map(|o| {
            let (scope, name) = o.id.split_once('/').unwrap_or(("", o.id));
            Cid { scope: Some(scope.to_string()).filter(|s| !s.is_empty()), name: name.to_string(), version: Some(o.version.to_string()) }
        });
        let mut reported_dup = std::collections::HashSet::new();
        for (id, d) in &ids {
            if ids.iter().filter(|(x, _)| x.same_exact(id)).count() > 1 && reported_dup.insert(id.display()) {
                self.errors.push(format!("a dependency {} is duplicated", id.display()));
            }
            if let (Some(me), Some(o)) = (&self_id, self.of) {
                if me.same_exact(id) {
                    self.errors.push(format!("failed validating {}@{}, one of the dependencies has the same id as the component", o.id, o.version));
                }
            }
            for prop in d.as_object().into_iter().flat_map(Map::keys) {
                if !["id", "relativePaths", "packageName", "versionRange"].contains(&prop.as_str()) {
                    self.errors.push(format!("a dependency {} has an undetected property \"{prop}\"", id.display()));
                }
            }
            // (bitx: a dependency must have a version - its flattened dependencies would be missing it too)
            if !id.has_version() {
                self.fail(format!("the {field} {} does not have a version", id.display()));
            }
        }
        ids.into_iter().map(|(id, _)| id).collect()
    }

    /// The flattened dependencies, when they're in the Version itself (not in their own object, then they aren't
    /// loaded for the check): each with a version, and every component aspect among them.
    fn validate_flattened(&mut self, deps: &[Cid]) {
        if truthy(self.get("flattenedDependenciesRef")) {
            return;
        }
        let mut flattened: Vec<Cid> = Vec::new();
        for key in ["flattenedDependencies", "flattenedDevDependencies"] {
            match self.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::Array(a)) => {
                    for d in a {
                        if let Some(id) = self.flattened_cid(d) {
                            flattened.push(id);
                        }
                    }
                }
                Some(other) => {
                    self.validate_type(Some(other), "dependencies", "array");
                }
            }
        }
        if !deps.is_empty() && flattened.is_empty() {
            self.fail("it has dependencies but its flattenedDependencies is empty");
        }
        for d in &flattened {
            if !d.has_version() {
                self.fail(format!("the flattenedDependency {} does not have a version", d.display()));
            }
        }
        // before 0.0.947 some extensions weren't saved in the flattened dependencies
        if self.made_after("0.0.947") {
            for ext in self.extension_ids() {
                if !flattened.iter().any(|f| f.same_exact(&ext)) {
                    self.fail(format!("the extension {} is missing from the flattenedDependencies", ext.display()));
                }
            }
        }
    }

    /// The same component in the dependencies and dev dependencies, whatever the versions (legacy's BitError).
    fn validate_duplicated_dependencies(&mut self, deps: &[Cid], dev_deps: &[Cid]) {
        let all: Vec<&Cid> = deps.iter().chain(dev_deps).collect();
        let mut dups: Vec<(String, Vec<String>)> = Vec::new();
        for id in &all {
            let key = id.without_version();
            if dups.iter().any(|(k, _)| *k == key) {
                continue;
            }
            let same: Vec<String> = all.iter().filter(|x| x.without_version() == key).map(|x| x.display()).collect();
            if same.len() > 1 {
                dups.push((key, same));
            }
        }
        if dups.is_empty() {
            return;
        }
        let details = dups.iter().map(|(id, same)| format!("\"{id}\" shows as the following: {} ", same.join(", "))).collect::<Vec<_>>().join("\n");
        self.errors.push(format!(
            "some dependencies are duplicated, see details below.\nif you added a dependency to \"overrides\" configuration with a plus sign, make sure to add it with a minus sign in the other dependency type\nfor example, {{ dependencies: {{ \"bar/foo\": \"+\" }}, devDependencies: {{ \"bar/foo\": \"-\" }} }}\n\n{details}"
        ));
    }

    fn validate_overrides(&mut self) {
        let Some(overrides) = self.get("overrides").and_then(Value::as_object) else { return };
        for (field, value) in overrides {
            if OVERRIDES_FORBIDDEN_FIELDS.contains(&field.as_str()) {
                self.fail(format!("the \"overrides\" has a forbidden key \"{field}\""));
                continue;
            }
            let path = format!("overrides.{field}");
            if DEPENDENCIES_FIELDS.contains(&field.as_str()) {
                if !self.validate_type(Some(value), &path, "object") {
                    continue;
                }
                let Some(m) = value.as_object() else {
                    self.fail(format!("expected {path} to be object, got null"));
                    continue;
                };
                for (pkg, ver) in m {
                    self.validate_type(Some(ver), &format!("version of \"{pkg}\""), "string");
                }
            } else if !OVERRIDES_BIT_INTERNAL_FIELDS.contains(&field.as_str()) {
                if let Some(result) = npm_field_errors(field, value) {
                    self.fail(format!("\"{path}\" is a package.json field but is not compliant with npm requirements. {result}"));
                }
            }
        }
    }

    fn validate_package_json_changed_props(&mut self) {
        let Some(props) = self.get("packageJsonChangedProps").filter(|p| truthy(Some(p))) else { return };
        if !self.validate_type(Some(props), "packageJsonChangedProps", "object") {
            return;
        }
        for (prop, value) in props.as_object().into_iter().flatten() {
            if PACKAGE_JSON_NON_USER_CHANGEABLE.contains(&prop.as_str()) {
                self.fail(format!("the packageJsonChangedProps should not override the prop {prop}"));
                continue;
            }
            if let Some(result) = npm_field_errors(prop, value) {
                self.fail(format!("the generated package.json field \"{prop}\" is not compliant with npm requirements. {result}"));
            }
        }
    }

    fn validate_parents(&mut self) {
        let parents: Vec<&Value> = match self.get("parents") {
            Some(Value::Array(a)) => a.iter().collect(),
            Some(p) if truthy(Some(p)) => {
                self.validate_type(Some(p), "parents", "array");
                Vec::new()
            }
            _ => Vec::new(),
        };
        for p in &parents {
            let s = js_str(Some(p));
            if s == self.hash {
                self.fail(format!("its parent has the same hash as itself: {s}"));
            }
            if !p.as_str().is_some_and(is_snap) {
                self.fail(format!("its parent \"{s}\" is not a valid snap (40 chars hex)."));
            }
        }
        if let Some(squashed) = self.get("squashed").filter(|s| truthy(Some(s))) {
            match squashed.get("previousParents") {
                Some(Value::Array(a)) => {
                    if a.iter().any(|r| !truthy(Some(r))) {
                        self.errors.push("failed creating a Ref object, the hash argument is empty".into());
                    }
                }
                other => {
                    self.validate_type(other, "squashed.previousParents", "array");
                }
            }
        }
        if let Some(unrelated) = self.get("unrelated").filter(|u| truthy(Some(u))) {
            let head = unrelated.get("head");
            if !truthy(head) {
                self.errors.push("failed creating a Ref object, the hash argument is empty".into());
            } else {
                let head = js_str(head);
                // (fixed in 0.2.33: Versions made before it may have it)
                if parents.iter().any(|p| js_str(Some(p)) == head) && self.made_after("0.2.33") {
                    self.fail(format!("the unrelated.head is the same as the parent: {head}"));
                }
            }
        }
    }

    /// A Version of a schema past the legacy one has none of the legacy-only fields.
    fn validate_schema_fields(&mut self) {
        if self.is_legacy() {
            return;
        }
        let schema = self.schema();
        for field in ["compiler", "tester", "dists", "mainDistFile"] {
            if truthy(self.get(field)) {
                self.fail(format!("the {field} field is not permitted according to schema \"{schema}\""));
            }
        }
        for field in ["customResolvedPaths", "compilerPackageDependencies", "testerPackageDependencies"] {
            if let Some(v) = self.get(field).filter(|v| truthy(Some(v))) {
                let empty = match v {
                    Value::Array(a) => a.is_empty(),
                    Value::Object(o) => o.is_empty(),
                    // (lodash isEmpty: a string by its length, a number or boolean is empty)
                    Value::String(s) => s.is_empty(),
                    _ => true,
                };
                if !empty {
                    self.fail(format!("the {field} field is cannot have values according to schema \"{schema}\""));
                }
            }
        }
        for field in ["dependencies", "devDependencies"] {
            for d in self.get(field).and_then(Value::as_array).into_iter().flatten() {
                match d.get("relativePaths") {
                    Some(Value::Array(a)) if a.is_empty() => {}
                    // (legacy reads `relativePaths.length`: a dependency without them fails it too)
                    None | Some(Value::Null) => {
                        self.fail(format!("the {field} should not have relativePaths according to schema \"{schema}\" (the dependency {} has none, not even an empty list)", js_str(d["id"].get("name"))));
                    }
                    Some(Value::String(s)) if s.is_empty() => {}
                    _ => {
                        self.fail(format!("the {field} should not have relativePaths according to schema \"{schema}\""));
                    }
                }
            }
        }
    }
}

/// The envs aspect's validateEnvId: the env in its config and the env it loaded (its data) differ.
fn env_id_mismatch(ext: &Value) -> Option<String> {
    let config_env = ext["config"].get("env").filter(|e| truthy(Some(e)))?;
    let data_id = ext["data"].get("id").filter(|e| truthy(Some(e)))?;
    if config_env == data_id {
        return None;
    }
    let (config_env, data_id) = (js_str(Some(config_env)), js_str(Some(data_id)));
    Some(if data_id == DEFAULT_ENV {
        format!(
            "the env id \"{data_id}\" is set to the default env ({DEFAULT_ENV}) in the aspect data, but it is set to \"{config_env}\" in the aspect config.\nthis may indicate that the env was not loaded properly. try running \"bit install\" to ensure the env is correctly loaded.\nto explicitly set the default env, use \"bit env set\" command."
        )
    } else {
        format!("env id \"{data_id}\" is different from the id in the envs aspect config \"{config_env}\".\nif needed, use \"bit env set\" command to align the env id")
    })
}

/// The dependency-resolver's validateAspectData: each dependency's version and each policy's version a valid
/// specifier.
fn dependency_resolver_data_errors(data: &Value) -> Vec<String> {
    const PREFIX: &str = "failed validating teambit.dependencies/dependency-resolver aspect-data.";
    const ALLOWED_PREFIXES: &[&str] = &["https://", "git:", "git+ssh://", "git+https://"];
    let mut out = Vec::new();
    let deps: Vec<&Value> = data["dependencies"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    for dep in &deps {
        let version = dep.get("version");
        let ok = match version.and_then(Value::as_str) {
            Some(v) => is_valid_version_specifier(v) || (dep["__type"] == "component" && is_snap(v)) || ALLOWED_PREFIXES.iter().any(|p| v.starts_with(p)),
            None => false,
        };
        if !ok {
            out.push(format!("{PREFIX} the dependency version \"{}\" of {} is not a valid semver version or range", js_str(version), js_str(dep.get("id"))));
        }
    }
    for policy in data["policy"].as_array().into_iter().flatten() {
        let version = policy["value"].get("version");
        let id = js_str(policy.get("dependencyId"));
        let v = version.and_then(Value::as_str);
        if v == Some("*") {
            // only for packages, not components
            let is_comp = deps.iter().any(|d| d["__type"] == "component" && d.get("packageName") == policy.get("dependencyId"));
            if !is_comp {
                continue;
            }
            out.push(format!("{PREFIX} the policy version \"*\" of {id} is not valid for components, only for packages.\nas an alternative, you can use \"+\" to keep the same version installed in the workspace"));
        }
        let ok = v.is_some_and(|v| is_valid_version_specifier(v) || v == "-" || matches!(v, "+" | "+^" | "+~") || ALLOWED_PREFIXES.iter().any(|p| v.starts_with(p)));
        if !ok {
            out.push(format!("{PREFIX} the policy version \"{}\" of {id} is not a valid semver version or range", js_str(version)));
        }
    }
    out
}

/// The dependency-resolver's isValidVersionSpecifier: an exact version or a range, a protocol (`workspace:`, `file:`,
/// git), a tarball URL of the npm registry, an alias (`npm:<name>@<spec>`) or a dist-tag.
pub fn is_valid_version_specifier(spec: &str) -> bool {
    let t = spec.trim();
    if t.is_empty() {
        return false;
    }
    if semver_valid(t) || crate::install::range::Range::parse(t).is_some() {
        return true;
    }
    if ["workspace:", "file:", "link:", "git:", "git+http:", "git+https:", "git+ssh:", "ssh:"].iter().any(|p| t.starts_with(p)) {
        return true;
    }
    if is_npm_registry_tarball(t) {
        return true;
    }
    if let Some(alias) = t.strip_prefix("npm:") {
        let from = usize::from(alias.starts_with('@'));
        let version_start = alias[from..].find('@').map(|i| i + from);
        let alias_name = version_start.map_or(alias, |i| &alias[..i]);
        let part_ok = |p: &str| !p.is_empty() && !p.chars().any(|c| c == '/' || c == '@' || c.is_whitespace());
        let name_ok = match alias_name.strip_prefix('@') {
            Some(scoped) => scoped.split_once('/').is_some_and(|(s, n)| part_ok(s) && part_ok(n)),
            None => part_ok(alias_name),
        };
        if !name_ok {
            return false;
        }
        return version_start.is_none_or(|i| is_valid_version_specifier(&alias[i + 1..]));
    }
    let mut chars = t.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `^https?://registry\.npmjs\.org/.+/-.+\.tgz(?:[#?].*)?$`
fn is_npm_registry_tarball(t: &str) -> bool {
    let Some(rest) = t.strip_prefix("https://registry.npmjs.org/").or_else(|| t.strip_prefix("http://registry.npmjs.org/")) else { return false };
    rest.match_indices(".tgz").any(|(i, _)| {
        let after = &rest[i + 4..];
        let before = &rest[..i];
        (after.is_empty() || after.starts_with(['#', '?'])) && before.match_indices("/-").any(|(j, _)| j >= 1 && j + 2 < before.len())
    })
}

/// legacy's isValidPath (bit.cloud runs on Linux: a path starting with `/` is absolute).
pub fn is_valid_path(p: Option<&Value>) -> bool {
    let Some(s) = p.and_then(Value::as_str) else { return false };
    !(s.is_empty()
        || ['<', '>', '|', '?', '*', ':', '"'].iter().any(|c| s.contains(*c))
        || s.encode_utf16().count() > 4096
        || s.contains('\0')
        || s.starts_with('/')
        || s.starts_with("./")
        || s.contains('\\')
        || s.split('/').any(|seg| seg == ".." || seg == "."))
}

/// Every path colliding with another when compared case-insensitively (each occurrence, in order).
fn case_insensitive_duplicates(paths: &[String]) -> Vec<String> {
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for p in paths {
        *counts.entry(p.to_lowercase()).or_default() += 1;
    }
    paths.iter().filter(|p| counts[&p.to_lowercase()] > 1).cloned().collect()
}

/// validate-npm-package-name's errors (its warnings - capitals, length, core module names - don't make a name
/// invalid for old packages, so legacy accepts them).
pub fn npm_package_name_errors(name: &str) -> Vec<&'static str> {
    let mut errors = Vec::new();
    if name.is_empty() {
        errors.push("name length must be greater than zero");
    }
    if name.starts_with('.') {
        errors.push("name cannot start with a period");
    }
    if name.starts_with('_') {
        errors.push("name cannot start with an underscore");
    }
    if name.trim() != name {
        errors.push("name cannot contain leading or trailing spaces");
    }
    match name.to_lowercase().as_str() {
        "node_modules" => errors.push("node_modules is a blacklisted name"),
        "favicon.ico" => errors.push("favicon.ico is a blacklisted name"),
        _ => {}
    }
    let uri_clean = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c));
    if !uri_clean(name) {
        // a scoped name: `@<scope>/<name>`, both URL-friendly
        let scoped = name.strip_prefix('@').and_then(|r| r.split_once('/')).is_some_and(|(user, pkg)| !user.is_empty() && !pkg.is_empty() && !pkg.contains('/') && uri_clean(user) && uri_clean(pkg));
        if !scoped {
            errors.push("name can only contain URL-friendly characters");
        }
    }
    errors
}

/// The package.json validator's type check of a field npm defines (`Type for field <name>, was expected to be <types>,
/// not <type>`); None for a field npm doesn't define or a value of its type. Fields npm defines without a type
/// (`bugs`, `author`, `contributors`) fail it whatever their value, as in legacy - and so do the names an object
/// literal inherits in JS (`constructor`, `toString` …), which legacy's lookup finds too.
fn npm_field_errors(name: &str, value: &Value) -> Option<String> {
    let types: &[&str] = match name {
        "name" | "version" | "description" | "homepage" | "license" | "main" => &["string"],
        "keywords" | "licenses" | "files" | "bundledDependencies" | "bundleDependencies" | "os" | "cpu" => &["array"],
        "bin" | "repository" => &["string", "object"],
        "man" => &["string", "array"],
        "directories" | "scripts" | "config" | "dependencies" | "devDependencies" | "optionalDependencies" | "engines" | "publishConfig" => &["object"],
        "engineStrict" | "preferGlobal" | "private" => &["boolean"],
        "bugs" | "author" | "contributors" => &[],
        "constructor" | "hasOwnProperty" | "isPrototypeOf" | "propertyIsEnumerable" | "toLocaleString" | "toString" | "valueOf" | "__proto__" | "__defineGetter__" | "__defineSetter__" | "__lookupGetter__" | "__lookupSetter__" => &[],
        _ => return None,
    };
    let value_type = match value {
        Value::Array(_) => "array",
        Value::Null | Value::Object(_) => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
    };
    if types.contains(&value_type) {
        return None;
    }
    Some(format!("Type for field {name}, was expected to be {}, not {value_type}", types.join(" or ")))
}

/// A snap: 40 hex characters.
pub fn is_snap(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A tag: a valid semver version (node-semver's `valid`).
pub fn is_tag(s: &str) -> bool {
    semver_valid(s)
}

/// node-semver's strict `valid`: `v?MAJOR.MINOR.PATCH(-PRE)?(+BUILD)?`, no leading zeros, at most 256 characters.
pub fn semver_valid(s: &str) -> bool {
    strict_semver(s).is_some()
}

fn strict_semver(s: &str) -> Option<crate::semver::Semver> {
    if s.len() > 256 {
        return None;
    }
    let s = s.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    let (s, build) = match s.split_once('+') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    if let Some(b) = build {
        if b.split('.').any(|id| id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
            return None;
        }
    }
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (s, None),
    };
    let numeric = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (p == "0" || !p.starts_with('0'));
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| numeric(p)) {
        return None;
    }
    let mut pre_ids = Vec::new();
    if let Some(p) = pre {
        for id in p.split('.') {
            let all_digits = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
            let ok = if all_digits { numeric(id) } else { !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') };
            if !ok {
                return None;
            }
            pre_ids.push(id.to_string());
        }
    }
    const MAX_SAFE: u64 = 9_007_199_254_740_991;
    let n = |p: &str| p.parse::<u64>().ok().filter(|n| *n <= MAX_SAFE);
    Some(crate::semver::Semver { major: n(parts[0])?, minor: n(parts[1])?, patch: n(parts[2])?, pre: pre_ids })
}

/// node-semver's `compare` (build metadata ignored); None when `a` isn't a valid version (semver throws).
fn semver_cmp(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    Some(strict_semver(a)?.cmp(&strict_semver(b)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const H: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const P: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const F: &str = "cccccccccccccccccccccccccccccccccccccccc";

    /// A minimal valid Version, as bitx writes one: a dependency on org.s/b, the custom env org.envs/my-env as an
    /// aspect, both in the flattened dependencies.
    fn valid() -> Value {
        json!({
            "files": [{ "file": F, "relativePath": "index.ts", "name": "index.ts", "test": false }, { "file": F, "relativePath": "foo.spec.ts", "name": "foo.spec.ts", "test": true }],
            "mainFile": "index.ts",
            "schema": "2.0.0",
            "log": { "message": "first", "date": "1766570000000", "username": "dev", "email": "dev@example.com" },
            "dependencies": [{ "id": { "scope": "org.s", "name": "b", "version": "1.0.0" }, "relativePaths": [], "packageName": "@org/s.b" }],
            "devDependencies": [],
            "flattenedDependencies": [{ "scope": "org.s", "name": "b", "version": "1.0.0" }, { "scope": "org.envs", "name": "my-env", "version": "2.0.0" }],
            "extensions": [
                { "extensionId": { "scope": "org.envs", "name": "my-env", "version": "2.0.0" }, "config": {}, "data": {} },
                { "config": { "env": "org.envs/my-env" }, "data": { "id": "org.envs/my-env" }, "name": "teambit.envs/envs" },
                { "config": {}, "data": { "dependencies": [
                    { "id": "org.s/b", "version": "1.0.0", "__type": "component", "packageName": "@org/s.b" },
                    { "id": "lodash", "version": "^4.17.21", "__type": "package" }
                ], "policy": [{ "dependencyId": "lodash", "lifecycleType": "runtime", "value": { "version": "^4.17.21" } }] }, "name": "teambit.dependencies/dependency-resolver" },
                { "config": {}, "data": { "artifacts": [{ "task": { "id": "teambit.compilation/compiler" }, "files": [{ "relativePath": "dist/index.js", "file": F }] }] }, "name": "teambit.pipelines/builder" }
            ],
            "packageDependencies": { "lodash": "^4.17.21" },
            "devPackageDependencies": { "@types/jest": "29.5.0" },
            "peerPackageDependencies": {},
            "overrides": { "dependencies": { "lodash": "^4.17.21" } },
            "packageJsonChangedProps": {},
            "parents": [P],
            "bitVersion": "2.2.164+bitx.0.1.0-beta.5",
        })
    }

    fn errors(v: &Value) -> Vec<String> {
        version_errors(v, H, None)
    }

    /// `edit` breaks the valid Version: the one failure is `expected` (its text after `unable to save Version object
    /// hash <H>, ` when it has that prefix).
    fn refused(edit: impl FnOnce(&mut Value), expected: &str) {
        let mut v = valid();
        edit(&mut v);
        let errs = errors(&v);
        let prefix = format!("unable to save Version object hash {H}, ");
        assert!(errs.iter().any(|e| e == expected || e.strip_prefix(&prefix) == Some(expected)), "expected {expected:?}, got {errs:#?}");
    }

    #[test]
    fn a_valid_version_passes() {
        assert_eq!(errors(&valid()), Vec::<String>::new());
        assert!(validate_version(&valid(), H, Some(Of { id: "org.s/a", version: "1.0.0" })).is_ok());
        assert!(validate_version(&valid(), H, Some(Of { id: "org.s/a", version: H })).is_ok());
    }

    #[test]
    fn messages_name_the_component_when_known() {
        let mut v = valid();
        v["mainFile"] = json!("");
        let errs = version_errors(&v, H, Some(Of { id: "org.s/a", version: "1.0.1" }));
        assert!(errs.contains(&"unable to save Version object of \"org.s/a@1.0.1\", the mainFile is missing".to_string()), "{errs:?}");
        assert!(errors(&v).contains(&format!("unable to save Version object hash {H}, the mainFile is missing")));
    }

    #[test]
    fn main_file_missing() {
        refused(|v| { v.as_object_mut().unwrap().remove("mainFile"); }, "the mainFile is missing");
    }

    #[test]
    fn main_file_invalid_path() {
        for bad in ["/abs/index.ts", "./index.ts", "a/../index.ts", "a\\b.ts", "a:b.ts", "a/./b.ts"] {
            refused(|v| v["mainFile"] = json!(bad), &format!("the mainFile {bad} is invalid"));
        }
    }

    #[test]
    fn main_file_not_in_files() {
        refused(|v| v["mainFile"] = json!("main.ts"), "unable to find the mainFile main.ts in the following files list: index.ts, foo.spec.ts");
    }

    #[test]
    fn files_missing_or_empty() {
        refused(|v| { v.as_object_mut().unwrap().remove("files"); }, "the files are missing");
        refused(|v| v["files"] = json!([]), "the files are missing");
    }

    #[test]
    fn files_not_an_array() {
        refused(|v| v["files"] = json!({ "a": 1 }), "expected files to be array, got object");
    }

    #[test]
    fn file_invalid_path() {
        refused(|v| v["files"][1]["relativePath"] = json!("../foo.spec.ts"), "the file ../foo.spec.ts is invalid");
    }

    #[test]
    fn file_missing_name() {
        refused(|v| { v["files"][1].as_object_mut().unwrap().remove("name"); }, "the file foo.spec.ts is missing the name attribute");
    }

    #[test]
    fn file_missing_hash() {
        refused(|v| v["files"][1]["file"] = json!(""), "the file foo.spec.ts is missing the hash");
    }

    #[test]
    fn file_name_not_a_string() {
        refused(|v| v["files"][1]["name"] = json!(5), "expected file.name to be string, got number");
    }

    #[test]
    fn file_hash_not_a_string() {
        refused(|v| v["files"][1]["file"] = json!({ "hash": F }), "expected file.file.hash to be string, got object");
    }

    #[test]
    fn file_not_an_object() {
        refused(|v| v["files"][1] = json!("foo.spec.ts"), "expected file to be object, got string");
    }

    #[test]
    fn files_duplicated_case_insensitively() {
        let mut v = valid();
        v["files"][1]["relativePath"] = json!("Index.ts");
        assert!(errors(&v).contains(&format!("unable to save Version object hash {H} the following files are duplicated index.ts, Index.ts")), "{:?}", errors(&v));
    }

    #[test]
    fn package_dependencies_not_an_object() {
        refused(|v| v["devPackageDependencies"] = json!(["lodash"]), "expected packageDependencies to be object, got array");
    }

    #[test]
    fn package_dependency_invalid_name() {
        refused(|v| v["packageDependencies"][".hidden"] = json!("1.0.0"), ".hidden is invalid package name, errors:  name cannot start with a period");
        refused(|v| v["peerPackageDependencies"]["a b"] = json!("1.0.0"), "a b is invalid package name, errors:  name can only contain URL-friendly characters");
        refused(|v| v["packageDependencies"]["node_modules"] = json!("1.0.0"), "node_modules is invalid package name, errors:  node_modules is a blacklisted name");
        // what's only a warning (capitals, a core module's name) is valid for old packages
        let mut v = valid();
        v["packageDependencies"]["JSONStream"] = json!("1.0.0");
        v["packageDependencies"]["fs"] = json!("1.0.0");
        v["packageDependencies"]["@scope/pkg"] = json!("1.0.0");
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn package_dependency_version_not_a_string() {
        refused(|v| v["packageDependencies"]["lodash"] = json!(4), "expected version of \"lodash\" to be string, got number");
    }

    #[test]
    fn extensions_duplicated() {
        let mut v = valid();
        let dup = v["extensions"][0].clone();
        v["extensions"].as_array_mut().unwrap().push(dup);
        assert!(errors(&v).contains(&format!("unable to save Version object hash {H} the following extensions entries are duplicated org.envs/my-env@2.0.0")), "{:?}", errors(&v));
        // a Version made before 0.0.882 may have them
        v["bitVersion"] = json!("0.0.880");
        assert!(!errors(&v).iter().any(|e| e.contains("duplicated")), "{:?}", errors(&v));
    }

    #[test]
    fn extension_id_without_a_version() {
        refused(|v| v["extensions"][0]["extensionId"]["version"] = Value::Null, "the extensions.org.envs/my-env org.envs/my-env does not have a version");
        refused(|v| v["extensions"][0]["extensionId"]["version"] = json!("latest"), "the extensions.org.envs/my-env org.envs/my-env does not have a version");
    }

    #[test]
    fn extension_id_without_a_scope() {
        refused(|v| { v["extensions"][0]["extensionId"].as_object_mut().unwrap().remove("scope"); }, "scope is missing from a component-id \"my-env@2.0.0\"");
    }

    #[test]
    fn extension_config_not_an_object() {
        refused(|v| v["extensions"][0]["config"] = json!("on"), "expected extension.config to be object, got string");
        refused(|v| v["extensions"][0]["config"] = json!([1]), "expected extension.config to be object, got array");
        // the remove sign reads as an empty config
        let mut v = valid();
        v["extensions"][0]["config"] = json!("-");
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn artifact_invalid_path() {
        refused(|v| v["extensions"][3]["data"]["artifacts"][0]["files"][0]["relativePath"] = json!("/dist/index.js"), "the artifact /dist/index.js is invalid");
    }

    #[test]
    fn artifact_missing_hash() {
        refused(|v| { v["extensions"][3]["data"]["artifacts"][0]["files"][0].as_object_mut().unwrap().remove("file"); }, "the artifact dist/index.js is missing the hash");
    }

    #[test]
    fn artifact_hash_not_a_string() {
        refused(|v| v["extensions"][3]["data"]["artifacts"][0]["files"][0]["file"] = json!(7), "expected artifact.file.hash to be string, got number");
    }

    #[test]
    fn artifacts_duplicated() {
        let mut v = valid();
        v["extensions"][3]["data"]["artifacts"][0]["files"].as_array_mut().unwrap().push(json!({ "relativePath": "dist/INDEX.js", "file": F }));
        assert!(errors(&v).contains(&format!("unable to save Version object hash {H} the following artifact files are duplicated dist/index.js, dist/INDEX.js")), "{:?}", errors(&v));
    }

    #[test]
    fn env_config_and_data_differ() {
        let mut v = valid();
        v["extensions"][1]["data"]["id"] = json!("org.envs/other-env");
        assert!(errors(&v).iter().any(|e| e.ends_with("env id \"org.envs/other-env\" is different from the id in the envs aspect config \"org.envs/my-env\".\nif needed, use \"bit env set\" command to align the env id")), "{:?}", errors(&v));
        v["extensions"][1]["data"]["id"] = json!(DEFAULT_ENV);
        assert!(errors(&v).iter().any(|e| e.contains("is set to the default env (teambit.harmony/node) in the aspect data, but it is set to \"org.envs/my-env\" in the aspect config")), "{:?}", errors(&v));
        // a Version made before 1.9.82 is exempt
        v["bitVersion"] = json!("1.9.80");
        assert!(!errors(&v).iter().any(|e| e.contains("env id")), "{:?}", errors(&v));
    }

    #[test]
    fn dependency_resolver_dependency_version_invalid() {
        let mut v = valid();
        v["extensions"][2]["data"]["dependencies"][1]["version"] = json!(">= 1 <<2 !");
        assert!(errors(&v).iter().any(|e| e.ends_with("failed validating teambit.dependencies/dependency-resolver aspect-data. the dependency version \">= 1 <<2 !\" of lodash is not a valid semver version or range")), "{:?}", errors(&v));
        v["bitVersion"] = json!("1.9.100");
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn dependency_resolver_valid_specifiers() {
        for ok in ["1.0.0", "^1.2.3", "~1.2", ">=1.0.0 <2.0.0", "1.x || 2.x", "*", "latest", "next", "workspace:*", "file:../a", "git+ssh://git@github.com/a/b.git", "https://registry.npmjs.org/is-odd/-/is-odd-0.1.0.tgz", "npm:@scope/pkg@^1.0.0", "npm:pkg"] {
            assert!(is_valid_version_specifier(ok), "{ok}");
        }
        // (another https URL: the dependency-resolver's allowed prefixes)
        let mut v = valid();
        v["extensions"][2]["data"]["dependencies"][1]["version"] = json!("https://codeload.github.com/a/b/tar.gz/main");
        assert_eq!(errors(&v), Vec::<String>::new());
        for bad in ["", " ", "npm:@a/b/c@1", "^^1", "a b"] {
            assert!(!is_valid_version_specifier(bad), "{bad}");
        }
        let mut v = valid();
        v["extensions"][2]["data"]["dependencies"][0]["version"] = json!(H);
        assert_eq!(errors(&v), Vec::<String>::new(), "a component dependency's snap");
    }

    #[test]
    fn dependency_resolver_policy_version_invalid() {
        let mut v = valid();
        v["extensions"][2]["data"]["policy"][0]["value"]["version"] = json!("^^4");
        assert!(errors(&v).iter().any(|e| e.ends_with("the policy version \"^^4\" of lodash is not a valid semver version or range")), "{:?}", errors(&v));
        for ok in ["-", "+", "+^", "+~", "*"] {
            v["extensions"][2]["data"]["policy"][0]["value"]["version"] = json!(ok);
            assert_eq!(errors(&v), Vec::<String>::new(), "{ok}");
        }
    }

    #[test]
    fn dependency_resolver_star_policy_for_a_component() {
        let mut v = valid();
        v["extensions"][2]["data"]["policy"] = json!([{ "dependencyId": "@org/s.b", "value": { "version": "*" } }]);
        assert!(errors(&v).iter().any(|e| e.contains("the policy version \"*\" of @org/s.b is not valid for components, only for packages.")), "{:?}", errors(&v));
    }

    #[test]
    fn dependencies_not_an_array() {
        let mut v = valid();
        v["dependencies"] = json!({});
        assert!(errors(&v).contains(&"failed validating the dependencies., expected dependencies to be array, got object".to_string()), "{:?}", errors(&v));
    }

    #[test]
    fn dependency_missing_id() {
        refused(|v| { v["dependencies"][0].as_object_mut().unwrap().remove("id"); }, "one of the dependencies is missing ID");
    }

    #[test]
    fn dependency_id_without_a_scope() {
        let mut v = valid();
        v["dependencies"][0]["id"].as_object_mut().unwrap().remove("scope");
        assert!(errors(&v).iter().any(|e| e.starts_with("components in your workspace (e.g. \"b\") were tagged/snapped with older bit version")), "{:?}", errors(&v));
    }

    #[test]
    fn dependency_duplicated_exactly() {
        let mut v = valid();
        let d = v["dependencies"][0].clone();
        v["dependencies"].as_array_mut().unwrap().push(d);
        assert!(errors(&v).contains(&"a dependency org.s/b@1.0.0 is duplicated".to_string()), "{:?}", errors(&v));
    }

    #[test]
    fn dependency_is_the_component_itself() {
        let mut v = valid();
        v["dependencies"][0]["id"] = json!({ "scope": "org.s", "name": "a", "version": "1.0.1" });
        v["flattenedDependencies"][0] = json!({ "scope": "org.s", "name": "a", "version": "1.0.1" });
        let errs = version_errors(&v, H, Some(Of { id: "org.s/a", version: "1.0.1" }));
        assert!(errs.contains(&"failed validating org.s/a@1.0.1, one of the dependencies has the same id as the component".to_string()), "{errs:?}");
    }

    #[test]
    fn dependency_undetected_property() {
        refused(|v| v["dependencies"][0]["extra"] = json!(1), "a dependency org.s/b@1.0.0 has an undetected property \"extra\"");
    }

    #[test]
    fn dependency_without_a_version() {
        refused(|v| { v["dependencies"][0]["id"].as_object_mut().unwrap().remove("version"); }, "the dependency org.s/b does not have a version");
        refused(|v| v["devDependencies"] = json!([{ "id": { "scope": "org.s", "name": "c", "version": "" }, "relativePaths": [] }]), "the devDependency org.s/c does not have a version");
    }

    #[test]
    fn flattened_dependencies_empty_with_dependencies() {
        refused(|v| v["flattenedDependencies"] = json!([]), "it has dependencies but its flattenedDependencies is empty");
        // in their own object they aren't loaded for the check
        let mut v = valid();
        v["flattenedDependencies"] = json!([]);
        v["flattenedDependenciesRef"] = json!(F);
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn flattened_dependency_without_a_version() {
        refused(|v| v["flattenedDependencies"][0]["version"] = Value::Null, "the flattenedDependency org.s/b does not have a version");
        refused(|v| v["flattenedDependencies"][0] = json!("org.s/b"), "the flattenedDependency org.s/b does not have a version");
    }

    #[test]
    fn flattened_dependency_without_a_scope() {
        refused(|v| v["flattenedDependencies"][0] = json!({ "name": "b", "version": "1.0.0" }), "scope is missing from a component-id \"b@1.0.0\"");
    }

    #[test]
    fn extension_missing_from_flattened_dependencies() {
        refused(|v| { v["flattenedDependencies"].as_array_mut().unwrap().remove(1); }, "the extension org.envs/my-env@2.0.0 is missing from the flattenedDependencies");
        // before 0.0.947 some weren't saved there
        let mut v = valid();
        v["flattenedDependencies"].as_array_mut().unwrap().remove(1);
        v["bitVersion"] = json!("0.0.947");
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn dependencies_duplicated_across_types() {
        let mut v = valid();
        v["devDependencies"] = json!([{ "id": { "scope": "org.s", "name": "b", "version": "1.0.1" }, "relativePaths": [] }]);
        v["flattenedDependencies"].as_array_mut().unwrap().push(json!({ "scope": "org.s", "name": "b", "version": "1.0.1" }));
        let errs = errors(&v);
        assert!(errs.iter().any(|e| e.starts_with("some dependencies are duplicated, see details below.") && e.ends_with("\"org.s/b\" shows as the following: org.s/b@1.0.0, org.s/b@1.0.1 ")), "{errs:?}");
    }

    #[test]
    fn log_missing() {
        refused(|v| { v.as_object_mut().unwrap().remove("log"); }, "the log object is missing");
        refused(|v| v["log"] = Value::Null, "the log object is missing");
        // a message that isn't a string is read as an empty one
        let mut v = valid();
        v["log"]["message"] = json!(false);
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn binding_prefix_not_a_string() {
        refused(|v| v["bindingPrefix"] = json!(["@org"]), "expected bindingPrefix to be string, got object");
    }

    #[test]
    fn overrides_forbidden_key() {
        for k in OVERRIDES_FORBIDDEN_FIELDS {
            refused(|v| v["overrides"][*k] = json!({}), &format!("the \"overrides\" has a forbidden key \"{k}\""));
        }
    }

    #[test]
    fn overrides_dependencies_not_an_object() {
        refused(|v| v["overrides"]["devDependencies"] = json!("lodash"), "expected overrides.devDependencies to be object, got string");
    }

    #[test]
    fn overrides_dependency_version_not_a_string() {
        refused(|v| v["overrides"]["peerDependencies"] = json!({ "react": 18 }), "expected version of \"react\" to be string, got number");
    }

    #[test]
    fn overrides_package_json_field_not_npm_compliant() {
        refused(|v| v["overrides"]["scripts"] = json!("build"), "\"overrides.scripts\" is a package.json field but is not compliant with npm requirements. Type for field scripts, was expected to be object, not string");
        refused(|v| v["overrides"]["author"] = json!("dev"), "\"overrides.author\" is a package.json field but is not compliant with npm requirements. Type for field author, was expected to be , not string");
        let mut v = valid();
        v["overrides"]["sideEffects"] = json!(false);
        v["overrides"]["private"] = json!(true);
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn package_json_changed_props_not_an_object() {
        refused(|v| v["packageJsonChangedProps"] = json!(["a"]), "expected packageJsonChangedProps to be object, got array");
    }

    #[test]
    fn package_json_changed_props_forbidden_prop() {
        for p in PACKAGE_JSON_NON_USER_CHANGEABLE {
            refused(|v| v["packageJsonChangedProps"][*p] = json!("x"), &format!("the packageJsonChangedProps should not override the prop {p}"));
        }
    }

    #[test]
    fn package_json_changed_props_not_npm_compliant() {
        refused(|v| v["packageJsonChangedProps"]["keywords"] = json!("a,b"), "the generated package.json field \"keywords\" is not compliant with npm requirements. Type for field keywords, was expected to be array, not string");
    }

    #[test]
    fn parent_is_the_version_itself() {
        refused(|v| v["parents"] = json!([H]), &format!("its parent has the same hash as itself: {H}"));
    }

    #[test]
    fn parent_not_a_snap() {
        refused(|v| v["parents"] = json!(["1.0.0"]), "its parent \"1.0.0\" is not a valid snap (40 chars hex).");
        refused(|v| v["parents"] = json!(["abc"]), "its parent \"abc\" is not a valid snap (40 chars hex).");
    }

    #[test]
    fn unrelated_head_is_a_parent() {
        refused(|v| v["unrelated"] = json!({ "head": P, "laneId": { "scope": "org.s", "name": "l" } }), &format!("the unrelated.head is the same as the parent: {P}"));
        let mut v = valid();
        v["unrelated"] = json!({ "head": P, "laneId": { "scope": "org.s", "name": "l" } });
        v["bitVersion"] = json!("0.2.33");
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn unrelated_or_squashed_without_refs() {
        refused(|v| v["unrelated"] = json!({ "laneId": { "scope": "org.s", "name": "l" } }), "failed creating a Ref object, the hash argument is empty");
        refused(|v| v["squashed"] = json!({ "laneId": { "scope": "org.s", "name": "l" } }), "expected squashed.previousParents to be array, got undefined");
    }

    #[test]
    fn schema_forbidden_fields() {
        for f in ["compiler", "tester", "dists", "mainDistFile"] {
            refused(|v| v[f] = json!("x"), &format!("the {f} field is not permitted according to schema \"2.0.0\""));
        }
        for f in ["customResolvedPaths", "compilerPackageDependencies", "testerPackageDependencies"] {
            refused(|v| v[f] = json!({ "a": "b" }), &format!("the {f} field is cannot have values according to schema \"2.0.0\""));
        }
        // a legacy Version may have them
        let mut v = valid();
        v["schema"] = json!("0.0.0");
        v["compiler"] = json!("x");
        v["extensions"].as_array_mut().unwrap().remove(3);
        assert_eq!(errors(&v), Vec::<String>::new());
    }

    #[test]
    fn schema_forbids_relative_paths() {
        refused(|v| v["dependencies"][0]["relativePaths"] = json!([{ "sourceRelativePath": "a", "destinationRelativePath": "b" }]), "the dependencies should not have relativePaths according to schema \"2.0.0\"");
        let mut v = valid();
        v["dependencies"][0].as_object_mut().unwrap().remove("relativePaths");
        assert!(errors(&v).iter().any(|e| e.contains("the dependencies should not have relativePaths according to schema \"2.0.0\" (the dependency b has none")), "{:?}", errors(&v));
    }

    #[test]
    fn version_neither_snap_nor_tag() {
        let errs = version_errors(&valid(), H, Some(Of { id: "org.s/a", version: "1.0" }));
        assert!(errs.contains(&"unable to save Version object of \"org.s/a@1.0\", the version \"1.0\" is invalid. it's not a hash (snap) nor a tag".to_string()), "{errs:?}");
    }

    #[test]
    fn legacy_schema_with_the_builder() {
        refused(|v| v["schema"] = json!("0.0.0"), "the extensions should not include \"teambit.pipelines/builder\" as of the schema \"0.0.0\"");
        refused(|v| { v.as_object_mut().unwrap().remove("schema"); }, "the extensions should not include \"teambit.pipelines/builder\" as of the schema \"0.0.0\"");
    }

    #[test]
    fn invalid_bit_version_in_a_gated_check() {
        let mut v = valid();
        v["bitVersion"] = json!("not-semver");
        assert!(errors(&v).contains(&"Invalid Version: not-semver".to_string()), "{:?}", errors(&v));
    }

    #[test]
    fn every_failure_is_reported() {
        let mut v = valid();
        v["mainFile"] = json!("");
        v["parents"] = json!([H]);
        v["extensions"][0]["extensionId"]["version"] = Value::Null;
        assert!(errors(&v).len() >= 3, "{:?}", errors(&v));
    }

    /// Every Version object in a real scope (`BITX_VALIDATOR_SCOPE`: its objects directory; at most
    /// `BITX_VALIDATOR_LIMIT` objects read, default all) passes: the Versions legacy Bit made and bit.cloud stored.
    /// `cargo test -p bit-core --lib real_scope_versions_pass -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a real scope: BITX_VALIDATOR_SCOPE=<.bit/objects>"]
    fn real_scope_versions_pass() {
        use std::io::Read;
        let dir = std::path::PathBuf::from(std::env::var("BITX_VALIDATOR_SCOPE").expect("BITX_VALIDATOR_SCOPE"));
        let limit: usize = std::env::var("BITX_VALIDATOR_LIMIT").ok().and_then(|l| l.parse().ok()).unwrap_or(usize::MAX);
        let (mut read, mut versions) = (0usize, 0usize);
        let mut by_rule: std::collections::BTreeMap<String, (usize, String)> = Default::default();
        let started = std::time::Instant::now();
        let mut validating = std::time::Duration::ZERO;
        'outer: for fan in std::fs::read_dir(&dir).unwrap().flatten() {
            let Ok(entries) = std::fs::read_dir(fan.path()) else { continue };
            for e in entries.flatten() {
                if read >= limit {
                    break 'outer;
                }
                let name = format!("{}{}", fan.file_name().to_string_lossy(), e.file_name().to_string_lossy());
                if !is_snap(&name) {
                    continue;
                }
                read += 1;
                let Ok(bytes) = std::fs::read(e.path()) else { continue };
                let mut head = [0u8; 8];
                if flate2::read::ZlibDecoder::new(&bytes[..]).read_exact(&mut head).is_err() || &head != b"Version " {
                    continue;
                }
                let Ok(obj) = crate::object::RawObject::decompress(&bytes) else { continue };
                let Ok(v) = obj.json_value() else { continue };
                versions += 1;
                let t = std::time::Instant::now();
                let errs = version_errors(&v, &obj.hash, None);
                validating += t.elapsed();
                for err in errs {
                    let rule = err.replace(&obj.hash, "<hash>");
                    let rule: String = rule.lines().next().unwrap_or_default().chars().take(160).collect();
                    let entry = by_rule.entry(rule).or_insert((0, obj.hash.clone()));
                    entry.0 += 1;
                }
            }
        }
        eprintln!("{read} objects read, {versions} Versions validated in {:?} ({:?} validating), failures by rule:", started.elapsed(), validating);
        for (rule, (n, example)) in &by_rule {
            eprintln!("  {n:>6} × {rule}   (e.g. {example})");
        }
        assert!(by_rule.is_empty());
    }

    #[test]
    fn strict_semver_like_node() {
        for ok in ["1.0.0", "v1.0.0", "1.0.0-beta.1", "1.0.0-0a", "2.2.164+bitx.0.1.0-beta.5", " 1.2.3 "] {
            assert!(semver_valid(ok), "{ok}");
        }
        for bad in ["1.0", "01.0.0", "1.0.0-01", "1.0.0-", "=1.0.0", "1.0.0+", "latest", H] {
            assert!(!semver_valid(bad), "{bad}");
        }
        assert_eq!(semver_cmp("2.2.164+bitx.0.1.0", "1.9.82"), Some(std::cmp::Ordering::Greater));
        assert_eq!(semver_cmp("0.0.882-dev.1", "0.0.882"), Some(std::cmp::Ordering::Less));
    }
}
