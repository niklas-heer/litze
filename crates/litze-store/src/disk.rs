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

use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Read, Write as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Backend;

const STAGE_PREFIX: &str = ".litze-tmp-";
const STAGE_HEX: usize = 32;
const KEY_HEX: usize = 64;
const KINDS: [&str; 4] = ["tree", "revision", "decision", "release"];
/// Attempts before giving up on finding an unused stage name.
const STAGE_ATTEMPTS: usize = 16;

/// A store directory on the local file system.
///
/// Each handle owns at most one private stage. A stage left behind by a
/// crash or a failed write stays on disk; listings ignore it and no handle
/// removes another writer's stage.
#[derive(Debug)]
pub struct Disk {
    dir: PathBuf,
    stage: Option<Stage>,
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
    /// # Errors
    ///
    /// Fails when the path is missing, is not a directory or cannot be
    /// resolved.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let dir = fs::canonicalize(path)?;
        if !fs::metadata(&dir)?.is_dir() {
            return Err(io::Error::new(
                ErrorKind::NotADirectory,
                format!("{} is not a directory", dir.display()),
            ));
        }
        Ok(Self { dir, stage: None })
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
            if !is_stage(&name) {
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
        File::open(&self.dir)?.sync_all()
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
