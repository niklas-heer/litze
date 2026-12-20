//! Static site generator for litze.nheer.io.
//!
//! Copies the hand-written homepage in `site/` and renders every guide in
//! `docs/` to `/docs/<stem>/`, with GitHub-compatible anchors, checked links,
//! navigation and a search index.

mod build;
pub mod links;
pub mod markdown;
pub mod page;
pub mod slug;
pub mod text;

pub use build::{BRANCH, ORIGIN, Options, REPOSITORY, Report, build};
