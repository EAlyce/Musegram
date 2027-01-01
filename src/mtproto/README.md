# mtproto — MTProto session + TL/RPC/updates layers (Blood 0.0.30, stage 2)

Auth-key generation completion + MTProto 2.0 encrypted session + minimal
TL RPC, written from the official protocol docs
(core.telegram.org/mtproto/auth_key, /mtproto/2-0,
/mtproto/service_messages_about_messages). No account login, no reused
session: each run generates a fresh auth key against production DC2
(149.154.167.51:443, intermediate transport).

## Layout

- `main.blood` — handshake (req_pq_multi → set_client_DH_params →
  dh_gen_ok/retry/fail), DH safety validation, MTProto 2.0 envelope
  (msg_key/AES key+iv derivation, session_id, msg_id + time offset,
  seq_no), inbound dispatch (msg_container, gzip_packed, rpc_result,
  rpc_error, pong, new_session_created, bad_msg_notification,
  bad_server_salt, future_salts, msgs_ack), TL builders
  (invokeWithLayer 238 + initConnection + help.getConfig, ping,
  get_future_salts), session persistence encode/verify, offline vectors.
- `mtshim.c` — OpenSSL/zlib shim: AES-256-IGE, raw RSA, DH modpow,
  primality, DH safety check (p and (p-1)/2 prime, g quadratic-residue
  condition, g_a/g_b in (2^1984, p-2^1984), 2048-bit p), SHA1/256/512,
  PBKDF2-HMAC-SHA512, BN modmul/modsub/mul-add (SRP), RAND_bytes,
  Pollard-rho factor64, gzip inflate, 0600 file write, AES-256-CTR
  at byte offset (explicit counter loop; OpenSSL 3 dropped
  AES_ctr128_encrypt), incremental MD5/SHA-256, truncate/fsync.
- `package.blood` — FFI symbols, `c_sources: ["mtshim.c"]`,
  `libs: ["crypto", "z"]`.
- `schema/api.tl` + `schema/mtproto.tl` — Telegram API layer 238 TL
  schema (data source only; provenance in `schema/PROVENANCE.md`:
  bloodmt snapshot = tdesktop layer 237 + TDLib layer 238 delta,
  cross-checked against core.telegram.org/schema).
- `tools/tl_codegen.py` — TL parser + Blood generator. Roots are the
  41 raw RPCs Rust Musegram invokes (`functions::<ns>::<Name>` call
  surface: messages/channels/account/contacts/users/upload/stickers/
  updates/folders) plus `updates.getDifference`, `help.getConfig`,
  `help.getNearestDc` and the login roots `auth.sendCode`,
  `auth.signIn`, `auth.signUp`, `auth.checkPassword`,
  `auth.resendCode`, `auth.cancelCode`, `account.getPassword`;
  transitive closure over request fields and return types = 1142
  constructors / 271 boxed types / 62 functions (media/multi-DC
  roots added 2027-01-01: upload.saveFilePart/saveBigFilePart/
  getCdnFile/reuploadCdnFile/getCdnFileHashes/getFileHashes,
  auth.exportAuthorization/importAuthorization/bindTempAuthKey,
  help.getCdnConfig; extra bare ctors bind_auth_key_inner,
  p_q_inner_data_temp_dc, msgs_state_req/info, msgs_all_info,
  msg_resend_req, ping_delay_disconnect). Handles
  flags/flags2 conditional fields (shared-bit groups fill missing
  siblings with defaults), `true` fields, Vector/bare vector,
  bare/boxed constructors, int/long/double/string/bytes/int128/
  int256/Bool, SCC-based `Box<>` indirection for recursive types.
  `--check` fails when `tl_gen.blood` is stale.
- `tl_gen.blood` — generated type-safe structs/enums + encode/decode
  (~47.5k lines; do not edit). Per constructor `Tl<Name>` struct,
  per boxed type `Tl<Type>Enum`, per RPC `TlFn<Ns><Method>` +
  `tl_dec_<method>_result`, `tl_ctor_name`, `tl_update_seq`.
- `tl.blood` — TL runtime: `TlReader`, primitive/string/bytes/Bool
  codecs, `TlBad` failure.
- `rpc.blood` — request registry (msg_id -> tag/name/deadline,
  complete/expire; callbacks are tags because Blood stored closures
  cannot capture), `rpc_error` body parse + classification
  (FLOOD_WAIT/FLOOD_PREMIUM_WAIT/SLOWMODE_WAIT seconds,
  PHONE/NETWORK/USER/FILE/STATS_MIGRATE dc, MIGRATE_CHAT_ID,
  401/403/404/400/406/420/5xx kinds).
