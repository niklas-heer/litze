//! Edit scripts between two versions of a text, at grapheme precision.
//!
//! [`edits`] compares `before` with `after` and returns the changed stretches
//! as byte ranges into both originals. Every offset falls on an extended
//! grapheme cluster boundary of its own text, so an edit never splits a
//! character, a combining sequence, an emoji sequence or a `\r\n` pair. The
//! texts are compared byte for byte: nothing is normalized, trimmed or
//! line-ending converted, so a changed line ending, a trailing space or a
//! missing final newline is an edit like any other.
//!
//! ```
//! use litze::text::{edits, replay, Edit};
//!
//! let before = "let total = price * 2;\n";
//! let after = "let total = price * 3;\n";
//! assert_eq!(edits(before, after), vec![Edit { old: 20..21, new: 20..21 }]);
//! assert_eq!(replay(before, after, &edits(before, after)).as_deref(), Ok(after));
//! ```
//!
//! # How it works
//!
//! The comparison narrows the work in stages.
//!
//! 1. Find matching lines. Small gaps use Myers' diff. For larger gaps,
//!    lines that occur exactly once in both versions anchor the comparison.
//! 2. Trim the shared prefix and suffix of each changed region at grapheme
//!    boundaries. This isolates a single change even in a very long line.
//! 3. Compare the remaining text as words, spaces and
//!    punctuation, and each changed run of words as graphemes. Grapheme
//!    matches between two substitutions stay visible even when only
//!    one character separates the edits. Short incidental matches next
//!    to insertions and deletions within a word can be grouped together.
//!
//! The result depends only on the two texts.
//!
//! # Limits
//!
//! For inputs over [`INDEX_BYTES`] combined, strip shared ends before
//! indexing. If the middle still exceeds that bound, scan corresponding
//! lines for sparse changes. On long lines, try corresponding graphemes.
//! Dense or shifted rewrites can become one wider replacement.
//! A Myers comparison runs only
//! on at most [`MYERS_TOKEN_LIMIT`] tokens (both sides together) and is
//! charged the square of that size against a per-call budget of
//! [`WORK_LIMIT`] units. Anchoring passes are charged their size and nest at
//! most [`ANCHOR_DEPTH_LIMIT`] levels deep. When a stage would exceed a
//! limit, it reports the stretch it was looking at as one coarser edit,
//! still trimmed of its common prefix and suffix. A changed block of many
//! lines falls back to comparing its lines pairwise when both sides have the
//! same number of lines. Even a coarser replacement reproduces the exact bytes.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::ops::Range;

use similar::algorithms::{DiffHook, myers};
use unicode_segmentation::UnicodeSegmentation;

mod combine;
pub use combine::{Contest, combine, contested};

#[cfg(test)]
mod tests;

/// The most tokens, both sides together, that one Myers comparison may take.
pub const MYERS_TOKEN_LIMIT: usize = 4096;

/// Work units one call to [`edits`] may spend on Myers comparisons and
/// anchoring passes before it falls back to coarser edits.
pub const WORK_LIMIT: u64 = 1 << 27;

/// How deeply anchoring by unique lines may nest before a gap is treated as
/// one change.
pub const ANCHOR_DEPTH_LIMIT: usize = 48;

/// One changed stretch: bytes `old` of the earlier text became bytes `new` of
/// the later text.
///
/// Either range may be empty, for a pure insertion or deletion, but never
/// both.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Edit {
    /// Byte range in the earlier text.
    pub old: Range<usize>,
    /// Byte range in the later text.
    pub new: Range<usize>,
}

/// Maximum combined byte length of a changed region to index in memory.
/// Larger regions use streaming comparisons after stripping the shared ends.
pub const INDEX_BYTES: usize = 2 * 1024 * 1024;

