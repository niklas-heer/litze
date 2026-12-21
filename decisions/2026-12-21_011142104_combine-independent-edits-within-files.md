+++
schema_version = 1
id = "01MAB2F18REJ63HBAXXNCKHFPY"
title = "Combine independent edits within files"
date = "2026-12-21"
status = "accepted"
tags = ["composition", "workspaces"]
related_to = ["01MAB0GVP4MG2V052Q3N9EKW6W", "01MAABFBGBZGAD75XGPTRX2P34"]
+++
## Decision

Combine independent edits to existing text files when freezing an agent
review or carrying a draft forward. Compare each draft with its own
starting version. Treat a word or number as one unit for conflicts.
Two agents changing different digits in `1000` could otherwise produce
`2005` when they asked for `2000` and `1005`. Keep whole-file composition
available to Rust callers.

## Why

One agent sets a search limit and another turns on icons. Both settings
sit on the same line. A file-level conflict makes someone reconstruct work
that Litze can already locate precisely.

## Consequences

- A review keeps each original revision. When Litze combines text, its
  candidate ID also covers the resulting files. Replay uses those saved
  bytes and verifies the candidate ID. Changing a merge rule must never
  change an existing review or prevent recovery of an interrupted apply.
- Use review format 3 for combined text. Keep ordinary reviews and
  session metadata at format 2. Read both review formats so existing
  sessions keep working.
- After a commit, each contributor’s frozen draft is the starting point
  for its later edits. The new checkout includes the other contributions.
- Ambiguous or overlapping changes can still need a decision. A clean
  text merge says nothing about whether the code works. Test the review.
