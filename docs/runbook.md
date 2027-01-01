# Cutover / rollback runbook (Blood)

Status: preparation only. Production (Rust) is untouched until the
cutover window; nothing here authorizes starting it early.
Hard constraint: never dual-open one session (same auth_key) from
two processes.

## Shadow layers (before cutover, in order)

1. Offline replay: `blood test` (golden corpus, `tests/golden/`).
2. Test account: Blood full path on an independent account/session,
   isolated data dir, ports, tunnel/domain.
3. Production-data copy: migration rehearsal + read-only checks on
   a backup copy; no Telegram connection, no production writes.

Semantic differences found in shadow are registered one by one;
fixes land in Blood, production-behavior questions are decided
against the invariant list, never silently changed in transcription.

## Cutover (serial, each step has a confirmation point)

1. Full production backup (standard backup + session + runtime dir
   snapshot), restore verified. Rollback rehearsal already done.
2. Freeze writes: stop shift queue intake and collectbot intake
   (schemes and core state untouched); announce freeze start.
3. Stop Rust gracefully; confirm process exit, ports free, session
   file has no writer.
4. Final migration on production source data; per-item reconciliation
   report written to disk. Failure = roll back, do not push through.
5. Start Blood on the new data dir, read-only self-check first
   (session login, read-only RPC, updates state, panel health, bot
   long-poll); only then enable command dispatch and queues.
6. Unfreeze shift/collectbot; run the smoke list
   (`tools/acceptance.sh`, S1-S10 + manual items).
7. Observation period: Rust artifacts and source data stay in place;
   all cleanup is postponed until it ends clean.

## Rollback

Triggers (any): session login failure/flapping; updates loss or
duplicate dispatch; command mis-execution (non-owner executed, sudo
blacklist bypassed); collectbot/shift data mismatch or queue
disorder; panel/bot unavailable without a quick fix; crash loop.

Steps: stop Blood -> export observation-period additions (new
collects, queue items, list changes) to Rust-readable form ->
restore Rust runtime dir and source data -> start Rust and smoke ->
report rollback + data-merge result. The export tool must have been
rehearsed in shadow (Blood write -> export -> Rust read-back)
before it may enter a cutover window.

## Cleanup (only after a clean observation period)

List first, owner confirms scope, delete item by item, re-check:
Node-era leftovers, Rust binaries/runtime/session copies, old config
formats, deleted-plugin residue, stale build/fbi caches, backup
rotation (keep at least one restorable standard backup). Migration
tooling is archived out of the main line; golden fixtures for
deleted plugins are removed.
