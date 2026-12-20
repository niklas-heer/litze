+++
schema_version = 1
id = "01MAAG00RB1KTVXWTGWVWH42S0"
title = "Synchronize trusted stores by immutable record"
date = "2026-12-20"
status = "accepted"
tags = ["synchronization"]
related_to = ["01MAAE1AVH64PPQWJG4JHEHCYC"]
+++
## Decision

Exchange all immutable records between two trusted stores. Send missing
records in dependency order. Acknowledge uploads only after the receiving
store has made them durable. Stop before transferring records if the same
candidate has different release evidence on each side.

## Why

Two agents can edit offline and reconnect in either order. The reviewer
needs both drafts. If the connection drops after publication, the next
exchange must find the [original release](./2026-12-20_191441649_keep-local-releases-immutable-and-retry-them-by-candidate-id.md)
and its checks.

## Consequences

- Retry from the first missing record. Restart any interrupted record.
- Each peer can read every draft and supply releases. Use separate stores
  for different audiences and SSH between machines.
- Stop writers during exchange. Even an idle exchange reads both stores
  and sends both inventories.
