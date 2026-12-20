//! Delivery tests against real target directories, including crashes of a
//! real child process at each durable boundary.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};

use litze::BlobId;

use super::{ARTIFACTS, CURRENT, STAGE, TICKETS, Target, Ticket, ticket_name};
use crate::{Plan, Recipe, Verified, Worker};

/// Names the boundary at which a crash child exits.
pub(super) const CRASH_ENV: &str = "LITZE_CI_DELIVERY_CRASH";
const DIR_ENV: &str = "LITZE_CI_DELIVERY_DIR";
const STEP_ENV: &str = "LITZE_CI_DELIVERY_STEP";
const CHILD: &str = "delivery::tests::crash_child";

fn plan(content: &str) -> Plan {
    let base = litze::Snapshot::new([("app.txt", "old ok")]);
    let mut work = base.fork("release");
    work.write("app.txt", content);
    let candidate = litze::compose(&base, &[work.change()]).unwrap();
    Plan::new(
        &candidate,
        Recipe::File {
            path: "app.txt".to_string(),
            contains: vec!["ok".to_string()],
            excludes: Vec::new(),
        },
    )
    .unwrap()
}

fn verified(content: &str) -> Verified {
    crate::run(&plan(content), &Worker::Local).unwrap()
}

fn target() -> (tempfile::TempDir, Target) {
    let dir = tempfile::tempdir().unwrap();
    let target = Target::open(dir.path()).unwrap();
    (dir, target)
}

fn deliver(target: &Target, verified: &Verified) -> io::Result<Ticket> {
    let ticket = target.stage(verified, verified.plan(), &Worker::Local)?;
    target.promote(ticket.id, ticket.plan, &Worker::Local, ticket.previous)
}

fn ssh(alias: &str) -> Worker {
    format!("ssh:{alias}").parse().unwrap()
}

#[test]
fn delivers_exact_bytes_and_chains_tickets() -> io::Result<()> {
    let (_dir, target) = target();
    assert_eq!(target.current()?, None);

    let first = verified("v1 ok");
    let one = deliver(&target, &first)?;
    assert_eq!(one.previous, None);
    assert_eq!(one.artifact, BlobId::of(b"v1 ok"));
    assert_eq!(target.current()?, Some(one.clone()));
    assert_eq!(target.read(one.id)?, b"v1 ok");

    let second = verified("v2 ok");
    let two = deliver(&target, &second)?;
    assert_eq!(two.previous, Some(one.id));
    assert_eq!(target.current()?, Some(two.clone()));
    assert_eq!(target.read(two.id)?, b"v2 ok");
    assert_eq!(target.read(one.id)?, b"v1 ok");
    Ok(())
}

#[test]
fn ticket_id_binds_every_field() {
    let plan = plan("v1 ok").id();
    let other_plan = self::plan("v2 ok").id();
    let artifact = BlobId::of(b"a");
    let base = Ticket::new(plan, Worker::Local, artifact, None);
    let variants = [
        Ticket::new(other_plan, Worker::Local, artifact, None),
        Ticket::new(plan, ssh("ci"), artifact, None),
        Ticket::new(plan, Worker::Local, BlobId::of(b"b"), None),
        Ticket::new(plan, Worker::Local, artifact, Some(BlobId::of(b"p"))),
    ];
    for variant in variants {
        assert_ne!(variant.id, base.id);
    }
    assert_eq!(Ticket::new(plan, Worker::Local, artifact, None), base);
}

#[test]
fn stage_rejects_wrong_plan_and_untrusted_worker() -> io::Result<()> {
    let (_dir, target) = target();
    let result = verified("v1 ok");
    let other = plan("v2 ok").id();

    let err = target.stage(&result, other, &Worker::Local).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let err = target
        .stage(&result, result.plan(), &ssh("builder"))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    assert!(fs::read_dir(target.path().join(TICKETS))?.next().is_none());
    assert!(
        fs::read_dir(target.path().join(ARTIFACTS))?
            .next()
            .is_none()
    );
    Ok(())
}

