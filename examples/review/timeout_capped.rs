use std::time::Duration;

/// How long to wait for the build API to answer one request: up to 3 s,
/// but all attempts together must fit the request deadline.
pub fn per_attempt() -> Duration {
    Duration::from_secs(3).min(crate::REQUEST_DEADLINE / crate::retry::ATTEMPTS)
}
