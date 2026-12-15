//! `bitx scope update <owner>.<name>`: a bit.cloud scope's display name, description and visibility, changed the
//! way the website's scope settings page changes them - the scope service's `editScope` mutation, which only a scope
//! admin may run. Like that page, it sends the scope's other settings as they are: the scope service writes a display
//! name only along with a visibility, and passes a missing description on to its legacy store.

use anyhow::{bail, Result};

/// A scope's settings, as bit.cloud has them (or as they're to be).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Settings {
    pub display_name: Option<String>,
    pub description: Option<String>,
    /// true: public; None: bit.cloud didn't say
    pub public: Option<bool>,
}

impl Settings {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "displayName": self.display_name,
            "description": self.description,
            "visibility": self.public.map(|p| if p { "public" } else { "private" }),
        })
    }
}

/// What to change: None leaves a setting as it is.
#[derive(Debug, Default, Clone)]
pub struct Changes {
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub public: Option<bool>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.display_name.is_none() && self.description.is_none() && self.public.is_none()
    }
}

/// bit.cloud, as far as a scope's settings go (a trait so the decisions are testable without a server).
pub trait Cloud {
    /// the scope's settings (`getScope`)
    fn settings(&self, scope: &str) -> Result<Settings>;
    /// `editScope` with the scope's full settings: what bit.cloud has after it
    fn edit(&self, scope: &str, to: &Settings) -> Result<Settings>;
}

impl Cloud for crate::remote::Remote {
    fn settings(&self, scope: &str) -> Result<Settings> {
        crate::remote::Remote::scope_settings(self, scope)
    }
    fn edit(&self, scope: &str, to: &Settings) -> Result<Settings> {
        crate::remote::Remote::edit_scope(self, scope, to)
    }
}

/// What `scope update` did.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub before: Settings,
    pub after: Settings,
    /// false: the scope already had those settings, and nothing was sent
    pub changed: bool,
}

/// The settings `changes` asks for, on top of `current`.
fn merged(current: &Settings, changes: &Changes) -> Settings {
    Settings {
        display_name: changes
            .display_name
            .clone()
            .or_else(|| current.display_name.clone()),
        description: changes
            .description
            .clone()
            .or_else(|| current.description.clone()),
        public: changes.public.or(current.public),
    }
}

fn denied(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("access denied")
        || m.contains("unauthorized")
        || m.contains("permission denied")
        || m.contains("forbidden")
}

