<p align="center"><img src="telebox.png" width="128" alt="Musegram" /></p>

# Musegram

Musegram（原名 TeleBox）是个人维护的 Telegram userbot 框架。产品名、面板与登录设备显示已改为 Musegram；GitHub 仓库 slug 暂保留 `EAlyce/telebox` 以兼容既有安装与更新链接，命令前缀、插件名、环境变量 `TELEBOX_*` 与插件文件头 `@telebox-plugin-version` 保持兼容（新环境变量 `MUSEGRAM_*` 同样可用）。已有面板 bot 的用户名不可更改，保留原 `telebox_*_bot`，显示名自动同步为 Musegram Panel；新申请的 bot 使用 `musegram_*_bot`。框架与全部官方插件位于同一仓库：
安装时官方插件随仓库一并下载至 `plugins-available/`，默认不启用，用户按需
通过 `.tpm` 命令或面板商城启用。当前官方插件共
<!-- PLUGIN_COUNT -->123<!-- /PLUGIN_COUNT --> 个，清单见文末「插件清单」，
由脚本自动生成。

原插件仓库 `EAlyce/telebox-plugins` 已删除，插件开发与分发统一在本仓库进行。

## 版本标准

框架与插件采用两套相互独立的 SemVer 版本号，每位均不设上限
（1.9.0 的下一 minor 版为 1.10.0）。

框架版本唯一来源是 `package.json` 的 `version`。help、update、Telegram
登录设备显示与 User-Agent 均读取该值，不另行硬编码。GitHub Release 标签为
`v<version>`，由 daily-release workflow 每天凌晨 1 点检查新提交后自动发布；
升位规则按提交类型确定：破坏性变更（提交信息含 `BREAKING CHANGE:` 或类型
带 `!`，如 `feat!:`）升 major，新功能（`feat:`）升 minor，其余升 patch；
0.x 阶段破坏性变更与新功能均升 minor，不自动进入 1.0.0，1.0.0 由人工在
`package.json` 中设定。登录设备页显示设备名 `Musegram`，应用版本与
`package.json` 一致。

插件版本记录于根目录清单 `plugins.json`（每项含 `version`、`desc`、
`sha256`、`source`、`url`），每个插件文件头另有一行机器可读注释
`// @telebox-plugin-version: x.y.z`，与清单保持一致。插件文件变更时使用
`node scripts/plugin-manifest.mjs bump <插件名> [patch|minor|major]` 升版并
刷新哈希；`node scripts/plugin-manifest.mjs check` 校验清单、文件头版本、
哈希与本 README 的插件计数和清单是否一致，推送前应运行该校验；
`node scripts/plugin-manifest.mjs generate` 重新生成清单与 README 插件
计数和清单。插件版本号不与框架版本号混排。

## 技术栈

- **运行时**：Node.js 24.x（engines 锁定 `24.x`）
- **语言**：TypeScript（CommonJS，esbuild-register / tsx 直接运行，无需预编译）
- **Telegram 协议**：teleproto（MTProto userbot）
- **插件架构**：`src/plugin/` 内置系统插件 + `plugins/` 已启用用户插件，
  支持热重载与单插件增量加载/卸载
- **数据存储**：lowdb（JSON，运行时数据位于 `assets/`，不入库）
- **进程管理**：pm2（`ecosystem.config.js`，内存上限 512M 自动重启）
- **其它**：sharp / canvas / better-sqlite3 原生模块、cron 定时任务、
  面板（panel）Web UI

主要依赖以 `package.json` 与 `pnpm-lock.yaml` 为准，包括 teleproto、
telegraf、axios、lowdb、better-sqlite3、sharp、canvas、cheerio、cron、
archiver 等；开发依赖为 esbuild-register 与 tsx。注意 sharp、canvas、
better-sqlite3 为原生模块，更换 Node 大版本时需执行 `pnpm rebuild`
或重装依赖（ABI 不跨大版本）。

