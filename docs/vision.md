# What if you could try anyone’s work without switching away from yours?

You’re changing a client while two agents try different fixes in the server.
You want to run your client against the second fix. The first agent is still
working. You have a local experiment you’d rather keep to yourself.

Pick the second agent’s checkpoint and choose **Try with my edits**.
The tests run against that combination. While they run, you can keep typing.
If the agent changes the fix, the result still tells you exactly what you
tested. Share the failure with the agent, keep one useful edit or discard
the experiment. Nobody has to put their work back.

That’s the experience we want. The [prototype](../README.md) handles
in-memory workspaces, whole-file conflicts and checks. You can try
[local recovery](storage.md), [sync between trusted stores](sync.md),
[Linux mounts](mount.md) and [delivery](delivery.md).
The rest of this page describes a possible design. It assumes no Git repository or protocol.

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

## How we’d test the design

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

The bigger question is how much attention this saves. Give teams the same
failure with ten concurrent changes. Measure the time to identify the
interaction and pick a safe combination. Count manual steps, compute time
and missed failures too. A faster merge alone won’t answer that question.
