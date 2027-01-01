# musegram-blood — Musegram Blood 转写

Musegram rewritten from scratch in Blood 0.0.30 (pinned, see
`toolchain.lock`). All 86 plugins carry real handlers (86/86, 143
flat commands); data formats are compatible with the production
files so migration is a file copy, not a conversion. Version single
source: repo-root `VERSION` (checked by `tools/check_version.sh`).

**Status: 2.0.1.** Single-binary process: core, MTProto, panel and
panel bot merged into one effectful process (dispatch executing
SendOp lists over the MTProto layer, live HTTP/tool execution,
session login). Cutover and rollback follow `docs/runbook.md`.
Known limits: some composite ops are explicit placeholders, and
sends to peers whose access_hash is not cached may be rejected
by Telegram.

## Layout

```
VERSION  toolchain.lock  LICENSE  THIRD_PARTY.md  install.sh
package.blood            core package (entry musegram.core.main, smoke)
src/core/                storage, plugin registry, dispatch, 86 plugins
src/mtproto/             MTProto session, TL/RPC, updates, media (own package)
src/panel/               panel HTTP service, 67 endpoints, webapp/ (own package)
src/panel_bot/           panel bot long-poll, restart report (own package)
mtproto-poc/             stage-1 PoC, archived; not built in releases
vendor/quickjs/          pinned QuickJS for the kitt shim (THIRD_PARTY.md)
tools/                   build_quickjs, build_release, acceptance,
                         check_version, desensitize_scan
tests/golden/            shadow-replay corpus documentation
docs/runbook.md          shadow / cutover / rollback / cleanup
```

Component detail: `src/mtproto/README.md`, `src/panel/README.md` +
`ENDPOINTS.md`, `src/panel_bot/README.md`. Core inventory is at the
end of this file.

## Build / test

Requires the pinned Blood toolchain and clang-19 (`toolchain.lock`).
On a linux aarch64 host:

```
export BLOOD_BIN=/path/to/blood BLOOD_CC=/usr/bin/clang-19
$BLOOD_BIN test                       # core incl. golden corpus
(cd src/mtproto   && $BLOOD_BIN test)
(cd src/panel     && $BLOOD_BIN test)
(cd src/panel_bot && $BLOOD_BIN test)
tools/acceptance.sh                   # smoke S1-S10 + real-device R1-R8
tools/build_release.sh                # dist/ rehearsal artifact, publishes nothing
```

`tools/acceptance.sh` without `BLOOD_BIN` reports auto items as
PENDING-AUTO and real-device items as PENDING-MANUAL; it never
silently passes what it did not run. Record finished manual items
with `ACCEPT_MANUAL_OK="S3m,R4"`.

## Run (current entries)

- Core: `musegram-blood-core` is a smoke entry over simulated
  messages (registry counts, dispatch samples, one collectbot plan,
  one kitt JS action). No login, no network.
- Panel: `musegram-blood-panel` serves the 67 endpoints + webapp.
  Config is re-read per request (`PANEL_CONFIG`, default
  `panel-config.json`; `PANEL_ROOT`, `PANEL_PORT` default 18787 in
  tests). Zero-config default for new installs: loopback bind +
  automatic tunnel, no domain or public port required; a custom
  domain/public bind is explicit opt-in via panel config
  (`publicBaseUrl`, `bindHost`). See `install.sh`.
- Panel bot: `musegram-blood-panel-bot` long-polls the Bot API,
  config hot-reloads per round (`PANEL_BOT_CONFIG` / `PANEL_CONFIG`).
- MTProto: `musegram-blood-mtproto` is the session-layer entry;
  do not run it against a session another instance holds
  (no dual-open, ever).

Example configs: `src/panel/config.example.json`,
`src/panel_bot/config.example.json` (placeholder values only).

## Configuration & data

