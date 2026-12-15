//! Scopes an export needs that don't exist on bit.cloud yet. Bit Cloud's rule for creating one is the npm registry's
//! for provisioning a scope on first publish (`canCreateScope` → `ensureScope`): the user is an admin of the owner
//! (or the owner is the user's own account). An export follows it: an admin is asked (or, in CI, `--create-scopes` /
//! `BITX_CREATE_SCOPES=1` says yes); anyone else gets a message naming who can create it - never a prompt they
//! can't act on. Everything is decided before a scope is created or an object sent.

use anyhow::{bail, Result};

/// What bit.cloud says of a scope.
#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    Exists,
    /// it doesn't exist (or the user can't see it: bit.cloud doesn't tell those apart for a scope one can't read)
    Missing,
    /// no answer to go by (unreachable, an unexpected error): the export goes on as it would have
    Unknown,
}

/// bit.cloud, as far as scope creation goes (a trait so the decisions are testable without a server).
pub trait Cloud {
    fn scope(&self, scope: &str) -> Scope;
    /// `Ok(None)`: bit.cloud doesn't say (not logged in)
    fn may_create_scopes(&self, owner: &str) -> Result<Option<bool>>;
    fn create_scope(&self, owner: &str, name: &str, new: &NewScope) -> Result<()>;
}

/// What a created scope gets: export creates private scopes with no description, from the packages it exports there.
#[derive(Debug, Default, Clone)]
pub struct NewScope {
    pub description: Option<String>,
    /// the scope's display name on bit.cloud (default: generated, or the scope's name)
    pub display_name: Option<String>,
    pub public: bool,
    /// the packages going into it (bit.cloud generates the scope's display name, description and icon from them)
    pub packages: Vec<crate::package_naming::PackageHint>,
}

impl Cloud for crate::remote::Remote {
    fn scope(&self, scope: &str) -> Scope {
        // (BITX_BIT_CLOUD=off: never bit.cloud itself, only a loopback stand-in)
        if !self.cloud_api_allowed() {
            return Scope::Unknown;
        }
        match self.scope_url(scope) {
            Ok(_) => Scope::Exists,
            Err(e) if crate::remote::is_unreachable(&e) => Scope::Unknown,
            Err(e) => {
                let msg = format!("{e:#}").to_lowercase();
                if msg.contains("not found")
                    || msg.contains("access denied")
                    || msg.contains("doesn't exist")
                {
                    Scope::Missing
                } else {
                    Scope::Unknown
                }
            }
        }
    }
    fn may_create_scopes(&self, owner: &str) -> Result<Option<bool>> {
        crate::remote::Remote::may_create_scopes(self, owner)
    }
    fn create_scope(&self, owner: &str, name: &str, new: &NewScope) -> Result<()> {
        let packages = serde_json::Value::Array(new.packages.iter().map(|p| p.to_json()).collect());
        crate::remote::Remote::create_scope(
            self,
            owner,
            name,
            new.description.as_deref(),
            new.display_name.as_deref(),
            new.public,
            &packages,
        )
    }
}

/// How the export may create a missing scope.
#[derive(Default, Clone, Copy)]
pub struct Policy {
    /// `--create-scopes` / `BITX_CREATE_SCOPES=1`: yes, without asking (CI)
    pub create: bool,
    /// an interactive terminal: the question, answered yes or no (None: no one to ask)
    pub ask: Option<fn(&str) -> bool>,
}

impl Policy {
    /// `create` or the environment's `BITX_CREATE_SCOPES=1` (how `bitx ci pr|merge|run --create-scopes` reach the
    /// export without passing it through every CI step)
    pub fn new(create: bool, ask: Option<fn(&str) -> bool>) -> Self {
        let from_env = std::env::var("BITX_CREATE_SCOPES")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        Policy {
            create: create || from_env,
            ask,
        }
    }
}

/// The alternatives to creating a scope, for every message that refuses
const ALTERNATIVES: &str = "or set `bit.scope` in the package's package.json, or `defaultScope` in workspace.jsonc, to an existing scope";

fn not_admin(scope: &str, owner: &str) -> String {
    format!("{} Nothing was exported.", not_admin_bare(scope, owner))
}

fn not_admin_bare(scope: &str, owner: &str) -> String {
    format!("Scope {scope} doesn't exist on bit.cloud, and only admins of {owner} can create it: ask one of them to create it, {ALTERNATIVES}.")
}

/// What `bitx scope create` did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Created,
    /// there already: not an error, so CI can make sure a scope exists on every run
    AlreadyExists,
}

