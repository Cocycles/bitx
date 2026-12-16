//! `bitx store install-runtime`: what commands install into ~/.bitx on first use (Bit's runtime, the default preview,
//! the core templates, the prebuilt UI and preview runtime, the schema extractor's TypeScript), installed ahead of
//! time and outside any workspace - for Docker images, CI cache warm-up and machines going offline. The packages are
//! stand-ins from a local registry (no code, installed in a moment), never the real ~1 GB.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

/// The Bit version bitx runs (install.rs `bit_runtime_version`)
const BIT: &str = "2.2.164";

/// Every package the command installs besides Bit's runtime (bit-core's ui/runtime.rs: `DEFAULT_PREVIEW` and its host
/// dependencies, `GENERATORS`, `UI`, `PREVIEW`, `TYPESCRIPT`), at the versions it asks for
const OTHERS: &[(&str, &str)] = &[
    ("@teambit/rspack.dev-services.preview.react-preview", "1.0.10"),
    ("react", "19.2.7"),
    ("react-dom", "19.2.7"),
    ("@mdx-js/react", "3.0.0"),
    ("@teambit/mdx.ui.mdx-scope-context", "1.0.0"),
    ("@bitdev/react.generators.react-templates", "6.0.9"),
    ("@bitdev/node.generators.node-templates", "6.0.6"),
    ("@bitdev/symphony.generators.symphony-templates", "5.0.4"),
    ("@teambit/mdx.generator.mdx-templates", "1.0.14"),
    ("@bitdev/react.generators.react-starters", "2.0.2"),
    ("@bitdev/node.generators.node-starters", "1.0.2"),
    ("@bitdev/symphony.generators.symphony-starters", "1.0.2"),
    ("@teambit/component-id", "1.2.4"),
    ("camelcase", "6.2.0"),
    ("comment-json", "4.2.5"),
    ("@teambit/ui", "1.0.1257"),
    ("@teambit/preview", "1.0.1259"),
    ("typescript", "5.9.3"),
];

/// A case whose HOME has none of bitx's runtime projects (the harness's links to the user's go: links only), and a
/// local registry, every package routed to it, with stand-ins of everything the command installs
fn standin_case() -> (Helper, NpmRegistry) {
    let h = Helper::new();
    let rt = h.root.join("home/.bitx/runtime");
    for e in fs::read_dir(&rt).into_iter().flatten().flatten() {
        if fs::symlink_metadata(e.path()).is_ok_and(|m| m.file_type().is_symlink()) {
            unlink(&e.path());
        }
    }
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    reg.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "1.0.0" } })));
    reg.publish(&h, &Package::new("@teambit/react", "1.0.0"));
    reg.publish(&h, &Package::new("@teambit/component", "1.0.0"));
    for (name, version) in OTHERS {
        reg.publish(&h, &Package::new(name, version));
    }
    (h, reg)
}

