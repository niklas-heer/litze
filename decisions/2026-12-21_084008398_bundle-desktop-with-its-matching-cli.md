+++
schema_version = 1
id = "01MABW44YE8QAR0MK3SMV0NJ44"
title = "Bundle Desktop with its matching CLI"
date = "2026-12-21"
status = "accepted"
tags = ["release"]
related_to = ["01MAAZ79K1R71DE3VNFEGEN9AV", "01MAAXFAMNV6YG9CV7E7PG1F90"]
+++
## Decision

Distribute Litze Desktop with its matching CLI in one archive for each
supported platform. Build both executables from the same release tag.

## Why

Desktop delegates every session operation to the CLI. Pairing the two
lets people review drafts without installing Rust or finding the right
CLI on their PATH. A separate checkout of the packaging tools lets us
add downloads to an existing preview without moving its tag.

## Consequences

- Keep the executables together. An explicit `LITZE_BIN` still takes
  precedence for development.
- Test the extracted archive on its native platform. Record the source
  commit and checksum alongside each build.
- Keep publication separate from the build. Verify the commit and
  archive before adding a download to the release. State the signing
  status of each macOS download.
