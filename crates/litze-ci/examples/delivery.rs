//! Promote the verified HTTP client config, even if the worker has gone offline.
use litze::{Snapshot, compose};
use litze_ci::{Plan, Recipe, Target, Worker, run};

const SLOW: &str = "attempts = 3\ndeadline_secs = 6\ntimeout_secs = 3\n";
const FIXED: &str = "attempts = 3\ndeadline_secs = 6\ntimeout_secs = 2\n";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let base = Snapshot::new([("http.toml", SLOW)]);
    let mut fix = base.fork("timeout-2s");
    fix.write("http.toml", FIXED);
    let candidate = compose(&base, &[fix.change()])?;
    let plan = Plan::new(
        &candidate,
        Recipe::File {
            path: "http.toml".into(),
            contains: vec!["attempts = 3".into(), "timeout_secs = 2".into()],
            excludes: vec!["timeout_secs = 3".into()],
        },
    )?;
    let worker = Worker::Local;
    let passed = run(&plan, &worker)?;
    println!(
        "Verified timeout_secs = 2. Artifact {}",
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
    assert_eq!(artifact, FIXED.as_bytes());
    println!(
        "Live artifact {}. No rebuild needed.",
        active.artifact.short()
    );
    Ok(())
}
