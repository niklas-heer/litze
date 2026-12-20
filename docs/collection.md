# Remove obsolete drafts

Alice has saved two versions of an HTTP client change. Bob still needs
the first version, with `timeout_secs = 3`, to measure how often a slow
upstream response gets cut off. A **hold**
keeps that exact revision in the local store until the workspace releases
it. Bob can close his workspace or work offline without losing the hold.

**Collection deletes data.** Name only revision IDs you are ready to
discard. Use the preview first. Litze cannot discover references in issue
trackers, scripts, other stores or old workspaces that never registered a
hold. Keep a backup of anything you might need again.

## Try it with two workspaces

Start with the [two mounts](mount.md#try-two-mounts) example. After
unmounting both directories, run these commands from the example's
temporary directory. Repeating the same checkpoint returns the same ID.

```sh
old=$(litze-mount checkpoint alice cache store alice-draft)
litze-mount hold bob cache store "$old"
litze-mount held bob cache store
litze-mount unhold alice cache store "$old"
litze-mount gc store "$old"
```

The checkpoint automatically placed a hold for Alice. Bob added his own.
His hold keeps the draft in `protected` even after Alice releases hers.
A hold doesn't change Bob's files. Both workspaces must use the same
base tree as the draft. Close the workspace before changing its holds
through the CLI. You can run collection while Bob has his directory mounted.

When Bob finishes the review, release his hold. Run the preview again.

```sh
litze-mount unhold bob cache store "$old"
litze-mount gc store "$old"
```

The JSON report lists the requested IDs once each, in sorted order.

| Field | Meaning |
| --- | --- |
| `eligible` | Revisions Litze can remove, or did remove if `applied` is true |
| `protected` | Revisions a workspace, saved conflict decision or release still needs |
| `absent` | IDs the store doesn't have, including drafts already collected |
| `bytes` | Sum of the eligible record lengths. Other hard links may keep disk blocks allocated. |

If the preview matches what you intend to discard, run the following
command. **Every ID on the command line can be removed if its last hold
has gone away.** Litze checks the store again under the lock. The preview
doesn't reserve anything.

```sh
litze-mount gc store --apply "$old"
litze-mount gc store "$old"
```

The second command should list the ID in `absent`. Alice's private edits
stay in her workspace. Another checkpoint of those same edits under the
same name can recreate the revision.

## What stays in the store

- Every snapshot, decision, release and revision outside the request stays.
  Saving a decision protects **both** sides, including the rejected draft.
- Each checkpoint holds its own revision until you explicitly release it.
  A newer checkpoint under the same name leaves earlier holds intact.
  List and release unwanted holds before discarding a workspace.
- Holds apply to one store. [Synchronization](sync.md) copies revision
  records and leaves holds local. A peer can send a removed draft back.
- Keep workspace state private. Copying that directory also copies its
  identity. Start a fresh workspace with `pin` for an independent owner.
  When backing up the store, preserve hard links, including hidden files.

## Concurrent access and recovery

Upgrade all local clients before collecting. Use a dedicated, trusted
local directory with hard links, directory locking and directory sync.
Old clients do not take the lock. For existing checkpoints, register
each hold with `hold` before including those IDs in a collection request.

Each open `Disk` holds a shared lock on the directory. Close store
handles and finish synchronization first. Collection needs an exclusive
lock. If the store is busy, retry later. Workspace state and the clean
file cache use separate directories.

The collector checks canonical record bytes, dependencies and hold
links before removing anything. A record with extra whitespace may
still read locally but stops collection. Before deleting drafts, Litze
syncs the directory. That ensures a released hold cannot reappear after
its revision disappears. If Litze removes any drafts, it syncs again
before reporting success. An empty retry still confirms earlier removals
with the first sync.
A crash or I/O error can leave part of the requested work done.
Fix any reported damage and retry the same IDs.
The next run will check all remaining references again.

See the [retention decision](../decisions/2026-12-20_213409213_protect-held-revisions-during-collection.md)
for the tradeoffs.

## Use the Rust API

`Workspace::save_checkpoint` saves and holds the revision in one store
session. If it fails after writing the revision, repeat it to confirm
the hold. The older `Workspace::checkpoint` builds an in-memory change.
Calling `Store::put_revision` directly saves a change without adding a hold.

Call `Workspace::hold`, `Workspace::held` and `Workspace::unhold` to manage
saved drafts. Pass a short-lived `Store<Disk>` for each operation. Drop
the store before calling `litze_store::collect(path, &ids, false)` to
preview or `litze_store::collect(path, &ids, true)` to apply.

## Repeat the checks

Run `cargo test --locked -p litze-store` for lock contention, corrupt
holds, crash recovery and the seeded model. The [model](../crates/litze-store/tests/gc/model.rs)
tracks drafts and references independently. It compares previews and
collections against its own list of survivors. To trace a single sequence,
run the following command and substitute its seed.

```sh
LITZE_GC_SEED=7 LITZE_GC_TRACE=1 cargo test --locked -p litze-store --test gc seeded -- --nocapture
```

The [crash tests](../crates/litze-store/src/gc/tests.rs) stop a child
process after the first directory sync and after each of two removals.
The parent reopens the store, retries, and checks every surviving file.
These are process exits on a running machine. They cannot establish
what happens during a power failure.

Run `cargo test --locked -p litze-mount --test hold` for the workspace
commands. On Linux, `mise run mount-test` also covers a reviewer who
stays mounted while another process collects drafts.

## Measurements

Run `mise run gc-cost` to time the [Rust collector](../crates/litze-store/examples/gc_cost.rs).
Each sample creates a new store with one snapshot of 256 files of 1 KiB
each and 35 revisions. Two workspaces hold three distinct drafts. A
decision protects two more, and one release protects another. The
request includes 25 obsolete drafts, all six protected drafts, two
missing IDs and two duplicates. It leaves out four unrelated drafts.

The timer covers opening and locking the store, validation, classification
and, for both apply calls, directory sync. The first apply removes 25
records. The retry checks the ten surviving revisions and removes none.
The timer excludes setup, checkpointing, hold changes and verification.
The preview warms the cache for the first apply. A rebuild and reads of
the survivors precede the retry.

Even for one ID, collection holds the exclusive lock while it checks
every record and reconstructs every release. Larger histories can keep
other readers and writers from opening the store for longer.

We built the release binary from `fc44df8` with Rust 1.100.1 and ran
it three times on 20 December 2026. The machine ran Linux 7.3.6 and
Btrfs on an AMD Ryzen 7 PRO 7840U. Each run used three warmups and
30 measured samples with a warm OS page cache.
The scheduler chose the CPU. Each cell shows the range across runs in
milliseconds of wall time. The median and p95 use observations 15 and
29 in sorted order.

| Operation | Median | p95 | Slowest |
| --- | ---: | ---: | ---: |
| Preview | 1.732–2.017 | 2.252–2.621 | 2.426–3.101 |
| Apply | 2.890–3.486 | 3.519–7.856 | 3.714–8.478 |
| Retry | 1.244–1.299 | 1.381–1.795 | 1.589–1.996 |

The 25 removed records totaled 37,320 bytes by file length. The store went from
42 directory entries to 17, counting hard links separately. These
timings cover one small local store. They tell us little about cold
reads or long histories and earn no [scale points](distributed-scorecard.md).
