//! Secrets out of everything bitx logs or puts in a report: the values of the environment's token, password and auth
//! variables (and any token bitx registers as it reads one), `Authorization`/`Bearer`/`Basic` credentials,
//! `_authToken`/`_auth`/`_password` and other secret-named `key=value`/`key: value` settings (an `.npmrc`'s
//! `//registry/:_authToken=…` among them), passwords in URLs, token-shaped strings (GitHub's, npm's, GitLab's, JWTs)
//! and the values of secret-named command-line flags (`--token <t>`).

use std::sync::{Mutex, OnceLock};

/// What a secret is replaced with.
pub const MASK: &str = "***";

/// Secrets learnt while running (a token read from the OS credential store): masked wherever they appear.
static REGISTERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The environment's secret values, read once.
fn env_secrets() -> &'static [String] {
    static ENV: OnceLock<Vec<String>> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut out: Vec<String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, v)| secret_env_name(k) && v.trim().len() >= 6)
            .map(|(_, v)| v.trim().to_string())
            .collect();
        // the longest first: a secret containing another is masked whole
        out.sort_by_key(|v| std::cmp::Reverse(v.len()));
        out.dedup();
        out
    })
}

/// An environment variable whose value is a credential: BIT_CLOUD_TOKEN, GITHUB_TOKEN, NPM_TOKEN, NODE_AUTH_TOKEN,
/// npm_config__auth, `*_PASSWORD`, `*_SECRET`, `*_API_KEY`, …
pub fn secret_env_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "_AUTH",
        "API_KEY",
        "APIKEY",
        "CREDENTIAL",
        "PRIVATE_KEY",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// A secret value bitx has in hand (a token from the OS credential store): masked in every later line.
pub fn register(secret: &str) {
    let s = secret.trim();
    if s.len() < 6 {
        return;
    }
    let mut r = REGISTERED.lock().unwrap_or_else(|p| p.into_inner());
    if !r.iter().any(|x| x == s) {
        r.push(s.to_string());
        r.sort_by_key(|v| std::cmp::Reverse(v.len()));
    }
}

/// `line` with its secrets masked.
pub fn text(line: &str) -> String {
    let mut s = line.to_string();
    for secret in env_secrets() {
        if s.contains(secret.as_str()) {
            s = s.replace(secret.as_str(), MASK);
        }
    }
    {
        let r = REGISTERED.lock().unwrap_or_else(|p| p.into_inner());
        for secret in r.iter() {
            if s.contains(secret.as_str()) {
                s = s.replace(secret.as_str(), MASK);
            }
        }
    }
    let s = url_passwords(&s);
    let s = schemeless_userinfo(&s);
    let s = auth_schemes(&s);
    let s = key_values(&s);
    token_shapes(&s)
}

/// The command line with the values of secret-named flags masked (`--token <t>`, `--password=<p>`), then [`text`].
pub fn args(argv: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut mask_next = false;
    // a `config set <key> <value>`-style command (bitx config set, legacy's global config): its key's value follows it
    let positionals: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let config_set = positionals.len() >= 3
        && matches!(positionals[0], "config" | "global-config" | "npm-config")
        && matches!(positionals[1], "set" | "add");
    let config_key = config_set.then(|| positionals[2]);
    for a in argv {
        if mask_next {
            out.push(MASK.to_string());
            mask_next = false;
            continue;
        }
        // `-t <token>` (and `-t=<token>`)
        if a == "-t" {
            out.push(a.clone());
            mask_next = true;
            continue;
        }
        if a.starts_with("-t=") {
            out.push(format!("-t={MASK}"));
            continue;
        }
        // a secret-named setting as a positional argument: its value follows (`config set user.token <t>`) - only a
        // config command's key, or a setting's exact name (a component id containing "token" is just an id)
        if !a.starts_with('-')
            && (config_key == Some(a.as_str()) || exact_secret_setting(a))
            && secret_setting(a)
        {
            out.push(a.clone());
            mask_next = true;
            continue;
        }
        if let Some(flag) = a.strip_prefix("--") {
            let (name, value) = match flag.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (flag, None),
            };
            if secret_key(name) {
                match value {
                    Some(_) => out.push(format!("--{name}={MASK}")),
                    None => {
                        out.push(a.clone());
                        mask_next = true;
                    }
                }
                continue;
            }
        }
        out.push(text(a));
    }
    out
}