/// The smallest single replacement that covers the differences, preferring
/// the longest shared prefix when a change could go in several places.
/// Returns `None` on equal inputs. Uses constant additional memory.
///
/// Even a shared suffix that begins inside an emoji or in a run of regional
/// indicators must start at a grapheme boundary in *both* texts.
#[must_use]
pub fn changed_span(before: &str, after: &str) -> Option<Edit> {
    if before == after {
        return None;
    }
    let start = before
        .graphemes(true)
        .zip(after.graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(g, _)| g.len())
        .sum::<usize>();
    let shared = before
        .bytes()
        .rev()
        .zip(after.bytes().rev())
        .take(before.len().min(after.len()) - start)
        .take_while(|(a, b)| a == b)
        .count();
    // Walk boundaries forwards. Trying each byte independently can rescan
    // a long sequence of regional indicators for every possible split.
    let mut suffix = 0;
    if shared > 0 {
        let mut b = suffix_lengths(after.get(start..)?, shared).peekable();
        for n in suffix_lengths(before.get(start..)?, shared) {
            while b.peek().is_some_and(|&len| len > n) {
                b.next();
            }
            if b.peek() == Some(&n) {
                suffix = n;
                break;
            }
        }
    }
    Some(Edit {
        old: start..before.len() - suffix,
        new: start..after.len() - suffix,
    })
}

fn suffix_lengths(text: &str, limit: usize) -> impl Iterator<Item = usize> + '_ {
    text.grapheme_indices(true)
        .map(|(i, _)| text.len() - i)
        .skip_while(move |&n| n > limit)
}

/// The changes that turn `before` into `after`.
///
/// The edits are sorted, do not overlap and are separated by at least one
/// unchanged grapheme. Every offset lies on an extended grapheme cluster
/// boundary of its own text, and the bytes between edits are identical in
/// both texts, so [`replay`] rebuilds `after` from `before`. Equal texts
/// produce no edits. See the [module documentation](self) for the method and
/// its limits.
#[must_use]
pub fn edits(before: &str, after: &str) -> Vec<Edit> {
    let changes = compare(before, after);
    if !changes.iter().any(oversized) {
        return changes;
    }
    let mut out = Vec::new();
    for change in changes {
        if oversized(&change) {
            if let Some(parts) = sparse(before, after, &change) {
                out.extend(parts);
                continue;
            }
        }
        out.push(change);
    }
    out
}

fn oversized(change: &Edit) -> bool {
    !change.old.is_empty()
        && !change.new.is_empty()
        && change.old.len().saturating_add(change.new.len()) > MYERS_TOKEN_LIMIT
}

// When alignment would cost too much, compare in lockstep. Only keep the
// result for sparse substitutions. A shifted or heavily rewritten sequence
// would otherwise produce a misleading trail of accidental matches.
fn sparse(before: &str, after: &str, whole: &Edit) -> Option<Vec<Edit>> {
    fn scan<'a>(
        left: impl Iterator<Item = &'a str>,
        right: impl Iterator<Item = &'a str>,
        whole: &Edit,
    ) -> Option<Vec<Edit>> {
        let (mut i, mut j) = (whole.old.start, whole.new.start);
        let mut parts: Vec<Edit> = Vec::new();
        let (mut count, mut changed) = (0usize, 0usize);
        for (x, y) in left.zip(right) {
            count += 1;
            if x != y {
                changed += 1;
                if changed > MYERS_TOKEN_LIMIT {
                    return None;
                }
                if let Some(last) = parts.last_mut().filter(|last| last.old.end == i) {
                    last.old.end += x.len();
                    last.new.end += y.len();
                } else {
                    parts.push(Edit {
                        old: i..i + x.len(),
                        new: j..j + y.len(),
                    });
                }
            }
            i += x.len();
            j += y.len();
        }
        if i != whole.old.end || j != whole.new.end || parts.len() < 2 || changed > count / 8 {
            return None;
        }
        Some(parts)
    }

    let a = before.get(whole.old.clone())?;
    let b = after.get(whole.new.clone())?;
    if let Some(mut lines) = scan(a.split_inclusive('\n'), b.split_inclusive('\n'), whole) {
        for line in &mut lines {
            let inner = changed_span(before.get(line.old.clone())?, after.get(line.new.clone())?)?;
            line.old = line.old.start + inner.old.start..line.old.start + inner.old.end;
            line.new = line.new.start + inner.new.start..line.new.start + inner.new.end;
        }
        return Some(lines);
    }
    scan(a.graphemes(true), b.graphemes(true), whole)
}

