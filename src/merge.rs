//! Identity-based composition with explicit, reusable decisions.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::id::{Encoder, context, tag};
use crate::text;
use crate::{
    Blob, BlobId, Candidate, CandidateId, Change, ComposeError, Conflict, ConflictId, ConflictKind,
    DecisionId, Edit, FileId, FileOp, Resolution, RevisionId, Snapshot, StaleReason,
    StaleResolution, Stored, TreeId,
};

type Side<'a> = (&'a Change, &'a FileOp);

/// Where a file ends up. Borrows from the inputs, so deciding costs no
/// reference counting.
#[derive(Clone, Copy, Debug)]
enum Placement<'a> {
    Deleted,
    At {
        path: &'a Arc<str>,
        content: Option<&'a (Blob, BlobId)>,
    },
}

struct Outcome<'a> {
    file: FileId,
    /// Base path, or `None` for a created file.
    home: Option<&'a Arc<str>>,
    placement: Placement<'a>,
    sides: &'a [Side<'a>],
}

/// Outcomes sorted by file identity.
type Outcomes<'a> = Vec<Outcome<'a>>;

fn find<'o, 'a>(outcomes: &'o Outcomes<'a>, file: FileId) -> Option<&'o Outcome<'a>> {
    outcomes
        .binary_search_by_key(&file, |outcome| outcome.file)
        .ok()
        .and_then(|index| outcomes.get(index))
}

pub(crate) fn compose(
    base: &Snapshot,
    changes: &[Change],
    resolutions: &[Resolution],
) -> Result<Candidate, ComposeError> {
    compose_in(base, changes, resolutions, Text::Off)
}

/// Like [`compose`] without decisions, but combines the contents of an
/// ordinary edit-edit conflict with [`text::combine`] when it can.
pub(crate) fn compose_text(base: &Snapshot, changes: &[Change]) -> Result<Candidate, ComposeError> {
    compose_in(base, changes, &[], Text::Fresh)
}

/// Rebuilds a [`compose_text`] candidate with saved merged contents instead
/// of [`text::combine`]. Succeeds only when the rebuilt identity is `expected`.
pub(crate) fn replay_text(
    base: &Snapshot,
    changes: &[Change],
    expected: CandidateId,
    merged: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
) -> Option<Candidate> {
    compose_in(base, changes, &[], Text::Replay(merged))
        .ok()
        .filter(|candidate| candidate.id == expected)
}

/// Where the content of an ordinary edit-edit conflict comes from.
enum Text<'f> {
    /// Never combined: report the conflict.
    Off,
    /// Combined now with [`text::combine`].
    Fresh,
    /// Supplied by the caller for the file's final path.
    Replay(&'f mut dyn FnMut(&str) -> Option<Vec<u8>>),
}

impl Text<'_> {
    /// Only text composition pays for this pass, and only on contested files.
    fn combined(self, base: &Snapshot, sides: &[Side<'_>]) -> Combined {
        match self {
            Text::Off => Combined::new(),
            Text::Fresh => combine_edits(base, sides, &mut |stored, versions, _| {
                text::combine(stored, versions)
            }),
            Text::Replay(merged) => combine_edits(base, sides, &mut |_, _, path| merged(path)),
        }
    }
}

/// Merges one file: the base content, the distinct new contents and the
/// file's final path.
type Combine<'c> = dyn FnMut(&[u8], &[&[u8]], &str) -> Option<Vec<u8>> + 'c;