- Runtime data (session, plugin state under `assets/`, collectbot
  registry, caches, logs) lives in the data directory, never in
  this repo: `.gitignore` covers it and
  `tools/desensitize_scan.sh` fails the tree if session/token/data
  files or credential shapes appear.
- Store format matches production: logical `*.json` maps to actual
  `*.jsonl` (snapshot line + shallow-merge lines, atomic collapse
  via tmp+rename, per-path lock). Plugin state keeps the production
  tpm shape including unknown fields.
- Deleted plugins (58 + quote) are blacklisted at registration and
  have no command, panel, or config entry; the golden corpus
  asserts they never resolve.

## Migration

Data migration is a file copy plus per-item reconciliation
(collectbot registry, shift schemes incl. `paused` values and
queue order, pmcaptcha four-layer config and lists, plugin state,
panel config). Rehearse on a backup copy first; the cutover window
runs the final copy only after Rust stops, and any reconciliation
failure rolls back instead of pushing through. Full sequence:
`docs/runbook.md`.

## Rollback

Stop Blood, export observation-period additions to Rust-readable
form, restore the Rust runtime dir and source data, start Rust,
smoke, report the merge result. Triggers and the pre-rehearsal
requirement are in `docs/runbook.md`. Rust artifacts and source
data stay untouched through the observation period.

## Release rehearsal

`tools/build_release.sh` builds the four aarch64 binaries, bundles
`install.sh`, webapp, example configs, `LICENSE`/`THIRD_PARTY.md`/
`VERSION`, and writes `SHA256SUMS` under
`dist/musegram-blood-<VERSION>-linux-aarch64/`. It publishes
nothing. The binaries dynamically link system libcrypto/zlib
(mtproto shim); QuickJS is statically linked from `vendor/`.

## Core inventory (`src/core/`, namespace `musegram.core`)

- `json_obj.blood` — ordered JSON object (key order + number text
  preserved), shallow merge, JSONL parse (snapshot + merge lines, torn
  lines skipped and counted).
- `store.blood` — Store: logical `*.json` -> actual `*.jsonl`, first
  line snapshot + later shallow-merge lines, writes collapse to a
  single-line snapshot via sibling tmp + rename, per-path advisory file
  lock (`<actual>.lock`) around every read-modify-write, per-instance
  cache for files < 5 MiB validated by size+mtime. `store_append_patch`
  appends a merge line; `store_load_plain`/`store_save_plain` handle
  pure-JSON files (collectbot `processed.json`) with no mapping.
- `plugin.blood` — PluginDef interface contract (name/desc/origin/core/
  auto_side_effect/flat commands with at most one alias each/help/
  handler id/on_message/on_start; Blood traits are pure-only so
  effectful handlers dispatch by id), Registry with registration
  validation (deleted 58 + quote blacklisted, duplicate command/alias
  rejected, restart must not have an alias), three-state state
  (enabled/disabled/uninstalled; unrecorded = enabled, auto-side-effect
  = disabled, core = always enabled, builtin cannot uninstall), state
  persistence in the production tpm shape (per-plugin inner object,
  unknown fields like desc/url/_updatedAt preserved; legacy
  enabled/installed booleans and builtin/config.json lists understood).
- `dispatch.blood` — command parsing (configurable prefix, default
  `.`), identity gate (only owner fixed id; sudo delegates only in
  whitelisted chats, empty whitelist denies all, sudo blacklist
  exec/tpm/bf/update/ssh/sudo/kitt/restart/panel/sub/git/openlist/da/
  warp checked after alias resolution), processed-message dedup by
  (chat_id, id) so a replayed `.restart` cannot restart twice,
  on_start/on_message hook collection.
- `samples.blood` — five S-tier core samples with real handlers:
  ping/help (flat, one command per line)/prefix/alias/loglevel.