fn compare(before: &str, after: &str) -> Vec<Edit> {
    if before == after {
        return Vec::new();
    }
    if before.is_empty() || after.is_empty() {
        return vec![Edit {
            old: 0..before.len(),
            new: 0..after.len(),
        }];
    }
    if before.len().saturating_add(after.len()) > INDEX_BYTES {
        let Some(span) = changed_span(before, after) else {
            return Vec::new();
        };
        if span.old.len().saturating_add(span.new.len()) > INDEX_BYTES {
            return vec![span];
        }
        let (Some(a), Some(b)) = (before.get(span.old.clone()), after.get(span.new.clone())) else {
            return vec![span];
        };
        let mut parts = compare(a, b);
        for part in &mut parts {
            part.old = part.old.start + span.old.start..part.old.end + span.old.start;
            part.new = part.new.start + span.new.start..part.new.end + span.new.start;
        }
        return parts;
    }
    let mut differ = Differ {
        a: Graphemes::new(before),
        b: Graphemes::new(after),
        budget: WORK_LIMIT,
        out: Vec::new(),
    };
    differ.run();
    let Differ { a, b, out, .. } = differ;
    out.into_iter()
        .map(|span| Edit {
            old: a.offset(span.old.start)..a.offset(span.old.end),
            new: b.offset(span.new.start)..b.offset(span.new.end),
        })
        .collect()
}

/// Why [`replay`] rejected an edit script.
///
/// `index` names the offending edit. For problems in the unchanged text
/// after the last edit it equals the number of edits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReplayError {
    /// The edit reaches past the end of a text, has a reversed range or
    /// splits a UTF-8 character.
    OutOfBounds {
        /// Position of the edit.
        index: usize,
    },
    /// The edit starts before the end of the previous one.
    Unordered {
        /// Position of the edit.
        index: usize,
    },
    /// The unchanged stretch before this point has different lengths in the
    /// two texts.
    Misaligned {
        /// Position of the edit, or the number of edits for the tail.
        index: usize,
    },
    /// The unchanged stretch before this point holds different bytes in the
    /// two texts.
    Mismatch {
        /// Position of the edit, or the number of edits for the tail.
        index: usize,
    },
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfBounds { index } => {
                write!(f, "edit {index} is out of bounds or splits a character")
            }
            Self::Unordered { index } => {
                write!(f, "edit {index} overlaps or precedes the previous edit")
            }
            Self::Misaligned { index } => write!(
                f,
                "unchanged text before edit {index} has different lengths in the two texts"
            ),
            Self::Mismatch { index } => write!(
                f,
                "unchanged text before edit {index} differs between the two texts"
            ),
        }
    }
}

impl std::error::Error for ReplayError {}

/// Rebuild `after` by applying `edits` to `before`.
///
/// Every unchanged stretch is copied from `before` only after checking that
/// it matches the corresponding bytes of `after`, and every edit is checked
/// to be in bounds, on character boundaries and in order. A script from
/// [`edits`] always replays to `after`; a script that was altered or paired
/// with the wrong texts is rejected instead of producing a silently wrong
/// result.
///
/// # Errors
///
/// Returns the first [`ReplayError`] found, scanning from the start.
pub fn replay(before: &str, after: &str, edits: &[Edit]) -> Result<String, ReplayError> {
    let mut out = String::with_capacity(after.len());
    let (mut old_at, mut new_at) = (0, 0);
    for (index, edit) in edits.iter().enumerate() {
        let (Some(_), Some(replacement)) =
            (before.get(edit.old.clone()), after.get(edit.new.clone()))
        else {
            return Err(ReplayError::OutOfBounds { index });
        };
        if edit.old.start < old_at || edit.new.start < new_at {
            return Err(ReplayError::Unordered { index });
        }
        out.push_str(keep(
            before,
            after,
            old_at..edit.old.start,
            new_at..edit.new.start,
            index,
        )?);
        out.push_str(replacement);
        (old_at, new_at) = (edit.old.end, edit.new.end);
    }
    out.push_str(keep(
        before,
        after,
        old_at..before.len(),
        new_at..after.len(),
        edits.len(),
    )?);
    Ok(out)
}

