//! Run a frozen Litze plan and promote the exact bytes that passed.

mod container;
mod delivery;
mod plan;
#[cfg(feature = "morrow")]
pub mod policy;
mod runner;

pub use delivery::{Target, Ticket};
pub use plan::{Plan, PlanId, Recipe, execute};
pub use runner::{Verified, Worker, run, serve};

const MAX_WIRE: usize = 64 * 1024 * 1024;
const MAX_ARTIFACT: usize = 8 * 1024 * 1024;

use std::io::{self, Read};

/// Keeps the first `limit` bytes of standard error and drains the rest.
pub(crate) fn read_diagnostics(mut pipe: impl Read, limit: usize) -> io::Result<String> {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buffer = vec![0_u8; 16 * 1024];
    loop {
        let read = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let chunk = buffer.get(..read).unwrap_or_default();
        let room = limit.saturating_sub(kept.len());
        if chunk.len() > room {
            truncated = true;
        }
        kept.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
    }
    let mut text = String::from_utf8_lossy(&kept).into_owned();
    if truncated {
        text.push_str("\n[standard error truncated]");
    }
    Ok(text)
}
