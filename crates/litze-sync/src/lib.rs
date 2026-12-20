//! Reconcile two trusted, dedicated Litze stores over a bidirectional stream.
//! Both parties share all immutable records, including drafts and check receipts.
//! Workspace holds stay local. Sync can restore a collected draft from a peer.
//! The caller supplies authentication and privacy and excludes other writers.

mod protocol;

pub use protocol::{Error, MAX_INVENTORY_KEYS, MAX_RECORD_BYTES, Stats, VERSION, serve, sync};