- `updates.blood` — pts/qts/seq/date state machine: verdicts
  (apply/duplicate/gap/unordered), reorder buffer with dedup and
  overflow-to-reset, getDifference fold (slice -> call again,
  tooLong -> getState reset, empty), getState/getDifference
  request builders. Pure logic, simulated sequences in tests.
- `tl_tests.blood` — 11 tests: flags/flags2/vector/nesting/Box
  roundtrips, unknown-ctor/truncation rejection, rpc_error
  classification, registry lifecycle/timeout, updates
  verdicts/reorder/difference.
- `login.blood` — login flow logic: sendCode/signIn/signUp/
  checkPassword/getPassword builders + result parsers, phone
  normalization, rpc_error -> login error mapping (PHONE_MIGRATE
  with target DC, PHONE_CODE_INVALID/EXPIRED/EMPTY,
  SESSION_PASSWORD_NEEDED, PASSWORD_HASH_INVALID, SRP_ID_INVALID,
  PHONE_NUMBER_UNOCCUPIED/OCCUPIED/INVALID/BANNED/FLOOD,
  API_ID_INVALID, FLOOD_WAIT seconds, AUTH_RESTART), a login state
  machine (migrate drops the code hash and asks for reconnect +
  resend on the new DC), and SRP-6a 2FA per core.telegram.org/api/srp
  (PH1/PH2, PBKDF2-HMAC-SHA512 100000 iter dklen 64, modpow,
  p/g/B validation via the DH safety mask, A range check, M1).
  Secret `a` is injectable for deterministic tests;
  `srp_compute_random` is the production entry.
- `session.blood` — MBSESS01 record codec (encode/decode/verify,
  auth_key_id recomputed) + known DC addresses; `main.blood`
  delegates to it.
- `tools/session_convert.py` — grammers SqliteSession (0.12 schema,
  `PRAGMA user_version=1`: dc_home/dc_option/peer_info/update_state/
  channel_state) <-> MBSESS01 converter with switch-plugin-style
  introspection fallback for older schemas, `inspect` (no secrets),
  and a synthetic `selftest`. Lossy by design: MBSESS01 carries the
  home DC + auth_key + address only; peer/update/channel state and
  other DCs' keys rebuild after login, and grammers stores no
  server_salt/time_offset (written as 0, refreshed on connect).
  Outputs are 0600 tmp+rename and refuse overwrite without --force.
- `updates_engine.blood` — long-poll read-loop skeleton as pure
  logic: engine emits getState/getDifference requests for the RPC
  registry, folds rpc_result bodies, consumes bare Updates
  containers (server push), dispatches ordered `UpdateEvent`
  records to the plugin on_message placeholder, tracks channel pts
  separately, and flags getChannelDifference / getState resets.
- `media.blood` — upload planner (512KB parts, >10MB big-file
  threshold, 4000/8000 part caps, random file_id, streaming MD5
  for inputFile, parallel part claim/ack state), download planner
  (4096 alignment / 1MB fragment rules, limit selection, short-read
  EOF, CDN redirect fold), CDN state (AES-CTR decrypt with
  offset/16 IV rewrite, FileHash coverage + SHA-256 verification
  before bytes are released, reupload-needed, hash fetch), media
  error classification, and the collectbot/shift download-to-file
  interface: DownloadJob (tag/dc/encoded location/total/dest +
  .part path/chunk limit), DownloadProgress, resume decision
  (fresh/resume-at-chunk-boundary with torn-tail truncation/
  restart/verify-and-finish/already-complete) and the .part sink
  (prepare/append/fsync+rename finish). 4GB files stream in
  512KB chunks, never whole-file in memory.
- `multidc.blood` — IPv4/IPv6 parse+format (incl. :: compression
  and embedded v4), dc_option -> endpoint + selection (media/CDN/
  IPv6/static scoring), DC connection pool state machine,
  export/importAuthorization builders + parsers, help.getCdnConfig
  key lookup, temp-key plan + p_q_inner_data_temp_dc encoding +
  bindTempAuthKey construction (MTProto v1 envelope under the perm
  key, embedded msg_id must equal the envelope msg_id) with a
  server-side decrypt verifier, obfuscated2 header/stream
  (init validation, protocol/dc tail, MTProxy secret SHA-256 key
  derivation, CTR stream positions), padded-intermediate framing
  (quick-ack + transport-error parse), endpoint -> SocketAddr
  (v4/v6).
