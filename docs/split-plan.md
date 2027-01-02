# bit-core split plan: the dependency map

What is left in bit-core, area by area: its modules, who calls whom, the cycles and how to break each one, so the
remaining areas can be split in parallel. The layout and the rules are in `crates/caps/README.md`; this file is the
data behind its order. Derived from the code, not from intent: where the data disagrees with the README's target order,
this file says so (§5).

Measured at `173ee258` (harmony-2/r3), with `ripple.rs` and `change_request.rs` counted as gone (they moved to
`crates/caps/ripple` in the base PR; their helpers used by the rest of bit-core went to `crates/libs/{ansi,time}` and
`remote::is_loopback`). bit-core is 155,385 lines in 146 top-level modules; 21,551 of those lines (about 14%) are
inside `#[cfg(test)]` items or test files. Counts drift as main moves: re-derive an area's edges (§1) before splitting
it.

Done so far: `crates/caps/kernel`, `crates/caps/ripple` (ripple + change-requests), `crates/libs/ansi`,
`crates/libs/time`, and the first item-moves PR (harmony-2/split-helpers, §4.3): 32 of the 69 `move` pairs are gone,
and libs/sys no longer calls up. The back-edge table (§4.4), the SCC sizes (§4.1) and the move list (§4.3) are
re-measured after it; the area table (§3) and the module table (appendix) are still the `173ee258` counts, which
moved by a few refs only. New modules from that PR: `global_config`, `cloud_gate` (both libs/sys), `node_resolve`
(env) and `workspace::variants`. The S3, S6 and S7 cuts (§4.2) added `crates/libs/tests-result` and the env module
`tester_exec`; §0, §4.1, §4.4 and §5 are re-measured after them.

## 0. Headline findings

- **As-is, everything is one cycle.** On the area graph, 21 of the 22 non-lib areas (all but `cli-glue`), plus the
  proposed `libs/sys` and `libs/npmrc`, form one strongly connected component. Most of the edges that close it are 1–5 reference
  "helper lives in the wrong module" edges: `lane::now_ms`, `impact::symphony`, `remote::GlobalConfig`,
  `deprecation::matching`, `fs_version::ENVS_ASPECT`, `import::fetch_objects_into` and the like.
- **After moving those helpers** (69 of the 107 back-edge module pairs, listed as `move` in §4.3) there is still one SCC of 14 areas
  (`workspace deps env api units lanes install compile graph quality generator impact test apps`). These edges keep it
  closed:
  *Status after the first item-moves PR:* 75 back-edge pairs left (37 `move`, 38 `struct`); as-is one SCC of 18 areas
  (libs/sys, libs/npmrc, store, sign and ci-sync are out of it), and 13 once the remaining moves are done (lanes
  drops out too, because `lane::Identity` and `now_ms` moved). The 38 structural pairs are unchanged and fall in the 9
  clusters S1–S9 below: the ~8 expected, plus S9 (`install → generator::configured_envs`, one ref).
  *After S3, S6 and S7 (harmony-2/split-s-env):* 67 back-edge pairs left (37 `move`, 30 `struct`); 26 refs gone, none
  added. The SCCs stay 18 and 13 areas until the other clusters are cut.
  1. **workspace → env (106 refs).** Manifest-mode workspace loading (`workspace::manifest`, `manifest_version`,
     `workspace/files.rs`) reads POM, Gradle and pyproject files through `java`, `python`, `cargo`, `toolchain` and
     `core_envs`.
  2. **env → install (19).** The Bit runtime: `env_aspects`, `env_get` and `env_host` call `ui::runtime::*` and
     `install::{BIT_RUNTIME, heal_runtime_links, link_missing_core_aspects}`.
  3. **env → test (19).** `core_envs` calls `tests_result` (pytest and JUnit parsing) and `test_runner::exec`. (Done.)
  4. **units → install (13, plus 5 item moves).** `snap` records the deps graph (`deps_graph`, `install::registry`) and `add`, `clone` and
     `remove` link packages.
  5. **env → api (5).** `core_envs` dispatches to `api_rust`, `api_python`, `api_java` and `api_kotlin`. (Done.)
  6. **apps is not a leaf.** `snap` uses `apps::{App, list, legacy_registers}` and `install` uses `apps::legacy_apps`.
  7. **api → units (2).** `api.rs` calls `status::status`. (Done.)
  8. **workspace → units::snap (3).** `main_file_matches_version`, `released_files_match`, `settle_in`.
- **`import → install → compile → import` exists at module level.** `import → snap::WORKSPACE_ROOT_ASPECT`, then
  `snap → install`; `install → compile::{find_package_version ×4, resolve_package}`; `compile → install::{link,
  roots::refresh_dists, recorded_package_name, env_with_version}`; `install → import::{fetch_objects_into,
  repair_orphaned_version_overlaps}`. `import`'s only direct reference to install is `install::range::Range::parse`,
  which goes to `libs/semver`. So the cycle breaks with item moves alone (details in §4.2).
- **units and lanes are not foundation.** `units` calls env 176×, deps 69×, install 18× and api 11×. `lanes` calls units
  118× (`lane_merge → import/checkout`, `switch → checkout`). The data puts them in the middle: above
  `workspace/deps/env/api` and below `install/compile/...`.
- **Some "leaves" are called by lower layers.** apps (units, install), sign (`file_remote::is_bare_scope`,
  `export → merge_lane_scope::flattened_deps`), ci-sync (`git_context → ci_event::azure_repo`), account (`ui → account::me`)
  and impact (`impact::symphony`, used by import, search and account). All except apps are one-item moves (all done
  in the first item-moves PR, except `ui → account::me`, which is a downward edge once ui sits above account).

## 1. How this was derived

A throwaway script set (not committed) read a `git archive` snapshot of bit-core; the method, so an area's edges can be
re-derived before splitting it (for one module, `grep -rn 'crate::<module>::' crates/bit-core/src` gives the same
edges by hand):

- `modgraph.py` is a small Rust lexer. It skips comments, strings, raw strings and chars. It collects every path that
  starts with `crate::`, `$crate::`, `super::` or `self::`, plus bare child paths inside a parent's own file. `use`
  trees are parsed recursively, so `use crate::{a, b::{c, d}}` counts one reference per leaf. `super::` is resolved
  against the file's module path plus any inline `mod x {}` nesting, so files in `diag/`, `install/`, `workspace/`,
  etc. count toward their top-level module. The `#[macro_export]` macro `cmds!` is mapped to `program`. References
  inside `#[cfg(test)]` items and test files are counted separately as test refs. The node is the top-level module;
  ten submodules with a distinct audience are split into their own nodes: `ui::runtime`, `ui::console`,
  `install::{npm_config, range, registry}`, `diag::report`, `deps::{detect, core_aspects}`,
  `workspace::{manifest, manifest_version}`; each edge keeps the item names and files behind it.
- Each node is assigned to an area (§2); the area graph's strongly connected components are Tarjan's, computed as-is
  and again after the item moves (§4.3), and the order (§4.1) is the one with no back-edges left once the structural
  cuts (§4.2) are made; a minimal-back-edge search found a close variant.
- Counts are path occurrences. A name brought in by `use` counts once, at the `use`, not once per call, so counts
  measure how wide the coupling is, not how many calls there are. Glob imports count as one item, `*`. Method calls
  on values of another module's types are not seen, but the type's import is.

## 2. Assignment

Every node is in the module table (appendix), with its area. One-line reasons for the choices that aren't obvious:

