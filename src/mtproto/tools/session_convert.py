#!/usr/bin/env python3
"""grammers SqliteSession <-> Blood MBSESS01 session converter.

grammers side: grammers-session 0.12 SqliteSession schema
(PRAGMA user_version = 1):
  dc_home(dc_id INTEGER PRIMARY KEY)
  dc_option(dc_id INTEGER PRIMARY KEY, ipv4 TEXT NOT NULL,
            ipv6 TEXT NOT NULL, auth_key BLOB)   -- "ip:port" / "[ip6]:port"
  peer_info(peer_id INTEGER PRIMARY KEY, hash INTEGER, subtype INTEGER)
  update_state(pts, qts, date, seq)
  channel_state(peer_id INTEGER PRIMARY KEY, pts)
If that schema is not recognized (older grammers), falls back to the
introspection approach used by Musegram's switch plugin: scan every
table for a 256-byte BLOB (the auth_key) with a dc_id/home hint.

Blood side: MBSESS01, 344 bytes (see ../README.md / ../session.blood).

Lossy by design: MBSESS01 carries one DC (the home DC) + auth_key +
address. grammers peer_info / update_state / channel_state and other
DCs' auth keys do not fit; they rebuild after login (getState /
getDifference / peer cache). server_salt/time_offset are not stored
by grammers, so grammers->Blood writes 0 (refreshed from
new_session_created / get_future_salts on connect) and
Blood->grammers drops them. Rollback therefore restores the login,
not the update position.

The session files contain a live auth key: outputs are written 0600
via tmp+rename, existing outputs are refused without --force, and
key material is never printed (only auth_key_id).

Usage:
  session_convert.py to-blood <grammers.session> <out.bin> [--dc N] [--force]
  session_convert.py to-grammers <in.bin> <out.session> [--force]
  session_convert.py inspect <file>          # either format, no secrets
  session_convert.py selftest                # synthetic roundtrip
"""
import argparse
import hashlib
import ipaddress
import os
import sqlite3
import struct
import sys
import tempfile
import time

MAGIC = b"MBSESS01"
RECORD_LEN = 344

# grammers-session 0.12 KNOWN_DC_OPTIONS (ipv4, ipv6), port 443.
KNOWN_DC = {
    1: ("149.154.175.53", "2001:b28:f23d:f001::a"),
    2: ("149.154.167.41", "2001:67c:4e8:f002::a"),
    3: ("149.154.175.100", "2001:b28:f23d:f003::a"),
    4: ("149.154.167.92", "2001:67c:4e8:f004::a"),
    5: ("91.108.56.104", "2001:b28:f23f:f005::a"),
}

GRAMMERS_DDL = [
    "CREATE TABLE dc_home (dc_id INTEGER NOT NULL, PRIMARY KEY(dc_id))",
    "CREATE TABLE dc_option (dc_id INTEGER NOT NULL, ipv4 TEXT NOT NULL,"
    " ipv6 TEXT NOT NULL, auth_key BLOB, PRIMARY KEY (dc_id))",
    "CREATE TABLE peer_info (peer_id INTEGER NOT NULL, hash INTEGER,"
    " subtype INTEGER, PRIMARY KEY (peer_id))",
    "CREATE TABLE update_state (pts INTEGER NOT NULL, qts INTEGER NOT NULL,"
    " date INTEGER NOT NULL, seq INTEGER NOT NULL)",
    "CREATE TABLE channel_state (peer_id INTEGER NOT NULL,"
    " pts INTEGER NOT NULL, PRIMARY KEY (peer_id))",
]


def auth_key_id(key: bytes) -> int:
    return struct.unpack("<Q", hashlib.sha1(key).digest()[12:20])[0]


def encode_record(dc, ip_bytes, port, time_offset, salt, created, key):
    if len(ip_bytes) != 4 or len(key) != 256:
        raise ValueError("ip must be 4 bytes, auth_key 256 bytes")
    body = (
        MAGIC
        + struct.pack("<Ii", 1, dc)
        + ip_bytes
        + struct.pack("<IqQQQ", port, time_offset, salt, auth_key_id(key), created)
        + key
    )
    assert len(body) == RECORD_LEN - 32
    return body + hashlib.sha256(body).digest()


