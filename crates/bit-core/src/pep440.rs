//! Python's version scheme (PEP 440) in the semver form bitx tags with, as npm writes pre-releases.
//!
//! The mapping (the release padded to three parts: `2.0` → `2.0.0`, `3` → `3.0.0`):
//! - pre-releases are semver pre-releases: `1.0a2` → `1.0.0-alpha.2`, `1.0b1` → `1.0.0-beta.1`,
//!   `1.2.3rc1` → `1.2.3-rc.1` (`c`, `pre`, `preview` are `rc`, as PEP 440 reads them)
//! - dev releases too: `9.0.0.dev` → `9.0.0-dev`, `1.0.dev3` → `1.0.0-dev.3`, `1.0a1.dev2` → `1.0.0-alpha.1.dev.2`
//! - post-releases are build metadata: `2.0.post1` → `2.0.0+post.1` (`rev`, `r` and `1.0-1` are `post`). A post
//!   release comes after its release, and a semver pre-release (`2.0.0-post.1`) sorts before it - the next tag
//!   would be the release it follows. Build metadata doesn't order: the next tag bumps from `2.0.0`, past the post
//!   release (`2.0.1` for a patch). A dev release of a post release is build metadata with it (`+post.1.dev.2`).
//! - a local version is build metadata: `1.0+ubuntu.1` → `1.0.0+ubuntu.1`
//! - written in any case and with PEP 440's optional separators (`1.0-RC_1`, `v1.0`): normalized first
//!
//! Not mapped (None): an epoch (`1!2.0`) and a release of more than three parts (`1.2.3.4`) - no semver says them.
//! Ordering: a release follows its pre-releases and dev releases, and releases order as in PEP 440. Two orders
//! differ, and can't be kept with the names above: semver orders pre-release words alphabetically, so a release's
//! dev release (`1.0.dev1` → `1.0.0-dev.1`) sorts after its alphas and betas and before its candidates (PEP 440: before
//! them all); and a longer pre-release sorts after its prefix, so a pre-release's dev release (`1.0a1.dev2` →
//! `1.0.0-alpha.1.dev.2`) sorts after it (PEP 440: before). Keeping them would mean names like `0dev` or renumbered
//! pre-releases no one writes; versions are compared across releases (a tag's base and its scope's versions), where
//! the order holds.

