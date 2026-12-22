<p align="center"><img src="musegram.png" width="128" alt="Musegram" /></p>

# Musegram

Musegram 来自于 TeleBox，是在其基础上独立维护的 Telegram userbot 框架。
框架本体、官方功能插件与插件清单位于同一仓库，协议层为自有维护的
[musegram-proto](https://github.com/EAlyce/musegram-proto)。官方功能插件
随仓库一并下载至 `plugins-available/`，默认不启用，由用户通过 `.tpm`
命令或面板商城按需启用。当前官方功能插件共
<!-- PLUGIN_COUNT -->123<!-- /PLUGIN_COUNT --> 个，清单见文末「插件清单」，
由脚本自动生成。

## 功能概览

- **插件体系**：内置插件 25 个（核心 7、系统 15、自用 3），官方功能
  插件 <!-- PLUGIN_COUNT -->123<!-- /PLUGIN_COUNT --> 个远程可安装、更新与卸载，
  并支持注册多个第三方插件源。
- **默认关闭原则**：带自动副作用的插件（消息监听、定时任务、启动自动
  执行）禁止默认启用，安装后只落盘不加载，须由用户发送启用指令后生效。
- **懒加载**：纯命令型功能插件启用后只注册命令入口，首次指令时才加载
  本体；自动类插件与内置插件保持预加载，监听不漏事件。
- **面板小程序**：内置 panel 自动向 @BotFather 申请专属机器人，默认以
  免注册自动隧道提供小程序入口，无需域名与证书；主页显示运行状态与
  资源占用，商城、日志、设置与帮助一应俱全。
- **自有协议层**：MTProto 协议层由 musegram-proto 独立维护，跟随上游
  与 Telegram 官方 schema layer 更新，以 GitHub Release 发布包锁定版本。
- **掉线看门狗**：内置 watchdog 支持邮件与 ntfy 推送告警，公益通道
  零注册，安装时可选启用。

## 一键安装

在服务器上直接运行（远程拉取安装脚本）：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/Musegram/main/install.sh)
```

没有 curl 时使用 wget：

```bash
bash <(wget -qO- https://raw.githubusercontent.com/EAlyce/Musegram/main/install.sh)
```

已有登录 session 时，可导入 session 文件（config.json 或纯 session
字符串文件）免扫码登录：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/Musegram/main/install.sh) --session-file /path/to/config.json
```

指定版本安装（不指定默认最新版）：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/Musegram/main/install.sh) --version 0.3.0
```

`--version` 接受 `x.x.x` 形式（可带 `v` 前缀，如 `v0.3.0`），也可经
环境变量 `MUSEGRAM_VERSION` 指定。不带 `--version` 的交互安装会先从
GitHub Releases 拉取可选版本列表并标注最新版，回车装最新版，输入序号
选列表中的版本，也可直接手动输入 `x.x.x`；带 `--version` 时跳过该
交互。`--version` 与 `--session-file` 可同时使用。

不带参数时脚本交互提示选择版本、输入 session 文件路径，直接回车跳过
则生成配置模板手动填写。脚本流程：检查并安装 Node.js 24 与 pnpm（经 corepack，
pnpm 版本锁定 11.8.0）→ 克隆本仓库 → `pnpm install --prod`（仅运行时依赖）→ 创建运行目录
→ 生成 `config.json` 模板（api_id / api_hash 由用户自行填写）→ 可选
启用掉线看门狗。脚本结尾以红字列明需要用户手动完成的事项。脚本不含
任何个人密钥。

手动安装：

```bash
git clone https://github.com/EAlyce/Musegram.git
cd Musegram
corepack enable pnpm
pnpm install --prod --frozen-lockfile
cp .env-sample .env
# 新建 config.json，填入从 https://my.telegram.org 获取的 api_id / api_hash
pnpm start
```

首次运行按提示登录 Telegram。依赖统一以 pnpm 管理，不使用 npm。
运行时安装使用 `--prod`，不装 `devDependencies`（`@types/*`、
`typescript`，仅类型检查与开发需要）；开发时执行不带 `--prod` 的
`pnpm install` 即可补齐。

## 技术栈

- **运行时**：Node.js 24.x（engines 锁定 `24.x`）
- **语言**：TypeScript（CommonJS，经仓库内 `scripts/esbuild-register.cjs` 直接运行）
- **包管理器**：pnpm 11.8.0
- **Telegram 协议**：musegram-proto（自有 MTProto 协议层，包名
  `teleproto`，以 GitHub Release tarball 锁定版本）
- **数据存储**：lowdb（运行时数据位于 `assets/`，不入库）
- **进程管理**：pm2（`ecosystem.config.js`）
- **内存预算**：默认按 512MB 小机器口径（heap 上限 307MB、pm2 435MB 自动重启），`MUSEGRAM_MEMORY_MB` 可调总预算，`MUSEGRAM_HEAP_MB` 单独调 heap；常用懒插件启动后空闲预热（`MUSEGRAM_WARM_PLUGINS`，默认 aban/ids/openlist，空串关闭）
- **原生模块**：sharp、canvas、better-sqlite3；更换 Node 大版本时
  须执行 `pnpm rebuild` 或重装依赖

## 目录结构

- `src/`：核心源码（插件管理器、工具库、面板）
- `src/plugin/`：内置插件（核心、系统、自用）
- `plugins/`：已启用功能插件（运行时目录，不入库）
- `plugins-available/`：官方功能插件（随仓库下载，默认不启用）
- `plugins-disabled/`：已安装未启用的插件（自动类插件安装后落此处）
- `plugins.json`：官方插件清单（名称、版本、描述、哈希、来源、地址）
- `backups/third-party/`：第三方插件备份（不入库）
- `scripts/`：启动与工具脚本（含插件清单工具）
- `android/`：面板 Android 客户端源码（arm64-v8a，APK 随 Release 发布）
- `assets/`：运行时数据（不入库）
- `config.json`：登录配置（不入库，切勿提交）

## 插件分类与启用规则

插件分为内置与功能两类，判定标准为：依赖框架内部状态、负责恢复或
保护本体、或属系统级基础设施者为内置；独立功能、卸载不影响本体者为
功能插件。

**内置插件**位于 `src/plugin/`，共 25 个：核心插件 help、panel、tpm、
prefix、alias、reload、update 始终启用；系统插件 agent、bf、debug、
exec、kitt、leech、loglevel、memory、ping、re、sendLog、sudo、sure、
switch、watchdog 在面板设置页「内置插件」中开关；自用插件 collectbot、
dig、keep_online 默认关闭。商城「官方内置」栏只读展示内置插件，
不可安装或卸载。

**官方功能插件**位于 `plugins-available/`，通过 `.tpm` 命令或面板
商城安装、更新与卸载，默认下载但不启用。启用即将插件文件移入
`plugins/` 并增量加载，卸载即移出；面板商城提供「全部安装」与
「全部更新」。

带自动副作用的插件（注册消息监听、定时任务或启动即自动执行，如自动
删除命令消息、自动删消息、自动回复、定时签到）禁止默认启用：安装后
放入 `plugins-disabled/`，默认关闭且不加载，监听与定时均不生效，须
由用户发送 `.tpm enable <插件名>` 或在商城点击「启用」后才启用，
`.tpm disable <插件名>` 停用。纯命令型插件安装后直接启用。已启用
插件更新后保持启用状态。

`.tpm i <插件名>` 安装时先拉取远程清单并比较版本：远程版本较新时
下载远程文件并同步刷新本地副本与清单；版本相同时使用本地副本；本地
版本高于远程时不覆盖并在结果中说明。`.tpm update` 逐个比较版本，
有新版才下载覆盖并增量重载；`.tpm update -f` 为强制更新。`.tpm rm
<插件名>` 卸载不直接删除文件：官方插件移回 `plugins-available/`，
第三方插件移入 `backups/third-party/` 并告知路径。

### 第三方插件标记与备份

满足任一条件即判定为第三方插件：官方清单无此名称；名称在清单中但
本地文件哈希不一致且文件头版本与清单相同或缺失；来源为自定义插件源。
商城中第三方插件显示红色「第三方」徽章，`.tpm` 列表中名称后标注
`[第三方]`。更新覆盖第三方版本前先备份至
`backups/third-party/<插件名>.<YYYYMMDD-HHmmss>.ts` 并在结果中写明
路径；备份不自动清理。

### 插件管理命令

在 Telegram 中发送，逐条复制：

```
.tpm search
.tpm ls
.tpm i 插件名
.tpm i 插件名1 插件名2
.tpm i all
.tpm enable 插件名
.tpm disable 插件名
.tpm update
.tpm update 插件名
.tpm update -f
.tpm rm 插件名
.tpm rm all
.tpm upload 插件名
.tpm source add 仓库URL
.tpm source remove 源id
.tpm source remove
.tpm source
```

插件基于 `@utils/pluginBase` 等核心接口，须与框架版本配套。部分插件
需要额外配置，见 `.help <插件名>` 或源码注释；密钥只填写在自己的
运行环境，不得提交回仓库。

### 第三方插件源

可注册多个第三方插件源，与官方源共用清单 schema 标准格式 v1。
添加方式为 `.tpm source add <仓库URL>` 或面板商城「插件源」；添加前
框架校验清单结构与条目，非法条目剔除并警告，结构错误整源拒绝。
商城远程页按源收纳为标签页，官方源固定首位，第三方源以红色标识，
列表不混排；安装第三方插件前弹出确认框，列明来源、作者与权限。

安全规则：插件文件仅通过 HTTPS 下载（本地开发源除外），单文件上限
2 MB；清单声明 SHA-256 时下载后强制校验，不一致拒绝写入；第三方
条目自称官方一律改判第三方。

源作者规范见 `docs/third-party-plugin-source.md`，清单 JSON Schema 见
`docs/plugin-source.schema.json`，README 模板见
`docs/templates/plugin-source-README.md`。发布前运行校验工具：

```bash
node scripts/validate-plugin-source.mjs <源仓库目录>
```

## 面板（panel，内置）

面板为核心内置功能。发送 `.panel` 后，Musegram 自动向官方 @BotFather
申请专属面板机器人（显示名 Musegram Panel，用户名 `musegram_*_bot`），
无需手动建 bot、填写 token 或准备公网域名。面板仅响应主人，其他人
消息一律忽略。bot 菜单提供状态、重启、日志与帮助，预设 `/` 命令包括
`/start`、`/status`、`/restart`、`/logs`、`/help`。小程序主页显示
运行状态、资源占用与 Musegram 进程占用，每 10 秒自动刷新；商城与
`.tpm` 共用同一插件源与版本比较、第三方标记和备份逻辑。

```
.panel
.panel status
.panel on
.panel off
.panel del
.panel help
```

小程序默认自动隧道模式：Musegram 自动下载 cloudflared，免注册建立
Cloudflare quick tunnel 并绑定 bot 菜单按钮，地址变化时自动更新。
隧道保活：cloudflared 进程由 Musegram 守护，意外退出自动重启（短退避）；
每 60 秒探活隧道地址，连续两次不通判定失效并自动重建、新地址自动重绑
菜单按钮。主隧道（Cloudflare）失效自动切备选隧道（localhost.run），备选
失效切回主隧道；Cloudflare 限流（429）时按分钟级退避并落盘，不反复冲击。
免注册隧道本身无可用性保证、地址会变，保活保证的是失效后自动恢复入口；
需要固定地址仍建议自有域名。
面板 HTTP 仅监听 127.0.0.1，访问经 initData 验签且仅认主人。希望
入口地址固定的用户可改走自有域名：领取子域名并指向服务器，以 acme.sh
签发证书，nginx 反向代理至面板本机端口（默认 8787），再发送
`.panel url https://你的域名` 与 `.panel tunnel manual` 切换；
`.panel tunnel auto` 切回自动隧道，`.panel tunnel off` 关闭小程序
入口。域名公开不等于面板公开，验签与主人校验不变。

面板另有 Android 客户端（`android/`，arm64-v8a）：小程序首页
「App 登录 Token」卡片生成 AES-256-GCM 包装的配对 Token，App 输入
Token 换取 30 天会话后载入面板，无需经过 Telegram 小程序。Token
仅 Owner 可生成、轮换、撤销，轮换后旧 Token 立即失效；持有 Token
等于 Owner 登录，勿外泄。APK 随 GitHub Release 发布，构建方式见
`android/README.md`。

## 掉线看门狗（watchdog，内置）

Musegram 掉线时自动推送告警，恢复后通知一次。邮件经 formsubmit.co
公益转发，首次须点击激活邮件；ntfy 推送经 ntfy.sh 公共实例，订阅
自设随机 topic 即可。告警功能默认关闭，安装时可选启用，也可事后
开启。

```
.watchdog
.watchdog on
.watchdog off
.watchdog email 你的邮箱
.watchdog ntfy 随机topic串
.watchdog test
```

探活每 5 分钟一次，连续 3 次失败才告警，同一故障只通知一次。

## 协议层（musegram-proto）

MTProto 协议层由 [EAlyce/musegram-proto](https://github.com/EAlyce/musegram-proto)
独立维护：fork 自 sanyok12345/teleproto（MIT），包名保持 `teleproto`
不变，Musegram 全部导入无需改动。分发方式为 GitHub Release tarball
发布包，`package.json` 以完整地址锁定版本，`pnpm-lock.yaml` 锁定
完整性哈希，安装时不运行构建脚本。仓库每日监听上游提交、上游
release 与 Telegram 官方 schema layer，变化时开 issue 报告；能干净
合并且构建、类型检查与测试全过的同步自动开 PR，破坏性变更不自动
合并。维护规范见该仓库 `docs/MAINTENANCE.md`。

## 版本标准

框架与插件采用相互独立的 SemVer 版本号，每位不设上限。框架版本唯一
来源是 `package.json` 的 `version`，帮助、更新检查、登录设备显示与
User-Agent 均读取该值。GitHub Release 标签为 `v<version>`，由
daily-release workflow 每日北京时间 01:00 检查新提交后自动发布，
无新提交则跳过；升位规则按提交类型确定，0.x 阶段破坏性变更与新
功能均升 minor，1.0.0 由人工设定。Release 说明以专业书面语撰写，
按变更类别分组，提交明细折叠于文末。

插件版本记录于 `plugins.json`，插件文件头另有一行
`// @musegram-plugin-version: x.y.z` 与清单保持一致。插件文件变更时
运行 `node scripts/plugin-manifest.mjs bump <插件名> [patch|minor|major]`
升版并刷新哈希；`node scripts/plugin-manifest.mjs check` 校验清单、
文件头版本、哈希与本 README 计数和清单一致，推送前应运行该校验；
`node scripts/plugin-manifest.mjs generate` 重新生成清单与 README
插件计数和清单。

## 迁移说明（旧名称兼容已移除）

Musegram 已完成更名，以下旧名称兼容全部移除，升级前请按清单调整：

- 环境变量只认 `MUSEGRAM_*`，旧 `TELEBOX_*` 与 `TB_*` 不再读取。
- 插件文件头只认 `@musegram-plugin-version`，清单字段只认
  `minMusegramVersion`；第三方插件源须按新格式更新。
- 状态目录只认 `~/.musegram` 与 `~/.musegram-switch`，不再迁移旧目录。
- 备份包只认 `musegram_backup`，日志只认 `logs/musegram.log` 与
  pm2 进程名 `musegram`。
- 安装脚本只认 `MUSEGRAM_DIR` 等新环境变量与 `~/musegram` 目录。
- 主题导出文件只认 `musegramExport` 字段。

## 插件清单（<!-- PLUGIN_COUNT -->123<!-- /PLUGIN_COUNT -->）

以下清单由 `node scripts/plugin-manifest.mjs generate` 根据
`plugins-available/` 与 `plugins.json` 自动生成，请勿手工编辑计数与条目。

<!-- PLUGIN_LIST -->
- `aban` v1.0.2
- `acron` v1.0.1 — 定时发送/转发/复制/置顶/取消置顶/删除消息/执行命令
- `admin_board` v1.0.1
- `aff` v1.0.1 — ✈️ 机场Affiliate信息管理
- `ai` v1.0.2 — 管理 API 配置
- `aitc` v1.0.1
- `annualreport` v1.0.2 — 📊 年度报告插件
- `atadmins` v1.0.1 — 👮 一键 AT 管理员
- `atall` v1.0.1 — 📢 AtAll
- `audio_to_voice` v1.0.1 — 🎙️ 音频转语音
- `autochangename` v1.0.2
- `autodel` v1.0.1 — 🕒 定时自动删除消息
- `autodelcmd` v1.0.1 — 🗑️ 自动删除命令消息插件
- `autorepeat` v1.0.1
- `banana` v1.0.1 — Nano-Banana 图像编辑插件
- `bgp` v1.0.2 — 🌐 BGP路由图查询工具
- `biko` v1.0.1
- `bin` v1.0.1 — BIN 查询插件
- `bizhi` v1.0.1 — 高品质壁纸
- `botmzt` v1.0.1 — 妹子图片插件 - 从 获取各类图片
- `bs` v1.0.1 — 保送被回复的消息至指定目标
- `bulk_delete` v1.0.1 — 回复消息并使用 bd, 删除从被回复的消息到当前指令之间的所有消息。或使用 bd ＜数字＞ 删除您最近的消息
- `calc` v1.0.1 — 🧮 计算器插件
- `checkapi` v1.0.1 — 🔍 API 检测 v6
- `checkin` v1.0.1
- `clean` v1.0.1
- `clean_member` v1.0.1
- `clear_sticker` v1.0.1 — 🧹 清理群内贴纸消息
- `codex_image` v1.0.1 — 通过codex调用gpt-image-2
- `convert` v1.0.1
- `copy_sticker_set` v1.0.1 — 📦 复制贴纸包
- `cosplay` v1.0.1
- `crazy4` v1.0.1 — 疯狂星期四文案插件
- `cy` v1.0.2 — 词云
- `da` v1.0.1 — 群组消息批量删除插件
- `dbdj` v1.0.1 — 点兵点将
- `dc` v1.0.1 — 获取指定用户或当前群组/频道的 DC
- `deepwiki` v1.0.2
- `diss` v1.0.1 — 🗣️ 儒雅随和版祖安语录
- `dme` v1.0.2 — 智能防撤回删除插件
- `duckduckgo` v1.0.2 — DuckDuckGo 搜索（TLS 伪装 + Firecrawl 回退）
- `eat` v1.0.2 — 表情包插件，智能缓存机制，首次使用自动下载配置
- `eatgif` v1.0.2 — 生成头像融合动图
- `encode` v1.0.1 — 编码解码工具插件
- `epic` v1.0.1 — ⚙️ Epic 限免游戏
- `fadian` v1.0.2 — 从远程配置随机生成发电语录
- `fbi` v1.0.1 — FBI 跨群组追踪
- `getstickers` v1.0.1 — 🧩 贴纸包打包下载
- `gif` v1.0.1 — GIF 和视频转贴纸插件
- `git_PR` v1.0.1 — 通过Git API管理PR
- `goodnight` v1.0.1
- `google` v1.0.1 — Google 搜索（直抓 + Firecrawl 回退）
- `gt` v1.0.1
- `his` v1.0.2 — 消息历史查询插件
- `hitokoto` v1.0.1
- `httpcat` v1.0.1 — HTTP猫猫图片
- `ids` v1.0.3 — 用户信息查询插件
- `im` v1.0.2
- `ip` v1.0.1
- `isalive` v1.0.1 — isalive
- `javdb` v1.0.2 — JavDB 番号查询
- `jupai` v1.0.1 — 举牌小人
- `keyword` v1.0.2 — 关键词回复管理
- `kkp` v1.0.1 — 🎲 随机色色视频获取
- `komari` v1.0.1
- `listusernames` v1.0.1 — 📋 listusernames - 列出公开群组/频道
- `lottery` v1.0.1
- `lu_bs` v1.0.1 — 鲁小迅整点报时
- `manage_admin` v1.0.1 — 管理管理员
- `mode` v1.0.1 — 📌 消息模式插件
- `moyu` v1.0.1 — 摸鱼日报
- `music` v1.0.2 — 🎵 音乐下载助手
- `music_bot` v1.0.1 — 多音源音乐搜索
- `netease` v1.0.1 — netease
- `news` v1.0.2 — 🔧 NEWS
- `nezha` v1.0.1
- `nodeseek` v1.0.2 — NodeSeek 论坛每日签到，领取鸡腿
- `ntp` v1.0.1 — NTP 对时
- `openlist` v1.0.1 — OpenList 管理
- `oxost` v1.0.1 — 文件上传到 0x0.st
- `pangu` v1.0.1 — 📝 Pangu 消息格式化插件
- `parsehub` v1.0.1 — 链接解析插件状态：初始化状态、忽略消息 ID
- `pic_to_sticker` v1.0.1 — 图片转贴纸配置
- `pmcaptcha` v1.1.6
- `portball` v1.0.1 — 🔇 临时禁言工具 - 回复消息实现XX秒禁言
- `premium` v1.0.1 — 🎁 群组大会员统计插件
- `qr` v1.0.1 — 📱 QR 二维码插件
- `quote` v1.0.2
- `rate` v1.0.1 — 加密货币汇率查询 & 数量换算
- `restore_pin` v1.0.1 — 📌 恢复置顶插件
- `rev` v1.0.1 — 🔄 反转插件
- `save` v1.0.1
- `say` v1.0.2
- `search` v1.0.1 — 强大的多频道资源搜索插件，具备高级功能：
- `sendat` v1.0.1
- `service` v1.0.1
- `shift` v1.3.0 — 智能转发助手 - 自动转发消息到指定目标
- `soutu` v1.0.1 — 回复图片进行搜图
- `speedlink` v1.0.2 — ⚡️ 网络速度测试工具 (多服务器)
- `speedtest` v1.1.2 — ⚡️ 网络速度测试工具 | SpeedTest by Ookla
- `ssh` v1.0.1 — SSH管理和服务器配置
- `sticker` v1.0.1
- `sticker_to_pic` v1.0.1
- `sub` v1.0.2 — Sub-Store 管理
- `subinfo` v1.0.1 — 📈 订阅链接多维度查询工具
- `sum` v1.0.1 — 群消息总结插件
- `sunremove` v1.0.1 — 一键解除被自己做掉的用户
- `t` v1.0.1 — 🚀 文字转语音/音乐插件
- `teletype` v1.0.1
- `theme` v1.0.4 — 🎨 主题转换 · 四端 + 云端
- `tmp_admin` v1.0.1 — 临时管理员
- `trace` v1.0.1 — 自动回应消息。
- `tts` v1.0.2 — 微软 Azure TTS 配置：Key、Region、语音、风格、语速
- `uai` v1.0.1
- `warp` v1.0.2 — Cloudflare WARP 管理
- `weather` v1.0.1 — 🌡️ 温度: °C
- `whois` v1.0.2
- `xmsl` v1.0.1 — 🤢 羡慕死了插件 - 快速赛博乞讨
- `yinglish` v1.0.1 — 💋 淫语翻译
- `yt-dlp` v1.0.1
- `yvlu` v1.0.2 — 生成文字语录贴纸
- `zhijiao` v1.0.1 — 掷筊
- `zpr` v1.0.1 — 随机纸片人插件
<!-- /PLUGIN_LIST -->

## 安全说明

`config.json`（含 session）、`.env`、`assets/`、`logs/`、`temp/`、
`backups/` 与已启用插件 `plugins/*.ts` 已被 `.gitignore` 排除。本仓库
不含任何密钥、token、session 与运行时数据。提交前不得将密钥、token、
session、个人信息与服务器地址写入代码或文档。

## 维护方式

本仓库按以下流程维护：运行实例出现异常时先查日志定位；修改代码前
备份，插件文件变更后运行清单脚本升版并校验；自检包括
`pnpm exec tsc --noEmit` 类型检查与
`node scripts/plugin-manifest.mjs check`，重启后查日志确认无 ERROR；
自检通过并经维护者确认后提交推送；提交前逐行脱敏，缓存与运行时
产物不入库。开发规范见 `MUSEGRAM_DEVELOPMENT.md`。

## 许可证

LGPL-2.1-only，见 [LICENSE](LICENSE)。