def decode_record(data: bytes) -> dict:
    if len(data) != RECORD_LEN:
        raise ValueError(f"MBSESS01 record must be {RECORD_LEN} bytes, got {len(data)}")
    if data[:8] != MAGIC:
        raise ValueError("bad magic, not an MBSESS01 record")
    version, dc = struct.unpack_from("<Ii", data, 8)
    if version != 1:
        raise ValueError(f"unsupported MBSESS01 version {version}")
    if hashlib.sha256(data[:312]).digest() != data[312:]:
        raise ValueError("MBSESS01 checksum mismatch")
    port, time_offset, salt, key_id, created = struct.unpack_from("<IqQQQ", data, 20)
    key = data[56:312]
    if auth_key_id(key) != key_id:
        raise ValueError("MBSESS01 auth_key_id does not match auth_key")
    return {
        "dc": dc,
        "ip": str(ipaddress.IPv4Address(data[16:20])),
        "port": port,
        "time_offset": time_offset,
        "server_salt": salt,
        "auth_key_id": key_id,
        "created_unix": created,
        "auth_key": key,
    }


def parse_ipv4_addr(text):
    """'149.154.167.41:443' or bare '149.154.167.41' -> (ip, port)."""
    if not text:
        return None
    host, sep, port = text.rpartition(":")
    if not sep or not port.isdigit():
        host, port = text, "443"
    try:
        return str(ipaddress.IPv4Address(host)), int(port)
    except ValueError:
        return None


def read_grammers(path, want_dc=None):
    """Return dict(dc, ip, port, auth_key, home_dc, counts, source)."""
    con = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        tables = {r[0] for r in con.execute(
            "SELECT name FROM sqlite_master WHERE type='table'")}
        if {"dc_home", "dc_option"} <= tables:
            home = con.execute("SELECT dc_id FROM dc_home LIMIT 1").fetchone()
            home_dc = home[0] if home else 2
            rows = con.execute(
                "SELECT dc_id, ipv4, ipv6, auth_key FROM dc_option").fetchall()
            dc = want_dc or home_dc
            pick = next((r for r in rows if r[0] == dc), None)
            if pick is None or not pick[3] or len(pick[3]) != 256:
                have = [r[0] for r in rows if r[3] and len(r[3]) == 256]
                raise ValueError(
                    f"no 256-byte auth_key for dc {dc} (dcs with keys: {have})")
            addr = parse_ipv4_addr(pick[1]) or (KNOWN_DC[dc][0], 443)
            counts = {}
            for t in ("peer_info", "channel_state"):
                if t in tables:
                    counts[t] = con.execute(
                        f"SELECT COUNT(*) FROM {t}").fetchone()[0]
            if "update_state" in tables:
                row = con.execute(
                    "SELECT pts, qts, date, seq FROM update_state LIMIT 1"
                ).fetchone()
                counts["update_state"] = row
            return {
                "dc": dc, "ip": addr[0], "port": addr[1],
                "auth_key": bytes(pick[3]), "home_dc": home_dc,
                "dc_options": len(rows), "counts": counts,
                "source": "grammers-0.12-schema",
            }
        # Fallback: switch-plugin style introspection for old schemas.
        home_dc, found = None, []
        for t in tables:
            cols = [r[1] for r in con.execute(f'PRAGMA table_info("{t}")')]
            try:
                rows = con.execute(f'SELECT * FROM "{t}" LIMIT 64').fetchall()
            except sqlite3.Error:
                continue
            for row in rows:
                d = dict(zip(cols, row))
                for k, v in d.items():
                    if k.lower() in ("home_dc", "home_dc_id") and isinstance(v, int):
                        home_dc = v
                for v in d.values():
                    if isinstance(v, (bytes, bytearray)) and len(v) == 256:
                        dc = next((vv for kk, vv in d.items()
                                   if kk.lower() in ("dc_id", "dc", "id")
                                   and isinstance(vv, int) and 1 <= vv <= 5), None)
                        ip = next((a for vv in d.values() if isinstance(vv, str)
                                   for a in [parse_ipv4_addr(vv)] if a), None)
                        found.append((dc, ip, bytes(v)))
        if not found:
            raise ValueError("no 256-byte auth_key found in any table")
        dc_want = want_dc or home_dc
        pick = next((f for f in found if f[0] == dc_want), found[0])
        dc = pick[0] or dc_want or 2
        addr = pick[1] or (KNOWN_DC[dc][0], 443)
        return {
            "dc": dc, "ip": addr[0], "port": addr[1], "auth_key": pick[2],
            "home_dc": home_dc, "dc_options": len(found), "counts": {},
            "source": "introspection-fallback",
        }
    finally:
        con.close()


