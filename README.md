# <img src="site/mark.svg" alt="" width="34" height="34"> Litze

**Find the edits that break a test together, before you merge.**

Litze is an experimental version control toolkit for developers and coding
agents. Pick revisions from separate workspaces, run a test on the combination
and keep editing while it runs. The result stays tied to the exact revisions
you tested. Nobody has to switch branches or stash unfinished work.

[Try the interactive demo](https://litze.nheer.io/#demo) ·
[Documentation](https://litze.nheer.io/docs/) ·
[Vision](docs/vision.md) · [Release readiness](docs/release.md)

## Two green branches, one failing build

Your CI dashboard gives the build API six seconds to respond. The HTTP
client makes up to two attempts and waits two seconds per attempt.
Two contributors change different files.

```diff
  // retry.rs
- pub const ATTEMPTS: u32 = 2;
+ pub const ATTEMPTS: u32 = 3;

  // timeout.rs
- Duration::from_secs(2)
+ Duration::from_secs(3)
```

Each branch passes. Git can merge the files cleanly. But if the API stops
responding, **the combined client waits nine seconds**. Which change
should you take, and can you try a fix while both people keep working?

With Git, Rust and Cargo installed, run the example.

```sh
git clone https://github.com/niklas-heer/litze.git
cd litze
cargo run --locked --example review
```

The [review example](examples/review.rs) compiles the client with
`rustc --test` for each selection. A [test](examples/review/deadline.rs)
simulates a silent API, so no request leaves your machine.

```text
Allow 3 attempts       PASS  gives up after 6 s
Wait 3 s per attempt   PASS  gives up after 6 s
Both changes           FAIL  gives up after 9 s, request deadline is 6 s
Retry + capped wait    PASS  gives up after 6 s

Accepted snapshot c02087230b0ffcb1, exactly as tested
Still private: the retry agent's next draft (5 attempts)
```

The timeout author [caps each wait](examples/review/timeout_capped.rs)
at the deadline divided by the number of attempts. The example tests that
fix against the original three-attempt revision. The retry author’s new five-attempt draft stays
private. Accepting the result gives you the tree that passed.

## Find the failing pair automatically

Add a third change that edits the docs. Now there are eight ways to select
changes, including the unchanged base. Ask Litze to test all eight.

```sh
cargo build --locked
target/debug/litze example | target/debug/litze diagnose --budget 8 --json
```

The CLI uses a built-in deadline check on two configuration files.
Look for these fields in `diagnosis`.

```json
{
  "complete": true,
  "minimal_failing": [["agent-a", "agent-b"]],
  "largest_passing": [["agent-a", "agent-docs"], ["agent-b", "agent-docs"]]
}
```

You can take the docs and the extra attempt now. Ask the timeout author
for a revision. With a smaller budget, Litze reports which combinations
it hasn’t tested. Unknown results never count as passes.

[Check two actual Git branches](docs/cli.md#review-two-git-branches-without-switching)
without changing your working tree. Git supplies the file contents.
The `litze` command reads JSON and writes JSON. It never creates a commit.

## How it works

1. **Fork a snapshot.** Each contributor starts with the same paths and
   file contents. A private workspace records their edits.
2. **Freeze a revision.** Calling `change()` captures the current edits.
   Later typing leaves that revision intact.
3. **Compose a candidate.** Pick the revisions to try. If one moves a file
   and another edits it, the edit follows the file. If edits conflict,
   [choose a side](docs/cli.md#resolve-a-conflict). Changing either
   revision reopens the decision.
4. **Check and accept.** A candidate’s ID includes its base, selected
   revisions and conflict decisions. `accept()` returns the tested snapshot
   only if at least one check ran and every check passed.

In German, a *Litze* (LIT-suh) is a flexible wire made of fine strands.
You can follow each strand through the braid. Litze keeps each contributor’s
revision identifiable even when you test several together.

## What you can use today

Start with a copy of your work. Litze is available from source. Keep
your existing repository as the authoritative history.

| Component | Try it | Boundary |
| --- | --- | --- |
| [litze](docs/cli.md) | Compose edits and diagnose failures | Rust library with custom checks. Stateless CLI with built-in checks on UTF-8 files. |
| [litze-store](docs/storage.md) | Save drafts and recover a checked release | Rust library for trusted local directories on Linux and macOS. |
| [litze-sync](docs/sync.md) | Exchange missing records locally or over SSH | Peers can read every saved draft. Pause writers during sync. |
| [litze-mount](docs/mount.md) | Open two directories on one snapshot and [hold a draft](docs/collection.md) | Linux FUSE, regular files, whole-file reads and private edits. |
| [litze-ci](docs/delivery.md) | [Select checks](docs/policies.md), run a plan and promote its tested artifact | Trusted workers and one local artifact. Container builds require rootless Podman on Linux. |

The [vision](docs/vision.md) is to try a teammate’s checkpoint with your
own edits directly from the editor. Today you supply the base and edits.
You decide what to put back into your project.

## Evidence and limits

The [core experiments](docs/scorecard.md) cover conflict handling and
diagnosis. The [distributed experiments](docs/distributed-scorecard.md)
cover recovery, trusted peers and verification. We measured a
[million-file tree in memory](docs/scale.md) and
[100,000 paths on disk, through Linux mounts and between two machines](docs/scale-io.md).
Those runs used short histories. We haven’t measured a team working
against years of changes.

## Development

The default workspace build needs Rust 1.97 or newer for Morrow.
The checkout pins a tested version. With [mise](https://mise.jdx.dev/),
run `mise install` and `mise run check`. Run `mise run ci` with a
container engine for the Linux Dagger job.

```sh
cargo fmt --all -- --check
cargo check --workspace --locked --all-targets --all-features
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
cargo test --workspace --locked --all-features
cargo test --locked -p litze-ci --no-default-features
mise run site-check
cargo run --locked --quiet -- demo
cargo run --locked --quiet --example review
cargo run --locked --quiet -p litze-store --example recover
cargo run --locked --quiet -p litze-sync --example offline
cargo run --locked --quiet -p litze-ci --example delivery
cargo run --locked --quiet -p litze-ci --example policy
```

Use `cargo test --locked --workspace --no-default-features` on Rust 1.85
to test without the script runtime. See [mise.toml](mise.toml) for
opt-in kernel tests, SSH checks and performance measurements.

### Website

Edit the [homepage](site/index.html) or a guide in [docs](docs/).
`mise run site-check` compares the interactive demo with the CLI, checks
links and builds the [searchable manual](https://litze.nheer.io/docs/)
in `scratch/site`. The [generator](tools/site) runs separately from the
Rust library. If the example output changes, run `mise run site-demo`
and review the [updated data](site/demo-data.js) before committing.
Maintainers can run `mise run site-deploy` with Node.js
and an authenticated Wrangler session to update the live site.

[MIT license](LICENSE)
