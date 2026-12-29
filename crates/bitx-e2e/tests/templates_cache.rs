//! `bitx templates` keeps the generator host's list: a repeat run answers the same without starting Node, a generator
//! env at another version is asked again, and `BITX_NO_TEMPLATES_CACHE=1` always asks the host.

use crate::common;

use common::Helper;

const PKG: &str = "node_modules/@gen/generators.cached-gen";

/// A generator env in node_modules at `version`, its one template described by `description`
fn write_env(h: &Helper, version: &str, description: &str) {
    h.write(
        &format!("{PKG}/package.json"),
        &format!(r#"{{"name":"@gen/generators.cached-gen","version":"{version}","main":"dist/gen.bit-env.js","componentId":{{"scope":"gen.generators","name":"cached-gen","version":"{version}"}}}}"#),
    );
    h.write(
        &format!("{PKG}/dist/gen.bit-env.js"),
        &format!(
            r#"class GenEnv {{
  constructor() {{ this.name = 'cached-gen'; }}
  generators() {{
    return [{{
      name: 'cached-tpl',
      description: '{description}',
      env: 'teambit.harmony/node',
      generateFiles: () => [{{ relativePath: 'index.ts', content: 'export const x = 1;\n', isMain: true }}],
    }}];
  }}
}}
module.exports = GenEnv;
"#
        ),
    );
}

fn spawns(h: &Helper) -> usize {
    std::fs::read_to_string(h.root.join("host-spawns")).map(|s| s.lines().count()).unwrap_or(0)
}

#[test]
fn templates_reads_its_cached_list_until_an_env_changes() {
    let h = Helper::new();
    write_env(&h, "0.0.1", "the first template");
    let ws = h.read("workspace.jsonc");
    let at = ws.find("\"teambit.generator/generator\"").expect("init's generator config");
    let envs = at + ws[at..].find("\"envs\": [").expect("its envs") + "\"envs\": [".len();
    h.write("workspace.jsonc", &format!("{}\"gen.generators/cached-gen\",{}", &ws[..envs], &ws[envs..]));
    let log = h.root.join("host-spawns");
    let log = log.to_str().unwrap();
    let run = |line: &str, extra: &[(&str, &str)]| {
        let mut env = vec![("BITX_GENERATOR_HOST_SPAWNS", log)];
        env.extend_from_slice(extra);
        let r = h.run_with(line, &env);
        assert!(r.ok, "bit {line} failed:\n{}", r.out);
        r.out
    };

    // cold: the host lists it, and the list is kept
    let cold = run("templates --json", &[]);
    assert!(cold.contains("the first template"), "{cold}");
    assert_eq!(spawns(&h), 1, "the host started once");
    let cached = std::fs::read_dir(h.path("node_modules/.cache/bitx")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("templates-")).count();
    assert_eq!(cached, 1, "the list is kept in node_modules/.cache/bitx");

    // warm: the same answer, no host - in either format
    let warm = run("templates --json", &[]);
    assert_eq!(warm, cold, "a cached list answers the same");
    let text = run("templates", &[]);
    assert!(text.contains("cached-tpl") && text.contains("the first template"), "{text}");
    assert_eq!(spawns(&h), 1, "no host started for a cached list");

    // the kill switch: the host each time, the same answer
    let uncached = run("templates --json", &[("BITX_NO_TEMPLATES_CACHE", "1")]);
    assert_eq!(uncached, cold);
    assert_eq!(spawns(&h), 2, "BITX_NO_TEMPLATES_CACHE=1 starts the host");
    let uncached_text = run("templates", &[("BITX_NO_TEMPLATES_CACHE", "1")]);
    assert_eq!(uncached_text, text, "the text output, cached or not");
    assert_eq!(spawns(&h), 3);

    // another version of the env: asked again, then cached again
    write_env(&h, "0.0.2", "the second template");
    let changed = run("templates --json", &[]);
    assert!(changed.contains("the second template") && !changed.contains("the first template"), "{changed}");
    assert_eq!(spawns(&h), 4, "an env at another version is asked again");
    assert_eq!(run("templates --json", &[]), changed);
    assert_eq!(spawns(&h), 4);

    // `--aspect` filters the cached list
    let filtered = run("templates --aspect gen.generators/cached-gen --json", &[]);
    assert!(filtered.contains("cached-tpl"), "{filtered}");
    assert_eq!(spawns(&h), 4, "--aspect reads the same cached list");
}
