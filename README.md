# TeleBox

Telegram userbot 框架（个人维护版）。插件不在本仓库，见配套插件仓库
[EAlyce/telebox-plugins](https://github.com/EAlyce/telebox-plugins)。

## 版本标准

版本号唯一来源是 `package.json` 的 `version`（SemVer）。help、update、Telegram
登录设备显示、User-Agent 全部读它，不硬编码。GitHub Release 标签为
`v<version>`，由 daily-release workflow 每天凌晨 1 点检查新提交后自动发布。
登录设备页显示：设备名 `TeleBox`，应用版本与 `package.json` 一致。

版本号遵循 [SemVer](https://semver.org/lang/zh-CN/)：每位不设上限
（1.9.0 的下一 minor 版为 1.10.0）。daily-release 按提交类型自动升位：
破坏性变更（提交信息含 `BREAKING CHANGE:` 或类型带 `!`，如 `feat!:`）升
major，新功能（`feat:`）升 minor，其余升 patch；0.x 阶段破坏性变更与
新功能均升 minor，不自动进入 1.0.0，1.0.0 由人工在 `package.json` 设定。


## 技术栈

- **运行时**：Node.js 24.x（engines 锁定 `24.x`）
- **语言**：TypeScript（CommonJS，esbuild-register / tsx 直接运行，无需预编译）
- **Telegram 协议**：teleproto（MTProto userbot）
- **插件架构**：`src/plugin/` 内置插件 + `plugins/` 外部插件，热重载（reload）
- **数据存储**：lowdb（JSON，运行时数据在 `assets/`，不入库）
- **进程管理**：pm2（`ecosystem.config.js`，内存上限 512M 自动重启）
- **其它**：sharp / canvas / better-sqlite3 原生模块、cron 定时任务、面板（panel）Web UI

## 依赖

`package.json` 主要依赖：

- `@modelcontextprotocol/sdk` ^1.32.2
- `@types/archiver` ^8.0.0
- `@types/better-sqlite3` ^9.6.0
- `@types/cron` ^2.4.3
- `@types/js-yaml` ^4.0.9
- `@types/lodash` ^4.17.28
- `@types/node` ^26.6.11
- `@types/opencc-js` ^1.4.2
- `@types/qrcode-terminal` ^0.12.2
- `@vitalets/google-translate-api` ^9.2.1
- `archiver` ^8.0.0
- `axios` ^1.22.0
- `better-sqlite3` ^13.2.0
- `canvas` ^3.2.4
- `cheerio` ^1.2.0
- `cron` ^4.4.2
- `dayjs` ^1.11.23
- `dotenv` ^18.0.10
- `emoji-db` ^16.0.1
- `esbuild` ^0.28.2
- `jimp` ^2.3.0
- `js-yaml` ^5.5.1
- `lodash` ^4.17.21
- `lowdb` ^8.0.2
- `lru-cache` ^11.5.4
- `modern-gif` ^2.0.4
- `node-schedule` ^2.1.2
- `opencc-js` ^1.4.2
- `p-limit` ^7.3.3
- `qrcode-terminal` ^0.12.0
- `runes` ^0.4.3
- `sharp` ^0.35.6
- `smartcrop-sharp` ^2.0.8
- `ssh2` ^1.15.0
- `telegraf` ^4.16.3
- `teleproto` ^1.236.0
- `tsconfig-paths` ^4.2.0
- `typescript` ^7.0.2

开发依赖：`esbuild-register`、`tsx`。

> 注意：sharp / canvas / better-sqlite3 是原生模块，换 Node 大版本时需要
> `pnpm rebuild` 或重装依赖（ABI 不跨大版本）。

## 一键安装

在你的服务器上直接运行（远程拉取安装脚本）：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/telebox/main/install.sh)
```

没有 curl 时用 wget：

```bash
bash <(wget -qO- https://raw.githubusercontent.com/EAlyce/telebox/main/install.sh)
```

已经克隆了仓库的话，也可以本地运行 `bash install.sh`。

已有登录 session 时，可直接导入 session 文件（config.json 或纯 session 字符串文件）免扫码登录：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/EAlyce/telebox/main/install.sh) --session-file /path/to/config.json
```

不带参数时脚本会交互提示输入 session 文件路径，直接回车跳过则生成配置模板手动填写。

脚本会：检查/安装 Node 24 与 pnpm → 克隆本仓库（已在仓库内运行时跳过克隆）→
`pnpm install` → 生成 `config.json` 模板（需填自己的 api_id / api_hash）→
可选 pm2 启动。脚本不含任何个人密钥，配置全部自己填。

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

## 目录

- `src/` 核心源码（插件管理器、工具库、面板）
- `src/plugin/` 内置插件
- `scripts/` 启动与工具脚本
- `plugins/` 外部插件目录（默认空，从插件仓库拷贝 `.ts` 进来）
- `assets/` 运行时数据（不入库）
- `config.json` 登录配置（不入库，勿提交）

## 安全说明

`config.json`（含 session）、`.env`、`assets/`、`logs/`、`temp/` 已被
`.gitignore` 排除。提交前请勿把密钥、token、session 写进代码或文档。

## 许可证

LGPL-2.1-only，见 [LICENSE](LICENSE)。

## 维护方式

本仓库按以下流程维护（人 + AI 协作）：

1. **发现问题**：在 VPS 上运行 telebox 时出现报错或功能异常，先看日志定位。
2. **改代码**：由 AI 助手（或维护者）修改源码，改前备份，只做确定安全的修复。
3. **自检**：改完跑 `pnpm exec tsc --noEmit` 类型检查，重启 telebox 查日志确认
   0 ERROR、插件正常加载。
4. **确认后提交**：自检通过后由维护者确认，才提交推送到本公开仓库。
5. **提交前脱敏**：逐行检查不含密钥、token、session、个人信息、服务器
   IP/域名；缓存与运行时产物（node_modules、assets、logs、temp 等）不入库。

## Bot 面板（panel，内置）

发一条指令，telebox 自动向官方 @BotFather 申请专属面板机器人，
不用手动建 bot、不用填 token、不用公网域名。之后在 bot 私聊里
用按钮管理 telebox（状态、插件、重启、日志、帮助），只认主人，
其他人发消息一律忽略。

### 命令（在 Telegram 里发，一条一条复制）

```
.panel
.panel status
.panel on
.panel off
.panel del
.panel help
```

- `.panel`：无 bot 时自动申请（显示名 TeleBox Panel，
  用户名 `telebox_<随机6位>_bot`，被占自动换名重试），
  有 bot 时直接回复 bot 链接；点开 bot 发 `/start` 用按钮菜单。
- `.panel off`：停用面板（停 bot 轮询，保留 bot）。
- `.panel del`：向 BotFather 注销 bot 并清理本地 token。
- token 只存本机 `assets/panel/config.json`（权限 600，不入库），
  日志只显示掩码。自动申请失败时可用 `.panel set <token>` 手动填
  自己建的 bot。
- 小程序（WebApp）零配置：默认自动隧道模式，发 `.panel` 后
  telebox 自动下载 cloudflared（按 amd64/arm64 架构）、免注册起
  Cloudflare quick tunnel 生成 https 地址、自动绑定 bot 菜单按钮；
  隧道地址变化时自动更新菜单按钮 URL。所有用户同一路径，
  不需要域名、证书或端口转发。面板 HTTP 只监听 127.0.0.1，
  小程序访问经 initData 验签且只认主人（及 `.panel admin` 添加的管理员）。
  有自有域名的用户可选 `.panel url https://你的域名` +
  `.panel tunnel manual` 改走自己的 HTTPS；`.panel tunnel off` 关闭隧道。


## 掉线看门狗（watchdog 插件）

telebox 掉线（session 失效、网络中断、进程异常）时自动推送告警，恢复后通知一次。走公益通道，零注册、不用自己搭邮箱服务器：

- **邮件**：填你的邮箱即可（Gmail、QQ 邮箱都行）。经 formsubmit.co 公益转发，首次会收到一封激活确认邮件，点一次 Activate，之后告警直达收件箱。
- **ntfy 手机推送**：手机装 ntfy App，订阅一个你自己起的随机 topic（长串、别人猜不到），掉线推送到手机。走 ntfy.sh 公共实例。

### 安装时选择

一键安装脚本会问：

```
Enable telebox drop alerts (watchdog)? [y/N]:
```

- 输入 `y` 后填告警邮箱（回车可跳过，之后在 Telegram 里再配）；
- 直接回车或输入 `n` 跳过，之后随时能开；
- 无交互安装（管道/脚本）：设置环境变量 `TELEBOX_WATCHDOG_EMAIL=你的邮箱` 即开启，不设置则不开启。
- 安装完成后脚本会用**红字**列出需要你手动做的事（如点 FormSubmit Activate 激活链接、装 ntfy App 订阅 topic、填 api_id/api_hash），只显示与你所选功能相关的项，照着做完再启动。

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

- 掉线：主题「⚠️ telebox 掉线告警」，正文写明探活连续失败次数和时间。每 5 分钟探活一次，连续 3 次失败（约 15 分钟）才告警，同一故障只发一次，不刷屏。
- 恢复：主题「✅ telebox 已恢复在线」，写明掉线时长。
- 测试：`.watchdog test` 发一条「🐕 telebox 看门狗测试通知」，收到说明通道正常。

### 常见问题

- **没收到邮件**：先查垃圾箱；首次使用必须点 formsubmit.co 的激活邮件，没激活前告警发不出来。激活后用 `.watchdog test` 验证。
- **ntfy 收不到**：确认 App 里订阅的 topic 和 `.watchdog ntfy` 设置的一字不差；topic 是公开频道，务必用随机长串，不要用 `telebox` 这种好猜的。
- **不想用了**：`.watchdog off` 关闭，不影响其他插件。
- **告警延迟**：探活间隔 5 分钟、连续 3 次失败才报，最迟约 15 分钟收到，这是防误报设计。