fn compose_in(
    base: &Snapshot,
    changes: &[Change],
    resolutions: &[Resolution],
    text: Text<'_>,
) -> Result<Candidate, ComposeError> {
    if changes.is_empty() {
        return Err(ComposeError::Empty);
    }
    let mut ordered: Vec<&Change> = changes.iter().collect();
    ordered.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let mut names: Vec<Arc<str>> = Vec::with_capacity(ordered.len());
    let mut revisions = Vec::with_capacity(ordered.len());
    for &change in &ordered {
        if !base.shares_storage_with(&change.base) && change.base.tree != base.tree {
            return Err(ComposeError::BaseMismatch {
                change: change.name.to_string(),
                expected: base.id,
                found: change.base.id,
            });
        }
        if names.last() == Some(&change.name) {
            return Err(ComposeError::DuplicateChange {
                name: change.name.to_string(),
            });
        }
        names.push(Arc::clone(&change.name));
        revisions.push(change.revision);
    }
    let mut decisions = Decisions::new(base.tree, resolutions)?;

    // One buffer sorted by file, then by change name: no allocation per file.
    let mut sides: Vec<(usize, Side<'_>)> =
        Vec::with_capacity(ordered.iter().map(|change| change.ops.len()).sum());
    for (index, &change) in ordered.iter().enumerate() {
        sides.extend(change.ops.iter().map(|op| (index, (change, op))));
    }
    sides.sort_unstable_by_key(|(index, (_, op))| (op.file, *index));
    let sides: Vec<Side<'_>> = sides.into_iter().map(|(_, side)| side).collect();
    let combined = text.combined(base, &sides);

    let mut conflicts = Vec::new();
    let mut contested = BTreeSet::new();
    let mut outcomes: Outcomes<'_> = Vec::with_capacity(sides.len());
    for group in sides.chunk_by(|(_, a), (_, b)| a.file == b.file) {
        let Some(((_, first), rest)) = group.split_first() else {
            continue;
        };
        let placement = if rest.is_empty() {
            first
                .to
                .as_ref()
                .map_or(Placement::Deleted, |path| Placement::At {
                    path,
                    content: first.content.as_ref(),
                })
        } else if let Some(placement) =
            merge_group(base, group, &combined, &mut decisions, &mut conflicts)?
        {
            placement
        } else {
            contested.insert(first.file);
            continue;
        };
        outcomes.push(Outcome {
            file: first.file,
            home: first.from.as_ref(),
            placement,
            sides: group,
        });
    }

    resolve_collisions(
        base,
        &mut outcomes,
        &contested,
        &mut decisions,
        &mut conflicts,
    )?;
    if !conflicts.is_empty() {
        conflicts.sort_by(|a, b| (&a.path, a.kind, a.id).cmp(&(&b.path, b.kind, b.id)));
        return Err(ComposeError::Conflicts(conflicts));
    }
    let applied = decisions.finish()?;

    let (edits, placed) = place(base, &outcomes);
    let id = if combined.is_empty() {
        CandidateId::derive(base.tree, &revisions, &applied)
    } else {
        // Placed files are sorted by file identity, like `combined`.
        let merged: Vec<(&str, FileId, BlobId)> = placed
            .iter()
            .filter(|(_, stored)| combined.contains_key(&stored.file))
            .map(|(path, stored)| (path.as_ref(), stored.file, stored.blob_id))
            .collect();
        CandidateId::derive_text(base.tree, &revisions, &applied, &merged)
    };
    Ok(Candidate {
        id,
        base: base.clone(),
        changes: names,
        revisions,
        decisions: applied,
        edits,
        placed,
    })
}

/// Merges the sides of one file touched by several changes. Returns `None`
/// and records a conflict when they disagree without a decision.
fn merge_group<'a>(
    base: &Snapshot,
    sides: &'a [Side<'a>],
    combined: &'a Combined,
    decisions: &mut Decisions<'_>,
    conflicts: &mut Vec<Conflict>,
) -> Result<Option<Placement<'a>>, ComposeError> {
    let Some((_, first)) = sides.first() else {
        return Ok(None);
    };
    let Some(home) = first.from.as_ref().or(first.to.as_ref()) else {
        return Ok(None);
    };
    let merge = Merge::of(home, sides);
    let Some(kind) = merge.kind(first.from.is_some()) else {
        return Ok(Some(merge.merged()));
    };
    if kind == ConflictKind::EditEdit {
        if let Some(content) = combined.get(&first.file) {
            return Ok(Some(Placement::At {
                path: merge.merged_path(),
                content: Some(content),
            }));
        }
    }
    let base_blob = first
        .from
        .as_ref()
        .and_then(|path| base.stored(path))
        .map(|stored| &stored.blob);
    let conflict = file_conflict(base.tree, first.file, kind, home, base_blob, sides);
    if let Some((_, op)) = decisions
        .take(&conflict)?
        .and_then(|index| sides.get(index))
    {
        return Ok(Some(merge.choose(op)));
    }
    conflicts.push(conflict);
    Ok(None)
}

