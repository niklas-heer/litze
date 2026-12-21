//! Decisions the window makes about a session: which controls are allowed and why not.
//! Pure functions over the status protocol so they are tested without a window.

use std::collections::BTreeSet;

use crate::bridge::{Review, Status};

/// Matches the CLI's review and agent name rule.
pub const MAX_NAME: usize = 64;

/// The two writes that need a second, explicit confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    Apply,
    Recover,
}

impl Write {
    pub fn verb(self) -> &'static str {
        match self {
            Write::Apply => "Apply",
            Write::Recover => "Recover",
        }
    }
}

/// An armed confirmation. It holds the identities seen when armed, so a review or
/// session that changes underneath it cannot be confirmed by accident.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    pub write: Write,
    pub review: String,
    pub identity: String,
    pub session: String,
}

pub fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("Name the review".into());
    };
    if !first.is_ascii_alphanumeric() {
        return Err("Start with a letter or digit".into());
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("Use letters, digits, - and _".into());
    }
    if name.len() > MAX_NAME {
        return Err(format!("Use at most {MAX_NAME} characters"));
    }
    Ok(())
}

/// Why freezing `picked` as `name` is not possible now, or `None` when it is.
pub fn freeze_block(
    status: Option<&Status>,
    picked: &BTreeSet<String>,
    name: &str,
    busy: bool,
) -> Option<String> {
    let Some(status) = status else {
        return Some("Waiting for the session".into());
    };
    if busy {
        return Some("Wait for the current action".into());
    }
    if status.pending {
        return Some("Recover the interrupted apply first".into());
    }
    if picked.is_empty() {
        return Some("Select at least one agent".into());
    }
    if let Some(bad) = status
        .agents
        .iter()
        .find(|a| picked.contains(&a.name) && a.error.is_some())
    {
        return Some(format!("{} cannot be read", bad.name));
    }
    if let Some(gone) = picked
        .iter()
        .find(|p| !status.agents.iter().any(|a| &a.name == *p))
    {
        return Some(format!("{gone} is no longer in the session"));
    }
    let name = name.trim();
    if let Err(e) = check_name(name) {
        return Some(e);
    }
    if status
        .reviews
        .iter()
        .any(|r| r.name.eq_ignore_ascii_case(name))
    {
        return Some(format!("{name} exists; reviews are never replaced"));
    }
    None
}

/// Why `write` on `review` cannot be armed or confirmed now. `seen` is the review identity
/// whose diff is on screen: applying requires having looked at exactly that version.
pub fn write_block(
    status: Option<&Status>,
    review: Option<&Review>,
    write: Write,
    seen: Option<&str>,
    busy: bool,
) -> Option<String> {
    let Some(status) = status else {
        return Some("Waiting for the session".into());
    };
    let Some(review) = review else {
        return Some("Select a review".into());
    };
    if busy {
        return Some("Wait for the current action".into());
    }
    if let Some(e) = &review.error {
        return Some(format!("This review cannot be read: {e}"));
    }
    if status.head.as_deref() != Some(&status.commit) {
        return Some(
            "Git HEAD moved or is unavailable. Check your project before continuing.".into(),
        );
    }
    match write {
        Write::Apply if status.pending => {
            return Some("Recover the interrupted apply first".into());
        }
        Write::Recover if !status.pending => return Some("Nothing to recover".into()),
        Write::Recover if status.pending_review.is_none() => {
            return Some("Check the journal in your terminal".into());
        }
        Write::Recover => {
            if let Some(from) = status
                .pending_review
                .as_ref()
                .filter(|n| **n != review.name)
            {
                return Some(format!("The interrupted apply came from {from}"));
            }
        }
        _ => {}
    }
    if seen != Some(review.identity.as_str()) {
        return Some("Load this review's diff before applying".into());
    }
    None
}

/// Re-checks an armed confirmation against fresh status.
pub fn confirm_still_valid(confirm: &Confirm, status: Option<&Status>) -> Result<(), String> {
    let Some(status) = status else {
        return Err("The session is not loaded".into());
    };
    if status.identity != confirm.session {
        return Err("The session was replaced. Reopen it.".into());
    }
    match status.reviews.iter().find(|r| r.name == confirm.review) {
        None => Err(format!("{} is no longer listed", confirm.review)),
        Some(r) if r.identity != confirm.identity => Err(format!(
            "{} changed. Look again, then confirm.",
            confirm.review
        )),
        Some(r) if r.error.is_some() => Err(format!("{} cannot be read", confirm.review)),
        Some(_) => Ok(()),
    }
}

/// Short display form of a commit or identity.
pub fn short(id: &str) -> &str {
    id.get(..10).unwrap_or(id)
}

/// Agents touching an overlapping path, for warning badges.
pub fn overlapping_agents(status: &Status) -> BTreeSet<&str> {
    status
        .overlaps
        .iter()
        .flat_map(|o| o.agents.iter().map(String::as_str))
        .collect()
}

/// The index of the next or previous review, wrapping.
pub fn step(reviews: &[Review], current: Option<&str>, forward: bool) -> Option<usize> {
    let n = reviews.len();
    if n == 0 {
        return None;
    }
    let at = current.and_then(|c| reviews.iter().position(|r| r.name == c));
    Some(match (at, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    })
}

