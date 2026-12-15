//! Package-script apps (manifest mode): a package that is an app or a service and has a `dev` (else `start`) script
//! is an app `bitx app list` shows and `bitx run` runs, as `npm run` does: `pre<script>` first, from the package's
//! directory, `--port` as PORT.

use crate::common;

use common::Helper;

fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", r#"{ "name": "root", "private": true, "workspaces": ["apps/*", "services/*", "packages/*"] }"#);
    // an app (a frontend framework among its dependencies) with predev and dev scripts
    h.write(
        "apps/web/package.json",
        r#"{ "name": "web", "version": "1.0.0", "main": "index.js", "dependencies": { "next": "^16.0.0" },
            "scripts": { "predev": "node -e \"console.log('predev ran')\"", "dev": "node serve.js" } }"#,
    );
    h.write("apps/web/index.js", "module.exports = {};\n");
    h.write("apps/web/serve.js", "console.log(`dev ran in ${require('path').basename(process.cwd())} on port ${process.env.PORT} as ${process.env.npm_lifecycle_event}`);\n");
    // a service with only a start script
    h.write("services/billing/package.json", r#"{ "name": "billing", "version": "1.0.0", "main": "index.js", "dependencies": { "express": "^4.0.0" }, "scripts": { "start": "node -e \"console.log('billing started')\"" } }"#);
    h.write("services/billing/index.js", "module.exports = {};\n");
    // a library with a dev script (a watch build): not an app
    h.write("packages/money/package.json", r#"{ "name": "money", "version": "1.0.0", "main": "index.js", "scripts": { "dev": "node -e \"console.log('watching')\"" } }"#);
    h.write("packages/money/index.js", "module.exports = {};\n");
    h
}

#[test]
fn app_list_shows_apps_and_services_that_have_a_run_script() {
    let h = workspace();
    let out = h.bit("app list");
    assert!(
        out.contains("web") && out.contains("package-script"),
        "{out}"
    );
    assert!(out.contains("billing"), "{out}");
    assert!(!out.contains("money"), "{out}");
}

#[test]
fn run_runs_the_pre_script_then_the_dev_script_from_the_package_with_the_port() {
    let h = workspace();
    let out = h.bit("run web --port 4567 --skip-compile");
    let pre = out.find("predev ran").unwrap_or_else(|| panic!("{out}"));
    let dev = out
        .find("dev ran in web on port 4567 as dev")
        .unwrap_or_else(|| panic!("{out}"));
    assert!(pre < dev, "{out}");
}

#[test]
fn a_service_runs_its_start_script() {
    let h = workspace();
    let out = h.bit("run billing --skip-compile");
    assert!(out.contains("billing started"), "{out}");
}

#[test]
fn a_failing_script_fails_the_run() {
    let h = workspace();
    h.write("apps/web/serve.js", "process.exit(3);\n");
    let r = h.run("run web --skip-compile");
    assert!(!r.ok, "{}", r.out);
}
