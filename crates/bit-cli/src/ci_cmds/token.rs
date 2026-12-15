//! The bit.cloud token a CI run exports with: checked before the run starts any work, so a pipeline without its
//! secret fails in a second with the exact steps to add it (not after an install, a build and a tag).

use anyhow::{bail, Result};
use bit_core::program::BIT;
use bit_core::remote::{GlobalConfig, TOKEN_ENV};
use bit_core::workspace::Workspace;

/// The scopes on bit.cloud an export from `ws` writes to: the workspace's default scope, its components' (and their
/// default scopes), and `extra` (a lane's scope) - without the scopes the workspace has as its own remotes (a scope
/// directory or a scope server: no bit.cloud token needed for them).
pub fn bit_cloud_scopes(ws: &Workspace, extra: &[&str]) -> Vec<String> {
    let mut scopes = std::collections::BTreeSet::new();
    if let Ok(Some(s)) = ws.default_scope() {
        scopes.insert(s);
    }
    if let Ok(bm) = ws.bitmap() {
        for e in &bm.entries {
            if e.is_workspace_root() {
                continue;
            }
            let s = if e.scope().is_empty() {
                e.default_scope()
            } else {
                e.scope()
            };
            if !s.is_empty() {
                scopes.insert(s.to_string());
            }
        }
    }
    scopes.extend(
        extra
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
    );
    let files = bit_core::file_remote::remotes();
    let served = bit_core::file_remote::http_remotes();
    scopes
        .into_iter()
        .filter(|s| !files.contains_key(s) && !served.contains_key(s))
        .collect()
}

/// Fails, with the steps to add it, when the run will export to bit.cloud and has no token: neither BIT_CLOUD_TOKEN
/// nor BIT_CONFIG_USER_TOKEN (an empty variable - a secret that isn't set - counts as none), no login.
pub fn require(ws: &Workspace, extra: &[&str]) -> Result<()> {
    let scopes = bit_cloud_scopes(ws, extra);
    if scopes.is_empty() || GlobalConfig::load().token().is_some() {
        return Ok(());
    }
    bail!(
        "{}",
        missing_message(
            &scopes,
            &|k| std::env::var(k).ok().filter(|v| !v.is_empty()),
            &workflow_secret()
        )
    )
}

/// Where on bit.cloud the token is made, for the scopes' owner.
pub fn token_page(scopes: &[String]) -> String {
    let domain = GlobalConfig::load().cloud_domain();
    let owners: std::collections::BTreeSet<&str> = scopes
        .iter()
        .filter_map(|s| s.split_once('.').map(|(o, _)| o))
        .collect();
    match owners.iter().next() {
        Some(o) if owners.len() == 1 => format!("on bit.cloud: your avatar → Settings → Access tokens (for the organization {o}: https://{domain}/{o}/~settings/access-tokens), with Write permission"),
        _ => "on bit.cloud: your avatar → Settings → Access tokens, with Write permission".to_string(),
    }
}

/// The missing-token error: what to add, and how on the CI the job runs in (`env`: the job's variables).
fn missing_message(
    scopes: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    secret: &Option<String>,
) -> String {
    let list = scopes.join(", ");
    let has = |k: &str| env(k).is_some();
    let secret_name = secret.clone().unwrap_or_else(|| TOKEN_ENV.to_string());
    let mut lines = Vec::new();
    let what = format!("a bit.cloud access token with write access to {list}");
    let (head, steps): (String, Vec<String>) = if has("GITHUB_ACTIONS") {
        let repo = env("GITHUB_REPOSITORY").unwrap_or_else(|| "<owner>/<repo>".into());
        let server = env("GITHUB_SERVER_URL").unwrap_or_else(|| "https://github.com".into());
        (
            format!("add the repository secret {secret_name} ({what})"),
            vec![
                format!("create the token {}", token_page(scopes)),
                format!("gh secret set {secret_name} -R {repo}   (or {server}/{repo}/settings/secrets/actions → New repository secret)"),
                format!("run the workflow again{}", if secret.is_none() { format!(": its bitx step needs `{TOKEN_ENV}: ${{{{ secrets.{TOKEN_ENV} }}}}` in its env (`{BIT} ci init` writes it)") } else { String::new() }),
            ],
        )
    } else if has("GITLAB_CI") {
        let page = env("CI_PROJECT_URL")
            .map(|u| format!(" ({u}/-/settings/ci_cd)"))
            .unwrap_or_default();
        (format!("add the CI/CD variable {TOKEN_ENV} ({what})"), vec![format!("create the token {}", token_page(scopes)), format!("add it as the masked CI/CD variable {TOKEN_ENV}: Settings → CI/CD → Variables{page}"), "run the pipeline again".into()])
    } else if has("TF_BUILD") {
        (
            format!("add the secret pipeline variable {secret_name} ({what})"),
            vec![
                format!("create the token {}", token_page(scopes)),
                format!("add it as the secret pipeline variable {secret_name}: the pipeline → Edit → Variables (keep this value secret)"),
                format!("run the pipeline again{}", if secret.is_none() { format!(": its bitx step needs `{TOKEN_ENV}: $({TOKEN_ENV})` in its env (secret variables aren't passed otherwise; `{BIT} ci init --azure` writes it)") } else { String::new() }),
            ],
        )
    } else if has("BITBUCKET_BUILD_NUMBER") {
        (format!("add the repository variable {TOKEN_ENV} ({what})"), vec![format!("create the token {}", token_page(scopes)), format!("add it as the secured repository variable {TOKEN_ENV}: Repository settings → Pipelines → Repository variables"), "run the pipeline again".into()])
    } else {
        (format!("set {TOKEN_ENV} ({what}), or run `{BIT} login`"), vec![format!("create the token {}", token_page(scopes)), format!("in CI, add it as the secret {TOKEN_ENV}, passed to bitx as the environment variable {TOKEN_ENV}")])
    };
    lines.push(format!("no bit.cloud token: {head}"));
    for (i, s) in steps.iter().enumerate() {
        lines.push(format!("  {}. {s}", i + 1));
    }
    lines.push(format!("  (bitx reads {TOKEN_ENV}, or the legacy BIT_CONFIG_USER_TOKEN; nothing was installed, tagged or exported)"));
    lines.join("\n")
}

