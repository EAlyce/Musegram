# Musegram Panel API 盘点（Rust 转写依据）

> 来源：只读文本盘点 `src/utils/panel/*.ts`（19 个文件）与 `src/utils/panel/webapp/`（`index.html`、`app.js`、`styles.css`、`sw.js`）。服务端路由以 `httpServer.ts` 的 `handler()` + `routeApi()` 为准，webapp 调用已逐项核对，无服务端不存在的接口。
>
> **路由总数：API 67 条（method+path 计）**，另有非 API 路由：`OPTIONS /*`（CORS 预检）、`GET|HEAD /app-manifest.json`、静态文件/SPA 兜底 `/*`（见 §3.10）。下表 67 条与代码一一对应，Rust 版须全量保留路径、方法、JSON 字段名与错误形状 `{ "error": string }`。

## 1. 总览与通用约定

- 技术栈（现状）：Node 原生 `http`，无 Express；同进程服务 WebApp 静态资源 + JSON API + 一条 SSE。默认监听 `127.0.0.1:8787`（`bindHost`/`bindPort` 可配），公网入口靠 Cloudflare quick tunnel / localhost.run 备选隧道 / 自有 HTTPS 反代（见 §7）。
- 路径规范化：`routeApi` 先去掉尾部斜杠（`p = pathname.replace(/\/+$/, "") || "/"`），所以 `/api/me/` 等价 `/api/me`；但三条流式特殊路由（§3.3 的 preview/download、§3.5 的 files/download、§3.2 的 update/stream）在 `handler()` 里按原始 `pathname` 精确匹配，带尾斜杠会落到 `routeApi` 返回 404，Rust 版照此行为或统一都可，但须知现状。
- 请求体：JSON body 必须是对象（数组/标量报错 `JSON body must be an object`），默认上限 2 MB；例外：TPM 批量上传 120 MB、sub 恢复 512 MB 原始流、OpenList 上传流式不限（须带 `Content-Length`，缺失回 411）。
- 响应：JSON 一律 `Content-Type: application/json; charset=utf-8` + `Cache-Control: no-store`。未知 API 回 404 `{error: "未知 API: <METHOD> <path>", user: <session userId>}`（注意带 user 字段）；未捕获异常回 `err.status || 500` + `{error}`。写操作与失败请求记 `[PANEL] METHOD path -> status (ms)` 日志（不记 body/密钥），GET 成功不记。
- 鉴权分级（下表「权限」列）：
  - `公开`：无鉴权。
  - `管理员`：有效 session 且是 owner 或 `admins` 名单成员（每请求复查，见 §2）。
  - `Owner`：管理员之上再要求 owner 本人。
  - `签名/管理员`、`签名/Owner`：短时 HMAC 签名链接或对应 session 二选一（见 §2.4）。
- ⚠️ 权限现状要点（转写须原样保留，除非另行决策）：TPM 安装/卸载/上传、OpenList 全部写操作、设置项 PUT（含 sudo、env、panel 本体等系统 provider）都只需**管理员**而非 owner；只有 App Token、面板运行指令、插件工具、管理员增删、Panel 配置 PUT 是 Owner 级。面板 bot 的重启确认同样是管理员可触发（见 §6）。

## 2. Auth 机制

### 2.1 Telegram Mini App initData 登录

`POST /api/auth/telegram {initData}`：

- 前置：`enabled=false` 回 503「Panel 未启用」；无 botToken 回 503「未配置 Bot Token」。
- 校验（`auth.ts: validateWebAppInitData`，官方算法）：`hash`/`auth_date`/`user` 任一参数重复即拒绝；去掉 `hash` 后其余 `key=value` 排序 `\n` 连接为 data-check-string；`secret = HMAC_SHA256(key="WebAppData", botToken)`，`calc = HMAC_SHA256(secret, dataCheckString)` hex，常量时间比较；`auth_date` 距今须在 `[-60s, 86400s]` 内；解析 `user.id/username/first_name`。
- 通过后查管理员门（owner 或 admins），非管理员 403「你不是 Panel 管理员」。
- 签发 session token（12 小时），回 `{token, user:{id, username, firstName, isOwner}, exp}`（exp 为 ms epoch）。
- webapp 侧：取 `Telegram.WebApp.initData`，无则取 URL 参数 `tgWebAppData`；token 存 `localStorage["panel_token"]`，启动先用存量 token 调 `/api/me`（有首页缓存时乐观打开、后台校验，401 清 token 刷新）；APK 通过 URL fragment `#panel_token=...` 交接 token（不发服务器，读后清 hash）。

### 2.2 App（APK）配对 Token 登录

- 配对密钥 `appTokenSecret`：32 字节随机 base64url。展示给用户的配对串格式 `mg1.<b64url(iv)>.<b64url(AES-256-GCM密文+tag)>`，明文 JSON `{v:1, u:publicBaseUrl, s:secret}`，密钥为固定值 `SHA256("musegram-app-pairing-v1")`、IV 12 字节随机。⚠️ 固定密钥意味着配对串只是编码混淆、不是加密保密；Rust 版为兼容已发出的配对串必须逐字节复刻此格式（key 派生、iv/tag 拼接顺序）。
- `POST /api/auth/app {token}`：接受配对串或裸 secret，常量时间比较；按 IP 限流，10 分钟内失败 5 次后回 429；未启用/未生成回 503；成功签发 **30 天** session（userId=owner，username=`app`，firstName=`Musegram App`），回 `{token, exp}`。owner 未知（MTProto 未连）回 503。
- 管理（Owner 级，`/api/app-token`）：`GET` 查看——**无密钥时自动生成**（有副作用）；`POST` 轮换新密钥**并轮换 `sessionSecret`**（所有已发 session 立即失效，包括当前请求这条）；`DELETE` 清空密钥并同样轮换 `sessionSecret`。回 `{configured, pairingToken, publicBaseUrl, createdAt}`，DELETE 回 `{configured:false}`。备选隧道期间 GET/POST 被禁（403，见 §2.5），DELETE 不禁。

### 2.3 Session Token 与每请求门禁

- 格式：`<b64url(JSON{uid,u,n,exp})>.<b64url(HMAC_SHA256(sessionSecret, payload段))>`，无 header、无 alg，类 JWT 两段式。`sessionSecret` 为 32 字节随机 hex，存 panel config（文件 600），长度 <24 时自动重生成。
- `requireSession`：解析 `Authorization: Bearer <token>`（大小写不敏感），验签+过期后，再调 `isPanelAdminUser(userId)`：owner（MTProto `getMe` 的 id，缓存 60 秒）或 `admins[]` 命中才放行；无/坏/过期 token 回 401「未登录或会话已过期」，非管理员回 403。无 cookie、无 refresh、无吊销表——吊销靠轮换 `sessionSecret`（App Token 轮换/撤销时）或把管理员移出名单（下个请求即失效）。
- CORS 允许头里声明了 `X-Telegram-Init-Data`，但服务端从不读它，纯摆设。

