# In-memory performance

Litze earned **30/30** for clean composition and retained workspace
memory in all six runs. For 500 edits on 10,000 files, composition took
0.140 ms at the 95th percentile. Checking every file and creating the
accepted snapshot brought that time to 5.27 ms.

The main cost that moved in the other direction was freezing edits.
Producing ten revisions now takes 0.724 ms at p95, up from 0.004 ms.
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
| 1,000 | 10 | 0.0011 ms | 0.0025 ms | 0.0026 ms | 0.0028 ms | 0.0025 to 0.0035 ms |
| 1,000 | 500 | 0.1466 ms | 0.1278 ms | 0.1470 ms | 0.1734 ms | 0.1307 to 0.1642 ms |
| 10,000 | 10 | 0.0011 ms | 0.0026 ms | 0.0028 ms | 0.0030 ms | 0.0025 to 0.0037 ms |
| 10,000 | 500 | 0.1227 ms | 0.1261 ms | 0.1396 ms | 0.1477 ms | 0.1289 to 0.1564 ms |

Small selections took more than twice as long. With 500 edits on 10,000
files, median p95 rose by about 0.017 ms. The ranges overlap across
builds. The earlier range was 0.1111 to 0.1760 ms.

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
| Current Litze | 1,424 KiB | 1,572 KiB | 148 KiB | 0.13% |
| Full copies in the current build | 1,296 KiB | 112,608 KiB | 111,312 KiB | 100% |

The initial reading includes the base. Litze retained less additional
memory per batch but used **more total memory** with all workspaces
alive. The score measures growth only. Up to 5% earns 15 points, up to
15% earns 10 points and anything higher earns zero.

Each workload runs in a fresh process. Every run here used `Anonymous`
from Linux’s `/proc/self/smaps_rollup`. Allocators and page rounding can
move the result by several pages. The benchmark can fall back to
`Private_Dirty`, `RssAnon` or `VmRSS`. Compare runs using the same metric.
Without a supported reading, the benchmark reports memory as unmeasured.

## Diagnosis and verification · unscored

The [verification benchmark](../examples/verification_cost.rs) measures
each stage separately. The last row times a whole operation from frozen
changes, so adding up individual percentiles won’t reproduce it.

| Operation | Earlier p95 | Current p95 |
| --- | ---: | ---: |
| Diagnose all 8 retry selections | unavailable | 0.010 ms |
| Diagnose 64 of 1,024 selections | unavailable | 0.134 ms |
| Freeze 10 workspaces with 50 edits each | 0.004 ms | 0.724 ms |
| Compose the 10 revisions | 0.099 ms | 0.109 ms |
| Read every file’s length | 1.879 ms | 1.745 ms |
| Build the accepted snapshot after passing the check | 12.463 ms | 3.401 ms |
| Compose, check and accept | 13.757 ms | 5.270 ms |

The retry case uses 20 warmups and 200 samples. The other cases use five
warmups and 50 samples. The bounded search reads two files on a 1,000-file
base. It found the interacting pair and left 960 selections untested.
Real test suites can cost far more. The last five rows use 10,000 files.
The check reads lengths without scanning the bytes in each file.

## Repeat the measurements

On 20 December 2026 we built both versions in release mode with Rust 1.100.1.
The machine ran Linux 7.3.6 on an AMD Ryzen 7 PRO 7840U (x86_64). We paired each build
with the [earlier prototype](https://github.com/niklas-heer/litze/commit/cfd6a09)
six times, alternating which ran first. Each table reports medians of
the [individual runs](performance-samples.csv), rounded for display. We used the same scoring code
for both versions. For the earlier verification run we used the same
acceptance benchmark with the two calls to diagnosis removed.

```sh
cargo run --locked --release --example score
cargo run --locked --release --example verification_cost
```

Wall-clock times depend on host load. These measurements cover an in-memory
library. They say nothing about disk, network, outside workers, or how much
time someone saves finding a failure.
