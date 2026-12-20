//! Combine two edits to an order sender and replay a lost reply.
use std::collections::BTreeSet;

use litze::{Check, Snapshot, View, compose};

/// The warehouse packs a box the first time it sees a shipment ID.
/// It processes the first request, but the reply never reaches the shop.
fn one_box(view: &dyn View) -> Result<(), String> {
    let attempts = match view.read_str("sender/retry") {
        Some("never") => 1,
        Some("once") => 2,
        _ => return Err("unknown retry policy".into()),
    };
    let ids = view.read_str("sender/ids");
    let mut packed = BTreeSet::new();
    let mut traces = BTreeSet::new();
    for attempt in 1..=attempts {
        let request_id = format!("order-42-{attempt}");
        let (shipment_id, trace_id) = match ids {
            Some("per-order") => ("order-42", "order-42"),
            Some("per-request") => (request_id.as_str(), request_id.as_str()),
            Some("separate") => ("order-42", request_id.as_str()),
            _ => return Err("unknown ID policy".into()),
        };
        traces.insert(trace_id.to_owned());
        packed.insert(shipment_id.to_owned());
    }
    if ids == Some("separate") && traces.len() != attempts {
        return Err("missing trace for a delivery attempt".into());
    }
    if packed.len() == 1 {
        Ok(())
    } else {
        Err(format!("{} boxes for order 42", packed.len()))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = Snapshot::new([("sender/retry", "never"), ("sender/ids", "per-order")]);
    let mut delivery = base.fork("delivery");
    delivery.write("sender/retry", "once");
    let retry = delivery.change();

    let mut logging = base.fork("logging");
    logging.write("sender/ids", "per-request");
    let trace = logging.change();

    // Freeze a second proposal. The original trace change is still available.
    logging.write("sender/ids", "separate");
    let revised = logging.change();
    let rule = Check::new("one box per order", one_box);

    for (label, changes, expected) in [
        ("Retry alone", vec![retry.clone()], true),
        ("Tracing alone", vec![trace.clone()], true),
        ("Retry + tracing", vec![retry.clone(), trace], false),
        ("Retry + revised tracing", vec![retry, revised], true),
    ] {
        let candidate = compose(&base, &changes)?;
        let checked = candidate.check(&[&rule]);
        let failure = checked
            .verdict()
            .failures()
            .find_map(|outcome| outcome.result.as_ref().err())
            .cloned();
        if let Some(reason) = failure {
            println!("{label:<24} FAIL  {reason}");
        } else {
            println!("{label:<24} PASS  1 box for order 42");
        }
        if checked.accept().is_some() != expected {
            return Err(format!("unexpected verdict for {label}").into());
        }
    }
    Ok(())
}
