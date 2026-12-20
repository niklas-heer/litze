use std::time::Duration;

/// How long to wait for the build API to answer one request.
pub fn per_attempt() -> Duration {
    Duration::from_secs(2)
}