### 2.4 签名直链（媒体/下载/结果文件）

`<img>/<video>` 与系统下载器带不了 Authorization 头，故发 30 分钟 HMAC 链接，密钥同 `sessionSecret`，常量时间比较：

- OpenList：`sig = HMAC_SHA256(sessionSecret, "openlist-<preview|download>\n<path1>\n<path2>...\n<exp>")` hex，URL `/api/openlist/<purpose>?path=...&path=...&exp=<ms>&sig=<hex>`。purpose 与完整路径列表、过期时间全绑定，preview 链不能当 download 用、不能改路径。无签名时回退 session（管理员即可）。
- 结果文件：`sig = HMAC_SHA256(sessionSecret, "result-file\n<id>\n<exp>")`，URL `/api/tools/files/download?id=&exp=&sig=`。无签名时回退 session 且须 **Owner**；失败统一 404「文件不存在或链接已过期」（不区分无权/不存在）。

### 2.5 备选隧道（fallback）敏感操作守卫

当隧道处于 localhost.run 备选状态（`isFallbackTunnelActive()`），以下操作回 403（文案含关闭命令 `.panel tunnel fallback off`）：`GET|POST /api/app-token`、`PUT /api/settings/:id`、`POST /api/admins`、`DELETE /api/admins/:id`、`POST /api/tools/ssh/passwd`、`PUT /api/config`（唯一例外：body 恰为 `{fallbackTunnelEnabled:false}` 时放行，用于关备选）。其余接口（含 TPM 安装、OpenList 写、help/run）备选期间照常可用。

### 2.6 CORS

`corsHeaders(req)`：无 `Origin` 头则不发任何 CORS 头。Origin 的 host 与请求 `Host` 相同、或 hostname 为 `telegram.org`/`*.telegram.org`/`localhost`/`127.0.0.1`（任意 scheme/端口）时，回显该 Origin 并发：

```
Access-Control-Allow-Origin: <origin>
Access-Control-Allow-Headers: Content-Type, Authorization, X-Telegram-Init-Data
Access-Control-Allow-Methods: GET,POST,PUT,DELETE,OPTIONS
Vary: Origin
```

无 `Access-Control-Allow-Credentials`、无 `Max-Age`。`OPTIONS /*` 一律 204（不合规 Origin 则无 CORS 头、浏览器侧拦截）。JSON 响应与 SSE 响应带 CORS 头；静态文件、OpenList 流、结果文件下载**不带** CORS 头。

## 3. 全部 HTTP 路由（67 条 API）

### 3.1 Auth / 状态 / 日志（9 条）

| # | Method + Path | 权限 | 入参 | 返回 / 说明 |
|---|---|---|---|---|
| 1 | `POST /api/auth/telegram` | 公开 | `{initData}` | `{token,user:{id,username,firstName,isOwner},exp}`，12h session（§2.1） |
| 2 | `POST /api/auth/app` | 公开（IP 限流） | `{token}` 配对串或裸 secret | `{token,exp}`，30 天 owner session（§2.2） |
| 3 | `GET /api/health` | 公开 | — | `{ok:true,enabled,name}`；隧道健康探针打此接口 |
| 4 | `GET /api/me` | 管理员 | — | `{id,username,firstName,isOwner,exp}` |
| 5 | `GET /api/app-token` | Owner，备选禁 | — | 无密钥自动生成；`{configured,pairingToken,publicBaseUrl,createdAt}` |
| 6 | `POST /api/app-token` | Owner，备选禁 | `{}` | 轮换密钥+sessionSecret；同上返回 |
| 7 | `DELETE /api/app-token` | Owner | — | 清空密钥+轮换 sessionSecret；`{configured:false}` |
| 8 | `GET /api/status` | 管理员 | `?manual=1` 强制 MTProto 探活 | 状态快照（见下） |
| 9 | `GET /api/logs` | 管理员 | `?limit=300&level=ALL&q=` | 合并日志 `{file,lines:[{level,text}],counts}` |

`/api/status` 快照字段（`PanelStatusSnapshot`）：`enabled, botConfigured, botRunning, httpRunning, publicBaseUrl, bind("host:port"), adminCount(admins+owner), ownerId, version, pluginCount, commandCount, builtinCount, prefixes[], menuButtonBound, menuButtonUrl, menuButtonError?, displayName, uptimeSec, botUsername, mtproto{connected,label}, resources, workbench[], workbenchFloodWait, tunnelKind("cloudflare"|"fallback"|null), fallbackTunnelEnabled`。

- `mtproto`：`getMe` 探活 3 秒超时，自动刷新走 30 秒缓存，`manual=1` 强制；label 为「✅ 已连接」/「❌ 探活失败」/「未知」。
- `resources`（`systemResources.ts`，每次现场采样 500ms 窗口）：`cpu{percent,cores}`（全核总和口径）、`memory/disk{percent,used,total}`（内存 Linux 用 MemAvailable，硬盘用 statfs 且 percent 与 `df` 同口径）、`process{cpuPercent,rss,heapUsed,heapTotal,memoryPercent,pid,uptimeSec}`、`sampledAt`。webapp 首页可见时每 10 秒轮询此接口。
- `workbench`：工作台队列中 queued/running/paused 前 50 条，映射 `{id,lane,label,status,bucket(Running/Pending/Waiting/Paused),nextRunAt,priority(aging 后),needsHuman,error}`。

### 3.2 插件商城 TPM（14 条，含 SSE）

服务层 `tpmService.ts`：所有写操作走单飞串行锁；安装/启用/卸载走**增量**加载/卸载单插件（失败才安排 600ms 后全量 `loadPlugins` 兜底），不重启面板/隧道；带自动副作用（auto）插件安装后落 `plugins-disabled/` 默认不启用，须显式 enable。插件目录状态机三态：未安装 → 已安装·未启用 → 已启用。

