#!/usr/bin/env python3
"""Musegram Rust -> Blood data migration tool (planning doc section 4, items 1-10).

Offline, read-only source, atomic target: everything is built and verified in a
staging sibling directory, then renamed into place. Any failure leaves the
previous target (or nothing) untouched - never a half-migrated tree.
Rerunning on the same source produces a byte-identical tree (no wall-clock
values are written; the MBSESS01 created_unix comes from the source file
mtime), which is the idempotency proof.

Secrets (session auth_key, panel secret, bot tokens, api_hash, ssh keys) are
copied byte-for-byte into 0600 files and are never printed: reports carry
only file names, sizes, counts, key names and SHA-256 hashes.

Subcommands:
  migrate        Rust root -> Blood root (10 items, per-item reconciliation)
  rollback       Blood root -> Rust-readable root (session back to grammers,
                 config/assets verbatim, plugin dirs re-derived from state)
  backup         Blood root -> standard backup tar.gz (assets data only:
                 no fbi cache, no binaries, no .bak, no session/secret root
                 files beyond assets plugin config)
  restore-backup old standard backup (musegram_backup/{plugins,assets}) ->
                 staging Rust-like root that `migrate` can then consume
  verify         recompute reconciliation for an existing src/dst pair
  selftest       synthetic end-to-end: migrate x2 byte-identical, rollback
                 roundtrip, backup/restore, corrupt source leaves no target

Target layout (Blood root):
  musegram.session.bin   MBSESS01 (0600)
  config.json, .env      verbatim (0600)
  assets/**              plugin/panel data verbatim (jsonl Store compatible),
                         minus exclusions below, plus:
  assets/tpm/state.jsonl canonical three-state record derived from
                         plugins/ + plugins-disabled/ + plugins-available/
                         merged with any existing state record
  assets/workbench/queue.jsonl
                         array snapshot of non-terminal tasks (Blood/Rust
                         panel shape); legacy object queue archived verbatim
                         to queue-legacy-archive.jsonl for rollback fidelity
  assets/fbi/cache/      empty dir; cache itself is NOT migrated (cold start)
  migration-manifest.json  deterministic reconciliation manifest

Exclusions (reported, never silent): fbi cache (cold-start decision),
cloudflared/speedtest binaries (re-downloadable), *.bak* files, asset dirs
of deleted plugins (58 + quote). Residual dirs with no catalog plugin
(logger/prometheus/music_hub/speedlink/...) are copied and flagged, not
dropped, so rollback stays lossless; no panel entry is generated for them
because the Blood catalog is fixed at 86.
"""
import argparse
import collections
import hashlib
import ipaddress
import json
import os
import shutil
import sqlite3
import sys
import tarfile
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                "..", "src", "mtproto", "tools"))
import session_convert as sc  # noqa: E402

BUILTIN = ["help", "panel", "tpm", "prefix", "alias", "reload", "update",
           "bf", "debug", "exec", "kitt", "leech", "loglevel", "memory",
           "ping", "re", "sendlog", "sudo", "sure", "switch", "theme",
           "watchdog", "collectbot", "dig", "keep_online"]
CORE = {"help", "panel", "tpm", "prefix", "alias", "reload", "update"}
OFFICIAL = ["aban", "acron", "admin_board", "aff", "annualreport",
            "atadmins", "atall", "audio_to_voice", "autodel", "autodelcmd",
            "autorepeat", "bin", "checkin", "clean", "clean_member",
            "clear_sticker", "convert", "copy_sticker_set", "da", "dc",
            "diss", "dme", "eat", "eatgif", "encode", "fbi", "getstickers",
            "gif", "git", "goodnight", "google", "gt", "his", "ids",
            "keyword", "listusernames", "lottery", "manage_admin",
            "mode", "music", "music_bot", "name", "openlist", "oxost",
            # (image_monitor has an assets dir but is not in the 86 catalog)
            "parsehub", "pic_to_sticker", "pmcaptcha", "qr", "rate",
            "sendat", "shift", "soutu", "speedtest", "ssh", "sticker",
            "sticker_to_pic", "sub", "sunremove", "trace", "warp", "weather"]
# NOTE: OFFICIAL above must equal the 61 official names in
# src/panel/catalog.blood minus BUILTIN; selftest cross-checks the count.
DELETED = {"ai", "aitc", "uai", "sum", "codex_image", "banana", "deepwiki",
           "checkapi", "bgp", "biko", "bizhi", "botmzt", "bs", "calc",
           "cosplay", "crazy4", "cy", "dbdj", "duckduckgo", "epic",
           "fadian", "bulk_delete", "im", "hitokoto", "httpcat", "ip",
           "isalive", "javdb", "jupai", "kkp", "komari", "lu_bs", "moyu",
           "news", "nezha", "nodeseek", "ntp", "pangu", "portball",
           "premium", "restore_pin", "rev", "save", "say", "search",
           "service", "subinfo", "t", "teletype", "tmp_admin", "tts",
           "whois", "xmsl", "yinglish", "yt-dlp", "yvlu", "zhijiao", "zpr",
           "quote"}
INFRA_DIRS = {"builtin", "panel", "tpm", "workbench", "collectbot",
              "health", "status", "theme"}
SECRET_FILES = {"config.json", ".env", "musegram.session.bin",
                "assets/panel/config.jsonl", "assets/panel/openlist.jsonl",
                "assets/panel/bot_state.jsonl", "assets/git/config.jsonl",
                "assets/checkin/checkin_config.json",
                "assets/speedlink/secret.key",
                "assets/workbench/queue-legacy-archive.jsonl",
                "assets/convert/gemini_config.db",
                "assets/speedlink/servers.db"}
TERMINAL = {"completed", "done", "cancelled", "canceled", "failed"}


class MigrationError(Exception):
    pass


def sha256_bytes(b):
    return hashlib.sha256(b).hexdigest()


def canon_hash(v):
    return sha256_bytes(json.dumps(v, sort_keys=True, separators=(",", ":"),
                                   ensure_ascii=False).encode())


def read_bytes(p):
    with open(p, "rb") as f:
        return f.read()


