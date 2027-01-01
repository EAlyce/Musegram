# Musegram Blood 数据迁移（阶段 3 准备）

工具：`tools/migrate_data.py`（migrate / rollback / backup / restore-backup /
verify / selftest），切换脚本：`tools/cutover.sh`（默认 dry-run）。
依据：规划文档 §4 数据迁移 10 项、§6.2 切换、§6.3 回滚。

## 纪律

- 源只读：迁移工具从不写源目录；旧 SQLite 以 `mode=ro&immutable=1` 打开，
  不改名源库（归档副本写进目标）。
- 原子目标：先在同级 staging 目录全量构建并对账，全部通过才 rename 启用；
  任一失败删 staging、旧目标原样保留，不留半成品（selftest 有坏 jsonl 用例）。
- 幂等：输出不含墙钟时间（MBSESS01 的 created_unix 取源 session 文件
  mtime），同源重跑逐字节一致，演练已用全树 sha256 清单 diff 验证。
- 密钥零打印：session auth_key、面板 secret、bot token、api_hash、ssh
  私钥只以 0600 文件逐字节复制；报告只有文件名、大小、条数、键名、哈希。

## 目标布局（Blood 数据根）

```text
musegram.session.bin        MBSESS01，0600（session_convert 转换）
config.json / .env          逐字节原样，0600
assets/**                   插件/面板数据逐字节原样（jsonl Store 同构）
assets/tpm/state.jsonl      三态规范记录（由插件目录 + 既有记录推导生成）
assets/workbench/queue.jsonl            非终态任务数组快照（面板形态）
assets/workbench/queue-legacy-archive.jsonl  旧对象型队列逐字节归档，0600
assets/fbi/cache/           空目录（缓存冷启动重建，不迁移）
migration-manifest.json     确定性对账清单（逐文件大小/哈希/权限 + 逐项对账）
```

排除项（逐项进 manifest 的 excluded 清单，不静默丢）：
fbi 缓存（冷启动决策）、cloudflared/speedtest 二进制（可重下）、
`*.bak*` 文件、已删插件（58 + quote）的 assets 目录。
无目录插件的残留目录（image_monitor / logger / music_hub / prometheus /
speedlink）复制并在报告中标记，不生成面板入口（Blood 目录固定 86 个）。

## 逐项对账（2027-01-01 生产副本演练实测）

演练隔离目录：VPS `/root/blood-test/migration-dryrun/`（700）。
生产数据只读复制为 `src-copy/`（assets + 插件三目录 + config/.env；
session 用 SQLite online backup 拷贝，避免活文件撕裂），
迁移产物 `blood-data/`，回滚产物 `rollback-tree/`。
生产文件 mtime 演练前后不变，musegram 服务全程 active。

| # | 数据项 | 对账结果 |
|---|---|---|
| 1 | session | grammers → MBSESS01 344B 0600，auth_key_id 一致；源 5 个 dc_option 只带 home DC，其余 DC 密钥、peer_info 1780 行、update_state、channel_state 不带（登录后重建）；salt/time_offset 写 0（grammers 不存，连接时刷新） |
| 2 | collectbot | processed.json 426 条逐字节复制，字段 dest/size/kind/at 齐全，kind 分布 video 167 / photo 158 / document 101 |
| 3 | shift | 3 方案 paused 全 false 原样，backups 1，stats 5 天，version 2.0.0 |
| 4 | pmcaptcha | 配置原样：no_common_group / emoji / 超时 1s / 尝试 1 次；名单 failed 11、reported 11、initiated_bot_ids 14、pm_log 200、user_info_cache 289、whitelist/verified 均 0；bot 进白名单交叉校验通过 |
| 5 | 插件三态 | 生产无 tpm/state 记录，由目录推导：官方 61 = enabled 45 + disabled 16 + uninstalled 0，plugins-available 与 Blood 目录 61 官方逐名一致；builtin enabled 8（collectbot/keep_online/kitt/memory/sudo/sure/theme/watchdog）、disabled 0、core 未被关；目录缓存 46 条含非目录项 netease（标记保留） |
| 6 | 面板 secret | panel/config.jsonl 19 键逐字节原样 0600，sessionSecret/botToken/appTokenSecret 均在位（只报键名）；bot_state、openlist 配置同行。cloudflared 二进制 38M 排除，隧道模式切换时需重下/重新供给 |
| 7 | fbi | 冷启动决策落地：排除 209 文件 84,893,069B（cache.json + cache.jsonl + 分片），保留 fbi/db.jsonl，目标建空 cache 目录 |
| 8 | workbench | 生产队列为旧对象型 {tasks:{…}}，1177 条全终态（cancelled 736 / completed 436 / failed 5），非终态 0；目标写空数组快照（Blood/Rust 面板形态），旧队列逐字节归档供回滚。注意 Rust 面板现读数组型，生产对象型队列在面板本就显示为空 |
| 9 | 全局设置 | config.json（api_id/api_hash/session 三键）与 .env（6 键）逐字节原样 0600，只报键名 |
| 10 | 备份兼容 | 标准备份（assets 数据文件，无 fbi 缓存/二进制/.bak/根密钥）58 文件、tar.gz 113,424B 0600；恢复后重迁移 collectbot 426 / shift 3 / 三态 45+16 对平。旧标准备份（musegram_backup/{plugins,assets}）恢复同样对平，workbench 1177 条完整。标准备份不含 session/config/.env，uninstalled 插件从备份不可知（靠 state 记录保留） |
| 11 | 旧 SQLite 9 库 | alias/sendlog/sudo/sure/keyword/lottery/leech/shift/autodel 九个规格全实现（移植自 Rust migrate.rs：目标已有记录优先、旧行补缺、主键去重、_sqlite_migration 标记）。生产无活 .db，只有 8 个 .migrated-* 归档（alias 两份，leech/shift 库已不存在），全部 0 行，逐字节复制进目标。convert/gemini_config.db 与 speedlink/servers.db 生产不存在（存在时逐字节保留不合并，与 Rust 版一致） |