| # | Method + Path | 权限 | 入参 | 返回 / 说明 |
|---|---|---|---|---|
| 10 | `GET /api/tpm/search` | 管理员 | `?q=` 关键词（名/描述） | `{total,installed,localOnly,remoteOnly,thirdParty,items[],customSource,origin,sources[]}`；按源分组不混排，item 见 `TpmRemotePlugin`（name,url,desc,status:installed/local/remote/disabled,auto,autoKinds,lazy,loaded,source,sourceId,sourceName,author,permissions,conflictWithOfficial,minMusegramVersion,localVersion,remoteVersion,thirdParty,hasUpdate）；sources 为源标签页（官方在前、本地第三方垫底） |
| 11 | `GET /api/tpm/builtin` | 管理员 | — | `{count,items[]}` 内置插件只读清单（name,label,desc,commands,core,selfUse,auto,enabled）；开关在设置「内置插件」 |
| 12 | `GET /api/tpm/installed` | 管理员 | `?verbose=1` 带 fileSize | `{count,items[]}`（含已禁用；重建 assets/tpm/plugins.json 记录） |
| 13 | `POST /api/tpm/install` | 管理员 | `{names:[...]}` 或 `{name}`；`names:["all"]` 装全部 | `{ok[],failed[{name,error}],details[],skippedHighRisk[]}`；all 时跳过高危插件并列出；单装即更新（webapp 更新按钮也打此接口）；缺 names 回 400 |
| 14 | `POST /api/tpm/enable` | 管理员 | `{names}`/`{name}` | `{ok,failed}`；移回 plugins/ 并增量加载 |
| 15 | `POST /api/tpm/disable` | 管理员 | 同上 | `{ok,failed}`；先增量卸载再移入 plugins-disabled/，文件保留 |
| 16 | `POST /api/tpm/uninstall` | 管理员 | `{names}`；`["all"]` 卸全部已启用 | `{ok,failed,details[]}`；官方移回 plugins-available、第三方移入 backups（details 含 movedTo），配置不动；缺 names 回 400 |
| 17 | `POST /api/tpm/update` | 管理员 | `{}` | 同步版全量更新 `{updated,unchanged,failed,details,thirdParty}` |
| 18 | `GET /api/tpm/update/stream` | 管理员 | — | SSE：`event: connected` → 多条 `event: progress`（data `{type:start/checking/updated/unchanged/failed,name,total,version?,backupPath?,error?}`）→ `event: done` 或 `event: error`；连接即触发全量更新（与 #17 同一实现，进度经 EventEmitter 广播） |
| 19 | `GET /api/tpm/source` | 管理员 | — | `{official,custom,sources[]}`（source: id,name,author,homepage,description,url,official,legacy,formatVersion,pluginCount,error,warnings） |
| 20 | `POST /api/tpm/source` | 管理员 | `{url}` 添加 / `{action:"remove",id\|url}` 移除单个 / `{url:null\|""}` 清空全部第三方源 | 返回同 #19；添加前拉取并校验清单（fetchAndValidateSource） |
| 21 | `GET /api/tpm/source-file/:name` | 管理员 | 路径段插件名（仅 `[a-zA-Z0-9_-]`） | `{name,content,size}`；只读 `plugins/<name>.ts`（已启用目录），不存在报错 |
| 22 | `POST /api/tpm/upload/inspect` | 管理员 | `{files:[{fileName,content}]}`，≤50 个、单文件 ≤2MB（webapp 侧先拦超限），body 上限 120MB | `{count,installable,items[]}` 候选检测（形态/版本/命令/auto/冲突/批内重名与命令冲突），不写盘 |
| 23 | `POST /api/tpm/upload/install` | 管理员 | 同上 | `{ok,failed,details}`；逐个安装、覆盖前备份、auto 落禁用目录；webapp 逐文件单发以显示进度 |

### 3.3 OpenList（18 条，含 2 条流式）

服务层 `openlistService.ts`，配置见 §5.3。通用：路径统一规范化（前导 `/`、剔除 `.`/`..` 段、截 500 字）；条目形状 `{name,path,isDir,size,modified,thumb?}`。

| # | Method + Path | 权限 | 入参 | 返回 / 说明 |
|---|---|---|---|---|
| 24 | `POST /api/openlist/test` | 管理员 | `{}` | `{ok,message,username,defaultPath,authMode:local/token/password}`；验 `/api/me` + 默认路径可列 |
| 25 | `GET /api/openlist/dirs` | 管理员 | `?path=`（缺省默认路径） | `{path,parent,dirs[{name,path}]}` 仅目录，目录选择器用 |
| 26 | `GET /api/openlist/list` | 管理员 | `?path=&page=&per_page=&refresh=1` | `{path,parent,entries[],total,page,perPage}`；page≥1、perPage 缺省 200 上限 500 |
| 27 | `GET /api/openlist/get` | 管理员 | `?path=` | `{entry,parent,previewUrl(目录为 null),downloadUrl,downloadName}`；后三者为 30 分钟签名链（§2.4） |
| 28 | `POST /api/openlist/download-link` | 管理员 | `{paths:[...]}` ≤200 项，禁根目录/回收站内 | `{url,name,count,packed}`；单文件直下，单目录/多选打包 zip |
| 29 | `GET /api/openlist/search` | 管理员 | `?parent=&keyword=&scope=0/1/2&page=&per_page=` | `{parent,keyword,entries,total,page,perPage}`；上游无搜索索引时回退有界递归列目录（≤200 目录、深 ≤6） |
| 30 | `POST /api/openlist/mkdir` | 管理员 | `{path,name}` | `{ok,path}`；name 单段校验，禁建 `.musegram-trash` |
| 31 | `POST /api/openlist/rename` | 管理员 | `{path,name}` | `{ok,path,name}`；禁根目录、回收站内、改名为回收站名 |
| 32 | `POST /api/openlist/remove` | 管理员 | `{dir,names[]}` ≤100 | `{ok,trashed[],removed[],failed[],trashEnabled,trashRetentionDays}`；默认移入各挂载 `.musegram-trash` 并记回收站账，关回收站则彻底删 |
| 33 | `POST /api/openlist/move` | 管理员 | `{srcDir,dstDir,names[]}` ≤100 | `{ok,srcDir,dstDir,names}`；预检源存在/不移入自身子树/目标无同名，任一冲突整批不动 |
| 34 | `POST /api/openlist/copy` | 管理员 | 同上 | 同上（copy 语义） |
| 35 | `GET /api/openlist/trash` | 管理员 | — | `{entries[]（含 remainingDays）,total,trashEnabled,trashRetentionDays}`；读时先自动清理过期 |
| 36 | `POST /api/openlist/trash/restore` | 管理员 | `{id}` | `{ok,path,name,renamed}`；原目录不存在则逐级重建，同名自动加时间戳改名 |
| 37 | `POST /api/openlist/trash/purge` | 管理员 | `{id}` | `{ok}` 彻底删除单项 |
| 38 | `POST /api/openlist/trash/empty` | 管理员 | `{}` | `{ok,purged,failed[]}` |
| 39 | `PUT /api/openlist/upload` | 管理员 | `?dir=&name=`，原始文件流，须 `Content-Length` | `{ok,path,size}`；流式直通上游不落内存；失败时排空请求体（≤3s）以便错误 JSON 能送达 |
| 40 | `GET /api/openlist/preview` | 签名/管理员 | `?path=&exp=&sig=`，支持 `Range` | 流式 inline 预览，MIME 按扩展名表（图/视频/音频/pdf/文本类），`Cache-Control: private, no-store`，透传 200/206 与 Content-Range；目录不可预览 |
| 41 | `GET /api/openlist/download` | 签名/管理员 | `?path=&path=&exp=&sig=`，单文件支持 `Range` | 单文件 attachment 直流；目录/多选流式 zip（deflate level 1，≤5000 文件、深 ≤32、跳过回收站目录、同名加 `(n)`），文件名 RFC5987 UTF-8 |

