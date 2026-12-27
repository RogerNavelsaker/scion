# scion

Git-native live-state handoff and session continuation CLI + JSONL store.

## Stack & Conventions

- Runtime: Bun / TypeScript
- Store: `.scion/` JSONL files
- Follow `os-eco` (`seeds`, `mulch`, `canopy`) CLI conventions: JSON output mode (`--json`), deterministic exit codes, zero-daemon local-first operation.
