//! The C library of the Linux host the installed packages run on (npm's `libc` field: `glibc` or `musl`), told the
//! way detect-libc (what npm, pnpm and Node's own native addons use) tells it - never by a file being there: a glibc
//! host with musl-tools installed (common on CI images and Rust developers' machines) has `/lib/ld-musl-x86_64.so.1`
//! too, and took musl builds of native packages that its Node can't load.
//!
//! What runs the installed native packages is Node, so its libc is the answer, best first:
//! 1. the ELF interpreter of the `node` on PATH (`/lib64/ld-linux-x86-64.so.2` → glibc, `/lib/ld-musl-*.so.1` → musl);
//! 2. the ELF interpreter of `/bin/sh` (the host's userland, detect-libc's own probe);
//! 3. `/usr/bin/ldd`'s text (detect-libc's filesystem check: glibc's ldd is a script naming the GNU C Library, musl's
//!    a link to its loader);
//! 4. glibc.
//!
//! bitx's own binary is never asked: the released Linux binary is static musl (no interpreter), whatever the host.

use std::path::Path;
use std::sync::OnceLock;

/// `glibc` or `musl` for this Linux host ([`detect`], once per process).
pub fn host() -> &'static str {
    static LIBC: OnceLock<&'static str> = OnceLock::new();
    LIBC.get_or_init(|| {
        let node = crate::env_host::node_binary();
        detect(
            node.as_deref(),
            Path::new("/bin/sh"),
            Path::new("/usr/bin/ldd"),
        )
    })
}

/// [`host`]'s answer from the given files (each optional: a file that isn't there, or tells nothing, is skipped).
pub fn detect(node: Option<&Path>, sh: &Path, ldd: &Path) -> &'static str {
    let interp = |p: &Path| {
        read_head(p)
            .and_then(|b| elf_interpreter(&b))
            .and_then(|i| libc_of_interpreter(&i))
    };
    node.and_then(interp)
        .or_else(|| interp(sh))
        .or_else(|| read_head(ldd).and_then(|b| libc_of_ldd(&b)))
        .unwrap_or("glibc")
}

/// The first 64 KiB of a file (an ELF's program headers and interpreter are at its start; ldd's script is small),
/// following links.
fn read_head(p: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(p).ok()?;
    let mut buf = Vec::new();
    f.by_ref().take(64 * 1024).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// An ELF interpreter's libc: musl's loader is `ld-musl-<arch>.so.1`, glibc's `ld-linux*.so.*` (and `ld64.so.*` on
/// ppc64/s390x). None for anything else.
pub fn libc_of_interpreter(interp: &str) -> Option<&'static str> {
    let name = interp.rsplit('/').next().unwrap_or(interp);
    if name.contains("musl") {
        Some("musl")
    } else if name.starts_with("ld-linux")
        || name.starts_with("ld64.so")
        || name.starts_with("ld.so")
    {
        Some("glibc")
    } else {
        None
    }
}

/// `ldd`'s contents: glibc's is a shell script naming the GNU C Library, musl's is its loader (or a script calling
/// it). None when it says neither.
pub fn libc_of_ldd(text: &[u8]) -> Option<&'static str> {
    let has = |needle: &[u8]| text.windows(needle.len()).any(|w| w == needle);
    if has(b"musl") {
        Some("musl")
    } else if has(b"GNU C Library") || has(b"GLIBC") || has(b"glibc") {
        Some("glibc")
    } else {
        None
    }
}

