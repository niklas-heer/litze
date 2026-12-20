//! Real driver for a flat directory of immutable records.
//!
//! Each record is a regular file named `<kind>-<64 lowercase hex>`. A writer
//! creates a private stage named `.litze-tmp-<32 lowercase hex>` with
//! `create_new`, so concurrent handles and processes never share one, then
//! installs it with a hard link. `link` refuses an existing name, so an
//! installed record is never replaced.
//!
//! The directory is trusted and dedicated to one store. Entries that cannot
//! be records, such as symbolic links or directories, make reads and listings
//! fail instead of being skipped. Only Linux and macOS are supported.
//!
//! Every handle holds a shared `flock` on the directory for its lifetime.
//! Garbage collection takes the exclusive lock without waiting, so it never
//! runs while any handle, in any cooperating process, can read or write.
//!
//! A pin is a local, hidden hard link `.litze-pin-<owner>-<revision>` to a
//! revision record. Pins never appear in [`Backend::keys`], so listings,
//! inventories and replication ignore them; collection retains every pinned
//! revision.

use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Read, Write as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use litze::{BlobId, RevisionId};
use nix::fcntl::{Flock, FlockArg, OFlag};

use crate::Backend;

const STAGE_PREFIX: &str = ".litze-tmp-";
const PIN_PREFIX: &str = ".litze-pin-";
const STAGE_HEX: usize = 32;
const KEY_HEX: usize = 64;
const KINDS: [&str; 4] = ["tree", "revision", "decision", "release"];
/// Attempts before giving up on finding an unused stage name.
const STAGE_ATTEMPTS: usize = 16;

/// A shared handle can observe a concurrent unpin between listing and
/// checking the link. A missing target, in contrast, is always damage.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PinLink {
    Matches,
    Missing,
    Invalid,
}

/// A store directory on the local file system.
///
/// Each handle owns at most one private stage. A stage left behind by a
/// crash or a failed write stays on disk; listings ignore it and no handle
/// removes another writer's stage.
///
/// The handle keeps a lock on the directory until it is dropped: shared for
/// handles from [`Disk::open`], exclusive only inside garbage collection.
#[derive(Debug)]
pub struct Disk {
    dir: PathBuf,
    stage: Option<Stage>,
    lock: Flock<File>,
    exclusive: bool,
}

#[derive(Debug)]
struct Stage {
    path: PathBuf,
    file: File,
    dev: u64,
    ino: u64,
}

