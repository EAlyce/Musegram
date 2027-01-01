#!/usr/bin/env bash
# Musegram Rust -> Blood cutover checklist, scripted (planning doc 6.2).
#
# Default mode is DRY-RUN: it only reads the production tree, runs the
# migration into an isolated staging dir, verifies reconciliation, and
# prints the exact commands the real cutover would run. It never stops,
# freezes, or writes to production.
#
# Real cutover requires ALL of:
#   cutover.sh --execute
#   CONFIRM_CUTOVER=1
#   BLOOD_CMD='<command that starts Blood with $BLOOD_ROOT as data root>'
# Optional:
#   HEALTH_URL=http://127.0.0.1:8787/health   (Blood read-only self-check)
#   FREEZE_CMD / UNFREEZE_CMD                 (stop/start new shift +
#                                              collectbot intake; scheme
#                                              and process state untouched)
#   EXPECT_COLLECT=426 EXPECT_SHIFT_RULES=3   (reconciliation hard gates)
#
# Steps (strictly serial, any failure stops in place):
#   1 backup    standard backup + session/config snapshot (0600 dir)
#   2 freeze    FREEZE_CMD if given, else manual confirmation point
#   3 stop      systemctl stop musegram; confirm process/port released
#   4 migrate   final migration Rust root -> Blood root + verify
#   5 start     BLOOD_CMD in read-only self-check posture; HEALTH_URL poll
#   6 smoke     print checklist; UNFREEZE_CMD only after operator confirms
# Rollback (planning 6.3): stop Blood, run
#   migrate_data.py rollback --src "$BLOOD_ROOT" --dst "$RUST_ROOT"
# then systemctl start musegram. Rust tree is never deleted by this script.
set -euo pipefail

RUST_ROOT="${RUST_ROOT:-/root/musegram}"
BLOOD_ROOT="${BLOOD_ROOT:-/root/musegram-blood-data}"
STAGING_ROOT="${STAGING_ROOT:-/root/blood-test/migration-dryrun/blood-data}"
BACKUP_DIR="${BACKUP_DIR:-/root/musegram-backups}"
SERVICE="${SERVICE:-musegram}"
EXPECT_COLLECT="${EXPECT_COLLECT:-426}"
EXPECT_SHIFT_RULES="${EXPECT_SHIFT_RULES:-3}"
TOOL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MIGRATE=(python3 "$TOOL_DIR/migrate_data.py")

MODE="dry-run"
if [[ "${1:-}" == "--execute" ]]; then
  MODE="execute"
elif [[ -n "${1:-}" ]]; then
  echo "usage: cutover.sh [--execute]" >&2; exit 2
fi

log() { printf '[cutover:%s] %s\n' "$MODE" "$*"; }
would() { log "WOULD RUN: $*"; }

if [[ "$RUST_ROOT" == "$BLOOD_ROOT" ]]; then
  echo "RUST_ROOT and BLOOD_ROOT must differ" >&2; exit 2
fi

if [[ "$MODE" == "dry-run" ]]; then
  log "read-only rehearsal: $RUST_ROOT -> $STAGING_ROOT"
  "${MIGRATE[@]}" migrate --src "$RUST_ROOT" --dst "$STAGING_ROOT" \
    --expect-collect "$EXPECT_COLLECT" \
    --expect-shift-rules "$EXPECT_SHIFT_RULES" \
    --report "$STAGING_ROOT.report.json"
  "${MIGRATE[@]}" verify --src "$RUST_ROOT" --dst "$STAGING_ROOT"
  log "reconciliation OK. Real cutover would then:"
  would "mkdir -m 700 $BACKUP_DIR/pre-blood-<ts> && standard backup + cp session/config/.env (0600)"
  would "freeze intake: ${FREEZE_CMD:-<manual: pause shift/collectbot intake, schemes untouched>}"
  would "systemctl stop $SERVICE && confirm process exited and panel port released"
  would "migrate_data.py migrate --src $RUST_ROOT --dst $BLOOD_ROOT --expect-collect $EXPECT_COLLECT --expect-shift-rules $EXPECT_SHIFT_RULES"
  would "migrate_data.py verify --src $RUST_ROOT --dst $BLOOD_ROOT"
  would "start Blood read-only self-check: ${BLOOD_CMD:-<BLOOD_CMD unset>} (data root $BLOOD_ROOT, session musegram.session.bin)"
  would "poll HEALTH_URL=${HEALTH_URL:-<unset>} until 200; check session login + read-only RPC + updates state"
  would "smoke: owner command ok / non-owner zero-exec / sudo blacklist / panel login / bot restart report / collectbot one / shift one / pmcaptcha stranger"
  would "unfreeze intake: ${UNFREEZE_CMD:-<manual>} and enter observation period (Rust tree retained)"
  log "dry-run complete; production untouched"
  exit 0