/// Text-combined contents of ordinary edit-edit conflicts, by file identity.
type Combined = BTreeMap<FileId, (Blob, BlobId)>;

/// Combines every ordinary edit-edit conflict that `combine` can merge: a
/// base file that every side keeps at one path, written with different
/// contents. Deletes, additions and disputed paths are left alone. `combine`
/// receives the base content, the distinct new contents and the final path.
fn combine_edits(base: &Snapshot, sides: &[Side<'_>], combine: &mut Combine<'_>) -> Combined {
    let mut combined = Combined::new();
    for group in sides.chunk_by(|(_, a), (_, b)| a.file == b.file) {
        let Some(((_, first), [_, ..])) = group.split_first() else {
            continue;
        };
        let Some(home) = first.from.as_ref() else {
            continue;
        };
        let Some(stored) = base.stored(home) else {
            continue;
        };
        let merge = Merge::of(home, group);
        if merge.kind(true) != Some(ConflictKind::EditEdit) {
            continue;
        }
        // Content order, not change-name order: equal contents combine the
        // same way whichever change wrote them.
        let mut contents: Vec<_> = group
            .iter()
            .filter_map(|(_, op)| op.content.as_ref())
            .collect();
        contents.sort_unstable_by_key(|(_, blob_id)| *blob_id);
        contents.dedup_by_key(|(_, blob_id)| *blob_id);
        let versions: Vec<&[u8]> = contents.iter().map(|(blob, _)| blob.as_ref()).collect();
        if let Some(bytes) = combine(&stored.blob, &versions, merge.merged_path()) {
            let blob_id = BlobId::of(&bytes);
            combined.insert(first.file, (Blob::from(bytes), blob_id));
        }
    }
    combined
}

/// How the sides of one file agree and disagree.
struct Merge<'a> {
    home: &'a Arc<str>,
    /// At most two distinct targets other than the base path.
    paths: Vec<&'a Arc<str>>,
    /// At most two distinct contents suffice to classify the conflict.
    contents: Vec<&'a (Blob, BlobId)>,
    deleting: bool,
    keeping: bool,
}

impl<'a> Merge<'a> {
    fn of(home: &'a Arc<str>, sides: &'a [Side<'a>]) -> Self {
        let mut merge = Self {
            home,
            paths: Vec::new(),
            contents: Vec::new(),
            deleting: false,
            keeping: false,
        };
        for (_, op) in sides {
            let Some(to) = &op.to else {
                merge.deleting = true;
                continue;
            };
            merge.keeping = true;
            if merge.paths.len() < 2 && to != home && !merge.paths.contains(&to) {
                merge.paths.push(to);
            }
            if let Some(content) = op.content.as_ref().filter(|content| {
                merge.contents.len() < 2 && !merge.contents.iter().any(|seen| seen.1 == content.1)
            }) {
                merge.contents.push(content);
            }
        }
        merge
    }

    fn kind(&self, in_base: bool) -> Option<ConflictKind> {
        if !self.keeping {
            None
        } else if self.deleting {
            Some(if self.contents.is_empty() {
                ConflictKind::DeleteRename
            } else {
                ConflictKind::DeleteEdit
            })
        } else if self.paths.len() > 1 {
            Some(ConflictKind::RenameRename)
        } else if self.contents.len() > 1 {
            Some(if in_base {
                ConflictKind::EditEdit
            } else {
                ConflictKind::AddAdd
            })
        } else {
            None
        }
    }

    fn merged_path(&self) -> &'a Arc<str> {
        match self.paths.as_slice() {
            [only] => only,
            _ => self.home,
        }
    }

