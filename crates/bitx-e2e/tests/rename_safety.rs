//! `bit rename` never overwrites: a file renamed after the component onto a file it already has, a target directory
//! inside another component or inside its own, all refused before anything changes - and `--dry-run` previews the
//! renamed files. `--preserve --path` moves the directory while keeping the file names.

use crate::common;

use common::*;

/// `card` (new, untagged), whose new name maps onto a file it already has: `card.tsx` → `tile.tsx`.
fn colliding() -> Helper {
    let h = Helper::new();
    h.write("card/index.ts", "export { Card } from './card';\nexport { tiles } from './tile';\n");
    h.write("card/card.tsx", "export const Card = () => null;\n");
    h.write("card/tile.tsx", "export const tiles = ['keep me'];\n");
    h.bit("add card");
    h
}

/// `key`'s directory moved from `from` to `to` (inside another component: `add` refuses nesting, a workspace can still
/// end up so), as .bitmap records it.
fn nest(h: &Helper, key: &str, from: &str, to: &str) {
    std::fs::rename(h.path(from), h.path(to)).unwrap();
    let mut map = h.bitmap();
    map[key]["rootDir"] = json!(to);
    let raw = h.read(".bitmap");
    h.write(".bitmap", &format!("{}{}", &raw[..raw.find('{').unwrap()], serde_json::to_string_pretty(&map).unwrap()));
}

fn unchanged(h: &Helper) {
    assert_eq!(h.read("card/tile.tsx"), "export const tiles = ['keep me'];\n");
    assert_eq!(h.read("card/card.tsx"), "export const Card = () => null;\n");
    assert!(h.read("card/index.ts").contains("Card"));
    let map = h.bitmap();
    assert!(map.get("card").is_some() && map.get("tile").is_none(), "{map}");
}

/// A file renamed after the new name onto one the component has: refused, naming the collision; nothing changed -
/// moved to the default directory or renamed in place (`--path` its own directory).
#[test]
fn rename_refuses_a_file_name_collision_and_changes_nothing() {
    for flags in ["", " --path card"] {
        let h = colliding();
        let out = h.fails(&format!("rename card tile{flags}"));
        assert!(out.contains("card.tsx → tile.tsx") && out.contains("--preserve"), "{flags}: {out}");
        unchanged(&h);
        assert!(!h.path("my-scope/tile").exists(), "{flags}");
    }
}

/// `--dry-run`: the files it would rename, the directory it would use - nothing written.
#[test]
fn rename_dry_run_previews_without_changing_anything() {
    let h = Helper::new();
    h.write("badge/index.ts", "export { Badge } from './badge';\n");
    h.write("badge/badge.tsx", "export const Badge = () => null;\n");
    h.bit("add badge");
    let out = h.bit("rename badge chip --dry-run");
    assert!(out.contains("badge.tsx → chip.tsx") && out.contains("my-scope/chip") && out.contains("dry run"), "{out}");
    assert!(h.path("badge/badge.tsx").is_file() && !h.path("my-scope/chip").exists());
    assert!(h.bitmap().get("badge").is_some());
    // a collision is reported by the dry run as well
    let h = colliding();
    let out = h.fails("rename card tile --dry-run");
    assert!(out.contains("card.tsx → tile.tsx"), "{out}");
    unchanged(&h);
}

/// `--path` inside another component's directory: refused, nothing changed.
#[test]
fn rename_refuses_a_path_inside_another_component() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.write("comp2/index.js", "module.exports = 2;\n");
    h.bit("add comp1 comp2");
    let out = h.fails("rename comp1 comp3 --path comp2/sub");
    assert!(out.contains("comp2"), "{out}");
    assert!(h.path("comp1/index.js").is_file() && !h.path("comp2/sub").exists());
    assert!(h.bitmap().get("comp1").is_some());
}

/// `--path` inside its own directory: refused (removing the old directory would take the new one with it).
#[test]
fn rename_refuses_a_path_inside_its_own_directory() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.fails("rename comp1 comp3 --path comp1/sub");
    assert_eq!(h.read("comp1/index.js"), "module.exports = 1;\n");
    assert!(!h.path("comp1/sub").exists());
    assert!(h.bitmap().get("comp1").is_some());
}