## 一键安装

在服务器上直接运行（远程拉取安装脚本）：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/telebox/main/install.sh)
```

没有 curl 时用 wget：

```bash
bash <(wget -qO- https://raw.githubusercontent.com/EAlyce/telebox/main/install.sh)
```

已经克隆仓库时，也可本地运行 `bash install.sh`。

已有登录 session 时，可直接导入 session 文件（config.json 或纯 session
字符串文件）免扫码登录：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/telebox/main/install.sh) --session-file /path/to/config.json
```

不带参数时脚本会交互提示输入 session 文件路径，直接回车跳过则生成配置
模板手动填写。

脚本流程：检查/安装 Node 24 与 pnpm → 克隆本仓库（已在仓库内运行时跳过
克隆；单仓克隆即带全部官方插件，位于 `plugins-available/`，默认未启用）
→ `pnpm install` → 创建 `plugins/`、`plugins-available/`、`backups/`、
`assets/`、`temp/`、`logs/` 目录 → 生成 `config.json` 模板（需填自己的
api_id / api_hash）→ 可选启用掉线看门狗。脚本结尾以红字列明需要手动完成
的事项，包括插件默认未启用、面板 bot 申请、看门狗激活等。脚本不含任何
个人密钥，配置全部由用户自行填写。

手动安装：

```bash
git clone https://github.com/EAlyce/telebox.git
cd telebox
corepack enable pnpm   # 没装 pnpm 时
pnpm install --frozen-lockfile
cp .env-sample .env   # 按需改命令前缀等
# 新建 config.json，填入从 https://my.telegram.org 获取的 api_id / api_hash
pnpm start             # 首次运行按提示登录 Telegram
```

已安装旧双仓版本的用户：`git pull` 或重跑一键安装脚本即可，`.tpm` 与面板
商城的插件源自动切换至本仓库单仓清单，已启用插件文件不受影响；
`plugins-available/` 与本地清单随仓库补齐。远程清单拉取失败时依次回退
旧插件仓清单与本地 `plugins.json`。

## 目录结构

- `src/` 核心源码（插件管理器、工具库、面板）
- `src/plugin/` 内置系统插件
- `plugins/` 已启用用户插件（运行时目录，仓库内仅保留 `.gitkeep`，
  `plugins/*.ts` 不入库）
- `plugins-available/` 全部官方功能插件（默认下载、不启用，可安装/卸载）
- `plugins-disabled/` 已安装未启用的用户插件（自动副作用类插件安装后落此处，`.tpm enable <插件名>` 后移入 `plugins/`）
- `plugins.json` 官方插件清单（名称、版本、描述、哈希、来源、下载地址）
- `backups/third-party/` 第三方插件备份（不入库，可手动清理）
- `scripts/` 启动与工具脚本（含 `plugin-manifest.mjs` 清单工具）
- `assets/` 运行时数据（不入库；插件数据位于 `assets/<插件名>/`）
- `config.json` 登录配置（不入库，勿提交）

## 插件启用、更新与卸载

插件分两类。**内置插件**（`src/plugin/`）：依赖框架内部状态、负责恢复或保护本体、或属系统级基础设施的插件，如帮助、面板、插件管理器、命令别名与前缀、备份恢复、看门狗、执行系统命令等；核心内置不可关闭，其余在面板设置页「内置插件」中开关，商城「官方内置」栏只读展示。**官方功能插件**（`plugins-available/`）：独立功能、卸载不影响本体的插件，如音乐、主题转换等，通过 `.tpm` 命令或面板商城远程源安装、更新与卸载，默认下载但不启用。

启用即把插件文件放入 `plugins/` 并增量加载，卸载即移出。推荐通过 `.tpm` 命令或面板商城操作，两者逻辑一致；也可手动复制 `plugins-available/` 中的 `.ts` 文件到 `plugins/` 后发送 `.reload`。面板商城「全部安装」一键安装当前源未安装插件，「全部更新」逐个比较版本更新。

`.tpm i <插件名>` 安装时先拉取远程清单并比较版本：远程版本较新时下载远程文件，并同步刷新 `plugins-available/` 副本与本地清单；版本相同时直接使用本地 `plugins-available/` 副本，不下载文件本体；本地版本高于远程时不覆盖，使用本地副本并在结果中说明。结果消息写明来源（本地/远程）与版本号。

带自动副作用的插件（注册消息监听、定时任务或启动即自动执行，如自动删除命令消息的 autodelcmd、自动删消息、自动回复、定时签到等）禁止默认启用：安装后放入 `plugins-disabled/`，默认关闭、不加载，监听与定时均不生效，必须由用户发送 `.tpm enable <插件名>` 或在商城点「启用」后才启用；`.tpm disable <插件名>` 停用。纯命令型插件安装后直接启用。已启用插件更新后保持启用；存量安装升级时保持原有开启状态不变。

`.tpm update`（可带插件名更新单个）逐个比较远程与本地版本，有新版才下载覆盖并增量重载，无新版跳过并汇总报告。`.tpm update -f` 为强制更新，覆盖第三方或本地修改版本。

`.tpm rm <插件名>` 卸载时不直接删除文件：官方插件移回 `plugins-available/`，第三方插件移入 `backups/third-party/` 并告知路径。

### 第三方插件标记与备份

满足任一条件即判定为第三方插件：`plugins/` 中存在但官方清单无此名称；
名称在清单中但本地文件哈希与清单不一致且文件头版本与清单相同或缺失
（本地修改或换装）；来源为自定义插件源。面板商城中第三方插件卡片显示
红色「第三方」徽章，并同时显示本地与远程版本及「有更新」徽章；`.tpm`
列表与搜索中名称后标注 `[第三方]`，更新结果中单独成段报告。

更新覆盖第三方版本前，先复制到
`backups/third-party/<插件名>.<YYYYMMDD-HHmmss>.ts`，结果消息与面板
提示中明确写出备份路径。备份不自动清理，可手动删除。卸载第三方插件
同样移入该目录并告知，不直接删除。

### 命令（在 Telegram 里发，一条一条复制）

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

说明：

- 插件基于 Musegram 的 `@utils/pluginBase` 等核心接口，需与框架版本配套。
- 部分插件需要额外配置（apiKey、环境变量等），见各插件帮助文本
  （`.help <插件名>`）或源码注释；密钥只填在自己的运行环境，不要提交回仓库。
- 部分插件依赖原生模块（better-sqlite3 / sharp / canvas），更换 Node
  大版本时需在 Musegram 目录重装依赖。
- 第三方插件源（`.tpm source add`，可添加多个）的插件按第三方标记；
  同名插件优先使用后添加源版本，第三方源覆盖官方源。

### 第三方插件源

可注册多个第三方插件源，官方源与第三方源共用同一清单 schema（标准格式
v1，旧式平铺清单兼容）。添加方式：`.tpm source add <仓库URL>`，或面板
商城「插件源」中添加；添加前框架校验清单结构与条目，非法条目剔除并
警告，结构错误整源拒绝。移除单个源用 `.tpm source remove <源id>`，
清除全部第三方源用 `.tpm source remove`，`.tpm source` 查看全部源。

面板商城远程页按源收纳为标签页：官方源固定首位，第三方源各自一个
标签（红色圆点标识），本地第三方插件单独收纳，列表不混排。点标签
展开该源插件，列表头显示来源信息卡（源名、作者、主页、描述）；
第三方源整卡红色边框并标注「第三方源 · 非官方」，源内插件卡片显示
红色「第三方」徽章、作者与声明权限，与官方源同名时标注冲突。安装
第三方插件前弹出确认框，列明来源、作者与权限。

安全规则：插件文件仅通过 HTTPS 下载（本地开发源除外），单文件上限
2 MB；清单声明 SHA-256 时下载后强制校验，不一致拒绝写入；旧格式清单
无哈希时跳过校验并在结果中注明。第三方条目自称官方一律改判第三方。
更新覆盖第三方版本前备份并告知路径，卸载移入备份不直接删除。

源作者规范（仓库结构、清单 schema、文件头元数据、README 模板、权限
声明）见 `docs/third-party-plugin-source.md`，清单 JSON Schema 见
`docs/plugin-source.schema.json`，README 模板见
`docs/templates/plugin-source-README.md`。发布前运行校验工具：

```bash
node scripts/validate-plugin-source.mjs <源仓库目录>
```

## Bot 面板（panel，内置）

面板是 Musegram 核心内置系统功能，不以同名用户插件形式提供（同名用户插件
会被系统 `.panel` 覆盖）。发送一条指令，Musegram 自动向官方 @BotFather
申请专属面板机器人，不用手动建 bot、不用填 token、不用公网域名。之后在
bot 私聊里用按钮管理 Musegram（状态、插件商城、重启、日志、帮助），只认
主人，其他人发消息一律忽略。面板商城与 `.tpm` 共用同一插件源与版本
比较、第三方标记和备份逻辑，安装/卸载后及时刷新。

### 命令（在 Telegram 里发，一条一条复制）

```
.panel
.panel status
.panel on
.panel off
.panel del
.panel help
```

- `.panel`：无 bot 时自动申请（显示名 Musegram Panel，
  用户名 `telebox_<随机6位>_bot`，被占自动换名重试），
  有 bot 时直接回复 bot 链接；点开 bot 发 `/start` 用按钮菜单。
- `.panel off`：停用面板（停 bot 轮询，保留 bot）。
- `.panel del`：向 BotFather 注销 bot 并清理本地 token。
- token 只存本机 `assets/panel/config.json`（权限 600，不入库），
  日志只显示掩码。自动申请失败时可用 `.panel set <token>` 手动填
  自己建的 bot。
- 小程序（WebApp）零配置：默认自动隧道模式，发 `.panel` 后
  Musegram 自动下载 cloudflared（按 amd64/arm64 架构）、免注册起
  Cloudflare quick tunnel 生成 https 地址、自动绑定 bot 菜单按钮；
  隧道地址变化时自动更新菜单按钮 URL。所有用户同一路径，
  不需要域名、证书或端口转发。面板 HTTP 只监听 127.0.0.1，
  小程序访问经 initData 验签且只认主人（及 `.panel admin` 添加的管理员）。
  有自有域名的用户可选 `.panel url https://你的域名` +
  `.panel tunnel manual` 改走自己的 HTTPS（域名反代到面板本机端口，
  证书可用 acme.sh 签发）；`.panel tunnel off` 关闭隧道。
  自动隧道被限流时按分钟级指数退避并自动切换备选免注册隧道，
  不会秒级连重试。

### 可选：自有域名入口配置说明

默认自动隧道即可使用小程序，无需域名。希望入口地址固定不变的
用户，可按以下步骤改走自有域名（以免费 DuckDNS 为例）：

1. 领取子域名：打开 duckdns.org，用 GitHub/Google 等账号登录，
   在输入框填写想要的名字（如 `musegram`），点击 add domain，
   得到 `musegram.duckdns.org`；页面顶部显示的 token 请妥善保存。
   免费账户可建 5 个子域名。注意：子域名只能在网页端创建，
   DuckDNS 更新 API 只能更新已创建子域名的 IP，不能新建。
2. 指向服务器：执行
   `curl "https://www.duckdns.org/update?domains=musegram&token=<你的token>&ip=<服务器公网IP>"`，
   返回 `OK` 即成功；`dig +short musegram.duckdns.org` 应返回服务器 IP。
   DuckDNS 子域名支持通配解析，`panel.musegram.duckdns.org` 等
   子子域名同样指向该 IP，可按需使用。
3. 签发证书（acme.sh + DNS 验证）：
   ```bash
   curl https://get.acme.sh | sh
   export DuckDNS_Token="<你的token>"
   ~/.acme.sh/acme.sh --issue --dns dns_duckdns -d musegram.duckdns.org --keylength ec-384
   ```
   acme.sh 自带定时续期；续期后自动重载反代的命令见下一步。
4. 反向代理（以 nginx 为例，面板默认监听 127.0.0.1:8787）：
   ```nginx
   server {
       listen 8443 ssl;
       server_name musegram.duckdns.org;
       ssl_certificate /root/.acme.sh/musegram.duckdns.org_ecc/fullchain.cer;
       ssl_certificate_key /root/.acme.sh/musegram.duckdns.org_ecc/musegram.duckdns.org.key;
       location / {
           proxy_pass http://127.0.0.1:8787;
           proxy_set_header Host $host;
           proxy_set_header X-Forwarded-Proto https;
       }
   }
   ```
   保存为 `/etc/nginx/sites-available/telebox-panel` 并链接到
   `sites-enabled/`，执行 `nginx -t && systemctl reload nginx`；
   再执行 `~/.acme.sh/acme.sh --install-cert -d musegram.duckdns.org --ecc --reloadcmd "systemctl reload nginx"`
   使证书续期后自动生效。443 端口空闲时可将 `listen 8443 ssl`
   改为 `listen 443 ssl`，URL 中无需带端口。
5. 切换面板到域名模式（在 Telegram 中发送，扁平命令逐条执行）：
   ```text
   .panel url https://musegram.duckdns.org:8443
   .panel tunnel manual
   .panel status
   ```
   菜单按钮将自动绑定该域名。切回自动隧道：
   ```text
   .panel tunnel auto
   ```
   关闭小程序入口（按钮菜单不受影响）：
   ```text
   .panel tunnel off
   ```
6. 验证：`curl https://musegram.duckdns.org:8443/api/health`
   应返回 `{"ok":true,...}`；打开面板 bot 点菜单按钮应进入小程序。
   面板仍只监听本机地址并经 initData 验签，只认主人，
   域名公开不等于面板公开。


## 内置插件与帮助栏

系统级插件随框架内置（`src/plugin/`），不出现在商城远程与已安装
列表中，第三方源同名条目会被剔除；商城「官方内置」栏可只读查看
全部内置插件（名称、描述、指令与启用状态），不能安装或卸载。
核心插件 help、panel、tpm、prefix、alias、reload、update 始终启用；
agent、bf、debug、exec、kitt、leech、loglevel、memory、ping、re、
sendLog、sudo、sure、switch、watchdog 默认启用，可在面板设置页
「内置插件」中逐个开关，保存后重载生效。collectbot、dig、
keep_online、music_hub 为自用内置插件，不进官方插件清单，默认
关闭，需要时在设置页「内置插件」中开启。普通功能插件仍在商城
按官方源/第三方源标签页收纳安装。

面板帮助页按插件收纳分组展示全部插件（含内置）的完整指令文案，
可搜索、可折叠。每条指令可点击运行：无参数直接执行，有参数弹出
输入框填参后执行，危险指令二次确认。执行以主人身份向收藏夹发送
指令并走本体命令分发，结果回显面板；仅主人（initData 验签）可运行，
面板管理员不可运行。

## 掉线看门狗（watchdog 插件）

Musegram 掉线（session 失效、网络中断、进程异常）时自动推送告警，恢复后
通知一次。走公益通道，零注册、不用自己搭邮箱服务器：

- **邮件**：填你的邮箱即可（Gmail、QQ 邮箱都行）。经 formsubmit.co 公益
  转发，首次会收到一封激活确认邮件，点一次 Activate，之后告警直达收件箱。
- **ntfy 手机推送**：手机装 ntfy App，订阅一个你自己起的随机 topic
  （长串、别人猜不到），掉线推送到手机。走 ntfy.sh 公共实例。

watchdog 为内置插件，随框架默认加载，不进商城列表；告警功能默认关闭，以 `.watchdog on` 开启，也可在面板设置页「内置插件」中整体开关。

### 安装时选择

一键安装脚本会问：

```
Enable Musegram drop alerts (watchdog)? [y/N]:
```

- 输入 `y` 后填告警邮箱（回车可跳过，之后在 Telegram 里再配）；
- 直接回车或输入 `n` 跳过，之后随时能开；
- 无交互安装（管道/脚本）：设置环境变量 `TELEBOX_WATCHDOG_EMAIL=你的邮箱`
  即开启，不设置则不开启。
- 安装完成后脚本会用**红字**列出需要你手动做的事（如点 FormSubmit
  Activate 激活链接、装 ntfy App 订阅 topic、填 api_id/api_hash），
  只显示与你所选功能相关的项，照着做完再启动。

### 命令（在 Telegram 里发，一条一条复制）

```
.watchdog
.watchdog on
.watchdog off
.watchdog email 你的邮箱
.watchdog ntfy 随机topic串
.watchdog test
```

### 通知长什么样

- 掉线：主题「⚠️ Musegram 掉线告警」，正文写明探活连续失败次数和时间。
  每 5 分钟探活一次，连续 3 次失败（约 15 分钟）才告警，同一故障只发
  一次，不刷屏。
- 恢复：主题「✅ Musegram 已恢复在线」，写明掉线时长。
- 测试：`.watchdog test` 发一条「🐕 Musegram 看门狗测试通知」，收到说明
  通道正常。

### 常见问题

- **没收到邮件**：先查垃圾箱；首次使用必须点 formsubmit.co 的激活邮件，
  没激活前告警发不出来。激活后用 `.watchdog test` 验证。
- **ntfy 收不到**：确认 App 里订阅的 topic 和 `.watchdog ntfy` 设置的
  一字不差；topic 是公开频道，务必用随机长串，不要用 `Musegram` 这种
  好猜的。
- **不想用了**：`.watchdog off` 关闭，不影响其他插件。
- **告警延迟**：探活间隔 5 分钟、连续 3 次失败才报，最迟约 15 分钟
  收到，这是防误报设计。

## 插件清单（<!-- PLUGIN_COUNT -->123<!-- /PLUGIN_COUNT -->）

以下清单由 `node scripts/plugin-manifest.mjs generate` 根据
`plugins-available/` 与 `plugins.json` 自动生成，请勿手工编辑计数与条目。

<!-- PLUGIN_LIST -->
- `aban` v1.0.1
- `acron` v1.0.0 — 定时发送/转发/复制/置顶/取消置顶/删除消息/执行命令
- `admin_board` v1.0.0
- `aff` v1.0.0 — ✈️ 机场Affiliate信息管理
- `ai` v1.0.1 — 管理 API 配置
- `aitc` v1.0.0
- `annualreport` v1.0.1 — 📊 年度报告插件
- `atadmins` v1.0.0 — 👮 一键 AT 管理员
- `atall` v1.0.0 — 📢 AtAll
- `audio_to_voice` v1.0.0 — 🎙️ 音频转语音
- `autochangename` v1.0.0
- `autodel` v1.0.0 — 🕒 定时自动删除消息
- `autodelcmd` v1.0.0 — 🗑️ 自动删除命令消息插件
- `autorepeat` v1.0.0
- `banana` v1.0.0 — Nano-Banana 图像编辑插件
- `bgp` v1.0.1 — 🌐 BGP路由图查询工具
- `biko` v1.0.0
- `bin` v1.0.0 — BIN 查询插件
- `bizhi` v1.0.0 — 高品质壁纸
- `botmzt` v1.0.0 — 妹子图片插件 - 从 获取各类图片
- `bs` v1.0.0 — 保送被回复的消息至指定目标
- `bulk_delete` v1.0.0 — 回复消息并使用 bd, 删除从被回复的消息到当前指令之间的所有消息。或使用 bd ＜数字＞ 删除您最近的消息
- `calc` v1.0.0 — 🧮 计算器插件
- `checkapi` v1.0.0 — 🔍 API 检测 v6
- `checkin` v1.0.0
- `clean` v1.0.0
- `clean_member` v1.0.0
- `clear_sticker` v1.0.0 — 🧹 清理群内贴纸消息
- `codex_image` v1.0.0 — 通过codex调用gpt-image-2
- `convert` v1.0.0
- `copy_sticker_set` v1.0.0 — 📦 复制贴纸包
- `cosplay` v1.0.0
- `crazy4` v1.0.0 — 疯狂星期四文案插件
- `cy` v1.0.1 — 词云
- `da` v1.0.0 — 群组消息批量删除插件
- `dbdj` v1.0.0 — 点兵点将
- `dc` v1.0.0 — 获取指定用户或当前群组/频道的 DC
- `deepwiki` v1.0.1
- `diss` v1.0.0 — 🗣️ 儒雅随和版祖安语录
- `dme` v1.0.1 — 智能防撤回删除插件
- `duckduckgo` v1.0.1 — DuckDuckGo 搜索（TLS 伪装 + Firecrawl 回退）
- `eat` v1.0.1 — 表情包插件，智能缓存机制，首次使用自动下载配置
- `eatgif` v1.0.1 — 生成头像融合动图
- `encode` v1.0.0 — 编码解码工具插件
- `epic` v1.0.0 — ⚙️ Epic 限免游戏
- `fadian` v1.0.1 — 从远程配置随机生成发电语录
- `fbi` v1.0.0 — FBI 跨群组追踪
- `getstickers` v1.0.0 — 🧩 贴纸包打包下载
- `gif` v1.0.0 — GIF 和视频转贴纸插件
- `git_PR` v1.0.0 — 通过Git API管理PR
- `goodnight` v1.0.0
- `google` v1.0.0 — Google 搜索（直抓 + Firecrawl 回退）
- `gt` v1.0.0
- `his` v1.0.1 — 消息历史查询插件
- `hitokoto` v1.0.0
- `httpcat` v1.0.0 — HTTP猫猫图片
- `ids` v1.0.0 — 用户信息查询插件
- `im` v1.0.1
- `ip` v1.0.0
- `isalive` v1.0.0 — isalive
- `javdb` v1.0.1 — JavDB 番号查询
- `jupai` v1.0.0 — 举牌小人
- `keyword` v1.0.1 — 关键词回复管理
- `kkp` v1.0.0 — 🎲 随机色色视频获取
- `komari` v1.0.0
- `listusernames` v1.0.0 — 📋 listusernames - 列出公开群组/频道
- `lottery` v1.0.0
- `lu_bs` v1.0.0 — 鲁小迅整点报时
- `manage_admin` v1.0.0 — 管理管理员
- `mode` v1.0.0 — 📌 消息模式插件
- `moyu` v1.0.0 — 摸鱼日报
- `music` v1.0.1 — 🎵 音乐下载助手
- `music_bot` v1.0.0 — 多音源音乐搜索
- `netease` v1.0.0 — netease
- `news` v1.0.1 — 🔧 NEWS
- `nezha` v1.0.0
- `nodeseek` v1.0.1 — NodeSeek 论坛每日签到，领取鸡腿
- `ntp` v1.0.0 — NTP 对时
- `openlist` v1.0.0 — OpenList 管理
- `oxost` v1.0.0 — 文件上传到 0x0.st
- `pangu` v1.0.0 — 📝 Pangu 消息格式化插件
- `parsehub` v1.0.0 — 链接解析插件状态：初始化状态、忽略消息 ID
- `pic_to_sticker` v1.0.0 — 图片转贴纸配置
- `pmcaptcha` v1.0.0
- `portball` v1.0.0 — 🔇 临时禁言工具 - 回复消息实现XX秒禁言
- `premium` v1.0.0 — 🎁 群组大会员统计插件
- `qr` v1.0.0 — 📱 QR 二维码插件
- `quote` v1.0.0
- `rate` v1.0.0 — 加密货币汇率查询 & 数量换算
- `restore_pin` v1.0.0 — 📌 恢复置顶插件
- `rev` v1.0.0 — 🔄 反转插件
- `save` v1.0.0
- `say` v1.0.1
- `search` v1.0.0 — 强大的多频道资源搜索插件，具备高级功能：
- `sendat` v1.0.0
- `service` v1.0.0
- `shift` v1.0.0 — 智能转发助手 - 自动转发消息到指定目标
- `soutu` v1.0.0 — 回复图片进行搜图
- `speedlink` v1.0.1 — ⚡️ 网络速度测试工具 (多服务器)
- `speedtest` v1.1.1 — ⚡️ 网络速度测试工具 | SpeedTest by Ookla
- `ssh` v1.0.0 — SSH管理和服务器配置
- `sticker` v1.0.0
- `sticker_to_pic` v1.0.0
- `sub` v1.0.0 — Sub-Store 管理
- `subinfo` v1.0.0 — 📈 订阅链接多维度查询工具
- `sum` v1.0.0 — 群消息总结插件
- `sunremove` v1.0.0 — 一键解除被自己做掉的用户
- `t` v1.0.0 — 🚀 文字转语音/音乐插件
- `teletype` v1.0.0
- `theme` v1.0.1 — 🎨 主题转换 · 四端 + 云端
- `tmp_admin` v1.0.0 — 临时管理员
- `trace` v1.0.0 — 自动回应消息。
- `tts` v1.0.1 — 微软 Azure TTS 配置：Key、Region、语音、风格、语速
- `uai` v1.0.0
- `warp` v1.0.1 — Cloudflare WARP 管理
- `weather` v1.0.0 — 🌡️ 温度: °C
- `whois` v1.0.1
- `xmsl` v1.0.0 — 🤢 羡慕死了插件 - 快速赛博乞讨
- `yinglish` v1.0.0 — 💋 淫语翻译
- `yt-dlp` v1.0.0
- `yvlu` v1.0.1 — 生成文字语录贴纸
- `zhijiao` v1.0.0 — 掷筊
- `zpr` v1.0.0 — 随机纸片人插件
<!-- /PLUGIN_LIST -->

## 安全说明

`config.json`（含 session）、`.env`、`assets/`、`logs/`、`temp/`、
`backups/` 与已启用插件 `plugins/*.ts` 已被 `.gitignore` 排除。本仓库
不含任何密钥、token、session 与运行时数据。提交前请勿把密钥、token、
session、个人信息、服务器地址写进代码或文档。

## 维护方式

本仓库按以下流程维护（人 + AI 协作）：

1. **发现问题**：在 VPS 上运行 Musegram 时出现报错或功能异常，先看日志定位。
2. **改代码**：由 AI 助手（或维护者）修改源码，改前备份，只做确定安全的
   修复；插件文件变更后运行清单脚本升版并校验。
3. **自检**：改完跑 `pnpm exec tsc --noEmit` 类型检查与
   `node scripts/plugin-manifest.mjs check`，重启 Musegram 查日志确认
   0 ERROR、插件正常加载。
4. **确认后提交**：自检通过后由维护者确认，才提交推送到本公开仓库。
5. **提交前脱敏**：逐行检查不含密钥、token、session、个人信息、服务器
   IP/域名；缓存与运行时产物（node_modules、assets、logs、temp、
   backups 等）不入库。

## 许可证

LGPL-2.1-only，见 [LICENSE](LICENSE)。
