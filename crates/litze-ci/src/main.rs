//! Command-line coordinator and stdio worker for Litze verification.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use litze::{BlobId, DecisionId, RevisionId, TreeId, compose_with};
use litze_ci::{Plan, PlanId, Recipe, Target, Worker, run, serve};
use litze_store::{Disk, Store};
use serde::{Deserialize, Serialize};
use serde_json::json;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "Verify a candidate once and promote the tested bytes.

  litze-ci plan STORE JOB          Show the plan and candidate IDs
  litze-ci run STORE JOB WORKER    Run on local or ssh:ALIAS
  litze-ci stage STORE JOB POLICY  Run on the approved worker and save a ticket
  litze-ci promote POLICY TICKET   Activate that ticket without rebuilding
  litze-ci current TARGET          Print the active ticket or null
  litze-ci cat TARGET              Write the active artifact to stdout

JOB selects a base, revisions, decisions and recipe. POLICY is a separate
operator file naming a plan, worker, target and previous ticket (or empty).
Only use trusted recipes, workers and private target directories.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    base: TreeId,
    #[serde(default)]
    revisions: Vec<RevisionId>,
    #[serde(default)]
    decisions: Vec<DecisionId>,
    recipe: Recipe,
}

fn plan(store: &str, job: &str) -> Result<Plan> {
    let job: Job = serde_json::from_slice(&fs::read(job)?)?;
    let store = Store::new(Disk::open(store)?);
    let base = store.snapshot(job.base)?;
    if job.revisions.is_empty() && job.decisions.is_empty() {
        return Ok(Plan::from_snapshot(&base, job.recipe)?);
    }
    let changes = job
        .revisions
        .into_iter()
        .map(|id| store.revision(id))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let choices = job
        .decisions
        .into_iter()
        .map(|id| store.decision(id))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let candidate = compose_with(&base, &changes, &choices)?;
    Ok(Plan::new(&candidate, job.recipe)?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    plan: PlanId,
    worker: Worker,
    target: PathBuf,
    previous: String,
}

impl Policy {
    fn load(path: &str) -> Result<Self> {
        let path = Path::new(path);
        let mut policy: Self = serde_json::from_slice(&fs::read(path)?)?;
        if policy.target.as_os_str().is_empty() {
            return Err("target must name a private directory".into());
        }
        let parent = path.parent().ok_or("missing policy directory")?;
        policy.target = parent.join(policy.target).canonicalize()?;
        policy.previous()?;
        Ok(policy)
    }

    fn previous(&self) -> Result<Option<BlobId>> {
        match self.previous.as_str() {
            "empty" => Ok(None),
            id => Ok(Some(id.parse()?)),
        }
    }
}

fn print(value: &impl Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn stage(store: &str, job: &str, path: &str) -> Result<()> {
    let policy = Policy::load(path)?;
    let root = fs::canonicalize(store)?;
    if policy.target.starts_with(&root) || root.starts_with(&policy.target) {
        return Err("keep the target and store separate".into());
    }
    let frozen = plan(store, job)?;
    if policy.plan != frozen.id() {
        return Err(format!("expected plan {}, got {}", policy.plan, frozen.id()).into());
    }
    let target = Target::open(&policy.target)?;
    let previous = policy.previous()?;
    if target.current()?.map(|t| t.id) != previous {
        return Err("active ticket differs from policy".into());
    }
    let verified = run(&frozen, &policy.worker)?;
    let ticket = target.stage_on(&verified, policy.plan, &policy.worker, previous)?;
    print(&ticket)
}

fn cli(args: &[String]) -> Result<()> {
    match args {
        [cmd] if cmd == "worker" => Ok(serve(io::stdin().lock(), io::stdout().lock())?),
        [cmd] if cmd == "--help" || cmd == "-h" => {
            println!("{HELP}");
            Ok(())
        }
        [cmd, store, job] if cmd == "plan" => {
            let p = plan(store, job)?;
            print(
                &json!({"plan":p.id(),"candidate":p.candidate(),"tree":p.tree(),"recipe":p.recipe()}),
            )
        }
        [cmd, store, job, endpoint] if cmd == "run" => {
            let p = plan(store, job)?;
            let verified = run(&p, &endpoint.parse()?)?;
            print(
                &json!({"plan":verified.plan(),"worker":verified.worker(),"artifact":verified.artifact(),"bytes":verified.bytes().len()}),
            )
        }
        [cmd, store, job, policy] if cmd == "stage" => stage(store, job, policy),
        [cmd, path, ticket] if cmd == "promote" => {
            let policy = Policy::load(path)?;
            let target = Target::open(&policy.target)?;
            print(&target.promote(
                ticket.parse()?,
                policy.plan,
                &policy.worker,
                policy.previous()?,
            )?)
        }
        [cmd, dir] if cmd == "current" => print(&Target::open(Path::new(dir))?.current()?),
        [cmd, dir] if cmd == "cat" => {
            let target = Target::open(Path::new(dir))?;
            let active = target.current()?.ok_or("no active artifact")?;
            let mut out = io::stdout().lock();
            out.write_all(&target.read(active.id)?)?;
            out.flush()?;
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = cli(&env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!("litze-ci: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
