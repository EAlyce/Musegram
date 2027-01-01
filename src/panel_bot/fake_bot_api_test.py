#!/usr/bin/env python3
"""假 Bot API 回放测试：本地 http 服务按脚本回放 update 序列，
断言命令分发 / 按钮回调 / offset 防重放 / 非主人拒绝 / 指纹重跑 /
重启后编辑原消息回报耗时。不用真实 bot token，不动生产。

用法: python3 fake_bot_api_test.py /path/to/panel-bot-bin
"""
import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

TOKEN = "123456:TEST-TOKEN-example"
OWNER = 424242
STRANGER = 999999

calls = []          # [(method, params)]
get_updates_queue = []  # 每次 getUpdates 返回的 update 列表（脚本）
set_name_fail = {"on": False}
next_message_id = [1000]
lock = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        raw = self.rfile.read(n)
        params = json.loads(raw or b"{}")
        prefix = f"/bot{TOKEN}/"
        assert self.path.startswith(prefix), f"bad path {self.path}"
        method = self.path[len(prefix):]
        with lock:
            calls.append((method, params))
            if method == "getUpdates":
                updates = get_updates_queue.pop(0) if get_updates_queue else []
                result = updates
            elif method == "sendMessage":
                next_message_id[0] += 1
                result = {"message_id": next_message_id[0],
                          "chat": {"id": params.get("chat_id")},
                          "text": params.get("text", "")}
            elif method == "setMyName" and set_name_fail["on"]:
                return self._send({"ok": False, "error_code": 429,
                                   "description": "Too Many Requests",
                                   "parameters": {"retry_after": 3600}})
            else:
                result = True
        self._send({"ok": True, "result": result})

    def _send(self, obj):
        body = json.dumps(obj).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def msg(update_id, user_id, text, message_id=7):
    return {"update_id": update_id,
            "message": {"message_id": message_id,
                        "from": {"id": user_id, "username": "owner",
                                 "first_name": "Ar"},
                        "chat": {"id": user_id, "type": "private"},
                        "text": text}}


def cb(update_id, user_id, data, message_id=8, callback_id=None):
    return {"update_id": update_id,
            "callback_query": {"id": callback_id or f"cb{update_id}",
                               "from": {"id": user_id},
                               "message": {"message_id": message_id,
                                           "chat": {"id": user_id}},
                               "data": data}}


checks = 0


def check(cond, label):
    global checks
    checks += 1
    if not cond:
        raise AssertionError(f"FAIL: {label}\ncalls={json.dumps(calls, ensure_ascii=False)[:4000]}")
    print(f"  ok {label}")


def methods():
    return [m for m, _ in calls]


def find(method, pred=lambda p: True):
    return [p for m, p in calls if m == method and pred(p)]


