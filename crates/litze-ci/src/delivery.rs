//! Deliver verified artifacts to a trusted local target directory.
//!
//! A target holds one active artifact. Delivery has two steps. [`Target::stage`]
//! stores the exact verified bytes and a [`Ticket`] that binds them to their
//! plan, their worker and the ticket that was active at staging time.
//! [`Target::promote`] activates a staged ticket with a compare-and-swap on
//! the active ticket, so a stale or competing promotion fails instead of
//! overwriting newer work.
//!
//! The directory is trusted, private to the operator and dedicated to one
//! target. Its layout:
//!
//! ```text
//! delivery.lock                 lock file; every operation takes flock(2) on it
//! current                       active ticket id, 64 lowercase hex and a newline
//! artifacts/<blob id>           exact artifact bytes, named by their digest
//! tickets/<ticket id>.json      canonical ticket JSON, named by its id
//! .tmp-delivery                 private stage of the writer holding the lock
//! ```
//!
//! Writers hold an exclusive lock for the whole operation; readers hold a
//! shared one. Each file is written to the stage, synced, renamed into place
//! and its directory synced. Artifacts and tickets are written before the
//! pointer that names them, and `current` changes only by an atomic rename,
//! so a crash leaves either the old or the new ticket active and never a
//! partial file in view. A stage left by a crash is removed by the next
//! writer. Retrying a stage or promotion after a lost reply is safe and never
//! rebuilds the artifact. Only Linux and macOS are supported.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write as _};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use litze::BlobId;
use nix::fcntl::{Flock, FlockArg, OFlag};
use serde::{Deserialize, Serialize};

use crate::{MAX_ARTIFACT, PlanId, Verified, Worker};

const LOCK: &str = "delivery.lock";
const CURRENT: &str = "current";
const ARTIFACTS: &str = "artifacts";
const TICKETS: &str = "tickets";
const STAGE: &str = ".tmp-delivery";
const TICKET_CONTEXT: &str = "litze-ci 2026-12-20 delivery ticket v1";
/// Upper bound for one stored ticket. Real tickets are a few hundred bytes.
const MAX_TICKET: usize = 64 * 1024;
/// 64 hex digits and a newline.
const POINTER_LEN: usize = 65;

const TAG_PLAN: u8 = 1;
const TAG_WORKER: u8 = 2;
const TAG_ARTIFACT: u8 = 3;
const TAG_PREVIOUS: u8 = 4;
const TAG_NONE: u8 = 5;

/// A trusted local directory that holds one active verified artifact.
#[derive(Debug)]
pub struct Target {
    dir: PathBuf,
}

/// A staged artifact bound to its plan, worker and predecessor.
///
/// `id` is a domain-separated digest of every other field. Tickets are only
/// ever read back from the target that stored them; building one by hand
/// grants nothing, because [`Target::promote`] takes only the id.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Ticket {
    /// Identity of this ticket.
    pub id: BlobId,
    /// The plan the artifact was verified against.
    pub plan: PlanId,
    /// The worker that verified it.
    pub worker: Worker,
    /// Digest of the exact artifact bytes.
    pub artifact: BlobId,
    /// The ticket that was active when this one was staged.
    pub previous: Option<BlobId>,
}

/// The stored form of a [`Ticket`], read only from a trusted target.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredTicket {
    id: BlobId,
    plan: PlanId,
    worker: Worker,
    artifact: BlobId,
    previous: Option<BlobId>,
}

impl Ticket {
    fn new(plan: PlanId, worker: Worker, artifact: BlobId, previous: Option<BlobId>) -> Self {
        let mut hasher = blake3::Hasher::new_derive_key(TICKET_CONTEXT);
        field(&mut hasher, TAG_PLAN, plan.to_string().as_bytes());
        field(&mut hasher, TAG_WORKER, worker.to_string().as_bytes());
        field(&mut hasher, TAG_ARTIFACT, artifact.as_bytes());
        match previous {
            Some(previous) => field(&mut hasher, TAG_PREVIOUS, previous.as_bytes()),
            None => field(&mut hasher, TAG_NONE, &[]),
        }
        Self {
            id: BlobId::from_bytes(*hasher.finalize().as_bytes()),
            plan,
            worker,
            artifact,
            previous,
        }
    }
}

