# musegram-panel — Panel 后端（Blood 转写阶段2：地基C + D1..D6，67/67）

从零写的 Blood 面板后端，与现行 Rust `panel.rs` 的鉴权与调用面逐字兼容，
不改生产、不读生产 secret。前端 7,475 行已原样迁入 `webapp/` 并由静态服务提供。

## 文件

- `main.blood` — HTTP 服务：67 路由注册、尾斜杠规范化、CORS、600MB body
  上限、JSON 约定、静态占位、鉴权门禁（401→403 admin→403 owner，配置每
  请求重读）、D1/D2 handler、配置原子落盘（tmp 先 chmod 600 再写+rename+
  per-path 锁）、auth/app 限流状态落盘、status 资源采样、logs 读取。
- `auth.blood` — initData 验签、两段 HMAC session、mg1 配对串、路径/CORS。
- `config.blood` — 配置解析与写回序列化：顶层字段有序 raw 保真（未知字段
  不丢）、规范化（updatedAt/publicBaseUrl 去尾斜杠/botToken trim/bindPort
  非法回 8787）、admins 条目 raw 保真。
- `catalog.blood` — 86 插件扁平命令清单，机械复制自 `src/core/catalog.blood`
  + `samples.blood`（两 package 无跨包依赖；core 变更须同步，测试断言
  86/25/61 与命令数 87 防漂移）。
- `logic.blood` — fallback 守卫、config 脱敏视图、query/前缀解析、危险命令、
  日志分级与脱敏、限流判定。
- `tpm.blood` — D3 TPM 14 端点：三态状态（assets/tpm/state.json 规范格式，
  与 .tpm 共用、保存按名合并进磁盘最新状态不互覆盖）、内置开关
  （assets/builtin/config.json，core 不可关）、全部安装跳过高危 16 个、
  插件源增删、legacy/信封清单解析与 sha256 校验、上传 .ts 校验存待编译
  目录（plugins-pending[-disabled]/，无动态 TS 加载，同 Rust 版语义）、
  全量更新与 SSE 进度、source-file 路径穿越白名单。
- `openlist.blood` — D4 OpenList 18 端点：本机直连探测（数据目录
  config.json + 纯 Blood SQLite 解析 setting_items token + /ping pong，
  默认 127.0.0.1:5244 免登录）/手动 token/账密登录、401 重登重试、
  回收站 .musegram-trash（按挂载点落位、30 天保留、过期清理）、
  签名预览/下载链、Range 206、zip 打包（deflate 1）、600MB 上传。
  传输走 curl 子进程（头走 0600 临时配置文件、体走临时文件）。
- `routes.blood` — 67 端点表、settings providers 16、panelAdapter 14。
- `schemas.blood` — 27 插件 PANEL_SCHEMAS，机械提取自 Rust
  `remote_{a,b,c}.rs`（core 变更须同步）。
- `store.blood` — Store `.jsonl` 读写语义、clean_patch、secret 脱敏。
- `settings.blood` — D6 settings 3 端点：16 providers + 14 panelAdapter
  文件映射、未安装不显示。
- `tools.blood` — D5 tools 13 端点：speedtest/ssh/sub/entities/
  sunremove/files/run，owner 门禁、危险确认、签名文件链。
- `static.blood` + `webapp/` — 前端静态服务：ETag/304、gzip、
  SPA fallback、app-manifest 版本单一来源。
- `panel_tests.blood` — 30 测试（向量独立生成 + D1..D6 纯逻辑）。
- `panel_d5d6_curl_test.py` — D5/D6/静态 curl 逐端点脚本（171 断言，
  假数据目录自建，不触碰生产）。
- `ENDPOINTS.md` — 67 端点逐条状态。

## 已实装（67/67）

- C（5）：`POST /api/auth/telegram`、`POST /api/auth/app`、`GET /api/health`、
  `GET /api/me`、`GET /api/app-token`（未生成时自动生成落盘，同现行）。
- D1（7）：`POST/DELETE /api/app-token`（轮换/撤销均换 sessionSecret，旧
  会话立即失效）、`GET/POST /api/admins`、`DELETE /api/admins/{userId}`、
  `GET/PUT /api/config`（botToken 脱敏、PUT 白名单、掩码 token 不写回）；
  另 sessionSecret 缺失/过短自动生成落盘、auth/app 按 IP 限流（10 分钟
  失败 5 次后 429）、fallback 隧道守卫（app-token GET/POST、admins 写、
  settings PUT、tools/ssh/passwd 禁用；config PUT 仅放行
  `{fallbackTunnelEnabled:false}`；app-token DELETE 同现行无守卫）。
- D2（7）：`GET /api/status`、`GET /api/logs`、`GET /api/help`、
  `GET /api/help/all`、`POST /api/help/run`、`GET /api/help/{command}`、
  `GET /api/plugins`。