| node(s) | → area | why |
|---|---|---|
| program, error, hash, json+collate, semver+`install::range`, pep440, highlight, keychain, `ui::console`, read_only | libs/* | Zero outgoing bit-core refs. `install::range` (npm ranges) only uses semver. keychain has no bit-core refs: remote and account both use it. `ui::console` has no refs (used by snap, sign, env via `console::get`). |
| platform, net, progress, children, diag (minus `diag::report`) | libs/sys | OS, HTTP and logging plumbing. They call each other (`platform ↔ net`, `progress ↔ diag`), so they go in one lib. With them: `global_config` (GlobalConfig, the token) and `cloud_gate` (CloudGate, `BIT_REGISTRY`), which moved out of remote and install::registry. No outgoing refs above libs/* left (`diag` calls `cloud_workspace::finish` through an `on_end` hook). |
| `install::npm_config` | libs/npmrc | .npmrc parsing. Used by remote (`credential_origin`, `under`), net (`redact`) and `package_naming`, all below install. |
| keychain vs device | libs/keychain vs remote | `device` (machine-bound token) is used by remote itself (3 refs), so it can't live in account. |
| git_context, search, scope_create, scope_update | remote | bit.cloud/HTTP clients. search's only higher ref is `impact::symphony`. |
| `deps::core_aspects`, package_naming, component_json, scope_set, agents, cloud_workspace | workspace | Pure tables and workspace-file helpers used from many areas. agents writes AGENTS.md at init (used by generator). |
| `deps::detect`, env_policy | deps | `deps::detect` uses deps scanning (`scan_file`, `is_builtin`, ...). env_policy is the env's dependency policy, used by workspace::manifest, units, install and env. |
| deps_cmd, update, why, audit | install | The deps *commands* sit on install's registry and graph (`Registries`, `Downloader`, `GRAPH_FILE`, `peers::split_node_id`) and on `status`. In `deps` they'd make deps ↔ install a cycle. The deps capability spans both crates. |
| `ui::runtime`, deps_graph, build_store, package_script | install | `ui::runtime` (Bit runtime discovery, 1,833 lines) makes 39 refs into install and the registry. deps_graph makes 32 refs into install. |
| env_cmd | units | `env set/unset` edits `.bitmap` config like aspect_cmd and deps_cmd. It calls status, import, checkout and deprecation, so it sits above units' internals. |
| fs_version, status, version_builder, previews, add, move_component, aspect_cmd, eject_conf, bitmap_sync, clone, deprecation, internalize | units | Component state and config commands. They need env_policy, env and api, so they can't go in workspace. |
| import_native | units | Imports a crate or Python project. Uses `import`. `cargo` and `core_templates` use only small helpers from it (moves). |
| lang_overview | api | Renders READMEs of language components. Called by `local_build` (6) and `version_builder` (1). Could also go in pipeline, but then units → pipeline becomes a back-edge. |
| ws_config | quality | Writes tsconfig/eslint/prettier files. Uses `compile` (6) and `defender`, and is used by check_types. |
| ci_format | pipeline | CI output formatting, used by build_pipeline and build_output. Its other refs are local_build and ripple. |
| pack, preview_build, build_store vs pipeline | pipeline / install | build_store is the build root's package store (used by build_pipeline, 18 refs), but its refs go to platform. It could also go in pipeline. |
| merge_lane_scope | sign | Ripple's private `_merge-lane` on a bare scope. Calls `from_scope` 16×, so it must be above sign. export's single use of it (`flattened_deps`) moves to store. |
| lane_mirror, ci_event | ci-sync | Only ci code uses them (lane_mirror has no bit-core callers). ci_event has no outgoing refs. |
| ui, scope_server | **ui** (not in the target list) | `bitx start` plus `scope serve` (HTTP servers), 6.7k lines. Wrapped by the `http` capability. Proposed as its own crate. |
| generator, generator_cache | **misc/generator** (not confidently assigned) | `bitx templates/create` calls units (rename, add, fork, import), install (`ui::runtime`), quality (`defender::env_main`) and agents, so it sits above quality. It has no capability yet. It could be its own crate or live in bit-cli. |
| doctor, debug_load, importer_check, globals, `diag::report` | **cli-glue** | Command glue: doctor and `diag::report` touch install, pipeline, workspace and remote; globals clears every area's cache. Nothing in bit-core calls them (only bit-cli), so they move to bit-cli. |

Other less certain calls: node_env (env vs libs/sys; it calls remote 2×), cloud_workspace (workspace vs remote),
package_naming (workspace vs deps), search (remote vs impact).

## 3. Area graph

Lines include test code. "calls" shows the top target areas, each with its heaviest module pair. Both columns are
sorted by reference weight.

| area | lines (test) | nodes | calls → (weight: top module pair) | called by ← (weight) |
|---|---|---|---|---|
| **libs/console** | 218 (0) | ui::console | — | ui (31), install (5), units (2), env (2), sign (1) |
| **libs/error** | 95 (24) | error | — | units (20), lanes (11), remote (4), store (2) |
| **libs/hash** | 13 (0) | hash | — | install (36), units (27), pipeline (17), ui (14), lanes (13), env (11), quality (9), sign (8) … |
| **libs/highlight** | 418 (89) | highlight | — | api (2) |
| **libs/json** | 68 (9) | json collate | — | units (19), lanes (12), workspace (11), pipeline (6), store (4), remote (3), install (3), sign (1) … |
| **libs/keychain** | 121 (0) | keychain | — | remote (12), account (3) |
| **libs/program** | 200 (53) | program | — | units (22), lanes (9), install (7), quality (6), ui (6), remote (5), api (5), env (3) … |
| **libs/read-only** | 57 (0) | read_only | — | workspace (3), store (1), units (1), deps (1), graph (1) |
| **libs/semver** | 599 (92) | semver install::range | — | install (131), units (30), env (11), pipeline (9), ui (7), workspace (5), impact (5), store (4) … |
| **libs/pep440** | 200 (73) | pep440 | — | workspace (2), env (1) |
| **libs/sys** | 4064 (678) | children diag progress platform net | remote (6: diag→remote); workspace (1: diag→cloud_workspace); libs/npmrc (1: net→install::npm_config) | install (213), env (102), pipeline (95), units (91), remote (53), ui (34), api (22), cli-glue (19) … |
| **libs/npmrc** | 879 (213) | install::npm_config | libs/sys (6: install::npm_config→platform); install (1: install::npm_config→install::registry) | install (42), remote (2), workspace (2), libs/sys (1), cli-glue (1), pipeline (1) |
| **store** | 3553 (719) | models pattern object repo verify version_validator heads unmerged cascade | libs/hash (6: models→hash); libs/semver (4: version_validator→semver); libs/json (4: object→json); libs/error (2: pattern→error); units (2: object→import); libs/program (2: heads→program); libs/read-only (1: repo→read_only) … | units (339), lanes (77), api (72), workspace (50), ui (42), sign (37), remote (36), env (36) … |
| **remote** | 4365 (957) | device file_remote remote git_context search scope_create scope_update | libs/sys (53: remote→progress); store (36: remote→object); libs/keychain (12: device→keychain); libs/hash (7: remote→hash); libs/program (5: remote→program); workspace (4: file_remote→workspace); libs/error (4: file_remote→error) … | units (81), lanes (27), install (18), graph (13), cli-glue (11), workspace (10), account (10), ui (9) … |
| **workspace** | 9301 (1655) | workspace workspace::manifest workspace::manifest_version deps::core_aspects cloud_workspace component_json scope_set package_naming agents | env (106: workspace::manifest_version→java); store (50: workspace→models); units (15: workspace→fs_version); libs/sys (15: cloud_workspace→diag); libs/json (11: workspace→json); remote (10: workspace→file_remote); deps (10: package_naming→deps::detect) … | units (280), install (71), api (43), env (42), pipeline (27), lanes (24), misc/generator (23), compile (18) … |
| **deps** | 1811 (383) | deps deps::detect env_policy | workspace (5: deps→workspace); libs/sys (2: deps→diag); store (2: deps::detect→models); libs/read-only (1: deps→read_only); libs/semver (1: env_policy→semver) | units (69), install (31), env (16), pipeline (14), misc/generator (12), workspace (10), quality (7), sign (7) … |
| **env** | 14314 (2423) | node_env env_aspects env_host cargo python java tools toolchain core_envs core_templates version_sources env_get aspect_runtime scripts | libs/sys (102: env_aspects→progress); workspace (42: env_aspects→workspace); store (36: env_aspects→models); units (30: java→units); install (20: env_aspects→install); test (19: core_envs→tests_result); deps (16: env_aspects→env_policy) … | units (176), workspace (106), apps (36), pipeline (35), quality (30), install (22), misc/generator (18), ui (14) … |
| **api** | 13845 (3407) | lang_overview api api_locate api_rust api_python api_java api_kotlin api_schema | store (72: api→models); workspace (43: api→workspace); libs/sys (22: api→progress); env (11: lang_overview→env_aspects); libs/program (5: api→program); units (4: lang_overview→previews); libs/highlight (2: lang_overview→highlight) … | impact (53), pipeline (19), units (11), ui (9), env (5) |
| **units** | 25428 (1128) | status fs_version import import_native reset checkout previews snap version_builder units add move_component export show diff deprecation remove env_cmd rename fork merge config_merge revert stash eject aspect_cmd eject_conf internalize artifacts clone bitmap_sync cat | store (339: export→models); workspace (280: snap→workspace); env (176: snap→env_aspects); libs/sys (91: export→progress); remote (81: export→remote); deps (69: fs_version→env_policy); libs/semver (30: remove→semver) … | lanes (118), sign (57), install (46), ui (34), env (30), ci-sync (22), pipeline (21), workspace (15) … |
| **lanes** | 3497 (31) | switch lane lanes lane_merge lane_diff | units (118: lane_merge→import); store (77: lane→heads); remote (27: lane→remote); workspace (24: lane_merge→workspace); libs/sys (18: lane_merge→progress); libs/hash (13: lane_merge→hash); libs/json (12: lane→json) … | sign (21), units (9), pipeline (4), install (3), ui (2), ci-sync (2), workspace (1), remote (1) |
| **install** | 27613 (3704) | deps_graph install install::registry package_script ui::runtime why audit deps_cmd update build_store | libs/sys (213: install→platform); libs/semver (131: install→semver); workspace (71: install→workspace); units (46: install→status); libs/npmrc (42: install::registry→install::npm_config); libs/hash (36: install→hash); deps (31: install→env_policy) … | pipeline (66), env (20), units (18), ui (13), sign (12), misc/generator (10), compile (9), cli-glue (7) … |
| **compile** | 3022 (437) | compile watch | workspace (18: compile→workspace); env (14: compile→core_envs); libs/sys (9: compile→platform); install (9: compile→install); units (8: compile→fs_version); deps (6: compile→deps::detect); store (6: compile→models) … | quality (15), pipeline (13), ui (11), env (7), test (6), install (6), units (2), apps (2) … |
| **graph** | 1468 (135) | comp_graph graph_image scope_graph dependents | units (15: comp_graph→import); store (14: comp_graph→models); remote (13: comp_graph→remote); workspace (2: comp_graph→workspace); libs/read-only (1: comp_graph→read_only); deps (1: comp_graph→env_policy); libs/hash (1: graph_image→hash) … | ui (2), impact (2) |
| **quality** | 2678 (198) | ws_config lint_native defender check_types | env (30: lint_native→java); libs/sys (16: defender→progress); compile (15: defender→compile); workspace (14: check_types→workspace); libs/hash (9: ws_config→hash); deps (7: ws_config→env_policy); libs/program (6: defender→program) … | pipeline (4), misc/generator (4), impact (2), env (2), sign (1), api (1) |
| **misc/generator** | 1212 (111) | generator generator_cache | workspace (23: generator→workspace); env (18: generator→core_templates); units (14: generator→rename); deps (12: generator→deps::detect); install (10: generator→ui::runtime); libs/sys (9: generator→progress); store (4: generator→models) … | install (1) |
| **impact** | 3630 (564) | impact consumers | api (53: impact→api); store (20: impact→heads); workspace (12: consumers→workspace); libs/sys (11: consumers→progress); units (9: impact→status); remote (7: impact→remote); env (6: impact→toolchain) … | ui (5), account (3), test (1), units (1), remote (1) |
| **test** | 2424 (533) | test_runner tests_result | env (11: test_runner→env_host); libs/sys (8: test_runner→platform); store (7: test_runner→models); compile (6: test_runner→compile); units (6: test_runner→fs_version); workspace (3: test_runner→workspace); install (2: test_runner→ui::runtime) … | pipeline (27), env (19), install (1), apps (1) |
| **account** | 442 (19) | account | workspace (11: account→workspace); remote (10: account→device); libs/sys (4: account→platform); impact (3: account→impact); libs/keychain (3: account→keychain); store (2: account→repo); libs/json (1: account→json) | ui (1) |
| **ui** | 6678 (601) | ui scope_server | store (42: ui→models); units (34: ui→diff); libs/sys (34: ui→progress); libs/console (31: ui→ui::console); libs/hash (14: ui→hash); env (14: ui→env_host); install (13: ui→ui::runtime) … | pipeline (5) |
| **pipeline** | 11147 (2063) | preview_build ci_format pack local_build build_pipeline build_output task_cache | libs/sys (95: build_pipeline→progress); install (66: build_pipeline→build_store); env (35: local_build→core_envs); workspace (27: local_build→workspace); test (27: local_build→test_runner); store (22: local_build→models); units (21: build_pipeline→status) … | sign (24), env (6), install (5), quality (4), cli-glue (3), test (1) |
| **sign** | 3622 (34) | sign from_scope merge_lane_scope | units (57: merge_lane_scope→import); store (37: sign→models); pipeline (24: sign→local_build); lanes (21: merge_lane_scope→lane_merge); libs/sys (15: merge_lane_scope→progress); install (12: sign→install); workspace (9: sign→workspace) … | remote (1), units (1) |
| **ci-sync** | 3168 (264) | lane_mirror ci_sync ci_event | units (22: ci_sync→checkout); store (19: ci_sync→models); workspace (8: ci_sync→workspace); remote (4: ci_sync→remote); libs/hash (2: lane_mirror→hash); libs/sys (2: ci_sync→diag); lanes (2: ci_sync→switch) | remote (1) |
| **apps** | 1525 (270) | apps run | env (36: run→python); workspace (11: apps→workspace); libs/sys (9: run→children); units (6: apps→units); store (5: apps→models); install (3: run→install); deps (2: apps→deps::detect) … | install (3), units (3) |
| **cli-glue** | 1439 (86) | diag::report globals importer_check doctor debug_load | libs/sys (19: diag::report→platform); remote (11: doctor→remote); store (10: debug_load→models); install (7: globals→install); workspace (7: doctor→workspace); units (5: debug_load→fs_version); pipeline (3: globals→task_cache) … | — |

## 4. Cycles

### 4.1 SCCs

| state | SCCs with more than one area |
|---|---|
| as-is (ripple and change_request removed) | **one SCC, 23 areas:** account api apps ci-sync compile deps env graph impact install lanes libs/npmrc libs/sys misc/generator pipeline quality remote sign store test ui units workspace |
| after the 69 `move` cuts of §4.3 | **one SCC, 14 areas:** api apps compile deps env graph impact install lanes misc/generator quality test units workspace |
| after the first item-moves PR (32 of the 69 moves done; 75 back-edge pairs left: 37 `move`, 38 `struct`) | **one SCC, 18 areas:** account api apps compile deps env graph impact install lanes misc/generator pipeline quality remote test ui units workspace |
| after S3, S6 and S7 as well (67 pairs left: 37 `move`, 30 `struct`) | the same 18-area SCC (the other clusters still close it) |
| after the 37 remaining `move` cuts | **one SCC, 13 areas:** api apps compile deps env graph impact install misc/generator quality test units workspace |
| after the `struct` cuts of §4.2 as well | none. The recommended order below has no back-edges left, by construction (`cuts.py --remaining` lists exactly the structural ones). |

Recommended order, bottom → top. The heuristic search (`order.py`) finds a close variant; it puts env below
workspace, but the back-edge weight is about the same either way, and workspace < env is the semantic choice.

`libs/* < store < remote < workspace < deps < env < api < units < lanes < install < compile < graph < quality <
misc/generator < impact < test < account < ui < pipeline < sign < ci-sync < apps < cli-glue`

### 4.2 Structural cuts: trait, hook, or moving a whole piece down

| # | edge (refs) | concrete items | how to break it |
|---|---|---|---|
| S1 | workspace → env (106): `workspace::manifest_version` → java 25, core_envs 15, python 7, toolchain 6, cargo 1; `workspace::manifest` → core_envs 14, java 10, toolchain 6, python 5; `workspace` (mod, files) → java 9, core_envs 6, toolchain 2 | java: `POM, Pom, parse_pom, read_pom, gradle_build_file, gradle_version, gradle_projects, gradle_includes, gradle_shared_version, pom_dependency_versions, root_tool, is_aggregator_root, is_module, root_module_name, root_build_file, package_name_of, main_file, bit_setting, contained_path, private_build_file`. python: `PYPROJECT, project_name, normalize_name, bit_settings, main_file, version_source, VersionSource, assigned_version_span`. cargo: `vendored_dirs`. toolchain: `Toolchain{,::of,::of_dir}, has_manifest, enabled_in_config, INIT_LANGUAGES, root_manifest`. core_envs: `CoreEnv, all, of, for_dir, normalize, env_id, is_env_component, implied_env_config, env_configured_elsewhere` | **Move the manifest-reading half down.** Put the POM/Gradle/pyproject/Cargo readers and the *identity* of core envs and toolchains (ids, detection, version normalising) into workspace (e.g. `workspace::langs::{java,python,cargo,toolchain,core_env_ids}`). env keeps install/compile/test/run and re-exports. A registry trait isn't a good fit, because every workspace load needs these readers, and workspace would otherwise depend on env being registered. |
| S2 | env → install (19): env_aspects 13, env_get 4, env_host 2 (+ `cargo → package_script::output_within` 1, a lib move) | `install::{BIT_RUNTIME, heal_runtime_links, link_missing_core_aspects, bit_runtime_version}`, `ui::runtime::{bit_core, installed_bit_core, bit_core_if_installed, CORE_ASPECTS_PENDING, registry_unreachable}` | **Trait in env, implemented by install.** `trait BitRuntime { bit_core(), installed_bit_core(), heal_links(), link_missing_core_aspects(), version() }`, provided at app assembly (harmony `provide`). `BIT_RUNTIME` is a constant and moves to env. `ui::runtime` can't go below env, because it uses install's registry, pnpm_lock and prune (39 refs). |
| S3 | env → test (19) | `core_envs → tests_result::{TestsResult, TestsFile, pytest_*, PytestReport, jvm_results, clear_surefire_reports, written_since}` (16), `core_envs → test_runner::exec` (3) | **Done: moved down.** tests_result is `crates/libs/tests-result` (`bitx-tests-result`): it only reads the reports and configs a tool wrote. `xml_attr` went with it; test_runner's CSI-only `strip_ansi` is `bitx_ansi::strip_csi` (not the same as `bitx_ansi::strip_ansi`, which strips OSC too). `exec` and its capture are the env module `tester_exec`; `run_captured` passes in the runner a captured tester uses (`build_output::output`), so env doesn't call pipeline. |
| S4 | units → install (13; `eject`/`move_component → recorded_package_name, add_to_policy`, `status → builds_itself` and `fs_version → registry::Store::open` are item moves, see §4.3) | snap → `deps_graph::{InstalledGraph::load, Manifest::from_version, graph_version}`, `install::registry::{Registries::load, Downloader::new}`, `install::{env_with_version, env_peers, link, bit_runtime_version, BIT_RUNTIME}`; add and clone → `install::link`; remove → `install::relink_installed_package` | **Trait in units, implemented by install.** `trait PackageLinker { link, relink_installed_package }` and `trait SnapDeps { installed_graph, manifest_from_version, env_with_version, env_peers, runtime_version }`. The units capability gets the install capability's impl, as in `Ripple<A: Capability>`. The other route, install calling `status` through a trait, is heavier: `install → status` is 26 refs (`StatusReport`, `ComponentStatus`, `status_for_install`). |
| S5 | units → apps (3), install → apps (3) | `snap → apps::{App, list, legacy_registers}`, `install → apps::legacy_apps` ×3 | **Move discovery down.** apps.rs (1,002 lines, static detection of app files) only needs workspace, `units::{APP, SERVICE, detect_kind}`, core_envs, fs_version and core_aspects. Move it into units (`units::apps`), so the apps crate is run.rs plus the capability. Alternative: units defines an app-type slot that apps registers. |
| S6 | env → api (5) | `core_envs → api::ApiItem`, `api_rust::crate_api`, `api_python::project_api`, `api_java::module_api`, `api_kotlin::module_api` | **Done, without a slot.** The only callers of `CoreEnv::api` were in api and pipeline (`package_api_in`, `local_build::core_schema`), both above api. So the method left the trait: api has the readers' table, `api::core_reader(Toolchain) -> fn(dir, main_file, problems) -> Vec<ApiItem>`, and the callers look up the env's toolchain. env keeps `reads_api_of` and `api_in_status`; `ApiItem` stays in api. Nothing to register, so no entry point (the CLI, capabilities, tests) can miss one. An env outside bitx with its own reader (docs/env-api.md's `api` export) would then need a slot and `ApiItem` in a lib. |
| S7 | api → units (2) | `api.rs → status::status` ×2 | **Done: moved up.** `changed_components`, `changed_components_with_pass` and `dependent_changes` are in impact now (callers: bit-cli's ci and remote commands, `impact::impact`). `dependent_changes` picks the dependents from status and hands them to `api::compare_dependents`, which compares them. (`lang_overview → previews::{README_DOCS, without_title}` is an item move.) |
| S8 | workspace → units (3) | `workspace::manifest → snap::{main_file_matches_version, released_files_match}`, `workspace → snap::settle_in` | **Move down.** These compare released files with the working tree. Move them into `workspace::manifest`; snap keeps calling them. |
| S9 | install → misc/generator (1) | `install → generator::configured_envs` | Move `configured_envs` (reads `generator.envs` from workspace.jsonc) into workspace. |

In `import → install → compile → import`, every edge is an item move:
- `import → snap::WORKSPACE_ROOT_ASPECT` goes to workspace (aspect-id constants).
- `import → install::range` goes to libs/semver.
- `install → compile::{find_package_version, resolve_package}` go to env (package resolution for an env). They are
  also used by scripts, aspect_runtime, test_runner and ws_config. (Done: `node_resolve`, along with
  `WORKSPACE_ROOT_ASPECT` → `deps::core_aspects`, so this cycle is gone.)
- `compile → install::{link, recorded_package_name, env_with_version, roots::refresh_dists}` is then a normal
  downward edge (compile > install).
- `install → import::{fetch_objects_into, repair_orphaned_version_overlaps}` is downward too (install > units), and
  `fetch_objects_into` should go to remote anyway.

### 4.3 Item moves (the `move` rows below), grouped by destination

**Done** (harmony-2/split-helpers, and the base PR for libs/ansi):
- **libs/time:** `lane::now_ms` (12 caller modules) and `local_build::now` (core_envs) → `bitx_time::{now_ms, now}`.
- **libs/ansi:** `test_runner::strip_ansi`, `ui/next.rs::strip_ansi`, `ripple::strip_ansi`.
- **libs/program:** `remote::CLIENT_VERSION` → `program::CLIENT_VERSION`.
- **libs/sys:**
  - `remote::GlobalConfig`, the token helpers (`env_token`, `TokenSource`, `TOKEN_ENV`, `init_token_env`, ...) and
    `lane::Identity` → new `global_config`.
  - `remote::{CloudGate, bit_cloud_off, cloud_url_allowed, is_loopback, is_cloud_registry_url}` and
    `install::registry::BIT_REGISTRY` → new `cloud_gate`.
  - `install::npm_config::redact` → `diag::redact` (net uses it).
  - `diag → cloud_workspace::finish` inverted: `diag::on_end(f)`, registered by `cloud_workspace::begin`.
- **libs/npmrc:** `install::registry::{npm_registry, NPM_REGISTRY, url_override}` → `install::npm_config`.
- **store** (`models`): `import::{has_orphans_that_are_versions, drop_orphans_that_are_versions, deleted_state,
  head_is_deleted, is_deleted}`, `export::{load_version_history, add_to_version_history}`,
  `merge_lane_scope::flattened_deps`, `snap::{env_of, env_of_extensions, CURRENT_VERSION_SCHEMA}`,
  `lane_merge::PendingUpdate`.
- **remote:** `impact::symphony` → `remote::symphony`; `sign::is_bare_scope` → `file_remote`;
  `package_naming::PackageHint` → `scope_create`; `ci_event::{azure_repo, AzureRepo}` → `git_context`.
- **workspace:**
  - `deps::core_aspects` gained `fs_version::{ENVS_ASPECT, DEV_FILES_ASPECT, DEP_RESOLVER_ASPECT}`,
    `snap::WORKSPACE_ROOT_ASPECT`, `add::WORKSPACE_ROOT_ENV` and `env_policy::{CORE_ENVS, EMPTY_ENV, is_core_env,
    BITX_ENVS_SCOPE, is_bitx_env}`; the `fs_version::is_core_aspect_id` wrapper is gone (callers use
    `core_aspects::is_core_aspect_id`).
  - `fs_version::{variant_aspect_config, variant_sets_env, variant_specificity}` → new `workspace::variants`.
  - `fs_version::OrderedPackageDep` → `workspace::manifest_deps`.
- **env:** `compile::{find_package_version, package_version, resolve_package, env_main_file}` → new `node_resolve`.

**Remaining** (37 pairs in §4.4; each needs more than moving an item, so it was left out of the first PR):
- **libs/sys:** `preview_build::copy_deref`, `build_output::{log, output}` (they carry build_output's sink statics
  with them). (`test_runner::exec` went to env's `tester_exec` with S3.)
- **libs/json:** `version_builder::js_falsy`.
- **store:** `export::staged` (pulls `staged_with`, the export planning); `deprecation::{matching, matching_any,
  filter_ids}` and `check_types::select` / `defender::select`: component selection by pattern, next to `pattern`.
- **remote:** `import::{fetch_objects_into, fetch_main_heads}`, `checkout::fetch_version` (14 and 12 caller modules
  across units, lanes, graph, env, sign and ci-sync; they drag import's write path, so they need splitting first);
  `file_remote → Workspace::{peek, scope_path_for}`.
- **workspace:**
  - `deps::detect::{component_package_name, configured_package_name, default_package_name,
    set_configured_package_names}` (split detect.rs: naming goes down, scanning stays)
  - `units::{APP, SERVICE, KindInfo, python_kind, java_kind, cargo_kind, detect_kind}`, `show::find_entry`
  - `workspace::manifest → install::pnpm_lock::{read_packages, enabled}`: the lockfile reader goes down (or into
    `crates/bit-pnpm`)
  - `workspace::init → lane::create`: invert, so init returns and the caller creates the lane
  - `watch::publish_event` (from export and install): a workspace-changed hook that watch registers
  - `install::{recorded_package_name, add_to_policy}` (eject, move_component), `package_script::builds_itself`
    (status); `install::registry::Store::open` (fs_version) goes to libs/npmrc or is passed in
- **env:** `compile::{component_envs, env_has_compiler}` (they sit on compile's target selection),
  `defender::{env_main, env_job_base}`, `import_native::{path_deps, join_relative, relative, register_members}`.
- **install:** `local_build::{stored_tarball, tarball_manifest}` go into `install::scope_registry`;
  `pack::WORKSPACE_LINK_ONLY`; `test_runner::script_path` goes into package_script.
- **quality:** `task_cache::{LintCache, lint_totals}` (defender's cache).
- **units:** `lane_merge::prefetch_for_compare` (used by merge).

### 4.4 All back-edges for the recommended order

`kind`: **move** = the listed items move to the lower crate (or a lib) — no design change; **struct** = needs a trait/hook (see §4).
Re-measured after S3, S6 and S7: their 8 rows are gone, and no row was added.

| lower → higher | module → module (refs) | items used | kind |
|---|---|---|---|
| remote → workspace | file_remote → workspace (2) | Workspace::peek, scope_path_for | move |
| workspace → deps | package_naming → deps::detect (4) | component_package_name, configured_package_name, default_package_name | move |
| workspace → deps | workspace → deps::detect (2) | configured_package_name, set_configured_package_names | move |
| workspace → deps | workspace::manifest → deps::detect (1) | default_package_name | move |
| workspace → env | workspace::manifest_version → java (25) | POM, gradle_build_file, parse_pom, Pom, gradle_version, is_aggregator_root, read_pom … | struct |
| workspace → env | workspace::manifest_version → core_envs (15) | normalize, of, all | struct |
| workspace → env | workspace::manifest → core_envs (14) | all, is_env_component, CoreEnv, for_dir, env_configured_elsewhere, implied_env_config, env_id | struct |
| workspace → env | workspace::manifest → java (10) | bit_setting, is_aggregator_root, root_module_name, root_build_file, is_module, package_name_of, main_file | struct |
| workspace → env | workspace → java (9) | POM, parse_pom, contained_path, gradle_projects, root_tool, private_build_file | struct |
| workspace → env | workspace::manifest_version → python (7) | PYPROJECT, project_name, version_source, VersionSource::File, assigned_version_span, VersionSource::Git | struct |
| workspace → env | workspace → core_envs (6) | is_env_component, implied_env_config, for_dir, env_configured_elsewhere | struct |
| workspace → env | workspace::manifest → toolchain (6) | enabled_in_config, Toolchain::Java, has_manifest, Toolchain::Cargo | struct |
| workspace → env | workspace::manifest_version → toolchain (6) | Toolchain::Java, Toolchain, Toolchain::of_dir | struct |
| workspace → env | workspace::manifest → python (5) | PYPROJECT, project_name, bit_settings, normalize_name, main_file | struct |
| workspace → env | workspace → toolchain (2) | INIT_LANGUAGES, root_manifest | struct |
| workspace → env | workspace::manifest_version → cargo (1) | vendored_dirs | struct |
| workspace → units | workspace → export (2) | staged | move |
| workspace → units | workspace::manifest → snap (2) | main_file_matches_version, released_files_match | struct |
| workspace → units | component_json → version_builder (2) | js_falsy | move |
| workspace → units | workspace → snap (1) | settle_in | struct |
| workspace → units | scope_set → deprecation (1) | matching_any | move |
| workspace → lanes | workspace → lane (1) | create | move |
| workspace → install | workspace::manifest → install (2) | pnpm_lock::read_packages, pnpm_lock::enabled | move |
| env → units | java → units (7) | SERVICE, APP | move |
| env → units | core_envs → units (4) | KindInfo, python_kind, java_kind, cargo_kind | move |
| env → units | cargo → import_native (3) | path_deps, join_relative, relative | move |
| env → units | core_templates → import_native (2) | register_members | move |
| env → units | version_sources → import (2) | fetch_objects_into | move |
| env → units | env_get → show (1) | find_entry | move |
| env → install | env_aspects → install (7) | BIT_RUNTIME, link_missing_core_aspects, heal_runtime_links | struct |
| env → install | env_aspects → ui::runtime (6) | installed_bit_core, CORE_ASPECTS_PENDING, bit_core, registry_unreachable | struct |
| env → install | env_get → install (3) | BIT_RUNTIME, heal_runtime_links | struct |
| env → install | cargo → package_script (2) | output_within | struct |
| env → install | env_host → install (1) | heal_runtime_links | struct |
| env → install | env_host → ui::runtime (1) | bit_core_if_installed | struct |
| env → install | env_get → ui::runtime (1) | bit_core | struct |
| env → compile | scripts → compile (1) | component_envs | move |
| env → quality | env_aspects → defender (2) | env_main, env_job_base | move |
| env → pipeline | java → build_output (2) | log | move |
| env → pipeline | python → build_output (1) | log | move |
| api → units | lang_overview → previews (2) | README_DOCS, without_title | move |
| api → install | api_python → package_script (1) | output_within | move |
| api → quality | api → check_types (1) | select | move |
| units → lanes | merge → lane_merge (1) | prefetch_for_compare | move |
| units → install | snap → install (5) | env_with_version, env_peers, BIT_RUNTIME, link, bit_runtime_version | struct |
| units → install | snap → deps_graph (3) | InstalledGraph::load, Manifest::from_version, graph_version | struct |
| units → install | snap → install::registry (2) | Registries::load, Downloader::new | struct |
| units → install | eject → install (2) | recorded_package_name, add_to_policy | move |
| units → install | status → package_script (1) | builds_itself | move |
| units → install | fs_version → install::registry (1) | Store::open | move |
| units → install | add → install (1) | link | struct |
| units → install | move_component → install (1) | recorded_package_name | move |
| units → install | remove → install (1) | relink_installed_package | struct |
| units → install | clone → install (1) | link | struct |
| units → compile | status → compile (1) | env_has_compiler | move |
| units → compile | export → watch (1) | publish_event | move |
| units → apps | snap → apps (3) | App, list, legacy_registers | struct |
| lanes → install | switch → install (1) | swap_lock_for_lane | move |
| install → compile | install → watch (1) | publish_event | move |
| install → misc/generator | install → generator (1) | configured_envs | struct |
| install → test | package_script → test_runner (1) | script_path | move |
| install → pipeline | install → local_build (3) | stored_tarball, tarball_manifest | move |
| install → pipeline | install → pack (1) | WORKSPACE_LINK_ONLY | move |
| install → pipeline | build_store → preview_build (1) | copy_deref | move |
| install → apps | install → apps (3) | legacy_apps | struct |
| quality → pipeline | defender → task_cache (4) | lint_totals, LintCache::new, LintCache | move |
| test → pipeline | test_runner → build_output (1) | output | move |

Test-only back-edges (only in `#[cfg(test)]` code, so they would only create dev-dependency cycles): none

## 5. Split order

Rules the data gives:
- An area can leave bit-core only when nothing still in bit-core references it. Otherwise bit-core would depend on
  the new crate, and the new crate depends on bit-core.
- Libs go the other way: bit-core depends on them, so they can be extracted at any time, in parallel.
- Keep `pub use bitx_<lib> as <module>;` shims in bit-core's lib.rs while moving. Callers' `crate::hash::…` then keep
  compiling, and a lib PR doesn't touch caller files.

What blocks each area (`peel.py --all`). "Callers" means callers still in bit-core at that point:

| step | area | callers to cut first (refs) | notes |
|---|---|---|---|
| 0a | libs (parallel): ansi, time (in progress), hash, json, semver (+`install::range`), pep440, program, error, highlight, keychain, console (`ui::console`), read-only, npmrc (`install::npm_config`) | none | Pure. (npmrc's ref back into registry is gone: `npm_registry` moved into `npm_config`.) |
| 0b | libs/sys (platform, net, progress, children, diag, global_config, cloud_gate) | none (done: `GlobalConfig`, `CloudGate`, `CLIENT_VERSION` out of remote; `diag::on_end` hook; `diag::redact`) | About 4,500 lines. `diag::report` stays behind (cli-glue). |
| 0c | **one shared "item moves" PR** (§4.3) | — | These edits touch caller files in many areas (`now_ms` has 12 caller modules, `fetch_objects_into` 14, `fetch_main_heads` 12, `symphony` 4). Doing them once, before fanning out, avoids conflicts between parallel area PRs. First PR done (32 of 69 pairs); the rest of §4.3 "Remaining" can go with the area that owns each item. |
| 1 | cli-glue → bit-cli | none | doctor, debug_load, importer_check, globals, `diag::report`. |
| 1 | ci-sync | none (`azure_repo` moved into git_context) | |
| 1 | sign | none (`is_bare_scope` and `flattened_deps` moved down) | |
| 1 | apps | **struct S5:** `snap → apps::{App, list, legacy_registers}` (3), `install → apps::legacy_apps` (3) | Not a leaf. Move apps.rs discovery into units first; then run.rs plus the capability leave. |
| 1 | account | `ui → account::me` (1) | account's calls to symphony now go to `remote::symphony`. |
| 2 | pipeline | sign (24, gone after step 1); `java/python → build_output::log` (3); `install → local_build::{stored_tarball, tarball_manifest}` (3); `defender → task_cache` (4); `test_runner → build_output::output` (1); `install → pack` (1); `build_store → preview_build::copy_deref` (1) | All item moves. |
| 3 | ui | pipeline (5: `ui::artifacts::SchemaExtractor`, `ui::preview::SCRIPT`), gone after step 2 | ui is not in the target list; proposed as its own crate (http capability). |
| 4 | test | `package_script → test_runner::script_path` (1) (**S3** done) | |
| 4 | impact | test, ui, account (above); `symphony` is in remote now | |
| 4 | misc/generator | **S9:** `install → generator::configured_envs` (1) | |
| 5 | quality | `env_aspects → defender::{env_main, env_job_base}` (2), `api → check_types::select` (1) | |
| 5 | graph | none from below | Callers are only ui and impact. |
| 6 | compile | `scripts → compile::component_envs` (1), `status → env_has_compiler` (1), `export`/`install → watch::publish_event` (2) | All move to env, or become a workspace hook. |
| 7 | install | **struct S2** (env → Bit runtime, 19) and **S4** (units → linker and snap deps, 13), plus item moves (switch, remote, workspace::manifest pnpm_lock, eject, move_component, status, fs_version, api_python, cargo) | The biggest crate (27.6k lines), the main blocker, and the most work. |
| 8 | lanes | `workspace::init → lane::create`, `merge → prefetch_for_compare` (`now_ms`, `Identity` and `PendingUpdate` are done) | All moves. |
| 9 | units | ~22 small moves from env, workspace, remote, store, api (§4.3) and **S8** (**S7** done) | |
| 10 | api | none from below (**S6** done) | |
| 11 | env | **S1** (workspace → language manifests, 106) | Do S1 early, since it's independent: it only edits workspace/ and java/python/cargo/toolchain/core_envs. |
| 12 | deps, workspace, remote, store | only the item moves already done in 0c | Then delete bit-core. |

How this differs from the requested order:
- ripple, change-requests, account, sign, ci-sync and cli-glue are true leaves after one-line moves.
- **apps** is not a leaf (S5).
- **pipeline, ui, test, quality, compile, install** must leave before units and lanes.
- **units and lanes** are middle layers, not foundation. The foundation is store < remote < workspace < deps < env
  (after S1).

Working in parallel: area PRs touch disjoint module files, so once step 0c is in, these groups don't share files:
- `{cli-glue, ci-sync, sign, account}`
- `{pipeline}` and, in parallel, the S1 language-manifest move (workspace/, java, python, cargo, toolchain, core_envs)
- `{test (S3), misc/generator (S9), quality}`
- S2 and S4 (both in install) should be one owner, or done in sequence.

lib.rs and the Cargo.toml files are the only shared files, and those conflicts are trivial.

## 6. Capabilities crate: what each capability wraps

`crates/capabilities/src` at the baseline. Path occurrences of `bit_core::<node>`; `cmds!` counts as program.

| capability file | lines | bit-core nodes used (path occurrences) | areas |
|---|---:|---|---|
| apps.rs | 96 | apps:4, run:3 | apps |
| build.rs | 1036 | test_runner:24, workspace:20, build_pipeline:15, defender:11, package_script:8, compile:7, core_envs:7, check_types:5, progress:4, local_build:3, sign:3, deprecation:2, pattern:2, workspace::manifest:2, models:1, remote:1 | test, workspace, pipeline, quality, install, compile, env, libs/sys, store, sign, units, remote |
| cloud.rs | 1053 | ripple:8, remote:6, rename:4, models:3, search:3, change_request:2, workspace:2, scope_update:2, scope_set:2, account:1, repo:1, fork:1, scope_create:1, package_naming:1, program:1, heads:1 | remote, ripple, workspace, store, units, change-requests, account, libs/program |
| deps.rs | 708 | deps_cmd:16, update:14, install:7, workspace:3, comp_graph:1, why:1, compile:1 | install, workspace, graph, compile |
| envs.rs | 171 | env_cmd:7, workspace:1, env_get:1 | units, workspace, env |
| http.rs | 90 | ui:1 | ui |
| impact.rs | 394 | impact:11, api:10, workspace:7, dependents:3, consumers:3, comp_graph:2, models:2, program:2, api_python:1 | impact, api, workspace, graph, store, libs/program |
| lib.rs | 62 | error:1 | libs/error |
| scope.rs | 357 | account:15, file_remote:4, workspace:3, remote:2, repo:1, platform:1, json:1 | account, remote, workspace, store, libs/sys, libs/json |
| units.rs | 601 | lanes:5, switch:5, workspace:3, status:3, lane:3, lane_merge:3, heads:2, diag:1, program:1, remote:1, repo:1, models:1 | lanes, store, workspace, units, libs/sys, libs/program, remote |
| units/components.rs | 1001 | merge:16, checkout:14, snap:11, remove:9, export:3, import:3, fork:3, rename:3, reset:3, workspace:2, eject:2, models:1, git_context:1 | units, workspace, store, remote |
| units/components/blame.rs | 191 | models:1, repo:1, workspace:1, import:1, diff:1 | store, units, workspace |
| units/components/reads.rs | 296 | diff:5, show:4, heads:4, models:3, workspace:2, install::range:2, semver:2, repo:1, hash:1, import:1, ripple:1 | units, store, libs/semver, workspace, libs/hash, ripple |

Movers per capability, so they can be split alongside it: `apps` → apps area only; `envs` → env (env_get) + units (env_cmd); `deps` → install (deps_cmd, update, why) + graph (comp_graph) + compile; `impact` → impact + api + graph (dependents, comp_graph); `build` → test + pipeline + quality + compile + env + sign; `cloud` → remote + ripple + change-requests + account + units (rename, fork); `scope` → account + remote; `units` / `units/*` → units + lanes; `http` → ui.

## Appendix: module table

`lines` = all lines of the module (incl. its subdirectory files); `test` = lines inside `#[cfg(test)]` items / test files; `callers` = how many other nodes reference it; `refs` = top outgoing references (count of `crate::` path occurrences / `use` leaves).

| node | area | lines | test | callers | top refs (prod code) |
|---|---|---:|---:|---:|---|
| account | account | 442 | 19 | 1 | workspace:11, device:6, remote:4, impact:3, keychain:3, platform:3, repo:2 … |
| api | api | 8541 | 1968 | 13 | models:57, workspace:37, progress:17, repo:12, workspace::manifest:6, program:5, api_rust:4 … |
| api_java | api | 837 | 125 | 2 | api:4, java:1 |
| api_kotlin | api | 672 | 109 | 1 | api_java:5, api:2, java:2 |
| api_locate | api | 198 | 34 | 0 | api:3 |
| api_python | api | 320 | 191 | 4 | platform:2, api:1, package_script:1 |
| api_rust | api | 915 | 132 | 2 | api:4 |
| api_schema | api | 1032 | 470 | 1 | api:4 |
| lang_overview | api | 1330 | 378 | 2 | models:3, highlight:2, env_aspects:2, previews:2 |
| apps | apps | 1002 | 99 | 3 | units:5, models:4, workspace:4, core_envs:2, workspace::manifest:2, deps::core_aspects:2, repo:1 … |
| run | apps | 523 | 171 | 0 | python:10, java:8, children:7, toolchain:6, tools:5, apps:2, compile:2 … |
| change_request | change-requests | 216 | 26 | 0 | hash:1 |
| ci_event | ci-sync | 452 | 142 | 1 |  |
| ci_sync | ci-sync | 2519 | 75 | 0 | checkout:10, workspace:8, models:8, import:8, remote:3, repo:3, switch:2 … |
| lane_mirror | ci-sync | 197 | 47 | 0 | heads:2, object:2, repo:2, hash:1, remote:1 |
| debug_load | cli-glue | 157 | 10 | 0 | fs_version:3, models:3, workspace:2, repo:1, component_json:1, show:1, status:1 … |
| diag::report | cli-glue | 443 | 49 | 0 | platform:6, diag:4, doctor:3, remote:2, progress:1, install::registry:1 … |
| doctor | cli-glue | 527 | 27 | 1 | remote:5, platform:4, models:2, repo:2, workspace:2, install::registry:1, install::npm_config:1 … |
| globals | cli-glue | 108 | 0 | 0 | install:5, platform:3, task_cache:2, remote:1, workspace:1, env_host:1 |
| importer_check | cli-glue | 204 | 0 | 0 | remote:3, models:1, object:1 |
| compile | compile | 2626 | 400 | 15 | workspace:14, core_envs:7, fs_version:6, env_host:5, platform:4, models:4, install:4 … |
| watch | compile | 396 | 37 | 3 | compile:4, workspace:2, platform:1, models:1, cloud_workspace:1, toolchain:1, env_host:1 |
| deps | deps | 1216 | 325 | 5 | workspace:3, read_only:1, diag:1 |
| deps::detect | deps | 189 | 11 | 37 | deps:5, models:1, workspace:1 |
| env_policy | deps | 406 | 47 | 22 | platform:1, workspace:1, semver:1, deps::detect:1, models:1 |
| aspect_runtime | env | 98 | 0 | 0 | compile:2, env_host:1, models:1, workspace:1, fs_version:1, deps::detect:1 |
| cargo | env | 1405 | 217 | 10 | core_envs:8, models:6, semver:4, import_native:3, progress:3, platform:2, workspace::manifest:2 … |
| core_envs | env | 1313 | 51 | 29 | python:48, java:38, tests_result:16, toolchain:12, cargo:12, workspace::manifest:6, workspace::manifest_version:5 … |
| core_templates | env | 363 | 33 | 2 | python:6, java:6, import_native:2, toolchain:1, workspace::manifest:1 |
| env_aspects | env | 2428 | 202 | 10 | progress:25, models:10, platform:8, workspace:8, env_policy:7, install:7, ui::runtime:6 … |
| env_get | env | 67 | 0 | 0 | install:3, env_host:2, progress:2, workspace:1, show:1, version_sources:1, ui::runtime:1 … |
| env_host | env | 417 | 0 | 23 | children:9, diag:6, progress:3, workspace:2, platform:2, install:1, ui::runtime:1 |
| java | env | 4032 | 809 | 16 | units:7, platform:7, children:6, progress:4, toolchain:3, tools:3, core_envs:2 … |
| node_env | env | 717 | 452 | 5 | remote:2, platform:2, net:1 |
| python | env | 2031 | 419 | 11 | tools:4, core_envs:3, toolchain:2, platform:2, program:1, semver:1, hash:1 … |
| scripts | env | 127 | 14 | 0 | compile:4, program:1, env_host:1, models:1, workspace:1, env_policy:1, deps::detect:1 … |
| toolchain | env | 522 | 0 | 23 | core_envs:15, workspace:4, cargo:2, python:2, java:2, models:1 |
| tools | env | 125 | 12 | 7 | platform:3 |
| version_sources | env | 669 | 214 | 3 | workspace:6, progress:6, models:3, hash:3, remote:2, import:2, repo:1 … |
| comp_graph | graph | 363 | 0 | 4 | remote:10, models:4, import:4, checkout:2, status:2, repo:1, workspace:1 … |
| dependents | graph | 241 | 33 | 0 | models:3, comp_graph:2, status:2, repo:1, semver:1, workspace:1, show:1 |
| graph_image | graph | 698 | 102 | 0 | hash:1, models:1 |
| scope_graph | graph | 166 | 0 | 0 | models:3, remote:3, import:3, repo:1, comp_graph:1 |
| consumers | impact | 2682 | 516 | 2 | api:18, workspace:4, models:4, progress:4, install::registry:3, workspace::manifest:2, deps::detect:2 … |
| impact | impact | 948 | 48 | 5 | api:34, status:7, heads:6, remote:5, models:4, repo:4, semver:4 … |
| audit | install | 107 | 0 | 0 | install:4, progress:2, program:1, workspace:1 |
| build_store | install | 738 | 215 | 2 | platform:16, progress:2, hash:2, preview_build:1 |
| deps_cmd | install | 692 | 0 | 1 | workspace:14, models:7, deprecation:3, deps::detect:3, status:3, install::range:3, units:3 … |
| deps_graph | install | 1529 | 59 | 1 | install:27, progress:5, install::npm_config:3, platform:2, install::registry:2, models:1, hash:1 … |
| install | install | 19196 | 2225 | 32 | semver:66, install::range:58, platform:57, progress:56, install::registry:35, hash:28, status:26 … |
| install::registry | install | 2641 | 704 | 13 | install::npm_config:33, install:15, remote:5, progress:4, diag:2, platform:2, hash:2 … |
| package_script | install | 333 | 62 | 7 | children:6, diag:3, workspace:2, platform:2, test_runner:1, progress:1 |
| ui::runtime | install | 1833 | 414 | 13 | progress:25, install:21, install::registry:18, platform:12, ui::console:5, remote:4, workspace:4 … |
| update | install | 445 | 25 | 0 | workspace:3, progress:3, install::registry:2, install:2, fs_version:1, install::range:1, models:1 … |
| why | install | 99 | 0 | 0 | install:3, program:1, workspace:1 |
| lane | lanes | 1098 | 31 | 15 | checkout:16, remote:11, json:10, import:8, heads:7, lane_merge:5, hash:4 … |
| lane_diff | lanes | 276 | 0 | 0 | heads:7, models:6, remote:6, diff:3, lane:3, import:2, lane_merge:2 … |
| lane_merge | lanes | 1491 | 0 | 5 | import:24, checkout:21, workspace:10, remote:8, hash:8, progress:8, heads:7 … |
| lanes | lanes | 255 | 0 | 2 | heads:7, error:3, repo:3, models:2, program:1, workspace:1, remote:1 … |
| switch | lanes | 377 | 0 | 1 | checkout:18, models:5, progress:5, heads:3, repo:3, workspace:3, import:3 … |
| ui::console | libs/console | 218 | 0 | 6 |  |
| error | libs/error | 95 | 24 | 14 |  |
| hash | libs/hash | 13 | 0 | 49 |  |
| highlight | libs/highlight | 418 | 89 | 1 |  |
| collate | libs/json | 44 | 9 | 1 |  |
| json | libs/json | 24 | 0 | 23 |  |
| keychain | libs/keychain | 121 | 0 | 3 |  |
| install::npm_config | libs/npmrc | 879 | 213 | 9 | platform:5, install::registry:1, diag:1 |
| pep440 | libs/pep440 | 200 | 73 | 2 |  |
| program | libs/program | 200 | 53 | 49 |  |
| read_only | libs/read-only | 57 | 0 | 5 |  |
| install::range | libs/semver | 397 | 53 | 15 | semver:1 |
| semver | libs/semver | 202 | 39 | 31 |  |
| children | libs/sys | 476 | 25 | 7 | diag:4 |
| diag | libs/sys | 2003 | 337 | 28 | progress:7, remote:3, cloud_workspace:1 |
| net | libs/sys | 659 | 164 | 5 | diag:3, progress:2, remote:2, install::npm_config:1, platform:1 |
| platform | libs/sys | 530 | 93 | 58 | net:2, remote:1 |
| progress | libs/sys | 396 | 59 | 54 | diag:3, platform:1 |
| generator | misc/generator | 919 | 18 | 1 | workspace:13, deps::detect:8, ui::runtime:8, core_templates:8, progress:6, toolchain:5, rename:5 … |
| generator_cache | misc/generator | 293 | 93 | 1 | hash:4, platform:3, workspace:2, install:1 |
| build_output | pipeline | 341 | 0 | 6 | ci_format:5, diag:3, build_pipeline:2 |
| build_pipeline | pipeline | 3540 | 818 | 6 | progress:22, build_store:18, platform:16, install::registry:14, ci_format:10, install:9, workspace:7 … |
| ci_format | pipeline | 1560 | 188 | 2 | local_build:11, workspace:4, platform:2, models:2, build_pipeline:2, hash:1 |
| local_build | pipeline | 3191 | 374 | 6 | build_output:25, build_pipeline:19, progress:18, test_runner:18, api_schema:11, models:10, workspace:10 … |
| pack | pipeline | 92 | 0 | 2 | program:1, workspace:1, show:1, models:1, rename:1 |
| preview_build | pipeline | 285 | 17 | 3 | previews:5, models:3, workspace:3, platform:2, env_host:2, repo:1, defender:1 … |
| task_cache | pipeline | 2138 | 666 | 4 | progress:20, hash:12, build_pipeline:4, platform:2, workspace:1, remote:1, status:1 … |
| check_types | quality | 615 | 61 | 1 | workspace:6, ws_config:6, progress:5, defender:2, env_host:2, tools:2, hash:2 … |
| defender | quality | 710 | 61 | 9 | compile:8, progress:5, program:4, workspace:4, task_cache:4, env_policy:2, deps::detect:2 … |
| lint_native | quality | 420 | 46 | 1 | java:13, tools:4, core_envs:3, defender:1, models:1, toolchain:1, workspace:1 … |
| ws_config | quality | 933 | 30 | 1 | hash:7, compile:6, workspace:3, platform:2, env_policy:2, program:2, install:2 … |
| device | remote | 207 | 29 | 3 | keychain:8, remote:1, platform:1 |
| file_remote | remote | 461 | 0 | 6 | heads:6, models:4, platform:3, json:3, hash:2, object:2, remote:2 … |
| git_context | remote | 588 | 310 | 2 | ci_event:1 |
| remote | remote | 2525 | 390 | 60 | progress:25, platform:20, object:11, file_remote:9, hash:5, scope_update:5, models:5 … |
| scope_create | remote | 293 | 109 | 1 | remote:4, package_naming:2, models:1, program:1, progress:1 |
| scope_update | remote | 222 | 96 | 1 | remote:3, models:1 |
| search | remote | 69 | 23 | 0 | remote:2, impact:1 |
| ripple | ripple | 2055 | 572 | 10 | platform:4, remote:2, progress:2, device:2, program:1, workspace:1 |
| from_scope | sign | 1065 | 0 | 1 | sign:12, snap:9, local_build:7, lane:6, models:5, import:5, progress:4 … |
| merge_lane_scope | sign | 1705 | 34 | 1 | from_scope:16, import:13, lane_merge:7, heads:5, progress:5, lane:5, models:4 … |
| sign | sign | 852 | 0 | 3 | local_build:13, install:10, import:9, models:6, workspace:4, progress:4, java:3 … |
| cascade | store | 64 | 0 | 5 | repo:1 |
| heads | store | 383 | 0 | 30 | models:3, program:1, hash:1, repo:1 |
| models | store | 499 | 92 | 94 | hash:2, object:2, repo:1, semver:1, pattern:1 |
| object | store | 160 | 0 | 24 | import:2, json:2, hash:1, version_validator:1 |
| pattern | store | 265 | 75 | 12 | error:2, models:1 |
| repo | store | 410 | 0 | 71 | object:2, hash:1, read_only:1, diag:1 |
| unmerged | store | 121 | 0 | 4 | repo:2, program:1, models:1, json:1 |
| verify | store | 104 | 0 | 2 | object:3, hash:1, repo:1, json:1 |
| version_validator | store | 1547 | 552 | 3 | semver:2, install::range:1 |
| test_runner | test | 916 | 61 | 6 | platform:6, compile:6, models:5, fs_version:5, env_host:5, workspace:3, core_envs:2 … |
| tests_result | test | 1508 | 472 | 2 | test_runner:5 |
| scope_server | ui | 707 | 30 | 0 | ui:10, file_remote:5, export:4, hash:3, program:2, progress:2, platform:1 … |
| ui | ui | 5971 | 571 | 4 | ui::console:31, models:25, progress:14, hash:11, env_host:10, diff:10, repo:9 … |
| add | units | 284 | 27 | 2 | workspace:7, program:1, platform:1, models:1, fs_version:1, core_envs:1, repo:1 … |
| artifacts | units | 110 | 0 | 0 | models:4, import:2, repo:1, workspace:1, remote:1, deprecation:1 |
| aspect_cmd | units | 187 | 0 | 2 | workspace:4, component_json:3, fs_version:3, models:3, deprecation:3, remote:3, import:2 … |
| bitmap_sync | units | 167 | 0 | 0 | workspace:4, import:4, hash:3, models:2, object:1, remote:1, repo:1 … |
| cat | units | 116 | 0 | 0 | models:4, workspace:3, show:2, fs_version:1, repo:1, checkout:1 |
| checkout | units | 1491 | 40 | 17 | import:24, workspace:20, heads:7, config_merge:7, models:6, error:4, progress:4 … |
| clone | units | 600 | 45 | 0 | import:8, models:5, workspace:5, remote:3, file_remote:3, platform:2, program:1 … |
| config_merge | units | 1140 | 60 | 8 | workspace:4, models:3, install::range:2, merge:2, json:2, progress:2, semver:1 |
| deprecation | units | 262 | 0 | 16 | pattern:6, models:4, show:3, status:3, workspace:2, repo:1, install::range:1 … |
| diff | units | 416 | 0 | 2 | workspace:6, models:4, remote:3, program:1, fs_version:1, repo:1, status:1 … |
| eject | units | 95 | 0 | 0 | models:3, workspace:3, install:2, repo:1, deprecation:1, status:1, deps::detect:1 … |
| eject_conf | units | 103 | 0 | 1 | fs_version:3, component_json:2, models:2, workspace:2, repo:1, deprecation:1, aspect_cmd:1 |
| env_cmd | units | 507 | 35 | 0 | workspace:14, core_envs:6, component_json:5, remote:5, env_policy:5, workspace::manifest:3, deprecation:3 … |
| export | units | 2070 | 54 | 12 | remote:27, progress:23, models:21, heads:8, json:5, workspace:4, snap:4 … |
| fork | units | 347 | 0 | 1 | rename:8, workspace:7, models:4, import:4, remote:3, pattern:3, fs_version:2 … |
| fs_version | units | 2853 | 124 | 32 | workspace:20, env_policy:19, toolchain:9, models:7, deps:6, core_envs:6, workspace::manifest:4 … |
| import | units | 2929 | 200 | 33 | progress:17, workspace:14, heads:13, models:11, repo:10, hash:10, object:9 … |
| import_native | units | 795 | 51 | 3 | java:9, toolchain:6, core_envs:6, cargo:6, workspace:4, import:3, models:3 … |
| internalize | units | 59 | 0 | 1 | models:4, workspace:2, repo:1, deprecation:1 |
| merge | units | 717 | 0 | 4 | checkout:9, workspace:7, config_merge:7, heads:6, models:5, program:4, remote:4 … |
| move_component | units | 134 | 0 | 0 | platform:2, models:2, program:1, workspace:1, repo:1, install:1, deps::detect:1 |
| previews | units | 150 | 45 | 4 | fs_version:2, workspace:1 |
| remove | units | 731 | 0 | 1 | heads:12, workspace:12, models:9, import:9, semver:5, deps::detect:4, repo:3 … |
| rename | units | 570 | 10 | 3 | workspace:7, models:5, error:4, fs_version:3, show:3, export:2, status:2 … |
| reset | units | 368 | 0 | 0 | models:9, workspace:9, export:4, repo:3, heads:2, object:2, program:1 … |
| revert | units | 46 | 0 | 0 | checkout:5, models:1, repo:1, workspace:1, remote:1, deprecation:1 |
| show | units | 546 | 0 | 16 | workspace:10, fs_version:6, models:5, error:2, heads:2, checkout:2, snap:2 … |
| snap | units | 4162 | 173 | 14 | env_aspects:44, workspace:27, fs_version:24, progress:21, import:14, core_envs:14, models:10 … |
| stash | units | 256 | 0 | 0 | checkout:5, workspace:5, models:3, remove:3, object:2, remote:2, lane:2 … |
| status | units | 1573 | 0 | 31 | workspace:21, models:12, heads:10, fs_version:7, api:7, deps::detect:7, toolchain:6 … |
| units | units | 519 | 123 | 5 | java:5, package_naming:3, api:3, status:2, workspace:2, workspace::manifest:2, core_envs:2 … |
| version_builder | units | 1125 | 141 | 5 | fs_version:12, core_envs:11, previews:10, deps::detect:5, workspace:4, env_policy:4, models:3 … |
| agents | workspace | 671 | 228 | 1 | platform:1, json:1 |
| cloud_workspace | workspace | 254 | 39 | 2 | diag:7, workspace:3, remote:3, progress:1, workspace::manifest:1, net:1, platform:1 … |
| component_json | workspace | 203 | 0 | 9 | version_builder:2, workspace:1 |
| deps::core_aspects | workspace | 262 | 12 | 7 |  |
| package_naming | workspace | 318 | 100 | 7 | deps::detect:4, workspace:2, install::npm_config:2, models:1, workspace::manifest:1 |
| scope_set | workspace | 54 | 0 | 1 | workspace:3, models:2, deprecation:1 |
| workspace | workspace | 4057 | 679 | 97 | workspace::manifest:18, models:11, repo:9, java:9, json:8, core_envs:6, heads:4 … |
| workspace::manifest | workspace | 2366 | 424 | 21 | workspace:32, core_envs:14, models:11, java:10, toolchain:6, python:5, repo:5 … |
| workspace::manifest_version | workspace | 1116 | 173 | 6 | java:25, core_envs:15, python:7, toolchain:6, workspace:2, semver:2, pep440:2 … |
