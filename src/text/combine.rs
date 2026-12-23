//! Combine several versions of one text, each edited from the same base.
//!
//! [`combine`] compares every version with the base using [`edits`] and
//! applies all of their changes at once. It succeeds only when the changes
//! are clearly independent, and returns `None` as soon as two versions might
//! disagree. A refusal leaves every input untouched; the caller decides what
//! to do with the conflict.
//!
//! # How it works
//!
//! 1. Every edit of a version gets a *claim*: the stretch of the base it
//!    could affect. A claim starts as the edited range and grows in two
//!    steps.
//!    - **Sliding.** A pure insertion or deletion in repeated text, such as
//!      one more `-` in `---`, can be placed at several offsets with the same
//!      result. The claim covers every such placement, bounded by the
//!      version's neighbouring edits. A replacement can also contain
//!      a repeated prefix or suffix that could move on its own.
//!    - **Tokens.** Changes extend to the edges of any word they affect
//!      in the base or the draft. A word consists of graphemes starting
//!      with a letter, digit or `_`,
//!      with `.` or `,` joining digits, so `1.5` or `1,000` count as one
//!      token. Two versions therefore cannot change different digits of one
//!      value: `10 → 20` and `10 → 13` conflict instead of producing `23`.
//! 2. Claims of one version that overlap or touch merge into one.
//! 3. A sorted sweep puts claims that overlap into one group. Two
//!    replacements may touch without sharing a group; an insertion may not
//!    touch any claim of another version, so its order would be undefined.
//!    A group is settled if its claims have the same edits, which then count
//!    once, or if one version contains what the others add there:
//!    - every claim in the group only inserts whole lines, at a place they
//!      share, and no version has two claims in the group,
//!    - the longest insertion starts with each of the others. It then equals
//!      that other version with more lines after its addition. Text before
//!      an addition could change its meaning, as a new section header in
//!      a TOML file does, so that stays a conflict,
//!    - each shorter insertion has a letter, digit or `_` in it, so a lone
//!      brace or blank line that both happen to add settles nothing.
//!
//!    Any other group is a conflict. [`contested`] reports the groups in
//!    which versions differ, settled or not.
//! 4. The accepted edits are applied to the base. Each edited stretch must
//!    start and end on a grapheme boundary of the result, and where two
//!    versions' claims meet, the result must not fuse two tokens into one.
//!
//! Token lookups use binary search. Sorting the claims costs O(n log n)
//! for n claims. [`edits`] has its own limits.
//!
//! # Limits
//!
//! The check is conservative. It refuses some combinations a person would
//! accept:
//!
//! - Two versions that change different parts of one token, such as both
//!   halves of `fooBar`, conflict.
//! - An insertion directly before or after another version's change
//!   conflicts, even when only one order looks plausible.
//! - Versions that agree on one edit but differ on another edit in the same
//!   token conflict, because only whole claims are recognized as duplicates.
//! - A coarse edit from [`edits`], reported for dense rewrites or inputs past
//!   its limits, claims its whole stretch. If checking repeated prefixes
//!   and suffixes exceeds the comparison budget, the merge stops.
//!
//! It only considers ambiguity that sliding single edits explains. Two
//! versions can still be combined when a completely different alignment of
//! one of them would have overlapped the other, or when a change alters the
//! meaning of untouched text elsewhere; [`combine`] reasons about text, not
//! about the program or prose it encodes. Runs of regional indicator
//! symbols, whose pairing depends on the whole run, are only checked at the
//! edges of each edit.
//!
//! Inputs that are not UTF-8, or that contain a NUL byte, are treated as
//! binary and refused.

use std::borrow::Cow;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::edits;

/// Apply the changes every version made to `base` at once.
///
/// Returns the combined text, or `None` when an input is not UTF-8, contains
/// a NUL byte, or when two versions' changes overlap, touch around an
/// insertion, could slide into each other, or would join graphemes or tokens.
/// Versions equal to `base` contribute nothing, so an empty `versions` slice
/// returns `base`. Identical changes from several versions are applied once.
///
/// The result depends only on the base and on the set of versions, not on
/// their order. Lines that one version adds count once if another version
/// adds them too and continues with more lines. That is how someone settles
/// two additions: append the second one in the version that has the first.
/// Competing edits within a single word or number conflict,
/// even if they affect different letters or digits. A successful merge
/// still requires review. It can change the meaning of the program.
///
/// ```
/// use litze::text::combine;
///
/// let base = b"timeout = 10\nretries = 2\n";
/// let a = b"timeout = 30\nretries = 2\n";
/// let b = b"timeout = 10\nretries = 5\n";
/// assert_eq!(
///     combine(base, &[a, b]).as_deref(),
///     Some(&b"timeout = 30\nretries = 5\n"[..])
/// );
///
/// // One version already has the line that the other one adds.
/// let d = b"timeout = 10\nretries = 2\nproxy = none\n";
/// let e = b"timeout = 10\nretries = 2\nproxy = none\ncolor = auto\n";
/// assert_eq!(combine(base, &[d, e]).as_deref(), Some(&e[..]));
///
/// // Two different new values for one number are a conflict.
/// let c = b"timeout = 20\nretries = 2\n";
/// assert_eq!(combine(base, &[a, c]), None);
/// ```
#[must_use]
pub fn combine(base: &[u8], versions: &[&[u8]]) -> Option<Vec<u8>> {
    let base = plain_text(base)?;
    let mut changed = Vec::new();
    for version in versions {
        let version = plain_text(version)?;
        if version != base {
            changed.push(version);
        }
    }
    changed.sort_unstable();
    changed.dedup();
    match changed.as_slice() {
        [] => return Some(base.as_bytes().to_vec()),
        [only] => return Some(only.as_bytes().to_vec()),
        _ => {}
    }
    let mut accepted = Vec::new();
    for mut group in groups(base, changed.into_iter().enumerate())? {
        let winner = group.winner(base)?;
        accepted.push(group.claims.swap_remove(winner));
    }
    apply(base, &accepted).map(String::into_bytes)
}

