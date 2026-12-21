//! Tests for grapheme-precise text edits.
#![allow(
    clippy::indexing_slicing,
    clippy::format_collect,
    clippy::cast_possible_truncation
)]

use std::collections::BTreeSet;

use unicode_segmentation::UnicodeSegmentation;

use super::{Edit, MYERS_TOKEN_LIMIT, ReplayError, edits, replay};

fn bounds(text: &str) -> BTreeSet<usize> {
    let mut set: BTreeSet<usize> = text.grapheme_indices(true).map(|(at, _)| at).collect();
    set.insert(text.len());
    set
}

/// Compute edits and check every documented guarantee.
fn check(before: &str, after: &str) -> Vec<Edit> {
    let found = edits(before, after);
    assert_eq!(found, edits(before, after), "not deterministic");
    let (old_bounds, new_bounds) = (bounds(before), bounds(after));
    let mut previous: Option<&Edit> = None;
    for edit in &found {
        assert!(
            !edit.old.is_empty() || !edit.new.is_empty(),
            "empty edit {edit:?}"
        );
        for at in [edit.old.start, edit.old.end] {
            assert!(
                old_bounds.contains(&at),
                "{at} splits a grapheme of {before:?}"
            );
        }
        for at in [edit.new.start, edit.new.end] {
            assert!(
                new_bounds.contains(&at),
                "{at} splits a grapheme of {after:?}"
            );
        }
        if let Some(last) = previous {
            assert!(edit.old.start > last.old.end, "edits touch: {found:?}");
            assert!(edit.new.start > last.new.end, "edits touch: {found:?}");
        }
        previous = Some(edit);
    }
    assert_eq!(replay(before, after, &found).as_deref(), Ok(after));
    assert_eq!(before == after, found.is_empty());
    found
}

fn changed<'t>(before: &'t str, after: &'t str, found: &[Edit]) -> Vec<(&'t str, &'t str)> {
    found
        .iter()
        .map(|e| (&before[e.old.clone()], &after[e.new.clone()]))
        .collect()
}

