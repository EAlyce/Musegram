/**
 * Built-in plugins: shipped in src/plugin/ (official feature plugins in
 * src/plugin/official/), never installable from the plugin store. Core
 * plugins cannot be disabled; official, self-use and auto side-effect
 * plugins (message listeners / cron / timers / setup-time automation,
 * e.g. autodelcmd auto-deleting command messages) default OFF and must
 * be switched on explicitly by the user (panel Settings -> 内置插件 or
 * `.tpm enable <name>`); a disabled built-in is never even loaded, so
 * its listeners and timers cannot fire. Pure command system plugins
 * keep their historical default-on behaviour. Official and self-use
 * plugins are toggled in panel Settings ->
 * 内置插件. The store only lists third-party sources plus a read-only
 * official built-in tab.
 */
import fs from "fs";
import path from "path";
import { createDirectoryInAssets } from "@utils/pathHelpers";

export interface BuiltinPluginInfo {
  name: string;
  label: string;
  /** Core plugins are always on and cannot be toggled. */
  core: boolean;
  /**
   * Owner self-use plugins moved out of the store: still shipped as
   * built-in, but default OFF for other installs (opt in via panel
   * Settings -> 内置插件). Never listed in the store catalog.
   */
  selfUse?: boolean;
  /**
   * Official feature plugin (src/plugin/official/): built-in, default
   * OFF, toggled in panel Settings. Store shows it read-only only.
   */
  official?: boolean;
  /**
   * Auto side-effect plugin: registers a message listener, cron/timer
   * task or setup-time automation that acts without a user command.
   * Such plugins must never be enabled by default or by installing;
   * the user enables them explicitly. Classification is by source scan
   * (listenMessageHandler / cronTasks / cron libs / setInterval /
   * setup) and is re-checked for third-party installs in pluginCatalog.
   */
  auto?: boolean;
}

/** Built-ins that default OFF (opt-in via Settings). */
function defaultsOff(x: BuiltinPluginInfo): boolean {
  return !!x.selfUse || !!x.official || !!x.auto;
}

