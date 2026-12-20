# Release readiness

You can try Litze from source today. The proposed first release is a
**developer preview** of the Rust library and the `litze` command.
The version in the manifest is `0.1.0`. There’s no published package or
release tag yet. Keep your project in its existing version control system
and try Litze on copies of your changes.

## Install from source

Use Git and Rust with Cargo. The checkout pins the Rust toolchain in
[rust-toolchain.toml](../rust-toolchain.toml). With rustup, Cargo uses
that toolchain inside the checkout.

```sh
git clone https://github.com/niklas-heer/litze.git
cd litze
git rev-parse HEAD
cargo install --locked --path .
litze version
litze help
```

Make sure Cargo’s bin directory is on your PATH. To try the command
without installing it, run the [three-agent example](agents.md#try-it-in-a-temporary-project)
in the checkout.

Save the commit printed by `git rev-parse HEAD`. Different builds can
print the same version. Use the same commit when you compare results
or share a store. There’s no migration guarantee for saved drafts yet.

The other commands install separately. From the same checkout, use
`cargo install --locked --path crates/litze-sync`, replacing `litze-sync`
with `litze-mount` or `litze-ci` as needed. Each command accepts
`--version`. The workspace requires Rust 1.97 or newer with Morrow
enabled. On Rust 1.85, add `--no-default-features` to install `litze-ci`
without Morrow.

## What you can evaluate

| Question | What to try | Current limit |
| --- | --- | --- |
| Can I run two agents’ drafts while the third keeps editing? | [Try a named review](agents.md#run-two-drafts-together) | Pause writes in the selected directories during capture. |
| Can I reuse one file from another project? | [Borrow an icon](agents.md#bring-in-a-file-from-another-repository) | The file comes from a local commit. The destination must be new. |
| Which changes break a check together? | [Diagnose a change set](cli.md#diagnose) | The CLI reads text and runs built-in checks. Each request supplies its own base. |
| Can I keep working during review? | [Check two Git branches](cli.md#review-two-git-branches-without-switching) | The example reads two named files from commits. You supply the paths and the check. |
| Can a reviewer reopen the exact version I tested? | [Save a revision and a checked result](storage.md) | Use a trusted local directory. A release in this store records a checked combination of edits. |
| Can I work offline? | [Mount a project](mount.md) and [exchange drafts](sync.md) | Mounts need Linux. Peers can read every saved draft in a shared store. |

The [prototype](scorecard.md) and [distributed experiments](distributed-scorecard.md)
passed their original test plans. They measure specific behaviors.
For example, the [two-machine run](scale-io.md#synchronization) checked a
100,000-file snapshot and two revisions. It tells us little about a team
working against years of history.

## Before the first tag

A reviewer should be able to install the exact revision, run two agents’
edits side by side and keep the chosen version after the agents move on.

1. Choose the supported library and CLI surface. State which JSON fields,
   identifiers and saved formats can change between preview versions.
2. Run the install and review steps from a clean copy of the proposed
   release on Linux and macOS. Check that the release notes give the
   correct version, toolchain and known limits.
3. Publish a tagged source revision with those notes and a way to
   [report a reproducible failure](https://github.com/niklas-heer/litze/issues).

## Before trusting a project to Litze

The [agent workflow](agents.md) covers a single checkout and a fixed
base commit. We still need to carry active drafts across base updates,
recover from interrupted multi-file writes and support more Git file
types. We need tested backups and upgrades, permissions for collaborators
and evidence from [teams using Litze every day](vision.md#would-this-save-time).

A reviewer who accepts the wrong bytes or loses an edit has found a
release blocker, whatever the benchmark scores say.