上游 OpenList API 映射（Rust 版照此对接）：`POST /api/auth/login`、`GET /api/me`、`POST /api/fs/list|get|search|mkdir|rename|move|copy|remove`、`PUT /api/fs/put`（头 `Authorization`、`File-Path: encodeURIComponent(全路径)`、`As-Task: false`），下载先 `fs/get` 取 `raw_url` 再转发流（token 与签名 URL 不下发浏览器），无 raw_url 时拼 `<base>/d<逐段编码路径>`。鉴权头为裸 token（无 Bearer 前缀）。401 时：手动账密模式重新登录一次重试；本机直连模式重读本地 token 重试。上传流已消费不可重试，401 直接报错提示重选文件（登录模式上传前先 `/api/me` 预检刷新 token）。

连接模式三档（配置 `connectionMode`）：`auto`（本机优先、手动兜底，默认）/ `local`（强制本机）/ `manual`（强制手动）。本机直连：探测候选数据目录（env `MUSEGRAM_OPENLIST_DATA_DIR`/`OPENLIST_DATA_DIR`、`/opt/openlist/data`、`/usr/local/openlist/data`、`/etc/openlist/data`、`/opt/alist/data`、`/root/openlist/data`、`~/openlist/data`、`<cwd>/openlist/data`），读其 `config.json`（scheme.http_port 缺省 5244、database 须 sqlite3、table_prefix 缺省 `x_`）与 sqlite `setting_items` 表 key=`token` 的静态管理员 token，`GET http://127.0.0.1:<port>/ping` 回 `pong` 才算数；探测缓存 30 秒，token 不落 Musegram 配置。手动模式：填了 Token 优先用 Token，否则账密登录（登录 token 缓存 10 分钟，缓存键为 base+账密的 sha256）。

回收站：记录存 `assets/panel/openlist-trash.json`（600），条目 `{id(uuid),name,originalPath,trashPath,isDir,size,deletedAt,expiresAt}`；回收站目录按挂载取首段 `/<mount>/.musegram-trash`（根目录文件为 `/.musegram-trash`）；保留天数缺省 30（1–365），HTTP 服务启动 30 秒后及此后每 24 小时自动清理过期（未配置 OpenList 时静默跳过，文件已不存在的记录直接丢弃）。

### 3.4 帮助 / 已加载插件（5 条）

服务层 `helpService.ts`。webapp 无独立帮助页：商城卡片展开即指令帮助（`/api/help/all`），无设置页的插件指令旁有「运行」按钮。

| # | Method + Path | 权限 | 入参 | 返回 / 说明 |
|---|---|---|---|---|
| 42 | `GET /api/help` | 管理员 | — | `{version,prefixes,commandCount,pluginCount,systemPluginCount,userPluginCount,basicCommands[],modules[{name,commands}]}` |
| 43 | `GET /api/help/all` | 管理员 | — | `{version,prefix,groups[]}`；每组 `{name,isBuiltin,label,description,notes,commands[{name,usage,argsHint,display,help,needsArgs,dangerous}],hasCron,hasSettings,settingsId?}`，内置在前 |
| 44 | `POST /api/help/run` | **Owner** | `{command,args,confirm}` | `{command,text,result,messageId,files[]}`；以主人账号执行指令（见下），files 为结果文件元数据（§3.5） |
| 45 | `GET /api/help/:command` | 管理员 | 路径段命令名 | `{command,aliases,description,handlers,hasCron,pluginName,isSystem}`；不存在 404。注意须在 `/api/help/all` 之后匹配 |
| 46 | `GET /api/plugins` | 管理员 | — | `{items:[{name,commands,description,isSystem,hasSettings,hasCron}]}` 已加载插件（系统在前）；webapp 别名编辑器用它选目标命令 |

`help/run` 校验：命令名 `^[a-z0-9_]+$` 且存在于注册表；args ≤500 字、禁换行；危险指令（命令名在内置危险集 exec/restart/update/switch/tpm/ban/sb/kick/mute/clean/clean_member/sunremove/autodel/sudo/sure/panel/prefix/alias/sendlog/bf/debug/loglevel/watchdog，或用法行命中危险词 删除/卸载/封禁/…/delete/remove/ban/kick/mute/clean/purge 等）须 `confirm:true`，否则 400「危险指令需要二次确认」。执行走 `executeCommandFromPanel("<prefix><command> <args>")`，默认超时由 pluginManager 定（tools/run 传 600 秒）。

### 3.5 插件工具（13 条，全部 Owner）

服务层 `pluginToolsService.ts`，为 speedtest/ssh/sub/sunremove 四个插件的可视化设置页供数；动作本身仍跑插件原指令（#57）保证语义一致。门禁两层：全部 Owner；且 `speedtest|ssh|sub|sunremove` 段接口在对应插件未加载时回 404「插件 X 未安装」（entities/files 为通用接口不绑插件）。

