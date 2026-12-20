# Storage, mounted files and synchronization at 100,000 paths

The [million-file experiment](scale.md) measured lookups in memory.
Here we measure how long it takes to save a snapshot, browse it in two
Linux mounts and share it with another machine. These experiments add
no points to the [distributed scorecard](distributed-scorecard.md).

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
three runs, with the median and maximum for short series. For series
of 30 samples also report the 29th observation in sorted order as p95.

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
