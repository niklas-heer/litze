+++
schema_version = 1
id = "01MAABFBH1XCG3SJWS7AJ5W3W7"
title = "Bound the search for interacting changes"
date = "2026-12-20"
status = "accepted"
tags = ["diagnosis"]
+++
## Decision

Limit how many combinations Litze tries during diagnosis. Report which
selections ran and whether the search finished.

## Why

Ten independent changes give 1,024 possible selections. A third change can
fix a failure caused by the first two. We can’t infer the result of a
larger selection from a smaller one. A file conflict can also prevent the
check from running at all.

## Consequences

- People and agents can set a budget before starting a search.
- The empty selection tests whether the base already fails.
- Reports must distinguish a check failure from a conflict. They must
  qualify conclusions that depend on untested selections.
- Exhaustive diagnosis remains exponential even when composition is cheap.
