//! Known-bad versions, checked against OSV (osv.dev, the database bit.cloud's vulnerability scanning
//! uses) when install resolves new packages, before anything is linked. A `MAL-` advisory (OpenSSF's
//! malicious-packages feed) blocks the install; other advisories are reported.

use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

const OSV_BATCH: &str = "https://api.osv.dev/v1/querybatch";

#[derive(Debug, Default)]
pub struct OsvReport {
    /// (package@version, advisory ids)
    pub malicious: Vec<(String, Vec<String>)>,
    pub vulnerable: Vec<(String, Vec<String>)>,
    /// the check couldn't run (offline, timeout): reported, not fatal
    pub unavailable: Option<String>,
}

/// Check npm `(name, version)`s; one batch request per 1,000.
pub fn check(packages: &[(String, String)]) -> OsvReport {
    let mut report = OsvReport::default();
    if packages.is_empty() {
        return report;
    }
    let agent: crate::platform::HttpAgent = crate::platform::http_agent("osv", |c| {
        c.timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
    });
    for chunk in packages.chunks(1000) {
        let queries: Vec<Value> = chunk
            .iter()
            .map(|(n, v)| json!({ "package": { "name": n, "ecosystem": "npm" }, "version": v }))
            .collect();
        let resp = agent
            .post(OSV_BATCH)
            .header("user-agent", concat!("bitx/", env!("CARGO_PKG_VERSION")))
            .send_json(json!({ "queries": queries }));
        let body: Result<Value> = match resp {
            Ok(mut r) if r.status().is_success() => r.body_mut().read_json().map_err(Into::into),
            Ok(r) => Err(anyhow::anyhow!(
                "osv.dev responded with HTTP {}",
                r.status()
            )),
            Err(e) => Err(anyhow::anyhow!("osv.dev: {e}")),
        };
        let body = match body {
            Ok(b) => b,
            Err(e) => {
                report.unavailable = Some(format!("{e:#}"));
                return report;
            }
        };
        classify(chunk, &body, &mut report);
    }
    report
}

/// One advisory's details (osv.dev/v1/vulns/<id>): severity, summary, and the version that fixes it
/// for `package`.
#[derive(Debug, Clone)]
pub struct Advisory {
    pub id: String,
    pub severity: String,
    pub summary: String,
    pub fixed: Option<String>,
}

/// Details for advisory ids (in parallel; unknown fields stay empty).
pub fn details(ids: &[(String, String)]) -> Vec<Advisory> {
    use rayon::prelude::*;
    let agent: crate::platform::HttpAgent = crate::platform::http_agent("osv", |c| {
        c.timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
    });
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(16)
        .build()
        .expect("pool");
    pool.install(|| {
        ids.par_iter()
            .map(|(id, package)| {
                let v: Value = agent
                    .get(&format!("https://api.osv.dev/v1/vulns/{id}"))
                    .call()
                    .ok()
                    .filter(|r| r.status().is_success())
                    .and_then(|mut r| r.body_mut().read_json().ok())
                    .unwrap_or(Value::Null);
                let severity = v["database_specific"]["severity"]
                    .as_str()
                    .map(|s| s.to_ascii_uppercase())
                    .unwrap_or_else(|| {
                        if id.starts_with("MAL-") {
                            "CRITICAL".into()
                        } else {
                            "UNKNOWN".into()
                        }
                    });
                let fixed = v["affected"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|a| a["package"]["name"] == package.as_str())
                    .flat_map(|a| a["ranges"].as_array().into_iter().flatten())
                    .flat_map(|r| r["events"].as_array().into_iter().flatten())
                    .filter_map(|e| e["fixed"].as_str().map(String::from))
                    .last();
                Advisory {
                    id: id.clone(),
                    severity,
                    summary: v["summary"].as_str().unwrap_or("").to_string(),
                    fixed,
                }
            })
            .collect()
    })
}

/// Sort one batch response into malicious (`MAL-…`) and other advisories.
fn classify(chunk: &[(String, String)], body: &Value, report: &mut OsvReport) {
    for ((name, version), result) in chunk
        .iter()
        .zip(body["results"].as_array().into_iter().flatten())
    {
        let ids: Vec<String> = result["vulns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v["id"].as_str().map(String::from))
            .collect();
        if ids.is_empty() {
            continue;
        }
        let (mal, other): (Vec<String>, Vec<String>) =
            ids.into_iter().partition(|id| id.starts_with("MAL-"));
        let pkg = format!("{name}@{version}");
        if !mal.is_empty() {
            report.malicious.push((pkg.clone(), mal));
        }
        if !other.is_empty() {
            report.vulnerable.push((pkg, other));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malicious_versions_are_separated() {
        let chunk = vec![
            ("@ctrl/tinycolor".to_string(), "4.1.1".to_string()),
            ("ok".to_string(), "1.0.0".to_string()),
            ("lodash".to_string(), "4.17.20".to_string()),
        ];
        let body = json!({ "results": [ { "vulns": [{ "id": "MAL-2025-47141" }] }, {}, { "vulns": [{ "id": "GHSA-35jh-r3h4-6jhm" }] } ] });
        let mut r = OsvReport::default();
        classify(&chunk, &body, &mut r);
        assert_eq!(
            r.malicious,
            vec![(
                "@ctrl/tinycolor@4.1.1".to_string(),
                vec!["MAL-2025-47141".to_string()]
            )]
        );
        assert_eq!(
            r.vulnerable,
            vec![(
                "lodash@4.17.20".to_string(),
                vec!["GHSA-35jh-r3h4-6jhm".to_string()]
            )]
        );
    }
}
