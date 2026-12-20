+++
schema_version = 1
id = "01MAABFBGBZGAD75XGPTRX2P34"
title = "Identify candidates by their inputs"
date = "2026-12-20"
status = "accepted"
tags = ["composition"]
+++
## Decision

Identify a candidate by its base, selected revisions and conflict decisions.
Keep file identity across a rename. Keep revision identity separate from
the name of the contributor and the bytes in the resulting files.

## Why

Two agents can produce the same files through different edits. A caller
needs to tell those attempts apart. The same selection should still have
one identity if the agents deliver their work in a different order.

## Consequences

- A content edit can follow a file when another agent moves it.
- Replacing a participant’s revision invalidates a decision about that conflict.
  Adding unrelated work can preserve the decision but changes the candidate.
- Identifiers need a stable encoding. Changes to that encoding require versioning.
- An identifier alone cannot tell us whether a worker ran the right checks.
