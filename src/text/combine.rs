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
//!      version's neighbouring edits. The same rule covers replacements whose
//!      ends could shift.
//!    - **Tokens.** Changes extend to the edges of any word they affect
//!      in the base or the draft. A word consists of graphemes starting
//!      with a letter, digit or `_`,
//!      with `.` or `,` joining digits, so `1.5` or `1,000` count as one
//!      token. Two versions therefore cannot change different digits of one
//!      value: `10 → 20` and `10 → 13` conflict instead of producing `23`.
//! 2. Claims of one version that overlap or touch merge into one.
//! 3. A sorted sweep over all claims accepts each claim only if it lies
//!    after the previous one. Claims with the same edits from different
//!    versions count once. Two replacements may touch; an insertion may not
//!    touch any claim of another version, so its order would be undefined.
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
//!   its limits, claims its whole stretch.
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

use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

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
/// their order. Competing edits within a single word or number conflict,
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
/// // Two different new values for one number are a conflict.
/// let c = b"timeout = 20\nretries = 2\n";
/// assert_eq!(combine(base, &[a, c]), None);
/// ```
#[must_use]
pub fn combine(base: &[u8], versions: &[&[u8]]) -> Option<Vec<u8>> {
    let base = plain_text(base)?;
    let versions = versions
        .iter()
        .map(|version| plain_text(version))
        .collect::<Option<Vec<_>>>()?;
    let tokens = tokens(base);
    let mut claims = Vec::new();
    for after in versions {
        if after != base {
            claims.extend(claims_of(base, after, &tokens)?);
        }
    }
    claims.sort_by_key(|claim| (claim.span.start, claim.span.end));
    let accepted = sweep(claims)?;
    apply(base, &accepted).map(String::into_bytes)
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

fn plain_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// The claims of one version, sorted and separated by unclaimed text.
fn claims_of<'t>(base: &str, after: &'t str, original: &[Range<usize>]) -> Option<Vec<Claim<'t>>> {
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
        base.get(edit.old.clone())?;
        let new = after.get(edit.new.clone())?;
        let (lo, hi) = reach(base, &edit.old, new, lower, upper);
        // The neighbouring edits end at known grapheme boundaries.
        // Limit cursor lookbehind to this gap even in long runs of flags.
        let gap = base.get(lower..upper)?;
        let lo = lower + grapheme_floor(gap, lo - lower)?;
        let hi = lower + grapheme_ceil(gap, hi - lower)?;
        // Include unchanged characters that became part of the edited
        // token. Otherwise prefixing 10 with 2 and appending 5 to 10
        // could silently turn two different limits into 2105.
        let left = inside(&revised, edit.new.start).map_or(0, |token| edit.new.start - token.start);
        let right = inside(&revised, edit.new.end).map_or(0, |token| token.end - edit.new.end);
        let start = lo.min(edit.old.start - left.min(edit.old.start - lower));
        let end = hi.max(edit.old.end + right.min(upper - edit.old.end));
        let start = inside(original, start).map_or(start, |token| token.start);
        let end = inside(original, end).map_or(end, |token| token.end);
        let insertion = edit.old.is_empty();
        let claim = Claim {
            span: start..end,
            sticky_start: insertion && lo == start,
            sticky_end: insertion && hi == end,
            changes: vec![Change {
                old: edit.old.clone(),
                new,
            }],
        };
        match own.last_mut() {
            Some(previous) if claim.span.start <= previous.span.end => {
                previous.widen(&claim);
                previous.changes.extend(claim.changes);
            }
            _ => own.push(claim),
        }
        lower = edit.old.end;
    }
    Some(own)
}

/// The outermost base offsets that an equivalent placement of the edit
/// `old → new` could touch, staying within `lower..upper`.
///
/// Only shifts that keep both ends on character boundaries count; the
/// caller rounds the result outwards to grapheme boundaries.
///
/// Shifting the edit one byte left is equivalent when the last byte of the
/// shifted replacement still matches: the replacement is read from the
/// virtual text `base[..old.start] ++ new`. Shifting right reads from
/// `new ++ base[old.end..]`. Both loops stop at the version's neighbouring
/// edits, so a version's slides scan each base byte at most twice.
fn reach(text: &str, old: &Range<usize>, new: &str, lower: usize, upper: usize) -> (usize, usize) {
    let (base, new) = (text.as_bytes(), new.as_bytes());
    let (start, end, len) = (old.start, old.end, new.len());
    let before = |at: usize| {
        if at >= start {
            new.get(at - start)
        } else {
            base.get(at)
        }
    };
    let mut left = 0;
    while start - left > lower {
        let index = start + len - left - 1;
        match (before(index), base.get(end - left - 1)) {
            (Some(x), Some(y)) if x == y => left += 1,
            _ => break,
        }
    }
    let ahead = |at: usize| {
        if at < len {
            new.get(at)
        } else {
            base.get(end + at - len)
        }
    };
    let mut right = 0;
    while end + right < upper {
        match (ahead(right), base.get(start + right)) {
            (Some(x), Some(y)) if x == y => right += 1,
            _ => break,
        }
    }
    // A byte shift is a real placement only if both ends stay on character
    // boundaries; two different emoji share their first bytes, for example.
    let aligned =
        |shift: &usize| text.is_char_boundary(start - shift) && text.is_char_boundary(end - shift);
    let left = (0..=left).rev().find(aligned).unwrap_or(0);
    let aligned =
        |shift: &usize| text.is_char_boundary(start + shift) && text.is_char_boundary(end + shift);
    let right = (0..=right).rev().find(aligned).unwrap_or(0);
    (start - left, end + right)
}