| # | Method + Path | 入参 | 返回 / 说明 |
|---|---|---|---|
| 47 | `GET /api/tools/speedtest/status` | — | `{cliInstalled,cliVersion,systemCli}`（查 assets/speedtest/speedtest 与 PATH） |
| 48 | `GET /api/tools/ssh/status` | — | `{service,port,passwordAuth,pubkeyAuth,permitRootLogin,keys[{type,comment,fingerprint}],bannedCount}`（sshd -T、systemctl、~/.ssh/authorized_keys+ssh-keygen 指纹、fail2ban） |
| 49 | `POST /api/tools/ssh/passwd` | `{password}`；备选隧道禁 | `{ok}`；Linux root 下 `chpasswd` stdin 改 root 密码，≥8 位、禁换行冒号，密码不进 argv/日志/TG |
| 50 | `GET /api/tools/sub/status` | — | `{mode:node/docker/none,version,frontend(3001 状态码),backend(3000),autoupdate,dataSize,dataExists,dockerInstalled}` |
| 51 | `POST /api/tools/sub/restore` | 原始 .tgz 流 ≤512MB | `{ok}`；校验条目全在 `sub-store-data/` 下、无链接/特殊文件、解压 ≤2GB，停服务→换数据目录→起服务，失败回滚旧数据 |
| 52 | `GET /api/tools/entities` | `?kind=chats/groups/channels/users` | `{items[{value,label,kind,badge,sub}]}` 账号对话列表（前 500，缓存 60 秒），供 pickSource 点选 |
| 53 | `GET /api/tools/sunremove/groups` | — | `{items[{id,title,kind,admin,creator,members}]}` 仅列有封禁管理权限（创建者或 adminRights.banUsers）的超级群/频道 |
| 54 | `GET /api/tools/sunremove/preview` | `?chatId=` | `{count,items[{id,name,username}]（前 200）,truncated}`；被自己踢掉的用户名单，服务端复查权限 |
| 55 | `POST /api/tools/sunremove/run` | `{chatId}` | `{count,failed,total}` 逐个 EditBanned 解除 |
| 56 | `POST /api/tools/files/link` | `{id}` | `{url,name}` 结果文件 30 分钟签名下载链；不存在 404 |
| 57 | `POST /api/tools/files/delete` | `{id}` | `{ok}` 删面板侧结果文件；不存在 404 |
| 58 | `POST /api/tools/run` | `{command:speedtest/st/ssh/sub,args,confirm}` | 同 #44（超时 600 秒）；命令白名单外 400，插件未装 404 |
| 59 | `GET /api/tools/files/download` | 签名/Owner，`?id=&exp=&sig=` | attachment 流（application/octet-stream，RFC5987 文件名） |

结果文件机制：面板跑指令后，收集收藏夹中该指令之后带媒体的消息（轮询 3 轮×500ms，取最近 30 条），下载到 `temp/panel-results/`（目录 700，单文件 ≤512MB），文件名为 `<id>__<原名>`，id 为时间 base36+随机 hex；元数据 `{id,name,size,mtime,mime,caption}` 随 #44/#58 返回，webapp 弹文件窗（下载/分享/删除）。id 解析严格校验字符集与 realpath 在目录内，防穿越。

### 3.6 设置（3 条）

| # | Method + Path | 权限 | 入参 | 返回 / 说明 |
|---|---|---|---|---|
| 60 | `GET /api/settings` | 管理员 | — | `{items:[{id,title,description,category}]}` 仅可见 provider（§5.1） |
| 61 | `GET /api/settings/:id` | 管理员 | 路径段 provider id | `{id,title,description,category,schema[],values{}}`；不可见/不存在 404；secret 字段值脱敏为 `••••••••` |
| 62 | `PUT /api/settings/:id` | 管理员，备选禁 | patch 对象（字段值或动作约定，§5.2） | `{ok:true,values}` 回写后快照值（同样脱敏）；不可见 404 |

### 3.7 管理员与 Panel 配置（5 条）

| # | Method + Path | 权限 | 入参 | 返回 / 说明 |
|---|---|---|---|---|
| 63 | `GET /api/admins` | 管理员 | — | `{ownerId,admins:[{userId,note?,addedAt}]}` |
| 64 | `POST /api/admins` | Owner，备选禁 | `{userId,note?}` | `{admins}`；userId 须正数，重复添加幂等 |
| 65 | `DELETE /api/admins/:userId` | Owner，备选禁 | 路径段 userId | `{admins}` |
| 66 | `GET /api/config` | 管理员 | — | `{enabled,botToken(脱敏 id:••••••••),publicBaseUrl,bindHost,bindPort,displayName,adminCount,updatedAt,tunnelMode,tunnelUrl,tunnelRunning,tunnelCurrentUrl,tunnelKind,fallbackTunnelEnabled}` |
| 67 | `PUT /api/config` | Owner（备选时仅放行关备选） | PanelConfig 部分字段；botToken 含 `••••` 时忽略该字段 | 同 #66（无 adminCount/updatedAt）；写后立即 `applyPanelRuntimeFromConfig()` 热应用（启停 HTTP/bot/隧道/菜单按钮） |

注意 #67 是把 body 直接 spread 进配置（`updatePanelConfig(body)`），无字段白名单——理论上可写 `sessionSecret`/`admins`/`appTokenSecret` 等任意 PanelConfig 字段。Rust 版应加白名单，但须知现状与 webapp 实际只用它读状态（webapp 改 panel 配置走设置 provider `panel` 的 PUT，见 §5.3）。

### 3.8 非 API 路由

| Method + Path | 权限 | 说明 |
|---|---|---|
| `OPTIONS /*` | 公开 | CORS 预检，204（§2.6） |
| `GET\|HEAD /app-manifest.json` | 公开 | APK 乐观缓存清单 `{version,files:[{path,size,sha256}]}`（index.html 按渲染后字节算 sha，另含 app.js/styles.css/logo-circle.png）；强 ETag，If-None-Match 命中回 304；webapp 每 45 秒轮询比对 shell 签名自动刷新 |
| `GET /*`（实际任意 method 落入） | 公开 | 静态文件：`/`→index.html，`/logo.png` 与 `/logo-circle.png` 取 cwd 下 logo-circle.png/musegram.png（`public, max-age=3600`），其余按 webapp 目录安全拼接（防穿越）；不存在且非 `/api*` 时 SPA 兜底回 index.html，`/api*` 未知回 JSON 404 |

静态细节：MIME 表 html/js/css/png/jpg/jpeg/webp/svg/json/ico/woff2；index.html 每请求渲染——把 app.js/styles.css 引用改写为 `?v=<版本>-<内容sha前12>` 并注入 `<meta name="mg-shell" content="<版本>\|<app.js sha>\|<styles.css sha>">`；index.html 与 sw.js `no-store`，其余 `no-cache, must-revalidate` + 内容 sha 强 ETag（304）；html/js/css 且 >1KB 且客户端接受 gzip 时 gzip（内存缓存按 mtime/size 或 ETag）。Service Worker（`musegram-shell-v23`）缓存 shell 五件套、网络优先、API 与 manifest 永不缓存，ETag 变化通知页面刷新；APK 内不注册 SW（原生缓存）。

## 4. Panel 配置（configStore）

文件 `assets/panel/config.json`（lowdb，目录 700/文件 600；lowdb 实际落盘为 `.jsonl` 的细节见 openlistService 注释），字段与默认值：