def write_grammers(path, rec):
    """Create a fresh grammers 0.12 SqliteSession file from a record."""
    dc = rec["dc"]
    ipv6 = KNOWN_DC.get(dc, (None, "2001:67c:4e8:f002::a"))[1]
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(os.path.abspath(path)),
                               prefix=".session-tmp-")
    os.close(fd)
    try:
        os.chmod(tmp, 0o600)
        con = sqlite3.connect(tmp)
        try:
            for ddl in GRAMMERS_DDL:
                con.execute(ddl)
            con.execute("INSERT INTO dc_home VALUES (?)", (dc,))
            con.execute(
                "INSERT INTO dc_option VALUES (?, ?, ?, ?)",
                (dc, f"{rec['ip']}:{rec['port']}", f"[{ipv6}]:443",
                 rec["auth_key"]))
            con.execute("PRAGMA user_version = 1")
            con.commit()
        finally:
            con.close()
        os.replace(tmp, path)
        os.chmod(path, 0o600)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def write_bytes600(path, data):
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(os.path.abspath(path)),
                               prefix=".session-tmp-")
    try:
        os.write(fd, data)
        os.close(fd)
        fd = None
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
        os.chmod(path, 0o600)
    except BaseException:
        if fd is not None:
            os.close(fd)
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def refuse_existing(path, force):
    if os.path.exists(path) and not force:
        raise SystemExit(f"refusing to overwrite {path} (use --force)")


def cmd_to_blood(args):
    refuse_existing(args.out, args.force)
    g = read_grammers(args.infile, args.dc)
    data = encode_record(
        g["dc"], ipaddress.IPv4Address(g["ip"]).packed, g["port"],
        time_offset=0, salt=0, created=int(time.time()), key=g["auth_key"])
    write_bytes600(args.out, data)
    print(f"grammers({g['source']}) -> MBSESS01 dc={g['dc']} "
          f"{g['ip']}:{g['port']} auth_key_id={auth_key_id(g['auth_key']):016x} "
          f"bytes={len(data)} mode=0600")
    print(f"not carried (rebuild after login): dc_options={g['dc_options']} "
          f"counts={g['counts']}; server_salt/time_offset=0 (grammers "
          f"does not store them)")


def cmd_to_grammers(args):
    refuse_existing(args.out, args.force)
    with open(args.infile, "rb") as f:
        rec = decode_record(f.read())
    write_grammers(args.out, rec)
    print(f"MBSESS01 -> grammers dc={rec['dc']} {rec['ip']}:{rec['port']} "
          f"auth_key_id={rec['auth_key_id']:016x} user_version=1 mode=0600")
    print("peer_info/update_state/channel_state start empty; "
          "server_salt/time_offset dropped (grammers does not store them)")


def cmd_inspect(args):
    with open(args.infile, "rb") as f:
        head = f.read(16)
    if head[:8] == MAGIC:
        with open(args.infile, "rb") as f:
            rec = decode_record(f.read())
        print(f"MBSESS01 dc={rec['dc']} {rec['ip']}:{rec['port']} "
              f"auth_key_id={rec['auth_key_id']:016x} "
              f"time_offset={rec['time_offset']} salt_set={rec['server_salt'] != 0} "
              f"created_unix={rec['created_unix']}")
    elif head[:15] == b"SQLite format 3":
        g = read_grammers(args.infile)
        print(f"grammers({g['source']}) home_dc={g['home_dc']} dc={g['dc']} "
              f"{g['ip']}:{g['port']} "
              f"auth_key_id={auth_key_id(g['auth_key']):016x} "
              f"dc_options={g['dc_options']} counts={g['counts']}")
    else:
        raise SystemExit("unrecognized session format")


