//! `bitx create`'s templates for the core envs (`cocycles.envs/python`, `/rust`, `/java`): built into bitx like the
//! envs themselves - no Bit runtime, no env to install. A new component is written the way the repository writes its
//! others (its build backend, Python version, Rust edition, Maven parent or Gradle DSL) and registered where the
//! language's own tool looks (uv's workspace members, Cargo's, Maven's modules, Gradle's settings), in manifest and
//! bitmap mode alike.

use std::path::Path;

use anyhow::Result;

use crate::toolchain::Toolchain;

pub struct CoreTemplate {
    pub toolchain: Toolchain,
    pub name: &'static str,
    pub description: &'static str,
}

pub const TEMPLATES: &[CoreTemplate] = &[
    CoreTemplate { toolchain: Toolchain::Python, name: "python-lib", description: "create a Python library (pyproject.toml, a src/ package, pytest)" },
    CoreTemplate { toolchain: Toolchain::Python, name: "python-app", description: "create a Python command-line app ([project.scripts] entry point)" },
    CoreTemplate { toolchain: Toolchain::Python, name: "python-service", description: "create a FastAPI service run with uvicorn" },
    CoreTemplate { toolchain: Toolchain::Cargo, name: "rust-lib", description: "create a Rust library crate" },
    CoreTemplate { toolchain: Toolchain::Cargo, name: "rust-app", description: "create a Rust binary crate" },
    CoreTemplate { toolchain: Toolchain::Java, name: "java-lib", description: "create a Java library module (Maven or Gradle, as the repository builds)" },
    CoreTemplate { toolchain: Toolchain::Java, name: "java-app", description: "create a Java application module with a main class" },
];

pub fn find(name: &str) -> Option<&'static CoreTemplate> {
    TEMPLATES.iter().find(|t| t.name == name)
}

/// The names a component's files use: its package name (`acme-money`), its module or crate identifier (`acme_money`),
/// its class name (`AcmeMoney`).
pub struct Names {
    pub package: String,
    pub module: String,
    pub class: String,
    /// its scope (`acme.shop`): a Java group when the repository names none
    pub scope: String,
}

impl Names {
    pub fn of(component_name: &str) -> Names {
        let leaf = component_name.rsplit('/').next().unwrap_or(component_name);
        let package: String = leaf.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect::<String>().trim_matches('-').to_string();
        let module = package.replace('-', "_");
        let class = package.split('-').filter(|p| !p.is_empty()).map(|p| p[..1].to_uppercase() + &p[1..]).collect::<String>();
        let module = if module.chars().next().is_some_and(|c| c.is_ascii_digit()) { format!("_{module}") } else { module };
        Names { package, module, class, scope: String::new() }
    }

    pub fn in_scope(mut self, scope: &str) -> Names {
        self.scope = scope.to_string();
        self
    }
}

/// The files of `t` for a component named `n` in the repository at `root`: (path inside the component, content), the
/// main file first.
/// `dir`: where it goes (workspace-relative), for paths back to the root (a Maven parent's `relativePath`).
pub fn files(root: &Path, t: &CoreTemplate, n: &Names, dir: &str) -> Vec<(String, String)> {
    let mut out = match t.toolchain {
        Toolchain::Python => python_files(root, t.name, n),
        Toolchain::Cargo => rust_files(root, t.name, n),
        Toolchain::Java => java_files(root, t.name, n, dir),
    };
    // its docs page (bitx start, bit.cloud): what it is, and how to test and run it
    if !out.iter().any(|(p, _)| p.eq_ignore_ascii_case("README.md")) {
        out.push(("README.md".into(), readme(t, n)));
    }
    out
}

