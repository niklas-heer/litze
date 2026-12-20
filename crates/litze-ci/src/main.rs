//! Command-line coordinator and stdio worker for Litze verification.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use litze::{BlobId, DecisionId, RevisionId, TreeId, compose_with};
#[cfg(feature = "morrow")]
use litze_ci::policy::{self, Record, Selector};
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
  litze-ci version                 Show the version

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
    #[serde(default, deserialize_with = "present")]
    recipe: Option<Recipe>,
    #[cfg(feature = "morrow")]
    #[serde(default, deserialize_with = "present")]
    selector: Option<SelectorFile>,
}

// Reject explicit nulls. A misspelled or incomplete selector must never
// fall back to a fixed recipe.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[cfg(feature = "morrow")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectorFile {
    script: String,
    grants: std::collections::BTreeSet<String>,
    fuel: u64,
    memory: u64,
    checks: std::collections::BTreeMap<String, Recipe>,
}

#[cfg(feature = "morrow")]
impl SelectorFile {
    fn load(self, job: &Path) -> Result<Selector> {
        use std::os::unix::fs::OpenOptionsExt;
        if Path::new(&self.script).file_name().and_then(|n| n.to_str()) != Some(&self.script) {
            return Err("script must be a filename next to the job".into());
        }
        let path = job.with_file_name(self.script);
        let file = fs::File::options()
            .read(true)
            .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
            .open(&path)?;
        if !file.metadata()?.is_file() {
            return Err("script must be a regular file".into());
        }
        let mut source = Vec::new();
        file.take(16 * 1024 + 1).read_to_end(&mut source)?;
        if source.len() > 16 * 1024 {
            return Err("script exceeds 16 KiB".into());
        }
        Ok(Selector {
            source: String::from_utf8(source)?,
            grants: self.grants,
            fuel: self.fuel,
            memory: self.memory,
            checks: self.checks,
        })
    }
}

struct Frozen {
    plan: Plan,
    #[cfg(feature = "morrow")]
    selection: Option<Record>,
}

impl Frozen {
    fn report(&self) -> Result<()> {
        let p = &self.plan;
        let info =
            json!({"plan":p.id(),"candidate":p.candidate(),"tree":p.tree(),"recipe":p.recipe()});
        #[cfg(feature = "morrow")]
        if let Some(record) = &self.selection {
            let mut selected = info;
            selected
                .as_object_mut()
                .ok_or("invalid plan output")?
                .insert("selection".into(), serde_json::to_value(record)?);
            return print(&selected);
        }
        print(&info)
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &str, limit: u64) -> Result<T> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(format!("{path} exceeds {limit} bytes").into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn plan(store: &str, path: &str) -> Result<Frozen> {
    let job: Job = read_json(path, 64 * 1024 * 1024)?;
    let store = Store::new(Disk::open(store)?);
    let base = store.snapshot(job.base)?;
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
    let candidate = if changes.is_empty() && choices.is_empty() {
        None
    } else {
        Some(compose_with(&base, &changes, &choices)?)
    };
    #[cfg(feature = "morrow")]
    if let Some(script) = job.selector {
        if job.recipe.is_some() {
            return Err("choose either recipe or selector".into());
        }
        let selector = script.load(Path::new(path))?;
        let (plan, record) = match &candidate {
            None => policy::select_snapshot(&base, &selector)?,
            Some(c) => policy::select(c, &selector)?,
        };
        return Ok(Frozen {
            plan,
            selection: Some(record),
        });
    }
    let recipe = job.recipe.ok_or("missing verification recipe")?;
    let plan = match &candidate {
        None => Plan::from_snapshot(&base, recipe)?,
        Some(c) => Plan::new(c, recipe)?,
    };
    Ok(Frozen {
        plan,
        #[cfg(feature = "morrow")]
        selection: None,
    })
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
    let frozen = plan(store, job)?.plan;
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
        [cmd] if matches!(cmd.as_str(), "version" | "-V" | "--version") => {
            println!("litze-ci {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [cmd] if cmd == "worker" => Ok(serve(io::stdin().lock(), io::stdout().lock())?),
        [cmd] if cmd == "--help" || cmd == "-h" => {
            println!("{HELP}");
            #[cfg(feature = "morrow")]
            println!(
                "\nA job can use a Morrow selector instead of a fixed recipe.\n  litze-ci replay RECORD           Recheck a saved selection offline"
            );
            Ok(())
        }
        [cmd, store, job] if cmd == "plan" => plan(store, job)?.report(),
        #[cfg(feature = "morrow")]
        [cmd, path] if cmd == "replay" => {
            let record: Record = read_json(path, 8 * 1024 * 1024)?;
            policy::replay(&record)?;
            print(
                &json!({"replayed":record.id, "selected":record.selected, "fuel_used":record.fuel_used}),
            )
        }
        [cmd, store, job, endpoint] if cmd == "run" => {
            let p = plan(store, job)?.plan;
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
