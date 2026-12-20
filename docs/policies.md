# Choose checks from the edits

An agent updates the client README. Another raises `timeout_secs` in
`http.toml` from 2 to 3. The client makes 3 attempts within a 6 s
deadline. With a 3 s timeout, the third attempt starts when the deadline
expires and can never return a response. The README can go out today.
The timeout change needs a stricter check.

Run `mise run policy-demo` from the Litze checkout. This
[Morrow script](../crates/litze-ci/examples/http.mr) chooses which
check to run on the combined edits.

```morrow
extern fn changed(path: String) -> Bool

pub fn select() -> String uses [changed] {
    if changed("http.toml") {
        "retry-budget"
    } else {
        "basic"
    }
}
```

The [example](../crates/litze-ci/examples/policy/http.rs) checks for
a `timeout_secs` line in both cases. The `retry-budget` check also
requires `attempts = 3`, `deadline_secs = 6` and `timeout_secs = 2`,
and rejects `timeout_secs = 3`. These are text checks. To run your
client's retry tests, register a [container recipe](delivery.md#build-and-test-in-separate-containers).

## Try a job and replay the decision

Use Bash and `jq`. Start in the Litze checkout. The default build embeds
Morrow 1.5.1 and needs Rust 1.97 or newer. No Morrow CLI is needed.

```sh
cargo build --locked --release -p litze-ci -p litze-mount --bins
export PATH="$PWD/target/release:$PATH"
work=$(mktemp -d)
cp crates/litze-ci/examples/http.mr "$work/"
cd "$work"
mkdir store origin
printf 'attempts = 3\ndeadline_secs = 6\ntimeout_secs = 2\n' > http.toml
tree=$(litze-mount import store origin http.toml)
cat > job.json <<END
{
  "base": "$tree",
  "selector": {
    "script": "http.mr",
    "grants": ["changed"],
    "fuel": 10000,
    "memory": 1048576,
    "checks": {
      "basic": {"kind":"file","path":"http.toml","contains":["timeout_secs = "],"excludes":[]},
      "retry-budget": {"kind":"file","path":"http.toml","contains":["attempts = 3","deadline_secs = 6","timeout_secs = 2"],"excludes":["timeout_secs = 3"]}
    }
  }
}
END
litze-ci plan store job.json > plan.json
jq '.selection' plan.json > record.json
litze-ci run store job.json local
mv store offline
mv http.mr saved.mr
litze-ci replay record.json
```

The baseline has no edits, so replay reports `basic`. To test drafts,
restore the store and script. Add `revisions` and any required `decisions`
to the job as in the [delivery guide](delivery.md#try-a-release). Run
`plan` again. A change to `http.toml` now selects `retry-budget`.

## What the script can do

Keep the job, script and deployment approval under operator control.
Use a regular file next to the job for the script. It exports
`pub fn select() -> String`. The return value names one recipe from
`checks`. Names allow 1 to 64 ASCII letters, digits, `-` or `_`.
Litze validates the chosen recipe against the snapshot.

The operator explicitly grants each host function. Missing grants,
unknown declarations and incorrect signatures stop planning even if
the script never calls the function.

| Grant | Morrow declaration | Result |
| --- | --- | --- |
| `changed` | `extern fn changed(path: String) -> Bool` | True for an exact path in the combined edits, including deletions and both ends of a move. |
| `revision_count` | `extern fn revision_count() -> Int` | Number of selected revisions, including drafts with no net edit. |

Use `"grants": []` for a script that needs neither. Scripts cannot read
file contents, call external programs or choose a worker. Litze compiles
a single module without imports. It accepts up to 16 KiB of source.

Fuel limits the work the virtual machine can do. Set `fuel` from 1 to
1,000,000 and `memory` from 1 to 8,388,608 logical bytes. Call depth
is capped at 64. These limits cover script execution. Compilation,
host memory, elapsed time and the selected check have separate costs.
A trap, exhausted budget or unknown choice stops the job before the
worker runs. There is no fallback check.

## What replay proves

The record includes the source, complete check registry, grants, limits,
engine version, candidate ID, granted inputs, choice and fuel used.
Granting `changed` records all edited paths, up to 10,000. The compact
JSON record must fit in 4 MiB. Treat it as private project data.

Replay checks the record ID and the selected recipe’s structure. It
runs the script again with the saved inputs. Use the same locked Litze
build. A different record format or Morrow version fails. Only replay
trusted records. Anyone can construct a self-consistent record. Replay
cannot establish who supplied the inputs,
verify them against a missing store or authorize a deployment.

The plan ID covers the record ID. Even a change to an unused recipe
requires fresh approval. Staging recomputes the selection. The worker
receives the snapshot, chosen recipe and selection ID. It needs no script.
Promotion still requires the separate [operator approval](delivery.md#stage-and-promote).

Use `cargo build --locked -p litze-ci --no-default-features` for a
Rust 1.85 worker or a coordinator that only uses fixed recipes.
This build can execute a frozen plan selected elsewhere. It cannot
evaluate a new selector or replay a record.

Run `mise run policy-test` to compare local execution with a private
SSH session on one Linux machine. The test removes the job and script
and moves the store away before replay and promotion. See the
[SSH prerequisites](delivery.md#repeat-the-experiments). We also ran
the selected plan on a worker built with Rust 1.85 and no Morrow.

## Measurements

```sh
cargo build --locked --release -p litze-ci --example policy_cost
for run in 1 2 3; do target/release/examples/policy_cost; done
```

The [benchmark](../crates/litze-ci/examples/policy_cost.rs) uses 127
text files of 4 KiB plus one small routing file. It keeps the older
[routing fixture](../crates/litze-ci/examples/policy/fixture.rs) and
[script](../crates/litze-ci/examples/routing.mr), so these numbers stay
comparable with earlier runs. One revision edits
that file. Both plans freeze the same snapshot and retry recipe.
Selection also compiles and runs the script and records its decision.
Replay starts with the decoded record in memory. It recompiles the
script. The choice used 11 fuel units and the record took 703 bytes.

Each release run alternates which plan goes first. Replay follows each
pair. After ten warmups we timed 100 samples per operation. The table
shows ranges across three runs in microseconds. The median and p95 use
observations 50 and 95 in sorted order.

| Operation | Median µs | p95 µs | Maximum µs |
| --- | ---: | ---: | ---: |
| Fixed recipe plan | 1261.78–1333.44 | 1335.15–1752.68 | 1954.07–2395.85 |
| Morrow-selected plan | 1311.88–1387.12 | 1403.33–1663.17 | 2263.80–2279.91 |
| Replay | 49.53–61.57 | 82.09–133.25 | 156.69–431.40 |

We measured wall time on 20 December 2026 with Rust 1.100.1, Linux
7.3.6 and an AMD Ryzen 7 PRO 7840U. The scheduler chose the CPU.
The inputs were in memory. Timings exclude composition, result checks,
dropping results, file I/O, SSH and running the chosen recipe.
This small workload earns no [scale points](distributed-scorecard.md).