- `env.blood` — effect seams for handlers: abstract sender
  (`SendOp` list on the outcome: edit/send/delete/forward/photo/doc/
  sticker/voice/convert_sticker/send_to_bot/poll_forward with detail
  argv), mock-replay HTTP queue + request log, external-tool stdout
  replay + argv log, and simulated MTProto-resolved state (members,
  admined chats, sticker ids, dc, configs). Handlers never touch
  Telegram, the network, or processes directly.
- `http_live.blood` — production HTTP transport over the Blood http
  client (`http.Client` service, root package dep + grants in
  `package.blood`/`package.lock`); compile-verified only, wired in
  when dispatch becomes effectful with MTProto.
- `s1_defs.blood` / `s1_text.blood` / `s1_media.blood` — S-tier
  batch 1, 24 plugins with real handlers: dig, re, bin, dc, diss,
  encode (+b64encode/b64decode/urlencode/urldecode), gt, qr, rate,
  weather, aff, oxost (0x0), parsehub, listusernames, sendLog
  (sendlog/log), eat (+eat2), eatgif, gif, clear_sticker (cs),
  audio_to_voice, pic_to_sticker (pts), sticker_to_pic (stp),
  atadmins, atall. 29 new flat commands; endpoint URLs, desc/help
  text, validation and output formats match the current Rust build.
- `m1_defs.blood` / `m1_common.blood` / `m1_core.blood` /
  `m1_remote.blood` / `m1_sys.blood` / `m1_hard.blood` — M-tier
  batch 1, 30 plugins with state/external-service handlers producing
  SendOp + Store actions against a simulated Store at production
  paths (sample data only): bf (+hf), exec, debug (id/entity/msg/
  echo), memory (+status/sysinfo), watchdog, keep_online,
  annualreport, admin_board, convert, copy_sticker_set (css), da,
  dme, getstickers, his, ids, manage_admin, ssh, sub, warp, sticker,
  sunremove, leech, theme, switch (logic layer only; real Blood
  version switching pending), tpm (three-state, panel-shared
  assets/tpm/state.json), panel, sudo, sure (blacklist incl. aliases,
  unset chat whitelist denies all), update, reload (restart only, no
  reload alias). External services are mock-replayed with production
  URLs asserted; subprocess argv is constructed and logged, never
  really executed.
- `l1_defs.blood` / `l1_common.blood` / `l1_a.blood` / `l1_b.blood` /
  `l1_c.blood` / `l1_xl.blood` / `l1_shift.blood` / `l1_d.blood` —
  L/XL batch, the remaining 25 official plugins (71 flat commands):
  aban (kick/ban/unban/mute/unmute/sb/unsb/refresh, batch waves by
  panel concurrency 1..16, FLOOD_WAIT backoff), acron, autodel,
  autodelcmd, autorepeat, checkin, clean, clean_member (5 modes,
  admin/owner always protected, search preview, limit), fbi, git
  (29 commands; gitdeleterepo requires the full owner/repo repeated
  as confirmation before any DELETE), goodnight (gn), google (g,
  direct scrape + Firecrawl fallback), keyword, lottery, mode,
  music, music_bot (mbs/mbkg/mbkw/mbqq/mbne/mbvk/mbym/netease),
  name (acn), openlist (op, saved-messages gate for service ops),
  pmcaptcha (pmc), sendat, shift (+shiftbackup), soutu,
  speedtest (st/speedlink/sl), trace. XL logic layer is complete:
  pmcaptcha four layers (allow layer, normal/no_common_group/
  reject_all policies, emoji+math captcha only, five independent
  fail switches over the archive+mute baseline, antiburst threshold
  floor 100 with serial queueing, initiated_bot_ids 24h exemption
  never whitelisted, blacklist/whitelist refresh merging Telegram
  blocked list and purging bots, zen warn/block/reset escalation);
  shift (paused semantics preserved on import, backup queue stored
  apart from rules so pausing/deleting one never touches the other,
  cycle detection on set and whole-batch import rejection,
  multi-condition AND filtering, customExt append/replace naming
  with native-forward fallback in the effectful layer, chain plan
  depth 5 stopping at paused rules); aban/clean_member batch
  permission checks and rate-limit planning. Auto-side-effect
  plugins (incl. fbi/lottery/trace) install disabled. Regex
  matching (keyword/shift whitelist) and name Unicode styling are
  approximated/recorded in the logic layer; real regex compilation
  and glyph rendering belong to the effectful layer.
