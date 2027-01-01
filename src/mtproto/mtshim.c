// mtshim.c - OpenSSL/zlib C shim for MTProto session layer.
// All functions return 0 on success, negative on failure (except mt_now_ns).
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <time.h>
#include <openssl/aes.h>
#include <openssl/bn.h>
#include <openssl/rand.h>
#include <openssl/sha.h>

// AES-256-IGE. iv is 32 bytes: iv[0..16]=C_{-1}, iv[16..32]=P_{-1}.
// Encrypt: C_i = E(P_i xor C_{i-1}) xor P_{i-1}
// Decrypt: P_i = D(C_i xor P_{i-1}) xor C_{i-1}
int mt_aes_ige_encrypt(const uint8_t *in, uint8_t *out, size_t len,
                       const uint8_t *key, const uint8_t *iv) {
    if (!in || !out || !key || !iv || len == 0 || (len % 16) != 0) return -1;
    AES_KEY k;
    if (AES_set_encrypt_key(key, 256, &k) != 0) return -2;
    uint8_t prev_c[16], prev_p[16], block[16], enc[16];
    memcpy(prev_c, iv, 16);
    memcpy(prev_p, iv + 16, 16);
    for (size_t off = 0; off < len; off += 16) {
        for (int i = 0; i < 16; i++) block[i] = in[off + i] ^ prev_c[i];
        AES_encrypt(block, enc, &k);
        for (int i = 0; i < 16; i++) out[off + i] = enc[i] ^ prev_p[i];
        memcpy(prev_p, in + off, 16);
        memcpy(prev_c, out + off, 16);
    }
    return 0;
}

int mt_aes_ige_decrypt(const uint8_t *in, uint8_t *out, size_t len,
                       const uint8_t *key, const uint8_t *iv) {
    if (!in || !out || !key || !iv || len == 0 || (len % 16) != 0) return -1;
    AES_KEY k;
    if (AES_set_decrypt_key(key, 256, &k) != 0) return -2;
    uint8_t prev_c[16], prev_p[16], block[16], dec[16];
    memcpy(prev_c, iv, 16);
    memcpy(prev_p, iv + 16, 16);
    for (size_t off = 0; off < len; off += 16) {
        for (int i = 0; i < 16; i++) block[i] = in[off + i] ^ prev_p[i];
        AES_decrypt(block, dec, &k);
        for (int i = 0; i < 16; i++) out[off + i] = dec[i] ^ prev_c[i];
        memcpy(prev_c, in + off, 16);
        memcpy(prev_p, out + off, 16);
    }
    return 0;
}

static int bn_mod_exp_be(const uint8_t *base, size_t base_len,
                         const uint8_t *exp, size_t exp_len,
                         const uint8_t *mod, size_t mod_len,
                         uint8_t *out, size_t out_len) {
    if (!base || !exp || !mod || !out || out_len == 0) return -1;
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *b = BN_bin2bn(base, (int)base_len, NULL);
    BIGNUM *e = BN_bin2bn(exp, (int)exp_len, NULL);
    BIGNUM *m = BN_bin2bn(mod, (int)mod_len, NULL);
    BIGNUM *r = BN_new();
    int rc = -2;
    if (ctx && b && e && m && r && BN_mod_exp(r, b, e, m, ctx) == 1) {
        int need = BN_num_bytes(r);
        if (need <= (int)out_len) {
            memset(out, 0, out_len);
            BN_bn2bin(r, out + (out_len - (size_t)need));
            rc = 0;
        } else {
            rc = -3;
        }
    }
    BN_free(b); BN_free(e); BN_free(m); BN_free(r); BN_CTX_free(ctx);
    return rc;
}

// Raw RSA public operation, e = 65537. in/out/mod big-endian, out left-padded.
int mt_rsa_raw(const uint8_t *in, size_t in_len,
               const uint8_t *mod, size_t mod_len,
               uint8_t *out, size_t out_len) {
    static const uint8_t e[3] = {0x01, 0x00, 0x01};
    return bn_mod_exp_be(in, in_len, e, 3, mod, mod_len, out, out_len);
}

