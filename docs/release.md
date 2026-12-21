# Litze developer preview 1

Run two agents’ drafts together while a third agent keeps editing.
If you like what you see, bring that version back to your Git checkout
as unstaged changes. The agents can keep their newer drafts.

[Litze v0.1.0-preview.1](https://github.com/niklas-heer/litze/releases/tag/v0.1.0-preview.1)
is a source release for **small, trusted Git projects on Linux and macOS**.
It includes the Rust library and the `litze` command. You need Git and a
Rust toolchain. The checkout pins Rust 1.100.1 in
[rust-toolchain.toml](../rust-toolchain.toml).

The [development branch](https://github.com/niklas-heer/litze/tree/main)
adds [Litze Desktop](desktop.md), [same-line merges](agents.md#combine-edits-on-the-same-line),
[continued work after a commit](agents.md#keep-working-after-a-commit)
and [interrupted apply recovery](agents.md#finish-an-interrupted-apply).
The tagged download below covers preview 1.

## Install from source

Clone the release into a new directory. With rustup, Cargo uses the
pinned toolchain inside the checkout.

```sh
git clone --branch v0.1.0-preview.1 https://github.com/niklas-heer/litze.git
cd litze
cargo install --locked --path .
litze --version
```

Expect `litze 0.1.0-preview.1`. If your shell can’t find the command,
put Cargo’s bin directory on your PATH. You can also try the
[example without installing](agents.md#try-it-in-a-temporary-project).

## Run the installed command

From the same Litze checkout, run the following command.

```sh
LITZE_BIN="$(command -v litze)" cargo run --release --locked --example agents
```

The example creates two temporary Git repositories. It combines the
API and panel drafts, copies an icon from the design system and runs
the search app. Then the API agent writes a new draft. Look for
`(changed since)` next to `api` in the second status report.

The example checks that the original draft, panel and icon came back.
The shortcut edit and the newer API draft stay in their own directories.
Git’s index stays unchanged. The example removes both repositories
when it finishes.

Ready to try your own project? Follow the [agent guide](agents.md).
Use a copy you can restore. Pause selected writers during `try` and
keep the checkout idle during `apply`. A crash can interrupt a multi-file
apply. Inspect `git status` and compare the files with `litze diff`
before you retry.

## What this preview covers

| Interface | What you can use | Compatibility |
| --- | --- | --- |
| [Agent workspaces](agents.md) | `start`, `status`, `try`, `diff` and `apply` | Keep one build for the life of a session. Terminal output and saved files can change between previews. |
| [JSON commands](cli.md) | Compose, verify, diagnose and explain conflicts | Use requests and responses with `"version": 1`. Pin this tag if you rely on specific fields, error codes or exit statuses. |
| [Rust library](../src/lib.rs) | Fork a snapshot, freeze changes, combine them, resolve conflicts and check the result | Pin the Git tag in Cargo. Public types, method signatures and ID encodings may change in a later preview. |

The JSON version identifies the message format. It doesn’t identify
your build. Compare revision, candidate and review IDs only within
the same build. Save any work you need in Git before upgrading.
There’s no migration tool for existing sessions.

To use the library in a Rust project, add this entry to its Cargo
manifest under `[dependencies]`.

```toml
litze = { git = "https://github.com/niklas-heer/litze.git", tag = "v0.1.0-preview.1" }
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

Preview 1 keeps a session on one base commit. On `main`, you can carry
drafts to a fresh session and finish an interrupted apply. Both workflows
assume a single user, trusted agents and a quiet checkout during writes.
They still need broader testing on real projects.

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