/// A place where versions differ in what they do with the same stretch of
/// the base. See [`contested`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Contest {
    /// The bytes of the base that the versions replace. Empty if they only
    /// insert text.
    pub base: Range<usize>,
    /// Each version involved, by its index in the input, with the bytes it
    /// has there. Empty bytes mean that the version deletes the stretch.
    pub sides: Vec<(usize, Range<usize>)>,
    /// The first version that contains what all others add here, so
    /// [`combine`] takes its text. `None` is a conflict.
    pub settled_by: Option<usize>,
}

/// The places where versions disagree, in base order.
///
/// Explains [`combine`]: it returns `None` for every unsettled place.
/// Changes that several versions make identically aren't listed. Returns
/// `None` if an input isn't text or a comparison exceeds its limits.
/// [`combine`] can also refuse without an unsettled place, when separate
/// changes would join into one word or character.
///
/// ```
/// use litze::text::contested;
///
/// let places = contested(b"one\n", &[b"one\ntwo\n", b"one\nzwei\n"]).unwrap();
/// assert_eq!(places.len(), 1);
/// assert_eq!(places[0].base, 4..4);
/// assert_eq!(places[0].sides, [(0, 4..8), (1, 4..9)]);
/// assert_eq!(places[0].settled_by, None);
/// ```
#[must_use]
pub fn contested(base: &[u8], versions: &[&[u8]]) -> Option<Vec<Contest>> {
    let base = plain_text(base)?;
    let mut changed = Vec::new();
    for (index, version) in versions.iter().enumerate() {
        let version = plain_text(version)?;
        if version != base {
            changed.push((index, version));
        }
    }
    // Like combine, don't compare anything if there is only one new text.
    if changed
        .windows(2)
        .all(|pair| matches!(pair, [a, b] if a.1 == b.1))
    {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for group in groups(base, changed.into_iter())? {
        if group.agrees() {
            continue;
        }
        let settled_by = group
            .winner(base)
            .and_then(|winner| group.claims.get(winner))
            .map(|claim| claim.version);
        let edits = || group.claims.iter().flat_map(|claim| &claim.changes);
        let start = edits().map(|change| change.old.start).min()?;
        let end = edits().map(|change| change.old.end).max()?;
        let mut sides: Vec<(usize, Range<usize>)> = Vec::new();
        for claim in &group.claims {
            match sides.iter_mut().find(|(index, _)| *index == claim.version) {
                Some((_, stretch)) => stretch.end = stretch.end.max(claim.stretch.end),
                None => sides.push((claim.version, claim.stretch.clone())),
            }
        }
        sides.sort_unstable_by_key(|(index, _)| *index);
        out.push(Contest {
            base: start..end,
            sides,
            settled_by,
        });
    }
    Some(out)
}

/// One accepted edit: bytes `old` of the base become `new`.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Change<'t> {
    old: Range<usize>,
    new: &'t str,
}

/// The stretch of the base that a group of edits from one version may
/// affect.
#[derive(Debug)]
struct Claim<'t> {
    /// Which version made these edits.
    version: usize,
    /// What the edits cover in that version.
    stretch: Range<usize>,
    span: Range<usize>,
    /// An insertion could land on the start of the span.
    sticky_start: bool,
    /// An insertion could land on the end of the span.
    sticky_end: bool,
    changes: Vec<Change<'t>>,
}

impl Claim<'_> {
    /// Grow to cover `other` as well, keeping the sticky ends of whichever
    /// claim reaches furthest.
    fn widen(&mut self, other: &Self) {
        let start = self.span.start.min(other.span.start);
        let end = self.span.end.max(other.span.end);
        self.sticky_start = (self.span.start == start && self.sticky_start)
            || (other.span.start == start && other.sticky_start);
        self.sticky_end = (self.span.end == end && self.sticky_end)
            || (other.span.end == end && other.sticky_end);
        self.span = start..end;
    }
}

/// Claims that overlap, sorted by span.
#[derive(Debug)]
struct Group<'t> {
    span: Range<usize>,
    sticky_end: bool,
    claims: Vec<Claim<'t>>,
}

impl Group<'_> {
    /// Whether every claim makes the same edits.
    fn agrees(&self) -> bool {
        self.claims
            .windows(2)
            .all(|pair| matches!(pair, [a, b] if a.changes == b.changes))
    }

    /// The claim that stands for the whole group, or `None` if it conflicts.
    fn winner(&self, base: &str) -> Option<usize> {
        if self.agrees() {
            return Some(0);
        }
        // The longest insertion, and the first of those for a fixed choice.
        let mut winner = 0;
        let mut longest = 0;
        for (index, claim) in self.claims.iter().enumerate() {
            let length = claim.insertion()?.new.len();
            if length > longest {
                (winner, longest) = (index, length);
            }
        }
        let all = self.claims.get(winner)?;
        let mut versions: Vec<usize> = self.claims.iter().map(|claim| claim.version).collect();
        versions.sort_unstable();
        // Two separate additions could both match one copy of the text.
        if versions
            .windows(2)
            .any(|pair| matches!(pair, [a, b] if a == b))
        {
            return None;
        }
        self.claims
            .iter()
            .enumerate()
            .all(|(index, claim)| index == winner || contains(base, all, claim))
            .then_some(winner)
    }
}

impl<'t> Claim<'t> {
    /// The only edit of this claim, if it inserts text and removes none.
    fn insertion(&self) -> Option<&Change<'t>> {
        match self.changes.as_slice() {
            [only] if only.old.is_empty() => Some(only),
            _ => None,
        }
    }
}