/// The unchanged stretch `old` of `before`, checked against `new` of `after`.
fn keep<'t>(
    before: &'t str,
    after: &str,
    old: Range<usize>,
    new: Range<usize>,
    index: usize,
) -> Result<&'t str, ReplayError> {
    if old.len() != new.len() {
        return Err(ReplayError::Misaligned { index });
    }
    match (before.get(old), after.get(new)) {
        (Some(kept), Some(other)) if kept == other => Ok(kept),
        _ => Err(ReplayError::Mismatch { index }),
    }
}

/// A text and the byte offsets of its grapheme boundaries.
struct Graphemes<'t> {
    text: &'t str,
    /// Start of every grapheme, then the text length.
    bounds: Vec<usize>,
}

impl<'t> Graphemes<'t> {
    fn new(text: &'t str) -> Self {
        let mut bounds: Vec<usize> = text.grapheme_indices(true).map(|(at, _)| at).collect();
        bounds.push(text.len());
        Self { text, bounds }
    }

    fn len(&self) -> usize {
        self.bounds.len().saturating_sub(1)
    }

    fn offset(&self, index: usize) -> usize {
        self.bounds.get(index).copied().unwrap_or(self.text.len())
    }

    fn slice(&self, range: Range<usize>) -> &'t str {
        self.text
            .get(self.offset(range.start)..self.offset(range.end))
            .unwrap_or("")
    }

    fn get(&self, index: usize) -> &'t str {
        self.slice(index..index + 1)
    }

    /// Each line in `range` as a grapheme range, its line ending included.
    fn lines(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let mut lines = Vec::new();
        let mut start = range.start;
        for index in range.clone() {
            if self.get(index).ends_with('\n') {
                lines.push(start..index + 1);
                start = index + 1;
            }
        }
        if start < range.end {
            lines.push(start..range.end);
        }
        lines
    }

    /// Whether `at` separates two different word tokens (or is an end).
    fn word_edge(&self, at: usize) -> bool {
        if at == 0 || at >= self.len() {
            return true;
        }
        let (before, after) = (Class::of(self.get(at - 1)), Class::of(self.get(at)));
        before != after || before == Class::Other
    }

    /// Words, runs of horizontal space and single other graphemes in `range`.
    fn words(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let mut words: Vec<Range<usize>> = Vec::new();
        let mut last = Class::Other;
        for index in range {
            let class = Class::of(self.get(index));
            match words.last_mut() {
                Some(word) if class == last && class != Class::Other => word.end = index + 1,
                _ => words.push(index..index + 1),
            }
            // One extra token signals that Myers cannot run. Neither
            // this list nor the rest of the tokens will be needed then.
            if words.len() > MYERS_TOKEN_LIMIT {
                break;
            }
            last = class;
        }
        words
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Word,
    Space,
    Other,
}

impl Class {
    fn of(grapheme: &str) -> Self {
        match grapheme.chars().next() {
            Some(c) if c.is_alphanumeric() || c == '_' => Self::Word,
            Some(c) if c.is_whitespace() && !grapheme.contains('\n') => Self::Space,
            _ => Self::Other,
        }
    }
}

/// A changed stretch as index ranges into two token sequences.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    old: Range<usize>,
    new: Range<usize>,
}

/// Append a change, merging it into the previous one when they touch.
fn push(out: &mut Vec<Span>, old: Range<usize>, new: Range<usize>) {
    if old.is_empty() && new.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.old.end == old.start && last.new.end == new.start {
            last.old.end = old.end;
            last.new.end = new.end;
            return;
        }
    }
    out.push(Span { old, new });
}

/// Collects Myers' output as merged spans.
struct Collect(Vec<Span>);

impl DiffHook for Collect {
    type Error = Infallible;

    fn delete(&mut self, old: usize, len: usize, new: usize) -> Result<(), Infallible> {
        push(&mut self.0, old..old + len, new..new);
        Ok(())
    }

    fn insert(&mut self, old: usize, new: usize, len: usize) -> Result<(), Infallible> {
        push(&mut self.0, old..old, new..new + len);
        Ok(())
    }
}

