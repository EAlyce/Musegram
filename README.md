# TeleBox

Telegram userbot 框架（个人维护版）。插件不在本仓库，见配套插件仓库
[EAlyce/telebox-plugins](https://github.com/EAlyce/telebox-plugins)。

## 版本标准

版本号唯一来源是 `package.json` 的 `version`（SemVer）。help、update、Telegram
登录设备显示、User-Agent 全部读它，不硬编码。GitHub Release 标签为
`v<version>`，由 daily-release workflow 每天凌晨 1 点检查新提交后自动发布。
登录设备页显示：设备名 `TeleBox`，应用版本与 `package.json` 一致。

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
