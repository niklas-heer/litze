+++
schema_version = 1
id = "01MAAYEV4EMZ0WJRQVKEBW05YX"
title = "Carry drafts into a fresh session"
date = "2026-12-21"
status = "accepted"
tags = ["workspaces"]
+++
## Decision

When Git advances, carry each agent’s work into a new session. Keep the
original directories and reviews. After committing a review, name it
with `--after` to distinguish later edits from work already in Git.

## Why

The API agent can change a file again while a reviewer tests the first
draft. Comparing the second draft only to the project’s earlier commit
would make that ordinary edit look like a conflict.

## Consequences

- Check each named review against Git. Use the agent’s saved edits for
  committed paths and keep the old base for paths still unchanged.
- Report incompatible changes and leave the original work intact.
- A new session costs another full copy per agent. Point agents at their
  new directories before resuming work.
