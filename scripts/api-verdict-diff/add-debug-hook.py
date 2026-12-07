#!/usr/bin/env python3
"""Adds bitx's `BITX_DEBUG_API_LOG` verdict records to a source tree that predates them (the base build of
scripts/api-verdict-diff.sh). Print-only: nothing a verdict depends on changes. A tree that has them is left as is.

usage: add-debug-hook.py <bitx source root>
"""
import sys, pathlib

root = pathlib.Path(sys.argv[1])
api = root / "crates/bit-core/src/api.rs"
impact = root / "crates/bit-core/src/impact.rs"
s = api.read_text()
if "BITX_DEBUG_API_LOG" in s:
    print("already has the debug records")
    sys.exit(0)

HOOK = '''
/// A record of the verdicts a command reached, for comparing two builds' (`scripts/api-verdict-diff.sh`): with
/// `BITX_DEBUG_API_LOG` set to a directory, one JSON file per record - the hook, the e2e case (`BITX_E2E_CASE`), the
/// command's arguments and `data`. Nothing when it isn't set: no user-facing behavior.
#[doc(hidden)]
pub fn debug_record<T: Serialize>(hook: &str, data: &T) {
    let Some(dir) = std::env::var_os("BITX_DEBUG_API_LOG").map(PathBuf::from) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let record = serde_json::json!({ "hook": hook, "case": std::env::var("BITX_E2E_CASE").unwrap_or_default(), "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(), "args": std::env::args().skip(1).collect::<Vec<_>>(), "t": t.to_string(), "data": data });
    let _ = std::fs::write(dir.join(format!("{t:024}-{}-{hook}.json", std::process::id())), serde_json::to_vec(&record).unwrap_or_default());
}
'''

def sub(text, old, new, what):
    if text.count(old) != 1:
        sys.exit(f"anchor for {what} found {text.count(old)} times")
    return text.replace(old, new)

# workspace_changes: syntax's verdicts (after the soften passes)
s = sub(s, "    out.sort_by(|a, b| a.0.cmp(&b.0));\n    Ok(out)\n}\n", "    out.sort_by(|a, b| a.0.cmp(&b.0));\n    debug_record(\"syntax\", &out.iter().map(|(id, c)| (id.to_string(), c)).collect::<Vec<_>>());\n    Ok(out)\n}\n" + HOOK, "workspace_changes")
# refine_with_typescript: TypeScript's
s = sub(s, "pub fn refine_with_typescript(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {\n    refine(ws, changes, true, &mut |_, _| {})\n}",
        "pub fn refine_with_typescript(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {\n    let pass = refine(ws, changes, true, &mut |_, _| {});\n    debug_record(\"typescript\", &(changes.iter().map(|(id, c)| (id.to_string(), c)).collect::<Vec<_>>(), &pass));\n    pass\n}", "refine_with_typescript")
# dependent_changes: the dependents'
s = sub(s, "    crate::progress::log(\"api types: dependents compared\");\n    (list.into_iter().filter_map(|(id, c)| c.filter(|c| !c.is_empty()).map(|c| (id, c))).collect(), pass)\n",
        "    crate::progress::log(\"api types: dependents compared\");\n    debug_record(\"dependents\", &(list.iter().map(|(id, c)| (id.to_string(), c)).collect::<Vec<_>>(), &pass));\n    (list.into_iter().filter_map(|(id, c)| c.filter(|c| !c.is_empty()).map(|c| (id, c))).collect(), pass)\n", "dependent_changes")
api.write_text(s)
t = impact.read_text()
t = sub(t, "    let _ = std::fs::remove_dir_all(&tmp);\n    Ok(BaseApiChanges { seeds: seed_ids, api_changes, types })\n",
        "    let _ = std::fs::remove_dir_all(&tmp);\n    crate::api::debug_record(\"since\", &(&api_changes, &types));\n    Ok(BaseApiChanges { seeds: seed_ids, api_changes, types })\n", "api_changes_since")
impact.write_text(t)
print("debug records added")
