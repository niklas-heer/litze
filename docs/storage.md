# Recover a local release

You chose one of two drafts. Litze saved the release and the process
stopped before you got a reply. **Send the same request again.** The
candidate ID identifies the release. Both drafts survive, including the
one you passed over.

Run `mise run recover` or use Cargo from the checkout.

```sh
cargo run --locked -p litze-store --example recover
```

The [example](../crates/litze-store/examples/recover.rs) creates a temporary
directory, discards the reply, reopens the store and checks the result.
It removes the directory when it finishes. To keep your own records,
create a dedicated directory and open it with `Store::new(Disk::open(path)?)`.
To copy these records to another trusted machine, see the [sync guide](sync.md).
The core `litze` library still does no I/O.

## What survives

Call the [store](../crates/litze-store/src/store.rs) in this order.

1. Save a snapshot with `put_snapshot`. This writes the paths, file
   identities and bytes of the base in one JSON file.
2. Save each draft with `put_revision`. Each revision records its edits
   and names its base. An edit in an open workspace lives in memory until
   you explicitly save a revision.
3. For each conflict you resolve, save the choice with `put_decision`.
   It names the participating revisions. Both sides stay readable.
4. Compose the inputs and run your checks. Pass the checked candidate,
   base ID, revision IDs and decision IDs to `publish`. Litze requires at
   least one check and all must pass. It reconstructs the candidate from
   disk and compares its ID with the one you checked.

Here a release is a local record of a checked combination. It contains the
input IDs, resulting tree ID, ordered check names and evidence ID. Changing
the evidence for an existing candidate returns `ReleaseConflict`. A changed
revision produces a different candidate, even if the resulting files match.

Use `release(candidate_id)` to read and validate one release. To resume
work after a restart, call `restore(candidate_id)` for the release and its
files. Save those files with `put_snapshot` to use them as a new base.
Litze reconstructs the result from the stored inputs on demand. It
verifies the tree and recorded evidence. It does not rerun
checks. The evidence cannot prove who ran them or which code they ran.
Anyone with write access to this directory must be trusted.

## What happens during a write

The [protocol](../crates/litze-store/src/backend.rs) syncs the directory
before writing a record that depends on other records. A previous writer
might have installed a name and stopped before syncing it.

The [disk driver](../crates/litze-store/src/disk.rs) writes a private
file, syncs its bytes, then creates a hard link under the final name.
Another writer cannot replace that name. Litze removes its private name
and syncs the directory before reporting success. If a writer finds the
name already installed, it compares the bytes and syncs the directory
before acknowledging a match.

An I/O error leaves the outcome uncertain. Retry with the same inputs
once the cause is resolved. A read may see a name before its writer
syncs the directory. Reading the release or rebuilding the index cannot
confirm that an interrupted write is durable. A successful retry can.

If a retry encounters different bytes, Litze validates the stored record
before reporting a conflict. An invalid record returns a validation error.
Stop and inspect it. For a valid release with different evidence, Litze
syncs the directory before reporting `ReleaseConflict`.

Once writers have stopped, `rebuild()` scans the directory and validates
all references, returning sorted IDs for the four record types. Missing
dependencies, damaged records and unexpected names stop the scan. Keep
the directory intact for inspection if validation fails. A scan cannot
recover deleted bytes or tell you that someone removed an entire release.

The directory must already exist on a trusted local filesystem that
supports hard links and honors file and directory sync. Keep the directory
and its ancestors in place while the store is open. A crash can leave a
private file named `.litze-tmp-` followed by 32 lowercase hex digits. A
scan ignores those files. [Draft collection](collection.md) can remove
explicitly named, unreferenced revisions. All releases and the records
they depend on stay in the store.

## Recovery tests

```sh
cargo test --locked -p litze-store --test disk
cargo test --locked -p litze-store --test simulation
```

The [disk tests](../crates/litze-store/tests/disk.rs) start a child
process and stop it after each successful write operation in turn. The
parent reopens the store and reads acknowledged records before retrying.
One test exits after the final directory sync but before the caller gets
a reply. Another makes two writers try to install the same release at
once, with matching and differing evidence.

The [replay test](../crates/litze-store/tests/simulation/replay.rs) records
the simulated calls and interrupts the same operation on a real disk in
a child process. It compares call order, the restored files and evidence,
the retry, both drafts and the rebuilt index.

The [simulator](../crates/litze-store/tests/simulation.rs) separates
visible names from durable ones and models file contents independently.
Interruptions can drop unsynced names, leave partial private files or
report errors after a write took effect. Two writers take turns. At an
install, the simulator can also insert a competing writer’s matching file
before that writer syncs the directory. It does not explore every possible
ordering of concurrent operations.