/// A URL as a log line shows it: scheme, host and path - no credentials, no query (tokens travel in some), no fragment.
pub fn url(u: &str) -> String {
    let u = u.split(['?', '#']).next().unwrap_or(u);
    let (scheme, rest) = match u.split_once("://") {
        Some((s, r)) => (Some(s), r),
        None => (None, u),
    };
    let rest = userinfo_end(rest).map_or(rest, |at| &rest[at + 1..]);
    let end = rest.find('/').unwrap_or(rest.len());
    let host = &rest[..end];
    let path = registry_path(host, &rest[end..]);
    match scheme {
        Some(s) => format!("{s}://{host}{path}"),
        None => format!("{host}{path}"),
    }
}

/// A setting's name (`user.token`, `//r/:_authToken`, `network.key`, `proxy.cert`) whose value is secret: a
/// credential, a TLS key or certificate.
fn secret_setting(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let last = n.rsplit(['.', ':', '/']).next().unwrap_or(&n);
    secret_key(&n)
        || matches!(last, "key" | "keyfile" | "cert" | "certfile" | "_auth")
        || last.ends_with("_auth")
        || last.ends_with("-key")
        || last.ends_with("_key")
}

/// A setting's exact name whose value is a credential, as a command line carries one (`user.token`, `_authToken`,
/// `//registry/:_authToken`): never a component id or a path.
fn exact_secret_setting(a: &str) -> bool {
    let n = a.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "user.token" | "token" | "password" | "_auth" | "_authtoken" | "_password" | "authtoken"
    ) || (n.starts_with("//")
        && (n.ends_with(":_authtoken")
            || n.ends_with(":_auth")
            || n.ends_with(":_password")
            || n.ends_with(":certfile")
            || n.ends_with(":keyfile")))
}

/// A setting or flag name whose value is a credential.
fn secret_key(key: &str) -> bool {
    let k = key
        .trim_matches(|c| c == '"' || c == '\'' || c == '-')
        .to_ascii_lowercase();
    if k.is_empty() {
        return false;
    }
    k.contains("token")
        || k.contains("secret")
        || k.contains("passw")
        || k == "pwd"
        || k.ends_with("auth")
        || k.contains("authorization")
        || k.contains("apikey")
        || k.contains("api_key")
        || k.contains("api-key")
        || k.contains("credential")
        || k.contains("signature")
        || k == "sig"
        || k == "cookie"
        || k == "set-cookie"
        || k == "private_key"
        || k == "private-key"
}

/// Where a URL's userinfo ends (the `@` before its host), in `rest` (the URL past `scheme://`, or one written without
/// a scheme: ureq takes a proxy as `user:password@host:port`). A password may hold an unencoded `/` or `@`: the
/// userinfo runs to the `@` a host follows. An `@` right after a `/` (`/@scope/pkg`) is a path's.
pub fn userinfo_end(rest: &str) -> Option<usize> {
    let first_slash = rest.find('/').unwrap_or(rest.len());
    let is_host = |h: &str| {
        !h.is_empty()
            && h.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']')
            })
    };
    let candidates: Vec<usize> = rest
        .match_indices('@')
        .map(|(i, _)| i)
        .filter(|&i| i > 0 && rest.as_bytes()[i - 1] != b'/')
        .collect();
    // the authority's own `@` (before the first `/`): the last one there
    if let Some(&at) = candidates.iter().rev().find(|&&i| i < first_slash) {
        return Some(at);
    }
    // else a password with a `/` in it: `user:pa/ss@host` - a `user:` before the slash (not `host:port`), a host after
    let pre = &rest[..first_slash];
    let user_colon = pre
        .rsplit_once(':')
        .is_some_and(|(_, after)| !after.is_empty() && !after.chars().all(|c| c.is_ascii_digit()));
    if !user_colon {
        return None;
    }
    candidates.into_iter().find(|&at| {
        let after = &rest[at + 1..];
        is_host(&after[..after.find(['/', '?', '#']).unwrap_or(after.len())])
    })
}

