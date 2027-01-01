# Schema provenance

`api.tl` / `mtproto.tl`: Telegram API TL schema, layer 238.
Data source only — no code was copied from the source repository;
the parser/generator (`../tools/tl_codegen.py`) and all Blood code
are original to Musegram.

- Snapshot taken from BlindMaster24/bloodmt `schema/` at commit
  `26e4c7ebab5def38208f1a50b8bf74142c0efd2a` (2026-12-30), which
  pins the schema as: tdesktop (`telegramdesktop/tdesktop`) commit
  `0828b3c121778001ff9402e18473d1d5f9d8d20d` (layer 237 scheme,
  `Telegram/SourceFiles/mtproto/scheme/{api,mtproto}.tl`) plus the
  layer 238 delta from TDLib commit
  `48b4c4b1aaa24244f6a1795a39c9d33c2e73b06b`
  (`updateChannelTooLong` gains `last_message:flags.2?Message`;
  `walletStakingInfo` gains `daily_profit`/`monthly_profit`/
  `earned_total`). tdesktop-only SIM-bind constructors retained.
- Cross-checked against the official schema page
  (core.telegram.org/schema, layer 238): `user#b1b8cc83`,
  `config#cc1a241e`, `help.getNearestDc#1fb33026`,
  `updates.getDifference#19c2f763` match.

Regenerate after updating the schema files:

```sh
cd src/mtproto && python3 tools/tl_codegen.py
python3 tools/tl_codegen.py --check   # CI-style staleness check
```
