# Litze command line for agents

Use [agent workspaces](agents.md) to coordinate edits in real directories.
This page covers the separate JSON interface for integrations.

The JSON commands read one request on standard input and print one
JSON document on standard output. Agents use it to combine named edits
against a base, run built-in checks, resolve conflicts and search for
changes that fail together. These checks never run shell commands. For saved
drafts and releases, use the separate [litze-sync command](sync.md).

Every request and response carries `"version": 1`. A response is a single
line ending in a newline. Object keys are sorted. Litze sorts changes, conflicts and
sides by name or path. Reordering the changes produces byte-identical
output across processes.

## Commands

| Command | What it does | Exit status |
| --- | --- | --- |
| `litze help` or `--help` | List commands and usage | 0 |
| `litze version` or `--version` | Print the package version | 0 |
| `litze example` | Print an example request, formatted for reading | 0 |
| `litze compose --json` | Combine the selected changes | 0 composed, 1 conflicts |
| `litze verify --json` | Combine them and run the checks | 0 pass, 1 fail or conflicts |
| `litze diagnose --budget N --json` | Test at most `N` selections of the changes | 0 |
| `litze explain conflict --json` | Describe each conflict and the resolutions it accepts | 0 |
| `litze demo [--json]` | Show the built-in retry-deadline scenario | 0 |

Run these commands from a checkout. The verification step exits with status 1
because the two policy changes miss the deadline together.

```sh
cargo build --locked
target/debug/litze example | target/debug/litze verify --json
target/debug/litze example | target/debug/litze diagnose --budget 8 --json
```

The four commands that read a request require `--json`. Without it they print
usage and exit with status 2. Run `litze demo` for the text walkthrough.

## Review two Git branches without switching

Suppose your HTTP client has two config files. The `more-attempts`
branch changes `config/retry.toml` and `longer-timeout` changes
`config/http.toml`. Both branches started from the same commit.

