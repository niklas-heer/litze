//! The versioned JSON request an agent sends on standard input.

use std::collections::{BTreeMap, BTreeSet};

use litze::{Change, Snapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::checks::CheckSpec;
use super::{FORMAT_VERSION, Failure};

/// One scenario: a base file map, named edits and what to do with them.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Request format version. Only [`FORMAT_VERSION`] is accepted.
    pub version: u64,
    /// The shared base, as path to UTF-8 content.
    #[serde(deserialize_with = "unique_strings")]
    pub base: BTreeMap<String, String>,
    /// Every named change, each made against `base`.
    pub changes: Vec<ChangeSpec>,
    /// Names of the changes to combine. Defaults to every change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<Vec<String>>,
    /// Built-in checks to run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckSpec>,
    /// Decisions for conflicts, each bound to the participants' revisions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolutions: Vec<ResolutionSpec>,
    /// The candidate ID the caller expects. A different result is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_candidate: Option<String>,
}

/// A named change: edits applied in order to a fresh workspace.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeSpec {
    /// Unique change name, such as `agent-a`.
    pub name: String,
    /// Edits, applied in order.
    pub edits: Vec<EditSpec>,
}

/// One workspace edit.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum EditSpec {
    /// Create or replace a file.
    Write {
        /// The file.
        path: String,
        /// The new UTF-8 content.
        content: String,
    },
    /// Remove an existing file.
    Delete {
        /// The file.
        path: String,
    },
    /// Move an existing file, keeping its identity.
    Rename {
        /// The current path.
        from: String,
        /// The new path.
        to: String,
    },
}

/// A conflict decision. It applies only while every participant still has
/// the listed revision.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResolutionSpec {
    /// The conflict, including the base and the exact participants.
    pub conflict: litze::ConflictId,
    /// Which of the contributor's files should occupy a contested path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<litze::FileId>,
    /// The contested path.
    pub path: String,
    /// The change whose edit wins.
    pub choose: String,
    /// Every participant's change name mapped to its revision ID.
    #[serde(deserialize_with = "unique_strings")]
    pub revisions: BTreeMap<String, String>,
}

impl ResolutionSpec {
    pub fn resolve(
        &self,
        conflict: &litze::Conflict,
    ) -> Result<litze::Resolution, litze::ResolveError> {
        match self.file_id {
            Some(file) => conflict.choose_file(&self.choose, file),
            None => conflict.choose(&self.choose),
        }
    }
}

/// The base and the selected changes, built from a request.
pub struct Scenario {
    pub base: Snapshot,
    /// Selected changes, sorted by name.
    pub changes: Vec<Change>,
}

impl Scenario {
    /// Each selected change's name mapped to its revision ID.
    pub fn revisions(&self) -> BTreeMap<String, String> {
        self.changes
            .iter()
            .map(|change| (change.name().to_string(), change.revision_id().to_string()))
            .collect()
    }
}

// A plain map silently keeps the last value when two entries share a key.
// Reject ambiguous file contents and conflicting participant revisions.
fn unique_strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("a mapping of unique names to strings")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> Result<Self::Value, M::Error> {
            let mut values = BTreeMap::new();
            while let Some((name, value)) = map.next_entry::<String, String>()? {
                if values.insert(name, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate map entry"));
                }
            }
            Ok(values)
        }
    }
    deserializer.deserialize_map(Unique)
}

/// Parse directly into the request so duplicate fields remain visible.
/// On errors, check for a newer protocol before diagnosing a schema mismatch.
pub fn parse(text: &str) -> Result<Request, Failure> {
    let found = match serde_json::from_str::<Request>(text) {
        Ok(request) if request.version == FORMAT_VERSION => return Ok(request),
        Ok(request) => json!(request.version),
        Err(err) => {
            let value: Value = serde_json::from_str(text).map_err(|syntax| {
                Failure::input(
                    "invalid-json",
                    format!("request is not valid JSON: {syntax}"),
                )
            })?;
            match value.get("version") {
                Some(version) if version.as_u64() != Some(FORMAT_VERSION) => version.clone(),
                _ => return Err(invalid(format!("invalid request: {err}"))),
            }
        }
    };
    Err(Failure::input(
        "unsupported-version",
        format!("request version {found} is not supported. Use {FORMAT_VERSION}"),
    )
    .with_details(json!({ "supported": [FORMAT_VERSION], "found": found })))
}

/// Builds the base snapshot and the selected changes.
pub fn build(request: &Request) -> Result<Scenario, Failure> {
    if request.base.contains_key("") {
        return Err(invalid("base contains an empty path".to_string()));
    }
    let base = Snapshot::new(request.base.iter());
    let mut known = BTreeSet::new();
    for spec in &request.changes {
        if spec.name.is_empty() {
            return Err(invalid("a change has an empty name".to_string()));
        }
        if !known.insert(spec.name.as_str()) {
            return Err(invalid(format!("change {} is defined twice", spec.name)));
        }
    }

    let selected: BTreeSet<&str> = match &request.select {
        None => known.clone(),
        Some(names) => {
            let mut selected = BTreeSet::new();
            for name in names {
                if !known.contains(name.as_str()) {
                    return Err(invalid(format!("selected change {name} is not defined")));
                }
                if !selected.insert(name.as_str()) {
                    return Err(invalid(format!("change {name} is selected twice")));
                }
            }
            selected
        }
    };
    if selected.is_empty() {
        return Err(invalid("select at least one change".to_string()));
    }

    let mut specs: Vec<&ChangeSpec> = request
        .changes
        .iter()
        .filter(|spec| selected.contains(spec.name.as_str()))
        .collect();
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    let changes = specs
        .into_iter()
        .map(|spec| freeze(&base, spec))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Scenario { base, changes })
}

fn freeze(base: &Snapshot, spec: &ChangeSpec) -> Result<Change, Failure> {
    let mut workspace = base.fork(spec.name.as_str());
    for (index, edit) in spec.edits.iter().enumerate() {
        let applied = match edit {
            EditSpec::Write { path, content } => {
                if path.is_empty() {
                    Err("path must not be empty".to_string())
                } else {
                    workspace.write(path, content);
                    Ok(())
                }
            }
            EditSpec::Delete { path } => workspace.delete(path).map_err(|err| err.to_string()),
            EditSpec::Rename { from, to } => {
                if to.is_empty() {
                    Err("path must not be empty".to_string())
                } else {
                    workspace.rename(from, to).map_err(|err| err.to_string())
                }
            }
        };
        applied.map_err(|err| {
            invalid(format!("change {} edit {index}: {err}", spec.name))
                .with_details(json!({ "change": spec.name, "edit": index }))
        })?;
    }
    Ok(workspace.change())
}

fn invalid(message: String) -> Failure {
    Failure::input("invalid-request", message)
}