fn pairs(before: &str, after: &str) -> Vec<(String, String)> {
    let found = check(before, after);
    changed(before, after, &found)
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn p(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn equal_and_empty_texts() {
    assert_eq!(check("", ""), vec![]);
    assert_eq!(check("same\r\n", "same\r\n"), vec![]);
    assert_eq!(
        check("", "abc\n"),
        vec![Edit {
            old: 0..0,
            new: 0..4
        }]
    );
    assert_eq!(
        check("abc\n", ""),
        vec![Edit {
            old: 0..4,
            new: 0..0
        }]
    );
}

#[test]
fn pinpoints_one_character() {
    assert_eq!(
        check("let total = price * 2;\n", "let total = price * 3;\n"),
        vec![Edit {
            old: 20..21,
            new: 20..21
        }]
    );
    let long = "x".repeat(200_000);
    let before = format!("{long}a{long}");
    let after = format!("{long}b{long}");
    assert_eq!(
        check(&before, &after),
        vec![Edit {
            old: 200_000..200_001,
            new: 200_000..200_001
        }]
    );
}

#[test]
fn separates_edits_on_one_line() {
    assert_eq!(
        pairs("let a = foo(1, 2);\n", "let b = foo(3, 2);\n"),
        vec![p("a", "b"), p("1", "3")]
    );
    assert_eq!(
        pairs("f(alpha, beta, gamma)", "f(alpha, BETA, gamma, delta)"),
        vec![p("beta", "BETA"), p("", ", delta")]
    );
}

#[test]
fn edits_inside_words() {
    assert_eq!(pairs("colour", "color"), vec![p("u", "")]);
    assert_eq!(pairs("abcdef", "aXcdYf"), vec![p("b", "X"), p("e", "Y")]);
    assert_eq!(pairs("foo_bar()", "foo_baz()"), vec![p("r", "z")]);
    // Incidental one-letter matches do not fragment a replaced word.
    assert_eq!(pairs("x = alpha;", "x = gamma;"), vec![p("alph", "gamm")]);
}

#[test]
fn line_endings_are_exact() {
    assert_eq!(pairs("a\r\nb\r\n", "a\nb\r\n"), vec![p("\r\n", "\n")]);
    assert_eq!(pairs("a\nb\n", "a\r\nb\n"), vec![p("\n", "\r\n")]);
    assert_eq!(pairs("a\nb", "a\nb\n"), vec![p("", "\n")]);
    assert_eq!(pairs("a\nb\n", "a\nb"), vec![p("\n", "")]);
    assert_eq!(pairs("a\r\n", "a\r"), vec![p("\r\n", "\r")]);
    assert_eq!(pairs("one\ntwo\n", "one\n\ntwo\n"), vec![p("", "\n")]);
}

#[test]
fn whitespace_is_exact() {
    assert_eq!(pairs("\tx = 1\n", "    x = 1\n"), vec![p("\t", "    ")]);
    assert_eq!(pairs("x = 1 \n", "x = 1\n"), vec![p(" ", "")]);
    assert_eq!(pairs("a  b", "a b"), vec![p(" ", "")]);
}

#[test]
fn keeps_grapheme_clusters_whole() {
    // Skin tone modifier: the whole emoji changes.
    assert_eq!(pairs("ok 👍🏽!", "ok 👍🏿!"), vec![p("👍🏽", "👍🏿")]);
    // ZWJ sequence gains a member.
    assert_eq!(pairs("[👨‍👩‍👧]", "[👨‍👩‍👧‍👦]"), vec![p("👨‍👩‍👧", "👨‍👩‍👧‍👦")]);
    // Regional indicator pairs stay paired.
    assert_eq!(pairs("🇩🇪🇫🇷", "🇩🇪🇮🇹"), vec![p("🇫🇷", "🇮🇹")]);
    assert_eq!(pairs("🇩🇪🇫🇷🇮🇹", "🇩🇪🇮🇹"), vec![p("🇫🇷", "")]);
    // A combining accent belongs to its base letter.
    assert_eq!(pairs("cafe", "cafe\u{301}"), vec![p("e", "e\u{301}")]);
    assert_eq!(
        pairs("e\u{301}x", "e\u{300}x"),
        vec![p("e\u{301}", "e\u{300}")]
    );
}

#[test]
fn does_not_normalize() {
    // Precomposed and decomposed forms differ byte for byte.
    assert_eq!(
        pairs("caf\u{e9}", "cafe\u{301}"),
        vec![p("\u{e9}", "e\u{301}")]
    );
    // A byte order mark is content.
    assert_eq!(pairs("\u{feff}x", "x"), vec![p("\u{feff}", "")]);
}

#[test]
fn multi_line_changes_stay_local() {
    let before = "fn main() {\n    let a = 1;\n    let b = 2;\n    println!(\"{a}\");\n}\n";
    let after = "fn main() {\n    let a = 10;\n    let b = 2;\n    println!(\"{a} {b}\");\n}\n";
    assert_eq!(pairs(before, after), vec![p("", "0"), p("", " {b}")]);

    let before = "a\nb\nc\nd\ne\n";
    let after = "a\nB\nc\nd\nx\ne\n";
    assert_eq!(pairs(before, after), vec![p("b", "B"), p("", "x\n")]);
}

#[test]
fn moved_and_repeated_lines() {
    let block = "}\n".repeat(50);
    let before = format!("{block}x\n{block}");
    let after = format!("{block}{block}x\n");
    check(&before, &after);
    let before = "a\nb\na\nb\n".repeat(30);
    let after = before.replacen("b\n", "c\n", 7);
    assert_eq!(check(&before, &after).len(), 7);
}

#[test]
fn large_file_with_scattered_changes() {
    let before: String = (0..20_000)
        .map(|i| format!("line {i} = value({i});\n"))
        .collect();
    let after = before
        .replace("line 5 = value(5);", "line 5 = value(6);")
        .replace("line 12345 = value", "line 12345 = valve")
        .replace("line 19999 = value(19999);\n", "");
    assert_eq!(
        pairs(&before, &after),
        vec![
            p("5", "6"),
            p("u", "v"),
            p("line 19999 = value(19999);\n", "")
        ]
    );
}

#[test]
fn rewritten_block_with_equal_line_counts_is_compared_line_by_line() {
    // Too many words for one comparison, so lines are paired instead.
    let line = |tag: &str| format!("{}{tag}\n", "w ".repeat(400));
    let before: String = (0..12).map(|i| line(&format!("a{i}"))).collect();
    let after: String = (0..12).map(|i| line(&format!("b{i}"))).collect();
    let found = pairs(&before, &after);
    assert_eq!(found.len(), 12);
    assert!(
        found
            .iter()
            .all(|(a, b)| a.starts_with('a') && b.starts_with('b'))
    );
}

#[test]
fn oversized_lines_preserve_sparse_substitutions() {
    let body = "ab ".repeat(MYERS_TOKEN_LIMIT);
    let before = format!("k{body}X{body}Y{body}");
    let after = format!("k{body}Z{body}W{body}");
    assert_eq!(pairs(&before, &after), [p("X", "Z"), p("Y", "W")]);
    let body = "return query;\r\n".repeat(90_000);
    let before = format!("old label\n{body}end 1");
    let after = format!("longer label\n{body}end 2");
    let found = edits(&before, &after);
    assert_eq!(
        changed(&before, &after, &found),
        [("old", "longer"), ("1", "2")]
    );
    assert_eq!(
        replay(&before, &after, &found).as_deref(),
        Ok(after.as_str())
    );
}

#[test]
fn adversarial_inputs_finish() {
    // No shared tokens, no unique lines, huge repeats: all bounded by work
    // counters. These would be slow if any stage were unbounded.
    check(&"a".repeat(300_000), &"b".repeat(300_000));
    check(&"ab\n".repeat(100_000), &"ba\n".repeat(100_000));
    check(&"}\n".repeat(200_000), &"}\n".repeat(199_000));
    let mixed_a: String = (0..60_000)
        .map(|i| if i % 3 == 0 { "x\n" } else { "y\n" })
        .collect();
    let mixed_b: String = (0..60_000)
        .map(|i| if i % 5 == 0 { "x\n" } else { "y\n" })
        .collect();
    check(&mixed_a, &mixed_b);
    let line_a = "ab".repeat(150_000);
    let line_b = "ba".repeat(150_000);
    check(&line_a, &line_b);
    // Many distinct small changes exhaust the budget gracefully.
    let before: String = (0..40_000).map(|i| format!("{i} {}\n", i * 7)).collect();
    let after: String = (0..40_000)
        .map(|i| format!("{i} {}\n", i * 7 + 1))
        .collect();
    check(&before, &after);
}

#[test]
fn exhaustive_small_alphabets() {
    fn all(pieces: &[&str], max: usize) -> Vec<String> {
        let mut out = vec![String::new()];
        let mut layer = vec![String::new()];
        for _ in 0..max {
            layer = layer
                .iter()
                .flat_map(|s| pieces.iter().map(move |p| format!("{s}{p}")))
                .collect();
            out.extend(layer.iter().cloned());
        }
        out
    }
    let texts = all(&["a", "b", "\r", "\n"], 4);
    for before in &texts {
        for after in &texts {
            check(before, after);
        }
    }
    let texts = all(&["a", " ", "\n", "\u{301}", "\u{200d}", "🇩"], 3);
    for before in &texts {
        for after in &texts {
            check(before, after);
        }
    }
}

/// Small deterministic generator, so failures reproduce from the seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const PIECES: &[&str] = &[
    "fn", "let", "x", "value", "_", "(", ")", "{", "}", ";", " ", "    ", "\t", "\n", "\r\n", "\r",
    "é", "e\u{301}", "\u{301}", "👍", "🏽", "\u{200d}", "👩", "🇩", "🇪", "\u{feff}", "0", "42",
];

fn random_text(rng: &mut Rng, len: usize) -> String {
    (0..len).map(|_| PIECES[rng.below(PIECES.len())]).collect()
}

fn mutate(rng: &mut Rng, text: &str) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    for _ in 0..=rng.below(6) {
        let at = rng.below(chars.len() + 1);
        let cut = rng.below(4).min(chars.len() - at);
        let count = rng.below(3);
        let insert: Vec<char> = random_text(rng, count).chars().collect();
        chars.splice(at..at + cut, insert);
    }
    chars.into_iter().collect()
}

