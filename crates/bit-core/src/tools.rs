//! The external tools a command needs - a language's toolchain, Node for JavaScript envs - and what to say when one
//! is missing: the tool, what this command needs it for, and how to get it on this machine's OS. bitx never installs
//! a toolchain itself (a JDK or a Rust toolchain is large and the developer's own); the repository's own way comes
//! first where it has one (`./mvnw`, `./gradlew`, rustup reading `rust-toolchain.toml`).

use std::path::PathBuf;

use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Node,
    Cargo,
    Python,
    Uv,
    Maven,
    Gradle,
    /// a JDK: Maven and Gradle run on one
    Java,
}

impl Tool {
    /// How the tool is named in a message.
    pub fn label(self) -> &'static str {
        match self {
            Tool::Node => "Node.js",
            Tool::Cargo => "the Rust toolchain (cargo)",
            Tool::Python => "Python",
            Tool::Uv => "uv",
            Tool::Maven => "Maven (mvn)",
            Tool::Gradle => "Gradle",
            Tool::Java => "a JDK (Java 17 or later)",
        }
    }

    /// How to get it here: this OS's usual way, then the project's page.
    pub fn how(self) -> String {
        let (mac, windows, other) = match self {
            Tool::Node => ("brew install node", "winget install OpenJS.NodeJS.LTS", "https://nodejs.org"),
            Tool::Cargo => ("curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh", "winget install Rustlang.Rustup", "https://rustup.rs"),
            Tool::Python => ("brew install python", "winget install Python.Python.3.12", "https://www.python.org/downloads"),
            Tool::Uv => ("brew install uv", "winget install astral-sh.uv", "curl -LsSf https://astral.sh/uv/install.sh | sh"),
            Tool::Maven => ("brew install maven", "winget install Apache.Maven", "https://maven.apache.org/install.html"),
            Tool::Gradle => ("brew install gradle", "winget install Gradle.Gradle", "https://gradle.org/install"),
            Tool::Java => ("brew install openjdk@21", "winget install EclipseAdoptium.Temurin.21.JDK", "https://adoptium.net"),
        };
        let first = if cfg!(target_os = "macos") {
            mac
        } else if cfg!(windows) {
            windows
        } else {
            other
        };
        let mut how = format!("install it ({first})");
        if first != other {
            how.push_str(&format!(" - {other}"));
        }
        match self {
            Tool::Maven => how.push_str(", or add the Maven wrapper to the repository (mvn wrapper:wrapper)"),
            Tool::Gradle => how.push_str(", or add the Gradle wrapper to the repository (gradle wrapper)"),
            Tool::Java => how.push_str(", or point JAVA_HOME at one"),
            _ => {}
        }
        how
    }
}

/// The tool's executable, when this machine has it. A JDK: JAVA_HOME's, else `java` on PATH - on macOS only when
/// one is installed (its /usr/bin/java is a stub that asks to install one).
pub fn find(t: Tool) -> Option<PathBuf> {
    match t {
        Tool::Java => {
            if let Some(home) = std::env::var_os("JAVA_HOME").filter(|h| !h.is_empty()) {
                let java = PathBuf::from(home).join("bin").join(if cfg!(windows) { "java.exe" } else { "java" });
                if java.is_file() {
                    return Some(java);
                }
            }
            let on_path = crate::platform::which("java");
            let stub = cfg!(target_os = "macos") && on_path.as_deref() == Some(std::path::Path::new("/usr/bin/java"));
            if let Some(java) = on_path.filter(|_| !stub) {
                return Some(java);
            }
            if stub && std::process::Command::new("/usr/libexec/java_home").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) {
                return Some(std::path::PathBuf::from("/usr/bin/java"));
            }
            // Homebrew's openjdk is keg-only (not linked, not registered with java_home): its own folder
            ["/opt/homebrew/opt", "/usr/local/opt"].iter().flat_map(|base| std::fs::read_dir(base).into_iter().flatten().flatten()).filter(|e| e.file_name().to_string_lossy().starts_with("openjdk")).map(|e| e.path().join("bin").join("java")).find(|p| p.is_file())
        }
        Tool::Python => ["python3", "python"].iter().find_map(|n| crate::platform::which(n)),
        other => crate::platform::which(match other {
            Tool::Node => "node",
            Tool::Cargo => "cargo",
            Tool::Uv => "uv",
            Tool::Maven => "mvn",
            Tool::Gradle => "gradle",
            _ => unreachable!(),
        }),
    }
}

/// The message for a missing tool: what needs it, and how to get it.
pub fn missing(t: Tool, needed_for: &str) -> String {
    format!("{needed_for} needs {}, which isn't installed here: {}", t.label(), t.how())
}

/// The tool's executable, else the missing-tool error.
pub fn require(t: Tool, needed_for: &str) -> Result<PathBuf> {
    find(t).ok_or_else(|| anyhow::anyhow!(missing(t, needed_for)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_tool_says_what_needs_it_and_how_to_get_it() {
        let m = missing(Tool::Java, "building with mvn");
        assert!(m.starts_with("building with mvn needs a JDK (Java 17 or later), which isn't installed here: install it ("), "{m}");
        assert!(m.contains("JAVA_HOME"), "{m}");
        assert!(missing(Tool::Gradle, "x").contains("Gradle wrapper"));
        assert!(missing(Tool::Uv, "x").contains("astral.sh/uv"));
    }
}
