//! Frozen verification plans and their local execution.
//!
//! A [`Plan`] freezes one composed candidate, the complete snapshot it
//! materializes to and the operator's [`Recipe`]. Its [`PlanId`] is a
//! domain-separated BLAKE3 digest of the canonical compact JSON of all of
//! that input, so two plans with equal bytes but different provenance never
//! share an identity. Workers and delivery targets are not part of a plan.
//!
//! A plan may also carry a selection digest: the identity of the policy
//! record that chose its recipe. The digest enters the identity and the
//! worker request, so a stale or swapped selection never matches an approved
//! plan. Workers only check it; they never need the policy script. Unbound
//! plans omit the field and keep their original bytes and identity.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::str::FromStr;

use litze::id::ParseIdError;
use litze::{BlobId, Candidate, CandidateId, Snapshot, SnapshotRecord, TreeId, View};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The plan input format written by this version.
const FORMAT: u32 = 1;

/// Derivation context of [`PlanId`]. Bump the version on any encoding change.
const PLAN_CONTEXT: &str = "litze-ci 2026-12-20 plan v1";

/// Platforms a container recipe may name.
const PLATFORMS: [&str; 2] = ["linux/amd64", "linux/arm64"];

/// Identity of a plan: a BLAKE3 digest of its complete canonical input.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlanId([u8; 32]);

impl PlanId {
    /// The raw 32-byte digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The first 12 hex digits, for logs and terminals.
    #[must_use]
    pub fn short(&self) -> String {
        let mut text = self.to_string();
        text.truncate(12);
        text
    }

    fn derive(input: &[u8]) -> Self {
        Self(
            blake3::Hasher::new_derive_key(PLAN_CONTEXT)
                .update(input)
                .finalize()
                .into(),
        )
    }
}

impl fmt::Display for PlanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for PlanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PlanId({})", self.short())
    }
}

impl FromStr for PlanId {
    type Err = ParseIdError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // Every Litze identity shares one hex form; reuse its strict parser.
        BlobId::from_str(text)
            .map(|parsed| Self(*parsed.as_bytes()))
            .map_err(|_| ParseIdError { kind: "plan id" })
    }
}

impl Serialize for PlanId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PlanId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// What a worker does with a plan's snapshot to produce the tested artifact.
///
/// Recipes come from the trusted operator. They are validated whenever a
/// plan is built or decoded.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Recipe {
    /// Select one snapshot file as the artifact and assert byte substrings.
    /// Runs no code.
    File {
        /// The relative snapshot path of the artifact.
        path: String,
        /// Byte strings that must each occur in the file.
        contains: Vec<String>,
        /// Byte strings that must not occur in the file.
        excludes: Vec<String>,
    },
    /// Build in a local Podman image, then test the built bytes in a second
    /// container. The build's exact standard output is the artifact.
    Container {
        /// The full local image ID: 64 lowercase hex digits.
        image: String,
        /// `linux/amd64` or `linux/arm64`.
        platform: String,
        /// The build command; `build[0]` is an absolute path.
        build: Vec<String>,
        /// The test command; `test[0]` is an absolute path.
        test: Vec<String>,
    },
}

impl Recipe {
    fn validate(&self, snapshot: &Snapshot) -> io::Result<()> {
        self.validate_shape()?;
        if let Self::File { path, .. } = self {
            if snapshot.read(path).is_none() {
                return Err(invalid(format!(
                    "file recipe path {path:?} does not exist in the candidate snapshot"
                )));
            }
        }
        Ok(())
    }

    /// Check the recipe constraints that need no snapshot during offline replay.
    pub(crate) fn validate_shape(&self) -> io::Result<()> {
        match self {
            Self::File {
                path,
                contains,
                excludes,
            } => {
                check_path(path).map_err(|reason| {
                    invalid(format!("file recipe path {path:?} is unsafe: {reason}"))
                })?;
                if contains.is_empty() && excludes.is_empty() {
                    return Err(invalid(
                        "file recipe needs at least one `contains` or `excludes` term",
                    ));
                }
                if contains.iter().chain(excludes).any(String::is_empty) {
                    return Err(invalid("file recipe terms must not be empty"));
                }
                Ok(())
            }
            Self::Container {
                image,
                platform,
                build,
                test,
            } => {
                if image.len() != 64
                    || !image
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(invalid(format!(
                        "container image {image:?} must be a full local Podman image ID \
                         (64 lowercase hex digits, see `podman image inspect --format '{{{{.Id}}}}'`)"
                    )));
                }
                if !PLATFORMS.contains(&platform.as_str()) {
                    return Err(invalid(format!(
                        "container platform {platform:?} must be one of {}",
                        PLATFORMS.join(", ")
                    )));
                }
                check_argv("build", build)?;
                check_argv("test", test)
            }
        }
    }
}

fn check_argv(name: &str, argv: &[String]) -> io::Result<()> {
    let Some(program) = argv.first() else {
        return Err(invalid(format!(
            "container {name} command must not be empty"
        )));
    };
    if !program.starts_with('/') {
        return Err(invalid(format!(
            "container {name} program {program:?} must be an absolute path"
        )));
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(invalid(format!(
            "container {name} arguments must not contain NUL"
        )));
    }
    Ok(())
}

