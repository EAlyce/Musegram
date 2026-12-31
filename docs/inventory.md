# Musegram Rust 全量转写 — 插件盘点清单

- 来源：`~/workspace/musegram-current`（0.28.3，只读文本盘点，未在该目录运行命令/构建）
- 范围：`src/plugin/*.ts` 内置 **25** 个 + `plugins-available/*.ts` 远程 **61** 个 = **86** 个
- 方法：逐文件读文件头（import/常量/数据路径）、description/help_text、cmdHandlers 与钩子声明；大文件（theme/pmcaptcha/shift/music 等数千行）未逐行审计尾部，子命令以 description 为准，转写该插件时须再通读全文核对钩子与数据文件细节。
- 约定：命令省略前缀（默认 `.`，可由 prefix 插件改）；「钩子」列：cmd=命令处理，listen=listenMessageHandler 监听消息，cron=cronTasks/定时器，panel=panelAdapter 面板配置，setup/cleanup=生命周期，workbench=工作台队列 handler。数据文件路径相对程序目录，`assets/<插件>/` 为 createDirectoryInAssets/resolvePluginAssetFile 常规落点，面板配置多为该目录下 panel_config.json（lowdbStore/openStore）。
- 通用外部依赖（几乎全部）：teleproto（Api/TelegramClient，Rust 侧对应 grammers 原始 RPC）、@utils/pluginBase、pluginManager、runtimeManager、pathHelpers、htmlEscape、safeGetMessages。下表「外部依赖」只列该插件特有项。

## 一、内置插件（src/plugin/，25 个）

