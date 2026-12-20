//! Operator-chosen Morrow policies that select one named check.
//!
//! A trusted operator supplies a [`Selector`]: a single-file Morrow script,
//! the host capabilities it is granted, its fuel and memory budget, and a
//! registry of named [`Recipe`]s. The script only returns the
//! name of one registry entry. It cannot construct recipes, reach the
//! deployment or change the candidate. Every failure, including an unknown
//! name, a denied capability or an exhausted budget, ends before any check
//! runs.
//!
//! The outcome is a [`Record`] of the exact policy inputs. Its identity is
//! bound into the resulting [`Plan`], so any change to the
//! script, grants, limits or registry changes the plan identity even when the
//! script selects the same check. [`replay`] re-evaluates a record offline;
//! it never authorizes execution.

mod runtime;

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use litze::{BlobId, Candidate, CandidateId, Snapshot};
use serde::{Deserialize, Serialize};

use crate::{Plan, Recipe};

/// Format 1 also fixes the host ABI, compiler defaults, absence of standard
/// modules and the 64-frame VM limit. Review these when changing features
/// or bumping Morrow. A change to replay semantics needs a new format.
const FORMAT: u32 = 1;

/// Derivation context of [`Record::id`]. Bump the version on any encoding change.
const RECORD_CONTEXT: &str = "litze-ci 2026-12-20 policy selection v1";

/// Grant that exposes `extern fn changed(path: String) -> Bool`.
const CHANGED: &str = "changed";

/// Grant that exposes `extern fn revision_count() -> Int`.
const REVISION_COUNT: &str = "revision_count";

/// The largest accepted policy source in bytes.
const MAX_SOURCE: usize = 16 * 1024;

/// The largest accepted fuel budget.
const MAX_FUEL: u64 = 1_000_000;

/// The largest accepted logical memory budget in bytes.
const MAX_MEMORY: u64 = 8 * 1024 * 1024;

/// The largest accepted compact JSON record in bytes.
const MAX_RECORD: usize = 4 * 1024 * 1024;

/// The most changed paths a record may carry.
const MAX_PATHS: usize = 10_000;

/// The longest accepted check name.
const MAX_NAME: usize = 64;

/// A trusted operator's policy and the registry it selects from.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    /// Single-file Morrow source exporting `pub fn select() -> String`.
    pub source: String,
    /// Host capabilities granted to the script: `changed`, `revision_count`.
    pub grants: BTreeSet<String>,
    /// Deterministic fuel budget, `1..=1_000_000`.
    pub fuel: u64,
    /// Logical memory budget in bytes, `1..=8_388_608`.
    pub memory: u64,
    /// Named checks the script may select from.
    pub checks: BTreeMap<String, Recipe>,
}

/// The exact inputs and outcome of one policy evaluation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The record format, currently 1.
    pub format: u32,
    /// The Morrow engine version that evaluated the policy.
    pub engine: String,
    /// The complete selector, including the recipe registry.
    pub selector: Selector,
    /// The candidate the policy was evaluated for.
    pub candidate: CandidateId,
    /// Sorted, unique changed paths; empty unless `changed` was granted.
    pub paths: Vec<String>,
    /// Composed revisions; 0 unless `revision_count` was granted.
    pub revisions: u32,
    /// The selected check name.
    pub selected: String,
    /// Deterministic fuel the evaluation used.
    pub fuel_used: u64,
    /// Domain-separated BLAKE3 digest of every other field.
    pub id: BlobId,
}

// The compact record appends ,"id":"<64 hex digits>" before the closing
// brace. Stop serialization at the remaining budget, including on replay.
const COVERED_LIMIT: usize = MAX_RECORD - (br#","id":"""#.len() + 64);

struct Encoding {
    hash: io::BufWriter<blake3::Hasher>,
    remaining: usize,
}

impl io::Write for Encoding {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(invalid("selection record exceeds the 4 MiB limit"));
        }
        let n = self.hash.write(bytes)?;
        self.remaining -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.hash.flush()
    }
}

/// Encode the inputs once before calling the VM. Leave the JSON object
/// open so adding the result never requires a second pass over the registry.
fn encode_inputs(
    selector: &Selector,
    candidate: CandidateId,
    paths: &[String],
    revisions: u32,
    result: impl FnOnce() -> io::Result<(String, u64)>,
) -> io::Result<(BlobId, String, u64)> {
    use serde::ser::{SerializeStruct, Serializer};
    let mut bytes = Encoding {
        hash: io::BufWriter::new(blake3::Hasher::new_derive_key(RECORD_CONTEXT)),
        remaining: COVERED_LIMIT,
    };
    let mut encoder = serde_json::Serializer::new(&mut bytes);
    let mut fields = encoder
        .serialize_struct("Record", 8)
        .map_err(invalid_json)?;
    fields
        .serialize_field("format", &FORMAT)
        .map_err(invalid_json)?;
    fields
        .serialize_field("engine", morrow::VERSION)
        .map_err(invalid_json)?;
    fields
        .serialize_field("selector", selector)
        .map_err(invalid_json)?;
    fields
        .serialize_field("candidate", &candidate)
        .map_err(invalid_json)?;
    fields
        .serialize_field("paths", paths)
        .map_err(invalid_json)?;
    fields
        .serialize_field("revisions", &revisions)
        .map_err(invalid_json)?;
    let (selected, fuel_used) = result()?;
    fields
        .serialize_field("selected", &selected)
        .map_err(invalid_json)?;
    fields
        .serialize_field("fuel_used", &fuel_used)
        .map_err(invalid_json)?;
    fields.end().map_err(invalid_json)?;
    let hash = bytes
        .hash
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)?;
    let id = BlobId::from_bytes(hash.finalize().into());
    Ok((id, selected, fuel_used))
}

