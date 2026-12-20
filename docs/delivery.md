# Promote the artifact that passed

A worker tests a new HTTP client config, `http.toml`. The client makes
3 attempts within a 6 s deadline, so each attempt gets `timeout_secs = 2`.
The worker sends the exact bytes back. You stage them, then the worker
goes offline. You can still put the config into service. If the reply
gets lost, repeat the promotion. Litze can tell whether it already
succeeded.

Run `mise run delivery-demo` from the Litze checkout to see this in a
temporary directory. The demo uses a local check and needs no SSH account.

## Try a release

Use Bash and `jq`. These commands build the two tools from this checkout,
then create a disposable project and an empty delivery target. The target
holds one active file. A consumer reads it with `litze-ci cat`.

```sh
cargo build --locked --release -p litze-mount -p litze-ci --bins
export PATH="$PWD/target/release:$PATH"
work=$(mktemp -d)
cd "$work"
mkdir -m 700 store origin live
printf 'attempts = 3\ndeadline_secs = 6\ntimeout_secs = 2\n' > http.toml
tree=$(litze-mount import store origin http.toml)
cat > job.json <<END
{
  "base": "$tree",
  "recipe": {
    "kind": "file",
    "path": "http.toml",
    "contains": ["attempts = 3", "timeout_secs = 2"],
    "excludes": ["timeout_secs = 3"]
  }
}
END
litze-ci plan store job.json | tee plan.json
litze-ci run store job.json local
```