After each action or reboot, a separate model checks which records must
exist, which may exist and which must be absent. The store must rebuild
the index and read every surviving record.

To replay a sequence, keep its seed, step count and code version. The
test prints the seed, step count and event log on failure. To inspect a passing
run, enable the trace and disable output capture.

```sh
LITZE_SIM_SEED=7 LITZE_SIM_STEPS=40 LITZE_SIM_TRACE=1 \
  cargo test --release --locked -p litze-store --test simulation seeded -- --nocapture
```

For the longer run, omit `LITZE_SIM_SEED` and set a count instead.

```sh
LITZE_SIM_SEEDS=1000 LITZE_SIM_STEPS=100 \
  cargo test --release --locked -p litze-store --test simulation
```

The 1,000-seed run passed on 20 December 2026. Two runs of seed 7
produced identical traces. To check that the simulator detects lost
writes, we removed one sync at a time in disposable copies. Without the
file sync, a record came back malformed. Without the dependency sync, a
revision survived without its base. Skipping the directory sync after
losing a race to an identical write lost an acknowledged snapshot.

The shortest failure took one action. We removed the last directory sync
in `persist` and ran seed 14 with `LITZE_SIM_STEPS=1`. The store acknowledged
a snapshot and lost it on reboot. Two replays produced the same
trace. The same seed on the included code syncs the directory after
removing the private name and recovers the snapshot.

These tests exercise a model of interrupted storage and real process
exits. They cannot establish how a particular drive behaves on power loss.

## How long does recovery take?

The figures below cover a 1,000-file snapshot with 100 releases.
See [storage and recovery at 100,000 paths](scale-io.md#storage-and-recovery)
for a larger base with five releases.

Use `mise run storage-cost` for one run. For repeat measurements, build
once and run the [benchmark](../crates/litze-store/examples/storage_cost.rs)
separately. Pass a directory on the filesystem of interest. The default is
`scratch/` under the working directory. Each run uses fresh subdirectories.

```sh
cargo build --locked --release -p litze-store --example storage_cost
for run in 1 2 3; do target/release/examples/storage_cost scratch; done
```

The benchmark warms up with ten publications and two rebuilds. It times
30 snapshot writes in separate stores. The main store starts with one
snapshot of 1,000 files of 1 KiB each. Each of 100 sequential iterations
saves one independent revision, reads it back immediately and publishes
it. Each revision replaces one file with 1 KiB of text. The check runs
outside the timer. Publication includes validation and reconstruction
of the resulting tree.

After all 100 writes, the benchmark reopens the store for each retry in
submission order. It also opens a fresh handle for each of 30 rebuilds,
validating all 201 records. It compares receipts, evidence and rebuilt IDs
against the original inputs. Timings end when the API returns, before
the caller drops the result.

We measured [revision 3bd0846](https://github.com/niklas-heer/litze/commit/3bd0846980fca5177371b43900f5d4f40cd54a55)
three times on 20 December 2026 with Rust 1.100.1 in release mode.
The machine ran Linux 7.3.6 and Btrfs on an AMD Ryzen 7 PRO 7840U. The OS page cache stayed warm. The
benchmark uses wall time with no CPU pinning. Each column gives the range
of that statistic across runs, in milliseconds. Percentiles use nearest
rank within each run.

| Operation | Samples per run | Median | p95 | Slowest |
| --- | ---: | ---: | ---: | ---: |
| Save snapshot | 30 | 7.829–8.978 | 10.886–11.121 | 11.184–15.867 |
| Save revision | 100 | 8.557–9.082 | 10.896–15.102 | 15.593–27.603 |
| Read revision | 100 | 5.243–5.634 | 7.867–8.656 | 10.424–14.795 |
| Publish | 100 | 8.722–9.109 | 11.043–14.314 | 14.014–20.575 |
| Open and retry | 100 | 5.831–6.193 | 6.450–7.113 | 7.306–10.144 |
| Open and rebuild | 30 | 61.809–72.327 | 71.324–93.069 | 71.479–248.314 |

The files totaled 1,407,456 bytes in each run, measured by file length.
The base and edits contain repetitive text. Allocated disk space can differ.
A revision read decodes the whole base. Rebuild shares decoded bases within
one scan, but still reconstructs a tree for every release. This small,
single-writer workload leaves cold starts, large histories, concurrent
throughput and wide-area network costs open. It earns no scale points.