/// Whether `all` inserts the lines that `part` inserts and then more, at
/// a place in the base where both can stand.
fn contains(base: &str, all: &Claim<'_>, part: &Claim<'_>) -> bool {
    let (Some(longer), Some(shorter)) = (all.insertion(), part.insertion()) else {
        return false;
    };
    // An insertion after `#[test]` can also stand before it, where it may
    // line up with an addition that doesn't end in `#[test]`. The spans say
    // how far up both can go.
    let up = all.span.start.max(part.span.start);
    let first = match base.get(..up) {
        Some(head) if head.is_empty() || head.ends_with('\n') => up,
        _ => base
            .get(up..)
            .and_then(|rest| rest.find('\n'))
            .map_or(base.len(), |line| up + line + 1),
    };
    [first, shorter.old.start, longer.old.start]
        .into_iter()
        .any(|at| {
            let line_start = base
                .get(..at)
                .is_some_and(|head| head.is_empty() || head.ends_with('\n'));
            let (true, Some(all), Some(part)) = (
                line_start,
                slide(base, longer, at),
                slide(base, shorter, at),
            ) else {
                return false;
            };
            all.ends_with('\n')
                && part.ends_with('\n')
                && part.graphemes(true).any(wordish)
                && all.starts_with(&*part)
        })
}

/// The text to insert at `to` for the same result as `change`, or `None` if
/// no text does that.
fn slide<'t>(base: &str, change: &Change<'t>, to: usize) -> Option<Cow<'t, str>> {
    let from = change.old.start;
    if to == from {
        return Some(Cow::Borrowed(change.new));
    }
    if from < to {
        let gap = base.get(from..to)?;
        let moved = format!("{}{gap}", change.new);
        moved
            .strip_prefix(gap)
            .map(|text| Cow::Owned(text.to_string()))
    } else {
        let gap = base.get(to..from)?;
        let moved = format!("{gap}{}", change.new);
        moved
            .strip_suffix(gap)
            .map(|text| Cow::Owned(text.to_string()))
    }
}

fn plain_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// The claims of one version, sorted and separated by unclaimed text.
fn claims_of<'t>(
    base: &str,
    version: usize,
    after: &'t str,
    original: &[Range<usize>],
) -> Option<Vec<Claim<'t>>> {
    let list = edits(base, after);
    if list.is_empty() {
        return None;
    }
    let revised = tokens(after);
    let mut own: Vec<Claim<'t>> = Vec::with_capacity(list.len());
    let mut lower = 0;
    for (index, edit) in list.iter().enumerate() {
        let upper = list
            .get(index + 1)
            .map_or(base.len(), |next| next.old.start);
        if edit.old.start < lower || edit.old.start > edit.old.end || edit.old.end > upper {
            return None;
        }
        let old = base.get(edit.old.clone())?;
        let new = after.get(edit.new.clone())?;
        let (prefix, sticky_left) = reach(base.get(lower..edit.old.start)?, old, new, true)?;
        let (suffix, sticky_right) = reach(base.get(edit.old.end..upper)?, old, new, false)?;
        let (lo, hi) = (edit.old.start - prefix, edit.old.end + suffix);
        // Include unchanged characters that became part of the edited
        // token. Otherwise prefixing 10 with 2 and appending 5 to 10
        // could silently turn two different limits into 2105.
        let left = inside(&revised, edit.new.start).map_or(0, |token| edit.new.start - token.start);
        let right = inside(&revised, edit.new.end).map_or(0, |token| token.end - edit.new.end);
        let start = lo.min(edit.old.start - left.min(edit.old.start - lower));
        let end = hi.max(edit.old.end + right.min(upper - edit.old.end));
        let start = inside(original, start).map_or(start, |token| token.start);
        let end = inside(original, end).map_or(end, |token| token.end);
        let claim = Claim {
            version,
            stretch: edit.new.clone(),
            span: start..end,
            sticky_start: sticky_left && lo == start,
            sticky_end: sticky_right && hi == end,
            changes: vec![Change {
                old: edit.old.clone(),
                new,
            }],
        };
        match own.last_mut() {
            Some(previous) if claim.span.start <= previous.span.end => {
                previous.widen(&claim);
                previous.stretch.end = claim.stretch.end;
                previous.changes.extend(claim.changes);
            }
            _ => own.push(claim),
        }
        lower = edit.old.end;
    }
    Some(own)
}

/// How much unchanged text an edit could also occupy, and whether an
/// insertion could land at that edge. Examine the gap on one side at a time.
/// For the left gap we compare backwards, starting next to the edit.
fn reach(gap: &str, old: &str, new: &str, left: bool) -> Option<(usize, bool)> {
    if gap.is_empty() {
        return Some((0, old.is_empty()));
    }

    // Diff can fold a replacement and a neighbouring insertion or
    // deletion together. In a--b -> AA-b, the diff replaces a- with AA.
    // The removed dash can still be either dash. Test every nonempty
    // suffix (prefix on the left) that could be the inserted/deleted part,
    // including the whole old or new text: a replacement can also read as
    // a deletion next to an insertion, and either can slide on its own.
    let mut budget = 16 * (gap.len() + old.len() + new.len());
    let (mut old_reach, mut new_reach) = (0, 0);
    for (part, furthest) in [(old, &mut old_reach), (new, &mut new_reach)] {
        for (i, cluster) in part.grapheme_indices(true) {
            let unit = if left {
                part.get(..i + cluster.len())?
            } else {
                part.get(i..)?
            };
            // Moving this part through the gap rotates it one byte at a
            // time. Any matched prefix counts, even a partial rotation of a
            // multi-grapheme part; the reach is cut to whole graphemes below.
            let matched = if left {
                matching(gap.bytes().rev(), unit.bytes().rev(), &mut budget)?
            } else {
                matching(gap.bytes(), unit.bytes(), &mut budget)?
            };
            *furthest = (*furthest).max(matched);
            if *furthest == gap.len() {
                break;
            }
        }
    }
    // Align first, then pick the sticky side: a longer raw match ending
    // inside a grapheme must not hide the other side reaching the same
    // whole-grapheme boundary.
    let raw = old_reach.max(new_reach);
    let aligned = if raw == 0 || raw == gap.len() {
        raw
    } else {
        let edges = gap.grapheme_indices(true).map(|(i, _)| i);
        if left {
            edges.map(|i| gap.len() - i).find(|&n| n <= raw)
        } else {
            edges.take_while(|&n| n <= raw).last()
        }
        .unwrap_or(0)
    };
    Some((
        aligned,
        old.is_empty() || (new_reach >= aligned && aligned > 0),
    ))
}