/// Checks one relative snapshot path.
fn check_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("empty path");
    }
    if path.starts_with('/') {
        return Err("leading slash");
    }
    if path.contains('\\') {
        return Err("backslash");
    }
    if path.contains('\0') {
        return Err("NUL byte");
    }
    for component in path.split('/') {
        match component {
            "" => return Err("empty component"),
            "." | ".." => return Err("`.` or `..` component"),
            _ => {}
        }
    }
    Ok(())
}

/// Checks every snapshot path and rejects a file that is also a directory.
fn check_paths(snapshot: &Snapshot) -> io::Result<()> {
    let paths: BTreeSet<&str> = snapshot.paths().into_iter().collect();
    for path in &paths {
        check_path(path)
            .map_err(|reason| invalid(format!("snapshot path {path:?} is unsafe: {reason}")))?;
        for (index, _) in path.match_indices('/') {
            let parent = path.get(..index).unwrap_or_default();
            if paths.contains(parent) {
                return Err(invalid(format!(
                    "snapshot path {parent:?} is both a file and the directory of {path:?}"
                )));
            }
        }
    }
    Ok(())
}

/// The complete input a plan identity covers.
#[derive(Serialize)]
struct Input<'a> {
    format: u32,
    candidate: CandidateId,
    snapshot: &'a SnapshotRecord,
    recipe: &'a Recipe,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection: Option<BlobId>,
}

/// The worker request: the identity followed by its full input.
#[derive(Serialize)]
struct WireOut<'a> {
    format: u32,
    plan: PlanId,
    candidate: CandidateId,
    snapshot: &'a SnapshotRecord,
    recipe: &'a Recipe,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection: Option<BlobId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireIn {
    format: u32,
    plan: PlanId,
    candidate: CandidateId,
    snapshot: SnapshotRecord,
    recipe: Recipe,
    /// Absent for unbound plans. An explicit `null` is rejected.
    #[serde(default, deserialize_with = "present")]
    selection: Option<BlobId>,
}

/// Deserializes a present selection, which must be a digest and not `null`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<BlobId>, D::Error> {
    BlobId::deserialize(deserializer).map(Some)
}

/// A frozen candidate snapshot plus the recipe that verifies it.
#[derive(Clone, Debug)]
pub struct Plan {
    id: PlanId,
    candidate: CandidateId,
    snapshot: Snapshot,
    recipe: Recipe,
    selection: Option<BlobId>,
}

impl Plan {
    /// Freezes `candidate` with `recipe`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] for an invalid recipe, an
    /// unsafe snapshot path or a plan whose encoding would exceed the wire
    /// limit.
    pub fn new(candidate: &Candidate, recipe: Recipe) -> io::Result<Self> {
        Self::freeze(
            candidate.id(),
            candidate.materialize(),
            recipe,
            None,
            crate::MAX_WIRE,
        )
    }

    /// Check the baseline itself, with no draft or conflict decision selected.
    ///
    /// # Errors
    ///
    /// As for [`Plan::new`], invalid inputs and oversized plans are rejected.
    pub fn from_snapshot(snapshot: &Snapshot, recipe: Recipe) -> io::Result<Self> {
        Self::freeze(
            CandidateId::for_snapshot(snapshot),
            snapshot.clone(),
            recipe,
            None,
            crate::MAX_WIRE,
        )
    }

    fn freeze(
        candidate: CandidateId,
        snapshot: Snapshot,
        recipe: Recipe,
        selection: Option<BlobId>,
        limit: usize,
    ) -> io::Result<Self> {
        let record = snapshot.to_record();
        let (plan, size) = Self::build(candidate, snapshot, &record, recipe, selection)?;
        if size > limit {
            return Err(invalid(format!(
                "plan encoding is {size} bytes, above the {limit} byte limit; \
                 verify a smaller snapshot"
            )));
        }
        Ok(plan)
    }

    fn build(
        candidate: CandidateId,
        snapshot: Snapshot,
        record: &SnapshotRecord,
        recipe: Recipe,
        selection: Option<BlobId>,
    ) -> io::Result<(Self, usize)> {
        check_paths(&snapshot)?;
        recipe.validate(&snapshot)?;
        let input = serde_json::to_vec(&Input {
            format: FORMAT,
            candidate,
            snapshot: record,
            recipe: &recipe,
            selection,
        })
        .map_err(io::Error::other)?;
        // WireOut is Input plus one fixed-width JSON field. Keep the
        // encoded-size boundary test in sync with both representations.
        let size = input.len() + br#""plan":"","#.len() + 64;
        Ok((
            Self {
                id: PlanId::derive(&input),
                candidate,
                snapshot,
                recipe,
                selection,
            },
            size,
        ))
    }

    fn wire(&self, record: &SnapshotRecord) -> io::Result<Vec<u8>> {
        serde_json::to_vec(&WireOut {
            format: FORMAT,
            plan: self.id,
            candidate: self.candidate,
            snapshot: record,
            recipe: &self.recipe,
            selection: self.selection,
        })
        .map_err(io::Error::other)
    }

