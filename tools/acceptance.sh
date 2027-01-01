#!/bin/sh
# Acceptance checklist automation.
#   S1-S10: cutover smoke list (planning doc appendix, observation
#           period release standard)
#   R1-R8:  real-device / real-account items (planning doc 8.2,
#           incompressible; always manual)
# Auto items run when a Blood toolchain is available:
#   BLOOD_BIN=/path/to/blood BLOOD_CC=/usr/bin/clang-19 tools/acceptance.sh
# Without it, auto items report PENDING-AUTO (not silently passed).
# Manual items report PENDING-MANUAL until a human records them:
#   ACCEPT_MANUAL_OK="S3,S4" tools/acceptance.sh   (comma list done)
# Exit: 0 when no FAIL; --strict also fails on any PENDING.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
STRICT=0; [ "${1:-}" = "--strict" ] && STRICT=1
PASS=0; FAIL=0; PEND=0
report() { # id status text
    printf '%-4s %-14s %s\n' "$1" "$2" "$3"
    case "$2" in
        PASS) PASS=$((PASS+1)) ;;
        FAIL) FAIL=$((FAIL+1)) ;;
        *) PEND=$((PEND+1)) ;;
    esac
}
manual() { # id text
    case ",${ACCEPT_MANUAL_OK:-}," in
        *",$1,"*) report "$1" PASS "$2 [manual, recorded]" ;;
        *) report "$1" PENDING-MANUAL "$2" ;;
    esac
}
# --- toolchain test runs (cached per package) ---
TEST_CORE=""; TEST_MTPROTO=""; TEST_PANEL=""; TEST_BOT=""
run_tests() {
    [ -n "${BLOOD_BIN:-}" ] && [ -x "${BLOOD_BIN:-}" ] || return 1
    export BLOOD_CC="${BLOOD_CC:-/usr/bin/clang-19}"
    TEST_CORE="$(cd "$ROOT" && "$BLOOD_BIN" test 2>&1 | tail -1)"
    # Subpackages may be merged into the root package; then the
    # root test run covers them and their lines mirror it.
    if [ -f "$ROOT/src/mtproto/package.blood" ]; then
        TEST_MTPROTO="$(cd "$ROOT/src/mtproto" && "$BLOOD_BIN" test 2>&1 | tail -1)"
    else TEST_MTPROTO="$TEST_CORE (merged into root package)"; fi
    if [ -f "$ROOT/src/panel/package.blood" ]; then
        TEST_PANEL="$(cd "$ROOT/src/panel" && "$BLOOD_BIN" test 2>&1 | tail -1)"
    else TEST_PANEL="$TEST_CORE (merged into root package)"; fi
    if [ -f "$ROOT/src/panel_bot/package.blood" ]; then
        TEST_BOT="$(cd "$ROOT/src/panel_bot" && "$BLOOD_BIN" test 2>&1 | tail -1)"
    else TEST_BOT="$TEST_CORE (merged into root package)"; fi
    echo "core:      $TEST_CORE"
    echo "mtproto:   $TEST_MTPROTO"
    echo "panel:     $TEST_PANEL"
    echo "panel_bot: $TEST_BOT"
}
HAVE_TESTS=0
if run_tests; then HAVE_TESTS=1; else echo "no BLOOD_BIN: auto test items PENDING-AUTO"; fi
auto_test() { # id resultline text
    if [ "$HAVE_TESTS" = 0 ]; then report "$1" PENDING-AUTO "$3";
    elif echo "$2" | grep -q "failed=0"; then report "$1" PASS "$3";
    else report "$1" FAIL "$3"; fi
}
echo "== cutover smoke S1-S10 =="
auto_test S1 "$TEST_CORE" "owner cmd ok / stranger zero-exec / sudo blacklist denied (golden A,B)"
auto_test S2 "$TEST_CORE" "restart once, no replay (golden C); bot elapsed-time report = R6 manual"
manual    S2m "bot edits original message with restart elapsed time, once"
auto_test S3 "$TEST_CORE" "collectbot save/skip/dedup/size-cap logic (golden G)"
manual    S3m "collectbot real large file lands in OpenList, record count increments"
auto_test S4 "$TEST_CORE" "shift filters/paused/chain logic (golden F)"
manual    S4m "shift 3 schemes paused=false preserved, one real forward, stop-queue leaves schemes+core"
auto_test S5 "$TEST_CORE" "pmcaptcha stranger/initiated-bot/burst logic (golden E)"
manual    S5m "pmcaptcha real stranger DM triggers verify, initiated bot not intercepted, list counts match"
auto_test S6 "$TEST_PANEL" "panel 67 endpoints, three-state, unauthenticated 401 (panel tests)"
manual    S6m "panel phone login, per-page check (badges, state list, dialogs, nav bar)"
auto_test S7 "$TEST_CORE" "86 plugins / 143 commands, deleted 58 + quote no entry (golden D)"
auto_test S8 "$TEST_MTPROTO" "updates gap-fill/dedup logic (mtproto tests)"
if tools/desensitize_scan.sh >/dev/null 2>&1; then
    report S8b PASS "no credential shapes / session files in tree (desensitize_scan)"
else
    report S8b FAIL "desensitize_scan hits"
fi
manual    S8m "updates backlog after real disconnect: no loss, no duplicates; live logs carry no credentials"
manual    S9  "standard backup generated and restore rehearsed, same size class"
manual    S10 "rollback export rehearsed (Blood write -> export -> Rust read-back), Rust artifacts retained"
echo "== real-device R1-R8 (manual by definition) =="
manual R1 "test account full path: login, 41 RPCs, updates backlog, large media round-trip"
manual R2 "panel phone per-page: login, three-state, state list, file window, tunnel+domain modes"
manual R3 "pmcaptcha four quadrants on device: human/bot x initiated/passive, real disposal actions"
manual R4 "collectbot large-file save to OpenList on the real link"
manual R5 "shift real forwarding and stop-queue semantics on real schemes/targets"
manual R6 "restart closed loop on device: once, no replay, bot report"
manual R7 "cutover window + observation period (full active day), rollback rehearsal first"
manual R8 "external endpoints TLS 1.3 reachability one by one (incl. Bot API, notify channel)"
echo "== summary: PASS=$PASS FAIL=$FAIL PENDING=$PEND =="
[ "$FAIL" = 0 ] || exit 1
[ "$STRICT" = 1 ] && [ "$PEND" != 0 ] && exit 1
exit 0
