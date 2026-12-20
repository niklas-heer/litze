# Litze prototype scorecard

**74/100 on 20 December 2026.** The Rust library combines private edits quickly.
It can tell you when two changes fail together. Given ten changes, you still
have to find the failing pair yourself.

This is a review of the in-memory prototype. The architecture points come
from tests and code review. The [performance points](performance.md) come
from two local benchmarks. Neither measures how long a team takes to ship.

## Architecture and correctness · 44/70

Each row gives equal weight to its listed capabilities.
Only the demonstrated items earn points.

| Area | Earned | Demonstrated | Missing |
| --- | ---: | --- | --- |
| Determinism, 5 points each | 10/15 | Same files and contributor order across all 720 permutations of six independent edits. Same conflict and all six sides across 720 competing orders. | A stable candidate ID that survives a restart and is independent of selection order. |
| Identity and provenance, 4 points each | 12/20 | Immutable snapshots and frozen edits. Exact base comparison. Checked results bound to the candidate in memory. | File identity across renames. Durable revision identities that distinguish how identical files came about. |
| Conflicts and diagnosis, 5 points each | 10/20 | Structured conflicts preserve all sides for competing writes, additions and deletions. The retry check rejects a clean combination that passes separately. | Reusable conflict decisions that expire when inputs change. Automatic search for failing and passing subsets within a check budget. |
| Rust library and CLI, 3 points each | 12/15 | Core with no internal I/O or Git dependency. Typed composition errors. Strict lint and format checks. End-to-end CLI tests. | A tested machine-readable CLI format for agents. |

Run `mise run check`. The [composition tests](../tests/compose.rs) include both
permutation experiments and a same-name edit after verification. The
[CLI tests](../tests/cli.rs) cover the demonstration and command errors.

## Performance · 30/30

Clean composition earns 15/15. On 10,000 files, the 95th percentile for
500 edits was 0.100 ms. Retained memory earns 15/15. Keeping 100 workspaces
and their frozen changes added 168 KiB, 0.15% of the growth from copying
every file for each workspace. The comparison uses a deliberately simple
baseline. It says nothing about Git performance.

These scores cover composition and retained workspace memory only.
We have no measurements for automatic diagnosis, reclaiming temporary
candidates, storage, network access or running user checks.

## Decision

Keep experimenting. Our proposed bar for the next stage is 80 points,
with at least 10, 13, 13 and 10 points in the four architecture rows and
10 in each performance row. Require passing checks, no Git dependency,
no lost conflict inputs and no reuse of results on other candidates.
Identity and diagnosis both fall short.

In memory, `CheckedCandidate` holds a reference to the exact candidate.
Its `accept` method takes no replacement input. A caller can still build
an unchecked preview with `materialize`. There is no shared publication
service to enforce rules or validate saved results after a restart.

The next experiment should add an unrelated documentation edit to the
retry example. Test all eight selections, including the base. Can Litze
isolate the two interacting changes and show which combinations still pass?
Repeat with a smaller budget and report which combinations remain untested.
