+++
schema_version = 1
id = "01MAAXFAMNV6YG9CV7E7PG1F90"
title = "Tag source previews and verify installs"
date = "2026-12-20"
status = "accepted"
tags = ["release"]
+++
## Decision

Publish the first Litze preview as a tagged source release of the Rust
library and the `litze` command. Check a temporary install on Linux and
macOS by running the three-agent example with the installed binary.

## Why

A developer needs to know which build captured a draft and which build
can reopen it. A moving branch and the JSON protocol number alone
cannot identify that build.

## Consequences

- Pin the tag for integrations. Keep the same build for a session.
- The [preview guide](../docs/release.md) states the supported scope.
  Later previews may change APIs, IDs and saved formats.
- Users need a Rust toolchain. Registry packages, prebuilt binaries
  and data migration remain separate work.
