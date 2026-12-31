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

/// `--preserve` alone keeps the directory (legacy: nothing but the id changes).
#[test]
fn rename_preserve_keeps_the_directory() {
    let h = colliding();
    h.bit("rename card tile --preserve");
    assert_eq!(h.bitmap()["tile"]["rootDir"], "card", "{}", h.bitmap());
    assert_eq!(h.read("card/tile.tsx"), "export const tiles = ['keep me'];\n");
}
