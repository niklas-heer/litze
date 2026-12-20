# How we’ll assess a distributed Litze

**100/100 on 20 December 2026.** All 20 experiments pass on one machine.
The [scale measurements](scale.md) cover the in-memory engine and a
local Cargo build. A [follow-up](scale-io.md) measures storage, Linux
mounts and synchronization on a separate 100,000-path tree. It adds
no points to the score.

Two agents can mount the same snapshot on Linux, share downloaded files
and keep separate edits. After reconnecting, they can exchange saved
revisions in either order. A reviewer can keep an older draft while the
author removes a newer one. A Morrow script can choose a check from the
edited paths. The same plan runs locally or over SSH, and
a rollout can resume without rebuilding. The [in-memory score](scorecard.md) stays separate.

Give each of the following experiments five points once a repeatable test
or recorded measurement demonstrates it. A feature description earns no
points. Keep this score separate from the prototype results.

| Area | Points available | Experiments |
| --- | ---: | --- |
| Simulation | 15 | Replay a failure from its seed and event log. Compare state after each transition with a simpler model. Reproduce the same failure against a real driver. |
| Storage | 15 | Crash at each write boundary and recover every acknowledged revision. Rebuild indexes from stored records. Run garbage collection while another workspace still references an older revision. |
| Synchronization | 15 | Reconnect two offline writers in either order. Interrupt and resume a transfer without exposing partial data. Retry a publication after losing the reply and observe one release. |
| Mounted workspaces | 15 | Pin the same version across directory listing and file read. Keep private edits through cache eviction. Distinguish an uncached file from a deletion while offline. |
| Morrow extensions | 10 | Replay a policy from its recorded inputs and version. Deny an undeclared capability and stop an over-budget extension without changing the candidate. |
| Verification and delivery | 15 | Run the same plan locally and remotely. Reject stale or untrusted results, including those from an outside contribution. Promote the exact tested artifact even after an interrupted rollout. |
| Scale | 15 | Measure reads and composition on a million-file tree. Measure throughput and retained memory with 100 active agents. Measure the time and compute needed to isolate an interacting pair in a real project. |

For the scale experiments, publish thresholds and workload definitions
before measuring. Record the machine, software versions, cache state and
tail latency. For simulations, keep the failing seed and the shortest
reproduction you can find.

Treat lost work, unauthorized access, duplicate releases and accepting the
wrong test result as release blockers regardless of the total.

## Evidence for all 20 experiments

| Area | Earned | What we observed |
| --- | ---: | --- |
| Simulation | 15/15 | A missing directory sync in a disposable copy lost a snapshot at seed 14, step count 1. Replaying it reproduced the failure. The [model](../crates/litze-store/tests/simulation/harness.rs) checked 100,000 actions across 1,000 seeds. The [replay test](../crates/litze-store/tests/simulation/replay.rs) matched the simulator’s exact calls and lost reply against a real disk writer in a child process. |
| Storage | 15/15 | The [disk tests](../crates/litze-store/tests/disk.rs) stopped a process at all 29 write boundaries. Every acknowledged record survived. A fresh handle rebuilt the index from the records. A [mounted workspace](collection.md) kept an older draft through collection. |
| Synchronization | 15/15 | The [TCP tests](../crates/litze-sync/tests/network.rs) reconnected two writers to a third store in both orders. Interrupted uploads and downloads resumed with only missing records. After a lost reply and server restart, one release remained with the original evidence and both drafts. |
| Mounted workspaces | 15/15 | The [Linux tests](../crates/litze-mount/tests/client.rs) read the pinned version after the origin changed, retained a private edit through eviction and remount, and returned distinct errors for missing content and deletion. |
| Morrow extensions | 10/10 | A [recorded choice](policies.md) replayed offline. Denied capabilities and exhausted budgets stopped planning and left the candidate intact. |
| Verification and delivery | 15/15 | A local run and an SSH worker returned identical files. Stale and untrusted results failed. A [restarted rollout](delivery.md) promoted the bytes that passed. |
| Scale | 15/15 | All [nine runs](scale-runs.jsonl) met the targets for million-file lookups and composition, 100 concurrent workspaces and local Cargo diagnosis. |

## How we measured scale

