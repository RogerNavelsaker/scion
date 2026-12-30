# scion

Git-native live-state handoff and session continuation CLI + JSONL store, modeled on [`jayminwest/os-eco`](https://github.com/jayminwest/os-eco) (`seeds`, `mulch`, `canopy`).

## Why `scion`?

A knowledge base (`mem`, `mulch`) stores durable knowledge. What vanishes when an AI coding agent hits quota, crashes, or hands off mid-task is **live task state**: what is in flight, which approaches were ruled out, evidence-backed `Done` items, and the exact `Resume` command.

`scion` externalizes live handoff state into a structured JSONL store (`.scion/`) so any agent (Claude Code, Codex, Pi, Antigravity, Orca workers) can safely resume another's work.

## Core Design

- **Append-only JSONL store** (`.scion/handoffs.jsonl`) for state transitions, queries, and conflict-safe git history.
- **Phase-aware state machine:** `working | running_external | waiting_user | blocked` with `lease_until` and `expected_until` (ISO 8601 with offset) so long-running jobs are not falsely marked abandoned.
- **Evidence-backed `Done` items:** every completed step requires an evidence reference (`file:line`, `commit`, or `cmd` output); takeover re-verifies the last `Done` item before continuing.
- **7-section handoff view:** `Goal`, `Now`, `Done`, `Next`, `Gotchas`, `Resume`, plus frontmatter metadata (`task`, `status`, `phase`, `owner`, `updated`, `lease_until`, `expected_until`, `project`).

## Commands

Run `scion init` once in a repository. It creates `.scion/handoffs.jsonl` and ignores the disposable `.scion/index.db*` files.

```sh
scion new build-api --goal 'Implement the API' --owner codex
scion update build-api --now 'Adding handlers' --done 'Added route' --evidence 'cmd:cargo test' --next 'Review changes' --resume 'cargo test'
scion list --phase working
scion show build-api
scion resume build-api --owner reviewer --force
scion done build-api --evidence 'commit:abc123'
```

Add `--format json` (or `--robot`) to any command for the standard response envelope. Each mutation appends a complete handoff snapshot to `.scion/handoffs.jsonl`; list queries rebuild the disposable Turso index from that log.

`resume` refuses an unexpired lease unless `--force` is supplied. For `update` and `done`, supply `--owner` or set `SCION_OWNER` to reject writes when another owner holds the handoff; `--owner` takes precedence, and `--force` overrides the check. Calls without either identity remain permitted. Use `update --status` with `active`, `done`, `failed`, `cancelled`, or `superseded` to record a status; `--clear-next` and `--clear-gotchas` clear those lists. Use `--expected-until` with an RFC 3339 timestamp to override the external deadline. `history <task>` returns all snapshots in append order. Evidence must use a non-empty `store:`, `commit:`, `url:`, `file:`, or `cmd:` reference.

Output supports `--format table|json|toon`, `--robot`, and `--quiet`. `check --open-nudge` lists active handoffs.

`check --stop-guard` blocks incomplete active handoffs on every invocation. Repeated identical block details for the same task selection are suppressed for 60 seconds; the conflict exit status is unchanged, and changed reasons are shown immediately. The local `.scion/.stop-guard.json` cache is disposable and ignored by `scion init`.

Snapshots created by `new`, `update`, and `resume` capture the Git branch, HEAD, and working-tree dirty flag when Git is available. `resume` reports branch and HEAD changes since the previous captured state; absent Git state is reported as unknown. The capture occurs before the new snapshot is appended, so later changes to `.scion/` can themselves make the working tree dirty.

Use `scion pin <task> '<invariant>'` to keep an invariant in `[ACTIVE_CLIPBOARD]`, and `scion unpin <task> <index>` to remove it using the one-based index shown in `show`. Open nudges include the clipboard. Record a command before running it with `scion intent <task> '<command>'`; record its result with `scion outcome <task> <intent-id> --exit <code> [--evidence <ref>]`. Resume displays intents without outcomes. These commands record information and do not execute the command.

`scion verify-evidence <task>` checks evidence from completed items and outcomes. `file:path:line` resolves paths relative to the project root and checks that the line exists, `store:path` resolves paths within `.scion/`, and `commit:<revision>` checks for a Git commit. `cmd:` and `url:` are reported as unverified, and commands are never executed. The result contains per-reference statuses and a `verified` boolean; the command exits nonzero when a reference is missing or invalid. Unverified references make `verified` false without causing a nonzero exit.
