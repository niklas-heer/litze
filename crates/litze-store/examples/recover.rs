//! Two drafts, a lost publication reply and an exact retry after reopening.

mod support;

use litze::{Check, ComposeError, Snapshot, View, compose, compose_with};
use support::ExampleDir;

const PATH: &str = "shipping/key";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = ExampleDir::create(&std::env::temp_dir())?;
    let mut store = dir.open()?;
    let base = Snapshot::new([(PATH, "legacy_id")]);
    let tree = store.put_snapshot(&base)?;
    let mut tracing = base.fork("Tracing");
    tracing.write(PATH, "request_id");
    let mut delivery = base.fork("Delivery");
    delivery.write(PATH, "order_id");
    let drafts = [tracing.change(), delivery.change()];
    let revisions = [
        store.put_revision(&drafts[0])?,
        store.put_revision(&drafts[1])?,
    ];
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &drafts) else {
        return Err("expected two different shipment keys".into());
    };
    let choice = conflicts
        .first()
        .ok_or("missing conflict")?
        .choose("Delivery")?;
    let decisions = [store.put_decision(&choice)?];
    let candidate = compose_with(&base, &drafts, &[choice])?;
    let check = Check::new("use the order ID for shipments", |view| {
        if view.read_str(PATH) == Some("order_id") {
            Ok(())
        } else {
            Err("a retry can have a different request ID".into())
        }
    });
    let checked = candidate.check(&[&check]);
    println!("Chose Delivery. The shipment key check passed.");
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
    if files.read_str(PATH) != Some("order_id") {
        return Err("restored the wrong shipment key".into());
    }
    if recovered != receipt || recovered.evidence != checked.evidence_id() {
        return Err("the recorded evidence changed".into());
    }
    let restored = reopened.snapshot(tree)?;
    for id in revisions {
        let draft = reopened.revision(id)?;
        let view = compose(&restored, std::slice::from_ref(&draft))?;
        println!(
            "{} still proposes {}",
            draft.name(),
            view.read_str(PATH).ok_or("missing key")?
        );
    }
    println!(
        "One release, two drafts. Evidence {} matches the checked candidate.",
        recovered.evidence.short()
    );
    Ok(())
}
