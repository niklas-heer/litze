//! Measure selection, plan creation and offline replay on one candidate.
#[path = "policy/fixture.rs"]
mod fixture;
use litze::{Snapshot, compose};
use litze_ci::{
    Plan,
    policy::{replay, select},
};
use std::{error::Error, hint::black_box, time::Instant};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn time<T>(
    samples: &mut Vec<std::time::Duration>,
    measure: bool,
    f: impl FnOnce() -> std::io::Result<T>,
) -> Result<T> {
    let start = Instant::now();
    let value = black_box(f()?);
    let elapsed = start.elapsed();
    if measure {
        samples.push(elapsed);
    }
    Ok(value)
}

fn report(label: &str, mut samples: Vec<std::time::Duration>) -> Result<()> {
    samples.sort_unstable();
    let us = |rank: usize| -> Result<f64> {
        Ok(samples.get(rank - 1).ok_or("missing sample")?.as_secs_f64() * 1e6)
    };
    println!(
        "{label:<22} n=100 p50 {:.2} p95 {:.2} max {:.2} us",
        us(50)?,
        us(95)?,
        us(100)?
    );
    Ok(())
}

fn main() -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("use --release".into());
    }
    let base = Snapshot::new(
        (0..127)
            .map(|i| {
                (
                    format!("docs/{i:03}"),
                    format!("note-{i:03}{}", "x".repeat(4088)),
                )
            })
            .chain([("routing".into(), "shipment_key=request_id\n".into())]),
    );
    let mut fix = base.fork("shipping");
    fix.write("routing", "shipment_key=order_id\n");
    let candidate = compose(&base, &[fix.change()])?;
    let rules = fixture::rules();
    let (expected, record) = select(&candidate, &rules)?;
    assert_eq!(record.selected, "retry");
    assert_eq!(record.paths, ["routing"]);
    let recipe = expected.recipe();
    let fixed_reference = Plan::new(&candidate, recipe.clone())?;
    assert_ne!(fixed_reference.id(), expected.id());
    println!(
        "Morrow {} fuel {} record {} bytes",
        morrow::VERSION,
        record.fuel_used,
        serde_json::to_vec(&record)?.len()
    );
    let mut fixed = Vec::new();
    let mut selected = Vec::new();
    let mut replayed = Vec::new();
    for i in 0..110 {
        let measure = i >= 10;
        let mut baseline = || -> Result<()> {
            let plan = time(&mut fixed, measure, || {
                Plan::new(black_box(&candidate), recipe.clone())
            })?;
            assert_eq!(plan.id(), fixed_reference.id());
            Ok(())
        };
        let mut policy = || -> Result<()> {
            let (plan, r) = time(&mut selected, measure, || {
                select(black_box(&candidate), black_box(&rules))
            })?;
            assert_eq!(plan.id(), expected.id());
            assert_eq!(r.id, record.id);
            Ok(())
        };
        if i % 2 == 0 {
            baseline()?;
            policy()?;
        } else {
            policy()?;
            baseline()?;
        }
        time(&mut replayed, measure, || replay(black_box(&record)))?;
    }
    report("Fixed recipe plan", fixed)?;
    report("Selected plan", selected)?;
    report("Replay", replayed)
}
