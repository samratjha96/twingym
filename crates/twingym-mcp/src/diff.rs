//! Generic state capture and diff for `state_diff`. Rows are keyed by their
//! `id` field (or position when absent); nothing here knows about a service.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Resource rows per service, per table, at one clock reading.
#[derive(Clone, Debug, Default)]
pub struct Capture {
    pub clock: i64,
    pub services: BTreeMap<String, BTreeMap<String, Vec<Value>>>,
}

impl Capture {
    pub fn summary(&self) -> Value {
        let services: Map<String, Value> = self
            .services
            .iter()
            .map(|(svc, tables)| {
                let counts: Map<String, Value> = tables
                    .iter()
                    .map(|(t, rows)| (t.clone(), json!(rows.len())))
                    .collect();
                (svc.clone(), Value::Object(counts))
            })
            .collect();
        json!({"clock": self.clock, "rows": services})
    }
}

/// Diff `after` against `before`, limited to `service` when given. Only tables
/// with changes appear in the output.
pub fn diff(before: &Capture, after: &Capture, service: Option<&str>) -> Value {
    let empty = BTreeMap::new();
    let mut changes = Map::new();
    let (mut added_n, mut removed_n, mut changed_n) = (0, 0, 0);

    let mut names: Vec<&String> = before
        .services
        .keys()
        .chain(after.services.keys())
        .collect();
    names.sort();
    names.dedup();
    for svc in names
        .into_iter()
        .filter(|s| service.is_none_or(|f| f == s.as_str()))
    {
        let b_tables = before.services.get(svc).unwrap_or(&empty);
        let a_tables = after.services.get(svc).unwrap_or(&empty);
        let mut tables: Vec<&String> = b_tables.keys().chain(a_tables.keys()).collect();
        tables.sort();
        tables.dedup();
        let mut svc_changes = Map::new();
        for table in tables {
            let b = keyed(b_tables.get(table).map(Vec::as_slice).unwrap_or(&[]));
            let a = keyed(a_tables.get(table).map(Vec::as_slice).unwrap_or(&[]));
            let added: Vec<Value> = a
                .iter()
                .filter(|(k, _)| !b.contains_key(*k))
                .map(|(_, v)| (*v).clone())
                .collect();
            let removed: Vec<Value> = b
                .iter()
                .filter(|(k, _)| !a.contains_key(*k))
                .map(|(_, v)| (*v).clone())
                .collect();
            let changed: Vec<Value> = a
                .iter()
                .filter_map(|(k, new)| {
                    let old = b.get(k)?;
                    (old != new).then(|| json!({"id": k, "fields": field_changes(old, new)}))
                })
                .collect();
            if added.is_empty() && removed.is_empty() && changed.is_empty() {
                continue;
            }
            added_n += added.len();
            removed_n += removed.len();
            changed_n += changed.len();
            svc_changes.insert(
                table.clone(),
                json!({"added": added, "removed": removed, "changed": changed}),
            );
        }
        if !svc_changes.is_empty() {
            changes.insert(svc.clone(), Value::Object(svc_changes));
        }
    }

    json!({
        "clock": {"before": before.clock, "after": after.clock},
        "summary": {"added": added_n, "removed": removed_n, "changed": changed_n},
        "changes": changes,
    })
}

fn keyed(rows: &[Value]) -> BTreeMap<String, &Value> {
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let key = match row.get("id") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => format!("#{i}"),
                Some(other) => other.to_string(),
            };
            (key, row)
        })
        .collect()
}

fn field_changes(old: &Value, new: &Value) -> Value {
    let (Value::Object(o), Value::Object(n)) = (old, new) else {
        return json!({"before": old, "after": new});
    };
    let mut keys: Vec<&String> = o.keys().chain(n.keys()).collect();
    keys.sort();
    keys.dedup();
    let fields: Map<String, Value> = keys
        .into_iter()
        .filter(|k| o.get(*k) != n.get(*k))
        .map(|k| {
            let before = o.get(k).cloned().unwrap_or(Value::Null);
            let after = n.get(k).cloned().unwrap_or(Value::Null);
            (k.clone(), json!({"before": before, "after": after}))
        })
        .collect();
    Value::Object(fields)
}