/// An empty directory outside the case's workspace (what a Dockerfile's `RUN` starts in)
fn outside(h: &Helper) -> PathBuf {
    let dir = h.root.join("elsewhere");
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// `bitx store install-runtime --json` run in `dir`: its report, which must parse (the command succeeded)
fn install_runtime(h: &Helper, dir: &Path, env: &[(&str, &str)]) -> Value {
    let out = h.command("store install-runtime --json").current_dir(dir).envs(env.iter().copied()).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"))
}

fn runtime_project(h: &Helper) -> PathBuf {
    h.root.join(format!("home/.bitx/runtime/bit-{BIT}"))
}

/// The environment the cases run the command in: no bit.cloud (the runtime resolves its dependencies from the
/// registry), and the stand-ins, published just now, are installable
const ENV: &[(&str, &str)] = &[("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0")];

/// Outside any workspace, with nothing in the current directory, the command installs everything a first install,
/// test, start or create would - and reports it. Run again it has nothing to do: it succeeds, installs nothing, and
/// doesn't need the registry at all (here: one that doesn't answer). Nothing is written where it ran.
#[test]
fn installs_everything_outside_a_workspace_then_does_nothing() {
    let (h, _reg) = standin_case();
    let dir = outside(&h);
    let r = install_runtime(&h, &dir, ENV);
    assert_eq!(r["version"], BIT, "{r:#}");
    assert_eq!(r["installed"], true, "{r:#}");
    assert_eq!(r["updated"], false, "{r:#}");
    assert_eq!(fs::canonicalize(r["path"].as_str().unwrap()).unwrap(), fs::canonicalize(h.root.join("home/.bitx/runtime")).unwrap());
    let parts = r["components"].as_array().unwrap();
    assert_eq!(parts.len(), 6, "{r:#}");
    // (the runtime projects are installed now; the store packages may be in the store already: it's shared by the
    // cases, and another case's identical stand-in tarball is the same entry)
    for p in parts {
        assert!(Path::new(p["path"].as_str().unwrap()).exists(), "{p:#}");
    }
    for p in &parts[..3] {
        assert_eq!(p["installed"], true, "{p:#}");
    }
    let rt = runtime_project(&h);
    assert!(rt.join(".bitx-complete").exists() && rt.join("node_modules/@teambit/bit/package.json").exists());
    assert!(h.root.join("home/.bitx/runtime/default-preview-1.0.10-2/node_modules/react/package.json").exists());
    let generators: Vec<String> = fs::read_dir(h.root.join("home/.bitx/runtime")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("generators-") && !n.ends_with(".lock")).collect();
    assert_eq!(generators.len(), 1, "{generators:?}");
    assert!(fs::read_dir(&dir).unwrap().next().is_none(), "the command wrote where it ran");

    // current: nothing to do, nothing fetched - the registry isn't asked
    fs::write(h.root.join("home/.npmrc"), "registry=http://127.0.0.1:9/\n").unwrap();
    let started = std::time::Instant::now();
    let again = install_runtime(&h, &dir, ENV);
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
    assert_eq!(again["installed"], false, "{again:#}");
    assert_eq!(again["updated"], false, "{again:#}");
    assert!(again["components"].as_array().unwrap().iter().all(|p| p["installed"] == false), "{again:#}");
    let text = h.command("store install-runtime").current_dir(&dir).envs(ENV.iter().copied()).output().unwrap();
    let out = strip_ansi(&String::from_utf8_lossy(&text.stdout));
    assert!(text.status.success() && out.contains(&format!("Bit {BIT}'s runtime is current, nothing to install")), "{out}");

    // (and a workspace's install then finds it there: nothing of the runtime's to get)
    h.write("comp1/index.ts", "export const comp1 = 1;\n");
    h.bit("add comp1");
    h.bit("env set comp1 teambit.harmony/empty-env");
    let r = h.run_with("install", &[("BITX_RUNTIME", ""), ("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("getting Bit's runtime") && !r.out.contains("installing Bit's runtime"), "{}", r.out);
}

/// Through a company registry (npm's configuration names one), the default preview and the core templates come from
/// bit.cloud's registry (a loopback stand-in here: `BITX_BIT_REGISTRY_URL`), as Bit's runtime does - each project's
/// own `.npmrc` routing it there - so a company registry lacking their packages (a stale copy) can't stop them.
#[test]
fn a_company_registry_still_installs_the_preview_and_templates_from_bit_cloud() {
    let h = Helper::new();
    let rt = h.root.join("home/.bitx/runtime");
    for e in fs::read_dir(&rt).into_iter().flatten().flatten() {
        if fs::symlink_metadata(e.path()).is_ok_and(|m| m.file_type().is_symlink()) {
            unlink(&e.path());
        }
    }
    // the company registry: Bit's runtime and the store's packages, none of the preview's or the templates'
    let company = h.npm_registry(&[]);
    company.route_all(&h);
    let in_store = ["@teambit/ui", "@teambit/preview", "typescript"];
    company.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "1.0.0" } })));
    company.publish(&h, &Package::new("@teambit/react", "1.0.0"));
    company.publish(&h, &Package::new("@teambit/component", "1.0.0"));
    for (name, version) in OTHERS.iter().filter(|(n, _)| in_store.contains(n)) {
        company.publish(&h, &Package::new(name, version));
    }
    // bit.cloud's stand-in: every one of them
    let cloud = h.extra_npm_registry("bit-cloud", &[]);
    for (name, version) in OTHERS {
        cloud.publish(&h, &Package::new(name, version));
    }
    let cloud_url = cloud.url.trim_end_matches('/').to_string();
    let env = [("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_BIT_REGISTRY_URL", cloud_url.as_str())];
    let r = install_runtime(&h, &outside(&h), &env);
    assert_eq!(r["installed"], true, "{r:#}");
    let preview = rt.join("default-preview-1.0.10-2");
    assert!(preview.join("node_modules/@teambit/rspack.dev-services.preview.react-preview/package.json").exists());
    let generators = fs::read_dir(&rt).unwrap().flatten().map(|e| e.path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("generators-") && p.is_dir()).unwrap();
    assert!(generators.join("node_modules/@bitdev/react.generators.react-templates/package.json").exists());
    for project in [&preview, &generators] {
        let rc = fs::read_to_string(project.join(".npmrc")).unwrap_or_default();
        assert!(rc.contains(&format!("registry={cloud_url}/")) && rc.contains(&format!("@bitdev:registry={cloud_url}/")), "{}: {rc}", project.display());
    }
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains(&format!("the default preview: from {cloud_url} (bit.cloud's registry), not from ")), "{log}");
    assert!(log.contains(&format!("the core templates: from {cloud_url} (bit.cloud's registry), not from ")), "{log}");
}