/// `url` with any userinfo (`user:password@`, a token alone) masked - with a scheme or without - and the rest as it
/// is: what a setting's line shows (`http://***@proxy:8080`, `***@proxy:8080`).
pub fn url_credentials(url: &str) -> String {
    let (prefix, rest) = match url.find("://") {
        Some(i) => url.split_at(i + 3),
        None => ("", url),
    };
    match userinfo_end(rest) {
        Some(at) => format!("{prefix}{MASK}@{}", &rest[at + 1..]),
        None => url.to_string(),
    }
}

/// Scheme-less proxy URLs in free text (`user:password@host:port`, as `HTTPS_PROXY` may hold one): the userinfo
/// masked. Only with a port after the host, so a package alias (`npm:react@18.2.0`) or an email stays.
fn schemeless_userinfo(s: &str) -> String {
    if !s.contains('@') {
        return s.to_string();
    }
    let delim = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '=' | '(' | ')' | '<' | '>' | '[' | ']' | '`' | ','
            )
    };
    let mut out = String::with_capacity(s.len());
    let mut start = 0;
    for (i, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        if i < s.len() && !delim(c) {
            continue;
        }
        let token = &s[start..i];
        out.push_str(&masked_schemeless(token));
        if i < s.len() {
            out.push(c);
        }
        start = i + c.len_utf8();
    }
    out
}

fn masked_schemeless(token: &str) -> String {
    if token.contains("://") || !token.contains('@') || token.starts_with(MASK) {
        return token.to_string();
    }
    let Some(at) = userinfo_end(token) else {
        return token.to_string();
    };
    let user = &token[..at];
    let host = &token[at + 1..];
    let authority = &host[..host.find('/').unwrap_or(host.len())];
    let has_port = authority.rsplit_once(':').is_some_and(|(h, p)| {
        !h.is_empty() && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())
    });
    if user.contains(':') && has_port {
        format!("{MASK}@{host}")
    } else {
        token.to_string()
    }
}

