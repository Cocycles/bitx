//! Dependency detection in the files framework envs register detectors for (`detectors()` on the env: an Astro env's
//! detective-astro, Vue's vue-detector, Svelte's svelte-detector), and MDX's ESM extraction (legacy's MDX detector
//! compiles the document and takes its `mdxjsEsm` nodes only).
//!
//! - An `.astro` file's imports are its frontmatter's (between the `---` fences that open it) and its `<script>` tags';
//!   the template's text isn't code, and Astro's virtual modules (`astro:content`) aren't packages.
//! - A `.vue` / `.svelte` file's imports are its `<script>` blocks' and its `<style>` blocks' `@import`s, not its
//!   template's text.
//! - An MDX `export` inside a JSX expression (`<code>{`…`}</code>`, a code sample in a template literal) isn't an ESM
//!   statement: what it names isn't a dependency.

use crate::common;

use common::*;

/// The data of `kind` issues of `id` in `status --json`, as text (empty when it has none).
fn issue_text(h: &Helper, id: &str, kind: &str) -> String {
    let status = h.status();
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["id"].as_str().is_some_and(|i| i == id || i.starts_with(&format!("{id}@"))))
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["type"] == kind)
        .map(|i| i["data"].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn an_astro_file_s_frontmatter_and_scripts_are_its_imports() {
    let h = Helper::new();
    h.write("site/index.js", "export const site = 1;\n");
    h.write(
        "site/src/Welcome.astro",
        "---\nimport Card from 'missing-in-frontmatter';\nimport { getCollection } from 'astro:content';\nconst title = 'x';\n---\n<main>\n  <p>import notCode from 'template-text'</p>\n  <Card />\n</main>\n<script>\n  import { track } from 'missing-in-script';\n</script>\n",
    );
    h.bit("add site");
    let missing = issue_text(&h, "my-scope/site", "MissingPackagesDependenciesOnFs");
    assert!(missing.contains("missing-in-frontmatter"), "{missing}");
    assert!(missing.contains("missing-in-script"), "{missing}");
    assert!(!missing.contains("template-text"), "{missing}");
    assert!(!missing.contains("astro:content"), "{missing}");
}

#[test]
fn an_astro_file_importing_another_component_depends_on_it() {
    let h = Helper::new();
    h.write("button/index.js", "export const Button = 'button';\n");
    h.bit("add button");
    h.write("site/index.js", "export const site = 1;\n");
    h.write("site/src/Welcome.astro", "---\nimport { Button } from '@my-scope/button';\n---\n<div>{Button}</div>\n");
    h.bit("add site");
    h.bit("link");
    let show = h.json("show site");
    let deps = show.as_array().into_iter().flatten().find(|f| f["title"] == "dependencies").map(|f| f.to_string()).unwrap_or_default();
    assert!(deps.contains("my-scope/button"), "{show}");
}

#[test]
fn vue_and_svelte_templates_are_not_scanned_for_imports() {
    let h = Helper::new();
    h.write("widget/index.js", "export const widget = 1;\n");
    h.write(
        "widget/Widget.vue",
        "<template>\n  <p>import notCode from 'vue-template-text'</p>\n</template>\n<script setup>\nimport { helper } from 'missing-in-vue-script';\n</script>\n<style lang=\"scss\">\n@import 'missing-in-vue-style';\n</style>\n",
    );
    h.write("widget/Badge.svelte", "<script>\n  import { x } from 'missing-in-svelte-script';\n</script>\n<p>import notCode from 'svelte-template-text'</p>\n");
    h.bit("add widget");
    let missing = issue_text(&h, "my-scope/widget", "MissingPackagesDependenciesOnFs");
    assert!(missing.contains("missing-in-vue-script"), "{missing}");
    assert!(missing.contains("missing-in-vue-style"), "{missing}");
    assert!(missing.contains("missing-in-svelte-script"), "{missing}");
    assert!(!missing.contains("vue-template-text") && !missing.contains("svelte-template-text"), "{missing}");
}

/// #239: a Sass file's bare `@use 'extends.scss'` / `@import 'theme'` of a file next to it (or a partial
/// `_theme.scss`) is relative, as legacy's sass-lookup resolves it - not a missing package. One that names no local
/// file is still a package.
#[test]
fn a_bare_sass_use_of_a_local_file_is_not_a_package() {
    let h = Helper::new();
    h.write("demo/index.ts", "import './demo.scss';\nexport const demo = 1;\n");
    h.write("demo/demo.scss", "@use 'extends.scss';\n@import 'theme';\n@use 'sass:math';\n@import 'not-a-local-file/x';\n.a { color: red; }\n");
    h.write("demo/extends.scss", "%p { margin: 0; }\n");
    h.write("demo/_theme.scss", "$c: red;\n");
    h.bit("add demo");
    let missing = issue_text(&h, "my-scope/demo", "MissingPackagesDependenciesOnFs");
    assert!(!missing.contains("extends.scss") && !missing.contains("theme") && !missing.contains("sass"), "{missing}");
    assert!(missing.contains("not-a-local-file"), "{missing}");
}

#[test]
fn an_mdx_export_inside_a_jsx_template_literal_is_not_a_dependency() {
    let h = Helper::new();
    h.write("docs/index.js", "export const docs = 1;\n");
    h.write(
        "docs/snippets/env-preview.mdx",
        "<code>\n  {\n`// ...\nexport class MyEnv extends BaseEnv {\n  preview() {\n    return Preview.from({ mounter: require.resolve('./preview/mounter') });\n  }\n}\n  }`\n  }\n</code>\n",
    );
    // a real ESM import of a file that isn't there is still found
    h.write("docs/usage.mdx", "import { Example } from './missing-example';\n\n# Usage\n\n<Example />\n");
    h.bit("add docs");
    let missing = issue_text(&h, "my-scope/docs", "MissingDependenciesOnFs");
    assert!(missing.contains("missing-example"), "{missing}");
    assert!(!missing.contains("mounter"), "{missing}");
}