/// The default preview and the core templates through a company registry that has their packages: when bit.cloud's
/// registry can't serve them (its stand-in here has none), each installs again from the company registry; with
/// `BITX_RUNTIME_REGISTRY=company` bit.cloud's registry isn't tried at all.
#[test]
fn the_preview_and_templates_fall_back_to_the_company_registry_or_stay_on_it() {
    for company_only in [false, true] {
        let (h, _company) = standin_case();
        let rt = h.root.join("home/.bitx/runtime");
        let cloud = h.extra_npm_registry("bit-cloud", &[]);
        let cloud_url = cloud.url.trim_end_matches('/').to_string();
        let mut env = vec![("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_BIT_REGISTRY_URL", cloud_url.as_str())];
        if company_only {
            env.push(("BITX_RUNTIME_REGISTRY", "company"));
        }
        let r = install_runtime(&h, &outside(&h), &env);
        assert_eq!(r["installed"], true, "{r:#}");
        let preview = rt.join("default-preview-1.0.10-2");
        assert!(preview.join("node_modules/@teambit/rspack.dev-services.preview.react-preview/package.json").exists());
        let generators = fs::read_dir(&rt).unwrap().flatten().map(|e| e.path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("generators-") && p.is_dir()).unwrap();
        assert!(generators.join("node_modules/@bitdev/react.generators.react-templates/package.json").exists());
        for project in [&preview, &generators] {
            let rc = fs::read_to_string(project.join(".npmrc")).unwrap_or_default();
            assert!(!rc.contains(&cloud_url), "{}: {rc}", project.display());
        }
        let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
        for what in ["the default preview", "the core templates"] {
            let tried = log.contains(&format!("{what}: from {cloud_url} (bit.cloud's registry), not from "));
            let fell_back = log.contains(&format!("{what}: from {cloud_url} failed, installing it from "));
            assert_eq!((tried, fell_back), (!company_only, !company_only), "{what}, company only: {company_only}\n{log}");
        }
    }
}

/// A loopback stand-in for bit.cloud's registry that has nothing (404 to every request) and records each request's
/// `Authorization` header ("" without one)
fn recording_empty_registry() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/npm", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut auth = String::new();
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                if let Some((_, v)) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
                    auth = v.trim().to_string();
                }
                line.clear();
            }
            record.lock().unwrap().push(auth);
            let _ = (&stream).write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    (url, seen)
}

