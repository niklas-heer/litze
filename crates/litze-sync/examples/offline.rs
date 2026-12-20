//! Two offline drafts, one review and a checked release on three stores.

mod support;

use litze::{Check, ComposeError, Snapshot, View, compose, compose_with};
use support::{Directory, Result, exchange};

fn main() -> Result<()> {
    let root = std::env::temp_dir();
    let delivery = Directory::new(&root)?;
    let tracing = Directory::new(&root)?;
    let reviewer = Directory::new(&root)?;
    let base = Snapshot::new([("shipping/key", "legacy_id")]);
    let tree = reviewer.open()?.put_snapshot(&base)?;
    for writer in [&delivery, &tracing] {
        exchange(writer, &reviewer)?;
    }
    let edit = |dir: &Directory, name, key: &str| -> Result<_> {
        let mut store = dir.open()?;
        let mut work = store.snapshot(tree)?.fork(name);
        work.write("shipping/key", key);
        Ok(store.put_revision(&work.change())?)
    };
    let a = edit(&delivery, "Delivery", "order_id")?;
    let b = edit(&tracing, "Tracing", "request_id")?;
    println!("Offline, Delivery chose order_id and Tracing chose request_id.");
    exchange(&tracing, &reviewer)?;
    exchange(&delivery, &reviewer)?;

    let mut store = reviewer.open()?;
    let drafts = [store.revision(a)?, store.revision(b)?];
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &drafts) else {
        return Err("expected a conflict between both drafts".into());
    };
    let choice = conflicts
        .first()
        .ok_or("missing conflict")?
        .choose("Delivery")?;
    let decision = store.put_decision(&choice)?;
    let candidate = compose_with(&base, &drafts, &[choice])?;
    let check = Check::new("stable shipment key", |view| {
        if view.read_str("shipping/key") == Some("order_id") {
            Ok(())
        } else {
            Err("a retry can have a different request ID".into())
        }
    });
    let release = store.publish(&candidate.check(&[&check]), tree, &[a, b], &[decision])?;
    println!("The reviewer saw both drafts, chose Delivery and checked the shipment key.");
    for writer in [&delivery, &tracing] {
        exchange(writer, &reviewer)?;
        let mut peer = writer.open()?;
        let (receipt, files) = peer.restore(candidate.id())?;
        if receipt != release
            || files.read_str("shipping/key") != Some("order_id")
            || peer.inventory()? != store.inventory()?
        {
            return Err("the stores disagree".into());
        }
    }
    println!(
        "All three stores have both drafts and release {}.",
        release.candidate.short()
    );
    let (retry, _, wire) = exchange(&delivery, &reviewer)?;
    if retry != litze_sync::Stats::default() {
        return Err("reconnecting transferred duplicate records".into());
    }
    println!("Reconnected. No records needed. The protocol exchanged {wire} bytes.");
    Ok(())
}