The file check looks for exact byte sequences. It can check binary files.
Here it requires `timeout_secs = 2` and rejects `timeout_secs = 3`.
With a 3 s timeout, the third attempt starts at the 6 s deadline and can
never return a response. The file check cannot do arithmetic. To check
that `attempts * timeout_secs <= deadline_secs`, use a
[container recipe](#build-and-test-in-separate-containers) with your
client's tests.

To try drafts together, include `"revisions": ["REVISION_ID", ...]` and
optionally `"decisions": ["DECISION_ID", ...]` alongside `base`.
Use the IDs from the [store](storage.md), including any
[mounted workspace checkpoints](mount.md). Litze composes the revisions
and refuses unresolved conflicts. Omit both lists to test the base alone.

For different checks depending on the edits, replace `recipe` with
a [Morrow selector](policies.md). The coordinator includes the selection
record ID in the plan. Changing the script, limits, grants or available
recipes changes the plan ID even when the script picks the same check.

## Choose a worker

For a remote run, install the same `litze-ci` binary version on the worker’s
noninteractive PATH. Configure an SSH alias with a known host key and
noninteractive authentication. Then replace `local` with that alias.

```sh
litze-ci run store job.json ssh:builder
```

The coordinator sends the entire candidate snapshot and recipe over SSH.
Choose a worker allowed to see every file. The worker receives no store
history, policy file or target path. It reads a single request on standard
input and returns a header and the artifact on standard output.

A plan ID covers the format version, candidate ID, canonical snapshot
and recipe. A changed check, fixture, dependency in the snapshot or
container image gives a different ID. Identical files from different
revisions also have different plan IDs. Changing workers keeps the ID.
The worker name travels with the result.

## Stage and promote

Review the plan before approving it. In this example you control the job,
the worker and the destination. Keep the policy outside contributor control.

```sh
jq '{plan, worker:"local", target:"live", previous:"empty"}' plan.json > policy.json
litze-ci stage store job.json policy.json | tee staged.json
litze-ci current live
ticket=$(jq -r .id staged.json)
litze-ci promote policy.json "$ticket"
litze-ci cat live
```

`run` is a preview. Its JSON grants no permission to deploy. `stage` runs
the approved plan on the worker named in the policy. It stores the tested
bytes and prints a ticket. The active ticket stays unchanged. You can skip
the preview and go straight to staging after reviewing the plan.

`target` resolves relative to the policy file. Start with a dedicated
empty directory. Keep it private and separate from the store. To stage
on top of an existing release, set `previous` to the current ticket ID.
Choose the new plan ID explicitly. When you promote, Litze checks the
plan, worker, predecessor and artifact again. If a different release
has gone live, review the new state before staging again.

Try a lost reply. Close the store and repeat the same promotion.

```sh
mv store offline
litze-ci promote policy.json "$ticket" | cmp - staged.json
litze-ci cat live | cmp - http.toml
```

The target stores files under `artifacts/` by content ID and records
under `tickets/` by ticket ID. A ticket binds the artifact, plan, worker
and previous ticket. Writers take a lock and sync the files and directories
before switching `current` with one rename. After a process interruption,
a reader sees the previous or the new file. The next writer cleans up
partial staging files. Keep older artifacts and tickets in place.

## Build and test in separate containers

Use a trusted Linux worker with rootless Podman and a locally installed
image. Put tools and dependencies in that image or in the snapshot.
Litze checks the full image ID and platform on each worker. It never
pulls an image. This example uses a local Alpine image on Linux x86_64.
From the example directory, restore the store and replace the recipe.

```sh
mv offline store
image=$(podman image inspect alpine:3.22 --format '{{.Id}}')
jq --arg image "$image" '.recipe = {
  kind:"container", image:$image, platform:"linux/amd64",
  build:["/bin/cat","http.toml"],
  test:["/usr/bin/awk","-F"," = ",
    "{v[$1]=$2} END {exit v[\"attempts\"]*v[\"timeout_secs\"] > v[\"deadline_secs\"]}",
    "/artifact"]
}' job.json > build.json
litze-ci run store build.json local
```

The build runs in `/src` with the snapshot mounted read-only. Write one
artifact to stdout and logs to stderr. Here the build copies `http.toml`
and the test fails when 3 attempts of `timeout_secs` exceed the 6 s
deadline. A real recipe would build your client and run its tests. A second container sees the same
source and the artifact mounted read-only at `/artifact`. A failing command
stops delivery. Use absolute program paths. Both steps have a writable
temporary directory, no network and a 30-minute limit each. If the
worker dies, Podman can keep running the step for up to 30 minutes
and 30 seconds in total. Temporary files can remain.

## What to trust

- A contributor can send drafts. The operator owns the recipe, approval
  file, worker configuration and target. Keep these out of the submitted
  snapshot. Never run an unreviewed recipe or untrusted code on a trusted
  worker. A container here does not provide hostile-code isolation.
- Use separate accounts or machines for worker and deployment access.
  A worker that lies about a test can return dishonest results. Trust
  comes from the live local process or configured SSH connection.
  Litze cannot authenticate a report someone hands you.
- The policy names an exact plan. If your project advances, update the
  policy before promoting. Litze has no moving branch or automatic
  revocation service. Repeating a build can produce different bytes.
  Verify the staged ticket before promoting it.
- This prototype delivers one file to a local filesystem with reliable
  locks, directory sync and atomic rename. It does not restart services
  or coordinate a fleet. Plans can carry up to 64 MiB of encoded data.
  Artifacts must contain 1 byte to 8 MiB. Old versions stay on disk.

## Repeat the experiments

```sh
cargo test --locked -p litze-ci
mise run delivery-test
LITZE_CI_IMAGE=alpine:3.22 mise run delivery-container-test
LITZE_CI_IMAGE=$(podman image inspect alpine:3.22 --format '{{.Id}}') mise run delivery-test
```

The [coordinator tests](../crates/litze-ci/tests/coordinator.rs) start
separate processes. They reject a visitor’s failing draft, a result embedded
in a job, a changed plan and a different worker. They also show that a
late retry cannot roll back a newer release.

The [recovery tests](../crates/litze-ci/src/delivery/tests.rs) interrupt
setup at two points. They stop a child process at ten more points while
replacing an active release. These cover the artifact, ticket and pointer
writes plus a lost final reply.
Each retry must recover the expected bytes. These tests cover process
exits. They do not simulate a power cut.

The [SSH test](../crates/litze-ci/tests/loopback.sh) needs Linux, Bash,
`jq`, OpenSSH client and server binaries, and a regular user account.
It creates temporary keys and starts a private SSH session over pipes.
It compares the local and remote results, removes the client key and
moves the source store away before promoting twice. We ran this with
both recipe types on one machine. We have yet to test separate hosts.

## How long does verification take?

```sh
cargo build --locked --release -p litze-ci --bin litze-ci --example ci_cost
for run in 1 2 3; do bash crates/litze-ci/tests/loopback.sh cost; done
```

The [benchmark](../crates/litze-ci/examples/ci_cost.rs) uses a snapshot
of 128 text files of 4 KiB each with one changed file. A file recipe
checks two byte sequences in the 4 KiB artifact. Each run has three
warmups and 30 measured samples. The table shows the range of each
statistic over three release runs. Nearest-rank p95 is sample 29 of 30.

| Operation | p50 ms | p95 ms | Max ms |
| --- | ---: | ---: | ---: |
| Freeze plan | 2.606–2.720 | 2.934–4.182 | 3.545–12.165 |
| Local file check | 0.039–0.041 | 0.043–0.056 | 0.053–0.079 |
| SSH file check | 123.530–131.244 | 132.870–140.043 | 135.722–173.193 |
| Stage local result | 7.443–8.539 | 12.321–15.825 | 12.931–20.627 |
| Promote | 2.588–2.857 | 3.387–4.209 | 3.745–6.586 |
| Reopen and retry | 0.348–0.362 | 0.398–0.779 | 0.463–1.159 |

We ran these tests on 20 December 2026 with Rust 1.100.1 and OpenSSH
10.6p2. The machine ran Linux 7.3.6 on an AMD Ryzen 7 PRO 7840U with
Btrfs. The OS page cache was warm. The scheduler chose the CPU.

We timed the Rust library calls. Freezing includes materializing the
composed candidate and encoding it. The local check uses the in-memory
plan. The required text matches at the start of the file. The check for
forbidden text scans all 4 KiB.

The SSH check starts a fresh client, server and worker, sends the full
plan and validates the reply. It includes authentication and pipe I/O.
The coordinator wakes when the worker finishes its reply. Earlier
measurements included up to 50 ms of extra polling delay per request.
The table reports only runs after we removed that delay.

Each sample uses an empty target with no predecessor to verify.
The staging row times only persistence of the local result. The CLI
also loads the store, freezes the plan and runs the check. Staging and
promotion include durable writes. Only the retry includes opening the
target. It confirms the already active ticket.

Initial target setup, composition, key generation, independent result
checks and cleanup fall outside the timers. No container build, network
link or concurrent load was timed. These results earn no
[scale points](distributed-scorecard.md).
