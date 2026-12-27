// @musegram-plugin-version: 1.5.1
import { Api, TelegramClient } from "teleproto";
import path from "path";
import fs from "fs";
import { randomInt } from "crypto";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { Plugin, type PanelSettingsAdapter, type PanelSettingField, type PluginRuntimeContext } from "@utils/pluginBase";
import { getCurrentGeneration, tryGetCurrentGenerationContext, getGlobalClient } from "@utils/runtimeManager";
import type { GenerationContext } from "@utils/generationContext";
import { getPrefixes } from "@utils/pluginManager";
import bigInt from "big-integer";
import { safeGetMessages } from "@utils/safeGetMessages";

import { safeGetMe } from "@utils/authGuards";
import { htmlEscape } from "@utils/htmlEscape";
import { enqueueWorkbench, registerWorkbenchHandler, listWorkbenchTasks, workbenchAction, noteFloodWait } from "@utils/workbench";

const PLUGIN_VERSION = "5.1.0";
const REPORT_MESSAGE = "陌生人骚扰诈骗";

function codeTag(value: any): string {
  return `<code>${htmlEscape(value)}</code>`;
}

function attrEscape(value: any): string {
  return htmlEscape(value).replace(/'/g, "&#39;");
}

// ─── 日志 ─────────────────────────────────────────────────────────────────────

enum LogLevel { INFO = 1, WARN = 2, ERROR = 3 }

function log(level: LogLevel, message: string, data?: any) {
  const prefix = `[PMCaptcha] [${new Date().toISOString()}] [${LogLevel[level]}]`;
  data ? console.log(`${prefix} ${message}`, data) : console.log(`${prefix} ${message}`);
}

// ─── 枚举 ─────────────────────────────────────────────────────────────────────

enum CaptchaMode {
  MATH    = "math",     // 个位算数（纯文字）
  EMOJI   = "emoji",    // 表情验证（任意贴纸或表情 emoji 均可通过）
}

// ─── 拦截强度（四层重排：拦截策略层） ─────────────────────────────────────────
// normal 正常验证 / no_common_group 无共同群拒绝 / reject_all 全部拒绝（原禅模式）。
// 旧 zen_mode / reject_no_common_group / captcha_mode=direct_reject 在 initDb 迁移到本档位后清理。
type InterceptPolicy = "normal" | "no_common_group" | "reject_all";
const INTERCEPT_POLICIES: InterceptPolicy[] = ["normal", "no_common_group", "reject_all"];
const POLICY_LABEL: Record<InterceptPolicy, string> = {
  normal: "正常验证",
  no_common_group: "无共同群拒绝",
  reject_all: "全部拒绝（禅模式）",
};
/** 旧配置 → 拦截强度（纯函数，隔离自检直接抽取验证）：
 *  zen_mode 开 → reject_all；否则 captcha_mode=direct_reject → reject_all
 *  （direct_reject 原语义为陌生人全部直接拒绝，与无共同群档不等价，全部拒绝档更等价）；
 *  否则 reject_no_common_group 开 → no_common_group；否则 normal。
 *  已有合法 intercept_policy 时以它为准（幂等）。 */
function deriveInterceptPolicy(config: Record<string, any>): InterceptPolicy {
  if (INTERCEPT_POLICIES.includes(config?.intercept_policy)) return config.intercept_policy;
  if (config?.zen_mode === true) return "reject_all";
  if (config?.captcha_mode === "direct_reject") return "reject_all";
  if (config?.reject_no_common_group === true) return "no_common_group";
  return "normal";
}

/** 旧模式名 sticker 兼容映射到表情验证 */
function normalizeCaptchaMode(v: unknown): CaptchaMode | null {
  if (v === "sticker") return CaptchaMode.EMOJI;
  return (Object.values(CaptchaMode) as string[]).includes(v as string)
    ? v as CaptchaMode
    : null;
}

enum FailAction {
  BLOCK    = "block",    // 屏蔽用户
  DELETE   = "delete",   // 删除对话记录（双方撤回）
  REPORT   = "report",   // 举报垃圾信息
  MUTE     = "mute",     // 永久静音
  ARCHIVE  = "archive",  // 归档
  KICK     = "kick",     // 踢出（仅群组，私聊无效）
  BAN      = "ban",      // 封禁（仅群组）
}

enum PassAction {
  UNMUTE    = "unmute",    // 取消静音
  UNARCHIVE = "unarchive", // 取消归档
  WL        = "wl",        // 加入白名单
}

/** 验证失败操作的显示标签 */
const FAIL_ACTION_LABEL: Record<string, string> = {
  block:   "屏蔽",
  delete:  "删除对话（双方）",
  report:  "举报",
  mute:    "永久静音",
  archive: "归档",
  kick:    "踢出",
  ban:     "封禁",
};

const PASS_ACTION_LABEL: Record<string, string> = {
  unmute:    "取消静音",
  unarchive: "取消归档",
  wl:        "加入白名单",
};

/** 中文别名 → FailAction（支持中文设置） */
const FAIL_ACTION_CN_MAP: Record<string, FailAction> = {
  "屏蔽":   FailAction.BLOCK,
  "删除":   FailAction.DELETE,
  "举报":   FailAction.REPORT,
  "静音":   FailAction.MUTE,
  "归档":   FailAction.ARCHIVE,
  "踢出":   FailAction.KICK,
  "封禁":   FailAction.BAN,
};

/** 中文别名 → PassAction */
const PASS_ACTION_CN_MAP: Record<string, PassAction> = {
  "取消静音": PassAction.UNMUTE,
  "取消归档": PassAction.UNARCHIVE,
  "白名单":   PassAction.WL,
};

function resolveFailAction(s: string): FailAction | null {
  const lower = s.toLowerCase();
  if ((Object.values(FailAction) as string[]).includes(lower)) return lower as FailAction;
  return FAIL_ACTION_CN_MAP[s] ?? null;
}

function resolvePassAction(s: string): PassAction | null {
  const lower = s.toLowerCase();
  if ((Object.values(PassAction) as string[]).includes(lower)) return lower as PassAction;
  return PASS_ACTION_CN_MAP[s] ?? null;
}

// ─── 配置键 & 类型 ────────────────────────────────────────────────────────────

const K = {
  ENABLED:          "plugin_enabled",
  CAP_ENABLED:      "captcha_enabled",
  CAP_MODE:         "captcha_mode",
  CAP_TIMEOUT:      "captcha_timeout",
  CAP_TRIES:        "captcha_max_tries",
  CAP_ACTIONS:      "captcha_fail_actions",
  CAP_PROMPT:       "captcha_prompt",
  CAP_PASS_ACTIONS: "captcha_pass_actions",
  // ── 自动过白规则 ──
  INITIATIVE:       "auto_initiative",        // 主动对话过白开关
  HISTORY_COUNT:    "auto_history_count",      // 聊天记录过白阈值（-1=禁用）
  GROUPS_IN_COMMON: "auto_groups_in_common",   // 共同群过白阈值（-1=禁用）
  WL_WORDS:         "auto_whitelist_words",    // 白名单关键词列表
  BL_WORDS:         "auto_blacklist_words",    // 黑名单关键词列表
  PREMIUM:          "auto_premium",            // Premium 用户策略: "allow"|"ban"|"only"|"none"
  NO_AVATAR:        "auto_no_avatar",          // 无头像用户策略: "none"|"allow"|"verify"|"ban"
  NO_USERNAME:      "auto_no_username",        // 无用户名用户策略: "none"|"allow"|"verify"|"ban"
  POLICY:           "intercept_policy",        // 拦截强度：normal | no_common_group | reject_all
  NO_GROUP_REJECT:  "reject_no_common_group",  // 旧键，仅迁移读取，迁移后清理
  REJECT_BOT:       "reject_bot_users",        // 不接受 bot 类型用户私聊（回复+举报+拉黑；验证只针对人类账号，bot 不进白名单/已验证，有我方历史消息的常用 bot 仅放行不加白）
  HISTORY_WL:       "auto_history_whitelist",  // 有历史对话加白：历史中存在我方发出的消息则自动加入白名单
  ZEN:              "zen_mode",                 // 旧键，仅迁移读取，迁移后清理（现为 intercept_policy=reject_all）
  ZEN_ESCALATION:   "zen_escalation",           // 禅模式计数升级开关（超阈值警告/举报拉黑）
  ZEN_WARN_AFTER:   "zen_warn_after",           // 禅模式自动回复超过该条数发警告
  ZEN_BLOCK_AFTER:  "zen_block_after",          // 禅模式自动回复超过该条数举报骚扰并拉黑
  ZEN_RESET_HOURS:  "zen_reset_hours",          // 禅模式计数无消息重置小时数（0=不自动重置）
  ZEN_ANTIBURST:    "zen_antiburst",            // 防爆破开关（独立，不依附禅模式；短时大量私聊触发批量处置）
  ZEN_ANTIBURST_AT: "zen_antiburst_threshold",  // 防爆破触发起点：30 秒内私聊用户数（最低 100）
} as const;

const D = {
  WHITELIST: "whitelist_user_ids",
  VERIFIED:  "verified_users",
  FAILED:    "failed_users",
  REPORTED:  "reported_users",
  ZEN_COUNTS: "zen_counts",          // 禅模式按用户自动回复计数（持久化）
  ZEN_BURST_QUEUE: "zen_burst_queue", // 防爆破待处理队列（持久化，重启不丢）
  WL_ADDED: "whitelist_added",        // 白名单加白时间记录 [{id,time}]（面板列表显示最早私聊/加白时间）
  PM_LOG: "pm_log",                   // 最近私聊日志 [{id,name,username,time,result}]（面板可视化，上限 200 条）
  USER_CACHE: "user_info_cache",      // 用户昵称/用户名/头像有无持久缓存 [{id,name,username,hasPhoto,ts}]，面板列表批量解析后落盘，重启不重查
  INITIATED_BOTS: "initiated_bot_ids", // 我方主动启动/对话过的 bot ID（持久化）：不拦截、不进白名单/已验证。不能只靠最近 50 条历史判断——bot 消息刷屏后我方消息会被挤出窗口，误杀已启动的 bot
} as const;

interface VerifiedRecord { id: number; name: string; username?: string; time: string }
interface FailedRecord   { id: number; name: string; username?: string; time: string; reason: "timeout" | "max_tries" | "auto_block" }
interface ZenCountRecord { id: number; count: number; lastTime: string; punished?: boolean }
interface WlAddedRecord { id: number; time: string }
interface PmLogRecord { id: number; name: string; username?: string; time: string; result: string }
interface UserInfoCacheRecord { id: number; name: string; username?: string; hasPhoto: boolean; bot?: boolean; accessHash?: string; ts: number }

const DEFAULT_CONFIG = {
  [K.ENABLED]:         true,
  [K.CAP_ENABLED]:     false,
  [K.CAP_MODE]:        CaptchaMode.MATH,
  [K.CAP_TIMEOUT]:     30,
  [K.CAP_TRIES]:       3,
  [K.CAP_ACTIONS]:     [] as FailAction[],
  [K.CAP_PROMPT]:      "",
  [K.CAP_PASS_ACTIONS]: [] as PassAction[],
  // ── 自动过白规则默认值 ──
  [K.INITIATIVE]:       true,              // 默认启用主动对话过白
  [K.HISTORY_COUNT]:    -1 as number,      // -1 = 禁用聊天记录过白
  [K.GROUPS_IN_COMMON]: -1 as number,      // -1 = 禁用共同群过白
  [K.WL_WORDS]:         [] as string[],    // 白名单关键词列表
  [K.BL_WORDS]:         [] as string[],    // 黑名单关键词列表
  [K.PREMIUM]:          "none" as string,  // Premium 策略: allow|ban|only|none
  [K.NO_AVATAR]:        "none" as string,  // 无头像策略: none|allow|verify|ban（默认无处理，不改变现有行为）
  [K.NO_USERNAME]:      "none" as string,  // 无用户名策略: none|allow|verify|ban（默认无处理，不改变现有行为）
  [K.POLICY]:           "normal" as InterceptPolicy, // 拦截强度默认正常验证
  [K.REJECT_BOT]:       true,              // 不接受 bot 私聊，默认开（有我方历史消息的常用 bot 仅放行，不进白名单/已验证）
  [K.HISTORY_WL]:       true,              // 有历史对话（我方发过消息）自动加白，默认开
  [K.ZEN_ESCALATION]:   true,              // 禅模式计数升级，默认开
  [K.ZEN_WARN_AFTER]:   10,                // 超过 10 条发警告
  [K.ZEN_BLOCK_AFTER]:  20,                // 超过 20 条举报骚扰并拉黑
  [K.ZEN_RESET_HOURS]:  24,                // 24 小时无消息计数重置
  [K.ZEN_ANTIBURST]:    true,              // 防爆破默认开（独立开关，不依附禅模式）
  [K.ZEN_ANTIBURST_AT]: 100,               // 30 秒内 100 名用户私聊触发（最低 100）
};

/** Premium 用户策略枚举 */
type PremiumStrategy = "allow" | "ban" | "only" | "none";
const PREMIUM_STRATEGIES: PremiumStrategy[] = ["allow", "ban", "only", "none"];

const PREMIUM_LABEL: Record<PremiumStrategy, string> = {
  allow: "允许（Premium 用户自动通过）",
  ban:   "封禁（拒绝 Premium 用户）",
  only:  "仅限（仅允许 Premium 用户）",
  none:  "无（不做特殊处理）",
};

/** 无头像 / 无用户名用户策略枚举（与 Premium 策略同口径判断框） */
type ProfileStrategy = "none" | "allow" | "verify" | "ban";
const PROFILE_STRATEGIES: ProfileStrategy[] = ["none", "allow", "verify", "ban"];

const profileLabel = (kind: string): Record<ProfileStrategy, string> => ({
  none:   "无（不做特殊处理）",
  allow:  `放行（${kind}用户自动通过）`,
  verify: `验证（${kind}用户强制验证）`,
  ban:    `拒绝拉黑（拒绝${kind}用户，按验证失败动作处置）`,
});
const NO_AVATAR_LABEL = profileLabel("无头像");
const NO_USERNAME_LABEL = profileLabel("无用户名");

const DEFAULT_DATA = {
  [D.WHITELIST]: [] as number[],
  [D.VERIFIED]:  [] as VerifiedRecord[],
  [D.FAILED]:    [] as FailedRecord[],
  [D.REPORTED]:  [] as number[],
  [D.ZEN_COUNTS]: [] as ZenCountRecord[],
  [D.ZEN_BURST_QUEUE]: [] as number[],
  [D.WL_ADDED]: [] as WlAddedRecord[],
  [D.PM_LOG]: [] as PmLogRecord[],
  [D.USER_CACHE]: [] as UserInfoCacheRecord[],
  [D.INITIATED_BOTS]: [] as number[],
};

// ─── 数据库 ───────────────────────────────────────────────────────────────────

interface JsonDb { data: Record<string, any>; write(): Promise<void> }

const prefixes   = getPrefixes();
const mainPrefix = prefixes[0] || ".";
const pmcDir     = createDirectoryInAssets("pmcaptcha");

const legacyDataDir = path.join(process.cwd(), "pmcaptcha_userdata");
const newDataDir   = createDirectoryInAssets("pmcaptcha");

if (fs.existsSync(legacyDataDir)) {
  const legacyConfig = path.join(legacyDataDir, "pmcaptcha_config.json");
  const legacyData = path.join(legacyDataDir, "pmcaptcha_data.json");
  const newConfig  = path.join(newDataDir, "pmcaptcha_config.json");
  const newData    = path.join(newDataDir, "pmcaptcha_data.json");

  if (fs.existsSync(legacyConfig) && !fs.existsSync(newConfig)) {
    fs.copyFileSync(legacyConfig, newConfig);
    log(LogLevel.INFO, `Migrated config: ${legacyConfig} → ${newConfig}`);
  }
  if (fs.existsSync(legacyData) && !fs.existsSync(newData)) {
    fs.copyFileSync(legacyData, newData);
    log(LogLevel.INFO, `Migrated data: ${legacyData} → ${newData}`);
  }
}

const dataDir = newDataDir;
if (!fs.existsSync(dataDir)) fs.mkdirSync(dataDir, { recursive: true });

let configDb: JsonDb | null = null;
let dataDb:   JsonDb | null = null;
let dbReady = false;

async function initDb() {
  try {
    [configDb, dataDb] = await Promise.all([
      JSONFilePreset(path.join(pmcDir,  "pmcaptcha_config.json"), DEFAULT_CONFIG) as Promise<JsonDb>,
      JSONFilePreset(path.join(dataDir, "pmcaptcha_data.json"),   DEFAULT_DATA)   as Promise<JsonDb>,
    ]);
    // 四层重排迁移：旧 zen_mode / reject_no_common_group / direct_reject → intercept_policy，
    // direct_reject 题型改回表情验证，旧字段清理。幂等，已迁移配置不重复改。
    {
      const data = configDb.data;
      const policy = deriveInterceptPolicy(data);
      let changed = false;
      if (data[K.POLICY] !== policy) { data[K.POLICY] = policy; changed = true; }
      if (data[K.CAP_MODE] === "direct_reject") { data[K.CAP_MODE] = CaptchaMode.EMOJI; changed = true; }
      for (const legacy of [K.ZEN, K.NO_GROUP_REJECT]) {
        if (legacy in data) { delete data[legacy]; changed = true; }
      }
      if (changed) {
        await configDb.write();
        log(LogLevel.INFO, `Intercept policy migrated: ${policy} (captcha_mode=${data[K.CAP_MODE]})`);
      }
    }
    dbReady = true;
    log(LogLevel.INFO, `Config DB ready | Data DB: ${path.join(dataDir, "pmcaptcha_data.json")}`);
  } catch (e) {
    log(LogLevel.ERROR, "DB init failed", e);
  }
}

async function generationDelay(ms: number): Promise<boolean> {
  const lifecycle = getActiveLifecycle();
  if (!lifecycle) return false;
  return await new Promise<boolean>((resolve) => {
    lifecycle.setTimeout(() => resolve(!lifecycle.signal.aborted), ms, { label: "pmcaptcha-delay" });
    if (lifecycle.signal.aborted) resolve(false);
  });
}

async function waitDb(ms = 5000): Promise<boolean> {
  const t = Date.now();
  while (!dbReady && Date.now() - t < ms) {
    if (!(await generationDelay(50))) return false;
  }
  return dbReady;
}

initDb();

// ─── 配置辅助 ─────────────────────────────────────────────────────────────────

function get<T>(key: string, def: T): T {
  if (!dbReady) return def;
  const db = (configDb?.data[key] !== undefined) ? configDb : dataDb;
  const v  = db?.data[key];
  if (v === undefined) return def;
  // 历史数据可能把数组写成对象（带数字键/嵌套同名字段），归一化后再用，
  // 否则 .some/.filter 直接抛错，监听器整条失效、陌生人广告直达。
  if (Array.isArray(def) && !Array.isArray(v)) return normalizeList(v, key) as T;
  // Return a plain copy of stored lists: callers push/splice/slice then
  // set() the whole list back, and must not mutate the store's recording
  // proxy in place (a proxy list once lost its array methods after push
  // and set(key, list) persisted the root object into the list key).
  if (Array.isArray(v)) return [...v] as T;
  return v;
}

function normalizeList(v: any, key: string): any[] {
  if (Array.isArray(v)) return v;
  if (!v || typeof v !== "object") return [];
  const out: any[] = [];
  for (const [k, val] of Object.entries(v)) {
    if (/^\d+$/.test(k)) out.push(val);
    else if (k === key) out.push(...normalizeList(val, key));
  }
  const seen = new Set<any>();
  return out.filter(r => {
    const id = (r && typeof r === "object") ? r.id : r;
    if (seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

let writeQueue: Promise<void> = Promise.resolve();
function set(key: string, value: any) {
  if (!dbReady) return;
  const db = (key in DEFAULT_DATA) ? dataDb : configDb;
  if (!db) return;
  db.data[key] = value;
  // Serialize writes: concurrent lowdb writes can interleave and lose updates.
  writeQueue = writeQueue.then(() => db.write()).catch(e => log(LogLevel.ERROR, `db write failed: ${key}`, e));
}

const cfg = {
  pluginOn:    () => get(K.ENABLED, true),
  captchaOn:   () => get(K.CAP_ENABLED, false),
  mode:        () => {
    return normalizeCaptchaMode(get<string>(K.CAP_MODE, CaptchaMode.MATH)) ?? CaptchaMode.MATH;
  },
  timeout:     () => {
    const n = Number(get<number>(K.CAP_TIMEOUT, 30));
    return Number.isFinite(n) ? Math.min(86400, Math.max(0, Math.floor(n))) : 30;
  },
  maxTries:    () => {
    const n = Number(get<number>(K.CAP_TRIES, 3));
    return Number.isFinite(n) ? Math.min(100, Math.max(0, Math.floor(n))) : 3;
  },
  failActions: () => get<FailAction[]>(K.CAP_ACTIONS, []),
  prompt:      () => get(K.CAP_PROMPT, ""),
  whitelist:   () => get<number[]>(D.WHITELIST, []),
  verified:    () => get<VerifiedRecord[]>(D.VERIFIED, []),
  failed:      () => get<FailedRecord[]>(D.FAILED, []),
  reported:    () => get<number[]>(D.REPORTED, []),
  passActions: () => get<PassAction[]>(K.CAP_PASS_ACTIONS, []),
  // ── 自动过白规则访问器 ──
  initiative:      () => get<boolean>(K.INITIATIVE, true),
  historyCount:    () => {
    const n = Number(get<number>(K.HISTORY_COUNT, -1));
    return Number.isFinite(n) ? Math.min(1000, Math.max(-1, Math.floor(n))) : -1;
  },
  groupsInCommon:  () => {
    const n = Number(get<number>(K.GROUPS_IN_COMMON, -1));
    return Number.isFinite(n) ? Math.min(10000, Math.max(-1, Math.floor(n))) : -1;
  },
  wlWords:         () => get<string[]>(K.WL_WORDS, []),
  blWords:         () => get<string[]>(K.BL_WORDS, []),
  policy:          (): InterceptPolicy => deriveInterceptPolicy({ intercept_policy: get<string>(K.POLICY, "normal") }),
  noGroupReject:   () => cfg.policy() === "no_common_group",
  rejectBot:       () => get<boolean>(K.REJECT_BOT, true),
  historyWhitelist:() => get<boolean>(K.HISTORY_WL, true),
  zen:             () => cfg.policy() === "reject_all", // 全部拒绝档（原禅模式）：覆盖白名单等全部放行规则，bot 豁免不变
  zenEscalation:   () => get<boolean>(K.ZEN_ESCALATION, true),
  zenWarnAfter:    () => {
    const n = Number(get<number>(K.ZEN_WARN_AFTER, 10));
    return Number.isFinite(n) ? Math.min(1000, Math.max(1, Math.floor(n))) : 10;
  },
  zenBlockAfter:   () => {
    const n = Number(get<number>(K.ZEN_BLOCK_AFTER, 20));
    const v = Number.isFinite(n) ? Math.min(1000, Math.max(2, Math.floor(n))) : 20;
    // 拉黑阈值必须大于警告阈值，避免配置交叉时跳过警告直接拉黑
    return Math.max(cfg.zenWarnAfter() + 1, v);
  },
  zenResetHours:   () => {
    const n = Number(get<number>(K.ZEN_RESET_HOURS, 24));
    return Number.isFinite(n) ? Math.min(8760, Math.max(0, Math.floor(n))) : 24;
  },
  zenCounts:       () => get<ZenCountRecord[]>(D.ZEN_COUNTS, []),
  zenAntiburst:    () => get<boolean>(K.ZEN_ANTIBURST, true),
  zenAntiburstAt:  () => {
    const n = Number(get<number>(K.ZEN_ANTIBURST_AT, 100));
    // 触发起点最低 100：低于 100 一律按 100，避免误触发批量处置
    return Number.isFinite(n) ? Math.min(10000, Math.max(100, Math.floor(n))) : 100;
  },
  zenBurstQueue:   () => get<number[]>(D.ZEN_BURST_QUEUE, []),
  wlAdded:         () => get<WlAddedRecord[]>(D.WL_ADDED, []),
  pmLog:           () => get<PmLogRecord[]>(D.PM_LOG, []),
  userCache:       () => get<UserInfoCacheRecord[]>(D.USER_CACHE, []),
  initiatedBots:   () => get<any[]>(D.INITIATED_BOTS, []), // 条目 {id,expiresAt}；旧版纯 ID 数组兼容解析
  premium:         (): PremiumStrategy => {
    const v = get<string>(K.PREMIUM, "none");
    return PREMIUM_STRATEGIES.includes(v as PremiumStrategy) ? v as PremiumStrategy : "none";
  },
  noAvatar:        (): ProfileStrategy => {
    const v = get<string>(K.NO_AVATAR, "none");
    return PROFILE_STRATEGIES.includes(v as ProfileStrategy) ? v as ProfileStrategy : "none";
  },
  noUsername:      (): ProfileStrategy => {
    const v = get<string>(K.NO_USERNAME, "none");
    return PROFILE_STRATEGIES.includes(v as ProfileStrategy) ? v as ProfileStrategy : "none";
  },
};

// ─── 白名单 ───────────────────────────────────────────────────────────────────

const wl = {
  has:   (id: number) => cfg.whitelist().includes(id),
  add:   (id: number) => {
    // 验证只针对人类账号：bot 不进白名单
    if (knownBot(id)) { log(LogLevel.INFO, `Skip whitelist bot ${id}`); return; }
    const list = cfg.whitelist();
    if (!list.includes(id)) {
      list.push(id);
      set(D.WHITELIST, list);
      rec.delVerified(id);
    }
    // 记录加白时间（面板白名单列表显示；已有记录保留最早一次）
    const added = cfg.wlAdded().filter(r => r && Number(r.id) > 0);
    if (!added.some(r => Number(r.id) === id)) {
      added.push({ id, time: new Date().toISOString() });
      set(D.WL_ADDED, added.slice(-10000));
    }
  },
  del:   (id: number) => {
    set(D.WHITELIST, cfg.whitelist().filter(x => x !== id));
    set(D.WL_ADDED, cfg.wlAdded().filter(r => Number(r?.id) !== id));
    // 同步删已验证记录：已验证与白名单是两份独立放行名单，
    // 只删白名单时用户仍凭已验证记录放行，移除/测试看起来无效
    rec.delVerified(id);
  },
  clear: ()           => { set(D.WHITELIST, []); set(D.WL_ADDED, []); }
};

// ─── 最近私聊日志（面板可视化：头像/昵称/用户名/ID/时间/处置结果）────────────
// 每条进来的私聊记一条，处置结果随分支落定；上限 200 条，面板显示最近 50 条。
function addPmLog(userId: number, result: string) {
  if (!dbReady || !(userId > 0)) return;
  const entry: PmLogRecord = {
    id: userId,
    name: nameCache.get(userId) || String(userId),
    ...(usernameCache.get(userId) ? { username: usernameCache.get(userId) } : {}),
    time: new Date().toISOString(),
    result,
  };
  const list = cfg.pmLog().filter(r => r && Number(r.id) > 0);
  list.push(entry);
  set(D.PM_LOG, list.slice(-200));
}

// ─── 验证记录 ─────────────────────────────────────────────────────────────────

const rec = {
  addVerified: (id: number, name: string, username?: string) => {
    // 验证只针对人类账号：bot 不进已验证名单
    if (knownBot(id)) { log(LogLevel.INFO, `Skip verified bot ${id}`); return; }
    const list = cfg.verified();
    const idx  = list.findIndex(r => r.id === id);
    const entry: VerifiedRecord = { id, name, ...(username ? { username } : {}), time: new Date().toISOString() };
    idx >= 0 ? list[idx] = entry : list.push(entry);
    if (list.length > 5000) list.splice(0, list.length - 5000);
    set(D.VERIFIED, list);
  },
  delVerified:   (id: number) => set(D.VERIFIED, cfg.verified().filter(r => r.id !== id)),
  clearVerified: ()           => set(D.VERIFIED, []),

  addFailed: (id: number, name: string, reason: FailedRecord["reason"], username?: string) => {
    const list = cfg.failed();
    const idx  = list.findIndex(r => r.id === id);
    const entry: FailedRecord = { id, name, reason, ...(username ? { username } : {}), time: new Date().toISOString() };
    idx >= 0 ? list[idx] = entry : list.push(entry);
    if (list.length > 5000) list.splice(0, list.length - 5000);
    set(D.FAILED, list);
  },
  delFailed:   (id: number) => set(D.FAILED, cfg.failed().filter(r => r.id !== id)),
  clearFailed: ()           => set(D.FAILED, [])
};

// ─── 用户信息缓存 ─────────────────────────────────────────────────────────────

const nameCache      = new Map<number, string>();
const usernameCache  = new Map<number, string>();
const inputPeerCache = new Map<number, Api.TypeInputPeer>();
// 已知用户实体（含 photo 字段）：私聊 sender / 批量解析 / 对话 / 拉黑 / 联系人等
// 任一路径拿到都留一份，面板名单下载头像时优先复用，不必每轮重新解析。
const knownUserEntities = new Map<number, any>();

// Stranger-driven caches must not grow without bound
function boundedSet<K2, V>(map: Map<K2, V>, key: K2, value: V, cap = 2000): void {
  if (!map.has(key) && map.size >= cap) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
  map.set(key, value);
}
let _selfId: number | null = null;

// ─── 面板列表批量解析（防 FLOOD_WAIT 卡面板）──────────────────────────────────
// 旧实现对黑名单逐个 fetchUserInfo（getEntity→单人 GetUsers），74 人触发
// FLOOD_WAIT 55 秒且 getValues 全程 await，面板卡死。现改为：
// 1) users.GetUsers 一次批量查 100 人（InputUser 直接构造，不走 getInputEntity
//    的逐人网络回退）；2) 昵称/用户名/头像有无持久化到 dataDb，重启不重查；
// 3) 面板接口最多等 2.5 秒，先返回已有缓存/记录数据，解析在后台继续；
// 4) 头像下载并发上限 3 + 单个 4 秒超时；FLOOD_WAIT 后冷却期内不再发解析请求。
const userInfoCache = new Map<number, UserInfoCacheRecord>();
let userInfoCacheLoaded = false;
let userInfoPersistTimer: ReturnType<typeof setTimeout> | null = null;
let userResolveCooldownUntil = 0;
let userListRefreshInFlight: Promise<void> | null = null;
// 面板点刷新 = 强制头像检测：setValues 收到 __avatar_refresh 标记后，
// 紧随其后的 getValues 对该列表无头像成员绕过负缓存逐个多路重试，
// 统计随 values.avatar_refresh_stats 回前端 toast，日志同步计数。
interface AvatarCheckStats {
  field: string; checked: number; hit: number; missing: number;
  pending: number; floodWaitSec: number;
}
let pendingAvatarForce: { field: string; at: number } | null = null;
let lastAvatarCheckStats: (AvatarCheckStats & { at: number }) | null = null;
const userResolveAttempted = new Map<number, number>();

function loadUserInfoCache(): void {
  if (userInfoCacheLoaded || !dbReady) return;
  userInfoCacheLoaded = true;
  for (const r of cfg.userCache()) {
    const id = Number(r?.id);
    if (!(id > 0) || !r?.name) continue;
    userInfoCache.set(id, { id, name: String(r.name), username: r.username, hasPhoto: !!r.hasPhoto, bot: typeof r.bot === "boolean" ? r.bot : undefined, accessHash: r.accessHash ? String(r.accessHash) : undefined, ts: Number(r.ts) || 0 });
    // 恢复 accessHash：重启后黑名单解除拉黑/批量清空仍能定位实体，不靠对话缓存
    if (r.accessHash) {
      try { boundedSet(inputPeerCache, id, new Api.InputPeerUser({ userId: bigInt(id), accessHash: bigInt(String(r.accessHash)) })); } catch {}
    }
    boundedSet(nameCache, id, String(r.name));
    if (r.username) boundedSet(usernameCache, id, String(r.username));
  }
}

function persistUserInfoCache(): void {
  if (userInfoPersistTimer) return;
  userInfoPersistTimer = setTimeout(() => {
    userInfoPersistTimer = null;
    if (getActiveLifecycle()?.signal.aborted) return;
    set(D.USER_CACHE, [...userInfoCache.values()].slice(-5000));
  }, 1500);
  (userInfoPersistTimer as any)?.unref?.();
}

function rememberUserInfo(id: number, name: string, username?: string, hasPhoto?: boolean, bot?: boolean, accessHash?: string): void {
  if (!(id > 0) || !name || name === "Unknown") return;
  loadUserInfoCache();
  const prev = userInfoCache.get(id);
  const rec: UserInfoCacheRecord = {
    id, name,
    username: username || prev?.username,
    hasPhoto: hasPhoto === undefined ? !!prev?.hasPhoto : hasPhoto,
    bot: bot === undefined ? prev?.bot : bot,
    accessHash: accessHash || prev?.accessHash,
    ts: Date.now(),
  };
  if (!userInfoCache.has(id) && userInfoCache.size >= 5000) {
    const oldest = userInfoCache.keys().next().value;
    if (oldest !== undefined) userInfoCache.delete(oldest);
  }
  userInfoCache.set(id, rec);
  persistUserInfoCache();
}

// 已确认的 bot（资料缓存带 bot 标记）：不进白名单/已验证，历史记录清理
function knownBot(id: number): boolean {
  loadUserInfoCache();
  return userInfoCache.get(id)?.bot === true;
}

/** 清理白名单/已验证里的历史 bot 记录，返回删除条数 */
function purgeBotRecords(): number {
  loadUserInfoCache();
  const botIds = new Set([...userInfoCache.values()].filter(r => r.bot === true).map(r => r.id));
  if (!botIds.size) return 0;
  const wlBefore = cfg.whitelist();
  const vBefore = cfg.verified();
  const wlAfter = wlBefore.filter(id => !botIds.has(Number(id)));
  const vAfter = vBefore.filter(r => !botIds.has(Number(r.id)));
  const removed = (wlBefore.length - wlAfter.length) + (vBefore.length - vAfter.length);
  if (wlAfter.length !== wlBefore.length) {
    set(D.WHITELIST, wlAfter);
    set(D.WL_ADDED, cfg.wlAdded().filter(r => !botIds.has(Number(r?.id))));
  }
  if (vAfter.length !== vBefore.length) set(D.VERIFIED, vAfter);
  if (removed) log(LogLevel.INFO, `Purged ${removed} bot record(s) from whitelist/verified (human-only)`);
  return removed;
}

// ─── 我方主动启动的 bot：不拦截 ───────────────────────────────────────────────
// Ar 主动点击启动/发消息的 bot 不应被「不接受 bot 私聊」误杀。旧判定只看
// 最近 50 条历史里有没有我方消息：bot 回复刷屏、验证流程多条消息后，我方
// /start 会被挤出窗口，历史检查返回 false，随即回复拒绝+举报+拉黑。
// 现改为持久名单：出站消息同步登记（不等任何 await，抢在 bot 回复入站前），
// 确认对方是 bot 后落盘；入站 bot 先查名单再查历史，历史命中也补登名单。
// 名单独立于白名单/已验证（验证只针对人类账号），仅表示「我主动找过它」。
const initiatedPeers = new Map<number, number>(); // 本进程内我方主动发过私聊的对象（含未确认 bot 者）

// 主动豁免统一 24 小时过期（点启动/发消息/解除黑名单/外部解除屏蔽同口径），
// 不无限期豁免：我方再次主动发消息或再次解除时刷新 24 小时，bot 自己
// 发消息不刷新。旧版纯 ID 数组条目按迁移时刻起 24 小时处理。
export const INITIATED_BOT_TTL_MS = 24 * 60 * 60 * 1000;
export interface InitiatedBotEntry { id: number; expiresAt: number }

export function parseInitiatedBotEntries(raw: unknown, now: number): InitiatedBotEntry[] {
  if (!Array.isArray(raw)) return [];
  const byId = new Map<number, number>();
  for (const item of raw) {
    let id = 0; let expiresAt = 0;
    if (typeof item === "number") { id = item; expiresAt = now + INITIATED_BOT_TTL_MS; }
    else if (item && typeof item === "object") {
      id = Number((item as any).id);
      expiresAt = Number((item as any).expiresAt) || 0;
    }
    if (!(id > 0) || expiresAt <= now) continue;
    byId.set(id, Math.max(byId.get(id) || 0, expiresAt));
  }
  return [...byId.entries()].map(([id, expiresAt]) => ({ id, expiresAt }))
    .sort((a, b) => a.expiresAt - b.expiresAt);
}

export function upsertInitiatedBotEntry(
  entries: InitiatedBotEntry[], id: number, now: number, ttlMs = INITIATED_BOT_TTL_MS,
): InitiatedBotEntry[] {
  const next = entries.filter(e => e.id !== id && e.expiresAt > now);
  next.push({ id, expiresAt: now + ttlMs });
  return next.slice(-5000);
}

function markInitiatedBot(id: number): void {
  if (!(id > 0)) return;
  const now = Date.now();
  const entries = upsertInitiatedBotEntry(parseInitiatedBotEntries(cfg.initiatedBots(), now), id, now);
  set(D.INITIATED_BOTS, entries);
  log(LogLevel.INFO, `Marked initiated bot ${id} (exemption until ${new Date(now + INITIATED_BOT_TTL_MS).toISOString()})`);
}

function isInitiatedBot(id: number): boolean {
  const now = Date.now();
  const peerAt = initiatedPeers.get(id);
  if (peerAt && now - peerAt < INITIATED_BOT_TTL_MS) return true;
  return parseInitiatedBotEntries(cfg.initiatedBots(), now).some(e => e.id === id);
}

/**
 * 解除黑名单的 bot 豁免+静音+归档（批量逐个执行，单个失败记录并继续，
 * 不中断整批）；人类账号不豁免，仍按原验证逻辑。依赖注入便于虚拟化自测。
 */
export async function exemptUnblockedBots(
  ids: number[],
  deps: {
    isBot: (id: number) => Promise<boolean>;
    mark: (id: number) => void;
    mute: (id: number) => Promise<boolean>;
    archive: (id: number) => Promise<boolean>;
    log: (msg: string, err?: unknown) => void;
  },
): Promise<{ exempted: number[]; humans: number[]; failures: Array<{ id: number; step: string }> }> {
  const exempted: number[] = []; const humans: number[] = [];
  const failures: Array<{ id: number; step: string }> = [];
  for (const id of ids) {
    let bot = false;
    try { bot = await deps.isBot(id); }
    catch (e) { failures.push({ id, step: "isBot" }); deps.log(`exemptUnblockedBots isBot check failed ${id}`, e); continue; }
    if (!bot) { humans.push(id); continue; }
    try { deps.mark(id); exempted.push(id); }
    catch (e) { failures.push({ id, step: "mark" }); deps.log(`exemptUnblockedBots mark failed ${id}`, e); continue; }
    try { if (!(await deps.mute(id))) { failures.push({ id, step: "mute" }); deps.log(`exemptUnblockedBots mute failed ${id}`); } }
    catch (e) { failures.push({ id, step: "mute" }); deps.log(`exemptUnblockedBots mute failed ${id}`, e); }
    try { if (!(await deps.archive(id))) { failures.push({ id, step: "archive" }); deps.log(`exemptUnblockedBots archive failed ${id}`); } }
    catch (e) { failures.push({ id, step: "archive" }); deps.log(`exemptUnblockedBots archive failed ${id}`, e); }
  }
  return { exempted, humans, failures };
}

/** 主动启动的 bot 若曾被误杀进黑名单：解除拉黑并清失败/已举报记录 */
async function healInitiatedBot(client: TelegramClient, id: number): Promise<void> {
  if (!cfg.failed().some(r => Number(r.id) === id)) return;
  rec.delFailed(id);
  set(D.REPORTED, cfg.reported().filter(x => Number(x) !== id));
  const ok = await unblockUser(client, id);
  addPmLog(id, ok ? "bot 误杀自愈：解除拉黑" : "bot 误杀自愈：记录已清，解除拉黑失败");
  log(LogLevel.INFO, `Healed initiated bot ${id}: blacklist record removed, unblock ${ok ? "ok" : "failed"}`);
}

/**
 * 启动种子：从最近私聊日志里「bot 放行（有我方历史消息）」的记录补登名单，
 * 并自愈其中已被误杀进黑名单者（旧判定窗口失效造成的存量误杀）。
 */
async function seedAndHealInitiatedBots(client: TelegramClient): Promise<void> {
  const seeded = new Set<number>();
  for (const r of cfg.pmLog()) {
    const id = Number(r?.id);
    if (id > 0 && typeof r?.result === "string" && r.result.startsWith("bot 放行")) seeded.add(id);
  }
  for (const id of seeded) if (!isInitiatedBot(id)) markInitiatedBot(id); // 已豁免不刷新，重启不延长 24 小时
  for (const { id } of parseInitiatedBotEntries(cfg.initiatedBots(), Date.now())) {
    await healInitiatedBot(client, id);
  }
  if (seeded.size) log(LogLevel.INFO, `Seeded ${seeded.size} initiated bot(s) from pm log`);
}

/**
 * 解析黑白名单用户资料做 bot/非人类判定：
 * 白名单/已验证中的 bot 记录清理（验证只针对人类账号），黑名单中的 bot
 * 标注并保留拉黑（删记录会解除拉黑，不能清）。未解析到的如实计数保留，
 * 不误删人类。解析路径依次：批量 GetUsers → 对话列表（主+归档）实体 →
 * 拉黑列表 GetBlocked → 联系人 GetContacts → ResolveUsername/fetchUserInfo
 * → 按记录昵称 contacts.Search（只认 ID 精确命中）。全程只查资料不发消息，
 * FLOOD_WAIT 即停并冷却。
 */
async function resolveAndPurgeBotRecords(client: TelegramClient): Promise<number> {
  const wlIds = [...new Set([...cfg.whitelist(), ...cfg.verified().map(r => Number(r.id))])]
    .filter(id => id > 0);
  const blIds = [...new Set(cfg.failed().map(r => Number(r.id)))].filter(id => id > 0);
  const ids = [...new Set([...wlIds, ...blIds])];
  if (!ids.length) return 0;
  await batchResolveUsers(client, ids);
  loadUserInfoCache();
  const usernameById = new Map<number, string>();
  const nameById = new Map<number, string>();
  for (const r of [...cfg.verified(), ...cfg.failed()]) {
    if (r?.username) usernameById.set(Number(r.id), String(r.username));
    if (r?.name) nameById.set(Number(r.id), String(r.name));
  }
  const unresolvedOf = () => ids.filter(id => userInfoCache.get(id)?.bot === undefined);
  const cacheWanted = (users: any[] | undefined, want: Set<number>) => {
    for (const u of users || []) {
      const uid = Number(u?.id);
      if (u && want.has(uid) && !(u instanceof Api.UserEmpty)) cacheUserFromSender(u);
    }
  };
  const noteFlood = (label: string, e: any): boolean => {
    const wait = floodWaitSeconds(e);
    if (wait > 0) {
      userResolveCooldownUntil = Date.now() + wait * 1000;
      log(LogLevel.WARN, `${label} FLOOD_WAIT ${wait}s, cooldown`);
      return true;
    }
    log(LogLevel.WARN, `${label} failed`, e);
    return false;
  };
  // 对话列表实体带 bot 标记：无用户名历史用户靠它解析
  if (unresolvedOf().length && Date.now() >= userResolveCooldownUntil) {
    try {
      // 主列表 + 归档列表（验证流程会归档陌生人对话，历史用户多在归档里）
      const [dialogsMain, dialogsArchived]: any[] = await Promise.all([
        withTimeout(client.getDialogs({ limit: 1000 } as any) as Promise<any>, 15000, null),
        withTimeout(client.getDialogs({ folder: 1, limit: 1000 } as any) as Promise<any>, 15000, null),
      ]);
      const want = new Set(ids);
      for (const d of [...(dialogsMain || []), ...(dialogsArchived || [])]) {
        const entity = d?.entity;
        const eid = Number(entity?.id);
        if (entity && want.has(eid)) cacheUserFromSender(entity);
      }
    } catch (e) { noteFlood("resolveAndPurgeBotRecords getDialogs", e); }
  }
  // 拉黑列表实体带 bot 标记与 accessHash：黑名单用户主要靠它解析
  if (unresolvedOf().length && Date.now() >= userResolveCooldownUntil) {
    try {
      let offset = 0;
      for (let page = 0; page < 20; page++) {
        const res: any = await withTimeout(
          client.invoke(new Api.contacts.GetBlocked({ offset, limit: 100 })) as Promise<any>, 8000, null);
        const users = res?.users || [];
        if (!users.length) break;
        cacheWanted(users, new Set(ids));
        offset += users.length;
        if (users.length < 100) break;
        if (!unresolvedOf().length) break;
      }
    } catch (e) { noteFlood("resolveAndPurgeBotRecords GetBlocked", e); }
  }
  // 联系人列表实体同样带 bot 标记
  if (unresolvedOf().length && Date.now() >= userResolveCooldownUntil) {
    try {
      const res: any = await withTimeout(
        client.invoke(new Api.contacts.GetContacts({ hash: bigInt.zero })) as Promise<any>, 8000, null);
      cacheWanted(res?.users, new Set(ids));
    } catch (e) { noteFlood("resolveAndPurgeBotRecords GetContacts", e); }
  }
  // 逐个兜底：ResolveUsername（有用户名）/ fetchUserInfo，并发 3
  {
    const unresolved = unresolvedOf();
    let cursor = 0;
    const workers = Array.from({ length: Math.min(3, unresolved.length) }, async () => {
      while (cursor < unresolved.length) {
        if (Date.now() < userResolveCooldownUntil) return;
        const id = unresolved[cursor++];
        try {
          const username = usernameById.get(id) || usernameCache.get(id);
          if (username) {
            const res = await withTimeout(
              client.invoke(new Api.contacts.ResolveUsername({ username })) as Promise<any>, 4000, null);
            const user = res?.users?.find((u: any) => Number(u?.id) === id);
            if (user && !(user instanceof Api.UserEmpty)) { cacheUserFromSender(user); continue; }
          }
          await withTimeout(fetchUserInfo(client, id), 4000, null);
        } catch (e) {
          if (noteFlood("resolveAndPurgeBotRecords resolve", e)) return;
        }
      }
    });
    await Promise.all(workers);
  }
  // 最后按记录昵称搜索，只认 ID 精确命中（防同名误判），并发 2
  {
    const unresolved = unresolvedOf().filter(id => {
      const n = nameById.get(id);
      return n && n !== "Unknown" && n !== String(id);
    });
    let cursor = 0;
    const workers = Array.from({ length: Math.min(2, unresolved.length) }, async () => {
      while (cursor < unresolved.length) {
        if (Date.now() < userResolveCooldownUntil) return;
        const id = unresolved[cursor++];
        try {
          const res: any = await withTimeout(
            client.invoke(new Api.contacts.Search({ q: nameById.get(id)!.slice(0, 64), limit: 20 })) as Promise<any>,
            6000, null);
          const user = res?.users?.find((u: any) => Number(u?.id) === id);
          if (user && !(user instanceof Api.UserEmpty)) cacheUserFromSender(user);
        } catch (e) {
          if (noteFlood("resolveAndPurgeBotRecords contacts.Search", e)) return;
        }
      }
    });
    await Promise.all(workers);
  }
  const classify = (list: number[]) => ({
    total: list.length,
    bot: list.filter(id => userInfoCache.get(id)?.bot === true).length,
    human: list.filter(id => userInfoCache.get(id)?.bot === false).length,
    unresolved: list.filter(id => userInfoCache.get(id)?.bot === undefined).length,
  });
  const wlCls = classify(wlIds);
  const blCls = classify(blIds);
  const removed = purgeBotRecords();
  log(LogLevel.INFO,
    `Bot check whitelist/verified: total ${wlCls.total}, bot ${wlCls.bot} (purged ${removed}), ` +
    `human ${wlCls.human}, unresolved ${wlCls.unresolved}; ` +
    `blacklist: total ${blCls.total}, bot ${blCls.bot} (annotated, retained), ` +
    `human ${blCls.human}, unresolved ${blCls.unresolved}`);
  return removed;
}

function withTimeout<T>(p: Promise<T>, ms: number, fallback: T): Promise<T> {
  return Promise.race([
    p.catch(() => fallback),
    new Promise<T>(resolve => { const t = setTimeout(() => resolve(fallback), ms); (t as any)?.unref?.(); }),
  ]);
}

// 批量解析用户资料：每 100 人一次 users.GetUsers；返回本次拿到的 user 对象（供头像下载）
async function batchResolveUsers(
  client: TelegramClient, ids: number[], forceIds?: Set<number>,
): Promise<Map<number, any>> {
  const found = new Map<number, any>();
  loadUserInfoCache();
  const now = Date.now();
  if (now < userResolveCooldownUntil) return found;
  const need = [...new Set(ids)].filter(id => {
    if (!(id > 0)) return false;
    // 强制头像检测：无头像成员不受资料新鲜/10 分钟尝试节流限制，重新批量解析拿实体
    if (forceIds?.has(id) && !avatarHasFreshAvatar(id)) return true;
    const rec = userInfoCache.get(id);
    if (rec && rec.bot !== undefined && now - rec.ts < 7 * 24 * 3600_000) return false;
    const attempted = userResolveAttempted.get(id) || 0;
    return now - attempted > 10 * 60_000;
  });
  for (let i = 0; i < need.length; i += 100) {
    const chunk = need.slice(i, i + 100);
    for (const id of chunk) userResolveAttempted.set(id, now);
    try {
      const inputs = chunk.map(id => new Api.InputUser({
        userId: bigInt(id),
        accessHash: (inputPeerCache.get(id) as any)?.accessHash ?? bigInt.zero,
      }));
      const res = await withTimeout(
        client.invoke(new Api.users.GetUsers({ id: inputs })) as Promise<any[]>, 4000, null as any);
      if (!res) break; // 超时：停止本轮，后台下次刷新再试，不阻塞面板
      for (const user of res) {
        if (!user || user instanceof Api.UserEmpty) continue;
        const uid = Number(user.id);
        if (!(uid > 0)) continue;
        found.set(uid, user);
        cacheUserFromSender(user);
      }
    } catch (e) {
      const wait = floodWaitSeconds(e);
      if (wait > 0) {
        userResolveCooldownUntil = Date.now() + wait * 1000;
        log(LogLevel.WARN, `batchResolveUsers FLOOD_WAIT ${wait}s, cooldown until ${new Date(userResolveCooldownUntil).toISOString()}`);
      } else {
        log(LogLevel.WARN, "batchResolveUsers failed", e);
      }
      break;
    }
  }
  return found;
}


// ─── 面板刷新实时状态探测 ─────────────────────────────────────────────────────
// 点刷新不只查头像：实时拉 Telegram 隐私设置被屏蔽用户列表
// （contacts.GetBlocked 分页全量）与本地黑白名单合并核对，并强制
// users.GetUsers 绕过资料缓存探测账号状态（仍屏蔽/实际未屏蔽、
// 已注销、bot/人类、用户名变更）。不一致只标注/合并显示，不自动改
// 本地拦截记录语义；Telegram 侧屏蔽但本地无记录者合并进黑名单列表
// 标注「本地无记录」，面板移除/清空时一并解除拉黑（用户显式动作）。
interface RealtimeProbeStats {
  field: string; checked: number; blocked: number; notBlocked: number;
  externalBlocked: number; deleted: number; usernameChanged: number;
  floodWaitSec: number; error?: string;
}
let lastRealtimeProbe: {
  at: number; blockedIds: Set<number>; deletedIds: Set<number>;
  externalIds: number[]; stats: RealtimeProbeStats;
} | null = null;

async function probeRealtimeStatus(
  client: TelegramClient, field: string, wlIds: number[], blIds: number[],
): Promise<RealtimeProbeStats> {
  const stats: RealtimeProbeStats = {
    field, checked: 0, blocked: 0, notBlocked: 0,
    externalBlocked: 0, deleted: 0, usernameChanged: 0, floodWaitSec: 0,
  };
  const blockedIds = new Set<number>();
  const deletedIds = new Set<number>();
  try {
    // 1) 被屏蔽用户列表全量分页（隐私设置里的屏蔽名单）
    let offset = 0;
    for (let page = 0; page < 50; page++) {
      const res: any = await withTimeout(
        client.invoke(new Api.contacts.GetBlocked({ offset, limit: 100 })) as Promise<any>, 8000, null);
      if (!res) { stats.error = "GetBlocked 超时"; break; }
      for (const b of res.blocked || []) {
        const uid = Number(b?.peerId?.userId ?? b?.peerId);
        if (uid > 0) blockedIds.add(uid);
      }
      for (const u of res.users || []) {
        if (u && !(u instanceof Api.UserEmpty)) cacheUserFromSender(u);
      }
      const got = (res.blocked || []).length;
      offset += got;
      if (got < 100) break;
    }
    // 2) 黑白名单成员强制 GetUsers 实时探测（绕过 7 天资料缓存/节流）
    const ids = [...new Set([...wlIds, ...blIds])].filter(id => id > 0);
    stats.checked = ids.length;
    for (let i = 0; i < ids.length; i += 100) {
      const chunk = ids.slice(i, i + 100);
      const inputs = chunk.map(id => new Api.InputUser({
        userId: bigInt(id),
        accessHash: (inputPeerCache.get(id) as any)?.accessHash ?? bigInt.zero,
      }));
      const res: any = await withTimeout(
        client.invoke(new Api.users.GetUsers({ id: inputs })) as Promise<any>, 6000, null);
      if (!res) { stats.error = stats.error || "GetUsers 超时"; break; }
      const seen = new Set<number>();
      for (const user of res) {
        const uid = Number(user?.id);
        if (!(uid > 0)) continue;
        seen.add(uid);
        if (user instanceof Api.UserEmpty || user.deleted) { deletedIds.add(uid); continue; }
        const prevUsername = userInfoCache.get(uid)?.username || usernameCache.get(uid);
        cacheUserFromSender(user);
        const nowUsername = user.username || undefined;
        if (prevUsername && prevUsername !== nowUsername) stats.usernameChanged++;
        if (!nowUsername) usernameCache.delete(uid);
      }
      // 响应里完全缺席且不在屏蔽名单：多为已注销/不可达，标注已注销待核
      for (const id of chunk) {
        if (!seen.has(id) && !blockedIds.has(id)) deletedIds.add(id);
      }
    }
    stats.blocked = blIds.filter(id => blockedIds.has(id)).length;
    stats.notBlocked = blIds.filter(id => !blockedIds.has(id)).length;
    // 外部解除屏蔽：本地有黑名单记录但 Telegram 已屏蔽列表中消失。
    // 其中 bot 视为用户主动解除意愿：24 小时豁免+静音+归档，避免 bot
    // 回复后又被当陌生私聊拦截屏蔽形成循环；人类仍按原验证逻辑。
    // 已在豁免期内不重复刷新（刷新检测本身不延长豁免）。
    const externallyUnblocked = blIds.filter(id => !blockedIds.has(id) && !deletedIds.has(id) && !isInitiatedBot(id));
    if (externallyUnblocked.length) {
      const r = await exemptUnblockedBots(externallyUnblocked, {
        isBot: async (id) => knownBot(id) || await isBot(client, id),
        mark: markInitiatedBot,
        mute: (id) => muteChat(client, id),
        archive: (id) => archiveChat(client, id),
        log: (msg, err) => log(LogLevel.WARN, msg, err),
      });
      if (r.exempted.length) log(LogLevel.INFO,
        `External unblock: exempted ${r.exempted.length} bot(s) for 24h + mute/archive (${r.exempted.join(",")}), failures ${r.failures.length}`);
    }
    const localSet = new Set(blIds);
    const externalIds = [...blockedIds].filter(id => !localSet.has(id));
    stats.externalBlocked = externalIds.length;
    stats.deleted = deletedIds.size;
    lastRealtimeProbe = { at: Date.now(), blockedIds, deletedIds, externalIds, stats };
    log(LogLevel.INFO,
      `Realtime probe (${field}): checked ${stats.checked}, blocked ${stats.blocked}, ` +
      `notBlocked ${stats.notBlocked}, externalBlocked ${stats.externalBlocked}, ` +
      `deleted ${stats.deleted}, usernameChanged ${stats.usernameChanged}` +
      (stats.error ? `, error ${stats.error}` : ""));
  } catch (e) {
    const wait = floodWaitSeconds(e);
    if (wait > 0) {
      userResolveCooldownUntil = Date.now() + wait * 1000;
      stats.floodWaitSec = wait;
    }
    stats.error = stats.error || String((e as any)?.message || e);
    log(LogLevel.WARN, `Realtime probe (${field}) failed`, e);
  }
  return stats;
}

// 头像下载限流：并发上限 3，单个 4 秒超时
let avatarActive = 0;
const avatarWaiters: Array<() => void> = [];
async function downloadAvatarLimited(
  client: TelegramClient, userId: number, user: any, force = false,
): Promise<string> {
  if (avatarActive >= 3) await new Promise<void>(r => avatarWaiters.push(r));
  avatarActive++;
  try {
    // 多路获取（实体解析 + 直下 + GetUserPhotos）单人预算 20 秒，面板接口
    // 只等 2.5 秒先返回缓存，本任务在后台继续，刷新即可补齐。
    return await withTimeout(wlAvatarDataUrl(client, userId, user, force), 20000, "timeout");
  } finally {
    avatarActive--;
    avatarWaiters.shift()?.();
  }
}

// 后台刷新列表数据：批量解析 + 头像限流下载 + 白名单最早私聊时间回填（并发 2）。
// force（面板点刷新）时对指定列表无头像成员强制检测：绕过失败负缓存与
// 确认无头像缓存逐个多路重试，已有头像的成功缓存复用不重下；同步等结果
// 回报命中数（总预算 40 秒，超时未完后台继续、pending 如实回报），
// 触发 FLOOD_WAIT 冷却则停剩余尝试并在统计里带 floodWaitSec。
async function refreshUserListData(
  client: TelegramClient, ids: number[], wlMissingTimeIds: number[],
  force?: { field: string; ids: number[] },
): Promise<AvatarCheckStats | null> {
  if (userListRefreshInFlight) {
    if (!force) { await userListRefreshInFlight.catch(() => {}); return null; }
    // 强制检测不能并入正在跑的普通刷新（它会跳过负缓存成员）：等它结束单独跑一轮
    await userListRefreshInFlight.catch(() => {});
    return refreshUserListData(client, ids, wlMissingTimeIds, force);
  }
  let stats: AvatarCheckStats | null = null;
  userListRefreshInFlight = (async () => {
    const forceIds = new Set((force?.ids || []).filter(id => id > 0));
    const users = await batchResolveUsers(client, ids, forceIds);
    // 头像对名单内全部成员尝试获取，不只限本轮批量解析返回的人：
    // 资料缓存新鲜（7 天内）时 batchResolveUsers 会跳过，旧实现因此在
    // 重启后（头像内存缓存为空）永远不下头像。现按头像缓存本身判缺。
    const needAvatar = [...new Set(ids)].filter(id => id > 0 && !avatarCacheFresh(id));
    const forceCheck = [...forceIds].filter(id => !avatarHasFreshAvatar(id));
    const attemptIds = [...new Set([...needAvatar, ...forceCheck])];
    if (attemptIds.length) {
      // 强制检测时批量实体来源（对话/拉黑/联系人）本轮重跑，不受 10 分钟节流；
      // FLOOD 冷却中 collectAvatarEntities 内部仍会直接返回。
      if (forceCheck.length) avatarBulkCollectAt = 0;
      await collectAvatarEntities(client, attemptIds, users);
      const results = new Map<number, string>();
      const tasks = attemptIds.map(id =>
        downloadAvatarLimited(client, id, users.get(id), forceIds.has(id))
          .then(r => { results.set(id, r); return r; }));
      if (force) {
        await withTimeout(Promise.all(tasks), 40000, null);
        const doneIds = forceCheck.filter(id => results.has(id));
        const hit = doneIds.filter(id => (results.get(id) || "").startsWith("ok:")).length;
        const pending = forceCheck.length - doneIds.length;
        const floodWaitSec = Math.max(0, Math.ceil((userResolveCooldownUntil - Date.now()) / 1000));
        stats = {
          field: force.field, checked: forceCheck.length, hit,
          missing: forceCheck.length - hit - pending, pending, floodWaitSec,
        };
        lastAvatarCheckStats = { ...stats, at: Date.now() };
        const tally: Record<string, number> = {};
        for (const id of doneIds) {
          const r = results.get(id)!;
          tally[r] = (tally[r] || 0) + 1;
        }
        log(LogLevel.INFO,
          `Avatar refresh (forced ${force.field}): checked ${stats.checked}, hit ${hit}, ` +
          `missing ${stats.missing}, pending ${pending}` +
          (floodWaitSec > 0 ? `, flood cooldown ${floodWaitSec}s` : "") +
          (doneIds.length ? `; ` + Object.entries(tally).map(([k, v]) => `${k}=${v}`).join(", ") : ""));
        if (pending > 0) {
          void Promise.all(tasks).then(() => {
            const finalHit = forceCheck.filter(id => (results.get(id) || "").startsWith("ok:")).length;
            log(LogLevel.INFO,
              `Avatar refresh (forced ${force.field}) background done: checked ${forceCheck.length}, ` +
              `hit ${finalHit}, missing ${forceCheck.length - finalHit}`);
          }).catch(() => {});
        }
      } else {
        const rs = await Promise.all(tasks);
        const tally: Record<string, number> = {};
        for (const r of rs) tally[r] = (tally[r] || 0) + 1;
        log(LogLevel.INFO,
          `Avatar refresh: ${attemptIds.length} attempted, ` +
          Object.entries(tally).map(([k, v]) => `${k}=${v}`).join(", "));
      }
    } else if (force) {
      const floodWaitSec = Math.max(0, Math.ceil((userResolveCooldownUntil - Date.now()) / 1000));
      stats = { field: force.field, checked: 0, hit: 0, missing: 0, pending: 0, floodWaitSec };
      lastAvatarCheckStats = { ...stats, at: Date.now() };
      log(LogLevel.INFO,
        `Avatar refresh (forced ${force.field}): checked 0, hit 0, missing 0 (all have avatars)`);
    }
    // 白名单旧记录无加白时间：查最早一条私聊回填；限流并发 2 + 超时 + FLOOD 冷却。
    // 强制头像检测轮次不等待回填（后台跑），避免拖慢命中数回报。
    const backfill = (async () => {
    if (wlMissingTimeIds.length && Date.now() >= userResolveCooldownUntil) {
      const addedById = new Map(cfg.wlAdded().filter(r => r && Number(r.id) > 0).map(r => [Number(r.id), r.time]));
      let backfilled = false;
      let cursor = 0;
      const workers = Array.from({ length: Math.min(2, wlMissingTimeIds.length) }, async () => {
        while (cursor < wlMissingTimeIds.length) {
          if (Date.now() < userResolveCooldownUntil) return;
          const id = wlMissingTimeIds[cursor++];
          try {
            const msgs: any = await withTimeout(
              client.getMessages(peerTarget(id), { limit: 1, reverse: true } as any) as Promise<any>, 4000, null);
            const first = Array.isArray(msgs) ? msgs[0] : null;
            const ts = Number(first?.date);
            if (Number.isFinite(ts) && ts > 0) {
              addedById.set(id, new Date(ts * 1000).toISOString());
              backfilled = true;
            }
          } catch (e) {
            const wait = floodWaitSeconds(e);
            if (wait > 0) userResolveCooldownUntil = Date.now() + wait * 1000;
          }
        }
      });
      await Promise.all(workers);
      if (backfilled) {
        const keep = new Set(cfg.whitelist());
        set(D.WL_ADDED, [...addedById.entries()]
          .filter(([id]) => keep.has(id))
          .map(([id, time]) => ({ id, time })).slice(-10000));
      }
    }
    })().catch(e => log(LogLevel.WARN, "refreshUserListData backfill failed", e));
    if (!force) await backfill;
  })().catch(e => log(LogLevel.WARN, "refreshUserListData failed", e))
    .finally(() => { userListRefreshInFlight = null; });
  await userListRefreshInFlight;
  return stats;
}


async function getSelfId(client: TelegramClient): Promise<number> {
  if (_selfId !== null) return _selfId;
  const me = await safeGetMe(client);
  _selfId = me ? Number((me as any).id) : 0;
  return _selfId!;
}

/** 是否有头像：photo 为空或 UserProfilePhotoEmpty 均视为无头像 */
function hasProfilePhoto(user: any): boolean {
  const photo = user?.photo;
  if (!photo) return false;
  if (photo.className === "UserProfilePhotoEmpty") return false;
  if ((Api as any).UserProfilePhotoEmpty && photo instanceof (Api as any).UserProfilePhotoEmpty) return false;
  return true;
}

/** 是否有用户名：主用户名或任一启用中的收藏用户名均算有 */
function hasUsername(user: any): boolean {
  if (user?.username) return true;
  return Array.isArray(user?.usernames) &&
    user.usernames.some((u: any) => u?.username && u.active !== false);
}

function cacheUserFromSender(sender: any): void {
  if (!sender?.id) return;
  const id       = Number(sender.id);
  const name     = [sender.firstName, sender.lastName].filter(Boolean).join(" ").trim() || "Unknown";
  const username = sender.username as string | undefined;
  if (sender.photo !== undefined) boundedSet(knownUserEntities, id, sender);
  boundedSet(nameCache, id, name);
  if (username) boundedSet(usernameCache, id, username);
  rememberUserInfo(id, name, username, sender.photo === undefined ? undefined : hasProfilePhoto(sender), "bot" in sender ? !!sender.bot : undefined,
    sender.accessHash !== undefined && sender.accessHash !== null ? String(sender.accessHash) : undefined);

  // A new private sender may not be in teleproto's entity cache yet. Preserve the
  // access hash carried by the update so replies/actions can address that user.
  if (sender.accessHash !== undefined && sender.accessHash !== null) {
    boundedSet(inputPeerCache, id, new Api.InputPeerUser({
      userId: sender.id,
      accessHash: sender.accessHash,
    }));
  }
}

function cacheInputPeer(userId: number, peer: any): void {
  if (userId > 0 && peer instanceof Api.InputPeerUser) {
    boundedSet(inputPeerCache, userId, peer);
  }
}

async function resolveInputPeer(client: TelegramClient, userId: number): Promise<Api.TypeInputPeer> {
  const cached = inputPeerCache.get(userId);
  if (cached) return cached;
  loadUserInfoCache();
  const restored = inputPeerCache.get(userId);
  if (restored) return restored;

  try {
    const peer = await client.getInputEntity(bigInt(userId));
    cacheInputPeer(userId, peer);
    return peer;
  } catch {
    // 实体不在本地缓存（对话已删/历史拉黑用户）：accessHash=0 兜底，
    // 拉黑列表/联系人等服务端已知关系可由此定位，解除拉黑不直接失败
    return new Api.InputPeerUser({ userId: bigInt(userId), accessHash: bigInt.zero });
  }
}

function peerTarget(userId: number): Api.TypeInputPeer | number {
  return inputPeerCache.get(userId) ?? userId;
}

async function cachePeerFromMessage(message: Api.Message, userId: number): Promise<void> {
  const directPeer = (message as any).inputChat;
  if (directPeer) cacheInputPeer(userId, directPeer);
  if (inputPeerCache.has(userId)) return;

  try {
    const peer = await (message as any).getInputChat?.();
    cacheInputPeer(userId, peer);
  } catch {}
}

async function fetchUserInfo(client: TelegramClient, userId: number): Promise<any | null> {
  try {
    const e = await client.getEntity(userId) as any;
    cacheUserFromSender(e);
    return e;
  } catch {}

  try {
    const input = await client.getInputEntity(bigInt(userId));
    if (input instanceof Api.InputPeerUser) {
      const res = await client.invoke(new Api.users.GetUsers({
        id: [new Api.InputUser({ userId: input.userId, accessHash: input.accessHash })]
      })) as any[];
      const user = res?.[0];
      if (user && !(user instanceof Api.UserEmpty)) {
        cacheUserFromSender(user);
        return user;
      }
    }
  } catch {}

  return null;
}

async function getDisplayName(client: TelegramClient, userId: number): Promise<string> {
  if (nameCache.has(userId)) return nameCache.get(userId)!;
  const user = await fetchUserInfo(client, userId);
  if (user) {
    const name = [user.firstName, user.lastName].filter(Boolean).join(" ").trim() || "Unknown";
    return name;
  }
  return String(userId);
}

function userLink(id: number, name: string): string {
  return `<a href="tg://user?id=${attrEscape(id)}">${htmlEscape(name)} (${htmlEscape(id)})</a>`;
}

function isBotFromSender(sender: any): boolean {
  return !!(sender as any)?.bot;
}

async function isBot(client: TelegramClient, userId: number): Promise<boolean> {
  const user = await fetchUserInfo(client, userId);
  return !!user?.bot;
}

// ─── 会话操作 ─────────────────────────────────────────────────────────────────

async function archiveChat(client: TelegramClient, userId: number): Promise<boolean> {
  try {
    const peer = await resolveInputPeer(client, userId);
    await client.invoke(new Api.folders.EditPeerFolders({
      folderPeers: [new Api.InputFolderPeer({ peer, folderId: 1 })]
    }));
    return true;
  } catch (e) { log(LogLevel.ERROR, `archive failed ${userId}`, e); return false; }
}

async function muteChat(client: TelegramClient, userId: number): Promise<boolean> {
  try {
    const peer = await resolveInputPeer(client, userId);
    await client.invoke(new Api.account.UpdateNotifySettings({
      peer: new Api.InputNotifyPeer({ peer }) as any,
      settings: new Api.InputPeerNotifySettings({ muteUntil: 2147483647, showPreviews: false, silent: true })
    }));
    return true;
  } catch (e) { log(LogLevel.ERROR, `mute failed ${userId}`, e); return false; }
}

function floodWaitSeconds(e: any): number {
  const m = String(e?.errorMessage ?? e?.message ?? e).match(/FLOOD_WAIT_(\d+)/);
  return m ? Math.min(300, parseInt(m[1])) : 0;
}

async function withRetry<T>(label: string, fn: () => Promise<T>, attempts = 3): Promise<T> {
  let lastErr: any;
  for (let i = 1; i <= attempts; i++) {
    try {
      const r = await fn();
      if (r === false) throw new Error(`${label} returned false`);
      return r;
    } catch (e) {
      lastErr = e;
      log(LogLevel.WARN, `${label} attempt ${i}/${attempts} failed`, e);
      if (i < attempts) {
        const wait = floodWaitSeconds(e) || i * 2;
        await new Promise(r => setTimeout(r, wait * 1000));
      }
    }
  }
  throw lastErr;
}

async function notifySelf(client: TelegramClient, text: string) {
  try {
    const selfId = await getSelfId(client);
    if (selfId) await client.sendMessage(selfId, { message: text, parseMode: "html" });
  } catch (e) { log(LogLevel.WARN, "notifySelf failed", e); }
}

async function blockUser(client: TelegramClient, userId: number): Promise<boolean> {
  try {
    await withRetry(`block ${userId}`, async () => {
      const peer = await resolveInputPeer(client, userId);
      return await client.invoke(new Api.contacts.Block({ id: peer }));
    });
    log(LogLevel.INFO, `Blocked ${userId}`);
    return true;
  } catch (e) {
    log(LogLevel.ERROR, `block failed after retries ${userId}`, e);
    await notifySelf(client, `❌ PMCaptcha 拉黑失败：${userId}\n${htmlEscape(String((e as any)?.message ?? e))}`);
    return false;
  }
}

async function unblockUser(client: TelegramClient, userId: number): Promise<boolean> {
  try {
    const peer = await resolveInputPeer(client, userId);
    await client.invoke(new Api.contacts.Unblock({ id: peer }));
    log(LogLevel.INFO, `Unblocked ${userId}`);
    return true;
  } catch (e) {
    log(LogLevel.WARN, `unblock failed ${userId}`, e);
    return false;
  }
}

async function deleteHistory(client: TelegramClient, userId: number): Promise<boolean> {
  try {
    // 双方删除：revoke=true 双方撤回全部消息；justClear=false 删除对话本身
    // （justClear=true 只清记录、对话框还在）；affectedHistory.offset>0 表示
    // 还有剩余，循环调用直到 offset=0 才算完全删除对话框和聊天记录。
    // 整段可重入：FLOOD_WAIT/瞬时错误由 withRetry 等满重试，不吞错误。
    const rounds = await withRetry(`delete history ${userId}`, async () => {
      const peer = await resolveInputPeer(client, userId);
      let n = 0;
      for (;;) {
        const res: any = await client.invoke(new Api.messages.DeleteHistory({
          peer, justClear: false, revoke: true, maxId: 0,
        }));
        n++;
        const offset = Number(res?.offset ?? 0);
        log(LogLevel.INFO, `DeleteHistory ${userId} round ${n}: pts=${res?.pts} offset=${offset}`);
        if (!Number.isFinite(offset) || offset <= 0) break;
        if (n >= 100) {
          log(LogLevel.WARN, `delete history ${userId}: offset still ${offset} after ${n} rounds, stop`);
          break;
        }
      }
      return n;
    });
    log(LogLevel.INFO, `Deleted history and dialog (revoke both sides, ${rounds} round(s)) ${userId}`);
    return true;
  } catch (e) {
    log(LogLevel.ERROR, `delete history failed after retries ${userId}`, e);
    await notifySelf(client, `❌ PMCaptcha 删除对话失败：${userId}\n${htmlEscape(String((e as any)?.message ?? e))}`);
    return false;
  }
}

const reportInFlight = new Set<number>();

async function reportSpam(client: TelegramClient, userId: number): Promise<boolean> {
  if (cfg.reported().includes(userId)) {
    log(LogLevel.INFO, `Skip duplicate report ${userId} (already reported)`);
    return true;
  }
  if (reportInFlight.has(userId)) {
    log(LogLevel.INFO, `Skip duplicate report ${userId} (in flight)`);
    return false;
  }
  reportInFlight.add(userId);
  try {
    try {
      await withRetry(`report ${userId}`, async () => {
        const peer = await resolveInputPeer(client, userId);
        return await client.invoke(new Api.account.ReportPeer({
          peer, reason: new Api.InputReportReasonSpam(), message: REPORT_MESSAGE
        }));
      });
    } catch (e) {
      // Fallback: messages.reportSpam is the in-dialog spam report endpoint.
      log(LogLevel.WARN, `account.ReportPeer failed for ${userId}, trying messages.ReportSpam`, e);
      await withRetry(`reportSpam ${userId}`, async () => {
        const peer = await resolveInputPeer(client, userId);
        return await client.invoke(new Api.messages.ReportSpam({ peer }));
      });
    }
    const list = cfg.reported();
    if (!list.includes(userId)) { list.push(userId); set(D.REPORTED, list.slice(-5000)); }
    log(LogLevel.INFO, `Reported ${userId} (${REPORT_MESSAGE})`);
    return true;
  } catch (e) {
    log(LogLevel.ERROR, `report failed after retries ${userId}`, e);
    await notifySelf(client, `❌ PMCaptcha 举报失败：${userId}\n${htmlEscape(String((e as any)?.message ?? e))}`);
    return false;
  } finally {
    reportInFlight.delete(userId);
  }
}

async function unmuteChat(client: TelegramClient, userId: number) {
  try {
    const peer = await resolveInputPeer(client, userId);
    await client.invoke(new Api.account.UpdateNotifySettings({
      peer: new Api.InputNotifyPeer({ peer }) as any,
      settings: new Api.InputPeerNotifySettings({ muteUntil: 0, showPreviews: true, silent: false })
    }));
  } catch (e) { log(LogLevel.ERROR, `unmute failed ${userId}`, e); }
}

async function unarchiveChat(client: TelegramClient, userId: number) {
  try {
    const peer = await resolveInputPeer(client, userId);
    await client.invoke(new Api.folders.EditPeerFolders({
      folderPeers: [new Api.InputFolderPeer({ peer, folderId: 0 })]
    }));
  } catch (e) { log(LogLevel.ERROR, `unarchive failed ${userId}`, e); }
}

async function runFailActions(client: TelegramClient, userId: number) {
  await archiveChat(client, userId);
  await muteChat(client, userId);
  const actions = [...new Set(cfg.failActions())];
  // Order matters: report first (blocking/deleting first can make the
  // report fail), then block, then delete history last.
  if (actions.includes(FailAction.REPORT)) await reportSpam(client, userId);
  if (actions.includes(FailAction.BLOCK))  await blockUser(client, userId);
  if (actions.includes(FailAction.DELETE)) await deleteHistory(client, userId);
  // mute/archive already done above; kick/ban are group-only and rejected at set time.
}

async function runPassActions(client: TelegramClient, userId: number) {
  for (const a of cfg.passActions()) {
    if (a === PassAction.UNMUTE)    await unmuteChat(client, userId);
    if (a === PassAction.UNARCHIVE) await unarchiveChat(client, userId);
    if (a === PassAction.WL)        wl.add(userId);
  }
}

// ─── 验证状态 ─────────────────────────────────────────────────────────────────

type CaptchaTimer = ReturnType<GenerationContext["setTimeout"]>;

interface CaptchaState {
  answer:   string;                             // 正确答案
  question: string;                             // 题目 / 表情验证提示（用于刷新消息）
  tries:    number;                             // 已尝试次数
  timer:    CaptchaTimer | null;
  msgIds:   number[];                           // 所有验证消息 ID
  mode:     CaptchaMode;                        // 当前验证模式
  generation: number;
}

let runtimeLifecycle: GenerationContext | null = null;
let runtimeGeneration = 0;
const states = new Map<number, CaptchaState>();

function getActiveLifecycle(): GenerationContext | null {
  if (runtimeLifecycle && !runtimeLifecycle.signal.aborted && runtimeGeneration === getCurrentGeneration()) {
    return runtimeLifecycle;
  }

  const current = tryGetCurrentGenerationContext();
  if (!current || current.signal.aborted) return null;
  runtimeLifecycle = current;
  runtimeGeneration = current.generation;
  return current;
}

function isStateCurrent(state: CaptchaState): boolean {
  const lifecycle = getActiveLifecycle();
  return !!lifecycle && state.generation === lifecycle.generation && !lifecycle.signal.aborted;
}

function clearCaptchaTimer(state: CaptchaState): void {
  if (state.timer) {
    clearTimeout(state.timer);
    state.timer = null;
  }
}

function removeCaptchaState(userId: number): CaptchaState | undefined {
  const state = states.get(userId);
  if (!state) return undefined;
  clearCaptchaTimer(state);
  states.delete(userId);
  return state;
}

function drainCaptchaStates(): void {
  for (const state of states.values()) {
    clearCaptchaTimer(state);
  }
  states.clear();
}

async function cleanupCaptchaMessages(client: TelegramClient, userId: number, state: CaptchaState) {
  if (!isStateCurrent(state)) return;
  for (const id of state.msgIds) {
    if (!isStateCurrent(state)) return;
    try { await client.deleteMessages(peerTarget(userId), [id], { revoke: false }); } catch {}
  }
}

// ─── 消息重建（用于实时刷新）─────────────────────────────────────────────────

/** 重建文字类验证消息文本（含最新的 timeout/tries/failActions） */
function rebuildCaptchaText(state: CaptchaState): string {
  const timeout    = cfg.timeout();
  const maxTries   = cfg.maxTries();
  const actions    = cfg.failActions();
  const custom     = cfg.prompt();
  const actionDesc = actions.length
    ? actions.map(a => FAIL_ACTION_LABEL[a] ?? a).join("、")
    : "仅归档并静音";
  const remaining  = maxTries > 0 ? maxTries - state.tries : 0;

  function buildFooter(): string {
    const lines: string[] = [];
    if (timeout > 0)  lines.push(`⏱ 验证时间：<b>${htmlEscape(timeout)}</b> 秒`);
    if (maxTries > 0) lines.push(`🔢 剩余次数：<b>${htmlEscape(remaining > 0 ? remaining : maxTries)}</b> 次`);
    lines.push(`⚠️ 验证失败将会：${htmlEscape(actionDesc)}`);
    return lines.length ? "\n\n" + lines.join("\n") : "";
  }

  switch (state.mode) {
    case CaptchaMode.MATH: {
      const footer = buildFooter();
      return custom
        ? htmlEscape(custom).replace("{question}", htmlEscape(state.question))
        : `🔒 <b>人机验证</b>\n\n请回复以下算式的答案：\n\n${codeTag(`${state.question} = ?`)}${footer}`;
    }
    case CaptchaMode.EMOJI: {
      const footer = buildFooter();
      return custom
        ? htmlEscape(custom).replace("{question}", htmlEscape(state.question))
        : `🔒 <b>人机验证</b>\n\n请发送任意贴纸或表情 emoji 以证明你不是机器人${footer}`;
    }
    default:
      return "";
  }
}

/**
 * 刷新所有正在进行中的验证消息（在超时/次数/失败操作变更后调用）。
 * 更新验证消息正文。
 */
async function refreshActiveCaptchas(client: TelegramClient): Promise<void> {
  for (const [userId, state] of states.entries()) {
    const promptMsgId = state.msgIds[0];
    if (!promptMsgId) continue;
    try {
      const newText = rebuildCaptchaText(state);
      if (newText) {
        await client.editMessage(peerTarget(userId), { message: promptMsgId, text: newText, parseMode: "html" });
      }
    } catch (e) {
      log(LogLevel.WARN, `refreshActiveCaptchas: failed to update msg for ${userId}`, e);
    }
  }
}

// ─── 发送验证 ─────────────────────────────────────────────────────────────────

function modeLabel(m: CaptchaMode): string {
  return {
    [CaptchaMode.MATH]:    "个位算数验证",
    [CaptchaMode.EMOJI]:   "表情验证",
  }[m] ?? m;
}

function mathQuestion(): { question: string; answer: string } {
  // 个位算数：两个一位数（0-9）的加、减、乘，减法保证非负
  const rand = (min: number, max: number) => randomInt(min, max + 1);
  const type = rand(0, 2);
  const a = rand(0, 9), b = rand(0, 9);
  if (type === 0) return { question: `${a} + ${b}`, answer: String(a + b) };
  if (type === 1) {
    const hi = Math.max(a, b), lo = Math.min(a, b);
    return { question: `${hi} - ${lo}`, answer: String(hi - lo) };
  }
  return { question: `${a} × ${b}`, answer: String(a * b) };
}

const EMOJI_TEXT_RE = /[\p{Extended_Pictographic}\u{1F1E6}-\u{1F1FF}\u20E3]/u;

/** 消息是否为贴纸 / 骰子表情 / 自定义表情（任意一种均算表情回复） */
function isEmojiMessage(message: Api.Message): boolean {
  const media: any = (message as any).media;
  if (media instanceof Api.MessageMediaDice) return true;
  const doc: any = media?.document;
  if (doc && Array.isArray(doc.attributes)
      && doc.attributes.some((a: any) => a instanceof Api.DocumentAttributeSticker)) return true;
  const entities: any[] = (message as any).entities ?? [];
  return entities.some((e: any) => e instanceof Api.MessageEntityCustomEmoji);
}

async function sendCaptcha(client: TelegramClient, userId: number): Promise<void> {
  const lifecycle = getActiveLifecycle();
  if (!lifecycle) return;

  const existing = removeCaptchaState(userId);
  if (existing) {
    await cleanupCaptchaMessages(client, userId, existing);
  }

  const mode    = cfg.mode();
  const timeout = cfg.timeout();
  const tries   = cfg.maxTries();
  const actions = cfg.failActions();
  const custom  = cfg.prompt();

  const actionDesc = actions.length
    ? actions.map(a => FAIL_ACTION_LABEL[a] ?? a).join("、")
    : "仅归档并静音";

  function buildFooter(): string {
    const lines: string[] = [];
    if (timeout > 0) lines.push(`⏱ 验证时间：<b>${htmlEscape(timeout)}</b> 秒`);
    if (tries   > 0) lines.push(`🔢 剩余次数：<b>${htmlEscape(tries)}</b> 次`);
    lines.push(`⚠️ 验证失败将会：${htmlEscape(actionDesc)}`);
    return lines.length ? "\n\n" + lines.join("\n") : "";
  }

  let answer   = "";
  let question = "";
  const msgIds: number[] = [];

  try {
    switch (mode) {

      case CaptchaMode.MATH: {
        const { question: q, answer: ans } = mathQuestion();
        answer   = ans;
        question = q;
        const footer = buildFooter();
        const text = custom
          ? htmlEscape(custom).replace("{question}", htmlEscape(q))
          : `🔒 <b>人机验证</b>\n\n请回复以下算式的答案：\n\n${codeTag(`${q} = ?`)}${footer}`;
        const m = await client.sendMessage(peerTarget(userId), { message: text, parseMode: "html" });
        msgIds.push(m.id);
        break;
      }

      case CaptchaMode.EMOJI: {
        answer   = "emoji";
        question = "任意贴纸或表情 emoji";
        const footer = buildFooter();
        const text = custom
          ? htmlEscape(custom).replace("{question}", htmlEscape(question))
          : `🔒 <b>人机验证</b>\n\n请发送任意贴纸或表情 emoji 以证明你不是机器人${footer}`;
        const m = await client.sendMessage(peerTarget(userId), { message: text, parseMode: "html" });
        msgIds.push(m.id);
        break;
      }
    }

    if (!answer) {
      log(LogLevel.WARN, `sendCaptcha: answer empty (mode=${mode}), fallback to MATH`);
      const { question: q, answer: ans } = mathQuestion();
      answer   = ans;
      question = q;
      const m = await client.sendMessage(peerTarget(userId), {
          message: `🔒 <b>人机验证</b>（降级）\n\n请回复以下算式的答案：\n\n${codeTag(`${q} = ?`)}`,
        parseMode: "html"
      });
      msgIds.push(m.id);
    }

    if (lifecycle.signal.aborted || lifecycle.generation !== getCurrentGeneration()) return;

    const state: CaptchaState = { answer, question, tries: 0, timer: null, msgIds, mode, generation: lifecycle.generation };

    if (timeout > 0) {
      state.timer = lifecycle.setTimeout(() => {
        void lifecycle.runTask(async () => {
          if (!isStateCurrent(state)) return;
          const st = states.get(userId);
          if (st !== state) return;
          removeCaptchaState(userId);
          log(LogLevel.INFO, `Captcha timed out: ${userId}`);
          const name = await getDisplayName(client, userId).catch(() => String(userId));
          if (!isStateCurrent(state)) return;
          rec.addFailed(userId, name, "timeout", usernameCache.get(userId));
          rec.delVerified(userId);
          addPmLog(userId, "验证超时，已执行失败动作");
          await cleanupCaptchaMessages(client, userId, st);
          if (!isStateCurrent(state)) return;
          try {
            await client.sendMessage(peerTarget(userId), { message: "⏰ 验证超时，对话已被限制。", parseMode: "html" });
          } catch {}
          if (!isStateCurrent(state)) return;
          await runFailActions(client, userId);
        }, { label: `pmcaptcha-timeout:${userId}` }).catch((error) => {
          log(LogLevel.ERROR, `Captcha timeout task failed: ${userId}`, error);
        });
      }, timeout * 1000, { label: `pmcaptcha-timer:${userId}` });
    }

    states.set(userId, state);
    log(LogLevel.INFO, `Captcha sent (${mode}, timeout=${timeout}s) → user ${userId}`);

  } catch (e) {
    log(LogLevel.ERROR, `Failed to send captcha to ${userId}`, e);
  }
}

// ─── 处理验证回复 ─────────────────────────────────────────────────────────────

async function handleReply(client: TelegramClient, userId: number, input: string, incomingMsgId: number, emojiReply: boolean = false): Promise<void> {
  const state = states.get(userId);
  if (!state || !isStateCurrent(state)) return;

  const isEmojiMode = normalizeCaptchaMode(state.mode) === CaptchaMode.EMOJI;
  if (!input.trim() && !emojiReply) { addPmLog(userId, "验证回复（非文字）"); return; }

  if (incomingMsgId && state.msgIds.length < 200) state.msgIds.push(incomingMsgId);

  if (!state.answer) {
    log(LogLevel.WARN, `handleReply: empty answer for user ${userId}`);
    removeCaptchaState(userId);
    addPmLog(userId, "验证状态异常");
    await cleanupCaptchaMessages(client, userId, state);
    try { await client.sendMessage(peerTarget(userId), { message: "❌ 验证状态异常，请联系对方重置。", parseMode: "html" }); } catch {}
    return;
  }

  const correct = isEmojiMode
    ? emojiReply || EMOJI_TEXT_RE.test(input)
    : input.trim().length <= 64 && input.trim() === state.answer.trim();

  if (correct) {
    removeCaptchaState(userId);
    await cleanupCaptchaMessages(client, userId, state);
    const name = await getDisplayName(client, userId).catch(() => String(userId));
    if (!isStateCurrent(state)) return;
    rec.addVerified(userId, name, usernameCache.get(userId));
    rec.delFailed(userId);
    addPmLog(userId, "验证通过");
    log(LogLevel.INFO, `User ${userId} passed captcha`);
    await runPassActions(client, userId);
    if (!isStateCurrent(state)) return;
    try {
      await client.sendMessage(peerTarget(userId), { message: "✅ 验证通过！欢迎与我对话。", parseMode: "html" });
    } catch {}
    return;
  }

  state.tries++;
  const max       = cfg.maxTries();
  const remaining = max > 0 ? max - state.tries : Infinity;

  if (max > 0 && state.tries >= max) {
    removeCaptchaState(userId);
    await cleanupCaptchaMessages(client, userId, state);
    const name = await getDisplayName(client, userId).catch(() => String(userId));
    if (!isStateCurrent(state)) return;
    rec.addFailed(userId, name, "max_tries", usernameCache.get(userId));
    rec.delVerified(userId);
    addPmLog(userId, "验证失败（次数用完），已执行失败动作");
    log(LogLevel.INFO, `User ${userId} failed captcha (max tries)`);
    try {
      await client.sendMessage(peerTarget(userId), { message: "❌ 验证失败次数过多，对话已被限制。", parseMode: "html" });
    } catch {}
    if (!isStateCurrent(state)) return;
    await runFailActions(client, userId);
  } else {
    addPmLog(userId, "验证答错");
    const hint = remaining === Infinity ? "请重试。" : `请重试（剩余次数：${remaining}）`;
    try {
      const wrongText = isEmojiMode ? `❌ 请发送任意贴纸或表情 emoji，${htmlEscape(hint)}` : `❌ 答案错误，${htmlEscape(hint)}`;
      const hintMsg = await client.sendMessage(peerTarget(userId), { message: wrongText, parseMode: "html" });
      if (!isStateCurrent(state)) return;
      state.msgIds.push(hintMsg.id);
    } catch {}
  }
}

// ─── 自动过白规则检查 ─────────────────────────────────────────────────────────

/** 结果类型：pass=自动通过, block=自动拦截, skip=继续下一规则 */
type AutoRuleResult = "pass" | "block" | "skip";

/**
 * 1. 主动对话过白 (initiative)
 *    当我方主动发起私聊时，对方自动加入白名单。
 *    此规则在 message.out 分支中已内置处理，此处仅作为占位标识。
 *    实际逻辑在 messageListener 的 message.out 分支中。
 */

/** 历史对话中是否存在我方发出的消息（主动对话过）；查不到按无处理，不误伤 */
async function hasOutgoingHistory(client: TelegramClient, userId: number, currentMsgId: number): Promise<boolean> {
  try {
    const messages = await client.getMessages(peerTarget(userId), { limit: 50 });
    return messages.some((m: any) => m.id !== currentMsgId && m.out);
  } catch (e) {
    log(LogLevel.WARN, `hasOutgoingHistory failed for ${userId}`, e);
    return false;
  }
}

/** bot 放行用：24 小时内有我方发出的消息才算主动启动（与豁免过期同口径） */
async function hasRecentOutgoingHistory(client: TelegramClient, userId: number, currentMsgId: number): Promise<boolean> {
  try {
    const messages = await client.getMessages(peerTarget(userId), { limit: 50 });
    const cutoffSec = (Date.now() - INITIATED_BOT_TTL_MS) / 1000;
    return messages.some((m: any) => m.id !== currentMsgId && m.out && Number(m.date || 0) >= cutoffSec);
  } catch (e) {
    log(LogLevel.WARN, `hasRecentOutgoingHistory failed for ${userId}`, e);
    return false;
  }
}

/**
 * 1.5 有历史对话加白 (history_whitelist)
 *    历史对话中存在我方发出的消息（主动发过/聊过）→ 自动加入白名单放行。
 */
async function checkHistoryWhitelist(client: TelegramClient, userId: number, currentMsgId: number): Promise<AutoRuleResult> {
  if (!cfg.historyWhitelist()) return "skip";
  if (await hasOutgoingHistory(client, userId, currentMsgId)) {
    wl.add(userId);
    log(LogLevel.INFO, `Auto-whitelist user ${userId} by outgoing history`);
    return "pass";
  }
  return "skip";
}

/**
 * 2. 聊天记录过白 (chat_history)
 *    用户历史消息数 >= N 时自动通过
 */
async function checkChatHistory(client: TelegramClient, userId: number, currentMsgId: number): Promise<AutoRuleResult> {
  const threshold = cfg.historyCount();
  if (threshold <= 0) return "skip"; // 禁用

  try {
    // 获取与该用户的聊天记录（排除当前消息）
    const messages = await client.getMessages(peerTarget(userId), { limit: threshold + 1 });
    let count = 0;
    for (const msg of messages) {
      if (msg.id !== currentMsgId) count++;
    }
    if (count >= threshold) {
      wl.add(userId);
      log(LogLevel.INFO, `Auto-pass user ${userId} by chat_history (${count} >= ${threshold})`);
      return "pass";
    }
  } catch (e) {
    log(LogLevel.WARN, `checkChatHistory failed for ${userId}`, e);
  }
  return "skip";
}

/**
 * 3. 共同群过白 (groups_in_common)
 *    用户与自己的共同群 >= N 个时自动通过
 */
async function checkGroupsInCommon(client: TelegramClient, userId: number): Promise<AutoRuleResult> {
  const threshold = cfg.groupsInCommon();
  if (threshold <= 0) return "skip"; // 禁用（0 时 commonChatsCount>=0 恒真，会放行所有人）

  try {
    const result = await client.invoke(
      new Api.users.GetFullUser({ id: peerTarget(userId) })
    ) as any;
    const commonChatsCount = result?.fullUser?.commonChatsCount ?? 0;
    if (commonChatsCount >= threshold) {
      wl.add(userId);
      log(LogLevel.INFO, `Auto-pass user ${userId} by groups_in_common (${commonChatsCount} >= ${threshold})`);
      return "pass";
    }
  } catch (e) {
    log(LogLevel.WARN, `checkGroupsInCommon failed for ${userId}`, e);
  }
  return "skip";
}

/**
 * 4. 关键词过白 (word_filter)
 *    消息包含白名单关键词 → 自动通过
 *    消息包含黑名单关键词 → 自动拦截
 */
async function checkWordFilter(client: TelegramClient, userId: number, message: Api.Message): Promise<AutoRuleResult> {
  const text = message.text || (message as any).caption || "";
  if (!text) return "skip";

  // 白名单关键词检查
  const wlWords = cfg.wlWords();
  if (wlWords.length > 0) {
    for (const word of wlWords) {
      if (text.includes(word)) {
        wl.add(userId);
        log(LogLevel.INFO, `Auto-pass user ${userId} by whitelist word: "${word}"`);
        return "pass";
      }
    }
  }

  // 黑名单关键词检查
  const blWords = cfg.blWords();
  if (blWords.length > 0) {
    for (const word of blWords) {
      if (text.includes(word)) {
        log(LogLevel.INFO, `Auto-block user ${userId} by blacklist word: "${word}"`);
        return "block";
      }
    }
  }

  return "skip";
}

/**
 * 5. Premium 用户处理 (premium)
 *    allow: Premium 用户自动通过
 *    ban:   Premium 用户自动拦截
 *    only:  仅允许 Premium 用户（非 Premium 自动拦截）
 *    none:  不做特殊处理
 */
async function checkPremium(client: TelegramClient, userId: number, message: Api.Message): Promise<AutoRuleResult> {
  const strategy = cfg.premium();
  if (strategy === "none") return "skip";

  // 获取用户 premium 状态
  const sender = (message as any).sender ?? (message as any)._sender;
  let isPremium = false;
  if (sender) {
    isPremium = !!(sender.premium);
  } else {
    try {
      const result = await client.invoke(
        new Api.users.GetFullUser({ id: peerTarget(userId) })
      ) as any;
      isPremium = !!(result?.users?.[0]?.premium);
    } catch (e) {
      log(LogLevel.WARN, `checkPremium: cannot get premium status for ${userId}`, e);
      return "skip";
    }
  }

  switch (strategy) {
    case "allow":
      if (isPremium) {
        wl.add(userId);
        log(LogLevel.INFO, `Auto-pass Premium user ${userId} (strategy=allow)`);
        return "pass";
      }
      return "skip";

    case "ban":
      if (isPremium) {
        log(LogLevel.INFO, `Auto-block Premium user ${userId} (strategy=ban)`);
        return "block";
      }
      return "skip";

    case "only":
      if (!isPremium) {
        log(LogLevel.INFO, `Auto-block non-Premium user ${userId} (strategy=only)`);
        return "block";
      }
      wl.add(userId);
      log(LogLevel.INFO, `Auto-pass Premium user ${userId} (strategy=only)`);
      return "pass";

    default:
      return "skip";
  }
}

/**
 * 6/7. 无头像 / 无用户名用户策略 (noavatar / nousername)
 *    none:   不做特殊处理（默认）
 *    allow:  该类用户自动通过并加白
 *    verify: 该类用户强制验证（即使验证总开关关闭也发送验证题）
 *    ban:    该类用户回复拒绝说明后等同验证失败，走失败动作处置链
 *            （归档+静音默认执行，举报→拉黑→双方删除按失败动作开关），
 *            与 Premium ban 同级，不再硬编码只举报拉黑留对话。
 * 两项各自独立配置，同时命中时取最严处置：ban > verify > allow。
 * 判定位置紧随 Premium 策略：已凭白名单/已验证/历史对话等放行者不受影响；
 * 查不到用户资料时不误伤，跳过本规则。sender 为 min 实体或 photo 字段
 * 缺失时先多路补查完整资料，查不到按未知处理，不把未知当无头像误判。
 */
type ProfileRuleResult =
  | { action: "pass" | "verify" | "ban"; reasons: string[] }
  | { action: "skip" };

async function checkProfileRules(client: TelegramClient, userId: number, message: Api.Message): Promise<ProfileRuleResult> {
  const avatarStrategy = cfg.noAvatar();
  const usernameStrategy = cfg.noUsername();
  if (avatarStrategy === "none" && usernameStrategy === "none") return { action: "skip" };

  let user = (message as any).sender ?? (message as any)._sender;
  // min 实体 / photo 缺失 = 资料不完整，先补查（fetchUserInfo → GetFullUser），
  // 补到完整实体再判定；仍不完整时对应项按未知跳过，不误判无头像/无用户名。
  if (!user || user.min || user.photo === undefined) {
    const full = await fetchUserInfo(client, userId).catch(() => null)
      ?? await getFullUserEntity(client, userId).catch(() => null);
    if (full && (!user || full.photo !== undefined)) user = full;
  }
  if (!user) {
    log(LogLevel.WARN, `checkProfileRules: cannot get profile for ${userId}, skip`);
    return { action: "skip" };
  }
  const profileKnown = !user.min && user.photo !== undefined;

  const hits: Array<{ kind: string; strategy: ProfileStrategy }> = [];
  if (avatarStrategy !== "none" && profileKnown && !hasProfilePhoto(user)) {
    hits.push({ kind: "无头像", strategy: avatarStrategy });
  }
  if (usernameStrategy !== "none" && profileKnown && !hasUsername(user)) {
    hits.push({ kind: "无用户名", strategy: usernameStrategy });
  }
  if (!hits.length) return { action: "skip" };

  const rank: Record<ProfileStrategy, number> = { none: 0, allow: 1, verify: 2, ban: 3 };
  const chosen = hits.reduce((a, b) => (rank[b.strategy] > rank[a.strategy] ? b : a)).strategy;
  const reasons = hits.filter(h => h.strategy === chosen).map(h => h.kind);
  log(LogLevel.INFO, `Profile rule hit ${userId}: ${hits.map(h => `${h.kind}=${h.strategy}`).join(", ")} -> ${chosen}`);
  if (chosen === "allow") {
    wl.add(userId);
    return { action: "pass", reasons };
  }
  if (chosen === "verify") return { action: "verify", reasons };
  return { action: "ban", reasons };
}

/**
 * 执行所有自动过白规则（按优先级顺序）
 * 返回 { log } 表示已处理（通过或拦截），messageListener 记录私聊日志后返回；
 * 返回 { forceCaptcha } 表示强制发送验证（无头像/无用户名 verify 策略）；
 * 返回 null 表示继续走正常流程（按验证总开关决定是否发验证）。
 */
type AutoRulesOutcome = { log: string } | { forceCaptcha: string } | null;

async function runAutoRules(client: TelegramClient, userId: number, message: Api.Message): Promise<AutoRulesOutcome> {
  // 规则 1: initiative 已在 message.out 分支中处理

  // 规则 1.5: 有历史对话加白（我方发过消息）
  if (await checkHistoryWhitelist(client, userId, message.id) === "pass") return { log: "历史对话自动加白放行" };

  // 规则 2: 聊天记录过白
  const historyResult = await checkChatHistory(client, userId, message.id);
  if (historyResult === "pass") return { log: "聊天记录达阈值自动放行" };
  if (historyResult === "block") {
    await executeBlockActions(client, userId);
    return { log: "自动拦截处置" };
  }

  // 规则 2.5: 无共同群直接拒绝（回复说明后等同验证失败：走失败动作处置链
  // 静音+归档默认执行，屏蔽/举报/双方删除/静音/归档按失败动作开关，
  // 固定顺序举报→拉黑→删对话；不再硬编码举报拉黑，不走验证）
  if (cfg.noGroupReject()) {
    try {
      const result = await client.invoke(
        new Api.users.GetFullUser({ id: peerTarget(userId) })
      ) as any;
      const common = result?.fullUser?.commonChatsCount ?? 0;
      if (common <= 0) {
        log(LogLevel.INFO, `Reject no-common-group user ${userId}`);
        try {
          await client.sendMessage(peerTarget(userId), {
            message: "您与当前用户不存在共同群，该用户拒绝私聊。请您通过其他方式联系。",
          });
        } catch (e) { log(LogLevel.WARN, `no-group reply failed ${userId}`, e); }
        const name = await getDisplayName(client, userId).catch(() => String(userId));
        await runFailActions(client, userId);
        rec.addFailed(userId, name, "auto_block", usernameCache.get(userId));
        return { log: "无共同群拒绝，按验证失败动作处置" };
      }
    } catch (e) {
      // 查不到共同群数时不误伤，放行到后续规则/验证
      log(LogLevel.WARN, `no-group check failed for ${userId}, skip reject`, e);
    }
  }

  // 规则 3: 共同群过白
  const groupsResult = await checkGroupsInCommon(client, userId);
  if (groupsResult === "pass") return { log: "共同群达阈值自动放行" };
  if (groupsResult === "block") {
    await executeBlockActions(client, userId);
    return { log: "自动拦截处置" };
  }

  // 规则 4: 关键词过白 / 黑名单拦截
  const wordResult = await checkWordFilter(client, userId, message);
  if (wordResult === "pass") return { log: "白名单关键词自动放行" };
  if (wordResult === "block") {
    await executeBlockActions(client, userId);
    return { log: "黑名单关键词拦截处置" };
  }

  // 规则 5: Premium 用户策略
  const premiumResult = await checkPremium(client, userId, message);
  if (premiumResult === "pass") return { log: "Premium 策略自动放行" };
  if (premiumResult === "block") {
    await executeBlockActions(client, userId);
    return { log: "Premium 策略拦截处置" };
  }

  // 规则 6/7: 无头像 / 无用户名用户策略（紧随 Premium 策略）
  const profileResult = await checkProfileRules(client, userId, message);
  if (profileResult.action === "pass") {
    return { log: `${profileResult.reasons.join("、")}策略自动放行` };
  }
  if (profileResult.action === "verify") {
    return { forceCaptcha: `${profileResult.reasons.join("、")}策略强制验证` };
  }
  if (profileResult.action === "ban") {
    const kinds = profileResult.reasons.join("、");
    try {
      await client.sendMessage(peerTarget(userId), {
        message: `该用户不接受${kinds}用户私聊。`,
      });
    } catch (e) { log(LogLevel.WARN, `profile reject reply failed ${userId}`, e); }
    // 与 Premium ban 同级：等同验证失败，走失败动作处置链
    // （归档+静音默认，举报→拉黑→双方删除按失败动作开关与固定顺序），
    // executeBlockActions 内含失败记录落盘。
    await executeBlockActions(client, userId);
    return { log: `${kinds}拒绝拉黑，按验证失败动作处置（含双方删除）` };
  }

  return null; // 所有规则都未触发，继续正常验证流程
}

/**
 * 执行自动拦截操作（黑名单/Premium ban 等触发时）
 * 复用 captcha 失败的操作逻辑
 */
async function executeBlockActions(client: TelegramClient, userId: number) {
  try {
    await runFailActions(client, userId);
    const name = await getDisplayName(client, userId).catch(() => String(userId));
    rec.addFailed(userId, name, "auto_block", usernameCache.get(userId));
    log(LogLevel.INFO, `Auto-block actions executed for user ${userId}`);
  } catch (e) {
    log(LogLevel.ERROR, `executeBlockActions failed for ${userId}`, e);
  }
}

// ─── 禅模式 ───────────────────────────────────────────────────────────────────
// 优先级最高，覆盖白名单/已验证/自动过白/验证/无共同群等全部规则：
// 所有私聊直接静音归档，并回复提示在共同群中联系。
const ZEN_REPLY = "该用户已静音归档您的消息，请在共同群中联系";
const zenWarnReply = (count: number, blockAfter: number) =>
  `警告：您已连续发送 ${count} 条消息，该用户已静音归档您的消息，请在共同群中联系。继续发送超过 ${blockAfter} 条将被举报骚扰并拉黑。`;
const zenBlockReply = (blockAfter: number) =>
  `您发送的消息已超过 ${blockAfter} 条，已举报骚扰并拉黑。`;

// 计数持久化在 dataDb（zen_counts）：按用户累计禅模式自动回复条数。
// 重置口径：超过 zen_reset_hours 小时无新消息自动重置（默认 24，0=不重置）；
// 关闭禅模式或手动清零（命令/面板）立即清零。重启不丢计数。
function zenCountList(): ZenCountRecord[] {
  return cfg.zenCounts().filter(r =>
    r && typeof r === "object" && Number.isFinite(Number(r.id)) && Number(r.id) > 0 &&
    Number.isFinite(Number(r.count)));
}

function bumpZenCount(userId: number): ZenCountRecord {
  const now = Date.now();
  const list = zenCountList();
  let rec = list.find(r => Number(r.id) === userId);
  const resetHours = cfg.zenResetHours();
  if (rec && resetHours > 0) {
    const last = Date.parse(rec.lastTime);
    if (Number.isFinite(last) && now - last > resetHours * 3600_000) {
      rec.count = 0;
      rec.punished = false;
    }
  }
  if (!rec) {
    rec = { id: userId, count: 0, lastTime: new Date(now).toISOString() };
    list.push(rec);
  }
  rec.count = Math.max(0, Math.floor(Number(rec.count) || 0)) + 1;
  rec.lastTime = new Date(now).toISOString();
  // 上限 5000 人，超限按最近活跃保留
  const kept = list.length > 5000
    ? [...list].sort((a, b) => Date.parse(b.lastTime) - Date.parse(a.lastTime)).slice(0, 5000)
    : list;
  set(D.ZEN_COUNTS, kept);
  return rec;
}

function markZenPunished(userId: number) {
  const list = zenCountList();
  const rec = list.find(r => Number(r.id) === userId);
  if (rec && !rec.punished) {
    rec.punished = true;
    set(D.ZEN_COUNTS, list);
  }
}

function clearZenCounts() {
  set(D.ZEN_COUNTS, []);
}

/** 切换拦截强度；离开全部拒绝档时清零计数（原关禅模式语义）。 */
function setPolicy(policy: InterceptPolicy) {
  const prev = cfg.policy();
  set(K.POLICY, policy);
  if (prev === "reject_all" && policy !== "reject_all") clearZenCounts();
}

async function handleZenMode(client: TelegramClient, userId: number) {
  removeCaptchaState(userId);
  if (!cfg.zenEscalation()) {
    try {
      await client.sendMessage(peerTarget(userId), { message: ZEN_REPLY });
    } catch (e) { log(LogLevel.WARN, `zen reply failed ${userId}`, e); }
    await muteChat(client, userId);
    await archiveChat(client, userId);
    log(LogLevel.INFO, `Zen mode: muted+archived private chat ${userId}`);
    return;
  }
  const warnAfter = cfg.zenWarnAfter();
  const blockAfter = cfg.zenBlockAfter();
  const { count } = bumpZenCount(userId);
  if (count > blockAfter) {
    // 超过拉黑阈值：先提示（拉黑后可能发不出），再按固定顺序举报→拉黑
    try {
      await client.sendMessage(peerTarget(userId), { message: zenBlockReply(blockAfter) });
    } catch (e) { log(LogLevel.WARN, `zen block reply failed ${userId}`, e); }
    await reportSpam(client, userId);
    await blockUser(client, userId);
    markZenPunished(userId);
    await muteChat(client, userId);
    await archiveChat(client, userId);
    log(LogLevel.INFO, `Zen mode: count ${count} > ${blockAfter}, reported spam and blocked ${userId}`);
    return;
  }
  const message = count > warnAfter ? zenWarnReply(count, blockAfter) : ZEN_REPLY;
  try {
    await client.sendMessage(peerTarget(userId), { message });
  } catch (e) { log(LogLevel.WARN, `zen reply failed ${userId}`, e); }
  await muteChat(client, userId);
  await archiveChat(client, userId);
  log(LogLevel.INFO, `Zen mode: muted+archived private chat ${userId} (count ${count}/${blockAfter})`);
}

// 按用户串行队列：连发消息逐条计数回复，不再因 in-flight 丢弃导致漏计。
// 单用户待处理上限 50，超出只计数不回复，防止刷屏把队列撑爆。
const zenQueues = new Map<number, Promise<void>>();
const zenPending = new Map<number, number>();

function enqueueZenMode(client: TelegramClient, userId: number): Promise<void> {
  const pending = zenPending.get(userId) ?? 0;
  if (pending >= 50) {
    if (cfg.zenEscalation()) bumpZenCount(userId);
    return Promise.resolve();
  }
  zenPending.set(userId, pending + 1);
  const prev = zenQueues.get(userId) ?? Promise.resolve();
  const next = prev.catch(() => {}).then(async () => {
    try {
      await handleZenMode(client, userId);
    } catch (e) {
      log(LogLevel.ERROR, `zen mode failed ${userId}`, e);
    } finally {
      const left = (zenPending.get(userId) ?? 1) - 1;
      if (left <= 0) zenPending.delete(userId);
      else zenPending.set(userId, left);
    }
  });
  zenQueues.set(userId, next);
  void next.finally(() => {
    if (zenQueues.get(userId) === next) zenQueues.delete(userId);
  });
  return next;
}


// ─── 防爆破（独立开关，不依附禅模式） ─────────────────────────────────────────
// 30 秒窗口内私聊的不同用户数达到触发起点（可自定义，最低 100）即触发：
// 窗口内全部用户与触发期间新到的私聊用户逐一串行处置——
// 移入归档 → 举报骚扰 → 拉黑 → 为双方删除（删对话框+聊天记录）。
// 遇 FLOOD_WAIT 按限制间隔慢慢等、原地重试该步，队列不丢；
// 队列持久化在 dataDb，进程重启后下一条私聊到达时自动恢复处理。
// 触发期间不再逐条自动回复，避免回复本身触发限流。
const ZEN_BURST_WINDOW_MS = 30_000;
const zenBurstWindow = new Map<number, number>(); // userId -> 最近私聊时间
// 处置队列只走工作台 long 道（面板可见/可取消/持久化/全局 FLOOD_WAIT 闸门），
// 不再自带内部队列；zen_burst_queue 旧持久化仅作一次性迁移来源，迁移后清空。
const zenBurstPending = new Set<number>();
let zenBurstActive = false;
let zenBurstProcessed = 0;
let zenBurstTotal = 0;
let zenBurstSession = "";
let zenBurstReconcileAt = 0;

const sleepMs = (ms: number) => new Promise(r => setTimeout(r, ms));

function stopZenBurst(reason: string) {
  if (zenBurstActive || zenBurstPending.size) {
    log(LogLevel.INFO, `Anti-burst stopped (${reason}), cancelling workbench tasks ${zenBurstPending.size}`);
  }
  zenBurstActive = false;
  zenBurstPending.clear();
  zenBurstWindow.clear();
  set(D.ZEN_BURST_QUEUE, []);
  void (async () => {
    try {
      const tasks = await listWorkbenchTasks(10000);
      for (const t of tasks) {
        if (t.kind === "pmcaptcha-antiburst" && ["queued", "paused"].includes(t.status)) {
          await workbenchAction("cancel", t.id).catch(() => undefined);
        }
      }
    } catch (e) { log(LogLevel.WARN, "stopZenBurst cancel workbench failed", e); }
  })();
}

function floodWaitSecondsRaw(e: any): number {
  const sec = Number(e?.seconds);
  if (Number.isFinite(sec) && sec > 0) return Math.ceil(sec);
  const m = String(e?.errorMessage ?? e?.message ?? e).match(/FLOOD_WAIT_(\d+)/);
  return m ? parseInt(m[1]) : 0;
}

// 防爆破单步执行：FLOOD_WAIT 按限制间隔等满后原地重试（不设上限、不丢队列）；
// 其他错误重试 3 次后记录并跳过该步，避免单个坏 peer 卡死整个千人队列。
async function burstStep(label: string, fn: () => Promise<any>): Promise<boolean> {
  let fails = 0;
  for (;;) {
    try {
      const r = await fn();
      if (r === false) throw new Error(`${label} returned false`);
      return true;
    } catch (e) {
      const wait = floodWaitSecondsRaw(e);
      if (wait > 0) {
        log(LogLevel.WARN, `${label}: FLOOD_WAIT ${wait}s, waiting in queue`);
        await noteFloodWait(wait, label).catch(() => undefined);
        await sleepMs((wait + 1) * 1000);
        continue;
      }
      fails++;
      log(LogLevel.WARN, `${label} attempt ${fails}/3 failed`, e);
      if (fails >= 3) {
        log(LogLevel.ERROR, `${label} failed after retries, skip step`, e);
        return false;
      }
      await sleepMs(fails * 2000);
    }
  }
}

async function processZenBurstUser(client: TelegramClient, userId: number) {
  removeCaptchaState(userId);
  // 1) 移入归档
  await burstStep(`burst archive ${userId}`, async () => {
    const peer = await resolveInputPeer(client, userId);
    return client.invoke(new Api.folders.EditPeerFolders({
      folderPeers: [new Api.InputFolderPeer({ peer, folderId: 1 })]
    }));
  });
  // 2) 举报骚扰（已举报过的跳过；主接口失败回退对话内举报）
  await burstStep(`burst report ${userId}`, async () => {
    if (cfg.reported().includes(userId)) return true;
    const peer = await resolveInputPeer(client, userId);
    try {
      await client.invoke(new Api.account.ReportPeer({
        peer, reason: new Api.InputReportReasonSpam(), message: REPORT_MESSAGE
      }));
    } catch (e) {
      if (floodWaitSecondsRaw(e) > 0) throw e;
      await client.invoke(new Api.messages.ReportSpam({ peer }));
    }
    const list = cfg.reported();
    if (!list.includes(userId)) { list.push(userId); set(D.REPORTED, list.slice(-5000)); }
    return true;
  });
  // 3) 拉黑
  await burstStep(`burst block ${userId}`, async () => {
    const peer = await resolveInputPeer(client, userId);
    return client.invoke(new Api.contacts.Block({ id: peer }));
  });
  // 4) 为双方删除：revoke 双方撤回 + justClear=false 删对话框，offset 循环删完
  await burstStep(`burst delete ${userId}`, async () => {
    const peer = await resolveInputPeer(client, userId);
    let rounds = 0;
    for (;;) {
      const res: any = await client.invoke(new Api.messages.DeleteHistory({
        peer, justClear: false, revoke: true, maxId: 0,
      }));
      rounds++;
      const offset = Number(res?.offset ?? 0);
      if (!Number.isFinite(offset) || offset <= 0) break;
      if (rounds >= 100) {
        log(LogLevel.WARN, `burst delete ${userId}: offset still ${offset} after ${rounds} rounds, stop`);
        break;
      }
    }
    return true;
  });
  log(LogLevel.INFO, `Anti-burst: archived+reported+blocked+deleted ${userId}`);
}

function finishZenBurstIfDrained(client?: TelegramClient) {
  if (!zenBurstActive || zenBurstPending.size) return;
  const done = zenBurstProcessed;
  const total = zenBurstTotal;
  zenBurstActive = false;
  zenBurstWindow.clear();
  log(LogLevel.INFO, `Anti-burst finished: ${done}/${total} users processed`);
  if (client) void notifySelf(client, `防爆破处理完成：共处置 ${done} 名用户（归档→举报→拉黑→双方删除）`);
}

/** 面板取消/暂停后 pending 可能残留：按工作台实际任务对账，防 active 卡死。 */
function reconcileZenBurst() {
  if (!zenBurstActive || Date.now() - zenBurstReconcileAt < 5000) return;
  zenBurstReconcileAt = Date.now();
  void (async () => {
    try {
      const tasks = await listWorkbenchTasks(10000);
      const live = tasks.filter(t => t.kind === "pmcaptcha-antiburst" &&
        ["queued", "running", "paused"].includes(t.status));
      if (!live.length) {
        zenBurstPending.clear();
        finishZenBurstIfDrained();
      }
    } catch {}
  })();
}

function enqueueZenBurst(userId: number) {
  if (zenBurstPending.has(userId)) return;
  if (zenBurstPending.size >= 20000) {
    log(LogLevel.WARN, `Anti-burst queue full (20000), skip ${userId}`);
    return;
  }
  zenBurstPending.add(userId);
  zenBurstTotal++;
  void enqueueWorkbench({
    lane: "long",
    kind: "pmcaptcha-antiburst",
    label: `防爆破处置 ${userId}`,
    payload: { userId, session: zenBurstSession },
    idempotencyKey: `pmcaptcha-antiburst:${zenBurstSession}:${userId}`,
    maxAttempts: 3,
  }).catch(e => {
    log(LogLevel.ERROR, `Anti-burst enqueue workbench failed ${userId}`, e);
    zenBurstPending.delete(userId);
    finishZenBurstIfDrained();
  });
}

// 工作台 long 道 handler：逐人串行处置，面板可见可取消，重启由工作台恢复重跑。
registerWorkbenchHandler("pmcaptcha-antiburst", async (task) => {
  const userId = Number((task.payload as any)?.userId);
  if (!userId) return "无效用户";
  if (!cfg.zenAntiburst()) {
    zenBurstPending.delete(userId);
    finishZenBurstIfDrained();
    return "防爆破已关闭，跳过";
  }
  zenBurstActive = true;
  zenBurstPending.add(userId);
  const client = await getGlobalClient();
  try {
    await processZenBurstUser(client, userId);
    zenBurstProcessed++;
    return `已处置 ${userId}`;
  } finally {
    zenBurstPending.delete(userId);
    await sleepMs(200); // 串行节流，降低触发限流的概率
    finishZenBurstIfDrained(client);
  }
});

function startZenBurstSession(client: TelegramClient, ids: number[], reason: string) {
  zenBurstActive = true;
  zenBurstProcessed = 0;
  zenBurstTotal = 0;
  zenBurstSession = `${Date.now()}`;
  log(LogLevel.WARN, `Anti-burst ${reason}: ${ids.length} users, enqueue to workbench long lane`);
  void notifySelf(client, `防爆破触发：开始逐一归档→举报→拉黑→双方删除（工作台队列限速，面板可查看/取消），遇限制间隔排队等待`);
  for (const id of ids) enqueueZenBurst(id);
}

// 私聊到达时先过防爆破判定（独立开关；超阈值期间临时升为全部拒绝接管，含白名单，
// 不永久改拦截强度档位）。返回 true 表示已接管；false 走正常流程。
function noteZenBurstArrival(client: TelegramClient, userId: number): boolean {
  if (!cfg.zenAntiburst()) return false;
  if (!zenBurstActive) {
    const saved = cfg.zenBurstQueue();
    if (saved.length) {
      // 旧内部持久化队列一次性迁移进工作台，迁移后清空旧键
      set(D.ZEN_BURST_QUEUE, []);
      startZenBurstSession(client, [...saved, userId], "resumed legacy queue");
      return true;
    }
  }
  if (zenBurstActive) {
    reconcileZenBurst();
    enqueueZenBurst(userId);
    return true;
  }
  const now = Date.now();
  zenBurstWindow.set(userId, now);
  const threshold = cfg.zenAntiburstAt();
  if (zenBurstWindow.size >= threshold) {
    for (const [id, ts] of zenBurstWindow) {
      if (now - ts > ZEN_BURST_WINDOW_MS) zenBurstWindow.delete(id);
    }
    if (zenBurstWindow.size >= threshold) {
      const ids = [...zenBurstWindow.keys()];
      zenBurstWindow.clear();
      startZenBurstSession(client, ids, `triggered ${ids.length} users in 30s (threshold ${threshold})`);
      return true;
    }
  }
  return false;
}

// ─── 名单头像多路获取 ─────────────────────────────────────────────────────────
// 黑白名单/私聊日志成员头像尽量拿全，实体与图片各走多条路径，任一成功即停：
// 实体：批量 GetUsers → 已知实体缓存（sender 等）→ 对话列表（主+归档）→
//       拉黑列表 GetBlocked → 联系人 GetContacts → ResolveUsername →
//       users.GetFullUser → getEntity/GetUsers → 按昵称 contacts.Search。
// 图片：upload.GetFile 直下小图（InputPeerPhotoFileLocation，quote/eatgif
//       同款，绕开 downloadProfilePhoto 的 MediaScheduler 重试链）→ 直下大图
//       → photos.GetUserPhotos 取首张尺寸直下 → downloadProfilePhoto 兜底。
// 成功/确认无头像缓存 1 小时；获取失败负缓存 10 分钟，刷新可重试，
// 不再一失败就空一小时。并发上限 3（downloadAvatarLimited），FLOOD 即冷却。
const wlAvatarCache = new Map<number, {
  url: string; ts: number; ttl: number; state: "ok" | "no-photo" | "failed";
}>();
let avatarBulkCollectAt = 0;

function avatarCacheFresh(userId: number): boolean {
  const hit = wlAvatarCache.get(userId);
  return !!hit && Date.now() - hit.ts < hit.ttl;
}

/** 当前是否已有可显示头像（成功缓存新鲜）；强制检测只查其余成员 */
function avatarHasFreshAvatar(userId: number): boolean {
  const hit = wlAvatarCache.get(userId);
  return !!hit && !!hit.url && Date.now() - hit.ts < hit.ttl;
}

function inputPeerOf(userId: number, entity?: any): Api.TypeInputPeer | null {
  const cached = inputPeerCache.get(userId);
  if (cached) return cached;
  const hash = entity?.accessHash ?? userInfoCache.get(userId)?.accessHash;
  if (hash !== undefined && hash !== null && String(hash) !== "0") {
    try {
      const peer = new Api.InputPeerUser({ userId: bigInt(userId), accessHash: bigInt(String(hash)) });
      boundedSet(inputPeerCache, userId, peer);
      return peer;
    } catch {}
  }
  return null;
}

function inputUserOf(userId: number, entity?: any): Api.InputUser {
  const peer: any = inputPeerOf(userId, entity);
  return new Api.InputUser({
    userId: bigInt(userId),
    accessHash: peer?.accessHash ?? bigInt.zero,
  });
}

async function getFullUserEntity(client: TelegramClient, userId: number): Promise<any | null> {
  const peer = inputPeerOf(userId) ?? peerTarget(userId);
  const res: any = await withTimeout(
    client.invoke(new Api.users.GetFullUser({ id: peer as any })) as Promise<any>, 4000, null);
  const user = res?.users?.find((u: any) => Number(u?.id) === userId && !(u instanceof Api.UserEmpty));
  if (user) cacheUserFromSender(user);
  return user ?? null;
}

/** 批量实体来源：对话（主+归档）→ 拉黑列表 → 联系人；10 分钟内只跑一轮 */
async function collectAvatarEntities(
  client: TelegramClient, ids: number[], batchUsers: Map<number, any>,
): Promise<void> {
  const missingOf = () => ids.filter(id =>
    !hasProfilePhoto(batchUsers.get(id)) && !hasProfilePhoto(knownUserEntities.get(id)));
  if (!missingOf().length) return;
  if (Date.now() - avatarBulkCollectAt < 10 * 60_000) return;
  if (Date.now() < userResolveCooldownUntil) return;
  avatarBulkCollectAt = Date.now();
  const want = new Set(ids);
  const take = (users: any[] | undefined) => {
    for (const u of users || []) {
      const uid = Number(u?.id);
      if (u && want.has(uid) && !(u instanceof Api.UserEmpty)) cacheUserFromSender(u);
    }
  };
  const noteFlood = (label: string, e: any): boolean => {
    const wait = floodWaitSeconds(e);
    if (wait > 0) {
      userResolveCooldownUntil = Date.now() + wait * 1000;
      log(LogLevel.WARN, `${label} FLOOD_WAIT ${wait}s, cooldown`);
      return true;
    }
    log(LogLevel.WARN, `${label} failed`, e);
    return false;
  };
  try {
    const [main, archived]: any[] = await Promise.all([
      withTimeout(client.getDialogs({ limit: 1000 } as any) as Promise<any>, 15000, null),
      withTimeout(client.getDialogs({ folder: 1, limit: 1000 } as any) as Promise<any>, 15000, null),
    ]);
    take([...(main || []), ...(archived || [])].map((d: any) => d?.entity));
  } catch (e) { if (noteFlood("collectAvatarEntities getDialogs", e)) return; }
  if (missingOf().length && Date.now() >= userResolveCooldownUntil) {
    try {
      let offset = 0;
      for (let page = 0; page < 20; page++) {
        const res: any = await withTimeout(
          client.invoke(new Api.contacts.GetBlocked({ offset, limit: 100 })) as Promise<any>, 8000, null);
        const users = res?.users || [];
        if (!users.length) break;
        take(users);
        offset += users.length;
        if (users.length < 100 || !missingOf().length) break;
      }
    } catch (e) { if (noteFlood("collectAvatarEntities GetBlocked", e)) return; }
  }
  if (missingOf().length && Date.now() >= userResolveCooldownUntil) {
    try {
      const res: any = await withTimeout(
        client.invoke(new Api.contacts.GetContacts({ hash: bigInt.zero })) as Promise<any>, 8000, null);
      take(res?.users);
    } catch (e) { noteFlood("collectAvatarEntities GetContacts", e); }
  }
}

/** 单人实体兜底解析：已知实体 → ResolveUsername → GetFullUser → fetchUserInfo → 昵称搜索 */
async function resolveAvatarEntity(client: TelegramClient, userId: number, initial?: any): Promise<any | null> {
  const candidates = [initial, knownUserEntities.get(userId)].filter(Boolean);
  const withPhoto = candidates.find(u => hasProfilePhoto(u));
  if (withPhoto) return withPhoto;
  if (Date.now() < userResolveCooldownUntil) return candidates[0] ?? null;
  const tryStep = async (label: string, fn: () => Promise<any>): Promise<any | null> => {
    try {
      const user = await withTimeout(fn(), 4000, null);
      if (user && !(user instanceof Api.UserEmpty) && Number(user.id) === userId) {
        cacheUserFromSender(user);
        return user;
      }
    } catch (e) {
      const wait = floodWaitSeconds(e);
      if (wait > 0) {
        userResolveCooldownUntil = Date.now() + wait * 1000;
        log(LogLevel.WARN, `resolveAvatarEntity ${label} FLOOD_WAIT ${wait}s, cooldown`);
      }
    }
    return null;
  };
  const username = usernameCache.get(userId) || userInfoCache.get(userId)?.username;
  if (username) {
    const user = await tryStep("ResolveUsername", async () => {
      const res: any = await client.invoke(new Api.contacts.ResolveUsername({ username }));
      return res?.users?.find((u: any) => Number(u?.id) === userId);
    });
    if (user && hasProfilePhoto(user)) return user;
    if (user) candidates.push(user);
  }
  if (Date.now() >= userResolveCooldownUntil) {
    const user = await tryStep("GetFullUser", () => getFullUserEntity(client, userId));
    if (user && hasProfilePhoto(user)) return user;
    if (user) candidates.push(user);
  }
  if (Date.now() >= userResolveCooldownUntil) {
    const user = await tryStep("fetchUserInfo", () => fetchUserInfo(client, userId));
    if (user && hasProfilePhoto(user)) return user;
    if (user) candidates.push(user);
  }
  const name = nameCache.get(userId) || userInfoCache.get(userId)?.name;
  if (name && name !== "Unknown" && name !== String(userId) && Date.now() >= userResolveCooldownUntil) {
    const user = await tryStep("contacts.Search", async () => {
      const res: any = await client.invoke(
        new Api.contacts.Search({ q: name.slice(0, 64), limit: 20 }));
      return res?.users?.find((u: any) => Number(u?.id) === userId);
    });
    if (user && hasProfilePhoto(user)) return user;
    if (user) candidates.push(user);
  }
  return candidates.find(u => u.photo !== undefined) ?? candidates[0] ?? null;
}

/** 直下头像文件：upload.GetFile + InputPeerPhotoFileLocation（小图→大图） */
async function downloadAvatarDirect(client: TelegramClient, userId: number, entity: any): Promise<Buffer | null> {
  const photo = entity?.photo;
  if (!photo || !hasProfilePhoto(entity) || photo.photoId === undefined) return null;
  const peer = inputPeerOf(userId, entity);
  if (!peer) return null;
  for (const big of [false, true]) {
    try {
      const res: any = await withTimeout(client.invoke(new Api.upload.GetFile({
        location: new Api.InputPeerPhotoFileLocation({ peer, photoId: photo.photoId, big }),
        offset: bigInt.zero, limit: 512 * 1024, precise: true,
      }), photo.dcId) as Promise<any>, 4000, null);
      const buf = res?.bytes;
      if (Buffer.isBuffer(buf) && buf.length > 0) return buf;
    } catch (e) {
      const wait = floodWaitSeconds(e);
      if (wait > 0) userResolveCooldownUntil = Date.now() + wait * 1000;
    }
  }
  return null;
}

/** photos.GetUserPhotos 取当前头像首张最小尺寸直下（profile 照片列表路径） */
async function downloadAvatarViaUserPhotos(
  client: TelegramClient, userId: number, entity: any,
): Promise<{ buf: Buffer | null; confirmedEmpty: boolean }> {
  try {
    const res: any = await withTimeout(client.invoke(new Api.photos.GetUserPhotos({
      userId: inputUserOf(userId, entity), offset: 0, maxId: bigInt.zero, limit: 1,
    })) as Promise<any>, 4000, null);
    const photo = (res?.photos || []).find((ph: any) => ph && ph.className !== "PhotoEmpty");
    if (!photo) return { buf: null, confirmedEmpty: !!res };
    const sizes = (photo.sizes || []).filter((sz: any) => sz && (sz.type || sz.bytes));
    sizes.sort((a: any, b: any) => (Number(a.size) || 1e9) - (Number(b.size) || 1e9));
    for (const size of sizes) {
      if (Buffer.isBuffer(size.bytes) && size.bytes.length > 0) {
        return { buf: size.bytes, confirmedEmpty: false };
      }
      if (!size.type) continue;
      try {
        const file: any = await withTimeout(client.invoke(new Api.upload.GetFile({
          location: new Api.InputPhotoFileLocation({
            id: photo.id, accessHash: photo.accessHash,
            fileReference: photo.fileReference, thumbSize: size.type,
          }),
          offset: bigInt.zero, limit: 512 * 1024, precise: true,
        }), photo.dcId) as Promise<any>, 4000, null);
        if (Buffer.isBuffer(file?.bytes) && file.bytes.length > 0) {
          return { buf: file.bytes, confirmedEmpty: false };
        }
      } catch {}
    }
  } catch (e) {
    const wait = floodWaitSeconds(e);
    if (wait > 0) userResolveCooldownUntil = Date.now() + wait * 1000;
  }
  return { buf: null, confirmedEmpty: false };
}

/**
 * 多路获取名单成员头像并缓存 data URL。
 * 返回状态：ok:<路径> / no-photo（确认无头像）/ failed / cooldown。
 */
async function wlAvatarDataUrl(
  client: TelegramClient, userId: number, user: any, force = false,
): Promise<string> {
  if (avatarCacheFresh(userId)) {
    const hit = wlAvatarCache.get(userId)!;
    if (hit.url) return "ok:cache";
    // 普通刷新尊重负缓存/确认无头像缓存；面板点刷新强制检测时绕过重试
    if (!force) return hit.state === "failed" ? "failed" : "no-photo";
  }
  // 强制检测遇 FLOOD 冷却立即停，不再发请求，统计里如实回报
  if (force && Date.now() < userResolveCooldownUntil) return "cooldown";
  const entity = await resolveAvatarEntity(client, userId, user);
  let buf: Buffer | null = null;
  let via = "";
  let confirmedNoPhoto = !!entity && entity.photo !== undefined && !hasProfilePhoto(entity);
  if (entity && hasProfilePhoto(entity)) {
    buf = await downloadAvatarDirect(client, userId, entity);
    if (buf) via = "direct";
  }
  if (!buf && Date.now() >= userResolveCooldownUntil) {
    const r = await downloadAvatarViaUserPhotos(client, userId, entity);
    if (r.buf) { buf = r.buf; via = "user-photos"; }
    else if (r.confirmedEmpty) confirmedNoPhoto = true;
  }
  if (!buf && entity && hasProfilePhoto(entity)) {
    try {
      const b: any = await withTimeout(
        client.downloadProfilePhoto(entity, { isBig: false } as any) as Promise<any>, 6000, null);
      if (Buffer.isBuffer(b) && b.length > 0) { buf = b; via = "downloadProfilePhoto"; }
    } catch {}
  }
  if (buf && buf.length <= 512 * 1024) {
    const url = `data:image/jpeg;base64,${buf.toString("base64")}`;
    boundedSet(wlAvatarCache, userId, { url, ts: Date.now(), ttl: 3600_000, state: "ok" }, 500);
    log(LogLevel.INFO, `Avatar fetched ${userId} via ${via} (${buf.length} bytes)`);
    return `ok:${via}`;
  }
  if (confirmedNoPhoto) {
    boundedSet(wlAvatarCache, userId, { url: "", ts: Date.now(), ttl: 3600_000, state: "no-photo" }, 500);
    return "no-photo";
  }
  // 获取失败（实体查不到/下载失败/限流）：负缓存 10 分钟后可重试
  boundedSet(wlAvatarCache, userId, { url: "", ts: Date.now(), ttl: 10 * 60_000, state: "failed" }, 500);
  log(LogLevel.WARN, `Avatar fetch failed ${userId} (entity=${entity ? "found" : "none"}, photo=${entity ? hasProfilePhoto(entity) : "unknown"})`);
  return Date.now() < userResolveCooldownUntil ? "cooldown" : "failed";
}

// ─── 消息监听 ─────────────────────────────────────────────────────────────────

async function messageListener(message: Api.Message) {
  // 出站私聊同步登记「我主动找过对方」，不等 db/资料查询：bot 回复可能
  // 紧随其后入站，登记必须抢在入站判定前，否则主动启动的 bot 会被误杀。
  // 本插件自己发的拒绝/验证消息不算主动启动（同会话消息通常不回推，
  // 这里再按文案兜底排除）。
  if (message.out && message.isPrivate) {
    const peerUserId = Number((message.peerId as any)?.userId ?? 0);
    const outText = (message.text || "").trim();
    if (peerUserId > 0 && outText !== "该用户不接受机器人私聊。") {
      boundedSet(initiatedPeers, peerUserId, Date.now(), 5000);
    }
  }
  if (!getActiveLifecycle()) return;
  if (!(await waitDb())) return;
  try {
    const client = message.client as TelegramClient;
    if (!message.isPrivate) return;
    if (!cfg.pluginOn())    return;

    // ── 新增：跳过 Telegram 官方服务号 ─────────────────
    const TELEGRAM_OFFICIAL_IDS = [777000];   // 官方账号 ID 列表（可扩展）
    const senderId = Number(message.senderId);
    if (TELEGRAM_OFFICIAL_IDS.includes(senderId)) {
      log(LogLevel.INFO, `Skipping Telegram official service ID ${senderId}`);
      return;
    }
    // ─────────────────────────────────────────────────

    if (message.out) {
      // 主动启动的 bot 登记与误杀自愈不依附禅模式/主动过白开关
      {
        const peerUserId = Number((message.peerId as any)?.userId ?? 0);
        if (peerUserId > 0 && knownBot(peerUserId)) {
          markInitiatedBot(peerUserId);
          await healInitiatedBot(client, peerUserId);
          return;
        }
      }
      if (cfg.zen()) return; // 禅模式覆盖主动对话过白
      if (!cfg.initiative()) return;
      const selfId   = await getSelfId(client);
      const peerId   = (message.peerId as any)?.userId;
      const targetId = peerId ? Number(peerId) : 0;
      if (targetId > 0 && targetId !== selfId) {
        // 同样跳过官方账号的自动标记
        if (TELEGRAM_OFFICIAL_IDS.includes(targetId)) {
          log(LogLevel.INFO, `Not auto-verifying official service ID ${targetId}`);
          return;
        }
        if (states.has(targetId)) {
          log(LogLevel.INFO, `Skip auto-verify ${targetId}: captcha pending`);
          return;
        }
        if (knownBot(targetId)) {
          // 验证只针对人类账号：主动聊过的 bot 不加白，登记主动名单防误杀
          purgeBotRecords();
          markInitiatedBot(targetId);
          await healInitiatedBot(client, targetId);
          log(LogLevel.INFO, `Skip auto-whitelist bot ${targetId} (we initiated chat)`);
          return;
        }
        const alreadyVerified = cfg.verified().some(r => r.id === targetId);
        if (!alreadyVerified && !wl.has(targetId)) {
          // 先确认对方是人类账号再加白；查不到资料不加白，对方回复时走历史对话规则
          const peer = await fetchUserInfo(client, targetId);
          if (peer?.bot) {
            purgeBotRecords();
            markInitiatedBot(targetId);
            await healInitiatedBot(client, targetId);
            log(LogLevel.INFO, `Skip auto-whitelist bot ${targetId} (we initiated chat)`);
          } else if (peer) {
            wl.add(targetId);
            log(LogLevel.INFO, `Auto-whitelist ${targetId} (we initiated chat)`);
          } else {
            log(LogLevel.INFO, `Skip auto-whitelist ${targetId}: peer info unavailable`);
          }
        }
      }
      return;
    }

    const userId = Number(message.senderId);
    if (!userId || userId <= 0) return;

    const selfId = await getSelfId(client);
    if (selfId && userId === selfId) return;

    // 再次检查官方 ID（覆盖可能遗漏的场景）
    if (TELEGRAM_OFFICIAL_IDS.includes(userId)) return;

    let sender = (message as any).sender ?? (message as any)._sender;
    if (!sender) {
      try { sender = await (message as any).getSender?.(); } catch {}
    }
    if (sender) cacheUserFromSender(sender);
    await cachePeerFromMessage(message, userId);

    const botFlag = sender ? isBotFromSender(sender) : await isBot(client, userId);
    if (botFlag) {
      // 验证只针对人类账号：bot 不进白名单/已验证，历史记录顺带清理；
      // 不接受 bot 私聊：禅模式仍跳过 bot（防误伤面板 bot 等系统 bot）；
      // 有我方历史消息的常用 bot 仅放行不加白，其余回复拒绝后举报拉黑。
      purgeBotRecords();
      if (cfg.zen() || !cfg.rejectBot()) { addPmLog(userId, "bot 私聊（未拦截）"); return; }
      // 我方主动点击启动/发过消息的 bot 一律不拦截（持久名单优先于历史窗口）
      if (isInitiatedBot(userId)) {
        // bot 自己发消息不刷新豁免期限，24 小时到期后恢复拦截判定
        await healInitiatedBot(client, userId);
        log(LogLevel.INFO, `Bot pass by user-initiated chat (not whitelisted) ${userId}`);
        addPmLog(userId, "bot 放行（我方主动启动，未加白）");
        return;
      }
      if (cfg.historyWhitelist() && await hasRecentOutgoingHistory(client, userId, message.id)) {
        markInitiatedBot(userId); // 历史命中补登名单，之后不再依赖 50 条窗口
        await healInitiatedBot(client, userId);
        log(LogLevel.INFO, `Bot pass by outgoing history (not whitelisted) ${userId}`);
        addPmLog(userId, "bot 放行（有我方历史消息，未加白）");
        return;
      }
      log(LogLevel.INFO, `Reject bot user ${userId}`);
      try {
        await client.sendMessage(peerTarget(userId), {
          message: "该用户不接受机器人私聊。",
        });
      } catch (e) { log(LogLevel.WARN, `bot reject reply failed ${userId}`, e); }
      await reportSpam(client, userId);
      await blockUser(client, userId);
      const botName = await getDisplayName(client, userId).catch(() => String(userId));
      rec.addFailed(userId, botName, "auto_block", usernameCache.get(userId));
      addPmLog(userId, "bot 拒绝，举报并拉黑");
      return;
    }

    // 防爆破独立判定（不依附禅模式）：30 秒内私聊用户数达触发起点即批量处置，
    // 触发/处理中接管全部私聊（含白名单）；未触发走正常流程。
    if (noteZenBurstArrival(client, userId)) { addPmLog(userId, "防爆破接管处置"); return; }

    // 禅模式最高优先级：包括白名单在内所有私聊一律静音归档并回复
    if (cfg.zen()) {
      addPmLog(userId, "禅模式静音归档");
      await enqueueZenMode(client, userId);
      return;
    }

    if (wl.has(userId)) { log(LogLevel.INFO, "Whitelist pass " + userId); addPmLog(userId, "白名单放行"); return; }

    if (states.has(userId)) {
      await handleReply(client, userId, message.text || "", message.id, isEmojiMessage(message));
      return;
    }

    if (cfg.verified().some(r => r.id === userId)) { log(LogLevel.INFO, "Verified pass " + userId); addPmLog(userId, "已验证放行"); return; }

    // ── 运行自动过白规则 ──
    const autoResult = await runAutoRules(client, userId, message);
    if (autoResult && "forceCaptcha" in autoResult) {
      // 无头像/无用户名 verify 策略：强制验证，不受验证总开关影响
      await archiveChat(client, userId);
      await muteChat(client, userId);
      addPmLog(userId, `${autoResult.forceCaptcha}，已发送验证`);
      await sendCaptcha(client, userId);
      return;
    }
    if (autoResult) { addPmLog(userId, autoResult.log); return; }

    await archiveChat(client, userId);
    await muteChat(client, userId);
    if (cfg.captchaOn()) {
      addPmLog(userId, "陌生人私聊，已发送验证");
      await sendCaptcha(client, userId);
    } else {
      addPmLog(userId, "陌生人私聊，静音归档（未开验证）");
    }
  } catch (e) {
    log(LogLevel.ERROR, "Listener error", e);
  }
}

// ─── 工具函数 ─────────────────────────────────────────────────────────────────

async function resolveUser(client: TelegramClient, arg: string): Promise<number | null> {
  if (/^\d+$/.test(arg)) {
    const id = parseInt(arg);
    fetchUserInfo(client, id).catch(() => {});
    return id > 0 ? id : null;
  }
  try {
    const username = arg.replace(/^@/, "");
    const res = await client.invoke(new Api.contacts.ResolveUsername({ username })) as any;
    const user = res?.users?.[0];
    if (user && !(user instanceof Api.UserEmpty)) {
      cacheUserFromSender(user);
      return Number(user.id);
    }
    return null;
  } catch { return null; }
}

function fmtTime(iso: string): string {
  return new Date(iso).toLocaleString("zh-CN", { timeZone: "Asia/Shanghai" });
}

// ─── 帮助文本 ─────────────────────────────────────────────────────────────────

function helpText(section?: string): string {
  const p = htmlEscape(mainPrefix);

  const sections: Record<string, string> = {

    overview: `<b>🔒 PMCaptcha v${PLUGIN_VERSION} 帮助</b>

自动拦截陌生人私聊：静音归档后发送验证题（验证默认关闭，需手动开启；插件本身默认启用），通过后放行，失败后按配置执行屏蔽/举报/删除等操作 ⛑️。命令 <code>${p}pmcaptcha</code> 与 <code>${p}pmc</code> 等价，更多设置也可在面板调整。

<b>📌 快速开始（按顺序执行）：</b>
1️⃣ <code>${p}pmc on</code> - 启用插件
2️⃣ <code>${p}pmc captcha on</code> - 开启验证功能
3️⃣ <code>${p}pmc captcha math</code> - 选择验证模式
4️⃣ <code>${p}pmc set fail 屏蔽</code> - 设置失败后动作

<b>🔧 基础操作：</b>
<blockquote expandable>• <code>${p}pmc on</code> / <code>off</code>
  启用或禁用插件（关闭时验证设置保留不变）
• <code>${p}pmc status</code>
  查看完整配置与运行状态
• <code>${p}pmc h basic</code> / <code>captcha</code> / <code>set</code> / <code>wl</code> / <code>record</code>
  查看分类帮助（见下方）</blockquote>

<b>🔐 验证设置：</b>
<blockquote expandable>• <code>${p}pmc captcha on</code> / <code>off</code>
  开启或关闭验证功能
• <code>${p}pmc captcha math</code>
  个位算数验证（默认，两个一位数的加/减/乘）
• <code>${p}pmc captcha emoji</code>
  表情验证（任意贴纸或表情 emoji 均可，sticker 为兼容别名；也可写 <code>${p}pmc captcha mode math/emoji</code>）</blockquote>

<b>拦截策略：</b>
<blockquote expandable>• <code>${p}pmc policy normal</code>
  正常验证（陌生人走验证层）
• <code>${p}pmc policy no_common_group</code>
  无共同群拒绝（无共同群陌生人回复拒绝后按失败动作处置，有共同群走验证）
• <code>${p}pmc policy reject_all</code>
  全部拒绝（原禅模式，含白名单，静音归档并回复，计数升级）</blockquote>

<b>⚙️ 参数设置：</b>
<blockquote expandable>• <code>${p}pmc set time <秒></code>
  验证超时（0 = 不限时，默认 30）
• <code>${p}pmc set tries <次></code>
  最大尝试次数（0 = 不限，默认 3）
• <code>${p}pmc set prompt <文本></code>
  自定义验证提示（留空恢复默认）
  └ {question} → 题目/表情验证提示占位符
• <code>${p}pmc set fail 屏蔽/删除/举报/静音/归档/无</code>
  失败后动作（可多选，空格分隔）
  示例：<code>${p}pmc set fail 屏蔽 举报</code>
• <code>${p}pmc set pass 取消静音/取消归档/白名单/无</code>
  通过后动作（可多选）
  ⚠️ 修改后正在进行中的验证消息实时更新</blockquote>

<b>👥 白名单管理：</b>
<blockquote expandable>• <code>${p}pmc add <ID/@user></code>
  添加白名单（支持回复消息）
• <code>${p}pmc del <ID/@user></code>
  移除白名单
• <code>${p}pmc wl</code>
  查看白名单列表
• <code>${p}pmc wl add <ID/@user></code>
  同 add（支持回复消息）
• <code>${p}pmc wl del <ID/@user></code>
  同 del
• <code>${p}pmc wl del all</code>
  清空白名单
• <code>${p}pmc wl pass <ID/@user></code>
  手动标记通过并加入白名单
  （bot 不能加入白名单/标记通过；wl 列表最多显示最近 100 人，whitelist 为 wl 别名）</blockquote>

<b>📋 验证记录：</b>
<blockquote expandable>• <code>${p}pmc record</code>
  通过/失败人数摘要
• <code>${p}pmc record verified</code>
  查看验证通过记录
• <code>${p}pmc record failed</code>
  查看验证失败记录
• <code>${p}pmc record del verified <ID>/all</code>
  删除通过记录
• <code>${p}pmc record del failed <ID>/all</code>
  删除失败记录（其中 bot 登记 24 小时主动豁免，人类仍按原验证）</blockquote>

<b>🤖 自动过白规则：</b>
<blockquote expandable>优先级顺序依次检查（有规则触发即停止）：
1️⃣ 主动对话 — 我方主动发起私聊时对方自动通过
2️⃣ 聊天记录 — 用户历史消息数 ≥ N 时自动通过
3️⃣ 共同群 — 用户与自己的共同群 ≥ N 个时自动通过
4️⃣ 关键词 — 消息包含白名单词自动通过，黑名单词自动拦截
5️⃣ Premium — 根据策略自动通过/拦截 Premium 用户
6️⃣ 无头像/无用户名 — 各自独立策略放行/强制验证/拒绝拉黑（与 Premium 同级，拒绝拉黑等同验证失败走失败动作链含双方删除；默认无处理）

• <code>${p}pmc set initiative on/off</code> — 启用/禁用主动对话过白
• <code>${p}pmc set history &lt;N&gt;</code> — 聊天记录过白（-1=禁用）
• <code>${p}pmc set groups &lt;N&gt;</code> — 共同群过白（-1=禁用）
• <code>${p}pmc set wl-words &lt;词1 词2…&gt;</code> — 白名单关键词
• <code>${p}pmc set bl-words &lt;词1 词2…&gt;</code> — 黑名单关键词
• <code>${p}pmc set premium allow/ban/only/none</code> — Premium 策略
• <code>${p}pmc set noavatar none/allow/verify/ban</code> — 无头像用户策略
• <code>${p}pmc set nousername none/allow/verify/ban</code> — 无用户名用户策略
• <code>${p}pmc set reject-bot on/off</code> — 不接受 bot 私聊（默认 on；我方主动启动/发过消息的 bot 仅放行不加白）
• <code>${p}pmc set history-wl on/off</code> — 历史对话里我方发过消息则自动加白（默认 on）
• <code>${p}pmc policy normal/no_common_group/reject_all</code> — 拦截强度三档（正常验证 / 无共同群拒绝 / 全部拒绝即原禅模式）
• <code>${p}pmc set nogroup on/off</code> — 兼容旧命令，映射到拦截强度 no_common_group / normal
• <code>${p}pmc zen on/off</code> — 兼容旧命令，映射到拦截强度 reject_all / normal（计数升级默认超过 10 条警告、超过 20 条举报骚扰并拉黑，阈值与开关可在面板调）
• <code>${p}pmc zen reset</code> — 清零禅模式计数
• <code>${p}pmc burst on/off</code> — 防爆破开关（独立，不依附禅模式；30 秒内私聊用户数达到触发起点（默认 100）时批量归档→举报→拉黑→双方删除，含白名单；<code>${p}pmc zen burst</code> 为等价写法）
• <code>${p}pmc burst &lt;数量&gt;</code> — 防爆破触发起点（30 秒内私聊用户数，最低 100）</blockquote>

<b>ℹ️ 使用说明：</b>
• 陌生人私聊先静音+归档；失败/通过的额外动作默认均为空，按 set fail / set pass 配置执行
• 我方主动发起对话、或历史对话里我方发过消息时，人类账号对方自动加白放行（bot 不加白；主动启动/聊过的 bot 仅放行，不接受 bot 私聊默认开启）
• 支持中/英文设置（如：屏蔽/block）
• 自动过白规则按优先级检查，任何规则触发立即处理`,

    basic: `<b>🔒 基础命令</b>

<blockquote expandable>• <code>${p}pmc on</code> / <code>off</code>
  启用或禁用插件（关闭时验证设置保留不变）
• <code>${p}pmc status</code>
  查看完整配置与运行状态

ℹ️ <code>off</code> 只停用插件本身，不会重置验证（captcha）的开关状态，
   下次 <code>on</code> 后验证功能恢复到关闭前的状态。</blockquote>`,

    captcha: `<b>🔐 验证设置</b>

<blockquote expandable><b>开关</b>
• <code>${p}pmc captcha on</code> / <code>off</code>
  开启或关闭验证功能

<b>模式</b>
• <code>${p}pmc captcha math</code>
  个位算数验证（默认，两个一位数的加/减/乘）
• <code>${p}pmc captcha emoji</code>
  表情验证（任意贴纸或表情 emoji 均可，sticker 为兼容别名；也可写 <code>${p}pmc captcha mode math/emoji</code>）</blockquote>

<b>拦截策略：</b>
<blockquote expandable>• <code>${p}pmc policy normal</code>
  正常验证（陌生人走验证层）
• <code>${p}pmc policy no_common_group</code>
  无共同群拒绝（无共同群陌生人回复拒绝后按失败动作处置，有共同群走验证）
• <code>${p}pmc policy reject_all</code>
  全部拒绝（原禅模式，含白名单，静音归档并回复，计数升级）</blockquote>`,

    set: `<b>⚙️ 参数设置</b>

<blockquote expandable><b>验证参数</b>
• <code>${p}pmc set time &lt;秒&gt;</code>
  验证超时（0 = 不限时，默认 30）
• <code>${p}pmc set tries &lt;次&gt;</code>
  最大尝试次数（0 = 不限，默认 3）
• <code>${p}pmc set prompt &lt;文本&gt;</code>
  自定义验证提示（留空恢复默认）
  └ <code>{question}</code> → 题目/表情验证提示占位符

<b>失败/通过操作</b>（可复选，空格分隔）
• <code>${p}pmc set fail block</code> / <code>屏蔽</code> — 屏蔽用户
• <code>${p}pmc set fail delete</code> / <code>删除</code> — 双方删除全部消息并删除对话框
• <code>${p}pmc set fail report</code> / <code>举报</code> — 举报（陌生人骚扰诈骗，举报成功后再拉黑）
• <code>${p}pmc set fail mute</code> / <code>静音</code> — 永久静音（默认已执行）
• <code>${p}pmc set fail archive</code> / <code>归档</code> — 归档（默认已执行）
• <code>${p}pmc set pass unmute</code> / <code>取消静音</code> — 验证通过后取消静音
• <code>${p}pmc set pass unarchive</code> / <code>取消归档</code> — 验证通过后取消归档
• <code>${p}pmc set pass wl</code> / <code>白名单</code> — 验证通过后加入白名单
  ✏️ 示例：<code>${p}pmc set fail 屏蔽 举报</code>、<code>${p}pmc set pass 取消静音</code>
  ℹ️ 修改后正在进行中的验证消息实时更新

<b>自动过白规则</b>（优先级依次检查）
• <code>${p}pmc set initiative on/off</code>
  主动对话过白（默认 on）— 我方主动发起私聊时对方自动通过
• <code>${p}pmc set history &lt;数字&gt;</code>
  聊天记录过白（-1=禁用）— 用户历史消息数 ≥ N 时自动通过
• <code>${p}pmc set groups &lt;数字&gt;</code>
  共同群过白（-1=禁用）— 用户与自己的共同群 ≥ N 个时自动通过
• <code>${p}pmc set wl-words &lt;词1 词2…&gt;</code>
  白名单关键词 — 消息包含这些词时自动通过（none清空）
• <code>${p}pmc set bl-words &lt;词1 词2…&gt;</code>
  黑名单关键词 — 消息包含这些词时自动拦截（none清空）
• <code>${p}pmc set premium allow/ban/only/none</code>
  Premium 用户策略
  └ allow: Premium 用户自动通过 / ban: Premium 用户自动拦截
  └ only: 仅允许 Premium 用户 / none: 不做特殊处理（默认）
• <code>${p}pmc set noavatar none/allow/verify/ban</code>
  无头像用户策略（独立配置，紧随 Premium 策略判定、同级处置，拒绝拉黑等同验证失败走失败动作链含双方删除；两项同命中取最严：ban &gt; verify &gt; allow）
  └ allow: 自动通过 / verify: 强制验证（验证总开关关也发题）/ ban: 回复拒绝后举报拉黑 / none: 不做特殊处理（默认）
• <code>${p}pmc set nousername none/allow/verify/ban</code>
  无用户名用户策略（口径同无头像）</blockquote>`,

    wl: `<b>👥 白名单管理</b>

<blockquote expandable>• <code>${p}pmc add &lt;ID/@user&gt;</code>
  添加白名单（支持回复消息）
• <code>${p}pmc del &lt;ID/@user&gt;</code>
  移除白名单
• <code>${p}pmc wl</code>
  查看白名单列表
• <code>${p}pmc wl add &lt;ID/@user&gt;</code>
  同 add（支持回复消息）
• <code>${p}pmc wl del &lt;ID/@user&gt;</code>
  同 del
• <code>${p}pmc wl del all</code>
  清空白名单
• <code>${p}pmc wl pass &lt;ID/@user&gt;</code>
  手动标记为验证通过并加入白名单</blockquote>`,

    record: `<b>📋 验证记录</b>

<blockquote expandable>• <code>${p}pmc record</code>
  通过/失败人数摘要
• <code>${p}pmc record verified</code>
  查看验证通过记录
• <code>${p}pmc record failed</code>
  查看验证失败记录
• <code>${p}pmc record del verified &lt;ID&gt;/all</code>
  删除通过记录（支持 all）
• <code>${p}pmc record del failed &lt;ID&gt;/all</code>
  删除失败记录（支持 all）</blockquote>`
  };

  if (section && sections[section]) return sections[section];
  return sections.overview;
}

// ─── 指令处理器（统一入口）────────────────────────────────────────────────────

const pmcaptcha = async (message: Api.Message) => {
  if (!getActiveLifecycle()) return;
  if (!(await waitDb())) return;
  const client  = message.client as TelegramClient;
  const args    = message.message.slice(1).split(/\s+/).slice(1);
  const command = (args[0] || "help").toLowerCase();

  // ── on / off：启用 / 禁用插件 ────────────────────────────────────────────────
  // 注意：off 只停用插件本身，不重置 captcha 状态，下次 on 后自动恢复
  if (command === "on" || command === "off") {
    const enabling = command === "on";
    set(K.ENABLED, enabling);
    // ⚠️ 不再自动关闭 captcha_enabled，保留验证配置状态
    try {
      const tmp = await client.sendMessage(message.peerId, {
        message: enabling
          ? "✅ <b>PMCaptcha 已启用</b>"
          : `🚫 <b>PMCaptcha 已禁用</b>\n验证配置已保留，下次启用后自动恢复`,
        parseMode: "html"
      });
      try { await message.delete(); } catch {}
      getActiveLifecycle()?.setTimeout(() => {
        void tmp.delete().catch(() => undefined);
      }, 3000, { label: "pmcaptcha-command-cleanup" });
    } catch (e) { log(LogLevel.ERROR, "pmc on/off error", e); }
    return;
  }

  const edit = async (text: string) => {
    try {
      await client.editMessage(message.peerId, {
        message:     message.id,
        text,
        parseMode:   "html",
        linkPreview: false
      });
    } catch (e: any) {
      if (String(e).includes("Could not find the input entity")) {
        try { await message.reply({ message: text, parseMode: "html", linkPreview: false }); } catch {}
      } else {
        throw e;
      }
    }
  };

  try {
    switch (command) {

      // ╔══════════════════════════════╗
      // ║  帮助  (.pmc h [section]) ║
      // ╚══════════════════════════════╝

      case "help": case "h": case "?": case "": {
        const section = args[1]?.toLowerCase();
        await edit(helpText(section));
        break;
      }

      // ╔══════════════════════════════╗
      // ║  状态  (.pmc status)         ║
      // ╚══════════════════════════════╝

      case "status": {
        const fa  = cfg.failActions();
        const pa  = cfg.passActions();
        const rawMode = get<string>(K.CAP_MODE, CaptchaMode.MATH);
        const modeInvalid = normalizeCaptchaMode(rawMode) === null;
        
        // 自动过白规则状态
        const autoRulesStatus = [
          cfg.initiative() ? "✅ 主动对话" : undefined,
          cfg.historyWhitelist() ? "✅ 历史对话加白" : undefined,
          cfg.rejectBot() ? "✅ 不接受bot" : undefined,
          cfg.historyCount() > 0 ? `✅ 聊天记录(${cfg.historyCount()})` : undefined,
          cfg.groupsInCommon() > 0 ? `✅ 共同群(${cfg.groupsInCommon()})` : undefined,
          cfg.wlWords().length > 0 ? `✅ 白词(${cfg.wlWords().length})` : undefined,
          cfg.blWords().length > 0 ? `✅ 黑词(${cfg.blWords().length})` : undefined,
          cfg.premium() !== "none" ? `✅ Premium` : undefined,
          cfg.noAvatar() !== "none" ? `✅ 无头像(${cfg.noAvatar()})` : undefined,
          cfg.noUsername() !== "none" ? `✅ 无用户名(${cfg.noUsername()})` : undefined,
        ].filter(Boolean).join(" | ");
        
        await edit(
          `📊 <b>PMCaptcha v${PLUGIN_VERSION}</b>\n\n` +
          `<b>核心设置</b>\n` +
          `• 插件：${cfg.pluginOn() ? "✅ 启用" : "🚫 禁用"}\n` +
          `• 拦截强度：${POLICY_LABEL[cfg.policy()]}（${cfg.policy()}）` +
          `${cfg.zenEscalation() ? `（计数升级：>${cfg.zenWarnAfter()} 条警告，>${cfg.zenBlockAfter()} 条举报拉黑，${cfg.zenResetHours() > 0 ? cfg.zenResetHours() + " 小时无消息重置" : "不自动重置"}，已计数 ${zenCountList().length} 人）` : "（计数升级关）"}\n` +
          `• 防爆破：${cfg.zenAntiburst() ? `✅ 开启（30 秒内 ≥${cfg.zenAntiburstAt()} 名用户私聊触发${zenBurstActive ? `，处理中：队列 ${zenBurstPending.size} 人，已处置 ${zenBurstProcessed}/${zenBurstTotal}` : ""}）` : "❌ 关闭"}\n` +
          `• 验证：${cfg.captchaOn() ? "✅ 开启" : "❌ 关闭（默认）"}\n` +
          `• 模式：${htmlEscape(modeLabel(cfg.mode()))}${modeInvalid ? " ⚠️ 原设置无效已自动降级" : ""}\n` +
          `• 超时：${htmlEscape(cfg.timeout() > 0 ? cfg.timeout() + " 秒" : "不限")}\n` +
          `• 最大次数：${htmlEscape(cfg.maxTries() > 0 ? cfg.maxTries() + " 次" : "不限")}\n\n` +
          `<b>动作配置</b>\n` +
          `• 失败操作：${htmlEscape(fa.length ? fa.map(a => FAIL_ACTION_LABEL[a] ?? a).join("、") : "仅归档静音")}\n` +
          `• 通过操作：${htmlEscape(pa.length ? pa.map(a => PASS_ACTION_LABEL[a] ?? a).join("、") : "无")}\n` +
          `<b>自动过白规则</b>\n` +
          `${autoRulesStatus || "（全部禁用）"}\n` +
          `• 主动对话：${cfg.initiative() ? "✅" : "❌"}\n` +
          `• 历史对话加白：${cfg.historyWhitelist() ? "✅" : "❌"}\n` +
          `• 不接受bot私聊：${cfg.rejectBot() ? "✅" : "❌"}\n` +
          `• 聊天记录：${cfg.historyCount() > 0 ? `✅ ≥${cfg.historyCount()}条` : "❌"}\n` +
          `• 共同群：${cfg.groupsInCommon() > 0 ? `✅ ≥${cfg.groupsInCommon()}个` : "❌"}\n` +
          `• 白名单词：${cfg.wlWords().length} 个\n` +
          `• 黑名单词：${cfg.blWords().length} 个\n` +
          `• Premium策略：${PREMIUM_LABEL[cfg.premium()]}\n` +
          `• 无头像策略：${NO_AVATAR_LABEL[cfg.noAvatar()]}\n` +
          `• 无用户名策略：${NO_USERNAME_LABEL[cfg.noUsername()]}\n\n` +
          `<b>统计信息</b>\n` +
          `• 白名单：${htmlEscape(cfg.whitelist().filter(id => !knownBot(Number(id))).length)} 人\n` +
          `• 待验证：${htmlEscape(states.size)} 人\n` +
          `• 通过记录：${htmlEscape(cfg.verified().filter(r => !knownBot(Number(r.id))).length)}\n` +
          `• 失败记录：${htmlEscape(cfg.failed().length)}\n` +
          `• 数据文件：${codeTag(path.join(dataDir, "pmcaptcha_data.json"))}`
        );
        break;
      }

      // ╔══════════════════════════════════════╗
      // ║  验证开关 & 模式  (.pmc captcha …)   ║
      // ╚══════════════════════════════════════╝

      case "burst": {
        // 防爆破独立命令（.pmc zen burst 仍兼容）
        const arg = args[1]?.toLowerCase();
        if (arg === "on" || arg === "off") {
          set(K.ZEN_ANTIBURST, arg === "on");
          if (arg === "off") stopZenBurst("antiburst off");
          await edit(arg === "on"
            ? `🛡️ 防爆破已开启（独立，不依附禅模式）：30 秒内 ≥${cfg.zenAntiburstAt()} 名用户私聊触发，逐一归档→举报→拉黑→双方删除`
            : "❌ 防爆破已关闭，待处理队列已清空");
          break;
        }
        const n = Number(arg);
        if (Number.isFinite(n) && n > 0) {
          const v = Math.min(10000, Math.max(100, Math.floor(n)));
          set(K.ZEN_ANTIBURST_AT, v);
          await edit(`🛡️ 防爆破触发起点：30 秒内 ≥${v} 名用户私聊${n < 100 ? "（最低 100，已按 100 设置）" : ""}`);
          break;
        }
        await edit(
          `防爆破：${cfg.zenAntiburst() ? "✅ 开启" : "❌ 关闭"}（独立，不依附禅模式；30 秒内 ≥${cfg.zenAntiburstAt()} 名用户私聊触发${zenBurstActive ? `，处理中：队列 ${zenBurstPending.size} 人，已处置 ${zenBurstProcessed}/${zenBurstTotal}` : ""}）\n\n` +
          `<code>${mainPrefix}pmc burst on/off</code> — 开关防爆破\n` +
          `<code>${mainPrefix}pmc burst &lt;数量&gt;</code> — 触发起点（最低 100）`
        );
        break;
      }

      case "zen": {
        const sub = args[1]?.toLowerCase();
        if (sub === "on" || sub === "off") {
          // 兼容旧命令：映射到拦截强度 reject_all / normal
          setPolicy(sub === "on" ? "reject_all" : "normal");
          await edit(sub === "on"
            ? `拦截强度已设为全部拒绝（原禅模式）：拒绝所有私聊（含白名单），静音归档并回复；自动回复超过 ${cfg.zenWarnAfter()} 条警告，超过 ${cfg.zenBlockAfter()} 条举报骚扰并拉黑`
            : "拦截强度已设为正常验证，全部拒绝计数已清零");
          break;
        }
        if (sub === "reset") {
          clearZenCounts();
          await edit("🧘 禅模式计数已清零");
          break;
        }
        if (sub === "burst") {
          const arg = args[2]?.toLowerCase();
          if (arg === "on" || arg === "off") {
            set(K.ZEN_ANTIBURST, arg === "on");
            if (arg === "off") stopZenBurst("antiburst off");
            await edit(arg === "on"
              ? `🛡️ 防爆破已开启：30 秒内 ≥${cfg.zenAntiburstAt()} 名用户私聊触发，逐一归档→举报→拉黑→双方删除`
              : "❌ 防爆破已关闭，待处理队列已清空");
            break;
          }
          const n = Number(arg);
          if (Number.isFinite(n) && n > 0) {
            const v = Math.min(10000, Math.max(100, Math.floor(n)));
            set(K.ZEN_ANTIBURST_AT, v);
            await edit(`🛡️ 防爆破触发起点：30 秒内 ≥${v} 名用户私聊${n < 100 ? "（最低 100，已按 100 设置）" : ""}`);
            break;
          }
          await edit(
            `防爆破：${cfg.zenAntiburst() ? "✅ 开启" : "❌ 关闭"}（30 秒内 ≥${cfg.zenAntiburstAt()} 名用户私聊触发${zenBurstActive ? `，处理中：队列 ${zenBurstPending.size} 人，已处置 ${zenBurstProcessed}/${zenBurstTotal}` : ""}）\n\n` +
            `<code>${mainPrefix}pmc burst on/off</code> — 开关防爆破\n` +
            `<code>${mainPrefix}pmc burst &lt;数量&gt;</code> — 触发起点（最低 100）`
          );
          break;
        }
        await edit(
          `拦截强度：${POLICY_LABEL[cfg.policy()]}（${cfg.policy()}）\n` +
          `计数升级：${cfg.zenEscalation() ? `✅ 超过 ${cfg.zenWarnAfter()} 条警告，超过 ${cfg.zenBlockAfter()} 条举报骚扰并拉黑，${cfg.zenResetHours() > 0 ? cfg.zenResetHours() + " 小时无消息重置" : "不自动重置"}，已计数 ${zenCountList().length} 人` : "❌ 关闭"}\n` +
          `防爆破：${cfg.zenAntiburst() ? `✅ 30 秒内 ≥${cfg.zenAntiburstAt()} 名用户私聊触发批量归档→举报→拉黑→双方删除${zenBurstActive ? `（处理中：队列 ${zenBurstPending.size} 人，已处置 ${zenBurstProcessed}/${zenBurstTotal}）` : ""}` : "❌ 关闭"}\n\n` +
          `<code>${mainPrefix}pmc policy normal/no_common_group/reject_all</code> — 拦截强度三档\n` +
          `<code>${mainPrefix}pmc zen on/off</code> — 兼容旧命令，映射 reject_all / normal\n` +
          `<code>${mainPrefix}pmc zen reset</code> — 清零全部计数\n` +
          `<code>${mainPrefix}pmc burst on/off</code> — 防爆破开关\n` +
          `<code>${mainPrefix}pmc burst &lt;数量&gt;</code> — 防爆破触发起点（最低 100）\n` +
          `最高优先级覆盖全部规则，所有私聊静音归档并回复「${ZEN_REPLY}」`
        );
        break;
      }

      case "policy": {
        const arg = args[1]?.toLowerCase();
        const alias: Record<string, InterceptPolicy> = {
          normal: "normal", no_common_group: "no_common_group", nogroup: "no_common_group",
          reject_all: "reject_all", all: "reject_all", zen: "reject_all",
        };
        if (arg && alias[arg]) {
          setPolicy(alias[arg]);
          await edit(`拦截强度：<b>${POLICY_LABEL[alias[arg]]}</b>（${alias[arg]}）`);
          break;
        }
        await edit(
          `拦截强度：<b>${POLICY_LABEL[cfg.policy()]}</b>（${cfg.policy()}）\n\n` +
          `<code>${mainPrefix}pmc policy normal</code> — 正常验证\n` +
          `<code>${mainPrefix}pmc policy no_common_group</code> — 无共同群拒绝\n` +
          `<code>${mainPrefix}pmc policy reject_all</code> — 全部拒绝（原禅模式，含白名单）`
        );
        break;
      }

      case "captcha": {
        const sub = args[1]?.toLowerCase();

        // on / off
        if (sub === "on" || sub === "off") {
          set(K.CAP_ENABLED, sub === "on");
          await edit(sub === "on" ? "✅ 验证功能已开启" : "❌ 验证功能已关闭");
          break;
        }

        // direct_reject 已并入拦截策略层：映射到全部拒绝档并提示
        if (sub === "direct_reject" || (sub === "mode" && args[2]?.toLowerCase() === "direct_reject")) {
          setPolicy("reject_all");
          await edit(`直接拒绝已并入拦截策略：拦截强度设为<b>全部拒绝（原禅模式）</b>（reject_all）。\n验证方式只保留表情/算数，用 <code>${mainPrefix}pmc policy normal</code> 恢复正常验证。`);
          break;
        }
        // 直接用模式名作为三级命令（math / emoji，sticker 为兼容别名）
        const directMode = sub ? normalizeCaptchaMode(sub) : null;
        if (directMode) {
          set(K.CAP_MODE, directMode);
          await edit(`✅ 验证模式：<b>${htmlEscape(modeLabel(directMode))}</b>`);
          break;
        }

        // mode &lt;模式&gt; 别名
        if (sub === "mode") {
          const m = normalizeCaptchaMode(args[2]?.toLowerCase());
          if (!m) {
            const current = cfg.mode();
            await edit(
              `当前模式：<b>${htmlEscape(modeLabel(current))}</b>（${codeTag(current)}）\n\n` +
              `可用模式：\n` +
              `<code>math</code>  — 个位算数验证（默认）\n` +
              `<code>emoji</code> — 表情验证（任意贴纸或表情 emoji 均可，sticker 为兼容别名；也可写 <code>${mainPrefix}pmc captcha mode math/emoji</code>）\n\n` +
              `用法：<code>${mainPrefix}pmc captcha &lt;模式&gt;</code>`
            );
            break;
          }
          set(K.CAP_MODE, m);
          await edit(`✅ 验证模式：<b>${htmlEscape(modeLabel(m))}</b>`);
          break;
        }

        // 无子命令：显示当前验证状态
        await edit(
          `验证功能：${cfg.captchaOn() ? "✅ 开启" : "❌ 关闭"}\n` +
          `当前模式：<b>${htmlEscape(modeLabel(cfg.mode()))}</b>\n\n` +
          `<code>${mainPrefix}pmc captcha on/off</code>           — 开关验证\n` +
          `<code>${mainPrefix}pmc captcha math</code>  — 个位算数验证\n` +
          `<code>${mainPrefix}pmc captcha emoji</code> — 表情验证（任意贴纸或表情 emoji）\n\n` +
          ``
        );
        break;
      }

      // ╔══════════════════════════════════╗
      // ║  参数设置  (.pmc set …)          ║
      // ╚══════════════════════════════════╝

      case "set": {
        const param = args[1]?.toLowerCase();
        const val   = args.slice(2).join(" ").trim();

        if (!param) {
          await edit(
            `❌ 用法：<code>${mainPrefix}pmc set &lt;参数&gt; &lt;值&gt;</code>\n\n` +
            `<b>验证参数</b>\n` +
            `<code>time</code>     — 验证超时秒数（0=不限，默认 30）\n` +
            `<code>tries</code>    — 最大尝试次数（0=不限，默认 3）\n` +
            `<code>prompt</code>   — 自定义提示语（留空恢复默认）\n` +
            `<code>fail</code>     — 失败操作（支持中文，如：屏蔽/删除/举报/静音/归档）\n` +
            `<code>pass</code>     — 通过操作（支持中文，如：取消静音/取消归档/白名单）\n\n` +
            `<b>自动过白规则</b>\n` +
            `<code>initiative</code> — 主动对话过白 (on/off)\n` +
            `<code>history</code>    — 聊天记录过白 (数字 或 -1禁用)\n` +
            `<code>groups</code>     — 共同群过白 (数字 或 -1禁用)\n` +
            `<code>wl-words</code>   — 白名单关键词 (空格分隔 或 none清空)\n` +
            `<code>bl-words</code>   — 黑名单关键词 (空格分隔 或 none清空)\n` +
            `<code>premium</code>    — Premium用户策略 (allow/ban/only/none)\n` +
            `<code>noavatar</code>   — 无头像用户策略 (none/allow/verify/ban)\n` +
            `<code>nousername</code> — 无用户名用户策略 (none/allow/verify/ban)\n` +
            `<code>nogroup</code>    — 兼容旧命令，映射拦截强度 no_common_group/normal\n` +
            `<code>zen</code>        — 兼容旧命令，映射拦截强度 reject_all/normal\n\n` +
            ``
          );
          break;
        }

        switch (param) {

          // ── time / timeout ─────────────────────────────────────────────────
          case "time":
          case "timeout": {
            const n = parseInt(val);
            if (isNaN(n) || n < 0 || n > 86400) {
              await edit(`❌ 用法：<code>${mainPrefix}pmc set time &lt;秒&gt;</code>（0 = 不限时，上限 86400）`);
              break;
            }
            set(K.CAP_TIMEOUT, n);
            await edit(`✅ 验证超时：<b>${htmlEscape(n > 0 ? n + " 秒" : "不限")}</b>`);
            // 刷新正在进行中的验证消息
            await refreshActiveCaptchas(client);
            break;
          }

          // ── tries ──────────────────────────────────────────────────────────
          case "tries": {
            const n = parseInt(val);
            if (isNaN(n) || n < 0 || n > 100) {
              await edit(`❌ 用法：<code>${mainPrefix}pmc set tries &lt;次&gt;</code>（0 = 不限次数，上限 100）`);
              break;
            }
            set(K.CAP_TRIES, n);
            await edit(`✅ 最大尝试次数：<b>${htmlEscape(n > 0 ? n + " 次" : "不限")}</b>`);
            await refreshActiveCaptchas(client);
            break;
          }

          // ── prompt ─────────────────────────────────────────────────────────
          case "prompt": {
            if (val.length > 1000) { await edit("❌ 提示语过长（上限 1000 字）"); break; }
            set(K.CAP_PROMPT, val);
            await edit(val
              ? `✅ 自定义提示语已设置\n占位符：<code>{question}</code> 为题目/表情验证提示`
              : "✅ 提示语已恢复默认");
            break;
          }

          // ── fail ───────────────────────────────────────────────────────────
          case "fail": {
            const subs = args.slice(2).filter(Boolean);
            if (!subs.length) {
              await edit(
                `❌ 用法：<code>${mainPrefix}pmc set fail &lt;操作…&gt;</code>（空格分隔，可复选）\n\n` +
                `英文 / 中文 均可：\n` +
                `<code>block</code>   / <code>屏蔽</code>   — 屏蔽用户\n` +
                `<code>delete</code>  / <code>删除</code>   — 双方撤回全部对话\n` +
                `<code>report</code>  / <code>举报</code>   — 举报（陌生人骚扰诈骗，举报成功后再拉黑）\n` +
                `<code>mute</code>    / <code>静音</code>   — 永久静音（失败时默认已执行）\n` +
                `<code>archive</code> / <code>归档</code>   — 归档（失败时默认已执行）\n` +
                `<code>none</code>    / <code>无</code>     — 清除所有额外操作\n\n` +
                `示例：<code>${mainPrefix}pmc set fail 屏蔽 举报</code>`
              );
              break;
            }
            if (subs.some(s => s.toLowerCase() === "none" || s === "无")) {
              set(K.CAP_ACTIONS, []);
              await edit("✅ 失败额外操作已清除（仅归档静音）");
              await refreshActiveCaptchas(client);
              break;
            }
            const valid: FailAction[] = [];
            const bad: string[]       = [];
            for (const s of subs) {
              const resolved = resolveFailAction(s);
              // kick/ban only work in groups; in private chat they would silently do nothing.
              if (resolved && resolved !== FailAction.KICK && resolved !== FailAction.BAN) {
                if (!valid.includes(resolved)) valid.push(resolved);
              } else bad.push(s);
            }
            if (bad.length) {
              await edit(
                `❌ 无效操作：${codeTag(bad.join("、"))}\n\n` +
                `可用（英文/中文）：block/屏蔽、delete/删除、report/举报、mute/静音、archive/归档、none/无`
              );
              break;
            }
            set(K.CAP_ACTIONS, valid);
            await edit(`✅ 验证失败将执行：<b>${htmlEscape(valid.map(a => FAIL_ACTION_LABEL[a] ?? a).join("、"))}</b>`);
            // 同步刷新正在进行的验证消息
            await refreshActiveCaptchas(client);
            break;
          }

          // ── pass ───────────────────────────────────────────────────────────
          case "pass": {
            const subs = args.slice(2).filter(Boolean);
            if (!subs.length) {
              await edit(
                `❌ 用法：<code>${mainPrefix}pmc set pass &lt;操作…&gt;</code>（可复选）\n\n` +
                `英文 / 中文 均可：\n` +
                `<code>unmute</code>    / <code>取消静音</code>   — 验证通过后取消静音\n` +
                `<code>unarchive</code> / <code>取消归档</code>   — 验证通过后取消归档\n` +
                `<code>wl</code>        / <code>白名单</code>     — 验证通过后加入白名单\n` +
                `<code>none</code>      / <code>无</code>         — 清除所有通过操作\n\n` +
                `示例：<code>${mainPrefix}pmc set pass 取消静音 取消归档</code>`
              );
              break;
            }
            if (subs.some(s => s.toLowerCase() === "none" || s === "无")) {
              set(K.CAP_PASS_ACTIONS, []);
              await edit("✅ 通过操作已清除");
              break;
            }
            const valid: PassAction[] = [];
            const bad: string[]       = [];
            for (const s of subs) {
              const resolved = resolvePassAction(s);
              if (resolved) valid.push(resolved);
              else bad.push(s);
            }
            if (bad.length) {
              await edit(
                `❌ 无效操作：${codeTag(bad.join("、"))}\n\n` +
                `可用（英文/中文）：unmute/取消静音、unarchive/取消归档、wl/白名单、none/无`
              );
              break;
            }
            set(K.CAP_PASS_ACTIONS, valid);
            await edit(`✅ 验证通过后将执行：<b>${htmlEscape(valid.map(a => PASS_ACTION_LABEL[a] ?? a).join("、"))}</b>`);
            break;
          }

          // ── 自动过白规则：主动对话 ────────────────────────────────────
          case "initiative": {
            const v = args[2]?.toLowerCase();
            if (!v || !["on", "off"].includes(v)) {
              await edit(
                `当前设置：${cfg.initiative() ? "✅ 启用" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set initiative on/off</code>\n\n` +
                `说明：启用后，当我方主动发起私聊时，对方自动加入白名单`
              );
              break;
            }
            set(K.INITIATIVE, v === "on");
            await edit(`✅ 主动对话过白：${v === "on" ? "✅ 已启用" : "❌ 已禁用"}`);
            break;
          }

          // ── 自动过白规则：聊天记录 ────────────────────────────────────
          case "history": {
            const n = parseInt(args[2] ?? "");
            if (isNaN(n) || n < -1 || n > 10000) {
              await edit(
                `当前设置：${cfg.historyCount() > 0 ? cfg.historyCount() + " 条" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set history &lt;数字&gt;</code>\n` +
                `<code>${mainPrefix}pmc set history -1</code> — 禁用此规则\n\n` +
                `说明：用户历史消息数 ≥ 指定值时自动通过验证`
              );
              break;
            }
            set(K.HISTORY_COUNT, n);
            await edit(
              n > 0
                ? `✅ 聊天记录过白：历史消息数 ≥ <b>${n}</b> 条时自动通过`
                : `❌ 聊天记录过白：已禁用`
            );
            break;
          }

          // ── 自动过白规则：共同群 ───────────────────────────────────────
          case "groups": {
            const n = parseInt(args[2] ?? "");
            if (isNaN(n) || n < -1 || n > 10000) {
              await edit(
                `当前设置：${cfg.groupsInCommon() > 0 ? cfg.groupsInCommon() + " 个" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set groups &lt;数字&gt;</code>\n` +
                `<code>${mainPrefix}pmc set groups -1</code> — 禁用此规则\n\n` +
                `说明：与用户共同所在的群 ≥ 指定值时自动通过验证`
              );
              break;
            }
            set(K.GROUPS_IN_COMMON, n);
            await edit(
              n > 0
                ? `✅ 共同群过白：共同群数 ≥ <b>${n}</b> 个时自动通过`
                : `❌ 共同群过白：已禁用`
            );
            break;
          }

          // ── 无共同群拒绝 ─────────────────────────────────────────────
          case "nogroup": {
            const v = args[2]?.toLowerCase();
            if (!v || !["on", "off"].includes(v)) {
              await edit(
                `当前设置：${cfg.noGroupReject() ? "✅ 启用" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set nogroup on/off</code>\n\n` +
                `说明：启用后，没有共同群的陌生人私聊将收到拒绝回复，随后等同验证失败，按失败动作开关处置（屏蔽/举报/双方删除/静音/归档），不走验证`
              );
              break;
            }
            setPolicy(v === "on" ? "no_common_group" : "normal");
            await edit(`拦截强度：<b>${POLICY_LABEL[cfg.policy()]}</b>（兼容旧命令 nogroup ${v} 已映射）`);
            break;
          }

          // ── 不接受 bot 私聊 ─────────────────────────────────────────────
          case "reject-bot": case "reject_bot": case "bot": {
            const v = args[2]?.toLowerCase();
            if (!v || !["on", "off"].includes(v)) {
              await edit(
                `当前设置：${cfg.rejectBot() ? "✅ 启用" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set reject-bot on/off</code>\n\n` +
                `说明：启用后，bot 类型用户私聊将收到拒绝回复，随后被举报并拉黑；验证只针对人类账号，bot 不进白名单/已验证，有我方历史消息的常用 bot 仅放行不加白`
              );
              break;
            }
            set(K.REJECT_BOT, v === "on");
            await edit(`✅ 不接受bot私聊：${v === "on" ? "✅ 已启用" : "❌ 已禁用"}`);
            break;
          }

          // ── 有历史对话加白 ───────────────────────────────────────────────
          case "history-wl": case "history_wl": {
            const v = args[2]?.toLowerCase();
            if (!v || !["on", "off"].includes(v)) {
              await edit(
                `当前设置：${cfg.historyWhitelist() ? "✅ 启用" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set history-wl on/off</code>\n\n` +
                `说明：启用后，历史对话中存在我方发出的消息（主动发过/聊过）的用户自动加入白名单放行`
              );
              break;
            }
            set(K.HISTORY_WL, v === "on");
            await edit(`✅ 历史对话加白：${v === "on" ? "✅ 已启用" : "❌ 已禁用"}`);
            break;
          }

          // ── 禅模式 ───────────────────────────────────────────────────────
          case "zen": {
            const v = args[2]?.toLowerCase();
            if (!v || !["on", "off"].includes(v)) {
              await edit(
                `当前设置：${cfg.zen() ? "🧘 启用" : "❌ 禁用"}\n\n` +
                `用法：<code>${mainPrefix}pmc set zen on/off</code>\n\n` +
                `说明：禅模式优先级最高，覆盖白名单等全部规则，所有私聊静音归档并回复`
              );
              break;
            }
            setPolicy(v === "on" ? "reject_all" : "normal");
            await edit(`拦截强度：<b>${POLICY_LABEL[cfg.policy()]}</b>（兼容旧命令 zen ${v} 已映射）`);
            break;
          }

          // ── 自动过白规则：关键词白名单 ─────────────────────────────────
          case "wl-words": case "wl_words": {
            const words = args.slice(2).filter(Boolean).slice(0, 100).map(w => w.slice(0, 64));
            if (!words.length) {
              const current = cfg.wlWords();
              await edit(
                `当前白名单关键词：${current.length > 0 ? current.map(w => codeTag(w)).join(" ") : "（无）"}\n\n` +
                `用法：<code>${mainPrefix}pmc set wl-words &lt;关键词1&gt; &lt;关键词2&gt; …</code>\n` +
                `<code>${mainPrefix}pmc set wl-words none</code> — 清空\n\n` +
                `说明：消息包含这些关键词时自动通过验证`
              );
              break;
            }
            if (words.some(w => w.toLowerCase() === "none")) {
              set(K.WL_WORDS, []);
              await edit("✅ 白名单关键词已清空");
              break;
            }
            set(K.WL_WORDS, words);
            await edit(`✅ 白名单关键词已设置：${words.map(w => codeTag(w)).join(" ")}`);
            break;
          }

          // ── 自动过白规则：关键词黑名单 ─────────────────────────────────
          case "bl-words": case "bl_words": {
            const words = args.slice(2).filter(Boolean).slice(0, 100).map(w => w.slice(0, 64));
            if (!words.length) {
              const current = cfg.blWords();
              await edit(
                `当前黑名单关键词：${current.length > 0 ? current.map(w => codeTag(w)).join(" ") : "（无）"}\n\n` +
                `用法：<code>${mainPrefix}pmc set bl-words &lt;关键词1&gt; &lt;关键词2&gt; …</code>\n` +
                `<code>${mainPrefix}pmc set bl-words none</code> — 清空\n\n` +
                `说明：消息包含这些关键词时自动拦截并执行失败操作`
              );
              break;
            }
            if (words.some(w => w.toLowerCase() === "none")) {
              set(K.BL_WORDS, []);
              await edit("✅ 黑名单关键词已清空");
              break;
            }
            set(K.BL_WORDS, words);
            await edit(`✅ 黑名单关键词已设置：${words.map(w => codeTag(w)).join(" ")}`);
            break;
          }

          // ── 自动过白规则：Premium 用户策略 ────────────────────────────
          case "premium": {
            const strategy = args[2]?.toLowerCase() as PremiumStrategy | undefined;
            if (!strategy || !PREMIUM_STRATEGIES.includes(strategy)) {
              const current = cfg.premium();
              await edit(
                `当前策略：<b>${PREMIUM_LABEL[current]}</b>\n\n` +
                `用法：<code>${mainPrefix}pmc set premium &lt;策略&gt;</code>\n\n` +
                `可用策略：\n` +
                `<code>allow</code> — Premium 用户自动通过\n` +
                `<code>ban</code>   — Premium 用户自动拦截\n` +
                `<code>only</code>  — 仅允许 Premium 用户（非 Premium 用户自动拦截）\n` +
                `<code>none</code>  — 不做特殊处理（默认）`
              );
              break;
            }
            set(K.PREMIUM, strategy);
            await edit(`✅ Premium 用户策略：<b>${PREMIUM_LABEL[strategy]}</b>`);
            break;
          }

          // ── 自动过白规则：无头像 / 无用户名用户策略 ───────────────────
          case "noavatar": case "no-avatar": case "nophoto":
          case "nousername": case "no-username": {
            const isAvatar = param !== "nousername" && param !== "no-username";
            const kind = isAvatar ? "无头像" : "无用户名";
            const labels = isAvatar ? NO_AVATAR_LABEL : NO_USERNAME_LABEL;
            const strategy = args[2]?.toLowerCase() as ProfileStrategy | undefined;
            if (!strategy || !PROFILE_STRATEGIES.includes(strategy)) {
              const current = isAvatar ? cfg.noAvatar() : cfg.noUsername();
              await edit(
                `当前策略：<b>${labels[current]}</b>\n\n` +
                `用法：<code>${mainPrefix}pmc set ${isAvatar ? "noavatar" : "nousername"} &lt;策略&gt;</code>\n\n` +
                `可用策略：\n` +
                `<code>none</code>   — 不做特殊处理（默认）\n` +
                `<code>allow</code>  — ${kind}用户自动通过\n` +
                `<code>verify</code> — ${kind}用户强制验证（验证总开关关也发题）\n` +
                `<code>ban</code>    — ${kind}用户回复拒绝后举报拉黑\n\n` +
                `说明：独立配置，紧随 Premium 策略判定、同级处置；拒绝拉黑等同验证失败走失败动作链（举报→拉黑→双方删除按开关）；无头像与无用户名两项同命中取最严（ban &gt; verify &gt; allow）；已凭白名单/已验证/历史对话等放行者不受影响`
              );
              break;
            }
            set(isAvatar ? K.NO_AVATAR : K.NO_USERNAME, strategy);
            await edit(`✅ ${kind}用户策略：<b>${labels[strategy]}</b>`);
            break;
          }

          // ── 已废弃参数友好提示 ───────────────────────────────────────────
          case "ext-timeout": case "exttimeout":
            await edit(`❌ ext-timeout 已移除，请使用 <code>${mainPrefix}pmc set time</code>`);
            break;
          case "google-url": case "googleurl":
          case "cf-url":     case "cfurl":
          case "google-port": case "googleport":
          case "cf-port":    case "cfport":
          case "google-secret": case "googlesecret":
          case "cf-secret":  case "cfsecret":
          case "webhook-secret": case "webhooksecret":
          case "url":
            await edit("❌ Google / Cloudflare 验证功能已移除，此参数无效。");
            break;

          default:
            await edit(
              `❌ 未知三级命令：${codeTag(param)}\n\n` +
              `验证：<code>time</code>、<code>tries</code>、<code>prompt</code>、<code>fail</code>、<code>pass</code>\n` +
              `规则：<code>initiative</code>、<code>history</code>、<code>groups</code>、<code>wl-words</code>、<code>bl-words</code>、<code>premium</code>、<code>noavatar</code>、<code>nousername</code>、<code>nogroup</code>\n\n` +
              ``
            );
        }
        break;
      }

      // ╔══════════════════════════════════════════╗
      // ║  白名单快捷命令  (.pmc add / .pmc del)   ║
      // ╚══════════════════════════════════════════╝

      case "add": {
        // 二级命令 add：快捷白名单添加（等同 .pmc wl add）
        let tid: number | null = null;
        if (message.replyTo?.replyToMsgId) {
          try {
            const r = await safeGetMessages(client, message.peerId, { ids: [message.replyTo.replyToMsgId] });
            if (r[0]?.senderId) tid = Number(r[0].senderId);
          } catch {}
        }
        if (!tid && args[1]) tid = await resolveUser(client, args[1]);
        if (!tid || tid <= 0) {
          await edit(
            `❌ 用法：<code>${mainPrefix}pmc add &lt;ID/@user&gt;</code> 或回复对方消息\n\n` +
            `请提供有效的用户 ID 或用户名。`
          );
          break;
        }
        if (await isBot(client, tid)) { await edit("❌ 无法将机器人加入白名单"); break; }
        wl.add(tid);
        const name = await getDisplayName(client, tid);
        await edit(`✅ ${userLink(tid, name)} 已加入白名单`);
        break;
      }

      case "del": {
        // 二级命令 del：快捷白名单移除（等同 .pmc wl del）
        if (!args[1]) {
          await edit(`❌ 用法：<code>${mainPrefix}pmc del &lt;ID/@user&gt;</code>`);
          break;
        }
        const tid = await resolveUser(client, args[1]);
        if (!tid || tid <= 0) { await edit("❌ 无法解析目标用户"); break; }
        wl.del(tid);
        const delName = await getDisplayName(client, tid);
        await edit(`✅ ${userLink(tid, delName)} 已从白名单移除`);
        break;
      }

      // ╔══════════════════════════════╗
      // ║  白名单  (.pmc wl …)         ║
      // ╚══════════════════════════════╝

      case "wl":
      case "whitelist": {
        const sub = args[1]?.toLowerCase();

        // wl（无子命令）：列出白名单
        if (!sub) {
          const list = cfg.whitelist();
          if (!list.length) { await edit("📋 <b>白名单为空</b>"); break; }
          const rows: string[] = [];
          for (const id of list.slice(-100)) {
            if (await isBot(client, id)) continue;
            const name     = await getDisplayName(client, id);
            rows.push(`• ${userLink(id, name)}`);
          }
          if (!rows.length) { await edit("📋 <b>白名单为空</b>"); break; }
          await edit(`📋 <b>白名单 (${rows.length})</b>\n\n${rows.join("\n")}`);
          break;
        }

        // wl add
        if (sub === "add") {
          let tid: number | null = null;
          if (message.replyTo?.replyToMsgId) {
            try {
              const r = await safeGetMessages(client, message.peerId, { ids: [message.replyTo.replyToMsgId] });
              if (r[0]?.senderId) tid = Number(r[0].senderId);
            } catch {}
          }
          if (!tid && args[2]) tid = await resolveUser(client, args[2]);
          if (!tid || tid <= 0) { await edit("❌ 请提供有效的用户 ID / 用户名，或回复用户消息"); break; }
          if (await isBot(client, tid)) { await edit("❌ 无法将机器人加入白名单"); break; }
          wl.add(tid);
          const name = await getDisplayName(client, tid);
          await edit(`✅ ${userLink(tid, name)} 已加入白名单`);
          break;
        }

        // wl del
        if (sub === "del") {
          if (args[2]?.toLowerCase() === "all") {
            wl.clear();
            await edit("✅ 白名单已清空");
            break;
          }
          if (!args[2]) { await edit(`❌ 用法：<code>${mainPrefix}pmc wl del &lt;ID/@user&gt;</code> 或 <code>del all</code>`); break; }
          const tid = await resolveUser(client, args[2]);
          if (!tid || tid <= 0) { await edit("❌ 无法解析目标用户"); break; }
          wl.del(tid);
          const delName = await getDisplayName(client, tid);
          await edit(`✅ ${userLink(tid, delName)} 已从白名单移除`);
          break;
        }

        // wl pass
        if (sub === "pass") {
          if (!args[2]) { await edit(`❌ 用法：<code>${mainPrefix}pmc wl pass &lt;ID/@user&gt;</code>`); break; }
          const tid = await resolveUser(client, args[2]);
          if (!tid || tid <= 0) { await edit("❌ 无法解析目标用户"); break; }
          if (await isBot(client, tid)) { await edit("❌ 验证只针对人类账号，无法将机器人标记通过"); break; }
          const st = removeCaptchaState(tid);
          if (st) await cleanupCaptchaMessages(client, tid, st);
          wl.add(tid);
          const name = await getDisplayName(client, tid);
          rec.addVerified(tid, name, usernameCache.get(tid));
          rec.delFailed(tid);
          await edit(`✅ ${userLink(tid, name)} 已手动通过验证并加入白名单`);
          break;
        }

        await edit(
          `❌ 未知子命令：${codeTag(sub)}\n\n` +
          `可用：\n` +
          `<code>${mainPrefix}pmc add &lt;ID/@user&gt;</code>    — 快捷加入白名单\n` +
          `<code>${mainPrefix}pmc del &lt;ID/@user&gt;</code>    — 快捷移除白名单\n` +
          `<code>${mainPrefix}pmc wl</code>                  — 查看白名单\n` +
          `<code>${mainPrefix}pmc wl add &lt;ID/@user&gt;</code> — 加入白名单\n` +
          `<code>${mainPrefix}pmc wl del &lt;ID/@user&gt;</code> — 移除用户\n` +
          `<code>${mainPrefix}pmc wl del all</code>          — 清空白名单\n` +
          `<code>${mainPrefix}pmc wl pass &lt;ID/@user&gt;</code>— 手动标记通过\n\n` +
          ``
        );
        break;
      }

      // ╔══════════════════════════════╗
      // ║  验证记录  (.pmc record …)   ║
      // ╚══════════════════════════════╝

      case "record": {
        const sub  = args[1]?.toLowerCase();
        const sub2 = args[2]?.toLowerCase();
        const sub3 = args[3]?.toLowerCase();

        const rLbl: Record<FailedRecord["reason"], string> = {
          timeout:   "⏰ 超时",
          max_tries: "❌ 次数耗尽",
          auto_block: "🚫 自动拦截"
        };

        // record（无子命令）：摘要
        if (!sub) {
          purgeBotRecords();
          const vList = cfg.verified().filter(r => !knownBot(Number(r.id)));
          const fList = cfg.failed();
          await edit(
            `📋 <b>验证记录摘要</b>\n\n` +
            `✅ 通过：<b>${vList.length}</b> 人\n` +
            `❌ 失败：<b>${fList.length}</b> 人\n\n` +
            `<code>${mainPrefix}pmc record verified</code> — 查看通过列表\n` +
            `<code>${mainPrefix}pmc record failed</code>   — 查看失败列表`
          );
          break;
        }

        // record del <verified/failed> [&lt;ID&gt;/all]
        if (sub === "del") {
          const target = sub2;
          if (target !== "verified" && target !== "failed") {
            await edit(`❌ 用法：<code>${mainPrefix}pmc record del verified/failed [&lt;ID&gt;/all]</code>`);
            break;
          }
          const isV = target === "verified";
          if (!sub3 || sub3 === "all") {
            if (sub3 === "all") {
              // 清空失败记录（黑名单）时其中 bot 登记 24 小时主动豁免，
              // 解除屏蔽后回复不被再次拦截；人类仍按原验证逻辑
              let exemptedBots = 0;
              if (!isV) {
                for (const r of cfg.failed()) {
                  const fid = Number(r.id);
                  if (fid > 0 && (knownBot(fid) || await isBot(client, fid).catch(() => false))) {
                    markInitiatedBot(fid); exemptedBots++;
                  }
                }
              }
              isV ? rec.clearVerified() : rec.clearFailed();
              await edit(`✅ 所有${isV ? "通过" : "失败"}记录已清空` +
                (exemptedBots ? `\n其中 ${exemptedBots} 个 bot 已登记 24 小时主动豁免（解除屏蔽后回复不拦截；面板解除时另静音归档），人类账号仍按原验证逻辑` : ""));
            } else {
              await edit(`❌ 用法：<code>${mainPrefix}pmc record del ${htmlEscape(target)} &lt;ID&gt;/all</code>`);
            }
            break;
          }
          const delId = parseInt(sub3);
          if (isNaN(delId) || delId <= 0) {
            await edit(`❌ 无效 ID：${codeTag(sub3)}`);
            break;
          }
          let exemptNote = "";
          if (!isV && (knownBot(delId) || await isBot(client, delId).catch(() => false))) {
            markInitiatedBot(delId);
            exemptNote = `\n该 bot 已登记 24 小时主动豁免（解除屏蔽后回复不拦截；面板解除时另静音归档）`;
          }
          isV ? rec.delVerified(delId) : rec.delFailed(delId);
          await edit(`✅ 用户 <a href="tg://user?id=${attrEscape(delId)}">${htmlEscape(delId)}</a> 的${isV ? "通过" : "失败"}记录已删除${exemptNote}`);
          break;
        }

        // record verified（白名单用户不在此显示）
        if (sub === "verified") {
          const list = cfg.verified();
          if (!list.length) { await edit("📋 <b>验证通过记录为空</b>"); break; }
          const wlSet = new Set(cfg.whitelist());
          const rows: string[] = [];
          for (const r of list.slice(-100)) {
            if (wlSet.has(r.id)) continue;           // 白名单优先级更高，不重复显示
            if (await isBot(client, r.id)) continue;
            if (r.username) usernameCache.set(r.id, r.username);
            const name = await getDisplayName(client, r.id).catch(() => r.name);
            rows.push(`• ${userLink(r.id, name)}\n  <i>${htmlEscape(fmtTime(r.time))}</i>`);
          }
          if (!rows.length) { await edit("📋 <b>验证通过记录为空</b>"); break; }
          await edit(`✅ <b>验证通过 (${rows.length})</b>\n\n${rows.join("\n\n")}`);
          break;
        }

        // record failed（白名单/已验证通过的用户不在此显示）
        if (sub === "failed") {
          const list = cfg.failed();
          if (!list.length) { await edit("📋 <b>验证失败记录为空</b>"); break; }
          const wlSet       = new Set(cfg.whitelist());
          const verifiedSet = new Set(cfg.verified().map(v => v.id));
          const rows: string[] = [];
          for (const r of list.slice(-100)) {
            if (wlSet.has(r.id))       continue;    // 白名单优先级最高
            if (verifiedSet.has(r.id)) continue;    // 已通过验证，优先级高于失败
            if (await isBot(client, r.id)) continue;
            if (r.username) usernameCache.set(r.id, r.username);
            const name = await getDisplayName(client, r.id).catch(() => r.name);
            rows.push(`• ${userLink(r.id, name)} — ${htmlEscape(rLbl[r.reason])}\n  <i>${htmlEscape(fmtTime(r.time))}</i>`);
          }
          if (!rows.length) { await edit("📋 <b>验证失败记录为空</b>"); break; }
          await edit(`❌ <b>验证失败 (${rows.length})</b>\n\n${rows.join("\n\n")}`);
          break;
        }

        await edit(
          `❌ 未知子命令：${codeTag(sub)}\n\n` +
          `可用：\n` +
          `<code>${mainPrefix}pmc record</code>                            — 摘要\n` +
          `<code>${mainPrefix}pmc record verified</code>                  — 通过列表\n` +
          `<code>${mainPrefix}pmc record failed</code>                    — 失败列表\n` +
          `<code>${mainPrefix}pmc record del verified &lt;ID&gt;/all</code> — 删除通过记录\n` +
          `<code>${mainPrefix}pmc record del failed &lt;ID&gt;/all</code>   — 删除失败记录\n\n` +
          ``
        );
        break;
      }

      // ╔══════════════════════════════╗
      // ║  未知命令                    ║
      // ╚══════════════════════════════╝

      default:
        await edit(
          `❌ 未知命令：${codeTag(command)}

` +
          `可用命令：<code>${mainPrefix}pmc</code> / <code>${mainPrefix}pmcaptcha</code>`
        );
    }
  } catch (e) {
    log(LogLevel.ERROR, "Command error", e);
    try { await edit(`❌ 命令执行失败: ${htmlEscape(e)}`); } catch {}
  }
};

// ─── 插件注册 ─────────────────────────────────────────────────────────────────

/** .pmc 是 .pmcaptcha 的别名，两者共享同一处理函数 */
const pmc = pmcaptcha;

class PMCaptchaPlugin extends Plugin {
  setup(context: PluginRuntimeContext): void {
    runtimeLifecycle = context.lifecycle;
    runtimeGeneration = context.generation;
    // 启动后批量解析并清理白名单/已验证里的历史 bot 记录（验证只针对人类账号）
    context.lifecycle.setTimeout(() => {
      void context.lifecycle.runTask(async () => {
        if (!(await waitDb())) return;
        try {
          const client = await getGlobalClient();
          await resolveAndPurgeBotRecords(client);
          await seedAndHealInitiatedBots(client);
        } catch (e) { log(LogLevel.WARN, "bot record purge on setup failed", e); }
      });
    }, 3000, { label: "pmcaptcha-bot-purge" });
    context.lifecycle.trackDisposable(() => {
      drainCaptchaStates();
      if (runtimeGeneration === context.generation) {
        runtimeLifecycle = null;
        runtimeGeneration = 0;
      }
    }, { label: "pmcaptcha-state-drain" });
  }

  cleanup(): void {
    drainCaptchaStates();
    runtimeLifecycle = null;
    runtimeGeneration = 0;
    inputPeerCache.clear();
  }

  name        = "pmcaptcha";
  description = (): string => helpText();
  cmdHandlers = { pmc, pmcaptcha };
  listenMessageHandler = messageListener;

  // Panel Settings Adapter：全部功能可视化（开关 / 判断框 / 选择 / 词表）
  panelAdapter: PanelSettingsAdapter = {
    id: "pmcaptcha",
    title: "pmcaptcha 私聊验证",
    description: "四层：放行 / 拦截策略（正常验证·无共同群拒绝·全部拒绝）/ 验证（表情·算数）/ 处置（失败动作五开关）；防爆破走工作台队列限速",
    category: "插件配置",
    getSchema: (): PanelSettingField[] => [
      { key: K.ENABLED, label: "启用插件", type: "boolean", description: "关闭时验证设置保留，下次启用自动恢复" },
      { key: "pm_log_users", label: "最近私聊日志", type: "user-list", userListReadonly: true, userListAvatarCheck: true, userListCountUnit: "条", description: "最近私聊记录：头像 / 昵称 / 用户名 / ID / 时间 / 处置结果；无头像显示 Musegram 图标；点刷新实时拉取并强制检测无头像成员头像（绕过失败缓存重试，回报检测/命中/仍缺失数）" },
      { key: "section_pass", label: "放行层", type: "section", description: "白名单 / 已验证 / 主动启动 bot 24 小时豁免 / 历史对话自动加白，命中直接放行；全部拒绝档下本层失效（bot 豁免不变）" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "whitelist_users", label: "白名单列表", type: "user-list", userListClearable: true, userListAvatarCheck: true, userListClearHint: "白名单与已验证记录将全部删除，这些用户下次私聊需重新走验证。", description: "白名单与已验证用户合并显示（标注来源，仅人类账号，bot 记录自动清理）：头像 / 昵称 / 用户名 / ID / 时间 / 来源；无头像显示 Musegram 图标；点刷新实时探测账号状态（是否已被屏蔽/已注销/用户名变更）并强制检测无头像成员头像，回报检测/变化数，点 × 移除同时删白名单与已验证记录，一键清空同口径批量删除，下次私聊重新走验证" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.INITIATIVE, label: "主动发出的消息加白", type: "boolean", description: "我方主动发出消息时，人类账号对方自动加入白名单放行（bot 不加白）" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.HISTORY_WL, label: "有历史对话加白", type: "boolean", description: "历史对话中存在我方发出的消息（主动发过/聊过）时，人类账号自动加入白名单放行（bot 仅放行不加白）" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.HISTORY_COUNT, label: "聊天记录过白阈值", type: "number", min: -1, max: 1000, default: -1, description: "历史消息数达到该值自动通过；-1 = 禁用" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.GROUPS_IN_COMMON, label: "共同群过白阈值", type: "number", min: -1, max: 10000, default: -1, description: "共同群达到该值自动通过；-1 = 禁用" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.WL_WORDS, label: "白名单关键词", type: "tag-list", tagPlaceholder: "添加关键词", description: "首条消息包含任一关键词自动通过" },
      { key: "section_policy", label: "拦截策略层", type: "section", description: "拦截强度三档：正常验证 / 无共同群拒绝 / 全部拒绝（原禅模式，含白名单）；防爆破独立开关，超阈值期间临时全部拒绝接管并经工作台队列限速批量处置" },
      { key: K.POLICY, label: "拦截强度", type: "select", description: "正常验证：陌生人走验证层；无共同群拒绝：无共同群陌生人回复拒绝后按失败动作处置，有共同群走验证；全部拒绝：原禅模式，覆盖白名单等全部放行规则（bot 豁免不变），静音归档并回复，离开该档清零计数", options: [
        { value: "normal", label: "正常验证" },
        { value: "no_common_group", label: "无共同群拒绝" },
        { value: "reject_all", label: "全部拒绝（禅模式）" },
      ] },
      { collapseWhen: [{ key: K.POLICY, equals: "normal" }, { key: K.POLICY, equals: "no_common_group" }], key: K.ZEN_ESCALATION, label: "全部拒绝计数升级", type: "boolean", description: "仅全部拒绝档生效：按用户累计自动回复条数，超过警告阈值发警告，超过拉黑阈值举报骚扰并拉黑并提示" },
      { collapseWhen: [{ key: K.POLICY, equals: "normal" }, { key: K.POLICY, equals: "no_common_group" }, { key: K.ZEN_ESCALATION, equals: false }], key: K.ZEN_WARN_AFTER, label: "全部拒绝警告阈值（条）", type: "number", min: 1, max: 1000, default: 10, description: "自动回复超过该条数发出警告" },
      { collapseWhen: [{ key: K.POLICY, equals: "normal" }, { key: K.POLICY, equals: "no_common_group" }, { key: K.ZEN_ESCALATION, equals: false }], key: K.ZEN_BLOCK_AFTER, label: "全部拒绝拉黑阈值（条）", type: "number", min: 2, max: 1000, default: 20, description: "自动回复超过该条数举报骚扰并拉黑；必须大于警告阈值" },
      { collapseWhen: [{ key: K.POLICY, equals: "normal" }, { key: K.POLICY, equals: "no_common_group" }, { key: K.ZEN_ESCALATION, equals: false }], key: K.ZEN_RESET_HOURS, label: "全部拒绝计数重置（小时）", type: "number", min: 0, max: 8760, default: 24, description: "无新消息超过该时长计数重置；0 = 不自动重置" },
      { collapseWhen: [{ key: K.POLICY, equals: "normal" }, { key: K.POLICY, equals: "no_common_group" }], key: "zen_reset_counts", label: "立即清零全部拒绝计数", type: "boolean", description: "打开即清零全部用户计数并自动复位" },
      { key: K.ZEN_ANTIBURST, label: "防爆破", type: "boolean", description: "独立开关：30 秒内私聊用户数达到触发起点时临时全部拒绝接管，逐一归档→举报→拉黑→双方删除，经工作台 long 道队列串行限速（面板工作台可见/可取消），遇 FLOOD_WAIT 全局闸门等待不丢任务" },
      { disabledWhen: { key: K.ZEN_ANTIBURST, equals: false, hint: "防爆破未开启，此功能临时失效" }, collapseWhen: { key: K.ZEN_ANTIBURST, equals: false }, key: K.ZEN_ANTIBURST_AT, label: "防爆破触发起点（30 秒内用户数）", type: "number", min: 100, max: 10000, default: 100, description: "30 秒内同时私聊的不同用户数达到该值触发防爆破；最低 100" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.REJECT_BOT, label: "不接受bot私聊", type: "boolean", description: "bot 类型用户私聊回复拒绝后举报并拉黑；验证只针对人类账号，bot 不进白名单/已验证；我方主动启动或解除黑名单的 bot 获 24 小时主动豁免（到期恢复判定，我方再发消息刷新），仅放行不加白" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.BL_WORDS, label: "黑名单关键词", type: "tag-list", tagPlaceholder: "添加关键词", description: "首条消息包含任一关键词自动拦截并执行失败动作" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.PREMIUM, label: "Premium 用户策略", type: "select", description: "对 Telegram Premium 用户的判断方式", options: [
        { value: "none", label: "无（不做特殊处理）" },
        { value: "allow", label: "允许（Premium 自动通过）" },
        { value: "ban", label: "封禁（拒绝 Premium）" },
        { value: "only", label: "仅限（仅允许 Premium）" },
      ] },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.NO_AVATAR, label: "无头像用户策略", type: "select", description: "对无头像人类账号的处置（独立配置，紧随 Premium 策略判定、同级处置；拒绝拉黑等同验证失败走失败动作链含双方删除；与无用户名同命中取最严 ban > verify > allow；已凭白名单/已验证/历史对话等放行者不受影响）", options: [
        { value: "none", label: "无（不做特殊处理）" },
        { value: "allow", label: "放行（无头像自动通过）" },
        { value: "verify", label: "验证（无头像强制验证）" },
        { value: "ban", label: "拒绝拉黑（拒绝无头像）" },
      ] },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.NO_USERNAME, label: "无用户名用户策略", type: "select", description: "对无用户名人类账号的处置（独立配置，口径同无头像；拒绝拉黑等同验证失败走失败动作链含双方删除；主用户名或收藏用户名任一存在即算有用户名）", options: [
        { value: "none", label: "无（不做特殊处理）" },
        { value: "allow", label: "放行（无用户名自动通过）" },
        { value: "verify", label: "验证（无用户名强制验证）" },
        { value: "ban", label: "拒绝拉黑（拒绝无用户名）" },
      ] },
      { key: "section_captcha", label: "验证层", type: "section", description: "只留表情 / 算数题型与超时、次数；直接拒绝已并入拦截策略层" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.CAP_ENABLED, label: "启用验证", type: "boolean", description: "陌生人私聊时发送验证题" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.CAP_MODE, label: "验证方式", type: "select", description: "表情、个位算数两种", options: [
        { value: CaptchaMode.EMOJI, label: "表情验证（任意贴纸或表情 emoji）" },
        { value: CaptchaMode.MATH, label: "个位算数（两个一位数加/减/乘）" },
      ] },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, collapseWhen: { key: K.CAP_ENABLED, equals: false }, key: K.CAP_TIMEOUT, label: "验证超时（秒）", type: "number", min: 0, max: 86400, default: 30, description: "0 = 不限时" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, collapseWhen: { key: K.CAP_ENABLED, equals: false }, key: K.CAP_TRIES, label: "最大尝试次数", type: "number", min: 0, max: 100, default: 3, description: "0 = 不限次数" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: K.CAP_PROMPT, label: "自定义验证提示", type: "textarea", description: "留空恢复默认；{question} 为题目/表情验证提示占位符" },
      { key: "section_actions", label: "处置层", type: "section", description: "验证失败动作五开关独立配置；通过动作与黑名单列表" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "fail_block", label: "失败动作：屏蔽", type: "boolean", description: "验证失败/超时后屏蔽用户" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "fail_report", label: "失败动作：举报", type: "boolean", description: "举报陌生人骚扰诈骗（固定顺序：举报→拉黑→删对话）" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "fail_delete", label: "失败动作：删除对话", type: "boolean", description: "双方删除全部消息并完全删除对话框" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "fail_mute", label: "失败动作：永久静音", type: "boolean", description: "默认已静音，此开关为额外确认执行" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "fail_archive", label: "失败动作：归档", type: "boolean", description: "默认已归档，此开关为额外确认执行" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "pass_unmute", label: "通过动作：取消静音", type: "boolean", description: "验证通过后取消静音" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "pass_unarchive", label: "通过动作：取消归档", type: "boolean", description: "验证通过后取消归档" },
      { disabledWhen: { key: K.POLICY, equals: "reject_all", hint: "全部拒绝档开启中，此功能临时失效" }, key: "pass_wl", label: "通过动作：加入白名单", type: "boolean", description: "验证通过后加入白名单，下次免验证" },
      { key: "blacklist_users", label: "黑名单列表", type: "user-list", userListClearable: true, userListAvatarCheck: true, userListClearHint: "黑名单记录将全部删除，并逐个解除拉黑（限流时排队等待，不丢）；其中 bot 自动获 24 小时主动豁免并静音归档，回复不被再次拦截；人类账号解除后再次私聊仍按原验证逻辑。", description: "被拦截/拉黑用户（bot 账号标注 bot 并保留拉黑）：头像 / 昵称 / 用户名 / ID / 时间 / 原因；无头像显示 Musegram 图标；点刷新实时拉取 Telegram 被屏蔽用户列表与本地合并核对（标注已屏蔽/实际未屏蔽/已注销，Telegram 已屏蔽但本地无记录的合并显示）并强制检测头像，点 × 移除并解除拉黑，一键清空同口径批量执行；解除黑名单的 bot 自动获 24 小时主动豁免并静音归档（回复不被再次拦截形成循环），人类账号仍按原验证逻辑；刷新发现外部已解除屏蔽的 bot 同样豁免静音归档" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      await waitDb();
      // 白名单可视化列表：头像/昵称/用户名/ID/最早私聊时间（加白时间）
      // 头像下载小图转 data URL（内存缓存 1 小时）；无头像前端显示 Musegram 官方图标。
      // 时间：加白记录优先；旧白名单无记录时查最早一条私聊消息时间并回填保存。
      // 列表数据：先用持久缓存/既有记录组装，后台批量解析最多等 2.5 秒，
      // 超时先返回已有数据（解析继续在后台跑，下次刷新即补齐），面板不卡。
      loadUserInfoCache();
      // 白名单与已验证是两份独立放行名单，面板合并显示并标注来源；
      // 只显示白名单时，已验证用户删不掉、删了也仍放行（测试无效的根因）
      let wlOnlyIds = cfg.whitelist().filter(id => id > 0);
      let verifiedById = new Map(cfg.verified().filter((r: any) => Number(r?.id) > 0).map((r: any) => [Number(r.id), r]));
      let wlIds = [...new Set([...wlOnlyIds, ...verifiedById.keys()])].slice(-500);
      let addedById = new Map(cfg.wlAdded().filter(r => r && Number(r.id) > 0).map(r => [Number(r.id), r.time]));
      const pmLogEntries = cfg.pmLog().filter(r => r && Number(r.id) > 0).slice(-50).reverse()
        .map(r => ({ id: Number(r.id), name: r.name, username: r.username, time: r.time, result: r.result }));
      const failReasonLabel: Record<string, string> = {
        auto_block: "自动拦截拉黑", max_tries: "验证失败拉黑", timeout: "验证超时拉黑",
      };
      const blacklistEntries = cfg.failed().filter(r => r && Number(r.id) > 0).slice(-500).reverse()
        .map(r => {
          const base = failReasonLabel[r.reason] || r.reason || "已拦截";
          // bot 标注：已确认 bot 的黑名单记录保留拉黑，仅在列表标注类型
          const result = userInfoCache.get(Number(r.id))?.bot === true ? `${base} · bot` : base;
          return { id: Number(r.id), name: r.name, username: r.username, time: r.time, result };
        });
      // 面板点刷新强制头像检测：setValues 的 __avatar_refresh 标记在此消费，
      // 对该列表无头像成员绕过负缓存重试，统计随 values 返回前端 toast。
      const forceReq = pendingAvatarForce && Date.now() - pendingAvatarForce.at < 60000
        ? pendingAvatarForce : null;
      pendingAvatarForce = null;
      const forceFieldIds = !forceReq ? []
        : forceReq.field === "whitelist_users" ? wlIds
        : forceReq.field === "pm_log_users" ? pmLogEntries.map(e => e.id)
        : blacklistEntries.map(e => e.id);
      const forceMissingBefore = [...new Set(forceFieldIds)]
        .filter(id => id > 0 && !avatarHasFreshAvatar(id));
      let avatarStats: AvatarCheckStats | null = null;
      let realtimeStats: RealtimeProbeStats | null = null;
      let client: TelegramClient | null = null;
      try { client = await getGlobalClient(); } catch {}
      if (client) {
        const allIds = [...wlIds, ...pmLogEntries.map(e => e.id), ...blacklistEntries.map(e => e.id)];
        if (forceReq) {
          realtimeStats = await withTimeout(
            probeRealtimeStatus(client, forceReq.field, wlIds, blacklistEntries.map(e => e.id)),
            30000, null);
        }
        const wlMissingTime = wlOnlyIds.filter(id => !addedById.get(id));
        if (forceReq) {
          avatarStats = await withTimeout(
            refreshUserListData(client, allIds, wlMissingTime,
              { field: forceReq.field, ids: forceFieldIds }),
            75000, null);
          if (!avatarStats && lastAvatarCheckStats &&
              lastAvatarCheckStats.field === forceReq.field &&
              lastAvatarCheckStats.at >= forceReq.at) {
            const { at: _at, ...rest } = lastAvatarCheckStats;
            avatarStats = rest;
          }
          if (!avatarStats) {
            // 极端超时兜底：按当前缓存实数回报，未完的算 pending，不假装检测完
            const hitNow = forceMissingBefore.filter(id => avatarHasFreshAvatar(id)).length;
            avatarStats = {
              field: forceReq.field, checked: forceMissingBefore.length, hit: hitNow,
              missing: 0, pending: forceMissingBefore.length - hitNow,
              floodWaitSec: Math.max(0, Math.ceil((userResolveCooldownUntil - Date.now()) / 1000)),
            };
            log(LogLevel.WARN,
              `Avatar refresh (forced ${forceReq.field}) panel wait timeout: ` +
              `checked ${avatarStats.checked}, hit ${hitNow}, pending ${avatarStats.pending}`);
          }
        } else {
          await withTimeout(refreshUserListData(client, allIds, wlMissingTime), 2500, undefined);
        }
        // 后台回填可能已写入加白时间，重新读取
        for (const r of cfg.wlAdded()) {
          if (r && Number(r.id) > 0 && !addedById.get(Number(r.id))) addedById.set(Number(r.id), r.time);
        }
      } else if (forceReq) {
        avatarStats = {
          field: forceReq.field, checked: forceMissingBefore.length, hit: 0,
          missing: forceMissingBefore.length, pending: 0, floodWaitSec: 0,
        };
        log(LogLevel.WARN,
          `Avatar refresh (forced ${forceReq.field}): client unavailable, ` +
          `checked ${avatarStats.checked}, hit 0, missing ${avatarStats.missing}`);
      }
      // 验证只针对人类账号：批量解析后清理白名单/已验证里的 bot 记录再组装列表
      purgeBotRecords();
      wlOnlyIds = cfg.whitelist().filter(id => id > 0 && !knownBot(id));
      verifiedById = new Map(cfg.verified().filter((r: any) => Number(r?.id) > 0 && !knownBot(Number(r.id))).map((r: any) => [Number(r.id), r]));
      wlIds = [...new Set([...wlOnlyIds, ...verifiedById.keys()])].slice(-500);
      addedById = new Map(cfg.wlAdded().filter(r => r && Number(r.id) > 0).map(r => [Number(r.id), r.time]));
      const cachedAvatar = (id: number): string | undefined => {
        const hit = wlAvatarCache.get(id);
        return hit && Date.now() - hit.ts < hit.ttl ? (hit.url || undefined) : undefined;
      };
      const buildRow = (e: { id: number; name?: string; username?: string; time?: string; result?: string }) => {
        const rec = userInfoCache.get(e.id);
        const name = (e.name && e.name !== String(e.id) ? e.name : undefined)
          || rec?.name || nameCache.get(e.id) || String(e.id);
        const username = e.username || rec?.username || usernameCache.get(e.id) || undefined;
        const avatar = cachedAvatar(e.id);
        return {
          id: e.id, name, username,
          ...(avatar ? { avatar } : {}),
          ...(e.time ? { time: e.time } : {}),
          ...(e.result ? { result: e.result } : {}),
        };
      };
      const wlOnlySet = new Set(wlOnlyIds);
      const whitelistUsers = wlIds.map(id => {
        const rec: any = verifiedById.get(id);
        const inWl = wlOnlySet.has(id);
        const source = inWl && rec ? "白名单+已验证" : inWl ? "白名单" : "已验证";
        return buildRow({ id, name: rec?.name, username: rec?.username,
          time: addedById.get(id) || rec?.time, result: source });
      });
      const pmLogUsers = pmLogEntries.map(buildRow);
      const probe = lastRealtimeProbe && Date.now() - lastRealtimeProbe.at < 10 * 60_000
        ? lastRealtimeProbe : null;
      const statusSuffix = (id: number, kind: "wl" | "bl"): string => {
        if (!probe) return "";
        if (probe.deletedIds.has(id)) return " · 已注销";
        if (kind === "bl") return probe.blockedIds.has(id) ? " · 已屏蔽" : " · 实际未屏蔽";
        return probe.blockedIds.has(id) ? " · 已被屏蔽" : "";
      };
      for (const row of whitelistUsers) row.result = (row.result || "") + statusSuffix(row.id, "wl");
      const blacklistUsers = blacklistEntries.map(e => {
        const row = buildRow(e);
        row.result = (row.result || "") + statusSuffix(row.id, "bl");
        return row;
      });
      if (probe) {
        for (const id of probe.externalIds.slice(0, 500)) {
          const row = buildRow({ id, result: "Telegram已屏蔽 · 本地无记录" +
            (userInfoCache.get(id)?.bot === true ? " · bot" : "") +
            (probe.deletedIds.has(id) ? " · 已注销" : "") });
          blacklistUsers.push(row);
        }
      }
      const fail = cfg.failActions();
      const pass = cfg.passActions();
      return {
        [K.ENABLED]: cfg.pluginOn(),
        [K.POLICY]: cfg.policy(),
        [K.ZEN_ESCALATION]: cfg.zenEscalation(),
        [K.ZEN_WARN_AFTER]: cfg.zenWarnAfter(),
        [K.ZEN_BLOCK_AFTER]: cfg.zenBlockAfter(),
        [K.ZEN_RESET_HOURS]: cfg.zenResetHours(),
        zen_reset_counts: false,
        [K.ZEN_ANTIBURST]: cfg.zenAntiburst(),
        [K.ZEN_ANTIBURST_AT]: cfg.zenAntiburstAt(),
        [K.CAP_ENABLED]: cfg.captchaOn(),
        [K.REJECT_BOT]: cfg.rejectBot(),
        [K.HISTORY_WL]: cfg.historyWhitelist(),
        [K.CAP_MODE]: cfg.mode(),
        [K.CAP_TIMEOUT]: cfg.timeout(),
        [K.CAP_TRIES]: cfg.maxTries(),
        [K.CAP_PROMPT]: cfg.prompt(),
        fail_block: fail.includes(FailAction.BLOCK),
        fail_report: fail.includes(FailAction.REPORT),
        fail_delete: fail.includes(FailAction.DELETE),
        fail_mute: fail.includes(FailAction.MUTE),
        fail_archive: fail.includes(FailAction.ARCHIVE),
        pass_unmute: pass.includes(PassAction.UNMUTE),
        pass_unarchive: pass.includes(PassAction.UNARCHIVE),
        pass_wl: pass.includes(PassAction.WL),
        [K.INITIATIVE]: cfg.initiative(),
        [K.HISTORY_COUNT]: cfg.historyCount(),
        [K.GROUPS_IN_COMMON]: cfg.groupsInCommon(),
        [K.WL_WORDS]: cfg.wlWords().join(" "),
        [K.BL_WORDS]: cfg.blWords().join(" "),
        [K.PREMIUM]: cfg.premium(),
        [K.NO_AVATAR]: cfg.noAvatar(),
        [K.NO_USERNAME]: cfg.noUsername(),
        whitelist_users: whitelistUsers,
        pm_log_users: pmLogUsers,
        blacklist_users: blacklistUsers,
        ...(avatarStats ? { avatar_refresh_stats: avatarStats } : {}),
        ...(realtimeStats ? { realtime_refresh_stats: realtimeStats } : {}),
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      await waitDb();
      // 面板点刷新标记：记录待强制头像检测的列表，紧随的 getValues 消费并回报命中数
      if (typeof patch["__avatar_refresh"] === "string" &&
          ["whitelist_users", "pm_log_users", "blacklist_users"]
            .includes(patch["__avatar_refresh"] as string)) {
        pendingAvatarForce = { field: patch["__avatar_refresh"] as string, at: Date.now() };
      }
      delete patch["__avatar_refresh"];
      // 旧面板兼容：zen_mode / reject_no_common_group 映射到拦截强度
      if (patch[K.POLICY] === undefined) {
        if (patch[K.ZEN] === true) patch[K.POLICY] = "reject_all";
        else if (patch[K.ZEN] === false && cfg.policy() === "reject_all") patch[K.POLICY] = "normal";
        else if (patch[K.NO_GROUP_REJECT] === true) patch[K.POLICY] = "no_common_group";
        else if (patch[K.NO_GROUP_REJECT] === false && cfg.policy() === "no_common_group") patch[K.POLICY] = "normal";
      }
      delete patch[K.ZEN];
      delete patch[K.NO_GROUP_REJECT];
      const patchedPolicy = INTERCEPT_POLICIES.includes(patch[K.POLICY] as InterceptPolicy)
        ? patch[K.POLICY] as InterceptPolicy : undefined;
      if (patch[K.POLICY] !== undefined && !patchedPolicy) delete patch[K.POLICY];
      // 全部拒绝档开启时其余功能临时失效：面板变灰禁用，后端同步忽略对失效项的写入
      const zenEffective = (patchedPolicy ?? cfg.policy()) === "reject_all";
      // 防爆破独立开关：禅模式开/关都可操作；触发起点仅防爆破开启时可写（关时变灰）
      const burstEffective = typeof patch[K.ZEN_ANTIBURST] === "boolean" ? patch[K.ZEN_ANTIBURST] : cfg.zenAntiburst();
      if (zenEffective) {
        const zenKeys = new Set<string>([K.ENABLED, K.POLICY, K.ZEN_ESCALATION, K.ZEN_WARN_AFTER,
          K.ZEN_BLOCK_AFTER, K.ZEN_RESET_HOURS, "zen_reset_counts", K.ZEN_ANTIBURST, K.ZEN_ANTIBURST_AT, "blacklist_users"]);
        patch = Object.fromEntries(Object.entries(patch).filter(([k]) => zenKeys.has(k)));
      } else {
        // 禅模式关闭时其相关功能临时失效：面板变灰禁用，后端同步忽略对禅模式子项的写入（禅模式开关本身可操作）
        const zenSubKeys = new Set<string>([K.ZEN_ESCALATION, K.ZEN_WARN_AFTER,
          K.ZEN_BLOCK_AFTER, K.ZEN_RESET_HOURS, "zen_reset_counts"]);
        patch = Object.fromEntries(Object.entries(patch).filter(([k]) => !zenSubKeys.has(k)));
      }
      if (!burstEffective) delete patch[K.ZEN_ANTIBURST_AT];
      const boolKeys = [K.ENABLED, K.ZEN_ESCALATION, K.ZEN_ANTIBURST, K.CAP_ENABLED, K.REJECT_BOT, K.HISTORY_WL, K.INITIATIVE] as const;
      for (const k of boolKeys) {
        if (typeof patch[k] === "boolean") set(k, patch[k]);
      }
      if (patchedPolicy) setPolicy(patchedPolicy); // 离开全部拒绝档清零计数；防爆破独立不停
      if (patch[K.ZEN_ANTIBURST] === false) stopZenBurst("antiburst off");
      if (patch["zen_reset_counts"] === true) clearZenCounts();
      const patchedMode = normalizeCaptchaMode(patch[K.CAP_MODE]);
      if (patchedMode) set(K.CAP_MODE, patchedMode);
      const num = (key: string, min: number, max: number) => {
        if (patch[key] === undefined || patch[key] === null || patch[key] === "") return;
        const n = Number(patch[key]);
        if (Number.isFinite(n)) set(key, Math.min(max, Math.max(min, Math.floor(n))));
      };
      num(K.ZEN_WARN_AFTER, 1, 1000);
      num(K.ZEN_BLOCK_AFTER, 2, 1000);
      num(K.ZEN_RESET_HOURS, 0, 8760);
      num(K.ZEN_ANTIBURST_AT, 100, 10000);
      num(K.CAP_TIMEOUT, 0, 86400);
      num(K.CAP_TRIES, 0, 100);
      num(K.HISTORY_COUNT, -1, 1000);
      num(K.GROUPS_IN_COMMON, -1, 10000);
      if (typeof patch[K.CAP_PROMPT] === "string") {
        set(K.CAP_PROMPT, (patch[K.CAP_PROMPT] as string).slice(0, 1000));
      }
      const failMap: Record<string, FailAction> = {
        fail_block: FailAction.BLOCK, fail_report: FailAction.REPORT,
        fail_delete: FailAction.DELETE, fail_mute: FailAction.MUTE,
        fail_archive: FailAction.ARCHIVE,
      };
      if (Object.keys(failMap).some(k => typeof patch[k] === "boolean")) {
        // 面板逐个开关单独回传 patch（如只带 fail_delete）：必须在当前
        // 动作集上增删，未出现在 patch 里的开关保持原状态。旧实现按
        // patch 里为 true 的项重建整表，逐个打开开关会互相覆盖，
        // 最后只剩最后一个（如只剩屏蔽，双方删除从未真正生效）。
        const next = new Set<FailAction>(cfg.failActions());
        for (const [k, v] of Object.entries(failMap)) {
          if (patch[k] === true) next.add(v);
          else if (patch[k] === false) next.delete(v);
        }
        set(K.CAP_ACTIONS, [...next]);
      }
      const passMap: Record<string, PassAction> = {
        pass_unmute: PassAction.UNMUTE, pass_unarchive: PassAction.UNARCHIVE, pass_wl: PassAction.WL,
      };
      if (Object.keys(passMap).some(k => typeof patch[k] === "boolean")) {
        // 同失败动作：单开关 patch 在当前集合上增删，不重建整表
        const next = new Set<PassAction>(cfg.passActions());
        for (const [k, v] of Object.entries(passMap)) {
          if (patch[k] === true) next.add(v);
          else if (patch[k] === false) next.delete(v);
        }
        set(K.CAP_PASS_ACTIONS, [...next]);
      }
      const words = (key: string) => {
        const v = patch[key];
        const list = Array.isArray(v) ? v.map(String)
          : typeof v === "string" ? v.split(/\s+/) : null;
        if (list) set(key, list.map(w => w.trim().slice(0, 64)).filter(Boolean).slice(0, 100));
      };
      words(K.WL_WORDS);
      words(K.BL_WORDS);
      if (Array.isArray(patch["whitelist_users"])) {
        // 面板白名单列表移除单项：前端回传剩余 ID，只保留仍在合并名单内的（不借此新增）；
        // 被移除者同时删白名单与已验证记录，否则仍凭已验证放行
        const current = new Set([...cfg.whitelist(),
          ...cfg.verified().map(r => Number(r.id)).filter(id => id > 0)]);
        const keep = (patch["whitelist_users"] as unknown[])
          .map(v => Number(v)).filter(id => Number.isInteger(id) && id > 0 && current.has(id) && !knownBot(id));
        const keepSet = new Set(keep);
        set(D.WHITELIST, cfg.whitelist().filter(id => keepSet.has(id)).slice(0, 10000));
        set(D.WL_ADDED, cfg.wlAdded().filter(r => keepSet.has(Number(r?.id))));
        set(D.VERIFIED, cfg.verified().filter(r => keepSet.has(Number(r.id))));
      }
      if (Array.isArray(patch["blacklist_users"])) {
        // 面板黑名单列表移除单项：前端回传剩余 ID，被移除者删失败记录并解除拉黑
        const current = new Set(cfg.failed().map(r => Number(r.id)).filter(id => id > 0));
        const keep = new Set((patch["blacklist_users"] as unknown[])
          .map(v => Number(v)).filter(id => Number.isInteger(id) && id > 0 && current.has(id)));
        const externalShown = lastRealtimeProbe &&
          Date.now() - lastRealtimeProbe.at < 10 * 60_000
          ? lastRealtimeProbe.externalIds : [];
        const removed = [...new Set([
          ...[...current].filter(id => !keep.has(id)),
          ...externalShown.filter(id => !keep.has(id)),
        ])];
        if (removed.length) {
          set(D.FAILED, cfg.failed().filter(r => keep.has(Number(r.id))));
          set(D.REPORTED, cfg.reported().filter(id => !removed.includes(id)));
          void (async () => {
            // 批量解除拉黑（一键清空同口径）：逐个执行，FLOOD_WAIT 等满再重试，
            // 限流慢慢等不丢；单个最终失败只记日志并汇总通知，不中断其余人
            let okCount = 0;
            const failedIds: number[] = [];
            try {
              const client = await getGlobalClient();
              for (const id of removed) {
                // 解除黑名单的 bot 先登记 24 小时主动豁免再解除拉黑，防止
                // bot 随即回复被当陌生私聊再次拦截屏蔽形成循环；人类不豁免
                let removedIsBot = false;
                try { removedIsBot = knownBot(id) || await isBot(client, id); }
                catch (e) { log(LogLevel.WARN, `blacklist removal bot check failed ${id}`, e); }
                if (removedIsBot) markInitiatedBot(id);
                let done = false;
                for (let attempt = 1; attempt <= 5 && !done; attempt++) {
                  try {
                    const peer = await resolveInputPeer(client, id);
                    await client.invoke(new Api.contacts.Unblock({ id: peer }));
                    done = true; okCount++;
                  } catch (e) {
                    const wait = floodWaitSeconds(e);
                    if (wait > 0 && attempt < 5) {
                      log(LogLevel.WARN, `blacklist unblock ${id} FLOOD_WAIT ${wait}s, retry ${attempt}/5`);
                      await new Promise(r => setTimeout(r, (wait + 1) * 1000));
                    } else {
                      log(LogLevel.WARN, `blacklist unblock failed ${id}`, e);
                    }
                  }
                }
                if (!done) failedIds.push(id);
                if (removedIsBot) {
                  // 解除黑名单的 bot 全部静音并归档，失败记日志不中断整批
                  const muteOk = await muteChat(client, id);
                  const archiveOk = await archiveChat(client, id);
                  log(LogLevel.INFO, `Unblocked bot ${id}: 24h exemption, mute ${muteOk ? "ok" : "failed"}, archive ${archiveOk ? "ok" : "failed"}`);
                }
                if (removed.length > 1) await new Promise(r => setTimeout(r, 300));
              }
            } catch (e) { log(LogLevel.WARN, "blacklist unblock failed", e); }
            log(LogLevel.INFO, `Blacklist removal unblock done: ${okCount}/${removed.length} ok, ${failedIds.length} failed`);
            if (failedIds.length) {
              try {
                const client = await getGlobalClient();
                await notifySelf(client, `⚠️ PMCaptcha 黑名单解除拉黑未全部完成：成功 ${okCount}/${removed.length}，失败 ID：${failedIds.join(", ")}（记录已删，Telegram 侧可能仍处于拉黑状态）`);
              } catch {}
            }
          })();
        }
      }
      if (typeof patch[K.PREMIUM] === "string" &&
          PREMIUM_STRATEGIES.includes(patch[K.PREMIUM] as PremiumStrategy)) {
        set(K.PREMIUM, patch[K.PREMIUM]);
      }
      for (const k of [K.NO_AVATAR, K.NO_USERNAME] as const) {
        if (typeof patch[k] === "string" &&
            PROFILE_STRATEGIES.includes(patch[k] as ProfileStrategy)) {
          set(k, patch[k]);
        }
      }
    },
  };
}

const plugin = new PMCaptchaPlugin();
export default plugin;