def main():
    binary = sys.argv[1]
    server = HTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()

    tmp = Path(tempfile.mkdtemp(prefix="panel-bot-test-"))
    root = tmp / "root"
    cfg_dir = root / "assets" / "panel"
    cfg_dir.mkdir(parents=True)
    (root / "logs").mkdir(parents=True)
    (root / "logs" / "musegram.log").write_text(
        "boot line\nINFO <ready> & ok\nlast line\n", encoding="utf-8")
    config = {"enabled": True, "botToken": TOKEN, "ownerId": OWNER,
              "displayName": "Test Panel",
              "publicBaseUrl": "https://panel.example.com:8443",
              "admins": [{"userId": 777}]}
    cfg_path = cfg_dir / "config.json"
    cfg_path.write_text(json.dumps(config), encoding="utf-8")
    state_path = cfg_dir / "bot_state.json"
    marker_path = root / "temp" / "exit" / "bot-restart.json"

    env = dict(os.environ,
               PANEL_ROOT=str(root),
               PANEL_BOT_API_BASE=f"http://127.0.0.1:{port}",
               PANEL_BOT_POLL_TIMEOUT_SEC="0",
               PANEL_BOT_IDLE_SEC="0",
               PANEL_MTPROTO_CONNECTED="1")

    def run_bot(max_polls, queue, label):
        global calls
        calls = []
        get_updates_queue[:] = queue
        r = subprocess.run([binary], env=dict(env, PANEL_BOT_MAX_POLLS=str(max_polls)),
                           capture_output=True, text=True, timeout=60)
        print(f"[{label}] exit={r.returncode} stdout={r.stdout.strip()[:300]}")
        check(r.returncode == 0, f"{label} exit 0")
        check(TOKEN not in r.stdout and TOKEN not in r.stderr,
              f"{label} 日志不泄 token")
        return r

    # ---- Run1: setup + 命令/按钮/非主人分发
    updates = [
        msg(101, OWNER, "/start"),
        msg(102, STRANGER, "/status"),
        msg(103, 777, "/status"),               # admin 也不放行（只认主人）
        cb(104, OWNER, "panel:logs"),
        cb(105, STRANGER, "panel:status"),
        msg(106, OWNER, "/whoami"),
        msg(107, OWNER, "/restart"),
        cb(108, OWNER, "panel:restart:cancel"),
        msg(109, OWNER, "/plugins"),
        msg(110, OWNER, "/help"),
        msg(111, OWNER, "/panel"),
        msg(112, OWNER, "/nope"),
        msg(113, OWNER, "◉ 状态"),
        cb(114, OWNER, "panel:help"),
        cb(115, OWNER, "panel:restart"),
    ]
    run_bot(3, [updates, [], []], "run1")
    ms = methods()
    check(ms[:10] == ["deleteWebhook", "setMyName", "setMyCommands",
                      "setMyCommands", "setMyCommands", "setMyCommands",
                      "setChatMenuButton", "setChatMenuButton",
                      "sendMessage", "getUpdates"],
          f"run1 setup 顺序 {ms[:10]}")
    check(find("deleteWebhook")[0] == {"drop_pending_updates": True},
          "deleteWebhook drop_pending_updates")
    check(find("setMyName")[0] == {"name": "Test Panel"}, "setMyName 显示名")
    menu = find("setChatMenuButton")
    check(menu[0]["menu_button"]["type"] == "web_app"
          and menu[0]["menu_button"]["web_app"]["url"] == "https://panel.example.com:8443/",
          "菜单按钮 web_app URL")
    check(menu[1]["chat_id"] == OWNER, "菜单按钮主人私聊范围")
    sends = find("sendMessage")
    check("面板键盘已更新" in sends[0]["text"]
          and "keyboard" in sends[0]["reply_markup"], "回复键盘版本推送")
    check("Test Panel" in sends[1]["text"] and "MTProto ✅ 已连接" in sends[1]["text"]
          and "keyboard" in sends[1]["reply_markup"], "/start 状态+回复键盘")
    check(all(s["chat_id"] == OWNER for s in sends),
          "非主人/admin 消息静默（无 sendMessage 给他们）")
    edits = find("editMessageText")
    check(any("<pre>" in e["text"] and "&lt;ready&gt;" in e["text"]
              and e.get("parse_mode") == "HTML" for e in edits),
          "panel:logs 编辑原消息 HTML 日志尾")
    check(any(e["text"] == "已取消重启。" for e in edits), "restart:cancel 编辑")
    check(any("确认重启" in e["text"]
              and "panel:restart:confirm" in json.dumps(e["reply_markup"])
              for e in edits), "panel:restart 二次确认按钮")
    acks = find("answerCallbackQuery")
    check(len(acks) == 5, f"callback 全部 ack（含非主人空 ack）={len(acks)}")
    check(any("ID: 424242" in s["text"] and "权限: owner" in s["text"]
              for s in sends), "/whoami")
    check(any("确认重启" in s["text"] for s in sends), "/restart 二次确认")
    check(any("小程序商城" in s["text"] for s in sends), "/plugins")
    check(any("/whoami" in s["text"] for s in sends), "/help")
    offsets = [p["offset"] for p in find("getUpdates")]
    check(offsets == [0, 116, 116], f"offset 推进 {offsets}")
    state = json.loads(state_path.read_text())
    check(state["offset"] == 116, "offset 持久化 116")
    check(state["fingerprint"] and TOKEN not in state_path.read_text(),
          "指纹持久化且不存 token 原文")
    check(state["setMyName"]["ok"] is True, "setMyName 成功记录")
    check(state["replyKeyboardVersion"] == 4, "回复键盘版本记录")

    # ---- Run2: 同配置重启不重跑 setup、offset 恢复
    run_bot(1, [[]], "run2")
    check(methods() == ["getUpdates"], f"run2 不重跑 setup {methods()}")
    check(find("getUpdates")[0]["offset"] == 116, "run2 offset 恢复 116 不重放")

    # ---- Run3: 显示名变化指纹重跑 setup
    config["displayName"] = "Renamed Panel"
    cfg_path.write_text(json.dumps(config), encoding="utf-8")
    run_bot(1, [[]], "run3")
    check(methods()[:2] == ["deleteWebhook", "setMyName"],
          f"run3 指纹变化重跑 setup {methods()[:4]}")
    check(find("setMyName")[0] == {"name": "Renamed Panel"}, "run3 setMyName 新名")
    check(find("getUpdates")[0]["offset"] == 116, "run3 offset 不回退")

    # ---- Run4: 确认重启 -> 编辑/标记/确认 offset/退出
    run_bot(10, [[cb(201, OWNER, "panel:restart:confirm", message_id=42)]], "run4")
    check(any(e["text"] == "🔄 正在重启…" and e["message_id"] == 42
              for e in find("editMessageText")), "run4 编辑原消息正在重启")
    check(marker_path.exists(), "run4 重启标记落盘")
    marker = json.loads(marker_path.read_text())
    check(marker["chatId"] == OWNER and marker["messageId"] == 42
          and marker["updateId"] == 201 and marker["time"] > 0,
          f"run4 标记内容 {marker}")
    check(find("getUpdates")[-1]["offset"] == 202, "run4 exit 前确认 offset 202")
    state = json.loads(state_path.read_text())
    check(state["offset"] == 202 and state["lastRestartUpdateId"] == 201,
          "run4 offset/lastRestart 持久化")

    # ---- Run5: 重启后回报耗时 + 重放的确认回调被忽略
    run_bot(2, [[cb(201, OWNER, "panel:restart:confirm", message_id=42)], []],
            "run5")
    edits = find("editMessageText")
    check(any(e["message_id"] == 42 and e["text"].startswith("✅ 重启完成，耗时")
              and "panel:status" in json.dumps(e["reply_markup"])
              for e in edits), "run5 编辑原消息回报耗时+内联键盘")
    check(not marker_path.exists(), "run5 标记已删")
    check(not any(e["text"] == "🔄 正在重启…" for e in edits),
          "run5 重放确认不二次重启")
    check(find("getUpdates")[0]["offset"] == 202, "run5 offset 202")

    # ---- Run6: setMyName 429 退避持久化（新状态目录）
    tmp2 = Path(tempfile.mkdtemp(prefix="panel-bot-test429-"))
    root2 = tmp2 / "root"
    cfg2_dir = root2 / "assets" / "panel"
    cfg2_dir.mkdir(parents=True)
    (cfg2_dir / "config.json").write_text(json.dumps(config), encoding="utf-8")
    env["PANEL_ROOT"] = str(root2)
    set_name_fail["on"] = True
    run_bot(1, [[]], "run6-429")
    state2 = json.loads((cfg2_dir / "bot_state.json").read_text())
    check(state2["setMyName"]["ok"] is False
          and state2["setMyName"]["retryAfter"] > 0, "run6 setMyName 429 退避记录")
    set_name_fail["on"] = False
    run_bot(1, [[]], "run6-retry-window")
    check("setMyName" not in methods(), "run6 退避期内不重试 setMyName")
    env["PANEL_ROOT"] = str(root)

    # ---- Run7: 未启用静默等待、零 API 调用
    config["enabled"] = False
    cfg_path.write_text(json.dumps(config), encoding="utf-8")
    run_bot(2, [], "run7-disabled")
    check(methods() == [], "run7 未启用零调用")

    print(f"\nALL PASS ({checks} checks)")
    server.shutdown()


if __name__ == "__main__":
    main()
