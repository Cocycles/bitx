//! `bitx importer-check` (debug): bit.cloud's importer against the scope servers, exhaustively - every component's
//! component object and version history, then every one of its versions and every object those reference, fetched
//! both ways and compared by content; lanes too, as a lane import asks for them (from the lane's scope, objects of
//! other scopes included). Versions and lanes have random ids, so comparing is the only way to know the importer
//! serves the same content.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::{json, Value};

use crate::models::ComponentId;
use crate::object::ObjectType;
use crate::remote::{RawFetched, Remote};

#[derive(Default, Debug)]
pub struct CheckReport {
    pub scopes: usize,
    pub components: usize,
    pub versions: usize,
    pub objects_compared: usize,
    pub lanes: usize,
    pub lane_components: usize,
    /// (scope, what) the importer answered differently
    pub differences: Vec<(String, String)>,
    /// (scope, error) the importer failed where the scope answered
    pub importer_failures: Vec<(String, String)>,
    /// versions whose parents disagree with their version history (in the importer's answer)
    pub inconsistent: Vec<String>,
}

fn by_hash(v: &[RawFetched]) -> BTreeMap<String, (ObjectType, Vec<u8>)> {
    v.iter()
        .filter(|f| f.object.kind != ObjectType::ScopeMeta)
        .map(|f| (f.hash.clone(), (f.object.kind, f.object.body.clone())))
        .collect()
}

/// both answers to one request, compared; the scope's answer back (None when it failed too)
fn compare(
    remote: &Remote,
    scope: &str,
    ids: &[String],
    options: Value,
    what: &str,
    report: &std::sync::Mutex<CheckReport>,
) -> Option<Vec<RawFetched>> {
    let (imp, direct) = std::thread::scope(|sc| {
        let h = sc.spawn(|| remote.fetch_importer_raw(scope, ids, options.clone()));
        (
            h.join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("panicked"))),
            remote.fetch_direct(scope, ids, options.clone()),
        )
    });
    let mut r = report.lock().unwrap();
    match (imp, direct) {
        (Ok(a), Ok(b)) => {
            if let Err(e) = crate::remote::check_integrity(&a) {
                r.differences
                    .push((scope.into(), format!("{what}: integrity: {e:#}")));
            }
            let (ma, mb) = (by_hash(&a), by_hash(&b));
            r.objects_compared += mb.len();
            let only_imp: Vec<&String> = ma.keys().filter(|k| !mb.contains_key(*k)).collect();
            let only_scope: Vec<&String> = mb.keys().filter(|k| !ma.contains_key(*k)).collect();
            let differ: Vec<&String> = ma
                .iter()
                .filter(|(k, v)| mb.get(*k).is_some_and(|w| w != *v))
                .map(|(k, _)| k)
                .collect();
            if !only_imp.is_empty() || !only_scope.is_empty() || !differ.is_empty() {
                r.differences.push((scope.into(), format!("{what}: only-importer {only_imp:?} only-scope {only_scope:?} different-content {differ:?}")));
            }
            // the importer's versions against its version histories: the same parents
            let mut parents_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for f in a
                .iter()
                .filter(|f| f.object.kind == ObjectType::VersionHistory)
            {
                if let Ok(v) = serde_json::from_slice::<Value>(&f.object.body) {
                    for item in v["versions"].as_array().into_iter().flatten() {
                        if let Some(h) = item["hash"].as_str() {
                            parents_of.insert(
                                h.into(),
                                item["parents"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|p| p.as_str().map(String::from))
                                    .collect(),
                            );
                        }
                    }
                }
            }
            let own_parents: BTreeMap<String, Vec<String>> = a
                .iter()
                .filter(|f| f.object.kind == ObjectType::Version)
                .filter_map(|f| {
                    let v = serde_json::from_slice::<Value>(&f.object.body).ok()?;
                    Some((
                        f.hash.clone(),
                        v["parents"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|p| p.as_str().map(String::from))
                            .collect(),
                    ))
                })
                .collect();
            // a lane's copy of a version keeps its own parents where main's history has the squashed ones (the
            // lane snaps squashed into main): each history parent then has to be one of its ancestors
            let on_lane = options.get("laneId").is_some();
            let ancestor = |from: &[String], target: &str| -> bool {
                let (mut stack, mut seen) = (from.to_vec(), BTreeSet::new());
                while let Some(h) = stack.pop() {
                    if h == target {
                        return true;
                    }
                    if seen.insert(h.clone()) {
                        stack.extend(own_parents.get(&h).into_iter().flatten().cloned());
                    }
                }
                false
            };
            for (hash, own) in &own_parents {
                let Some(hist) = parents_of.get(hash) else {
                    continue;
                };
                if hist != own && !(on_lane && hist.iter().all(|p| ancestor(own, p))) {
                    r.inconsistent.push(format!(
                        "{scope}: version {hash} parents {own:?} vs history {hist:?}"
                    ));
                }
            }
            Some(b)
        }
        (Err(e), Ok(b)) => {
            r.importer_failures
                .push((scope.into(), format!("{what}: {e:#}")));
            Some(b)
        }
        (Ok(_), Err(_)) | (Err(_), Err(_)) => None,
    }
}

