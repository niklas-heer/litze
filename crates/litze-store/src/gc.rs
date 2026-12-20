//! Explicit collection of obsolete draft revisions, and the workspace pins
//! that keep revisions alive while a collection runs.
//!
//! Collection never guesses from age. The caller names candidate
//! revisions; every call recomputes, under the store's exclusive lock, which
//! of them no stored decision, release or pin still needs. Snapshots,
//! decisions, releases, private stages and unnamed revisions are never
//! removed. A saved preview authorizes nothing: applying always classifies
//! again.

use std::io;
use std::path::Path;

use litze::{BlobId, Change, RevisionId};
use serde::Serialize;

use crate::disk::{PinLink, parse_pin};
use crate::store::revision_key;
use crate::{Backend, Disk, Error, Store};

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests;

/// How [`collect`] classified the requested revisions. Each list is sorted
/// and holds each requested identity once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Collection {
    /// Stored revisions that nothing retains. Applying removes them.
    pub eligible: Vec<RevisionId>,
    /// Stored revisions that a decision, a release or a pin still needs.
    pub protected: Vec<RevisionId>,
    /// Requested revisions that are not stored, for example because an
    /// earlier collection already removed them.
    pub absent: Vec<RevisionId>,
    /// Total logical file length of the eligible records, in bytes.
    pub bytes: u64,
}

/// A point inside a sweep where tests inject failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    /// The directory was synced before the first removal.
    Synced,
    /// The record at this position in the eligible list was removed.
    Removed(usize),
}

/// Classifies `candidates` and, when `apply` is set, removes the eligible
/// ones.
///
/// The call takes the store directory's exclusive lock without waiting and
/// holds it throughout, so no [`Disk`] handle in any cooperating process can
/// read, write, pin or replicate meanwhile. It then validates every record,
/// including its canonical encoding, and checks every pin. Any invalid name,
/// record, dependency or pin fails the call before anything is removed.
///
/// A revision is protected when a stored decision names it as a
/// participant, a stored release composes it or any owner pins it. Only
/// requested revisions are touched.
///
/// A preview (`apply` false) changes nothing. Applying syncs the directory
/// before the first removal, which also makes any earlier unpin durable,
/// and again if it removed any records. Even an empty retry confirms
/// earlier removals with the first sync. An interrupted
/// sweep can leave any subset of the eligible revisions removed; retrying
/// with the same candidates reports those as absent and finishes the rest.
///
/// # Errors
///
/// Returns [`Error::Io`] with [`io::ErrorKind::WouldBlock`] while any other
/// handle holds the store, [`Error::UnexpectedKey`] for an unknown or
/// malformed name, [`Error::Inconsistent`] for a pin that does not link to
/// its revision record, the validation errors of [`Store::rebuild`], and
/// [`Error::Io`] when listing, removal or a barrier fails.
pub fn collect(path: &Path, candidates: &[RevisionId], apply: bool) -> Result<Collection, Error> {
    collect_with(path, candidates, apply, &mut |_| Ok(()))
}

fn collect_with(
    path: &Path,
    candidates: &[RevisionId],
    apply: bool,
    boundary: &mut dyn FnMut(Boundary) -> io::Result<()>,
) -> Result<Collection, Error> {
    let mut store = Store::new(Disk::open_exclusive(path)?);
    let mut requested = candidates.to_vec();
    requested.sort_unstable();
    requested.dedup();

    let (index, mut retained) = store.reachable()?;
    retained.extend(store.pins()?.into_iter().map(|(_, revision)| revision));

    let mut collection = Collection {
        eligible: Vec::new(),
        protected: Vec::new(),
        absent: Vec::new(),
        bytes: 0,
    };
    for id in requested {
        if index.revisions.binary_search(&id).is_err() {
            collection.absent.push(id);
        } else if retained.contains(&id) {
            collection.protected.push(id);
        } else {
            collection.eligible.push(id);
        }
    }
    for &id in &collection.eligible {
        let len = store.backend().record_len(&revision_key(id))?;
        collection.bytes = collection
            .bytes
            .checked_add(len)
            .ok_or_else(|| io::Error::other("eligible bytes overflow"))?;
    }

    if apply {
        let disk = store.backend_mut();
        disk.sync_dir()?;
        boundary(Boundary::Synced)?;
        for (position, &id) in collection.eligible.iter().enumerate() {
            disk.remove_record(&revision_key(id))?;
            boundary(Boundary::Removed(position))?;
        }
        if !collection.eligible.is_empty() {
            disk.sync_dir()?;
        }
    }
    Ok(collection)
}