- D3（14）：`GET /api/tpm/search`、`GET /api/tpm/builtin`、
  `GET /api/tpm/installed`、`POST /api/tpm/install|enable|disable|uninstall`
  （三态流转；全部安装跳过高危并列 skippedHighRisk；core 内置不可关/卸载）、
  `POST /api/tpm/update`、`GET /api/tpm/update/stream`（SSE 事件形状同现行）、
  `GET/POST /api/tpm/source`、`GET /api/tpm/source-file/{name}`、
  `POST /api/tpm/upload/inspect`、`POST /api/tpm/upload/install`
  （校验后存待编译目录并如实提示，状态记录 pendingState/sha256）。
  tpm item 新增 hasSettings（panelAdapter 且未安装时 false，未安装不显示
  配置入口，供前端/D6 门禁）。
- D4（18）：`POST /api/openlist/test`、`GET dirs|list|get|search`、
  `POST download-link|mkdir|rename|remove|move|copy`、
  `GET trash`、`POST trash/restore|purge|empty`、`PUT upload`、
  `GET preview|download`（签名或管理员二选一）。连接模式
  auto/local/manual、token 优先于账密、search 上游失败有界递归回退、
  move/copy 预检（源存在/同名 409/自身子树）后交上游跨挂载处理、
  remove 进回收站（同名时间戳后缀、trashEnabled 关时直删）、
  download-link paths 1-200 且禁根/回收站、单文件 Range 直下、
  目录/多选递归 zip（≤5000 文件/深≤32/跳回收站/重名加序号）。
- D5（13）：`GET tools/speedtest/status`、`GET tools/ssh/status`
  （只读 authorized_keys 公钥指纹，永不读私钥）、
  `POST tools/ssh/passwd`（fallback 守卫、密码经 0600 临时文件 stdin
  重定向给 chpasswd）、`GET tools/sub/status`、
  `POST tools/sub/restore`（tar 条目校验、停服换目录、失败回滚）、
  `GET tools/entities`、`GET tools/sunremove/groups|preview`、
  `POST tools/sunremove/run`、`POST tools/files/link|delete`、
  `GET tools/files/download`（30 分钟签名链或 owner session）、
  `POST tools/run`（白名单 speedtest/st/ssh/sub，危险子命令需
  confirm 二次确认）。全部 owner 门禁。
- D6（3）：`GET /api/settings`、`GET/PUT /api/settings/{id}`：
  16 providers schema/values/apply、14 panelAdapter 真实文件映射
  （aban/clean_member 写 panel_config 子对象、music 键加前缀）、
  27 插件 schema、clean_patch（掩码丢弃/钳制/select 回退/列表切分/
  截断）、secret values 脱敏、未安装插件不显示且 GET/PUT 404
  （openlist always_show 例外）、apply 写回 Store `.jsonl` 路径与
  生产一致。
- 前端静态：`webapp/` 原样迁入（app.js/styles.css/index.html/sw.js/
  logo，sha256 与生产构建一致），ETag/304、gzip、SPA fallback、
  index 版本哈希注入、`/app-manifest.json`。

## 模拟接口（接真实 MTProto 后替换，形状不变）

- `status` 的 mtproto/botRunning/uptimeSec：`runtime_status()` 占位，
  env 可注入 `PANEL_MTPROTO_CONNECTED` / `PANEL_BOT_RUNNING` /
  `PANEL_UPTIME_SEC`；资源（CPU/内存/磁盘/RSS/pid）、插件计数、workbench
  队列为真实读取。CPU percent 为 /proc/stat 累计均值（现行 500ms 采样，
  Blood 无 sleep 面）。
- `help/run`：校验（命令名/args/危险二次确认/404）同现行，执行为
  `run_command_simulated()`，响应带 `simulated:true`。
- `tools/entities`、`tools/sunremove/*`、`tools/run` 执行面：
  MTProto 模拟接口，响应带 `simulated:true`，假数据经
  `PANEL_ENTITIES_FILE` / `PANEL_SUNREMOVE_FILE` 注入；接真实
  MTProto 后替换，响应形状不变。

## 已知偏差

- auth/app 限流键取 X-Forwarded-For 首项（同现行隧道口径）；无头时用固定
  键 `direct`（pkg/http Request 无 peer IP 面），直连部署下所有无头请求
  共用一个限流桶。限流状态落盘配置文件旁 `.app-fails`（0600），重启不丢，
  比现行内存版更严。
- logs 行级脱敏为本批新增（配置 secret 精确替换 + mg1/Bearer/bot token
  形状），现行版无此处理；日志源与 journalctl 回退同现行，另
  `PANEL_LOG_FILE` / `PANEL_ROOT` / `PANEL_WORKBENCH_FILE` 为测试注入点。
- initData 过期与验签失败统一 `401 initData 校验失败`（现行过期文案不同）；
  JSON 解析失败文案无 serde 细节；方法不匹配 405 JSON（现行空体）。