#[test]
fn seeded_roundtrips() {
    for seed in 1..=3000_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let len = rng.below(80);
        let before = random_text(&mut rng, len);
        let after = mutate(&mut rng, &before);
        check(&before, &after);
        check(&after, &before);
        let unrelated = random_text(&mut rng, len);
        check(&before, &unrelated);
    }
}

#[test]
fn seeded_source_like_roundtrips() {
    for seed in 1..=200_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
        let lines: Vec<String> = (0..rng.below(300))
            .map(|i| {
                format!(
                    "    let v{i} = {}({});\n",
                    ["f", "g", "h"][rng.below(3)],
                    rng.below(9)
                )
            })
            .collect();
        let before = lines.concat();
        let mut after_lines = lines.clone();
        for _ in 0..rng.below(8) {
            if after_lines.is_empty() {
                break;
            }
            let at = rng.below(after_lines.len());
            match rng.below(3) {
                0 => {
                    after_lines.remove(at);
                }
                1 => after_lines.insert(at, "    // note\n".to_string()),
                _ => after_lines[at] = after_lines[at].replace("= ", "= -"),
            }
        }
        let after = after_lines.concat();
        let found = check(&before, &after);
        assert!(
            found.len() <= 8,
            "seed {seed}: {:?} edits",
            changed(&before, &after, &found)
        );
    }
}