// DH modular exponentiation, all big-endian, out left-padded to out_len.
int mt_modpow(const uint8_t *base, size_t base_len,
              const uint8_t *exp, size_t exp_len,
              const uint8_t *mod, size_t mod_len,
              uint8_t *out, size_t out_len) {
    return bn_mod_exp_be(base, base_len, exp, exp_len, mod, mod_len, out, out_len);
}

// 1 = probably prime, 0 = composite, negative = error.
int mt_is_prime_be(const uint8_t *n, size_t n_len) {
    BIGNUM *b = BN_bin2bn(n, (int)n_len, NULL);
    if (!b) return -1;
    int r = BN_is_prime_ex(b, 16, NULL, NULL);
    BN_free(b);
    return r;
}

int mt_sha1(const uint8_t *in, size_t len, uint8_t *out) {
    if (!out || (!in && len)) return -1;
    SHA1(in, len, out);
    return 0;
}

int mt_sha256(const uint8_t *in, size_t len, uint8_t *out) {
    if (!out || (!in && len)) return -1;
    SHA256(in, len, out);
    return 0;
}

int mt_rand(uint8_t *out, size_t len) {
    if (!out) return -1;
    return RAND_bytes(out, (int)len) == 1 ? 0 : -2;
}

uint64_t mt_now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

// Pollard rho factorization of a 64-bit semiprime. Writes smaller factor to *p_out.
static uint64_t mul_mod64(uint64_t a, uint64_t b, uint64_t mod) {
    return (uint64_t)(((unsigned __int128)a * b) % mod);
}
static uint64_t gcd64(uint64_t a, uint64_t b) {
    while (b) { uint64_t t = a % b; a = b; b = t; }
    return a;
}
int mt_factor64(uint64_t pq, uint64_t *p_out) {
    if (!p_out || pq < 4) return -1;
    if ((pq & 1ull) == 0) { *p_out = 2; return 0; }
    for (uint64_t c = 1; c < 1000; c++) {
        uint64_t x = 2, y = 2, d = 1;
        uint64_t steps = 0;
        while (d == 1 && steps < 5000000ull) {
            x = (mul_mod64(x, x, pq) + c) % pq;
            y = (mul_mod64(y, y, pq) + c) % pq;
            y = (mul_mod64(y, y, pq) + c) % pq;
            d = gcd64(x > y ? x - y : y - x, pq);
            steps++;
        }
        if (d > 1 && d < pq) {
            uint64_t other = pq / d;
            *p_out = d < other ? d : other;
            return 0;
        }
    }
    return -2;
}

// --- Stage 2 additions ---
#include <stdio.h>
#include <stdlib.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/stat.h>
#include <zlib.h>

// DH safety check bitmask: 1=p prime, 2=(p-1)/2 prime, 4=g condition,
// 8=g_a in (2^1984, p-2^1984), 16=2^2047<p<2^2048. Negative on error.
int mt_dh_check(const uint8_t *p, size_t p_len, int64_t g,
                const uint8_t *ga, size_t ga_len) {
    if (!p || !ga) return -1;
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *bp = BN_bin2bn(p, (int)p_len, NULL);
    BIGNUM *bga = BN_bin2bn(ga, (int)ga_len, NULL);
    BIGNUM *half = BN_new(), *tmp = BN_new(), *bound = BN_new();
    int mask = 0;
    if (!ctx || !bp || !bga || !half || !tmp || !bound) { mask = -2; goto done; }
    if (BN_is_prime_ex(bp, 16, ctx, NULL) == 1) mask |= 1;
    if (BN_sub_word(BN_copy(half, bp), 1) && BN_rshift1(half, half) &&
        BN_is_prime_ex(half, 16, ctx, NULL) == 1) mask |= 2;
    {
        BN_ULONG m8 = BN_mod_word(bp, 8), m3 = BN_mod_word(bp, 3);
        BN_ULONG m5 = BN_mod_word(bp, 5), m24 = BN_mod_word(bp, 24);
        BN_ULONG m7 = BN_mod_word(bp, 7);
        int ok = 0;
        if (g == 2) ok = (m8 == 7);
        else if (g == 3) ok = (m3 == 2);
        else if (g == 4) ok = 1;
        else if (g == 5) ok = (m5 == 1 || m5 == 4);
        else if (g == 6) ok = (m24 == 19 || m24 == 23);
        else if (g == 7) ok = (m7 == 3 || m7 == 5 || m7 == 6);
        if (ok) mask |= 4;
    }
    if (BN_set_bit(bound, 1984) && BN_cmp(bga, bound) > 0 &&
        BN_sub(tmp, bp, bound) && BN_cmp(bga, tmp) < 0) mask |= 8;
    if (BN_num_bits(bp) == 2048) mask |= 16;
done:
    BN_free(bp); BN_free(bga); BN_free(half); BN_free(tmp); BN_free(bound);
    BN_CTX_free(ctx);
    return mask;
}