export const BUILTIN_PLUGINS: BuiltinPluginInfo[] = [
  // Core: framework infrastructure, always enabled.
  { name: "help", label: "帮助", core: true },
  { name: "panel", label: "Bot 面板", core: true },
  { name: "tpm", label: "插件管理器", core: true },
  { name: "prefix", label: "命令前缀", core: true },
  { name: "alias", label: "命令别名", core: true },
  { name: "reload", label: "重载", core: true },
  { name: "update", label: "框架更新", core: true },
  // Toggleable system plugins.
  { name: "agent", label: "Agent 智能体", core: false },
  { name: "bf", label: "备份恢复", core: false },
  { name: "debug", label: "调试", core: false },
  { name: "exec", label: "执行系统命令", core: false },
  { name: "kitt", label: "K.I.T.T 触发器", core: false, auto: true },
  { name: "leech", label: "Leech 下载", core: false },
  { name: "loglevel", label: "日志级别", core: false },
  { name: "memory", label: "内存监控", core: false, auto: true },
  { name: "ping", label: "Ping", core: false },
  { name: "re", label: "复读", core: false },
  { name: "sendLog", label: "发送日志", core: false },
  { name: "sudo", label: "Sudo 权限", core: false, auto: true },
  { name: "sure", label: "Sure 代发权限", core: false, auto: true },
  { name: "switch", label: "版本切换", core: false },
  { name: "watchdog", label: "掉线看门狗", core: false, auto: true },
  // Self-use: owner plugins, built-in but default off, not in store.
  { name: "collectbot", label: "收藏接管", core: false, selfUse: true, auto: true },
  { name: "dig", label: "DNS 查询", core: false, selfUse: true },
  { name: "keep_online", label: "保活心跳", core: false, selfUse: true, auto: true },
  // Official feature plugins: built-in, default off.
  { name: "aban", label: "aban", core: false, official: true },
  { name: "acron", label: "定时发送/转发/复制/置顶/取消置顶/删除消息/", core: false, official: true, auto: true },
  { name: "admin_board", label: "admin_board", core: false, official: true },
  { name: "aff", label: "✈️ 机场Affiliate信息管理", core: false, official: true, auto: true },
  { name: "ai", label: "管理 API 配置", core: false, official: true },
  { name: "aitc", label: "aitc", core: false, official: true },
  { name: "annualreport", label: "📊 年度报告插件", core: false, official: true, auto: true },
  { name: "atadmins", label: "👮 一键 AT 管理员", core: false, official: true },
  { name: "atall", label: "📢 AtAll", core: false, official: true },
  { name: "audio_to_voice", label: "🎙️ 音频转语音", core: false, official: true },
  { name: "autochangename", label: "autochangename", core: false, official: true, auto: true },
  { name: "autodel", label: "🕒 定时自动删除消息", core: false, official: true, auto: true },
  { name: "autodelcmd", label: "🗑️ 自动删除命令消息插件", core: false, official: true, auto: true },
  { name: "autorepeat", label: "autorepeat", core: false, official: true, auto: true },
  { name: "banana", label: "Nano-Banana 图像编辑插件", core: false, official: true },
  { name: "bgp", label: "🌐 BGP路由图查询工具", core: false, official: true },
  { name: "biko", label: "biko", core: false, official: true },
  { name: "bin", label: "BIN 查询插件", core: false, official: true },
  { name: "bizhi", label: "高品质壁纸", core: false, official: true },
  { name: "botmzt", label: "妹子图片插件 - 从 获取各类图片", core: false, official: true },
  { name: "bs", label: "保送被回复的消息至指定目标", core: false, official: true },
  { name: "bulk_delete", label: "回复消息并使用 bd, 删除从被回复的消息到当前", core: false, official: true },
  { name: "calc", label: "🧮 计算器插件", core: false, official: true },
  { name: "checkapi", label: "🔍 API 检测 v6", core: false, official: true },
  { name: "checkin", label: "checkin", core: false, official: true, auto: true },
  { name: "clean", label: "clean", core: false, official: true },
  { name: "clean_member", label: "clean_member", core: false, official: true },
  { name: "clear_sticker", label: "🧹 清理群内贴纸消息", core: false, official: true },
  { name: "codex_image", label: "通过codex调用gpt-image-2", core: false, official: true },
  { name: "convert", label: "convert", core: false, official: true },
  { name: "copy_sticker_set", label: "📦 复制贴纸包", core: false, official: true },
  { name: "cosplay", label: "cosplay", core: false, official: true },
  { name: "crazy4", label: "疯狂星期四文案插件", core: false, official: true },
  { name: "cy", label: "词云", core: false, official: true, auto: true },
  { name: "da", label: "群组消息批量删除插件", core: false, official: true },
  { name: "dbdj", label: "点兵点将", core: false, official: true },
  { name: "dc", label: "获取指定用户或当前群组/频道的 DC", core: false, official: true },
  { name: "deepwiki", label: "deepwiki", core: false, official: true, auto: true },
  { name: "diss", label: "🗣️ 儒雅随和版祖安语录", core: false, official: true },
  { name: "dme", label: "智能防撤回删除插件", core: false, official: true },
  { name: "duckduckgo", label: "DuckDuckGo 搜索（TLS 伪装 + F", core: false, official: true },
  { name: "eat", label: "表情包插件，智能缓存机制，首次使用自动下载配置", core: false, official: true },
  { name: "eatgif", label: "生成头像融合动图", core: false, official: true },
  { name: "encode", label: "编码解码工具插件", core: false, official: true },
  { name: "epic", label: "⚙️ Epic 限免游戏", core: false, official: true },
  { name: "fadian", label: "从远程配置随机生成发电语录", core: false, official: true },
  { name: "fbi", label: "FBI 跨群组追踪", core: false, official: true, auto: true },
  { name: "getstickers", label: "🧩 贴纸包打包下载", core: false, official: true },
  { name: "gif", label: "GIF 和视频转贴纸插件", core: false, official: true },
  { name: "git_PR", label: "通过Git API管理PR", core: false, official: true },
  { name: "goodnight", label: "goodnight", core: false, official: true, auto: true },
  { name: "google", label: "Google 搜索（直抓 + Firecrawl", core: false, official: true },
  { name: "gt", label: "gt", core: false, official: true },
  { name: "his", label: "消息历史查询插件", core: false, official: true },
  { name: "hitokoto", label: "hitokoto", core: false, official: true },
  { name: "httpcat", label: "HTTP猫猫图片", core: false, official: true },
  { name: "ids", label: "用户信息查询插件", core: false, official: true },
  { name: "im", label: "im", core: false, official: true, auto: true },
  { name: "ip", label: "ip", core: false, official: true },
  { name: "isalive", label: "isalive", core: false, official: true },
  { name: "javdb", label: "JavDB 番号查询", core: false, official: true },
  { name: "jupai", label: "举牌小人", core: false, official: true },
  { name: "keyword", label: "关键词回复管理", core: false, official: true, auto: true },
  { name: "kkp", label: "🎲 随机色色视频获取", core: false, official: true },
  { name: "komari", label: "komari", core: false, official: true },
  { name: "listusernames", label: "📋 listusernames - 列出公开群组", core: false, official: true },
  { name: "lottery", label: "lottery", core: false, official: true, auto: true },
  { name: "lu_bs", label: "鲁小迅整点报时", core: false, official: true, auto: true },
  { name: "manage_admin", label: "管理管理员", core: false, official: true },
  { name: "mode", label: "📌 消息模式插件", core: false, official: true, auto: true },
  { name: "moyu", label: "摸鱼日报", core: false, official: true },
  { name: "music", label: "🎵 音乐下载助手", core: false, official: true, auto: true },
  { name: "music_bot", label: "多音源音乐搜索", core: false, official: true },
  { name: "netease", label: "netease", core: false, official: true },
  { name: "news", label: "🔧 NEWS", core: false, official: true },
  { name: "nezha", label: "nezha", core: false, official: true },
  { name: "nodeseek", label: "NodeSeek 论坛每日签到，领取鸡腿", core: false, official: true, auto: true },
  { name: "ntp", label: "NTP 对时", core: false, official: true },
  { name: "openlist", label: "OpenList 管理", core: false, official: true },
  { name: "oxost", label: "文件上传到 0x0.st", core: false, official: true },
  { name: "pangu", label: "📝 Pangu 消息格式化插件", core: false, official: true, auto: true },
  { name: "parsehub", label: "链接解析插件状态：初始化状态、忽略消息 ID", core: false, official: true },
  { name: "pic_to_sticker", label: "图片转贴纸配置", core: false, official: true, auto: true },
  { name: "pmcaptcha", label: "pmcaptcha", core: false, official: true, auto: true },
  { name: "portball", label: "🔇 临时禁言工具 - 回复消息实现XX秒禁言", core: false, official: true },
  { name: "premium", label: "🎁 群组大会员统计插件", core: false, official: true },
  { name: "qr", label: "📱 QR 二维码插件", core: false, official: true },
  { name: "quote", label: "quote", core: false, official: true },
  { name: "rate", label: "加密货币汇率查询 & 数量换算", core: false, official: true },
  { name: "restore_pin", label: "📌 恢复置顶插件", core: false, official: true },
  { name: "rev", label: "🔄 反转插件", core: false, official: true },
  { name: "save", label: "save", core: false, official: true, auto: true },
  { name: "say", label: "say", core: false, official: true, auto: true },
  { name: "search", label: "强大的多频道资源搜索插件，具备高级功能：", core: false, official: true },
  { name: "sendat", label: "sendat", core: false, official: true, auto: true },
  { name: "service", label: "service", core: false, official: true },
  { name: "shift", label: "智能转发助手 - 自动转发消息到指定目标", core: false, official: true, auto: true },
  { name: "soutu", label: "回复图片进行搜图", core: false, official: true },
  { name: "speedlink", label: "⚡️ 网络速度测试工具 (多服务器)", core: false, official: true },
  { name: "speedtest", label: "⚡️ 网络速度测试工具 | SpeedTest ", core: false, official: true },
  { name: "ssh", label: "SSH管理和服务器配置", core: false, official: true, auto: true },
  { name: "sticker", label: "sticker", core: false, official: true },
  { name: "sticker_to_pic", label: "sticker_to_pic", core: false, official: true },
  { name: "sub", label: "Sub-Store 管理", core: false, official: true },
  { name: "subinfo", label: "📈 订阅链接多维度查询工具", core: false, official: true },
  { name: "sum", label: "群消息总结插件", core: false, official: true, auto: true },
  { name: "sunremove", label: "一键解除被自己做掉的用户", core: false, official: true },
  { name: "t", label: "🚀 文字转语音/音乐插件", core: false, official: true },
  { name: "teletype", label: "teletype", core: false, official: true, auto: true },
  { name: "theme", label: "🎨 主题转换", core: false, official: true, auto: true },
  { name: "tmp_admin", label: "临时管理员", core: false, official: true },
  { name: "trace", label: "自动回应消息", core: false, official: true, auto: true },
  { name: "tts", label: "微软 Azure TTS 配置：Key、Regi", core: false, official: true },
  { name: "uai", label: "uai", core: false, official: true },
  { name: "warp", label: "Cloudflare WARP 管理", core: false, official: true },
  { name: "weather", label: "🌡️ 温度: °C", core: false, official: true },
  { name: "whois", label: "whois", core: false, official: true },
  { name: "xmsl", label: "🤢 羡慕死了插件 - 快速赛博乞讨", core: false, official: true },
  { name: "yinglish", label: "💋 淫语翻译", core: false, official: true },
  { name: "yt-dlp", label: "yt-dlp", core: false, official: true },
  { name: "yvlu", label: "生成文字语录贴纸", core: false, official: true, auto: true },
  { name: "zhijiao", label: "掷筊", core: false, official: true },
  { name: "zpr", label: "随机纸片人插件", core: false, official: true, auto: true },
];

