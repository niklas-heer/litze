//! HTTP client that fetches the latest CI build status.
use std::time::Duration;

mod retry;
mod timeout;

#[cfg(test)]
mod deadline;

/// The CI dashboard stops waiting after this long.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(6);

/// What happened to one request to the build API.
pub enum Attempt {
    /// The build API answered after this long.
    Answered(Duration),
    /// No answer before the timeout.
    TimedOut,
}

/// Fetch the build status, retrying requests that time out. `send` makes one request
/// with the given timeout. Returns whether the API answered and how long
/// the client waited.
pub fn fetch_status(mut send: impl FnMut(Duration) -> Attempt) -> (bool, Duration) {
    let mut waited = Duration::ZERO;
    for _ in 0..retry::ATTEMPTS {
        let timeout = timeout::per_attempt();
        match send(timeout) {
            Attempt::Answered(took) => return (true, waited + took),
            Attempt::TimedOut => waited += timeout,
        }
    }
    (false, waited)
}
