![Litze. Three bundles of fine strands weave into a single cable.](site/litze.png)

# Litze

**Never think about version control again.**

Try your edits with a coding agent’s latest fix. Litze lets you test
them together before you merge, while both of you keep working.

Litze is an experimental Rust library. You can try changes in memory or
save drafts and checked releases to disk and [share them over SSH](docs/sync.md).
Litze works without Git.

## Why did the warehouse ship the same order twice?

A customer orders one book. The warehouse packs it, but the reply never
reaches the shop. The shop can safely resend the order because the
warehouse ignores shipment IDs it’s already seen.

Two agents start from the same snapshot and edit different files.

- **Delivery** tells the shop to retry once if the reply gets lost.
- **Logging** gives every request a fresh ID so you can trace it in the logs.

Each change passes the “one box per order” test. The files merge cleanly.
**Together, the changes ship two boxes.** The shop uses the same ID for
logs and shipments, so the retry looks like a new order.

Keep the delivery change and ask the logging agent to try a separate
trace ID. With Litze you can test both versions against the same delivery
change. Neither agent has to stop working or undo an edit.

[Try the fix in your browser](https://litze.nheer.io/#demo) or run the
[warehouse example](examples/warehouse.rs) from this checkout.

```sh
cargo run --locked --example warehouse
```

```text
Retry alone              PASS  1 box for order 42
Tracing alone            PASS  1 box for order 42
Retry + tracing          FAIL  2 boxes for order 42
Retry + revised tracing  PASS  1 box for order 42
```

You choose which edits to combine and supply the test. Litze ties the
result to the exact combination it checked. You can accept the last
combination and still inspect the one that failed.

## Why “Litze”?

In German, a [*Litze*](https://www.duden.de/rechtschreibung/Litze)
(pronounced **LIT-suh**) is a flexible wire made of many fine strands.
Follow any color through the braid in the header and you can see where
it came from. Each contributor’s edits stay separate in the same way.
You choose which strands to bring together for a test.

## Use the library

1. Create a `Snapshot` from paths and bytes. Call `fork` once per contributor.
2. Write to each private workspace and call `change` to freeze its edits.
3. Call `compose` with the revisions you want to try. If one agent moves a
   file and another edits it, the edit follows the file to its new path.
4. Call `candidate.check(&[&rule])`. Inspect the result with `verdict()`.
   Calling `accept()` on that result produces the exact snapshot tested
   if at least one check ran and all passed.

When two changes conflict, you can pick a side and reuse that decision
while trying unrelated edits. If either participant submits a new revision,
you have to decide again. A candidate’s ID includes the revisions you chose,
so two candidates with identical files can have distinct histories.

Each conflict has an ID, even when two conflicts share a path. You can
usually pick a contributor with `Conflict::choose`. If one contributor
has two files competing for the same path, use `choose_file` with the
file ID. The [JSON interface](docs/cli.md#resolve-a-conflict) gives you
the complete choices to send back.

## Which changes broke the test?

With ten edits there are 1,024 possible combinations. Give Litze a check and
a budget. It tests selections of edits, including the base when the budget
allows. An incomplete search tells you what remains unknown.

Try the [agent CLI](docs/cli.md) on two changes to a retry policy and one
to the docs. Each policy change fits a six-second deadline on its own.

```sh
cargo build --locked
target/debug/litze example | target/debug/litze diagnose --budget 8 --json
```

Look at `minimal_failing`. Agents A and B together make the request take
up to nine seconds. The two entries in `largest_passing` show you can
keep the docs with either change. Try a budget of three and check
`untested` to see how much of the search remains.

## What if Litze loses the reply?

Tracing wants to identify a shipment by request ID. Delivery wants the
order ID so that a retry still means one box. You choose Delivery and
publish the checked result. Then the process stops before you see a reply.

Run the [recovery example](crates/litze-store/examples/recover.rs) to
discard that reply, reopen the store and repeat the request.

```sh
cargo run --locked -p litze-store --example recover
```

You get one release. Both drafts are still readable, and the saved check
result belongs to the combination you chose. The [local store](docs/storage.md)
also has tests that stop a real process during each step of the write.

## Can I remove an old draft?

Run `litze-mount gc STORE REVISION` to preview collection. A reviewer
can [hold an older revision](docs/collection.md) while the author keeps
editing. Litze also keeps every draft that a saved decision or release
needs. Only `--apply` removes eligible drafts.

## What if both agents worked offline?

Delivery and Tracing save their drafts on separate machines. When they
reconnect, the reviewer gets both versions. After review, each agent gets
the same checked release. If the connection drops, run the exchange again.
Litze sends only the records the other side still needs.

Try it with three temporary stores on one machine.

```sh
cargo run --locked -p litze-sync --example offline
```

The [sync guide](docs/sync.md) shows how to connect over SSH. **Both peers
can read every draft and supply releases.** Give private work its own store.

## Give each agent a directory

On Linux, two agents can [mount the same snapshot](docs/mount.md) in
separate directories. Alice opens a file and starts editing. Bob gets the
original bytes from their shared cache. Neither agent sees the other’s
edits until they choose to share a revision.

You can list the entire snapshot without downloading a single file.
Prefetch the files you’ll need offline. If you miss one, a read reports
that the network is down. The file stays in the listing.

To run the two-agent tests on Linux with `/dev/fuse` and `fusermount3`,
use `mise run mount-test`.

## Choose checks from the edits

An agent fixes the guide. Another changes how the warehouse handles
shipment retries. Litze can run a basic check for the guide and require
the order ID check whenever routing changes. If that check fails, you
can keep the guide and send the routing change back for a fix.

Run `mise run policy-demo` to see the [Morrow script](crates/litze-ci/examples/routing.mr)
choose a check and replay its decision offline. The [policy guide](docs/policies.md)
shows how to grant access to specific facts and limit script execution.

## Ship what passed

The build worker goes offline after testing the new warehouse routing
rule. You can still put the exact file it tested into service. A retry
after a lost reply confirms which version is live.

```sh
cargo run --locked -p litze-ci --example delivery
```

[Run the same plan locally or over SSH](docs/delivery.md). Check a file
directly or build and test in separate containers. The operator chooses
the plan, worker and destination. Contributors can submit changes without
getting permission to deploy them.

## Scope

The core library shares snapshots in memory. Give agents separate OS accounts
if you need to restrict access to their work.
Litze compares whole files. The optional `litze-store` crate targets trusted
local directories on Linux and macOS. The `litze` CLI remains stateless.
The separate `litze-sync` command exchanges whole stores while writers
are idle. The Linux mount supports regular files and implicit directories.
It buffers whole files. Delivery targets one file in a trusted local
directory. Container builds require Linux and rootless Podman.
Morrow can choose one check from a trusted registry. Multi-machine
deployments are still a proposal.

The [prototype scorecard](docs/scorecard.md) and [benchmarks](docs/performance.md)
cover in-memory work. The [design proposal](docs/vision.md) describes
shared components and future checks. The [distributed scorecard](docs/distributed-scorecard.md)
records 20 experiments on one machine. The [scale measurements](docs/scale.md)
cover a million-file tree, 100 active workspaces and diagnosis with Cargo.
The [100,000-file experiments](docs/scale-io.md) exercise disk storage,
Linux mounts and synchronization between a Mac and a Linux laptop.

## Development

The default workspace build uses Rust 1.97 or newer for Morrow.
Use `cargo test --locked --workspace --no-default-features` on Rust
1.85 to test the workspace without the script runtime.

```sh
cargo fmt --all -- --check
cargo check --workspace --locked --all-targets --all-features
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
cargo test --workspace --locked --all-features
cargo run --locked --quiet -- demo
cargo run --locked --quiet --example warehouse
cargo run --locked --quiet -p litze-store --example recover
cargo run --locked --quiet -p litze-sync --example offline
cargo run --locked --quiet -p litze-ci --example delivery
cargo run --locked --quiet -p litze-ci --example policy
```

With [mise](https://mise.jdx.dev/), run `mise install` and `mise run check`
for those same steps. Run `mise run ci` with a container engine for the
Linux Dagger job. Use `mise run score` on Linux to measure composition
and retained memory. Run `mise run scale` on Linux to repeat the three
scale experiments. Use `mise run scale-io` for storage, mounts and
local sync. Run `mise run verification-cost` to time diagnosis
and the steps from private edits to an accepted snapshot. Use
`mise run storage-cost` to measure local writes and recovery, and
`mise run gc-cost` to measure draft collection. Run
`mise run sync-cost` to measure a small TCP exchange on one machine.
Use `mise run mount-cost` for the workspace API and `mise run fuse-cost`
for reads through a pair of Linux mounts. Run `mise run delivery-test`
for a private SSH session and `mise run delivery-ssh-cost` to time it.

[MIT license](LICENSE)