fn field(hasher: &mut blake3::Hasher, tag: u8, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    hasher.update(&[tag]);
    hasher.update(&len.to_le_bytes());
    hasher.update(bytes);
}

impl Target {
    /// Open a delivery target or initialize an existing empty directory.
    ///
    /// # Errors
    ///
    /// Fails when the path is missing, is not a directory, is writable by
    /// group or others, or when an entry of the layout has the wrong type.
    pub fn open(path: &Path) -> io::Result<Self> {
        let dir = fs::canonicalize(path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("cannot open delivery target {}: {err}", path.display()),
            )
        })?;
        let meta = fs::metadata(&dir)?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                ErrorKind::NotADirectory,
                format!("delivery target {} is not a directory", dir.display()),
            ));
        }
        if meta.permissions().mode() & 0o022 != 0 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "delivery target {} is writable by group or others; run chmod go-w on it",
                    dir.display()
                ),
            ));
        }
        // A typo in the target path must not initialize a source store
        // or delete a foreign file that happens to match our staging name.
        if fs::read_dir(&dir)?.next().transpose()?.is_some()
            && !fs::symlink_metadata(dir.join(LOCK)).is_ok_and(|m| m.is_file())
        {
            return Err(io::Error::new(
                ErrorKind::DirectoryNotEmpty,
                "use an empty directory or an existing Litze target",
            ));
        }
        let target = Self { dir };
        let _lock = target.lock(FlockArg::LockExclusive)?;
        // The lock identifies a Litze directory on retry. Its name must
        // survive before either child directory can become durable.
        sync_dir(&target.dir)?;
        boundary("lock-durable");
        target.ensure_dir(ARTIFACTS)?;
        boundary("artifacts-created");
        target.ensure_dir(TICKETS)?;
        // Retrying after a lost directory sync must also confirm the layout.
        sync_dir(&target.dir)?;
        Ok(target)
    }

    /// The resolved target directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Store verified bytes as a ticket on top of the active ticket.
    ///
    /// Staging does not activate anything. Staging the same verified result
    /// again while the same ticket is active returns the same ticket.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`] when the result was verified
    /// against another plan, with [`ErrorKind::PermissionDenied`] when it
    /// came from another worker than `allowed`, with
    /// [`ErrorKind::InvalidData`] when the bytes do not match their digest or
    /// the target is corrupt, and on I/O errors.
    pub fn stage(
        &self,
        verified: &Verified,
        expected: PlanId,
        allowed: &Worker,
    ) -> io::Result<Ticket> {
        self.stage_if(verified, expected, allowed, |_| true)
    }

    /// Stage only if the active ticket still matches the approved predecessor.
    ///
    /// # Errors
    ///
    /// As for [`Target::stage`], plus [`ErrorKind::AlreadyExists`] when
    /// another promotion advanced the target during verification.
    pub fn stage_on(
        &self,
        verified: &Verified,
        expected: PlanId,
        allowed: &Worker,
        previous: Option<BlobId>,
    ) -> io::Result<Ticket> {
        self.stage_if(verified, expected, allowed, |active| active == previous)
    }

    fn stage_if(
        &self,
        verified: &Verified,
        expected: PlanId,
        allowed: &Worker,
        accepts: impl FnOnce(Option<BlobId>) -> bool,
    ) -> io::Result<Ticket> {
        check_origin(verified.plan(), verified.worker(), expected, allowed)?;
        let bytes = verified.bytes();
        check_artifact(bytes, verified.artifact())?;
        let _lock = self.exclusive()?;
        let previous = self.read_current()?.map(|ticket| ticket.id);
        if !accepts(previous) {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "target advanced during verification, review the new release",
            ));
        }
        let ticket = Ticket::new(
            verified.plan(),
            verified.worker().clone(),
            verified.artifact(),
            previous,
        );
        self.install_once(
            ARTIFACTS,
            &ticket.artifact.to_string(),
            bytes,
            MAX_ARTIFACT,
            Point::Artifact,
        )?;
        let encoded = serde_json::to_vec(&ticket).map_err(io::Error::other)?;
        self.install_once(
            TICKETS,
            &ticket_name(ticket.id),
            &encoded,
            MAX_TICKET,
            Point::Ticket,
        )?;
        Ok(ticket)
    }

    /// Activate a staged ticket if the active ticket is still `previous`.
    ///
    /// `previous` must equal the ticket's own `previous`. Promoting the
    /// ticket that is already active succeeds without changes, so a promotion
    /// whose reply was lost can be retried.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`] for an unknown ticket, with
    /// [`ErrorKind::InvalidInput`] when the ticket has another plan or
    /// predecessor than the caller expects, with
    /// [`ErrorKind::PermissionDenied`] when its worker is not `allowed`, with
    /// [`ErrorKind::AlreadyExists`] when another ticket became active since
    /// staging (stage again on the live target), with
    /// [`ErrorKind::InvalidData`] when the target is corrupt, and on I/O
    /// errors.
    pub fn promote(
        &self,
        ticket: BlobId,
        expected: PlanId,
        allowed: &Worker,
        previous: Option<BlobId>,
    ) -> io::Result<Ticket> {
        let _lock = self.exclusive()?;
        let staged = self.load_ticket(ticket)?;
        check_origin(staged.plan, &staged.worker, expected, allowed)?;
        if staged.previous != previous {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "ticket {} was staged on top of {}, not {}; promote with the predecessor recorded in the ticket",
                    staged.id,
                    describe(staged.previous),
                    describe(previous),
                ),
            ));
        }
        let current = self.read_current()?.map(|active| active.id);
        if current == Some(staged.id) {
            // exclusive() already confirmed the visible pointer.
            return Ok(staged);
        }
        if current != staged.previous {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!(
                    "target {} moved: active ticket is {} but ticket {} was staged on {}; stage the verified result again",
                    self.dir.display(),
                    describe(current),
                    staged.id,
                    describe(staged.previous),
                ),
            ));
        }
        self.read_artifact(&staged)?;
        // A ticket could have been discovered after its writer stopped
        // immediately after rename. Confirm dependencies before activation.
        sync_dir(&self.dir.join(ARTIFACTS))?;
        sync_dir(&self.dir.join(TICKETS))?;
        let pointer = format!("{}\n", staged.id);
        self.install(&self.dir, CURRENT, pointer.as_bytes(), Point::Pointer)?;
        boundary("promoted");
        Ok(staged)
    }

    /// The active ticket, if any.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidData`] when the pointer, the ticket or
    /// its artifact is corrupt, and on I/O errors.
    pub fn current(&self) -> io::Result<Option<Ticket>> {
        let _lock = self.lock(FlockArg::LockShared)?;
        self.read_current()
    }

    /// The exact artifact bytes of a staged ticket.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`] for an unknown ticket, with
    /// [`ErrorKind::InvalidData`] when the ticket or its artifact is corrupt,
    /// and on I/O errors.
    pub fn read(&self, ticket: BlobId) -> io::Result<Vec<u8>> {
        let _lock = self.lock(FlockArg::LockShared)?;
        let ticket = self.load_ticket(ticket)?;
        self.read_artifact(&ticket)
    }

    fn lock(&self, arg: FlockArg) -> io::Result<Flock<File>> {
        let path = self.dir.join(LOCK);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits())
            .open(&path)
            .map_err(|err| context(&err, &path))?;
        loop {
            match Flock::lock(file, arg) {
                Ok(locked) => return Ok(locked),
                Err((retry, nix::errno::Errno::EINTR)) => file = retry,
                Err((_, errno)) => return Err(context(&io::Error::from(errno), &path)),
            }
        }
    }

    /// Take the writer lock and remove a stage left by a crashed writer.
    fn exclusive(&self) -> io::Result<Flock<File>> {
        let lock = self.lock(FlockArg::LockExclusive)?;
        let stage = self.dir.join(STAGE);
        match fs::remove_file(&stage) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(context(&err, &stage)),
        }
        // Confirm the predecessor and any cleanup by a prior writer.
        sync_dir(&self.dir)?;
        Ok(lock)
    }

    fn ensure_dir(&self, name: &str) -> io::Result<()> {
        let path = self.dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && meta.permissions().mode() & 0o022 == 0 => Ok(()),
            Ok(meta) if meta.is_dir() => Err(corrupt(&path, "is writable by group or others")),
            Ok(_) => Err(corrupt(&path, "is not a directory")),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match fs::DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => self.ensure_dir(name),
                    Err(err) => Err(context(&err, &path)),
                }
            }
            Err(err) => Err(context(&err, &path)),
        }
    }

    /// Install immutable content under `dir/name`, or confirm that the
    /// identical content is already there.
    fn install_once(
        &self,
        dir: &str,
        name: &str,
        bytes: &[u8],
        limit: usize,
        point: Point,
    ) -> io::Result<()> {
        let dir = self.dir.join(dir);
        let path = dir.join(name);
        match read_bounded(&path, limit)? {
            // An earlier process may have stopped between rename and sync.
            Some(existing) if existing == bytes => sync_dir(&dir),
            Some(_) => Err(corrupt(
                &path,
                "differs from the content its name commits to",
            )),
            None => self.install(&dir, name, bytes, point),
        }
    }

    /// Durably replace `dir/name` with `bytes` through the private stage.
    fn install(&self, dir: &Path, name: &str, bytes: &[u8], point: Point) -> io::Result<()> {
        let stage = self.dir.join(STAGE);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits())
            .open(&stage)
            .map_err(|err| context(&err, &stage))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        boundary(point.synced());
        let path = dir.join(name);
        fs::rename(&stage, &path).map_err(|err| context(&err, &path))?;
        boundary(point.renamed());
        sync_dir(dir)?;
        if dir != self.dir {
            sync_dir(&self.dir)?;
        }
        boundary(point.durable());
        Ok(())
    }

    fn read_current(&self) -> io::Result<Option<Ticket>> {
        let path = self.dir.join(CURRENT);
        let Some(bytes) = read_bounded(&path, POINTER_LEN)? else {
            return Ok(None);
        };
        let id = bytes
            .strip_suffix(b"\n")
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| hex.parse::<BlobId>().ok())
            .ok_or_else(|| corrupt(&path, "is not a ticket id and a newline"))?;
        let ticket = self.load_ticket(id).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                corrupt(&path, "names a ticket that is not stored")
            } else {
                err
            }
        })?;
        self.read_artifact(&ticket)?;
        Ok(Some(ticket))
    }

    fn load_ticket(&self, id: BlobId) -> io::Result<Ticket> {
        let path = self.dir.join(TICKETS).join(ticket_name(id));
        let bytes = read_bounded(&path, MAX_TICKET)?.ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!(
                    "no ticket {id} is staged in {}; stage the verified result first",
                    self.dir.display()
                ),
            )
        })?;
        let stored: StoredTicket = serde_json::from_slice(&bytes)
            .map_err(|err| corrupt(&path, &format!("is not a ticket: {err}")))?;
        let ticket = Ticket::new(stored.plan, stored.worker, stored.artifact, stored.previous);
        if ticket.id != stored.id || ticket.id != id {
            return Err(corrupt(&path, "does not match its id"));
        }
        let canonical = serde_json::to_vec(&ticket).map_err(io::Error::other)?;
        if canonical != bytes {
            return Err(corrupt(&path, "is not in canonical form"));
        }
        Ok(ticket)
    }

    fn read_artifact(&self, ticket: &Ticket) -> io::Result<Vec<u8>> {
        let path = self.dir.join(ARTIFACTS).join(ticket.artifact.to_string());
        let bytes = read_bounded(&path, MAX_ARTIFACT)?
            .ok_or_else(|| corrupt(&path, &format!("is missing for ticket {}", ticket.id)))?;
        if bytes.is_empty() || BlobId::of(&bytes) != ticket.artifact {
            return Err(corrupt(&path, "does not match its digest"));
        }
        Ok(bytes)
    }
}

