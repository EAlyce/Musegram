# Panel 端点清单（67，方法展开）

来源：现行 Rust `panel.rs` router() 只读盘点（2027-01-01）。auth: public/admin/owner。
batch: C=地基C实装；D1=配置写回/admins/config/app-token 轮换（已实装）；D2=status/logs/help/plugins（已实装）；
D3=TPM（已实装）；D4=OpenList（已实装）；D5=tools(owner)（已实装）；D6=settings providers+panelAdapter（已实装）。累计 67/67，无 501 占位端点。

| # | 方法 | 路径 | 鉴权 | 批次 | 状态 |
|---|---|---|---|---|---|
| 1 | POST | `/api/auth/telegram` | public | C | 已实装 |
| 2 | POST | `/api/auth/app` | public | C | 已实装 |
| 3 | GET | `/api/health` | public | C | 已实装 |
| 4 | GET | `/api/me` | admin | C | 已实装 |
| 5 | GET | `/api/app-token` | owner | C | 已实装 |
| 6 | POST | `/api/app-token` | owner | D1 | 已实装 |
| 7 | DELETE | `/api/app-token` | owner | D1 | 已实装 |
| 8 | GET | `/api/status` | admin | D2 | 已实装 |
| 9 | GET | `/api/logs` | admin | D2 | 已实装 |
| 10 | GET | `/api/tpm/search` | admin | D3 | 已实装 |
| 11 | GET | `/api/tpm/builtin` | admin | D3 | 已实装 |
| 12 | GET | `/api/tpm/installed` | admin | D3 | 已实装 |
| 13 | POST | `/api/tpm/install` | admin | D3 | 已实装 |
| 14 | POST | `/api/tpm/enable` | admin | D3 | 已实装 |
| 15 | POST | `/api/tpm/disable` | admin | D3 | 已实装 |
| 16 | POST | `/api/tpm/uninstall` | admin | D3 | 已实装 |
| 17 | POST | `/api/tpm/update` | admin | D3 | 已实装 |
| 18 | GET | `/api/tpm/update/stream` | admin | D3 | 已实装 |
| 19 | GET | `/api/tpm/source` | admin | D3 | 已实装 |
| 20 | POST | `/api/tpm/source` | admin | D3 | 已实装 |
| 21 | GET | `/api/tpm/source-file/{name}` | admin | D3 | 已实装 |
| 22 | POST | `/api/tpm/upload/inspect` | admin | D3 | 已实装 |
| 23 | POST | `/api/tpm/upload/install` | admin | D3 | 已实装 |
| 24 | POST | `/api/openlist/test` | admin | D4 | 已实装 |
| 25 | GET | `/api/openlist/dirs` | admin | D4 | 已实装 |
| 26 | GET | `/api/openlist/list` | admin | D4 | 已实装 |
| 27 | GET | `/api/openlist/get` | admin | D4 | 已实装 |
| 28 | POST | `/api/openlist/download-link` | admin | D4 | 已实装 |
| 29 | GET | `/api/openlist/search` | admin | D4 | 已实装 |
| 30 | POST | `/api/openlist/mkdir` | admin | D4 | 已实装 |
| 31 | POST | `/api/openlist/rename` | admin | D4 | 已实装 |
| 32 | POST | `/api/openlist/remove` | admin | D4 | 已实装 |
| 33 | POST | `/api/openlist/move` | admin | D4 | 已实装 |
| 34 | POST | `/api/openlist/copy` | admin | D4 | 已实装 |
| 35 | GET | `/api/openlist/trash` | admin | D4 | 已实装 |
| 36 | POST | `/api/openlist/trash/restore` | admin | D4 | 已实装 |
| 37 | POST | `/api/openlist/trash/purge` | admin | D4 | 已实装 |
| 38 | POST | `/api/openlist/trash/empty` | admin | D4 | 已实装 |
| 39 | PUT | `/api/openlist/upload` | admin | D4 | 已实装 |
| 40 | GET | `/api/openlist/preview` | admin | D4 | 已实装 |
| 41 | GET | `/api/openlist/download` | admin | D4 | 已实装 |
| 42 | GET | `/api/help` | admin | D2 | 已实装 |
| 43 | GET | `/api/help/all` | admin | D2 | 已实装 |
| 44 | POST | `/api/help/run` | owner | D2 | 已实装 |
| 45 | GET | `/api/help/{command}` | admin | D2 | 已实装 |
| 46 | GET | `/api/plugins` | admin | D2 | 已实装 |
| 47 | GET | `/api/tools/speedtest/status` | owner | D5 | 已实装 |
| 48 | GET | `/api/tools/ssh/status` | owner | D5 | 已实装 |
| 49 | POST | `/api/tools/ssh/passwd` | owner | D5 | 已实装 |
| 50 | GET | `/api/tools/sub/status` | owner | D5 | 已实装 |
| 51 | POST | `/api/tools/sub/restore` | owner | D5 | 已实装 |
| 52 | GET | `/api/tools/entities` | owner | D5 | 已实装 |
| 53 | GET | `/api/tools/sunremove/groups` | owner | D5 | 已实装 |
| 54 | GET | `/api/tools/sunremove/preview` | owner | D5 | 已实装 |
| 55 | POST | `/api/tools/sunremove/run` | owner | D5 | 已实装 |
| 56 | POST | `/api/tools/files/link` | owner | D5 | 已实装 |
| 57 | POST | `/api/tools/files/delete` | owner | D5 | 已实装 |
| 58 | POST | `/api/tools/run` | owner | D5 | 已实装 |
| 59 | GET | `/api/tools/files/download` | owner | D5 | 已实装 |
| 60 | GET | `/api/settings` | admin | D6 | 已实装 |
| 61 | GET | `/api/settings/{id}` | admin | D6 | 已实装 |
| 62 | PUT | `/api/settings/{id}` | admin | D6 | 已实装 |
| 63 | GET | `/api/admins` | admin | D1 | 已实装 |
| 64 | POST | `/api/admins` | owner | D1 | 已实装 |
| 65 | DELETE | `/api/admins/{userId}` | owner | D1 | 已实装 |
| 66 | GET | `/api/config` | admin | D1 | 已实装 |
| 67 | PUT | `/api/config` | owner | D1 | 已实装 |

