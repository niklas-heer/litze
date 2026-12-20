+++
schema_version = 1
id = "01MAA9AN1G8CEVDZQGT0S7HBBV"
title = "Compose parallel edits in Rust"
date = "2026-12-20"
status = "accepted"
+++

## Decision

Build the first Litze prototype as an embeddable Rust library. Each workspace reads an immutable snapshot and records private edits. The command line uses the same library.

## Why

Two changes can pass separately and fail together. We want to check a proposed combination without touching anyone’s workspace or depending on Git.

## Consequences

- Tests can replay combinations in memory.
- The prototype needs its own conflict model. It cannot open existing Git history.
- Persistence and synchronization require separate designs.