/// Cap comparisons across all possible folded parts, so periodic input
/// cannot force quadratic work. Exhaustion leaves the conflict unresolved.
fn matching(
    gap: impl Iterator<Item = u8>,
    unit: impl Iterator<Item = u8> + Clone,
    budget: &mut usize,
) -> Option<usize> {
    let mut n = 0;
    for (a, b) in gap.zip(unit.cycle()) {
        *budget = budget.checked_sub(1)?;
        if a != b {
            break;
        }
        n += 1;
    }
    Some(n)
}

/// Whether a grapheme belongs in a token: it starts with a letter, digit or `_`.
fn wordish(grapheme: &str) -> bool {
    grapheme
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn numeric(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(char::is_numeric)
}

/// The tokens of `text` as sorted, disjoint byte ranges. Treat the sign
/// and decimal point of a numeric literal as part of the same value.
/// This is a conservative text heuristic, independent of source language.
fn tokens(text: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut iter = text.grapheme_indices(true).peekable();
    let mut prev = "";
    let mut prev_digit = false;
    while let Some((at, g)) = iter.next() {
        let end = at + g.len();
        let sign = matches!(g, "-" | "+");
        let decimal = g == ".";
        let separator = decimal || g == ",";
        let followed_by_digit =
            (separator || sign) && iter.peek().is_some_and(|(_, next)| numeric(next));
        let exponent = sign && matches!(prev, "e" | "E") && prev_digit;
        let unary = !wordish(prev) && !matches!(prev, ")" | "]" | "}");
        let signed_fraction = sign
            && unary
            && text
                .get(end..)
                .and_then(|tail| tail.strip_prefix('.'))
                .and_then(|tail| tail.chars().next())
                .is_some_and(char::is_numeric);
        let join = followed_by_digit && ((separator && numeric(prev)) || exponent);
        let prefix = signed_fraction || (followed_by_digit && unary && (sign || decimal));
        if wordish(g) || join || prefix {
            match out.last_mut() {
                Some(token) if token.end == at => token.end = end,
                _ => out.push(at..end),
            }
        }
        prev_digit = numeric(prev);
        prev = g;
    }
    out
}

/// The token that contains `at` strictly inside it.
fn inside(tokens: &[Range<usize>], at: usize) -> Option<&Range<usize>> {
    let index = tokens.partition_point(|token| token.end <= at);
    tokens.get(index).filter(|token| token.start < at)
}

/// Compare every version with the base and group the claims that overlap.
fn groups<'t>(
    base: &str,
    versions: impl Iterator<Item = (usize, &'t str)>,
) -> Option<Vec<Group<'t>>> {
    let tokens = tokens(base);
    let mut claims = Vec::new();
    for (index, after) in versions {
        claims.extend(claims_of(base, index, after, &tokens)?);
    }
    claims.sort_by_key(|claim| (claim.span.start, claim.span.end));
    let mut out: Vec<Group<'t>> = Vec::with_capacity(claims.len());
    for claim in claims {
        if let Some(last) = out.last_mut() {
            let touching = claim.span.start == last.span.end;
            if claim.span.start < last.span.end
                || (touching && (last.sticky_end || claim.sticky_start))
            {
                if claim.span.end > last.span.end {
                    (last.span.end, last.sticky_end) = (claim.span.end, claim.sticky_end);
                } else if claim.span.end == last.span.end {
                    last.sticky_end |= claim.sticky_end;
                }
                last.claims.push(claim);
                continue;
            }
        }
        out.push(Group {
            span: claim.span.clone(),
            sticky_end: claim.sticky_end,
            claims: vec![claim],
        });
    }
    Some(out)
}