| 插件 | 命令/别名（子命令） | 监听钩子 | 数据文件 | 特有外部依赖 |
|---|---|---|---|---|
| alias | alias set/del/ls | cmd | AliasDB（@utils/aliasDB） | loadPlugins 重载 |
| bf | bf [all/set/to/del]、hf [help]（回复备份文件恢复） | cmd, panel, setup/cleanup | assets/bf/bf_config.json；临时 tar.gz；恢复前 _restore_backup_<时间>/ | 系统 tar、gzip；lowdbStore |
| collectbot | collectscan [分钟/compare <源>] | cmd, listen（收藏 bot 媒体）, cron 每5分钟补扫, setup 启动补扫, workbench collectbot-inbox | assets/collectbot/processed.json；下载落 COLLECTBOT_BASE_DIR（默认 /root/Openlist）按扩展名分类；读 assets/shift/shift_v2.jsonl 做 compare | env COLLECTBOT_BOT_ID/OWNER_ID/BASE_DIR/STATE_DIR/PUBLIC_BASE_URL/TOKEN_SOURCE；Bot API api.telegram.org（仅通知）；MTProto 下载上限 4GB |
| debug | id、entity、msg、echo | cmd | temp/exit/entity_<id>.json、msg_<id>.json（超长时） | teleproto CustomFile |
| dig | dig <域名> [记录类型/@服务器/+选项] | cmd | 无 | 系统 dig（execFile，禁 AXFR/-f/-k/-y/-b/-t）；axios 查 api.ip.sb、ipinfo.io 归属地 |
| exec | exec <命令>（不经 shell） | cmd, setup/cleanup | 无 | child_process spawn，10 分钟超时/10MiB 输出上限 |
| help | help [命令]、h（隐藏别名） | cmd | 读 AliasDB | pluginManager listCommands |
| keep_online | keep_online | cmd, cron 每分钟55秒, panel | temp/keep_online/keep_online.txt（外部看门狗契约，勿改名） | safeGetMe |
| kitt | kitt add/ls [-v]/rm/on/off（三行式 JS 匹配→执行，新任务默认禁用） | cmd, listen（对所有来信跑 JS 规则，编辑事件可选 MUSEGRAM_LISTENER_HANDLE_EDITED） | assets/kitt/kitt_config.json | axios、lodash、dayjs、cron；data: URL 动态 import 执行用户 JS（Rust 转写最大难点：需 JS 引擎或等价脚本层） |
| leech | leech session/chat/jobs/stats/db/help | cmd | LeechDB 本地 SQLite（@utils/leech/*，含 leech_actions 结构化日志表） | — |
| loglevel | loglevel [debug/info/warning/error/silent] | cmd | 无（内存 logger 等级） | @utils/logger |
| memory | memory/健康与 leakfix 相关命令（以 description 为准） | cmd, 定时采样（超阈值 soft reload/hard exit，streak/cooldown） | assets/health/config.json（兼容 reload 旧目录） | os/fs、execSync、reloadRuntime |
| panel | panel [status/on/off/del/help/set <token>/url/tunnel auto\|cloudflare\|manual\|off\|fallback on\|off/port/bind/name/admin add\|del\|list/open] | cmd（Bot 私聊面板+WebApp 小程序，@utils/panel/*） | panel configStore（token/管理员/端口/隧道配置） | @BotFather 自动申请 bot；Cloudflare Tunnel、localhost.run 备选隧道；HTTP 服务 |
| ping | ping（延迟/代理链路检测） | cmd | 读 config.json 代理配置 | 系统 ping（execFile）、net/http/https/dns；env ALL_PROXY/HTTPS_PROXY/HTTP_PROXY |
| prefix | prefix [set/add/del/help] | cmd | .env（持久化前缀） | loadPlugins 重载 |
| re | re [消息数 N] [复读次数 M]（回复消息） | cmd | 无 | ForwardMessages，禁转发时复制发送 |
| reload | reload/exit 类（重载运行时/退出，状态消息跨重启续编） | cmd | temp/exit/msg.json | postReloadMessage（InputPeer 快照） |
| sendLog | sendlog [set <目标>/clean] | cmd | SendLogDB（@utils/sendLogDB）；读 logs/musegram.log、~/.pm2/logs/*、/var/log/musegram/* | env PM2_LOG_DIR |
| sudo | sudo（授权用户/对话以主人身份执行命令；env MUSEGRAM_SUDO_PREFIX） | cmd, listen（sudo 前缀消息分发；黑名单 exec/tpm/bf/update/ssh/sudo/kitt，含别名解析） | SudoDB（@utils/sudoDB） | AliasDB |
| sure | sure（白名单用户/对话/消息自动确认类） | cmd, listen | SureDB（@utils/sureDB） | — |
| switch | switch go/status（teleproto↔mtcute 版本互切） | cmd | versionSwitchState/Progress 状态文件；两版 config.json session | @mtcute/convert 离线转 session；spawnTsxDetached 拉起另一版 |
| theme | theme（Telegram 主题创建/应用，文件约4750行） | cmd | 临时主题文件 | big-integer、CustomFile、crypto |
| tpm | tpm search/i/install/update/uninstall/enable/disable/源管理等（远程插件管理，文件约1500行） | cmd | plugins/ 目录（已装远程插件）、assets 下插件记录（url/desc/sha256）、内置插件启停状态 | pluginCatalog（官方清单固定 commit、sha256 校验、高危插件名单）、builtinPlugins |
| update | update（git 拉取+pnpm install+重启；自动更新/autofix 跨重启续跑） | cmd, 启动续跑 autofix | ~/.musegram/auto_update.json、~/.musegram/autofix.json | git、pnpm（@utils/pnpm_install）；复用 reload/tpm |
| watchdog | watchdog（邮件/ntfy/heartbeat 心跳告警） | cmd, panel, 定时 heartbeat | assets/watchdog/watchdog_config.json | 外部邮件/ntfy/heartbeat URL（fetch） |

## 二、远程插件（plugins-available/，61 个）

版本号为文件头 `@musegram-plugin-version`。

| 插件（版本） | 命令/别名（子命令） | 监听钩子 | 数据文件 | 特有外部依赖 |
|---|---|---|---|---|
| aban 1.1.2 | ban、sb（批量封禁+举报，约1670行） | cmd, panel | assets/aban/（lowdb） | big-integer、p-limit（动态 import，缺失内置兜底）、tgApi reportSpam |
| acron 1.0.3 | acron send/copy/forward/del/del_re/pin/unpin/cmd 等定时任务 | cmd, cron（cronManager 动态注册）, panel | assets/acron/acron_config.json | cron 包、tlRevive |
| admin_board 1.0.2 | admin_board（管理员活跃看板/锁座） | cmd, panel | assets/admin_board/seat_locks.json、avg_cache.json | lowdbStore |
| aff 1.0.2 | aff [序号/list/save/...] | cmd, panel, setup/cleanup | assets/aff/（lowdb，多条 aff） | — |
| annualreport 1.0.3 | annualreport（年度报告） | cmd, setup/cleanup | assets/annualreport/（lowdb） | axios |
| atadmins 1.1.1 | atadmins [附言] | cmd, panel | assets/atadmins/panel_config.json | — |
| atall 1.1.1 | atall [附言] | cmd, panel | assets/atall/panel_config.json | — |
| audio_to_voice 1.0.2 | audio_to_voice（回复音频） | cmd | temp 转换文件 | 系统 FFmpeg |
| autodel 1.1.1 | autodel [时间/global/list/cancel]（按聊天删自己全部消息） | cmd, listen（自己消息入队定时删）, panel, cleanup | assets/autodel/ SQLite（better-sqlite3） | better-sqlite3 |
| autodelcmd 1.0.3 | autodelcmd（只删命令消息规则管理，约1260行） | cmd, listen（命令消息匹配规则）, panel | assets/autodelcmd/config.json；temp/autodelcmd_exit_msgs.json | AliasDB |
| autorepeat 1.1.2 | autorepeat on/off/allon/alloff/list/set（5分钟5人同内容自动复读） | cmd, listen（群消息计数）, panel | assets/autorepeat/autorepeat.json | lowdbStore |
| bin 1.0.2 | bin <卡头6-8位> | cmd | 无 | 外部 Bincheck/Binlist 接口（fetch/axios，卡头外发） |
| checkin 1.0.4 | checkin（定时签到：目标 bot 命令/按钮回调，随机延迟窗口） | cmd, 定时器（每日窗口）, panel, listen（添加目标交互） | assets/checkin/ 配置（targets/botToken/pushChatId 等） | https（Bot API 推送） |
| clean 1.0.2 | clean deleted-pm/deleted-member/blocked-pm/blocked 等 [rm/search] | cmd | 无 | banUtils |
| clean_member 1.1.1 | clean_member（按条件清群成员，约900行） | cmd, panel | assets/clean_member/ 缓存（clean_member_cache）+ panel_config | lowdbStore |
| clear_sticker 1.0.2 | clear_sticker、cs [数量] | cmd | 无 | big-integer |
| convert 1.0.2 | convert（繁简转换/Gemini AI 转换类） | cmd, panel | assets/convert/gemini_config.db（SQLite，存 API key） | axios（Gemini API）、better-sqlite3、opencc-js、execFile |
| copy_sticker_set 1.0.2 | copy_sticker_set、css <贴纸包> [名称] [limit=] | cmd | 无 | — |
| da 1.0.2 | da true/stop/status（删自己在当前群全部历史） | cmd（长任务） | assets/da/（lowdb 任务状态） | big-integer |
| dc 1.0.2 | dc [目标]（查数据中心） | cmd | 无 | — |
| diss 1.0.2 | diss | cmd | 无 | axios api.oddfar.com |
| dme 1.0.3 | dme [数量]（防撤回删自己消息，约1440行） | cmd | assets/dme/dme_troll_image.png（远程图缓存） | CustomFile；raw.githubusercontent.com 图片 |
| eat 1.0.3 | eat（头像合成表情图） | cmd, panel | 远程素材缓存（内存 Map 上限100） | sharp、axios |
| eatgif 1.0.3 | eatgif（头像合成 GIF） | cmd, panel | assets/eatgif/ 素材缓存、temp/eatgif/ | sharp、axios、modern-gif、big-integer、execFile（FFmpeg） |
| encode 1.0.2 | encode（帮助）、b64encode、b64decode、urlencode、urldecode | cmd | 超长结果 txt 文件 | — |
| fbi 1.0.2 | fbi det/sur/obs/loc/ssv/cache/help（跨群追踪；启用即缓存公开群消息） | cmd, listen（缓存群消息+蹲守下一条）, panel | assets/fbi/ 缓存（每群≤3000条/30天） | lowdbStore |
| getstickers 1.0.3 | getstickers（回复贴纸打包 ZIP） | cmd | assets/getstickers/ 临时下载、pack.txt | archiver、big-integer、CustomFile、系统 FFmpeg（webp/tgs/mp4→gif） |
| gif 1.0.2 | gif（视频转 GIF 贴纸） | cmd, panel | assets/gif/ 配置（lowdb）、temp 转换文件 | execFile（FFmpeg） |
| git 1.4.1 | git、gitlogin、gitrepos、gitrepo、gitprs、gitpr、gitmerge、gitmergeall、gitissues、gitissue、gitreleases、gitcommits、gitbranches、gittags、gitactions、gitstar、gitunstar、gitfork、gitcheck、gitsearch、gitnotif、gitclose、gitreopen、gitgists 等（扁平命令） | cmd, panel（Token 在面板填） | assets/git/（lowdb，存邮箱/用户名/Token） | axios GitHub API |
| goodnight 1.0.2 | goodnight、gn on/off/utc±N（早晚安统计，默认关） | cmd, listen（整条匹配早晚安词）, panel | assets/goodnight/（lowdb，按群/日） | dayjs |
| google 1.0.2 | google、g <关键词> [-n 条数] | cmd, panel | assets/google/ panel_config | axios 抓 google.com/search；回退 Firecrawl api.firecrawl.dev（env GOOGLE_FIRECRAWL=off 禁用） |
| gt 1.0.2 | gt [目标语言] <文本>（回复消息翻译） | cmd | 无 | 动态 import @vitalets/google-translate-api |
| his 1.0.3 | his [目标] [数量]/help | cmd | 无 | — |
| ids 1.0.4 | ids [目标]/help | cmd | 无 | tgApi withFloodRetry |
| keyword 1.1.1 | keyword（关键词任务：回复/删除/封禁/限制，约1030行） | cmd, listen（群消息匹配，含正则 ReDoS 防护）, panel | assets/keyword/ SQLite（better-sqlite3） | better-sqlite3、banUtils |
| listusernames 1.0.2 | listusernames | cmd | 无 | — |
| lottery 1.0.2 | lottery（群抽奖，约1830行） | cmd, listen（参与消息）, panel, 定时开奖 | assets/lottery/ SQLite + lowdb | better-sqlite3、big-integer、entityHelpers |
| manage_admin 1.0.2 | manage_admin add/rm/ls | cmd | 无 | — |
| mode 1.1.2 | mode [模式名/del/全局/黑白名单...]（自己消息自动套格式） | cmd, listen（自己纯文本消息自动编辑，命令与 / 开头跳过）, panel | assets/mode/（lowdb，per-chat/全局/黑白名单） | lodash |
| music 1.0.4 | music（YouTube 音频下载，约2410行） | cmd, panel | assets/music/ 配置、temp/music/ 下载 | yt-dlp、FFmpeg（execFile/spawn）、https/http、lowdbStore |
| music_bot 1.1.1 | music_bot search/kugou/kuwo/qq/netease/vk/ym；mbs、mbkg、mbkw、mbqq、mbne、mbvk、mbym、netease | cmd（转发第三方音乐 bot 点选首结果） | 无（botRelay 状态） | @music_v1bot、@vkmusic_bot、@ttaudiobot、@Music163bot 等第三方 bot |
| name 1.2.2 | name、acn save/on/off/mode/style/order/tz/show/update/reset/status/config 等（自动昵称，约2100行） | cmd, cron 每分钟更新昵称, panel（实时预览） | assets/name/（lowdb：原始昵称/模式/样式/天气地点） | cronManager；天气接口（axios/fetch，以全文为准） |
| openlist 1.0.2 | openlist（OpenList 管理/文件操作，约980行） | cmd | assets/openlist/（lowdb 配置） | axios OpenList API；exec/execFile；GitHub OpenList releases 下载 |
| oxost 1.0.2 | oxost（上传文件到 0x0.st 图床类） | cmd | 无 | axios（FormData 上传 0x0.st） |
| parsehub 1.0.3 | parsehub <链接>（回复含链接消息） | cmd（轮询第三方 bot 结果） | assets/parsehub/（配置/缓存） | @ParseHubot 第三方 bot、botRelay |
| pic_to_sticker 1.0.3 | pic_to_sticker、pts [表情] | cmd, panel | assets/pic_to_sticker/ 配置、temp 转换文件 | sharp |
| pmcaptcha 1.5.1 | pmcaptcha（私聊验证四层：放行/拦截策略/表情+算数验证/处置开关，约4760行） | cmd, listen（陌生人私聊拦截验证）, panel, workbench（防爆破批量处置 long 队列）, setup/cleanup | assets/pmcaptcha/（lowdb：白名单/黑名单/已验证/initiated_bot_ids 等） | big-integer、workbench、safeGetMe |
| qr 1.0.2 | qr（二维码生成/识别） | cmd | 系统临时目录文件 | 系统 qrencode、zbarimg（zbar-tools），不自动装包 |
| rate 1.0.2 | rate（法币/加密货币汇率，约820行） | cmd | 无 | axios CoinGecko 等汇率接口 |
| sendat 1.0.2 | sendat（定时/间隔发送消息任务） | cmd, cron（cronManager 动态注册）, panel | assets/sendat/（lowdb 任务表） | — |
| shift 1.5.3 | shift（消息转发/定向备份方案，约4330行） | cmd, listen（源群新消息转发，teleproto NewMessage 事件）, panel, workbench 队列 | assets/shift/ SQLite（better-sqlite3）+ shift_v2.jsonl 方案数据 | better-sqlite3、entityHelpers、CustomFile |
| soutu 1.0.2 | soutu [help/h]（回复图片搜图） | cmd | 无 | axios 上传 0x0.st；Google Lens/Yandex 链接 |
| speedtest 1.3.1 | speedtest、st [服务器ID/list/test/...]（含 speedlink） | cmd, panel | assets/speedtest/ 配置、temp 测速文件/结果图 | axios、sharp（结果图）、net、execFile（测速二进制/系统工具）、speedlinkCore |
| ssh 1.1.1 | ssh（SSH 服务/密钥/防火墙管理，约1390行） | cmd, panel | assets/ssh/ 配置、temp 文件；系统 /etc/iptables/rules.v4 等 | archiver、dayjs、execFile（iptables-save 等系统命令）、net |
| sticker 1.0.2 | sticker（收藏贴纸到默认贴纸包等） | cmd | assets/sticker/config.json（sticker_default_pack） | lowdbStore |
| sticker_to_pic 1.0.2 | sticker_to_pic（回复贴纸转 JPG/PNG） | cmd | temp 转换文件 | 系统 ImageMagick convert（只检测不装包） |
| sub 1.1.1 | sub（Sub-Store Docker 管理） | cmd, panel | /root/sub-store/docker-compose.yml、/root/sub-store/.secret、/root/sub-store-data/ | exec bash（docker compose、curl ifconfig.me） |
| sunremove 1.1.1 | sunremove | cmd, panel（自定义渲染页） | 无 | — |
| trace 1.0.2 | trace [表情]/kw add/kw del/status/clean confirm 等（自动 Reaction 追踪） | cmd, listen（目标用户/关键字消息自动回应）, panel | assets/trace/（lowdb 追踪名单/关键字） | big-integer |
| warp 1.0.3 | warp（Cloudflare WARP/WireGuard 配置，约1030行） | cmd | 系统 WireGuard 配置文件（sudo tee 写入） | axios（WARP 注册接口）、exec/spawn sudo、crypto 生成密钥对 |
| weather 1.0.2 | weather [地点] | cmd | 无 | Open-Meteo API（fetch/axios） |

## 三、转写注意事项（盘点结论）

1. 总数 86（内置 25 + 远程 61），与任务给定的远程 61 个一致。
2. 监听型插件（listen）是 Rust 侧事件分发重点：collectbot、kitt、sudo、sure、autodel、autodelcmd、autorepeat、checkin、fbi、goodnight、keyword、lottery、mode、pmcaptcha、shift、trace；其余多为纯命令或 cron/panel。
3. cron/定时型：keep_online（每分钟55秒）、collectbot（5分钟）、acron、sendat、name（每分钟）、checkin（每日窗口）、memory/watchdog（采样/心跳定时器）。
4. 数据层三类：lowdbStore JSON（多数 panel_config 与插件配置）、better-sqlite3（autodel、keyword、lottery、shift、convert、leech）、裸文件（bf tar.gz、keep_online.txt、prefix .env、collectbot processed.json、shift_v2.jsonl、sub 的 /root/sub-store*、ssh/warp 的系统文件）。Rust 侧需保持路径与格式兼容或提供迁移。
5. 系统命令依赖：tar/gzip、dig、ping、FFmpeg（audio_to_voice/getstickers/gif/music/eatgif）、ImageMagick（sticker_to_pic）、qrencode/zbarimg（qr）、yt-dlp（music）、git/pnpm（update）、docker（sub）、iptables/ssh 工具（ssh）、sudo/wg（warp）。
6. 第三方 bot 中继：music_bot、parsehub（botRelay 锁与基线）；第三方 HTTP 接口：bin、diss、google/Firecrawl、gt、rate、weather/Open-Meteo、soutu/oxost 的 0x0.st、convert 的 Gemini、git 的 GitHub API、openlist API、dig 的 ip.sb/ipinfo。
7. kitt 的用户 JS 执行、exec 的任意命令、sudo/sure 的身份分发、pmcaptcha/shift 的 workbench 队列，是语义等价转写的高风险点，须单独设计。