    fn merged_content(&self) -> Option<&'a (Blob, BlobId)> {
        match self.contents.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    fn merged(&self) -> Placement<'a> {
        if self.keeping {
            Placement::At {
                path: self.merged_path(),
                content: self.merged_content(),
            }
        } else {
            Placement::Deleted
        }
    }

    /// The chosen side wins every disputed aspect; undisputed edits from
    /// the other sides still apply.
    fn choose(&self, op: &'a FileOp) -> Placement<'a> {
        let Some(to) = &op.to else {
            return Placement::Deleted;
        };
        Placement::At {
            path: if self.paths.len() > 1 {
                to
            } else {
                self.merged_path()
            },
            content: if self.contents.len() > 1 {
                op.content.as_ref()
            } else {
                self.merged_content()
            },
        }
    }
}

fn side_edit(op: &FileOp, base_blob: Option<&Blob>) -> Edit {
    if op.to.is_none() {
        return Edit::Delete;
    }
    let blob = op
        .content
        .as_ref()
        .map(|(blob, _)| blob)
        .or(base_blob)
        .map_or_else(|| Blob::from(&[][..]), Arc::clone);
    Edit::Write(blob)
}

fn sorted(mut revisions: Vec<RevisionId>) -> Vec<RevisionId> {
    revisions.sort_unstable();
    revisions
}

fn file_conflict(
    tree: TreeId,
    file: FileId,
    kind: ConflictKind,
    home: &Arc<str>,
    base_blob: Option<&Blob>,
    sides: &[Side<'_>],
) -> Conflict {
    let revisions: Vec<RevisionId> = sides.iter().map(|(change, _)| change.revision).collect();
    let mut encoder = Encoder::new(context::CONFLICT);
    encoder
        .bytes(tag::TREE, tree.as_bytes())
        .bytes(tag::KIND, &[kind.code()])
        .bytes(tag::FILE, file.as_bytes())
        .count(tag::COUNT, revisions.len());
    for revision in sorted(revisions.clone()) {
        encoder.bytes(tag::REVISION, revision.as_bytes());
    }
    Conflict {
        path: home.to_string(),
        kind,
        sides: sides
            .iter()
            .map(|(change, op)| (change.name.to_string(), side_edit(op, base_blob)))
            .collect(),
        id: ConflictId::from_bytes(encoder.digest()),
        base: tree,
        file: Some(file),
        moves: sides
            .iter()
            .filter_map(|(change, op)| {
                op.to
                    .as_ref()
                    .filter(|to| *to != home)
                    .map(|to| (change.name.to_string(), to.to_string()))
            })
            .collect(),
        occupants: vec![None; revisions.len()],
        revisions,
    }
}

/// Files that would share a path, with every occupant sorted.
fn find_collisions<'a>(
    base: &'a Snapshot,
    outcomes: &Outcomes<'a>,
    contested: &BTreeSet<FileId>,
) -> Vec<(&'a Arc<str>, Vec<FileId>)> {
    let mut arrivals: BTreeMap<&'a Arc<str>, Vec<FileId>> = BTreeMap::new();
    for outcome in outcomes {
        let Placement::At { path, .. } = outcome.placement else {
            continue;
        };
        if outcome.home != Some(path) {
            arrivals.entry(path).or_default().push(outcome.file);
        }
    }
    let mut collisions = Vec::new();
    for (path, mut files) in arrivals {
        if let Some(stored) = base
            .stored(path)
            .filter(|stored| !contested.contains(&stored.file))
        {
            let resident = match find(outcomes, stored.file) {
                None => true,
                Some(outcome) => matches!(
                    outcome.placement,
                    Placement::At { path: at, .. } if at == path
                ),
            };
            if resident {
                files.push(stored.file);
            }
        }
        if files.len() > 1 {
            files.sort_unstable();
            collisions.push((path, files));
        }
    }
    collisions
}

