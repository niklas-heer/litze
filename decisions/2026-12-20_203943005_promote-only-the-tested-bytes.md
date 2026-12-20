+++
schema_version = 1
id = "01MAAJX0MXCCWX1JJSW0VD80PJ"
title = "Promote only the tested bytes"
date = "2026-12-20"
status = "accepted"
tags = ["delivery"]
related_to = ["01MAAE1AVH64PPQWJG4JHEHCYC"]
+++
## Decision

Freeze a candidate and its verification recipe before selecting a worker.
Stage the exact bytes that passed. Promote them only under a separate
operator policy naming the plan, worker, destination and previous ticket.

## Why

A rebuild can produce different bytes even from the same source. A passing
report supplied with a contribution also says nothing about who ran it.
The coordinator accepts results only through its own local runner or a
live connection to a trusted SSH worker.

## Consequences

- A reviewer can run the same plan on either worker.
- Promotion can resume without the original source or a running worker.
- The operator must protect the policy and target directory. The worker
  never receives either one.
- Tickets authorize a local handoff. They provide no portable proof for
  another organization.
