//! A small GraphQL executor for the UI's queries: operations, fragments, inline fragments, aliases,
//! arguments with variables, @include/@skip and __typename. Resolvers are plain Rust objects (`Obj`);
//! a failing field is null plus an entry in `errors`, as GraphQL does.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use graphql_parser::query::{
    Definition, Directive, OperationDefinition, Selection, SelectionSet, TypeCondition,
    Value as GValue,
};
use serde_json::{Map, Value};

/// A resolved field: a JSON leaf (or a whole JSON subtree), an object to select from, or a list.
pub enum Out {
    Json(Value),
    Obj(Box<dyn Obj>),
    List(Vec<Out>),
}

impl Out {
    pub fn null() -> Out {
        Out::Json(Value::Null)
    }
    pub fn obj(o: impl Obj + 'static) -> Out {
        Out::Obj(Box::new(o))
    }
}

impl<T: Into<Value>> From<T> for Out {
    fn from(v: T) -> Out {
        Out::Json(v.into())
    }
}

pub type Args = Map<String, Value>;

pub trait Obj: Send {
    fn typename(&self) -> &str;
    /// the abstract types this object also is (fragments on an interface or a union apply)
    fn implements(&self, _ty: &str) -> bool {
        false
    }
    fn field(&self, name: &str, args: &Args) -> Result<Out>;
}

pub struct Response {
    pub data: Value,
    pub errors: Vec<String>,
}

impl Response {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("data".into(), self.data.clone());
        if !self.errors.is_empty() {
            m.insert(
                "errors".into(),
                Value::Array(
                    self.errors
                        .iter()
                        .map(|e| serde_json::json!({ "message": e }))
                        .collect(),
                ),
            );
        }
        Value::Object(m)
    }
}

pub enum OpKind {
    Query,
    Mutation,
    Subscription,
}

/// The selected operation of a document, with its fragments.
pub struct Operation<'a> {
    pub kind: OpKind,
    selection: &'a SelectionSet<'a, String>,
    fragments: HashMap<&'a str, (&'a str, &'a SelectionSet<'a, String>)>,
}

pub type Document<'a> = graphql_parser::query::Document<'a, String>;

pub fn parse(src: &str) -> Result<Document<'_>> {
    graphql_parser::parse_query::<String>(src).map_err(|e| anyhow!("{e}"))
}

pub fn operation<'a>(doc: &'a Document<'a>, name: Option<&str>) -> Result<Operation<'a>> {
    let mut fragments = HashMap::new();
    let mut ops = Vec::new();
    for d in &doc.definitions {
        match d {
            Definition::Fragment(f) => {
                let TypeCondition::On(on) = &f.type_condition;
                fragments.insert(f.name.as_str(), (on.as_str(), &f.selection_set));
            }
            Definition::Operation(op) => {
                let (n, kind, sel) = match op {
                    OperationDefinition::Query(q) => {
                        (q.name.as_deref(), OpKind::Query, &q.selection_set)
                    }
                    OperationDefinition::Mutation(m) => {
                        (m.name.as_deref(), OpKind::Mutation, &m.selection_set)
                    }
                    OperationDefinition::Subscription(s) => {
                        (s.name.as_deref(), OpKind::Subscription, &s.selection_set)
                    }
                    OperationDefinition::SelectionSet(s) => (None, OpKind::Query, s),
                };
                ops.push((n, kind, sel));
            }
        }
    }
    let pick = match name.filter(|n| !n.is_empty()) {
        Some(n) => ops
            .into_iter()
            .find(|(o, _, _)| *o == Some(n))
            .ok_or_else(|| anyhow!("unknown operation {n}"))?,
        None if ops.len() == 1 => ops.into_iter().next().unwrap(),
        None => {
            return Err(anyhow!(
                "the document has several operations: operationName is required"
            ))
        }
    };
    Ok(Operation {
        kind: pick.1,
        selection: pick.2,
        fragments,
    })
}

pub struct Exec<'a, 'b> {
    op: &'b Operation<'a>,
    vars: &'b Args,
    errors: Vec<String>,
}

pub fn execute(op: &Operation<'_>, vars: &Args, root: &dyn Obj) -> Response {
    VARIABLES.with(|v| *v.borrow_mut() = vars.clone());
    let mut ex = Exec {
        op,
        vars,
        errors: Vec::new(),
    };
    let data = ex.select(root, op.selection, "");
    Response {
        data,
        errors: ex.errors,
    }
}

impl<'a, 'b> Exec<'a, 'b> {
    fn value(&self, v: &GValue<'a, String>) -> Value {
        match v {
            GValue::Variable(n) => self.vars.get(n).cloned().unwrap_or(Value::Null),
            GValue::Int(i) => i.as_i64().map(Value::from).unwrap_or(Value::Null),
            GValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            GValue::String(s) => Value::String(s.clone()),
            GValue::Boolean(b) => Value::Bool(*b),
            GValue::Null => Value::Null,
            GValue::Enum(e) => Value::String(e.clone()),
            GValue::List(l) => Value::Array(l.iter().map(|x| self.value(x)).collect()),
            GValue::Object(o) => {
                Value::Object(o.iter().map(|(k, x)| (k.clone(), self.value(x))).collect())
            }
        }
    }

