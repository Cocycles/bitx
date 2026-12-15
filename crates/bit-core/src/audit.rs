//! `bitx audit`: every installed package version checked against osv.dev (known-malicious packages and
//! vulnerabilities), from the graph `bitx install` saved, with severity, who uses it and the fix.

use crate::program::BIT;
use std::collections::{BTreeMap, HashMap};

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::install::{osv, parse_node_id, peers::split_node_id, GRAPH_FILE};
use crate::workspace::Workspace;

#[derive(Debug)]
pub struct Finding {
    pub package: String,
    pub version: String,
    pub advisories: Vec<osv::Advisory>,
    pub malicious: bool,
    /// components using it (directly or through dependencies)
    pub components: usize,
}

#[derive(Debug, Default)]
pub struct AuditReport {
    pub checked: usize,
    pub findings: Vec<Finding>,
    pub unavailable: Option<String>,
}

pub fn audit(ws: &Workspace) -> Result<AuditReport> {
    let graph: Value = serde_json::from_slice(
        &std::fs::read(ws.root.join("node_modules").join(GRAPH_FILE))
            .map_err(|_| anyhow!("no installed graph yet: run {BIT} install"))?,
    )?;
    let nodes = graph["nodes"].as_object().cloned().unwrap_or_default();
    // every installed name@version (peer variants are the same package)
    let mut versions: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for id in nodes.keys() {
        if let Some((n, v)) = parse_node_id(split_node_id(id).0) {
            versions.entry((n, v)).or_default().push(id.clone());
        }
    }
    let list: Vec<(String, String)> = versions.keys().cloned().collect();
    crate::progress::phase(
        format!("checking {} package versions against osv.dev", list.len()),
        0,
    );
    let hits = osv::check(&list);
    let mut report = AuditReport {
        checked: list.len(),
        unavailable: hits.unavailable.clone(),
        ..Default::default()
    };
    // advisory details, once per (id, package)
    let mut wanted: Vec<(String, String)> = Vec::new();
    for (pkg, ids) in hits.malicious.iter().chain(hits.vulnerable.iter()) {
        let name = pkg
            .rsplit_once('@')
            .map(|(n, _)| n.to_string())
            .unwrap_or_default();
        for id in ids {
            wanted.push((id.clone(), name.clone()));
        }
    }
    wanted.sort();
    wanted.dedup();
    crate::progress::phase(format!("reading {} advisories", wanted.len()), 0);
    let details: HashMap<(String, String), osv::Advisory> =
        wanted.iter().cloned().zip(osv::details(&wanted)).collect();
    // how many components use each node (reverse reachability from importers)
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, deps) in &nodes {
        for d in deps
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
        {
            parents.entry(d).or_default().push(id);
        }
    }
    let mut importers: HashMap<&str, Vec<&str>> = HashMap::new();
    for (comp, direct) in graph["importers"].as_object().into_iter().flatten() {
        for d in direct
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
        {
            importers.entry(d).or_default().push(comp);
        }
    }
    let users = |ids: &[String]| -> usize {
        let mut seen = std::collections::HashSet::new();
        let mut comps = std::collections::HashSet::new();
        let mut stack: Vec<&str> = ids.iter().map(String::as_str).collect();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            comps.extend(importers.get(n).into_iter().flatten().copied());
            stack.extend(parents.get(n).into_iter().flatten().copied());
        }
        comps.len()
    };
    let mal: HashMap<&str, &Vec<String>> = hits
        .malicious
        .iter()
        .map(|(p, ids)| (p.as_str(), ids))
        .collect();
    for (pkg, ids) in hits.malicious.iter().chain(hits.vulnerable.iter()) {
        let Some((name, version)) = pkg.rsplit_once('@') else {
            continue;
        };
        if report
            .findings
            .iter()
            .any(|f| f.package == name && f.version == version)
        {
            continue;
        }
        let all_ids: Vec<&String> = mal
            .get(pkg.as_str())
            .into_iter()
            .flat_map(|v| v.iter())
            .chain(
                hits.vulnerable
                    .iter()
                    .filter(|(p, _)| p == pkg)
                    .flat_map(|(_, v)| v.iter()),
            )
            .collect();
        let _ = ids;
        let advisories: Vec<osv::Advisory> = all_ids
            .iter()
            .map(|id| {
                details
                    .get(&((*id).clone(), name.to_string()))
                    .cloned()
                    .unwrap_or(osv::Advisory {
                        id: (*id).clone(),
                        severity: "UNKNOWN".into(),
                        summary: String::new(),
                        fixed: None,
                    })
            })
            .collect();
        let node_ids = versions
            .get(&(name.to_string(), version.to_string()))
            .cloned()
            .unwrap_or_default();
        report.findings.push(Finding {
            package: name.to_string(),
            version: version.to_string(),
            malicious: mal.contains_key(pkg.as_str()),
            components: users(&node_ids),
            advisories,
        });
    }
    let rank = |s: &str| match s {
        "CRITICAL" => 0,
        "HIGH" => 1,
        "MODERATE" | "MEDIUM" => 2,
        "LOW" => 3,
        _ => 4,
    };
    report.findings.sort_by_key(|f| {
        (
            !f.malicious,
            f.advisories
                .iter()
                .map(|a| rank(&a.severity))
                .min()
                .unwrap_or(9),
            std::cmp::Reverse(f.components),
        )
    });
    Ok(report)
}
