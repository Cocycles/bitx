# cocycles.envs/java

bitx's built-in Java env. A component is a Maven `pom.xml` or a Gradle build; it's built with the repository's own Maven or Gradle (its wrapper first), its checkstyle/ktlint/detekt, a jar — the workspace's own tools, nothing installed
by bitx.

Its code runs from the bitx binary: there's nothing to install. Each component version records the env at the
version that built it (`cocycles.envs/java@<version>`), and a component keeps that version until it's changed, so
upgrading bitx never changes how a version builds. A version recorded with a newer env than the bitx building it
says so.

Released from the bitx repository: `bitx tag cocycles.envs/java --ver <the crate's version>`, then exported to
`cocycles.envs`. Components on it export once the env is on that scope.
