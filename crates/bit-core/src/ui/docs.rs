//! `getDocs`: the component's API docs - the first entry of the Version's `docs` (its main file's JSDoc).

use serde_json::{json, Value};

use super::gql::Out;
use super::model::Comp;
use super::schema::JsonObj;

pub fn empty() -> Out {
    Out::obj(JsonObj {
        ty: "ReactDocs",
        v: json!({ "abstract": "", "filePath": "", "properties": [] }),
        nested: &[],
    })
}

pub fn docs(c: &Comp) -> Out {
    let Some(d) = c.value["docs"].as_array().and_then(|a| a.first()) else {
        return empty();
    };
    let props: Vec<Value> = d["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| json!({ "name": p["name"], "description": p["description"], "required": p["required"], "type": p["type"], "defaultValue": p["defaultValue"] }))
        .collect();
    let v = json!({ "abstract": d["description"].as_str().unwrap_or_default(), "filePath": d["filePath"].as_str().unwrap_or_default(), "properties": props });
    Out::obj(JsonObj {
        ty: "ReactDocs",
        v,
        nested: &[("properties", "PropDoc")],
    })
}