#[test]
fn promote_rechecks_plan_worker_and_previous_even_on_retry() -> io::Result<()> {
    let (_dir, target) = target();
    let result = verified("v1 ok");
    let ticket = deliver(&target, &result)?;
    let other = plan("v2 ok").id();

    let err = target
        .promote(ticket.id, other, &Worker::Local, None)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let err = target
        .promote(ticket.id, ticket.plan, &ssh("builder"), None)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    let err = target
        .promote(ticket.id, ticket.plan, &Worker::Local, Some(ticket.id))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);

    // The exact retry of the active ticket is idempotent.
    assert_eq!(
        target.promote(ticket.id, ticket.plan, &Worker::Local, None)?,
        ticket
    );
    Ok(())
}

#[test]
fn unknown_ticket_is_not_found() {
    let (_dir, target) = target();
    let missing = BlobId::of(b"nothing");
    let plan = plan("v1 ok").id();
    assert_eq!(
        target
            .promote(missing, plan, &Worker::Local, None)
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        target.read(missing).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[test]
fn stage_retry_returns_the_same_ticket() -> io::Result<()> {
    let (_dir, target) = target();
    let result = verified("v1 ok");
    let first = target.stage(&result, result.plan(), &Worker::Local)?;
    let again = target.stage(&result, result.plan(), &Worker::Local)?;
    assert_eq!(first, again);
    Ok(())
}

#[test]
fn replay_after_activation_is_stale() -> io::Result<()> {
    let (_dir, target) = target();
    let one = deliver(&target, &verified("v1 ok"))?;
    let two = deliver(&target, &verified("v2 ok"))?;

    // Replaying the first ticket would roll back the target.
    let err = target
        .promote(one.id, one.plan, &Worker::Local, one.previous)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(target.current()?, Some(two));
    Ok(())
}

#[test]
fn competing_stages_on_the_same_base_let_only_one_win() -> io::Result<()> {
    let (_dir, target) = target();
    let a = target.stage(&verified("a ok"), plan("a ok").id(), &Worker::Local)?;
    let b = target.stage(&verified("b ok"), plan("b ok").id(), &Worker::Local)?;
    assert_eq!(a.previous, None);
    assert_eq!(b.previous, None);

    target.promote(a.id, a.plan, &Worker::Local, None)?;
    let err = target
        .promote(b.id, b.plan, &Worker::Local, None)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);

    // Restaging on the live target succeeds.
    let b2 = target.stage(&verified("b ok"), b.plan, &Worker::Local)?;
    assert_eq!(b2.previous, Some(a.id));
    target.promote(b2.id, b2.plan, &Worker::Local, b2.previous)?;
    assert_eq!(target.current()?.map(|t| t.id), Some(b2.id));
    Ok(())
}

#[test]
fn concurrent_promotions_serialize_with_one_winner() -> io::Result<()> {
    const WRITERS: usize = 8;
    let dir = tempfile::tempdir()?;
    let shared = Arc::new(Target::open(dir.path())?);
    let mut tickets = Vec::new();
    for index in 0..WRITERS {
        let content = format!("writer {index} ok");
        tickets.push(shared.stage(&verified(&content), plan(&content).id(), &Worker::Local)?);
    }
    let barrier = Arc::new(Barrier::new(WRITERS));
    let handles: Vec<_> = tickets
        .into_iter()
        .enumerate()
        .map(|(index, ticket)| {
            let barrier = Arc::clone(&barrier);
            // Half the writers share one handle, half open their own.
            let target = if index % 2 == 0 {
                Arc::clone(&shared)
            } else {
                Arc::new(Target::open(dir.path()).unwrap())
            };
            std::thread::spawn(move || {
                barrier.wait();
                target.promote(ticket.id, ticket.plan, &Worker::Local, None)
            })
        })
        .collect();
    let mut winners = Vec::new();
    for handle in handles {
        match handle.join().unwrap() {
            Ok(ticket) => winners.push(ticket),
            Err(err) => assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{err}"),
        }
    }
    assert_eq!(winners.len(), 1);
    assert_eq!(shared.current()?, winners.pop());
    Ok(())
}

#[test]
fn concurrent_stages_and_promotions_form_one_chain() -> io::Result<()> {
    const WRITERS: usize = 6;
    let dir = tempfile::tempdir()?;
    let barrier = Arc::new(Barrier::new(WRITERS));
    let handles: Vec<_> = (0..WRITERS)
        .map(|index| {
            let path = dir.path().to_path_buf();
            let barrier = Arc::clone(&barrier);
            let result = verified(&format!("chain {index} ok"));
            std::thread::spawn(move || -> io::Result<Ticket> {
                let target = Target::open(&path)?;
                barrier.wait();
                // Retry until this writer's result is active.
                loop {
                    match deliver(&target, &result) {
                        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                        other => return other,
                    }
                }
            })
        })
        .collect();
    let mut delivered = Vec::new();
    for handle in handles {
        delivered.push(handle.join().unwrap()?);
    }
    let target = Target::open(dir.path())?;
    // Walk back from the active ticket: every delivery appears exactly once.
    let mut chain = Vec::new();
    let mut cursor = target.current()?.map(|t| t.id);
    while let Some(id) = cursor {
        let ticket = target.load_ticket(id)?;
        cursor = ticket.previous;
        chain.push(ticket);
    }
    assert_eq!(chain.len(), WRITERS);
    for ticket in delivered {
        assert!(chain.contains(&ticket));
    }
    Ok(())
}

#[test]
fn corruption_is_refused() -> io::Result<()> {
    let (_dir, target) = target();
    let ticket = deliver(&target, &verified("v1 ok"))?;
    let artifact = target
        .path()
        .join(ARTIFACTS)
        .join(ticket.artifact.to_string());
    let stored = target.path().join(TICKETS).join(ticket_name(ticket.id));

    // Tampered artifact bytes.
    let original = fs::read(&artifact)?;
    fs::write(&artifact, b"v1 evil")?;
    assert_eq!(
        target.read(ticket.id).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(target.current().unwrap_err().kind(), ErrorKind::InvalidData);
    let err = target
        .stage(&verified("v2 ok"), plan("v2 ok").id(), &Worker::Local)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    fs::write(&artifact, &original)?;

    // A ticket edited to trust another worker no longer matches its id.
    let json = fs::read_to_string(&stored)?;
    fs::write(&stored, json.replace("\"local\"", "\"ssh:evil\""))?;
    assert_eq!(
        target.read(ticket.id).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    // A non-canonical but equivalent encoding is refused too.
    fs::write(&stored, format!("{json} "))?;
    assert_eq!(
        target.read(ticket.id).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    fs::write(&stored, &json)?;

    // A pointer to a ticket that is not stored.
    fs::write(
        target.path().join(CURRENT),
        format!("{}\n", BlobId::of(b"x")),
    )?;
    assert_eq!(target.current().unwrap_err().kind(), ErrorKind::InvalidData);
    fs::write(target.path().join(CURRENT), "garbage\n")?;
    assert_eq!(target.current().unwrap_err().kind(), ErrorKind::InvalidData);
    fs::write(target.path().join(CURRENT), format!("{}\n", ticket.id))?;
    assert_eq!(target.current()?, Some(ticket.clone()));

    // A symbolic link is never followed.
    fs::remove_file(&artifact)?;
    std::os::unix::fs::symlink("/etc/hostname", &artifact)?;
    assert_eq!(
        target.read(ticket.id).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    Ok(())
}

#[test]
fn open_refuses_shared_or_missing_directories() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777))?;
    assert_eq!(
        Target::open(dir.path()).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        Target::open(&dir.path().join("missing"))
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    let file = dir.path().join("file");
    fs::write(&file, b"")?;
    assert!(Target::open(&file).is_err());
    Ok(())
}

#[test]
fn leftover_stage_is_invisible_and_removed() -> io::Result<()> {
    let (_dir, target) = target();
    fs::write(target.path().join(STAGE), b"partial")?;
    assert_eq!(target.current()?, None);
    let ticket = deliver(&target, &verified("v1 ok"))?;
    assert!(!target.path().join(STAGE).exists());
    assert_eq!(target.read(ticket.id)?, b"v1 ok");
    Ok(())
}

// Subprocess crash tests. The parent runs this test binary again, filtered
// to `crash_child`, which exits at one durable boundary.

/// Child half of the crash tests. Does nothing unless spawned by a parent.
#[test]
fn crash_child() -> io::Result<()> {
    let (Some(dir), Some(step)) = (std::env::var_os(DIR_ENV), std::env::var(STEP_ENV).ok()) else {
        return Ok(());
    };
    let target = Target::open(Path::new(&dir))?;
    let result = verified(&step);
    deliver(&target, &result)?;
    // The boundary exits before this point.
    Err(io::Error::other("crash boundary was not reached"))
}

fn crash_at(dir: &Path, point: &str, content: &str) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", CHILD, "--test-threads=1", "--quiet"])
        .env(CRASH_ENV, point)
        .env(DIR_ENV, dir)
        .env(STEP_ENV, content)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(87), "child missed boundary {point}");
}

#[test]
fn interrupted_target_initialization_can_resume() -> io::Result<()> {
    for point in ["lock-durable", "artifacts-created"] {
        let dir = tempfile::tempdir()?;
        crash_at(dir.path(), point, "v1 ok");
        assert!(dir.path().join(super::LOCK).is_file());
        assert_eq!(
            dir.path().join(ARTIFACTS).exists(),
            point == "artifacts-created"
        );
        let target = Target::open(dir.path())?;
        assert_eq!(target.current()?, None);
        let ticket = deliver(&target, &verified("v1 ok"))?;
        assert_eq!(target.read(ticket.id)?, b"v1 ok");
    }
    Ok(())
}

/// Crash a delivery of `v2 ok` on top of an active `v1 ok` at `point`,
/// check what is visible, then retry the way a client that lost its reply
/// does: stage again when staging may not have finished, otherwise promote
/// the ticket it computed.
fn crash_and_recover(point: &str, staged: bool, activated: bool) -> io::Result<()> {
    let (dir, target) = target();
    let one = deliver(&target, &verified("v1 ok"))?;
    crash_at(dir.path(), point, "v2 ok");

    let result = verified("v2 ok");
    let expected = Ticket::new(
        result.plan(),
        Worker::Local,
        result.artifact(),
        Some(one.id),
    );

    // The crashed writer's lock is gone, and no partial state is visible.
    let reopened = Target::open(dir.path())?;
    let visible = reopened.current()?.unwrap();
    let want = if activated { &expected } else { &one };
    assert_eq!(&visible, want, "at {point}");
    if staged {
        assert_eq!(reopened.read(expected.id)?, b"v2 ok", "at {point}");
    }

    let ticket = if activated {
        expected.clone()
    } else {
        reopened.stage(&result, result.plan(), &Worker::Local)?
    };
    assert_eq!(ticket, expected, "at {point}");
    let promoted = reopened.promote(ticket.id, ticket.plan, &Worker::Local, ticket.previous)?;
    assert_eq!(promoted, expected, "at {point}");
    assert_eq!(reopened.current()?, Some(expected.clone()));
    assert_eq!(reopened.read(expected.id)?, b"v2 ok");
    assert!(!dir.path().join(STAGE).exists(), "at {point}");
    Ok(())
}

#[test]
fn crash_while_staging_keeps_the_old_ticket() -> io::Result<()> {
    for point in [
        "artifact-synced",
        "artifact-renamed",
        "artifact-durable",
        "ticket-synced",
    ] {
        crash_and_recover(point, false, false)?;
    }
    Ok(())
}

#[test]
fn crash_after_staging_keeps_the_old_ticket() -> io::Result<()> {
    for point in ["ticket-renamed", "ticket-durable", "pointer-synced"] {
        crash_and_recover(point, true, false)?;
    }
    Ok(())
}

#[test]
fn crash_after_activation_keeps_the_new_ticket() -> io::Result<()> {
    for point in ["pointer-renamed", "pointer-durable", "promoted"] {
        crash_and_recover(point, true, true)?;
    }
    Ok(())
}

#[test]
fn opening_a_foreign_directory_does_not_change_it() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join(STAGE), b"unrelated")?;
    assert_eq!(
        Target::open(dir.path()).unwrap_err().kind(),
        ErrorKind::DirectoryNotEmpty
    );
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    assert_eq!(fs::read(dir.path().join(STAGE))?, b"unrelated");
    Ok(())
}

#[test]
fn changed_predecessor_cannot_leave_a_new_ticket() -> io::Result<()> {
    let (_dir, target) = target();
    let live = deliver(&target, &verified("v1 ok"))?;
    let result = verified("v2 ok");
    let err = target
        .stage_on(&result, result.plan(), &Worker::Local, None)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    for name in [TICKETS, ARTIFACTS] {
        assert_eq!(fs::read_dir(target.path().join(name))?.count(), 1);
    }
    assert_eq!(target.current()?, Some(live));
    Ok(())
}
