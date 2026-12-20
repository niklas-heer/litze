# Bring offline work back together

Two agents change the HTTP client timeout while offline. Draft
`timeout-2s` sets `timeout_secs = 2`. Draft `timeout-3s` sets
`timeout_secs = 3`. When they reconnect, a reviewer can see both drafts,
choose `timeout-2s` and check that 3 attempts of 2 s fit the 6 s
deadline. Both agents get that release and keep both drafts.

Run `mise run sync-demo` or use Cargo from the checkout.

```sh
cargo run --locked -p litze-sync --example offline
```

The [example](../crates/litze-sync/examples/offline.rs) uses three temporary
directories and TCP on this machine. It reopens each copy, checks the
release and reconnects once more. On that last exchange the peers still
compare inventories, but send no records.

## Share a store

**Both peers can read every saved draft and supply releases.** Give each
audience a dedicated store. Keep private work elsewhere. Use this prototype
only when you trust both peers to publish. Stop other writers on both sides
for the whole exchange. The shared store lock prevents collection during
sync. Other writers can still add records.

[Workspace holds](collection.md) stay local. If one peer collects a draft
and the other keeps it, the next exchange restores it to both stores.

Install the same checkout on both machines. Make sure the remote account
can run `litze-sync` in a noninteractive SSH session.

```sh
cargo install --locked --path crates/litze-sync
```

Start with a [local store](storage.md) that your Rust program has populated.
Both directories must exist. An empty directory can receive its first copy.
Use the store directory, never your source checkout. In this example, the SSH
host `reviewer` has a store at `/srv/litze/http-client`. Run these commands on
the writer’s machine.

```sh
litze-sync status ./http-client
litze-sync ssh ./http-client reviewer /srv/litze/http-client
litze-sync status ./http-client
```

The command sends and receives records. Use an SSH alias or `user@host`.
The remote path accepts ASCII letters, digits and the characters
`._-/`. The CLI starts `litze-sync serve` over SSH for one exchange.
It leaves no server listening. For two directories on one machine, use
`litze-sync local ./http-client ./review-copy`.

**If the connection drops, run the same command again.** Each side keeps
complete records it already saved. The next exchange starts any interrupted
record from the beginning. You can see one new draft before the rest of
the exchange finishes. Litze never exposes half a draft.

## Find a draft after sync

`litze-sync status ./http-client` prints counts and release IDs. To
find the full revision IDs for a [verification job](delivery.md),
request the inventory as JSON. With `jq`, print one revision ID per line.

```sh
litze-sync status --json ./http-client | jq -r '.revisions[]'
```

The version 1 response has a numeric `version` and four sorted arrays of
IDs. They are `snapshots` (trees), `revisions` (drafts), `decisions`
(conflict choices) and `releases` (checked candidates). Status validates
the whole local store first. A damaged record causes a nonzero exit
and no JSON output. Status doesn’t contact the other machine.

## What success means

1. Each side checks every record and syncs its directory. Only then does
   it send its list of keys. If two releases name the same candidate with different check
   evidence, the exchange stops before moving any records. Both originals
   remain available for inspection.
2. The client uploads missing snapshots, revisions, decisions and releases
   in that order. The receiver checks the bytes, IDs and dependencies.
   It reconstructs a release from its inputs and checks that the result
   and evidence match the manifest. It neither runs the peer’s tests nor
   proves who ran them.
3. The server confirms that the uploads are durable, then sends records
   the client lacks. The client reports success after saving every download.
   The server gets no final receipt for downloads. If a reply goes missing,
   the next inventory tells each side what survived.

The [Rust API](../crates/litze-sync/src/lib.rs) accepts a stream that can
read and write. The caller handles authentication, privacy and timeouts.
[Protocol version 1](../crates/litze-sync/src/protocol.rs) allows 256 MiB
per encoded record, including an entire base snapshot, and 1,048,576 keys
in the combined inventory. It sends full inventories in frames of at most
64 KiB. For on-demand reads of individual files, use a [mounted workspace](mount.md).

## What we tested

```sh
cargo test --locked -p litze-store --test transfer
cargo test --locked -p litze-sync
LITZE_SYNC_ALL_CUTS=1 cargo test --release --locked -p litze-sync --test interruptions -- --nocapture
```

The [TCP tests](../crates/litze-sync/tests/network.rs) use separate disk
stores on one machine. They compare both orders of arrival at a third
store, cut uploads at 16 positions and cut a download halfway through the
release after a successful upload. The retry downloads only the release.
When two peers disagree about the evidence for one candidate, even
unrelated drafts stay put.

Another test stops the server process one byte short of its reply. The
test reads the release from disk before restarting the server. Retrying
sends no records. Both drafts, the decision and the original evidence
survive, with exactly one release.

The [stream replay](../crates/litze-sync/tests/interruptions.rs) uses
in-memory stores. The full run cut the example stream at all 1,503 upload
and 1,524 download positions. Every receiver held only complete records
and every retry recovered the missing ones. A separate local OpenSSH
smoke test copied five records byte for byte and transferred none on retry.
In a [separate measurement](scale-io.md#synchronization), a Mac sent a
100,000-file snapshot to a Linux laptop over SSH. The two machines
then exchanged one revision each. Retrying transferred no records.
We have yet to measure a wide-area connection.

## What a small exchange costs

Build once, then run the [measurement](../crates/litze-sync/examples/sync_cost.rs)
three times on the filesystem you want to measure.

```sh
cargo build --locked --release -p litze-sync --example sync_cost
for run in 1 2 3; do target/release/examples/sync_cost scratch; done
```

On 20 December 2026 we used Rust 1.100.1, Linux 7.3.6 on x86_64, an AMD
Ryzen 7 PRO 7840U and Btrfs. TCP stayed on loopback. The page cache was
warm and the OS chose the CPU. Each run used three warmups and 30 timed
trials per row. Each trial started with fresh directories. The snapshot
held 128 files of 1 KiB of repetitive text. Each revision replaced one
file. This workload had no decisions or releases.

| Session | Records exchanged | Payload bytes | Protocol bytes | p50 ms | p95 ms | Max ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Empty peer receives a snapshot and eight revisions | 9 | 167,314 | 168,035 | 29.527–35.550 | 34.281–41.860 | 40.130–165.454 |
| Each peer adds one revision | 2 | 2,978 | 3,801 | 10.597–12.408 | 13.209–15.177 | 13.366–15.258 |
| Both peers already have all 11 records | 0 | 0 | 813 | 3.259–3.899 | 3.907–5.046 | 3.910–5.251 |

Each range spans the three runs’ individual results. The nearest-rank p95
is sample 29 of 30. The slowest initial copy took 165.454 ms in run two.
Protocol bytes include payload, framing and inventories in both directions.
They exclude TCP/IP headers. The CLI reports payload bytes only.

The timer includes starting and joining the server thread, validation,
transfer and durable writes. It excludes opening stores, connecting TCP,
preparing data, checking results and cleanup. We measured no SSH, cold
cache, concurrent writers or large histories. These results earn no
[scale points](distributed-scorecard.md).

Even when both stores match, each peer reads every record and syncs
its directory. The first
copy needs 28 file or directory sync calls. Sending many revisions of one
snapshot also decodes the base repeatedly. Sharing validated bases within
one session is worth measuring before trying larger histories.
