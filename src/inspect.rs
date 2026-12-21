//! Inspect text in a single changed path without materializing a candidate.

use crate::{Candidate, Change, Edit, FileId, text};

/// The input strings and changed ranges for one path, computed on demand.
///
/// Ranges in [`text::Edit`] index these exact strings. A missing file
/// contributes an empty string. Use the path-level edit to distinguish a
/// deletion from an empty file.
///
/// ```
/// use litze::Snapshot;
/// let base = Snapshot::new([("search.rs", "search(query, 10);")]);
/// let mut api = base.fork("api");
/// api.write("search.rs", "search(query, 20);");
/// let change = api.change();
/// let diff = change.text_diff("search.rs").unwrap();
/// let edit = &diff.edits[0];
/// assert_eq!(&diff.before[edit.old.clone()], "1");
/// assert_eq!(&diff.after[edit.new.clone()], "2");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDiff<'a> {
    /// Original text, without normalization.
    pub before: &'a str,
    /// Result text, without normalization.
    pub after: &'a str,
    /// Ordered, non-overlapping edits relative to the two inputs.
    pub edits: Vec<text::Edit>,
}

impl<'a> TextDiff<'a> {
    /// Compare two file contents. Returns `None` if either side contains
    /// a NUL or invalid UTF-8. Use [`text::edits`] for arbitrary strings.
    #[must_use]
    pub fn between(before: &'a [u8], after: &'a [u8]) -> Option<Self> {
        let text = |bytes| {
            std::str::from_utf8(bytes)
                .ok()
                .filter(|s| !s.contains('\0'))
        };
        let before = text(before)?;
        if before.as_bytes() == after {
            return Some(Self {
                before,
                after: before,
                edits: Vec::new(),
            });
        }
        let after = text(after)?;
        Some(Self {
            before,
            after,
            edits: text::edits(before, after),
        })
    }
}

impl Change {
    /// Follow a file by identity and compare it with its original bytes.
    /// Use the destination path for a rename and the original path for a
    /// deletion. A pure rename has no text edits. Unchanged paths and
    /// binary files return `None`.
    #[must_use]
    pub fn text_diff(&self, path: &str) -> Option<TextDiff<'_>> {
        let after = match self.edits.get(path)? {
            Edit::Write(bytes) => bytes.as_ref(),
            Edit::Delete if self.moves.contains_key(path) => return None,
            Edit::Delete => &[],
        };
        let from = self
            .moves
            .iter()
            .find_map(|(from, to)| (to.as_ref() == path).then_some(from.as_ref()));
        let before = match from {
            Some(original) => self.base.stored(original),
            None if self.moves.contains_key(path) => None,
            None => self.base.stored(path),
        };
        TextDiff::between(before.map_or(&[][..], |old| old.blob.as_ref()), after)
    }
}

impl Candidate {
    /// Inspect a combined change using the path rules of [`Change::text_diff`].
    /// If one agent moved a file and another edited it, the new path
    /// shows the edits against the file at its original path.
    #[must_use]
    pub fn text_diff(&self, path: &str) -> Option<TextDiff<'_>> {
        // Placements are sorted by file ID. Find ordinary modifications
        // and additions without scanning other edits or untouched files.
        let destination = |file| {
            let i = self
                .placed
                .binary_search_by_key(&file, |(_, file)| file.file)
                .ok()?;
            self.placed.get(i).map(|(to, _)| to.as_ref())
        };
        let old = self.base.stored(path);
        match self.edits.get(path)? {
            Edit::Write(after) => {
                if let Some(old) = old {
                    if destination(old.file) == Some(path) {
                        return TextDiff::between(&old.blob, after);
                    }
                }
                if destination(FileId::created(self.base.tree, path)) == Some(path) {
                    return TextDiff::between(&[], after);
                }
                // A move always touches its source path, even if another
                // file takes its place. Only search the changed paths.
                let (_, placed) = self.placed.iter().find(|(to, _)| to.as_ref() == path)?;
                let before = self
                    .edits
                    .keys()
                    .filter_map(|p| self.base.stored(p))
                    .find(|old| old.file == placed.file)?;
                TextDiff::between(&before.blob, after)
            }
            Edit::Delete => {
                let old = old?;
                if destination(old.file).is_some() {
                    return None;
                }
                TextDiff::between(&old.blob, &[])
            }
        }
    }
}
