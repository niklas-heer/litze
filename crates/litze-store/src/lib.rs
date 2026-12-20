//! Immutable records and verified releases in a local Litze store.
//!
//! Use [`Disk::open`] on an existing, dedicated directory, then wrap it
//! in a [`Store`]. The [`Backend`] trait also drives crash simulations.

mod backend;
mod disk;
mod store;

pub use backend::Backend;
pub use disk::Disk;
pub use store::{Error, Index, RecordKey, Release, Store};
