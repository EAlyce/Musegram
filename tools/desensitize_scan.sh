#!/bin/sh
# Pre-commit desensitization scan. Fails on: device model / OS build
# strings, personal identifiers, credential shapes, session/token
# files present in the tree. Allowlisted by design (functional data,
# not personal data): the public Musegram repository URL, Telegram
# public DC addresses, example/test fixtures, city lookup tables,
# production-semantics default paths (/root/...) that config can
# override. Run from anywhere; scans the repo root.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
fail=0
scan() {
    desc="$1"; pattern="$2"
    hits="$(grep -rniE "$pattern" . --exclude-dir=vendor --exclude-dir=dist \
        --exclude=desensitize_scan.sh 2>/dev/null || true)"
    if [ -n "$hits" ]; then
        echo "HIT [$desc]:"; echo "$hits" | head -20; fail=1
    fi
}
# Device / OS fingerprints must never enter public records.
scan "device-model" 'redmi|k70e|hyperos|dimensity|天玑|澎湃os'
# Personal identifiers (owner handles, home city as a person marker
# is only flagged with a handle; the weather city table is data).
scan "personal-handle" 'perryhine'
# Credential shapes: bot tokens, GitHub tokens, API keys, PEM keys.
scan "bot-token" '[0-9]{8,10}:AA[A-Za-z0-9_-]{30,}'
scan "github-token" 'ghp_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{20,}'
scan "api-key" 'sk-[A-Za-z0-9]{32,}'
scan "private-key" 'BEGIN [A-Z ]*PRIVATE KEY'
# Session / token / runtime data files must not exist in the tree.
files="$(find . -path ./vendor -prune -o -path ./dist -prune -o \
    \( -name '*.session' -o -name '*.session-journal' -o -name '*.jsonl' \
       -o -name 'panel-config.json' -o -name 'processed.json' \) -print)"
if [ -n "$files" ]; then echo "HIT [runtime-data-files]:"; echo "$files"; fail=1; fi
# .gitignore must cover the runtime-data classes.
for pat in '*.session' 'panel-config.json' 'assets/' 'dist/'; do
    grep -qxF "$pat" .gitignore || { echo "HIT [gitignore missing: $pat]"; fail=1; }
done
[ "$fail" = 0 ] && echo "desensitize_scan: OK" || { echo "desensitize_scan: FAIL"; exit 1; }