impl Disk {
    /// Open an existing directory. It is never created.
    ///
    /// The handle holds a shared lock on the directory until it is dropped.
    /// Any number of handles can share it, in one process or many.
    ///
    /// # Errors
    ///
    /// Fails when the path is missing, is not a directory or cannot be
    /// resolved, and with [`ErrorKind::WouldBlock`] while garbage collection
    /// holds the directory. Opening never waits for the lock.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::locked(path.as_ref(), false)
    }

    /// Open an existing directory for garbage collection, excluding every
    /// other handle until the returned one is dropped.
    ///
    /// # Errors
    ///
    /// As [`Disk::open`], and [`ErrorKind::WouldBlock`] while any other
    /// handle is open.
    pub(crate) fn open_exclusive(path: &Path) -> io::Result<Self> {
        Self::locked(path, true)
    }

    fn locked(path: &Path, exclusive: bool) -> io::Result<Self> {
        let dir = fs::canonicalize(path)?;
        // A mistaken path to a FIFO must fail before open can block.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(OFlag::O_DIRECTORY.bits())
            .open(&dir)?;
        let mode = if exclusive {
            FlockArg::LockExclusiveNonblock
        } else {
            FlockArg::LockSharedNonblock
        };
        let lock = Flock::lock(file, mode).map_err(|(_, errno)| io::Error::from(errno))?;
        Ok(Self {
            dir,
            stage: None,
            lock,
            exclusive,
        })
    }

    /// The resolved store directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }

    fn record_path(&self, key: &str) -> io::Result<PathBuf> {
        if is_key(key) {
            Ok(self.dir.join(key))
        } else {
            Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("invalid record key {key:?}"),
            ))
        }
    }

    fn active(&mut self) -> io::Result<&mut Stage> {
        self.stage
            .as_mut()
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "no active stage"))
    }

    /// The logical length of an installed record, which must be a regular
    /// file.
    pub(crate) fn record_len(&self, key: &str) -> io::Result<u64> {
        let meta = fs::symlink_metadata(self.record_path(key)?)?;
        if !meta.file_type().is_file() {
            return Err(not_regular(key));
        }
        Ok(meta.len())
    }

    /// Removes an installed record. Only an exclusive handle may do this;
    /// the caller syncs the directory afterwards.
    pub(crate) fn remove_record(&mut self, key: &str) -> io::Result<()> {
        if !self.exclusive {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "records are removed only under the exclusive lock",
            ));
        }
        let path = self.record_path(key)?;
        if !fs::symlink_metadata(&path)?.file_type().is_file() {
            return Err(not_regular(key));
        }
        fs::remove_file(path)
    }

    /// Every name in the directory that starts with the pin prefix, sorted,
    /// whether or not it is well formed.
    pub(crate) fn pin_names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let name = entry?.file_name();
            if name.as_encoded_bytes().starts_with(PIN_PREFIX.as_bytes()) {
                names.push(name.into_string().map_err(|_| {
                    io::Error::new(ErrorKind::InvalidData, "pin name is not UTF-8")
                })?);
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    pub(crate) fn pin_link(&self, name: &str, key: &str) -> io::Result<PinLink> {
        let pin = match fs::symlink_metadata(self.dir.join(name)) {
            Ok(meta) => meta,
            // No other cooperating handle can unpin under the exclusive lock.
            Err(err) if err.kind() == ErrorKind::NotFound && !self.exclusive => {
                return Ok(PinLink::Missing);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(PinLink::Invalid),
            Err(err) => return Err(err),
        };
        let target = match fs::symlink_metadata(self.record_path(key)?) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(PinLink::Invalid),
            Err(err) => return Err(err),
        };
        if pin.is_file()
            && target.is_file()
            && pin.dev() == target.dev()
            && pin.ino() == target.ino()
        {
            Ok(PinLink::Matches)
        } else {
            Ok(PinLink::Invalid)
        }
    }

    /// The caller has validated the revision and synced its name before
    /// adding this reference. Confirm the new name even on retry.
    pub(crate) fn link_pin(
        &mut self,
        owner: BlobId,
        revision: RevisionId,
        key: &str,
    ) -> io::Result<()> {
        let target = self.record_path(key)?;
        let name = pin_name(owner, revision);
        match fs::hard_link(target, self.dir.join(&name)) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                match self.pin_link(&name, key)? {
                    PinLink::Matches => {}
                    PinLink::Invalid => return Err(foreign_pin(&name)),
                    PinLink::Missing => {
                        return Err(io::Error::new(
                            ErrorKind::WouldBlock,
                            "pin was concurrently removed",
                        ));
                    }
                }
            }
            Err(err) => return Err(err),
        }
        self.sync_dir()
    }

    /// Removes the pin for `owner` on `revision` if it links to the record
    /// `key`, and syncs the directory even when no pin was present.
    pub(crate) fn unlink_pin(
        &mut self,
        owner: BlobId,
        revision: RevisionId,
        key: &str,
    ) -> io::Result<()> {
        let name = pin_name(owner, revision);
        match self.pin_link(&name, key)? {
            PinLink::Missing => {}
            PinLink::Invalid => return Err(foreign_pin(&name)),
            PinLink::Matches => match fs::remove_file(self.dir.join(&name)) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            },
        }
        self.sync_dir()
    }
}

/// The pin name for `owner` on `revision`.
pub(crate) fn pin_name(owner: BlobId, revision: RevisionId) -> String {
    format!("{PIN_PREFIX}{owner}-{revision}")
}

