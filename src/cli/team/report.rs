//! Versioned status protocol shared by the CLI and the native client.
//! Keep this module independent of Git, the filesystem and the UI.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub version: u32,
    pub session: String,
    pub repo: String,
    pub commit: String,
    pub head: Option<String>,
    pub identity: String,
    pub agents: Vec<Agent>,
    pub reviews: Vec<Review>,
    pub overlaps: Vec<Overlap>,
    pub pending: bool,
    pub pending_review: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    pub revision: Option<String>,
    pub changes: Vec<Change>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub kind: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Review {
    pub name: String,
    pub identity: String,
    pub candidate: String,
    pub agents: Vec<String>,
    pub revisions: std::collections::BTreeMap<String, String>,
    pub changed_since: Vec<String>,
    pub changes: Vec<Change>,
    /// Paths where the frozen review combined distinct text edits.
    #[serde(default)]
    pub combined: Vec<String>,
    pub borrowed: usize,
    #[serde(default)]
    pub sources: Vec<BorrowedFile>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Overlap {
    pub path: String,
    pub agents: Vec<String>,
}

/// A file copied from another repository when the review was frozen.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BorrowedFile {
    pub repo: String,
    pub commit: String,
    pub source: String,
    pub dest: String,
}
