//! A workspace inside a dot-directory (a `.claude/worktrees` checkout, a clone under `~/.cache`) builds as any other.
//! A compiler judges a file by its path (`isFileSupported`), and its glob patterns never match through a dot segment
//! (minimatch's `**` skips them): MDX's compiler ignores the docs (`**/*.docs.*`), so there a `*.docs.mdx` read as
//! compiled - neither compiled (the compiler's build matches the relative path) nor copied to dist - and the
//! preview failed on it ("Can't resolve …/dist/<name>.docs.mdx"). Its dist has it as it is, as anywhere else.

#[allow(unused_imports)]
use crate::common;

use common::*;

const DOCS: &str = "---\ndescription: a doc\n---\n\n# Hello\n\nSome **docs**.\n";

#[test]
fn a_workspace_in_a_dot_directory_copies_docs_files_to_dist_and_previews_them() {
    let first = Helper::new();
    let h = first.another_workspace(".worktrees/ws", "my-scope");
    h.write("hello/index.ts", "export { default } from './hello.mdx';\n");
    h.write("hello/hello.mdx", "# Hello\n\nThe readme.\n");
    h.write("hello/hello.docs.mdx", DOCS);
    h.bit("add hello");
    h.bit("env set hello teambit.mdx/mdx");
    h.bit("install");
    let r = h.run("build --dir build hello --unmodified");
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("GeneratePreview"),
        "no preview task in the build:\n{}",
        r.out
    );
    assert_eq!(
        h.read("build/hello/dist/hello.docs.mdx"),
        DOCS,
        "the docs file goes to dist as it is"
    );
    // (and the readme is compiled, not copied)
    assert!(
        h.path("build/hello/dist/hello.mdx.js").is_file(),
        "{}",
        r.out
    );
    assert!(!h.path("build/hello/dist/hello.docs.mdx.js").exists());
}