/// `--preserve --path`: the id and the directory change, the file names and identifiers don't.
#[test]
fn rename_preserve_with_path_moves_the_directory_keeping_file_names() {
    let h = colliding();
    let out = h.bit("rename card tile --preserve --path tile");
    assert!(out.contains("tile"), "{out}");
    assert_eq!(h.bitmap()["tile"]["rootDir"], "tile", "{}", h.bitmap());
    assert_eq!(h.read("tile/card.tsx"), "export const Card = () => null;\n");
    assert_eq!(h.read("tile/tile.tsx"), "export const tiles = ['keep me'];\n");
    assert!(!h.path("card").exists());
}

/// The component's own directory reached by another name: refused like the name itself - the old directory's removal
/// would delete the moved files. Another case (on a case-insensitive file system only), and a symlink.
#[test]
fn rename_refuses_its_own_directory_by_another_name() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    let mut paths = Vec::new();
    if h.path("COMP1").exists() {
        paths.push("Comp1/sub".to_string());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(h.path("comp1"), h.path("alias")).unwrap();
        paths.push("alias/sub".to_string());
    }
    for p in paths {
        let out = h.fails(&format!("rename comp1 comp3 --path {p}"));
        assert!(out.contains("own directory"), "{p}: {out}");
        assert_eq!(h.read("comp1/index.js"), "module.exports = 1;\n", "{p}");
        assert!(!h.path("comp1/sub").exists() && h.bitmap().get("comp1").is_some(), "{p}");
    }
}

/// The same for an exported component (its new component inside the original's directory, which is then deleted).
#[test]
fn rename_an_exported_component_refuses_its_own_directory_by_another_name() {
    let h = Helper::with_remote("remote-scope");
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    let mut paths = Vec::new();
    if h.path("COMP1").exists() {
        paths.push("Comp1/new".to_string());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(h.path("comp1"), h.path("alias")).unwrap();
        paths.push("alias/new".to_string());
    }
    for p in paths {
        h.fails(&format!("rename comp1 comp3 --path {p}"));
        assert_eq!(h.read("comp1/index.js"), "module.exports = 1;\n", "{p}");
        assert!(h.bitmap().get("comp3").is_none(), "{p}");
    }
}

/// A deleted component's directory (gone from disk) is free again.
#[test]
fn rename_into_a_deleted_components_directory() {
    let h = Helper::with_remote("remote-scope");
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.bit(&format!("add {c}"));
    }
    h.bit("tag");
    h.bit("export");
    h.bit("delete comp1 --silent");
    assert!(!h.path("comp1").exists(), "delete leaves comp1's directory");
    h.bit("rename comp2 comp3 --path comp1");
    assert_eq!(h.bitmap()["comp3"]["rootDir"], "comp1", "{}", h.bitmap());
    assert!(h.path("comp1/index.js").is_file());
}

/// `scope rename` of components one of which goes inside where another goes (`{scope}/{name}`: ui/button under ui):
/// renamed, as before.
#[test]
fn scope_rename_with_nested_destinations() {
    let h = Helper::new();
    h.write("uix/index.js", "module.exports = 'ui';\n");
    h.write("btn/index.js", "module.exports = 'button';\n");
    h.bit("add uix -i ui");
    h.bit("add btn -i ui/button");
    h.bit("scope rename my-scope other -x");
    let map = h.bitmap();
    assert_eq!(map["ui"]["rootDir"], "other/ui", "{map}");
    assert_eq!(map["ui/button"]["rootDir"], "other/ui/button", "{map}");
    assert_eq!(h.read("other/ui/index.js"), "module.exports = 'ui';\n");
    assert_eq!(h.read("other/ui/button/index.js"), "module.exports = 'button';\n");
    assert!(h.read("workspace.jsonc").contains("\"defaultScope\": \"other\""), "{}", h.read("workspace.jsonc"));

    // nested on disk too (ui/button inside ui): the emptied ui/ doesn't stay behind
    let h = Helper::new();
    h.write("ui/index.js", "module.exports = 'ui';\n");
    h.write("btn/index.js", "module.exports = 'button';\n");
    h.bit("add ui -i ui");
    h.bit("add btn -i ui/button");
    nest(&h, "ui/button", "btn", "ui/button");
    h.bit("scope rename my-scope other -x");
    let map = h.bitmap();
    assert_eq!(map["ui"]["rootDir"], "other/ui", "{map}");
    assert_eq!(map["ui/button"]["rootDir"], "other/ui/button", "{map}");
    assert_eq!(h.read("other/ui/button/index.js"), "module.exports = 'button';\n");
    assert!(!h.path("ui").exists(), "ui/ left behind");
}