    /// This plan's identity.
    #[must_use]
    pub const fn id(&self) -> PlanId {
        self.id
    }

    /// The frozen candidate.
    #[must_use]
    pub const fn candidate(&self) -> CandidateId {
        self.candidate
    }

    /// The tree identity of the frozen snapshot.
    #[must_use]
    pub const fn tree(&self) -> TreeId {
        self.snapshot.tree_id()
    }

    /// The complete frozen snapshot.
    #[must_use]
    pub const fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// The verification recipe.
    #[must_use]
    pub const fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    /// The policy record digest that selected this plan's recipe, if any.
    #[must_use]
    pub const fn selection(&self) -> Option<BlobId> {
        self.selection
    }

    // Bind the policy at construction. Materializing, validating and
    // hashing a provisional unbound plan first would double the work.
    #[cfg(any(test, feature = "morrow"))]
    pub(crate) fn selected(
        candidate: CandidateId,
        snapshot: Snapshot,
        recipe: Recipe,
        id: BlobId,
    ) -> io::Result<Self> {
        Self::freeze(candidate, snapshot, recipe, Some(id), crate::MAX_WIRE)
    }

    /// The canonical worker request.
    pub(crate) fn encode(&self) -> io::Result<Vec<u8>> {
        let bytes = self.wire(&self.snapshot.to_record())?;
        if bytes.len() > crate::MAX_WIRE {
            return Err(invalid(format!(
                "plan encoding is {} bytes, above the {} byte limit",
                bytes.len(),
                crate::MAX_WIRE
            )));
        }
        Ok(bytes)
    }

    /// Rebuilds a plan from a worker request, recomputing every identity and
    /// accepting only the exact canonical encoding.
    pub(crate) fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() > crate::MAX_WIRE {
            return Err(malformed(format!(
                "plan request is {} bytes, above the {} byte limit",
                bytes.len(),
                crate::MAX_WIRE
            )));
        }
        let wire: WireIn = serde_json::from_slice(bytes)
            .map_err(|error| malformed(format!("plan request is malformed: {error}")))?;
        if wire.format != FORMAT {
            return Err(malformed(format!(
                "plan request format {} is not supported; expected {FORMAT}",
                wire.format
            )));
        }
        let snapshot = Snapshot::from_record(&wire.snapshot)
            .map_err(|error| malformed(format!("plan snapshot is invalid: {error}")))?;
        let canonical = snapshot.to_record();
        if canonical != wire.snapshot {
            return Err(malformed("plan snapshot is not in canonical form"));
        }
        let (plan, _) = Self::build(
            wire.candidate,
            snapshot,
            &canonical,
            wire.recipe,
            wire.selection,
        )
        .map_err(|error| malformed(error.to_string()))?;
        if plan.id != wire.plan {
            return Err(malformed(format!(
                "plan request claims {} but its content is {}",
                wire.plan, plan.id
            )));
        }
        if plan.wire(&canonical)? != bytes {
            return Err(malformed("plan request is not canonically encoded"));
        }
        Ok(plan)
    }
}

/// Runs `plan` locally and returns the exact artifact that passed.
///
/// # Errors
///
/// Returns an error when the recipe fails, the artifact is empty or larger
/// than 8 MiB, or the container tooling is unavailable.
pub fn execute(plan: &Plan) -> io::Result<Vec<u8>> {
    let artifact = match &plan.recipe {
        Recipe::File {
            path,
            contains,
            excludes,
        } => check_file(plan, path, contains, excludes)?,
        Recipe::Container { .. } => crate::container::execute(plan)?,
    };
    check_artifact(&artifact)?;
    Ok(artifact)
}

fn check_file(
    plan: &Plan,
    path: &str,
    contains: &[String],
    excludes: &[String],
) -> io::Result<Vec<u8>> {
    let bytes = plan.snapshot.read(path).ok_or_else(|| {
        failed(format!(
            "plan {}: file {path:?} is missing from the snapshot",
            plan.id.short()
        ))
    })?;
    check_artifact(bytes)?;
    if let Some(term) = contains.iter().find(|term| !occurs(bytes, term.as_bytes())) {
        return Err(failed(format!(
            "plan {}: {path:?} does not contain {term:?}",
            plan.id.short()
        )));
    }
    if let Some(term) = excludes.iter().find(|term| occurs(bytes, term.as_bytes())) {
        return Err(failed(format!(
            "plan {}: {path:?} contains forbidden {term:?}",
            plan.id.short()
        )));
    }
    Ok(bytes.to_vec())
}

fn check_artifact(bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() {
        return Err(failed("artifact is empty"));
    }
    if bytes.len() > crate::MAX_ARTIFACT {
        return Err(failed(format!(
            "artifact is {} bytes, above the {} byte limit",
            bytes.len(),
            crate::MAX_ARTIFACT
        )));
    }
    Ok(())
}

