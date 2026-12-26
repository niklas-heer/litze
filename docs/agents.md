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

For your own project, use the [CLI bundled with Desktop](desktop.md#start-a-session)
or [install the CLI from source](release.md#install-from-source).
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

An agent can run `litze diff` anywhere inside its directory to see its
own changes. From anywhere else, name the session and the agent, as in
`litze diff ../search --agent api`.

If two agents rely on the same new name, such as a JSON field, give it to
both of them. Litze can’t tell that one writes `previous_state` and the
other reads `from`.

### Reuse tools and build output

[mise](https://mise.jdx.dev) doesn’t use a `mise.toml` in a new directory
until you trust it. Its `cargo` or `node` can fail there with “not trusted”.
If you trust the project, cover all copies of a session with one setting.

```sh
mise settings add trusted_config_paths "$(realpath ../search)"
```

The copies don’t include ignored files, so the first build in each one
starts from nothing. Copy your build output to skip most of that. This
example is for a Cargo project on Linux.

```sh
cp -a --reflink=auto target ../search/api/target
```

On file systems like Btrfs and XFS, the copy shares its data with the
original until one of them changes. After `advance`, move the folder from
the agent’s old directory to its new one.

### Projects with symlinks

Many projects link `CLAUDE.md` to `AGENTS.md` or share a skills folder
between coding tools. Litze supports links that are committed in Git.
You need preview 3 or newer.

Each agent and review gets the same links. If an agent edits `CLAUDE.md`,
the change shows up under `AGENTS.md`. The links themselves stay fixed
for the whole session. If an agent deletes a link or saves a regular file
in its place, Litze names it and stops. Move the edits to the file the
link points to and restore the link. To add or change a link, commit it
in your checkout and run [advance](#keep-working-after-a-commit).

Litze refuses to start if a tracked link points outside the project.
An agent could follow that link and edit your original files. Targets
like `../shared/skills` work if they stay inside. Litze also refuses `..`
later in a target, as in `docs/../shared`.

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

## See the exact text that changed

In the example, the shortcuts agent has changed the hint from `Ctrl+F` to
`Ctrl+K`. Did it also update the key binding? Inspect the live draft
before including it in a review. Pause that agent while Litze reads
its files.

```sh
litze diff ../search --agent shortcuts --edits
```

```text
modified src/keys.rs
  2:22 → 2:22  "F" → "K"
```

Only the hint changed. Leave shortcuts out until the binding is ready.
The numbers give the line and column in the original file and in the
draft. Both start at 1. A tab counts as one column. A letter with a
combining accent or an emoji made of several characters also counts
as one column.

Use the same commands with a review name to inspect what you froze,
even if the agent has since moved on.

```sh
litze diff ../search first --edits
litze diff ../search first --json
```

Plain `litze diff` prints a Git patch. Litze computes the text ranges
from the file contents, so Git may group changes differently.
With `--edits`, Litze quotes
whitespace and line breaks and shortens long replacements. If someone
rewrote most of a line, Litze shows one replacement and skips the few
letters that happen to match. With `--json`, you get every exact
edit with its complete text. The version 1
document identifies the base commit and the source. A review has a name
and identity. A live draft has an agent name, revision and work identity.

Each entry in `files` has a path, change kind, byte counts, binary flag
and ordered edits. Each edit has an `old` and a `new` side. Each side
gives the exact `text`, its starting `line` and `column`, and zero-based
UTF-8 byte offsets `start` and `end`. The end is exclusive. An insertion
has an empty old range. A deletion has an empty new range. Line endings
are part of the text. Files containing a NUL byte or invalid UTF-8 get
a binary summary and no text edits.

Litze compares the saved bytes. Repeated text can have several valid
alignments, and large rewrites can return a wider replacement to bound
the work.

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
versions you captured. Give each saved review a new name.

## Combine edits on the same line

The [search example](../examples/agents.rs) gives both agents
a reason to edit line 5 of `src/main.rs`. The API agent limits the number
of results. The UI agent turns on the magnifying glass.

| Version | Settings on that line |
| --- | --- |
| Starting commit | `limit: 0, icon: false` |
| API draft | `limit: 2, icon: false` |
| UI draft | `limit: 0, icon: true` |
| Saved review | `limit: 2, icon: true` |

`litze status` flags the shared path. When you select both agents,
`litze try` compares each draft with the starting commit and combines
the separate edits. It prints `combined text edits in src/main.rs`.
Run `litze diff ../search first --edits` to see the replacements.
Test the review to make sure the app actually displays two results
and the icon. The example borrows the icon as shown below.

If the UI agent also sets the limit to `3`, Litze reports an
`edit/edit` conflict and saves nothing. It names the lines to look at.

```text
edit/edit on src/main.rs: api, ui
  line 5 of the starting version: api has line 5, ui has line 5
```

Give both drafts the same text at that place, or leave an agent out. Then
retry with the same review name.

Agents often add code at the same place, such as a new test at the end of
a file. Litze doesn’t choose the order. Pick the test that should come
first and copy it into the other draft, right before the test that draft
added itself. The first draft can stay as it is. Litze sees that its lines
are already there and counts them once. `try` and `advance` tell you where
they did that. This works for whole added lines. You need preview 4 or
newer.

The order matters because lines you put *before* an addition can change
what it means. In a `Cargo.toml`, a new `[dev-dependencies]` line would
move the dependency below it into another section. Litze reports a
conflict there.

You can inspect a single changed character. When combining edits, Litze
treats a word or number as a unit. Suppose a timeout starts at `1000`.
One agent changes it to `2000`, another to `1005`. Even though they
edited different digits, Litze asks you to choose. It never invents
`2005` for that timeout.

Identical edits count once. Two different insertions at the same position, incompatible
changes to binary files, different additions at a new path and a deletion
against an edit still need your decision. Repeated text or large rewrites
can also make the boundaries unclear. The checkout must still match
the base at every affected path before `apply` writes anything.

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

When Litze combines edits, it saves the merged bytes alongside the
original drafts. Reopening the review checks those bytes against the
candidate ID. A change to the merge rules can affect a new review, but
it won’t rewrite one you already saved.

## Keep working after a commit

Use one build of Litze throughout a session.

Suppose you commit the panel and API while the API agent starts adding
pagination. The shortcuts agent still has half a change. Pause all three
agents, then run these commands from the original project root.

```sh
litze advance ../search ../next --after first
litze status ../next
```

The panel agent gets a clean copy of the new commit. The API agent keeps
pagination. The shortcuts agent gets the committed panel and API alongside
its unfinished changes. **Point each agent at its new directory** before
resuming. The old directories and saved reviews stay in `../search`.

Use `--after` for each review you committed. If you committed only some
files, Litze uses the reviewed version as the starting point for those
files and the original base for the rest. At least one path must match
each named review. Litze refuses a third version on any of its paths.
For unrelated updates to Git, leave out `--after`.

For a committed file that combined two drafts, Litze measures each
agent’s later edits against its own frozen draft. Suppose the API agent
has since raised the limit to `5`. Its new directory has `limit: 5`
and keeps the committed `icon: true`. The UI agent starts with the
committed settings.

If Git and an agent changed separate text, Litze can carry both changes
forward. When they conflict, the error names the agent and path. Settle
the change in the agent’s directory and retry. A failed comparison leaves
the old session and your checkout intact.

## Finish an interrupted apply

Litze saves the review identity and expected file contents as
digests before the first write. If the process stops, pause writers and
run `litze status ../search` to identify the interrupted review. Check
`git status` and `litze diff ../search first`, then finish that review.

```sh
litze recover ../search first
```

Recovery completes the remaining paths. It refuses to overwrite a file
that differs from both its original and reviewed versions. Save any
intervening edits separately before you resolve that difference. Keep
the session and its journal until recovery succeeds. Use the same build
of Litze throughout a session. Older builds can’t open the new reviews
that combine text.

## Read session status from a tool

`litze status --json ../search` returns version 1 with the
session identity, base commit, current Git HEAD, edits by agent, overlaps,
reviews, borrowed file paths and commits, and any pending recovery.
Each review’s `combined` array lists paths where Litze combined distinct
text edits. An unreadable agent or review can produce a partial report
with an error on that entry and exit code 1.

A tool can pass the full review identity from the report to `diff`,
`apply` or `recover` with `--identity ID`. Set `LITZE_SESSION_ID` to the
session identity as well. If the session or review changes before the
command runs, Litze stops.

## What to plan for

- Each agent and review gets a full copy. Allow disk space and time
  for the files and for each build. This command works without FUSE.
  `status` reads every agent’s files. `try` reads only the selected
  agents. Both commands also read the full base. `status` verifies
  saved reviews, so it takes longer as you save more edits.
- Use ordinary files with UTF-8 paths. Avoid submodules,
  case-only renames and file-to-directory replacements. Litze preserves
  executable bits on added and borrowed files. Changing the executable
  bit of an existing tracked file stops capture. A move in an
  agent directory appears as a deletion and an addition. Litze reads raw
  Git blobs. Files that depend on Git filters or line ending conversions
  may look different in a session or fail the checks before apply.
- Keep generated files and private configuration out of the drafts.
  Inspect new files in `status` and `diff` before applying.
- A session pins one base. After changing Git’s `HEAD`, use `advance`
  or start a fresh session.
- A process or disk failure during a multi-file apply can leave partial
  changes. Keep other writers paused during apply and recovery.
- Treat sessions as working copies. A power loss can damage the local
  files. Litze checks the saved contents when you reopen a review.
  Keep independent backups of work you can’t recreate.
- Keep the session until you’ve saved every draft you need. Deleting it
  also deletes any work that exists only there.

For the longer-term design, see [Version control for work in progress](vision.md).
For existing commits and machine-readable checks, see the [JSON CLI](cli.md).
