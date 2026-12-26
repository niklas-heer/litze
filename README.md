# <img src="site/mark.svg" alt="" width="34" height="34"> Litze

**Test two agents’ changes together without a temporary commit.**

Pick the drafts you want, leave unfinished work out and test them in a
separate folder. Then apply the exact edits you tested, even if an agent
has already moved on and broken the build.

Litze works alongside Git. Preview 4 is a native desktop app and CLI for
Linux x86_64 and Apple Silicon Macs. You need Git. You don’t need Rust.

[Try the browser demo](https://litze.nheer.io/#demo) ·
[Download preview 4](#download-litze-desktop) ·
[Docs](https://litze.nheer.io/docs/) ·
[Vision](docs/vision.md)

## What Litze adds to Git worktrees

Git worktrees already give each agent a separate checkout. Litze handles
what happens next: saving a combination of uncommitted drafts, running it,
and coming back to it after the agents keep editing.

- **Combine drafts without branch juggling.** Run the API and UI drafts
  together while unfinished work stays out. Borrow a file from another
  local repository’s latest commit if you need it. Litze records the
  commit it came from.
- **Keep the version that passed.** Agents can keep working as soon as
  you save a review. If an agent breaks the build in its next draft,
  Litze flags what changed. It still applies the exact edits you tested,
  as unstaged Git changes.
- **Fewer conflicts, faster review.** Litze combines independent edits on
  the same line. Competing edits stop and name the lines. Character-level
  diffs pinpoint a one-letter change, such as a new shortcut label whose
  key binding nobody changed.
- **Commit what’s ready and keep going.** After you commit in Git,
  `advance` starts a new session from that commit. Litze carries forward
  compatible drafts and flags conflicts.
- **Keep Git and your agents.** Use Litze Desktop or the CLI. Any coding
  agent that edits plain folders works as is. Projects that link
  `CLAUDE.md` to `AGENTS.md` or share a skills folder work too. Git keeps
  your history, and Litze never stages or commits for you.

## Download Litze Desktop

**[Linux x86_64 (.tar.gz)](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.4/litze-0.1.0-preview.4-linux-x86_64.tar.gz)** ·
**[macOS Apple Silicon (.zip)](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.4/Litze-0.1.0-preview.4-macos-arm64.zip)** ·
[Install instructions and checksums](docs/desktop.md#download-preview-4)

Each download contains Litze Desktop and the matching `litze` command.
Both need Git.

- **Linux:** glibc 2.35 or newer, Vulkan, fontconfig and xkbcommon.
  X11 also needs libxkbcommon-x11.
- **macOS:** macOS 14 or newer on Apple Silicon. The app has an ad hoc
  signature and Apple hasn’t notarized it, so macOS may block the first
  launch.

Open **New session**, choose a small Git project you trust and point each
coding agent at its folder. When the API and panel are ready, select both
agents and save a review.

[![Litze Desktop showing the frozen search patch, a borrowed icon and a newer API draft](site/desktop.png)](docs/desktop.md)

## 60-second CLI workflow

Put the bundled `litze` command [on your PATH](docs/desktop.md#start-a-session)
and run each command from the root of your Git checkout. The example
follows three agents adding search to an app: `api`, `ui` and `shortcuts`.

**1. Give each agent a folder.**

```sh
litze start ../search api ui shortcuts
```

Each folder gets a plain copy of your last commit. Point your agents at
`../search/api`, `../search/ui` and `../search/shortcuts`. Your own
uncommitted edits stay in your checkout.

**2. See what changed, down to the letter.**

```sh
litze status ../search
litze diff ../search --agent shortcuts --edits
```

```text
modified src/keys.rs
  2:22 → 2:22  "F" → "K"
```

The shortcut hint now says `Ctrl+K`, but the binding hasn’t changed.
Leave that draft out for now.

**3. Save the drafts you want as a review.**

Pause the API and UI agents while Litze copies their files. The shortcuts
agent keeps working. Include `--from` to bring in a file from another
local repository’s latest commit.

```sh
litze try ../search first api ui \
  --from ../design-system icons/search.svg assets/search.svg
```

Both agents changed one line in `src/main.rs`. Litze combines the two
settings.

```diff
-const VIEW: panel::View = panel::View { limit: 0, icon: false };
+const VIEW: panel::View = panel::View { limit: 2, icon: true };
```

If they had set different limits, Litze would stop and name the lines.
Run your build and tests in `../search/reviews/first`.

**4. Apply the version that passed.**

```sh
litze apply ../search first
git status --short
```

You get the edits from `first` as unstaged changes, even if the API agent
has written a broken draft since. Litze checks `HEAD` and the affected
files before it writes. If an apply stops partway,
`litze recover ../search first` finishes it.

**5. Commit, then keep going.**

After you commit `first`, pause all agents.

```sh
litze advance ../search ../next --after first
```

Each agent gets a folder under `../next` with the new commit plus its
compatible unfinished and newer drafts. If a draft conflicts with the
commit, Litze flags it. Point the agents at their new folders. The old
reviews stay in `../search`.

## Limits in preview 4

- Litze makes plain copies from `HEAD`. It doesn’t import existing Git
  worktrees or launch agents for you.
- Each agent and each review gets a full copy. Start with a small Git
  project you trust.
- Pause the selected agents while `try` copies their files. Pause all
  agents for `advance`. Keep other writers out of your checkout during
  `apply` and `recover`.
- You run the build and tests in the review folder. Litze doesn’t run
  project code for you.
- Litze combines independent edits on one line and keeps identical edits
  once. Different replacements for the same value stop for your decision.
- Git keeps your history. You decide what to stage and commit.

Read the guides before trying Litze on real work:
[Work with agents](docs/agents.md) ·
[Litze Desktop](docs/desktop.md) ·
[Release notes and source builds](docs/release.md) ·
[Vision](docs/vision.md)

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

The [runnable Rust example](examples/review.rs) tests two revisions
while a newer edit stays private. The [JSON interface](docs/cli.md)
can also [isolate edits that fail together](docs/cli.md#diagnose).

## Other experiments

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

To run the three-agent example from source, build the CLI first. The
[agents example](examples/agents.rs) creates two temporary repositories,
makes the three agents’ edits and checks which files come back.

```sh
cargo build --locked --bin litze
cargo run --locked --example agents
```

The full set of checks:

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

## Why “Litze”?

In German, a *Litze* (LIT-suh) is a flexible wire made of fine strands.
You can follow each strand through the braid. Litze keeps each agent’s
draft identifiable even when you test several together.

[MIT license](LICENSE)