    fn included(&self, directives: &[Directive<'a, String>]) -> bool {
        directives.iter().all(|d| {
            let cond = || {
                d.arguments
                    .iter()
                    .find(|(n, _)| n == "if")
                    .map(|(_, v)| self.value(v))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            };
            match d.name.as_str() {
                "include" => cond(),
                "skip" => !cond(),
                _ => true,
            }
        })
    }

    fn applies(obj: &dyn Obj, on: &str) -> bool {
        obj.typename() == on || obj.implements(on)
    }

    fn select(&mut self, obj: &dyn Obj, set: &SelectionSet<'a, String>, path: &str) -> Value {
        let mut out = Map::new();
        self.collect(obj, set, path, &mut out);
        Value::Object(out)
    }

    fn collect(
        &mut self,
        obj: &dyn Obj,
        set: &SelectionSet<'a, String>,
        path: &str,
        out: &mut Map<String, Value>,
    ) {
        for item in &set.items {
            match item {
                Selection::Field(f) => {
                    if !self.included(&f.directives) {
                        continue;
                    }
                    let key = f.alias.as_ref().unwrap_or(&f.name).clone();
                    if f.name == "__typename" {
                        out.insert(key, Value::String(obj.typename().to_string()));
                        continue;
                    }
                    let args: Args = f
                        .arguments
                        .iter()
                        .map(|(n, v)| (n.clone(), self.value(v)))
                        .collect();
                    let here = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    let v = match obj.field(&f.name, &args) {
                        Ok(o) => self.complete(o, &f.selection_set, &here),
                        Err(e) => {
                            self.errors.push(format!("{here}: {e:#}"));
                            Value::Null
                        }
                    };
                    // a field selected twice (a fragment and the query) merges its sub-selections
                    match out.get_mut(&key) {
                        Some(prev) => merge(prev, v),
                        None => {
                            out.insert(key, v);
                        }
                    }
                }
                Selection::FragmentSpread(s) => {
                    if !self.included(&s.directives) {
                        continue;
                    }
                    if let Some((on, sel)) =
                        self.op.fragments.get(s.fragment_name.as_str()).copied()
                    {
                        if Self::applies(obj, on) {
                            self.collect(obj, sel, path, out);
                        }
                    }
                }
                Selection::InlineFragment(i) => {
                    if !self.included(&i.directives) {
                        continue;
                    }
                    let ok = match &i.type_condition {
                        Some(TypeCondition::On(on)) => Self::applies(obj, on),
                        None => true,
                    };
                    if ok {
                        self.collect(obj, &i.selection_set, path, out);
                    }
                }
            }
        }
    }

    fn complete(&mut self, o: Out, set: &SelectionSet<'a, String>, path: &str) -> Value {
        match o {
            Out::Json(v) => v,
            Out::Obj(obj) => self.select(obj.as_ref(), set, path),
            Out::List(items) => Value::Array(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(i, x)| self.complete(x, set, &format!("{path}[{i}]")))
                    .collect(),
            ),
        }
    }
}

/// a second selection of the same field into the first: objects key by key, lists item by item
fn merge(into: &mut Value, v: Value) {
    match (into, v) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, x) in b {
                match a.get_mut(&k) {
                    Some(prev) => merge(prev, x),
                    None => {
                        a.insert(k, x);
                    }
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (prev, x) in a.iter_mut().zip(b) {
                merge(prev, x);
            }
        }
        (slot, v) => *slot = v,
    }
}

thread_local! {
    /// the executing request's variables (a few resolvers answer by them, as Bit's do)
    static VARIABLES: std::cell::RefCell<Args> = std::cell::RefCell::new(Args::new());
}

/// a variable of the request being executed
pub fn variable(name: &str) -> Option<Value> {
    VARIABLES.with(|v| v.borrow().get(name).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Root;
    struct Item(i64);
    impl Obj for Root {
        fn typename(&self) -> &str {
            "Query"
        }
        fn field(&self, name: &str, args: &Args) -> Result<Out> {
            match name {
                "items" => Ok(Out::List(
                    (0..args["n"].as_i64().unwrap_or(0))
                        .map(|i| Out::obj(Item(i)))
                        .collect(),
                )),
                "fail" => Err(anyhow!("nope")),
                _ => Ok(Out::null()),
            }
        }
    }
    impl Obj for Item {
        fn typename(&self) -> &str {
            "Item"
        }
        fn implements(&self, ty: &str) -> bool {
            ty == "Node"
        }
        fn field(&self, name: &str, _: &Args) -> Result<Out> {
            Ok(match name {
                "n" => self.0.into(),
                "label" => format!("#{}", self.0).into(),
                _ => Out::null(),
            })
        }
    }

    #[test]
    fn fragments_aliases_variables_and_errors() {
        let src = "query Q($n: Int) { list: items(n: $n) { ...F ... on Node { label } extra: label @skip(if: true) __typename } fail }
                   fragment F on Item { n }";
        let doc = parse(src).unwrap();
        let op = operation(&doc, Some("Q")).unwrap();
        let r = execute(&op, json!({ "n": 2 }).as_object().unwrap(), &Root);
        assert_eq!(
            r.data,
            json!({ "list": [{ "n": 0, "label": "#0", "__typename": "Item" }, { "n": 1, "label": "#1", "__typename": "Item" }], "fail": null })
        );
        assert_eq!(r.errors, vec!["fail: nope".to_string()]);
    }
}
