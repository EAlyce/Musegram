# musegram-panel-bot — Panel Bot（Blood 转写阶段2）

从零写的 Blood 面板 Bot，语义对照现行 Rust `panel_bot.rs`（1,062 行）：
长轮询 Bot API、无 webhook、配置每轮重读热生效。不用真实 bot token、
不动生产；本地假 Bot API 回放验证。

## 传输选型

Bot API HTTPS 客户端 = Blood `http.Client`（`ClientFetch`）+
`http.tls` 桥 + `tls.awslc`（AWS-LC，**TLS 1.3**，`allow_ffi: true`）。
官方指引真实应用用 `tls.awslc`，纯 Blood `tls.Unaudited` 仅供测试，
故选 awslc。`http.Client` 默认 fail-closed（拒明文/私网地址）；
`PANEL_BOT_API_BASE` 默认 `https://api.telegram.org`，明文 http
只放行 loopback（本地假服务回放），此时才打开
`allow_http + allow_private_ips`，防 token 明文发往公网。
token 只进 URL 路径，日志/错误一律不带 URL 原文。
代理：`ClientFetch` 无代理面，SOCKS/HTTP_PROXY 环境变量不生效
（仅 SOCKS 时打 warn，同 Rust 口径），生产需代理走透明代理/TUN。

## 文件

- `logic.blood` — 纯逻辑：配置解析（config.jsonl 逐行浅合并）、
  bot_state 解析/序列化、配置指纹（token/displayName/publicBaseUrl/
  owner 的 FNV-1a hash，不落 token 原文）、回复/内联/确认键盘与
  命令菜单构造、命令与 callback 解析、update 解析、Bot API 响应
  解析、退避策略、状态/帮助/日志文案、重启标记。
- `api.blood` — Bot API 客户端：`bot_call`（超时=轮询+15s）、
  sendMessage/editMessageText（空 markup 显式摘键盘）/
  answerCallbackQuery、getUpdates 参数。
- `main.blood` — 主循环：getUpdates 长轮询（25s，
  `allowed_updates=[message,callback_query]`）、offset 每条 update
  处理前持久化、指纹变化重跑 setup、命令/按钮分发、状态采样
  （/proc CPU 500ms 窗口/内存/硬盘/RSS/PID/运行时长）、日志尾
  30 行 HTML、重启标记与回报、退避（retry_after/401/404 30s/
  指数封顶）。
- `panel_bot_tests.blood` — 12 纯逻辑测试。
- `fake_bot_api_test.py` — 本地假 Bot API 回放（54 断言）。

## 已实装

- 命令 `/start /panel /status /plugins /logs /restart /whoami /help`
  与回复键盘文本（◉ 状态/▤ 日志/◈ 帮助/↻ 重启，含旧 emoji 标签）；
  `/start` 带回复键盘、`/restart` 带二次确认、其余带内联键盘。
- 内联按钮 `panel:status/restart/logs/help`（及 plugins）编辑原
  消息，编辑失败新发、message-not-modified 不重发；
  `panel:restart:confirm/cancel` 二次确认。
- **只认主人 ID**（config `ownerId` 或 `PANEL_BOT_OWNER_ID` 注入）：
  非主人（含 admins）消息静默、callback 只空 ack。
- offset 持久化防重启重放：每条 update 处理前落盘
  `bot_state.json`（与 config 同目录，0600 原子写），同 token
  恢复、换 token 从 0；重启确认另有 `lastRestartUpdateId` 防重放。
- 配置指纹变化重跑 `deleteWebhook(drop_pending_updates)` /
  `setMyName`（成功跳过、429 按 retry_after 退避持久化）/
  `setMyCommands` 四范围 / `setChatMenuButton`（默认+主人私聊，
  https 时绑 web_app 否则 default）/ 回复键盘版本落后推送。
  指纹持久化，重启不重跑 setup。
- 重启：编辑原消息「🔄 正在重启…」→ 写
  `temp/exit/bot-restart.json` → getUpdates 确认 offset → main
  返回退出 0 靠 systemd 拉起 → 启动编辑原消息回报耗时
  （0/1.5/3/6s 重试，成功/not-modified 删标记）。
