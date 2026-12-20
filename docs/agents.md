# Coordinate coding agents in one project

You want to run the new search panel against the search API. Two agents
are building those parts. A third is rewriting keyboard shortcuts.
You can try the panel and API together now and leave the shortcuts out.
When the API changes again, you can still open the first version.

Litze creates ordinary directories. You choose which coding tools to
run in them. A **session** holds those directories and the combinations
you save for review. A **review** is a named copy of one combination.

## Try it in a temporary project

With Git, Cargo and Rust installed, run these commands from a Litze source
checkout. The [example](../examples/agents.rs) creates two temporary
repositories, makes the edits for you and runs the resulting Rust app.

```sh
cargo build --locked --bin litze
cargo run --locked --example agents
```

To use the commands below, [install the CLI](release.md#install-from-source).
Try a small project you trust on Linux or macOS. Save a backup first.
This is a local preview. Git keeps your history.

## Give each agent a directory

From the root of your Git checkout, choose a new session directory
outside it. Keep the directory out of other Git projects too.
Use short names like `search`, `api-v2` or `first_pass` for the session
folder, agents and reviews. Start with a letter or digit and use ASCII
letters, digits, hyphens and underscores. Litze reserves `reviews` for
review copies.

```sh
litze start ../search api ui shortcuts
```

All three agents start from the same commit, the current `HEAD`.
Your staged changes, local edits and untracked files stay in the original
checkout. You can leave that checkout open in your editor.

| Agent | Working directory | Task |
| --- | --- | --- |
| `api` | `../search/api` | Implement project search in `src/search.rs` |
| `ui` | `../search/ui` | Display results in `src/panel.rs` |
| `shortcuts` | `../search/shortcuts` | Add a shortcut in `src/keys.rs` |

Point each agent at its own directory. Ask it to edit and save files
there. There’s no Git index in these copies, so turn off any instruction
that tells the agent to commit or push. Each directory is writable by
the same user. Run only agents you trust.

## See what’s in progress

```sh
litze status ../search
```

Look for the paths each agent has changed and where they overlap.
You can run this again as work progresses. An agent’s revision identifies
its current edits. You don’t have to paste those IDs into a merge command. After saving
a review, look for `(changed since)` next to an agent’s name. That
means its current edits differ from the draft you saved.

Litze checks files from the base even if they match a `.gitignore` rule.
For new files, it uses the `.gitignore` files in that agent’s directory.
Your global Git excludes and the original checkout’s `.git/info/exclude`
don’t carry over. Check for local configuration and secrets before you
freeze a review.

## Run two drafts together

Ask the API and UI agents to finish saving their files. Pause writes in
those two directories while Litze reads them. The third agent can keep
working. From the original checkout, name the combination `first`.

```sh
litze try ../search first api ui
litze diff ../search first
```

Open `../search/reviews/first` and run your usual build or start the app
there. For a Cargo application, for example, use the following command.

```sh
(cd ../search/reviews/first && cargo run)
```

Litze doesn’t execute project code for you. Read the diff and check that
you trust the edits before running a build.

Both agents can resume as soon as `try` finishes. The review stays on the
versions you captured. If two edits disagree on a file, Litze reports
the conflict. Ask one agent to revise its draft or leave that agent out.
A review name is single use. Use another name for your next attempt.

## Bring in a file from another repository

The design system already has a search icon. You have a local checkout
at `../design-system`. Try it in a new review alongside the current
API and UI drafts.

```sh
litze try ../search with-icon api ui \
  --from ../design-system icons/search.svg assets/search.svg
litze diff ../search with-icon
```

The three arguments after `--from` are the local Git repository, the
source path in its `HEAD` commit and a new path in the review. The
design system’s uncommitted changes stay there. The copy keeps its
original bytes if the design system advances. You can repeat `--from`
for another file. There’s no ongoing link between the two projects.

Each `try` reads the selected agent directories again. If the API agent
has edited a file since `first`, `with-icon` also includes that newer
version. Inspect both diffs before choosing one.

## Keep the version you reviewed

Suppose you prefer the original API and panel. Return to the root of
the original Git checkout. Pause other writers there during the apply.

```sh
litze diff ../search first
litze apply ../search first
git status --short
```

The selected edits appear as ordinary working tree changes, including
any new files. Review them with your usual Git tools. You decide when
to stage, commit and push. The shortcut work and the newer API draft
stay in their own directories.

Litze checks the original project and commit, the files you reviewed,
and the index and working tree for affected paths. If a local edit would
be overwritten, stop and compare it with `litze diff`. Save your work
before resolving the difference. Litze won’t stash it for you.

Applying a review is an explicit choice. It doesn’t certify that you ran
tests. Build products in the review never become part of the frozen
changes. Litze saves the original bytes under `.litze/` in the session.
If the review directory still exists, Litze checks its source files for
edits before applying. Restoring a deleted source file also stops the
apply. Extra files you create there stay in that directory. To change
the review, edit an agent’s copy and save a new review.

The Rust library’s revision and candidate IDs describe the file contents
and paths. The CLI also checks a separate review ID that covers the
session, file modes and the source of each borrowed file. These checks
detect accidental damage. They can’t tell you who wrote a file.

## What to plan for

- Each agent and review gets a full copy. Allow disk space and time
  for the files and for each build. This command works without FUSE.
  `status` reads every agent’s files. `try` reads only the selected
  agents. Both commands also read the full base. `status` verifies
  saved reviews, so it takes longer as you save more edits.
- Use ordinary files with UTF-8 paths. Avoid symlinks, submodules,
  case-only renames and file-to-directory replacements. Litze preserves
  executable bits on added and borrowed files. Changing the executable
  bit of an existing tracked file stops capture. A move in an
  agent directory appears as a deletion and an addition. Litze reads raw
  Git blobs. Files that depend on Git filters or line ending conversions
  may look different in a session or fail the checks before apply.
- Keep generated files and private configuration out of the drafts.
  Inspect new files in `status` and `diff` before applying.
- A session pins one base. Start a fresh session after changing the
  project’s `HEAD`. Litze doesn’t rebase live drafts for you.
- A process or disk failure during a multi-file apply can leave partial
  changes. Inspect the checkout and saved patch before recovery.
- Treat sessions as working copies. A power loss can damage the local
  files. Litze checks the saved contents when you reopen a review.
  Keep independent backups of work you can’t recreate.
- Keep the session until you’ve saved every draft you need. Deleting it
  also deletes any work that exists only there.

For the longer-term design, see [Version control for work in progress](vision.md).
For existing commits and machine-readable checks, see the [JSON CLI](cli.md).
