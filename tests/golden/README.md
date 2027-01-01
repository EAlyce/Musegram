# Golden shadow-replay harness

Offline replay layer of the shadow plan: a fixed, desensitized
message corpus replayed through the Blood dispatch/logic layer,
asserting expected production (Rust 1.1.1) semantics case by case.
No Telegram login, no production data, no network.

- Corpus + assertions: `src/core/golden_tests.blood` (in-package
  tests, so `blood test` at the repo root runs them every time).
- Runner: `BLOOD_BIN=... tools/acceptance.sh` (S1-S8 auto items map
  onto these sections), or plain `blood test`.

## Coverage matrix

| Section | Scenario | Assertions |
|---|---|---|
| A | Command four quadrants | owner (incl. blacklisted cmd, unknown, plain text, `.ping!` non-command, uppercase), sudo whitelisted/outside/empty-whitelist, stranger silence, channel-id is not owner |
| B | Sudo blacklist | all 15 named commands denied for sudo (reload = unknown, never executed), command-alias (`op`), plugin-sibling (`hf`), user-alias smuggling, non-blacklisted sudo still works |
| C | Restart anti-replay | first restart acts, exact replay deduped, same id other chat acts, fresh restart acts, restart-alias registration rejected |
| D | Deleted plugins | all 59 names (58 + quote): not registered, command token never resolves to a deleted plugin, re-registration rejected; catalog 86 / 143 commands |
| E | pmcaptcha private chat | self/whitelist/verified/history allow, no-common-group reject, emoji captcha, pending reply, blacklist word, bot passive reject vs initiated-bot 24h exemption vs expired vs bot history, antiburst queue at 100 (whitelist exempt), reject_all zen incl. whitelisted, disabled, captcha verdicts pass/retry/fail/ignore |
| F | Shift forwarding | forward happy path; each AND filter skips independently (text/ext/size/link/sender-kind/type/edited), noforwards deletes rule, paused skips first, chain stops at paused, cycle detection |
| G | Collectbot media | save plan (category dir, .part path, tag), every skip reason (unconfigured/not-bot/not-outgoing/no-media/too-big), exactly-4GiB saves, processed-registry dedup, name-collision fallthrough, parallel cap 3 |
| H | Kitt triggers | new tasks default disabled, explicit enable, match/action sends, non-match silence, broken match isolated, sudo cannot drive kitt |

Denial outcomes additionally assert empty sends/action, so a
"denied but acted" regression fails the corpus.

## Rules

- Expected values are production semantics. A failure is a semantic
  drift to register and decide, not a corpus edit to make it pass.
- New production behavior gets a corpus case in the same change.
- Corpus data is synthetic (ids 1000/2000/3000/4000, chats 7/8/99);
  never paste real messages, ids, or tokens here.