```jsonc
{
  "enabled": false,               // 总开关，关则 bot+HTTP+隧道全停并清菜单按钮
  "botToken": "",                 // 面板 bot token
  "publicBaseUrl": "",            // 公网 HTTPS（去尾斜杠）
  "bindHost": "127.0.0.1",
  "bindPort": 8787,
  "sessionSecret": "<自动生成>",   // HMAC 密钥，<24 字自动重生成
  "admins": [],                   // [{userId,note?,addedAt}]
  "displayName": "Musegram Panel",
  "updatedAt": 0,
  "tunnelMode": "auto",           // auto|manual|cloudflare|off
  "tunnelUrl": "",                // 最近隧道 URL（只读回写）
  "botUsername": "", "botId": 0,  // 自动申请的 bot
  "provisionedAt": 0, "lastProvisionAttemptAt": 0,
  "replyKeyboardVersion": 0,
  "appTokenSecret": "",           // 空=App 登录禁用
  "appTokenCreatedAt": 0,
  "fallbackTunnelEnabled": false  // localhost.run 备选隧道开关，缺省关
}
```

写入时规范化：botToken trim、publicBaseUrl trim 去尾斜杠、bindPort 非法回 8787、updatedAt 刷新。token 脱敏展示 `maskToken`：未设 `(未设置)`，<12 字 `***`，否则 `<botId>:••••••••`。

## 5. 设置项体系

### 5.1 注册与可见性

- Provider 形状：`{id,title,description?,category?,alwaysShow?,getSchema(),getValues(),setValues(patch)}`，插件经 `registerPanelSettings` 注册（`@utils/panel` 导出）；框架另有两路自动注册：内置 provider（§5.3，16 个）与插件 adapter（`getPluginPanelAdapters()`，随插件增量加载/卸载 diff 同步）。Rust 版插件体系未定前，adapter 清单以运行时插件为准；webapp 已为这些插件 id 写了定制编辑器：`alias`、`prefix`、`sudo`、`status`（内置）与 `speedtest`、`ssh`、`sub`、`sunremove`、`workbench`（内置）、`shift`、`name`（插件 adapter，name 带实时预览卡），其余走通用 schema 渲染。
- 可见性谓词（列表与单项 GET/PUT 共用，防直链读写隐藏项）：`category==="系统"` 或 `alwaysShow` 恒可见；其余仅当同 id 插件已加载才可见。推论：`sudo`（category 权限）、`loglevel`、`watchdog`、`update`、`memory`、`kitt`、`sendLog`（category 插件配置）须对应插件加载后才出现；`openlist` 靠 alwaysShow 恒显。
- webapp 设置列表按 category 分组（系统→插件配置→权限→其他），并在前端追加两个伪入口：系统组「日志」（`__logs__`）、权限组「管理员」（`__admins__`），不对应 provider。

### 5.2 Schema 字段类型与写入约定

字段类型（`PanelFieldType`）：`section`（分组标题）、`status`（只读状态行，左名右值）、`action`（动作按钮）、`string`、`number`、`boolean`、`select`、`textarea`、`json`、`password`、`provider-list`、`prompt-map`、`tag-list`、`user-list`。字段属性：`key,label,description,placeholder,options[{value,label}],default,secret（回显脱敏）,readonly,required,min,max,step,maxLength`，及各类型专属：provider-list 的 `providerColumns/providerAddLabel`、prompt-map 的 key/value placeholder、tag-list 的 `tagPlaceholder/tagAllowDuplicates`、user-list 的 `userListReadonly/userListCountUnit/userListClearable/userListClearHint/userListAvatarCheck`，通用增强：`disabledWhen{key,equals,hint}`/`collapseWhen`（条件折叠，纯呈现）、`pickOptions[{value,label,sub,badge}]`/`pickSource(chats/groups/channels/users)`/`pickManualLabel`（点选弹窗+手动兜底）、action 的 `actionLabel/actionConfirm/actionPickOptions/actionPickTitle/actionDanger/actionConfirmInput`（危险动作选目标+输全名确认）。

服务端写入清洗（`applyProviderValues`）：值为 `••••••••` 的字段丢弃（防脱敏占位回写）；number 按 min/max 钳制（缺省 ±1e9）、整数步长取整、非法回 default；boolean 只认 `true/"true"/1`；select 值不在 options 内回 default/首项；string 按 maxLength 截断（缺省 textarea/provider-list 20000、其余 2000）。随后调 provider `setValues(clean)` 并回读快照 values。webapp 为热保存：开关/选择即时 PUT，文本/数字防抖 800ms，无保存按钮；secret 字段未实际输入不保存、输入时先剥掉脱敏前缀。

动作约定（PUT patch 特殊键，provider 自行处理）：`{__action:<字段key>}`、`{__action,__action_arg,__action_confirm}`（选目标+确认输入）；`{__avatar_refresh:<user-list字段key>}` 强制复查头像。values 特殊回传键：`__action_result`（toast 文案）、`__reload_schema`（重渲染整页）、`avatar_refresh_stats{field,checked,hit,missing,pending,floodWaitSec}`、`realtime_refresh_stats{field,checked,blocked,notBlocked,externalBlocked,deleted,usernameChanged,error,floodWaitSec}`。

### 5.3 内置 Provider 清单（16 个）

