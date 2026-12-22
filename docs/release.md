# Litze developer preview 2

Try the search API and results panel together while a third agent works
on keyboard shortcuts. Even if both agents edit the same line, Litze can
combine independent changes. Save that version as a review, run it and
bring it back to Git while the agents keep working.

[Litze v0.1.0-preview.2](https://github.com/niklas-heer/litze/releases/tag/v0.1.0-preview.2)
is for **small, trusted Git projects on Linux and macOS**.
[Download Litze Desktop and the matching CLI](desktop.md#download-preview-2)
for Linux x86_64 or Apple Silicon Macs. You need Git. The macOS package
has an ad hoc signature and Apple hasn’t notarized it.

The [source checkout](#install-from-source) includes the Rust library,
the CLI, the desktop app and the runnable examples. It pins Rust 1.100.1
in [rust-toolchain.toml](../rust-toolchain.toml).

## What changed since preview 1

- [Litze Desktop](desktop.md) shows which agents touched each file.
  Pick their drafts, inspect a saved review and confirm exactly which
  version to apply.
- [Text diffs](agents.md#see-the-exact-text-that-changed) show individual
  replacements inside a line. If two agents change the same setting
  differently, [Litze stops](agents.md#combine-edits-on-the-same-line)
  and leaves both drafts intact.
- After you commit a review, [advance](agents.md#keep-working-after-a-commit)
  carries unfinished drafts into a new session based on that commit.
- If an apply stops partway through, [recover](agents.md#finish-an-interrupted-apply)
  can finish the saved review. It stops if a file matches neither the
  original nor the reviewed version.

**Upgrading from preview 1?** Save important drafts in Git first. Keep
the old build to finish existing sessions and start a fresh session with
preview 2. Preview 2 can read sessions and reviews saved by preview 1
in format 2. Reviews that combine distinct text edits use format 3,
which preview 1 can’t read.

## On main since preview 2

These changes aren’t in the preview 2 downloads yet. To try them, build
the CLI from the `main` branch.

- Start a session in a project that [tracks symlinks](agents.md#projects-with-symlinks),
  such as `CLAUDE.md` pointing to `AGENTS.md`. These sessions use a new
  format that preview 2 can’t open. Other sessions keep the old format.
- `litze diff --edits` shows a rewritten line as one replacement.

## Install from source

Clone the release into a new directory. With rustup, Cargo uses the
pinned toolchain inside the checkout.

```sh
git clone --branch v0.1.0-preview.2 https://github.com/niklas-heer/litze.git
cd litze
cargo install --locked --path .
litze --version
```

Expect `litze 0.1.0-preview.2`. If your shell can’t find the command,
put Cargo’s bin directory on your PATH. You can also try the
[example without installing](agents.md#try-it-in-a-temporary-project).

## Run the installed command

From the same Litze checkout, run the following command.

```sh
LITZE_BIN="$(command -v litze)" cargo run --release --locked --example agents
```

The example creates two temporary Git repositories. Look for
`combined text edits in src/main.rs`. One agent set `limit: 2` and the
other set `icon: true` on the same line. The app should show two search
results and an icon borrowed from the design system.

The API agent then writes another draft. Look for `(changed since)` next
to `api`. The example checks that apply brings back the reviewed code
and leaves the Git index unchanged. It then commits those files in the
temporary repository and carries the newer drafts into a fresh session.
It removes the demo projects on exit.

## Try the desktop app

Open the [downloaded app](desktop.md#download-preview-2) to start your own session.
To try the search example, use [mise](https://mise.jdx.dev/) and a graphical
desktop. Run this from the source checkout. If mise asks for trust, review
[mise.toml](../mise.toml) before approving it.

```sh
mise run desktop-demo
```

The demo builds a matching CLI and desktop app, then opens the search
review. Follow the [desktop guide](desktop.md) to compare drafts.
To open your own project, run `mise run desktop`.

## What this preview covers

| Interface | What you can use | Compatibility |
| --- | --- | --- |
| [Agent workspaces](agents.md) | `start`, `status`, `try`, `diff`, `apply`, `recover` and `advance` | Keep one build for the life of a session. Terminal output and saved files can change between previews. |
| [Desktop](desktop.md) | Create and reopen sessions, review drafts, apply changes and continue after a commit | Use the bundled CLI or build both from the same tag. |
| [JSON commands](cli.md) | Compose, verify, diagnose and explain conflicts | Use requests and responses with `"version": 1`. Pin this tag if you rely on specific fields, error codes or exit statuses. |
| [Rust library](../src/lib.rs) | Fork a snapshot, freeze changes, combine them, resolve conflicts and check the result | Pin the Git tag in Cargo. Public types, method signatures and ID encodings may change in a later preview. |

The JSON version identifies the message format. It doesn’t identify
your build. Compare revision, candidate and review IDs only within
the same build. Save any work you need in Git before upgrading.
There’s no migration tool for existing sessions.

To use the library in a Rust project, add this entry to its Cargo
manifest under `[dependencies]`.

```toml
litze = { git = "https://github.com/niklas-heer/litze.git", tag = "v0.1.0-preview.2" }
```

## Other experiments in the repository

You can also build `litze-store`, `litze-sync`, `litze-mount` and
`litze-ci` from this checkout. They share the version number and
remain experimental. Install a companion command with
`cargo install --locked --path crates/litze-sync`, substituting
`litze-mount` or `litze-ci` as needed. The store is a library.
The default build of `litze-ci` needs Rust 1.97 or newer for Morrow.
On Rust 1.85, add `--no-default-features` to build it without Morrow.

| Question | What to try | Current limit |
| --- | --- | --- |
| Can a reviewer reopen the exact version I tested? | [Save a revision and a checked result](storage.md) | Use a trusted local directory. A release in this store records a checked combination of edits. |
| Can I work offline? | [Mount a project](mount.md) and [exchange drafts](sync.md) | Mounts need Linux. Peers can read every saved draft in a shared store. |

The [prototype](scorecard.md) and [distributed experiments](distributed-scorecard.md)
passed their original test plans. They measure specific behaviors.
For example, the [two-machine run](scale-io.md#synchronization) checked a
100,000-file snapshot and two revisions. It tells us little about a team
working against years of history. Those benchmarks don’t measure the
agent directories. Each agent and review gets a full copy of the project.

## Before trusting a project to Litze

Use a project you can restore. Pause the selected agents while `try`
reads their files. Pause all agents for `advance` and keep the checkout
idle during `apply` and `recover`. An interrupted apply can leave some
files changed. Run `litze status SESSION` before resuming.

A clean text merge can still change how your code behaves. Run your
tests in the review directory before you apply it.

Before a stable release, we need tested backups and upgrades, support for
more Git file types, permissions for collaborators and evidence from
[teams using Litze every day](vision.md#would-this-save-time).

A reviewer who accepts the wrong bytes or loses an edit has found a
release blocker, whatever the benchmark scores say.

## Report a problem

[Open an issue](https://github.com/niklas-heer/litze/issues/new) with
your OS, `litze --version`, `git --version`, the smallest steps you can
reproduce and the result you expected. Replace private paths and code
with sample files. Session directories contain copies of your source.