We [published the workloads and thresholds](https://github.com/niklas-heer/litze/blob/298cd4e/docs/scale.md)
before measuring. Each experiment earned five points across three runs.

- On a million-file snapshot, the highest p95 was 2.395 µs for a read
  and 109.558 µs for combining 500 replacements.
- With 100 threads using private workspaces, the lowest throughput was
  222,909 updates/s. The highest p95 round time was 0.552 ms. The
  process retained at most 2.68 MiB above the base at the final reading.
- All 15 timed searches isolated the same pair of changes in Litze.
  The slowest eight-check search took 5.52 s and the highest CPU cost
  was 5.79 seconds.

Run `mise run scale` on Linux. The [measurement report](scale.md) includes
the machine, cache state, sample counts, tail latencies and limitations.

## How we tested draft collection

The [Linux mount test](../crates/litze-mount/tests/client.rs) saved
two checkpoints of the same draft. Bob held the first and kept his
workspace mounted offline. Alice released both holds and requested
collection of both versions. Litze removed the newer draft. The older
one still composed to the original order ID. Bob's private edit survived.
After unmounting and releasing his hold, collection removed the old draft.

Run `mise run mount-test` on Linux with FUSE. The
[workspace tests](../crates/litze-mount/tests/hold.rs) also exercise
the commands and persistence without a kernel mount. The
[store tests](../crates/litze-store/tests/gc.rs) compare collection with
an independent model and exercise locks across processes. The
[local measurements](collection.md#measurements) earn no scale points.

## How we tested Morrow extensions

Each experiment earns five points.

- The [coordinator tests](../crates/litze-ci/tests/coordinator.rs)
  removed the script and store before replaying a decision. A different
  script choosing the same recipe invalidated the earlier approval.
  The [policy tests](../crates/litze-ci/tests/policy.rs) rejected a
  different engine version and altered inputs.
- A script declared a host function without permission. Litze refused
  it even when the script never called that function. The [runtime tests](../crates/litze-ci/src/policy/runtime.rs)
  exhausted fuel, memory and call depth. The policy tests compared
  the candidate before and after failure and ran a valid policy again.
  For all eight subsets of three drafts, the script finished at its
  measured fuel cost and failed with one unit less.

Run `cargo test --locked -p litze-ci` to repeat these checks.
The [performance measurements](policies.md#measurements) cover a small
in-memory example and earn no scale points.

## How we tested verification and delivery

Each experiment earns five points. The [guide](delivery.md) includes
the commands and timing results.

| Experiment | Observation |
| --- | --- |
| Run one plan in two places | The [OpenSSH test](../crates/litze-ci/tests/loopback.sh) matched plan and artifact IDs for a file check and a rootless Podman build. Both processes ran on one machine. |
| Reject stale or untrusted results | The [CLI tests](../crates/litze-ci/tests/coordinator.rs) rejected a changed recipe, a different worker and a visitor’s proposed result. A local preview gave no authority to deploy. |
| Recover the tested file | The [delivery tests](../crates/litze-ci/src/delivery/tests.rs) stopped a process at two points during setup and ten during rollout. Retries recovered the expected bytes. The SSH test promoted twice after disconnecting the worker and source. |

## How we tested mounted workspaces

Run `mise run mount-test` on Linux with FUSE. Each experiment earns five points.

| Experiment | Observation |
| --- | --- |
| Pin the listing and the read | Listing and checking file size fetched no blobs. The origin published a different tree before the first read. Both mounts read the original bytes. |
| Evict a clean copy | Alice replaced and rewrote a file. Bob edited and shortened his own copy. After eviction and an offline remount, each still saw only their own edit. |
| Tell an offline miss from deletion | An uncached file still had a visible size. Reading it returned `ENETDOWN`. A file Alice deleted returned `ENOENT`. |

The [guide](mount.md) covers the separate Rust API and kernel measurements.
Both use a small local origin. No scale points come from those timings.

## How we tested synchronization

Each row earned five points. The tests use loopback TCP and separate
directories on one machine.

| Experiment | What we checked |
| --- | --- |
| Reconnect offline writers | Both orders produced identical files, both drafts and the same review decision. |
| Resume an interrupted transfer | We cut uploads in 16 places and a download halfway through a release. Only complete records appeared. Retries skipped those records. |
| Lose the reply | The server exited one byte before completing its reply. The release was already readable. After restart the retry transferred zero records and preserved the original decision and evidence. |

A separate test confirmed that conflicting evidence for one candidate
stops both peers before they transfer even unrelated drafts. The
[sync guide](sync.md) includes the commands, a replay at every byte
position and measurements for small stores.

The [local recovery tests](storage.md) stop processes. Only the simulator
discards unsynced state. The [two-machine experiment](scale-io.md#synchronization)
exchanged a snapshot and two revisions. We have yet to test hostile code
or large histories.