| id | 标题 | category | 字段（key:type）与行为 |
|---|---|---|---|
| `builtin-plugins` | 内置插件 | 系统 | 动态生成：每个内置插件一个 boolean（label 带 核心/自用/自动 标记）；核心不可关；改动后 600ms 全量重载生效。自动/自用类默认关、手动开 |
| `panel` | Panel 本体 | 系统 | `enabled:boolean`、`botToken:password/secret`（脱敏、含 •••• 不回写）、`publicBaseUrl:string`、`bindHost:string`（pick 0.0.0.0/127.0.0.1+手动）、`bindPort:number 1-65535`、`displayName:string`；保存即热应用运行时 |
| `prefix` | 命令前缀 | 系统 | `prefixes:string`（空格分隔，至少一个）；写 `.env` 的 `MUSEGRAM_PREFIX` 并重载插件；webapp 标签式编辑器（≤10 个、每 1–2 字、最后一个不可删） |
| `status` | Status 模板 | 系统 | `template:textarea`；存 assets/status/config.json；webapp 标签点选复制（{cpu}{mem}{uptime}{musegram} 等 18 个） |
| `alias` | 命令别名 | 系统 | `entries:textarea`（JSON `{原:目标}`）；AliasDB 全量重建；webapp 行式编辑器+目标命令点选（#46） |
| `sudo` | Sudo 用户 | 权限 | `chatScope:status`（白名单为空时警告全对话可用）、`users:textarea`（JSON `[{uid,username}]`）、`chats:textarea`（JSON `[{id,name}]`）；分字段部分更新、出现即整表替换；webapp 行式编辑器+对话点选（#52） |
| `env` | 运行环境 | 系统 | `MUSEGRAM_CMD_IGNORE_EDITED:boolean`、`NODE_ENV:select(production/development)`；写 `.env`，注明需重启生效 |
| `tpm` | TPM 插件管理 | 系统 | `customSourceUrl:string`（填 URL 保存即添加第三方源）、`clearCustomSource:boolean`（开保存即清空全部第三方源） |
| `openlist` | OpenList | 插件配置，alwaysShow | `connectionMode:select(auto/local/manual)`（描述动态显示本机探测结果）、`baseUrl:string`、`username:string`、`password:password/secret`、`token:password/secret`（填了优先于账密）、`defaultPath:string`、`trashEnabled:boolean`（缺省开）、`trashRetentionDays:number 1-365`（缺省 30）、`timeoutSec:number 5-3600`（缺省 120，仅登录/测试/列目录，上传不限时）；local 模式折叠地址/账密/token 字段。配置存 `assets/panel/openlist.json`（600），secret 脱敏不回显、清空即删除。webapp 在此页内嵌测试连接/目录选择/多文件上传区与完整文件浏览器（浏览/预览/下载/搜索/排序/多选/移动/复制/删除/回收站） |
| `workbench` | 工作台队列 | 系统 | `workbench_overview:textarea/readonly`、`workbench_action:string`（`pause:/resume:/cancel:/retry:/delete:<任务ID>`，保存即执行）；values 另带 `workbench_tasks[]`、`workbench_flood_wait` 供 webapp 队列页渲染按钮 |
| `loglevel` | 日志等级 | 插件配置 | `level:string` pick（debug/info/warning/error/silent）；与 `.loglevel` 同配置，同步 GramJS 日志等级 |
| `watchdog` | 掉线看门狗 | 插件配置 | `enabled:boolean`、`email:string`（格式校验，设置即自动开启）、`ntfyTopic:string`（6-64 位字母数字，设置即自动开启）、`testNotify:action`（经 formsubmit.co 邮件 + ntfy.sh 各发一条测试）；存 assets/watchdog/watchdog_config.json |
| `update` | 框架更新 | 插件配置 | `version:status`、`autoEnabled:boolean`（缺省关）；存 `~/.musegram/auto_update.json` |
| `memory` | 内存守护 | 插件配置 | `leakfixEnabled:boolean`（缺省关）、`preset:string` pick（safe/normal/aggressive，选即写阈值组）、`memoryThreshold/rssThreshold/runtimeGrowthThreshold:number`、`silentEnabled:boolean`；开启时记基线；存 assets/health/reload/config.json |
| `kitt` | K.I.T.T 触发器 | 插件配置 | `tasks:textarea/readonly`、`taskAction:string`（`on:/off:/rm:<任务ID>` 保存即执行）；新任务默认禁用 |
| `sendLog` | 发送日志 | 插件配置 | `currentTarget:status`、`target:string` pick（me=收藏夹+手动 ID/@用户名） |

## 6. Bot 服务（botService / botFather / menuButton）

### 6.1 面板 Bot 本体

- Telegraf 长轮询（非 webhook）：启动前 `deleteWebhook(drop_pending_updates)`，`launch(dropPendingUpdates)`；状态存 `globalThis` 单例防 runtime reload 双轮询 409；启停走串行生命周期链，代次号取消在飞重试；launch 对 409/429/5xx/网络错误指数退避重试（2s 起、封顶 60s，30 次后封顶 5 分钟，日志降噪），非重试错误（如 401）清状态停。stop 最多等 10 秒反复 stop 直到轮询真停。
- 代理：读环境 `HTTPS_PROXY>HTTP_PROXY>ALL_PROXY>SOCKS_PROXY`，仅 http/https 经 HttpsProxyAgent，socks 明确不支持并 warn。
- 同 token 已运行则不重启（只补注册命令/键盘）；启动时 `setMyName(displayName)` 同步 bot 显示名（用户名不可改）。
- 预设命令菜单 `setMyCommands` 注册四种范围（默认/zh/all_private_chats/两者组合）：`start 打开面板菜单`、`status 查看状态（CPU/内存/硬盘）`、`restart 重启进程（需确认）`、`logs 查看日志尾部`、`help 查看帮助`。
- 入口三件套：① Chat Menu Button（menuButton.ts）：`setChatMenuButton` 默认范围+owner 私聊各设一次，`{type:"web_app",text:"·",web_app:{url:<publicBaseUrl>/}}`（单点是 Bot API 能接受的最小文本），仅 https、URL 未变跳过 API、失败只 warn 并记状态（供 #8 的 menuButtonBound/Url/Error）；面板关/无 token/无 URL 时清回 default。② 回复键盘（输入栏四宫格）：两行按钮 状态/重启、日志/帮助 + 可选「打开小程序」web_app 行，`resize_keyboard:true,is_persistent:false,one_time_keyboard:false`；布局版本 4，版本落后时启动主动给 owner 发一条带新键盘的消息并记版本。③ 内联键盘：同四按钮 callback + 可选 web_app 行，随状态/菜单消息下发。
- 消息处理：中间件白名单门——owner+admins 之外完全静默（callback 只空 ack 防转圈），校验异常 fail-closed 静默。命令：`/start`（状态+回复键盘）、`/panel`、`/status`、`/plugins`（提示去小程序商城）、`/logs`（合并日志尾 30 行/3200 字，HTML pre）、`/help`、`/whoami`（回 userId 与 owner/admin）、`/restart`（二次确认内联按钮）。回复键盘文本与旧 emoji 标签都兼容（`◉ 状态/📊 状态`、`▤ 日志/📜 日志`、`◈ 帮助/❓ 帮助`、`↻ 重启`）。Callback：`panel:status|plugins|logs|help|restart|restart:confirm|restart:cancel`。状态文案：版本/运行时长/插件与命令数/MTProto 探活/资源行（与 #8 同口径，点一次采一次不自动刷）。
- 重启：确认后回「正在重启」，把 `{chatId,messageId,time}` 落 `temp/exit/bot-restart.json`，500ms 后 `process.exit(0)` 靠 systemd 拉起；新进程启动后编辑原消息回报耗时（0/1.5/3/6 秒重试，成功或 message-not-modified 即删标记）。⚠️ 管理员（非 owner）也能走完重启确认。

### 6.2 BotFather 自动申请/删除（botFather.ts）

由 `.panel` 命令触发（不在 HTTP 面）：以 userbot 账号与官方 @BotFather 对话（先校验解析到的确为官方 bot）。申请：已有 token 直接返回；互斥锁+60 秒最小间隔；`/cancel` 清残留→`/newbot`→起名 `Musegram Panel`→随机用户名 `musegram_<6位小写字母数字>_bot`（最多试 5 个，被占用/无效换名重试，bot 数量达上限明确报错）；从回复正则解析 token（`\d{6,}:[A-Za-z0-9_-]{30,}`）与 t.me 用户名，写回 config（botToken/botUsername/botId/provisionedAt）；失败发 `/cancel` 清理。每步超时 30 秒。删除：`/deletebot`→按用户名点列表按钮→确认步（按钮 yes/delete/sure/confirm 或引号确认短语，最多 3 步）→确认 deleted 后才清本地 config 并 `enabled:false`；本地无用户名（手动 token）拒绝自动删、提示手动。

