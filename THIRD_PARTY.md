# Third-party components

Musegram Blood itself is MIT (see `LICENSE`). It links or embeds:

| Component | Use | License |
|---|---|---|
| Blood language/runtime 0.0.30 | compiler + runtime, pinned in `toolchain.lock` | MIT (Blood project) |
| QuickJS 2025-04-26 (`vendor/quickjs`, kitt JS engine) | static lib via `src/core/kittshim.c` | MIT (Fabrice Bellard / Charlie Gordon) |
| OpenSSL libcrypto (system) | MTProto crypto primitives via `src/mtproto/mtshim.c` | Apache License 2.0 |
| zlib (system) | gzip via `src/mtproto/mtshim.c` | zlib License |
| Telegram TL schema (`src/mtproto/schema/*.tl`, layer 238) | codegen input, provenance in `src/mtproto/schema/PROVENANCE.md` | Telegram API schema, public documentation |
| Panel webapp (`src/panel/webapp/`) | carried over from Musegram Rust 1.1.1 unchanged | MIT (same project) |

Notes:

- `vendor/quickjs/include/quickjs.h` is the upstream header, unmodified.
  `vendor/quickjs/lib/libquickjs.a` is built from the pinned tarball by
  `tools/build_quickjs.sh` (sha256 checked); rebuild it on the target
  host for a different architecture.
- OpenSSL/zlib are system libraries, not vendored; the release binary
  dynamically links them, so the target host needs libssl3 + zlib1g
  (Debian package names) present.
- No other third-party code is vendored. Plugin endpoint URLs in the
  logic layer are configuration data, not bundled code.
