//! The shared write protocol. Both disk and simulation implement these
//! operations, so a simulated crash interrupts the production ordering.

use std::io;

/// A directory of immutable records, with one private staging file per handle.
///
/// A stage is never visible to [`read`](Backend::read) or [`keys`](Backend::keys).
/// An installed record is immediately visible to all readers. A successful
/// file sync protects the bytes, and a later directory sync protects the
/// installed name. Neither substitutes for the other. Committed names must
/// never be replaced or removed while the store is in use.
///
/// # Errors
///
/// Propagate all storage errors. Failure does not imply rollback. An operation
/// can take effect even if its caller receives no acknowledgement.
pub trait Backend {
    /// Return the record, or `None` only when the name is absent.
    ///
    /// # Errors
    /// Fails on unreadable records or invalid names.
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>>;

    /// List all installed names, excluding private stages.
    ///
    /// # Errors
    /// Fails if the directory cannot be listed completely.
    fn keys(&self) -> io::Result<Vec<String>>;

    /// Write all bytes to a fresh private file. Never reuse an inode that
    /// might already have been installed, including after an I/O error.
    ///
    /// # Errors
    /// Fails if the private file cannot be created or fully written.
    fn stage(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// Make the staged file's contents durable.
    ///
    /// # Errors
    /// Fails if there is no stage or its bytes cannot be synchronized.
    fn sync_staged(&mut self) -> io::Result<()>;

    /// Atomically create a name for the staged file. Return
    /// [`io::ErrorKind::AlreadyExists`] when another writer won.
    ///
    /// # Errors
    /// Fails on a missing stage, a name collision or a failed link.
    fn install(&mut self, key: &str) -> io::Result<()>;

    /// Remove only this handle's private name, leaving installed names intact.
    ///
    /// # Errors
    /// Fails if removing the private name fails.
    fn clear_stage(&mut self) -> io::Result<()>;

    /// Make all preceding directory changes durable.
    ///
    /// # Errors
    /// Fails if durability of the directory cannot be confirmed.
    fn sync_dir(&mut self) -> io::Result<()>;
}

/// A byte mismatch needs domain validation before classifying it as
/// corruption or a competing release. Keep I/O failures separate.
#[derive(PartialEq, Eq)]
pub(crate) enum Write {
    Stored,
    Different,
}

#[derive(Clone, Copy)]
pub(crate) enum Dependencies {
    None,
    Stored,
}

/// Never acknowledge an existing name without a barrier. It might be
/// visible only because another writer died between install and sync.
pub(crate) fn persist(
    backend: &mut impl Backend,
    key: &str,
    bytes: &[u8],
    dependencies: Dependencies,
) -> io::Result<Write> {
    if let Some(existing) = backend.read(key)? {
        if existing != bytes {
            return Ok(Write::Different);
        }
        backend.sync_dir()?;
        return Ok(Write::Stored);
    }

    // A previous writer may have installed a dependency without syncing
    // its name. Make it durable before installing a new reference. On a
    // retry the barrier above covers both the record and its dependencies.
    if matches!(dependencies, Dependencies::Stored) {
        backend.sync_dir()?;
    }
    if let Err(error) = backend.stage(bytes).and_then(|()| backend.sync_staged()) {
        let _ = backend.clear_stage();
        return Err(error);
    }
    let installed = backend.install(key);
    // Even an ambiguous install can only have linked the private file.
    // Removing our own staging name never removes the installed name.
    let cleanup = backend.clear_stage();
    match installed {
        Ok(()) => cleanup?,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            cleanup?;
            if backend.read(key)?.ok_or(err)? != bytes {
                return Ok(Write::Different);
            }
        }
        Err(err) => return Err(err),
    }
    backend.sync_dir()?;
    Ok(Write::Stored)
}