/// `bitx scope create <owner>.<name>`: the export's rule on its own - only an admin of the owner (by bit.cloud's
/// answer, else createScope's own check) gets the scope created.
pub fn create_one(cloud: &dyn Cloud, scope: &str, new: &NewScope) -> Result<Outcome> {
    crate::models::ensure_valid_scope_name(scope)?;
    let Some((owner, name)) = scope
        .split_once('.')
        .filter(|(o, n)| !o.is_empty() && !n.is_empty())
    else {
        bail!("\"{scope}\" isn't a bit.cloud scope name: they're <owner>.<name>");
    };
    if cloud.scope(scope) == Scope::Exists {
        return Ok(Outcome::AlreadyExists);
    }
    if let Ok(Some(false)) = cloud.may_create_scopes(owner) {
        bail!(not_admin_bare(scope, owner));
    }
    if let Err(e) = cloud.create_scope(owner, name, new) {
        let msg = format!("{e:#}");
        if msg.to_lowercase().contains("admin") {
            bail!(not_admin_bare(scope, owner));
        }
        // (a scope this user can't see, or one created meanwhile: bit.cloud says so in its refusal)
        if msg.to_lowercase().contains("already exist") {
            return Ok(Outcome::AlreadyExists);
        }
        bail!("creating scope {scope} on bit.cloud: {msg}");
    }
    Ok(Outcome::Created)
}

