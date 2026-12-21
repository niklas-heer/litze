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
    let tokens = tokens(base);
    let mut claims = Vec::new();
    for after in changed {
        claims.extend(claims_of(base, after, &tokens)?);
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
