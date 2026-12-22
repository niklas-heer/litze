//! Tracked symlinks, carried as fixed parts of a session's base.
//!
//! Projects set up for coding agents often track links such as `CLAUDE.md`
//! to `AGENTS.md`. A session records each link's target, recreates it in
//! every copy and refuses to continue when one changed. Links never enter a
//! revision, a merge or an apply, so those only handle regular files. An edit
//! made through a link lands in the file it points to.
//!
//! A link must stay inside the project. Otherwise an agent could write
//! through it into another copy or the original checkout. A target may use
//! `..` only before its first name. Each link then climbs from its own real
//! directory and names lead down, so chains of links cannot escape either.
//! The rule holds however a file system compares names.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use super::{annotate, invalid};

/// Each tracked link's target, by relative `/`-separated path.
pub(super) type Links = BTreeMap<String, String>;

/// Checks that every link stays inside the project. Its target may be
/// missing, for example because a build creates it.
pub(super) fn check(links: &Links) -> io::Result<()> {
    for (path, target) in links {
        super::files::validate(path)?;
        if let Err(reason) = confined(path, target) {
            return Err(invalid(format!(
                "{path} is a symlink to {target:?}, which {reason}; only links that stay inside the project are supported"
            )));
        }
    }
    Ok(())
}

fn confined(path: &str, target: &str) -> Result<(), &'static str> {
    if target.is_empty() || target.chars().any(|c| c.is_control() || c == '\\') {
        return Err("is empty or contains a control character or backslash");
    }
    if target.starts_with('/') {
        return Err("is an absolute path");
    }
    let mut depth = path.matches('/').count();
    let mut named = false;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            // The name before it could be another link.
            ".." if named => return Err("uses .. after a name"),
            ".." => depth = depth.checked_sub(1).ok_or("leaves the project")?,
            _ => named = true,
        }
    }
    Ok(())
}

/// Creates every link below `root`, whose regular files are in place.
pub(super) fn create(root: &Path, links: &Links) -> io::Result<()> {
    for (path, target) in links {
        let link = root.join(path);
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                annotate(&err, &format!("cannot create the directory for {path}"))
            })?;
        }
        symlink(target, &link)
            .map_err(|err| annotate(&err, &format!("cannot create the symlink {path}")))?;
    }
    // Where names differ only in case, one link can redirect another's parent.
    let misplaced = changed(root, links)?;
    if misplaced.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "this file system can't hold the tracked symlinks {} next to similar names",
        misplaced.join(", ")
    )))
}

/// The links below `root` that are missing, replaced or point elsewhere.
pub(super) fn changed<'a>(root: &Path, links: &'a Links) -> io::Result<Vec<&'a str>> {
    let mut changed = Vec::new();
    for (path, target) in links {
        if !matches(root, path, target)
            .map_err(|err| annotate(&err, &format!("cannot inspect the symlink {path}")))?
        {
            changed.push(path.as_str());
        }
    }
    Ok(changed)
}

/// Refuses a workspace whose links differ from the session's base.
pub(super) fn verify(root: &Path, links: &Links) -> io::Result<()> {
    let changed: Vec<String> = changed(root, links)?
        .into_iter()
        .filter_map(|path| Some(format!("{path} -> {}", links.get(path)?)))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "tracked symlinks can't change in a session. Move any edits to the file each one points to, then restore: {}",
        changed.join(", ")
    )))
}

fn matches(root: &Path, path: &str, target: &str) -> io::Result<bool> {
    // A link below another link would be read from the wrong directory.
    let mut current = root.to_path_buf();
    let mut components = path.split('/').peekable();
    while let Some(component) = components.next() {
        current.push(component);
        let kind = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata.file_type(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        if components.peek().is_none() {
            return Ok(kind.is_symlink() && fs::read_link(&current)? == Path::new(target));
        }
        if !kind.is_dir() {
            return Ok(false);
        }
    }
    Ok(false)
}

#[cfg(unix)]
fn symlink(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &str, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "tracked symlinks currently require Linux or macOS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(entries: &[(&str, &str)]) -> Links {
        entries
            .iter()
            .map(|(path, target)| ((*path).to_string(), (*target).to_string()))
            .collect()
    }

    #[test]
    fn links_inside_the_project_are_accepted() {
        for entries in [
            &[("CLAUDE.md", "AGENTS.md")][..],
            &[(".claude/skills/x", "../../.agents/skills/x")],
            &[("dist", "./build//out/")],
            &[("a/up", "..")],
            &[("a", "b"), ("b", "c/d")],
            // A loop is broken but harmless, as in Git.
            &[("a", "a")],
        ] {
            assert!(check(&links(entries)).is_ok(), "{entries:?}");
        }
    }

    #[test]
    fn links_that_could_escape_or_are_unsafe_are_refused() {
        for (entries, reason) in [
            (&[("a", "/etc/hosts")][..], "absolute"),
            (&[("a", "../b")], "leaves"),
            (&[("d/a", "../../b")], "leaves"),
            (&[("a", "")], "empty"),
            (&[("a", "b\nc")], "control"),
            // `top` could be a link, here under another spelling.
            (
                &[("d1/d2/TOP", "../.."), ("d1/d2/x", "top/../../y")],
                "after a name",
            ),
            (
                &[("a/\u{e9}", ".."), ("a/x", "e\u{301}/../y")],
                "after a name",
            ),
        ] {
            let error = check(&links(entries)).map_err(|err| err.to_string());
            assert!(
                error.as_ref().is_err_and(|text| text.contains(reason)),
                "{entries:?}: {error:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn changed_links_are_found_without_following_them() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let all = links(&[("a/one", "../f"), ("two", "missing")]);
        create(root, &all)?;
        assert_eq!(changed(root, &all)?, Vec::<&str>::new());
        verify(root, &all)?;

        fs::remove_file(root.join("two"))?;
        fs::write(root.join("two"), "missing")?;
        assert_eq!(changed(root, &all)?, ["two"]);

        // The same link seen through a linked parent is not the tracked one.
        fs::rename(root.join("a"), root.join("moved"))?;
        symlink("moved", &root.join("a"))?;
        assert_eq!(changed(root, &all)?, ["a/one", "two"]);
        assert!(verify(root, &all).is_err_and(|err| err.to_string().contains("a/one -> ../f")));
        Ok(())
    }
}