/// The secret the CI file passes to bitx as its token, when it names one: GitHub's `${{ secrets.X }}` or Azure's
/// `$(X)` on a BIT_CLOUD_TOKEN / BIT_CONFIG_USER_TOKEN env line - the running workflow's file (GITHUB_WORKFLOW_REF),
/// else any of the repository's.
fn workflow_secret() -> Option<String> {
    let root = std::path::PathBuf::from(super::git(&["rev-parse", "--show-toplevel"]).ok()?);
    let mut files = Vec::new();
    if let Some(r) = std::env::var("GITHUB_WORKFLOW_REF")
        .ok()
        .filter(|r| !r.is_empty())
    {
        // owner/repo/.github/workflows/bit.yml@refs/heads/main
        if let Some(path) = r
            .split('@')
            .next()
            .and_then(|p| p.find(".github/").map(|i| p[i..].to_string()))
        {
            files.push(root.join(path));
        }
    }
    if files.is_empty() {
        if let Ok(rd) = std::fs::read_dir(root.join(".github").join("workflows")) {
            let mut found: Vec<_> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
                .collect();
            found.sort();
            files.extend(found);
        }
        files.push(root.join("azure-pipelines.yml"));
    }
    files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .find_map(|t| secret_in(&t))
}

/// The secret a CI file's token env line names (`BIT_CLOUD_TOKEN: ${{ secrets.X }}`, `BIT_CONFIG_USER_TOKEN: $(X)`).
fn secret_in(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let value = l
            .strip_prefix("BIT_CLOUD_TOKEN:")
            .or_else(|| l.strip_prefix("BIT_CONFIG_USER_TOKEN:"))?
            .trim();
        let name = if let Some(rest) = value.split("secrets.").nth(1) {
            rest
        } else {
            value.strip_prefix("$(")?
        };
        let name: String = name
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        (!name.is_empty()).then_some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_secret_a_workflow_passes() {
        assert_eq!(
            secret_in(
                "        env:\n          BIT_CONFIG_USER_TOKEN: ${{ secrets.BIT_CLOUD_TOKEN }}\n"
            )
            .as_deref(),
            Some("BIT_CLOUD_TOKEN")
        );
        assert_eq!(
            secret_in("          BIT_CLOUD_TOKEN: ${{secrets.MY_TOKEN}}\n").as_deref(),
            Some("MY_TOKEN")
        );
        assert_eq!(
            secret_in("    BIT_CONFIG_USER_TOKEN: $(BIT_CONFIG_USER_TOKEN)\n").as_deref(),
            Some("BIT_CONFIG_USER_TOKEN")
        );
        assert_eq!(
            secret_in("# CI/CD variables: BIT_CLOUD_TOKEN (bit.cloud)\n"),
            None
        );
    }

    #[test]
    fn the_missing_token_message_has_the_github_steps() {
        let env = |k: &str| match k {
            "GITHUB_ACTIONS" => Some("true".to_string()),
            "GITHUB_REPOSITORY" => Some("acme/shop".to_string()),
            _ => None,
        };
        let m = missing_message(&["acme.shop".into()], &env, &None);
        assert!(m.starts_with("no bit.cloud token: add the repository secret BIT_CLOUD_TOKEN (a bit.cloud access token with write access to acme.shop)"), "{m}");
        assert!(
            m.contains("gh secret set BIT_CLOUD_TOKEN -R acme/shop")
                && m.contains("https://github.com/acme/shop/settings/secrets/actions")
                && m.contains("/acme/~settings/access-tokens"),
            "{m}"
        );
        // a workflow passing another secret: that secret's name
        let m = missing_message(
            &["acme.shop".into()],
            &env,
            &Some("BIT_CONFIG_USER_TOKEN".into()),
        );
        assert!(
            m.contains("gh secret set BIT_CONFIG_USER_TOKEN -R acme/shop"),
            "{m}"
        );
    }
}