#[test]
fn replay_rejects_bad_scripts() {
    let (before, after) = ("hello world", "hello there");
    let good = edits(before, after);
    assert_eq!(replay(before, after, &good).as_deref(), Ok(after));
    let past_end = [Edit {
        old: 0..99,
        new: 0..1,
    }];
    assert_eq!(
        replay(before, after, &past_end),
        Err(ReplayError::OutOfBounds { index: 0 })
    );
    let split = [Edit {
        old: 1..2,
        new: 1..2,
    }];
    assert_eq!(
        replay("é", "é", &split),
        Err(ReplayError::OutOfBounds { index: 0 })
    );
    let unordered = [
        Edit {
            old: 6..8,
            new: 6..8,
        },
        Edit {
            old: 5..6,
            new: 5..6,
        },
    ];
    assert_eq!(
        replay(before, after, &unordered),
        Err(ReplayError::Unordered { index: 1 })
    );
    let misaligned = [Edit {
        old: 6..11,
        new: 5..11,
    }];
    assert_eq!(
        replay(before, after, &misaligned),
        Err(ReplayError::Misaligned { index: 0 })
    );
    assert_eq!(
        replay(before, after, &[]),
        Err(ReplayError::Mismatch { index: 0 })
    );
    assert_eq!(
        replay("hello world", "help! world", &good),
        Err(ReplayError::Mismatch { index: 0 })
    );
    assert_eq!(
        ReplayError::Mismatch { index: 2 }.to_string(),
        "unchanged text before edit 2 differs between the two texts"
    );
}

#[test]
fn separate_replacements_do_not_claim_the_separator() {
    assert_eq!(pairs("1,2", "3,4"), vec![p("1", "3"), p("2", "4")]);
    assert_eq!(pairs("a b", "x y"), vec![p("a", "x"), p("b", "y")]);
    assert_eq!(
        pairs("one/two", "red/tan"),
        vec![p("one", "red"), p("wo", "an")]
    );
    assert_eq!(pairs("p1a2", "p3a4"), vec![p("1", "3"), p("2", "4")]);
}

#[test]
fn large_inputs_keep_shared_ends_outside_the_index() {
    let n = super::INDEX_BYTES;
    let a = "x".repeat(n);
    let b = "y".repeat(n);
    let old = format!("{a}1,2{b}");
    let new = format!("{a}3,4{b}");
    let found = edits(&old, &new);
    assert_eq!(changed(&old, &new, &found), [("1", "3"), ("2", "4")]);
    assert_eq!(replay(&old, &new, &found).as_deref(), Ok(new.as_str()));
    assert_eq!(
        edits(&a, &b),
        [Edit {
            old: 0..n,
            new: 0..n
        }]
    );
    assert_eq!(
        edits(&a, ""),
        [Edit {
            old: 0..n,
            new: 0..0
        }]
    );
}

#[test]
fn common_ends_respect_boundaries_in_both_inputs() {
    for (a, b) in [
        ("a🇩🇪🇫", "a🇪🇫"),
        ("e", "e\u{301}"),
        ("a\r\n", "a\n"),
        ("👩‍💻", "👩‍🔬"),
        ("aabb", "aaabb"),
    ] {
        assert_eq!(
            super::changed_span(a, b).into_iter().collect::<Vec<_>>(),
            check(a, b)
        );
    }
}

#[test]
fn separate_insertions_preserve_the_code_between_them() {
    let keep = "let keep_me = compute_important_value(alpha, beta, gamma, delta); ";
    let prefix = "let selection = choose(active_project, query, options, ranking, sources); ";
    let suffix = "let results = filter(selection, history, priorities, current_workspace); ";
    let before = format!("{{ {keep}}}");
    let after = format!("{{ {prefix}{keep}{suffix}}}");
    let changes = check(&before, &after);
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|edit| edit.old.is_empty()));
}