- 前端无 embed 面，运行时从磁盘服务（`$PANEL_ROOT/assets/panel/webapp`
  生产布局，`PANEL_WEBAPP_DIR` 可注入）；webapp 缺失时回占位页。
- settings 未安装插件不显示/404（现行按 registry 显示，openlist
  always_show 例外）；secret 脱敏比现行更严（现行 adapter 部分
  secret 原样返回）；Store 写回 `.jsonl` 并 0600，builtin/tpm/openlist
  额外镜像 `.json` 供既有读取面。
- tools 插件 remote（未安装）时 404（现行 gate 只查 registry）；
  tools/run 危险子命令服务端二次确认（现行只靠前端弹窗，前端已传
  confirm）；sub restore 用 tar 子进程校验/解压（现行 tar crate），
  校验口径对齐；`PANEL_SSH_PASSWD_CMD` / `PANEL_SUB_*` /
  `PANEL_AUTO_UPDATE_FILE` 为测试注入点，默认行为同生产语义。
- OpenList：账密登录 token 现行内存缓存 10 分钟跨请求，Blood handler
  无跨请求内存，本批单请求内缓存（同请求多次上游只登录一次、不落盘），
  跨请求每请求登录一次；回收站过期清理现行另有启动 30 秒+每 24 小时
  定时器，Blood 面板无后台调度面，本批在 trash 列表时清理；
  上传/下载整包缓冲（同现行注记，600MB 上限实测 413），流式分片待
  http 流式面；传输走 curl 子进程（同 TPM），错误文案无 reqwest 细节；
  本机 token 读取用纯 Blood SQLite 解析替代现行 sqlite3 CLI（目标机
  未装 sqlite3 时现行本机模式失效，Blood 版无此依赖）；回收站同名
  冲突与还原冲突先改名再 move（现行 move 后 rename 在上游拒绝同名时
  失败、覆盖时丢文件），终态与现行意图一致；search 回退关键词小写为
  ASCII 口径（现行 Unicode）；zip 时间戳固定 1980、无 zip64（单文件
  /总量 >4GiB 溢出，现行 zip crate 支持）。配置读
  assets/panel/openlist.json、回收站 assets/panel/openlist-trash.json
  （PANEL_OPENLIST_FILE / PANEL_OPENLIST_TRASH_FILE / PANEL_TMP_DIR
  为测试注入点）。
- TPM 清单拉取/插件下载走 curl 子进程（Blood http.Client 层未接 panel；
  https 或 http://localhost|127.0.0.1 才放行，超时/大小上限同现行）；
  update/stream 为同步跑完后一次性回 SSE 文本（事件顺序/形状同现行，
  非增量推送，待 pkg/http 流式响应面）；TPM 写操作无全局单飞锁
  （保存层 per-path 锁 + 按名合并，极端并发下与现行 tpm_lock 有别）。
- catalog 副本中 sendlog 小写（Rust 注册名 sendLog），TPM 内置表按
  catalog 名对齐；远程插件 desc 随 catalog 副本为空，search 按名过滤为主。
- `std.crypto` 官方标注 unaudited，正式切换生产前需复核。

## 运行（VPS）

```
cd /root/blood-test/musegram-blood/src/panel
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood check
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood test
BLOOD_CC=/usr/bin/clang-19 /root/blood-test/blood-home/bin/blood build -o /root/blood-test/panel-d5d6-bin
PANEL_CONFIG=$PWD/config.example.json PANEL_PORT=18787 /root/blood-test/panel-d5d6-bin
```

默认端口 18787 避开生产 8787。D5/D6/静态 curl 脚本
`panel_d5d6_curl_test.py`（仓库内，VPS 副本
`/root/blood-test/panel_d5d6_curl_test.py`，171 断言全过：D5 门禁
矩阵、ssh 私钥不显示、sub restore 校验/替换、签名下载、危险确认、
16 providers 与 14 adapter 逐个 GET/PUT 写回、secret 脱敏往返、
未安装不显示、fallback 守卫、静态 ETag/gzip/manifest；假
HOME/PANEL_ROOT/Sub/OpenList 数据全部注入，不触碰生产）。
D4 curl 脚本在 VPS
`/root/blood-test/panel-d4-test/panel_d4_curl_test.py`（本地假 OpenList
`panel_d4_fake_openlist.py` 回放上游 API，116/118（2 项过时 D5/D6-501 断言现返回 200）：18 端点门禁
矩阵、本机/手动/账密三模式、401 重登、回收站全流程、签名/Range/zip、
600MB 上限 413；假数据目录经 MUSEGRAM_OPENLIST_DATA_DIR 注入，
不触碰生产 OpenList）；D3 脚本在 `/root/blood-test/panel-d3-test/`
（回归时 openlist 501 断言已过时，另 3 项 TPM 断言在 D3 二进制上
同样失败，属既有漂移）；D1/D2 脚本在
`/root/blood-test/panel-d1d2-test/curl_test.py`。
