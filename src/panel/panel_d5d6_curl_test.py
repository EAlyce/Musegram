#!/usr/bin/env python3
"""D5 tools 13 + D6 settings 3 + 前端静态 curl 逐端点验证。

假数据目录 /root/blood-test/panel-d5d6-test（PANEL_ROOT/HOME/
OpenList 数据/Sub 数据/ssh passwd 命令全部注入假路径，
不触碰生产）。二进制 /root/blood-test/panel-d5d6-bin，端口 18787。
"""
import base64, gzip, hashlib, hmac, io, json, os, shutil, subprocess
import tarfile, time, urllib.request, urllib.error

BASE = "http://127.0.0.1:18787"
TEST = "/root/blood-test/panel-d5d6-test"
ROOT = f"{TEST}/root"
HOME = f"{TEST}/home"
SECRET = "test-session-secret-0123456789abcdef"
WEBAPP_SRC = "/root/blood-test/musegram-blood/src/panel/webapp"
BIN = "/root/blood-test/panel-d5d6-bin"

def setup():
    shutil.rmtree(TEST, ignore_errors=True)
    os.makedirs(f"{ROOT}/assets/panel", exist_ok=True)
    shutil.copytree(WEBAPP_SRC, f"{ROOT}/assets/panel/webapp")
    cfg = {"admins": [{"userId": 777, "username": "admin-example"}],
           "appTokenSecret": "test-app-secret", "bindHost": "127.0.0.1",
           "bindPort": 18787, "botToken": "123456:TEST-BOT-TOKEN-example",
           "displayName": "Musegram Panel", "enabled": True,
           "ownerId": 424242, "publicBaseUrl": "https://panel.example.com:8443",
           "sessionSecret": SECRET}
    json.dump(cfg, open(f"{TEST}/config.json", "w"))
    open(f"{ROOT}/.env", "w").write(
        "MUSEGRAM_PREFIX=.\nNODE_ENV=production\nKEEP_ME=1\n")
    open(f"{ROOT}/.loglevel", "w").write("info\n")
    os.makedirs(f"{ROOT}/assets/speedtest", exist_ok=True)
    st = f"{ROOT}/assets/speedtest/speedtest"
    open(st, "w").write("#!/bin/sh\necho 'Speedtest CLI 1.2.3-fake'\n")
    os.chmod(st, 0o755)
    os.makedirs(f"{HOME}/.ssh", exist_ok=True)
    subprocess.run(["ssh-keygen", "-t", "ed25519", "-N", "",
                    "-C", "fake@test", "-f", f"{HOME}/.ssh/id_ed25519"],
                   check=True, capture_output=True)
    shutil.copy(f"{HOME}/.ssh/id_ed25519.pub",
                f"{HOME}/.ssh/authorized_keys")
    os.makedirs(f"{HOME}/.musegram", exist_ok=True)
    json.dump({"enabled": False},
              open(f"{HOME}/.musegram/auto_update.json", "w"))
    json.dump([
        {"value": 111, "label": "User A", "kind": "user", "badge": "user", "sub": ""},
        {"value": -100222, "label": "Group B", "kind": "channel", "badge": "channel", "sub": ""},
        {"value": -333, "label": "Chat C", "kind": "chat", "badge": "chat", "sub": ""},
    ], open(f"{TEST}/entities.json", "w"))
    json.dump({
        "groups": [{"id": "-100222", "title": "Group B", "kind": "群组",
                    "admin": True, "creator": True, "members": 42}],
        "targets": {"-100222": [
            {"id": 9001, "name": "Kicked One", "username": "k1"},
            {"id": 9002, "name": "Kicked Two", "username": ""}]},
    }, open(f"{TEST}/sunremove.json", "w"))
    os.makedirs(f"{TEST}/sub-store-data", exist_ok=True)
    open(f"{TEST}/sub-store-data/old.txt", "w").write("old-data")
    os.makedirs(f"{ROOT}/assets/workbench", exist_ok=True)
    json.dump([{"id": "t1", "kind": "collect", "status": "pending"},
               {"id": "t2", "kind": "shift", "status": "running"}],
              open(f"{ROOT}/assets/workbench/queue.jsonl", "w"))
    os.makedirs(f"{ROOT}/assets/kitt", exist_ok=True)
    json.dump({"tasks": [{"id": "k1", "enabled": True}]},
              open(f"{ROOT}/assets/kitt/kitt_config.jsonl", "w"))
    os.makedirs(f"{ROOT}/assets/git", exist_ok=True)
    json.dump({"token": "ghp_fake_secret_value"},
              open(f"{ROOT}/assets/git/config.jsonl", "w"))
    os.makedirs(f"{ROOT}/assets/music", exist_ok=True)
    json.dump({"music_api_key": "sk-fake-music-key"},
              open(f"{ROOT}/assets/music/music_config.jsonl", "w"))
    json.dump({"connectionMode": "manual", "baseUrl": "http://127.0.0.1:18098",
               "username": "admin", "password": "ol-fake-password",
               "token": "ol-fake-token", "defaultPath": "/",
               "trashEnabled": True, "trashRetentionDays": 30,
               "timeoutSec": 10},
              open(f"{ROOT}/assets/panel/openlist.jsonl", "w"))

