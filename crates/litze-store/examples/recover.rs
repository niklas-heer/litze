//! Two timeout drafts, a lost publication reply and an exact retry after reopening.

mod support;

use litze::{Check, ComposeError, Snapshot, View, compose, compose_with};
use support::ExampleDir;

const PATH: &str = "config/http.toml";
const BASE: &str = "attempts = 3\ndeadline_secs = 6\ntimeout_secs = 5\n";

/// Reads `key = number` from the client config.
fn setting(config: &str, key: &str) -> Option<u64> {
    config.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| value.trim().parse().ok())?
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = ExampleDir::create(&std::env::temp_dir())?;
    let mut store = dir.open()?;
    let base = Snapshot::new([(PATH, BASE)]);
    let tree = store.put_snapshot(&base)?;
    let mut short = base.fork("timeout-2s");
    short.write(PATH, BASE.replace("timeout_secs = 5", "timeout_secs = 2"));
    let mut long = base.fork("timeout-3s");
    long.write(PATH, BASE.replace("timeout_secs = 5", "timeout_secs = 3"));
    let drafts = [short.change(), long.change()];
    let revisions = [
        store.put_revision(&drafts[0])?,
        store.put_revision(&drafts[1])?,
    ];
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &drafts) else {
        return Err("expected two different timeouts".into());
    };
    let choice = conflicts
        .first()
        .ok_or("missing conflict")?
        .choose("timeout-2s")?;
    let decisions = [store.put_decision(&choice)?];
    let candidate = compose_with(&base, &drafts, &[choice])?;
    let check = Check::new("all attempts fit the deadline", |view| {
        let config = view.read_str(PATH).unwrap_or_default();
        let value = |key| setting(config, key).ok_or(format!("missing {key}"));
        let (attempts, timeout, deadline) = (
            value("attempts")?,
            value("timeout_secs")?,
            value("deadline_secs")?,
        );
        if attempts * timeout <= deadline {
            Ok(())
        } else {
            Err(format!(
                "{attempts} attempts of {timeout} s need {} s, over the {deadline} s deadline",
                attempts * timeout
            ))
        }
    });
    let checked = candidate.check(&[&check]);
    println!("Chose timeout-2s. 3 attempts of 2 s fit the 6 s deadline.");
    store.publish(&checked, tree, &revisions, &decisions)?;
    drop(store); // Discard the reply. The caller still has the original request.
    println!("Lost the reply. Reopening the store and retrying.");

    let mut reopened = dir.open()?;
    let receipt = reopened.publish(&checked, tree, &revisions, &decisions)?;
    let index = reopened.rebuild()?;
    if index.releases != [candidate.id()] || index.revisions.len() != 2 {
        return Err("unexpected release or revision count".into());
    }
    let (recovered, files) = reopened.restore(candidate.id())?;
    if setting(files.read_str(PATH).unwrap_or_default(), "timeout_secs") != Some(2) {
        return Err("restored the wrong timeout".into());
    }
    if recovered != receipt || recovered.evidence != checked.evidence_id() {
        return Err("the recorded evidence changed".into());
    }
    let restored = reopened.snapshot(tree)?;
    for id in revisions {
        let draft = reopened.revision(id)?;
        let view = compose(&restored, std::slice::from_ref(&draft))?;
        let timeout = setting(view.read_str(PATH).unwrap_or_default(), "timeout_secs");
        println!(
            "{} still proposes timeout_secs = {}",
            draft.name(),
            timeout.ok_or("missing timeout")?
        );
    }
    println!(
        "One release, two drafts. Evidence {} matches the checked candidate.",
        recovered.evidence.short()
    );
    Ok(())
}
