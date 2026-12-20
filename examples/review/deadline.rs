use std::time::Duration;

use super::{Attempt, REQUEST_DEADLINE, fetch_status};

#[test]
fn quick_answer_sends_one_request() {
    let mut requests = 0;
    let (answered, _) = fetch_status(|_| {
        requests += 1;
        Attempt::Answered(Duration::from_millis(300))
    });
    assert!(answered && requests == 1);
}

#[test]
fn silent_api_fits_deadline() {
    // The build API never answers, so every attempt waits out its timeout.
    let (answered, waited) = fetch_status(|_| Attempt::TimedOut);
    assert!(!answered);
    println!("gives up after {} s", waited.as_secs());
    assert!(
        waited <= REQUEST_DEADLINE,
        "gives up after {} s, request deadline is {} s",
        waited.as_secs(),
        REQUEST_DEADLINE.as_secs()
    );
}
