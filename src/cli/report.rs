//! JSON shapes shared by every command. Lists are sorted so output depends
//! only on the inputs, not on the order a request lists them in.

use std::collections::BTreeMap;

use litze::{Candidate, Change, Conflict, Edit};
use serde_json::{Map, Value, json};

/// An edit as `{path, op, content?}`.
pub fn edit(path: &str, edit: &Edit, with_content: bool) -> Value {
    let mut row = Map::new();
    row.insert("path".into(), json!(path));
    if let Edit::Write(blob) = edit {
        row.insert("op".into(), json!("write"));
        if with_content {
            row.insert("content".into(), json!(String::from_utf8_lossy(blob)));
        }
    } else {
        row.insert("op".into(), json!("delete"));
    }
    Value::Object(row)
}

/// A selected change with its identities.
pub fn change(change: &Change) -> Value {
    json!({
        "name": change.name(),
        "change_id": change.change_id().to_string(),
        "revision_id": change.revision_id().to_string(),
        "renames": change.renames().map(|(from, to)| json!({"from": from, "to": to})).collect::<Vec<_>>(),
        "edits": change
            .edits()
            .map(|(path, e)| edit(path, e, false))
            .collect::<Vec<_>>(),
    })
}

/// Every selected change, sorted by name.
pub fn changes(changes: &[Change]) -> Value {
    let mut sorted: Vec<&Change> = changes.iter().collect();
    sorted.sort_by(|a, b| a.name().cmp(b.name()));
    Value::Array(sorted.into_iter().map(change).collect())
}

/// A composed candidate.
pub fn candidate(candidate: &Candidate) -> Value {
    json!({
        "id": candidate.id().to_string(),
        "changes": candidate.changes().collect::<Vec<_>>(),
        "edits": candidate
            .edits()
            .map(|(path, e)| edit(path, e, true))
            .collect::<Vec<_>>(),
    })
}

/// A conflict whose sides carry each participant's revision, sorted by change.
pub fn conflict(
    conflict: &Conflict,
    revisions: &BTreeMap<String, String>,
    base: &litze::Snapshot,
) -> Value {
    let sides: Vec<Value> = conflict
        .sides
        .iter()
        .enumerate()
        .map(|(index, (name, e))| {
            let mut row = edit(&conflict.path, e, true);
            if let Value::Object(map) = &mut row {
                map.remove("path");
                map.insert("change".into(), json!(name));
                map.insert("revision".into(), json!(revisions.get(name)));
                if let Some(file) = conflict
                    .file()
                    .or_else(|| conflict.occupants().get(index).copied().flatten())
                {
                    map.insert("file_id".into(), json!(file.to_string()));
                    // One contributor can supply both the original occupant
                    // and an incoming file. Only the latter moved here.
                    if let Some((_, to)) = conflict
                        .moves()
                        .iter()
                        .find(|(side, to)| side == name && base.file_id(to) != Some(file))
                    {
                        map.insert("to".into(), json!(to));
                    }
                }
            }
            row
        })
        .collect();
    json!({
        "path": conflict.path,
        "kind": conflict.kind.to_string(),
        "id": conflict.id().to_string(),
        "sides": sides,
    })
}

/// The current participants of a conflict, as a resolution expects them.
pub fn participants(
    conflict: &Conflict,
    revisions: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    conflict
        .sides
        .iter()
        .map(|(name, _)| {
            (
                name.clone(),
                revisions.get(name).cloned().unwrap_or_default(),
            )
        })
        .collect()
}
