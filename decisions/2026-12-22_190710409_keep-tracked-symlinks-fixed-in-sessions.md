+++
schema_version = 1
id = "01MAFJD069Y7CP69SC5QF9RNJC"
title = "Keep tracked symlinks fixed in sessions"
date = "2026-12-22"
status = "accepted"
tags = ["workspaces"]
+++
## Decision

Copy symlinks tracked in Git into every agent and review directory. Keep
them fixed for the whole session. Merge and apply only regular files.

## Why

Projects set up for coding agents often link `CLAUDE.md` to `AGENTS.md`
or share skills between tools. Nine of 46 local repositories failed to
start for this reason. All of their links were relative and stayed inside
the project.

## Consequences

- An edit made through a link appears under the file it points to.
- Litze stops if an agent changes, replaces or adds a link. Commit link
  changes in Git, then advance the session.
- A link must stay inside the project. Otherwise an agent could edit the
  original checkout. Its target may use `..` only at the start, so another
  link can't redirect it, even where names ignore case.
- Sessions with links use format 3. Older builds refuse them. Sessions
  without links keep their format and identity.