fn collision_conflict(
    base: &Snapshot,
    path: &Arc<str>,
    occupants: &[FileId],
    outcomes: &Outcomes<'_>,
) -> Conflict {
    let mut sides: Vec<(String, Edit, RevisionId, FileId)> = Vec::new();
    let mut moves = Vec::new();
    let mut encoder = Encoder::new(context::CONFLICT);
    encoder
        .bytes(tag::TREE, base.tree.as_bytes())
        .bytes(tag::KIND, &[ConflictKind::Collision.code()])
        .str(tag::PATH, path)
        .count(tag::COUNT, occupants.len());
    for &file in occupants {
        let mut revisions = Vec::new();
        if let Some(outcome) = find(outcomes, file) {
            let blob = match outcome.placement {
                Placement::At {
                    content: Some((blob, _)),
                    ..
                } => Some(Arc::clone(blob)),
                _ => outcome
                    .home
                    .and_then(|home| base.stored(home))
                    .map(|stored| Arc::clone(&stored.blob)),
            }
            .unwrap_or_else(|| Blob::from(&[][..]));
            for (change, op) in outcome.sides {
                let Some(to) = &op.to else { continue };
                revisions.push(change.revision);
                sides.push((
                    change.name.to_string(),
                    Edit::Write(Arc::clone(&blob)),
                    change.revision,
                    file,
                ));
                if to == path && outcome.home.is_some_and(|home| home != path) {
                    moves.push((change.name.to_string(), path.to_string()));
                }
            }
        }
        encoder
            .bytes(tag::FILE, file.as_bytes())
            .count(tag::COUNT, revisions.len());
        for revision in sorted(revisions) {
            encoder.bytes(tag::REVISION, revision.as_bytes());
        }
    }
    sides.sort_by(|a, b| (&a.0, a.3).cmp(&(&b.0, b.3)));
    moves.sort();
    let (sides, rest): (Vec<_>, Vec<_>) = sides
        .into_iter()
        .map(|(name, edit, revision, file)| ((name, edit), (revision, Some(file))))
        .unzip();
    let (revisions, occupant_of_side) = rest.into_iter().unzip();
    Conflict {
        path: path.to_string(),
        kind: ConflictKind::Collision,
        sides,
        id: ConflictId::from_bytes(encoder.digest()),
        base: base.tree,
        file: None,
        moves,
        revisions,
        occupants: occupant_of_side,
    }
}

/// Applies a lost collision: a created file is not added, a moved file
/// returns to its base path and a file already at its base path is deleted.
fn demote<'a>(base: &'a Snapshot, outcomes: &mut Outcomes<'a>, loser: FileId, path: &Arc<str>) {
    match outcomes.binary_search_by_key(&loser, |outcome| outcome.file) {
        Ok(index) => {
            if let Some(outcome) = outcomes.get_mut(index) {
                outcome.placement = match (outcome.home, outcome.placement) {
                    (Some(home), Placement::At { path: at, content }) if at != home => {
                        Placement::At {
                            path: home,
                            content,
                        }
                    }
                    _ => Placement::Deleted,
                };
            }
        }
        Err(index) => {
            if let Some((home, _)) = base.files.get_key_value(path) {
                outcomes.insert(
                    index,
                    Outcome {
                        file: loser,
                        home: Some(home),
                        placement: Placement::Deleted,
                        sides: &[],
                    },
                );
            }
        }
    }
}

fn resolve_collisions<'a>(
    base: &'a Snapshot,
    outcomes: &mut Outcomes<'a>,
    contested: &BTreeSet<FileId>,
    decisions: &mut Decisions<'_>,
    conflicts: &mut Vec<Conflict>,
) -> Result<(), ComposeError> {
    // Each round applies at least one decision and settles one path, so the
    // number of files bounds the rounds.
    for _ in 0..=outcomes.len() {
        let collisions = find_collisions(base, outcomes, contested);
        if collisions.is_empty() {
            return Ok(());
        }
        let mut applied = false;
        let mut pending = Vec::new();
        for (path, occupants) in collisions {
            let conflict = collision_conflict(base, path, &occupants, outcomes);
            let winner = decisions
                .take(&conflict)?
                .and_then(|index| conflict.occupants.get(index).copied().flatten());
            if let Some(winner) = winner {
                for &loser in occupants.iter().filter(|&&file| file != winner) {
                    demote(base, outcomes, loser, path);
                }
                applied = true;
            } else {
                pending.push(conflict);
            }
        }
        if !applied {
            conflicts.extend(pending);
            return Ok(());
        }
    }
    for (path, occupants) in find_collisions(base, outcomes, contested) {
        conflicts.push(collision_conflict(base, path, &occupants, outcomes));
    }
    Ok(())
}