fn grapheme_floor(text: &str, mut at: usize) -> Option<usize> {
    while !text.is_char_boundary(at) {
        at = at.checked_sub(1)?;
    }
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).ok()? {
        return Some(at);
    }
    cursor.prev_boundary(text, 0).ok()?
}

fn grapheme_ceil(text: &str, mut at: usize) -> Option<usize> {
    while !text.is_char_boundary(at) {
        at += 1;
    }
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).ok()? {
        return Some(at);
    }
    cursor.next_boundary(text, 0).ok()?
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

fn joins_digits(grapheme: &str) -> bool {
    grapheme == "." || grapheme == ","
}

/// The tokens of `text` as sorted, disjoint byte ranges.
fn tokens(text: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    // Where a `.` or `,` that follows a digit at the end of a token ends.
    let mut joiner = None;
    let mut last_numeric = false;
    for (at, grapheme) in text.grapheme_indices(true) {
        let end = at + grapheme.len();
        if wordish(grapheme) {
            let digit = numeric(grapheme);
            match out.last_mut() {
                Some(token) if token.end == at || (digit && joiner == Some(at)) => {
                    token.end = end;
                }
                _ => out.push(at..end),
            }
            last_numeric = digit;
            joiner = None;
        } else {
            let follows_digit = last_numeric && out.last().is_some_and(|token| token.end == at);
            joiner = (follows_digit && joins_digits(grapheme)).then_some(end);
            last_numeric = false;
        }
    }
    out
}

/// The token that contains `at` strictly inside it.
fn inside(tokens: &[Range<usize>], at: usize) -> Option<&Range<usize>> {
    let index = tokens.partition_point(|token| token.end <= at);
    tokens.get(index).filter(|token| token.start < at)
}

/// Accept claims in order, merging duplicates and refusing any overlap.
fn sweep(claims: Vec<Claim<'_>>) -> Option<Vec<Claim<'_>>> {
    let mut out: Vec<Claim<'_>> = Vec::with_capacity(claims.len());
    for claim in claims {
        if let Some(last) = out.last_mut() {
            if last.changes == claim.changes {
                last.widen(&claim);
                continue;
            }
            let touching = claim.span.start == last.span.end;
            if claim.span.start < last.span.end
                || (touching && (last.sticky_end || claim.sticky_start))
            {
                return None;
            }
        }
        out.push(claim);
    }
    Some(out)
}

/// Apply accepted claims to `base` and check the seams in the result.
fn apply(base: &str, claims: &[Claim<'_>]) -> Option<String> {
    let mut out = String::with_capacity(base.len());
    let mut edges = Vec::new();
    let mut seams = Vec::new();
    let mut at = 0;
    let mut previous_end = None;
    for claim in claims {
        if previous_end == Some(claim.span.start) {
            let seam = out.len() + claim.span.start.checked_sub(at)?;
            edges.push(seam);
            seams.push(seam);
        }
        for change in &claim.changes {
            out.push_str(base.get(at..change.old.start)?);
            edges.push(out.len());
            out.push_str(change.new);
            edges.push(out.len());
            at = change.old.end;
        }
        previous_end = Some(claim.span.end);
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
    if !seams.is_empty() {
        let result = tokens(&out);
        if seams.iter().any(|&seam| inside(&result, seam).is_some()) {
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::format_collect)]
mod tests {
    use super::{combine, tokens};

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
    fn tokens_join_letters_digits_and_number_separators() {
        let text = "a1_b 1.5 x.y 1,000, é 你好";
        let found: Vec<&str> = tokens(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, ["a1_b", "1.5", "x", "y", "1,000", "é", "你好"]);
    }
}