// gzip inflate. out_cap is capacity; *out_len set to actual length.
int mt_gunzip(const uint8_t *in, size_t in_len, uint8_t *out, size_t out_cap,
              uint64_t *out_len) {
    if (!in || !out || !out_len) return -1;
    z_stream zs;
    memset(&zs, 0, sizeof(zs));
    zs.next_in = (Bytef *)in;
    zs.avail_in = (uInt)in_len;
    zs.next_out = out;
    zs.avail_out = (uInt)out_cap;
    if (inflateInit2(&zs, 16 + MAX_WBITS) != Z_OK) return -2;
    int rc = inflate(&zs, Z_FINISH);
    *out_len = zs.total_out;
    inflateEnd(&zs);
    return rc == Z_STREAM_END ? 0 : -3;
}

// Write file with mode 0600 (truncate/create). Path is not NUL-terminated.
int mt_write_file600(const uint8_t *path, size_t path_len,
                     const uint8_t *data, size_t data_len) {
    if (!path || path_len == 0 || path_len > 1000 || (!data && data_len)) return -1;
    char buf[1001];
    memcpy(buf, path, path_len);
    buf[path_len] = 0;
    int fd = open(buf, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) return -2;
    fchmod(fd, 0600);
    size_t off = 0;
    while (off < data_len) {
        ssize_t w = write(fd, data + off, data_len - off);
        if (w <= 0) { close(fd); return -3; }
        off += (size_t)w;
    }
    return close(fd) == 0 ? 0 : -4;
}

// --- Login batch: SRP-6a primitives ---
#include <openssl/evp.h>

int mt_sha512(const uint8_t *in, size_t len, uint8_t *out) {
    if (!out || (!in && len)) return -1;
    SHA512(in, len, out);
    return 0;
}

// PBKDF2-HMAC-SHA512. out_len is the derived-key length (64 for SRP).
int mt_pbkdf2_hmac_sha512(const uint8_t *pass, size_t pass_len,
                          const uint8_t *salt, size_t salt_len,
                          int64_t iterations, uint8_t *out, size_t out_len) {
    if (!pass || !salt || !out || iterations <= 0 || iterations > 10000000 ||
        out_len == 0 || out_len > 1024) return -1;
    return PKCS5_PBKDF2_HMAC((const char *)pass, (int)pass_len, salt,
                             (int)salt_len, (int)iterations, EVP_sha512(),
                             (int)out_len, out) == 1 ? 0 : -2;
}

static int bn_write_padded(BIGNUM *r, uint8_t *out, size_t out_len) {
    int need = BN_num_bytes(r);
    if (need < 0 || need > (int)out_len) return -3;
    memset(out, 0, out_len);
    if (need > 0) BN_bn2bin(r, out + (out_len - (size_t)need));
    return 0;
}

