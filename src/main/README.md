# Musegram Blood 主进程整合（阶段2）

单二进制入口 `musegram.main.main`，一个 Blood 包整合全部命名空间：
`musegram.core`（86 插件分发/Store）、`mtproto`（会话/TL/RPC/updates）、
`panel`（67 端点 + webapp）、`panel_bot`（Bot API 长轮询）、
`musegram.main`（本目录：配置/启动/执行器调度）。

## 并发模型

Blood worker 校验拒绝 fork 面板/bot（http/tls extern 非 shareable），
故单线程协作式 tick：面板 HTTP `serve_on_signals` 主线程 serve，
`tick_ms`（默认 200）周期 tick 驱动 MTProto 非阻塞 poll、消息分发、
SendOp 执行器、panel bot step（timeout=0 轮询）、延迟 op、状态文件、
面板 op 队列消费。tick 闭包只捕获 `mut rt`，MTProto client 存
`Runtime.client` 字段（闭包不能 move 捕获的 linear 值）。

## 启动流程

1. 读配置：`MUSEGRAM_CONFIG` 指向的 JSON（默认 `musegram.json`，
   样例 `config.example.json`），env 覆盖 `MUSEGRAM_API_ID` /
   `MUSEGRAM_API_HASH`（只记存在性，不存不打）/ `MUSEGRAM_SESSION` /
   `MUSEGRAM_OWNER_ID` / `MUSEGRAM_PREFIX` / `MUSEGRAM_ROOT` /
   `PANEL_PORT` / `MUSEGRAM_SHADOW_REPLAY` / `MUSEGRAM_EXIT_AFTER_MS` /
   `MUSEGRAM_TICK_MS`。
2. 建目录 `$root/temp{,/exit}`、`$root/assets`；恢复 seen
   （`temp/seen.json`）、peer 缓存（`assets/peers.json`）、
   restart marker（`temp/exit/restart.json` 的 seenKey 种子去重后删除）。
3. 插件注册表构建 + TPM 状态载入（`assets/tpm/state.json`）+ `on_start`。
4. session 加载：MBSESS01 直读；grammers SQLite 自动跑
   `src/mtproto/tools/session_convert.py to-blood` 转换
   （`MUSEGRAM_SESSION_CONVERTER` 可覆盖路径）。
5. 有 session 且 api_id≠0 → MTProto 连接（intermediate 传输 +
   invokeWithLayer/initConnection/help.getConfig + updates.getState
   判定 logged_in）；失败/无 session → 影子模式。
6. 面板 HTTP serve（信号 SIGTERM/SIGINT 优雅 drain 500ms）+
   tick 内 panel bot 协作步进。

## 影子模式（未登录）

无 session 时只起面板 + bot + 插件注册表；health/status 如实
`loggedIn:false, shadow:true`（状态经 `temp/runtime-status.json`
传给面板，`PANEL_RUNTIME_FILE` 可覆盖）。执行器照常把 SendOp
映射成真实 TL body 并记录到 `temp/executor-log.jsonl`
（`shadow-recorded`，含字节数），不假装已发送。
`shadowReplayPath` JSONL（`{id,chat_id,sender_id,text,chat_kind}`）
在首个 tick 回放：消息 → 分发 → handler → SendOp → 执行器记录。

## effectful 执行层（src/core/effectful.blood）

- `plan_send_op`：SendOp → TL RPC body（`ready`/`upload`/`placeholder`）。
  真接：send/reply/send_own/collect_notify、edit、delete 家族
  （频道走 channels.deleteMessages，delay_s 延迟队列）、forward/
  poll_forward、copy（文本）、reaction、pin/unpin、mark_read、
  kick/ban/mute/unban/unmute（频道 editBanned、基本群 deleteChatUser）、
  promote/demote_admin（基本群 editChatAdmin）、report_spam、
  block/unblock、delete_dialog/delete_own_history、set_my_name、
  send_to_bot（bot 在 peer 缓存时）、doc/photo/video/audio/voice/
  sticker 上传（512KB 分片 upload.saveFilePart + messages.sendMedia）。
  HTML 子集 → 纯文本 + TL entities（UTF-16 偏移）。
- 占位（显式 note）：schedule/autodel（主进程调度语义）、
  service/sshd/exec/restore/clean/switch_version 等本地服务类、
  convert_sticker/贴纸包/主题、fbi_*、openlist_save/shift_backup/
  speedlink/speedtest_result 复合流、媒体 copy、频道 editAdmin
  （TL 闭包未含）、username 未缓存的目标解析、基本群 mute。
- Store action 落盘（save/delete，拒绝对路径与 `..`）。
- 子进程白名单执行（dig/ffmpeg/yt-dlp/git 等，`run_tool_live`）。
- HTTP live：`dispatch_effectful` 两遍回放——第一遍克隆分发收集
  http/tool 请求，live 执行后填回真 dispatcher 第二遍出正式
  Outcome。限制：http_log 只记 method+url，POST body/headers
  未回放（handler 带 body 的请求仍是空 body）。
- 面板 `help/run` 真分发：handler 内 dispatch_effectful，reply
  直接返回，SendOp 排队 `temp/op-queue.jsonl` 由主进程 tick
  执行器发送（同线程不能阻塞等 tick）。面板 tools 的
  entities/sunremove/run 仍模拟（需 MTProto 实体快照接线）。

## .restart 防重放三层

1. core 分发按 `(chat_id,message_id)` 去重（seen 持久化
   `temp/seen.json`，重启恢复）。
2. `.restart` 写 `temp/exit/restart.json` marker（含 seenKey），
   新进程启动消费并种子去重，删 marker。
3. panel bot offset 先落盘再处理 update + `lastRestartUpdateId`
   防重复确认。主进程 tick 返回 Stop → 优雅退出 0 →
   systemd `Restart=always` 拉起（unit 见 `musegram-blood.service`，
   journal 日志）。

## 构建与测试（VPS）

```bash
cd /root/blood-test/musegram-blood
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood check
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood test
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood build -o /tmp/musegram-blood-bin
```

注意：子包 `package.blood` 已删除合并为根包，子目录 README 里的
独立构建命令不再适用；备用入口函数（panel.main 等）仍在。
