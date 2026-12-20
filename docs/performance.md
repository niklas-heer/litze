# In-memory performance

Litze earned **30/30** for clean composition and retained workspace
memory in all six runs. For 500 edits on 10,000 files, composition took
0.159 ms at the 95th percentile. Starting with private workspaces, freezing
the changes, composing, checking every file and creating the accepted
snapshot took 10.063 ms.

Producing ten revisions now takes 0.852 ms at p95, up from 0.006 ms.
The old prototype shared the edits in memory. Litze now builds operations
for each file and computes stable IDs for the content and revisions.
The [scorecard](scorecard.md) excludes this step.

## Clean composition · 15/15

Ten contributors each change one or 50 files. They share the base and
edit different paths. Each file holds 1 KiB. The [timer](../examples/score.rs)
starts with frozen changes and stops when the candidate is ready.
It excludes setup, dropping the candidate, running checks and building
a snapshot. Each process runs 50 warmups and 500 timed iterations per row.

| Files | Edits | Earlier p95 | Current p50 | Current p95 | Current p99 | Current p95 range |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 10 | 0.0014 ms | 0.0032 ms | 0.0034 ms | 0.0036 ms | 0.0030 to 0.0038 ms |
| 1,000 | 500 | 0.1860 ms | 0.1453 ms | 0.1596 ms | 0.1678 ms | 0.1406 to 0.1680 ms |
| 10,000 | 10 | 0.0015 ms | 0.0034 ms | 0.0036 ms | 0.0038 ms | 0.0027 to 0.0039 ms |
| 10,000 | 500 | 0.1865 ms | 0.1423 ms | 0.1593 ms | 0.1688 ms | 0.1432 to 0.1628 ms |

Small selections took more than twice as long. With 500 edits on 10,000
files, median p95 fell by about 0.027 ms in this series. Other runs on
this laptop gave different relative timings. Treat small differences as
sensitive to machine load.

All four p95 values must stay below 1 ms on 1,000 files and 10 ms on
10,000 files for 15 points. Staying below 5 ms and 50 ms respectively
earns 10 points. Missing either of those limits earns zero.

## Retained workspace memory · 15/15

Starting from 1,000 files of 1 KiB each, keep 100 workspaces and their
frozen changes alive. Each workspace edits one file. Compare the growth
with keeping 100 full copies of a `BTreeMap<String, Vec<u8>>`.

| Workload | Before | After | Growth | Share of copy growth |
| --- | ---: | ---: | ---: | ---: |
| Earlier Litze | 1,298 KiB | 1,466 KiB | 168 KiB | 0.15% |
| Current Litze | 1,428 KiB | 1,580 KiB | 148 KiB | 0.13% |
| Full copies in the current build | 1,300 KiB | 112,612 KiB | 111,312 KiB | 100.00% |

**The newer process used 114 KiB more anonymous memory at the end.**
The initial reading includes a larger base with file and content IDs.
Later allocations can reuse space the allocator already holds. A smaller
increase in resident pages cannot tell us whether each workspace uses
less space. Each column gives the median of six readings, so subtracting
the first two columns may differ from the median growth.

The score measures growth only. Up to 5% earns 15 points, up to 15%
earns 10 points and anything higher earns zero. This workload excludes
temporary candidates and workspaces with renames.

Each workload runs in a fresh process. Every run here used `Anonymous`
from Linux’s `/proc/self/smaps_rollup`. Allocators and page rounding can
move the result by several pages. The benchmark can fall back to
`Private_Dirty`, `RssAnon` or `VmRSS`. Compare runs using the same metric.
Without a supported reading, the benchmark reports memory as unmeasured.

## Diagnosis and verification · unscored

The [verification benchmark](../examples/verification_cost.rs) measures
each stage separately. The last two rows time the combined operations
directly. The timer stops before dropping the result.

| Operation | Earlier p95 | Current p95 |
| --- | ---: | ---: |
| Diagnose all 8 retry selections | unavailable | 0.014 ms |
| Diagnose 64 of 1,024 selections | unavailable | 0.141 ms |
| Try 2 selections with 20 changes and a conflicting pair | unavailable | 0.018 ms |
| Repeat with an unrelated rename | unavailable | 0.013 ms |
| Freeze 10 workspaces with 50 edits each | 0.006 ms | 0.852 ms |
| Compose the 10 revisions | 0.143 ms | 0.133 ms |
| Read every file’s length | 2.953 ms | 2.141 ms |
| Build the accepted snapshot after passing the check | 13.437 ms | 4.548 ms |
| Compose, check and accept | 16.123 ms | 7.979 ms |
| Freeze, compose, check and accept | 15.210 ms | 10.063 ms |

The retry case uses 20 warmups and 200 samples. The other cases use five
warmups and 100 samples. The bounded search reads two files on a 1,000-file
base. It found the interacting pair and left 960 selections untested.
Real test suites can cost far more. The last six rows use 10,000 files.
The check reads lengths without scanning the bytes in each file.

The two-selection benchmark tries the full set and the base. Without
renames, Litze can rule out every selection that includes both conflicting
changes. It counts 786,431 remaining unknowns. With a rename it takes
the conservative route and leaves 1,048,574 results unknown. The faster
time in that case comes with less information.

## Repeat the measurements

On 20 December 2026 we built both versions in release mode with Rust 1.100.1.
The machine ran Linux 7.3.6 on an AMD Ryzen 7 PRO 7840U (x86_64).
We paired [this build](https://github.com/niklas-heer/litze/commit/681cf2a)
with the [earlier prototype](https://github.com/niklas-heer/litze/commit/cfd6a09)
six times, alternating which ran first. Each table reports medians of
the [individual runs](performance-samples.csv), rounded for display. Both versions
used the same scoring code and ran the acceptance benchmark first. We
removed the diagnosis cases from the earlier build because it lacked that API.

```sh
cargo run --locked --release --example score
cargo run --locked --release --example verification_cost
```

Wall-clock times depend on host load. These measurements cover an in-memory
library. They say nothing about disk, network, outside workers, or how much
time someone saves finding a failure.