// (a * b) mod mod, all big-endian, out left-padded to out_len.
int mt_bn_modmul(const uint8_t *a, size_t a_len, const uint8_t *b, size_t b_len,
                 const uint8_t *mod, size_t mod_len,
                 uint8_t *out, size_t out_len) {
    if (!a || !b || !mod || !out || out_len == 0) return -1;
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *ba = BN_bin2bn(a, (int)a_len, NULL);
    BIGNUM *bb = BN_bin2bn(b, (int)b_len, NULL);
    BIGNUM *bm = BN_bin2bn(mod, (int)mod_len, NULL);
    BIGNUM *r = BN_new();
    int rc = -2;
    if (ctx && ba && bb && bm && r && BN_mod_mul(r, ba, bb, bm, ctx) == 1)
        rc = bn_write_padded(r, out, out_len);
    BN_free(ba); BN_free(bb); BN_free(bm); BN_free(r); BN_CTX_free(ctx);
    return rc;
}

// (a - b) mod mod (positive result), big-endian, out left-padded.
int mt_bn_modsub(const uint8_t *a, size_t a_len, const uint8_t *b, size_t b_len,
                 const uint8_t *mod, size_t mod_len,
                 uint8_t *out, size_t out_len) {
    if (!a || !b || !mod || !out || out_len == 0) return -1;
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *ba = BN_bin2bn(a, (int)a_len, NULL);
    BIGNUM *bb = BN_bin2bn(b, (int)b_len, NULL);
    BIGNUM *bm = BN_bin2bn(mod, (int)mod_len, NULL);
    BIGNUM *r = BN_new();
    int rc = -2;
    if (ctx && ba && bb && bm && r && BN_mod_sub(r, ba, bb, bm, ctx) == 1)
        rc = bn_write_padded(r, out, out_len);
    BN_free(ba); BN_free(bb); BN_free(bm); BN_free(r); BN_CTX_free(ctx);
    return rc;
}

// a * b + c (no modulus; SRP exponent a + u*x), big-endian padded out.
int mt_bn_mul_add(const uint8_t *a, size_t a_len, const uint8_t *b, size_t b_len,
                  const uint8_t *c, size_t c_len,
                  uint8_t *out, size_t out_len) {
    if (!a || !b || !c || !out || out_len == 0) return -1;
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *ba = BN_bin2bn(a, (int)a_len, NULL);
    BIGNUM *bb = BN_bin2bn(b, (int)b_len, NULL);
    BIGNUM *bc = BN_bin2bn(c, (int)c_len, NULL);
    BIGNUM *r = BN_new();
    int rc = -2;
    if (ctx && ba && bb && bc && r && BN_mul(r, ba, bb, ctx) == 1 &&
        BN_add(r, r, bc) == 1)
        rc = bn_write_padded(r, out, out_len);
    BN_free(ba); BN_free(bb); BN_free(bc); BN_free(r); BN_CTX_free(ctx);
    return rc;
}

// --- Media / multi-DC batch: AES-CTR, MD5, incremental SHA-256, files ---
#include <openssl/md5.h>

// AES-256-CTR one-shot starting at counter block iv (16 bytes),
// counter incremented as a 128-bit big-endian integer (NIST
// SP 800-38A CTR; OpenSSL 3 dropped AES_ctr128_encrypt, so the
// counter loop is explicit over AES_encrypt). byte_offset discards that many
// keystream bytes first, so a stream caller can keep only a byte
// position: ctr_crypt_at(key, iv, pos, chunk) continues the stream.
// CDN chunks pass the per-offset modified IV with byte_offset 0.
int mt_aes_ctr_crypt_at(const uint8_t *in, uint8_t *out, size_t len,
                        const uint8_t *key, const uint8_t *iv,
                        uint64_t byte_offset) {
    if (!key || !iv || (!in && len) || (!out && len)) return -1;
    AES_KEY k;
    if (AES_set_encrypt_key(key, 256, &k) != 0) return -2;
    uint8_t counter[16];
    memcpy(counter, iv, 16);
    uint64_t blocks = byte_offset / 16;
    for (int i = 15; i >= 0 && blocks; i--) {
        uint64_t v = (uint64_t)counter[i] + (blocks & 0xff);
        counter[i] = (uint8_t)v;
        blocks = (blocks >> 8) + (v >> 8);
    }
    size_t skip = (size_t)(byte_offset % 16);
    size_t pos = 0;
    while (pos < len) {
        uint8_t stream[16];
        AES_encrypt(counter, stream, &k);
        for (int i = 15; i >= 0; i--) {
            if (++counter[i] != 0) break;
        }
        size_t take = 16 - skip;
        if (take > len - pos) take = len - pos;
        for (size_t i = 0; i < take; i++)
            out[pos + i] = in[pos + i] ^ stream[skip + i];
        pos += take;
        skip = 0;
    }
    return 0;
}

