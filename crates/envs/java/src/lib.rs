//! `cocycles.envs/java`: Java and Kotlin modules (Maven `pom.xml`, Gradle `build.gradle(.kts)`), built with the
//! repository's own build - its wrapper first; checkstyle, ktlint or detekt as it configures them; a jar.

pub use bitx_env::Descriptor;

/// Surefire's and Gradle's default test classes
pub const TEST_PATTERNS: &[&str] = &["src/test/**/Test*.java", "src/test/**/*Test.java", "src/test/**/*Tests.java", "src/test/**/*TestCase.java", "src/test/**/*Test.kt", "src/test/**/*Tests.kt"];

pub const DESCRIPTOR: Descriptor = Descriptor {
    id: "cocycles.envs/java",
    version: env!("CARGO_PKG_VERSION"),
    language: "Java",
    kind: "java",
    name: "Java",
    icon: "https://static.bit.dev/extensions-icons/java.svg",
    description: "Java and Kotlin modules: Maven or Gradle, their tests and linters, a jar",
    manifests: &["pom.xml", "build.gradle.kts", "build.gradle"],
    services: bitx_env::Services { installer: "Maven or Gradle", compiler: "mvn compile / gradle classes", tester: "mvn test / gradle test", linter: "checkstyle, ktlint, detekt", formatter: "the build's" },
    test_patterns: TEST_PATTERNS,
    dev_patterns: &["src/test/**", "src/testFixtures/**", "src/*Test/**"],
    docs: &["README.md"],
    package: bitx_env::Package { ecosystem: "maven", artifact: "jar" },
};