fn invalid_json(error: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error)
}

impl Record {
    // Format and engine are checked against this build before replay.
    fn digest(&self) -> io::Result<BlobId> {
        let (id, _, _) = encode_inputs(
            &self.selector,
            self.candidate,
            &self.paths,
            self.revisions,
            || Ok((self.selected.clone(), self.fuel_used)),
        )?;
        Ok(id)
    }
}

/// Evaluates `selector` for `candidate` and freezes the selected check.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidInput`] for an invalid selector, too many
/// changed paths, an oversized record, an unknown selected name or an invalid
/// selected recipe, and the runtime's error for a rejected script, a denied
/// capability, an exhausted budget or a trap. No check runs on error.
pub fn select(candidate: &Candidate, selector: &Selector) -> io::Result<(Plan, Record)> {
    validate(selector)?;
    let mut paths = Vec::new();
    if selector.grants.contains(CHANGED) {
        let mut bytes = 0usize;
        for (path, _) in candidate.edits() {
            bytes = bytes.saturating_add(path.len());
            if paths.len() == MAX_PATHS || bytes > MAX_RECORD {
                return Err(invalid("changed paths exceed the policy record limit"));
            }
            paths.push(path.to_owned());
        }
    }
    let revisions = if selector.grants.contains(REVISION_COUNT) {
        u32::try_from(candidate.revisions().count())
            .map_err(|_| invalid("too many composed revisions for a policy"))?
    } else {
        0
    };
    let record = evaluate(candidate.id(), paths, revisions, selector)?;
    let recipe = selected_recipe(&record)?;
    let plan = Plan::selected(candidate.id(), candidate.materialize(), recipe, record.id)?;
    Ok((plan, record))
}

/// Evaluates `selector` for a baseline snapshot and freezes the selected
/// check. The policy sees no changed paths and zero revisions.
///
/// # Errors
///
/// As for [`select`].
pub fn select_snapshot(snapshot: &Snapshot, selector: &Selector) -> io::Result<(Plan, Record)> {
    validate(selector)?;
    let record = evaluate(CandidateId::for_snapshot(snapshot), Vec::new(), 0, selector)?;
    let recipe = selected_recipe(&record)?;
    let plan = Plan::selected(record.candidate, snapshot.clone(), recipe, record.id)?;
    Ok((plan, record))
}

/// Re-evaluates a record offline from its recorded inputs and checks every
/// field, including format, engine and identity.
///
/// A successful replay only shows the record is consistent. It never
/// authorizes a plan or runs a check.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidData`] for a record that does not match
/// this format, engine, identity or a fresh evaluation, and
/// [`io::ErrorKind::InvalidInput`] or the runtime's error for invalid inputs.
pub fn replay(record: &Record) -> io::Result<()> {
    if record.format != FORMAT {
        return Err(malformed(format!(
            "unsupported selection record format {}; expected {FORMAT}",
            record.format
        )));
    }
    if record.engine != morrow::VERSION {
        return Err(malformed(format!(
            "selection record was evaluated by Morrow {}, not {}",
            record.engine,
            morrow::VERSION
        )));
    }
    validate(&record.selector)?;
    check_paths(&record.paths)?;
    if !record.selector.grants.contains(CHANGED) && !record.paths.is_empty() {
        return Err(malformed("record carries paths without the changed grant"));
    }
    if !record.selector.grants.contains(REVISION_COUNT) && record.revisions != 0 {
        return Err(malformed(
            "record carries a revision count without the revision_count grant",
        ));
    }
    check_name(&record.selected)?;
    record
        .selector
        .checks
        .get(&record.selected)
        .ok_or_else(|| {
            malformed(format!(
                "record selects unknown check {:?}",
                record.selected
            ))
        })?
        .validate_shape()
        .map_err(|error| malformed(error.to_string()))?;
    if record.digest()? != record.id {
        return Err(malformed(
            "selection record identity does not match its contents",
        ));
    }
    let (selected, fuel_used) = choose(&record.selector, &record.paths, record.revisions)?;
    if selected != record.selected {
        return Err(malformed(format!(
            "replay selected {:?}, record says {:?}",
            selected, record.selected
        )));
    }
    if fuel_used != record.fuel_used {
        return Err(malformed(format!(
            "replay used {} fuel, record says {}",
            fuel_used, record.fuel_used
        )));
    }
    Ok(())
}

