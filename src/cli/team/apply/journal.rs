//! The apply journal: a record, saved before the first change to the
//! checkout, of exactly which operation `apply` is about to perform.
//!
//! It binds the canonical repository, the commit, the review name, the full
//! review identity and, for every changed path, a digest of the expected
//! base and result (bytes and executable bit) and the name of the temporary
//! file used to replace it. It holds no file contents: recovery gets the
//! bytes from the frozen review again and refuses one that does not match.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::File;

/// Journal file name inside the session's private metadata directory.
pub(super) const NAME: &str = "pending-apply.json";
const FORMAT: u32 = 1;
const DIGEST: &str = "litze-cli 2026-12-21 apply journal file v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    format: u32,
    /// Canonical path of the checkout being changed.
    pub(super) repo: String,
    pub(super) commit: String,
    pub(super) review: String,
    /// Full review identity, 64 lowercase hex digits.
    pub(super) identity: String,
    /// Sorted by path.
    pub(super) paths: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) path: String,
    /// Digest of the base file, or `None` when the path is added.
    pub(super) old: Option<String>,
    /// Digest of the result file, or `None` when the path is deleted.
    pub(super) new: Option<String>,
    /// Temporary file next to `path`, relative to the checkout.
    pub(super) temp: String,
}

impl Journal {
    pub(super) fn new(
        repo: String,
        commit: &str,
        review: &str,
        identity: &str,
        paths: Vec<Entry>,
    ) -> Self {
        Self {
            format: FORMAT,
            repo,
            commit: commit.to_string(),
            review: review.to_string(),
            identity: identity.to_string(),
            paths,
        }
    }

    /// The first 12 digits of the identity, for messages.
    pub(super) fn short(&self) -> &str {
        self.identity.get(..12).unwrap_or(&self.identity)
    }
}

/// Digest of one file's bytes and executable bit.
pub(super) fn digest(file: &File) -> String {
    let mut hasher = blake3::Hasher::new_derive_key(DIGEST);
    hasher.update(&[u8::from(file.executable)]);
    hasher.update(&(file.bytes.len() as u64).to_le_bytes());
    hasher.update(&file.bytes);
    hasher.finalize().to_hex().to_string()
}

/// Accepts only a full review identity: 64 lowercase hex digits.
pub(super) fn check_identity(identity: &str) -> io::Result<()> {
    if identity.len() == 64
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err(io::Error::other(
            "a review identity must be 64 lowercase hex digits",
        ))
    }
}

pub(super) fn path(meta: &Path) -> PathBuf {
    meta.join(NAME)
}

/// Reads the pending journal, if there is one.
pub(super) fn load(meta: &Path) -> io::Result<Option<Journal>> {
    let file = path(meta);
    match fs::symlink_metadata(&file) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
        Ok(meta) if !meta.is_file() => return Err(damaged(&file, &"expected a regular file")),
        Ok(_) => {}
    }
    let bytes = match fs::read(&file) {
        Ok(bytes) => bytes,

        Err(err) => {
            return Err(io::Error::new(
                err.kind(),
                format!("cannot read {}: {err}", file.display()),
            ));
        }
    };
    let journal: Journal = serde_json::from_slice(&bytes).map_err(|err| damaged(&file, &err))?;
    if journal.format != FORMAT {
        return Err(damaged(&file, &"unknown format"));
    }
    check_identity(&journal.identity).map_err(|err| damaged(&file, &err))?;
    Ok(Some(journal))
}

fn damaged(file: &Path, err: &dyn std::fmt::Display) -> io::Error {
    io::Error::other(format!(
        "{} records an interrupted apply but cannot be read ({err}); \
         inspect `git status` and `git diff`, finish or undo the changes by hand, \
         then remove that file",
        file.display()
    ))
}

/// Saves `journal` durably and atomically. A journal must not exist yet.
pub(super) fn save(meta: &Path, journal: &Journal) -> io::Result<()> {
    let target = path(meta);
    let temp = meta.join(format!("{NAME}.tmp"));
    // A leftover from a crash while saving: the journal itself never
    // appeared, so nothing in the checkout changed.
    match fs::remove_file(&temp) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let mut bytes = serde_json::to_vec_pretty(journal).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let mut file = fs::File::create_new(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    if fs::symlink_metadata(&target).is_ok() {
        let _ = fs::remove_file(&temp);
        return Err(io::Error::other(format!(
            "{} appeared while apply was starting",
            target.display()
        )));
    }
    fs::rename(&temp, &target)?;
    sync_dir(meta)
}

/// Removes the journal once the result is verified.
pub(super) fn clear(meta: &Path) -> io::Result<()> {
    fs::remove_file(path(meta))?;
    sync_dir(meta)
}

/// Makes a rename, creation or removal in `dir` durable.
#[cfg(unix)]
pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub(super) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}
