//! The GraphQL types the workspace UI queries, resolved from the workspace model.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::gql::{Args, Obj, Out};
use super::model::{Comp, Snapshot};
use super::Ui;

const ENVS: &str = "teambit.envs/envs";
const PREVIEW: &str = "teambit.preview/preview";
const COMPOSITIONS: &str = "teambit.compositions/compositions";
const DEPRECATION: &str = "teambit.component/deprecation";
const DOCS: &str = "teambit.docs/docs";

/// A JSON object exposed as a GraphQL type: its keys are its fields; `nested` names the types of object fields.
pub struct JsonObj {
    pub ty: &'static str,
    pub v: Value,
    pub nested: &'static [(&'static str, &'static str)],
}

impl Obj for JsonObj {
    fn typename(&self) -> &str {
        self.ty
    }
    fn field(&self, name: &str, _: &Args) -> Result<Out> {
        let v = self.v.get(name).cloned().unwrap_or(Value::Null);
        let Some((_, ty)) = self.nested.iter().find(|(f, _)| *f == name) else {
            return Ok(Out::Json(v));
        };
        Ok(wrap(ty, v))
    }
}

/// a JSON object (or list of them, or null) as objects of type `ty`
pub fn wrap(ty: &'static str, v: Value) -> Out {
    match v {
        Value::Null => Out::null(),
        Value::Array(items) => Out::List(items.into_iter().map(|x| wrap(ty, x)).collect()),
        v => Out::obj(JsonObj { ty, v, nested: &[] }),
    }
}

pub struct Query {
    pub ui: Arc<Ui>,
}

impl Obj for Query {
    fn typename(&self) -> &str {
        "Query"
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        let snap = self.ui.model.snapshot();
        Ok(match name {
            "workspace" => Out::obj(WorkspaceObj {
                snap,
                ui: self.ui.clone(),
            }),
            "getHost" => Out::obj(Host {
                snap,
                ui: self.ui.clone(),
            }),
            "getTests" | "getDocs" | "getSchema" => {
                return Host {
                    snap,
                    ui: self.ui.clone(),
                }
                .field(name, args)
            }
            "getCurrentUser" => wrap("CloudUser", self.ui.cloud.current_user()),
            "isLoggedIn" => (!self.ui.cloud.current_user().is_null()).into(),
            "loginUrl" => self.ui.cloud.login_url().into(),
            "getCloudScopes" => {
                let ids: Vec<String> = args
                    .get("ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                wrap("CloudScope", self.ui.cloud.scopes(&ids))
            }
            // { "@teambit/<name>": "<core aspect id>" }
            "coreAspects" => Out::Json(Value::Object(
                crate::deps::core_aspects::CORE_ASPECT_IDS
                    .iter()
                    .map(|id| {
                        (
                            format!(
                                "@teambit/{}",
                                id.split_once('/')
                                    .map(|(_, n)| n)
                                    .unwrap_or(id)
                                    .replace('/', ".")
                            ),
                            Value::String(id.to_string()),
                        )
                    })
                    .collect(),
            )),
            "lanes" => Out::obj(super::lanes::Lanes::new(self.ui.clone(), args)),
            "graph" => super::graph::graph(&self.ui, &snap, args)?,
            other => return Err(anyhow!("Query.{other} isn't served by bitx yet")),
        })
    }
}

pub struct Mutation;

impl Obj for Mutation {
    fn typename(&self) -> &str {
        "Mutation"
    }
    fn field(&self, name: &str, _: &Args) -> Result<Out> {
        Ok(match name {
            "setRedirectUrl" => true.into(),
            "logout" => true.into(),
            other => return Err(anyhow!("Mutation.{other} isn't served by bitx yet")),
        })
    }
}

pub struct WorkspaceObj {
    pub snap: Arc<Snapshot>,
    pub ui: Arc<Ui>,
}

impl Obj for WorkspaceObj {
    fn typename(&self) -> &str {
        "Workspace"
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        Ok(match name {
            "name" => self.snap.name.clone().into(),
            "path" => self.ui.model.ws.root.to_string_lossy().into_owned().into(),
            "icon" => self.snap.icon.clone().into(),
            "components" => {
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|l| l as usize)
                    .unwrap_or(usize::MAX);
                Out::List(
                    self.snap
                        .comps
                        .iter()
                        .skip(offset)
                        .take(limit)
                        .map(|c| Out::obj(CompObj::new(c.clone(), self.ui.clone())))
                        .collect(),
                )
            }
            "getComponent" => match args
                .get("id")
                .and_then(|v| v.as_str())
                .and_then(|id| self.snap.find(id))
            {
                Some(c) => Out::obj(CompObj::new(c.clone(), self.ui.clone())),
                None => Out::null(),
            },
            other => return Err(anyhow!("Workspace.{other} isn't served by bitx yet")),
        })
    }
}

