//! GitHub-compatible heading anchors.
//!
//! GitHub lowercases the heading text, drops everything except letters,
//! numbers, `-`, `_` and spaces, turns each space into `-` and numbers
//! repeated anchors `-1`, `-2` in document order.

use std::collections::HashMap;

/// The anchor GitHub derives from one heading's plain text.
pub fn github_slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c),
            _ => None,
        })
        .collect()
}

/// Assigns unique anchors within one document, like GitHub's slugger.
#[derive(Debug, Default)]
pub struct Slugger {
    occurrences: HashMap<String, usize>,
}

impl Slugger {
    pub fn slug(&mut self, text: &str) -> String {
        let original = github_slug(text);
        let mut result = original.clone();
        while self.occurrences.contains_key(&result) {
            let count = self.occurrences.entry(original.clone()).or_insert(0);
            *count += 1;
            result = format!("{original}-{count}");
        }
        self.occurrences.insert(result.clone(), 0);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_github_for_punctuation_and_code() {
        assert_eq!(github_slug("Resolve a conflict"), "resolve-a-conflict");
        assert_eq!(
            github_slug("How we’ll assess a distributed Litze"),
            "how-well-assess-a-distributed-litze"
        );
        assert_eq!(
            github_slug("Storage, mounted files and synchronization at 100,000 paths"),
            "storage-mounted-files-and-synchronization-at-100000-paths"
        );
        assert_eq!(
            github_slug("`litze compose --json`"),
            "litze-compose---json"
        );
        assert_eq!(
            github_slug("Why? Because: it's fast!"),
            "why-because-its-fast"
        );
        assert_eq!(github_slug("snake_case & Ünïcode"), "snake_case--ünïcode");
    }

    #[test]
    fn numbers_repeated_headings() {
        let mut s = Slugger::default();
        assert_eq!(s.slug("Measurements"), "measurements");
        assert_eq!(s.slug("Measurements"), "measurements-1");
        assert_eq!(s.slug("Measurements 1"), "measurements-1-1");
        assert_eq!(s.slug("Measurements"), "measurements-2");
    }
}