def make_synthetic_grammers(path, key):
    con = sqlite3.connect(path)
    for ddl in GRAMMERS_DDL:
        con.execute(ddl)
    con.execute("INSERT INTO dc_home VALUES (4)")
    con.execute("INSERT INTO dc_option VALUES (2, '149.154.167.41:443',"
                " '[2001:67c:4e8:f002::a]:443', NULL)")
    con.execute("INSERT INTO dc_option VALUES (4, '149.154.167.92:443',"
                " '[2001:67c:4e8:f004::a]:443', ?)", (key,))
    con.execute("INSERT INTO peer_info VALUES (424242, -9876543210, 1)")
    con.execute("INSERT INTO update_state VALUES (100, 7, 1700000000, 3)")
    con.execute("INSERT INTO channel_state VALUES (-1001234567890, 55)")
    con.execute("PRAGMA user_version = 1")
    con.commit()
    con.close()
    os.chmod(path, 0o600)


def cmd_selftest(_args):
    # Deterministic fake key (not a real session).
    key = bytes((i * 7 + 3) % 251 for i in range(256))
    with tempfile.TemporaryDirectory() as td:
        src = os.path.join(td, "synthetic.session")
        blood = os.path.join(td, "synthetic.bin")
        back = os.path.join(td, "roundtrip.session")
        make_synthetic_grammers(src, key)
        g = read_grammers(src)
        assert g["dc"] == 4 and g["auth_key"] == key, g
        assert g["counts"]["peer_info"] == 1
        assert g["counts"]["update_state"] == (100, 7, 1700000000, 3)
        data = encode_record(g["dc"], ipaddress.IPv4Address(g["ip"]).packed,
                             g["port"], 0, 0, 1700000000, g["auth_key"])
        write_bytes600(blood, data)
        assert oct(os.stat(blood).st_mode)[-3:] == "600"
        rec = decode_record(open(blood, "rb").read())
        assert rec["dc"] == 4 and rec["ip"] == "149.154.167.92"
        assert rec["auth_key"] == key
        assert rec["auth_key_id"] == auth_key_id(key)
        write_grammers(back, rec)
        assert oct(os.stat(back).st_mode)[-3:] == "600"
        g2 = read_grammers(back)
        assert g2["dc"] == 4 and g2["home_dc"] == 4 and g2["auth_key"] == key
        assert g2["ip"] == "149.154.167.92" and g2["port"] == 443
        con = sqlite3.connect(f"file:{back}?mode=ro", uri=True)
        uv = con.execute("PRAGMA user_version").fetchone()[0]
        tables = {r[0] for r in con.execute(
            "SELECT name FROM sqlite_master WHERE type='table'")}
        con.close()
        assert uv == 1, uv
        assert tables == {"dc_home", "dc_option", "peer_info",
                          "update_state", "channel_state"}, tables
        # Corruption must be rejected, not silently converted.
        bad = bytearray(data)
        bad[100] ^= 0xFF
        try:
            decode_record(bytes(bad))
            raise AssertionError("corrupt record accepted")
        except ValueError:
            pass
        print(f"selftest ok dc=4 auth_key_id={auth_key_id(key):016x} "
              f"record_bytes={len(data)} record_sha256="
              f"{hashlib.sha256(data).hexdigest()[:16]}... "
              f"roundtrip_key_identical=true user_version=1")
        print(f"synthetic_record_hex={data.hex()}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("to-blood")
    p.add_argument("infile"); p.add_argument("out")
    p.add_argument("--dc", type=int); p.add_argument("--force", action="store_true")
    p.set_defaults(fn=cmd_to_blood)
    p = sub.add_parser("to-grammers")
    p.add_argument("infile"); p.add_argument("out")
    p.add_argument("--force", action="store_true")
    p.set_defaults(fn=cmd_to_grammers)
    p = sub.add_parser("inspect")
    p.add_argument("infile")
    p.set_defaults(fn=cmd_inspect)
    p = sub.add_parser("selftest")
    p.set_defaults(fn=cmd_selftest)
    args = ap.parse_args()
    args.fn(args)


if __name__ == "__main__":
    main()
