# <img src="site/mark.svg" alt="" width="34" height="34"> Litze

**Try two agents’ changes together while the others keep working.**

You’ve got three agents adding search to an app. One is building the API,
one the panel, one the keyboard shortcuts. You want to run the panel
against the API now. The shortcuts can wait. And the icon you want is
already in another repository.

Git worktrees give each agent a place to edit. You still have to figure
out which drafts to bring together, how to try them and which versions
you actually saw. Litze is an experimental version control toolkit for
that part of the day.

Litze lets you freeze a selection of edits without asking everyone for
a commit. Try another combination while the first one stays available.
An agent’s next edit stays in its own workspace.

[Try the interactive demo](https://litze.nheer.io/#demo) ·
[Documentation](https://litze.nheer.io/docs/) ·
[Vision](docs/vision.md) · [Download preview 2](docs/desktop.md#download-preview-2)

## Download Litze Desktop

**[Linux x86_64](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.2/litze-0.1.0-preview.2-linux-x86_64.tar.gz)** ·
**[macOS Apple Silicon](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.2/Litze-0.1.0-preview.2-macos-arm64.zip)** ·
[Installation and checksums](docs/desktop.md#download-preview-2)

Preview 2 includes the desktop app and its matching CLI. You need Git.
Linux requires glibc 2.35 or newer and Vulkan. The Mac build requires
macOS 14 or newer. It has an ad hoc signature and Apple hasn’t notarized
it, so macOS may block it.

Open **New session** and choose a small Git project you trust.
Give each coding agent a directory. When the API and panel are ready,
select both agents and freeze a review. The [desktop guide](docs/desktop.md)
also shows how to [run the search demo from source](docs/desktop.md#run-the-three-agent-demo).

[![Litze Desktop showing the frozen search patch, a borrowed icon and a newer API draft](site/desktop.png)](docs/desktop.md)

## Give each agent a directory

Try [v0.1.0-preview.2](https://github.com/niklas-heer/litze/releases/tag/v0.1.0-preview.2)
on Linux or macOS with Git and Rust. Start with the [agents example](examples/agents.rs).
It creates two temporary repositories, makes the three agents’ edits,
builds the search app and checks which files come back.

```sh
git clone --branch v0.1.0-preview.2 https://github.com/niklas-heer/litze.git
cd litze
cargo build --locked --bin litze
cargo run --locked --example agents
```

Look for `(changed since)` next to `api`. The app ran with the first draft.
The example checks that you got that draft back while the newer one
stayed in the agent’s directory.

For your own project, [install Litze](docs/release.md)
and run this from the root of a small Git checkout.

```sh
litze start ../search api ui shortcuts
```

Point your coding agents at `../search/api`, `../search/ui` and
`../search/shortcuts`. Each gets a copy of the last commit. Your local
edits stay in your checkout. The agents just save files.

## Try the panel with the API

```sh
litze status ../search
litze try ../search first api ui
litze diff ../search first
```

Ask those two agents to pause writes while `try` takes the snapshot.
Open **`../search/reviews/first`** and run the app there. The shortcuts
are still in progress, so you left them out. The API agent can change
the response format again while you look at the first version.
Run `litze status ../search` again. The review now marks the API draft
as `(changed since)` so you can see exactly who moved on.

## When two agents edit the same line

The [search example](examples/agents.rs) starts with
`limit: 0, icon: false` in `src/main.rs`. The API agent sets the limit
to two results. The UI agent enables the icon. Litze reports the shared
file and combines both edits when you freeze the review.

```diff
-const VIEW: panel::View = panel::View { limit: 0, icon: false };
+const VIEW: panel::View = panel::View { limit: 2, icon: true };
```

If both agents choose different limits, Litze stops. You can
[inspect each draft](docs/agents.md#combine-edits-on-the-same-line)
and ask one agent to revise it.

## Check one letter in a live draft

Run `litze diff ../search --agent shortcuts --edits`.
The example shows the entire change to the shortcut hint.

```text
modified src/keys.rs
  2:22 → 2:22  "F" → "K"
```

The hint now says `Ctrl+K`. The binding hasn't changed. Leave that draft
out while you review the panel. Use `litze diff ../search first --edits`
for a saved review or [get the exact ranges as JSON](docs/agents.md#see-the-exact-text-that-changed).

## Bring in the icon

Suppose you have a design system checked out next to your app. Try
the current drafts with one file from that project’s latest commit.

```sh
litze try ../search with-icon api ui \
  --from ../design-system icons/search.svg assets/search.svg
```

Open `../search/reviews/with-icon`. This review has the icon **and**
any changes the API and UI agents made since `first`. Both versions
are available side by side.

Prefer the original? Back in your project, take just that version.

```sh
litze apply ../search first
git status --short
```

You get unstaged changes. Your other local edits, the newer API draft
and the shortcuts stay where they were. You still decide what to commit.

[Read the workspace guide](docs/agents.md) before trying this on real work.
The preview uses full copies of regular files. It requires a stable
checkout during apply.

## Keep the next draft after a commit

Suppose you committed `first` and the API agent already added
pagination. Pause all three agents and run these commands from the original
checkout.

```sh
litze advance ../search ../next --after first
litze status ../next
```

The API agent keeps pagination. The shortcuts agent gets the new API and
panel alongside its unfinished work. Point the agents at their directories
under `../next`. You can still open the old reviews under `../search`.

If a process stops partway through apply, [finish the interrupted review](docs/agents.md#finish-an-interrupted-apply)
before moving on.

## How the Rust library works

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

Use `compose_text` to combine independent text edits like
the workspace commands do. When it merges text, the candidate ID also
covers the merged output. `replay_text` checks saved results against
that ID, even if the merge rules have changed. The original `compose`,
explicit decisions, JSON composition and store releases retain their
whole-file rules.

In German, a *Litze* (LIT-suh) is a flexible wire made of fine strands.
You can follow each strand through the braid. Litze keeps each contributor’s
revision identifiable even when you test several together.

The [runnable Rust example](examples/review.rs) tests two revisions
while a newer edit stays private. The [JSON interface](docs/cli.md)
can also [isolate edits that fail together](docs/cli.md#diagnose).

## What you can use today

The [developer preview](docs/release.md) covers the Rust library, the
`litze` command and the experimental desktop app. The other crates are
experiments you can build separately.
Keep your existing Git repository as the project history.

| Component | Try it | Boundary |
| --- | --- | --- |
| [litze workspaces](docs/agents.md) | Try selected agents’ edits together | Local Git repositories, one pinned base, trusted agents. |
| [litze JSON commands](docs/cli.md) | Compose edits and diagnose failures | Built-in checks on UTF-8 files. Use the Rust library for custom checks. |
| [litze-store](docs/storage.md) | Save drafts and recover a checked release | Rust library for trusted local directories on Linux and macOS. |
| [litze-sync](docs/sync.md) | Exchange missing records locally or over SSH | Peers can read every saved draft. Pause writers during sync. |
| [litze-mount](docs/mount.md) | Open two directories on one snapshot and [hold a draft](docs/collection.md) | Linux FUSE, regular files, whole-file reads and private edits. |
| [litze-ci](docs/delivery.md) | [Select checks](docs/policies.md), run a plan and promote its tested artifact | Trusted workers and one local artifact. Container builds require rootless Podman on Linux. |

The [vision](docs/vision.md) is to try a teammate’s checkpoint with your
own edits directly from the editor. Today you choose the agents by name
and open the review directory yourself.

## Evidence and limits

The [core experiments](docs/scorecard.md) cover conflict handling and
diagnosis. The [distributed experiments](docs/distributed-scorecard.md)
cover recovery, trusted peers and verification. We measured a
[million-file tree in memory](docs/scale.md) and
[100,000 paths on disk, through Linux mounts and between two machines](docs/scale-io.md).
Those runs used short histories. We haven’t measured a team working
against years of changes.

## Development

Use Git and Rust 1.97 or newer for the default build with Morrow.
The checkout pins a tested version. With [mise](https://mise.jdx.dev/),
run `mise install` and `mise run check`. Run `mise run ci` with a
container engine for the Linux Dagger job. To check a temporary install
and run the agent example against it, use `mise run preview-check`. Run `mise run desktop-check` for the native app.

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

For native release builds, see [Build Litze Desktop downloads](packaging/README.md).

### Website

Edit the [homepage](site/index.html) or a guide in [docs](docs/).
`mise run site-check` runs the three-agent CLI example, checks
links and builds the [searchable manual](https://litze.nheer.io/docs/)
in `scratch/site`. The [generator](tools/site) runs separately from the
Rust library.
Maintainers can run `mise run site-deploy` with Node.js
and an authenticated Wrangler session to update the live site.

[MIT license](LICENSE)
