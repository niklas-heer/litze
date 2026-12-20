+++
schema_version = 1
id = "01MAAP0P9X7NSBDFPGKZWV7Y3Y"
title = "Protect held revisions during collection"
date = "2026-12-20"
status = "accepted"
tags = ["storage", "workspaces"]
related_to = ["01MAAE1AVH64PPQWJG4JHEHCYC", "01MAAHCJJEMQY1PA49KBQVMPQG"]
+++
## Decision

Collect only draft revisions the operator names. Keep a revision while
any workspace holds it or any stored decision or release names it.
Each checkpoint saved through the workspace command adds a durable hold.

## Why

One agent can still be reviewing an older draft after its author saves
a replacement. A timestamp or the latest checkpoint cannot tell us when
that review ends.

## Consequences

- A hard link per workspace and revision survives restarts. Release holds
  explicitly, including before discarding a workspace.
- Collection takes an exclusive directory lock and validates the whole
  store before removing names. Close ordinary store handles first.
- This narrows the original retention rule for drafts. Snapshots,
  decisions and releases stay. [Sync](../docs/sync.md) can bring a
  collected revision back from another store.