/// Apply accepted claims to `base` and check the seams in the result.
fn apply(base: &str, claims: &[Claim<'_>]) -> Option<String> {
    let mut out = String::with_capacity(base.len());
    let mut edges = Vec::new();
    let mut gaps = Vec::new();
    let mut at = 0;
    for claim in claims {
        if !edges.is_empty() {
            // A word in the result must not straddle two contributions,
            // even if unchanged punctuation separates the edits in base.
            let next = claim.changes.first()?.old.start;
            gaps.push(out.len()..out.len() + next.checked_sub(at)?);
        }
        for change in &claim.changes {
            out.push_str(base.get(at..change.old.start)?);
            edges.push(out.len());
            out.push_str(change.new);
            edges.push(out.len());
            at = change.old.end;
        }
    }
    out.push_str(base.get(at..)?);
    // Check sorted output boundaries in one forward pass. Starting a
    // fresh cursor per edit can rescan a run of regional indicators.
    let mut boundaries = out
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain(std::iter::once(out.len()))
        .peekable();
    for edge in edges {
        while boundaries.next_if(|&i| i < edge).is_some() {}
        if boundaries.peek() != Some(&edge) {
            return None;
        }
    }
    if !gaps.is_empty() {
        let result = tokens(&out);
        for gap in gaps {
            if inside(&result, gap.start).is_some_and(|word| gap.end < word.end) {
                return None;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::format_collect)]
mod tests {
    use super::{Contest, combine, contested, tokens};

    /// Combine string versions in every order and check that the order does
    /// not change the outcome.
    fn merge(base: &str, versions: &[&str]) -> Option<String> {
        let mut orders = Vec::new();
        permutations(&mut versions.to_vec(), versions.len(), &mut orders);
        let mut outcomes = orders.iter().map(|order| {
            let bytes: Vec<&[u8]> = order.iter().map(|v| v.as_bytes()).collect();
            combine(base.as_bytes(), &bytes).map(|out| {
                assert!(std::str::from_utf8(&out).is_ok());
                String::from_utf8_lossy(&out).into_owned()
            })
        });
        let first = outcomes.next()?;
        for other in outcomes {
            assert_eq!(other, first, "order changed the outcome for {versions:?}");
        }
        first
    }

    // Heap's algorithm.
    fn permutations<'a>(items: &mut Vec<&'a str>, k: usize, out: &mut Vec<Vec<&'a str>>) {
        if k <= 1 {
            out.push(items.clone());
            return;
        }
        for i in 0..k - 1 {
            permutations(items, k - 1, out);
            if k % 2 == 0 {
                items.swap(i, k - 1);
            } else {
                items.swap(0, k - 1);
            }
        }
        permutations(items, k - 1, out);
    }

    #[test]
    fn no_versions_or_unchanged_versions_return_the_base() {
        assert_eq!(merge("a = 1\n", &[]).as_deref(), Some("a = 1\n"));
        assert_eq!(
            merge("a = 1\n", &["a = 1\n", "a = 1\n"]).as_deref(),
            Some("a = 1\n")
        );
        assert_eq!(merge("", &[""]).as_deref(), Some(""));
    }

    #[test]
    fn a_single_version_comes_back_unchanged() {
        for (base, version) in [
            ("a = 1\n", "a = 2\n"),
            ("", "new file\n"),
            ("gone\n", ""),
            ("---x", "----x"),
            ("café 😀\n", "cafe 👩\u{200D}💻\n"),
            ("#+", "👩\u{200D}+"),
            ("line\r\nend\r\n", "line\nend\r\n"),
        ] {
            assert_eq!(
                merge(base, &[version]).as_deref(),
                Some(version),
                "{base:?}"
            );
        }
    }

    #[test]
    fn disjoint_lines_combine() {
        let base = "one\ntwo\nthree\nfour\n";
        let out = merge(
            base,
            &[
                "ONE\ntwo\nthree\nfour\n",
                "one\ntwo\nthree\nFOUR\n",
                "one\ntwo\n3\nfour\n",
            ],
        );
        assert_eq!(out.as_deref(), Some("ONE\ntwo\n3\nFOUR\n"));
    }

    #[test]
    fn disjoint_changes_on_one_line_combine() {
        let base = "let a = 1; let b = 2;\n";
        let out = merge(
            base,
            &["let a = 3; let b = 2;\n", "let a = 1; let b = 4;\n"],
        );
        assert_eq!(out.as_deref(), Some("let a = 3; let b = 4;\n"));
        let out = merge("a b", &["x b", "a y"]);
        assert_eq!(out.as_deref(), Some("x y"));
    }

    #[test]
    fn adjacent_substitutions_combine() {
        assert_eq!(merge("a+b", &["a-b", "c+b"]).as_deref(), Some("c-b"));
        assert_eq!(merge("f(x)", &["f[x)", "f(x]"]).as_deref(), Some("f[x]"));
        assert_eq!(
            merge("x = (1)", &["x = [1)", "x = (2)"]).as_deref(),
            Some("x = [2)")
        );
    }

    #[test]
    fn identical_changes_count_once() {
        let base = "teh cat\nsat\n";
        assert_eq!(
            merge(base, &["the cat\nsat\n", "the cat\nsat\n"]).as_deref(),
            Some("the cat\nsat\n")
        );
        assert_eq!(
            merge(base, &["the cat\nsat\n", "the cat\nstood\n", base]).as_deref(),
            Some("the cat\nstood\n")
        );
        assert_eq!(merge("ab", &["xab", "xab"]).as_deref(), Some("xab"));
        assert_eq!(merge("", &["x", "x"]).as_deref(), Some("x"));
    }

    #[test]
    fn a_version_holding_the_other_addition_settles_it() {
        let base = "one\n}\ntwo\n";
        let at = |text: &str| format!("one\n}}\n{text}two\n");
        let (a, b, c) = ("fn a() {\n}\n", "fn b() {\n}\n", "fn c() {\n}\n");
        let (ab, abc) = (at(&[a, b].concat()), at(&[a, b, c].concat()));
        // Any order works, by appending to whichever addition comes first.
        assert_eq!(merge(base, &[&at(a), &ab]), Some(ab.clone()));
        let ba = at(&[b, a].concat());
        assert_eq!(merge(base, &[&ba, &at(b)]), Some(ba));
        assert_eq!(merge(base, &[&at(a), &ab, &abc]), Some(abc.clone()));
        assert_eq!(merge(base, &[&at(a), &at(a), &abc]), Some(abc));
        // Before a similar test, where the diff puts the shared `#[test]`
        // line first, and with a helper that has no such line.
        let base = "x\n#[test]\nfn z() {}\n";
        let one = "x\n#[test]\nfn a() {}\n#[test]\nfn z() {}\n";
        let two = "x\n#[test]\nfn a() {}\nfn help() {}\n#[test]\nfn z() {}\n";
        assert_eq!(merge(base, &[one, two]).as_deref(), Some(two));
        // The end of the file, an empty file and CRLF line endings.
        assert_eq!(
            merge("x\n", &["x\na\n", "x\na\nb\n"]).as_deref(),
            Some("x\na\nb\n")
        );
        assert_eq!(merge("", &["a\n", "a\nb\n"]).as_deref(), Some("a\nb\n"));
        assert_eq!(
            merge("x\r\n", &["x\r\na\r\n", "x\r\na\r\nb\r\n"]).as_deref(),
            Some("x\r\na\r\nb\r\n")
        );
        // The rest of both versions still combines.
        assert_eq!(
            merge(
                "k = 1\nx\ny\n",
                &["k = 2\nx\na\ny\n", "k = 1\nx\na\nb\ny\n"]
            )
            .as_deref(),
            Some("k = 2\nx\na\nb\ny\n")
        );
    }

    #[test]
    fn additions_that_only_look_contained_conflict() {
        for (base, a, b) in [
            // The same line inside another version's new block.
            ("x\ny\n", "x\nreturn;\ny\n", "x\nif z {\nreturn;\n}\ny\n"),
            (
                "x\ny\n",
                "x\nreturn;\ny\n",
                "x\nif z { // }\nreturn;\n}\ny\n",
            ),
            // The same line under another header.
            (
                "[dependencies]\nserde = \"1\"\n",
                "[dependencies]\nserde = \"1\"\nanyhow = \"1\"\n",
                "[dependencies]\nserde = \"1\"\n\n[dev-dependencies]\nanyhow = \"1\"\n",
            ),
            (
                "def f():\n    setup()\n",
                "def f():\n    setup()\n    cleanup()\n",
                "def f():\n    setup()\n\ndef g():\n    cleanup()\n",
            ),
            ("x\n", "x\nrun();\n", "x\n/*\nrun();\n*/\n"),
            // Nothing in it that identifies the addition.
            ("x\ny\n", "x\n}\ny\n", "x\n}\nz\ny\n"),
            ("x\ny\n", "x\n\ny\n", "x\n\nz\ny\n"),
            // Part of a line, and lines in another order or with a gap.
            ("x\ny\n", "x\nb\ny\n", "x\nab\ny\n"),
            ("x\ny\n", "x\na\nb\ny\n", "x\nb\na\ny\n"),
            ("x\ny\n", "x\na\nb\ny\n", "x\na\nc\nb\ny\n"),
            ("f()", "f(x)", "f(x, y)"),
            // The larger version also changes what was there.
            ("x\ny\n", "x\na\ny\n", "x\na\nb\nz\n"),
        ] {
            assert_eq!(merge(base, &[a, b]), None, "{base:?} {a:?} {b:?}");
        }
        // One copy can't stand for two separate additions.
        let twice = "x\na\nx\na\nx\n";
        let once = "x\na\nb\nx\nx\n";
        if let Some(out) = merge("x\nx\nx\n", &[twice, once]) {
            assert_eq!(out.matches("a\n").count(), 2, "{out:?}");
        }
    }

    #[test]
    fn random_settled_additions_keep_every_line() {
        let mut seed = 0x9e37_79b9_u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as usize % n
        };
        // Blocks share lines with each other and with the base, so additions
        // can slide.
        let blocks = [
            "\n#[test]\nfn a() {\n    stop();\n}\n",
            "\n#[test]\nfn b() {\n    stop();\n}\n",
            "\n#[test]\nfn c() {\n    go();\n    stop();\n}\n",
            "fn d() {\n}\n",
        ];
        let (mut settled, mut rounds) = (0, 0);
        for _ in 0..2000 {
            let lines = 1 + next(4);
            let base: Vec<&str> = (0..lines)
                .map(|_| ["\n#[test]\nfn z() {\n    stop();\n}\n", "end\n", "}\n"][next(3)])
                .collect();
            let at = next(lines + 1);
            let version = |added: &str| {
                let (head, tail) = base.split_at(at);
                [head.concat(), added.to_string(), tail.concat()].concat()
            };
            let mut order: Vec<&str> = blocks.to_vec();
            for i in (1..order.len()).rev() {
                order.swap(i, next(i + 1));
            }
            order.truncate(2 + next(3));
            let all = version(&order.concat());
            let one = version(&order[..=next(order.len())].concat());
            let two = version(&order[..=next(order.len())].concat());
            rounds += 1;
            // Never anything but the settled text, or an honest refusal.
            if let Some(out) = merge(&base.concat(), &[&one, &two, &all]) {
                assert_eq!(out, all, "{base:?} {one:?} {two:?}");
                settled += 1;
            }
        }
        // A few tiny repetitive files stay a conflict.
        assert!(
            settled * 100 >= rounds * 99,
            "{settled} of {rounds} settled"
        );
    }

    #[test]
    fn contested_places_explain_the_outcome() {
        let base = b"one\ntwo\nthree\n";
        let a = b"ONE\ntwo\nthree\na\n";
        let b = b"eins\ntwo\nthree\na\nb\n";
        let same = b"ONE\ntwo\nthree\n";
        assert_eq!(
            contested(base, &[a, base, b]),
            Some(vec![
                Contest {
                    base: 0..3,
                    sides: vec![(0, 0..3), (2, 0..4)],
                    settled_by: None,
                },
                Contest {
                    base: 14..14,
                    sides: vec![(0, 14..16), (2, 15..19)],
                    settled_by: Some(2),
                },
            ])
        );
        assert_eq!(contested(base, &[same, same]), Some(Vec::new()));
        assert_eq!(contested(base, &[b"\0"]), None);
        // One new text needs no comparison, however repetitive it is.
        let long = format!("a{}+", "-".repeat(4352));
        let short = format!("A{}+", "-".repeat(4096));
        let same = [short.as_bytes(), short.as_bytes()];
        assert_eq!(contested(long.as_bytes(), &same), Some(Vec::new()));
        assert_eq!(combine(long.as_bytes(), &same), Some(short.into_bytes()));
    }

    #[test]
    fn different_new_values_for_one_value_conflict() {
        for versions in [
            ["x = 10\n", "x = 20\n", "x = 30\n"],
            ["x = 1000", "x = 2000", "x = 1005"],
            ["x = 10", "x = 210", "x = 105"],
            ["name = id", "name = user_id", "name = id_str"],
            ["x = 10\n", "x = 20\n", "x = 13\n"],
            ["x = 10\n", "x = 20\n", "x = 100\n"],
            ["x = 1.5\n", "x = 2.5\n", "x = 1.7\n"],
            ["x = 1,000\n", "x = 2,000\n", "x = 1,005\n"],
            ["name = foo\n", "name = fob\n", "name = goo\n"],
            ["naïve\n", "näive\n", "naïvE\n"],
        ] {
            assert_eq!(merge(versions[0], &versions[1..]), None, "{versions:?}");
        }
    }

    #[test]
    fn overlapping_changes_conflict() {
        assert_eq!(merge("a b c", &["a X c", "a Y c"]), None);
        assert_eq!(merge("a b c", &["a X c", "a"]), None);
        // A replacement next to a deletion has one outcome.
        assert_eq!(merge("a b c", &["a X c", "a b"]).as_deref(), Some("a X"));
        assert_eq!(merge("one\ntwo\n", &["", "one\n2\n"]), None);
    }

    #[test]
    fn insertions_at_one_offset_or_touching_a_change_conflict() {
        assert_eq!(merge("x;y", &["x;!y", "x;?y"]), None);
        assert_eq!(merge("x;y", &["x;!y", "x;z"]), None);
        assert_eq!(merge("x;y", &["x;!y", "xy"]), None);
        assert_eq!(merge("x;y", &["x;!y", "x:y"]), None);
        assert_eq!(merge("", &["x", "y"]), None);
        // A gap of one untouched grapheme keeps the order clear.
        assert_eq!(merge("x;y", &["!x;y", "x;z"]).as_deref(), Some("!x;z"));
    }

    #[test]
    fn edits_that_could_slide_into_each_other_conflict() {
        // `---x` could be the new dash before or after the replaced one.
        assert_eq!(merge("--x", &["---x", "-+x"]), None);
        assert_eq!(merge("aaa", &["aaaa", "aa"]), None);
        assert_eq!(merge("abab", &["ab", "abaX"]), None);
        assert_eq!(merge("x  y", &["x   y", "x  z"]), None);
        assert_eq!(merge("a\n\n\nb\n", &["a\n\nb\n", "a\n\n\n\nb\n"]), None);
        // A sliding deletion next to a replacement has one outcome.
        assert_eq!(merge("--x", &["-x", "--y"]).as_deref(), Some("-y"));
        assert_eq!(merge("a  b", &["a b", "a  c"]).as_deref(), Some("a c"));
    }

    #[test]
    fn replacements_folded_with_a_sliding_edit_conflict() {
        for (base, a, b) in [
            ("a--b", "A-b", "a-+b"),
            ("a--b", "AA-b", "a-+b"),
            ("ab--c", "X---c", "ab-+c"),
            ("a--b", "-b", "a-+b"),
            ("a--b", "AA---b", "a-+b"),
            ("a--b", "A---b", "a--!B"),
            ("b--a", "b---AA", "b+-a"),
            ("a-:-:b", "AAA-:b", "a-:+:b"),
            ("é--b", "A-b", "é-+b"),
            ("é--b", "A---b", "é-+b"),
            ("a--b", "A-b", "a+-b"),
            ("a--b", "A---b", "a+-b"),
            ("a--b", "A---b", "a-+b"),
            ("b--a", "b-A", "b+-a"),
            ("b--a", "b-A", "b-+a"),
            ("b--a", "b---A", "b+-a"),
            ("b--a", "b---A", "b-+a"),
            ("a\n-\n-\nb\n", "A\n-\nb\n", "a\n-\n+\nb\n"),
            ("a\n-\n-\nb\n", "A\n-\n-\n-\nb\n", "a\n-\n+\nb\n"),
            ("b\n-\n-\na\n", "b\n-\nA\n", "b\n+\n-\na\n"),
            ("b\n-\n-\na\n", "b\n-\n-\n-\nA\n", "b\n+\n-\na\n"),
        ] {
            assert_eq!(merge(base, &[a, b]), None, "{base:?} {a:?} {b:?}");
        }
        // Without a repeated run the edits stay apart.
        assert_eq!(merge("a-:b", &["A:b", "a-;b"]).as_deref(), Some("A;b"));
    }

    #[test]
    fn sticky_side_is_chosen_after_grapheme_alignment() {
        // A longer deletion ending inside a grapheme must not hide an
        // insertion that reaches the same whole-grapheme boundary.
        for (base, a, b) in [
            ("-è-é", "A--é", "-è-E"),
            ("-e\u{300}-e\u{301}", "A--e\u{301}", "-e\u{300}-E"),
            ("-\r-\r\nx", "A--\r\nx", "-\r-\nx"),
            ("a\u{301}-e\u{301}-", "a\u{301}--A", "E-e\u{301}-"),
        ] {
            assert_eq!(merge(base, &[a, b]), None, "{base:?} {a:?} {b:?}");
        }
        // The deletion reaching the whole gap must not stop the insertion pass.
        assert_eq!(super::reach("a", "ax", "ya", false), Some((1, true)));
    }

    #[test]
    fn whole_replacements_and_partial_rotations_can_slide() {
        // A whole replaced side can also read as a deletion beside an
        // insertion, and part of a multi-grapheme rotation can still reach
        // another version's edit.
        for (base, a, b) in [
            ("a---c", "a--bc", "a+--c"),
            ("ab--c", "a---c", "ab-+c"),
            ("a:-:b", "A:b", "a:-;b"),
            ("x, y", "X, z, y", "x; y"),
            ("call(foo, bar)", "call(baz, mid, bar)", "call(foo)"),
            ("a\n\n\nc", "a\n\nbc", "a+\n\nc"),
            ("ab\n\nc", "a\n\n\nc", "ab\n+c"),
        ] {
            assert_eq!(merge(base, &[a, b]), None, "{base:?} {a:?} {b:?}");
        }
    }

    #[test]
    fn repeated_folded_parts_exhaust_the_budget_without_guessing() {
        let gap = format!("{}+", "-".repeat(4096));
        let old = format!("a{}", "-".repeat(256));
        assert_eq!(super::reach(&gap, &old, "A", false), None);
    }

    #[test]
    fn shifts_keep_whole_graphemes() {
        for (base, versions, expected) in [
            (
                "hello\r\nworld\r\n",
                ["hello\nworld\r\n", "HELLO\r\nworld\r\n"],
                "HELLO\nworld\r\n",
            ),
            (
                "👩\u{200D}💻 hello\n",
                ["👩\u{200D}🔬 hello\n", "👩\u{200D}💻 world\n"],
                "👩\u{200D}🔬 world\n",
            ),
            ("🇩🇪 hello\n", ["🇫🇷 hello\n", "🇩🇪 world\n"], "🇫🇷 world\n"),
            (
                "e\u{301} hello\n",
                ["a\u{301} hello\n", "e\u{301} world\n"],
                "a\u{301} world\n",
            ),
            (
                "hello e\u{301}\n",
                ["world e\u{301}\n", "hello e\u{300}\n"],
                "world e\u{300}\n",
            ),
        ] {
            assert_eq!(
                merge(base, &versions).as_deref(),
                Some(expected),
                "{base:?}"
            );
        }
    }

    #[test]
    fn unicode_changes_combine_at_grapheme_boundaries() {
        let base = "naïve café 😀 你好 世界\n";
        let out = merge(
            base,
            &[
                "naive café 😀 你好 世界\n",
                "naïve café 🎉 你好 世界\n",
                "naïve café 😀 您好 地球\n",
            ],
        );
        assert_eq!(out.as_deref(), Some("naive café 🎉 您好 地球\n"));
        let base = "e\u{301} 👩\u{200D}💻 🇩🇪\n";
        let out = merge(base, &["é 👩\u{200D}💻 🇩🇪\n", "e\u{301} 👩\u{200D}💻 🇫🇷\n"]);
        assert_eq!(out.as_deref(), Some("é 👩\u{200D}💻 🇫🇷\n"));
    }

    #[test]
    fn changes_that_join_graphemes_or_tokens_conflict() {
        // Each change alone is fine; together they form one emoji.
        assert_eq!(merge("#+", &["👩\u{200D}+", "#💻"]), None);
        // Together the changes would form one number or word.
        assert_eq!(merge("1+2", &["1.2", "1+3"]), None);
        assert_eq!(merge("a+b", &["a_b", "c+b"]), None);
        // Separated by an untouched `-`, the insertions stay apart.
        assert_eq!(merge("x-y", &["xy-y", "x-xy"]).as_deref(), Some("xy-xy"));
    }

    #[test]
    fn coarse_rewrites_conflict_only_where_they_reach() {
        let base: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let rewritten: String = base
            .lines()
            .enumerate()
            .map(|(i, line)| {
                if (10..20).contains(&i) {
                    format!("{}\n", line.chars().rev().collect::<String>())
                } else {
                    format!("{line}\n")
                }
            })
            .collect();
        let inside = base.replacen("line 15\n", "line fifteen\n", 1);
        let outside = base.replacen("line 30\n", "line thirty\n", 1);
        assert_eq!(merge(&base, &[&rewritten, &inside]), None);
        let expected = rewritten.replacen("line 30\n", "line thirty\n", 1);
        assert_eq!(merge(&base, &[&rewritten, &outside]), Some(expected));
    }

    #[test]
    fn binary_inputs_are_refused() {
        assert_eq!(combine(b"a\0b", &[b"a\0c"]), None);
        assert_eq!(combine(b"ab", &[b"a\0b"]), None);
        assert_eq!(combine(b"ab", &[b"ab", b"\xff"]), None);
        assert_eq!(combine(b"\xc3", &[]), None);
        assert_eq!(combine(b"a\0", &[]), None);
    }

    #[test]
    fn many_versions_each_editing_their_own_line() {
        let base: String = (0..400).map(|i| format!("value_{i} = {i}\n")).collect();
        let versions: Vec<String> = (0..400)
            .step_by(2)
            .map(|i| {
                base.replacen(
                    &format!("value_{i} = {i}\n"),
                    &format!("value_{i} = x{i}\n"),
                    1,
                )
            })
            .collect();
        let expected: String = (0..400)
            .map(|i| {
                if i % 2 == 0 {
                    format!("value_{i} = x{i}\n")
                } else {
                    format!("value_{i} = {i}\n")
                }
            })
            .collect();
        let bytes: Vec<&[u8]> = versions.iter().map(String::as_bytes).collect();
        assert_eq!(
            combine(base.as_bytes(), &bytes),
            Some(expected.clone().into_bytes())
        );
        let reversed: Vec<&[u8]> = bytes.iter().rev().copied().collect();
        assert_eq!(
            combine(base.as_bytes(), &reversed),
            Some(expected.into_bytes())
        );
    }

    #[test]
    fn random_disjoint_word_edits_match_the_expected_text() {
        let words: Vec<String> = (0..120).map(|i| format!("w{i}")).collect();
        let base = words.join(" ");
        let mut seed = 0x2545_f491_u32;
        for _ in 0..30 {
            let mut versions = Vec::new();
            let mut expected = words.clone();
            for v in 0..3 {
                let mut version = words.clone();
                for slot in 0..120 {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    // Each version owns every third word and edits some of them.
                    if slot % 3 == v && seed >> 28 < 5 {
                        version[slot] = format!("v{v}x{slot}");
                        expected[slot].clone_from(&version[slot]);
                    }
                }
                versions.push(version.join(" "));
            }
            let refs: Vec<&str> = versions.iter().map(String::as_str).collect();
            assert_eq!(merge(&base, &refs), Some(expected.join(" ")));
        }
    }

    #[test]
    fn adding_cr_to_a_line_ending_does_not_claim_the_preceding_word() {
        let base = "hello\nworld";
        assert_eq!(
            merge(base, &["hello\r\nworld", "HELLO\nworld"]).as_deref(),
            Some("HELLO\r\nworld")
        );
    }

    #[test]
    fn separate_drafts_cannot_synthesize_a_number() {
        for (base, left, right) in [
            ("1 . 2", "1. 2", "1 .2"),
            ("1 , 2", "1, 2", "1 ,2"),
            ("1+.-2", "1.-2", "1+.2"),
            ("x = -10", "x = 10", "x = -20"),
            ("x = -10", "x = +10", "x = -20"),
            ("x = .5", "x = 5", "x = .8"),
            ("x = -.5", "x = .5", "x = -.8"),
            ("x = 1e-5", "x = 2e-5", "x = 1e-6"),
        ] {
            assert_eq!(merge(base, &[left, right]), None, "{base}");
        }
        assert_eq!(merge("1 . 2", &["1.2"]).as_deref(), Some("1.2"));
        assert_eq!(
            merge("x = -1, y = 2", &["x = -5, y = 2", "x = -1, y = 3"]).as_deref(),
            Some("x = -5, y = 3")
        );
    }

    #[test]
    fn tokens_join_letters_digits_and_number_separators() {
        let text = "a1_b 1.5 x.y 1,000, é 你好";
        let found: Vec<&str> = tokens(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, ["a1_b", "1.5", "x", "y", "1,000", "é", "你好"]);
    }
}
