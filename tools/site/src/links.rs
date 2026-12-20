//! Rewrite links written for GitHub into links that work on the site.
//!
//! The Markdown in `docs/` links to other guides (`sync.md#section`), to data
//! files next to them (`scale-runs.jsonl`) and to the rest of the repository
//! (`../crates/litze-store/src/store.rs`). Guides and data files stay on the
//! site; everything else points at the source on GitHub. Every relative link
//! must name an existing file, and every fragment an existing heading.

use std::collections::{BTreeMap, BTreeSet};

use crate::text::{decode_percent, encode_path};

/// What a repository-relative path names on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    File,
    Dir,
}

/// Everything needed to resolve links from one guide.
pub struct LinkContext<'a> {
    /// Anchors of every guide, keyed by file stem.
    pub anchors: &'a BTreeMap<String, BTreeSet<String>>,
    /// File names of the non-Markdown files in `docs/`.
    pub data_files: &'a BTreeSet<String>,
    /// Answers whether a repository-relative path exists.
    pub exists: &'a dyn Fn(&str) -> Option<PathKind>,
    /// `https://github.com/<owner>/<repo>`.
    pub repository: &'a str,
    /// The branch source links point at.
    pub branch: &'a str,
}

/// A rewritten link target.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// A page or file on this site, or a fragment on the current page.
    Site(String),
    /// Anything that leaves the site.
    External(String),
}

impl Target {
    pub fn href(&self) -> &str {
        match self {
            Target::Site(h) | Target::External(h) => h,
        }
    }
}

/// The site URL of a guide.
pub fn doc_url(stem: &str) -> String {
    format!("/docs/{stem}/")
}

fn is_absolute_url(dest: &str) -> bool {
    if dest.starts_with("//") {
        return true;
    }
    match dest.find(':') {
        Some(i) => {
            let scheme = &dest[..i];
            !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                && !dest[..i].contains('/')
        }
        None => false,
    }
}

/// Resolve `rel` against the repository directory `base` (no leading slash).
/// Returns `None` when the path climbs above the repository root.
pub fn normalize(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

impl LinkContext<'_> {
    /// Rewrite one link found in `docs/<from>.md`.
    pub fn resolve(&self, from: &str, dest: &str) -> Result<Target, String> {
        if dest.is_empty() || is_absolute_url(dest) {
            return Ok(Target::External(dest.to_string()));
        }
        if dest.starts_with('/') {
            // Already a site path; leave it to the author.
            return Ok(Target::Site(dest.to_string()));
        }
        let (path, fragment) = match dest.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (dest, None),
        };
        let path = path.split('?').next().unwrap_or_default();
        if path.is_empty() {
            let fragment = fragment.unwrap_or_default();
            self.check_fragment(from, fragment)?;
            return Ok(Target::Site(format!("#{fragment}")));
        }
        let decoded = decode_percent(path);
        let repo_path = normalize("docs", &decoded)
            .ok_or_else(|| format!("`{dest}` points outside the repository"))?;
        let suffix = fragment.map(|f| format!("#{f}")).unwrap_or_default();

        if let Some(name) = repo_path.strip_prefix("docs/").filter(|n| !n.contains('/')) {
            if let Some(stem) = name.strip_suffix(".md") {
                if self.anchors.contains_key(stem) {
                    if let Some(f) = fragment {
                        self.check_fragment(stem, f)?;
                    }
                    return Ok(Target::Site(format!("{}{suffix}", doc_url(stem))));
                }
            } else if self.data_files.contains(name) {
                return Ok(Target::Site(format!("/docs/{}{suffix}", encode_path(name))));
            }
        }
        let view = match (self.exists)(&repo_path) {
            Some(PathKind::File) => "blob",
            Some(PathKind::Dir) => "tree",
            None => {
                return Err(format!(
                    "`{dest}` names `{repo_path}`, which does not exist"
                ));
            }
        };
        let url = if repo_path.is_empty() {
            format!("{}/tree/{}", self.repository, self.branch)
        } else {
            format!(
                "{}/{view}/{}/{}",
                self.repository,
                self.branch,
                encode_path(&repo_path)
            )
        };
        Ok(Target::External(format!("{url}{suffix}")))
    }

    fn check_fragment(&self, stem: &str, fragment: &str) -> Result<(), String> {
        let fragment = decode_percent(fragment);
        match self.anchors.get(stem) {
            Some(set) if set.contains(&fragment) => Ok(()),
            _ => Err(format!("`#{fragment}` is not a heading in docs/{stem}.md")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(f: impl FnOnce(&LinkContext)) {
        let mut anchors = BTreeMap::new();
        anchors.insert("sync".to_string(), BTreeSet::from(["try-it".to_string()]));
        anchors.insert(
            "cli".to_string(),
            BTreeSet::from(["resolve-a-conflict".to_string()]),
        );
        let data = BTreeSet::from(["runs.jsonl".to_string()]);
        let exists = |p: &str| match p {
            "README.md" | "crates/store/src/lib.rs" => Some(PathKind::File),
            "decisions" | "" => Some(PathKind::Dir),
            _ => None,
        };
        let ctx = LinkContext {
            anchors: &anchors,
            data_files: &data,
            exists: &exists,
            repository: "https://github.com/o/r",
            branch: "main",
        };
        f(&ctx);
    }

    #[test]
    fn guides_and_data_stay_on_the_site() {
        fixture(|c| {
            assert_eq!(
                c.resolve("cli", "sync.md"),
                Ok(Target::Site("/docs/sync/".into()))
            );
            assert_eq!(
                c.resolve("cli", "./sync.md#try-it"),
                Ok(Target::Site("/docs/sync/#try-it".into()))
            );
            assert_eq!(
                c.resolve("cli", "../docs/sync.md"),
                Ok(Target::Site("/docs/sync/".into()))
            );
            assert_eq!(
                c.resolve("cli", "runs.jsonl"),
                Ok(Target::Site("/docs/runs.jsonl".into()))
            );
            assert_eq!(
                c.resolve("cli", "#resolve-a-conflict"),
                Ok(Target::Site("#resolve-a-conflict".into()))
            );
        });
    }

    #[test]
    fn repository_paths_point_at_github_source() {
        fixture(|c| {
            assert_eq!(
                c.resolve("cli", "../README.md"),
                Ok(Target::External(
                    "https://github.com/o/r/blob/main/README.md".into()
                ))
            );
            assert_eq!(
                c.resolve("cli", "../crates/store/src/lib.rs#L10"),
                Ok(Target::External(
                    "https://github.com/o/r/blob/main/crates/store/src/lib.rs#L10".into()
                ))
            );
            assert_eq!(
                c.resolve("cli", "../decisions/"),
                Ok(Target::External(
                    "https://github.com/o/r/tree/main/decisions".into()
                ))
            );
        });
    }

    #[test]
    fn absolute_urls_pass_through() {
        fixture(|c| {
            for url in [
                "https://example.com/a.md",
                "mailto:a@b.c",
                "//cdn.example/x",
            ] {
                assert_eq!(c.resolve("cli", url), Ok(Target::External(url.into())));
            }
        });
    }

    #[test]
    fn broken_links_are_errors() {
        fixture(|c| {
            assert!(c.resolve("cli", "missing.md").is_err());
            assert!(c.resolve("cli", "sync.md#nope").is_err());
            assert!(c.resolve("cli", "#nope").is_err());
            assert!(c.resolve("cli", "../../outside.md").is_err());
            assert!(c.resolve("cli", "../crates/missing.rs").is_err());
        });
    }
}
