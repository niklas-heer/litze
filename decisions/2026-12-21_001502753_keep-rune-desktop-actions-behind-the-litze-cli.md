+++
schema_version = 1
id = "01MAAZ79K1R71DE3VNFEGEN9AV"
title = "Keep Rune desktop actions behind the Litze CLI"
date = "2026-12-21"
status = "accepted"
tags = ["desktop"]
+++
## Decision

Build Litze Desktop with Rust and Rune in a separate Cargo workspace.
Keep Git access, session files, review identities and recovery in the
CLI. Share the status types between the two executables. Build them
from the same source revision.

## Why

A developer needs to see several drafts at once and know which version
they are about to apply. A native window can show that comparison while
the CLI checks the files. Using the editor’s Rune stack lets us exercise
the same controls in a window and in automated rendering tests.

## Consequences

- Keep the rendering dependencies out of the core library and CLI.
- Parse diffs on a worker. Bind each diff and confirmation to the full
  saved review identity. Block writes when a refresh fails.
- Test the window against disposable Git projects and the real CLI.
  Keep checkout checks in one place for terminal and desktop users.