/// Myers' diff of two token slices, as merged spans.
fn myers_spans<T: PartialEq>(old: &[T], new: &[T]) -> Vec<Span> {
    let mut collect = Collect(Vec::new());
    let Ok(()) = myers::diff(&mut collect, old, 0..old.len(), new, 0..new.len());
    collect.0
}

/// The sub-slice `range`, or an empty slice when it is out of bounds.
fn sub<T>(items: &[T], range: Range<usize>) -> &[T] {
    items.get(range).unwrap_or(&[])
}

/// Length of the common prefix and then of the common suffix of the rest.
fn common_ends<T: PartialEq>(a: &[T], b: &[T]) -> (usize, usize) {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = sub(a, prefix..a.len())
        .iter()
        .rev()
        .zip(sub(b, prefix..b.len()).iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    (prefix, suffix)
}

/// The longest chain of anchors increasing in both coordinates.
fn longest_increasing(anchors: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous: Vec<Option<usize>> = Vec::with_capacity(anchors.len());
    for (k, &(_, j)) in anchors.iter().enumerate() {
        let slot = tails.partition_point(|&t| anchors.get(t).is_some_and(|a| a.1 < j));
        previous.push(slot.checked_sub(1).and_then(|s| tails.get(s).copied()));
        match tails.get_mut(slot) {
            Some(tail) => *tail = k,
            None => tails.push(k),
        }
    }
    let mut chain = Vec::new();
    let mut at = tails.last().copied();
    while let Some(k) = at {
        if let Some(&anchor) = anchors.get(k) {
            chain.push(anchor);
        }
        at = previous.get(k).copied().flatten();
    }
    chain.reverse();
    chain
}

/// Positions of the tokens that occur exactly once in each slice, in order.
fn unique_anchors(a: &[usize], b: &[usize]) -> Vec<(usize, usize)> {
    // Counts per token; the map is only looked up, never iterated.
    let mut seen: HashMap<usize, (u32, u32, usize)> = HashMap::new();
    for &id in a {
        let entry = seen.entry(id).or_default();
        entry.0 = entry.0.saturating_add(1);
    }
    for (j, &id) in b.iter().enumerate() {
        if let Some(entry) = seen.get_mut(&id) {
            entry.1 = entry.1.saturating_add(1);
            entry.2 = j;
        }
    }
    let anchors: Vec<(usize, usize)> = a
        .iter()
        .enumerate()
        .filter_map(|(i, id)| match seen.get(id) {
            Some(&(1, 1, j)) => Some((i, j)),
            _ => None,
        })
        .collect();
    longest_increasing(&anchors)
}

/// Number each distinct line, in order of first appearance.
fn intern<'t>(
    ids: &mut HashMap<&'t str, usize>,
    g: &Graphemes<'t>,
    lines: &[Range<usize>],
) -> Vec<usize> {
    lines
        .iter()
        .map(|line| {
            let next = ids.len();
            *ids.entry(g.slice(line.clone())).or_insert(next)
        })
        .collect()
}

/// The grapheme range covered by tokens `lines[range]`, or the empty position where
/// it would start.
fn covered(lines: &[Range<usize>], range: &Range<usize>, end: usize) -> Range<usize> {
    let start = lines.get(range.start).map_or(end, |line| line.start);
    let stop = range
        .end
        .checked_sub(1)
        .filter(|_| !range.is_empty())
        .and_then(|last| lines.get(last))
        .map_or(start, |line| line.end);
    start..stop
}

struct Differ<'t> {
    a: Graphemes<'t>,
    b: Graphemes<'t>,
    budget: u64,
    /// Final changes, as grapheme ranges.
    out: Vec<Span>,
}