## 7. 运行时编排与隧道（controller / cloudflareTunnel / httpServer）

`applyPanelRuntimeFromConfig()`（串行化，防并发 apply）：注册 provider（内置+插件 adapter，reload 时 diff 同步）→ 装隧道 URL 监听 → `enabled=false` 则停隧道、清菜单按钮（须在停 bot 前）、停 bot、停 HTTP。启用时：先起 HTTP（端口占用自愈：同端口重试 10 次约 5 秒、之后漂移 port+1…，共 20 次，**漂移端口不落盘**防反代指向被改坏），再按 tunnelMode 决定隧道（`auto`：已有自有 HTTPS（publicBaseUrl 非 trycloudflare.com/lhr.life）则 manual 不走隧道，否则 cloudflare；`manual`/`off` 停隧道并校验 https），隧道后台启动不阻塞，URL 就绪经监听器持久化 `tunnelUrl+publicBaseUrl` 并重绑菜单按钮；最后起 bot 并显式同步菜单按钮（重读最新 config）。返回 `{enabled,http,bot,bind,tunnelRunning,tunnelUrl,warnings[]}`。

隧道（cloudflareTunnel.ts）：

- cloudflared 固定版本 `2026.12.2`，缺失时从 GitHub releases 下载到 `assets/panel/cloudflared/` 并校验 sha256（amd64 `758796d8fdea3c095a6899865e50a7a80b99d12d63a6e0e881ac14dcb1da51c2`，arm64 `4dcab96c353485a9b7f3919c2762f2875560553469460c821a696b6f16e2d947`；其他架构直接报错）；已有二进制每次验 sha+`version` 可执行才用。启动前 pgrep 清理同路径孤儿进程。命令 `cloudflared tunnel --url http://localhost:<port> --no-autoupdate --loglevel info`，从 stdout/stderr 正则捕获 `https://*.trycloudflare.com`，30 秒超时、进程活着无 URL 则延长等。
- 守护：意外退出短退避自动重启（5s 起封顶 60s、无次数上限）；每 60 秒探活 `<tunnelUrl>/api/health`（10s 超时，须 200 且含 `"ok":true`），连续失败 2 次重建。429 限流：分钟级指数退避 1/2/4/8/16/30 分钟封顶+随机抖动，状态落盘 `assets/panel/tunnel-state.json`（rateLimitedUntil/attempts），重启进程不立即重打。
- 备选隧道 localhost.run：仅当 `fallbackTunnelEnabled=true`（缺省关、owner 手动开）且 Cloudflare 失败/冷却/探活重建时切换，命令 `ssh -T -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ServerAliveInterval=30 -o ExitOnForwardFailure=yes -R 80:127.0.0.1:<port> nokey@localhost.run`，捕获 `https://*.app.lhr.life`，30 秒超时。切换/恢复时经 MTProto 给收藏夹发通知（备选期间敏感操作被禁，见 §2.5）；关备选后 controller 主动停备选并后台重起 Cloudflare。
- HTTP 服务 stop：2 秒后 `closeAllConnections` 强关。服务监听成功即启动 OpenList 回收站自动清理定时器。

## 8. WebApp 前端结构（转写时接口消费面）

- 三个底栏页：首页（home）/商城（tpm）/设置（settings）；日志、管理员为设置二级页；设置详情页按 provider 渲染。首页：状态/统计/工作台队列/资源占用（10 秒自动刷、手动刷带 manual=1）/服务状态/App Token 卡（遮罩查看/复制/重新生成/撤销，仅 owner 可见数据）。商城：远程（按源标签页）/已安装/第三方/官方内置四段 + 插件源管理弹窗（添加/移除第三方源）+ 搜索 + 全部安装（逐个 #13，跳过已装、auto 默认关）/全部更新（SSE #18 流式弹窗）/全部卸载（逐个 #16）/批量上传（选 .ts→#22 检测→勾选→逐个 #23）；卡片展开看指令帮助（#43）与运行按钮（#44，仅无设置页插件显示运行，有设置页显示「配置」跳转）；三态按钮：未安装[安装]、已装未启用[更新?/启用/卸载]、已启用[更新?/停用/卸载]；第三方安装先弹权限确认。设置：分组列表→详情热保存（§5.2），定制编辑器见 §5.1，OpenList 页内嵌上传+文件浏览器（§3.3），日志页（级别筛选/搜索/导出下载分享，导出前前端脱敏 bot token/GitHub token/sk-/Bearer 等）。
- 通用：`api()` 封装带 Bearer、非 JSON/502 提示重载；乐观缓存（SW shell + localStorage 首页数据 7 天）；分层返回（全屏视频→弹窗→注册层（OpenList 目录/多选/搜索）→设置二级页→非首页 tab→首页根）；确认弹窗 iOS 18 双按钮左确认右取消；文本脱敏遮罩 token 类串。

## 9. Rust 转写兼容清单

1. 67 条 API 路径/方法/字段名/错误形状全保留；注意 `/api/help/all` 与 `/api/help/:command`、`/api/tpm/source` 与 `/api/tpm/source-file/:name`、`/api/openlist/trash` 与其子路径的匹配顺序。
2. 字节级兼容：session token 两段格式与 HMAC 输入、initData 校验算法、App 配对串 `mg1.` AES-256-GCM 固定密钥格式、OpenList/结果文件签名串拼接格式——已发出的 token/配对串/签名链在转写后应继续有效（sessionSecret 不变时）。
3. 权限分级照 §1/§3 表格：管理员 vs Owner 的划分、备选隧道守卫清单、签名链回退规则。
4. 流式四件：SSE 更新进度事件名与 data 形状、OpenList preview/download 的 Range 透传与 zip 流、OpenList upload 流式直通、sub restore 原始流。
5. 配置文件位置与字段（panel config、openlist config/trash、tpm 记录、各 provider 的 assets 文件）保持兼容，权限 700/600。
6. Bot 行为：长轮询、命令/键盘/菜单按钮、重启落盘回报、BotFather 状态机；隧道：cloudflared 固定版本+sha 校验、429 退避落盘、备选隧道开关与守卫联动。
7. 静态 shell：index 渲染注入版本/sha、ETag/gzip/no-store 策略、`/app-manifest.json` 形状——APK 与 SW 的更新判定依赖它。
