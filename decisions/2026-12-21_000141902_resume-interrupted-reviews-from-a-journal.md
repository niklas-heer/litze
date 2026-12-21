+++
schema_version = 1
id = "01MAAYEVGE130WF1F0PP0XBFQ6"
title = "Resume interrupted reviews from a journal"
date = "2026-12-21"
status = "accepted"
tags = ["workspaces"]
+++
## Decision

Save a journal in the session before changing the first checkout file.
Finish an interrupted apply from the same frozen review. Check every
affected path before resuming.

## Why

A process can stop after writing part of a review. Reapplying a patch
expects all the original files. Rolling back could erase later edits.

## Consequences

- Bind the journal to the checkout, commit, review and file contents.
  Replace files individually with a rename from the same directory.
- Accept either the original or the reviewed file during recovery.
  If a path contains another edit, leave it alone and report it.
- Writers must pause during apply and recovery. The journal handles
  process interruption. A power loss can still damage local data.
