+++
schema_version = 1
id = "01MAAMVKDN3V8NK5T4HT2Q55CG"
title = "Bind check selection to the plan"
date = "2026-12-20"
status = "accepted"
tags = ["delivery", "morrow"]
related_to = ["01MAAJX0MXCCWX1JJSW0VD80PJ"]
+++
## Decision

Let an operator grant a Morrow script read-only access to selected facts about a candidate. The script chooses one named check. Include the decision record’s ID in the plan before anyone approves it.

## Why

A project can run a stricter check when a sensitive path changes. Reviewers need to know why Litze chose that check, even after the project moves on. An old approval must expire when the selection rules change.

## Consequences

- Keep the script and recipe registry under operator control. Workers receive only the frozen plan.
- Replay requires the recorded inputs and matching engine. It conveys no deployment authority.
- The default coordinator needs Rust 1.97. Fixed recipes and workers can still build without Morrow on Rust 1.85.
