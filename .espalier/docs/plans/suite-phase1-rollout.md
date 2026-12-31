# Scion Phase 1 rollout

Wire shared stats and migrate all six baseline store-lock calls in scion, then hand the verified source to the independent nixpkg-scion lane.

1. Implement shared `--stats` output wiring for scion parsing, success and failure envelopes, including malformed CLI input; verify compact JSON/TOON byte accounting and quiet behavior. This is not Seeds-only robot triage.
2. Audit six baseline `FileLock::acquire` occurrences (five production and one `cfg(test)` helper). Migrate every production lock to symlink-safe `acquire_nofollow` with the `.scion` root and 5 second timeout. Preserve Shared readers, Exclusive writers, and lock-held helper behavior for handoff reads/writes, todo transitions, and index rebuild.
3. Verify source behavior and record the source revision. Candidate Rhizome is allowed for local development; final source pin must be the merged 40-hex Rhizome `main` SHA recorded by `main-55b710`.
4. Start independent nixpkg-scion packaging after verified source and shared pin. Restore `doCheck`, update hash/lock metadata as needed, and record package revision and Nix verification evidence.

External gates: `main-55b710` supplies the exact merged Rhizome SHA; `main-f33057` tracks cross-repository packaging closure. These coordinator IDs are references only and do not appear in local dependency edges. Both records are owned by local epic `suite-phase1-local-plan-d4f9c2`.