/// Every URL in free text as [`url`] shows one: `scheme://user:password@host` → `scheme://***@host` (any userinfo: a
/// token alone is a credential too), its query and fragment dropped (`?key=…`, whatever the parameter's name), and a
/// configured registry's own path segments masked ([`register_registry`]).
fn url_passwords(s: &str) -> String {
    if !s.contains("://") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("://") {
        out.push_str(&rest[..i + 3]);
        rest = &rest[i + 3..];
        let stop =
            |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '>' | ')' | '<' | ']' | '`');
        let end = rest.find(stop).unwrap_or(rest.len());
        let token = &rest[..end];
        // (`(from …)`-style punctuation right after a URL stays)
        let token = token.trim_end_matches([',', ';', ':', '.']);
        let tail_len = rest[..end].len() - token.len();
        let token = match userinfo_end(token) {
            Some(at) => {
                out.push_str(MASK);
                out.push('@');
                &token[at + 1..]
            }
            None => token,
        };
        let authority_end = token.find('/').unwrap_or(token.len());
        let host = &token[..authority_end];
        let host = host.split(['?', '#']).next().unwrap_or(host);
        out.push_str(host);
        let path = token[authority_end..]
            .split(['?', '#'])
            .next()
            .unwrap_or("");
        out.push_str(&registry_path(host, path));
        out.push_str(&rest[end - tail_len..end]);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Configured registries' URLs, as (host, path segments): a registry's own path can hold a token (Gemfury's
/// `https://npm.fury.io/<token>/`), so it's never logged.
static REGISTRIES: Mutex<Vec<(String, Vec<String>)>> = Mutex::new(Vec::new());

/// A registry URL the user configured (npmrc, workspace.jsonc): its path segments are masked wherever it's logged.
pub fn register_registry(url: &str) {
    let Some((_, rest)) = url.split_once("://") else {
        return;
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, h)| h)
        .to_ascii_lowercase();
    let segments: Vec<String> = path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    if host.is_empty() || segments.is_empty() {
        return;
    }
    let mut r = REGISTRIES.lock().unwrap_or_else(|p| p.into_inner());
    if !r.iter().any(|(h, s)| *h == host && *s == segments) {
        r.push((host, segments));
    }
}

/// `path` on `host`, a configured registry's own segments that look like credentials masked: Gemfury's
/// `/<token>/react` → `/***/react`, while Artifactory's `/artifactory/api/npm/npm-remote/react` stays as it is (what
/// a registry problem is diagnosed by).
fn registry_path(host: &str, path: &str) -> String {
    let r = REGISTRIES.lock().unwrap_or_else(|p| p.into_inner());
    if r.is_empty() || path.len() < 2 {
        return path.to_string();
    }
    let host = host.to_ascii_lowercase();
    let parts: Vec<&str> = path.split('/').collect();
    // (parts[0] is the empty string before the leading slash)
    for (h, segs) in r.iter() {
        if *h == host
            && parts.len() > segs.len()
            && parts[1..=segs.len()].iter().zip(segs).all(|(a, b)| a == b)
        {
            let mut out: Vec<&str> = vec![""];
            out.extend(parts[1..=segs.len()].iter().map(|p| {
                if looks_like_credential(p) {
                    MASK
                } else {
                    p
                }
            }));
            out.extend(&parts[segs.len() + 1..]);
            return out.join("/");
        }
    }
    path.to_string()
}

/// A path segment that's a credential rather than a word: a token's shape (`npm_…`, `ghp_…`), a secret bitx knows, or
/// a long random-looking string - 16+ characters of letters and digits mixed, at most one separator, many distinct
/// characters (`npm-remote`, `api`, `artifactory` and repository names stay).
pub fn looks_like_credential(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    if token_shapes(seg) != seg
        || env_secrets().iter().any(|s| s == seg)
        || REGISTERED
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|s| s == seg)
    {
        return true;
    }
    let len = seg.chars().count();
    let seps = seg.chars().filter(|c| matches!(c, '-' | '_' | '.')).count();
    let alnum = seg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let digits = seg.chars().any(|c| c.is_ascii_digit());
    let letters = seg.chars().any(|c| c.is_ascii_alphabetic());
    let distinct = seg.chars().collect::<std::collections::HashSet<_>>().len();
    len >= 16 && alnum && seps <= 1 && digits && letters && distinct >= 10
}

/// `Bearer <t>` / `Basic <c>` / `token <t>` after `Authorization` → the scheme kept, the credential masked.
fn auth_schemes(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if !lower.contains("bearer ") && !lower.contains("basic ") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < s.len() {
        let rest = &lower[i..];
        let scheme = ["bearer ", "basic "]
            .into_iter()
            .find(|p| rest.starts_with(p) && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()));
        if let Some(p) = scheme {
            out.push_str(&s[i..i + p.len()]);
            i += p.len();
            let start = i;
            while i < s.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'"' | b'\'' | b',' | b';')
            {
                i += 1;
            }
            // (`Basic auth`, prose: a word that isn't a credential is left)
            let cred = &s[start..i];
            if cred.len() >= 8 || cred.ends_with('=') {
                out.push_str(MASK);
            } else {
                out.push_str(cred);
            }
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// `<secret-named key>=<value>` and `<secret-named key>: <value>` (quoted or not, in JSON too) → the value masked.
fn key_values(s: &str) -> String {
    let bytes = s.as_bytes();
    if !bytes.iter().any(|b| matches!(b, b'=' | b':')) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'=' && b != b':' {
            i += 1;
            continue;
        }
        // the key before it (a closing quote skipped)
        let mut j = i;
        while j > 0 && bytes[j - 1] == b' ' {
            j -= 1;
        }
        if j > 0 && (bytes[j - 1] == b'"' || bytes[j - 1] == b'\'') {
            j -= 1;
        }
        let key_end = j;
        while j > 0 && ident(bytes[j - 1]) {
            j -= 1;
        }
        if j == key_end || !secret_key(&s[j..key_end]) {
            i += 1;
            continue;
        }
        // the value after it
        let mut k = i + 1;
        while k < bytes.len() && bytes[k] == b' ' {
            k += 1;
        }
        let quote = (k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'')).then(|| bytes[k]);
        if quote.is_some() {
            k += 1;
        }
        let start = k;
        let stop = |c: u8| match quote {
            Some(q) => c == q,
            None => {
                c.is_ascii_whitespace()
                    || matches!(c, b',' | b';' | b'&' | b'"' | b'\'' | b')' | b']' | b'}')
            }
        };
        // `Authorization: Bearer <t>`: the scheme stays
        // (compared in place: lower-casing the rest of the line per key made a long line quadratic)
        let mut vstart = start;
        for p in ["bearer ", "basic ", "token "] {
            if bytes.len() >= start + p.len()
                && bytes[start..start + p.len()].eq_ignore_ascii_case(p.as_bytes())
            {
                vstart = start + p.len();
                break;
            }
        }
        let mut end = vstart;
        while end < bytes.len() && !stop(bytes[end]) {
            end += 1;
        }
        let value = &s[vstart..end];
        if value.is_empty() || value == MASK || value.starts_with("${") {
            i = end.max(i + 1);
            continue;
        }
        out.push_str(&s[copied..vstart]);
        out.push_str(MASK);
        copied = end;
        i = end.max(i + 1);
    }
    out.push_str(&s[copied..]);
    out
}

