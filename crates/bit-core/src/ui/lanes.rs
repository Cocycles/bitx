//! `lanes`: the workspace's local lanes (main isn't one of them in the UI's list) and the current lane.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::gql::{Args, Obj, Out};
use super::schema::JsonObj;
use super::Ui;
use crate::lanes::LaneInfo;

pub struct Lanes {
    ui: Arc<Ui>,
}

impl Lanes {
    pub fn new(ui: Arc<Ui>, _args: &Args) -> Lanes {
        Lanes { ui }
    }
}

/// a lane; `only` keeps its components to those (the current lane lists the workspace's)
fn lane(ui: &Arc<Ui>, l: &LaneInfo, only: Option<&std::collections::HashSet<String>>) -> Out {
    let Some(id) = &l.id else { return Out::null() };
    let ids: Vec<Value> = l
        .components
        .iter()
        .filter(|(c, _)| only.is_none_or(|o| o.contains(&format!("{}/{}", c.scope, c.name))))
        .map(|(c, h)| json!({ "name": c.name, "scope": c.scope, "version": h }))
        .collect();
    let v = json!({
        "id": { "name": id.name, "scope": id.scope },
        "hash": l.hash,
        "createdAt": l.log["date"].as_str().map(String::from).or_else(|| l.log["date"].as_u64().map(|d| d.to_string())),
        "createdBy": { "name": l.log["username"], "email": l.log["email"], "profileImage": l.log["profileImage"], "displayName": l.log["username"], "username": l.log["username"] },
        "readmeComponent": l.readme.as_ref().map(|(c, h)| format!("{}/{}@{}", c.scope, c.name, h.clone().unwrap_or_default())),
        "laneComponentIds": ids,
    });
    Out::obj(LaneObj { ui: ui.clone(), v })
}

/// A lane: its JSON, with its components resolved (at the lane's versions)
struct LaneObj {
    ui: Arc<Ui>,
    v: Value,
}

impl Obj for LaneObj {
    fn typename(&self) -> &str {
        "Lane"
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        let snap = self.ui.model.snapshot();
        let comp = |id: &str| {
            self.ui
                .model
                .component(&snap, id)
                .map(|c| Out::obj(super::schema::CompObj::new(c, self.ui.clone())))
        };
        Ok(match name {
            "components" => {
                let ids = self.v["laneComponentIds"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|l| l as usize)
                    .unwrap_or(usize::MAX);
                Out::List(
                    ids.iter()
                        .skip(offset)
                        .take(limit)
                        .filter_map(|i| {
                            comp(&format!(
                                "{}/{}@{}",
                                i["scope"].as_str()?,
                                i["name"].as_str()?,
                                i["version"].as_str().unwrap_or_default()
                            ))
                        })
                        .collect(),
                )
            }
            "readmeComponent" => self.v["readmeComponent"]
                .as_str()
                .and_then(comp)
                .unwrap_or_else(Out::null),
            _ => JsonObj {
                ty: "Lane",
                v: self.v.clone(),
                nested: LANE_NESTED,
            }
            .field(name, args)?,
        })
    }
}

const LANE_NESTED: &[(&str, &str)] = &[
    ("id", "LaneId"),
    ("createdBy", "LaneOwner"),
    ("laneComponentIds", "ComponentID"),
];

/// main as the UI's default lane: the workspace's components at main's heads (a tag when tagged)
fn default_lane(ui: &Arc<Ui>) -> Out {
    let snap = ui.model.snapshot();
    let ids: Vec<Value> = snap
        .comps
        .iter()
        .filter_map(|c| {
            let m = c.model.as_ref()?;
            let head = m.head()?;
            let version = m.tag_of(&head).unwrap_or(head);
            Some(json!({ "name": c.id.name, "scope": c.id.scope, "version": version }))
        })
        .collect();
    let v = json!({
        "id": { "name": crate::heads::DEFAULT_LANE, "scope": snap.scope_name },
        "hash": "",
        "createdAt": null,
        "createdBy": { "name": null, "email": null, "profileImage": null, "displayName": null, "username": null },
        "readmeComponent": null,
        "laneComponentIds": ids,
    });
    Out::obj(LaneObj { ui: ui.clone(), v })
}

impl Obj for Lanes {
    fn typename(&self) -> &str {
        "Lanes"
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        let (lanes, current) = crate::lanes::list(&self.ui.model.ws, false)?;
        Ok(match name {
            "id" => "lanes".into(),
            "list" => {
                let ids: Option<Vec<String>> =
                    args.get("ids").and_then(|v| v.as_array()).map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    });
                let search = args
                    .get("search")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_lowercase();
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|l| l as usize)
                    .unwrap_or(usize::MAX);
                // local lanes, newest first, then main
                let mut local: Vec<&LaneInfo> = lanes.iter().filter(|l| l.id.is_some()).collect();
                let date = |l: &LaneInfo| {
                    l.log["date"]
                        .as_str()
                        .and_then(|d| d.parse::<u64>().ok())
                        .or_else(|| l.log["date"].as_u64())
                        .unwrap_or(0)
                };
                local.sort_by_key(|l| std::cmp::Reverse(date(l)));
                let wanted = |name: &str| {
                    ids.as_ref().is_none_or(|ids| {
                        ids.iter()
                            .any(|i| i == name || i.rsplit('/').next() == Some(name))
                    })
                };
                let matches =
                    |text: String| search.is_empty() || text.to_lowercase().contains(&search);
                let mut items: Vec<Out> = local
                    .into_iter()
                    .filter(|l| wanted(&l.name()) || l.id.as_ref().is_some_and(|i| wanted(&i.name)))
                    .filter(|l| {
                        matches(format!(
                            "{} {}",
                            l.name(),
                            l.log["username"].as_str().unwrap_or_default()
                        ))
                    })
                    .map(|l| lane(&self.ui, l, None))
                    .collect();
                if wanted(crate::heads::DEFAULT_LANE)
                    && matches(crate::heads::DEFAULT_LANE.to_string())
                {
                    items.push(default_lane(&self.ui));
                }
                Out::List(items.into_iter().skip(offset).take(limit).collect())
            }
            "current" => {
                match current.and_then(|c| lanes.iter().find(|l| l.id.as_ref() == Some(&c))) {
                    Some(l) => {
                        let in_ws: std::collections::HashSet<String> = self
                            .ui
                            .model
                            .snapshot()
                            .comps
                            .iter()
                            .map(|c| c.key())
                            .collect();
                        lane(&self.ui, l, Some(&in_ws))
                    }
                    // on main, main is the current lane (legacy getCurrentLaneId falls back to the default lane): the UI
                    // lists the workspace's components only while it views the current lane, so a null here left the
                    // components sidebar empty
                    None => default_lane(&self.ui),
                }
            }
            "default" => default_lane(&self.ui),
            other => return Err(anyhow!("Lanes.{other} isn't served by bitx yet")),
        })
    }
}
