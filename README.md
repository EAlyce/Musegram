<p align="center"><img src="musegram.png" width="128" alt="Musegram" /></p>

# Musegram

Musegram 来自于 TeleBox，是在其基础上独立维护的 Telegram userbot 框架。
框架本体、官方功能插件与插件清单位于同一仓库，协议层为自有维护的
[musegram-proto](https://github.com/EAlyce/musegram-proto)。官方功能插件
随仓库一并下载至 `plugins-available/`，默认不启用，由用户通过 `.tpm`
命令或面板商城按需启用。当前官方功能插件共
<!-- PLUGIN_COUNT -->62<!-- /PLUGIN_COUNT --> 个，清单见文末「插件清单」，
由脚本自动生成。

## 功能概览

- **插件体系**：内置插件 25 个（核心 7、系统 15、自用 3），官方功能
  插件 <!-- PLUGIN_COUNT -->62<!-- /PLUGIN_COUNT --> 个远程可安装、更新与卸载，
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
- **进程管理**：systemd（`musegram.service`，install.sh 自动安装并开机自启；无 systemd 环境回退手动 `pnpm start` 或 pm2 `ecosystem.config.js`）
- **内存预算**：默认按 512MB 小机器口径（heap 上限 307MB、systemd MemoryMax 435MB），`MUSEGRAM_MEMORY_MB` 可调总预算，`MUSEGRAM_HEAP_MB` 单独调 heap；常用懒插件启动后空闲预热（`MUSEGRAM_WARM_PLUGINS`，默认 aban/ids/openlist，空串关闭）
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
prefix、alias、reload、update 始终启用；系统插件 bf、debug、
exec、kitt、leech、loglevel、memory、ping、re、sendLog、sudo、sure、
switch、theme、watchdog 在面板设置页「内置插件」中开关；自用插件 collectbot、
dig、keep_online 默认关闭。商城「官方内置」栏只读展示内置插件，
不可安装或卸载。

**官方功能插件**位于 `plugins-available/`，通过 `.tpm` 命令或面板
商城安装、更新与卸载。启用即将插件文件移入
`plugins/` 并增量加载，卸载即移出；面板商城提供「全部安装」与
「全部更新」。

带自动副作用的插件（注册消息监听、定时任务或启动即自动执行，如自动
删除命令消息、自动删消息、自动回复、定时签到）禁止默认启用：安装后
放入 `plugins-disabled/`，默认关闭且不加载，监听与定时均不生效，须
由用户发送 `.tpm enable <插件名>` 或在商城点击「启用」后才启用，
`.tpm disable <插件名>` 停用。纯命令型插件安装后直接启用。已启用
插件更新后保持启用状态。

插件只有一个状态机，面板徽标与按钮都按它显示（与 VS Code 扩展的
安装/禁用分离、Home Assistant 高副作用实体默认禁用同一思路：安装
不等于运行，副作用须显式开启）：

| 状态 | 位置 | 面板按钮 | 说明 |
| --- | --- | --- | --- |
| 未安装 | 无 | 安装 | 纯命令型安装后直接启用；自动类安装后进入下一状态 |
| 已安装 · 未启用 | `plugins-disabled/` | 启用 / 卸载 | 不加载，监听与定时不生效，配置保留 |
| 已启用 | `plugins/` | 停用 / 卸载 | 已加载或待首次调用（懒加载）；停用回到上一状态 |

更新不改变状态：已启用的更新后仍启用，未启用的更新后仍未启用。
卸载从任一已安装状态回到未安装，配置保留，重装可恢复。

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

全项目一套版本规则，详见 [docs/VERSIONING.md](docs/VERSIONING.md)。
主版本唯一来源是 `package.json` 的 `version`（SemVer，每位不设
上限；`feat:` 升 minor，破坏性变更升 major，0.x 阶段均升 minor，
1.0.0 人工设定）。Git 标签与 Release 为 `v<version>`；面板概览
显示 `x.y.z(提交短号)`，括号内仅供排障；Android 安装包文件名为
`Musegram-<version>_<年月日时分>.apk`，主版本跟仓库、小版本为
构建时间，versionName 与文件名逐字一致。插件与协议层各自独立
SemVer。推送前可运行 `node scripts/version-check.mjs` 校验一致性。

## 迁移说明（旧名称兼容已移除）

Musegram 已完成更名，以下旧名称兼容全部移除，升级前请按清单调整：

- 环境变量只认 `MUSEGRAM_*`，旧 `TELEBOX_*` 与 `TB_*` 不再读取。
- 插件文件头只认 `@musegram-plugin-version`，清单字段只认
  `minMusegramVersion`；第三方插件源须按新格式更新。
- 状态目录只认 `~/.musegram` 与 `~/.musegram-switch`，不再迁移旧目录。
- 备份包只认 `musegram_backup`；日志在 systemd 下走 journal
  （`journalctl -u musegram`），旧 `logs/musegram.log` 仍可读。
- 安装脚本只认 `MUSEGRAM_DIR` 等新环境变量与 `~/musegram` 目录。
- 主题导出文件只认 `musegramExport` 字段。

## 插件清单（<!-- PLUGIN_COUNT -->62<!-- /PLUGIN_COUNT -->）

以下清单由 `node scripts/plugin-manifest.mjs generate` 根据
`plugins-available/` 与 `plugins.json` 自动生成，请勿手工编辑计数与条目。

<!-- PLUGIN_LIST -->
- `aban` v1.1.2 — 群组封禁管理：踢出、封禁、禁言及跨全部管理群批量封禁/解封
- `acron` v1.0.3 — 定时任务：按 Cron 定时发送、转发、复制、置顶、删除消息或执行命令
- `admin_board` v1.0.2 — 管理员席位管理：排序简表、锁定席位、预览后下掉末位管理员
- `aff` v1.0.2 — 机场 Affiliate 信息管理：保存多条推广信息并按序号快速发送
- `annualreport` v1.0.3 — 生成 Telegram 年度报告：陪伴天数、插件数、社交网络与黑名单统计
- `atadmins` v1.1.1 — 一键 @ 群组所有管理员，可附带自定义召唤消息
- `atall` v1.1.1 — 一键 @ 群组所有成员（大群慎用，有封号风险）
- `audio_to_voice` v1.0.2 — 将回复的音频/音乐文件转换为 Telegram 语音消息
- `autodel` v1.1.1 — 自己发送的消息到时自动删除，可按聊天或全局设置
- `autodelcmd` v1.0.3 — 自动延迟删除自己发送的命令消息，规则可自定义
- `autorepeat` v1.1.2 — 群内多人发送相同内容时自动复读一次
- `bin` v1.0.2 — 查询银行卡 BIN 卡头信息（品牌、类型、国家、银行等）
- `checkin` v1.0.4 — 定时自动签到：多目标、随机时间、按钮点击与汇总推送
- `clean` v1.0.2 — 清理已注销账号、拉黑用户及群组被封禁实体
- `clean_member` v1.1.1 — 按未上线/未发言/注销等条件清理群成员，可先预览
- `clear_sticker` v1.0.2 — 批量清理群内历史贴纸消息
- `convert` v1.0.2 — 回复视频转 MP3，可用 AI 识别歌曲信息并嵌入元数据与封面
- `copy_sticker_set` v1.0.2 — 将贴纸包复制到自己账户，可改名并限制数量
- `da` v1.0.2 — 批量删除自己在当前群的全部历史消息
- `dc` v1.0.2 — 查询用户或群组/频道头像所在的 Telegram 数据中心（DC）
- `diss` v1.0.2 — 随机发送一条儒雅随和版祖安语录
- `dme` v1.0.3 — 快速批量删除自己在当前会话的消息，含防撤回模式
- `eat` v1.0.3 — 回复消息用对方头像生成表情包（eat2 用被回复图片）
- `eatgif` v1.0.3 — 用自己与对方头像融合生成动图表情
- `encode` v1.0.2 — Base64 与 URL 编码/解码工具集
- `fbi` v1.0.2 — 跨群组追踪目标用户：最新消息、蹲守、活跃群组分析
- `getstickers` v1.0.3 — 回复贴纸打包下载整个贴纸包并转换为 GIF 压缩包
- `gif` v1.0.2 — 将 GIF 或短视频转换为 Telegram 动态贴纸
- `git` v1.4.1 — 通过 GitHub API 管理仓库、PR、Issue、Release、Actions 等
- `goodnight` v1.0.2 — 群内早晚安自动回复与当日排名统计
- `google` v1.0.2 — Google 搜索，直抓失败时自动回退 Firecrawl
- `gt` v1.0.2 — 谷歌翻译：默认译为中文，en 译为英文，可回复消息翻译
- `his` v1.0.3 — 查询指定用户在当前聊天中的最近消息历史
- `ids` v1.0.4 — 查询用户、频道或群组的基本资料与跳转链接
- `keyword` v1.1.1 — 关键词命中后自动回复，并可删除消息、封禁或限制发送者
- `listusernames` v1.0.2 — 列出我管理的公开群组与频道
- `lottery` v1.0.2 — 群组抽奖，含奖品仓库、关键词参与与自动发奖
- `manage_admin` v1.0.2 — 管理当前群组/频道的管理员与头衔
- `mode` v1.1.2 — 自己发出的消息自动套用删除线、加粗、遮罩等格式
- `music` v1.0.4 — 按歌名或 YouTube 链接下载音频
- `music_bot` v1.1.1 — 经第三方 bot 多音源搜索音乐并发送音频
- `name` v1.2.2 — 自动更新昵称，显示时间、文案与天气
- `openlist` v1.0.2 — 安装管理 OpenList 并保存文件到挂载目录
- `oxost` v1.0.2 — 把回复的媒体上传到 0x0.st 并返回链接
- `parsehub` v1.0.3 — 经第三方 bot 解析各平台链接并转发媒体
- `pic_to_sticker` v1.0.3 — 把图片消息转成方形贴纸
- `pmcaptcha` v1.5.1 — 陌生人私聊验证，含禅模式与防爆破
- `qr` v1.0.2 — 生成二维码并解码图片中的二维码
- `quote` v1.0.3 — 回复消息生成语录贴纸或图片
- `rate` v1.0.2 — 加密货币与法币汇率查询及数量换算
- `sendat` v1.0.2 — 定时/周期发送消息，可查看、暂停、恢复、删除任务
- `shift` v1.5.3 — 消息自动转发规则、过滤筛选与定向备份（队列/断点续传）
- `soutu` v1.0.2 — 回复图片生成 Google Lens / Yandex 搜图链接
- `speedtest` v1.3.1 — Ookla 本机与多台远程服务器网络测速
- `ssh` v1.1.1 — SSH 密钥、端口、登录方式与防火墙端口管理
- `sticker` v1.0.2 — 回复贴纸一键收藏到自己的贴纸包
- `sticker_to_pic` v1.0.2 — Telegram 贴纸转 JPG/PNG 图片
- `sub` v1.1.1 — Sub-Store 安装、更新、备份、恢复管理（Docker/Node 版）
- `sunremove` v1.1.1 — 一键解除本群被自己封禁的用户
- `trace` v1.0.2 — 按用户/关键字自动发送表情回应追踪
- `warp` v1.0.3 — Cloudflare WARP 管理（WireProxy 代理/iptables 透明代理）
- `weather` v1.0.2 — 全球城市实时天气查询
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
