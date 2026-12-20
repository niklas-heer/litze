# Litze prototype scorecard

**100/100 on 20 December 2026.** The in-memory prototype earned 70/70
for architecture and correctness and 30/30 for performance. A separate
[distributed scorecard](distributed-scorecard.md) tracks local storage,
synchronization, mounted workspaces, [check selection](policies.md) and delivery.

Litze can now find a pair of changes that fail together and show which
edits you can still keep. In the retry example, you can
accept the docs with either policy change. If you have time for only
three of the eight combinations, Litze tells you five remain unknown.

The [original scorecard](https://github.com/niklas-heer/litze/blob/cfd6a09/docs/scorecard.md)
gave Litze 74/100. The following tests cover the six missing capabilities
under the same weights and thresholds.

## Architecture and correctness · 70/70

| Area | Earlier | Current | What changed |
| --- | ---: | ---: | --- |
| Determinism, 5 points each | 10/15 | 15/15 | The same selection now has one ID across restarts and delivery orders. |
| Identity and provenance, 4 points each | 12/20 | 20/20 | Files retain identity through moves. Revision IDs distinguish different ways to produce identical files. |
| Conflicts and diagnosis, 5 points each | 10/20 | 20/20 | Decisions expire as participants change. A bounded search isolates failures and identifies the largest passing selections. |
| Library and CLI, 3 points each | 12/15 | 15/15 | Agents can compose, verify, diagnose and explain conflicts using versioned JSON. |

### What the tests establish

- [Composition](../tests/compose.rs) preserves private edits, checks the
  base and keeps every side of a conflict. It tries all 720 orders of six
  independent edits and all 720 orders of six competing edits.
- [Identity](../tests/identity.rs) checks fixed ID examples, renames,
  copies, record replay and changed inputs. [Decision tests](../tests/resolutions.rs)
  show when a saved answer still applies after another agent joins.
- [Model tests](../tests/model.rs) replay two choices in both orders
  across 720 deliveries. They follow files through 216 rounds of moves
  and edits, then check 3,200 steps of editing and record replay.
  They compare the search with all 256 ways a check can pass or fail
  across three changes. They also check all 1,024 ways five contributors
  could conflict in pairs.
- [Diagnosis](../tests/diagnosis.rs) tests broken bases, repairs,
  conflicts, limits on check runs and incomplete searches. A minimal
  failure has no smaller failing subset. A largest pass contains as many
  changes as any passing selection. A search can return several ties.
- [CLI tests](../tests/agent_cli.rs) start separate processes and compare
  the resulting bytes. They exercise stale choices, wrong candidate IDs,
  two conflicts at one path, a contributor with two competing files,
  malformed input and budget limits.
  The [text demo](../tests/cli.rs) keeps its original interface.

The library does no filesystem, network or process I/O. It has no Git
dependency. The CLI handles input and output. Run `mise run check` for
formatting, strict Clippy, compilation, tests, examples and the documentation site.

## Performance · 30/30

The [paired measurements](performance.md) earned 15/15 for composition
and 15/15 for retained workspace memory. With 10,000 files and 500 edits,
the median p95 was 0.159 ms. Keeping 100 workspaces and their revisions
added 148 KiB, or 0.13% of the growth from copying every file each time.
Freezing edits costs more now and the base takes more memory. Neither
cost contributes to the score.

## What this score lets us decide

The original bar was 80 points. The four architecture rows require at
least 10, 13, 13 and 10 points respectively. Each performance row needs 10.
The build must pass, preserve conflicting inputs, work without Git and
keep check results tied to their candidate.

A `CheckedCandidate` holds the candidate it checked. Its `accept` method
takes no replacement input. Callers can still preview unverified files
with `materialize`. An ID tells you what result a caller recorded. It
cannot prove who ran a test or what code executed.

This score covers work in memory. The [distributed experiments](distributed-scorecard.md)
track [local recovery](storage.md), [offline synchronization](sync.md),
[mounted workspaces](mount.md) and [delivery](delivery.md) separately.