/// The program interpreter (PT_INTERP) an ELF file names, None for a static binary or anything not ELF.
pub fn elf_interpreter(b: &[u8]) -> Option<String> {
    if b.len() < 0x34 || &b[..4] != b"\x7fELF" {
        return None;
    }
    let wide = match b[4] {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little = match b[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let int = |at: usize, len: usize| -> Option<u64> {
        let s = b.get(at..at + len)?;
        let mut v: u64 = 0;
        for i in 0..len {
            let byte = if little { s[len - 1 - i] } else { s[i] };
            v = (v << 8) | byte as u64;
        }
        Some(v)
    };
    // (e_phoff, e_phentsize, e_phnum) and each program header's (p_type, p_offset, p_filesz) offsets, by class
    let (phoff, phentsize, phnum) = if wide {
        (int(0x20, 8)?, int(0x36, 2)?, int(0x38, 2)?)
    } else {
        (int(0x1c, 4)?, int(0x2a, 2)?, int(0x2c, 2)?)
    };
    for i in 0..phnum {
        let h = usize::try_from(phoff + i * phentsize).ok()?;
        if int(h, 4)? != 3 {
            continue;
        }
        let (off, size) = if wide {
            (int(h + 0x08, 8)?, int(h + 0x20, 8)?)
        } else {
            (int(h + 0x04, 4)?, int(h + 0x10, 4)?)
        };
        let (off, size) = (usize::try_from(off).ok()?, usize::try_from(size).ok()?);
        let raw = b.get(off..off.checked_add(size)?)?;
        let raw = raw.split(|c| *c == 0).next().unwrap_or(raw);
        return std::str::from_utf8(raw).ok().map(String::from);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal ELF: a header and one program header per entry of `headers` ((p_type, contents)), each segment's
    /// contents after the headers.
    fn elf(wide: bool, little: bool, headers: &[(u32, &[u8])]) -> Vec<u8> {
        let put = |out: &mut Vec<u8>, at: usize, v: u64, len: usize| {
            for i in 0..len {
                let byte = (v >> (8 * i)) as u8;
                out[if little { at + i } else { at + len - 1 - i }] = byte;
            }
        };
        let (ehsize, phentsize) = if wide { (64usize, 56usize) } else { (52, 32) };
        let data_at = ehsize + phentsize * headers.len();
        let mut out = vec![0u8; data_at];
        out[..4].copy_from_slice(b"\x7fELF");
        out[4] = if wide { 2 } else { 1 };
        out[5] = if little { 1 } else { 2 };
        if wide {
            put(&mut out, 0x20, ehsize as u64, 8);
            put(&mut out, 0x36, phentsize as u64, 2);
            put(&mut out, 0x38, headers.len() as u64, 2);
        } else {
            put(&mut out, 0x1c, ehsize as u64, 4);
            put(&mut out, 0x2a, phentsize as u64, 2);
            put(&mut out, 0x2c, headers.len() as u64, 2);
        }
        let mut data = Vec::new();
        for (i, (kind, contents)) in headers.iter().enumerate() {
            let h = ehsize + i * phentsize;
            let off = (data_at + data.len()) as u64;
            put(&mut out, h, *kind as u64, 4);
            if wide {
                put(&mut out, h + 0x08, off, 8);
                put(&mut out, h + 0x20, contents.len() as u64, 8);
            } else {
                put(&mut out, h + 0x04, off, 4);
                put(&mut out, h + 0x10, contents.len() as u64, 4);
            }
            data.extend_from_slice(contents);
        }
        out.extend(data);
        out
    }

    #[test]
    fn reads_the_interpreter_of_each_elf_class_and_byte_order() {
        for (wide, little) in [(true, true), (true, false), (false, true), (false, false)] {
            let b = elf(
                wide,
                little,
                &[(6, b"phdr"), (3, b"/lib64/ld-linux-x86-64.so.2\0")],
            );
            assert_eq!(
                elf_interpreter(&b).as_deref(),
                Some("/lib64/ld-linux-x86-64.so.2"),
                "wide {wide} little {little}"
            );
        }
        // a static binary (bitx's own musl build) names none; not ELF at all is none
        assert_eq!(elf_interpreter(&elf(true, true, &[(1, b"code")])), None);
        assert_eq!(elf_interpreter(b"#!/bin/sh\necho GNU C Library\n"), None);
        // headers pointing past the file's end are none, not a panic
        let mut cut = elf(true, true, &[(3, b"/lib/ld-musl-x86_64.so.1\0")]);
        cut.truncate(cut.len() - 10);
        assert_eq!(elf_interpreter(&cut), None);
    }

    #[test]
    fn interpreters_and_ldd_texts_name_their_libc() {
        assert_eq!(
            libc_of_interpreter("/lib/ld-musl-x86_64.so.1"),
            Some("musl")
        );
        assert_eq!(
            libc_of_interpreter("/lib/ld-musl-aarch64.so.1"),
            Some("musl")
        );
        assert_eq!(
            libc_of_interpreter("/lib64/ld-linux-x86-64.so.2"),
            Some("glibc")
        );
        assert_eq!(
            libc_of_interpreter("/lib/ld-linux-aarch64.so.1"),
            Some("glibc")
        );
        assert_eq!(libc_of_interpreter("/lib64/ld64.so.2"), Some("glibc"));
        assert_eq!(libc_of_interpreter("/system/bin/linker64"), None);
        assert_eq!(libc_of_ldd(b"#! /bin/bash\n# Copyright (C) 1996-2024 Free Software Foundation, Inc.\n# This file is part of the GNU C Library.\n"), Some("glibc"));
        assert_eq!(
            libc_of_ldd(b"#!/bin/sh\nexec /lib/ld-musl-x86_64.so.1 --list \"$@\"\n"),
            Some("musl")
        );
        assert_eq!(libc_of_ldd(b"something else"), None);
    }

    /// The case that broke CI: a glibc host with musl-tools installed (musl's loader is there, Node and /bin/sh are
    /// glibc's), bitx itself a static musl binary - glibc. An Alpine host - musl.
    #[test]
    fn a_glibc_host_with_musls_loader_installed_is_glibc() {
        let dir = std::env::temp_dir().join(format!("bitx-libc-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let write = |name: &str, b: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, b).unwrap();
            p
        };
        let glibc_node = write(
            "node-glibc",
            &elf(true, true, &[(3, b"/lib64/ld-linux-x86-64.so.2\0")]),
        );
        let glibc_sh = write(
            "sh-glibc",
            &elf(true, true, &[(3, b"/lib64/ld-linux-x86-64.so.2\0")]),
        );
        let musl_node = write(
            "node-musl",
            &elf(true, true, &[(3, b"/lib/ld-musl-x86_64.so.1\0")]),
        );
        let musl_sh = write(
            "sh-musl",
            &elf(true, true, &[(3, b"/lib/ld-musl-x86_64.so.1\0")]),
        );
        let static_bin = write("static", &elf(true, true, &[(1, b"code")]));
        let glibc_ldd = write(
            "ldd-glibc",
            b"#!/bin/bash\n# This file is part of the GNU C Library.\n",
        );
        let musl_ldd = write(
            "ldd-musl",
            b"#!/bin/sh\nexec /lib/ld-musl-x86_64.so.1 --list \"$@\"\n",
        );
        write(
            "lib/ld-musl-x86_64.so.1",
            b"musl's loader, installed by musl-tools",
        );
        let none = dir.join("missing");

        assert_eq!(detect(Some(&glibc_node), &glibc_sh, &glibc_ldd), "glibc");
        assert_eq!(detect(None, &glibc_sh, &glibc_ldd), "glibc");
        assert_eq!(detect(Some(&musl_node), &musl_sh, &musl_ldd), "musl");
        assert_eq!(detect(None, &musl_sh, &none), "musl");
        // Node is what loads the native packages: its libc wins over the userland's
        assert_eq!(detect(Some(&musl_node), &glibc_sh, &glibc_ldd), "musl");
        // a static node (or bitx's own static binary in its place) tells nothing: the next probe answers
        assert_eq!(detect(Some(&static_bin), &glibc_sh, &musl_ldd), "glibc");
        assert_eq!(detect(Some(&static_bin), &static_bin, &musl_ldd), "musl");
        // nothing to read: glibc, as npm assumes
        assert_eq!(detect(Some(&none), &none, &none), "glibc");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
