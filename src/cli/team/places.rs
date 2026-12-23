//! Say where drafts change the same place of a file, in lines people can open.

use std::fmt::Write as _;
use std::ops::Range;

use litze::text::{Contest, contested};

/// How many places of one file to spell out.
const SHOWN: usize = 5;

/// One draft's name and content of a file.
pub(super) type Draft<'a> = (&'a str, &'a [u8]);

/// One line for each place where the drafts of a file conflict.
pub(super) fn conflicts(base: &[u8], drafts: &[Draft<'_>]) -> Vec<String> {
    let contents: Vec<&[u8]> = drafts.iter().map(|(_, bytes)| *bytes).collect();
    let is_text = |bytes: &[u8]| !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok();
    if !is_text(base) || !contents.iter().all(|bytes| is_text(bytes)) {
        return vec!["not a text file, so only one draft can change it".to_string()];
    }
    let Some(found) = contested(base, &contents) else {
        return vec!["the changes are too large or repetitive to compare".to_string()];
    };
    let open: Vec<&Contest> = found
        .iter()
        .filter(|place| place.settled_by.is_none())
        .collect();
    if open.is_empty() {
        return vec!["separate changes would run together into one word".to_string()];
    }
    let mut out: Vec<String> = open
        .iter()
        .take(SHOWN)
        .map(|place| {
            let mut line = format!(
                "{} of the starting version:",
                lines(base, &place.base, Some("before "))
            );
            for (n, (index, range)) in place.sides.iter().enumerate() {
                let Some((name, bytes)) = drafts.get(*index) else {
                    continue;
                };
                let comma = if n == 0 { "" } else { "," };
                // Writing to a String can't fail.
                let _ = if range.is_empty() {
                    write!(line, "{comma} {name} deletes text")
                } else {
                    write!(line, "{comma} {name} has {}", lines(bytes, range, None))
                };
            }
            line
        })
        .collect();
    if open.len() > SHOWN {
        out.push(format!("and {} more", open.len() - SHOWN));
    }
    out
}

/// One line for each place where a draft already holds the others' additions.
pub(super) fn settled(base: &[u8], drafts: &[Draft<'_>]) -> Vec<String> {
    let contents: Vec<&[u8]> = drafts.iter().map(|(_, bytes)| *bytes).collect();
    contested(base, &contents)
        .unwrap_or_default()
        .iter()
        .filter_map(|place| {
            let winner = place.settled_by?;
            let (name, bytes) = drafts.get(winner)?;
            let (_, range) = place.sides.iter().find(|(index, _)| *index == winner)?;
            let others: Vec<&str> = place
                .sides
                .iter()
                .filter_map(|(index, part)| {
                    let (name, other) = drafts.get(*index)?;
                    // Another draft can have the same settled text.
                    (other.get(part.clone()) != bytes.get(range.clone())).then_some(*name)
                })
                .collect();
            let add = if others.len() == 1 { "adds" } else { "add" };
            Some(format!(
                "{name} already has what {} {add} there ({}), so it counts once",
                others.join(" and "),
                lines(bytes, range, None)
            ))
        })
        .collect()
}

/// `line 3` or `lines 3-7`. An empty range between lines reads as `between`
/// followed by the next line, if given.
fn lines(text: &[u8], range: &Range<usize>, between: Option<&str>) -> String {
    let newlines = |part: Option<&[u8]>| {
        part.unwrap_or_default()
            .split(|&byte| byte == b'\n')
            .skip(1)
            .count()
    };
    let first = 1 + newlines(text.get(..range.start));
    if range.is_empty() {
        let at_start = range.start == 0 || text.get(range.start - 1) == Some(&b'\n');
        return match between {
            Some(_) if range.start == text.len() => "at the end".to_string(),
            Some(word) if at_start => format!("{word}line {first}"),
            _ => format!("line {first}"),
        };
    }
    // The line break that ends the last line belongs to it.
    let last = first + newlines(text.get(range.start..range.end - 1));
    if first == last {
        format!("line {first}")
    } else {
        format!("lines {first}-{last}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lines_in_the_base_and_in_each_draft() {
        let base = b"one\ntwo\nthree\n";
        let drafts: [Draft<'_>; 2] = [
            ("a", b"one\nA\nA\ntwo\nthree\n"),
            ("b", b"one\nB\ntwo\nthree\n"),
        ];
        assert_eq!(
            conflicts(base, &drafts),
            ["before line 2 of the starting version: a has lines 2-3, b has line 2"]
        );
        let drafts: [Draft<'_>; 2] = [("a", b"one\nTWO\nthree\n"), ("b", b"one\nthree\n")];
        assert_eq!(
            conflicts(base, &drafts),
            ["line 2 of the starting version: a has line 2, b deletes text"]
        );
        let drafts: [Draft<'_>; 2] = [
            ("a", b"one\ntwo\nthree\nA\n"),
            ("b", b"one\ntwo\nthree\nB\n"),
        ];
        assert_eq!(
            conflicts(base, &drafts),
            ["at the end of the starting version: a has line 4, b has line 4"]
        );
    }

    #[test]
    fn other_refusals_have_a_reason() {
        let binary: [Draft<'_>; 2] = [("a", b"a\0"), ("b", b"b")];
        assert_eq!(
            conflicts(b"x", &binary),
            ["not a text file, so only one draft can change it"]
        );
        let joined: [Draft<'_>; 2] = [("a", b"1.2"), ("b", b"1+3")];
        assert_eq!(conflicts(b"1+2", &joined).len(), 1);
    }

    #[test]
    fn settled_places_name_only_the_shorter_additions() {
        let drafts: [Draft<'_>; 4] = [
            ("api", b"one\ntwo\nA\nB\n"),
            ("docs", b"one\ntwo\nA\nB\n"),
            ("ui", b"one\ntwo\nA\n"),
            ("web", b"ONE\ntwo\nA\n"),
        ];
        assert_eq!(
            settled(b"one\ntwo\n", &drafts),
            ["api already has what ui and web add there (lines 3-4), so it counts once"]
        );
    }

    #[test]
    fn long_lists_are_cut() {
        let base = "line x\n".repeat(20);
        let a = base.replace("line", "row");
        let b = base.replace("line", "item");
        let drafts: [Draft<'_>; 2] = [("a", a.as_bytes()), ("b", b.as_bytes())];
        let found = conflicts(base.as_bytes(), &drafts);
        assert_eq!(found.len(), SHOWN + 1);
        assert_eq!(found.last().map(String::as_str), Some("and 15 more"));
    }
}
