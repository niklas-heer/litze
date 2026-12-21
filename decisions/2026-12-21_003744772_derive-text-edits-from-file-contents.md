+++
schema_version = 1
id = "01MAB0GVP4MG2V052Q3N9EKW6W"
title = "Derive text edits from file contents"
date = "2026-12-21"
status = "accepted"
tags = ["workspaces", "desktop"]
related_to = ["01MAABFBGBZGAD75XGPTRX2P34", "01MAAZ79K1R71DE3VNFEGEN9AV"]
+++
## Decision

Compute edits inside a line on demand from the two versions of a file.
Keep the original file bytes as the source of truth.

## Why

A shortcut can change from `Ctrl+F` to `Ctrl+K` in a line of otherwise
identical code. An agent needs the exact replacement and its position.
People need to see the same change in a review.

## Consequences

- The Rust library returns byte ranges aligned to Unicode grapheme
  clusters. The CLI can show the text or return both ranges as JSON.
- Different ways of aligning repeated text can describe the same
  result. Computing the ranges leaves revision and review IDs stable.
- Large rewrites can produce broader ranges to bound the work.
- Separate text ranges alone do not prove that two drafts work together.
  File conflicts still require a decision.
