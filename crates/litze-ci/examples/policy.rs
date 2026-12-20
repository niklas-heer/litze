//! Show why raising the HTTP timeout to 3 s breaks a 6 s deadline with 3 attempts.
#[path = "policy/http.rs"]
mod fixture;

use litze::{Snapshot, compose};
use litze_ci::{
    Worker,
    policy::{replay, select},
    run,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = Snapshot::new([(
        "http.toml",
        "attempts = 3\ndeadline_secs = 6\ntimeout_secs = 2\n",
    )]);
    let rules = fixture::rules();
    let mut docs = base.fork("docs");
    docs.write(
        "README.md",
        "The client retries a failed request up to 3 times.\n",
    );
    let mut timeout = base.fork("timeout-3s");
    timeout.write(
        "http.toml",
        "attempts = 3\ndeadline_secs = 6\ntimeout_secs = 3\n",
    );
    let doc = docs.change();
    let (plan, record) = select(&compose(&base, std::slice::from_ref(&doc))?, &rules)?;
    run(&plan, &Worker::Local)?;
    println!("Docs alone passed the {} check.", record.selected);
    let combined = compose(&base, &[doc, timeout.change()])?;
    let (plan, record) = select(&combined, &rules)?;
    println!(
        "http.toml changed. Morrow selected the {} check.",
        record.selected
    );
    if run(&plan, &Worker::Local).is_ok() {
        return Err("timeout_secs = 3 should have failed".into());
    }
    println!("Blocked. 3 attempts of 3 s need 9 s, but the deadline is 6 s.");
    let saved = serde_json::to_vec(&record)?;
    replay(&serde_json::from_slice(&saved)?)?;
    println!(
        "Replayed the choice offline using {} fuel units. Keep the docs and send timeout-3s back.",
        record.fuel_used
    );
    Ok(())
}