/// Strings shaped like tokens, wherever they are: GitHub's (`ghp_…`, `github_pat_…`), npm's (`npm_…`), GitLab's
/// (`glpat-…`), Slack's (`xox?-…`) and JWTs (`eyJ….….…`).
fn token_shapes(s: &str) -> String {
    const PREFIXES: &[(&str, usize)] = &[
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("github_pat_", 20),
        ("npm_", 30),
        ("glpat-", 16),
        ("xoxb-", 10),
        ("xoxp-", 10),
        ("eyJ", 20),
    ];
    if !PREFIXES.iter().any(|(p, _)| s.contains(p)) {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let tokenish = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if i == 0 || !tokenish(bytes[i - 1]) {
            if let Some((p, min)) = PREFIXES.iter().find(|(p, _)| s[i..].starts_with(p)) {
                let mut end = i + p.len();
                while end < bytes.len() && tokenish(bytes[end]) {
                    end += 1;
                }
                let body = &s[i + p.len()..end];
                let jwt_ok = *p != "eyJ" || body.matches('.').count() == 2;
                if body.len() >= *min && jwt_ok {
                    out.push_str(MASK);
                    i = end;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a proxy's credentials, with a scheme or without, a `/` or `@` unencoded in the password: masked everywhere
    #[test]
    fn proxy_credentials_without_a_scheme_are_masked() {
        assert_eq!(
            url_credentials("user:s3cret@127.0.0.1:9"),
            "***@127.0.0.1:9"
        );
        assert_eq!(
            url_credentials("http://user:s3cret@127.0.0.1:9/"),
            "http://***@127.0.0.1:9/"
        );
        assert_eq!(
            url_credentials("http://user:pa/ss@proxy.corp:8080"),
            "http://***@proxy.corp:8080"
        );
        assert_eq!(
            url_credentials("user:p@ss@proxy.corp:8080"),
            "***@proxy.corp:8080"
        );
        assert_eq!(url_credentials("proxy.corp:8080"), "proxy.corp:8080");
        assert_eq!(
            url_credentials("https://registry.example/@acme/pkg"),
            "https://registry.example/@acme/pkg"
        );
        assert_eq!(
            url_credentials("https://u:p@registry.example/@acme/pkg@1.0.0"),
            "https://***@registry.example/@acme/pkg@1.0.0"
        );
        assert_eq!(url("user:s3cret@127.0.0.1:9"), "127.0.0.1:9");
        assert_eq!(
            url("http://user:pa/ss@proxy.corp:8080/x"),
            "http://proxy.corp:8080/x"
        );
        assert_eq!(
            text("scope requests: https proxy user:s3cret@127.0.0.1:9 (from Bit config proxy)"),
            "scope requests: https proxy ***@127.0.0.1:9 (from Bit config proxy)"
        );
        assert_eq!(
            text("HTTPS_PROXY=user:s3cret@proxy.corp:3128"),
            "HTTPS_PROXY=***@proxy.corp:3128"
        );
        assert_eq!(
            text("via http://user:pa/ss@proxy.corp:8080 now"),
            "via http://***@proxy.corp:8080 now"
        );
        // not credentials: a package alias, an email, a component id
        assert_eq!(
            text("npm:react@18.2.0 and ran@example.com and acme.scope/comp@1.0.0"),
            "npm:react@18.2.0 and ran@example.com and acme.scope/comp@1.0.0"
        );
    }

    #[test]
    fn npmrc_credentials_are_masked() {
        assert_eq!(
            text("//registry.npmjs.org/:_authToken=npm_abcdefghijklmnopqrstuvwxyz0123456789"),
            "//registry.npmjs.org/:_authToken=***"
        );
        assert_eq!(
            text("//art.example/api/npm/:_auth=dXNlcjpwYXNzd29yZA=="),
            "//art.example/api/npm/:_auth=***"
        );
        assert_eq!(
            text("//art.example/:_password=\"c2VjcmV0\""),
            "//art.example/:_password=\"***\""
        );
        assert_eq!(text("_authToken = abc123def"), "_authToken = ***");
        // a variable reference isn't a secret, and stays readable
        assert_eq!(
            text("//r.example/:_authToken=${NPM_TOKEN}"),
            "//r.example/:_authToken=${NPM_TOKEN}"
        );
        assert_eq!(
            text("registry=https://registry.npmjs.org/"),
            "registry=https://registry.npmjs.org/"
        );
    }

    #[test]
    fn headers_and_schemes_are_masked() {
        assert_eq!(
            text("Authorization: Bearer abcdef0123456789"),
            "Authorization: Bearer ***"
        );
        assert_eq!(
            text("authorization=Basic dXNlcjpwYXNz"),
            "authorization=Basic ***"
        );
        assert_eq!(
            text("sent Bearer abcdef0123456789xyz to the server"),
            "sent Bearer *** to the server"
        );
        assert_eq!(
            text("{\"token\":\"s3cr3t-value\",\"name\":\"x\"}"),
            "{\"token\":\"***\",\"name\":\"x\"}"
        );
        // prose stays
        assert_eq!(text("uses Basic auth"), "uses Basic auth");
        assert_eq!(text("error: the author: ran"), "error: the author: ran");
    }

    #[test]
    fn urls_lose_their_passwords_and_queries() {
        assert_eq!(
            text("GET https://user:hunter22@registry.example/pkg failed"),
            "GET https://***@registry.example/pkg failed"
        );
        assert_eq!(
            text("https://registry.example/pkg?token=abcdef&x=1"),
            "https://registry.example/pkg"
        );
        // a query's credential whatever its name, in an error chain too
        assert_eq!(
            text("fetching https://r.example/a?key=s3cret-value refused"),
            "fetching https://r.example/a refused"
        );
        assert_eq!(
            text("fetching https://r.example/a?key=s3cret-value: refused."),
            "fetching https://r.example/a: refused."
        );
        assert_eq!(
            text("registry https://npm.example/x/ (from npmrc)"),
            "registry https://npm.example/x/ (from npmrc)"
        );
        // tokens outside URLs keep being masked by name
        assert_eq!(text("token=abcdef"), "token=***");
        assert_eq!(
            url("https://u:p@host.example:8080/a/b?access_token=x#frag"),
            "https://host.example:8080/a/b"
        );
        assert_eq!(url("http://localhost:3000/"), "http://localhost:3000/");
        assert_eq!(
            text("time 12:30 at http://localhost:3000/x"),
            "time 12:30 at http://localhost:3000/x"
        );
    }

    #[test]
    fn token_shapes_are_masked() {
        assert_eq!(
            text("pushing with ghp_0123456789abcdefghijABCDEFGHIJ"),
            "pushing with ***"
        );
        assert_eq!(
            text("github_pat_11ABCDEFG0123456789_abcdefghijklmnop"),
            "***"
        );
        assert_eq!(text("id eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U ok"), "id *** ok");
        // short or unrelated words stay
        assert_eq!(
            text("npm_config_registry is set"),
            "npm_config_registry is set"
        );
    }

    #[test]
    fn registered_and_environment_secrets_are_masked() {
        register("a-token-from-the-keychain-123");
        assert_eq!(
            text("using a-token-from-the-keychain-123 now"),
            "using *** now"
        );
        assert!(
            secret_env_name("BIT_CLOUD_TOKEN")
                && secret_env_name("GITHUB_TOKEN")
                && secret_env_name("npm_config__auth")
                && secret_env_name("NODE_AUTH_TOKEN")
        );
        assert!(!secret_env_name("HOME") && !secret_env_name("PATH") && !secret_env_name("AUTHOR"));
    }

    #[test]
    fn a_configured_registrys_path_is_masked() {
        register_registry("https://npm.fury.io/FURYt0ken1234abcd5678/");
        assert_eq!(
            text("GET https://npm.fury.io/FURYt0ken1234abcd5678/react failed"),
            "GET https://npm.fury.io/***/react failed"
        );
        assert_eq!(
            url("https://npm.fury.io/FURYt0ken1234abcd5678/react/-/react-1.0.0.tgz?x=1"),
            "https://npm.fury.io/***/react/-/react-1.0.0.tgz"
        );
        // another host's paths stay
        assert_eq!(
            text("https://registry.npmjs.org/FURYTOKEN123x"),
            "https://registry.npmjs.org/FURYTOKEN123x"
        );
        // a registry's ordinary path words stay: what its problems are diagnosed by
        register_registry("https://art.example/artifactory/api/npm/npm-remote-2024/");
        assert_eq!(
            text("GET https://art.example/artifactory/api/npm/npm-remote-2024/react 404"),
            "GET https://art.example/artifactory/api/npm/npm-remote-2024/react 404"
        );
        register_registry("https://pkgs.example/acme/_packaging/feed/npm/registry/");
        assert_eq!(
            url("https://pkgs.example/acme/_packaging/feed/npm/registry/react"),
            "https://pkgs.example/acme/_packaging/feed/npm/registry/react"
        );
    }

    #[test]
    fn a_long_line_is_redacted_in_linear_time() {
        let line = "token=abc ".repeat(300_000);
        let t = std::time::Instant::now();
        let out = text(&line);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            t.elapsed()
        );
        assert!(!out.contains("abc"));
    }

    #[test]
    fn secret_flags_are_masked_in_the_command_line() {
        let a = |v: &[&str]| args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            a(&["config", "set", "user.token", "abc123secret"]),
            vec!["config", "set", "user.token", "***"]
        );
        assert_eq!(
            a(&["config", "set", "//npm.example/:_authToken", "abc123secret"]),
            vec!["config", "set", "//npm.example/:_authToken", "***"]
        );
        assert_eq!(
            a(&["config", "set", "network.key", "PEMDATA"]),
            vec!["config", "set", "network.key", "***"]
        );
        assert_eq!(
            a(&["config", "set", "proxy.cert", "PEMDATA"]),
            vec!["config", "set", "proxy.cert", "***"]
        );
        assert_eq!(
            a(&["ci", "pr", "-t", "abc123secret"]),
            vec!["ci", "pr", "-t", "***"]
        );
        assert_eq!(
            a(&["config", "set", "user.name", "ran"]),
            vec!["config", "set", "user.name", "ran"]
        );
        // a component id with a secret-like word is an id: what follows it isn't a value
        assert_eq!(
            a(&["show", "ui/token-input", "--json"]),
            vec!["show", "ui/token-input", "--json"]
        );
        assert_eq!(
            a(&["tag", "acme.ui/password-field", "acme.ui/button"]),
            vec!["tag", "acme.ui/password-field", "acme.ui/button"]
        );
        assert_eq!(
            a(&["export", "--token", "abc123secret", "--json"]),
            vec!["export", "--token", "***", "--json"]
        );
        assert_eq!(
            a(&["login", "--auth-token=xyz", "x"]),
            vec!["login", "--auth-token=***", "x"]
        );
        assert_eq!(
            a(&["install", "lodash", "--verbose"]),
            vec!["install", "lodash", "--verbose"]
        );
    }
}
