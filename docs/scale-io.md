# Storage, mounted files and synchronization at 100,000 paths

A Mac sent a 121.9 MB snapshot to a Linux laptop over SSH in 3.85 to
8.05 seconds. Exchanging two 1 KiB edits took 2.96 to 3.39 seconds.
Even when the stores matched, a retry took just over a second.
Both peers still validated the full snapshot.

The [million-file experiment](scale.md) measured lookups in memory.
Here we also measured how long it takes to save a snapshot on disk
and browse it in two Linux mounts. These experiments add no points
to the [distributed scorecard](distributed-scorecard.md).

## Results on 20 December 2026

We used [revision 36814a6](https://github.com/niklas-heer/litze/tree/36814a62494e72d8344c92681974618fea826fe7)
for all reported runs. The [JSON records](scale-io-runs.jsonl) contain
the raw timings in nanoseconds. We ran storage and mounts three times
each on Linux. We also ran three sync sessions over local pipes and
three over SSH. We excluded an earlier local trial, then repeated it
with stricter mount readiness checks and a separate peer startup timer.

Each range spans three runs. For operations with one sample per run,
we show the range of those times. For repeated operations, we compute
each statistic within a run first. We use nearest-rank percentiles.
In sorted order, p50 is the third of five samples or the 15th of 30.
We show p95 only for 30 samples, where it is the 29th value.

The Linux laptop had an AMD Ryzen 7 PRO 7840U with eight cores,
30 GiB of RAM and Btrfs. It ran Linux 7.3.6-17-omarchy, `fusermount3` 3.18.3
and OpenSSH 10.6p2. Rust and Cargo were both 1.100.1.

The SSH client was an Apple M4 MacBook Air with 10 cores, 24 GiB of
RAM and APFS. It ran macOS 27.0 on Arm with OpenSSH 10.3p1 and the
same Rust and Cargo versions as the Linux peer. Both machines ran
the same release example. The Mac’s SSH client had compression off.
`scale_sync` leaves that setting to the client.

A direct LAN connection timed out before authentication and produced
no measurement. The SSH runs used the laptops’ existing private mesh.
We did not establish whether the mesh relayed traffic. Local pipes use
two processes on the Linux laptop. The SSH runs change both the client
hardware and the transport, so subtracting their times cannot isolate
the cost of the network.

### Storage and recovery

| Operation | Samples per run | Single time or p50 (ms) | Maximum (ms) |
| --- | ---: | ---: | ---: |
| Save snapshot | 1 | 319.504–385.739 |  |
| Save one revision | 5 | 404.035–516.625 | 429.957–646.044 |
| Read one revision | 5 | 373.911–468.573 | 383.754–552.099 |
| Publish a checked candidate | 5 | 489.116–577.860 | 539.053–733.209 |
| Reopen and rebuild | 5 | 668.433–831.161 | 675.826–963.479 |

The store held 11 records totaling 121,909,946 bytes. The base snapshot
alone accounted for 121,900,096 of those bytes. Saving one revision
took longer at the median in each run than writing the initial snapshot.
The [store](../crates/litze-store/src/store.rs) loads the full base
and replays the change before saving it. A revision read also loads
the base. Rebuilding the index shares a decoded base across records
but reconstructs the tree for each release.

### Linux mounts

| Operation | Samples per run | Single time or p50 (ms) | p95 (ms) | Maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Build the snapshot in memory | 1 | 414.586–420.899 |  |  |
| Publish the origin | 1 | 1,712.874–2,671.788 |  |  |
| Pin A | 1 | 297.946–353.163 |  |  |
| Pin B | 1 | 305.389–414.418 |  |  |
| Start A with the origin | 1 | 130.459–199.698 |  |  |
| Start B offline | 1 | 127.691–198.184 |  |  |
| List and sort A | 1 | 97.606–218.062 |  |  |
| List and sort B | 1 | 91.714–190.601 |  |  |
| Read uncached on A | 30 | 1.567–1.926 | 1.869–2.885 | 3.248–10.620 |
| Read cached on B | 30 | 0.101–0.150 | 0.126–0.192 | 0.183–0.238 |
| Overwrite and sync on A | 5 | 15.328–24.984 |  | 18.670–29.963 |
| Unmount A | 1 | 23.632–39.564 |  |  |
| Unmount B | 1 | 23.602–36.430 |  |  |
| Reopen A offline | 1 | 131.892–152.839 |  |  |
| Reopen B offline | 1 | 129.101–147.112 |  |  |

Both mounts listed all 100,000 files without fetching content.
One uncached offline read returned `ENETDOWN`. The online reads
then filled exactly 30 cache entries. All 30 offline reads matched
the originals. Five private edits survived the offline remount.
The second workspace and paths with the same original blob kept
their original contents.

The slowest first read took 10.620 ms. First reads include fetching
from a local directory, verifying the contents and syncing the cache.
The offline mount reads and verifies the cached file. A private edit
also updates durable workspace state. The [mount](../crates/litze-mount/src/fuse/view.rs)
rebuilds its set of visible paths after each save, even when the
filename stays the same.

### Synchronization

| Transport | Operation | Payload bytes | Run 1 (s) | Run 2 (s) | Run 3 (s) |
| --- | --- | ---: | ---: | ---: | ---: |
| Pipes | Start peer | n/a | 0.0040 | 0.0086 | 0.0089 |
| Pipes | Send snapshot | 121,900,096 | 2.9960 | 2.5302 | 2.4850 |
| Pipes | One edit each | 3,030 | 3.7517 | 3.7442 | 3.7250 |
| Pipes | Retry | 0 | 1.3986 | 1.3807 | 1.3472 |
| SSH | Start peer | n/a | 0.1350 | 0.1375 | 0.1392 |
| SSH | Send snapshot | 121,900,096 | 5.3064 | 8.0518 | 3.8512 |
| SSH | One edit each | 3,030 | 3.3942 | 3.0252 | 2.9554 |
| SSH | Retry | 0 | 1.0614 | 1.0786 | 1.0407 |

Each pair of edits moved only 3,030 bytes of record data. Each retry
moved zero. The peers still exchanged inventories and checked that
they held the same snapshot and both revisions. The [inventory check](../crates/litze-store/src/store/transfer.rs)
validates every record, including the full snapshot. Small transfers
also pay for loading the base during revision export and import.
The byte counts exclude inventories, framing and transport overhead.

These runs cover one large snapshot with a short history. They leave
long histories, simultaneous clients, remote mounts, remote CI workers
and wide-area networks unmeasured.

## Workload

All three programs use the [same tree](../examples/support/large.rs).
It has 100 directories with 1,000 files of 1 KiB each. Each directory
repeats the same 1,000 distinct contents. This gives us 100,000 paths
and 102,400,000 bytes of file content. The mount origin can store those
contents in just 1,000 blobs. The disk store encodes the content of
every path in a single snapshot record. A tree with 100,000 distinct
blobs would cost more to publish to the mount origin.

Run each release binary three times in a fresh process. Keep the OS
page cache warm and leave scheduling to the OS. Use new directories
for every run. Include the first operation and keep every sample.
A failure to validate the results invalidates the run. Report all
three runs, with nearest-rank p50 and the maximum for each series.
For 30 samples, report the 15th sorted value as p50 and the 29th as p95.

- [Storage](../crates/litze-store/examples/scale_store.rs) saves the
  snapshot once. Five independent revisions each replace one file.
  Time each write, read and publication. Run the checks outside the
  publication timer. Restore each release through a new handle and
  compare the evidence. Finally, open the store and rebuild its index
  five times.
- [Mounts](../crates/litze-mount/examples/scale_mount.rs) share an
  initially empty cache. Both pin the manifest. Only the first mount
  can fetch content. Walk both trees through the kernel with `read_dir`,
  check entry types and sort names without requesting metadata for
  each file. Confirm that the cache stays empty. Read 30 different
  blobs through the first mount and read those files again offline
  through the second. Overwrite five cached files in place. Include
  open, write, sync and close in each timing. Check both workspaces
  and other paths with the same original content after remounting offline.
  Mount times start at process launch and include manifest validation.
  We check readiness every millisecond by reading the device number.
- [Synchronization](../crates/litze-sync/examples/scale_sync.rs) starts
  with a snapshot on the client and an empty peer. Send the snapshot,
  make one independent edit on each side and exchange the two revisions.
  Repeat with identical stores. Check both stores and count record
  payload bytes. Use the same sequence over local pipes and SSH.

The client records the time from process launch to the peer’s greeting.
This includes the SSH connection when using a remote peer. It then
times each call to `litze_sync::sync` over that same connection.
The peer signals readiness after setup. It waits for the client to
finish before checking results. The three timings exclude setup,
creating edits and checking both stores after each exchange. The
protocol still validates inventories and incoming records inside
the timer. Each invocation of the ordinary `litze-sync ssh` command
opens a new connection.

## Repeat the local runs

On Linux, use a checkout with Rust, mise, access to `/dev/fuse` and
`fusermount3`. Run from the repository root. Allow space for the
release build and temporary copies of the tree. If you interrupt a
mount run, check for remaining mounts under `scratch/` and unmount
them with `fusermount3 -u` before removing temporary directories.

```sh
mkdir -p scratch
mise run check
mise run scale-io > scratch/scale-io.jsonl
```

## Repeat the two-machine runs

Use two trusted machines and a working SSH alias with a verified host
key. Build the same commit on both. On the peer, put the release
example on the noninteractive PATH. The remote command is always
`scale_sync serve`. The process needs a writable working directory
for temporary files. Use an account that can run the benchmark with
batch authentication.

On the client, set `Compression no` for the benchmark alias to match
these runs. Check that `ssh -G reviewer` reports `compression no`,
substituting your alias for `reviewer`.

```sh
# On the peer
cargo build --release --locked -p litze-sync --example scale_sync
# If ~/.local/bin is on the remote PATH
mkdir -p ~/.local/bin
install -m 755 target/release/examples/scale_sync ~/.local/bin/scale_sync
# On the client, replace reviewer with your SSH alias
mkdir -p scratch
LITZE_PEER=reviewer mise run scale-peer > scratch/scale-peer.jsonl
```

The benchmark creates synthetic data on both machines. It takes no
store paths and leaves existing Litze stores alone.