- `transport.blood` — timeout policy (connect via
  Net.connect Option<Timespec>, read wait via Poll.wait deadline,
  frame/idle verdicts), ping_delay_disconnect keepalive state,
  exponential reconnect backoff with flood floor, transport error
  classification (-404 regenerate auth key / -429 backoff /
  -444 fix dc / -403 fatal), msgs_state_req/info + msg_resend_req
  builders, status-byte verdicts and resend selection (info is
  parsed manually: raw bytes >= 128 break the generated UTF-8
  string decoder).
- `media_tests.blood` — 20 tests: NIST CTR vector + offset
  continuation, MD5/SHA-256 streaming, upload planner boundaries
  + simulated part transport with reassembly/MD5, big-file
  inputFileBig, download planner/state, CDN decrypt vector
  (openssl-computed) + hash verify/missing/mismatch/reupload,
  resume table + real .part sink, IP parse/format, endpoint
  selection + pool flow, export/import, PFS bind roundtrip +
  tamper rejection, obfuscated2 header/stream, padded framing,
  keepalive/backoff, transport errors, msgs_state verdicts.
- `login_tests.blood` — 7 tests: SHA512/PBKDF2 known vectors, SRP
  known vector, SRP rejection cases, login builders/phone, error
  mapping + state machine, MBSESS01 cross-check against the Python
  converter's synthetic record, updates-engine fake-transport
  replay (getState -> push -> duplicate/gap -> getDifference ->
  dispatch -> channel pts -> tooLong).

## api_id handling

`initConnection` uses test api_id `12345` with device/system/app strings
`MusegramBlood` / `Linux` / `0.0.1`, lang `en`, no proxy/params flags.
Production DC accepted it for unauthenticated `help.getConfig`. Code
retries once with api_id `0` only if the first attempt returns rpc_error.
No real app identity or account session is used.

## Session persistence format v1 (344 bytes, mode 0600)

Fixed-size little-endian record, designed so a later batch can convert
to/from a grammers session (auth_key + dc + salt + time offset are the
portable core; grammers-specific fields are added at conversion time):

| offset | field |
|---|---|
| 0 | magic `MBSESS01` (8B) |
| 8 | version u32 = 1 |
| 12 | dc i32 |
| 16 | dc ip (4B) |
| 20 | port u32 |
| 24 | time_offset i64 (server − local, seconds) |
| 32 | server_salt u64 |
| 40 | auth_key_id u64 (last 8B of SHA1(auth_key), LE) |
| 48 | created_unix u64 |
| 56 | auth_key (256B) |
| 312 | SHA256(all preceding bytes) (32B) |

`session_id`, `seq_no`, `msg_id` state are per-connection and
intentionally not persisted. Load path verifies magic, version,
checksum, and that `auth_key_id` matches SHA1(auth_key). The file
contains a live auth key: keep 0600, never commit or upload it.

## Build / run (VPS)

```
cd /root/blood-test/musegram-blood/src/mtproto
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood check
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood test
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood build -o /root/blood-test/mtproto-session-bin
timeout 90 /root/blood-test/mtproto-session-bin
```

One invocation runs the full flow twice (two fresh auth keys):
generate auth key → encrypted ping/pong → invokeWithLayer(238) +
initConnection + help.getConfig → help.getNearestDc (generated codec
+ registry) → updates.getState unauthenticated (expect rpc_error
401 AUTH_KEY_UNREGISTERED, classified) → get_future_salts →
container-wrapped ping → session save + reload verify
(`session-run{1,2}.bin`, delete after inspection).

## Result (2027-01-01, DC2, two consecutive runs in one invocation)

Stage 2 TL/RPC/updates addition, same day: `blood check` ok,
`blood test` 13/13 (11 new + 2 session-layer). Live, both runs:
help.getNearestDc via generated encode/decode + registry ->
nearestDc country=NL this_dc=2 nearest_dc=4, registry pending=0;
updates.getState unauthenticated -> rpc_error 401
AUTH_KEY_UNREGISTERED classified `unauthorized`, registry
completed=2. Full flow ~3.4-3.6 s per run.

- Offline vectors all pass: AES-256-IGE known vector, SHA256, gunzip,
  envelope encrypt/decrypt roundtrip (x=8) + tamper rejection,
  container+gzip dispatch, session format roundtrip + corruption
  rejection, DH check on small safe prime.
- Handshake: dh_prime c71caeb9… (official prime), g=3, dh_check mask
  31/31 (p prime, (p-1)/2 prime, g condition, g_a range, 2048-bit) in
  ~1.17 s; dh_gen_ok first attempt both runs, new_nonce_hash1 verified,
  initial salt = new_nonce[0..8] XOR server_nonce[0..8].
- Encrypted ping: server replied container[new_session_created, pong],
  salt/session/msg_id parity all matched; msgs_ack sent for the
  content-related new_session_created.
