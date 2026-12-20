//! Measure one frozen file plan and a fresh delivery on a local disk.
use std::{
    env,
    error::Error,
    hint::black_box,
    path::Path,
    time::{Duration, Instant},
};

use litze::{BlobId, Snapshot, compose};
use litze_ci::{Plan, Recipe, Target, Worker, run};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const SAMPLES: usize = 30;
const WARMUPS: usize = 3;

#[derive(Default)]
struct Cost(Vec<Duration>);
impl Cost {
    fn add(&mut self, start: Instant, measure: bool) {
        let elapsed = start.elapsed();
        if measure {
            self.0.push(elapsed);
        }
    }
    fn report(mut self, label: &str) -> Result<()> {
        self.0.sort_unstable();
        let rank = |percent: usize| -> Result<f64> {
            let index = (percent * SAMPLES).div_ceil(100) - 1;
            Ok(self.0.get(index).ok_or("missing sample")?.as_secs_f64() * 1000.0)
        };
        println!(
            "{label:<22} n={SAMPLES} p50 {:8.3} p95 {:8.3} max {:8.3} ms",
            rank(50)?,
            rank(95)?,
            rank(100)?
        );
        Ok(())
    }
}

fn main() -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("use --release".into());
    }
    let remote = env::args()
        .nth(1)
        .map(|name| name.parse::<Worker>())
        .transpose()?;
    if remote == Some(Worker::Local) {
        return Err("optional argument should be ssh:ALIAS".into());
    }
    let root = Path::new("scratch");
    std::fs::create_dir_all(root)?;
    let base = Snapshot::new((0..128).map(|n| {
        (
            format!("input/{n}"),
            format!("file-{n:04}-{}", "x".repeat(4086)),
        )
    }));
    let mut workspace = base.fork("web");
    let bytes = "approved".repeat(512);
    workspace.write("input/0", &bytes);
    let expected = BlobId::of(bytes.as_bytes());
    let changes = [workspace.change()];
    let candidate = compose(&base, &changes)?;
    let recipe = Recipe::File {
        path: "input/0".into(),
        contains: vec!["approved".into()],
        excludes: vec!["preview".into()],
    };
    let mut freeze = Cost::default();
    let mut local = Cost::default();
    let mut ssh = Cost::default();
    let mut staging = Cost::default();
    let mut promote = Cost::default();
    let mut retry = Cost::default();
    for index in 0..SAMPLES + WARMUPS {
        let measure = index >= WARMUPS;
        let dir = tempfile::tempdir_in(root)?;
        let target = Target::open(dir.path())?;
        let spec = recipe.clone();
        let start = Instant::now();
        let plan = Plan::new(black_box(&candidate), spec)?;
        freeze.add(start, measure);
        let start = Instant::now();
        let verified = run(black_box(&plan), &Worker::Local)?;
        local.add(start, measure);
        assert_eq!(verified.bytes(), bytes.as_bytes());
        assert_eq!(verified.artifact(), expected);
        if let Some(worker) = &remote {
            let start = Instant::now();
            let reply = run(&plan, worker)?;
            ssh.add(start, measure);
            assert_eq!(reply.plan(), plan.id());
            assert_eq!(reply.bytes(), verified.bytes());
            assert_eq!(reply.worker(), worker);
        }
        let start = Instant::now();
        let ticket = target.stage(&verified, plan.id(), &Worker::Local)?;
        staging.add(start, measure);
        assert_eq!(ticket.artifact, expected);
        let start = Instant::now();
        let live = target.promote(ticket.id, plan.id(), &Worker::Local, None)?;
        promote.add(start, measure);
        assert_eq!(live, ticket);
        drop(target);
        let start = Instant::now();
        let reopened = Target::open(dir.path())?;
        let retried = reopened.promote(ticket.id, plan.id(), &Worker::Local, None)?;
        retry.add(start, measure);
        assert_eq!(retried, ticket);
        assert_eq!(reopened.current()?, Some(ticket.clone()));
        assert_eq!(reopened.read(ticket.id)?, bytes.as_bytes());
        dir.close()?;
    }
    freeze.report("Freeze plan")?;
    local.report("Local check")?;
    if remote.is_some() {
        ssh.report("SSH check")?;
    }
    staging.report("Stage")?;
    promote.report("Promote")?;
    retry.report("Reopen + retry")
}
