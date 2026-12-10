//! .bitmap deleted, the objects left in place (e2e/flows/bitmap-deleted.e2e.ts): `bit init` refuses
//! (ObjectsWithoutConsumer), `bit init --force` initializes.
//!
//! Translation notes: the error is asserted as the command failing with the workspace unchanged (no .bitmap
//! written); `init --force`'s "successfully" as the command succeeding and writing .bitmap.

use crate::common;

use common::*;

/// bar/foo tagged, then .bitmap deleted.
fn bitmap_deleted() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    h.remove(".bitmap");
    h
}

#[test]
fn init_refuses_objects_without_a_bitmap() {
    let h = bitmap_deleted();
    h.fails("init");
    assert!(!h.path(".bitmap").exists());
}

#[test]
fn init_force_initializes() {
    let h = bitmap_deleted();
    h.bit("init --force");
    assert!(h.path(".bitmap").exists());
}
