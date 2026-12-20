//! Pinned Litze views with verified shared content and private, durable edits.

#[cfg(target_os = "linux")]
mod fuse;
mod source;
mod workspace;

#[cfg(target_os = "linux")]
pub use fuse::mount;
pub use source::{Cache, Directory, Entry, Manifest, Source};
pub use workspace::Workspace;
