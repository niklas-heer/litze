//! Two offline timeout drafts, one review and a checked release on three stores.

mod support;

use litze::{Check, ComposeError, Snapshot, View, compose, compose_with};
use support::{Directory, Result, exchange};

const PATH: &str = "config/http.toml";
const BASE: &str = "attempts = 3\ndeadline_secs = 6\ntimeout_secs = 5\n";

/// Reads `key = number` from the client config.
fn setting(config: &str, key: &str) -> Option<u64> {
    config.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| value.trim().parse().ok())?
    })
}

fn main() -> Result<()> {
    let root = std::env::temp_dir();
    let short = Directory::new(&root)?;
    let long = Directory::new(&root)?;
    let reviewer = Directory::new(&root)?;
    let base = Snapshot::new([(PATH, BASE)]);
    let tree = reviewer.open()?.put_snapshot(&base)?;
    for writer in [&short, &long] {
        exchange(writer, &reviewer)?;
    }
    let edit = |dir: &Directory, name, timeout: &str| -> Result<_> {
        let mut store = dir.open()?;
        let mut work = store.snapshot(tree)?.fork(name);
        work.write(PATH, BASE.replace("timeout_secs = 5", timeout));
        Ok(store.put_revision(&work.change())?)
    };
    let a = edit(&short, "timeout-2s", "timeout_secs = 2")?;
    let b = edit(&long, "timeout-3s", "timeout_secs = 3")?;
    println!("Offline, one agent set timeout_secs = 2 and the other timeout_secs = 3.");
    exchange(&long, &reviewer)?;
    exchange(&short, &reviewer)?;

    let mut store = reviewer.open()?;
    let drafts = [store.revision(a)?, store.revision(b)?];
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &drafts) else {
        return Err("expected a conflict between both drafts".into());
    };
    let choice = conflicts
        .first()
        .ok_or("missing conflict")?
        .choose("timeout-2s")?;
    let decision = store.put_decision(&choice)?;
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
    let release = store.publish(&candidate.check(&[&check]), tree, &[a, b], &[decision])?;
    println!(
        "The reviewer saw both drafts, chose timeout-2s and checked that 3 attempts fit the 6 s deadline."
    );
    for writer in [&short, &long] {
        exchange(writer, &reviewer)?;
        let mut peer = writer.open()?;
        let (receipt, files) = peer.restore(candidate.id())?;
        if receipt != release
            || setting(files.read_str(PATH).unwrap_or_default(), "timeout_secs") != Some(2)
            || peer.inventory()? != store.inventory()?
        {
            return Err("the stores disagree".into());
        }
    }
    println!(
        "All three stores have both drafts and release {}.",
        release.candidate.short()
    );
    let (retry, _, wire) = exchange(&short, &reviewer)?;
    if retry != litze_sync::Stats::default() {
        return Err("reconnecting transferred duplicate records".into());
    }
    println!("Reconnected. No records needed. The protocol exchanged {wire} bytes.");
    Ok(())
}
