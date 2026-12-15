//! `bitx doctor` (legacy doctor-cmd.ts and its templates): run the diagnoses (one, or all), list them, save the
//! results in a tar file or archive the workspace with them; `--remote` runs them on a remote scope.

use anyhow::{anyhow, Result};
use bit_core::doctor::{self, ArchiveOptions, ExamineResult, Target};
use serde_json::{json, Value};

use crate::pretty::Style;

pub struct DoctorFlags {
    pub json: bool,
    pub list: bool,
    /// `--save [path]`: `Some("")` without a path
    pub save: Option<String>,
    pub archive: Option<String>,
    pub include_node_modules: bool,
    pub include_public: bool,
    pub exclude_local_scope: bool,
    pub remote: Option<String>,
}

/// One diagnosis' result as JSON, whether it ran here or on a scope server.
enum Results {
    Local(Vec<ExamineResult>),
    Remote(Vec<Value>),
}

impl Results {
    fn json(&self) -> Vec<Value> {
        match self {
            Results::Local(r) => r.iter().map(ExamineResult::to_json).collect(),
            Results::Remote(r) => r.clone(),
        }
    }
}

pub fn doctor(name: Option<&str>, f: DoctorFlags) -> Result<()> {
    let st = Style::detect();
    if f.list {
        let list: Vec<Value> = doctor::DIAGNOSES
            .iter()
            .map(
                |d| json!({ "name": d.name, "description": d.description, "category": d.category }),
            )
            .collect();
        if f.json {
            println!("{}", serde_json::to_string_pretty(&list)?);
        } else {
            let head = ["category", "name", "description"]
                .map(|h| st.bold(h))
                .to_vec();
            let rows: Vec<Vec<String>> = doctor::DIAGNOSES
                .iter()
                .map(|d| vec![d.category.into(), d.name.into(), d.description.into()])
                .collect();
            print!("{}", crate::graph_view::boxed_table(&head, &rows));
        }
        return Ok(());
    }
    doctor::validate_options(
        f.archive.is_some(),
        f.include_node_modules,
        f.exclude_local_scope,
        f.remote.is_some(),
        f.include_public,
    )?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let cwd = std::env::current_dir()?;
    let local = Target::local(&cwd);
    let wanted = name.map(doctor::find).transpose();
    let (results, meta) = match f.remote.as_deref() {
        Some(remote) => run_remote(remote, name, timestamp)?,
        None => {
            let wanted = wanted?;
            let results = match wanted {
                Some(d) => vec![doctor::examine(d, &local)?],
                None => doctor::DIAGNOSES
                    .iter()
                    .filter_map(|d| match doctor::examine(*d, &local) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            eprintln!(
                                "{}",
                                st.red(&format!(
                                    "doctor failed running diagnosis \"{}\".\nerror-message: {e:#}",
                                    d.name
                                ))
                            );
                            None
                        }
                    })
                    .collect(),
            };
            (Results::Local(results), doctor::meta_data(timestamp))
        }
    };
    // `--archive <path>` wins over `--save <path>`; either without a path is the default file name
    let file = match (&f.archive, &f.save) {
        (Some(a), _) if !a.is_empty() => Some(a.clone()),
        (Some(_), _) => Some(".".to_string()),
        (None, Some(s)) if !s.is_empty() => Some(s.clone()),
        (None, Some(_)) => Some(".".to_string()),
        (None, None) => None,
    };
    let saved = match &file {
        Some(file) => {
            let path = doctor::final_file_name(file, timestamp);
            let o = ArchiveOptions {
                workspace: f.archive.is_some(),
                include_node_modules: f.include_node_modules,
                include_public: f.include_public,
                exclude_local_scope: f.exclude_local_scope,
            };
            let local_results = match &results {
                Results::Local(r) => r.as_slice(),
                Results::Remote(_) => &[],
            };
            doctor::save(&path, local_results, &meta, local.workspace.as_ref(), &o)?;
            Some(path)
        }
        None => None,
    };
    let docs = results.json();
    if f.json {
        let mut out = serde_json::Map::new();
        if let Some(p) = &saved {
            out.insert("savedFilePath".into(), json!(p));
        }
        match name {
            Some(_) => out.insert(
                "examineResult".into(),
                docs.first().cloned().unwrap_or(Value::Null),
            ),
            None => out.insert("examineResults".into(), json!(docs)),
        };
        println!("{}", serde_json::to_string_pretty(&Value::Object(out))?);
        return Ok(());
    }
    println!("{}", render(&st, &docs, &meta, saved.as_deref()));
    Ok(())
}