- help.getConfig (api_id 12345, unauthenticated): rpc_result →
  gzip_packed 376B → config#cc1a241e 960B, this_dc=2, 19/19 dc_options
  parsed (first 149.154.175.52:443), dc_txt_domain_name apv3.stel.com,
  chat_size_max=200.
- get_future_salts: 4 salts, first is current salt, validity windows
  parsed (bare vector of bare future_salt, 16B each).
- Container-wrapped ping answered; session files 344B mode 0600,
  reload verify ok. Total ~3.3 s per run (DH primality ~1.17 s,
  cacheable for the known official prime).

Login batch (2027-01-01, same day): `blood check` ok, `blood test`
20/20 (13 previous + 7 login). SRP known vector computed with an
independent Python implementation of the official algorithm
(password `correct horse battery staple`, salt1=0x10..0x2f,
salt2=0x40..0x5f, g=3, official dh_prime, fixed client secret a and
server b; server-side s_b == client s_a verified in Python):
x=14da56af..., A=3fa9a525..., M1=ec684ac2a96593f383201f6b2c4b987e
341a2d054046fee0e3d400ef48884de9; Blood reproduces x/A/M1 exactly,
wrong password changes M1 only, bad B / composite p / bad g rejected.
Session converter selftest: synthetic grammers file (home DC4, fake
key, peer/update/channel rows) -> MBSESS01 (344B, 0600) -> grammers
(user_version=1, five tables, 0600), auth_key byte-identical,
auth_key_id=97253f76386c29db; Blood decodes the Python record and
re-encodes it byte-identically. Live run (fresh auth keys, no
login): one auth.sendCode probe with invalid number +10000000000 and
test api_id 12345 returned 400 API_ID_INVALID, classified
`api_id_invalid` through the registry (api_id is checked before the
phone number, so PHONE_NUMBER_INVALID classification is offline-only
so far); no SMS sent, probe runs once (run 1 only).

## Notes / gotchas found

- `config` constructor at layer 238 is `config#cc1a241e`, not the older
  `#330b4067`; head layout (flags/date/expires/test_mode/this_dc/
  dc_options/dc_txt_domain_name/…) unchanged for the parsed prefix.
- `future_salts.salts` is a bare `vector<future_salt>`: count with no
  vector constructor, elements are bare 16-byte records.
- `time_offset` from `server_time` truncates to whole seconds (−1..0 s
  observed); server accepted msg_ids in both runs. Refine from server
  msg_id fractions if bad_msg 16/17 ever appears (handler already
  re-syncs offset from the envelope msg_id and caller resends).
- bad_server_salt / bad_msg_notification handlers update salt/offset
  and the ping/getConfig flows resend once; neither fired in live runs
  (only offline dispatch paths exercised for bad_msg).

Media/multi-DC batch (2027-01-01, same day): `blood check` ok,
`blood test` 40/40 (20 previous + 20 media/multi-DC/transport),
`blood build mtproto.main` ok. All offline: simulated part
transport, NIST SP 800-38A CTR vector, openssl-computed CDN
offset vector, bind decrypt-verify roundtrip. Real media
upload/download, CDN redirect, export/import and bind against a
live DC are NOT tested (need a logged-in account; none used).

## Remaining protocol work (later batches)

- Login: wire the flow to a real account session (needs Ar's
  api_id/api_hash + phone/code/password input surface), PHONE_MIGRATE
  reconnect with auth.exportAuthorization/importAuthorization,
  email-code and fragment/firebase sent-code types, QR login
  (auth.exportLoginToken), password recovery/reset, set-new-password
  (srp_verifier exists; account.updatePasswordSettings not in roots).
- Updates: wire the engine to a logged-in session read loop
  (getChannelDifference root + channel gap fill, ack policy,
  ping_delay_disconnect keepalive, reconnect/resume, persisted
  state), plugin on_message dispatch beyond the event placeholder.
- Multi-DC wiring: dc_options-driven connect using the pool,
  temp-key DH handshake (create_auth_key is still perm/DC only;
  p_q_inner_data_temp_dc + bind are built), CDN RSA public-key
  PEM parsing for CDN auth keys, session send path must accept a
  preset msg_id + temp session for bindTempAuthKey.
- Media wiring: file_reference refresh on FILE_REFERENCE_EXPIRED,
  upload/download drivers over the session read loop.
- RPC layer: async futures over the registry (needs the session
  read loop), flood-wait retry policy, migrate reconnect,
  container batching policy, salt rotation timer from
  future_salts.
- Hardening: dh_prime cache, auth_key zeroization, session file
  encryption at rest.
