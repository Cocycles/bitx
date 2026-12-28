# cocycles.envs/python

bitx's built-in Python env. A component is a `pyproject.toml` declaring a project; it's built with uv (else pip into the workspace venv), pytest, ruff, a wheel — the workspace's own tools, nothing installed
by bitx.

Its code runs from the bitx binary: there's nothing to install. Each component version records the env at the
version that built it (`cocycles.envs/python@<version>`), and a component keeps that version until it's changed, so
upgrading bitx never changes how a version builds. A version recorded with a newer env than the bitx building it
says so.

Released from the bitx repository: `bitx tag cocycles.envs/python --ver <the crate's version>`, then exported to
`cocycles.envs`. Components on it export once the env is on that scope.
