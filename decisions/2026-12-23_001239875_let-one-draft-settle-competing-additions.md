+++
schema_version = 1
id = "01MAG3WC230TJ5HGDW9T9F0HXD"
title = "Let one draft settle competing additions"
date = "2026-12-23"
status = "accepted"
tags = ["composition", "workspaces"]
related_to = ["01MAB2F18REJ63HBAXXNCKHFPY"]
+++

## Decision

When several drafts add lines at the same place, take the draft that starts with the others' lines there and then adds more. Count the shared lines once and tell the user. Keep every other difference at that place a conflict.

## Why

Agents often add a test at the end of the same file. Someone has to choose the order, and the natural way is to put both tests into one draft. Litze refused that settled draft and only accepted additions that had been moved apart.

The others' lines must come first. The settled text is then another draft with more lines after its addition. A first version accepted those lines anywhere in the longer addition, unless they sat inside a bracket. A review showed that this can lose work: one draft adds `anyhow` to `[dependencies]`, another adds a `[dev-dependencies]` section with the same line. Python blocks and comments have the same problem, and no check of the text can rule it out for every language.

## Consequences

- Only whole added lines count, and each shorter addition must contain a word.
- Either order works, by adding to the draft that should come second.
- Two drafts that add the same line for different reasons get it once, as identical edits already did. `litze try` and `litze advance` name the lines so a reviewer can check.
- Saved reviews replay their own bytes, so this rule can't change them.
