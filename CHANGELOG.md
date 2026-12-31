# Changelog

## 1.1.0

- 面板 API 补齐：TPM 全量更新与 SSE 进度流、插件上传安装（校验后存入待编译目录）、Sub-Store 原始 .tgz 数据恢复、sunremove 被踢用户名单与解除封禁，面板路由不再返回 501。
- kitt 用户 JavaScript 改为嵌入 QuickJS 引擎执行，沙箱限额（内存、栈、超时），上下文变量与旧版对齐（msg/client/axios/lodash/dayjs/formatEntity/run）。
- 旧 SQLite 数据启动自动迁移：alias、sendLog、sudo、sure、keyword、lottery、leech、autodel 与 shift 旧库迁入现数据格式，幂等合并，旧库改名备份。
- switch 实际版本切换与 speedlink 多服务器测速实现；插件面板编辑器 schema 全量接入，面板改动落到插件真实配置文件。
- FBI 缓存改为紧凑索引加分片落盘，常驻内存大幅下降；86 插件命令注册表与面板 schema 自动化冒烟覆盖，clippy 全量通过。
- Release 提供 linux x86_64 与 aarch64 双架构二进制，install.sh 按架构下载。

## 1.0.0

- 全量转写为 Rust：grammers MTProto（原始 RPC）、axum 面板后端、单二进制部署，systemd 托管。
- 86 个插件全部编译内置（内置 25 + 官方 61），商城改为安装/启用/停用三态开关，高危插件名单保留。
- 数据兼容旧版：config.json session 字符串自动导入，assets 插件配置（lowdb JSONL）直接读写，面板配置与配对 Token 格式不变。
- 面板 API 67 条路由保留，auth/CORS/签名直链/备选隧道守卫与旧版一致；前端与 APK 协议兼容。
- collectbot、shift、pmcaptcha、workbench 持久队列语义保留；.restart 防重放保留。
