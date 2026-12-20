# In-memory performance

Litze earned **30/30** for clean composition and retained memory on this
machine. See the [scorecard](scorecard.md) for what those points cover.

## Results

Measured with `cargo run --release --example score` on 2026-12-20 using Rust 1.100.1 on Linux 7.3.6 (`x86_64`, AMD Ryzen 7 PRO 7840U).

### Composition latency (15/15)

Each scenario composes 10 independent changes against one shared base snapshot of 1 KiB files. Timing covers only `litze::compose` over 500 runs after 50 warmups. Setup and snapshot materialization are excluded.

| Scenario | Base files | Total edits | p50 | p95 | p99 | Strong / mid target |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| 1k files, 10x1 edits | 1,000 | 10 | 0.0009 ms | 0.0010 ms | 0.0011 ms | <1 ms / <5 ms |
| 1k files, 10x50 edits | 1,000 | 500 | 0.0960 ms | 0.1449 ms | 0.1532 ms | <1 ms / <5 ms |
| 10k files, 10x1 edits | 10,000 | 10 | 0.0009 ms | 0.0010 ms | 0.0010 ms | <10 ms / <50 ms |
| 10k files, 10x50 edits | 10,000 | 500 | 0.0861 ms | 0.0995 ms | 0.1052 ms | <10 ms / <50 ms |

Scoring uses the p95 across all four scenarios. Passing every strong target (<1 ms on 1,000 files, <10 ms on 10,000 files) earns 15 points. Passing every mid target (<5 ms / <50 ms) earns 10 points, and missing a mid target earns 0.

Both sizes share their base snapshot with every change. In this case `compose` visits only touched paths. Comparing independently rebuilt bases can also require reading unchanged files.

### Retained memory growth (15/15)

This workload starts from 1,000 files of 1 KiB each. Each of the 100 variants edits one file, comparing Litze workspaces and frozen changes against full `BTreeMap<String, Vec<u8>>` copies.

| Implementation | Metric | Before | After | Growth | Ratio |
| --- | --- | ---: | ---: | ---: | ---: |
| Litze (100 workspaces + changes) | `/proc/self/smaps_rollup:Anonymous` | 1,300 KiB | 1,468 KiB | 168 KiB | 0.15% |
| Naive copies (100 full maps) | `/proc/self/smaps_rollup:Anonymous` | 1,300 KiB | 112,612 KiB | 111,312 KiB | 100.00% |

Growth up to 5% earns 15 points. Growth above 5% and up to 15% earns 10. Anything higher earns 0.

## What the timer and memory readings include

The [benchmark](../examples/score.rs) builds a snapshot, forks ten workspaces
and freezes their edits before starting the timer. It passes the inputs
through `black_box` and stops timing before dropping the candidate.
It skips conflict reporting, listing all files, writing out the combined
snapshot and running checks.

Each memory workload starts a fresh process. The first reading includes the
base files. The second keeps the base and all 100 variants alive. Linux
reports anonymous memory in pages, so allocator behavior can move a small
delta by several pages. The benchmark prefers `Anonymous` in
`/proc/self/smaps_rollup`, then tries `Private_Dirty`, then `RssAnon` and
`VmRSS` in `/proc/self/status`. Check the reported metric before comparing
two runs. Without a supported measurement it reports memory as unmeasured.

Timing varies with machine load. Two other runs of the 10,000-file,
500-edit case recorded p95 values of 0.1245 ms and 0.1826 ms. All three
runs met the same target.

## Repeat the measurement

```sh
cargo run --locked --release --example score
```
