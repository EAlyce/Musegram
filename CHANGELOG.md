# Changelog

## 1.1.1

- 插件启停真正生效：主分发按安装/启用状态门禁命令、on_message 与 on_start，内置插件以真实开关为准；面板与 .tpm 共用统一状态格式，互不覆盖，面板内置插件页读真实开关。
- 面板运行指令加自发消息抑制，只执行一次；.restart 与面板 bot 重启均防重放（退出前同步更新状态、确认 offset 并记录已处理消息）。
- pmcaptcha 防爆破先判白名单与已验证豁免，再计数处置；HTML 转义解析修复中文与 emoji 切片崩溃。
- 别名分发与前缀热生效；sudo 黑名单补全并按实际别名格式解析；.reload 入口删除，只保留 .restart，名字兜底分发收紧。
- 面板设置对齐插件真实配置文件与字段（alias、sudo、sendLog、update、memory），列表类型存数组；尾斜杠路由规范化、CORS 同域判定忽略端口、botRunning 为真实状态、日志可读 journal。
- Store 并发安全：全局锁、唯一临时文件、update 原子化；.update 改为 GitHub Release 二进制下载校验替换，不再走 git 与 pnpm；setMyName 限流退避持久化，更新缺口日志降级。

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