fn readme(t: &CoreTemplate, n: &Names) -> String {
    let app = t.name.ends_with("-app") || t.name.ends_with("-service");
    let what = match t.name {
        "python-lib" => "A Python library.",
        "python-app" => "A Python command-line app.",
        "python-service" => "A FastAPI service, run with uvicorn.",
        "rust-lib" => "A Rust library crate.",
        "rust-app" => "A Rust binary crate.",
        "java-lib" => "A Java library module.",
        "java-app" => "A Java application module.",
        _ => t.description,
    };
    let run = if app { format!("bitx run {}
", n.package) } else { String::new() };
    format!("# {}

{what}

```sh
bitx test
{run}```
", n.package)
}

// ---- python --------------------------------------------------------------------------------------------------------

/// The repository's Python requirement: the root project's, else the first project's that says one.
fn requires_python(root: &Path) -> String {
    let read = |d: &Path| crate::python::read_pyproject(d).and_then(|v| v.get("project")?.get("requires-python")?.as_str().map(String::from));
    read(root)
        .or_else(|| crate::python::independent_projects(root).iter().find_map(|d| read(&root.join(d))))
        .or_else(|| crate::python::uv_workspace(root).and_then(|(m, _)| crate::workspace::manifest::expand_dirs(root, &m).ok()).and_then(|ds| ds.iter().find_map(|d| read(&root.join(d)))))
        .unwrap_or_else(|| ">=3.10".into())
}

fn python_files(root: &Path, name: &str, n: &Names) -> Vec<(String, String)> {
    let (pkg, module) = (&n.package, &n.module);
    let req = requires_python(root);
    let (deps, dev, scripts, main_src, extra, test) = match name {
        "python-service" => (
            "\"fastapi>=0.110\", \"uvicorn>=0.29\"",
            "\"pytest>=8\", \"httpx>=0.27\"",
            format!("\n[project.scripts]\n{pkg} = \"{module}.main:run\"\n"),
            format!("\"\"\"{pkg}: a FastAPI service.\"\"\"\n\nfrom {module}.app import app\n\n__all__ = [\"app\"]\n"),
            vec![
                (format!("src/{module}/app.py"), "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.get(\"/health\")\ndef health() -> dict[str, str]:\n    return {\"status\": \"ok\"}\n".to_string()),
                (format!("src/{module}/main.py"), format!("import os\n\nimport uvicorn\n\n\ndef run() -> None:\n    uvicorn.run(\"{module}.app:app\", host=\"0.0.0.0\", port=int(os.environ.get(\"PORT\", \"8000\")))\n\n\nif __name__ == \"__main__\":\n    run()\n")),
            ],
            format!("from fastapi.testclient import TestClient\n\nfrom {module}.app import app\n\n\ndef test_health() -> None:\n    response = TestClient(app).get(\"/health\")\n    assert response.status_code == 200\n    assert response.json() == {{\"status\": \"ok\"}}\n"),
        ),
        "python-app" => (
            "",
            "\"pytest>=8\"",
            format!("\n[project.scripts]\n{pkg} = \"{module}.cli:main\"\n"),
            format!("\"\"\"{pkg}: a command-line app.\"\"\"\n\n\ndef greet(name: str) -> str:\n    return f\"Hello, {{name}}!\"\n"),
            vec![(format!("src/{module}/cli.py"), format!("import sys\n\nfrom {module} import greet\n\n\ndef main() -> None:\n    print(greet(sys.argv[1] if len(sys.argv) > 1 else \"world\"))\n\n\nif __name__ == \"__main__\":\n    main()\n"))],
            format!("from {module} import greet\n\n\ndef test_greet() -> None:\n    assert greet(\"Bit\") == \"Hello, Bit!\"\n"),
        ),
        _ => (
            "",
            "\"pytest>=8\"",
            String::new(),
            format!("\"\"\"{pkg}.\"\"\"\n\n\ndef add(a: int, b: int) -> int:\n    return a + b\n"),
            vec![],
            format!("from {module} import add\n\n\ndef test_add() -> None:\n    assert add(2, 3) == 5\n"),
        ),
    };
    let pyproject = format!(
        "[project]\nname = \"{pkg}\"\nversion = \"0.1.0\"\ndescription = \"\"\nrequires-python = \"{req}\"\ndependencies = [{deps}]\n{scripts}\n[dependency-groups]\ndev = [{dev}]\n\n[build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/{module}\"]\n"
    );
    let mut out = vec![(format!("src/{module}/__init__.py"), main_src), ("pyproject.toml".into(), pyproject)];
    out.extend(extra);
    out.push((format!("tests/test_{module}.py"), test));
    out
}

// ---- rust ----------------------------------------------------------------------------------------------------------

fn rust_files(root: &Path, name: &str, n: &Names) -> Vec<(String, String)> {
    // (the workspace's shared fields, inherited as its other crates do)
    let ws_pkg: Vec<String> = std::fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|s| toml::from_str::<toml::Value>(&s).ok())
        .and_then(|v| v.get("workspace")?.get("package")?.as_table().map(|t| t.keys().cloned().collect()))
        .unwrap_or_default();
    let field = |k: &str, default: &str| if ws_pkg.iter().any(|x| x == k) { format!("{k}.workspace = true\n") } else if default.is_empty() { String::new() } else { format!("{k} = \"{default}\"\n") };
    let manifest = format!("[package]\nname = \"{}\"\nversion = \"0.1.0\"\n{}{}\n[dependencies]\n", n.package, field("edition", "2021"), field("license", ""));
    let module = &n.module;
    if name == "rust-app" {
        let main = format!("fn greet(name: &str) -> String {{\n    format!(\"Hello, {{name}}!\")\n}}\n\nfn main() {{\n    println!(\"{{}}\", greet(\"world\"));\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn greets() {{\n        assert_eq!(super::greet(\"Bit\"), \"Hello, Bit!\");\n    }}\n}}\n");
        let _ = module;
        return vec![("src/main.rs".into(), main), ("Cargo.toml".into(), manifest)];
    }
    let lib = "//! A library crate.\n\npub fn add(a: u64, b: u64) -> u64 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(2, 3), 5);\n    }\n}\n".to_string();
    vec![("src/lib.rs".into(), lib), ("Cargo.toml".into(), manifest)]
}

// ---- java ----------------------------------------------------------------------------------------------------------

/// The repository's Gradle settings file, when it builds with Gradle.
fn gradle_settings(root: &Path) -> Option<std::path::PathBuf> {
    ["settings.gradle.kts", "settings.gradle"].iter().map(|f| root.join(f)).find(|p| p.is_file())
}

/// `my-scope.pricing` → `myscope.pricing`: each part a Java package name as the conventions write them - lowercase
/// letters and digits only (Google's style, checkstyle's PackageName), a leading digit prefixed.
fn java_package(dotted: &str) -> String {
    dotted
        .split('.')
        .map(|p| p.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect::<String>())
        .filter(|p| !p.is_empty())
        .map(|p| if p.chars().next().is_some_and(|c| c.is_ascii_digit()) { format!("p{p}") } else { p })
        .collect::<Vec<_>>()
        .join(".")
}

fn java_files(root: &Path, name: &str, n: &Names, dir: &str) -> Vec<(String, String)> {
    let root_pom = crate::java::read_pom(root);
    // the group: the parent's, else the Gradle build's, else from the package name
    let group = root_pom
        .as_ref()
        .and_then(|p| p.group_id.clone())
        .or_else(|| crate::java::gradle_group_of(root, root))
        .or_else(|| (!n.scope.is_empty()).then(|| n.scope.replace(['/', '-'], ".")))
        .unwrap_or_else(|| "com.example".into());
    // (a Java package from the group: `my-scope` is a fine groupId but not a package - each part an identifier)
    let java_pkg = java_package(&format!("{group}.{}", n.module.replace('_', "")));
    let pkg_path = java_pkg.replace('.', "/");
    let class = &n.class;
    let app = name == "java-app";
    let main_src = if app {
        format!("package {java_pkg};\n\npublic class {class} {{\n    public static String greet(String name) {{\n        return \"Hello, \" + name + \"!\";\n    }}\n\n    public static void main(String[] args) {{\n        System.out.println(greet(args.length > 0 ? args[0] : \"world\"));\n    }}\n}}\n")
    } else {
        format!("package {java_pkg};\n\npublic class {class} {{\n    public static int add(int a, int b) {{\n        return a + b;\n    }}\n}}\n")
    };
    let test_src = if app {
        format!("package {java_pkg};\n\nimport static org.junit.jupiter.api.Assertions.assertEquals;\n\nimport org.junit.jupiter.api.Test;\n\nclass {class}Test {{\n    @Test\n    void greets() {{\n        assertEquals(\"Hello, Bit!\", {class}.greet(\"Bit\"));\n    }}\n}}\n")
    } else {
        format!("package {java_pkg};\n\nimport static org.junit.jupiter.api.Assertions.assertEquals;\n\nimport org.junit.jupiter.api.Test;\n\nclass {class}Test {{\n    @Test\n    void adds() {{\n        assertEquals(5, {class}.add(2, 3));\n    }}\n}}\n")
    };
    let mut out = vec![(format!("src/main/java/{pkg_path}/{class}.java"), main_src)];
    match gradle_settings(root) {
        Some(settings) => {
            let kts = settings.extension().is_some_and(|e| e == "kts");
            let build = if kts {
                format!("plugins {{\n    {}\n}}\n\ngroup = \"{group}\"\nversion = \"0.1.0\"\n\nrepositories {{\n    mavenCentral()\n}}\n\ndependencies {{\n    testImplementation(\"org.junit.jupiter:junit-jupiter:5.11.4\")\n    testRuntimeOnly(\"org.junit.platform:junit-platform-launcher\")\n}}\n{}\ntasks.test {{\n    useJUnitPlatform()\n}}\n", if app { "application" } else { "`java-library`" }, if app { format!("\napplication {{\n    mainClass = \"{java_pkg}.{class}\"\n}}\n") } else { String::new() })
            } else {
                format!("plugins {{\n    id '{}'\n}}\n\ngroup = '{group}'\nversion = '0.1.0'\n\nrepositories {{\n    mavenCentral()\n}}\n\ndependencies {{\n    testImplementation 'org.junit.jupiter:junit-jupiter:5.11.4'\n    testRuntimeOnly 'org.junit.platform:junit-platform-launcher'\n}}\n{}\ntest {{\n    useJUnitPlatform()\n}}\n", if app { "application" } else { "java-library" }, if app { format!("\napplication {{\n    mainClass = '{java_pkg}.{class}'\n}}\n") } else { String::new() })
            };
            out.push((if kts { "build.gradle.kts" } else { "build.gradle" }.into(), build));
        }
        None => {
            // a module of the root's Maven build when it's a parent (`<packaging>pom</packaging>`), else standalone
            let parent = root_pom.as_ref().filter(|p| p.packaging == "pom").and_then(|p| Some((p.group_id.clone()?, p.artifact_id.clone()?, p.version.as_ref().map(|v| v.value.clone()).or_else(|| p.parent_version.clone())?)));
            let head = match &parent {
                Some((g, a, v)) => {
                    // (the root pom from the module's folder: Maven's default is one level up)
                    let depth = dir.split('/').filter(|p| !p.is_empty() && *p != ".").count();
                    let rel = if depth <= 1 { String::new() } else { format!("    <relativePath>{}pom.xml</relativePath>\n", "../".repeat(depth)) };
                    format!("  <parent>\n    <groupId>{g}</groupId>\n    <artifactId>{a}</artifactId>\n    <version>{v}</version>\n{rel}  </parent>\n\n  <artifactId>{}</artifactId>\n", n.package)
                }
                None => format!("  <groupId>{group}</groupId>\n  <artifactId>{}</artifactId>\n  <version>0.1.0</version>\n\n  <properties>\n    <maven.compiler.release>17</maven.compiler.release>\n    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>\n  </properties>\n", n.package),
            };
            let pom = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project xmlns=\"http://maven.apache.org/POM/4.0.0\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://maven.apache.org/POM/4.0.0 https://maven.apache.org/xsd/maven-4.0.0.xsd\">\n  <modelVersion>4.0.0</modelVersion>\n\n{head}\n  <dependencies>\n    <dependency>\n      <groupId>org.junit.jupiter</groupId>\n      <artifactId>junit-jupiter</artifactId>\n      <version>5.11.4</version>\n      <scope>test</scope>\n    </dependency>\n  </dependencies>\n\n  <build>\n    <plugins>\n      <plugin>\n        <groupId>org.apache.maven.plugins</groupId>\n        <artifactId>maven-surefire-plugin</artifactId>\n        <version>3.5.2</version>\n      </plugin>\n    </plugins>\n  </build>\n</project>\n");
            out.push(("pom.xml".into(), pom));
        }
    }
    out.push((format!("src/test/java/{pkg_path}/{class}Test.java"), test_src));
    out
}

// ---- placement and registration --------------------------------------------------------------------------------------

/// Where the repository keeps this language's components: a glob's folder its workspace declares (`libs/*` in uv's
/// members, `crates/*` in Cargo's), the folder its Maven modules share, else None (the workspace's defaultDirectory).
pub fn preferred_dir(root: &Path, t: Toolchain, leaf: &str) -> Option<String> {
    let globbed = |members: Vec<String>| members.iter().find_map(|m| m.strip_suffix("/*").map(|b| format!("{b}/{leaf}")));
    match t {
        Toolchain::Python => crate::python::uv_workspace(root).and_then(|(m, _)| globbed(m)),
        Toolchain::Cargo => std::fs::read_to_string(root.join("Cargo.toml"))
            .ok()
            .and_then(|s| toml::from_str::<toml::Value>(&s).ok())
            .and_then(|v| v.get("workspace")?.get("members")?.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()))
            .and_then(globbed),
        Toolchain::Java => {
            let modules = crate::java::declared_modules(root).unwrap_or_default();
            let parents: Vec<&str> = modules.iter().filter_map(|m| m.rsplit_once('/').map(|(p, _)| p)).collect();
            match parents.first() {
                Some(p) if parents.iter().all(|x| x == p) && parents.len() == modules.len() => Some(format!("{p}/{leaf}")),
                _ if !modules.is_empty() || gradle_settings(root).is_some() => Some(leaf.to_string()),
                _ => None,
            }
        }
    }
}

