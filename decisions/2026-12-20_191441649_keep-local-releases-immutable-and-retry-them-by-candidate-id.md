+++
schema_version = 1
id = "01MAAE1AVH64PPQWJG4JHEHCYC"
title = "Keep local releases immutable and retry them by candidate ID"
date = "2026-12-20"
status = "accepted"
tags = ["storage"]
+++
## Decision

Keep composition in the I/O-free Rust library. Put the local disk driver
and the write protocol in `litze-store`. Run the same protocol against a
simulated directory in tests.

Give each snapshot, revision and conflict decision its own immutable file.
A release names the exact inputs and passing checks. Use the candidate ID
as the release key so a caller can repeat the request if the reply gets lost.

## Why

Suppose a reviewer picks one of two drafts. Litze saves the release, then
the process exits before the reviewer gets a reply. Retrying must find that
release, preserve both drafts and keep the original evidence. Overwriting
a shared history file would make all three depend on recovering one update.

## Consequences

- Sync the dependencies before installing a record that refers to them.
  Sync the private file, link it under its final name without replacing
  anything and sync the directory before reporting success.
- A retry must match the installed bytes. Different evidence for an
  existing release requires a separate design for adding attestations.
- A directory scan can rebuild the index. It costs more as history grows.
  The store retains all records and can leave private files after a crash.
- This design assumes a trusted local directory with hard links and file
  and directory sync. It gives no authority to a remote check runner.

See [Identify candidates by their inputs](./2026-12-20_182955339_identify-candidates-by-their-inputs.md) and
[local recovery](../docs/storage.md).