Use Git to read those files from the commits. This example needs Bash,
`jq` and the [installed command](release.md#install-from-source).
Run it from the root of your client repository. It makes no checkout
or index changes.

```bash
(
  set -euo pipefail
  a=$(git rev-parse --verify 'more-attempts^{commit}')
  b=$(git rev-parse --verify 'longer-timeout^{commit}')
  base=$(git merge-base "$a" "$b")
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  git show "$base:config/http.toml" > "$tmp/http"
  git show "$base:config/retry.toml" > "$tmp/retry"
  git show "$a:config/retry.toml" > "$tmp/a"
  git show "$b:config/http.toml" > "$tmp/b"

  jq -n --rawfile http "$tmp/http" --rawfile retry "$tmp/retry" \
    --rawfile a "$tmp/a" --rawfile b "$tmp/b" '{
      version: 1,
      base: {"config/http.toml": $http, "config/retry.toml": $retry},
      changes: [
        {name:"more-attempts", edits:[
          {op:"write", path:"config/retry.toml", content:$a}]},
        {name:"longer-timeout", edits:[
          {op:"write", path:"config/http.toml", content:$b}]}
      ],
      checks: [{kind:"deadline", limit_secs:6}]
    }' | litze diagnose --budget 4 --json |
    jq '.diagnosis | {complete, minimal_failing, largest_passing}'
)
```

With two attempts and a two-second timeout on the base, raising each
value to three breaks the deadline only when both changes are present.
Keep the extra attempt and ask the other author to revise the timeout,
or vice versa.

This checks only the named UTF-8 files and the deadline rule below.
It ignores all other changes on the branches, including uncommitted edits.
Git supplies the bytes. Litze neither imports the commit history nor
merges anything into your branch.

## Request

`litze example` prints this request. Two changes pass the deadline alone and
fail it together. A third change only edits documentation.

```json
{
  "version": 1,
  "base": {
    "config/http.toml": "timeout_secs = 2\n",
    "config/retry.toml": "attempts = 2\n",
    "docs/retries.md": "# Retries\n"
  },
  "changes": [
    { "name": "agent-a", "edits": [
      { "op": "write", "path": "config/retry.toml", "content": "attempts = 3\n" }
    ] },
    { "name": "agent-b", "edits": [
      { "op": "write", "path": "config/http.toml", "content": "timeout_secs = 3\n" }
    ] },
    { "name": "agent-docs", "edits": [
      { "op": "write", "path": "docs/retries.md",
        "content": "# Retries\n\nRequests retry within a six-second deadline.\n" }
    ] }
  ],
  "checks": [{ "kind": "deadline" }]
}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `version` | yes | Must be `1`. |
| `base` | yes | Map of path to UTF-8 file content. |
| `changes` | yes | Named changes. Each starts from `base` and applies its `edits` in order. Names must be unique. |
| `select` | no | Names of the changes to combine. Defaults to every change. |
| `checks` | for `verify` and `diagnose` | Built-in checks. An empty list is an error, because no checks would mean nothing was verified. |
| `resolutions` | no | Conflict decisions. See [Resolve a conflict](#resolve-a-conflict). |
| `expect_candidate` | no | For `compose` and `verify` only. A different candidate or a conflict exits with status 4. |

Litze rejects unknown fields, duplicate paths in the base and duplicate
participants in a resolution.

### Edits

| `op` | Fields | Effect |
| --- | --- | --- |
| `write` | `path`, `content` | Create or replace the file. Writing the base content back drops the edit. |
| `delete` | `path` | Remove an existing file. |
| `rename` | `from`, `to` | Move an existing file and keep its file identity, so another change's edit can follow it. |

Deleting or renaming a missing file is an `invalid-request` error. Its
`details` name the change and the index of the failing edit.

### Checks

| `kind` | Fields | Passes when |
| --- | --- | --- |
| `deadline` | `limit_secs` (6), `attempts_path` (`config/retry.toml`), `attempts_key` (`attempts`), `timeout_path` (`config/http.toml`), `timeout_key` (`timeout_secs`) | `attempts x timeout` is at most `limit_secs`. Values are read from `key = <integer>` lines. |
| `exists` | `path` | The file exists. |
| `absent` | `path` | The file does not exist. |
| `contains` | `path`, `text` | The file exists and contains `text`. |
| `lacks` | `path`, `text` | The file is missing or does not contain `text`. |

Every check also takes an optional `name`. Check names must be unique.
Defaults are `deadline` and `<kind> <path>`.

## Responses

Every command that reads a request returns `version`, `command` and `status`.
On a valid request, `base` gives the full tree ID. Each entry in `changes`
lists the change’s name, `change_id`, `revision_id`, path edits and
`renames`. Each move shows the original path in `from` and its final path
in `to`.

### compose and verify

A successful composition returns `status` set to `composed`. The `candidate`
object lists the names in `changes` and the resulting path edits in `edits`.
Each edit has a `path`, an `op` and, for writes, the new `content`. The
candidate’s `id` depends on the base, selected revisions and applied
`resolutions`. Reordering those inputs leaves the ID unchanged.

Verification returns `pass` or `fail`. The `checks` array has one row per
check in request order. Each row gives the check’s `name`, `status` and
`detail`. A successful check has a null detail. A failure explains why.
The `accepted` field holds the new tree ID if all checks passed and
`null` otherwise. The `evidence_id` identifies this candidate and these
named outcomes. It cannot authenticate a worker or identify the code
behind a check.

If the changes disagree, `status` is `conflicts`. Every entry in `conflicts`
gives the path, conflict ID, kind and possible choices. Its `sides` show each
change name, revision, file ID, operation and any new content or destination.
The kinds are `edit/edit`, `add/add`, `delete/edit`, `rename/rename`,
`delete/rename` and `path collision`. Even identical bytes can collide
when two different files move to the same destination.

### diagnose

`diagnose --budget N` tries at most `N` selections. It starts with all
selected changes, then tries the base alone if the budget allows. A zero
budget evaluates nothing. Each check run tests the selection against all
the rules together. The response includes the combined check’s name and
a `diagnosis` object.

| Field | How to read it |
| --- | --- |
| `records` | Each selection Litze tried, with its names, evaluation order, status, failure reason or conflicts. |
| `evaluated`, `checks_run` | A conflict costs one selection and skips the check. |
| `minimal_failing` | Each listed selection fails, and every smaller selection within it passes. An empty selection means the base itself fails. |
| `largest_passing` | These selections pass and no selection with more changes could pass. |
| `possible_minimal_failing`, `possible_largest_passing` | Observations that still need more tests to confirm. |
| `complete` | Every selection has a known result. With no renames, Litze can rule out groups with conflicting edits without testing each one. |
| `untested`, `untested_by_size` | How many results are unknown, overall and by selection size. A null count means Litze could not calculate it. |
| `next` | Up to five untested selections to try next. |

With the example request and `--budget 8`, Litze tests all eight selections.
It reports `[["agent-a", "agent-b"]]` as the minimal failing selection.
Either agent can safely combine work with `agent-docs`. A budget of three
leaves five outcomes unknown.

Diagnosis rejects `resolutions` and `expect_candidate` because the search
tries many candidates.

### explain conflict

This command describes the original conflicts without applying decisions.
It rejects `expect_candidate`. For each path, `base` shows the original
file, `summary` names the participants and `choices` lists the decisions
you can submit. If you already supplied a decision, `submitted.status`
tells you whether it is `current`, `stale` or an `invalid-choice`.

`unused_resolutions` lists submitted IDs missing from the initial conflicts.
A later decision can appear here because this command leaves earlier
decisions unapplied.
A selection without conflicts has `status` set to `clean`.

## Resolve a conflict

Copy one entry from `choices` into the request’s `resolutions` array.
Keep the conflict ID and all revision IDs exactly as returned. In this
example, agent B’s version wins. Each placeholder stands for the full
64-digit hexadecimal ID from Litze.

```json
{"resolutions": [{
  "conflict": "<conflict id>",
  "path": "config/http.toml",
  "choose": "agent-b",
  "revisions": {
    "agent-b": "<agent-b revision_id>",
    "agent-c": "<agent-c revision_id>"
  }
}]}
```

The CLI accepts one decision per conflict ID. Two conflicts can share
a path. For example, keeping an edited file after someone deleted it
can put it in the way of a file they moved there. Keep the first
decision and add a choice from the next `compose` response.

For path collisions, each choice includes a `file_id`. Keep that field.
One contributor can have two files competing for the same path. Picking
by name alone would leave the choice ambiguous.

`revisions` must name every participant of the conflict with its current
revision ID. If any participant has changed its edits since, the revision
IDs differ and the request fails with `stale-resolution` and exit status 4.
The error's `details` show the submitted and current revisions. Ask the
agent or person who decided to look at the new edits, then submit a new
choice. A decision about one revision never carries over to the next.

A decision whose conflict ID no longer appears during composition also
returns `stale-resolution`.

To make sure a later run checks exactly the candidate you reviewed, put its
ID in `expect_candidate`. Any other outcome, including new conflicts, fails
with `candidate-mismatch` and exit status 4.

## Errors

In JSON mode errors go to standard output. A stale decision looks like this.

```json
{
  "version": 1,
  "command": "verify",
  "status": "error",
  "error": { "code": "stale-resolution", "message": "...", "details": { } }
}
```

| Code | Exit | Cause |
| --- | ---: | --- |
| `usage` | 2 | Missing or invalid `--budget`, or an unknown option. |
| `invalid-json` | 3 | Standard input is not JSON. |
| `invalid-input` | 3 | Standard input could not be read. |
| `unsupported-version` | 3 | `version` is not `1`. `details.supported` lists accepted versions. |
| `invalid-request` | 3 | Unknown field, unknown change or check, duplicate name, impossible edit, empty selection or empty check list. |
| `diagnose-failed` | 3 | The library refused the diagnosis, for example because of the number of changes. |
| `stale-resolution` | 4 | A resolution names other revisions than the current participants, or no conflict. |
| `candidate-mismatch` | 4 | The result is not the candidate named in `expect_candidate`. |

In JSON mode an unknown command returns a `usage` error. Without `--json`,
usage errors go to standard error. Both exit with status 2.

## Limitations

- File content is UTF-8 text. Binary files cannot be sent yet.
- Checks are limited to the built-in kinds above. You cannot run your own
  tests or commands through the CLI.
- Nothing is stored between runs. The agent keeps the request and resends
  it. Rebuilding a base from a path map loses earlier rename history.
  Use the library’s snapshot records to carry identities across bases.
  IDs are stable across runs of the same Litze build. Compare IDs only
  between runs of the same version.
- `diagnose` explores the whole selection space, which grows as `2^n`.
  Choose a budget before you start. It limits selections, not wall time.
  Counts may be null for large searches. Use a parser that can read 64-bit
  integers when counts exceed JavaScript’s safe integer range.