总量：目标 69 文件 1,056,788B；排除 218 文件 128,500,094B
（fbi 84.9MB + 二进制 42.9MB + .bak 0.7MB）。verify 全树哈希与
collectbot/shift 语义哈希、session auth_key_id 复核通过；重跑逐字节一致。

回滚演练：Blood 数据 → grammers session 往返 auth_key_id 一致；
config/assets 逐字节回写；三态反推插件目录 45/16/0 与源一致；
workbench 旧对象队列 1177 条原样恢复（Blood 期新增非终态任务按 id 合并）；
collectbot 426、shift 3 paused 全 false 复核通过。fbi 缓存不回滚（冷重建）。

## 切换脚本

`cutover.sh` 默认 dry-run：只读源、迁移到 staging、verify、打印真实切换
将执行的命令，绝不停生产。`--execute` 需同时满足 `CONFIRM_CUTOVER=1`
与 `BLOOD_CMD` 已定（Blood 启动命令未定前脚本拒绝执行）。
步骤：备份（标准备份 + session/config/.env 快照 0600）→ 冻结受理
（FREEZE_CMD 或人工确认点，方案与本体不动）→ 停 Rust 并确认进程退出
（防 session 双开）→ 终版迁移 + verify（expect 426/3 硬门）→ 起 Blood
只读自检（HEALTH_URL 轮询）→ 冒烟清单逐项确认 → 解冻进观察期。
回滚：停 Blood → `migrate_data.py rollback` → 起 Rust；Rust 树不删。

## 风险与未定项

1. session 转换有损：非 home DC 密钥、peer 缓存、updates 位置不带，
   首启靠 getDifference/peer 重建；salt/time_offset 为 0 靠连接刷新。
   切换窗口内只做转换不做新协商，且绝不双开同一 auth_key。
2. Blood 侧尚无固定 session 文件名/数据根约定，本文定
   `musegram.session.bin` + 独立数据根，需 Blood 主程序按此消费；
   config.json 里的 session 字符串与 api_hash 一并原样带入，
   登录路径用哪份凭据需在主程序侧定死，避免双份漂移。
3. 冻结受理无现成机制：Rust 无 freeze 开关，cutover 的 FREEZE_CMD
   需另行实现或人工停 shift/collectbot 受理；迁移本体约 1MB 数据、
   秒级完成，冻结时长主要由停机/启动/冒烟决定。
4. cloudflared 二进制不迁移：域名模式不受影响，隧道模式需重下校验。
5. 残留项：netease 目录缓存条目、5 个残留 assets 目录、speedlink
   secret.key 已复制标记；清理与否等观察期后按清单确认，不在本批删。
6. 旧 SQLite 合并逻辑中 alias/shift 有合成用例实测，其余 7 个规格为
   逐行移植未单独合成验证；生产无活旧库，风险只在恢复老备份场景。
7. 演练隔离目录含生产密钥副本（700 权限，约 284MB 含多份拷贝），
   阶段结束后应删除或按备份策略归档，不要长期留存。