## 非 API

- `GET /`、`/index.html`、`/app.js`、`/styles.css`、`/sw.js`、`/logo-circle.png`、`/logo.png`：前端 7,475 行已原样迁入 `webapp/`（sha256 与生产构建一致），磁盘静态服务（生产布局 `$PANEL_ROOT/assets/panel/webapp`，`PANEL_WEBAPP_DIR` 可注入），ETag（内容 sha256）/304、gzip、SPA fallback、index 版本哈希 query + mg-shell meta 注入。
- `GET /app-manifest.json`：version（单一来源 `0.2.0`（仓库根 VERSION））+ index/app.js/styles.css/logo 的 size/sha256。
- `OPTIONS *` 及任意路径 OPTIONS：204 + CORS（同域任意端口/telegram.org/localhost）。

## settings providers（16，D6）

- `builtin-plugins` 内置插件（系统）
- `panel` Panel 本体（系统）
- `prefix` 命令前缀（系统）
- `status` Status 模板（系统）
- `alias` 命令别名（系统）
- `env` 运行环境（系统）
- `tpm` TPM 插件管理（系统）
- `workbench` 工作台队列（系统）
- `sudo` Sudo 用户（权限）
- `openlist` OpenList（插件配置，always_show）
- `loglevel` 日志等级（插件配置）
- `watchdog` 掉线看门狗（插件配置）
- `update` 框架更新（插件配置）
- `memory` 内存守护（插件配置）
- `kitt` K.I.T.T 触发器（插件配置）
- `sendLog` 发送日志（插件配置）

## 插件 panelAdapter（14，D6）

- `aban`
- `acron`
- `clean_member`
- `fbi`
- `gif`
- `google`
- `git`
- `pic_to_sticker`
- `keyword`
- `mode`
- `music`
- `name`
- `pmcaptcha`
- `checkin`

## 后续批次计划

1. ~~D1 配置写回~~ 已实装（2027-01-01）：原子写+0600、sessionSecret 自动生成、app-token POST/DELETE 轮换（含 session 失效）、admins 增删、config GET/PUT 脱敏白名单、auth/app IP 限流、fallback 守卫。
2. ~~D2 只读面~~ 已实装（2027-01-01）：status（真实 /proc 资源 + 模拟运行时接口）、logs（文件/journal 回退+脱敏）、help 全套、plugins 列表；help/run 为模拟执行，接真实 MTProto 后替换。
3. ~~D3 TPM~~ 已实装（2027-01-01）：三态状态文件（与 .tpm 共用、按名合并保存不互覆盖）、内置开关、全部安装跳过高危 16 个、源增删/legacy 清单 sha256 校验、上传 .ts 校验存待编译目录、update/update-stream SSE（同步收集事件后一次性回，增量推送待 http 流式面）、source-file 路径穿越白名单。
4. ~~D4 OpenList~~ 已实装（2027-01-01）：本机直连探测（数据目录 config.json+sqlite3 只读 token、/ping pong，默认 127.0.0.1:5244）/手动 token/账密登录（单请求内缓存）、401 重登重试、回收站 .musegram-trash 按挂载点落位+30 天保留（列表时清理过期，定时器待后台调度面）、签名下载/预览链（30 分钟）、Range 206 透传、zip 打包（deflate 1、paths≤200、收集≤5000/深≤32）、600MB 上传上限（整包缓冲，流式待 http 流式面）、路径穿越规范化、跨挂载 move/copy 预检后交上游。累计 51/67。
5. ~~D5 tools~~ 已实装（2027-01-01）：speedtest/ssh×2/sub×2/entities/sunremove×3/files×3/run 共 13 端点，owner 门禁、fallback 守卫（ssh/passwd）、危险子命令服务端二次确认、文件窗签名链（30 分钟 HMAC）、ssh 只读公钥指纹不读私钥、sub restore tar 校验+回滚。entities/sunremove/run 的 MTProto 面为模拟接口（`simulated:true`，假数据 env 注入）。累计 64/67。
6. ~~D6 settings~~ 已实装（2027-01-01）：16 providers schema/values/apply + 14 panelAdapter 真实文件映射、27 插件 schema 机械提取、clean_patch、secret 脱敏、未安装不显示（openlist always_show 例外）、Store `.jsonl` 写回路径与生产一致。累计 67/67。
7. ~~前端迁入~~ 已实装（2027-01-01）：7,475 行原样迁入 `webapp/`、版本哈希注入、ETag/gzip、SPA fallback、app-manifest。剩余：真机面板登录、隧道/域名 8443 反代联调、真实 MTProto 接入。