- `collectbot.blood` — hard batch: collect-bot media listener
  logic (auto-side-effect, starts disabled, inert without
  COLLECTBOT_BOT_ID), extension classification full table
  (heic/avi/wav/m4a/epub/docx/xlsx/pptx included), dest/part
  planning mirroring mtproto `media.blood` DownloadJob fields,
  processed.json dedup (plain JSON, 426-entry semantics), startup
  (10s delay, 180min) + 5-minute (20min) rescan planning,
  3-parallel download waves, 3-attempt retry with file-reference
  refresh, owner notify text/link and Bot API retry plan,
  `.collectscan [minutes]` / `.collectscan compare <source>`, and
  the tg-collect bot.py contract (bot.py media branch skips,
  Musegram is the sole MTProto downloader; bot.py stays the token
  source). Downloads are simulated in tests; the MTProto layer
  fills dc_id/location_bytes and drives the real download.
- `kitt.blood` / `kitt_prelude.blood` / `kittshim.c` — hard batch:
  K.I.T.T JS triggers. `.kitt add/ls/rm/on/off` (three-line add,
  new tasks default disabled, assets/kitt/kitt_config.json shape),
  trigger runner (match 10s / action 60s, memory 32MiB, stack
  512KiB, step budget), and a flat C shim over QuickJS
  (vendor/quickjs, pinned 2025-04-26 static lib; rebuild with
  `tools/build_quickjs.sh`). Blood FFI cannot take a Blood closure
  as a C callback, so the host bridge is inverted: `__kitt_host`
  returns an unresolved Promise and queues the call, Blood
  performs the op (msg.reply/edit/delete/pin/unpin/markAsRead,
  client.sendMessage/getEntity/getMe, run, formatEntity, http via
  env_http, sleep recorded) and resumes the shim with an envelope
  JSON. Prelude carries the legacy context (msg/chat/sender/
  trigger/reply/client/_/axios/formatEntity/sleep/dayjs/run/Api/
  isEdited, lodash+dayjs+axios subsets). Known limits: isEdited
  always false, Api TL constructors/client.invoke throw explicit
  unsupported errors, reply/trigger messages are read-only,
  parallel host calls fulfill sequentially, JS CPU serializes
  across sessions in the shim.
- `catalog.blood` — all 86 plugins registered (25 builtin + 61
  official), 86/86 with real handlers. Flat command count is 143
  (aliases excluded; collectbot's command is collectscan).
- `main.blood` — smoke entry over simulated messages, one
  collectbot save plan, and one real kitt JS action.
- `*_tests.blood` — 132 tests (simulated-message dispatch, mock HTTP
  replay with URL assertions, tool stdout replay, XL pure-logic
  checks, collectbot simulated downloads, real QuickJS execution
  incl. host calls, timeout/step/memory interruption; no external
  network).

## Known limits

- Single binary (`musegram.main.main`, see `src/main/README.md`)
  wires config, session load (MBSESS01 / grammers conversion),
  MTProto client + updates poll, plugin on_start, panel HTTP,
  panel bot, SendOp executor to TL RPCs, Store persistence, live
  HTTP/tool two-pass dispatch, shadow mode with fake-transport
  replay, and .restart anti-replay.
- Still open: resolve env state from real chats/members/media
  (peer/access_hash population), collectbot/shift/pmcaptcha
  inbound orchestration, panel tools entities/sunremove/run real
  queries, flood-wait/reconnect hardening, some composite ops as
  explicit placeholders.
- Real-device acceptance items are tracked by
  `tools/acceptance.sh`.