def write_file(root, rel, data, mode=0o644):
    p = os.path.join(root, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(data)
    os.chmod(p, mode)
    return {"path": rel, "bytes": len(data), "sha256": sha256_bytes(data),
            "mode": oct(mode)[-3:]}


def parse_jsonl(data, rel):
    """Store jsonl: snapshot line + shallow-merge patch lines -> merged obj."""
    obj, lines = {}, 0
    for ln in data.decode("utf-8").splitlines():
        ln = ln.strip()
        if not ln:
            continue
        lines += 1
        try:
            d = json.loads(ln)
        except Exception as e:
            raise MigrationError(f"{rel}: bad jsonl line {lines}: {e}")
        if not isinstance(d, dict):
            raise MigrationError(f"{rel}: jsonl line {lines} is not an object")
        obj.update(d)
    return obj, lines


def parse_json(data, rel):
    try:
        return json.loads(data.decode("utf-8"))
    except Exception as e:
        raise MigrationError(f"{rel}: bad json: {e}")


def load_store_file(src_root, rel):
    """Load assets/x.json or .jsonl (Store mapping) -> (obj, actual_rel)."""
    for cand in (rel, rel[:-5] + ".jsonl" if rel.endswith(".json") else rel):
        p = os.path.join(src_root, cand)
        if os.path.exists(p):
            data = read_bytes(p)
            if cand.endswith(".jsonl"):
                return parse_jsonl(data, cand)[0], cand
            return parse_json(data, cand), cand
    return None, None


def exclusion(rel):
    """Return exclusion reason for an assets-relative path, or None."""
    parts = rel.split("/")
    if rel in ("assets/fbi/cache.json", "assets/fbi/cache.jsonl") or \
            rel.startswith("assets/fbi/cache/"):
        return "fbi-cache-cold-start"
    if rel.startswith("assets/panel/cloudflared/"):
        return "binary-redownloadable"
    if rel in ("assets/speedtest/speedtest",) or \
            (rel.startswith("assets/speedtest/") and ".bak" in rel):
        return "binary-redownloadable"
    base = parts[-1]
    if ".bak" in base or base.endswith("~") or base == ".gitkeep":
        return "backup-or-junk-file"
    if len(parts) >= 2 and parts[1] in DELETED:
        return "deleted-plugin-residual"
    return None


# --------------------------------------------------------------------------
# Old SQLite (9 dbs) idempotent merge, ported from musegram-rust migrate.rs.
# Existing target records win; old rows only fill gaps. Source db is opened
# read-only (immutable) and never renamed - the archive copy lands in dst.
# --------------------------------------------------------------------------

def _s(row, k):
    v = row.get(k)
    if isinstance(v, str):
        return v
    if isinstance(v, (int, float)):
        return str(v)
    return None


def _i(row, k):
    v = row.get(k)
    if isinstance(v, bool):
        return int(v)
    if isinstance(v, int):
        return v
    if isinstance(v, float):
        return int(v)
    if isinstance(v, str):
        try:
            return int(v.strip())
        except ValueError:
            return None
    return None


def _b(row, k, default):
    n = _i(row, k)
    return default if n is None else n != 0


def _json_maybe(text):
    if text is None:
        return None
    try:
        return json.loads(text)
    except Exception:
        return text


def _read_table(con, table):
    n = con.execute("SELECT COUNT(*) FROM sqlite_master WHERE type='table'"
                    " AND name=?", (table,)).fetchone()[0]
    if not n:
        return []
    cur = con.execute(f'SELECT * FROM "{table}"')
    cols = [d[0] for d in cur.description]
    out = []
    for r in cur.fetchall():
        row = {}
        for c, v in zip(cols, r):
            if isinstance(v, bytes):
                import base64
                v = base64.b64encode(v).decode()
            row[c] = v
        out.append(row)
    return out


def _merge_arr(existing, incoming, key):
    seen = {key(v) for v in existing}
    n = 0
    for row in incoming:
        if key(row) not in seen:
            seen.add(key(row))
            existing.append(row)
            n += 1
    return n


def _arr(o, k):
    if not isinstance(o.get(k), list):
        o[k] = []
    return o[k]


def _obj(o, k):
    if not isinstance(o.get(k), dict):
        o[k] = {}
    return o[k]


def _next_id(o, k, rows, idk="id"):
    mx = max([r.get(idk) for r in rows if isinstance(r.get(idk), int)],
             default=0)
    cur = o.get(k) if isinstance(o.get(k), int) else 1
    o[k] = max(cur, mx + 1, 1)


def _tr_alias(con, o, _existed):
    rows = _read_table(con, "aliases")
    inc = [{"original": _s(r, "original"), "final": _s(r, "final")}
           for r in rows if _s(r, "original") and _s(r, "final")]
    n = _merge_arr(_arr(o, "aliases"), inc, lambda v: v["original"])
    return [("aliases", len(rows), n)]


def _tr_sendlog(con, o, _existed):
    rows = _read_table(con, "config")
    n = 0
    for r in rows:
        k, v = _s(r, "key"), _s(r, "value")
        if k and v is not None and k not in o:
            o[k] = v
            n += 1
    return [("config", len(rows), n)]


def _whitelist(with_msgs):
    def tr(con, o, _existed):
        reps = []
        users = _read_table(con, "users")
        inc = [{"uid": _i(r, "uid"), "username": _s(r, "username") or ""}
               for r in users if _i(r, "uid") is not None]
        n = _merge_arr(_arr(o, "users"), inc, lambda v: str(v["uid"]))
        o["users"].sort(key=lambda u: u.get("uid") or 0)
        reps.append(("users", len(users), n))
        chats = _read_table(con, "chats")
        inc = [{"id": _i(r, "id"), "name": _s(r, "name") or ""}
               for r in chats if _i(r, "id") is not None]
        n = _merge_arr(_arr(o, "chats"), inc, lambda v: str(v["id"]))
        o["chats"].sort(key=lambda c: c.get("id") or 0)
        reps.append(("chats", len(chats), n))
        if with_msgs:
            msgs = _read_table(con, "msgs")
            ids = {str(m.get("id")) for m in _arr(o, "msgs")}
            texts = {m.get("msg") for m in o["msgs"]}
            n = 0
            for r in msgs:
                if _i(r, "id") is None or _s(r, "msg") is None:
                    continue
                if str(_i(r, "id")) not in ids and _s(r, "msg") not in texts:
                    ids.add(str(_i(r, "id")))
                    texts.add(_s(r, "msg"))
                    o["msgs"].append({"id": _i(r, "id"), "msg": _s(r, "msg"),
                                       "redirect": _s(r, "redirect")})
                    n += 1
            o["msgs"].sort(key=lambda m: m.get("id") or 0)
            _next_id(o, "next_msg", o["msgs"])
            reps.append(("msgs", len(msgs), n))
        else:
            _arr(o, "msgs")
            o.setdefault("next_msg", 1)
        return reps
    return tr


def _tr_keyword(con, o, existed):
    tasks = _read_table(con, "keyword_tasks")
    inc = []
    for r in tasks:
        if _i(r, "task_id") is None:
            continue
        inc.append({
            "task_id": _i(r, "task_id"), "cid": _i(r, "cid") or 0,
            "key": _s(r, "key") or "", "msg": _s(r, "msg") or "",
            "include": _b(r, "include", True),
            "regexp": _b(r, "regexp", False), "exact": _b(r, "exact", False),
            "case_sensitive": _b(r, "case_sensitive", False),
            "ignore_forward": _b(r, "ignore_forward", False),
            "reply": _b(r, "reply", True),
            "delete_msg": _b(r, "delete_msg", False),
            "ban": _i(r, "ban") or 0, "restrict": _i(r, "restrict") or 0,
            "delay_delete": _i(r, "delay_delete") or 0,
            "source_delay_delete": _i(r, "source_delay_delete") or 0})
    n = _merge_arr(_arr(o, "tasks"), inc, lambda v: str(v["task_id"]))
    o["tasks"].sort(key=lambda t: t.get("task_id") or 0)
    _next_id(o, "next_id", o["tasks"], "task_id")
    reps = [("keyword_tasks", len(tasks), n)]
    alias = _read_table(con, "keyword_alias")
    n = 0
    for r in alias:
        f, t = _i(r, "from_cid"), _i(r, "to_cid")
        if f is not None and t is not None and str(f) not in _obj(o, "alias"):
            o["alias"][str(f)] = t
            n += 1
    reps.append(("keyword_alias", len(alias), n))
    meta = _read_table(con, "keyword_meta")
    get = lambda k: next((_s(r, "value") for r in meta
                          if _s(r, "key") == k), None)
    n = 0
    enabled = (get("enabled") != "0") if get("enabled") is not None \
        else bool(tasks)
    if not existed or "enabled" not in o:
        o["enabled"] = enabled
        n += 1
    cd = get("cooldown_sec")
    if cd is not None:
        try:
            v = max(0, min(3600, int(cd)))
            if not existed or "cooldown_sec" not in o:
                o["cooldown_sec"] = v
                n += 1
        except ValueError:
            pass
    o.setdefault("cooldown_sec", 5)
    reps.append(("keyword_meta", len(meta), n))
    return reps


def _tr_lottery(con, o, _existed):
    reps = []
    configs = _read_table(con, "lottery_config")
    inc = []
    for r in configs:
        if _i(r, "id") is None:
            continue
        inc.append({
            "id": _i(r, "id"), "chat_id": _i(r, "chat_id") or 0,
            "title": _s(r, "title") or "", "keyword": _s(r, "keyword") or "",
            "max_participants": _i(r, "max_participants") or 0,
            "winner_count": _i(r, "winner_count") or 0,
            "warehouse": _s(r, "prize_warehouse") or "default",
            "creator": _i(r, "creator_id") or 0,
            "status": _s(r, "status") or "active",
            "announce_msg_id": _i(r, "message_id") or 0,
            "mode": _s(r, "mode") or "manual",
            "distribution_mode": _s(r, "distribution_mode") or "claim",
            "claim_timeout": _i(r, "claim_timeout") or 86400,
            "delete_delay": _i(r, "delete_delay") or 5,
            "require_avatar": _b(r, "require_avatar", False),
            "require_username": _b(r, "require_username", False),
            "required_channel": _s(r, "required_channel"),
            "allow_bots": _b(r, "allow_bots", False),
            "member_filter": _s(r, "member_filter"),
            "auto_draw_time": _i(r, "auto_draw_time"),
            "created_at": _i(r, "created_at") or 0,
            "unique_id": _s(r, "unique_id")})
    n = _merge_arr(_arr(o, "activities"), inc, lambda v: str(v["id"]))
    _next_id(o, "next_id", o["activities"])
    reps.append(("lottery_config", len(configs), n))
    name_of = lambda r: " ".join(x for x in [_s(r, "first_name") or "",
                                             _s(r, "last_name") or ""] if x)
    parts = _read_table(con, "lottery_participants")
    inc = [{"id": _i(r, "id"), "activity_id": _i(r, "lottery_id"),
            "user_id": _i(r, "user_id") or 0, "name": name_of(r),
            "username": _s(r, "username") or "",
            "first_name": _s(r, "first_name"),
            "last_name": _s(r, "last_name"),
            "time": _i(r, "joined_at") or 0,
            "joined_at": _i(r, "joined_at") or 0}
           for r in parts if _i(r, "lottery_id") is not None]
    n = _merge_arr(_arr(o, "participants"), inc,
                   lambda v: f"{v['activity_id']}:{v['user_id']}")
    reps.append(("lottery_participants", len(parts), n))
    winners = _read_table(con, "lottery_winners")
    inc = [{"id": _i(r, "id"), "activity_id": _i(r, "lottery_id"),
            "user_id": _i(r, "user_id") or 0, "name": name_of(r),
            "username": _s(r, "username") or "",
            "first_name": _s(r, "first_name"),
            "last_name": _s(r, "last_name"),
            "prize": _s(r, "prize_text") or "",
            "prize_id": _i(r, "prize_id")}
           for r in winners if _i(r, "lottery_id") is not None]
    n = _merge_arr(_arr(o, "winners"), inc,
                   lambda v: f"{v['activity_id']}:{v['user_id']}")
    reps.append(("lottery_winners", len(winners), n))
    prizes = sorted(_read_table(con, "prize_warehouse"),
                    key=lambda r: (_i(r, "order_index") or 0,
                                   _i(r, "id") or 0))
    n = 0
    for r in prizes:
        wh = _s(r, "warehouse_name")
        if not wh:
            continue
        lst = _obj(o, "warehouses").setdefault(wh, [])
        if not isinstance(lst, list):
            lst = o["warehouses"][wh] = []
        prize = _s(r, "prize_text") or ""
        if prize and not any(p.get("name") == prize for p in lst
                             if isinstance(p, dict)):
            lst.append({"name": prize, "stock": _i(r, "stock_count") or 0,
                        "id": _i(r, "id"),
                        "order_index": _i(r, "order_index") or 0,
                        "created_at": _i(r, "created_at") or 0})
            n += 1
    reps.append(("prize_warehouse", len(prizes), n))
    state = _read_table(con, "lottery_state")
    n = 0
    for r in state:
        k, v = _s(r, "key"), _s(r, "value")
        if k and v is not None and k not in _obj(o, "state"):
            o["state"][k] = v
            n += 1
    reps.append(("lottery_state", len(state), n))
    return reps


def _tr_leech(con, o, _existed):
    reps = []
    jobs = _read_table(con, "leech_jobs")
    inc = [dict(r, options=_json_maybe(_s(r, "options_json"))) for r in jobs]
    n = _merge_arr(_arr(o, "jobs"), inc, lambda v: str(v.get("id")))
    _next_id(o, "next_job", o["jobs"])
    reps.append(("leech_jobs", len(jobs), n))
    msgs = _read_table(con, "leech_messages")
    n = _merge_arr(_arr(o, "messages"), [dict(r) for r in msgs],
                   lambda v: f"{v.get('chat_id')}:{v.get('message_id')}")
    reps.append(("leech_messages", len(msgs), n))
    actions = _read_table(con, "leech_actions")
    inc = [dict(r, details=_json_maybe(_s(r, "details_json")))
           for r in actions]
    n = _merge_arr(_arr(o, "actions"), inc,
                   lambda v: f"id:{v['id']}" if isinstance(v.get("id"), int)
                   else f"{v.get('action_id')}:{v.get('timestamp')}")
    reps.append(("leech_actions", len(actions), n))
    return reps


def _tr_shift(con, o, existed):
    reps = []
    o.setdefault("version", "2.0.0")
    rules = _read_table(con, "shift_rules")
    n = 0
    for r in rules:
        source = _i(r, "source_id")
        if source is None:
            continue
        rule = {"target_id": _i(r, "target_id") or 0,
                "options": _json_maybe(_s(r, "options")),
                "target_type": _s(r, "target_type") or "",
                "paused": _b(r, "paused", False),
                "created_at": _s(r, "created_at") or "",
                "filters": _json_maybe(_s(r, "filters"))}
        if not isinstance(rule["options"], list):
            rule["options"] = []
        if not isinstance(rule["filters"], list):
            rule["filters"] = []
        extras = _json_maybe(_s(r, "extras"))
        if isinstance(extras, dict):
            rule.update(extras)
        if str(source) not in _obj(o, "rules"):
            o["rules"][str(source)] = rule
            n += 1
    reps.append(("shift_rules", len(rules), n))
    stats = _read_table(con, "shift_stats")
    n = 0
    for r in stats:
        key = _s(r, "stats_key")
        if not key:
            continue
        parts = key.split(".")
        if len(parts) < 4:
            continue
        day = _obj(o, "stats").setdefault(parts[3], {})
        if not isinstance(day, dict):
            day = o["stats"][parts[3]] = {}
        if parts[2] not in day:
            day[parts[2]] = _json_maybe(_s(r, "stats_data"))
            n += 1
    reps.append(("shift_stats", len(stats), n))
    backups = _read_table(con, "shift_backups")
    n = 0
    for r in backups:
        tid = _s(r, "task_id")
        if tid and tid not in _obj(o, "backups"):
            o["backups"][tid] = _json_maybe(_s(r, "data"))
            n += 1
    reps.append(("shift_backups", len(backups), n))
    config_rows = _read_table(con, "shift_config")
    old = next((_json_maybe(_s(r, "value")) for r in config_rows
                if _s(r, "key") == "global"), None)
    defaults = {"autoCleanOldStats": True, "statsRetentionDays": 30,
                "enableChainForwarding": True, "useLowdb": True}
    config = o.get("config") if existed else None
    if not isinstance(config, dict):
        config = dict(defaults)
    n = 0
    if isinstance(old, dict):
        for k, v in old.items():
            if not existed or k not in config:
                config[k] = v
                n += 1
    for k, v in defaults.items():
        config.setdefault(k, v)
    config["useLowdb"] = True
    o["config"] = config
    reps.append(("shift_config", len(config_rows), n))
    return reps


def _tr_autodel(con, o, _existed):
    rows = _read_table(con, "autodel_settings")
    incoming = {}
    for r in rows:
        k, v = _s(r, "chat_id"), _i(r, "seconds")
        if k is not None and v is not None:
            incoming[k] = v
    if "[object Object]" in incoming:
        incoming["0"] = incoming.pop("[object Object]")
    n = 0
    for k, v in incoming.items():
        if k not in _obj(o, "settings"):
            o["settings"][k] = v
            n += 1
    return [("autodel_settings", len(rows), n)]


SQLITE_SPECS = [
    ("alias", "assets/alias/alias.db", "assets/alias/alias.json", _tr_alias),
    ("sendLog", "assets/sendlog/sendlog.db", "assets/sendlog/sendlog.json",
     _tr_sendlog),
    ("sudo", "assets/sudo/sudo.db", "assets/sudo/sudo.json",
     _whitelist(False)),
    ("sure", "assets/sure/sure.db", "assets/sure/sure.json",
     _whitelist(True)),
    ("keyword", "assets/keyword/keyword.db", "assets/keyword/keyword.json",
     _tr_keyword),
    ("lottery", "assets/lottery/lottery.db", "assets/lottery/lottery.json",
     _tr_lottery),
    ("leech", "assets/leech/leech.db", "assets/leech/leech.json", _tr_leech),
    ("shift", "assets/shift/shift.db", "assets/shift/shift_v2.json",
     _tr_shift),
    ("autodel", "assets/autodel/autodel.db", "assets/autodel/autodel.json",
     _tr_autodel),
]
SQLITE_KEEP = [
    ("convert", "assets/convert/gemini_config.db",
     "convert still reads this SQLite directly; copied verbatim, not merged"),
    ("speedlink", "assets/speedlink/servers.db",
     "encrypted credentials, no JSON consumer; copied verbatim, not merged"),
]


# --------------------------------------------------------------------------
# migrate
# --------------------------------------------------------------------------

def plugin_dir_names(src, d):
    p = os.path.join(src, d)
    if not os.path.isdir(p):
        return None
    return sorted(f[:-3] for f in os.listdir(p) if f.endswith(".ts"))


def derive_three_state(src):
    """Official three-state from plugin dirs + existing tpm state record.
    Existing record wins per name (Rust normalize_tpm_state semantics);
    unrecorded official plugins default enabled only when no dirs exist."""
    available = plugin_dir_names(src, "plugins-available")
    enabled_d = plugin_dir_names(src, "plugins")
    disabled_d = plugin_dir_names(src, "plugins-disabled")
    state = {}
    sources = []
    existing, _ = load_store_file(src, "assets/tpm/state.json")
    if isinstance(existing, dict):
        for name, rec in (existing.get("plugins") or {}).items():
            if isinstance(rec, dict) and rec.get("state") in (
                    "enabled", "disabled", "uninstalled"):
                state[name] = dict(rec)
        for name in existing.get("installed") or []:
            state.setdefault(name, {"state": "disabled"})
        for name in existing.get("enabled") or []:
            state.setdefault(name, {"state": "enabled"})
        if isinstance(existing.get("sources"), list):
            sources = existing["sources"]
    derived = {}
    if available is not None:
        for name in available:
            derived[name] = "uninstalled"
        for name in disabled_d or []:
            derived[name] = "disabled"
        for name in enabled_d or []:
            derived[name] = "enabled"
    for name, st in derived.items():
        state.setdefault(name, {"state": st})
    bad = sorted(n for n in state if n in DELETED)
    if bad:
        raise MigrationError(f"deleted plugins in three-state: {bad}")
    unknown = sorted(n for n in state if n not in OFFICIAL)
    counts = collections.Counter(r["state"] for r in state.values())
    out = {
        "plugins": {n: state[n] for n in sorted(state)},
        "sources": sources,
        "installed": sorted(n for n, r in state.items()
                            if r["state"] != "uninstalled"),
        "enabled": sorted(n for n, r in state.items()
                          if r["state"] == "enabled"),
    }
    info = {
        "available": len(available) if available is not None else None,
        "dirs_enabled": len(enabled_d) if enabled_d is not None else None,
        "dirs_disabled": len(disabled_d) if disabled_d is not None else None,
        "recorded": len(state),
        "enabled": counts.get("enabled", 0),
        "disabled": counts.get("disabled", 0),
        "uninstalled": counts.get("uninstalled", 0),
        "catalog_official": len(OFFICIAL),
        "available_vs_catalog_diff": sorted(
            set(available or []) ^ set(OFFICIAL)) if available is not None
            else None,
        "unknown_names": unknown,
        "existing_state_record": existing is not None,
    }
    return out, info


def check_collectbot(obj, expect=None):
    if not isinstance(obj, dict):
        raise MigrationError("collectbot processed.json is not an object")
    kinds = collections.Counter()
    size_sum = 0
    for k, rec in obj.items():
        if not isinstance(rec, dict) or not {"dest", "size", "kind", "at"} \
                <= set(rec):
            raise MigrationError(f"collectbot record {k}: missing fields")
        kinds[str(rec["kind"])] += 1
        if isinstance(rec["size"], (int, float)):
            size_sum += rec["size"]
    if expect is not None and len(obj) != expect:
        raise MigrationError(
            f"collectbot entries {len(obj)} != expected {expect}")
    return {"entries": len(obj), "kinds": dict(sorted(kinds.items())),
            "size_sum": size_sum, "canon_sha256": canon_hash(obj)}


def check_shift(obj, expect_rules=None):
    if not isinstance(obj, dict) or not isinstance(obj.get("rules"), dict):
        raise MigrationError("shift_v2: rules object missing")
    paused = collections.Counter()
    for src_id, rule in obj["rules"].items():
        if not isinstance(rule, dict) or not isinstance(
                rule.get("paused"), bool):
            raise MigrationError(f"shift rule {src_id}: paused not bool")
        paused[str(rule["paused"]).lower()] += 1
    if expect_rules is not None and len(obj["rules"]) != expect_rules:
        raise MigrationError(
            f"shift rules {len(obj['rules'])} != expected {expect_rules}")
    return {"rules": len(obj["rules"]),
            "paused": dict(sorted(paused.items())),
            "backups": len(obj.get("backups") or {}),
            "stats_days": len(obj.get("stats") or {}),
            "config_keys": sorted((obj.get("config") or {}).keys()),
            "version": obj.get("version"),
            "canon_sha256": canon_hash(obj)}


def check_pmcaptcha(cfg, data):
    if not isinstance(cfg, dict) or not isinstance(data, dict):
        raise MigrationError("pmcaptcha config/data not objects")
    if cfg.get("intercept_policy") not in (
            "normal", "no_common_group", "reject_all", None):
        raise MigrationError("pmcaptcha intercept_policy invalid")
    if cfg.get("captcha_mode") not in ("emoji", "math", None):
        raise MigrationError("pmcaptcha captcha_mode invalid")
    lists = {k: len(v) for k, v in sorted(data.items())
             if isinstance(v, list)}
    # bot must not be in whitelist/verified (planning item 4): cross-check
    # against user_info_cache bot flags when present.
    bot_ids = set()
    for e in data.get("user_info_cache") or []:
        if isinstance(e, dict) and (e.get("is_bot") or e.get("bot")
                                    or e.get("isBot")):
            for kk in ("id", "user_id", "uid"):
                if isinstance(e.get(kk), int):
                    bot_ids.add(e[kk])
    def ids_of(v):
        out = set()
        for e in v or []:
            if isinstance(e, int):
                out.add(e)
            elif isinstance(e, dict):
                for kk in ("id", "user_id", "uid"):
                    if isinstance(e.get(kk), int):
                        out.add(e[kk])
        return out
    wl_bots = sorted((ids_of(data.get("whitelist_user_ids")) |
                      ids_of(data.get("verified_users"))) & bot_ids)
    if wl_bots:
        raise MigrationError(f"pmcaptcha whitelist contains bot ids: "
                             f"{len(wl_bots)}")
    return {"config_keys": sorted(cfg.keys()),
            "intercept_policy": cfg.get("intercept_policy"),
            "captcha_mode": cfg.get("captcha_mode"),
            "captcha_timeout": cfg.get("captcha_timeout"),
            "captcha_max_tries": cfg.get("captcha_max_tries"),
            "plugin_enabled": cfg.get("plugin_enabled"),
            "data_lists": lists,
            "bot_whitelist_check": "ok",
            "config_canon_sha256": canon_hash(cfg),
            "data_canon_sha256": canon_hash(data)}


def transform_workbench(obj):
    """Legacy {tasks:{id:task},floodWaitUntil} or array snapshot ->
    (array of non-terminal tasks in panel shape, info)."""
    if isinstance(obj, list):
        tasks = obj
        legacy = None
    elif isinstance(obj, dict) and isinstance(obj.get("tasks"), dict):
        tasks = list(obj["tasks"].values())
        legacy = obj
    elif isinstance(obj, dict) and isinstance(obj.get("tasks"), list):
        tasks = obj["tasks"]
        legacy = obj
    else:
        raise MigrationError("workbench queue: unrecognized shape")
    status = collections.Counter(str(t.get("status")) for t in tasks
                                 if isinstance(t, dict))
    active = []
    for t in tasks:
        if not isinstance(t, dict):
            raise MigrationError("workbench task is not an object")
        if str(t.get("status")) in TERMINAL:
            continue
        active.append({
            "id": t.get("id"), "kind": t.get("kind"),
            "lane": t.get("lane"), "label": t.get("label"),
            "payload": t.get("payload"), "status": t.get("status"),
            "attempts": t.get("attempts"), "maxAttempts": t.get("maxAttempts"),
            "max_attempts": t.get("max_attempts", t.get("maxAttempts")),
            "priority": t.get("priority"), "enabled": t.get("enabled"),
            "idempotencyKey": t.get("idempotencyKey"),
            "createdAt": t.get("createdAt"), "updatedAt": t.get("updatedAt"),
            "created_at": t.get("created_at", t.get("createdAt")),
        })
    active.sort(key=lambda t: (t.get("createdAt") or t.get("created_at")
                               or 0, str(t.get("id"))))
    info = {"total": len(tasks), "status": dict(sorted(status.items())),
            "active": len(active),
            "terminal_not_replayed": len(tasks) - len(active),
            "legacy_object_format": legacy is not None}
    return active, info, legacy


def sqlite_inventory(path):
    con = sqlite3.connect(f"file:{path}?mode=ro&immutable=1", uri=True)
    try:
        tabs = [r[0] for r in con.execute(
            "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")]
        return {t: con.execute(f'SELECT COUNT(*) FROM "{t}"').fetchone()[0]
                for t in tabs}
    finally:
        con.close()


def build_migration(src, staging, expect_collect=None, expect_shift=None):
    """Build Blood tree in staging; return manifest dict. Raises on any
    reconciliation failure; caller discards staging."""
    if not os.path.isdir(os.path.join(src, "assets")):
        raise MigrationError(f"{src}: assets/ not found (not a Musegram root)")
    items = {}
    files = []
    excluded = []
    warnings = []

    # ---- item 1: session grammers -> MBSESS01
    sess_src = os.path.join(src, "musegram.session")
    if os.path.exists(sess_src):
        g = sc.read_grammers(sess_src)
        created = int(os.stat(sess_src).st_mtime)
        data = sc.encode_record(
            g["dc"], ipaddress.IPv4Address(g["ip"]).packed, g["port"],
            time_offset=0, salt=0, created=created, key=g["auth_key"])
        rec = sc.decode_record(data)
        if rec["auth_key_id"] != sc.auth_key_id(g["auth_key"]):
            raise MigrationError("session auth_key_id mismatch after convert")
        files.append(write_file(staging, "musegram.session.bin", data, 0o600))
        items["1_session"] = {
            "source": "musegram.session", "source_bytes": os.path.getsize(sess_src),
            "target": "musegram.session.bin", "target_bytes": len(data),
            "dc": g["dc"], "home_dc": g["home_dc"],
            "auth_key_id_match": True,
            "dc_options_in_source": g["dc_options"],
            "not_carried_rebuild_after_login": {
                k: (list(v) if isinstance(v, tuple) else v)
                for k, v in g["counts"].items()},
            "server_salt_time_offset": "0 (grammers does not store them; "
                                       "refreshed on connect)"}
    else:
        items["1_session"] = {"source": None,
                              "note": "no musegram.session in source"}
        warnings.append("no session file in source")

    # ---- generic assets copy (items 2-6, 9 data files) with validation.
    # Special-handled paths are transformed below, not copied verbatim.
    special = {"assets/workbench/queue.jsonl", "assets/tpm/state.jsonl"}
    sqlite_targets = {spec[2][:-5] + ".jsonl" for spec in SQLITE_SPECS}
    assets_root = os.path.join(src, "assets")
    copied_objs = {}
    for dirpath, dirnames, filenames in os.walk(assets_root):
        dirnames.sort()
        for fn in sorted(filenames):
            full = os.path.join(dirpath, fn)
            rel = os.path.relpath(full, src).replace(os.sep, "/")
            reason = exclusion(rel)
            if reason:
                excluded.append({"path": rel, "bytes": os.path.getsize(full),
                                 "reason": reason})
                continue
            if rel in special:
                continue
            data = read_bytes(full)
            if rel.endswith(".jsonl"):
                obj, lines = parse_jsonl(data, rel)
                copied_objs[rel] = obj
            elif rel.endswith(".json"):
                copied_objs[rel] = parse_json(data, rel)
            mode = 0o600 if rel in SECRET_FILES or rel.endswith(".key") \
                else 0o644
            files.append(write_file(staging, rel, data, mode))

    # ---- item 11 (planning 4.5/10 companion): old SQLite 9 dbs.
    # Runs after verbatim copy: merges into the copied target object when a
    # live .db exists, rewriting that one file; .migrated-* archives were
    # already copied verbatim above.
    sqlite_report = []
    for name, db_rel, target_rel, transform in SQLITE_SPECS:
        db_path = os.path.join(src, db_rel)
        if not os.path.exists(db_path):
            sqlite_report.append({"name": name, "db": db_rel,
                                  "status": "skipped-no-old-db"})
            continue
        target_jsonl = target_rel[:-5] + ".jsonl"
        existing = copied_objs.get(target_jsonl)
        existed = existing is not None
        obj = dict(existing) if isinstance(existing, dict) else {}
        con = sqlite3.connect(f"file:{db_path}?mode=ro&immutable=1",
                              uri=True)
        try:
            con.execute("SELECT COUNT(*) FROM sqlite_master").fetchone()
            tables = transform(con, obj, existed)
        except sqlite3.Error as e:
            raise MigrationError(f"old sqlite {db_rel}: {e}")
        finally:
            con.close()
        obj["_sqlite_migration"] = {
            "db": db_rel,
            "at_ms": int(os.stat(db_path).st_mtime * 1000),
            "tables": {t: {"read": r, "inserted": i} for t, r, i in tables}}
        data = (json.dumps(obj, sort_keys=True, ensure_ascii=False)
                + "\n").encode()
        entry = write_file(staging, target_jsonl, data)
        files = [f for f in files if f["path"] != target_jsonl] + [entry]
        copied_objs[target_jsonl] = obj
        archive_rel = (f"{db_rel}.migrated-"
                       f"{int(os.stat(db_path).st_mtime * 1000)}")
        files.append(write_file(staging, archive_rel, read_bytes(db_path),
                                0o600))
        sqlite_report.append({
            "name": name, "db": db_rel, "target": target_jsonl,
            "status": "merged", "archive_copy": archive_rel,
            "tables": [{"table": t, "read": r, "inserted": i}
                       for t, r, i in tables]})
    for name, db_rel, why in SQLITE_KEEP:
        if os.path.exists(os.path.join(src, db_rel)):
            sqlite_report.append({"name": name, "db": db_rel,
                                  "status": "kept-verbatim", "note": why})
    migrated_archives = []
    for dirpath, _dn, filenames in os.walk(assets_root):
        for fn in sorted(filenames):
            if ".db.migrated-" in fn:
                full = os.path.join(dirpath, fn)
                migrated_archives.append({
                    "path": os.path.relpath(full, src).replace(os.sep, "/"),
                    "bytes": os.path.getsize(full),
                    "tables": sqlite_inventory(full)})
    items["11_old_sqlite"] = {"specs": sqlite_report,
                              "migrated_archives": migrated_archives}

    # ---- item 2: collectbot
    collect = copied_objs.get("assets/collectbot/processed.json")
    if collect is None:
        raise MigrationError("assets/collectbot/processed.json missing")
    items["2_collectbot"] = check_collectbot(collect, expect_collect)

    # ---- item 3: shift
    shift = copied_objs.get("assets/shift/shift_v2.jsonl")
    if shift is None:
        raise MigrationError("assets/shift/shift_v2.jsonl missing")
    items["3_shift"] = check_shift(shift, expect_shift)

    # ---- item 4: pmcaptcha
    pm_cfg = copied_objs.get("assets/pmcaptcha/pmcaptcha_config.jsonl")
    pm_data = copied_objs.get("assets/pmcaptcha/pmcaptcha_data.jsonl")
    if pm_cfg is None or pm_data is None:
        raise MigrationError("pmcaptcha config/data missing")
    items["4_pmcaptcha"] = check_pmcaptcha(pm_cfg, pm_data)

    # ---- item 5: plugin config + three-state + builtin
    state_obj, state_info = derive_three_state(src)
    data = (json.dumps(state_obj, sort_keys=True, ensure_ascii=False)
            + "\n").encode()
    files.append(write_file(staging, "assets/tpm/state.jsonl", data))
    builtin = copied_objs.get("assets/builtin/config.json")
    builtin_info = None
    if isinstance(builtin, dict):
        norm = lambda n: "sendlog" if n == "sendLog" else n
        en = [norm(n) for n in builtin.get("enabled") or []]
        dis = [norm(n) for n in builtin.get("disabled") or []]
        bad = sorted((set(en) | set(dis)) - set(BUILTIN))
        if bad:
            raise MigrationError(f"builtin config unknown names: {bad}")
        core_off = sorted(set(dis) & CORE)
        if core_off:
            raise MigrationError(f"core builtin disabled: {core_off}")
        builtin_info = {"enabled": sorted(en), "disabled": sorted(dis),
                        "autoDefaultsMigrated":
                            builtin.get("autoDefaultsMigrated")}
    catalog_cache = copied_objs.get("assets/tpm/plugins.jsonl")
    residual_dirs = sorted(
        d for d in os.listdir(assets_root)
        if os.path.isdir(os.path.join(assets_root, d))
        and d not in OFFICIAL and d not in BUILTIN and d not in INFRA_DIRS)
    items["5_plugins"] = {
        "three_state": state_info, "builtin": builtin_info,
        "catalog_cache_entries": len(catalog_cache)
            if isinstance(catalog_cache, dict) else None,
        "catalog_cache_non_catalog": sorted(
            set(catalog_cache or {}) - set(OFFICIAL) - set(BUILTIN)),
        "residual_asset_dirs_copied_flagged": residual_dirs}
    if state_info["available_vs_catalog_diff"]:
        warnings.append("plugins-available differs from Blood catalog: "
                        f"{state_info['available_vs_catalog_diff']}")

    # ---- item 6: panel secret/session (verbatim, hash-only report)
    panel_cfg = copied_objs.get("assets/panel/config.jsonl")
    if panel_cfg is None:
        raise MigrationError("assets/panel/config.jsonl missing")
    items["6_panel"] = {
        "config_keys": sorted(panel_cfg.keys()),
        "config_canon_sha256": canon_hash(panel_cfg),
        "secret_fields_present": [k for k in
                                  ("sessionSecret", "botToken",
                                   "appTokenSecret")
                                  if panel_cfg.get(k)],
        "mode": "0600", "verbatim": True,
        "bot_state_keys": sorted(
            (copied_objs.get("assets/panel/bot_state.jsonl") or {}).keys()),
        "openlist_keys": sorted(
            (copied_objs.get("assets/panel/openlist.jsonl") or {}).keys())}

    # ---- item 7: fbi cold start
    fbi_excluded = [e for e in excluded
                    if e["reason"] == "fbi-cache-cold-start"]
    os.makedirs(os.path.join(staging, "assets/fbi/cache"), exist_ok=True)
    items["7_fbi"] = {
        "decision": "not migrated; cold-start rebuild",
        "excluded_files": len(fbi_excluded),
        "excluded_bytes": sum(e["bytes"] for e in fbi_excluded),
        "kept": "assets/fbi/db.jsonl" if
                "assets/fbi/db.jsonl" in copied_objs else None}

    # ---- item 8: workbench queue
    wb_src = os.path.join(src, "assets/workbench/queue.jsonl")
    if os.path.exists(wb_src):
        raw = read_bytes(wb_src)
        last = [ln for ln in raw.decode("utf-8").splitlines() if ln.strip()]
        wb_obj = parse_json(last[-1].encode(), "workbench") if last else {}
        active, wb_info, legacy = transform_workbench(wb_obj)
        data = (json.dumps(active, sort_keys=True, ensure_ascii=False)
                + "\n").encode()
        files.append(write_file(staging, "assets/workbench/queue.jsonl",
                                data))
        if legacy is not None:
            files.append(write_file(
                staging, "assets/workbench/queue-legacy-archive.jsonl",
                raw, 0o600))
            wb_info["archive"] = "queue-legacy-archive.jsonl"
            wb_info["archive_sha256"] = sha256_bytes(raw)
        items["8_workbench"] = wb_info
    else:
        items["8_workbench"] = {"total": 0, "note": "no queue file"}

    # ---- item 9: global settings
    global_info = {}
    for rel in ("config.json", ".env"):
        p = os.path.join(src, rel)
        if not os.path.exists(p):
            global_info[rel] = None
            continue
        data = read_bytes(p)
        files.append(write_file(staging, rel, data, 0o600))
        if rel == "config.json":
            cfg = parse_json(data, rel)
            global_info[rel] = {"keys": sorted(cfg.keys()),
                                "sha256": sha256_bytes(data),
                                "verbatim": True}
        else:
            keys = [ln.split("=", 1)[0].strip()
                    for ln in data.decode("utf-8", "replace").splitlines()
                    if "=" in ln and not ln.strip().startswith("#")]
            global_info[rel] = {"keys": keys,
                                "sha256": sha256_bytes(data),
                                "verbatim": True}
    items["9_global"] = global_info

    # ---- item 10: backup compatibility (scope audit of this tree)
    backup_files = [f for f in files if f["path"].startswith("assets/")]
    items["10_backup"] = {
        "standard_backup_scope": "assets data files only (no fbi cache, "
                                 "no binaries, no .bak, no root secrets)",
        "files": len(backup_files),
        "bytes": sum(f["bytes"] for f in backup_files)}

    files.sort(key=lambda f: f["path"])
    manifest = {
        "tool": "migrate_data.py", "format": 1,
        "items": items,
        "files": files,
        "excluded": sorted(excluded, key=lambda e: e["path"]),
        "warnings": warnings,
        "totals": {"files": len(files),
                   "bytes": sum(f["bytes"] for f in files),
                   "excluded_files": len(excluded),
                   "excluded_bytes": sum(e["bytes"] for e in excluded)},
    }
    write_file(staging, "migration-manifest.json",
               (json.dumps(manifest, sort_keys=True, indent=1,
                           ensure_ascii=False) + "\n").encode())
    return manifest


def atomic_replace(staging, dst):
    """Rename staging into dst, replacing any previous tree; restore on
    failure. Previous tree is removed only after the new one is in place."""
    parent = os.path.dirname(os.path.abspath(dst)) or "."
    os.makedirs(parent, exist_ok=True)
    prev = None
    if os.path.exists(dst):
        prev = tempfile.mkdtemp(prefix=".migrate-prev-", dir=parent)
        os.rmdir(prev)
        os.rename(dst, prev)
    try:
        os.rename(staging, dst)
    except BaseException:
        if prev and os.path.exists(prev) and not os.path.exists(dst):
            os.rename(prev, dst)
        raise
    if prev:
        shutil.rmtree(prev, ignore_errors=True)


def cmd_migrate(args):
    src, dst = os.path.abspath(args.src), os.path.abspath(args.dst)
    if src == dst or dst.startswith(src + os.sep):
        raise MigrationError("dst must not be inside src")
    parent = os.path.dirname(dst) or "."
    os.makedirs(parent, exist_ok=True)
    staging = tempfile.mkdtemp(prefix=".migrate-staging-", dir=parent)
    try:
        manifest = build_migration(src, staging, args.expect_collect,
                                   args.expect_shift_rules)
        atomic_replace(staging, dst)
        staging = None
    finally:
        if staging and os.path.exists(staging):
            shutil.rmtree(staging, ignore_errors=True)
    print_summary(manifest, dst)
    if args.report:
        with open(args.report, "w", encoding="utf-8") as f:
            json.dump(manifest, f, sort_keys=True, indent=1,
                      ensure_ascii=False)
    return manifest


def print_summary(m, dst):
    it = m["items"]
    print(f"migrated -> {dst}")
    s = it["1_session"]
    print(f" 1 session: dc={s.get('dc')} auth_key_id_match="
          f"{s.get('auth_key_id_match')} bytes={s.get('target_bytes')}")
    c = it["2_collectbot"]
    print(f" 2 collectbot: {c['entries']} entries kinds={c['kinds']}")
    sh = it["3_shift"]
    print(f" 3 shift: {sh['rules']} rules paused={sh['paused']} "
          f"backups={sh['backups']} stats_days={sh['stats_days']}")
    pm = it["4_pmcaptcha"]
    print(f" 4 pmcaptcha: policy={pm['intercept_policy']} "
          f"mode={pm['captcha_mode']} timeout={pm['captcha_timeout']} "
          f"tries={pm['captcha_max_tries']} lists={pm['data_lists']}")
    pl = it["5_plugins"]["three_state"]
    print(f" 5 plugins: enabled={pl['enabled']} disabled={pl['disabled']} "
          f"uninstalled={pl['uninstalled']} recorded={pl['recorded']}")
    print(f" 6 panel: keys={len(it['6_panel']['config_keys'])} "
          f"secret_fields={it['6_panel']['secret_fields_present']} 0600")
    print(f" 7 fbi: cold-start, excluded {it['7_fbi']['excluded_files']} "
          f"files {it['7_fbi']['excluded_bytes']} bytes")
    wb = it["8_workbench"]
    print(f" 8 workbench: total={wb.get('total')} status={wb.get('status')} "
          f"active={wb.get('active')}")
    print(f" 9 global: { {k: (v or {}).get('keys') for k, v in it['9_global'].items()} }")
    print(f"10 backup scope: {it['10_backup']['files']} files "
          f"{it['10_backup']['bytes']} bytes")
    sq = it["11_old_sqlite"]
    merged = [r["name"] for r in sq["specs"] if r["status"] == "merged"]
    print(f"11 old sqlite: merged={merged} "
          f"archives={len(sq['migrated_archives'])}")
    print(f"totals: {m['totals']} warnings={m['warnings']}")


# --------------------------------------------------------------------------
# rollback: Blood root -> Rust-readable root (data merge into retained tree)
# --------------------------------------------------------------------------

def cmd_rollback(args):
    src, dst = os.path.abspath(args.src), os.path.abspath(args.dst)
    if src == dst:
        raise MigrationError("src and dst must differ")
    os.makedirs(dst, exist_ok=True)
    report = {"items": {}}
    # session MBSESS01 -> grammers
    sess_bin = os.path.join(src, "musegram.session.bin")
    if os.path.exists(sess_bin):
        rec = sc.decode_record(read_bytes(sess_bin))
        out = os.path.join(dst, "musegram.session")
        sc.write_grammers(out, rec)
        back = sc.read_grammers(out)
        match = sc.auth_key_id(back["auth_key"]) == rec["auth_key_id"]
        if not match:
            raise MigrationError("rollback session auth_key_id mismatch")
        report["items"]["session"] = {
            "dc": rec["dc"], "auth_key_id_match": True,
            "note": "peer/update/channel state rebuild after login; "
                    "salt/time_offset not stored by grammers"}
    # assets + root config verbatim (Blood-only files skipped)
    skip = {"migration-manifest.json", "musegram.session.bin",
            "assets/workbench/queue-legacy-archive.jsonl"}
    copied = 0
    for dirpath, dirnames, filenames in os.walk(src):
        dirnames.sort()
        for fn in sorted(filenames):
            full = os.path.join(dirpath, fn)
            rel = os.path.relpath(full, src).replace(os.sep, "/")
            if rel in skip or rel.startswith("assets/fbi/cache/"):
                continue
            data = read_bytes(full)
            mode = 0o600 if rel in SECRET_FILES or rel.endswith(".key") \
                else 0o644
            write_file(dst, rel, data, mode)
            copied += 1
    report["items"]["files_copied"] = copied
    # workbench: restore legacy object, merging any Blood-era active tasks
    archive = os.path.join(src, "assets/workbench/queue-legacy-archive.jsonl")
    queue = os.path.join(src, "assets/workbench/queue.jsonl")
    if os.path.exists(archive):
        legacy = parse_json(read_bytes(archive).strip().splitlines()[-1],
                            "queue-archive")
        active = []
        if os.path.exists(queue):
            active = parse_json(read_bytes(queue).strip().splitlines()[-1],
                                "queue") or []
        merged = 0
        if isinstance(legacy, dict) and isinstance(legacy.get("tasks"), dict):
            for t in active if isinstance(active, list) else []:
                tid = str(t.get("id"))
                if tid not in legacy["tasks"]:
                    legacy["tasks"][tid] = t
                    merged += 1
            data = (json.dumps(legacy, sort_keys=True, ensure_ascii=False)
                    + "\n").encode()
            write_file(dst, "assets/workbench/queue.jsonl", data)
        report["items"]["workbench"] = {
            "legacy_tasks": len(legacy.get("tasks") or {}),
            "blood_active_merged": merged}
    # plugin dirs re-derived from three-state when .ts files are retained
    state_obj, _ = load_store_file(src, "assets/tpm/state.json")
    moved = {"enabled": 0, "disabled": 0, "uninstalled": 0, "missing_ts": []}
    if isinstance(state_obj, dict):
        for name, rec in (state_obj.get("plugins") or {}).items():
            st = rec.get("state") if isinstance(rec, dict) else None
            locations = {d: os.path.join(dst, d, name + ".ts")
                         for d in ("plugins", "plugins-disabled",
                                   "plugins-available")}
            have = next((d for d, p in locations.items()
                         if os.path.exists(p)), None)
            if have is None:
                moved["missing_ts"].append(name)
                continue
            want = {"enabled": "plugins", "disabled": "plugins-disabled",
                    "uninstalled": None}.get(st)
            if want and have != want:
                os.makedirs(os.path.join(dst, want), exist_ok=True)
                os.rename(locations[have], locations[want])
            elif want is None and have != "plugins-available":
                os.remove(locations[have])
            if st in moved:
                moved[st] += 1
    report["items"]["plugin_dirs"] = moved
    report["items"]["fbi"] = "cache not restored (cold-start rebuild)"
    # reconciliation counts from rolled-back tree
    collect, _ = load_store_file(dst, "assets/collectbot/processed.json")
    if collect is not None:
        report["items"]["collectbot"] = check_collectbot(collect)
    shift, _ = load_store_file(dst, "assets/shift/shift_v2.json")
    if shift is not None:
        report["items"]["shift"] = check_shift(shift)
    print(f"rollback -> {dst}: {json.dumps(report['items'], ensure_ascii=False, sort_keys=True)}")
    if args.report:
        with open(args.report, "w", encoding="utf-8") as f:
            json.dump(report, f, sort_keys=True, indent=1,
                      ensure_ascii=False)
    return report


# --------------------------------------------------------------------------
# backup / restore-backup (planning item 10)
# --------------------------------------------------------------------------

def cmd_backup(args):
    src = os.path.abspath(args.src)
    out = os.path.abspath(args.out)
    entries = []
    with tarfile.open(out, "w:gz") as tar:
        for dirpath, dirnames, filenames in os.walk(
                os.path.join(src, "assets")):
            dirnames.sort()
            for fn in sorted(filenames):
                full = os.path.join(dirpath, fn)
                rel = os.path.relpath(full, src).replace(os.sep, "/")
                if exclusion(rel) or rel.endswith(".db.migrated-") or \
                        ".db.migrated-" in rel:
                    continue
                arc = "musegram_backup/" + rel
                tar.add(full, arcname=arc)
                entries.append({"path": rel,
                                "bytes": os.path.getsize(full)})
    os.chmod(out, 0o600)
    print(f"standard backup -> {out}: {len(entries)} files "
          f"{sum(e['bytes'] for e in entries)} bytes (0600, contains "
          f"plugin config incl. secrets)")
    return entries


def cmd_restore_backup(args):
    """Old standard backup -> staging Rust-like root for `migrate`.
    assets merge: backup files land verbatim (validated); plugins/*.ts and
    plugins-disabled/*.ts names become plugin dirs (empty placeholder .ts
    content is NOT invented - names recorded via marker files only when
    --names-only, else real contents copied)."""
    dst = os.path.abspath(args.dst)
    if os.path.exists(dst) and os.listdir(dst):
        raise MigrationError("restore dst must be empty or not exist")
    os.makedirs(dst, exist_ok=True)
    restored, skipped = [], []
    with tarfile.open(os.path.abspath(args.backup), "r:gz") as tar:
        for member in tar.getmembers():
            name = member.name.replace("\\", "/")
            if name.startswith("./"):
                name = name[2:]
            if not name.startswith("musegram_backup/"):
                skipped.append({"path": name, "reason": "outside backup root"})
                continue
            rel = name[len("musegram_backup/"):]
            if not rel or rel.endswith("/"):
                continue
            if rel.startswith("/") or ".." in rel.split("/"):
                raise MigrationError(f"backup entry traversal: {name}")
            if member.issym() or member.islnk() or not member.isfile():
                skipped.append({"path": rel, "reason": "link-or-special"})
                continue
            if exclusion(rel):
                skipped.append({"path": rel, "reason": exclusion(rel)})
                continue
            data = tar.extractfile(member).read()
            if rel == "assets/workbench/queue.jsonl":
                parse_json(data.strip().splitlines()[-1], rel)  # array snap
            elif rel.endswith(".jsonl"):
                parse_jsonl(data, rel)
            elif rel.endswith(".json"):
                parse_json(data, rel)
            mode = 0o600 if rel in SECRET_FILES or rel.endswith(".key") \
                else 0o644
            write_file(dst, rel, data, mode)
            restored.append(rel)
    # plugins-available is not in a standard backup; synthesize the name
    # list from plugins + plugins-disabled so three-state derivation works,
    # and flag it: uninstalled plugins are unknowable from this backup.
    names = set()
    for d in ("plugins", "plugins-disabled"):
        names.update(plugin_dir_names(dst, d) or [])
    avail = os.path.join(dst, "plugins-available")
    os.makedirs(avail, exist_ok=True)
    for n in sorted(names):
        p = os.path.join(avail, n + ".ts")
        if not os.path.exists(p):
            src_ts = next((os.path.join(dst, d, n + ".ts")
                           for d in ("plugins", "plugins-disabled")
                           if os.path.exists(os.path.join(dst, d, n + ".ts"))),
                          None)
            if src_ts:
                shutil.copyfile(src_ts, p)
    print(f"restored -> {dst}: {len(restored)} files, "
          f"skipped={len(skipped)}, plugin names={len(names)} "
          f"(uninstalled unknowable from standard backup)")
    return {"restored": restored, "skipped": skipped,
            "plugin_names": sorted(names)}


# --------------------------------------------------------------------------
# verify
# --------------------------------------------------------------------------

def tree_hashes(root):
    out = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for fn in sorted(filenames):
            full = os.path.join(dirpath, fn)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            out[rel] = sha256_bytes(read_bytes(full))
    return out


def cmd_verify(args):
    src, dst = os.path.abspath(args.src), os.path.abspath(args.dst)
    manifest_path = os.path.join(dst, "migration-manifest.json")
    if not os.path.exists(manifest_path):
        raise MigrationError("dst has no migration-manifest.json")
    manifest = parse_json(read_bytes(manifest_path), "manifest")
    actual = tree_hashes(dst)
    problems = []
    for f in manifest["files"]:
        if actual.get(f["path"]) != f["sha256"]:
            problems.append(f"hash mismatch/missing: {f['path']}")
    extra = sorted(set(actual) - {f["path"] for f in manifest["files"]}
                   - {"migration-manifest.json"})
    # semantic re-checks against source
    collect, _ = load_store_file(src, "assets/collectbot/processed.json")
    collect_dst, _ = load_store_file(dst, "assets/collectbot/processed.json")
    if canon_hash(collect) != canon_hash(collect_dst):
        problems.append("collectbot canon hash differs src vs dst")
    shift, _ = load_store_file(src, "assets/shift/shift_v2.json")
    shift_dst, _ = load_store_file(dst, "assets/shift/shift_v2.json")
    # shift may legitimately gain merged old-sqlite rows; only flag when no
    # live shift.db was merged
    merged = any(r["name"] == "shift" and r["status"] == "merged"
                 for r in manifest["items"]["11_old_sqlite"]["specs"])
    if not merged and canon_hash(shift) != canon_hash(shift_dst):
        problems.append("shift canon hash differs src vs dst")
    sess_src = os.path.join(src, "musegram.session")
    sess_dst = os.path.join(dst, "musegram.session.bin")
    if os.path.exists(sess_src) and os.path.exists(sess_dst):
        g = sc.read_grammers(sess_src)
        rec = sc.decode_record(read_bytes(sess_dst))
        if rec["auth_key_id"] != sc.auth_key_id(g["auth_key"]):
            problems.append("session auth_key_id differs src vs dst")
    result = {"problems": problems, "extra_files_in_dst": extra,
              "files_checked": len(manifest["files"])}
    print(f"verify: {json.dumps(result, ensure_ascii=False)}")
    if problems:
        raise MigrationError(f"verify failed: {problems}")
    return result


# --------------------------------------------------------------------------
# selftest (synthetic only; no real session/secret material)
# --------------------------------------------------------------------------

def _write(root, rel, data, mode=0o644):
    if isinstance(data, (dict, list)):
        data = (json.dumps(data, sort_keys=True) + "\n").encode()
    elif isinstance(data, str):
        data = data.encode()
    return write_file(root, rel, data, mode)


def make_synthetic_src(root):
    os.makedirs(root)
    key = bytes((i * 11 + 5) % 251 for i in range(256))
    sc.make_synthetic_grammers(os.path.join(root, "musegram.session"), key)
    _write(root, "config.json",
           {"api_id": 12345, "api_hash": "synthetic-hash",
            "session": "synthetic-session-string"}, 0o600)
    _write(root, ".env", "MUSEGRAM_PREFIX=. /\nCOLLECTBOT_BOT_ID=999\n",
           0o600)
    for name in OFFICIAL:
        _write(root, f"plugins-available/{name}.ts", "// synthetic\n")
    for name in OFFICIAL[:40]:
        _write(root, f"plugins/{name}.ts", "// synthetic\n")
    for name in OFFICIAL[40:55]:
        _write(root, f"plugins-disabled/{name}.ts", "// synthetic\n")
    # remaining 6 official: uninstalled
    _write(root, "assets/collectbot/processed.json", {
        str(100 + i): {"dest": f"/Openlist/x/{i}.bin", "size": 10 + i,
                       "kind": "photo", "at": "2027-01-01T00:00:00Z"}
        for i in range(3)})
    _write(root, "assets/shift/shift_v2.jsonl", {
        "version": "2.0.0",
        "rules": {"-1001": {"target_id": -1002, "paused": False,
                             "options": ["all"]},
                  "-1003": {"target_id": -1004, "paused": True,
                            "options": []}},
        "backups": {}, "stats": {}, "config": {"useLowdb": True}})
    _write(root, "assets/pmcaptcha/pmcaptcha_config.jsonl", {
        "plugin_enabled": True, "intercept_policy": "no_common_group",
        "captcha_enabled": True, "captcha_mode": "emoji",
        "captcha_timeout": 1, "captcha_max_tries": 1})
    _write(root, "assets/pmcaptcha/pmcaptcha_data.jsonl", {
        "whitelist_user_ids": [111], "verified_users": [],
        "initiated_bot_ids": [222], "failed_users": [333],
        "user_info_cache": [{"id": 222, "is_bot": True}]})
    _write(root, "assets/panel/config.jsonl", {
        "enabled": True, "bindHost": "127.0.0.1", "bindPort": 8787,
        "sessionSecret": "synthetic-secret-0123456789abcdef",
        "botToken": "000:synthetic", "appTokenSecret": "synthetic-app",
        "publicBaseUrl": "https://panel.example.com:8443"}, 0o600)
    _write(root, "assets/builtin/config.json",
           {"enabled": ["collectbot", "kitt"], "disabled": [],
            "autoDefaultsMigrated": True})
    _write(root, "assets/workbench/queue.jsonl", {
        "floodWaitUntil": 0,
        "tasks": {
            "t1": {"id": "t1", "kind": "pmc", "lane": "long",
                   "status": "completed", "attempts": 1,
                   "maxAttempts": 3, "createdAt": 1},
            "t2": {"id": "t2", "kind": "pmc", "lane": "long",
                   "status": "pending", "attempts": 0,
                   "maxAttempts": 3, "createdAt": 2,
                   "payload": {"x": 1}}}})
    _write(root, "assets/fbi/db.jsonl", {"surveillance": {},
                                         "cacheLimit": 3000})
    _write(root, "assets/fbi/cache.jsonl", {"big": "cache"})
    _write(root, "assets/fbi/cache/-1001.jsonl", {"chat": "cache"})
    _write(root, "assets/quote/config.jsonl", {"deleted": True})
    _write(root, "assets/panel/cloudflared/cloudflared", b"\x7fELFfake")
    # old sqlite: alias with rows + existing target wins; shift db merge
    _write(root, "assets/alias/alias.jsonl",
           {"aliases": [{"original": "a", "final": "keep-me"}]})
    con = sqlite3.connect(os.path.join(root, "assets/alias/alias.db"))
    con.execute("CREATE TABLE aliases (original TEXT, final TEXT)")
    con.executemany("INSERT INTO aliases VALUES (?,?)",
                    [("a", "old"), ("b", "bee")])
    con.commit(); con.close()
    con = sqlite3.connect(os.path.join(root, "assets/shift/shift.db"))
    con.execute("CREATE TABLE shift_rules (source_id INTEGER PRIMARY KEY,"
                " target_id INTEGER, options TEXT, target_type TEXT,"
                " paused INTEGER, created_at TEXT, filters TEXT,"
                " extras TEXT)")
    con.execute("INSERT INTO shift_rules VALUES (-2001,-2002,'[\"all\"]',"
                "'channel',0,'2026-01-01','[]','{\"linkMode\":\"exclude\"}')")
    con.execute("INSERT INTO shift_rules VALUES (-1001,-9999,'[]',"
                "'channel',1,'2026-01-01','[]','{}')")
    con.commit(); con.close()
    return key


def cmd_selftest(_args):
    assert len(BUILTIN) == 25 and len(OFFICIAL) == 61, \
        (len(BUILTIN), len(OFFICIAL))
    assert not set(BUILTIN) & set(OFFICIAL)
    assert not (set(BUILTIN) | set(OFFICIAL)) & DELETED
    with tempfile.TemporaryDirectory() as td:
        src = os.path.join(td, "rust")
        make_synthetic_src(src)
        dst1, dst2 = os.path.join(td, "blood1"), os.path.join(td, "blood2")

        class A:  # minimal args shim
            pass
        a = A(); a.src, a.dst = src, dst1
        a.expect_collect, a.expect_shift_rules, a.report = 3, None, None
        m = cmd_migrate(a)
        it = m["items"]
        assert it["1_session"]["auth_key_id_match"] and \
            it["1_session"]["dc"] == 4
        assert it["2_collectbot"]["entries"] == 3
        # shift: 2 existing (paused preserved) + 1 merged from old db,
        # conflicting -1001 keeps existing paused=false
        assert it["3_shift"]["rules"] == 3, it["3_shift"]
        assert it["3_shift"]["paused"] == {"false": 2, "true": 1}
        assert it["4_pmcaptcha"]["data_lists"]["initiated_bot_ids"] == 1
        ts = it["5_plugins"]["three_state"]
        assert (ts["enabled"], ts["disabled"], ts["uninstalled"]) == \
            (40, 15, 6), ts
        assert it["7_fbi"]["excluded_files"] == 2
        assert not os.path.exists(os.path.join(
            dst1, "assets/fbi/cache.jsonl"))
        assert not os.path.exists(os.path.join(dst1, "assets/quote"))
        wb = it["8_workbench"]
        assert wb["total"] == 2 and wb["active"] == 1, wb
        alias, _ = load_store_file(dst1, "assets/alias/alias.json")
        assert {x["original"]: x["final"] for x in alias["aliases"]} == \
            {"a": "keep-me", "b": "bee"}, alias
        assert oct(os.stat(os.path.join(
            dst1, "musegram.session.bin")).st_mode)[-3:] == "600"
        assert oct(os.stat(os.path.join(
            dst1, "assets/panel/config.jsonl")).st_mode)[-3:] == "600"
        # idempotent rerun: byte-identical tree
        a.dst = dst2
        cmd_migrate(a)
        assert tree_hashes(dst1) == tree_hashes(dst2), "rerun not identical"
        a.dst = dst1
        cmd_migrate(a)  # replace in place
        assert tree_hashes(dst1) == tree_hashes(dst2)
        # verify
        v = A(); v.src, v.dst = src, dst1
        cmd_verify(v)
        # rollback roundtrip
        rb = os.path.join(td, "rollback")
        shutil.copytree(src, rb, ignore=shutil.ignore_patterns(
            "musegram.session"))
        r = A(); r.src, r.dst, r.report = dst1, rb, None
        rep = cmd_rollback(r)
        assert rep["items"]["session"]["auth_key_id_match"]
        assert rep["items"]["collectbot"]["entries"] == 3
        assert rep["items"]["shift"]["rules"] == 3
        assert rep["items"]["workbench"]["legacy_tasks"] == 2
        # backup + restore + migrate from restored
        tar_path = os.path.join(td, "backup.tar.gz")
        b = A(); b.src, b.out = dst1, tar_path
        entries = cmd_backup(b)
        assert not any("fbi/cache" in e["path"] for e in entries)
        restored = os.path.join(td, "restored")
        rs = A(); rs.backup, rs.dst = tar_path, restored
        cmd_restore_backup(rs)
        dst3 = os.path.join(td, "blood3")
        a.src, a.dst, a.expect_collect = restored, dst3, 3
        m3 = cmd_migrate(a)
        assert m3["items"]["2_collectbot"]["entries"] == 3
        assert m3["items"]["3_shift"]["rules"] == 3
        # corrupt source: failure leaves no target
        bad = os.path.join(td, "bad")
        make_synthetic_src(bad)
        with open(os.path.join(bad, "assets/shift/shift_v2.jsonl"),
                  "a") as f:
            f.write("{not json\n")
        dst_bad = os.path.join(td, "blood-bad")
        a.src, a.dst = bad, dst_bad
        try:
            cmd_migrate(a)
            raise AssertionError("corrupt source migrated")
        except MigrationError:
            pass
        assert not os.path.exists(dst_bad), "half-finished target left"
        print("selftest ok: migrate x2 byte-identical, session/shift/"
              "collectbot/pmcaptcha/three-state/workbench/fbi/sqlite-merge/"
              "rollback/backup-restore/corrupt-atomicity all pass")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("migrate")
    p.add_argument("--src", required=True)
    p.add_argument("--dst", required=True)
    p.add_argument("--report")
    p.add_argument("--expect-collect", type=int)
    p.add_argument("--expect-shift-rules", type=int)
    p.set_defaults(fn=cmd_migrate)
    p = sub.add_parser("rollback")
    p.add_argument("--src", required=True, help="Blood root")
    p.add_argument("--dst", required=True, help="Rust root (retained tree)")
    p.add_argument("--report")
    p.set_defaults(fn=cmd_rollback)
    p = sub.add_parser("backup")
    p.add_argument("--src", required=True)
    p.add_argument("--out", required=True)
    p.set_defaults(fn=cmd_backup)
    p = sub.add_parser("restore-backup")
    p.add_argument("--backup", required=True)
    p.add_argument("--dst", required=True)
    p.set_defaults(fn=cmd_restore_backup)
    p = sub.add_parser("verify")
    p.add_argument("--src", required=True)
    p.add_argument("--dst", required=True)
    p.set_defaults(fn=cmd_verify)
    p = sub.add_parser("selftest")
    p.set_defaults(fn=cmd_selftest)
    args = ap.parse_args()
    try:
        args.fn(args)
    except MigrationError as e:
        print(f"MIGRATION FAILED: {e}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
