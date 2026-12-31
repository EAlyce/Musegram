# Musegram

Telegram userbot framework，Rust 实现（grammers MTProto + axum 面板），单二进制部署。

## 安装

```bash
curl -fsSL https://github.com/EAlyce/Musegram/releases/latest/download/install.sh | bash
```

或下载 Release 中的对应架构二进制，准备 `config.json`（`api_id` / `api_hash`，见 my.telegram.org），直接运行，首次按提示输入手机号与验证码登录。

已有旧版（Node）实例可直接复用同一目录：`config.json`（含 session 字符串自动导入）、`assets/` 插件配置、`.env` 前缀均兼容。

## 特性

- 86 个插件编译内置（内置 25 + 官方 61），命令前缀默认 `.`，`.help` 查看全部命令
- 命令身份只认主人固定 ID；sudo 委托黑名单（exec/tpm/bf/update/ssh/sudo/kitt）
- 面板：Telegram Mini App + APK 配对 Token，插件商城启停三态、设置、OpenList 文件管理
- collectbot：收藏 bot 媒体经 MTProto 下载落盘 OpenList 分类目录
- shift：消息转发规则与定向备份队列；pmcaptcha 私聊验证四层
- systemd 托管，`.restart` 防重放

## 构建

```bash
cargo build --release
```
