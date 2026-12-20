# Scale on one Linux machine

All three workloads met their [published targets](https://github.com/niklas-heer/litze/blob/298cd4e/docs/scale.md)
in all nine runs on 20 December 2026. They earn 15 points on the
[distributed scorecard](distributed-scorecard.md) for the in-memory
engine and local Cargo diagnosis. A [separate experiment](scale-io.md)
measures disk storage, Linux mounts and synchronization at 100,000 paths.

## Results

We ran the [benchmark code at 5edbd02](https://github.com/niklas-heer/litze/tree/5edbd0234c95ff8c5c2935499b94321e15047d9b)
on an AMD Ryzen 7 PRO 7840U with eight cores and 16 hardware threads.
The machine had 30 GiB of RAM and used Btrfs. We used Linux
7.3.6-17-omarchy on x86-64,
Rust and Cargo 1.100.1, Git 2.56.1 and eight Cargo build jobs.
The OS page cache was warm. The scheduler could move threads between
cores. We kept [all nine run reports](scale-runs.jsonl) in execution order.
Each range below spans three separate runs. We calculated percentiles
within each run.

### Lookups and composition

The [tree benchmark](../examples/scale_tree.rs) produced the same
snapshot and candidate IDs in all runs. Times are in microseconds.

| Operation | p50 | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| Read one of a million files | 1.132–1.182 | 2.175–2.395 | 2.875–3.216 | 47.320–247.921 |
| Combine 500 replacements | 87.967–100.681 | 93.387–109.558 | 98.647–137.151 | 104.027–217.924 |
| Combine 500 renames, unscored | 474.992–548.321 | 565.464–797.244 | 689.068–1231.298 | 717.512–2117.200 |

The slowest lookup took about 248 µs. The 10 µs target applies to
p95. Replacements reuse the same paths. Renames also check whether
another file occupies each destination.

### Throughput and memory

The [100 threads](../examples/scale_agents.rs) completed 20,000 updates
per run. Each round included 100 updates, composition and verification.
The timers include dropping previous results. Round times are in
milliseconds.

| Run | Updates/s | Round p50 | Round p95 | Round p99 | Slowest round |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 282,449 | 0.344 | 0.379 | 0.405 | 1.534 |
| 2 | 251,337 | 0.378 | 0.460 | 0.577 | 1.714 |
| 3 | 222,909 | 0.410 | 0.552 | 1.149 | 2.122 |

We measured anonymous resident memory at three points and calculated
each difference in KiB before rounding to MiB.

| Run | Base (MiB) | After warmup (MiB) | End (MiB) | End minus base (MiB) | End minus warmup (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 114.926 | 117.125 | 117.586 | 2.660 | 0.461 |
| 2 | 114.926 | 117.145 | 117.605 | 2.680 | 0.461 |
| 3 | 114.926 | 117.145 | 117.602 | 2.676 | 0.457 |

The workers stayed alive and retained only their latest revisions.
A longer run or a growing history could have a different memory profile.

### Time to isolate the pair

The [diagnosis benchmark](../examples/scale_pair.rs) staged a 130-file
copy of Litze for each run. All 15 timed searches isolated the same pair.
Only the deadline change (A) and the example change (B) together
broke the selected test. Each search ran the selected integration test
eight times. Of the 120 calls, 90 passed and 30 failed at the expected
assertion. We excluded the 24 warmup calls from the results.

| Run | Wall p50 (s) | Wall p95 and max (s) | CPU p50 (s) | CPU p95 and max (s) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 5.287 | 5.517 | 5.74 | 5.79 |
| 2 | 2.229 | 2.275 | 2.94 | 2.98 |
| 3 | 2.596 | 2.930 | 3.32 | 3.83 |

Each run used a fresh build directory. The first run took more than
twice as long as the second at the median. We added user and system
time for the driver and the child processes it waited for. Linux
reported those CPU counters in 10 ms increments. Parallel
compilation can use more CPU seconds than elapsed seconds.

## Targets set before measuring

We published these targets on 20 December 2026 before running the
workloads. Each experiment earns five points if all three runs meet
its targets and correctness checks.

| Workload | Target in each run | Why this target |
| --- | --- | --- |
| One million files | p95 read at most 10 µs and p95 composition at most 10 ms | Allow a 10 ms budget for 1,000 lookups at that cost, or for combining 500 edits. |
| 100 active agents | At least 5,000 updates/s, p95 round at most 25 ms and at most 64 MiB retained above the base | Average 50 updates/s per agent. Keep the extra memory below one more copy of the file contents. |
| Find an interacting pair | Complete all eight checks in at most 30 s wall time and 60 CPU seconds at p95 | Give a developer feedback within half a minute on a warm build, with a budget of one CPU minute. |

Run each release binary three times in a fresh process on one Linux
machine. Run the workloads separately. Use the normal scheduler and leave
the OS page cache warm. Exclude building the benchmark binaries. Record
the machine, software, cache state, sample count and tail latency. Use
nearest ranks within each run. Report all runs, including misses. A failed
build or incorrect result invalidates the run. Explain any reruns and keep
the thresholds fixed.

## Scope and additional checks

The first two workloads exercise the in-memory engine on one host. The
third exercises a local Cargo build. These figures cannot establish
capacity for a disk store, a mount, a sync server or a remote worker.

We added the following checks before measuring. They leave the
[original targets](https://github.com/niklas-heer/litze/blob/298cd4e/docs/scale.md)
unchanged.

- Replacing files in place lets the engine combine edits without
  searching the base for new destinations. After the scored operations,
  repeat the composition timing with 500 renames. Append `.new` to
  each of the same paths. This makes Litze check for existing occupants.
- Each worker also reads the next untouched file through its workspace.
  Report the change in resident memory since warmup separately. Allocator
  reuse can hide allocations, so leaks can escape detection.
- After every Cargo test, run the compiled CLI’s `example` and `help`
  commands inside the timer. Verify its deadline, example values and
  help text. A stale binary invalidates the run.

## Read and combine changes on a million files

Build an in-memory Litze snapshot with 1,000 directories and 1,000 distinct
1 KiB files per directory. Precompute path strings. Starting at file zero,
advance by 7,919 modulo one million to spread reads across the tree.
Use positions 100,000 through 109,999 of that sequence for warmup.
Start the timed sequence at position zero. Time 100,000 individual
successful lookups through the public snapshot view. Verify the bytes
outside the timer.
Reads return borrowed bytes. This measures a lookup in resident memory,
excluding storage, FUSE and file copying.

Freeze ten changes that each replace 50 distinct files of 1 KiB each.
Spread the 500 paths across the tree without overlaps. Warm up with 20
compositions and time 200 calls to `litze::compose` on those changes.
Exclude setup, dropping the result and materializing a new snapshot.
Check the candidate identity, all replacements and the unchanged base.
Report median, p95, p99 and maximum latency for both operations.

## Keep 100 agents active

An agent here is one OS thread with a private Litze workspace. All 100
threads share a snapshot of 100,000 distinct 1 KiB files. Each agent
reads and checks its previous contents, replaces its own file with a new
1 KiB version and freezes a revision. The coordinator combines all 100
revisions and checks the result and the original files before the next
round. The same agents edit the same disjoint paths each round.

Warm up for 20 rounds. Measure 200 rounds, including synchronization
and verification. Divide 20,000 completed updates by total wall time
across the rounds, including the cost of replacing the prior results.
Report median, p95, p99 and maximum round time. Exclude thread startup
and shutdown.

Read the process’s anonymous resident memory from `/proc/self/smaps_rollup`.
Take the first reading after building the base, before starting workers.
Measure again after warmup and at the end. Keep the threads, workspaces,
latest changes and candidate alive at the last two readings. Subtract the
first reading from the last for the memory target. This includes thread
stacks and allocator retention.
It excludes file-backed pages and earlier peaks. No language models run
inside the workers.

## Diagnose an interaction in a real Rust project

Use Litze itself at [16613f5](https://github.com/niklas-heer/litze/tree/16613f57c418e63cfffe94f3e173f4e7cc837949).
Apply three controlled changes in a disposable copy. The regression is
deliberate. The compiler, CLI and existing integration test are real.

- A raises the CLI’s default deadline from six seconds to eight.
- B changes the example’s starting values to one attempt and one second.
  Its two edits together now take four attempts of two seconds each.
- C changes unrelated help text.

The existing test `full_diagnosis_isolates_the_interacting_pair` expects
the example’s two edits to exceed the deadline together. A alone still
rejects nine seconds. B alone rejects eight seconds. Together A and B
allow eight seconds, breaking that test.

Give `litze::diagnosis::diagnose` a budget of eight. Each selection must
stage its actual files and run the named test once through Cargo, offline
with the lockfile. Only the expected assertion can count as a rejection.
Only A+B and A+B+C should fail. Require six passes and exactly one
minimal failure, A+B. The largest passing sets must be A+C and B+C.

Use a separate incremental build directory per process. Warm it with one
complete search. Time five more full searches per process, including
staging, builds and tests. Never cache verdicts. Record wall time and
user plus system CPU time for the driver and the processes it waits for.
Report the check count, median, p95 and maximum for each run. With five samples
the p95 is the slowest search. This measures one test on a warm Rust build.
It cannot predict a full CI run or a search with dozens of changes.

The pair is specific to this test. Other tests check the exact printed
values and would reject A or B alone. Only CLI source changes between
selections. Cargo can reuse the library and integration test artifacts.

## Repeat the measurements

On Linux, use a checkout with the pinned commit in its Git history.
Install Git, tar and getconf, and make sure the dependency cache contains
the pinned lockfile’s crates. Run `cargo fetch --locked` in the repository
before going offline. The memory and CPU counters require Linux procfs.

```sh
mise run check
mkdir -p scratch
mise run scale > scratch/scale.jsonl
```

The check runs small fixtures. The scale task builds three release
examples, then runs each in a fresh process three times. It writes one
JSON object per run. It exits with 2 if a target was missed and stops
with an error for an invalid run. The nested Cargo tests use incremental
compilation with debug information disabled. The driver creates a private
directory under `scratch/` for each copy and removes it on exit.