/// Every component in `ids`: its component object + history, all its versions, every object they reference;
/// then `lanes`. Scopes in parallel (`jobs` at a time).
pub fn check(
    remote: &Remote,
    ids: &[ComponentId],
    lanes: &[String],
    jobs: usize,
) -> Result<CheckReport> {
    let report = std::sync::Mutex::new(CheckReport::default());
    let mut by_scope: BTreeMap<String, Vec<ComponentId>> = BTreeMap::new();
    for id in ids {
        by_scope
            .entry(id.scope.clone())
            .or_default()
            .push(id.clone());
    }
    report.lock().unwrap().scopes = by_scope.len();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.max(1))
        .build()?;
    pool.install(|| {
        use rayon::prelude::*;
        by_scope.par_iter().for_each(|(scope, comps)| {
            report.lock().unwrap().components += comps.len();
            let ids: Vec<String> = comps.iter().map(|c| c.to_string()).collect();
            let opts = json!({ "type": "component", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false, "includeVersionHistory": true, "ignoreMissingHead": true });
            let Some(direct) = compare(remote, scope, &ids, opts, "components", &report) else { return };
            // every version the histories list
            let mut versions: BTreeSet<String> = BTreeSet::new();
            for f in direct.iter().filter(|f| f.object.kind == ObjectType::VersionHistory) {
                if let Ok(v) = serde_json::from_slice::<Value>(&f.object.body) {
                    versions.extend(v["versions"].as_array().into_iter().flatten().filter_map(|i| i["hash"].as_str().map(String::from)));
                }
            }
            report.lock().unwrap().versions += versions.len();
            let obj = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
            let versions: Vec<String> = versions.into_iter().collect();
            let mut refs: BTreeSet<String> = BTreeSet::new();
            for chunk in versions.chunks(100) {
                if let Some(got) = compare(remote, scope, chunk, obj.clone(), "versions", &report) {
                    for f in got.iter().filter(|f| f.object.kind == ObjectType::Version) {
                        if let Ok(v) = serde_json::from_slice::<Value>(&f.object.body) {
                            refs.extend(v["files"].as_array().into_iter().flatten().filter_map(|x| x["file"].as_str().map(String::from)));
                            refs.extend(["flattenedEdgesRef", "dependenciesGraphRef"].iter().filter_map(|k| v[*k].as_str().map(String::from)));
                        }
                    }
                }
            }
            let refs: Vec<String> = refs.into_iter().collect();
            for chunk in refs.chunks(200) {
                compare(remote, scope, chunk, obj.clone(), "version objects", &report);
            }
        });
    });
    for lane in lanes {
        let Some((scope, _)) = lane.split_once('/') else {
            continue;
        };
        report.lock().unwrap().lanes += 1;
        let Some(direct) = compare(
            remote,
            scope,
            std::slice::from_ref(lane),
            json!({ "type": "lane", "includeLaneHistory": true }),
            &format!("lane {lane}"),
            &report,
        ) else {
            continue;
        };
        pool.install(|| check_lane_components(remote, scope, lane, &direct, &report));
    }
    Ok(report.into_inner().unwrap())
}

/// A lane's components as `fetch_lane` asks for them, from the lane's scope: full (the "component" fetch of each
/// head) and lean (Components, heads and every object their versions reference, by hash).
fn check_lane_components(
    remote: &Remote,
    scope: &str,
    lane: &str,
    lane_objs: &[RawFetched],
    report: &std::sync::Mutex<CheckReport>,
) {
    use rayon::prelude::*;
    let Some(value) = lane_objs
        .iter()
        .find(|f| f.object.kind == ObjectType::Lane)
        .and_then(|f| serde_json::from_slice::<Value>(&f.object.body).ok())
    else {
        return;
    };
    let comps: Vec<(ComponentId, String)> = value["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["isDeleted"] != true)
        .filter_map(|c| {
            Some((
                ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?),
                c["head"].as_str()?.to_string(),
            ))
        })
        .collect();
    report.lock().unwrap().lane_components += comps.len();
    let full = json!({ "type": "component", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true, "laneId": lane, "includeVersionHistory": true, "ignoreMissingHead": true });
    let obj = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true, "laneId": lane });
    let batches: Vec<Vec<String>> = comps
        .chunks(10)
        .map(|b| b.iter().map(|(id, head)| format!("{id}@{head}")).collect())
        .collect();
    let versions: BTreeSet<String> = batches
        .par_iter()
        .filter_map(|ids| {
            compare(
                remote,
                scope,
                ids,
                full.clone(),
                &format!("lane {lane} components"),
                report,
            )
        })
        .flatten()
        .filter(|f| f.object.kind == ObjectType::Version)
        .map(|f| f.hash)
        .collect();
    report.lock().unwrap().versions += versions.len();
    // lean: Components and heads, then everything those versions reference
    let mut first: Vec<String> = comps
        .iter()
        .flat_map(|(id, head)| [id.object_hash(), head.clone()])
        .collect();
    first.extend(versions);
    first.sort();
    first.dedup();
    let refs: BTreeSet<String> = first
        .par_chunks(100)
        .filter_map(|ids| {
            compare(
                remote,
                scope,
                ids,
                obj.clone(),
                &format!("lane {lane} versions"),
                report,
            )
        })
        .flatten()
        .filter(|f| f.object.kind == ObjectType::Version)
        .filter_map(|f| serde_json::from_slice::<Value>(&f.object.body).ok())
        .flat_map(|v| {
            let mut r: Vec<String> = v["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["file"].as_str().map(String::from))
                .collect();
            r.extend(
                ["flattenedEdgesRef", "dependenciesGraphRef"]
                    .iter()
                    .filter_map(|k| v[*k].as_str().map(String::from)),
            );
            r
        })
        .collect();
    let refs: Vec<String> = refs.into_iter().collect();
    refs.par_chunks(200).for_each(|ids| {
        compare(
            remote,
            scope,
            ids,
            obj.clone(),
            &format!("lane {lane} version objects"),
            report,
        );
    });
}