/// Durable boundaries inside one file installation.
#[derive(Clone, Copy)]
enum Point {
    Artifact,
    Ticket,
    Pointer,
}

impl Point {
    const fn synced(self) -> &'static str {
        match self {
            Self::Artifact => "artifact-synced",
            Self::Ticket => "ticket-synced",
            Self::Pointer => "pointer-synced",
        }
    }

    const fn renamed(self) -> &'static str {
        match self {
            Self::Artifact => "artifact-renamed",
            Self::Ticket => "ticket-renamed",
            Self::Pointer => "pointer-renamed",
        }
    }

    const fn durable(self) -> &'static str {
        match self {
            Self::Artifact => "artifact-durable",
            Self::Ticket => "ticket-durable",
            Self::Pointer => "pointer-durable",
        }
    }
}

/// Crash hook for subprocess tests: exits the process at the named
/// boundary when `LITZE_CI_DELIVERY_CRASH` names it.
#[cfg(test)]
fn boundary(point: &str) {
    if std::env::var_os(tests::CRASH_ENV).is_some_and(|value| value == point) {
        std::process::exit(87);
    }
}

#[cfg(not(test))]
const fn boundary(_point: &str) {}

fn check_origin(
    plan: PlanId,
    worker: &Worker,
    expected: PlanId,
    allowed: &Worker,
) -> io::Result<()> {
    if plan != expected {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("artifact was verified for plan {plan}, not the expected plan {expected}"),
        ));
    }
    if worker != allowed {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("artifact was verified by worker {worker}, but only {allowed} is allowed"),
        ));
    }
    Ok(())
}

