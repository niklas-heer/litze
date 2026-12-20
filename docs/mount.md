# Give each agent a directory

Alice and Bob open the same project in separate directories. Alice saves a
change in her editor. Bob keeps reading the original. They can share a
downloaded file without sharing unsaved work.

**Start with a small project and trusted agents.** The Linux mount supports
regular files and the directories that contain them. It keeps whole files
in memory while you work on them. Keep your original files and give each
workspace its own state directory.

## Try two mounts

You need Linux, access to `/dev/fuse` and `fusermount3`. Run these commands
in Bash from the Litze checkout. The example uses a temporary directory and copies
only the two files you name.

```sh
cargo install --locked --path crates/litze-mount
root=$(mktemp -d)
mkdir "$root"/{store,origin,cache,alice,bob,a,b}
tree=$(litze-mount import "$root/store" "$root/origin" README.md src/lib.rs)
cd "$root"
litze-mount pin alice cache origin "$tree"
litze-mount pin bob cache origin "$tree"
litze-mount mount alice cache origin a &
alice_pid=$!
litze-mount mount bob cache origin b &
bob_pid=$!
```

Wait until both directories show `README.md` before editing. The mount
commands run until you unmount the directories. Run them in the foreground
in separate terminals if you prefer.

```sh
ls -l a b
head -n 3 a/README.md
printf 'My private draft\n' > a/README.md
head -n 3 b/README.md
```

The first read downloads the original README. Bob can read that cached
copy even if the origin disappears. Alice’s draft lives in `alice`. Neither
agent has fetched `src/lib.rs`.

Close open files and leave the mounted directories before unmounting.
Then save Alice’s edits as a revision.

```sh
fusermount3 -u a
fusermount3 -u b
wait "$alice_pid"
wait "$bob_pid"
litze-mount status alice cache
litze-mount checkpoint alice cache store alice-draft
```

The last command prints a revision ID. Pass it to `Store::revision` to
[compose](../README.md) the change with another agent’s work. A checkpoint
leaves the private edits in place. It requires the original snapshot in
the [local store](storage.md). Anyone you [sync](sync.md) that store with
can read the saved revision.

The checkpoint also [holds the revision](collection.md) in this store.
Use `litze-mount held alice cache store` to list Alice's holds. Release
unwanted holds before discarding her state directory.

## Decide what to take offline

A pin saves the file list and tree ID. If someone exports another version
while you browse, your next read still requests the original blob ID.
Pin the new tree in a fresh state directory to switch versions.

```sh
litze-mount status bob cache
litze-mount prefetch bob cache origin src/lib.rs
litze-mount cat bob cache - src/lib.rs > offline.rs
head -n 3 offline.rs
litze-mount mount bob cache - b
```

A dash in place of the origin forces offline reads. Unmount from another
terminal. Omit the file argument to prefetch every visible file. To free a
clean copy, run `litze-mount evict cache BLOB_ID` with an ID from `status`.
Eviction affects all agents sharing that cache. Check availability again
before disconnecting. No automatic eviction policy runs in this prototype.

| State | What a mounted reader sees |
| --- | --- |
| Private draft | The agent’s own bytes, even after eviction and remount |
| Cached original | The verified bytes of the pinned version |
| Uncached original while offline | The name and size remain visible. A read fails with `ENETDOWN`. |
| Deleted or absent file | Lookup fails with `ENOENT`. |

## Read from another machine

On the machine that holds a snapshot, use `litze-mount export STORE ORIGIN TREE`
to populate an existing origin directory. The import command above already
does this. Install the same binary on both machines. The remote account
needs `litze-mount` on its noninteractive PATH. Configure SSH so batch
connections work without prompts.

```sh
remote=ssh://reviewer/srv/litze/origin
mkdir carol c
litze-mount pin carol cache "$remote" "$tree"
litze-mount mount carol cache "$remote" c
```

Each request starts a new SSH command on the host. Pinning asks for one
manifest. A cache miss asks for one whole blob. Only ASCII letters, digits
and `._-/` are allowed in the remote path. You can unmount and reopen
with a different origin that has the same content. No server listens
between requests.

## Limits

- Use separate, non-nested directories. Keep the state directory private.
  Give each agent its own state and mountpoint. Only one process can open
  a state directory at a time. Start with empty state directories.
  Unmount before using `status`, `prefetch`, `cat`, `checkpoint`,
  `hold`, `held` or `unhold` on that state.
- Agents with the same OS account can inspect each other’s state. Share
  an origin or cache only with people allowed to read everything in it.
  The tree ID binds paths, file identities and blob IDs. File sizes come
  from the trusted manifest. A read checks both length and content.
- Use relative UTF-8 paths. You can create files inside existing directories,
  truncate, overwrite, delete and save via a temporary file and rename.
  A checkpoint represents a rename as deletion and creation. There are
  no empty directories, links, executable bits or directory operations.
- The adapter uses direct I/O and limits individual files to 1 GiB. Tools
  requiring memory mapping or build directories may fail. Open handles
  to deleted or replaced files can return `ESTALE`. Flush changes and check
  errors before unmounting. If the last directory sync fails, the edit can
  be visible while its durability is uncertain. Reopen and check the file.
  Unmount with `fusermount3 -u` and check the mount process’s exit status.
  Killing the process can lose buffered writes.