/// An unscoped `_authToken` in the user's `.npmrc` (no `registry=` beside it: the company registry is set in the global
/// config) is the company registry's: while Bit's runtime, the default preview and the core templates are routed to
/// bit.cloud's registry it never goes there - and once each falls back to the company registry, which requires it,
/// it's sent there.
#[test]
fn an_unscoped_token_never_goes_to_bit_cloud() {
    let h = Helper::new();
    let rt = h.root.join("home/.bitx/runtime");
    for e in fs::read_dir(&rt).into_iter().flatten().flatten() {
        if fs::symlink_metadata(e.path()).is_ok_and(|m| m.file_type().is_symlink()) {
            unlink(&e.path());
        }
    }
    let secret = "unscoped-company-secret";
    let company = h.extra_npm_registry("company", &["--require-token", secret]);
    company.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "1.0.0" } })));
    company.publish(&h, &Package::new("@teambit/react", "1.0.0"));
    company.publish(&h, &Package::new("@teambit/component", "1.0.0"));
    for (name, version) in OTHERS {
        company.publish(&h, &Package::new(name, version));
    }
    fs::write(h.root.join("home/.npm-globalconfig"), format!("registry={}/\n", company.url)).unwrap();
    fs::write(h.root.join("home/.npmrc"), format!("_authToken={secret}\n")).unwrap();
    let (cloud_url, seen) = recording_empty_registry();
    let env = [("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_BIT_REGISTRY_URL", cloud_url.as_str())];
    let r = install_runtime(&h, &outside(&h), &env);
    assert_eq!(r["installed"], true, "{r:#}");
    assert!(rt.join(format!("bit-{BIT}/node_modules/@teambit/bit/package.json")).exists());
    assert!(rt.join("default-preview-1.0.10-2/node_modules/@teambit/rspack.dev-services.preview.react-preview/package.json").exists());
    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "bit.cloud's stand-in was never asked");
    assert!(seen.iter().all(|a| !a.contains(secret)), "the company's token went to bit.cloud's registry: {seen:?}");
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    for what in ["Bit's runtime", "the default preview", "the core templates"] {
        assert!(log.contains(&format!("{what}: from {cloud_url} failed, installing it from ")), "{what}\n{log}");
    }
}

/// A workspace whose own `.npmrc` names bit.cloud's registry (its stand-in) as the default, an unscoped `_authToken` in
/// the user's `.npmrc`: the user's files set bit.cloud's registry, so a workspace install sends the token there, as
/// pnpm pins it - only bitx's own routing `.npmrc` keeps it off bit.cloud's.
#[test]
fn an_unscoped_token_goes_to_bit_cloud_when_the_users_files_name_it() {
    let h = Helper::new();
    let secret = "unscoped-user-token";
    let (cloud_url, seen) = recording_empty_registry();
    fs::write(h.ws.join(".npmrc"), format!("registry={cloud_url}/\n")).unwrap();
    fs::write(h.root.join("home/.npmrc"), format!("_authToken={secret}\n")).unwrap();
    h.write("comp1/index.ts", "import isOdd from 'is-odd';\nexport const comp1 = isOdd(1);\n");
    h.bit("add comp1");
    h.bit("env set comp1 teambit.harmony/empty-env");
    let env = [("BITX_RUNTIME", ""), ("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_BIT_REGISTRY_URL", cloud_url.as_str())];
    // (the stand-in has nothing: the install fails - what it sent is the point)
    let r = h.run_with("install", &env);
    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "bit.cloud's stand-in was never asked\n{}", r.out);
    assert!(seen.iter().any(|a| a == &format!("Bearer {secret}")), "the token configured for bit.cloud's registry wasn't sent: {seen:?}\n{}", r.out);
}

/// A runtime that isn't the release lockfile's tree (installed without it) is updated in place, as an install would:
/// reported as updated, and current after (`BITX_RUNTIME_LOCK` names the stand-in release lockfile).
#[test]
fn updates_an_outdated_runtime_in_place() {
    let (h, reg) = standin_case();
    let dir = outside(&h);
    install_runtime(&h, &dir, ENV);
    assert!(!runtime_project(&h).join(".bitx-release-lock").exists());

    let integrity = |name: &str, v: &str| reg.packument(name).unwrap()["versions"][v]["dist"]["integrity"].as_str().unwrap().to_string();
    let lock = format!(
        "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      '@teambit/bit':\n        specifier: {BIT}\n        version: {BIT}\n\npackages:\n\n  '@teambit/bit@{BIT}':\n    resolution: {{integrity: {}}}\n\n  '@teambit/component@1.0.0':\n    resolution: {{integrity: {}}}\n\n  '@teambit/react@1.0.0':\n    resolution: {{integrity: {}}}\n\nsnapshots:\n\n  '@teambit/bit@{BIT}':\n    dependencies:\n      '@teambit/component': 1.0.0\n      '@teambit/react': 1.0.0\n\n  '@teambit/component@1.0.0': {{}}\n\n  '@teambit/react@1.0.0': {{}}\n",
        integrity("@teambit/bit", BIT),
        integrity("@teambit/component", "1.0.0"),
        integrity("@teambit/react", "1.0.0"),
    );
    let lock_path = h.root.join("release-pnpm-lock.yaml");
    fs::write(&lock_path, lock).unwrap();
    let lock_env = lock_path.to_string_lossy().into_owned();
    let mut env = ENV.to_vec();
    env.push(("BITX_RUNTIME_LOCK", &lock_env));

    let r = install_runtime(&h, &dir, &env);
    assert_eq!(r["updated"], true, "{r:#}");
    assert_eq!(r["installed"], false, "{r:#}");
    let rt = runtime_project(&h);
    assert!(rt.join(".bitx-release-lock").exists() && rt.join(".bitx-complete").exists() && !rt.join(".bitx-installing").exists());

    let again = install_runtime(&h, &dir, &env);
    assert_eq!(again["updated"], false, "{again:#}");
    assert_eq!(again["installed"], false, "{again:#}");
}