/// "1 file" / "3 files".
pub fn files(n: usize) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::bridge::{Agent, Change, Overlap};

    pub fn status() -> Status {
        let change = |p: &str| Change {
            path: p.into(),
            kind: "modified".into(),
        };
        Status {
            version: 1,
            session: "/tmp/s".into(),
            repo: "/tmp/r".into(),
            commit: "0123456789abcdef".into(),
            head: Some("0123456789abcdef".into()),
            identity: "session-1".into(),
            agents: vec![
                Agent {
                    name: "api".into(),
                    revision: Some("r1".into()),
                    changes: vec![change("src/api.rs")],
                    error: None,
                },
                Agent {
                    name: "ui".into(),
                    revision: Some("r2".into()),
                    changes: vec![change("src/api.rs"), change("ui.rs")],
                    error: None,
                },
                Agent {
                    name: "broken".into(),
                    revision: None,
                    changes: vec![],
                    error: Some("permission denied".into()),
                },
            ],
            reviews: vec![Review {
                name: "first".into(),
                identity: "rev-1".into(),
                candidate: "/tmp/s/reviews/first".into(),
                agents: vec!["api".into(), "ui".into()],
                revisions: Default::default(),
                changed_since: vec!["api".into()],
                changes: vec![change("src/api.rs")],
                combined: Vec::new(),
                borrowed: 0,
                sources: Vec::new(),
                error: None,
            }],
            overlaps: vec![Overlap {
                path: "src/api.rs".into(),
                agents: vec!["api".into(), "ui".into()],
            }],
            pending: false,
            pending_review: None,
        }
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_follow_cli_rule() {
        assert!(check_name("with-icon_2").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name("-x").is_err());
        assert!(check_name("a b").is_err());
        assert!(check_name(&"a".repeat(MAX_NAME + 1)).is_err());
    }

    #[test]
    fn freeze_guards() {
        let s = status();
        assert_eq!(
            freeze_block(Some(&s), &set(&["api"]), "second", false),
            None
        );
        assert!(freeze_block(None, &set(&["api"]), "second", false).is_some());
        assert!(freeze_block(Some(&s), &set(&[]), "second", false).is_some());
        assert!(freeze_block(Some(&s), &set(&["api"]), "second", true).is_some());
        assert!(
            freeze_block(Some(&s), &set(&["broken"]), "second", false)
                .unwrap()
                .contains("broken")
        );
        assert!(freeze_block(Some(&s), &set(&["gone"]), "second", false).is_some());
        assert!(
            freeze_block(Some(&s), &set(&["api"]), "FIRST", false)
                .unwrap()
                .contains("exists")
        );
        let mut p = s.clone();
        p.pending = true;
        assert!(freeze_block(Some(&p), &set(&["api"]), "second", false).is_some());
    }

    #[test]
    fn apply_needs_the_seen_diff_and_no_pending() {
        let s = status();
        let r = &s.reviews[0];
        assert!(write_block(Some(&s), Some(r), Write::Apply, None, false).is_some());
        assert!(write_block(Some(&s), Some(r), Write::Apply, Some("old"), false).is_some());
        assert_eq!(
            write_block(Some(&s), Some(r), Write::Apply, Some("rev-1"), false),
            None
        );
        assert!(write_block(Some(&s), Some(r), Write::Apply, Some("rev-1"), true).is_some());
        assert!(write_block(Some(&s), Some(r), Write::Recover, None, false).is_some());
        let mut p = s.clone();
        p.pending = true;
        assert!(
            write_block(
                Some(&p),
                Some(&p.reviews[0]),
                Write::Apply,
                Some("rev-1"),
                false
            )
            .is_some()
        );
        assert!(write_block(Some(&p), Some(&p.reviews[0]), Write::Recover, None, false).is_some());
        p.pending_review = Some("first".into());
        assert_eq!(
            write_block(
                Some(&p),
                Some(&p.reviews[0]),
                Write::Recover,
                Some("rev-1"),
                false
            ),
            None
        );
        p.pending_review = Some("other".into());
        assert!(
            write_block(Some(&p), Some(&p.reviews[0]), Write::Recover, None, false)
                .unwrap()
                .contains("other")
        );
        let mut e = s.clone();
        e.reviews[0].error = Some("unreadable".into());
        assert!(
            write_block(
                Some(&e),
                Some(&e.reviews[0]),
                Write::Apply,
                Some("rev-1"),
                false
            )
            .is_some()
        );
    }

    #[test]
    fn confirmation_goes_stale() {
        let s = status();
        let c = Confirm {
            write: Write::Apply,
            review: "first".into(),
            identity: "rev-1".into(),
            session: "session-1".into(),
        };
        assert!(confirm_still_valid(&c, Some(&s)).is_ok());
        let mut moved = s.clone();
        moved.reviews[0].identity = "rev-2".into();
        assert!(confirm_still_valid(&c, Some(&moved)).is_err());
        let mut replaced = s.clone();
        replaced.identity = "session-2".into();
        assert!(confirm_still_valid(&c, Some(&replaced)).is_err());
        let mut gone = s.clone();
        gone.reviews.clear();
        assert!(confirm_still_valid(&c, Some(&gone)).is_err());
        assert!(confirm_still_valid(&c, None).is_err());
    }

    #[test]
    fn stepping_wraps() {
        let mut s = status();
        let mut second = s.reviews[0].clone();
        second.name = "second".into();
        s.reviews.push(second);
        assert_eq!(step(&s.reviews, None, true), Some(0));
        assert_eq!(step(&s.reviews, Some("first"), true), Some(1));
        assert_eq!(step(&s.reviews, Some("second"), true), Some(0));
        assert_eq!(step(&s.reviews, Some("first"), false), Some(1));
        assert_eq!(step(&[], None, true), None);
    }

    #[test]
    fn overlap_and_labels() {
        let s = status();
        assert_eq!(
            overlapping_agents(&s).into_iter().collect::<Vec<_>>(),
            vec!["api", "ui"]
        );
        assert_eq!(short("0123456789abcdef"), "0123456789");
        assert_eq!(short("abc"), "abc");
        assert_eq!(files(1), "1 file");
        assert_eq!(files(3), "3 files");
    }
}