// Incremental MD5 / SHA-256 with caller-owned 128-byte state buffers
// (upload MD5 for small files, CDN FileHash range verification while
// streaming to disk). State must be mt_*_init-ed before update/final.
int mt_md5_init(uint8_t *state, size_t state_len) {
    if (!state || state_len < sizeof(MD5_CTX)) return -1;
    return MD5_Init((MD5_CTX *)state) == 1 ? 0 : -2;
}
int mt_md5_update(uint8_t *state, size_t state_len,
                  const uint8_t *in, size_t len) {
    if (!state || state_len < sizeof(MD5_CTX) || (!in && len)) return -1;
    return MD5_Update((MD5_CTX *)state, in, len) == 1 ? 0 : -2;
}
int mt_md5_final(uint8_t *state, size_t state_len, uint8_t *out) {
    if (!state || state_len < sizeof(MD5_CTX) || !out) return -1;
    return MD5_Final(out, (MD5_CTX *)state) == 1 ? 0 : -2;
}
int mt_md5(const uint8_t *in, size_t len, uint8_t *out) {
    if (!out || (!in && len)) return -1;
    MD5(in, len, out);
    return 0;
}
int mt_sha256_init(uint8_t *state, size_t state_len) {
    if (!state || state_len < sizeof(SHA256_CTX)) return -1;
    return SHA256_Init((SHA256_CTX *)state) == 1 ? 0 : -2;
}
int mt_sha256_update(uint8_t *state, size_t state_len,
                     const uint8_t *in, size_t len) {
    if (!state || state_len < sizeof(SHA256_CTX) || (!in && len)) return -1;
    return SHA256_Update((SHA256_CTX *)state, in, len) == 1 ? 0 : -2;
}
int mt_sha256_final(uint8_t *state, size_t state_len, uint8_t *out) {
    if (!state || state_len < sizeof(SHA256_CTX) || !out) return -1;
    return SHA256_Final(out, (SHA256_CTX *)state) == 1 ? 0 : -2;
}

// Download-to-file sink primitives (path not NUL-terminated).
static int path_copy(const uint8_t *path, size_t path_len, char *buf) {
    if (!path || path_len == 0 || path_len > 1000) return -1;
    memcpy(buf, path, path_len);
    buf[path_len] = 0;
    return 0;
}
// Truncate (or extend with zeros) to exactly size bytes; creates the
// file 0644 when missing. Used to align a partial .part file down to
// the last verified chunk boundary before resuming.
int mt_truncate_file(const uint8_t *path, size_t path_len, uint64_t size) {
    char buf[1001];
    if (path_copy(path, path_len, buf) != 0) return -1;
    int fd = open(buf, O_WRONLY | O_CREAT, 0644);
    if (fd < 0) return -2;
    int rc = ftruncate(fd, (off_t)size) == 0 ? 0 : -3;
    if (close(fd) != 0 && rc == 0) rc = -4;
    return rc;
}
// fsync an existing file (durability point before rename on finish).
int mt_fsync_file(const uint8_t *path, size_t path_len) {
    char buf[1001];
    if (path_copy(path, path_len, buf) != 0) return -1;
    int fd = open(buf, O_RDWR);
    if (fd < 0) return -2;
    int rc = fsync(fd) == 0 ? 0 : -3;
    if (close(fd) != 0 && rc == 0) rc = -4;
    return rc;
}