fn occurs(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn malformed(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn failed(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
mod tests {
    use super::*;
    use litze::{Snapshot, compose};

    const IMAGE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn candidate_on(base: &Snapshot, name: &str, path: &str, content: &[u8]) -> Candidate {
        let mut work = base.fork(name);
        work.write(path, content);
        compose(base, &[work.change()]).expect("compose")
    }

    fn sample() -> Candidate {
        let base = Snapshot::new([("README.md", "hello"), ("src/lib.rs", "fn main() {}")]);
        candidate_on(&base, "ship", "dist/app.txt", b"release ok\n")
    }

    fn file_recipe() -> Recipe {
        Recipe::File {
            path: "dist/app.txt".into(),
            contains: vec!["release".into()],
            excludes: vec!["TODO".into()],
        }
    }

    fn container_recipe() -> Recipe {
        Recipe::Container {
            image: IMAGE.into(),
            platform: "linux/amd64".into(),
            build: vec!["/bin/sh".into(), "-c".into(), "cat README.md".into()],
            test: vec!["/bin/true".into()],
        }
    }

    fn plan() -> Plan {
        Plan::new(&sample(), file_recipe()).expect("plan")
    }

    fn json(plan: &Plan) -> serde_json::Value {
        serde_json::from_slice(&plan.encode().expect("encode")).expect("json")
    }

    fn reencode(value: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(value).expect("encode json")
    }

    fn kind(result: io::Result<Plan>) -> io::ErrorKind {
        result.expect_err("must fail").kind()
    }

    #[test]
    fn identity_is_stable_and_accessors_match() {
        let candidate = sample();
        let first = Plan::new(&candidate, file_recipe()).expect("plan");
        let second = Plan::new(&candidate, file_recipe()).expect("plan");
        assert_eq!(first.id(), second.id());
        assert_eq!(first.candidate(), candidate.id());
        assert_eq!(first.tree(), candidate.materialize().tree_id());
        assert_eq!(first.snapshot(), &candidate.materialize());
        assert_eq!(first.recipe(), &file_recipe());
    }

    #[test]
    fn recipe_changes_identity() {
        let candidate = sample();
        let base = Plan::new(&candidate, file_recipe()).expect("plan");
        let other = Recipe::File {
            path: "dist/app.txt".into(),
            contains: vec!["release ok".into()],
            excludes: vec!["TODO".into()],
        };
        let changed = Plan::new(&candidate, other).expect("plan");
        assert_ne!(base.id(), changed.id());
    }

    #[test]
    fn changed_provenance_with_identical_tree_changes_identity() {
        let base = Snapshot::new([("README.md", "hello")]);
        let one = candidate_on(&base, "alice", "dist/app.txt", b"release ok\n");
        let two = candidate_on(&base, "bob", "dist/app.txt", b"release ok\n");
        assert_ne!(one.id(), two.id());
        let first = Plan::new(&one, file_recipe()).expect("plan");
        let second = Plan::new(&two, file_recipe()).expect("plan");
        assert_eq!(first.tree(), second.tree());
        assert_eq!(
            execute(&first).expect("first"),
            execute(&second).expect("second")
        );
        assert_ne!(first.id(), second.id());
    }

    #[test]
    fn equal_bytes_with_different_file_identity_change_identity() {
        let with = Snapshot::new([("README.md", "hello"), ("dist/app.txt", "release ok\n")]);
        let without = Snapshot::new([("README.md", "hello")]);
        // Edits README in a base that already has the artifact.
        let one = candidate_on(&with, "ship", "README.md", b"bye");
        let mut work = without.fork("ship");
        work.write("README.md", "bye");
        work.write("dist/app.txt", "release ok\n");
        let two = compose(&without, &[work.change()]).expect("compose");
        let first = Plan::new(&one, file_recipe()).expect("plan");
        let second = Plan::new(&two, file_recipe()).expect("plan");
        assert_eq!(
            first.snapshot().paths(),
            second.snapshot().paths(),
            "same paths"
        );
        assert_ne!(first.tree(), second.tree());
        assert_ne!(first.id(), second.id());
    }

    #[test]
    fn encode_round_trips() {
        let plan = plan();
        let bytes = plan.encode().expect("encode");
        let decoded = Plan::decode(&bytes).expect("decode");
        assert_eq!(decoded.id(), plan.id());
        assert_eq!(decoded.candidate(), plan.candidate());
        assert_eq!(decoded.snapshot(), plan.snapshot());
        assert_eq!(decoded.recipe(), plan.recipe());
        assert_eq!(decoded.encode().expect("encode"), bytes);
        let container = Plan::new(&sample(), container_recipe()).expect("plan");
        let decoded = Plan::decode(&container.encode().expect("encode")).expect("decode");
        assert_eq!(decoded.id(), container.id());
    }

    #[test]
    fn decode_rejects_tampered_content() {
        let mut value = json(&plan());
        value["snapshot"]["files"][1]["content"]["text"] = "release ok, TODO\n".into();
        assert_eq!(
            kind(Plan::decode(&reencode(&value))),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn decode_rejects_tampered_recipe_and_candidate() {
        let plan = plan();
        let mut value = json(&plan);
        value["recipe"]["excludes"] = serde_json::json!([]);
        assert!(Plan::decode(&reencode(&value)).is_err());

        let mut value = json(&plan);
        value["candidate"] = plan.tree().to_string().into();
        let error = Plan::decode(&reencode(&value)).expect_err("candidate swap");
        assert!(error.to_string().contains("claims"), "{error}");
    }

    #[test]
    fn decode_rejects_replayed_identity() {
        let one = plan();
        let other = Plan::new(
            &sample(),
            Recipe::File {
                path: "README.md".into(),
                contains: vec!["hello".into()],
                excludes: vec![],
            },
        )
        .expect("plan");
        // Another plan's identity on this content.
        let mut value = json(&one);
        value["plan"] = other.id().to_string().into();
        assert!(Plan::decode(&reencode(&value)).is_err());
        // This plan's identity with another plan's recipe.
        let mut value = json(&one);
        value["recipe"] = json(&other)["recipe"].clone();
        assert!(Plan::decode(&reencode(&value)).is_err());
    }

    #[test]
    fn decode_rejects_non_canonical_and_malformed_requests() {
        let plan = plan();
        let bytes = plan.encode().expect("encode");
        let pretty = serde_json::to_vec_pretty(&json(&plan)).expect("pretty");
        let error = Plan::decode(&pretty).expect_err("pretty");
        assert!(error.to_string().contains("canonical"), "{error}");

        let truncated = bytes.get(..bytes.len() - 1).expect("slice");
        assert!(Plan::decode(truncated).is_err());
        assert!(Plan::decode(b"").is_err());
        let mut trailing = bytes.clone();
        trailing.extend_from_slice(b"{}");
        assert!(Plan::decode(&trailing).is_err());

        let mut value = json(&plan);
        value["extra"] = true.into();
        assert!(Plan::decode(&reencode(&value)).is_err());

        let mut value = json(&plan);
        value["format"] = 2.into();
        let error = Plan::decode(&reencode(&value)).expect_err("format");
        assert!(error.to_string().contains("format"), "{error}");

        // Hex content for UTF-8 bytes is valid but not canonical.
        let mut value = json(&plan);
        value["snapshot"]["files"][0]["content"] = serde_json::json!({ "hex": "68656c6c6f" });
        let error = Plan::decode(&reencode(&value)).expect_err("hex");
        assert!(error.to_string().contains("canonical"), "{error}");
    }

    #[test]
    fn decode_rejects_oversize_requests() {
        let big = vec![b' '; crate::MAX_WIRE + 1];
        let error = Plan::decode(&big).expect_err("oversize");
        assert!(error.to_string().contains("limit"), "{error}");
    }

    /// Builds a request with a correct identity for content `new` refuses.
    fn forged(candidate: CandidateId, snapshot: &Snapshot, recipe: &Recipe) -> Vec<u8> {
        let record = snapshot.to_record();
        let input = serde_json::to_vec(&Input {
            format: FORMAT,
            candidate,
            snapshot: &record,
            recipe,
            selection: None,
        })
        .expect("input");
        serde_json::to_vec(&WireOut {
            format: FORMAT,
            plan: PlanId::derive(&input),
            candidate,
            snapshot: &record,
            recipe,
            selection: None,
        })
        .expect("wire")
    }

    #[test]
    fn decode_revalidates_recipe_and_paths() {
        let candidate = sample();
        let snapshot = candidate.materialize();
        let bad = Recipe::File {
            path: "dist/app.txt".into(),
            contains: vec![String::new()],
            excludes: vec![],
        };
        let error = Plan::decode(&forged(candidate.id(), &snapshot, &bad)).expect_err("bad recipe");
        assert!(error.to_string().contains("empty"), "{error}");

        let unsafe_tree = Snapshot::new([("../escape", "x"), ("dist/app.txt", "release ok")]);
        let error = Plan::decode(&forged(candidate.id(), &unsafe_tree, &file_recipe()))
            .expect_err("unsafe");
        assert!(error.to_string().contains("unsafe"), "{error}");

        // The forger itself is sound: valid content decodes.
        Plan::decode(&forged(candidate.id(), &snapshot, &file_recipe())).expect("valid");
    }

    #[test]
    fn rejects_unsafe_snapshot_paths() {
        for bad in [
            "../x", "/abs", "a//b", "a\\b", "a\0b", ".", "a/./b", "a/../b", "", "a/",
        ] {
            let base = Snapshot::new([(bad, "x")]);
            let candidate = candidate_on(&base, "ship", "dist/app.txt", b"release ok");
            let error = Plan::new(&candidate, file_recipe()).expect_err(bad);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
            assert!(error.to_string().contains("unsafe"), "{bad:?}: {error}");
        }
    }

    #[test]
    fn rejects_file_directory_collisions() {
        let base = Snapshot::new([("dist", "file")]);
        let candidate = candidate_on(&base, "ship", "dist/app.txt", b"release ok");
        let error = Plan::new(&candidate, file_recipe()).expect_err("collision");
        assert!(error.to_string().contains("both a file"), "{error}");
        // Deeper ancestors collide too.
        let base = Snapshot::new([("a", "file"), ("dist/app.txt", "release ok")]);
        let candidate = candidate_on(&base, "ship", "a/b/c", b"x");
        assert!(Plan::new(&candidate, file_recipe()).is_err());
        // A shared name prefix is not a collision.
        let base = Snapshot::new([("dist.txt", "file")]);
        let candidate = candidate_on(&base, "ship", "dist/app.txt", b"release ok");
        Plan::new(&candidate, file_recipe()).expect("prefix only");
    }

    #[test]
    fn rejects_invalid_file_recipes() {
        let candidate = sample();
        let cases = [
            ("", vec!["x"], vec![]),
            ("../dist/app.txt", vec!["x"], vec![]),
            ("missing.txt", vec!["x"], vec![]),
            ("dist/app.txt", vec![], vec![]),
            ("dist/app.txt", vec![""], vec![]),
            ("dist/app.txt", vec!["release"], vec![""]),
        ];
        for (path, contains, excludes) in cases {
            let recipe = Recipe::File {
                path: path.into(),
                contains: contains.into_iter().map(String::from).collect(),
                excludes: excludes.into_iter().map(String::from).collect(),
            };
            assert_eq!(
                kind(Plan::new(&candidate, recipe)),
                io::ErrorKind::InvalidInput,
                "{path:?}"
            );
        }
        // Excludes alone are a valid assertion.
        let recipe = Recipe::File {
            path: "dist/app.txt".into(),
            contains: vec![],
            excludes: vec!["TODO".into()],
        };
        Plan::new(&candidate, recipe).expect("excludes only");
    }

    #[test]
    fn rejects_invalid_container_recipes() {
        let candidate = sample();
        let with = |change: fn(&mut Recipe)| {
            let mut recipe = container_recipe();
            change(&mut recipe);
            Plan::new(&candidate, recipe)
        };
        with(|_| {}).expect("valid container recipe");
        let cases: [fn(&mut Recipe); 9] = [
            |r| set_image(r, "alpine:3.22"),
            |r| set_image(r, &IMAGE.to_uppercase()),
            |r| set_image(r, &IMAGE[..63]),
            |r| set_platform(r, "linux/riscv64"),
            |r| set_platform(r, ""),
            |r| set_build(r, vec![]),
            |r| set_build(r, vec!["sh".into()]),
            |r| set_test(r, vec!["/bin/true".into(), "a\0b".into()]),
            |r| set_test(r, vec![]),
        ];
        for (index, case) in cases.into_iter().enumerate() {
            let error = with(case).expect_err("invalid");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "case {index}");
        }
    }

    fn set_image(recipe: &mut Recipe, value: &str) {
        if let Recipe::Container { image, .. } = recipe {
            *image = value.into();
        }
    }

    fn set_platform(recipe: &mut Recipe, value: &str) {
        if let Recipe::Container { platform, .. } = recipe {
            *platform = value.into();
        }
    }

    fn set_build(recipe: &mut Recipe, value: Vec<String>) {
        if let Recipe::Container { build, .. } = recipe {
            *build = value;
        }
    }

    fn set_test(recipe: &mut Recipe, value: Vec<String>) {
        if let Recipe::Container { test, .. } = recipe {
            *test = value;
        }
    }

    #[test]
    fn rejects_plans_over_the_wire_limit() {
        let base = Snapshot::new([("big.bin", vec![0xff_u8; 1024])]);
        let candidate = candidate_on(&base, "ship", "dist/app.txt", b"release ok");
        let length = Plan::new(&candidate, file_recipe())
            .unwrap()
            .encode()
            .unwrap()
            .len();
        let freeze = |limit| {
            Plan::freeze(
                candidate.id(),
                candidate.materialize(),
                file_recipe(),
                None,
                limit,
            )
        };
        assert!(freeze(length).is_ok());
        let error = freeze(length - 1).expect_err("too big");
        assert!(error.to_string().contains("limit"), "{error}");
    }

    #[test]
    fn executes_file_recipes() {
        let plan = plan();
        assert_eq!(execute(&plan).expect("pass"), b"release ok\n");
    }

    #[test]
    fn file_recipe_failures_return_no_artifact() {
        let candidate = sample();
        let missing = Recipe::File {
            path: "dist/app.txt".into(),
            contains: vec!["release".into(), "absent".into()],
            excludes: vec![],
        };
        let plan = Plan::new(&candidate, missing).expect("plan");
        let error = execute(&plan).expect_err("missing term");
        assert!(error.to_string().contains("absent"), "{error}");

        let forbidden = Recipe::File {
            path: "dist/app.txt".into(),
            contains: vec![],
            excludes: vec!["ok".into()],
        };
        let plan = Plan::new(&candidate, forbidden).expect("plan");
        let error = execute(&plan).expect_err("forbidden");
        assert!(error.to_string().contains("forbidden"), "{error}");
    }

    #[test]
    fn file_checks_match_binary_bytes() {
        let base = Snapshot::new([("README.md", "x")]);
        let candidate = candidate_on(&base, "ship", "out.bin", &[0xff, b'A', 0x00, b'B', 0xfe]);
        let recipe = |excludes: &str| Recipe::File {
            path: "out.bin".into(),
            contains: vec!["A\u{0}B".into()],
            excludes: vec![excludes.into()],
        };
        let plan = Plan::new(&candidate, recipe("C")).expect("plan");
        assert_eq!(
            execute(&plan).expect("pass"),
            [0xff, b'A', 0x00, b'B', 0xfe]
        );
        let plan = Plan::new(&candidate, recipe("B")).expect("plan");
        assert!(execute(&plan).is_err());
    }

    #[test]
    fn file_artifacts_must_be_nonempty_and_bounded() {
        let base = Snapshot::new([("README.md", "x")]);
        let empty = candidate_on(&base, "ship", "out.txt", b"");
        let recipe = Recipe::File {
            path: "out.txt".into(),
            contains: vec![],
            excludes: vec!["x".into()],
        };
        let plan = Plan::new(&empty, recipe.clone()).expect("plan");
        assert!(
            execute(&plan)
                .expect_err("empty")
                .to_string()
                .contains("empty")
        );

        let big = candidate_on(
            &base,
            "ship",
            "out.txt",
            &vec![b'a'; crate::MAX_ARTIFACT + 1],
        );
        let plan = Plan::new(&big, recipe.clone()).expect("plan");
        assert!(
            execute(&plan)
                .expect_err("big")
                .to_string()
                .contains("limit")
        );

        let exact = candidate_on(&base, "ship", "out.txt", &vec![b'a'; crate::MAX_ARTIFACT]);
        let plan = Plan::new(&exact, recipe).expect("plan");
        assert_eq!(execute(&plan).expect("fits").len(), crate::MAX_ARTIFACT);
    }

    #[test]
    fn recipe_json_is_tagged_and_strict() {
        let value = serde_json::to_value(file_recipe()).expect("json");
        assert_eq!(value["kind"], "file");
        let value = serde_json::to_value(container_recipe()).expect("json");
        assert_eq!(value["kind"], "container");
        let parsed: Recipe = serde_json::from_value(value).expect("parse");
        assert_eq!(parsed, container_recipe());
        let unknown = serde_json::json!({
            "kind": "file", "path": "a", "contains": ["x"], "excludes": [], "run": "sh"
        });
        assert!(serde_json::from_value::<Recipe>(unknown).is_err());
        let shell = serde_json::json!({ "kind": "shell", "command": "make" });
        assert!(serde_json::from_value::<Recipe>(shell).is_err());
    }

    #[test]
    fn plan_id_text_forms_round_trip() {
        let id = plan().id();
        let text = id.to_string();
        assert_eq!(text.len(), 64);
        assert_eq!(text.parse::<PlanId>().expect("parse"), id);
        assert_eq!(format!("{id:?}"), format!("PlanId({})", &text[..12]));
        let json = serde_json::to_string(&id).expect("json");
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<PlanId>(&json).expect("parse"), id);
        let error = text.to_uppercase().parse::<PlanId>().expect_err("upper");
        assert_eq!(error.kind, "plan id");
        assert!("abc".parse::<PlanId>().is_err());
    }

    const PINNED_ID: &str = "849947f4dd2d5007068606ed86a03bf5be0c608745c7474ccd64a3a4c3e12cc8";
    const PINNED_WIRE: &str = concat!(
        r#"{"format":1,"plan":"849947f4dd2d5007068606ed86a03bf5be0c608745c7474ccd64a3a4c3e12cc8","#,
        r#""candidate":"68dff54dad568cc1c9c5c1c1fe3982ac3ac5d5b086b264b9d8a0cbb27608e5cb","#,
        r#""snapshot":{"format":1,"tree":"20ae95f61082efe0a87996a10218c8da321be949c61970e3992d81b741028a98","#,
        r#""files":[{"path":"a.txt","file":"aead4b78bcb0a03ffffc268ef3108d11a5d3c8707d7bb01ec5a888dccb81ecd8","#,
        r#""blob":"0d90f28826c6cf29d390cd8e331f08cfbc8423f12c88d5e08f4eca059be7735e","content":{"text":"ok"}}]},"#,
        r#""recipe":{"kind":"file","path":"a.txt","contains":["ok"],"excludes":[]}}"#
    );

    fn pinned_plan() -> Plan {
        Plan::from_snapshot(
            &Snapshot::new([("a.txt", "ok")]),
            Recipe::File {
                path: "a.txt".into(),
                contains: vec!["ok".into()],
                excludes: vec![],
            },
        )
        .expect("plan")
    }

    fn digest(seed: u8) -> BlobId {
        BlobId::from_bytes([seed; 32])
    }

    fn bound(seed: u8) -> Plan {
        let plain = plan();
        Plan::selected(plain.candidate, plain.snapshot, plain.recipe, digest(seed)).expect("bind")
    }

    #[test]
    fn unbound_plans_keep_pinned_bytes_and_identity() {
        let plan = pinned_plan();
        assert_eq!(plan.selection(), None);
        assert_eq!(plan.id().to_string(), PINNED_ID);
        let bytes = plan.encode().expect("encode");
        assert_eq!(bytes, PINNED_WIRE.as_bytes());
        let decoded = Plan::decode(PINNED_WIRE.as_bytes()).expect("decode pinned");
        assert_eq!(decoded.id().to_string(), PINNED_ID);
        assert_eq!(decoded.selection(), None);
        // The shared fixture's identity predates selections too.
        assert_eq!(
            self::plan().id().to_string(),
            "b7e15b814aacb42fe2ad2e6af46f465d83d3943e6af5d20795209284c0ce0fa0"
        );
    }

    #[test]
    fn bound_plans_round_trip_with_a_distinct_identity() {
        let unbound = plan();
        let one = bound(1);
        let two = bound(2);
        assert_eq!(one.selection(), Some(digest(1)));
        assert_ne!(one.id(), unbound.id());
        assert_ne!(one.id(), two.id());
        assert_eq!(one.candidate(), unbound.candidate());
        assert_eq!(one.tree(), unbound.tree());
        assert_eq!(one.recipe(), unbound.recipe());
        assert_eq!(one.id(), bound(1).id(), "binding is deterministic");

        let bytes = one.encode().expect("encode");
        let text = String::from_utf8(bytes.clone()).expect("utf-8");
        assert!(
            text.ends_with(&format!(r#","selection":"{}"}}"#, digest(1))),
            "{text}"
        );
        let decoded = Plan::decode(&bytes).expect("decode");
        assert_eq!(decoded.id(), one.id());
        assert_eq!(decoded.selection(), Some(digest(1)));
        assert_eq!(decoded.encode().expect("encode"), bytes);
        assert_eq!(
            execute(&decoded).expect("run"),
            execute(&unbound).expect("run")
        );
    }

    #[test]
    fn decode_rejects_stale_swapped_missing_or_null_selections() {
        let one = bound(1);
        let unbound = plan();

        // A different selection under the bound identity.
        let mut value = json(&one);
        value["selection"] = digest(2).to_string().into();
        let error = Plan::decode(&reencode(&value)).expect_err("swapped");
        assert!(error.to_string().contains("claims"), "{error}");

        // Another bound plan's identity with this selection.
        let mut value = json(&one);
        value["plan"] = bound(2).id().to_string().into();
        assert!(Plan::decode(&reencode(&value)).is_err());

        // The selection dropped from a bound request.
        let mut value = json(&one);
        value.as_object_mut().expect("object").remove("selection");
        let error = Plan::decode(&reencode(&value)).expect_err("missing");
        assert!(error.to_string().contains("claims"), "{error}");

        // A selection attached to an unbound identity.
        let mut value = json(&unbound);
        value["selection"] = digest(1).to_string().into();
        let error = Plan::decode(&reencode(&value)).expect_err("stale");
        assert!(error.to_string().contains("claims"), "{error}");

        // Explicit null is not the same as absent.
        let mut value = json(&unbound);
        value["selection"] = serde_json::Value::Null;
        let error = Plan::decode(&reencode(&value)).expect_err("null");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("malformed"), "{error}");

        for bad in [
            serde_json::json!(""),
            serde_json::json!(digest(1).to_string().to_uppercase()),
            serde_json::json!(1),
            serde_json::json!([]),
        ] {
            let mut value = json(&one);
            value["selection"] = bad.clone();
            let error = Plan::decode(&reencode(&value)).expect_err("invalid selection");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{bad}: {error}");
        }
    }

    #[test]
    fn decode_requires_canonical_selection_order() {
        let one = bound(1);
        let bytes = one.encode().expect("encode");
        let text = String::from_utf8(bytes).expect("utf-8");
        let field = format!(r#","selection":"{}""#, digest(1));
        let moved = text.replacen(&field, "", 1).replacen(
            r#"{"format":1,"#,
            &format!(r#"{{"format":1{field},"#),
            1,
        );
        assert_ne!(moved, text);
        let error = Plan::decode(moved.as_bytes()).expect_err("reordered");
        assert!(error.to_string().contains("canonical"), "{error}");
    }

    #[test]
    fn bound_plans_respect_the_wire_limit() {
        let base = Snapshot::new([("big.bin", vec![0xff_u8; 1024])]);
        let candidate = candidate_on(&base, "ship", "dist/app.txt", b"release ok");
        let unbound = Plan::new(&candidate, file_recipe()).expect("plan");
        let bind = |limit| {
            Plan::freeze(
                unbound.candidate,
                unbound.snapshot.clone(),
                unbound.recipe.clone(),
                Some(digest(7)),
                limit,
            )
        };
        let length = bind(crate::MAX_WIRE)
            .expect("bind")
            .encode()
            .expect("encode")
            .len();
        assert_eq!(
            length,
            unbound.encode().expect("encode").len() + r#","selection":"""#.len() + 64
        );
        assert!(bind(length).is_ok());
        let error = bind(length - 1).expect_err("too big");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("limit"), "{error}");
    }
}
