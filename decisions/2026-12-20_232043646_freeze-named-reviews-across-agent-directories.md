+++
schema_version = 1
id = "01MAAW3TVYW442R2QEHB4BQWQM"
title = "Freeze named reviews across agent directories"
date = "2026-12-20"
status = "accepted"
tags = ["workspaces"]
+++
## Decision

Give local agents ordinary directories from one Git commit. Save named
combinations separately from the live agent files. Apply a chosen review
as unstaged changes in the original checkout.

## Why

Worktrees isolate writers. A reviewer still needs to try a few drafts
together while their authors move on. Temporary commits and branch
names make the reviewer responsible for tracking each combination.

## Consequences

- Git keeps the project history. A review does not require a Git commit.
- A file from another local project is a copy pinned to a source commit.
- Plain directories work with existing editors. They cost a full copy
  per agent and review. Writers must pause during capture.
- Applying a review requires the original base and unchanged affected
  files. Teams still need to handle concurrent edits and recovery.