const BUILTIN_NAMES = new Set(BUILTIN_PLUGINS.map((x) => x.name));

export function isBuiltinPlugin(name: string): boolean {
  return BUILTIN_NAMES.has(name);
}

export function builtinPluginInfo(
  name: string,
): BuiltinPluginInfo | undefined {
  return BUILTIN_PLUGINS.find((x) => x.name === name);
}

function configPath(): string {
  return path.join(createDirectoryInAssets("builtin"), "config.json");
}

interface BuiltinConfig {
  disabled: string[];
  /** Default-off built-ins explicitly switched on. */
  enabled: string[];
  /** Auto side-effect default-off migration already applied. */
  autoDefaultsMigrated?: boolean;
}

function readConfigRaw(cfg: any): BuiltinConfig {
  const pick = (v: unknown): string[] =>
    Array.isArray(v)
      ? v.filter(
          (n: unknown): n is string =>
            typeof n === "string" &&
            BUILTIN_PLUGINS.some((x) => x.name === n && !x.core),
        )
      : [];
  return {
    disabled: pick(cfg?.disabled),
    enabled: pick(cfg?.enabled),
    autoDefaultsMigrated: !!cfg?.autoDefaultsMigrated,
  };
}

/**
 * One-time migration for the auto-plugin default-off rule: installs that
 * already existed when system auto plugins (sudo/sure/kitt/memory/
 * watchdog) still defaulted ON keep their current effective state
 * (seeded into `enabled`, unless explicitly disabled); fresh installs
 * get the new default OFF. Runs once, guarded by the marker flag.
 */
