# Changelog

## 1.0.0

- 全量转写为 Rust：grammers MTProto（原始 RPC）、axum 面板后端、单二进制部署，systemd 托管。
- 86 个插件全部编译内置（内置 25 + 官方 61），商城改为安装/启用/停用三态开关，高危插件名单保留。
- 数据兼容旧版：config.json session 字符串自动导入，assets 插件配置（lowdb JSONL）直接读写，面板配置与配对 Token 格式不变。
- 面板 API 67 条路由保留，auth/CORS/签名直链/备选隧道守卫与旧版一致；前端与 APK 协议兼容。
- collectbot、shift、pmcaptcha、workbench 持久队列语义保留；.restart 防重放保留。