/// The scopes among `scopes` bit.cloud doesn't have, created when `policy` (and bit.cloud) allow; an error naming
/// what to do otherwise. Returns the scopes created.
/// `packages`: per scope, the packages the export sends there (for bit.cloud's generated scope metadata).
pub fn ensure(
    cloud: &dyn Cloud,
    scopes: &[String],
    policy: &Policy,
    packages: &std::collections::BTreeMap<String, Vec<crate::package_naming::PackageHint>>,
) -> Result<Vec<String>> {
    let mut to_create: Vec<(String, String, bool)> = Vec::new();
    for scope in scopes {
        if cloud.scope(scope) != Scope::Missing {
            continue;
        }
        let Some((owner, name)) = scope.split_once('.') else {
            bail!("Scope {scope} doesn't exist on bit.cloud, whose scopes are named <owner>.<name>: {ALTERNATIVES}. Nothing was exported.");
        };
        match cloud.may_create_scopes(owner) {
            Ok(Some(false)) => bail!(not_admin(scope, owner)),
            Ok(Some(true)) => {
                let yes = policy.create
                    || policy.ask.is_some_and(|ask| {
                        ask(&format!("Scope {scope} doesn't exist. Create it? (Y/n)"))
                    });
                if !yes {
                    let how = if policy.ask.is_some() {
                        "it wasn't created"
                    } else {
                        "as an admin of the owner, create it with `--create-scopes` (in CI: `bitx ci pr|merge|run --create-scopes`, or BITX_CREATE_SCOPES=1)"
                    };
                    bail!("Scope {scope} doesn't exist on bit.cloud: {how}, {ALTERNATIVES}. Nothing was exported.");
                }
                to_create.push((owner.to_string(), name.to_string(), true));
            }
            // bit.cloud didn't say whether the user may (not logged in, or the question failed): no one is asked;
            // with --create-scopes, createScope's own permission check decides
            unknown => {
                if !policy.create {
                    let why = match unknown {
                        Ok(_) => crate::cmds!("log in (`{BIT} login`) to create it if you're an admin of the owner").to_string(),
                        Err(e) => format!("bit.cloud couldn't say whether you may create it ({e:#}); admins of {owner} can, with `--create-scopes`"),
                    };
                    bail!("Scope {scope} doesn't exist on bit.cloud (or you can't access it): {why}, {ALTERNATIVES}. Nothing was exported.");
                }
                to_create.push((owner.to_string(), name.to_string(), false));
            }
        }
    }
    let mut created = Vec::new();
    for (owner, name, _) in to_create {
        let scope = format!("{owner}.{name}");
        let new = NewScope {
            packages: packages.get(&scope).cloned().unwrap_or_default(),
            ..Default::default()
        };
        if let Err(e) = cloud.create_scope(&owner, &name, &new) {
            let msg = format!("{e:#}");
            if msg.to_lowercase().contains("admin") {
                bail!(not_admin(&scope, &owner));
            }
            bail!("creating scope {scope} on bit.cloud: {msg}. Nothing was exported.");
        }
        crate::progress::step(format!("created scope {scope} on bit.cloud"), None);
        created.push(scope);
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        existing: Vec<&'static str>,
        admin: Option<bool>,
        created: RefCell<Vec<String>>,
        refuse_create: bool,
        /// the package names each create sent
        packages: RefCell<Vec<Vec<String>>>,
    }

    impl Cloud for Fake {
        fn scope(&self, scope: &str) -> Scope {
            if self.existing.contains(&scope) || self.created.borrow().iter().any(|c| c == scope) {
                Scope::Exists
            } else {
                Scope::Missing
            }
        }
        fn may_create_scopes(&self, _: &str) -> Result<Option<bool>> {
            Ok(self.admin)
        }
        fn create_scope(&self, owner: &str, name: &str, new: &NewScope) -> Result<()> {
            self.packages.borrow_mut().push(
                new.packages
                    .iter()
                    .map(|p| p.package_name.clone())
                    .collect(),
            );
            if self.refuse_create {
                bail!("Only admin users are allowed to create scopes.");
            }
            self.created.borrow_mut().push(format!("{owner}.{name}"));
            Ok(())
        }
    }

    fn fake(admin: Option<bool>) -> Fake {
        Fake {
            existing: vec!["acme.ui"],
            admin,
            created: RefCell::new(Vec::new()),
            refuse_create: false,
            packages: RefCell::new(Vec::new()),
        }
    }
    fn scopes() -> Vec<String> {
        vec!["acme.ui".into(), "acme.billing".into()]
    }

    #[test]
    fn an_admin_is_asked_and_yes_creates() {
        let f = fake(Some(true));
        let hint = crate::package_naming::PackageHint {
            package_name: "@acme/billing.invoice".into(),
            description: None,
            keywords: vec![],
        };
        let packages = [("acme.billing".to_string(), vec![hint])]
            .into_iter()
            .collect();
        let created = ensure(
            &f,
            &scopes(),
            &Policy {
                create: false,
                ask: Some(|q| q == "Scope acme.billing doesn't exist. Create it? (Y/n)"),
            },
            &packages,
        )
        .unwrap();
        assert_eq!(created, ["acme.billing"]);
        // the packages exported there go along, for bit.cloud's generated scope metadata
        assert_eq!(
            *f.packages.borrow(),
            [vec!["@acme/billing.invoice".to_string()]]
        );
        assert_eq!(*f.created.borrow(), ["acme.billing"]);
    }

    #[test]
    fn an_admin_answering_no_creates_nothing() {
        let f = fake(Some(true));
        let e = ensure(
            &f,
            &scopes(),
            &Policy {
                create: false,
                ask: Some(|_| false),
            },
            &Default::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("it wasn't created") && e.contains("defaultScope"),
            "{e}"
        );
        assert!(f.created.borrow().is_empty());
    }

    #[test]
    fn a_non_admin_is_never_asked() {
        let f = fake(Some(false));
        let e = ensure(
            &f,
            &scopes(),
            &Policy {
                create: true,
                ask: Some(|_| panic!("a non-admin was asked")),
            },
            &Default::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("only admins of acme can create it") && e.contains("bit.scope"),
            "{e}"
        );
        assert!(f.created.borrow().is_empty());
    }

    #[test]
    fn ci_creates_only_with_the_flag() {
        let f = fake(Some(true));
        let e = ensure(&f, &scopes(), &Policy::default(), &Default::default())
            .unwrap_err()
            .to_string();
        assert!(e.contains("--create-scopes"), "{e}");
        assert!(f.created.borrow().is_empty());
        assert_eq!(
            ensure(
                &f,
                &scopes(),
                &Policy {
                    create: true,
                    ask: None
                },
                &Default::default()
            )
            .unwrap(),
            ["acme.billing"]
        );
    }

    #[test]
    fn unknown_permission_falls_back_to_create_scopes_own_check() {
        // not asked, not created without the flag
        let f = fake(None);
        let e = ensure(
            &f,
            &scopes(),
            &Policy {
                create: false,
                ask: Some(|_| panic!("asked without knowing")),
            },
            &Default::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("bitx login"), "{e}");
        // with it, bit.cloud's refusal reads as the non-admin message
        let f = Fake {
            refuse_create: true,
            ..fake(None)
        };
        let e = ensure(
            &f,
            &scopes(),
            &Policy {
                create: true,
                ask: None,
            },
            &Default::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("only admins of acme"), "{e}");
    }

    #[test]
    fn scope_create_is_idempotent_and_admin_only() {
        let f = fake(Some(true));
        assert_eq!(
            create_one(&f, "acme.ui", &NewScope::default()).unwrap(),
            Outcome::AlreadyExists
        );
        assert_eq!(
            create_one(&f, "acme.billing", &NewScope::default()).unwrap(),
            Outcome::Created
        );
        assert_eq!(
            create_one(&f, "acme.billing", &NewScope::default()).unwrap(),
            Outcome::AlreadyExists
        );
        let e = create_one(&fake(Some(false)), "acme.billing", &NewScope::default())
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("only admins of acme can create it") && !e.contains("exported"),
            "{e}"
        );
        assert!(create_one(&f, "billing", &NewScope::default())
            .unwrap_err()
            .to_string()
            .contains("<owner>.<name>"));
    }

    #[test]
    fn existing_scopes_need_nothing() {
        let f = fake(Some(false));
        assert!(ensure(
            &f,
            &["acme.ui".to_string()],
            &Policy::default(),
            &Default::default()
        )
        .unwrap()
        .is_empty());
        let e = ensure(
            &f,
            &["local".to_string()],
            &Policy::default(),
            &Default::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("<owner>.<name>"), "{e}");
    }
}