impl Differ<'_> {
    fn take(&mut self, cost: u64) -> bool {
        if cost <= self.budget {
            self.budget -= cost;
            true
        } else {
            false
        }
    }

    /// Whether a Myers comparison of `size` tokens fits the limits, charging
    /// it if so.
    fn afford_myers(&mut self, size: usize) -> bool {
        size <= MYERS_TOKEN_LIMIT && self.take((size as u64).pow(2))
    }

    fn emit(&mut self, old: Range<usize>, new: Range<usize>) {
        push(&mut self.out, old, new);
    }

    /// Narrow two grapheme ranges by their common prefix and suffix.
    fn trim(&self, old: Range<usize>, new: Range<usize>) -> (Range<usize>, Range<usize>) {
        let prefix = old
            .clone()
            .zip(new.clone())
            .take_while(|&(i, j)| self.a.get(i) == self.b.get(j))
            .count();
        let (old, new) = (old.start + prefix..old.end, new.start + prefix..new.end);
        let suffix = old
            .clone()
            .rev()
            .zip(new.clone().rev())
            .take_while(|&(i, j)| self.a.get(i) == self.b.get(j))
            .count();
        (old.start..old.end - suffix, new.start..new.end - suffix)
    }

    fn run(&mut self) {
        // Find complete matching lines before trimming text within
        // each gap. Cutting off a common suffix can hide an unchanged
        // final line that moved when a neighbour was inserted.
        let (old, new) = (0..self.a.len(), 0..self.b.len());
        let lines_a = self.a.lines(old.clone());
        let lines_b = self.b.lines(new.clone());
        let mut ids: HashMap<&str, usize> = HashMap::new();
        let ids_a = intern(&mut ids, &self.a, &lines_a);
        let ids_b = intern(&mut ids, &self.b, &lines_b);
        let mut changes = Vec::new();
        self.diff_lines(&ids_a, 0, &ids_b, 0, 0, &mut changes);
        for change in changes {
            let old_span = covered(&lines_a, &change.old, old.end);
            let new_span = covered(&lines_b, &change.new, new.end);
            self.refine(old_span, new_span, true);
        }
        self.slide_all();
    }

    /// Move each pure insertion or deletion to its most readable position
    /// among the equivalent ones: whole lines first, then whole words, then
    /// as late as possible.
    fn slide_all(&mut self) {
        for k in 0..self.out.len() {
            let Some(span) = self.out.get(k).cloned() else {
                continue;
            };
            let deletion = span.new.is_empty();
            if !deletion && !span.old.is_empty() {
                continue;
            }
            let (text, range) = if deletion {
                (&self.a, span.old.clone())
            } else {
                (&self.b, span.new.clone())
            };
            let side = |s: &Span| {
                if deletion {
                    s.old.clone()
                } else {
                    s.new.clone()
                }
            };
            // Keep at least one unchanged grapheme between neighbouring edits.
            let floor = k
                .checked_sub(1)
                .and_then(|j| self.out.get(j))
                .map_or(0, |s| side(s).end + 1);
            let ceiling = self
                .out
                .get(k + 1)
                .map_or(text.len(), |s| side(s).start.saturating_sub(1));
            let (mut lo, mut hi) = (range.start, range.start);
            while lo > floor && text.get(lo - 1) == text.get(lo - 1 + range.len()) {
                lo -= 1;
            }
            while hi + range.len() < ceiling && text.get(hi) == text.get(hi + range.len()) {
                hi += 1;
            }
            if lo == hi {
                continue;
            }
            let score = |at: usize| {
                let end = at + range.len();
                let line = (at == 0 || text.get(at - 1).ends_with('\n'))
                    && text.get(end - 1).ends_with('\n');
                u8::from(line) * 2 + u8::from(text.word_edge(at) && text.word_edge(end))
            };
            // `max_by_key` keeps the last of equal scores, so ties go right.
            let best = (lo..=hi).max_by_key(|&at| score(at)).unwrap_or(range.start);
            // Both sides move by the same amount; sliding left needs as
            // many unchanged graphemes before the edit, so nothing underflows.
            let shift = |r: &Range<usize>| r.start + best - range.start..r.end + best - range.start;
            if let Some(slot) = self.out.get_mut(k) {
                *slot = Span {
                    old: shift(&span.old),
                    new: shift(&span.new),
                };
            }
        }
    }

    /// Compare line ids, appending changed line ranges to `out`.
    fn diff_lines(
        &mut self,
        a: &[usize],
        a_at: usize,
        b: &[usize],
        b_at: usize,
        depth: usize,
        out: &mut Vec<Span>,
    ) {
        let (prefix, suffix) = common_ends(a, b);
        let a = sub(a, prefix..a.len() - suffix);
        let b = sub(b, prefix..b.len() - suffix);
        let (a_at, b_at) = (a_at + prefix, b_at + prefix);
        let whole = (a_at..a_at + a.len(), b_at..b_at + b.len());
        if a.is_empty() || b.is_empty() {
            push(out, whole.0, whole.1);
            return;
        }
        let size = a.len() + b.len();
        if self.afford_myers(size) {
            for span in myers_spans(a, b) {
                push(
                    out,
                    a_at + span.old.start..a_at + span.old.end,
                    b_at + span.new.start..b_at + span.new.end,
                );
            }
            return;
        }
        if depth < ANCHOR_DEPTH_LIMIT && self.take(size as u64) {
            let anchors = unique_anchors(a, b);
            if !anchors.is_empty() {
                let (mut i0, mut j0) = (0, 0);
                for (i, j) in anchors.into_iter().chain([(a.len(), b.len())]) {
                    self.diff_lines(
                        sub(a, i0..i),
                        a_at + i0,
                        sub(b, j0..j),
                        b_at + j0,
                        depth + 1,
                        out,
                    );
                    (i0, j0) = (i + 1, j + 1);
                }
                return;
            }
        }
        push(out, whole.0, whole.1);
    }

    /// Refine a changed grapheme stretch by words, then graphemes.
    fn refine(&mut self, old: Range<usize>, new: Range<usize>, may_pair_lines: bool) {
        let (old, new) = self.trim(old, new);
        if old.is_empty() || new.is_empty() {
            self.emit(old, new);
            return;
        }
        let words_a = self.a.words(old.clone());
        let words_b = self.b.words(new.clone());
        if self.afford_myers(words_a.len() + words_b.len()) {
            let texts_a: Vec<&str> = words_a.iter().map(|w| self.a.slice(w.clone())).collect();
            let texts_b: Vec<&str> = words_b.iter().map(|w| self.b.slice(w.clone())).collect();
            let runs: Vec<Span> = myers_spans(&texts_a, &texts_b)
                .into_iter()
                .map(|span| Span {
                    old: covered(&words_a, &span.old, old.end),
                    new: covered(&words_b, &span.new, new.end),
                })
                .collect();
            for run in fold_short_matches(runs) {
                self.refine_graphemes(run.old, run.new);
            }
            return;
        }
        if may_pair_lines {
            let lines_a = self.a.lines(old.clone());
            let lines_b = self.b.lines(new.clone());
            if lines_a.len() > 1 && lines_a.len() == lines_b.len() {
                for (line_a, line_b) in lines_a.into_iter().zip(lines_b) {
                    self.refine(line_a, line_b, false);
                }
                return;
            }
        }
        self.emit(old, new);
    }

    /// Refine a changed run of words grapheme by grapheme.
    fn refine_graphemes(&mut self, old: Range<usize>, new: Range<usize>) {
        let (old, new) = self.trim(old, new);
        if old.is_empty() || new.is_empty() || !self.afford_myers(old.len() + new.len()) {
            self.emit(old, new);
            return;
        }
        let texts_a: Vec<&str> = old.clone().map(|i| self.a.get(i)).collect();
        let texts_b: Vec<&str> = new.clone().map(|j| self.b.get(j)).collect();
        for span in fold_short_matches(myers_spans(&texts_a, &texts_b)) {
            self.emit(
                old.start + span.old.start..old.start + span.old.end,
                new.start + span.new.start..new.start + span.new.end,
            );
        }
    }
}

/// Only fold an incidental single-letter match next to an insertion or
/// deletion. Keep longer stretches of unchanged code out of the edit.
fn fold_short_matches(spans: Vec<Span>) -> Vec<Span> {
    let mut folded: Vec<Span> = Vec::with_capacity(spans.len());
    for mut span in spans {
        while let Some(last) = folded.last() {
            let gap = span.old.start - last.old.end;
            if gap > 1
                || (!last.old.is_empty()
                    && !last.new.is_empty()
                    && !span.old.is_empty()
                    && !span.new.is_empty())
            {
                break;
            }
            if let Some(last) = folded.pop() {
                span = Span {
                    old: last.old.start..span.old.end,
                    new: last.new.start..span.new.end,
                };
            }
        }
        folded.push(span);
    }
    folded
}
