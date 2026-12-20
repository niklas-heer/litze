+++
schema_version = 1
id = "01MAAHCJJEMQY1PA49KBQVMPQG"
title = "Pin workspaces and share clean files"
date = "2026-12-20"
status = "accepted"
tags = ["workspaces"]
related_to = ["01MAA9AN1G8CEVDZQGT0S7HBBV", "01MAAG00RB1KTVXWTGWVWH42S0"]
+++
## Decision

Pin each workspace to a tree ID. Keep its file list and private edits
on disk. Fetch clean files by blob ID on first read and share verified
copies across workspaces. Put the Linux FUSE adapter in `litze-mount`.

## Why

One agent can publish a new snapshot while another has a directory open.
Reading a name from that listing must still return the version the reader
saw. Evicting a downloaded file must leave both agents’ edits intact.

## Consequences

- Pinning transfers the full list of paths and IDs. File bytes can wait.
- Offline, a missing blob raises a network error. A deletion stays absent.
- Checkpointing requires the original snapshot in a local store. A mounted
  rename becomes a deletion and a write.
- Sharing a cache assumes the agents trust one another. Each workspace
  has one writer.