/// A workspace with no Java build yet gets a root aggregator pom (`<packaging>pom</packaging>`, the new modules in its
/// `<modules>`, the group from the scope), as a crate gets a root Cargo.toml: bitx builds Java through the root's build.
/// Whether it wrote one.
pub fn ensure_java_root(root: &Path, scope: &str, workspace_name: &str) -> Result<bool> {
    if root.join(crate::java::POM).is_file() || gradle_settings(root).is_some() {
        return Ok(false);
    }
    let group = scope.replace('/', ".");
    let artifact: String = workspace_name.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let pom = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project xmlns=\"http://maven.apache.org/POM/4.0.0\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://maven.apache.org/POM/4.0.0 https://maven.apache.org/xsd/maven-4.0.0.xsd\">\n  <modelVersion>4.0.0</modelVersion>\n\n  <groupId>{group}</groupId>\n  <artifactId>{artifact}-parent</artifactId>\n  <version>0.1.0</version>\n  <packaging>pom</packaging>\n\n  <properties>\n    <maven.compiler.release>17</maven.compiler.release>\n    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>\n  </properties>\n\n  <modules>\n  </modules>\n</project>\n");
    std::fs::write(root.join(crate::java::POM), pom)?;
    Ok(true)
}

/// The new component at `dir` registered where its language's tool looks: uv's workspace members (when it has a uv
/// workspace), Cargo's (a root Cargo.toml made when there's none), the root pom's `<modules>`, Gradle's settings. What
/// was done, for the report.
pub fn register(root: &Path, t: Toolchain, dir: &str) -> Result<Option<String>> {
    match t {
        Toolchain::Python => {
            if crate::python::uv_workspace(root).is_none() {
                return Ok(None);
            }
            crate::import_native::register_members(&root.join(crate::python::PYPROJECT), "[tool.uv.workspace]", &[dir.to_string()], "")
        }
        Toolchain::Cargo => crate::import_native::register_members(&root.join("Cargo.toml"), "[workspace]", &[dir.to_string()], "[workspace]\nresolver = \"2\"\nmembers = []\n"),
        Toolchain::Java => {
            if let Some(settings) = gradle_settings(root) {
                let src = std::fs::read_to_string(&settings)?;
                let path = format!(":{}", dir.replace('/', ":"));
                if src.contains(&format!("\"{path}\"")) || src.contains(&format!("'{path}'")) {
                    return Ok(None);
                }
                let line = if settings.extension().is_some_and(|e| e == "kts") { format!("include(\"{path}\")") } else { format!("include '{path}'") };
                std::fs::write(&settings, format!("{}\n{line}\n", src.trim_end()))?;
                return Ok(Some(format!("added {path} to {}", settings.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default())));
            }
            let pom_path = root.join(crate::java::POM);
            let Ok(src) = std::fs::read_to_string(&pom_path) else { return Ok(None) };
            let module = format!("<module>{dir}</module>");
            if src.contains(&module) {
                return Ok(None);
            }
            let out = if let Some(at) = src.find("</modules>") {
                let indent = src[..at].rsplit('\n').next().unwrap_or("");
                format!("{}  {module}\n{indent}{}", &src[..at].trim_end_matches(' '), &src[at..])
            } else if src.contains("<packaging>pom</packaging>") {
                let at = src.rfind("</project>").unwrap_or(src.len());
                format!("{}  <modules>\n    {module}\n  </modules>\n{}", &src[..at], &src[at..])
            } else {
                return Ok(None);
            };
            std::fs::write(&pom_path, out)?;
            Ok(Some(format!("added {dir} to pom.xml's modules")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_component_name() {
        let n = Names::of("billing/acme-money");
        assert_eq!((n.package.as_str(), n.module.as_str(), n.class.as_str()), ("acme-money", "acme_money", "AcmeMoney"));
    }

    #[test]
    fn templates_follow_the_repository() {
        let d = std::env::temp_dir().join(format!("bitx-tpl-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\nlicense = \"MIT\"\n").unwrap();
        let rust = files(&d, find("rust-lib").unwrap(), &Names::of("money"), "crates/money");
        let manifest = &rust.iter().find(|(p, _)| p == "Cargo.toml").unwrap().1;
        assert!(manifest.contains("edition.workspace = true") && manifest.contains("license.workspace = true"), "{manifest}");
        assert_eq!(preferred_dir(&d, Toolchain::Cargo, "money").as_deref(), Some("crates/money"));
        std::fs::write(d.join("pyproject.toml"), "[project]\nname = \"root\"\nversion = \"1.0.0\"\nrequires-python = \">=3.12\"\n\n[tool.uv.workspace]\nmembers = [\"libs/*\"]\n").unwrap();
        let py = files(&d, find("python-service").unwrap(), &Names::of("billing-api"), "libs/billing-api");
        let pyproject = &py.iter().find(|(p, _)| p == "pyproject.toml").unwrap().1;
        assert!(pyproject.contains("requires-python = \">=3.12\"") && pyproject.contains("fastapi") && pyproject.contains("billing-api = \"billing_api.main:run\""), "{pyproject}");
        assert_eq!(preferred_dir(&d, Toolchain::Python, "billing-api").as_deref(), Some("libs/billing-api"));
        assert_eq!(register(&d, Toolchain::Python, "libs/billing-api").unwrap(), None, "a glob member covers it");
        std::fs::write(d.join("pom.xml"), "<project>\n  <groupId>com.acme</groupId>\n  <artifactId>parent</artifactId>\n  <version>1.0.0</version>\n  <packaging>pom</packaging>\n  <modules>\n    <module>core</module>\n  </modules>\n</project>\n").unwrap();
        let java = files(&d, find("java-lib").unwrap(), &Names::of("money"), "money");
        let pom = &java.iter().find(|(p, _)| p == "pom.xml").unwrap().1;
        assert!(pom.contains("<parent>") && pom.contains("<artifactId>parent</artifactId>") && java.iter().any(|(p, _)| p == "src/main/java/com/acme/money/Money.java"), "{pom}");
        register(&d, Toolchain::Java, "money").unwrap();
        assert!(std::fs::read_to_string(d.join("pom.xml")).unwrap().contains("<module>money</module>"));
        std::fs::remove_dir_all(&d).ok();
    }
}
