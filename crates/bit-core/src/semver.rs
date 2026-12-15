//! Minimal semver: enough to order and bump component tags.

use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Semver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

impl Semver {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.strip_prefix('v').unwrap_or(s);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, p.split('.').map(String::from).collect()),
            None => (s, vec![]),
        };
        let mut it = core.split('.');
        let major = it.next()?.parse().ok()?;
        let minor = it.next()?.parse().ok()?;
        let patch = it.next()?.parse().ok()?;
        if it.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// The next version for a release type, like node-semver's `inc(release, identifier)` (what legacy
    /// Bit uses to bump tags): major/minor/patch, and premajor/preminor/prepatch/prerelease with an
    /// optional pre-release identifier ("dev" → `1.0.1-dev.0`). `None` for an unknown release type.
    pub fn inc(&self, release: &str, pre_id: Option<&str>) -> Option<Self> {
        // an identifier that can't be part of a version ("h?h", "a..b", "01"): no version, like node-semver
        if pre_id.is_some_and(|id| !valid_pre_id(id)) {
            return None;
        }
        let mut v = self.clone();
        match release {
            "major" => {
                if v.minor != 0 || v.patch != 0 || v.pre.is_empty() {
                    v.major += 1;
                }
                v.minor = 0;
                v.patch = 0;
                v.pre.clear();
            }
            "minor" => {
                if v.patch != 0 || v.pre.is_empty() {
                    v.minor += 1;
                }
                v.patch = 0;
                v.pre.clear();
            }
            "patch" => {
                if v.pre.is_empty() {
                    v.patch += 1;
                }
                v.pre.clear();
            }
            "premajor" => {
                v.pre.clear();
                v = v.inc("major", None)?;
                v.inc_pre(pre_id);
            }
            "preminor" => {
                v.pre.clear();
                v = v.inc("minor", None)?;
                v.inc_pre(pre_id);
            }
            "prepatch" => {
                v.pre.clear();
                v = v.inc("patch", None)?;
                v.inc_pre(pre_id);
            }
            "prerelease" => {
                if v.pre.is_empty() {
                    v = v.inc("patch", None)?;
                }
                v.inc_pre(pre_id);
            }
            _ => return None,
        }
        Some(v)
    }

    /// node-semver's `inc("pre", identifier)`: bump the last numeric pre-release part (or append `0`),
    /// then switch to `identifier` unless the version is already on it.
    fn inc_pre(&mut self, pre_id: Option<&str>) {
        if self.pre.is_empty() {
            self.pre = vec!["0".into()];
        } else {
            match self.pre.iter().rposition(|p| p.parse::<u64>().is_ok()) {
                Some(i) => self.pre[i] = (self.pre[i].parse::<u64>().unwrap() + 1).to_string(),
                None => self.pre.push("0".into()),
            }
        }
        if let Some(id) = pre_id {
            let on_it =
                self.pre[0] == id && self.pre.get(1).is_some_and(|p| p.parse::<u64>().is_ok());
            if !on_it {
                self.pre = vec![id.to_string(), "0".into()];
            }
        }
    }
}

impl std::fmt::Display for Semver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl PartialOrd for Semver {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Semver {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => cmp_pre(&self.pre, &other.pre),
            })
    }
}

fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            _ => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_and_bumps() {
        let a = Semver::parse("1.0.0-beta.2").unwrap();
        let b = Semver::parse("1.0.0").unwrap();
        assert!(a < b);
        let inc = |v: &str, r: &str, id: Option<&str>| {
            Semver::parse(v).unwrap().inc(r, id).unwrap().to_string()
        };
        assert_eq!(inc("1.0.0", "patch", None), "1.0.1");
        assert_eq!(inc("1.0.0-beta.2", "patch", None), "1.0.0");
        assert_eq!(inc("1.0.0", "minor", None), "1.1.0");
        assert_eq!(inc("1.0.0-beta.2", "major", None), "1.0.0");
        assert_eq!(inc("1.2.3", "major", None), "2.0.0");
        assert_eq!(inc("1.2.3", "prerelease", None), "1.2.4-0");
        assert_eq!(inc("1.2.4-0", "prerelease", None), "1.2.4-1");
        assert_eq!(inc("1.2.3", "prerelease", Some("dev")), "1.2.4-dev.0");
        assert_eq!(inc("1.2.4-dev.0", "prerelease", Some("dev")), "1.2.4-dev.1");
        assert_eq!(inc("1.2.4-dev.3", "prerelease", Some("rc")), "1.2.4-rc.0");
        assert_eq!(inc("1.2.4-beta", "prerelease", None), "1.2.4-beta.0");
        assert_eq!(inc("1.2.3", "premajor", Some("rc")), "2.0.0-rc.0");
        assert_eq!(inc("1.2.3", "preminor", None), "1.3.0-0");
        assert_eq!(inc("1.2.3-1", "prepatch", None), "1.2.4-0");
        assert!(Semver::parse("1.0.0").unwrap().inc("huge", None).is_none());
        assert!(Semver::parse("0.0.10").unwrap() > Semver::parse("0.0.9").unwrap());
    }
}

/// A pre-release identifier semver accepts: dot-separated parts of [0-9A-Za-z-], numeric ones without leading zeros.
fn valid_pre_id(id: &str) -> bool {
    !id.is_empty()
        && id.split('.').all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !(p.len() > 1 && p.starts_with('0') && p.bytes().all(|b| b.is_ascii_digit()))
        })
}

#[cfg(test)]
mod pre_id_tests {
    use super::*;

    #[test]
    fn invalid_pre_release_identifiers_give_no_version() {
        let v = Semver::parse("0.0.1").unwrap();
        assert_eq!(
            v.inc("prerelease", Some("dev"))
                .map(|v| v.to_string())
                .as_deref(),
            Some("0.0.2-dev.0")
        );
        assert!(v.inc("prerelease", Some("h?h")).is_none());
        assert!(v.inc("prerelease", Some("a..b")).is_none());
        assert!(v.inc("prerelease", Some("01")).is_none());
    }
}