/// `v` (a PEP 440 version) as semver; None when it isn't PEP 440 or can't be said in semver.
pub fn to_semver(v: &str) -> Option<String> {
    let s = v.trim().to_ascii_lowercase();
    let s = s.strip_prefix('v').unwrap_or(&s);
    let (public, local) = match s.split_once('+') {
        Some((p, l)) => (p, Some(l)),
        None => (s, None),
    };
    if public.contains('!') {
        return None;
    }
    let b = public.as_bytes();
    let mut i = 0;
    // the release: N(.N)*
    let mut release: Vec<u64> = Vec::new();
    loop {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            return None;
        }
        release.push(public[start..i].parse().ok()?);
        if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
            i += 1;
            continue;
        }
        break;
    }
    if release.len() > 3 {
        return None;
    }
    release.resize(3, 0);
    let sep = |i: &mut usize| {
        if *i < b.len() && matches!(b[*i], b'.' | b'-' | b'_') {
            *i += 1;
        }
    };
    // a segment: [sep] word [sep] [N] - the word one of `words`; its number when written
    let segment = |i: &mut usize, words: &[(&str, &'static str)]| -> Option<(&'static str, Option<u64>)> {
        let mut j = *i;
        sep(&mut j);
        let rest = &public[j..];
        // (longest first: `preview` before `pre`, `rev` before `r`)
        let (word, name) = words.iter().filter(|(w, _)| rest.starts_with(w)).max_by_key(|(w, _)| w.len())?;
        j += word.len();
        let mut k = j;
        sep(&mut k);
        let start = k;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        let n = if k > start {
            j = k;
            Some(public[start..k].parse().ok()?)
        } else {
            None
        };
        *i = j;
        Some((name, n))
    };
    let pre = segment(&mut i, &[("alpha", "alpha"), ("a", "alpha"), ("beta", "beta"), ("b", "beta"), ("rc", "rc"), ("c", "rc"), ("preview", "rc"), ("pre", "rc")]);
    let mut post = segment(&mut i, &[("post", "post"), ("rev", "post"), ("r", "post")]);
    // (an implicit post release: `1.0-1`)
    if post.is_none() && i + 1 < b.len() && b[i] == b'-' && b[i + 1].is_ascii_digit() {
        let start = i + 1;
        let mut k = start;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        post = Some(("post", Some(public[start..k].parse().ok()?)));
        i = k;
    }
    let dev = segment(&mut i, &[("dev", "dev")]);
    if i != b.len() {
        return None;
    }
    let parts = |seg: Option<(&str, Option<u64>)>| seg.into_iter().flat_map(|(w, n)| std::iter::once(w.to_string()).chain(n.map(|n| n.to_string()))).collect::<Vec<_>>();
    let mut out = format!("{}.{}.{}", release[0], release[1], release[2]);
    // a post release's dev release is after the release: build metadata with the post release
    let (pre_parts, mut build) = match post {
        Some(_) => (parts(pre), [parts(post), parts(dev)].concat()),
        None => ([parts(pre), parts(dev)].concat(), Vec::new()),
    };
    if !pre_parts.is_empty() {
        out.push('-');
        out.push_str(&pre_parts.join("."));
    }
    if let Some(l) = local {
        let labels: Vec<String> = l.split(['.', '-', '_']).map(String::from).collect();
        if labels.iter().any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_alphanumeric())) {
            return None;
        }
        build.extend(labels);
    }
    if !build.is_empty() {
        out.push('+');
        out.push_str(&build.join("."));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::to_semver;
    use crate::semver::Semver;

    fn m(v: &str) -> Option<String> {
        to_semver(v)
    }

    #[test]
    fn pep440_versions_in_semver() {
        for (pep, semver) in [
            ("1.2.3", "1.2.3"),
            ("2.0", "2.0.0"),
            ("3", "3.0.0"),
            ("v1.4.2", "1.4.2"),
            ("9.0.0.dev", "9.0.0-dev"),
            ("9.0.0.dev0", "9.0.0-dev.0"),
            ("1.0.dev3", "1.0.0-dev.3"),
            ("1.2.3rc1", "1.2.3-rc.1"),
            ("1.2.3c1", "1.2.3-rc.1"),
            ("1.2.3.pre2", "1.2.3-rc.2"),
            ("1.2.3-preview.2", "1.2.3-rc.2"),
            ("1.0a2", "1.0.0-alpha.2"),
            ("1.0alpha2", "1.0.0-alpha.2"),
            ("1.0b1", "1.0.0-beta.1"),
            ("1.0-RC_1", "1.0.0-rc.1"),
            ("1.0rc", "1.0.0-rc"),
            ("1.0a1.dev2", "1.0.0-alpha.1.dev.2"),
            ("2.0.post1", "2.0.0+post.1"),
            ("2.0post1", "2.0.0+post.1"),
            ("2.0.rev2", "2.0.0+post.2"),
            ("2.0-1", "2.0.0+post.1"),
            ("2.0.post1.dev2", "2.0.0+post.1.dev.2"),
            ("1.0+ubuntu-1", "1.0.0+ubuntu.1"),
            ("1.0rc1.post2+local.7", "1.0.0-rc.1+post.2.local.7"),
            // (semver as it's written: the same)
            ("1.2.3-rc.1", "1.2.3-rc.1"),
            ("1.2.3-beta.4", "1.2.3-beta.4"),
        ] {
            assert_eq!(m(pep).as_deref(), Some(semver), "{pep}");
            assert!(Semver::parse(semver).is_some(), "{semver}");
        }
        for not in ["1!2.0", "1.2.3.4", "", "abc", "1.0.foo", "1.0+", "1.0a1a2", "dynamic"] {
            assert_eq!(m(not), None, "{not}");
        }
    }

    #[test]
    fn mapped_versions_keep_pep440s_order() {
        // each before the next, in PEP 440 and in semver (a post release's build metadata: equal to its release)
        let order = ["1.0.dev1", "1.0a1", "1.0a2", "1.0b1", "1.0rc1", "1.0", "1.0.1rc1", "1.0.1", "1.1.dev", "1.1"];
        let parsed: Vec<Semver> = order.iter().map(|v| Semver::parse(&m(v).unwrap()).unwrap()).collect();
        for w in parsed.windows(2) {
            // (alpha < beta < dev < rc in semver: the dev release of 1.0 is compared with the release only)
            if w[0].pre.first().map(String::as_str) == Some("dev") && !w[1].pre.is_empty() {
                continue;
            }
            assert!(w[0] < w[1], "{} < {}", w[0], w[1]);
        }
        // the two orders that differ from PEP 440's (see the module's notes): a release's dev release after its
        // betas, a pre-release's dev release after the pre-release
        let v = |s: &str| Semver::parse(&m(s).unwrap()).unwrap();
        assert!(v("1.0b1") < v("1.0.dev1") && v("1.0.dev1") < v("1.0rc1"));
        assert!(v("1.0a1.dev2") > v("1.0a1") && v("1.0a1.dev2") < v("1.0a2"));
        // both still before the release, and after the one before it
        assert!(v("1.0.dev1") < v("1.0") && v("1.0a1.dev2") < v("1.0") && v("0.9") < v("1.0.dev1"));
        let post = Semver::parse(&m("2.0.post1").unwrap()).unwrap();
        assert_eq!(post, Semver::parse("2.0.0").unwrap());
        assert_eq!(post.inc("patch", None).unwrap().to_string(), "2.0.1");
        // a dev release tagged as a patch: its release
        assert_eq!(Semver::parse(&m("9.0.0.dev").unwrap()).unwrap().inc("patch", None).unwrap().to_string(), "9.0.0");
    }
}