fi

# ---- execute path -------------------------------------------------------
if [[ "${CONFIRM_CUTOVER:-}" != "1" ]]; then
  echo "refusing: set CONFIRM_CUTOVER=1 to execute" >&2; exit 2
fi
if [[ -z "${BLOOD_CMD:-}" ]]; then
  echo "refusing: BLOOD_CMD is unset (Blood start command not decided)" >&2
  exit 2
fi
if [[ -e "$BLOOD_ROOT/migration-manifest.json" && "${ALLOW_EXISTING_BLOOD_ROOT:-}" != "1" ]]; then
  echo "refusing: $BLOOD_ROOT already holds a migration; set ALLOW_EXISTING_BLOOD_ROOT=1 to replace" >&2
  exit 2
fi

TS="$(date +%Y%m%d%H%M%S)"
SNAP="$BACKUP_DIR/pre-blood-$TS"
log "1/6 backup -> $SNAP"
mkdir -p "$BACKUP_DIR"; chmod 700 "$BACKUP_DIR"
mkdir -m 700 "$SNAP"
"${MIGRATE[@]}" backup --src "$RUST_ROOT" --out "$SNAP/standard-backup.tar.gz"
for f in musegram.session config.json .env; do
  [[ -e "$RUST_ROOT/$f" ]] && cp -a "$RUST_ROOT/$f" "$SNAP/$f"
done
chmod 600 "$SNAP"/* 2>/dev/null || true

log "2/6 freeze intake"
if [[ -n "${FREEZE_CMD:-}" ]]; then
  bash -c "$FREEZE_CMD"
else
  read -r -p "Freeze shift/collectbot intake manually, then type FREEZE: " ans
  [[ "$ans" == "FREEZE" ]] || { echo "aborted before stop" >&2; exit 1; }
fi

log "3/6 stop Rust ($SERVICE)"
systemctl stop "$SERVICE"
for _ in $(seq 1 30); do
  systemctl is-active --quiet "$SERVICE" || break
  sleep 1
done
if systemctl is-active --quiet "$SERVICE"; then
  echo "Rust still active; aborting (session must not be double-opened)" >&2
  exit 1
fi

log "4/6 final migration + verify"
"${MIGRATE[@]}" migrate --src "$RUST_ROOT" --dst "$BLOOD_ROOT" \
  --expect-collect "$EXPECT_COLLECT" \
  --expect-shift-rules "$EXPECT_SHIFT_RULES" \
  --report "$SNAP/migration-report.json"
"${MIGRATE[@]}" verify --src "$RUST_ROOT" --dst "$BLOOD_ROOT"

log "5/6 start Blood (read-only self-check first)"
BLOOD_ROOT="$BLOOD_ROOT" bash -c "$BLOOD_CMD"
if [[ -n "${HEALTH_URL:-}" ]]; then
  ok=""
  for _ in $(seq 1 60); do
    if curl -fsS -o /dev/null "$HEALTH_URL"; then ok=1; break; fi
    sleep 2
  done
  [[ -n "$ok" ]] || { echo "health check failed: $HEALTH_URL" >&2; exit 1; }
  log "health OK: $HEALTH_URL"
fi

log "6/6 smoke checklist (confirm each before unfreeze):"
cat <<'SMOKE'
  [ ] owner fixed-ID command executes; non-owner ID zero-exec; sudo blacklist refused
  [ ] .restart once, no replay, bot edits restart report once
  [ ] collectbot: one new large file lands in OpenList, count increments
  [ ] shift: 3 schemes paused=false, one forward succeeds, stop-queue semantics intact
  [ ] pmcaptcha: stranger triggers verify; initiated bot not intercepted; list counts match
  [ ] panel: phone login ok, unauthorized API 401, three-state badges correct
  [ ] plugins: 86 total, deleted 58 + quote have no entry
  [ ] updates: reconnect after gap, no loss/dup; logs carry no secret plaintext
SMOKE
read -r -p "All smoke items pass? Type UNFREEZE to release intake: " ans
if [[ "$ans" == "UNFREEZE" ]]; then
  [[ -n "${UNFREEZE_CMD:-}" ]] && bash -c "$UNFREEZE_CMD"
  log "unfrozen; observation period starts. Rust tree retained at $RUST_ROOT"
  log "rollback if needed: stop Blood; migrate_data.py rollback --src $BLOOD_ROOT --dst $RUST_ROOT; systemctl start $SERVICE"
else
  log "left frozen for operator decision; Blood running, intake still frozen"
fi
