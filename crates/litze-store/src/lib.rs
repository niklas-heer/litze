//! Immutable records and verified releases in a local Litze store.
//!
//! Use [`Disk::open`] on an existing, dedicated directory, then wrap it
//! in a [`Store`]. The [`Backend`] trait also drives crash simulations.
//! Use [`Store::pin_revision`] to retain a draft across restarts. Close
//! store handles before calling [`collect`] on obsolete revision IDs.

mod backend;
mod disk;
mod gc;
mod store;

pub use backend::Backend;
pub use disk::Disk;
pub use gc::{Collection, collect};
pub use store::{Error, Index, RecordKey, Release, Store};