/// The decisions passed to one composition and which of them were used.
struct Decisions<'r> {
    tree: TreeId,
    by_conflict: BTreeMap<ConflictId, &'r Resolution>,
    used: BTreeSet<ConflictId>,
}

impl<'r> Decisions<'r> {
    fn new(tree: TreeId, resolutions: &'r [Resolution]) -> Result<Self, ComposeError> {
        let mut by_conflict = BTreeMap::new();
        for resolution in resolutions {
            match by_conflict.entry(resolution.conflict) {
                Entry::Vacant(slot) => {
                    slot.insert(resolution);
                }
                Entry::Occupied(slot) => {
                    if slot.get().decision != resolution.decision {
                        return Err(ComposeError::DuplicateResolution {
                            conflict: resolution.conflict,
                        });
                    }
                }
            }
        }
        Ok(Self {
            tree,
            by_conflict,
            used: BTreeSet::new(),
        })
    }

    /// The index of the chosen side, if a decision matches this conflict.
    fn take(&mut self, conflict: &Conflict) -> Result<Option<usize>, ComposeError> {
        let Some(resolution) = self.by_conflict.get(&conflict.id) else {
            return Ok(None);
        };
        let invalid = ComposeError::InvalidResolution {
            decision: resolution.decision,
        };
        // The record may have come from outside this process. Reconstruct
        // the decision from the live conflict before applying it.
        if conflict
            .choose_side(&resolution.side, resolution.occupant)
            .as_ref()
            != Ok(*resolution)
        {
            return Err(invalid);
        }
        let index = conflict
            .revisions
            .iter()
            .zip(&conflict.occupants)
            .position(|(revision, occupant)| {
                *revision == resolution.chosen && *occupant == resolution.occupant
            })
            .ok_or(invalid)?;
        self.used.insert(conflict.id);
        Ok(Some(index))
    }

    fn finish(&self) -> Result<Vec<DecisionId>, ComposeError> {
        let mut stale: Vec<StaleResolution> = self
            .by_conflict
            .iter()
            .filter(|(conflict, _)| !self.used.contains(*conflict))
            .map(|(&conflict, resolution)| StaleResolution {
                decision: resolution.decision,
                conflict,
                reason: if resolution.base == self.tree {
                    StaleReason::NoSuchConflict
                } else {
                    StaleReason::OtherBase
                },
            })
            .collect();
        if !stale.is_empty() {
            stale.sort_by_key(|item| item.decision);
            return Err(ComposeError::StaleResolutions(stale));
        }
        let mut applied: Vec<DecisionId> = self
            .by_conflict
            .values()
            .map(|resolution| resolution.decision)
            .collect();
        applied.sort_unstable();
        Ok(applied)
    }
}

type Placed = Vec<(Arc<str>, Stored)>;

/// Turns per-file outcomes into path-level edits and the stored files they
/// write.
fn place(base: &Snapshot, outcomes: &Outcomes<'_>) -> (BTreeMap<Arc<str>, Edit>, Placed) {
    let mut edits = BTreeMap::new();
    let mut placed = Vec::new();
    for outcome in outcomes {
        let (path, content) = match outcome.placement {
            Placement::Deleted => {
                if let Some(home) = outcome.home {
                    edits.entry(Arc::clone(home)).or_insert(Edit::Delete);
                }
                continue;
            }
            Placement::At { path, content } => (path, content),
        };
        if let Some(home) = outcome.home.filter(|home| *home != path) {
            edits.entry(Arc::clone(home)).or_insert(Edit::Delete);
        }
        let (blob, blob_id) = match content {
            Some((blob, blob_id)) => (blob, *blob_id),
            None if outcome.home == Some(path) => continue,
            None => {
                let Some(stored) = outcome.home.and_then(|home| base.stored(home)) else {
                    continue;
                };
                (&stored.blob, stored.blob_id)
            }
        };
        edits.insert(Arc::clone(path), Edit::Write(Arc::clone(blob)));
        placed.push((
            Arc::clone(path),
            Stored {
                file: outcome.file,
                blob_id,
                blob: Arc::clone(blob),
            },
        ));
    }
    (edits, placed)
}