/// Parses a well-formed pin name. Any other spelling, including uppercase
/// hex, is `None`.
pub(crate) fn parse_pin(name: &str) -> Option<(BlobId, RevisionId)> {
    let rest = name.strip_prefix(PIN_PREFIX)?;
    let (owner, revision) = rest.split_once('-')?;
    if !is_lower_hex(owner, KEY_HEX) || !is_lower_hex(revision, KEY_HEX) {
        return None;
    }
    Some((owner.parse().ok()?, revision.parse().ok()?))
}

fn foreign_pin(name: &str) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!("pin {name:?} does not link to its revision record"),
    )
}

impl Backend for Disk {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let path = self.record_path(key)?;
        let before = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if !before.file_type().is_file() {
            return Err(not_regular(key));
        }
        let mut file = File::open(&path)?;
        let opened = file.metadata()?;
        // The entry was replaced between the check and the open.
        if !opened.is_file() || opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(not_regular(key));
        }
        let mut bytes = Vec::new();
        let size = usize::try_from(opened.len()).map_err(io::Error::other)?;
        bytes.try_reserve_exact(size).map_err(io::Error::other)?;
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    fn keys(&self) -> io::Result<Vec<String>> {
        let mut keys = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|name| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("entry name {name:?} is not UTF-8"),
                )
            })?;
            if !entry.file_type()?.is_file() {
                return Err(not_regular(&name));
            }
            // Well-formed pins are local; malformed ones stay visible so
            // strict listings reject them.
            if !is_stage(&name) && parse_pin(&name).is_none() {
                keys.push(name);
            }
        }
        keys.sort_unstable();
        Ok(keys)
    }

    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.clear_stage()?;
        let mut attempts = 0;
        let (path, mut file) = loop {
            let path = self.dir.join(stage_name());
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => break (path, file),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    attempts += 1;
                    if attempts == STAGE_ATTEMPTS {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            }
        };
        // A failed write must never leave an installable partial file.
        let result = file
            .write_all(bytes)
            .and_then(|()| file.flush())
            .and_then(|()| file.metadata());
        let meta = match result {
            Ok(meta) => meta,
            Err(error) => {
                let _ = fs::remove_file(path);
                return Err(error);
            }
        };
        self.stage = Some(Stage {
            path,
            file,
            dev: meta.dev(),
            ino: meta.ino(),
        });
        Ok(())
    }

    fn sync_staged(&mut self) -> io::Result<()> {
        self.active()?.file.sync_all()
    }

    fn install(&mut self, key: &str) -> io::Result<()> {
        let target = self.record_path(key)?;
        let stage = self.active()?;
        let meta = fs::symlink_metadata(&stage.path)?;
        if !meta.file_type().is_file() || meta.dev() != stage.dev || meta.ino() != stage.ino {
            return Err(io::Error::other(format!(
                "stage {} was replaced",
                stage.path.display()
            )));
        }
        fs::hard_link(&stage.path, target)
    }

    fn clear_stage(&mut self) -> io::Result<()> {
        let Some(stage) = &self.stage else {
            return Ok(());
        };
        match fs::remove_file(&stage.path) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        self.stage = None;
        Ok(())
    }

    fn sync_dir(&mut self) -> io::Result<()> {
        self.lock.sync_all()
    }
}

fn not_regular(name: &str) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!("entry {name:?} is not a regular file"),
    )
}

fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_key(key: &str) -> bool {
    key.split_once('-')
        .is_some_and(|(kind, hex)| KINDS.contains(&kind) && is_lower_hex(hex, KEY_HEX))
}

fn is_stage(name: &str) -> bool {
    name.strip_prefix(STAGE_PREFIX)
        .is_some_and(|hex| is_lower_hex(hex, STAGE_HEX))
}

/// A fresh stage name. The process id, a per-process counter, the clock and
/// the per-process random hash keys make collisions unlikely even across
/// reused process ids; `create_new` makes them harmless.
fn stage_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut name = String::from(STAGE_PREFIX);
    for half in 0..2_u8 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(half);
        hasher.write_u32(std::process::id());
        hasher.write_u64(count);
        hasher.write_u128(nanos);
        // Writing to a String cannot fail.
        let _ = write!(name, "{:016x}", hasher.finish());
    }
    name
}