let autoMigrationChecked = false;
function ensureAutoDefaultsMigration(): void {
  if (autoMigrationChecked) return;
  autoMigrationChecked = true;
  try {
    const file = configPath();
    const exists = fs.existsSync(file);
    const raw = exists ? JSON.parse(fs.readFileSync(file, "utf8")) : null;
    if (raw?.autoDefaultsMigrated) return;
    const assetsDir = path.join(process.cwd(), "assets");
    const existingInstall =
      exists ||
      fs.existsSync(path.join(process.cwd(), "config.json")) ||
      (fs.existsSync(assetsDir) &&
        fs.readdirSync(assetsDir).some((x) => x !== "builtin")) ||
      (() => {
        try {
          return fs
            .readdirSync(path.join(process.cwd(), "plugins"))
            .some((x) => x.endsWith(".ts"));
        } catch {
          return false;
        }
      })();
    const cfg = readConfigRaw(raw);
    if (existingInstall) {
      for (const x of BUILTIN_PLUGINS) {
        if (
          x.auto &&
          !x.core &&
          !x.official &&
          !x.selfUse &&
          !cfg.disabled.includes(x.name) &&
          !cfg.enabled.includes(x.name)
        ) {
          cfg.enabled.push(x.name);
        }
      }
    }
    cfg.autoDefaultsMigrated = true;
    writeConfig(cfg);
  } catch {
    /* migration is best-effort; defaults still apply */
  }
}