- 配置热生效：enabled/botToken/displayName/publicBaseUrl/ownerId
  每轮重读；未启用/无 token/无 owner 静默等待（原因变化才打日志）。

## 与 Rust 版差异

- 只认主人（Rust 为 owner+admins，本批任务口径）。
- 指纹与回复键盘版本存 bot_state.json（Rust 指纹仅内存、键盘
  版本写回 config）；重启不重跑 deleteWebhook，避免
  drop_pending_updates 丢待处理 update。setMyName 退避过后
  主循环只重试该一项。
- offset 处理前持久化（at-most-once；Rust 批后持久化）。
  update 顺序处理（Rust 逐条 spawn 并发）。
- 重启靠 main 返回退出 0（无 FFI exit），与 Rust `exit(0)` 等价。
- 状态页「访问 仅主人」替代 Rust 管理员人数；MTProto 状态靠
  后端注入（见集成），未注入显示未知，不假装已连接。
- 日志尾截断按字节+字符边界（Rust 按字符数），口径近似。

## 与面板后端集成方式

- 同机同目录：`PANEL_ROOT` + `PANEL_CONFIG`（或
  `PANEL_BOT_CONFIG`）与面板后端共享 `assets/panel/config.json(l)`；
  `bot_state.json` 落 config 同目录，重启标记
  `$PANEL_ROOT/temp/exit/bot-restart.json`（`PANEL_BOT_STATE` /
  `PANEL_BOT_RESTART_MARKER` 可改）。默认路径同现行生产布局。
- owner：config `ownerId`，或 MTProto 层以 `PANEL_BOT_OWNER_ID`
  注入 `me_id`（优先于 config）。
- MTProto 状态：后端注入 `PANEL_MTPROTO_CONNECTED=1/0`（同 panel
  后端 `runtime_status()` 占位口径）；面板 `/api/status` 的
  botRunning 后续由后端读 bot 进程存活/bot_state 接入，现仍为
  env 占位。
- 重启语义：独立二进制时只重启 bot 本身；接入主进程后
  `run_loop` 返回即 main 退出 0，整进程由 systemd 拉起并回报
  耗时——与 Rust 版一致，接入时保持这一生命周期。
- 测试注入点：`PANEL_BOT_API_BASE`（loopback http 假服务）、
  `PANEL_BOT_POLL_TIMEOUT_SEC`、`PANEL_BOT_MAX_POLLS`、
  `PANEL_BOT_IDLE_SEC`、`PANEL_BOT_LOG_FILE`。

## 验证（VPS，Blood 0.0.30）

```
cd /root/blood-test/musegram-blood/src/panel_bot
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood check
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood test
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood build -o /root/blood-test/panel-bot-bin
python3 fake_bot_api_test.py /root/blood-test/panel-bot-bin
```

- blood test 12/12（update 解析、菜单/键盘构造、指纹、offset
  恢复、setMyName 决策、退避、API 响应、重启标记、文案）。
- 假 Bot API 回放 54 断言全过：setup 顺序与参数、8 命令分发、
  按钮回调编辑、非主人/admin 拒绝、offset 推进/恢复/防重放、
  指纹不变不重跑/变化重跑、重启标记与回报耗时、setMyName 429
  退避、未启用零调用、日志不泄 token。
- awslc TLS 实连探针：`PANEL_BOT_API_BASE=https://example.com`
  跑通 TLS 握手+证书校验+HTTPS 请求（返回 HTML 按非 JSON
  错误处理），证明 TLS 1.3 链路可达。

## 未实测

- 真实 Bot API（需真实 bot token）：getUpdates 长轮询真实
  update 形状、web_app 按钮/菜单按钮真机表现、setMyName 真实
  限流、409 双实例冲突、真实重启回报耗时。
- 与面板后端/MTProto 同进程集成（owner/MTProto 注入、botRunning
  真实显示、整进程重启）——接口已留，未接线。
- 代理环境（无代理面，见选型）；`std.crypto`/awslc 上线前复核。
