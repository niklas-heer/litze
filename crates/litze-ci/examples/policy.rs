//! Show the cost of using a fresh request ID for each shipment retry.
#[path = "policy/fixture.rs"]
mod fixture;

use litze::{Snapshot, compose};
use litze_ci::{
    Worker,
    policy::{replay, select},
    run,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = Snapshot::new([("routing", "shipment_key=order_id\n")]);
    let rules = fixture::rules();
    let mut docs = base.fork("docs");
    docs.write("guide", "A shipment may need several attempts.");
    let mut tracing = base.fork("tracing");
    tracing.write("routing", "shipment_key=request_id\n");
    let doc = docs.change();
    let (plan, record) = select(&compose(&base, std::slice::from_ref(&doc))?, &rules)?;
    run(&plan, &Worker::Local)?;
    println!("Docs alone passed the {} check.", record.selected);
    let combined = compose(&base, &[doc, tracing.change()])?;
    let (plan, record) = select(&combined, &rules)?;
    println!(
        "Routing changed. Morrow selected the {} check.",
        record.selected
    );
    if run(&plan, &Worker::Local).is_ok() {
        return Err("the request ID rule should have failed".into());
    }
    println!("Blocked. Each retry gets a new request ID and could ship the order twice.");
    let saved = serde_json::to_vec(&record)?;
    replay(&serde_json::from_slice(&saved)?)?;
    println!(
        "Replayed the choice offline using {} fuel units. Keep the docs and restore the order ID.",
        record.fuel_used
    );
    Ok(())
}