fn check_artifact(bytes: &[u8], artifact: BlobId) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_ARTIFACT {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "artifact {artifact} has {} bytes; it must be non-empty and at most {MAX_ARTIFACT}",
                bytes.len()
            ),
        ));
    }
    if BlobId::of(bytes) != artifact {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("artifact bytes do not match their digest {artifact}"),
        ));
    }
    Ok(())
}

fn ticket_name(id: BlobId) -> String {
    format!("{id}.json")
}

fn describe(ticket: Option<BlobId>) -> String {
    ticket.map_or_else(|| "no ticket".to_string(), |id| id.to_string())
}

/// Read a regular file without following a final symbolic link. `None`
/// means the file does not exist; content over `limit` bytes is corrupt.
fn read_bounded(path: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) if err.raw_os_error() == Some(nix::errno::Errno::ELOOP as i32) => {
            return Err(corrupt(path, "is a symbolic link"));
        }
        Err(err) => return Err(context(&err, path)),
    };
    if !file.metadata()?.is_file() {
        return Err(corrupt(path, "is not a regular file"));
    }
    let mut bytes = Vec::new();
    let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    file.take(cap).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(corrupt(path, &format!("is larger than {limit} bytes")));
    }
    Ok(Some(bytes))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|err| context(&err, dir))
}

fn context(err: &io::Error, path: &Path) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

fn corrupt(path: &Path, problem: &str) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!(
            "delivery target is corrupt: {} {problem}; restore it from a trusted copy",
            path.display()
        ),
    )
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests;