/// Changes scope `scope`'s settings on bit.cloud: refused unless `changes` asks for one; a scope already set that way
/// is left alone (exit 0, so CI can run it every time).
pub fn update_one(cloud: &dyn Cloud, scope: &str, changes: &Changes) -> Result<Outcome> {
    crate::models::ensure_valid_scope_name(scope)?;
    if scope
        .split_once('.')
        .filter(|(o, n)| !o.is_empty() && !n.is_empty())
        .is_none()
    {
        bail!("\"{scope}\" isn't a bit.cloud scope name: they're <owner>.<name>");
    }
    if changes.is_empty() {
        bail!("nothing to change: pass --display-name, --description or --visibility");
    }
    if changes
        .display_name
        .as_deref()
        .is_some_and(|n| n.trim().is_empty())
    {
        bail!("a scope's display name can't be empty");
    }
    let before = match cloud.settings(scope) {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("{e:#}");
            if denied(&msg) || msg.to_lowercase().contains("not found") {
                bail!("scope {scope} was not found on bit.cloud, or you don't have access to it (are you logged in?)");
            }
            bail!("reading scope {scope}'s settings on bit.cloud: {msg}");
        }
    };
    let to = merged(&before, changes);
    if to == before {
        return Ok(Outcome {
            after: before.clone(),
            before,
            changed: false,
        });
    }
    // (bit.cloud stores a display name only along with a visibility: one it doesn't say can't be sent back as it is)
    if to.public.is_none() {
        bail!("bit.cloud didn't say whether scope {scope} is public: pass --visibility public|private along");
    }
    let after = match cloud.edit(scope, &to) {
        Ok(after) => after,
        Err(e) => {
            let msg = format!("{e:#}");
            if denied(&msg) || msg.to_lowercase().contains("admin") {
                bail!("only admins of scope {scope} can change its settings, and bit.cloud says you aren't one: ask an admin of the scope (or of its owner) to change them, or to make you an admin");
            }
            bail!("updating scope {scope} on bit.cloud: {msg}");
        }
    };
    Ok(Outcome {
        before,
        after,
        changed: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        current: RefCell<Settings>,
        admin: bool,
        visible: bool,
        sent: RefCell<Vec<Settings>>,
    }

    impl Cloud for Fake {
        fn settings(&self, _: &str) -> Result<Settings> {
            if !self.visible {
                bail!("access denied");
            }
            Ok(self.current.borrow().clone())
        }
        fn edit(&self, _: &str, to: &Settings) -> Result<Settings> {
            self.sent.borrow_mut().push(to.clone());
            if !self.admin {
                bail!("access denied");
            }
            *self.current.borrow_mut() = to.clone();
            Ok(to.clone())
        }
    }

    fn fake(admin: bool) -> Fake {
        let current = Settings {
            display_name: Some("Billing".into()),
            description: Some("Invoices".into()),
            public: Some(false),
        };
        Fake {
            current: RefCell::new(current),
            admin,
            visible: true,
            sent: RefCell::new(Vec::new()),
        }
    }

    #[test]
    fn a_change_sends_the_other_settings_as_they_are() {
        let f = fake(true);
        let out = update_one(
            &f,
            "acme.billing",
            &Changes {
                description: Some("Payments".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.changed);
        let expected = Settings {
            display_name: Some("Billing".into()),
            description: Some("Payments".into()),
            public: Some(false),
        };
        assert_eq!(*f.sent.borrow(), [expected.clone()]);
        assert_eq!(out.after, expected);
        assert_eq!(out.before.description.as_deref(), Some("Invoices"));
    }

    #[test]
    fn all_three_at_once() {
        let f = fake(true);
        let c = Changes {
            display_name: Some("Pay".into()),
            description: Some("".into()),
            public: Some(true),
        };
        let out = update_one(&f, "acme.billing", &c).unwrap();
        assert_eq!(
            out.after,
            Settings {
                display_name: Some("Pay".into()),
                description: Some("".into()),
                public: Some(true)
            }
        );
    }

    #[test]
    fn the_same_settings_send_nothing() {
        let f = fake(true);
        let out = update_one(
            &f,
            "acme.billing",
            &Changes {
                display_name: Some("Billing".into()),
                public: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!out.changed);
        assert!(f.sent.borrow().is_empty());
    }

    #[test]
    fn something_to_change_is_required() {
        let e = update_one(&fake(true), "acme.billing", &Changes::default())
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("--display-name, --description or --visibility"),
            "{e}"
        );
        let e = update_one(
            &fake(true),
            "acme.billing",
            &Changes {
                display_name: Some(" ".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("can't be empty"), "{e}");
        let e = update_one(
            &fake(true),
            "billing",
            &Changes {
                public: Some(true),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("<owner>.<name>"), "{e}");
    }

    #[test]
    fn a_non_admin_is_told_who_can() {
        let f = fake(false);
        let e = update_one(
            &f,
            "acme.billing",
            &Changes {
                public: Some(true),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("only admins of scope acme.billing can change its settings"),
            "{e}"
        );
        assert_eq!(f.current.borrow().public, Some(false));
    }

    #[test]
    fn a_scope_one_cant_see_is_not_found() {
        let f = Fake {
            visible: false,
            ..fake(true)
        };
        let e = update_one(
            &f,
            "acme.billing",
            &Changes {
                public: Some(true),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("was not found on bit.cloud, or you don't have access"),
            "{e}"
        );
        assert!(f.sent.borrow().is_empty());
    }

    #[test]
    fn an_unknown_visibility_isnt_guessed() {
        let f = fake(true);
        f.current.borrow_mut().public = None;
        let e = update_one(
            &f,
            "acme.billing",
            &Changes {
                display_name: Some("Pay".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("--visibility"), "{e}");
        assert!(f.sent.borrow().is_empty());
        assert!(
            update_one(
                &f,
                "acme.billing",
                &Changes {
                    display_name: Some("Pay".into()),
                    public: Some(false),
                    ..Default::default()
                }
            )
            .unwrap()
            .changed
        );
    }
}