/// Runs the validated selector and builds the record.
fn evaluate(
    candidate: CandidateId,
    paths: Vec<String>,
    revisions: u32,
    selector: &Selector,
) -> io::Result<Record> {
    // Candidate edits already arrive in path order. Replay verifies the
    // order before it reaches this point.
    check_paths(&paths)?;
    let (id, selected, fuel_used) = encode_inputs(selector, candidate, &paths, revisions, || {
        choose(selector, &paths, revisions)
    })?;
    Ok(Record {
        format: FORMAT,
        engine: morrow::VERSION.to_owned(),
        selector: selector.clone(),
        candidate,
        paths,
        revisions,
        selected,
        fuel_used,
        id,
    })
}

fn choose(selector: &Selector, paths: &[String], revisions: u32) -> io::Result<(String, u64)> {
    let (selected, fuel_used) = runtime::evaluate(
        &selector.source,
        &selector.grants,
        selector.fuel,
        selector.memory,
        paths,
        revisions,
    )?;
    check_name(&selected)?;
    if !selector.checks.contains_key(&selected) {
        return Err(invalid(format!(
            "policy selected unknown check {selected:?}"
        )));
    }
    Ok((selected, fuel_used))
}

fn selected_recipe(record: &Record) -> io::Result<Recipe> {
    record
        .selector
        .checks
        .get(&record.selected)
        .cloned()
        .ok_or_else(|| {
            invalid(format!(
                "policy selected unknown check {:?}",
                record.selected
            ))
        })
}

fn validate(selector: &Selector) -> io::Result<()> {
    if selector.source.len() > MAX_SOURCE {
        return Err(invalid(format!(
            "policy source is {} bytes, above the {MAX_SOURCE} byte limit",
            selector.source.len()
        )));
    }
    if !(1..=MAX_FUEL).contains(&selector.fuel) {
        return Err(invalid(format!(
            "policy fuel must be 1..={MAX_FUEL}, got {}",
            selector.fuel
        )));
    }
    if !(1..=MAX_MEMORY).contains(&selector.memory) {
        return Err(invalid(format!(
            "policy memory must be 1..={MAX_MEMORY} bytes, got {}",
            selector.memory
        )));
    }
    if let Some(grant) = selector
        .grants
        .iter()
        .find(|grant| !matches!(grant.as_str(), CHANGED | REVISION_COUNT))
    {
        return Err(invalid(format!(
            "unknown policy grant {grant:?}; expected {CHANGED:?} or {REVISION_COUNT:?}"
        )));
    }
    if selector.checks.is_empty() {
        return Err(invalid("policy check registry is empty"));
    }
    for name in selector.checks.keys() {
        check_name(name)?;
    }
    Ok(())
}

fn check_name(name: &str) -> io::Result<()> {
    if name.len() > MAX_NAME {
        return Err(invalid(format!(
            "check name has {} bytes, above the {MAX_NAME} byte limit",
            name.len()
        )));
    }
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "invalid check name {name:?}: use 1 to {MAX_NAME} ASCII letters, digits, '-' or '_'"
        )))
    }
}

fn check_paths(paths: &[String]) -> io::Result<()> {
    if paths.len() > MAX_PATHS {
        return Err(malformed(format!(
            "record carries {} paths, above the {MAX_PATHS} path limit",
            paths.len()
        )));
    }
    if paths.windows(2).any(|pair| pair.first() >= pair.get(1)) {
        return Err(malformed("record paths are not sorted and unique"));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn malformed(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_recomputes_the_choice_even_when_the_digest_matches() -> io::Result<()> {
        let recipe = Recipe::File {
            path: "routing".into(),
            contains: vec!["order".into()],
            excludes: vec![],
        };
        let selector = Selector {
            source: r#"pub fn select() -> String { "retry" }"#.into(),
            grants: BTreeSet::new(),
            fuel: 10_000,
            memory: 1024 * 1024,
            checks: [("basic".into(), recipe.clone()), ("retry".into(), recipe)].into(),
        };
        let (_, mut record) = select_snapshot(&Snapshot::new([("routing", "order")]), &selector)?;
        record.selected = "basic".into();
        record.id = record.digest()?;
        assert!(replay(&record).is_err());
        record.selected = "retry".into();
        record.fuel_used += 1;
        record.id = record.digest()?;
        assert!(replay(&record).is_err());
        record.fuel_used -= 1;
        record.selector.checks.insert(
            "retry".into(),
            Recipe::File {
                path: "../routing".into(),
                contains: vec!["order".into()],
                excludes: vec![],
            },
        );
        record.id = record.digest()?;
        let Err(err) = replay(&record) else {
            return Err(io::Error::other("accepted an invalid recipe"));
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("unsafe"));
        Ok(())
    }
}
