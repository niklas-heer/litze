# How we’ll assess a distributed Litze

**Proposed, unscored.** The [prototype scorecard](scorecard.md) covers work
inside one process. A server introduces a different question. Can you trust
the files you read and the changes you publish when a machine goes offline
halfway through?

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

## First experiment

Have two agents edit the same file offline. Reconnect them and let a reviewer
choose one version. Stop the server after it records the release but before
the client gets the reply. Restart it and retry the request. Both drafts
must still be readable, the release must appear once and its evidence must
refer to the chosen revision.
