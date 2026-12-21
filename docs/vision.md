# Version control for work in progress

You give three agents a project search feature. One builds the search
API. One builds the panel. One adds keyboard shortcuts. Half an hour
later, you want to open the panel against the real API. The shortcuts
are half done. The icon you want already exists in another repository.

Which two directories have the versions you want? Can you try them
together without asking either agent to stop? When you like the result,
can you bring back exactly what you saw, even if an agent has moved on?

These are the questions we’re building Litze to answer.

## Where the coordination work goes

Git worktrees give each agent a checkout. That solves a real problem.
Two agents can edit the same file without overwriting each other.

You still coordinate the handoffs. You need to know which worktree
contains the panel, which version of the API it expects and whether the
agent has committed that version. A local merge can use commits directly.
Across machines you might also push a branch, fetch it and check which
commit the other person actually tried.

Now the API agent starts changing the response format. You want to keep
the panel you just saw running while you try that new format beside it.
Your first experiment needs a stable name and stable contents, even if
you never put it in the project history.

## What should be easy

- **See who changed what.** Show the files each agent touched and where
  two agents overlap. Let me look at one change without adopting it.
- **Try a combination.** Pick the API and panel. Give me a directory
  I can open in my editor or run with the project’s usual tools.
- **Reuse work across projects.** Bring the icon into this experiment.
  Remember where it came from and which version I saw.
- **Keep the result.** Show the exact changes before I take them.
  Leave my other edits and the agents’ newer drafts alone.

Git can keep the history the team agrees to share. Most of the
combinations we try on the way there are useful for a few minutes.

## What Litze does today

[Start a session](agents.md) in a Git project. Give agents separate
directories and save combinations of their drafts by name. Run the
app in one of those directories. Apply a review as unstaged changes
when you want to keep it. The CLI can also take a file from another
local repository at a specific commit. You get a copy, with no automatic
updates from the other project.

On the development branch, [Litze Desktop](desktop.md) shows the
directories, overlapping paths and the saved patch together. Two agents
can [edit the same line](agents.md#combine-edits-on-the-same-line) and
keep both changes when they touch separate parts of it. Once
you commit a review, carry each agent’s remaining work into a fresh
session. The original directories stay available.

In the [Rust library](../src/lib.rs), start with one snapshot of paths and
bytes. Fork a private workspace for each contributor. Freeze each set of
edits as a revision and select the revisions to check together. Litze
calls that combination a **candidate**. It keeps the base, the selected
revisions and any conflict decisions in the candidate’s identity.

If the test fails, [diagnose the interaction](cli.md#diagnose). You can
try a smaller selection or a revised fix against the same base. Edits
made while the test runs stay in their own workspaces. Accepting a
passing candidate returns the snapshot you tested.

The [source preview](release.md) also has separate tools for
[local recovery](storage.md), [sync between trusted stores](sync.md),
[Linux mounts](mount.md) and [verification and delivery](delivery.md).

## What we want the editor to do

Select a teammate’s checkpoint and choose **Try with my edits**.
Keep typing while the tests run. If the checkpoint changes, see both
the version you tested and the newer one. Send the teammate a failing
combination they can reproduce. Keep the edits that passed.

That editor workflow and the project catalog below are proposals.
The current library takes its inputs from the caller. It can work
without a Git repository.

## Browse everything you can use

A catalog shows the projects you can access across connected servers.
Use tags to find every project that uses a particular library. Saving a
search makes new matches easy to spot. Rebuilding last week’s release
must still give you last week’s inputs.

A project records the exact versions of its components, where they appear
in the tree and who can publish updates. A component might be one file, a
directory or a library with its own dependencies. Two projects can mount
different versions of the same component at different paths.

Choose **Use in project** to bring in a component. Edit a shared file
and the change stays in your workspace. Offer it upstream, keep an override
or make an independent copy. Choose **Try in consumers** to run a draft
library fix against both projects before either adopts it.

## Open files on demand

The [Linux prototype](mount.md) pins a complete list of names and fetches
file contents on the first read. You can try it today with a local directory
or SSH. We want the same experience across the project catalog.

Your editor sees ordinary files through a virtual filesystem. An agent
can ask the Rust library about a component directly. Both read from the
same pinned workspace.

Listing a directory fetches names and metadata. Opening a file fetches the
missing content for that version. A server update between those two steps
must never slip new bytes into the old listing. Cache verified data locally
and send only missing objects when work is shared.

Before a flight, choose **Make available offline** for the files or build
inputs you need. Show what’s missing. A file that exists only on the server
must never look like an empty file or a deletion.

## Start a contribution with a failing test

A visitor opens the public snapshot and contributes a test that reproduces
a bug. A maintainer can ask two agents for independent fixes. Each gets the
same failing test and a private workspace. A reviewer can compare both fixes
and credit the visitor even if they only wrote the test.

Keep the test, the fixes and any decision about conflicting edits separate.
A new edit to either side reopens that decision. Run outside code in an
isolated worker without deployment credentials. Share only the inputs a
contributor is allowed to see.

## Run the same check here or elsewhere

Today you can [freeze a plan](delivery.md) and run it here or over SSH.
A separate operator policy chooses which plan and worker can supply the
next file to a delivery target.

A project can already [choose a check with Morrow](policies.md). Give
the script permission to query changed paths and it can request a
compatibility check when an interface file changes. We want to support
several required checks and expose richer facts about public interfaces.

Freeze the source, dependencies, tests, fixtures, toolchain and platform
before choosing a worker. **Reproduce here** should run that plan locally
or explain what’s missing. A passing result counts only if the release
policy accepts its inputs and the worker that produced it.

Before publishing, check that the destination and policy still match.
If another change landed during the test, show what needs to run again.
Deploy the tested artifact with separate authorization for the target.

## Would this save time?

Give two groups the same task with ten active agents. Ask them to
try two agents’ drafts with a file from a second repository. Let one
agent revise its draft during review. Can the reviewer still recover
the exact version they tried and keep the newer one private?

Compare Litze with the team’s usual worktree workflow. Count the
handoffs, temporary commits and times someone has to stop editing.
Measure time to the first usable preview and to an accepted change.
Record mistakes such as taking the wrong revision. We haven’t run
this study yet.

## How we test the underlying operations

Give the simulator control over storage, time, network delivery and worker
exits. Save the seed and event sequence so a failed run can be replayed.

- Disconnect in the middle of a file read. Partial bytes must stay invisible.
- Deliver two offline edits in either order. Both versions must survive.
- Crash after publication but before the reply. A retry must find one release.
- Change a dependency during verification. The old result must stay attached
  to the old inputs.

The [composition tests](../tests/compose.rs) try every delivery order of
six changes. The [model tests](../tests/model.rs) also replay two decisions
in both orders and follow files through repeated moves. They compare
diagnosis with all 256 ways a check can behave across three changes. The
[local store](storage.md) runs its write protocol against a simulated
directory and a real one. The [sync tests](sync.md) reconnect offline
writers and restart a server on one machine. [Draft collection](collection.md)
keeps older revisions that another workspace still holds. The [scale experiments](scale.md)
measure the core engine and local builds. All [20 experiments](distributed-scorecard.md)
ran on one machine. We also [exchanged revisions](scale-io.md#synchronization)
between a Mac and a Linux laptop.