/// `--version` with a Bit version other than the one this bitx runs on is refused, saying why, before anything is
/// installed.
#[test]
fn another_bit_version_is_refused() {
    let h = Helper::new();
    let dir = outside(&h);
    let before: Vec<_> = fs::read_dir(h.root.join("home/.bitx/runtime")).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    let out = h.command("store install-runtime --version 2.2.100").current_dir(&dir).output().unwrap();
    let err = strip_ansi(&String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success(), "{err}");
    assert!(err.contains(&format!("runs on Bit {BIT}'s runtime only, not 2.2.100")), "{err}");
    let after: Vec<_> = fs::read_dir(h.root.join("home/.bitx/runtime")).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    assert_eq!(before, after);
}

/// `p` last modified `days` ago (opened for writing: Windows sets a time only through a handle that may write)
fn age_by(p: &Path, days: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 24 * 60 * 60);
    fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(t).unwrap();
}

/// Every `.complete` marker of the package store `v1` (one per package)
fn store_markers(v1: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for algo in fs::read_dir(v1).into_iter().flatten().flatten() {
        for prefix in fs::read_dir(algo.path()).into_iter().flatten().flatten() {
            for entry in fs::read_dir(prefix.path()).into_iter().flatten().flatten() {
                let m = entry.path().join(".complete");
                if m.exists() {
                    out.push(m);
                }
            }
        }
    }
    out
}

/// What install-runtime puts in the package store itself (the prebuilt UI and preview runtime, the schema extractor's
/// TypeScript) is in use by the current runtime, as the runtime's own packages are: a prune once nothing used anything
/// for 40 days keeps them all - only a package nothing uses goes. (The case's own store: `BITX_STORE`.)
#[test]
fn pruning_keeps_what_install_runtime_put_in_the_store() {
    let (h, _reg) = standin_case();
    let dir = outside(&h);
    let store = h.root.join("own-store");
    let store_env = store.to_string_lossy().into_owned();
    let mut env = ENV.to_vec();
    env.push(("BITX_STORE", &store_env));
    let r = install_runtime(&h, &dir, &env);
    let pinned: Vec<PathBuf> = r["components"].as_array().unwrap()[3..].iter().map(|p| PathBuf::from(p["path"].as_str().unwrap())).collect();
    assert_eq!(pinned.len(), 3, "{r:#}");
    for p in &pinned {
        assert!(p.starts_with(&store), "{} isn't in the case's store", p.display());
    }
    // a package nothing uses, and everything last used 40 days ago
    let unused = store.join("v1/sha512/ab").join("c".repeat(126));
    fs::create_dir_all(&unused).unwrap();
    fs::write(unused.join("package.json"), "{}").unwrap();
    fs::write(unused.join(".complete"), "").unwrap();
    for m in store_markers(&store.join("v1")) {
        age_by(&m, 40);
    }

    let out = h.command("store prune --json").current_dir(&dir).envs(env.iter().copied()).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["storeEntries"], 1, "{report:#}");
    assert!(!unused.exists(), "the unused package stayed");
    for p in &pinned {
        assert!(p.join(".complete").exists(), "{} was pruned: {report:#}", p.display());
    }
    // (and the runtime still has nothing to install, nothing fetched)
    fs::write(h.root.join("home/.npmrc"), "registry=http://127.0.0.1:9/\n").unwrap();
    let again = install_runtime(&h, &dir, &env);
    assert_eq!(again["installed"], false, "{again:#}");
}