/// `--report [path]`: the bug-report archive ([`bit_core::diag::report`]): its path and what's inside.
pub fn report(path: &str, json: bool) -> Result<()> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let file = bit_core::diag::report::file_name(path, timestamp);
    let entries = bit_core::diag::report::collect(&std::env::current_dir()?, env!("BITX_BUILD_ID"));
    bit_core::diag::report::write(&file, &entries)?;
    let shown = bit_core::platform::canonicalize(&file).unwrap_or(file);
    if json {
        let files: Vec<Value> = entries
            .iter()
            .map(|e| json!({ "name": e.name, "about": e.about }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "reportPath": shown, "files": files }))?
        );
        return Ok(());
    }
    let st = Style::detect();
    println!("{} {}", st.green("Report written to"), shown.display());
    println!(
        "
It contains:"
    );
    for e in &entries {
        println!("  {:<18} {}", e.name, e.about);
    }
    println!(
        "
Secrets are masked and no source files are included. Look it over, then attach it to your issue."
    );
    Ok(())
}

/// `--remote <name>`: a file:// remote's directory is examined here (the scope diagnoses); a scope server runs them
/// through its GraphQL `scope { doctor(diagnosisName) }`.
fn run_remote(remote_name: &str, name: Option<&str>, timestamp: u128) -> Result<(Results, Value)> {
    let remote = bit_core::remote::Remote::new();
    if let Some(dir) = remote.file_remote_dir(remote_name) {
        let target = Target::scope_dir(dir);
        let results = match name {
            Some(n) => vec![doctor::examine(doctor::find(n)?, &target)?],
            // like a scope server: the diagnoses that need a workspace are left out
            None => doctor::DIAGNOSES
                .iter()
                .filter_map(|d| doctor::examine(*d, &target).ok())
                .collect(),
        };
        return Ok((Results::Local(results), doctor::meta_data(timestamp)));
    }
    const QUERY: &str = "query doctor($diagnosisName: String) { scope { doctor(diagnosisName: $diagnosisName) { examineResults { diagnosisMetaData { name description category } bareResult { valid data } formattedSymptoms formattedManualTreat } metaData { nodeVersion runningTimestamp platform bitVersion npmVersion yarnVersion userDetails } } } }";
    let data = remote.graphql(remote_name, QUERY, json!({ "diagnosisName": name }), "read")?;
    let res = &data["scope"]["doctor"];
    let results: Vec<Value> = res["examineResults"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(n) = name {
        if results.is_empty() {
            return Err(anyhow!("diagnosis {n} not found"));
        }
    }
    Ok((Results::Remote(results), res["metaData"].clone()))
}

/// legacy doctor-results-template: the environment, a summary table, an error report of the failed diagnoses and
/// the file written.
fn render(st: &Style, docs: &[Value], meta: &Value, saved: Option<&str>) -> String {
    let s = |v: &Value| v.as_str().map(String::from).unwrap_or_else(|| "NA".into());
    let meta_section = format!(
        "\n  bit version   : {}\n  node version  : {}\n  npm version   : {}\n  yarn version  : {}\n  platform      : {}\n  user details  : {}\n",
        s(&meta["bitVersion"]),
        s(&meta["nodeVersion"]),
        s(&meta["npmVersion"]),
        s(&meta["yarnVersion"]),
        s(&meta["platform"]),
        s(&meta["userDetails"]),
    );
    let head = ["category", "name", "description", "status"]
        .map(|h| st.bold(h))
        .to_vec();
    let rows: Vec<Vec<String>> = docs
        .iter()
        .map(|d| {
            let m = &d["diagnosisMetaData"];
            let status = if d["bareResult"]["valid"] == true {
                st.green("passed")
            } else {
                st.red("failed")
            };
            vec![
                s(&m["category"]),
                s(&m["name"]),
                s(&m["description"]),
                status,
            ]
        })
        .collect();
    let summary = format!("\n{}", crate::graph_view::boxed_table(&head, &rows));
    let failed: Vec<String> = docs
        .iter()
        .filter(|d| d["bareResult"]["valid"] != true)
        .map(|d| {
            format!(
                "{}\n  {}\n  {}\n  {}\n  {}\n",
                st.paint("4", &s(&d["diagnosisMetaData"]["name"])),
                st.paint("4", "symptoms"),
                s(&d["formattedSymptoms"]),
                st.paint("4", "cure"),
                s(&d["formattedManualTreat"])
            )
        })
        .collect();
    let report = if failed.is_empty() {
        String::new()
    } else {
        format!("{}\n{}", st.paint("4", "Error report"), failed.join("\n"))
    };
    // the npm registry settings installs use, with their sources (bitx's diagnosis)
    let npm: Vec<String> = docs
        .iter()
        .filter(|d| d["diagnosisMetaData"]["name"] == bit_core::doctor::NPM_REGISTRY.name)
        .flat_map(|d| {
            d["bareResult"]["data"]["settings"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|l| l.as_str().map(|l| format!("  {l}")))
        .collect();
    let report = if npm.is_empty() {
        report
    } else {
        format!(
            "{}\n{}\n\n{report}",
            st.paint("4", "npm registry config"),
            npm.join("\n")
        )
    };
    let written = saved
        .map(|p| format!("File written to {p}"))
        .unwrap_or_default();
    format!("{meta_section}\n{summary}\n{report}\n{written}")
}