impl Store<Disk> {
    /// Pins a stored revision for `owner`, so collection retains it until
    /// the owner unpins it. Pins are local to this directory and survive
    /// closed handles and restarted processes. Pinning again is a durable
    /// no-op.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error for the revision or
    /// its base, and [`Error::Io`] when a link or barrier fails or a
    /// different file already holds the pin's name.
    pub fn pin_revision(&mut self, owner: BlobId, revision: RevisionId) -> Result<(), Error> {
        self.pin_revision_with(revision, |_| Ok(owner))
    }

    /// Inspect the stored change before choosing its owner. A workspace can
    /// check the base tree before creating an identity, without loading the
    /// same revision twice.
    ///
    /// # Errors
    ///
    /// As for [`Self::pin_revision`]. If `owner` fails, no pin is added.
    pub fn pin_revision_with(
        &mut self,
        revision: RevisionId,
        owner: impl FnOnce(&Change) -> Result<BlobId, Error>,
    ) -> Result<(), Error> {
        let owner = owner(&self.revision(revision)?)?;
        // A writer may have exited after installing the revision but
        // before syncing its name.
        self.backend_mut().sync_dir()?;
        self.backend_mut()
            .link_pin(owner, revision, &revision_key(revision))?;
        Ok(())
    }

    /// Store and pin a revision without reloading it between operations.
    ///
    /// # Errors
    ///
    /// As for [`Self::put_revision`] and [`Self::pin_revision`]. A failed pin
    /// can leave the revision stored. Retrying confirms both names.
    pub fn put_pinned_revision(
        &mut self,
        owner: BlobId,
        change: &Change,
    ) -> Result<RevisionId, Error> {
        // put_revision confirms the record and its directory even on retry.
        let id = self.put_revision(change)?;
        self.backend_mut().link_pin(owner, id, &revision_key(id))?;
        Ok(id)
    }

    /// Removes `owner`'s pin on `revision`. Unpinning an absent pin is a
    /// durable no-op. Other owners' pins are untouched.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the name holds something other than a
    /// link to the revision record, or when removal or a barrier fails.
    pub fn unpin_revision(&mut self, owner: BlobId, revision: RevisionId) -> Result<(), Error> {
        self.backend_mut()
            .unlink_pin(owner, revision, &revision_key(revision))?;
        Ok(())
    }

    /// The revisions `owner` pins, sorted. Validates every pin in the
    /// store, so a damaged pin of any owner fails the call.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnexpectedKey`] for a malformed pin name,
    /// [`Error::Inconsistent`] for a pin that does not link to its revision
    /// record, and [`Error::Io`] when listing fails.
    pub fn pinned_revisions(&self, owner: BlobId) -> Result<Vec<RevisionId>, Error> {
        Ok(self
            .pins()?
            .into_iter()
            .filter(|&(pinner, _)| pinner == owner)
            .map(|(_, revision)| revision)
            .collect())
    }

    /// Every pin, validated: a well-formed name and a regular file that is
    /// the same inode as its revision record. Sorted by owner and revision.
    fn pins(&self) -> Result<Vec<(BlobId, RevisionId)>, Error> {
        self.validate_pins(self.backend().pin_names()?)
    }

    fn validate_pins(&self, names: Vec<String>) -> Result<Vec<(BlobId, RevisionId)>, Error> {
        let mut pins = Vec::new();
        for name in names {
            let (owner, revision) =
                parse_pin(&name).ok_or_else(|| Error::UnexpectedKey { key: name.clone() })?;
            match self.backend().pin_link(&name, &revision_key(revision))? {
                PinLink::Missing => {}
                PinLink::Invalid => {
                    return Err(Error::Inconsistent {
                        key: name,
                        reason: "the pin does not link to its revision record",
                    });
                }
                PinLink::Matches => pins.push((owner, revision)),
            }
        }
        // pin_names sorts by fixed-width lowercase owner and revision IDs.
        Ok(pins)
    }
}
