+++
schema_version = 1
id = "01MAAVAJTB860R1F9ZFXA4TA4D"
title = "Build the Litze website from repository guides"
date = "2026-12-20"
status = "accepted"
+++
## Decision

Publish the Markdown in `docs/` alongside the interactive demo on litze.nheer.io.
Use a standalone Rust tool to render the guides, check their links and build
a static search index. Check the demo data against the CLI in CI.

## Why

A developer trying Litze should be able to go from a failing combination
to a command that reproduces it. Keeping a second copy of the instructions
on the website would let those commands drift apart.

## Consequences

- A guide has one source in Git. Its headings provide links to individual sections.
- The generator has its own Cargo lockfile. Using the Litze library adds no Markdown dependencies.
- The website needs a fresh build before deployment. Wrangler runs it against the current checkout.