- Finish listing a directory before removing entries from it. A listing
  that spans several requests can skip files if the names change.
  Free space reflects the filesystem holding the private state. A shared
  cache on another disk can run out of space independently.
- Full manifests, in-memory private edits and whole-file reads make this
  a tool for small projects. We [measured two mounts](scale-io.md#linux-mounts)
  on 100,000 paths with 1,000 distinct blobs. Concurrent remote load and
  wide-area latency remain unmeasured.

## How we tested it

```sh
cargo test --locked -p litze-mount
mise run mount-test
LITZE_MOUNT_SEEDS=100 cargo test --release --locked -p litze-mount --test model
```

The [kernel tests](../crates/litze-mount/tests/client.rs) use real Linux
mounts. They run separately because CI workers may lack FUSE access.
Both agents list the same tree before and after the origin changes.
They edit the same file in separate mounts, evict the original, remount
offline and verify both drafts. A second test writes through two mounts
in parallel, calls `fsync` and composes both checkpoints in either order.

Other tests check free space, directory links and closing a reader after
an editor replaces its file. One blocks creation of the private content
directory, tries to truncate a file and removes the obstruction. The file
must keep its original bytes both immediately and after unmounting.
The [adapter tests](../crates/litze-mount/src/fuse/view.rs) also append
an unsaved draft and try to shrink the file to its original length.
If that operation fails before it takes effect, the draft must survive. A successful unmount requires
both `fusermount3` and the mount process to exit cleanly.

The [model test](../crates/litze-mount/tests/model.rs) keeps independent
full copies for two agents. Each seed chooses 32 actions including edits,
reads, origin updates and cache eviction. After every action it reopens
both workspaces offline. It compares their names, sizes, readable bytes,
expected misses and composed checkpoints with the full copies. A run of
100 seeds covered 3,200 actions.

We also tried an isolated OpenSSH session on one Linux machine. Pinning
fetched the manifest alone. A read over the mount fetched just the requested
file. A private edit survived unmount and a corrupt remote blob produced
an error. We have yet to test the mount with an origin on another machine.

## Local performance

Build once, then run each workload three times.

```sh
cargo build --release --locked -p litze-mount --example mount_cost --bin litze-mount --test client
for run in 1 2 3; do
  target/release/examples/mount_cost scratch
  mise run fuse-cost
done
```

We measured on 20 December 2026 with Rust 1.100.1. The machine ran
Linux 7.3.6 on x86_64 with Btrfs and an AMD Ryzen 7 PRO 7840U. The origin was a local
directory. The OS page cache was warm. The scheduler chose the CPU.
Each run used three warmups and 30 timed operations per row. Times are
in microseconds. The ranges span the three runs’ individual results.
The nearest-rank p95 is observation 29 of 30.

| Operation | p50 µs | p95 µs | Max µs |
| --- | ---: | ---: | ---: |
| Rust API, list 128 names and sizes | 54.3–59.7 | 62.6–80.4 | 70.8–110.0 |
| Rust API, first read | 2,400.5–2,507.5 | 2,621.3–4,610.4 | 2,693.3–6,565.9 |
| Rust API, second agent reads cached file | 42.5–48.1 | 56.3–73.9 | 56.9–1,389.5 |
| Rust API, first private write | 5,490.6–5,687.4 | 5,968.5–13,921.7 | 6,105.3–22,773.7 |
| Linux mount, first read | 2,244.8–2,533.9 | 2,381.2–2,754.7 | 2,434.6–2,803.8 |
| Linux mount, second agent reads cached file | 256.1–296.9 | 353.2–1,156.8 | 357.7–2,092.6 |

The [API measurement](../crates/litze-mount/examples/mount_cost.rs) starts
each trial with two fresh workspaces and an empty shared cache. The
snapshot contains 128 distinct 4 KiB files of pseudorandom bytes. Listing fetches no contents.
The first read fetches one file, verifies it and saves it to disk. The
other agent reads it without fetching. We time the first private write
to a fresh workspace. This includes creating the private content directory.
The five sync calls cover its parent, the content file and its directory,
then the index file and its directory. Setup, validation of results, reopening
and cleanup happen outside the timers.

The [Linux measurement](../crates/litze-mount/tests/client.rs) uses two
long-lived mounts and 33 different 4 KiB files plus three fixture files.
Each measured file repeats a single byte, which makes it easy to compress.
Before each pair of reads, the offline mount checks that the file is
uncached. This primes its inode lookup and wakes the mount process.
We then time `std::fs::read` on the connected mount and again
on the offline mount. This includes opening, reading and closing the file.
The mounts share a growing cache. The offline probe, mount setup and
content comparisons fall outside the timers.

The slowest first private write took 22.8 ms. In one run, the second
agent waited 2.1 ms for a cached file through the mount. A warm cache
saves a download, but it doesn’t guarantee a short wait.

The fixtures differ. Subtracting these rows would give a misleading
estimate of FUSE overhead. Neither workload measures network transfer
or earns [scale points](distributed-scorecard.md). We didn’t time mounted
writes, directory listings through FUSE, cold disk reads, larger files
or multiple agents reading simultaneously.
