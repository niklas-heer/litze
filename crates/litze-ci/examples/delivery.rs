//! Ship the verified routing rule, even if the worker has gone offline.
use litze::{Snapshot, compose};
use litze_ci::{Plan, Recipe, Target, Worker, run};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let base = Snapshot::new([("routing.conf", "shipment_key=request_id\n")]);
    let mut fix = base.fork("Delivery");
    fix.write("routing.conf", "shipment_key=order_id\n");
    let candidate = compose(&base, &[fix.change()])?;
    let plan = Plan::new(
        &candidate,
        Recipe::File {
            path: "routing.conf".into(),
            contains: vec!["shipment_key=order_id".into()],
            excludes: vec!["request_id".into()],
        },
    )?;
    let worker = Worker::Local;
    let passed = run(&plan, &worker)?;
    println!(
        "Verified the order ID rule. Artifact {}",
        passed.artifact().short()
    );
    let target = Target::open(dir.path())?;
    let ticket = target.stage(&passed, plan.id(), &worker)?;
    assert!(target.current()?.is_none());
    let approved = plan.id();
    drop((passed, plan, target));
    // The operator has only the ticket, approved plan ID, worker name and target.
    let target = Target::open(dir.path())?;
    target.promote(ticket.id, approved, &worker, None)?;
    drop(target);
    println!("Promotion reply lost. Retrying from the saved ticket.");
    let target = Target::open(dir.path())?;
    assert_eq!(target.promote(ticket.id, approved, &worker, None)?, ticket);
    let active = target.current()?.ok_or("missing release")?;
    let artifact = target.read(active.id)?;
    assert_eq!(artifact, b"shipment_key=order_id\n");
    println!(
        "Live artifact {}. No rebuild needed.",
        active.artifact.short()
    );
    Ok(())
}