def b64u(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()

def session(uid):
    p = b64u(json.dumps({"uid": uid, "u": "u", "n": "N",
                         "exp": int(time.time() * 1000) + 3600000},
                        separators=(",", ":")).encode())
    return p + "." + b64u(hmac.new(SECRET.encode(), p.encode(),
                                   hashlib.sha256).digest())

owner, admin, outsider = session(424242), session(777), session(999)

def req(method, path, token=None, body=None, raw=None, headers=None):
    data = raw if raw is not None else (
        json.dumps(body).encode() if body is not None else None)
    h = {"Content-Type": "application/json"}
    if token:
        h["Authorization"] = "Bearer " + token
    if headers:
        h.update(headers)
    r = urllib.request.Request(BASE + path, method=method, data=data,
                               headers=h)
    try:
        with urllib.request.urlopen(r, timeout=30) as resp:
            return resp.status, resp.read(), dict(resp.headers)
    except urllib.error.HTTPError as e:
        return e.code, e.read(), dict(e.headers)

def jreq(method, path, token=None, body=None):
    s, b, _ = req(method, path, token, body)
    try:
        return s, json.loads(b)
    except Exception:
        return s, {"_raw": b[:200].decode(errors="replace")}

fails, count = [], [0]
def check(name, cond, extra=""):
    count[0] += 1
    print(("PASS " if cond else "FAIL ") + name, extra if not cond else "")
    if not cond:
        fails.append(name)

def read_jsonl(path):
    return json.loads(open(path).read().strip().splitlines()[-1])

def main():
    setup()
    env = dict(os.environ, PANEL_CONFIG=f"{TEST}/config.json",
               PANEL_ROOT=ROOT, PANEL_PORT="18787", HOME=HOME,
               PANEL_ENTITIES_FILE=f"{TEST}/entities.json",
               PANEL_SUNREMOVE_FILE=f"{TEST}/sunremove.json",
               PANEL_SSH_PASSWD_CMD="/bin/true",
               PANEL_SUB_DATA_DIR=f"{TEST}/sub-store-data",
               PANEL_SUB_MODE="none",
               PANEL_SUB_FRONTEND_PORT="18099",
               PANEL_SUB_BACKEND_PORT="18099",
               MUSEGRAM_OPENLIST_DATA_DIR=f"{TEST}/oldata-fake")
    proc = subprocess.Popen([BIN], env=env,
                            stdout=open(f"{TEST}/server.log", "w"),
                            stderr=subprocess.STDOUT)
    try:
        for _ in range(50):
            try:
                s, _b, _h = req("GET", "/api/health")
                if s == 200:
                    break
            except Exception:
                pass
            time.sleep(0.2)
        run_checks()
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
    print(f"\n{count[0] - len(fails)}/{count[0]} passed; fails={fails}")
    raise SystemExit(1 if fails else 0)

def run_checks():
    # ---- 静态前端 ----
    s, b, h = req("GET", "/")
    text = b.decode()
    check("static index 200 mg-shell+version",
          s == 200 and "mg-shell" in text and "0.2.0" in text
          and "app.js?v=0.2.0-" in text
          and "styles.css?v=0.2.0-" in text, f"{s}")
    s, b, h = req("GET", "/app.js")
    app_js = open(f"{ROOT}/assets/panel/webapp/app.js", "rb").read()
    etag = h.get("Etag") or h.get("ETag") or ""
    check("static app.js 200 verbatim+etag",
          s == 200 and b == app_js
          and etag == '"' + hashlib.sha256(app_js).hexdigest() + '"',
          f"{s} {etag}")
    s, b, h = req("GET", "/app.js", headers={"If-None-Match": etag})
    check("static app.js If-None-Match 304", s == 304 and b == b"", str(s))
    s, b, h = req("GET", "/app.js", headers={"Accept-Encoding": "gzip"})
    check("static app.js gzip roundtrip",
          s == 200 and (h.get("Content-Encoding") == "gzip")
          and gzip.decompress(b) == app_js, f"{s} {h.get('Content-Encoding')}")
    for path in ["/styles.css", "/sw.js", "/logo-circle.png", "/logo.png",
                 "/index.html"]:
        s, b, h = req("GET", path)
        check(f"static {path} 200", s == 200 and len(b) > 0, str(s))
    s, d = jreq("GET", "/app-manifest.json")
    files = {f["path"]: f for f in d.get("files", [])}
    check("manifest version single source",
          s == 200 and d.get("version") == "0.2.0", str(d)[:200])
    check("manifest files sha256",
          files.get("/app.js", {}).get("sha256")
          == hashlib.sha256(app_js).hexdigest()
          and files.get("/index.html", {}).get("size", 0) > 0
          and "/styles.css" in files and "/logo-circle.png" in files,
          str(files)[:300])
    s, b, h = req("GET", "/some/spa/route")
    check("static SPA fallback index", s == 200 and b"mg-shell" in b, str(s))
    s, d = jreq("GET", "/api/nope", owner)
    check("unknown api 404 json", s == 404 and "error" in d, f"{s} {d}")

    # ---- D5 门禁矩阵 ----
    gate = [
        ("GET", "/api/tools/speedtest/status", None),
        ("GET", "/api/tools/ssh/status", None),
        ("POST", "/api/tools/ssh/passwd", {"password": "long-enough-1"}),
        ("GET", "/api/tools/sub/status", None),
        ("POST", "/api/tools/sub/restore", None),
        ("GET", "/api/tools/entities", None),
        ("GET", "/api/tools/sunremove/groups", None),
        ("GET", "/api/tools/sunremove/preview?chatId=-100222", None),
        ("POST", "/api/tools/sunremove/run", {"chatId": "-100222"}),
        ("POST", "/api/tools/files/link", {"id": "x"}),
        ("POST", "/api/tools/files/delete", {"id": "x"}),
        ("POST", "/api/tools/run", {"command": "ssh", "args": "info"}),
    ]
    for method, path, body in gate:
        raw = b"x" if path.endswith("restore") else None
        s, _, _ = req(method, path, None, body, raw=raw)
        check(f"D5 gate no-token {path} 401", s == 401, str(s))
        s, _, _ = req(method, path, admin, body, raw=raw)
        check(f"D5 gate admin {path} 403 owner-only", s == 403, str(s))
        s, _, _ = req(method, path, outsider, body, raw=raw)
        check(f"D5 gate outsider {path} 403", s == 403, str(s))
    s, _, _ = req("GET", "/api/tools/files/download?id=x")
    check("D5 download unsigned no-token 404", s == 404, str(s))
    s, _, _ = req("GET", "/api/tools/files/download?id=x", admin)
    check("D5 download admin non-owner 404", s == 404, str(s))

    # ---- D5 tools 内容 ----
    s, d = jreq("GET", "/api/tools/speedtest/status", owner)
    check("speedtest status fake cli",
          s == 200 and d["cliInstalled"] is True
          and "1.2.3-fake" in d["cliVersion"] and d["systemCli"] is False,
          f"{s} {d}")
    s, b, _ = req("GET", "/api/tools/ssh/status", owner)
    d = json.loads(b)
    priv = open(f"{HOME}/.ssh/id_ed25519").read()
    check("ssh status keys fingerprint no private",
          s == 200 and len(d["keys"]) == 1
          and d["keys"][0]["type"] == "ssh-ed25519"
          and d["keys"][0]["fingerprint"].startswith("SHA256:")
          and priv.splitlines()[1] not in b.decode()
          and "PRIVATE" not in b.decode(), f"{s} {d}")
    s, d = jreq("POST", "/api/tools/ssh/passwd", owner,
                {"password": "short"})
    check("ssh passwd short 400", s == 400, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/ssh/passwd", owner,
                {"password": "has:colon-long"})
    check("ssh passwd colon 400", s == 400, f"{s} {d}")
    s, b, _ = req("POST", "/api/tools/ssh/passwd", owner,
                  {"password": "fake-password-123"})
    check("ssh passwd ok fake cmd no echo",
          s == 200 and b"fake-password-123" not in b, f"{s} {b}")
    s, d = jreq("GET", "/api/tools/sub/status", owner)
    check("sub status fake ports/data",
          s == 200 and d["frontend"] == 0 and d["backend"] == 0
          and d["dataExists"] is True and d["dataSize"] > 0
          and d["mode"] in ("none", "docker"), f"{s} {d}")
    s, b, _ = req("POST", "/api/tools/sub/restore", owner, raw=b"")
    check("sub restore empty 400", s == 400, str(s))
    s, b, _ = req("POST", "/api/tools/sub/restore", owner, raw=b"not-a-tgz")
    check("sub restore invalid tgz 400", s == 400, f"{s} {b[:120]}")
    def make_tgz(members):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as tf:
            for name, data, link in members:
                if link:
                    info = tarfile.TarInfo(name)
                    info.type = tarfile.SYMTYPE
                    info.linkname = link
                    tf.addfile(info)
                elif data is None:
                    info = tarfile.TarInfo(name)
                    info.type = tarfile.DIRTYPE
                    tf.addfile(info)
                else:
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    tf.addfile(info, io.BytesIO(data))
        return buf.getvalue()
    evil = make_tgz([("evil/x.txt", b"x", None)])
    s, b, _ = req("POST", "/api/tools/sub/restore", owner, raw=evil)
    check("sub restore evil path 400", s == 400, f"{s} {b[:120]}")
    link = make_tgz([("sub-store-data/", None, None),
                     ("sub-store-data/link", None, "/etc/passwd")])
    s, b, _ = req("POST", "/api/tools/sub/restore", owner, raw=link)
    check("sub restore symlink 400", s == 400, f"{s} {b[:120]}")
    good = make_tgz([("sub-store-data/", None, None),
                     ("sub-store-data/new.txt", b"new-data", None)])
    s, b, _ = req("POST", "/api/tools/sub/restore", owner, raw=good)
    check("sub restore valid replaces data",
          s == 200
          and open(f"{TEST}/sub-store-data/new.txt").read() == "new-data"
          and not os.path.exists(f"{TEST}/sub-store-data/old.txt"),
          f"{s} {b[:120]}")
    s, d = jreq("GET", "/api/tools/entities", owner)
    check("entities all simulated",
          s == 200 and len(d["items"]) == 3 and d["simulated"] is True,
          f"{s} {d}")
    s, d = jreq("GET", "/api/tools/entities?kind=users", owner)
    check("entities users filter",
          [i["value"] for i in d["items"]] == [111], str(d))
    s, d = jreq("GET", "/api/tools/entities?kind=groups", owner)
    check("entities groups filter",
          sorted(i["value"] for i in d["items"]) == [-100222, -333], str(d))
    s, d = jreq("GET", "/api/tools/sunremove/groups", owner)
    check("sunremove groups fake",
          s == 200 and len(d["items"]) == 1
          and d["items"][0]["id"] == "-100222", f"{s} {d}")
    s, d = jreq("GET", "/api/tools/sunremove/preview?chatId=-100222", owner)
    check("sunremove preview",
          s == 200 and d["count"] == 2 and len(d["items"]) == 2
          and d["truncated"] is False, f"{s} {d}")
    s, d = jreq("GET", "/api/tools/sunremove/preview?chatId=123", owner)
    check("sunremove preview bad id 400", s == 400, f"{s} {d}")
    s, d = jreq("GET", "/api/tools/sunremove/preview?chatId=-100999", owner)
    check("sunremove preview unknown group 403", s == 403, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/sunremove/run", owner,
                {"chatId": -100222})
    check("sunremove run numeric chatId",
          s == 200 and d["count"] == 2 and d["failed"] == 0
          and d["total"] == 2, f"{s} {d}")
    # files 三点操作：link(分享)/download/delete
    os.makedirs(f"{ROOT}/temp/panel-results", exist_ok=True)
    open(f"{ROOT}/temp/panel-results/abc123__report final.txt",
         "w").write("result-body")
    s, d = jreq("POST", "/api/tools/files/link", owner, {"id": "abc123"})
    check("files link signed url",
          s == 200 and d["name"] == "report final.txt"
          and d["url"].startswith("/api/tools/files/download?id=abc123&exp="),
          f"{s} {d}")
    signed = d["url"]
    s, b, h = req("GET", signed)
    check("files download signed no-token",
          s == 200 and b == b"result-body"
          and "attachment" in (h.get("Content-Disposition") or ""),
          f"{s} {b}")
    s, b, _ = req("GET", signed[:-4] + "0000")
    check("files download tampered sig 404", s == 404, str(s))
    s, b, _ = req("GET", "/api/tools/files/download?id=abc123", owner)
    check("files download owner session", s == 200 and b == b"result-body",
          str(s))
    s, d = jreq("POST", "/api/tools/files/link", owner, {"id": "../etc"})
    check("files link traversal 404", s == 404, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/files/delete", owner, {"id": "abc123"})
    check("files delete ok", s == 200 and d["ok"] is True, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/files/link", owner, {"id": "abc123"})
    check("files link after delete 404", s == 404, f"{s} {d}")
    # run 白名单/危险确认
    s, d = jreq("POST", "/api/tools/run", owner,
                {"command": "exec", "args": "id"})
    check("tools run whitelist 400", s == 400, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/run", owner,
                {"command": "ssh", "args": "restart"})
    check("tools run dangerous no confirm 400", s == 400, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/run", owner,
                {"command": "ssh", "args": "restart", "confirm": True})
    check("tools run dangerous confirm simulated",
          s == 200 and d["simulated"] is True and d["files"] == [],
          f"{s} {d}")
    s, d = jreq("POST", "/api/tools/run", owner,
                {"command": "st", "args": "best"})
    check("tools run st alias ok", s == 200, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/run", owner,
                {"command": "sub", "args": "clean confirm"})
    check("tools run sub clean needs confirm", s == 400, f"{s} {d}")

    # ---- D6 门禁 + 列表 ----
    for method, path, body in [("GET", "/api/settings", None),
                               ("GET", "/api/settings/prefix", None),
                               ("PUT", "/api/settings/prefix", {})]:
        s, _, _ = req(method, path, None, body)
        check(f"D6 gate no-token {method} {path} 401", s == 401, str(s))
        s, _, _ = req(method, path, outsider, body)
        check(f"D6 gate outsider {method} {path} 403", s == 403, str(s))
    s, d = jreq("GET", "/api/settings", admin)
    ids = [i["id"] for i in d["items"]]
    providers = ["builtin-plugins", "panel", "prefix", "status", "alias",
                 "env", "tpm", "workbench", "sudo", "openlist", "loglevel",
                 "watchdog", "update", "memory", "kitt", "sendLog"]
    check("settings list 16 providers",
          s == 200 and all(p in ids for p in providers), str(ids))
    adapters = ["aban", "acron", "clean_member", "fbi", "gif", "google",
                "git", "pic_to_sticker", "keyword", "mode", "music",
                "name", "pmcaptcha", "checkin"]
    check("settings list 14 adapters",
          all(a in ids for a in adapters), str(ids))
    s, d = jreq("GET", "/api/settings/nope", admin)
    check("settings unknown 404", s == 404, f"{s} {d}")
    # 未安装不显示
    s, d = jreq("POST", "/api/tpm/uninstall", admin, {"names": ["aban"]})
    check("tpm uninstall aban", s == 200, f"{s} {d}")
    s, d = jreq("GET", "/api/settings", admin)
    check("settings list hides uninstalled aban",
          "aban" not in [i["id"] for i in d["items"]], "")
    s, d = jreq("GET", "/api/settings/aban", admin)
    check("settings get uninstalled 404", s == 404, f"{s} {d}")
    s, d = jreq("GET", "/api/help/all", admin)
    aban_group = [g for g in d["groups"] if g["name"] == "aban"][0]
    check("help/all uninstalled hasSettings false",
          aban_group["hasSettings"] is False
          and aban_group["settingsId"] is None, str(aban_group)[:200])
    s, d = jreq("POST", "/api/tpm/install", admin, {"names": ["aban"]})
    check("tpm reinstall aban", s == 200, f"{s} {d}")
    s, d = jreq("GET", "/api/settings/aban", admin)
    check("settings get reinstalled ok", s == 200, f"{s} {d}")

    # ---- D6 providers 逐个 GET/PUT ----
    def get_set(pid):
        return jreq("GET", f"/api/settings/{pid}", owner)
    def put_set(pid, patch, token=None):
        return jreq("PUT", f"/api/settings/{pid}", token or owner, patch)

    s, d = get_set("builtin-plugins")
    check("builtin-plugins schema/values",
          s == 200 and len(d["schema"]) == 25
          and d["values"]["help"] is True, f"{s} {str(d)[:200]}")
    s, d = put_set("builtin-plugins", {"bf": False, "help": False})
    check("builtin-plugins toggle bf off core ignored",
          s == 200 and d["values"]["bf"] is False
          and d["values"]["help"] is True, f"{s} {d}")
    builtin_file = read_jsonl(f"{ROOT}/assets/builtin/config.jsonl")
    check("builtin-plugins jsonl writeback",
          "bf" in builtin_file.get("disabled", []), str(builtin_file))
    s, d = put_set("builtin-plugins", {"bf": True})
    check("builtin-plugins toggle bf back", d["values"]["bf"] is True, str(d))

    s, d = get_set("panel")
    check("panel botToken masked",
          d["values"]["botToken"] == "••••••••"
          and "TEST-BOT-TOKEN" not in json.dumps(d), str(d)[:200])
    s, d = put_set("panel", {"displayName": "Panel X",
                             "botToken": "••••••••", "bindPort": 99999})
    cfg_file = json.load(open(f"{TEST}/config.json"))
    check("panel apply mask preserved port clamped",
          s == 200 and cfg_file["displayName"] == "Panel X"
          and cfg_file["botToken"] == "123456:TEST-BOT-TOKEN-example"
          and cfg_file["bindPort"] == 65535, f"{s} {cfg_file}")
    s, d = put_set("panel", {"displayName": "Musegram Panel",
                             "bindPort": 18787})
    check("panel restore", s == 200 and d["values"]["bindPort"] == 18787,
          f"{s} {d}")

    s, d = put_set("prefix", {"prefixes": ". !"})
    check("prefix apply env",
          s == 200 and d["values"]["prefixes"] == ". !"
          and "MUSEGRAM_PREFIX=.,!" in open(f"{ROOT}/.env").read(),
          f"{s} {d}")
    s, d = put_set("prefix", {"prefixes": "  "})
    check("prefix empty 400", s == 400, f"{s} {d}")
    s, d = put_set("prefix", {"prefixes": "."})
    check("prefix restore", s == 200, f"{s} {d}")

    s, d = put_set("status", {"template": "up {uptime}"})
    check("status template jsonl",
          s == 200 and read_jsonl(
              f"{ROOT}/assets/status/config.jsonl")["template"]
          == "up {uptime}", f"{s} {d}")

    s, d = put_set("alias", {"entries": json.dumps({"a": "ping"})})
    check("alias apply aliases array",
          s == 200 and read_jsonl(f"{ROOT}/assets/alias/alias.jsonl")
          == {"aliases": [{"original": "a", "final": "ping"}]},
          f"{s} {d}")
    s, d = put_set("alias", {"entries": "not json"})
    check("alias invalid 400", s == 400, f"{s} {d}")
    s, d = get_set("alias")
    check("alias values entries", '"a": "ping"' in d["values"]["entries"],
          str(d))

    s, d = get_set("sudo")
    check("sudo empty chats scope warn",
          "默认拒绝" in d["values"]["chatScope"], str(d))
    s, d = put_set("sudo", {"users": json.dumps([{"uid": 1}]),
                            "chats": json.dumps([{"id": -1001}])})
    check("sudo apply",
          s == 200 and read_jsonl(f"{ROOT}/assets/sudo/sudo.jsonl")
          ["chats"] == [{"id": -1001}], f"{s} {d}")
    s, d = put_set("sudo", {"users": "oops"})
    check("sudo invalid json 400", s == 400, f"{s} {d}")

    s, d = put_set("env", {"MUSEGRAM_CMD_IGNORE_EDITED": True,
                           "NODE_ENV": "development"})
    env_text = open(f"{ROOT}/.env").read()
    check("env apply",
          s == 200 and "MUSEGRAM_CMD_IGNORE_EDITED=true" in env_text
          and "NODE_ENV=development" in env_text and "KEEP_ME=1" in env_text
          and "__action_result" in d["values"], f"{s} {d}")
    s, d = put_set("env", {"MUSEGRAM_CMD_IGNORE_EDITED": False,
                           "NODE_ENV": "production"})
    check("env restore", s == 200, f"{s} {d}")

    s, d = put_set("tpm", {"customSourceUrl": "https://example.com/plugins.json"})
    state = read_jsonl(f"{ROOT}/assets/tpm/state.jsonl")
    check("tpm source apply jsonl",
          s == 200 and any(src.get("url", "").endswith("plugins.json")
                           for src in state.get("sources", [])),
          f"{s} {state}")
    s, d = put_set("tpm", {"clearCustomSource": True})
    state = read_jsonl(f"{ROOT}/assets/tpm/state.jsonl")
    check("tpm source clear", s == 200 and state.get("sources") == [],
          f"{s} {state}")

    s, b, _ = req("GET", "/api/settings/openlist", owner)
    d = json.loads(b)
    check("openlist secret masked",
          d["values"]["password"] == "••••••••"
          and d["values"]["token"] == "••••••••"
          and b"ol-fake-password" not in b and b"ol-fake-token" not in b,
          str(d)[:200])
    s, d = put_set("openlist", {"baseUrl": "http://127.0.0.1:18098",
                                "password": "••••••••", "token": ""})
    ol_file = read_jsonl(f"{ROOT}/assets/panel/openlist.jsonl")
    check("openlist apply mask preserved token removed mirror",
          s == 200 and ol_file["password"] == "ol-fake-password"
          and "token" not in ol_file
          and os.path.exists(f"{ROOT}/assets/panel/openlist.json"),
          f"{s} {ol_file}")

    s, d = get_set("workbench")
    check("workbench values tasks",
          s == 200 and len(d["values"]["workbench_tasks"]) == 2
          and "t1" in d["values"]["workbench_overview"], f"{s} {d}")
    s, d = put_set("workbench", {"workbench_action": "pause:t1"})
    queue = json.loads(open(f"{ROOT}/assets/workbench/queue.jsonl").read())
    check("workbench pause apply",
          s == 200 and queue[0]["status"] == "paused", f"{s} {queue}")
    s, d = put_set("workbench", {"workbench_action": "pause:nope"})
    check("workbench unknown task 404", s == 404, f"{s} {d}")
    s, d = put_set("workbench", {"workbench_action": "bogus"})
    check("workbench bad action 400", s == 400, f"{s} {d}")

    s, d = put_set("loglevel", {"level": "debug"}, token=admin)
    check("loglevel admin put file",
          s == 200 and open(f"{ROOT}/.loglevel").read().strip() == "debug",
          f"{s} {d}")
    s, d = put_set("loglevel", {"level": "bogus"})
    check("loglevel invalid 400", s == 400, f"{s} {d}")
    s, d = put_set("loglevel", {"level": "info"})
    check("loglevel restore", s == 200, f"{s} {d}")

    s, d = put_set("watchdog", {"__action": "testNotify"})
    check("watchdog testNotify no channel",
          s == 200 and d["values"].get("__action_result") == "未配置通知渠道",
          f"{s} {d}")
    s, d = put_set("watchdog", {"email": "a@example.com"})
    wd = read_jsonl(f"{ROOT}/assets/watchdog/watchdog_config.jsonl")
    check("watchdog email auto-enable",
          s == 200 and wd["enabled"] is True
          and wd["email"] == "a@example.com", f"{s} {wd}")

    s, d = get_set("update")
    check("update version single source",
          d["values"]["version"] == "0.2.0", str(d))
    s, d = put_set("update", {"autoEnabled": True})
    check("update apply fake home",
          s == 200 and json.load(open(
              f"{HOME}/.musegram/auto_update.json"))["enabled"] is True,
          f"{s} {d}")

    s, d = put_set("memory", {"preset": "safe", "leakfixEnabled": True})
    health = read_jsonl(f"{ROOT}/assets/health/config.jsonl")
    check("memory preset safe thresholds",
          s == 200 and health["memoryThreshold"] == 120
          and health["rssThreshold"] == 420
          and d["values"]["preset"] == "safe", f"{s} {health} {d}")

    s, d = put_set("kitt", {"taskAction": "off:k1"})
    kitt = read_jsonl(f"{ROOT}/assets/kitt/kitt_config.jsonl")
    check("kitt off apply",
          s == 200 and kitt["tasks"][0]["enabled"] is False, f"{s} {kitt}")
    s, d = put_set("kitt", {"taskAction": "on:nope"})
    check("kitt unknown 404", s == 404, f"{s} {d}")
    s, d = put_set("kitt", {"taskAction": "rm:k1"})
    kitt = read_jsonl(f"{ROOT}/assets/kitt/kitt_config.jsonl")
    check("kitt rm apply", s == 200 and kitt["tasks"] == [], f"{s} {kitt}")

    s, d = put_set("sendLog", {"target": "me"})
    check("sendLog apply",
          s == 200 and read_jsonl(f"{ROOT}/assets/sendlog/sendlog.jsonl")
          ["target"] == "me" and d["values"]["currentTarget"] == "me",
          f"{s} {d}")

    # ---- D6 adapters 14 逐个 GET/PUT + 文件映射 ----
    targets = {
        "aban": ("assets/aban/aban_cache.jsonl", "panel_config"),
        "acron": ("assets/acron/config.jsonl", None),
        "clean_member": ("assets/clean_member/clean_member_cache.jsonl",
                         "panel_config"),
        "fbi": ("assets/fbi/db.jsonl", None),
        "gif": ("assets/gif/config.jsonl", None),
        "google": ("assets/google/config.jsonl", None),
        "git": ("assets/git/config.jsonl", None),
        "pic_to_sticker": ("assets/pic_to_sticker/config.jsonl", None),
        "keyword": ("assets/keyword/keyword.jsonl", None),
        "mode": ("assets/mode/config.jsonl", None),
        "music": ("assets/music/music_config.jsonl", None),
        "name": ("assets/name/name.jsonl", None),
        "pmcaptcha": ("assets/pmcaptcha/pmcaptcha_config.jsonl", None),
        "checkin": ("assets/checkin/checkin_config.jsonl", None),
    }
    def sample_value(field):
        ty = field["type"]
        if ty == "boolean":
            return True
        if ty == "number":
            return 7
        if ty == "select":
            return field["options"][0]["value"]
        if ty in ("tag-list", "user-list"):
            return []
        if ty == "password":
            return "fake-secret-value"
        return "test-value"
    for aid in adapters:
        s, d = get_set(aid)
        schema = d.get("schema", [])
        check(f"adapter {aid} schema", s == 200 and len(schema) > 0,
              f"{s} {str(d)[:160]}")
        editable = [f for f in schema
                    if f["type"] not in ("status", "action", "section")]
        field = editable[0]
        s, d = put_set(aid, {field["key"]: sample_value(field)})
        rel, sub = targets[aid]
        real = read_jsonl(f"{ROOT}/{rel}")
        container = real.get(sub, {}) if sub else real
        real_key = ("music_" + field["key"]
                    if aid == "music"
                    and not field["key"].startswith("music_")
                    else field["key"])
        pc = read_jsonl(f"{ROOT}/assets/{aid}/panel_config.jsonl")
        check(f"adapter {aid} apply file mapping {field['key']}",
              s == 200 and real_key in container and field["key"] in pc,
              f"{s} real={str(real)[:160]} pc={str(pc)[:120]}")
    # secret 脱敏往返：git token / music api_key
    s, b, _ = req("GET", "/api/settings/git", owner)
    check("adapter git token masked",
          b"ghp_fake_secret_value" not in b
          and json.loads(b)["values"].get("token") == "••••••••",
          b[:200].decode(errors="replace"))
    s, d = put_set("git", {"token": "••••••••"})
    check("adapter git mask put preserves",
          read_jsonl(f"{ROOT}/assets/git/config.jsonl")["token"]
          == "ghp_fake_secret_value", f"{s} {d}")
    s, b, _ = req("GET", "/api/settings/music", owner)
    check("adapter music api_key masked",
          b"sk-fake-music-key" not in b, b[:200].decode(errors="replace"))

    # ---- fallback 守卫 ----
    cfg = json.load(open(f"{TEST}/config.json"))
    cfg["tunnelKind"] = "fallback"
    json.dump(cfg, open(f"{TEST}/config.json", "w"))
    s, d = put_set("prefix", {"prefixes": "."})
    check("fallback settings PUT 403", s == 403, f"{s} {d}")
    s, d = jreq("POST", "/api/tools/ssh/passwd", owner,
                {"password": "fake-password-123"})
    check("fallback ssh passwd 403", s == 403, f"{s} {d}")
    s, d = jreq("GET", "/api/settings", owner)
    check("fallback settings GET ok", s == 200, f"{s}")
    s, d = jreq("GET", "/api/tools/speedtest/status", owner)
    check("fallback tools status ok", s == 200, f"{s} {d}")
    cfg.pop("tunnelKind", None)
    json.dump(cfg, open(f"{TEST}/config.json", "w"))

if __name__ == "__main__":
    main()