pub struct Host {
    pub snap: Arc<Snapshot>,
    pub ui: Arc<Ui>,
}

impl Obj for Host {
    fn typename(&self) -> &str {
        "ComponentHost"
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        let id = args.get("id").and_then(|v| v.as_str());
        let comp = || id.and_then(|i| self.ui.model.component(&self.snap, i));
        Ok(match name {
            // Bit's quirk: the host's name, qualified by the request's extensionId/host variable
            "id" => match super::gql::variable("extensionId")
                .or_else(|| super::gql::variable("host"))
                .and_then(|v| v.as_str().map(String::from))
            {
                Some(ext) => format!("{}/{ext}", self.snap.name).into(),
                None => self.snap.name.clone().into(),
            },
            "name" => self.snap.name.clone().into(),
            "get" => match comp() {
                Some(c) => Out::obj(CompObj::new(c, self.ui.clone())),
                None => Out::null(),
            },
            "getMany" => {
                let ids: Vec<String> = args
                    .get("ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                Out::List(
                    ids.iter()
                        .filter_map(|i| self.ui.model.component(&self.snap, i))
                        .map(|c| Out::obj(CompObj::new(c, self.ui.clone())))
                        .collect(),
                )
            }
            "list" => Out::List(
                self.snap
                    .comps
                    .iter()
                    .map(|c| Out::obj(CompObj::new(c.clone(), self.ui.clone())))
                    .collect(),
            ),
            "getDocs" => match comp() {
                Some(c) => super::docs::docs(&c),
                None => super::docs::empty(),
            },
            // the API diff needs both sides' schemas (TypeScript extraction): unavailable until bitx extracts them,
            // the answer Bit gives for a side without a schema
            "apiDiff" => api_diff_unavailable(),
            "apiDiffs" => {
                let n = args
                    .get("pairs")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|l| l as usize)
                    .unwrap_or(usize::MAX);
                Out::List(
                    (0..n)
                        .skip(offset)
                        .take(limit)
                        .map(|_| api_diff_unavailable())
                        .collect(),
                )
            }
            "compareComponents" => {
                let pairs = args
                    .get("pairs")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|l| l as usize);
                super::compare::compare(&self.ui, &self.snap, &pairs, offset, limit)
            }
            // test results exist after a build (bitx runs tests in the terminal)
            // the build's results for an unmodified component (bitx runs tests in the terminal)
            "getTests" => match comp() {
                Some(c) => {
                    let results = super::artifacts::tests(&self.ui, &c).unwrap_or_else(|| json!({ "testFiles": null, "success": null, "start": null, "coverage": null }));
                    Out::obj(JsonObj {
                        ty: "Tests",
                        v: json!({ "loading": false, "testsResults": results }),
                        nested: &[("testsResults", "TestsResults")],
                    })
                }
                None => Out::null(),
            },
            // the API reference needs the TypeScript schema extractor: the empty schema until then
            // the build's schema (Bit's own extraction), else bitx's from the files
            "getSchema" => match comp().map(|c| {
                (
                    super::artifacts::schema(&self.ui, &c)
                        .or_else(|| super::artifacts::extract(&self.ui, &c)),
                    c,
                )
            }) {
                Some((Some(schema), _)) => Out::Json(schema),
                Some((None, c)) => Out::Json(json!({
                    "__schema": "APISchema",
                    "location": { "filePath": "", "line": 0, "character": 0 },
                    "module": { "__schema": "ModuleSchema", "location": { "filePath": "", "line": 0, "character": 0 }, "exports": [], "internals": [] },
                    "internals": [],
                    "componentId": { "scope": c.id.scope, "name": c.id.name, "version": c.version },
                    "taggedModuleExports": [],
                })),
                None => Out::null(),
            },
            other => return Err(anyhow!("ComponentHost.{other} isn't served by bitx yet")),
        })
    }
}