/// A tracked component whose directory is missing from disk still owns it: a rename into it is refused (a checkout
/// would write the component back over the renamed one).
#[test]
fn rename_refuses_a_missing_but_tracked_components_directory() {
    let h = Helper::with_remote("remote-scope");
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.bit(&format!("add {c}"));
    }
    h.bit("tag");
    h.bit("export");
    std::fs::remove_dir_all(h.path("comp1")).unwrap();
    let before = h.read(".bitmap");
    let out = h.fails("rename comp2 comp3 --path comp1");
    assert!(out.contains("another component's directory (comp1)") && out.contains("nothing was changed"), "{out}");
    assert_eq!(h.read(".bitmap"), before);
    assert!(!h.path("comp1").exists() && h.path("comp2/index.js").is_file());
}

/// An exported component with another one nested in its directory: the rename removes only its own files, and the
/// directories they leave empty - never the nested component.
#[test]
fn rename_an_exported_component_with_a_nested_one_keeps_it_and_prunes_emptied_dirs() {
    let h = Helper::with_remote("remote-scope");
    h.write("p/index.js", "module.exports = require('./lib/x');\n");
    h.write("p/lib/x.js", "module.exports = 1;\n");
    h.write("pn/index.js", "module.exports = 2;\n");
    h.bit("add pn -i nested");
    h.bit("add p -i p");
    h.bit("tag");
    h.bit("export");
    nest(&h, "nested", "pn", "p/nested");
    h.bit("rename p q");
    assert_eq!(h.read("p/nested/index.js"), "module.exports = 2;\n");
    assert!(!h.path("p/index.js").exists() && !h.path("p/lib").exists(), "p/lib left behind");
    assert!(h.path(&format!("{}/lib/x.js", h.bitmap()["q"]["rootDir"].as_str().unwrap())).is_file(), "{}", h.bitmap());
}

/// `scope rename` where one destination isn't free: refused before any component is renamed.
#[test]
fn scope_rename_refuses_a_collision_before_renaming_any() {
    let h = Helper::new();
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.bit(&format!("add {c}"));
    }
    h.write("other/comp2/keep.txt", "keep me\n");
    let before = h.read(".bitmap");
    let ws_before = h.read("workspace.jsonc");
    let out = h.fails("scope rename my-scope other -x");
    assert!(out.contains("other/comp2") && out.contains("nothing was changed"), "{out}");
    assert_eq!(h.read(".bitmap"), before);
    assert_eq!(h.read("workspace.jsonc"), ws_before);
    assert_eq!(h.read("other/comp2/keep.txt"), "keep me\n");
    assert!(h.path("comp1/index.js").is_file() && !h.path("other/comp1").exists());
}

/// `--dry-run` lists the untracked files a move removes with the old directory.
#[test]
fn rename_dry_run_lists_untracked_files_removed_with_the_old_directory() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.write(".bitignore", "comp1/local.env\n");
    h.write("comp1/local.env", "SECRET=1\n");
    let out = h.bit("rename comp1 comp2 --dry-run");
    assert!(out.contains("local.env") && out.contains("removed with the old directory"), "{out}");
    assert!(h.path("comp1/local.env").is_file());
}

/// `--preserve` alone keeps the directory (legacy: nothing but the id changes).
#[test]
fn rename_preserve_keeps_the_directory() {
    let h = colliding();
    h.bit("rename card tile --preserve");
    assert_eq!(h.bitmap()["tile"]["rootDir"], "card", "{}", h.bitmap());
    assert_eq!(h.read("card/tile.tsx"), "export const tiles = ['keep me'];\n");
}