function readConfig(): BuiltinConfig {
  ensureAutoDefaultsMigration();
  try {
    return readConfigRaw(JSON.parse(fs.readFileSync(configPath(), "utf8")));
  } catch {
    return { disabled: [], enabled: [] };
  }
}

function writeConfig(cfg: BuiltinConfig): void {
  fs.writeFileSync(
    configPath(),
    JSON.stringify(
      {
        disabled: [...new Set(cfg.disabled)].sort(),
        enabled: [...new Set(cfg.enabled)].sort(),
        ...(cfg.autoDefaultsMigrated ? { autoDefaultsMigrated: true } : {}),
      },
      null,
      2,
    ) + "\n",
    "utf8",
  );
}

/** Names of toggleable built-in plugins currently switched off. */
export function getDisabledBuiltins(): Set<string> {
  const cfg = readConfig();
  const disabled = new Set(cfg.disabled);
  for (const x of BUILTIN_PLUGINS) {
    if (defaultsOff(x) && !cfg.enabled.includes(x.name)) disabled.add(x.name);
  }
  return disabled;
}

export function isBuiltinEnabled(name: string): boolean {
  const info = builtinPluginInfo(name);
  if (!info) return false;
  if (info.core) return true;
  return !getDisabledBuiltins().has(name);
}

/** Toggle one built-in plugin. Core plugins always stay enabled. */
export function setBuiltinEnabled(name: string, enabled: boolean): void {
  const info = builtinPluginInfo(name);
  if (!info || info.core) return;
  const cfg = readConfig();
  cfg.disabled = cfg.disabled.filter((n) => n !== name);
  cfg.enabled = cfg.enabled.filter((n) => n !== name);
  if (enabled) {
    if (defaultsOff(info)) cfg.enabled.push(name);
  } else if (!defaultsOff(info)) {
    cfg.disabled.push(name);
  }
  writeConfig(cfg);
}

export function listBuiltinPlugins(): Array<
  BuiltinPluginInfo & { enabled: boolean }
> {
  const disabled = getDisabledBuiltins();
  return BUILTIN_PLUGINS.map((x) => ({
    ...x,
    enabled: x.core || !disabled.has(x.name),
  }));
}