pub struct CompObj {
    pub c: Arc<Comp>,
    pub ui: Arc<Ui>,
}

impl CompObj {
    pub fn new(c: Arc<Comp>, ui: Arc<Ui>) -> CompObj {
        CompObj { c, ui }
    }

    /// the env with its version (`bitdev.react/react-env@bf88…`), as the envs aspect resolves it
    pub fn env_id(&self) -> Option<String> {
        self.c
            .report
            .env
            .clone()
            .or_else(|| self.c.data(ENVS)["id"].as_str().map(String::from))
    }
}

pub fn component_id(c: &Comp) -> Out {
    let version = if c.version.is_empty() {
        Value::Null
    } else {
        Value::String(c.version.clone())
    };
    Out::obj(JsonObj {
        ty: "ComponentID",
        v: json!({ "name": c.id.name, "scope": c.id.scope, "version": version }),
        nested: &[],
    })
}

/// `react-ssr` → `React Ssr` (Bit's component displayName)
pub fn display_name(name: &str) -> String {
    let last = name.rsplit('/').next().unwrap_or(name);
    last.split('-')
        .filter(|t| !t.is_empty())
        .map(|t| {
            let mut c = t.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `AllLiveControlsDemo` → `All live controls demo` (humanize-string over decamelize)
pub fn humanize(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    let mut out = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        let boundary = ch.is_uppercase()
            && prev.is_some_and(|p| {
                p.is_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
            });
        if boundary {
            out.push('_');
        }
        out.push(ch);
    }
    let words: Vec<String> = out
        .to_lowercase()
        .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect();
    let joined = words.join(" ");
    let mut c = joined.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

const DEFAULT_ICON: &str = "https://static.bit.dev/extensions-icons/default.svg";

impl Obj for CompObj {
    fn typename(&self) -> &str {
        "Component"
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        let c = &self.c;
        Ok(match name {
            "id" => component_id(c),
            "displayName" => display_name(&c.id.name).into(),
            "elementsUrl" => Out::null(),
            // tags include orphaned versions (tags kept from a removed history), as Bit's do
            "latest" => match &c.model {
                Some(m) if m.head().is_some() => {
                    let all: Vec<(String, String)> =
                        m.tags().into_iter().chain(m.orphaned_tags()).collect();
                    all.iter()
                        .filter_map(|(t, _)| {
                            crate::semver::Semver::parse(t).map(|s| (s, t.clone()))
                        })
                        .max_by(|a, b| a.0.cmp(&b.0))
                        .map(|(_, t)| t)
                        .or_else(|| m.head())
                        .into()
                }
                _ => Out::null(),
            },
            "tags" => {
                let mut tags: Vec<(String, String)> = c
                    .model
                    .as_ref()
                    .map(|m| m.tags().into_iter().chain(m.orphaned_tags()).collect())
                    .unwrap_or_default();
                tags.sort_by(|a, b| {
                    match (
                        crate::semver::Semver::parse(&a.0),
                        crate::semver::Semver::parse(&b.0),
                    ) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        _ => a.0.cmp(&b.0),
                    }
                });
                wrap(
                    "Tag",
                    Value::Array(
                        tags.into_iter()
                            .map(|(v, h)| json!({ "version": v, "hash": h }))
                            .collect(),
                    ),
                )
            }
            // the preview's bundle size, recorded by a build
            "size" => {
                let size = c.data("teambit.pipelines/builder")["aspectsData"]
                    .as_array()
                    .and_then(|a| a.iter().find(|x| x["aspectId"] == PREVIEW))
                    .map(|x| x["data"]["size"].clone())
                    .unwrap_or(Value::Null);
                wrap("ComponentSize", size)
            }
            "issuesCount" => {
                let st = self.ui.model.snapshot();
                let n = st.status.get(&c.key()).map(|s| {
                    let i = &s.issues;
                    [
                        !i.missing_packages.is_empty(),
                        !i.relative_to_components.is_empty(),
                        i.self_reference,
                        !i.import_non_main.is_empty(),
                        s.main_file_missing,
                    ]
                    .iter()
                    .filter(|b| **b)
                    .count()
                });
                n.unwrap_or(0).into()
            }
            "status" => {
                let st = self.ui.model.snapshot();
                let s = st.status.get(&c.key()).cloned().unwrap_or_default();
                let is_new = c.model.as_ref().and_then(|m| m.head()).is_none();
                // the latest tag isn't the head (the lane's, on a lane)
                let outdated = !is_new
                    && c.model
                        .as_ref()
                        .is_some_and(|m| match (m.latest_tag(), st.head_of(c)) {
                            (Some((_, tag_hash)), Some(head)) => tag_hash != head,
                            _ => false,
                        });
                let v = json!({
                    "isNew": is_new,
                    "isDeleted": s.locally_removed,
                    "isStaged": !is_new && st.staged.get(&c.key()).is_some_and(|v| !v.is_empty()),
                    "isInScope": true,
                    "isInWorkspace": true,
                    "isOutdated": outdated,
                    "modifyInfo": { "hasModifiedFiles": !is_new && c.modified, "hasModifiedDependencies": s.auto_tag_pending },
                });
                Out::obj(JsonObj {
                    ty: "ComponentStatus",
                    v,
                    nested: &[("modifyInfo", "ModifyInfo")],
                })
            }
            "packageName" => crate::deps::detect::component_package_name(&c.id).into(),
            "mainFile" => c.main_file.clone().into(),
            "buildStatus" => c.value["buildStatus"].as_str().unwrap_or("pending").into(),
            "description" => c.data(DOCS)["doc"]["props"]
                .as_array()
                .and_then(|p| p.iter().find(|x| x["name"] == "description"))
                .and_then(|x| x["value"].as_str())
                .unwrap_or_default()
                .into(),
            "labels" => c.data(DOCS)["doc"]["props"]
                .as_array()
                .and_then(|p| p.iter().find(|x| x["name"] == "labels"))
                .map(|x| x["value"].clone())
                .unwrap_or(json!([]))
                .into(),
            "aspects" => {
                let include: Option<Vec<String>> =
                    args.get("include").and_then(|v| v.as_array()).map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    });
                let items = c.value["extensions"].as_array().into_iter().flatten().filter_map(|e| {
                    let id = crate::models::ext_id(e)?;
                    if include.as_ref().is_some_and(|inc| !inc.contains(&id)) {
                        return None;
                    }
                    let mut data = e["data"].clone();
                    if id == ENVS {
                        if let (Some(env), Some(d)) = (self.env_id(), data.as_object_mut()) {
                            d.insert("id".into(), env.into());
                        }
                    }
                    // an aspect configured with a version is listed by its full id
                    let full = match e["extensionId"]["version"].as_str().filter(|v| !v.is_empty()) {
                        Some(v) => format!("{id}@{v}"),
                        None => id,
                    };
                    Some(Out::obj(JsonObj { ty: "Aspect", v: json!({ "id": full, "config": e["config"], "data": data, "icon": DEFAULT_ICON }), nested: &[] }))
                });
                let mut items: Vec<Out> = items.collect();
                // aspects every component gets when it loads (not stored)
                let snap = self.ui.model.snapshot();
                let loaded: &[(&str, bool)] = &[
                    ("teambit.harmony/application", true),
                    ("teambit.workspace/workspace-root", snap.root_components),
                ];
                for (id, on) in loaded {
                    let present = c.extension(id).is_some();
                    if *on
                        && !present
                        && include
                            .as_ref()
                            .is_none_or(|inc| inc.iter().any(|i| i == id))
                    {
                        items.push(Out::obj(JsonObj {
                            ty: "Aspect",
                            v: json!({ "id": id, "config": {}, "data": {}, "icon": DEFAULT_ICON }),
                            nested: &[],
                        }));
                    }
                }
                Out::List(items)
            }
            "compositions" => {
                let items = c.data(COMPOSITIONS)["compositions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let items: Vec<Value> = items
                    .into_iter()
                    .map(|mut x| {
                        if x["displayName"].as_str().is_none_or(|d| d.is_empty()) {
                            let name = humanize(x["identifier"].as_str().unwrap_or_default());
                            x["displayName"] = name.into();
                        }
                        x
                    })
                    .collect();
                wrap("Composition", Value::Array(items))
            }
            "preview" => {
                let p = c.data(PREVIEW);
                let v = json!({
                    "includesEnvTemplate": match p["strategyName"].as_str() {
                        Some(strategy) => strategy == "env",
                        // older previews: bundled with the env template unless the build made a component bundle
                        None => !c.data("teambit.pipelines/builder")["artifacts"].as_array().into_iter().flatten().any(|a| a["task"]["aspectId"] == PREVIEW && a["name"] == "preview-component"),
                    },
                    "legacyHeader": p["legacyHeader"].as_bool().unwrap_or(false),
                    "isScaling": p["doesScaling"].as_bool().unwrap_or(false),
                    "skipIncludes": p["skipIncludes"].as_bool().unwrap_or(false),
                    "onlyOverview": p["onlyOverview"].as_bool().unwrap_or(false),
                    "useNameParam": p["useNameParam"].as_bool().unwrap_or(false),
                });
                Out::obj(JsonObj {
                    ty: "Preview",
                    v,
                    nested: &[],
                })
            }
            "deprecation" => {
                let d = c.config(DEPRECATION);
                let v = json!({ "isDeprecate": d["deprecate"].as_bool().unwrap_or(false), "newId": d["newId"].clone(), "range": d["range"].clone() });
                Out::obj(JsonObj {
                    ty: "DeprecationInfo",
                    v,
                    nested: &[],
                })
            }
            // the env's running dev server (a versioned request never has one, as in Bit)
            "server" => {
                let versioned = super::gql::variable("id")
                    .and_then(|v| v.as_str().map(|s| s.contains('@')))
                    .unwrap_or(false);
                let served = if versioned {
                    None
                } else {
                    self.env_id().and_then(|env| self.ui.dev_server_for(&env))
                };
                let v = match served {
                    Some(main_env) => {
                        json!({ "id": format!("server-{main_env}"), "env": main_env, "url": self.ui.preview_url(&main_env), "host": null, "basePath": null })
                    }
                    None => {
                        json!({ "id": "no-server", "env": null, "url": null, "host": null, "basePath": null })
                    }
                };
                Out::obj(JsonObj {
                    ty: "ComponentServer",
                    v,
                    nested: &[],
                })
            }
            "env" => {
                let d = c.data(ENVS);
                Out::obj(JsonObj {
                    ty: "ExtensionDescriptor",
                    v: json!({ "id": self.env_id(), "icon": d["icon"], "name": d["name"], "type": d["type"] }),
                    nested: &[],
                })
            }
            "fs" => Out::Json(
                c.report
                    .files
                    .iter()
                    .map(|f| Value::String(f.clone()))
                    .collect(),
            ),
            "getFile" => {
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if path.split('/').any(|s| s == "..") {
                    return Ok(Out::null());
                }
                c.read_file(&self.ui.model.ws, path)
                    .map(|b| Value::String(String::from_utf8_lossy(&b).into_owned()))
                    .unwrap_or(Value::Null)
                    .into()
            }
            "devFiles" => {
                let mut seen = std::collections::BTreeSet::new();
                let files: Vec<Value> = c
                    .report
                    .dev_files
                    .iter()
                    .flat_map(|(_, fs)| fs.iter())
                    .filter(|f| seen.insert(f.to_string()))
                    .map(|f| Value::String(f.clone()))
                    .collect();
                Out::Json(Value::Array(files))
            }
            "dependencies" => Out::List({
                let mut deps: Vec<&Value> = c
                    .report
                    .dependencies
                    .iter()
                    .filter(|d| d["hidden"] != true)
                    .collect();
                let key = |d: &Value| {
                    d["packageName"]
                        .as_str()
                        .or(d["id"].as_str())
                        .unwrap_or_default()
                        .to_lowercase()
                };
                deps.sort_by_key(|d| key(d));
                deps.into_iter()
                    .map(|d| {
                        let component = d["__type"] == "component";
                        let v = json!({ "id": d["id"], "version": d["version"], "lifecycle": d["lifecycle"], "packageName": if component { d["packageName"].clone() } else { Value::Null } });
                        Out::obj(JsonObj { ty: if component { "ComponentDependency" } else { "PackageDependency" }, v, nested: &[] })
                    })
                    .collect()
            }),
            "logs" => {
                let snap = self.ui.model.snapshot();
                let start = match args.get("head").and_then(|v| v.as_str()) {
                    Some(h) => Some(h.to_string()),
                    None if args.get("takeHeadFromComponent") == Some(&Value::Bool(true))
                        && !c.version.is_empty() =>
                    {
                        Some(c.version.clone())
                    }
                    None => snap.head_of(c),
                };
                Out::List(
                    logs(&self.ui, c, start, args)
                        .into_iter()
                        .map(|v| {
                            Out::obj(JsonObj {
                                ty: "LogEntry",
                                v,
                                nested: &[],
                            })
                        })
                        .collect(),
                )
            }
            // workspace components have no build pipeline
            "pipelineReport" => Out::List(vec![]),
            other => return Err(anyhow!("Component.{other} isn't served by bitx yet")),
        })
    }
}

/// The root of a subscription's event: `componentChanged { component { … } }`.
pub struct SubscriptionRoot {
    pub ui: Arc<Ui>,
    pub component: String,
    /// a removed component: the version it had
    pub removed: Option<String>,
}

impl Obj for SubscriptionRoot {
    fn typename(&self) -> &str {
        "Subscription"
    }
    fn field(&self, name: &str, _: &Args) -> Result<Out> {
        if name == "componentRemoved" {
            let (scope, cname) = self
                .component
                .split_once('/')
                .unwrap_or(("", &self.component));
            let version = self.removed.clone().filter(|v| !v.is_empty());
            let ids =
                json!({ "componentIds": [{ "scope": scope, "name": cname, "version": version }] });
            return Ok(Out::obj(JsonObj {
                ty: "ComponentRemoved",
                v: ids,
                nested: &[("componentIds", "ComponentID")],
            }));
        }
        let snap = self.ui.model.snapshot();
        let comp = snap.find(&self.component).cloned();
        Ok(match (name, comp) {
            ("componentChanged" | "componentAdded", Some(c)) => {
                let obj = CompObj::new(c, self.ui.clone());
                Out::obj(Wrapper {
                    ty: if name == "componentChanged" {
                        "ComponentChanged"
                    } else {
                        "ComponentAdded"
                    },
                    inner: Some(Box::new(obj)),
                })
            }
            _ => Out::null(),
        })
    }
}

/// `{ component }` of a subscription event
struct Wrapper {
    ty: &'static str,
    inner: Option<Box<CompObj>>,
}

impl Obj for Wrapper {
    fn typename(&self) -> &str {
        self.ty
    }
    fn field(&self, name: &str, _: &Args) -> Result<Out> {
        match (name, &self.inner) {
            ("component", Some(c)) => Ok(Out::obj(CompObj::new(c.c.clone(), c.ui.clone()))),
            _ => Ok(Out::null()),
        }
    }
}

/// A component's history from `start` (a version or hash) through its parents: Bit's `logs` - oldest first by
/// date, filtered to tags or snaps, newest first unless `sort: "asc"`, then paged
fn logs(ui: &Ui, c: &Comp, start: Option<String>, args: &Args) -> Vec<Value> {
    let (Some(m), Some(start)) = (c.model.as_ref(), start) else {
        return vec![];
    };
    let Ok(repo) = crate::repo::Repository::open(&ui.model.ws.scope_path) else {
        return vec![];
    };
    let Some(head) = m.resolve(&start).or(Some(start)) else {
        return vec![];
    };
    let mut seen = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::from([head]);
    let mut out = Vec::new();
    while let Some(h) = queue.pop_front() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let tag = m.tag_of(&h);
        let entry = match crate::models::Version::load(&repo, &h).ok().flatten() {
            Some(v) => {
                queue.extend(v.parents());
                let log = &v.value["log"];
                let date = log["date"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| log["date"].as_u64().map(|d| d.to_string()));
                json!({
                    "id": h, "hash": h, "tag": tag, "parents": v.parents(),
                    "message": log["message"].as_str().unwrap_or_default(),
                    "username": log["username"].as_str().filter(|u| !u.is_empty()).unwrap_or("unknown"),
                    "email": log["email"].as_str().filter(|u| !u.is_empty()).unwrap_or("unknown"),
                    "date": date, "profileImage": log["profileImage"], "displayName": log["displayName"],
                    "deprecated": null, "hidden": false, "onLane": false, "deleted": false,
                })
            }
            None => {
                json!({ "id": h, "hash": h, "tag": tag, "message": "<no-data-available>", "username": "unknown", "email": "unknown", "date": null, "displayName": null, "deprecated": null })
            }
        };
        out.push(entry);
    }
    let date = |v: &Value| {
        v["date"]
            .as_str()
            .and_then(|d| d.parse::<u64>().ok())
            .unwrap_or(0)
    };
    out.sort_by_key(date);
    match args.get("type").and_then(|v| v.as_str()) {
        Some("tag") => out.retain(|e| !e["tag"].is_null()),
        Some("snap") => out.retain(|e| e["tag"].is_null()),
        _ => {}
    }
    if args.get("sort").and_then(|v| v.as_str()) != Some("asc") {
        out.reverse();
    }
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    match args.get("limit").and_then(|v| v.as_u64()) {
        Some(l) => out.into_iter().skip(offset).take(l as usize).collect(),
        None => out,
    }
}

fn api_diff_unavailable() -> Out {
    let side = json!({ "available": false, "reason": "NOT_BUILT" });
    let v = json!({
        "status": "UNAVAILABLE", "base": side, "compare": side, "hasChanges": false, "impact": "NONE", "internalImpact": "NONE",
        "publicChanges": [], "internalChanges": [], "changes": [], "unresolvedExports": [],
        "added": 0, "removed": 0, "modified": 0, "breaking": 0, "nonBreaking": 0, "patch": 0,
    });
    Out::obj(JsonObj {
        ty: "APIDiffResult",
        v,
        nested: &[
            ("base", "SchemaSideAvailability"),
            ("compare", "SchemaSideAvailability"),
        ],
    })
}
