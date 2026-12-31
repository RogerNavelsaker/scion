# Scion Phase 1: shared stats and store lock migration

Implement scion participation in suite Phase 1 #5 and the global store lock migration contract, then package the verified source in the independent nixpkg-scion lane.

## Ownership and sources

This spec and `.espalier/docs/plans/suite-phase1-rollout.md` are both owned by local seed `suite-phase1-local-plan-d4f9c2`. The local implementation seeds are `suite-phase1-local-plan-8fa112` (shared stats), `suite-phase1-local-plan-80216b` (store locks), and `suite-phase1-local-plan-096c82` (nixpkg-scion). Global references: PR #27 at `e7e96af220b406279a1c0c968d5a28e836cbb476`, `/workspace/home/suite-phase1-global-plan/docs/plans/suite-phase1-spec.md`, global Espalier spec `suite-phase1`, plan `suite-phase1-rollout`, epic `main-96eb41`, consumer coordinator `main-2b7200`, package coordinator `main-f33057`, and Rhizome SHA gate `main-55b710`.

## Acceptance

- Wire the shared `rhizome::output::OutputArgs --stats`, `apply_global_output_flags`, `emit_with_stats`, and `emit_error_code` behavior through scion parsing, success and failure output, and Clap usage errors. `--stats` reports byte lengths of compact JSON and TOON serialized Envelopes without a trailing newline; `--quiet --stats` leaves stdout empty and emits stats on stderr. This is shared output wiring; Seeds-only robot triage is outside scion scope.
- Account for all six baseline `FileLock::acquire` matches in `src/main.rs`: five production paths and one `cfg(test)` helper. Migrate each production `.scion/.lock` acquisition to `FileLock::acquire_nofollow` using the canonical store root, retaining the 5 second timeout and Shared/Exclusive mode. Keep reads Shared and mutations/rebuilds Exclusive; preserve the live handoff JSONL, todo transitions, and index rebuild behavior. Timeout is `Conflict`/exit 4 and symlinked store/lock paths fail closed.
- The independent nixpkg-scion packaging lane begins after verified scion source and the shared Rhizome pin. Restore `doCheck`; record source and shared Rhizome revisions, package revision, cargoHash/outputHashes and lock changes, Nix command and result.

## External gates

Local source development may use a candidate Rhizome revision after design review. Final verified source and the package require the actual merged 40-hex Rhizome `main` SHA recorded by coordinator seed `main-55b710`. The package lane is independently tracked by `main-f33057`; no coordinator seed is a local dependency edge.
