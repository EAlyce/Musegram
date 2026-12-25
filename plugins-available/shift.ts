// @musegram-plugin-version: 1.4.0
import { Plugin , type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import path from "path";
import Database from "better-sqlite3";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import {
  getGlobalClient,
  tryGetCurrentGenerationContext,
} from "@utils/runtimeManager";
import { TelegramClient } from "teleproto";
import { NewMessage, NewMessageEvent } from "teleproto/events";
import { Api } from "teleproto/tl";
import { safeGetMessages } from "@utils/safeGetMessages";
import {
  safeForwardMessage,
  parseEntityId,
  withEntityAccess,
  getEntityWithHash,
} from "@utils/entityHelpers";
import { getPrefixes } from "@utils/pluginManager";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";
import * as fs from "fs";
import { CustomFile } from "teleproto/client/uploads.js";
import os from "os";

import { htmlEscape } from "@utils/htmlEscape";

async function formatEntity(
  target: any,
  mention?: boolean,
  throwErrorIfFailed?: boolean
) {
  const client = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未初始化");
  if (!target) throw new Error("无效的目标");
  let id: any;
  let entity: any;
  try {
    entity = target?.className
      ? target
      : ((await client?.getEntity(target)) as any);
    if (!entity) throw new Error("无法获取 entity");
    id = entity.id;
    if (!id) throw new Error("无法获取 entity id");
  } catch (e: any) {
    console.error(e);
    if (throwErrorIfFailed)
      throw new Error(
        `无法获取 ${target} 的 entity: ${e?.message || "未知错误"}`
      );
  }
  const displayParts: string[] = [];

  if (entity?.title) displayParts.push(entity.title);
  if (entity?.firstName) displayParts.push(entity.firstName);
  if (entity?.lastName) displayParts.push(entity.lastName);
  if (entity?.username)
    displayParts.push(
      mention ? `@${htmlEscape(entity.username)}` : `<code>@${htmlEscape(entity.username)}</code>`
    );

  if (id) {
    displayParts.push(
      entity instanceof Api.User
        ? `<a href="tg://user?id=${id}">${id}</a>`
        : `<a href="https://t.me/c/${id}">${id}</a>`
    );
  } else if (!target?.className) {
    displayParts.push(`<code>${target}</code>`);
  }

  return {
    id,
    entity,
    display: displayParts.join(" ").trim(),
  };
}

// HTML 转义（规范要求）
// 获取命令前缀
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

// Available message types
const AVAILABLE_OPTIONS = new Set([
  "handle_edited",
  "silent",
  "text",
  "all",
  "photo",
  "document",
  "video",
  "sticker",
  "animation",
  "voice",
  "audio",
]);

// ==================== 数据库配置 ====================
interface ShiftDatabaseV2 {
  version: string;
  rules: { [sourceId: string]: ShiftRule };
  stats: { [date: string]: { [sourceId: string]: any } };
  backups: { [taskId: string]: BackupTask };
  config: {
    autoCleanOldStats: boolean;
    statsRetentionDays: number;
    enableChainForwarding: boolean;
    useLowdb: boolean; // 是否使用 lowdb
  };
}

interface BackupTask {
  sourceId: number;
  targetId: number;
  startedAt: string;
  completedAt?: string;
  status: "pending" | "running" | "completed" | "failed";
  totalMessages: number;
  processedMessages: number;
  failedMessages: number;
  lastMessageId?: number;
  reverse?: boolean;
}

// Initialize database (支持双模式)
let sqliteDb: Database.Database | null = null;
let lowdb: any = null;
let useLowdb = false;

// 尝试初始化数据库
const dbPath = createDirectoryInAssets("shift");
const sqlitePath = path.join(dbPath, "shift.db");
const lowdbPath = path.join(dbPath, "shift_v2.json");

// 检查是否已有 lowdb 或需要迁移（lowdbStore 落盘为 .jsonl）
if (fs.existsSync(lowdbPath) || fs.existsSync(lowdbPath.replace(/\.json$/, ".jsonl"))) {
  useLowdb = true;
} else if (fs.existsSync(sqlitePath)) {
  // SQLite 存在，准备迁移
  sqliteDb = new Database(sqlitePath);
} else {
  // 全新安装，使用 lowdb
  useLowdb = true;
}

// 初始化数据库
async function initDatabase() {
  if (useLowdb) {
    // 使用 lowdb
    const defaultData: ShiftDatabaseV2 = {
      version: "2.0.0",
      rules: {},
      stats: {},
      backups: {},
      config: {
        autoCleanOldStats: true,
        statsRetentionDays: 30,
        enableChainForwarding: true,
        useLowdb: true,
      },
    };
    lowdb = await JSONFilePreset<ShiftDatabaseV2>(lowdbPath, defaultData);
    console.log("[SHIFT] 使用 lowdb 数据库");
  } else if (sqliteDb) {
    // 初始化 SQLite 表
    sqliteDb.exec(`
      CREATE TABLE IF NOT EXISTS shift_rules (
        source_id INTEGER PRIMARY KEY,
        target_id INTEGER NOT NULL,
        options TEXT NOT NULL,
        target_type TEXT NOT NULL,
        paused INTEGER DEFAULT 0,
        created_at TEXT NOT NULL,
        filters TEXT NOT NULL
      )
    `);
    try { sqliteDb.exec("ALTER TABLE shift_rules ADD COLUMN extras TEXT"); } catch {}

    sqliteDb.exec(`
      CREATE TABLE IF NOT EXISTS shift_stats (
        stats_key TEXT PRIMARY KEY,
        stats_data TEXT NOT NULL
      )
    `);

    // 提示可以迁移
    console.log("[SHIFT] 使用 SQLite 数据库（建议迁移到 lowdb）");
  }
}

// 自动初始化；命令/监听入口 await 此 Promise，避免低db 未就绪时规则读不到、保存失败
const dbReady: Promise<void> = initDatabase().catch((error) => {
  console.error("[SHIFT] 数据库初始化失败:", error);
});

// SQLite 到 lowdb 迁移功能
async function migrateToLowdb(): Promise<boolean> {
  if (!sqliteDb || useLowdb) return false;

  try {
    console.log("[SHIFT] 开始迁移数据到 lowdb...");

    // 读取 SQLite 数据
    const rules = sqliteDb.prepare("SELECT * FROM shift_rules").all() as any[];
    const stats = sqliteDb.prepare("SELECT * FROM shift_stats").all() as any[];

    // 转换规则
    const newRules: { [key: string]: ShiftRule } = {};
    for (const rule of rules) {
      newRules[String(rule.source_id)] = {
        target_id: rule.target_id,
        options: JSON.parse(rule.options || "[]"),
        target_type: rule.target_type,
        paused: rule.paused === 1,
        created_at: rule.created_at,
        filters: JSON.parse(rule.filters || "[]"),
        ...(rule.extras ? JSON.parse(rule.extras) : {}),
      };
    }

    // 转换统计
    const newStats: { [date: string]: { [sourceId: string]: any } } = {};
    for (const stat of stats) {
      const parts = stat.stats_key.split(".");
      if (parts.length >= 4) {
        const date = parts[3];
        const sourceId = parts[2];
        if (!newStats[date]) newStats[date] = {};
        newStats[date][sourceId] = JSON.parse(stat.stats_data);
      }
    }

    // 创建 lowdb 数据库
    const migratedData: ShiftDatabaseV2 = {
      version: "2.0.0",
      rules: newRules,
      stats: newStats,
      backups: {},
      config: {
        autoCleanOldStats: true,
        statsRetentionDays: 30,
        enableChainForwarding: true,
        useLowdb: true,
      },
    };

    lowdb = await JSONFilePreset<ShiftDatabaseV2>(lowdbPath, migratedData);
    await lowdb.write();

    // 备份旧数据库
    const backupPath = sqlitePath + `.backup.${Date.now()}`;
    fs.renameSync(sqlitePath, backupPath);

    sqliteDb.close();
    sqliteDb = null;
    useLowdb = true;

    console.log(
      `[SHIFT] 成功迁移 ${rules.length} 条规则，备份至: ${backupPath}`
    );
    return true;
  } catch (error) {
    console.error("[SHIFT] 迁移失败:", error);
    return false;
  }
}

// Rule interface
interface ShiftRule {
  target_id: number;
  options: string[];
  target_type: string;
  paused: boolean;
  created_at: string;
  filters: string[];
  source_display?: string;
  target_display?: string;
  whitelistMode?: boolean;
  whitelistPatterns?: string[];
  // 1.4.0 细致转发对象（全部默认关/不限，旧规则行为不变；多条件 AND）
  senderMode?: "any" | "include" | "exclude";
  senderList?: string[]; // 用户 ID 或 @用户名，每行一个
  senderKind?: "any" | "human" | "bot" | "channel" | "self";
  linkMode?: "any" | "only" | "exclude"; // only=仅含链接，exclude=排除含链接
  onlyExts?: string[]; // 仅这些文件后缀（小写无点）
  excludeExts?: string[]; // 排除这些文件后缀
  minSizeMB?: number; // 文件最小 MB，0/缺省不限
  maxSizeMB?: number; // 文件最大 MB，0/缺省不限
  originMode?: "any" | "original" | "forwarded";
  customExt?: string; // 自定义文件后缀（小写无点），空=不改名
  customExtMode?: "replace" | "append"; // replace 换后缀，append 追加后缀
}

// Cache for rules
const ruleCache = new Map<
  number,
  { rule: ShiftRule | null; timestamp: number }
>();
const RULE_CACHE_TTL = 5 * 60 * 1000;

// Get shift rule from database
async function getShiftRule(sourceId: number): Promise<ShiftRule | null> {
  await dbReady;
  const now = Date.now();
  const cached = ruleCache.get(sourceId);

  if (cached && now - cached.timestamp < RULE_CACHE_TTL) {
    return cached.rule;
  }

  try {
    let rule: ShiftRule | null = null;

    if (useLowdb && lowdb) {
      // 从 lowdb 读取
      const data = lowdb.data.rules[String(sourceId)];
      rule = data || null;
    } else if (sqliteDb) {
      // 从 SQLite 读取
      const stmt = sqliteDb.prepare(
        "SELECT * FROM shift_rules WHERE source_id = ?"
      );
      const row = stmt.get(sourceId) as any;

      if (!row) {
        ruleCache.set(sourceId, { rule: null, timestamp: now });
        return null;
      }

      rule = {
        target_id: row.target_id,
        options: JSON.parse(row.options || "[]"),
        target_type: row.target_type,
        paused: row.paused === 1,
        created_at: row.created_at,
        filters: JSON.parse(row.filters || "[]"),
        ...(row.extras ? JSON.parse(row.extras) : {}),
      };
    }

    if (rule) {
      ruleCache.set(sourceId, { rule, timestamp: now });
    }
    return rule;
  } catch (error) {
    console.error(`[SHIFT] Error getting rule for ${sourceId}:`, error);
    return null;
  }
}

// Save shift rule
// 防死循环兜底：所有写入路径（面板新增/改目标、命令 set、暂停/过滤等）
// 都经这里落盘。目标发生变化时校验新边是否成环，成环直接抛错拒绝保存；
// 目标未变（暂停/恢复/改过滤词）不校验，存量环也能靠暂停先止血。
// import 已对导入后的完整图做过校验，逐条落盘时跳过（中间状态可能暂时成环）。
function saveShiftRule(
  sourceId: number,
  rule: ShiftRule,
  opts?: { skipCycleCheck?: boolean }
): boolean {
  if (!opts?.skipCycleCheck) {
    const existing = getAllShiftRules().find((r) => r.sourceId === sourceId);
    if (!existing || existing.rule.target_id !== rule.target_id) {
      const cycleError = checkNewEdgeCycle(sourceId, rule.target_id);
      if (cycleError) throw new Error(cycleError);
    }
  }
  try {
    if (useLowdb && lowdb) {
      // 保存到 lowdb
      lowdb.data.rules[String(sourceId)] = rule;
      lowdb.write();
      ruleCache.set(sourceId, { rule, timestamp: Date.now() });
      return true;
    } else if (sqliteDb) {
      // 保存到 SQLite
      const stmt = sqliteDb.prepare(`
      INSERT OR REPLACE INTO shift_rules
      (source_id, target_id, options, target_type, paused, created_at, filters, extras)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?)
    `);

      stmt.run(
        sourceId,
        rule.target_id,
        JSON.stringify(rule.options),
        rule.target_type,
        rule.paused ? 1 : 0,
        rule.created_at,
        JSON.stringify(rule.filters),
        JSON.stringify({
          senderMode: rule.senderMode, senderList: rule.senderList, senderKind: rule.senderKind,
          linkMode: rule.linkMode, onlyExts: rule.onlyExts, excludeExts: rule.excludeExts,
          minSizeMB: rule.minSizeMB, maxSizeMB: rule.maxSizeMB, originMode: rule.originMode,
          customExt: rule.customExt, customExtMode: rule.customExtMode,
          whitelistMode: rule.whitelistMode, whitelistPatterns: rule.whitelistPatterns,
          source_display: rule.source_display, target_display: rule.target_display,
        })
      );

      ruleCache.set(sourceId, { rule, timestamp: Date.now() });
      return true;
    }
    return false;
  } catch (error) {
    console.error(`[SHIFT] Error saving rule:`, error);
    return false;
  }
}

// Delete shift rule
function deleteShiftRule(sourceId: number): boolean {
  try {
    if (useLowdb && lowdb) {
      // 从 lowdb 删除
      delete lowdb.data.rules[String(sourceId)];
      lowdb.write();
      ruleCache.delete(sourceId);
      return true;
    } else if (sqliteDb) {
      // 从 SQLite 删除
      const stmt = sqliteDb.prepare(
        "DELETE FROM shift_rules WHERE source_id = ?"
      );
      stmt.run(sourceId);
      ruleCache.delete(sourceId);
      return true;
    }
    return false;
  } catch (error) {
    console.error(`[SHIFT] Error deleting rule:`, error);
    return false;
  }
}

// Get all rules
function getAllShiftRules(): Array<{ sourceId: number; rule: ShiftRule }> {
  try {
    if (useLowdb && lowdb) {
      // 从 lowdb 读取
      return Object.entries(lowdb.data.rules).map(([sourceId, rule]) => ({
        sourceId: Number(sourceId),
        rule: rule as ShiftRule,
      }));
    } else if (sqliteDb) {
      // 从 SQLite 读取
      const stmt = sqliteDb.prepare("SELECT * FROM shift_rules");
      const rows = stmt.all() as any[];

      return rows.map((row) => ({
        sourceId: row.source_id,
        rule: {
          target_id: row.target_id,
          options: JSON.parse(row.options || "[]"),
          target_type: row.target_type,
          paused: row.paused === 1,
          created_at: row.created_at,
          filters: JSON.parse(row.filters || "[]"),
          ...(row.extras ? JSON.parse(row.extras) : {}),
        },
      }));
    }
    return [];
  } catch (error) {
    console.error("[SHIFT] Error getting all rules:", error);
    return [];
  }
}

// Utility functions
function getDisplayName(entity: any): string {
  if (!entity) return "未知实体";
  if (entity.username) return `@${htmlEscape(entity.username)}`;
  if (entity.firstName) return entity.firstName;
  if (entity.title) return entity.title;
  return `ID: ${entity.id}`;
}

function extractIdString(id: any): string {
  if (id === undefined || id === null) return "";
  if (typeof id === "object") {
    if ("value" in id && id.value !== undefined && id.value !== null) {
      return String(id.value);
    }
    if (typeof id.toString === "function") {
      return id.toString();
    }
  }
  if (typeof id === "bigint") {
    return id.toString();
  }
  return String(id);
}

function ensureChannelId(id: any): number {
  const idStr = extractIdString(id).trim();
  if (!idStr) return Number.NaN;
  if (idStr.startsWith("-100")) return Number(idStr);
  const normalized = idStr.startsWith("-") ? idStr.slice(1) : idStr;
  return Number(`-100${normalized}`);
}

function normalizeChatId(entityOrId: any): number {
  if (typeof entityOrId === "object" && entityOrId.id) {
    if (entityOrId.className === "Channel") {
      return ensureChannelId(entityOrId.id);
    }
    const chatId = Number(extractIdString(entityOrId.id));
    if (entityOrId.className === "Chat" && chatId > 0) {
      return -chatId;
    }
    return chatId;
  } else {
    const rawId = extractIdString(entityOrId);
    if (rawId.startsWith("-100")) return Number(rawId);
    const chatId = Number(rawId);
    if (chatId > 1000000000) {
      return ensureChannelId(rawId);
    }
    return chatId;
  }
}

function getTargetTypeEmoji(entity: any): string {
  if (!entity) return "❓";
  if (entity.className === "User") return entity.bot ? "🤖" : "👤";
  if (entity.className === "Channel") return entity.broadcast ? "📢" : "👥";
  if (entity.className === "Chat") return "👥";
  return "❓";
}

function parseIndices(
  indicesStr: string,
  total: number
): { indices: number[]; invalid: string[] } {
  const indices: number[] = [];
  const invalid: string[] = [];

  for (const i of indicesStr.split(",")) {
    try {
      const idx = parseInt(i.trim()) - 1;
      if (idx >= 0 && idx < total) {
        if (!indices.includes(idx)) indices.push(idx);
      } else {
        invalid.push(i.trim());
      }
    } catch (error) {
      invalid.push(i.trim());
    }
  }

  return { indices, invalid };
}

function getMediaType(message: any): string {
  if (message.photo) return "photo";
  if (message.document) return "document";
  if (message.video) return "video";
  if (message.sticker) return "sticker";
  if (message.animation) return "animation";
  if (message.voice) return "voice";
  if (message.audio) return "audio";
  return "text";
}


// ====== 1.4.0 细致筛选 / 链接识别 / 自定义后缀 ======
function normalizeExt(raw: unknown): string {
  return String(raw ?? "").trim().toLowerCase().replace(/^\.+/, "").replace(/[^a-z0-9]/g, "").slice(0, 16);
}
function normalizeExtList(value: unknown): string[] {
  const arr = Array.isArray(value) ? value : String(value ?? "").split(/[\s,，;；]+/);
  return [...new Set(arr.map(normalizeExt).filter(Boolean))].slice(0, 50);
}
function getDocument(message: any): any | null {
  const doc = message?.document || message?.video || message?.audio || message?.voice || message?.animation || message?.sticker;
  if (doc && (doc.attributes || doc.mimeType || doc.size !== undefined)) return doc;
  const mediaDoc = message?.media?.document;
  return mediaDoc && mediaDoc.className === "Document" ? mediaDoc : null;
}
function getFileName(message: any): string {
  const doc = getDocument(message);
  const attr = doc?.attributes?.find((a: any) => a?.className === "DocumentAttributeFilename");
  if (attr?.fileName) return String(attr.fileName);
  return String(message?.file?.name || "");
}
function getFileExt(message: any): string {
  const name = getFileName(message);
  const m = name.match(/\.([A-Za-z0-9]{1,16})$/);
  if (m) return m[1].toLowerCase();
  const mime = String(getDocument(message)?.mimeType || "");
  const sub = mime.split("/")[1]?.split(";")[0]?.trim().toLowerCase();
  return sub && /^[a-z0-9.+-]+$/.test(sub) ? sub.replace(/^x-/, "") : "";
}
function getFileSizeBytes(message: any): number | null {
  const size = getDocument(message)?.size ?? message?.file?.size;
  if (size === undefined || size === null) return null;
  const n = typeof size === "object" ? Number(size.toString()) : Number(size);
  return Number.isFinite(n) ? n : null;
}
function messageHasLink(message: any): boolean {
  const entities = message?.entities || message?.media?.entities || [];
  for (const e of entities) {
    const cn = e?.className || "";
    if (cn === "MessageEntityUrl" || cn === "MessageEntityTextUrl") return true;
  }
  if (message?.media?.className === "MessageMediaWebPage" && message.media.webpage?.url) return true;
  const text = String(message?.message ?? message?.text ?? "");
  return /(https?:\/\/|www\.|t\.me\/|telegram\.me\/|tg:\/\/)/i.test(text);
}
function senderIdOf(message: any): string {
  const raw = message?.senderId ?? message?.fromId?.userId ?? message?.fromId?.channelId ?? message?.fromId?.chatId;
  if (raw === undefined || raw === null) return "";
  return typeof raw === "object" ? String(raw.toString()) : String(raw);
}
/** 返回不匹配原因，null=通过。所有已启用条件 AND；未启用不限制。 */
async function ruleExtrasRejectReason(message: any, rule: ShiftRule): Promise<string | null> {
  const linkMode = rule.linkMode || "any";
  if (linkMode !== "any") {
    const has = messageHasLink(message);
    if (linkMode === "only" && !has) return "不含链接";
    if (linkMode === "exclude" && has) return "含链接";
  }
  const origin = rule.originMode || "any";
  if (origin === "original" && message?.fwdFrom) return "是转发消息";
  if (origin === "forwarded" && !message?.fwdFrom) return "不是转发消息";
  const onlyExts = normalizeExtList(rule.onlyExts || []);
  const excludeExts = normalizeExtList(rule.excludeExts || []);
  if (onlyExts.length || excludeExts.length) {
    const ext = getFileExt(message);
    if (onlyExts.length && !onlyExts.includes(ext)) return `后缀 ${ext || "无"} 不在仅转发列表`;
    if (excludeExts.length && excludeExts.includes(ext)) return `后缀 ${ext} 被排除`;
  }
  const minMB = Number(rule.minSizeMB) || 0;
  const maxMB = Number(rule.maxSizeMB) || 0;
  if (minMB > 0 || maxMB > 0) {
    const bytes = getFileSizeBytes(message);
    if (bytes === null) return "无文件大小";
    if (minMB > 0 && bytes < minMB * 1024 * 1024) return "文件太小";
    if (maxMB > 0 && bytes > maxMB * 1024 * 1024) return "文件太大";
  }
  const kind = rule.senderKind || "any";
  const mode = rule.senderMode || "any";
  const list = (rule.senderList || []).map((x) => String(x).trim().toLowerCase()).filter(Boolean);
  if (kind !== "any" || (mode !== "any" && list.length)) {
    let sender: any = message?.sender || null;
    if (!sender && typeof message?.getSender === "function") {
      try { sender = await message.getSender(); } catch {}
    }
    const isChannelPost = !!message?.post || !!message?.fromId?.channelId || sender?.className === "Channel";
    const isBot = !!sender?.bot;
    const isSelf = !!message?.out;
    if (kind === "human" && (isChannelPost || isBot || !sender)) return "发送者不是人类用户";
    if (kind === "bot" && !isBot) return "发送者不是机器人";
    if (kind === "channel" && !isChannelPost) return "不是频道发布";
    if (kind === "self" && !isSelf) return "不是自己发的";
    if (mode !== "any" && list.length) {
      const sid = senderIdOf(message);
      const uname = sender?.username ? `@${String(sender.username).toLowerCase()}` : "";
      const hit = list.some((x) => x === sid || (uname && (x === uname || x === uname.slice(1))));
      if (mode === "include" && !hit) return "发送者不在名单";
      if (mode === "exclude" && hit) return "发送者在排除名单";
    }
  }
  return null;
}
function applyCustomExt(fileName: string, extRaw: string, mode?: string): string {
  const ext = normalizeExt(extRaw);
  const safe = String(fileName || "file").replace(/[\\/:*?"<>|]/g, "_").trim() || "file";
  if (!ext) return safe;
  if (mode === "append") return `${safe}.${ext}`;
  const base = safe.replace(/\.[A-Za-z0-9]{1,16}$/, "") || "file";
  return `${base}.${ext}`;
}
function normalizeRuleExtras(rule: ShiftRule): ShiftRule {
  const pick = <T extends string>(v: any, allowed: T[], dflt: T): T => (allowed.includes(v) ? v : dflt);
  rule.senderMode = pick(rule.senderMode, ["any", "include", "exclude"], "any");
  rule.senderList = [...new Set((Array.isArray(rule.senderList) ? rule.senderList : []).map((x) => String(x).trim()).filter(Boolean))].slice(0, 200);
  rule.senderKind = pick(rule.senderKind, ["any", "human", "bot", "channel", "self"], "any");
  rule.linkMode = pick(rule.linkMode, ["any", "only", "exclude"], "any");
  rule.onlyExts = normalizeExtList(rule.onlyExts || []);
  rule.excludeExts = normalizeExtList(rule.excludeExts || []);
  rule.minSizeMB = Math.max(0, Number(rule.minSizeMB) || 0);
  rule.maxSizeMB = Math.max(0, Number(rule.maxSizeMB) || 0);
  rule.originMode = pick(rule.originMode, ["any", "original", "forwarded"], "any");
  rule.customExt = normalizeExt(rule.customExt || "");
  rule.customExtMode = pick(rule.customExtMode, ["replace", "append"], "replace");
  return rule;
}
function ruleExtrasSummary(rule: ShiftRule): string {
  const parts: string[] = [];
  if (rule.linkMode === "only") parts.push("仅含链接");
  if (rule.linkMode === "exclude") parts.push("排除链接");
  if (rule.senderKind && rule.senderKind !== "any") parts.push(`发送者:${rule.senderKind}`);
  if (rule.senderMode && rule.senderMode !== "any" && rule.senderList?.length) parts.push(`名单${rule.senderMode === "include" ? "仅" : "排除"}${rule.senderList.length}人`);
  if (rule.onlyExts?.length) parts.push(`仅后缀:${rule.onlyExts.join("/")}`);
  if (rule.excludeExts?.length) parts.push(`排除后缀:${rule.excludeExts.join("/")}`);
  if (rule.minSizeMB || rule.maxSizeMB) parts.push(`大小:${rule.minSizeMB || 0}-${rule.maxSizeMB || "∞"}MB`);
  if (rule.originMode && rule.originMode !== "any") parts.push(rule.originMode === "original" ? "仅原创" : "仅转发来的");
  if (rule.customExt) parts.push(`改后缀:.${rule.customExt}${rule.customExtMode === "append" ? "(追加)" : ""}`);
  return parts.join(" · ");
}


function isExtraOptionToken(opt: string): boolean {
  return /^(link:(only|exclude)|ext:[a-z0-9.,]+|noext:[a-z0-9.,]+|customext\+?:[a-z0-9.]+|sender:(human|bot|channel|self)|from:\S+|nofrom:\S+|minmb:\d+(\.\d+)?|maxmb:\d+(\.\d+)?|origin:(original|forwarded))$/i.test(opt);
}
function applyExtraOptionTokens(rule: ShiftRule, tokens: string[]): void {
  for (const t of tokens) {
    const [k, ...rest] = t.split(":");
    const v = rest.join(":");
    switch (k.toLowerCase()) {
      case "link": rule.linkMode = v.toLowerCase() as any; break;
      case "ext": rule.onlyExts = normalizeExtList(v); break;
      case "noext": rule.excludeExts = normalizeExtList(v); break;
      case "customext": rule.customExt = normalizeExt(v); rule.customExtMode = "replace"; break;
      case "customext+": rule.customExt = normalizeExt(v); rule.customExtMode = "append"; break;
      case "sender": rule.senderKind = v.toLowerCase() as any; break;
      case "from": rule.senderMode = "include"; rule.senderList = [...(rule.senderList || []), v]; break;
      case "nofrom": rule.senderMode = "exclude"; rule.senderList = [...(rule.senderList || []), v]; break;
      case "minmb": rule.minSizeMB = Number(v) || 0; break;
      case "maxmb": rule.maxSizeMB = Number(v) || 0; break;
      case "origin": rule.originMode = v.toLowerCase() as any; break;
    }
  }
  normalizeRuleExtras(rule);
}
type TimerHandle = ReturnType<typeof setTimeout>;

function isAbortError(error: unknown): boolean {
  return error instanceof Error && error.name === "AbortError";
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) {
    throw new DOMException("Operation aborted", "AbortError");
  }
}

function abortableSleep(ms: number, signal?: AbortSignal): Promise<void> {
  if (ms <= 0) return Promise.resolve();
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new DOMException("Operation aborted", "AbortError"));
      return;
    }

    const timer = setTimeout(() => {
      cleanup();
      resolve();
    }, ms);

    const onAbort = () => {
      cleanup();
      reject(new DOMException("Operation aborted", "AbortError"));
    };

    const cleanup = () => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", onAbort);
    };

    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

// ====== Group forwarding helpers ======
const groupBuffers = new Map<
  string,
  {
    messages: any[];
    timer: TimerHandle | null;
    sourceId: number;
    targetId: number;
    options?: { silent?: boolean; replyTo?: number };
    shouldForward?: boolean;
    disposeTimer?: () => void | Promise<void>;
  }
>();

function cleanupGroupBuffers(): void {
  for (const entry of groupBuffers.values()) {
    if (entry.disposeTimer) {
      void entry.disposeTimer();
    } else if (entry.timer) {
      clearTimeout(entry.timer);
    }
  }
  groupBuffers.clear();
}

function getGroupKey(message: any): string | null {
  const gid = (message as any).groupedId;
  const sid = getChatIdFromMessage(message);
  if (!gid || !sid) return null;
  const gidStr =
    typeof gid?.toString === "function" ? gid.toString() : String(gid);
  return `${sid}:${gidStr}`;
}

async function forwardGroupMessages(
  client: TelegramClient,
  fromChatId: number,
  toChatId: number,
  messageIds: number[],
  options?: { silent?: boolean; replyTo?: number }
): Promise<void> {
  try {
    const fromEntity = await getEntityWithHash(client, fromChatId);
    const toEntity = await getEntityWithHash(client, toChatId);
    await client.invoke(
      new Api.messages.ForwardMessages({
        fromPeer: fromEntity,
        id: messageIds,
        toPeer: toEntity,
        silent: options?.silent,
        ...(options?.replyTo ? { topMsgId: options.replyTo } : {}),
      })
    );
    console.log(
      `[SHIFT] 组转发成功: ${fromChatId} -> ${toChatId}, msgs=${messageIds.join(
        ","
      )}`
    );
  } catch (error) {
    console.error(
      `[SHIFT] 组转发失败: ${fromChatId} -> ${toChatId}, msgs=${messageIds.join(
        ","
      )}`,
      error
    );
  }
}

function enqueueGroupMessage(
  message: any,
  sourceId: number,
  targetId: number,
  options?: { silent?: boolean; replyTo?: number },
  shouldForward?: boolean
): void {
  const key = getGroupKey(message);
  if (!key) return;
  const existed = groupBuffers.get(key) || {
    messages: [],
    timer: null,
    sourceId,
    targetId,
    options,
    shouldForward: false,
  };
  if (existed.messages.length < 20 && !existed.messages.find((m) => Number(m.id) === Number(message.id))) {
    existed.messages.push(message);
    existed.messages.sort((a, b) => Number(a.id) - Number(b.id));
  }
  if (shouldForward) existed.shouldForward = true;
  if (existed.disposeTimer) {
    void existed.disposeTimer();
    existed.disposeTimer = undefined;
  } else if (existed.timer) {
    clearTimeout(existed.timer);
  }

  const context = tryGetCurrentGenerationContext();
  const callback = async () => {
    groupBuffers.delete(key);
    try {
      throwIfAborted(context?.signal);
      const client = await getGlobalClient();
      throwIfAborted(context?.signal);
      if (existed.shouldForward) {
        const ids = existed.messages.map((m) => Number(m.id));
        await forwardGroupMessages(
          client,
          existed.sourceId,
          existed.targetId,
          ids,
          existed.options
        );
        const first = existed.messages[0];
        if (first)
          updateStats(existed.sourceId, existed.targetId, getMediaType(first));
      } else {
        console.log("[SHIFT] 组未触发类型过滤，跳过转发");
      }
    } catch (e) {
      if (!isAbortError(e)) {
        console.error("[SHIFT] 组转发执行失败", e);
      }
    }
  };

  if (context) {
    existed.timer = context.setTimeout(() => {
      if (existed.disposeTimer) {
        void existed.disposeTimer();
        existed.disposeTimer = undefined;
      }
      const task = context.runTask(callback, { label: "shift-group-forward" });
      task.catch((error) => {
        if (!isAbortError(error)) {
          console.error("[SHIFT] 组转发执行失败", error);
        }
      });
    }, 1200, { label: "shift-group-buffer" });
    existed.disposeTimer = () => clearTimeout(existed.timer!);
  } else {
    existed.timer = setTimeout(() => {
      void callback();
    }, 1200);
  }
  groupBuffers.set(key, existed);
}

async function resolveTarget(
  client: TelegramClient,
  targetInput: string,
  currentChatId: number
): Promise<any> {
  if (
    targetInput.toLowerCase() === "me" ||
    targetInput.toLowerCase() === "here"
  ) {
    return await client.getEntity(currentChatId);
  }

  if (/^-?\d+$/.test(targetInput.trim())) {
    return await client.getEntity(Number(targetInput.trim()));
  }

  // 邀请链接 t.me/+hash / t.me/joinchat/hash：已加入则直接解析出对话
  const invite = targetInput.trim().match(
    /^(?:https?:\/\/)?(?:t\.me|telegram\.me)\/(?:\+|joinchat\/)([A-Za-z0-9_-]+)\/?$/i
  );
  if (invite) {
    const checked: any = await client.invoke(
      new Api.messages.CheckChatInvite({ hash: invite[1] })
    );
    if (checked?.chat) return checked.chat;
    throw new Error("邀请链接对应的对话尚未加入，请先在 Telegram 里加入后再添加方案");
  }

  return await client.getEntity(targetInput);
}

// ==================== 防死循环（图环检测） ====================
// 所有方案构成有向图（源 -> 目标，每源一条边）。新增/修改一条边时，
// 从目标沿现有边走：走回源即成环（a->a、a->b->a、a->b->c->a 都拒）；
// 走进存量环（与新边无关的旧环）同样拒绝，避免链式转发钻进死循环。
// 链式转发 a->b->c 本身不受影响，只禁环。暂停中的方案也算边：
// 恢复后立刻成环的组合不允许先存下来。
function ruleLabelMap(
  extra?: Map<number, string>
): Map<number, string> {
  const labels = new Map<number, string>();
  for (const { sourceId, rule } of getAllShiftRules()) {
    const sl = stripHtmlText(rule.source_display || "");
    const tl = stripHtmlText(rule.target_display || "");
    if (sl && !labels.has(sourceId)) labels.set(sourceId, sl);
    if (tl && !labels.has(rule.target_id)) labels.set(rule.target_id, tl);
  }
  if (extra) for (const [id, label] of extra) if (label) labels.set(id, label);
  return labels;
}

function formatCyclePath(
  path: number[],
  labels: Map<number, string>
): string {
  return path
    .map((id) => {
      const label = labels.get(id);
      return label ? `${label}（${id}）` : String(id);
    })
    .join(" → ");
}

/** 校验新增/修改边 sourceId->targetId 是否成环；成环返回报错文案，否则 null。 */
function checkNewEdgeCycle(
  sourceId: number,
  targetId: number,
  extraLabels?: Map<number, string>
): string | null {
  const labels = ruleLabelMap(extraLabels);
  if (sourceId === targetId) {
    const label = labels.get(sourceId);
    return `不能保存：源和目标是同一个对话${label ? `「${label}」` : ""}（${sourceId}），方案不能自己转自己`;
  }
  // 现有边（同源旧边将被新边覆盖，不计入）
  const edges = new Map<number, number>();
  for (const { sourceId: sid, rule } of getAllShiftRules()) {
    if (sid !== sourceId && typeof rule.target_id === "number") {
      edges.set(sid, rule.target_id);
    }
  }
  const path = [sourceId, targetId];
  const seen = new Set<number>([sourceId]);
  let current = targetId;
  for (;;) {
    if (current === sourceId) {
      return `不能保存：会形成循环转发 ${formatCyclePath(path, labels)}。所有方案不能死循环，请换一个目标，或先删除形成环的方案`;
    }
    if (seen.has(current)) {
      const cycle = path.slice(path.indexOf(current));
      return `不能保存：目标的转发链已存在循环 ${formatCyclePath(cycle, labels)}，请先删除形成环的方案再添加`;
    }
    seen.add(current);
    const next = edges.get(current);
    if (next === undefined) return null;
    path.push(next);
    current = next;
  }
}

/** 整图环检测（导入校验用）：返回环路径（含首尾重复节点），无环返回 null。 */
function findGraphCycle(edges: Map<number, number>): number[] | null {
  const state = new Map<number, 1 | 2>(); // 1=访问中 2=完成
  for (const start of edges.keys()) {
    if (state.has(start)) continue;
    const stack: number[] = [];
    let current: number | undefined = start;
    while (current !== undefined && !state.has(current)) {
      state.set(current, 1);
      stack.push(current);
      current = edges.get(current);
    }
    if (current !== undefined && state.get(current) === 1 && stack.includes(current)) {
      return [...stack.slice(stack.indexOf(current)), current];
    }
    for (const id of stack) state.set(id, 2);
  }
  return null;
}

async function isCircularForward(
  sourceId: number,
  targetId: number,
  extraLabels?: Map<number, string>
): Promise<{ isCircular: boolean; message: string }> {
  const message = checkNewEdgeCycle(sourceId, targetId, extraLabels);
  return { isCircular: message !== null, message: message || "" };
}

// Help text
const HELP_TEXT = `🚀 <b>转发规则管理插件</b>

<b>📝 基础命令</b>
• <code>${mainPrefix}shift set &lt;源&gt; &lt;目标&gt; [选项]</code> - 设置转发规则（别名 s；源/目标为 @用户名、对话ID，目标可带 |TopicID）
• <code>${mainPrefix}shift set &lt;目标&gt; [选项]</code> - 以当前对话为源设置规则
• <code>${mainPrefix}shift list</code> - 查看所有规则（别名 ls）
• <code>${mainPrefix}shift del &lt;序号&gt;</code> - 删除规则（别名 delete/d）
• <code>${mainPrefix}shift pause &lt;序号&gt;</code> - 暂停规则
• <code>${mainPrefix}shift resume &lt;序号&gt;</code> - 恢复规则
• <code>${mainPrefix}shift stats</code> - 查看转发统计

<b>🔍 过滤命令（黑名单模式，别名 f）</b>
• <code>${mainPrefix}shift filter &lt;序号&gt; add &lt;关键词&gt;</code> - 添加过滤词
• <code>${mainPrefix}shift filter &lt;序号&gt; del &lt;关键词&gt;</code> - 删除过滤词  
• <code>${mainPrefix}shift filter &lt;序号&gt; list</code> - 查看过滤词

<b>✅ 白名单命令（白名单模式，别名 wl）</b>
• <code>${mainPrefix}shift whitelist &lt;序号&gt; enable</code> - 启用白名单模式
• <code>${mainPrefix}shift whitelist &lt;序号&gt; disable</code> - 禁用白名单模式
• <code>${mainPrefix}shift whitelist &lt;序号&gt; add &lt;正则&gt;</code> - 添加白名单正则
• <code>${mainPrefix}shift whitelist &lt;序号&gt; del &lt;正则&gt;</code> - 删除白名单正则
• <code>${mainPrefix}shift whitelist &lt;序号&gt; list</code> - 查看白名单正则

<b>🎯 细致筛选（面板方案里设置，多条件同时满足才转发）</b>
• 发送者名单（仅/排除，ID 或 @用户名）、发送者类型（人类/机器人/频道/自己）
• 链接：仅转发含链接 / 排除含链接（URL、t.me、文本链接都算）
• 文件后缀仅/排除、文件大小范围（MB）、仅原创/仅转发来的
• 自定义文件后缀：换后缀或追加后缀（下载重传，只改文件名不转码）
• 命令行写法（加在 set 选项里）：<code>link:only|exclude</code>、<code>ext:apk,zip</code>、<code>noext:exe</code>、<code>customext:zip</code>（换）/<code>customext+:zip</code>（追加）、<code>sender:human|bot|channel|self</code>、<code>from:@user</code>/<code>nofrom:@user</code>、<code>minmb:1</code>、<code>maxmb:100</code>、<code>origin:original|forwarded</code>

<b>💾 数据管理</b>
• <code>${mainPrefix}shift migrate</code> - 迁移到lowdb数据库
• <code>${mainPrefix}shift export</code> - 导出规则配置(Base64编码)
• <code>${mainPrefix}shift import</code> - 导入规则配置(覆盖模式，Base64 数据写在第二行，上限 1MB)
• <code>${mainPrefix}shift clean</code> - 清理损坏的规则数据

<b>🔄 备份功能</b>
• <code>${mainPrefix}shift backup &lt;源&gt; &lt;目标&gt;</code> - 创建备份任务（默认倒序：新→旧）
• <code>${mainPrefix}shift backup &lt;源&gt; &lt;目标&gt; --asc</code> - 正序备份（旧→新，保持原始顺序）
• <code>${mainPrefix}shift backup status &lt;任务ID&gt;</code> - 查看备份进度
• <code>${mainPrefix}shift backup resume &lt;任务ID&gt;</code> - 恢复中断的备份

<b>🎯 支持的消息类型</b>

📝 <b>消息类型选项：</b>
<code>text</code>, <code>photo</code>, <code>document</code>, <code>video</code>, <code>sticker</code>, <code>animation</code>, <code>voice</code>, <code>audio</code>, <code>all</code>

⚙️ <b>其他选项：</b>
<code>silent</code> - 静音转发
<code>handle_edited</code> - 监听编辑的消息

📋 <b>状态说明：</b>
• 当没有规则时，系统显示"🚫 暂无转发规则"
• 使用 <code>${mainPrefix}shift set</code> 命令创建首个规则

💡 <b>示例：</b>
• <code>${mainPrefix}shift set @channel1 @channel2 silent handle_edited photo</code>
• <code>${mainPrefix}shift set @channel1 @channel2|TopicID</code>
• <code>${mainPrefix}shift del 1</code>
• <code>${mainPrefix}shift filter 1 add 广告</code>
• <code>${mainPrefix}shift backup @oldchat @newchat</code>
• <code>${mainPrefix}shift backup @oldchat @newchat --asc</code>
• <code>${mainPrefix}shift set @a @b link:only</code> - 仅转发含链接
• <code>${mainPrefix}shift set @a @b ext:apk customext:zip</code> - 仅 apk 且改后缀为 zip
• <code>${mainPrefix}shift set @a @b sender:human from:@user minmb:1 maxmb:100</code>`;
// 规范：提供 help_text 常量并在 description 中引用
const help_text = HELP_TEXT;

// ==================== 自适应限流器 ====================
class AdaptiveRateLimiter {
  private baseDelay = 500;
  private currentDelay = 500;
  private minDelay = 100;
  private maxDelay = 5000;

  async throttle(signal?: AbortSignal): Promise<void> {
    await abortableSleep(this.currentDelay, signal);
  }

  onSuccess(): void {
    // 成功时逐步减少延迟
    this.currentDelay = Math.max(this.minDelay, this.currentDelay * 0.95);
  }

  onFloodWait(seconds: number): void {
    // 遇到限流时增加延迟
    this.currentDelay = Math.min(this.maxDelay, seconds * 1000 * 1.2);
  }

  reset(): void {
    this.currentDelay = this.baseDelay;
  }
}

type BackupCallbacks = {
  batchSize?: number;
  delayMs?: number;
  reverse?: boolean; // true = 正序（旧→新），false/undefined = 倒序（新→旧，默认）
  onProgress?: (current: number, total: number) => void | Promise<void>;
  onComplete?: (stats: {
    totalMessages: number;
    processedMessages: number;
    failedMessages: number;
  }) => void | Promise<void>;
};

interface OwnedBackupTask {
  task: BackupTask;
}

// ==================== Backup 管理器 ====================
class BackupManager {
  private static tasks = new Map<string, OwnedBackupTask>();
  private static completedTaskIds: string[] = [];
  private static rateLimiter = new AdaptiveRateLimiter();
  private static readonly maxRetainedCompletedTasks = 25;

  static async startBackup(
    sourceId: number,
    targetId: number,
    options: BackupCallbacks = {}
  ): Promise<string> {
    if (sourceId === targetId) {
      throw new Error("备份源和目标不能是同一个对话");
    }
    for (const owned of this.tasks.values()) {
      if (owned.task.status === "running" || owned.task.status === "pending") {
        throw new Error("已有备份任务正在运行，请等它完成后再启动新备份");
      }
    }
    const context = tryGetCurrentGenerationContext();
    const taskId = `backup_${Date.now()}_${Math.random()
      .toString(36)
      .slice(2, 11)}`;
    const task: BackupTask = {
      sourceId,
      targetId,
      startedAt: new Date().toISOString(),
      status: "running",
      totalMessages: 0,
      processedMessages: 0,
      failedMessages: 0,
      reverse: options.reverse || false,
    };

    this.tasks.set(taskId, { task });
    // 立即落盘，中断/重启后 status/resume 才能找到任务
    if (useLowdb && lowdb) {
      lowdb.data.backups[taskId] = { ...task };
      await lowdb.write().catch(() => undefined);
    }

    const execute = async (signal?: AbortSignal) => {
      try {
        await this.executeBackup(taskId, options, signal);
      } catch (error) {
        if (!isAbortError(error)) {
          console.error(`[SHIFT] 备份任务 ${taskId} 失败:`, error);
          task.status = "failed";
        }
      } finally {
        this.pruneTask(taskId);
      }
    };

    if (context) {
      const backupPromise = context.runTask(
        (signal) => execute(signal),
        { label: `shift-backup:${taskId}` }
      );
      backupPromise.catch(() => undefined);
    } else {
      await execute();
    }

    return taskId;
  }

  private static async executeBackup(
    taskId: string,
    options: BackupCallbacks,
    signal?: AbortSignal
  ): Promise<void> {
    const ownedTask = this.tasks.get(taskId);
    const task = ownedTask?.task;
    if (!task) return;

    const client = await getGlobalClient();
    const batchSize = options.batchSize || 50;

    try {
      throwIfAborted(signal);
      // 获取消息总数
      const messages = await safeGetMessages(client, task.sourceId, { limit: 1 });
      const totalCount = (messages as any).total || 0;
      task.totalMessages = totalCount;

      if (task.reverse) {
        // ===== 正序模式：两阶段 =====
        // Phase 1: 收集所有消息 ID（API 返回顺序：新→旧）
        const allIds: number[] = [];
        let collectOffset = 0;
        let collecting = true;

        while (collecting) {
          throwIfAborted(signal);
          if (task.status !== "running") return;
          if (allIds.length > 20000) throw new Error("源对话消息超过 20000 条，备份已中止以避免无限占用");
          const batch = await safeGetMessages(client, task.sourceId, {
            limit: batchSize,
            offsetId: collectOffset,
          });

          if (batch.length === 0) {
            collecting = false;
            break;
          }

          for (const msg of batch) {
            allIds.push(msg.id);
          }
          collectOffset = batch[batch.length - 1].id;

          // 收集阶段进度（每 200 条报告一次）
          if (options.onProgress && allIds.length % 200 === 0) {
            await options.onProgress(0, totalCount);
          }
        }

        // 反转：旧→新（正序）
        allIds.reverse();
        task.totalMessages = allIds.length;

        // Phase 2: 按正序逐条转发
        const startIndex = task.lastMessageId
          ? allIds.indexOf(task.lastMessageId) + 1
          : 0;

        for (let i = startIndex; i < allIds.length; i++) {
          if (task.status !== "running") break;

          try {
            throwIfAborted(signal);
            await this.rateLimiter.throttle(signal);
            throwIfAborted(signal);

            await client.forwardMessages(task.targetId, {
              messages: [allIds[i]],
              fromPeer: task.sourceId,
            });

            task.processedMessages++;
            task.lastMessageId = allIds[i];

            if (options.onProgress && task.processedMessages % 10 === 0) {
              await options.onProgress(task.processedMessages, task.totalMessages);
            }

            this.rateLimiter.onSuccess();
          } catch (error: unknown) {
            if (isAbortError(error)) {
              task.status = "failed";
              return;
            }
            task.failedMessages++;
            const errorMessage = error instanceof Error ? error.message : String(error);
            if (errorMessage.includes("FLOOD_WAIT")) {
              const waitTime = parseInt(errorMessage.match(/\d+/)?.[0] || "60");
              this.rateLimiter.onFloodWait(waitTime);
              await abortableSleep(waitTime * 1000, signal);
            }
          }
        }
      } else {
        // ===== 倒序模式（默认）：流式处理 =====
        let hasMore = true;
        let offsetId = task.lastMessageId || 0;

        while (hasMore && task.status === "running") {
          throwIfAborted(signal);
          const batch = await safeGetMessages(client, task.sourceId, {
            limit: batchSize,
            offsetId,
          });

          if (batch.length === 0) {
            hasMore = false;
            break;
          }

          for (const message of batch) {
            if (task.status !== "running") {
              break;
            }

            try {
              throwIfAborted(signal);
              // 限流控制
              await this.rateLimiter.throttle(signal);
              throwIfAborted(signal);

              // 转发消息
              await client.forwardMessages(task.targetId, {
                messages: [message.id],
                fromPeer: task.sourceId,
              });

              task.processedMessages++;
              task.lastMessageId = message.id;
              offsetId = message.id;

              // 进度回调
              if (options.onProgress && task.processedMessages % 10 === 0) {
                await options.onProgress(task.processedMessages, task.totalMessages);
              }

              // 成功后调整限流
              this.rateLimiter.onSuccess();
            } catch (error: unknown) {
              if (isAbortError(error)) {
                task.status = "failed";
                return;
              }

              task.failedMessages++;

              const errorMessage = error instanceof Error ? error.message : String(error);
              // 处理限流错误
              if (errorMessage.includes("FLOOD_WAIT")) {
                const waitTime = parseInt(
                  errorMessage.match(/\d+/)?.[0] || "60"
                );
                this.rateLimiter.onFloodWait(waitTime);
                await abortableSleep(waitTime * 1000, signal);
              }
            }
          }

          if (task.status !== "running") {
            break;
          }
        }
      }

      if (task.status !== "running") {
        return;
      }

      // 完成备份
      task.status = "completed";
      task.completedAt = new Date().toISOString();

      // 保存任务状态到 lowdb
      if (useLowdb && lowdb) {
        lowdb.data.backups[taskId] = task;
        await lowdb.write();
      }

      // 完成回调
      if (options.onComplete) {
        await options.onComplete({
          totalMessages: task.totalMessages,
          processedMessages: task.processedMessages,
          failedMessages: task.failedMessages,
        });
      }
    } catch (error) {
      if (isAbortError(error)) {
        task.status = "failed";
        return;
      }
      task.status = "failed";
      throw error;
    }
  }

  static async resumeBackup(taskId: string): Promise<void> {
    // 从 lowdb 恢复任务
    if (useLowdb && lowdb) {
      const savedTask = lowdb.data.backups[taskId];
      if (savedTask && savedTask.status !== "completed" && this.tasks.get(taskId)?.task.status !== "running") {
        const context = tryGetCurrentGenerationContext();
        this.tasks.set(taskId, { task: savedTask });
        savedTask.status = "running";
        const execute = async (signal?: AbortSignal) => {
          try {
            await this.executeBackup(taskId, {}, signal);
          } finally {
            this.pruneTask(taskId);
          }
        };
        if (context) {
          const resumePromise = context.runTask(
            (signal) => execute(signal),
            { label: `shift-backup-resume:${taskId}` }
          );
          resumePromise.catch(() => undefined);
        } else {
          await execute();
        }
      }
    }
  }

  static getBackupStatus(taskId: string): BackupTask | null {
    return (
      this.tasks.get(taskId)?.task ||
      (useLowdb && lowdb ? lowdb.data.backups[taskId] || null : null)
    );
  }

  private static pruneTask(taskId: string): void {
    const ownedTask = this.tasks.get(taskId);
    if (!ownedTask) return;

    if (ownedTask.task.status === "completed" || ownedTask.task.status === "failed") {
      this.completedTaskIds.push(taskId);
    }

    while (this.completedTaskIds.length > this.maxRetainedCompletedTasks) {
      const removeTaskId = this.completedTaskIds.shift();
      if (removeTaskId) {
        const removable = this.tasks.get(removeTaskId);
        if (
          removable?.task.status === "completed" ||
          removable?.task.status === "failed"
        ) {
          this.tasks.delete(removeTaskId);
        }
      }
    }
  }

  static cleanup(): void {
    for (const ownedTask of this.tasks.values()) {
      if (ownedTask.task.status === "running" || ownedTask.task.status === "pending") {
        ownedTask.task.status = "failed";
      }
    }
    this.tasks.clear();
    this.completedTaskIds = [];
    this.rateLimiter.reset();
  }
}

// ==================== 导入导出功能 ====================
async function exportRules(): Promise<string> {
  if (useLowdb && lowdb) {
    return JSON.stringify(lowdb.data.rules, null, 2);
  } else {
    const rules = getAllShiftRules();
    const exportData: { [key: string]: ShiftRule } = {};
    for (const { sourceId, rule } of rules) {
      exportData[String(sourceId)] = rule;
    }
    return JSON.stringify(exportData, null, 2);
  }
}

async function importRules(jsonData: string, merge = false): Promise<void> {
  // 兼容历史错误导出：若解析结果为字符串，则再次解析
  let parsed: any = JSON.parse(jsonData);
  if (typeof parsed === "string") {
    try {
      parsed = JSON.parse(parsed);
    } catch {}
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error("导入数据格式无效");
  const entries = Object.entries(parsed as Record<string, any>);
  if (entries.length > 500) throw new Error("导入规则超过 500 条上限");
  for (const [k, v] of entries) {
    if (!/^-?\d+$/.test(k) || !v || typeof v !== "object" || !Number.isInteger(v.target_id)) {
      throw new Error(`导入规则格式无效: ${k}`);
    }
    // 补齐缺失字段，避免导入后 list/监听因 filters/options 缺失崩溃
    v.options = Array.isArray(v.options) ? v.options.filter((o: any) => typeof o === "string") : [];
    v.filters = Array.isArray(v.filters) ? v.filters.filter((f: any) => typeof f === "string") : [];
    v.paused = v.paused === true;
    v.target_type = typeof v.target_type === "string" ? v.target_type : "chat";
    v.created_at = typeof v.created_at === "string" ? v.created_at : new Date().toISOString();
    if (v.whitelistPatterns !== undefined && !Array.isArray(v.whitelistPatterns)) delete v.whitelistPatterns;
    normalizeRuleExtras(v as ShiftRule);
  }
  const newRules = parsed as { [key: string]: ShiftRule };

  // 防死循环：导入后的完整方案图（合并=现有+导入，覆盖=仅导入）必须无环，
  // 校验在任何写入之前，成环整批拒绝、现有方案原样不动。
  {
    const resultEdges = new Map<number, number>();
    const labels = ruleLabelMap();
    if (merge) {
      for (const { sourceId, rule } of getAllShiftRules()) {
        if (typeof rule.target_id === "number") resultEdges.set(sourceId, rule.target_id);
      }
    }
    for (const [k, v] of Object.entries(newRules)) {
      resultEdges.set(Number(k), v.target_id);
      const sl = stripHtmlText((v as ShiftRule).source_display || "");
      const tl = stripHtmlText((v as ShiftRule).target_display || "");
      if (sl) labels.set(Number(k), sl);
      if (tl) labels.set(v.target_id, tl);
    }
    const cycle = findGraphCycle(resultEdges);
    if (cycle) {
      throw new Error(
        `导入被拒绝：导入后的方案会形成循环转发 ${formatCyclePath(cycle, labels)}。所有方案不能死循环，现有方案未做任何修改`
      );
    }
  }

  if (useLowdb && lowdb) {
    if (merge) {
      Object.assign(lowdb.data.rules, newRules);
    } else {
      lowdb.data.rules = newRules;
    }
    await lowdb.write();
    ruleCache.clear();
  } else {
    // SQLite 模式下逐条导入；覆盖模式先清空全部现有规则
    if (!merge) {
      for (const { sourceId } of getAllShiftRules()) deleteShiftRule(sourceId);
    }
    for (const [sourceId, rule] of Object.entries(
      newRules as { [key: string]: ShiftRule }
    )) {
      saveShiftRule(Number(sourceId), rule, { skipCycleCheck: true });
    }
    ruleCache.clear();
  }
}
// Message listener handler for the plugin system
async function shiftMessageListener(
  message: any,
  options?: { isEdited?: boolean }
): Promise<void> {
  await handleIncomingMessage(message, options?.isEdited);
}
// ==================== Panel 配置适配器（全量集成） ====================
// 面板字段与命令一一对应、语义不变：规则列表/暂停/恢复/删除、新增规则、
// 过滤词、白名单开关与正则、全局配置、统计与备份状态展示、导出/导入
// （覆盖导入需单独打开确认开关，与命令 import 的覆盖语义一致）。
// 触发型动作（新增/删除/导入/清理/迁移/备份）用布尔开关实现：打开即执行
// 并自动复位，避免文本域热保存把未填完的内容误当指令执行。

interface ShiftGlobalConfig {
  autoCleanOldStats: boolean;
  statsRetentionDays: number;
  enableChainForwarding: boolean;
}

const DEFAULT_SHIFT_CONFIG: ShiftGlobalConfig = {
  autoCleanOldStats: true,
  statsRetentionDays: 30,
  enableChainForwarding: true,
};

let shiftConfigCache: { value: ShiftGlobalConfig; at: number } | null = null;

function getShiftConfig(): ShiftGlobalConfig {
  if (shiftConfigCache && Date.now() - shiftConfigCache.at < 5000) {
    return shiftConfigCache.value;
  }
  let value: ShiftGlobalConfig = { ...DEFAULT_SHIFT_CONFIG };
  try {
    if (useLowdb && lowdb?.data?.config) {
      const c = lowdb.data.config;
      value = {
        autoCleanOldStats: c.autoCleanOldStats !== false,
        statsRetentionDays: Math.min(365, Math.max(1, Number(c.statsRetentionDays) || 30)),
        enableChainForwarding: c.enableChainForwarding !== false,
      };
    } else if (sqliteDb) {
      sqliteDb.exec(
        "CREATE TABLE IF NOT EXISTS shift_config (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
      );
      const row = sqliteDb
        .prepare("SELECT value FROM shift_config WHERE key = 'global'")
        .get() as any;
      if (row?.value) {
        const c = JSON.parse(row.value);
        value = {
          autoCleanOldStats: c.autoCleanOldStats !== false,
          statsRetentionDays: Math.min(365, Math.max(1, Number(c.statsRetentionDays) || 30)),
          enableChainForwarding: c.enableChainForwarding !== false,
        };
      }
    }
  } catch (error) {
    console.error("[SHIFT] 读取全局配置失败，使用默认值:", error);
  }
  shiftConfigCache = { value, at: Date.now() };
  return value;
}

async function saveShiftConfig(patch: Partial<ShiftGlobalConfig>): Promise<void> {
  const next: ShiftGlobalConfig = { ...getShiftConfig(), ...patch };
  next.statsRetentionDays = Math.min(365, Math.max(1, Math.round(next.statsRetentionDays) || 30));
  if (useLowdb && lowdb) {
    lowdb.data.config = { ...(lowdb.data.config || {}), ...next, useLowdb: true };
    await lowdb.write();
  } else if (sqliteDb) {
    sqliteDb.exec(
      "CREATE TABLE IF NOT EXISTS shift_config (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    );
    sqliteDb
      .prepare("INSERT OR REPLACE INTO shift_config (key, value) VALUES ('global', ?)")
      .run(JSON.stringify(next));
  } else {
    throw new Error("数据库尚未就绪，请稍后重试");
  }
  shiftConfigCache = { value: next, at: Date.now() };
  pruneOldStats();
}

/** autoCleanOldStats 生效点：删除超过 statsRetentionDays 的按日统计。 */
function pruneOldStats(): void {
  try {
    const cfg = getShiftConfig();
    if (!cfg.autoCleanOldStats) return;
    const cutoff = new Date(Date.now() - cfg.statsRetentionDays * 86400000)
      .toISOString()
      .split("T")[0];
    if (useLowdb && lowdb?.data?.stats) {
      let changed = false;
      for (const date of Object.keys(lowdb.data.stats)) {
        if (date < cutoff) {
          delete lowdb.data.stats[date];
          changed = true;
        }
      }
      if (changed) void lowdb.write().catch(() => undefined);
    } else if (sqliteDb) {
      const rows = sqliteDb.prepare("SELECT stats_key FROM shift_stats").all() as any[];
      const del = sqliteDb.prepare("DELETE FROM shift_stats WHERE stats_key = ?");
      for (const row of rows) {
        const date = String(row.stats_key).split(".")[3];
        if (date && date < cutoff) del.run(row.stats_key);
      }
    }
  } catch (error) {
    console.error("[SHIFT] 清理旧统计失败:", error);
  }
}

// 面板表单待提交状态（新增规则 / 导入 / 备份的输入项，内存保存不落盘）
const panelPending = {
  newSource: "",
  newTarget: "",
  newSilent: false,
  newHandleEdited: false,
  newTypes: [] as string[],
  newTopic: "",
  newFilters: "",
  newWhitelist: false,
  newPatterns: "",
  newExtras: "" as string, // JSON: 细致筛选+自定义后缀
  importData: "",
  backupSource: "",
  backupTarget: "",
  backupAsc: false,
  backupResumeId: "",
};

function stripHtmlText(s: string): string {
  return String(s || "")
    .replace(/<[^>]+>/g, "")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&amp;/g, "&")
    .trim();
}

function ruleSourceLabel(sourceId: number, rule: ShiftRule): string {
  return stripHtmlText(rule.source_display || "") || String(sourceId);
}

function ruleTargetLabel(rule: ShiftRule): string {
  return stripHtmlText(rule.target_display || "") || String(rule.target_id);
}

function ruleSummary(sourceId: number, rule: ShiftRule): string {
  const parts = [
    rule.paused ? "⏸️ 已暂停" : "▶️ 运行中",
    `选项: ${(rule.options || []).join(" ") || "all"}`,
    rule.whitelistMode
      ? `白名单: ${(rule.whitelistPatterns || []).length} 个正则`
      : `过滤: ${(rule.filters || []).length} 个关键词`,
    ruleExtrasSummary(rule),
  ].filter(Boolean);
  return parts.join(" · ");
}

function panelRuleKey(sourceId: number, field: string): string {
  return `rule_${String(sourceId).replace("-", "m")}_${field}`;
}

function parsePanelRuleKey(
  key: string
): { sourceId: number; field: string } | null {
  const m = key.match(/^rule_(m?\d+)_(paused|options|filters|whitelist|patterns|delete|target|extras)$/);
  if (!m) return null;
  return { sourceId: Number(m[1].replace(/^m/, "-")), field: m[2] };
}

function splitPanelLines(value: unknown): string[] {
  return String(value ?? "")
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function splitPanelTags(value: unknown): string[] {
  if (Array.isArray(value)) return value.map((v) => String(v).trim()).filter(Boolean);
  return String(value ?? "").split(/\s+/).filter(Boolean);
}

/** 面板输入的对话标识：@用户名 / 数字 ID / t.me 链接（邀请链接不支持）。 */
function normalizePanelChatInput(raw: string): string {
  const s = String(raw || "").trim();
  const m = s.match(/^https?:\/\/t\.me\/(.+)$/i);
  if (m && !m[1].startsWith("+")) return m[1].split("/")[0];
  return s;
}

function buildStatsOverview(): string {
  const bySource = new Map<string, { total: number; dates: Map<string, number> }>();
  const add = (sourceId: string, date: string, total: number) => {
    if (!bySource.has(sourceId)) bySource.set(sourceId, { total: 0, dates: new Map() });
    const entry = bySource.get(sourceId)!;
    entry.total += total;
    entry.dates.set(date, (entry.dates.get(date) || 0) + total);
  };
  try {
    if (useLowdb && lowdb?.data?.stats) {
      for (const [date, sources] of Object.entries(lowdb.data.stats)) {
        for (const [sourceId, data] of Object.entries(sources as any)) {
          add(sourceId, date, Number((data as any)?.total) || 0);
        }
      }
    } else if (sqliteDb) {
      const rows = sqliteDb.prepare("SELECT * FROM shift_stats").all() as any[];
      for (const row of rows) {
        const parts = String(row.stats_key).split(".");
        if (parts.length < 4) continue;
        try {
          add(parts[2], parts[3], Number(JSON.parse(row.stats_data)?.total) || 0);
        } catch {}
      }
    }
  } catch (error) {
    return `统计读取失败: ${error instanceof Error ? error.message : String(error)}`;
  }
  if (!bySource.size) return "暂无转发统计数据";
  const rules = new Map(getAllShiftRules().map((r) => [String(r.sourceId), r.rule]));
  const lines: string[] = [];
  for (const [sourceId, entry] of bySource) {
    const rule = rules.get(sourceId);
    const label = rule ? ruleSourceLabel(Number(sourceId), rule) : `ID ${sourceId}`;
    lines.push(`源: ${label} · 总转发: ${entry.total} 条`);
    const recent = [...entry.dates.keys()].sort().reverse().slice(0, 7);
    for (const date of recent) lines.push(`  ${date}: ${entry.dates.get(date)} 条`);
  }
  return lines.join("\n");
}

function buildBackupsOverview(): string {
  const tasks = new Map<string, BackupTask>();
  try {
    if (useLowdb && lowdb?.data?.backups) {
      for (const [id, task] of Object.entries(lowdb.data.backups)) {
        tasks.set(id, task as BackupTask);
      }
    }
    const live = (BackupManager as any).tasks as Map<string, OwnedBackupTask> | undefined;
    if (live) for (const [id, owned] of live) tasks.set(id, owned.task);
  } catch {}
  if (!tasks.size) return "暂无备份任务";
  return [...tasks.entries()]
    .sort((a, b) => String(b[1].startedAt).localeCompare(String(a[1].startedAt)))
    .slice(0, 20)
    .map(([id, t]) => {
      const progress =
        t.totalMessages > 0
          ? `${Math.round((t.processedMessages / t.totalMessages) * 100)}% (${t.processedMessages}/${t.totalMessages})`
          : `${t.processedMessages}/?`;
      return [
        `${id}`,
        `状态: ${t.status} · 进度: ${progress} · 失败: ${t.failedMessages} 条`,
        `${t.sourceId} → ${t.targetId} · ${t.reverse ? "正序（旧→新）" : "倒序（新→旧）"}`,
        `开始: ${t.startedAt}${t.completedAt ? ` · 完成: ${t.completedAt}` : ""}`,
      ].join("\n");
    })
    .join("\n\n");
}

async function panelCreateRule(): Promise<void> {
  const sourceInput = normalizePanelChatInput(panelPending.newSource);
  const targetInput = normalizePanelChatInput(panelPending.newTarget);
  if (!sourceInput || !targetInput) {
    throw new Error("请先填写新增规则的源和目标，再打开创建开关");
  }
  const invalidTypes = panelPending.newTypes.filter((t) => !AVAILABLE_OPTIONS.has(t));
  if (invalidTypes.length) {
    throw new Error(`无效的消息类型: ${invalidTypes.join(" ")}（可选 text/photo/document/video/sticker/animation/voice/audio/all）`);
  }
  const client = await getGlobalClient();
  let source: any;
  let target: any;
  try {
    source = await resolveTarget(client, sourceInput, 0);
  } catch (e: any) {
    throw new Error(e?.message?.includes("尚未加入") ? e.message : `源对话无效: ${sourceInput}（请检查频道/群组 ID、用户名或邀请链接）`);
  }
  try {
    target = await resolveTarget(client, targetInput, 0);
  } catch (e: any) {
    throw new Error(e?.message?.includes("尚未加入") ? e.message : `目标对话无效: ${targetInput}（请检查频道/群组 ID、用户名或邀请链接）`);
  }
  const sourceId = normalizeChatId(source);
  const targetId = normalizeChatId(target);
  const { isCircular, message } = await isCircularForward(
    sourceId,
    targetId,
    new Map([
      [sourceId, stripHtmlText(getDisplayName(source))],
      [targetId, stripHtmlText(getDisplayName(target))],
    ])
  );
  if (isCircular) throw new Error(message);
  const options = new Set<string>(panelPending.newTypes);
  if (panelPending.newSilent) options.add("silent");
  if (panelPending.newHandleEdited) options.add("handle_edited");
  const topic = panelPending.newTopic.trim();
  if (topic) {
    if (!/^\d+$/.test(topic)) throw new Error("话题 ID 必须是数字");
    options.add(`replyTo:${topic}`);
  }
  let sourceDisplay: string | undefined;
  let targetDisplay: string | undefined;
  if (useLowdb) {
    try {
      const [fs_, ft] = await Promise.all([formatEntity(source), formatEntity(target)]);
      sourceDisplay = fs_.display;
      targetDisplay = ft.display;
    } catch {}
  }
  // 与命令 set 语义一致：同源已有规则直接覆盖，过滤词重置为空
  const patterns = [...new Set(splitPanelLines(panelPending.newPatterns))].slice(0, 100);
  for (const pattern of patterns) {
    try {
      new RegExp(pattern, "i");
    } catch {
      throw new Error(`无效的白名单正则: ${pattern}`);
    }
  }
  const rule: ShiftRule = {
    target_id: targetId,
    options: Array.from(options),
    target_type: source.className === "User" ? "user" : "chat",
    paused: false,
    created_at: new Date().toISOString(),
    filters: [...new Set(splitPanelLines(panelPending.newFilters))].slice(0, 200),
    whitelistMode: panelPending.newWhitelist,
    whitelistPatterns: patterns,
  };
  if (panelPending.newExtras) {
    try { Object.assign(rule, JSON.parse(panelPending.newExtras)); } catch { throw new Error("细致筛选参数无效"); }
  }
  normalizeRuleExtras(rule);
  if (useLowdb) {
    rule.source_display = sourceDisplay || htmlEscape(getDisplayName(source));
    rule.target_display = targetDisplay || htmlEscape(getDisplayName(target));
  }
  if (!saveShiftRule(sourceId, rule)) throw new Error("保存转发规则失败");
  panelPending.newSource = "";
  panelPending.newTarget = "";
  panelPending.newTopic = "";
  panelPending.newFilters = "";
  panelPending.newPatterns = "";
  panelPending.newWhitelist = false;
  panelPending.newSilent = false;
  panelPending.newHandleEdited = false;
  panelPending.newTypes = [];
  panelPending.newExtras = "";
}

async function panelImportRules(): Promise<void> {
  const inputData = panelPending.importData.trim();
  if (!inputData) throw new Error("请先在导入文本域粘贴 Base64 数据，再打开确认开关");
  if (inputData.length > 1024 * 1024) throw new Error("导入数据过大（上限 1MB）");
  let jsonData: string;
  try {
    jsonData = Buffer.from(inputData, "base64").toString("utf-8");
    JSON.parse(jsonData);
  } catch {
    jsonData = inputData;
  }
  // 与命令 import 一致：覆盖模式，全部现有规则被导入数据替换
  await importRules(jsonData, false);
  panelPending.importData = "";
}

function panelCleanBrokenRules(): void {
  if (!useLowdb || !lowdb) return;
  const validRules: { [key: string]: ShiftRule } = {};
  for (const [sourceId, rule] of Object.entries(lowdb.data.rules)) {
    if (rule && typeof rule === "object" && (rule as any).target_id) {
      validRules[sourceId] = rule as ShiftRule;
    }
  }
  lowdb.data.rules = validRules;
  void lowdb.write().catch(() => undefined);
  ruleCache.clear();
}

async function panelStartBackup(): Promise<void> {
  const sourceInput = normalizePanelChatInput(panelPending.backupSource);
  const targetInput = normalizePanelChatInput(panelPending.backupTarget);
  if (!sourceInput || !targetInput) {
    throw new Error("请先填写备份的源和目标，再打开启动开关");
  }
  const client = await getGlobalClient();
  let source: any;
  let target: any;
  try {
    source = await resolveTarget(client, sourceInput, 0);
    target = await resolveTarget(client, targetInput, 0);
  } catch {
    throw new Error("解析备份源/目标对话失败，请检查 ID 或用户名格式");
  }
  const taskId = await BackupManager.startBackup(
    normalizeChatId(source),
    normalizeChatId(target),
    { batchSize: 50, delayMs: 500, reverse: panelPending.backupAsc }
  );
  panelPending.backupResumeId = taskId;
}


// ==================== 面板可选实体（对话列表 + 发送权限检测） ====================
// 「选择」按钮的数据源：自动检测对话列表（主列表 + 归档）中的实体，
// 按 MTProto 实体字段判断能否读（作源）/ 能否发（作目标）：
// - 广播频道：创建者或管理员 postMessages 权限才能发，普通订阅者不能
// - 超级群：创建者/管理员可发；普通成员看个人 bannedRights 与群
//   defaultBannedRights 的 sendMessages（过期限制视为已解除）
// - 基础群：创建者/管理员可发；普通成员看 defaultBannedRights
// - 私聊/机器人/收藏夹：有对话即可发（已删除账号除外）
// 结果缓存 10 分钟，面板刷新按钮强制重检；单次上限 1000 条防 FLOOD_WAIT。
interface PanelDialogEntity {
  id: number;
  name: string;
  username?: string;
  type: "self" | "user" | "bot" | "group" | "supergroup" | "channel";
  typeLabel: string;
  canRead: boolean;
  canSend: boolean;
  archived?: boolean;
}

const DIALOG_ENTITIES_TTL_MS = 10 * 60 * 1000;
const DIALOG_ENTITIES_LIMIT = 1000;
let dialogEntitiesCache: {
  at: number;
  items: PanelDialogEntity[];
  truncated: boolean;
} | null = null;
let dialogEntitiesInflight: Promise<{
  at: number;
  items: PanelDialogEntity[];
  truncated: boolean;
}> | null = null;

function bannedSendActive(rights: any): boolean {
  if (!rights?.sendMessages) return false;
  const until = Number(rights.untilDate) || 0;
  // untilDate=0 表示永久；已过期的限制视为解除
  return until === 0 || until > Math.floor(Date.now() / 1000);
}

function dialogEntityInfo(entity: any, archived: boolean): PanelDialogEntity | null {
  if (!entity || entity.className === "UserEmpty" || entity.className === "ChatEmpty") return null;
  if (entity.className === "ChannelForbidden" || entity.className === "ChatForbidden") return null;
  if (entity.left || entity.deactivated || entity.migratedTo) return null;
  const id = normalizeChatId(entity);
  if (!Number.isFinite(id) || id === 0) return null;
  const username =
    entity.username ||
    (Array.isArray(entity.usernames) ? entity.usernames.find((u: any) => u?.active)?.username || entity.usernames[0]?.username : undefined);
  const base = { id, username: username || undefined, archived: archived || undefined };

  if (entity.className === "User") {
    if (entity.deleted) return null;
    const name = entity.self
      ? "收藏夹（自己）"
      : [entity.firstName, entity.lastName].filter(Boolean).join(" ") ||
        (username ? `@${username}` : `ID ${id}`);
    return {
      ...base,
      name,
      type: entity.self ? "self" : entity.bot ? "bot" : "user",
      typeLabel: entity.self ? "收藏夹" : entity.bot ? "机器人" : "私聊",
      canRead: true,
      canSend: true,
    };
  }
  if (entity.className === "Chat") {
    const canSend =
      !!entity.creator ||
      !!entity.adminRights ||
      !bannedSendActive(entity.defaultBannedRights);
    return {
      ...base,
      name: entity.title || `ID ${id}`,
      type: "group",
      typeLabel: "群组",
      canRead: true,
      canSend,
    };
  }
  if (entity.className === "Channel") {
    if (entity.broadcast) {
      const canSend = !!entity.creator || !!entity.adminRights?.postMessages;
      return {
        ...base,
        name: entity.title || `ID ${id}`,
        type: "channel",
        typeLabel: "频道",
        canRead: true,
        canSend,
      };
    }
    const canSend =
      !!entity.creator ||
      !!entity.adminRights ||
      (!bannedSendActive(entity.bannedRights) &&
        !bannedSendActive(entity.defaultBannedRights));
    return {
      ...base,
      name: entity.title || `ID ${id}`,
      type: "supergroup",
      typeLabel: entity.forum ? "论坛群" : "超级群",
      canRead: true,
      canSend,
    };
  }
  return null;
}

async function fetchDialogEntities(): Promise<{
  at: number;
  items: PanelDialogEntity[];
  truncated: boolean;
}> {
  const client = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未初始化");
  const items: PanelDialogEntity[] = [];
  const seen = new Set<number>();
  let truncated = false;
  // 主列表与归档分开拉（归档在 folder 1），顺序执行避免并发触发限流；
  // getDialogs 内部按 100 条/页分页，这里只给总上限。
  for (const folder of [undefined, 1] as Array<number | undefined>) {
    if (items.length >= DIALOG_ENTITIES_LIMIT) {
      truncated = true;
      break;
    }
    let dialogs: any[];
    try {
      dialogs = (await client.getDialogs({
        limit: DIALOG_ENTITIES_LIMIT - items.length,
        ...(folder !== undefined ? { folder } : {}),
      } as any)) as any[];
    } catch (e: any) {
      const flood = String(e?.message || "").match(/FLOOD_WAIT_(\d+)/i);
      const seconds = Number(e?.seconds) || (flood ? Number(flood[1]) : 0);
      if (seconds > 0) {
        throw new Error(`Telegram 限流，请 ${seconds} 秒后再点刷新检测`);
      }
      throw new Error(`检测对话列表失败: ${e?.message || "未知错误"}`);
    }
    if (dialogs.length >= DIALOG_ENTITIES_LIMIT - items.length) truncated = true;
    for (const dialog of dialogs) {
      const info = dialogEntityInfo(dialog?.entity, folder === 1);
      if (!info || seen.has(info.id)) continue;
      seen.add(info.id);
      items.push(info);
    }
  }
  return { at: Date.now(), items, truncated };
}

/** 刷新可选实体列表；force=false 时 10 分钟内直接用缓存。并发刷新合并为一次。 */
async function refreshDialogEntities(force: boolean) {
  if (
    !force &&
    dialogEntitiesCache &&
    Date.now() - dialogEntitiesCache.at < DIALOG_ENTITIES_TTL_MS
  ) {
    return dialogEntitiesCache;
  }
  if (!dialogEntitiesInflight) {
    dialogEntitiesInflight = fetchDialogEntities()
      .then((result) => {
        dialogEntitiesCache = result;
        return result;
      })
      .finally(() => {
        dialogEntitiesInflight = null;
      });
  }
  return dialogEntitiesInflight;
}

const shiftPanelAdapter: PanelSettingsAdapter = {
  id: "shift",
  title: "shift 转发规则",
  description:
    "智能转发方案：源和目标可点「选择」从对话列表挑（目标只列有发送权限的），选转发类型与处理方案后点「添加方案」保存；方案列表点开可查看详情并修改设置。所有方案禁止循环转发，修改热生效",
  category: "插件配置",
  icon: "🚀",
  getSchema: async (): Promise<PanelSettingField[]> => {
    await dbReady;
    const rules = getAllShiftRules();
    const fields: PanelSettingField[] = [
      {
        key: "rules_overview",
        label: "转发规则列表",
        type: "user-list",
        userListReadonly: true,
        userListCountUnit: "条",
        description:
          "源 → 目标、运行/暂停状态、选项、过滤词或白名单正则数。点刷新实时拉取；逐条管理用下方每条规则的开关与文本域",
      },
    ];
    rules.forEach(({ sourceId, rule }, i) => {
      const title = `规则 ${i + 1}：${ruleSourceLabel(sourceId, rule)} → ${ruleTargetLabel(rule)}`;
      fields.push(
        {
          key: panelRuleKey(sourceId, "target"),
          label: `${title} · 目标`,
          type: "string",
          placeholder: "@群组用户名 / -100… ID / t.me 链接",
          description: "修改转发目标，保存后热生效；源不变，过滤词与白名单保留",
        },
        {
          key: panelRuleKey(sourceId, "paused"),
          label: `${title} · 暂停`,
          type: "boolean",
          description: `${ruleSummary(sourceId, rule)}。打开暂停、关闭恢复，与命令 pause/resume 一致`,
        },
        {
          key: panelRuleKey(sourceId, "options"),
          label: `${title} · 选项`,
          type: "tag-list",
          tagPlaceholder: "silent / handle_edited / photo…",
          description:
            "转发选项标签：silent 静音、handle_edited 监听编辑、消息类型 text/photo/document/video/sticker/animation/voice/audio/all（无类型标签 = 全部），replyTo:话题ID 指定话题",
        },
        {
          key: panelRuleKey(sourceId, "filters"),
          label: `${title} · 过滤词（黑名单）`,
          type: "textarea",
          description: "每行一个关键词，消息包含任一关键词不转发；白名单模式开启时不生效",
        },
        {
          key: panelRuleKey(sourceId, "whitelist"),
          label: `${title} · 白名单模式`,
          type: "boolean",
          description: "开启后仅转发匹配下方正则的消息，过滤词不生效",
        },
        {
          key: panelRuleKey(sourceId, "patterns"),
          label: `${title} · 白名单正则`,
          type: "textarea",
          collapseWhen: { key: panelRuleKey(sourceId, "whitelist"), equals: false },
          description: "每行一个正则表达式（不区分大小写），任一匹配即转发；白名单开启且为空时全部不转发",
        },
        {
          key: panelRuleKey(sourceId, "extras"),
          label: `${title} · 细致筛选与自定义后缀（JSON）`,
          type: "textarea",
          description: "senderMode/senderList/senderKind/linkMode(only=仅含链接)/onlyExts/excludeExts/minSizeMB/maxSizeMB/originMode/customExt/customExtMode；多条件 AND，留空 JSON {} 为不限",
        },
        {
          key: panelRuleKey(sourceId, "delete"),
          label: `${title} · 删除此规则`,
          type: "boolean",
          description: "打开即删除该规则并自动复位，删除后重新打开本页刷新列表",
        }
      );
    });
    fields.push(
      {
        key: "new_source",
        label: "新增规则 · 源",
        type: "string",
        placeholder: "@频道用户名 / -100… ID / t.me 链接",
        description: "源对话，与命令 shift set 的源参数一致",
      },
      {
        key: "new_target",
        label: "新增规则 · 目标",
        type: "string",
        placeholder: "@群组用户名 / -100… ID / t.me 链接",
        description: "目标对话；同源已有规则将被覆盖且过滤词清空（与命令 set 一致）",
      },
      { key: "new_silent", label: "新增规则 · 静音转发（silent）", type: "boolean" },
      {
        key: "new_handle_edited",
        label: "新增规则 · 监听编辑（handle_edited）",
        type: "boolean",
      },
      {
        key: "new_types",
        label: "新增规则 · 消息类型",
        type: "tag-list",
        tagPlaceholder: "text / photo / all…",
        description:
          "只转发这些类型：text/photo/document/video/sticker/animation/voice/audio/all；留空 = 全部类型",
      },
      {
        key: "new_topic",
        label: "新增规则 · 话题 ID（可选）",
        type: "string",
        placeholder: "留空 = 不指定话题",
        description: "目标为论坛群组时转发到该话题，等同命令的目标|TopicID",
      },
      {
        key: "new_filters",
        label: "新增规则 · 过滤词（黑名单）",
        type: "textarea",
        description: "每行一个关键词，包含任一关键词不转发；白名单模式开启时不生效",
      },
      {
        key: "new_whitelist",
        label: "新增规则 · 白名单模式",
        type: "boolean",
        description: "开启后仅转发匹配白名单正则的消息",
      },
      {
        key: "new_patterns",
        label: "新增规则 · 白名单正则",
        type: "textarea",
        collapseWhen: { key: "new_whitelist", equals: false },
        description: "每行一个正则表达式（不区分大小写）",
      },
      {
        key: "new_extras",
        label: "新增规则 · 细致筛选与自定义后缀（JSON）",
        type: "textarea",
        description: "同上；面板方案编辑器里有可视化设置，此处为通用表单兜底",
      },
      {
        key: "new_create",
        label: "新增规则 · 创建",
        type: "boolean",
        description: "填好源和目标后打开即创建并自动复位；创建后重新打开本页在列表中管理",
      },
      {
        key: "entities_refresh",
        label: "可选实体 · 刷新检测",
        type: "boolean",
        description:
          "打开即重新检测对话列表中有发送权限的实体并自动复位；源/目标旁的「选择」按钮使用该列表",
      },
      {
        key: "cfg_auto_clean",
        label: "全局 · 自动清理旧统计",
        type: "boolean",
        description: "开启后按保留天数自动删除过期的按日转发统计",
      },
      {
        key: "cfg_retention_days",
        label: "全局 · 统计保留天数",
        type: "number",
        min: 1,
        max: 365,
        default: 30,
        collapseWhen: { key: "cfg_auto_clean", equals: false },
        description: "1–365 天，超出自动收敛到边界",
      },
      {
        key: "cfg_chain",
        label: "全局 · 链式转发",
        type: "boolean",
        description: "开启后消息转发到目标后，若目标本身是另一条规则的源，继续向下转发（深度上限 5）",
      },
      {
        key: "stats_overview",
        label: "转发统计（只读展示）",
        type: "textarea",
        maxLength: 20000,
        description: "各源总转发与最近 7 天明细；编辑不保存，重新打开本页刷新",
      },
      {
        key: "backups_overview",
        label: "备份任务状态（只读展示）",
        type: "textarea",
        maxLength: 20000,
        description: "最近 20 个备份任务的状态/进度/失败数；编辑不保存，重新打开本页刷新",
      },
      {
        key: "backup_source",
        label: "备份 · 源",
        type: "string",
        placeholder: "@频道用户名 / -100… ID",
        description: "历史消息备份的源对话，与命令 shift backup 一致",
      },
      {
        key: "backup_target",
        label: "备份 · 目标",
        type: "string",
        placeholder: "@群组用户名 / -100… ID",
      },
      {
        key: "backup_asc",
        label: "备份 · 正序（旧→新）",
        type: "boolean",
        description: "关闭为默认倒序（新→旧）；等同命令的 --asc",
      },
      {
        key: "backup_start",
        label: "备份 · 启动",
        type: "boolean",
        description: "打开即启动备份并自动复位，任务 ID 自动填入下方恢复框；同时只允许一个备份运行",
      },
      {
        key: "backup_resume_id",
        label: "备份 · 恢复任务 ID",
        type: "string",
        placeholder: "backup_…",
      },
      {
        key: "backup_resume",
        label: "备份 · 恢复中断任务",
        type: "boolean",
        description: "打开即恢复上方任务 ID 的中断备份并自动复位",
      },
      {
        key: "export_data",
        label: "导出规则（Base64）",
        type: "textarea",
        maxLength: 200000,
        description: "当前全部规则的 Base64 导出，与命令 export 一致，复制保存；编辑不生效",
      },
      {
        key: "import_data",
        label: "导入规则（Base64）",
        type: "textarea",
        maxLength: 200000,
        description: "粘贴 export 导出的 Base64（也兼容直接粘贴 JSON）；仅粘贴不执行，需再打开下方确认开关",
      },
      {
        key: "import_confirm",
        label: "导入 · 确认覆盖全部规则",
        type: "boolean",
        description:
          "打开即执行导入并自动复位：覆盖模式，现有全部规则被导入数据替换（与命令 import 一致），不可撤销，请先复制上方导出备份",
      },
      {
        key: "clean_broken",
        label: "清理损坏规则",
        type: "boolean",
        description: "打开即清理无目标的损坏规则数据并自动复位，与命令 clean 一致",
      },
      {
        key: "migrate_lowdb",
        label: "迁移到 lowdb",
        type: "boolean",
        description: "仅 SQLite 旧库需要：打开即迁移并自动复位，与命令 migrate 一致；已是 lowdb 时报错提示",
      }
    );
    return fields;
  },
  getValues: async (): Promise<Record<string, unknown>> => {
    await dbReady;
    const rules = getAllShiftRules();
    const cfg = getShiftConfig();
    const values: Record<string, unknown> = {
      rules_overview: rules.map(({ sourceId, rule }) => ({
        id: sourceId,
        name: `${ruleSourceLabel(sourceId, rule)} → ${ruleTargetLabel(rule)}`,
        result: ruleSummary(sourceId, rule),
        time: rule.created_at,
      })),
      new_source: panelPending.newSource,
      new_target: panelPending.newTarget,
      new_silent: panelPending.newSilent,
      new_handle_edited: panelPending.newHandleEdited,
      new_types: panelPending.newTypes.join(" "),
      new_topic: panelPending.newTopic,
      new_filters: panelPending.newFilters,
      new_whitelist: panelPending.newWhitelist,
      new_patterns: panelPending.newPatterns,
      new_extras: panelPending.newExtras,
      rules_detail: rules.map(({ sourceId, rule }) => ({
        sourceId,
        sourceLabel: ruleSourceLabel(sourceId, rule),
        targetId: rule.target_id,
        targetLabel: ruleTargetLabel(rule),
        paused: !!rule.paused,
        options: rule.options || [],
        filters: rule.filters || [],
        whitelistMode: !!rule.whitelistMode,
        whitelistPatterns: rule.whitelistPatterns || [],
        senderMode: rule.senderMode || "any",
        senderList: rule.senderList || [],
        senderKind: rule.senderKind || "any",
        linkMode: rule.linkMode || "any",
        onlyExts: rule.onlyExts || [],
        excludeExts: rule.excludeExts || [],
        minSizeMB: rule.minSizeMB || 0,
        maxSizeMB: rule.maxSizeMB || 0,
        originMode: rule.originMode || "any",
        customExt: rule.customExt || "",
        customExtMode: rule.customExtMode || "replace",
        extrasSummary: ruleExtrasSummary(rule),
        created_at: rule.created_at || "",
        summary: ruleSummary(sourceId, rule),
      })),
      new_create: false,
      dialog_entities: dialogEntitiesCache?.items ?? null,
      dialog_entities_at: dialogEntitiesCache?.at ?? 0,
      dialog_entities_truncated: dialogEntitiesCache?.truncated ?? false,
      entities_refresh: false,
      cfg_auto_clean: cfg.autoCleanOldStats,
      cfg_retention_days: cfg.statsRetentionDays,
      cfg_chain: cfg.enableChainForwarding,
      stats_overview: buildStatsOverview(),
      backups_overview: buildBackupsOverview(),
      backup_source: panelPending.backupSource,
      backup_target: panelPending.backupTarget,
      backup_asc: panelPending.backupAsc,
      backup_start: false,
      backup_resume_id: panelPending.backupResumeId,
      backup_resume: false,
      export_data: Buffer.from(await exportRules(), "utf-8").toString("base64"),
      import_data: panelPending.importData,
      import_confirm: false,
      clean_broken: false,
      migrate_lowdb: false,
    };
    for (const { sourceId, rule } of rules) {
      values[panelRuleKey(sourceId, "target")] = String(rule.target_id);
      values[panelRuleKey(sourceId, "paused")] = !!rule.paused;
      values[panelRuleKey(sourceId, "options")] = (rule.options || []).join(" ");
      values[panelRuleKey(sourceId, "filters")] = (rule.filters || []).join("\n");
      values[panelRuleKey(sourceId, "whitelist")] = !!rule.whitelistMode;
      values[panelRuleKey(sourceId, "patterns")] = (rule.whitelistPatterns || []).join("\n");
      values[panelRuleKey(sourceId, "extras")] = JSON.stringify({
        senderMode: rule.senderMode || "any", senderList: rule.senderList || [],
        senderKind: rule.senderKind || "any", linkMode: rule.linkMode || "any",
        onlyExts: rule.onlyExts || [], excludeExts: rule.excludeExts || [],
        minSizeMB: rule.minSizeMB || 0, maxSizeMB: rule.maxSizeMB || 0,
        originMode: rule.originMode || "any", customExt: rule.customExt || "",
        customExtMode: rule.customExtMode || "replace",
      });
      values[panelRuleKey(sourceId, "delete")] = false;
    }
    return values;
  },
  setValues: async (patch: Record<string, unknown>): Promise<void> => {
    await dbReady;
    const triggers: string[] = [];
    for (const [key, value] of Object.entries(patch)) {
      // 只读展示字段：热保存回写直接忽略
      if (
        key === "rules_overview" ||
        key === "stats_overview" ||
        key === "backups_overview" ||
        key === "export_data" ||
        key === "rules_detail" ||
        key === "dialog_entities" ||
        key === "dialog_entities_at" ||
        key === "dialog_entities_truncated"
      ) {
        continue;
      }
      switch (key) {
        case "new_source":
          panelPending.newSource = String(value ?? "");
          continue;
        case "new_target":
          panelPending.newTarget = String(value ?? "");
          continue;
        case "new_silent":
          panelPending.newSilent = value === true;
          continue;
        case "new_handle_edited":
          panelPending.newHandleEdited = value === true;
          continue;
        case "new_types":
          panelPending.newTypes = splitPanelTags(value);
          continue;
        case "new_topic":
          panelPending.newTopic = String(value ?? "");
          continue;
        case "new_filters":
          panelPending.newFilters = String(value ?? "");
          continue;
        case "new_whitelist":
          panelPending.newWhitelist = value === true;
          continue;
        case "new_patterns":
          panelPending.newPatterns = String(value ?? "");
          continue;
        case "new_extras":
          panelPending.newExtras = String(value ?? "");
          continue;
        case "import_data":
          panelPending.importData = String(value ?? "");
          continue;
        case "backup_source":
          panelPending.backupSource = String(value ?? "");
          continue;
        case "backup_target":
          panelPending.backupTarget = String(value ?? "");
          continue;
        case "backup_asc":
          panelPending.backupAsc = value === true;
          continue;
        case "backup_resume_id":
          panelPending.backupResumeId = String(value ?? "");
          continue;
        case "cfg_auto_clean":
          await saveShiftConfig({ autoCleanOldStats: value === true });
          continue;
        case "cfg_retention_days":
          await saveShiftConfig({
            statsRetentionDays: Math.min(365, Math.max(1, Number(value) || 30)),
          });
          continue;
        case "cfg_chain":
          await saveShiftConfig({ enableChainForwarding: value === true });
          continue;
        case "entities_refresh":
        case "new_create":
        case "import_confirm":
        case "clean_broken":
        case "migrate_lowdb":
        case "backup_start":
        case "backup_resume":
          if (value === true) triggers.push(key);
          continue;
      }
      const parsed = parsePanelRuleKey(key);
      if (!parsed) continue;
      const { sourceId, field } = parsed;
      if (field === "delete") {
        if (value === true) {
          if (!deleteShiftRule(sourceId)) throw new Error(`删除规则失败: ${sourceId}`);
        }
        continue;
      }
      const entry = getAllShiftRules().find((r) => r.sourceId === sourceId);
      if (!entry) throw new Error(`规则不存在（可能已被删除）: ${sourceId}，请重新打开本页刷新`);
      const rule = entry.rule;
      if (field === "target") {
        const targetInput = normalizePanelChatInput(String(value ?? ""));
        if (!targetInput) throw new Error("目标不能为空");
        if (targetInput === String(rule.target_id)) continue;
        const client = await getGlobalClient();
        let target: any;
        try {
          target = await resolveTarget(client, targetInput, 0);
        } catch (e: any) {
          throw new Error(e?.message?.includes("尚未加入") ? e.message : `目标对话无效: ${targetInput}`);
        }
        const targetId = normalizeChatId(target);
        if (targetId === rule.target_id) continue;
        const { isCircular, message } = await isCircularForward(
          sourceId,
          targetId,
          new Map([[targetId, stripHtmlText(getDisplayName(target))]])
        );
        if (isCircular) throw new Error(message);
        rule.target_id = targetId;
        if (useLowdb) {
          try {
            rule.target_display = (await formatEntity(target)).display;
          } catch {
            rule.target_display = htmlEscape(getDisplayName(target));
          }
        }
      } else if (field === "extras") {
        let parsedExtras: any;
        try { parsedExtras = JSON.parse(String(value ?? "{}")); } catch { throw new Error("细致筛选 JSON 无效"); }
        if (!parsedExtras || typeof parsedExtras !== "object" || Array.isArray(parsedExtras)) throw new Error("细致筛选必须是 JSON 对象");
        const allowed = ["senderMode","senderList","senderKind","linkMode","onlyExts","excludeExts","minSizeMB","maxSizeMB","originMode","customExt","customExtMode"];
        for (const k of allowed) if (k in parsedExtras) (rule as any)[k] = parsedExtras[k];
        normalizeRuleExtras(rule);
      } else if (field === "paused") {
        rule.paused = value === true;
      } else if (field === "options") {
        const options = [...new Set(splitPanelTags(value))];
        const invalid = options.filter(
          (o) => !AVAILABLE_OPTIONS.has(o) && !/^replyTo:\d+$/.test(o)
        );
        if (invalid.length) {
          throw new Error(
            `无效选项: ${invalid.join(" ")}（可选 silent/handle_edited/text/photo/document/video/sticker/animation/voice/audio/all/replyTo:话题ID）`
          );
        }
        rule.options = options;
      } else if (field === "filters") {
        rule.filters = [...new Set(splitPanelLines(value))].slice(0, 200);
      } else if (field === "whitelist" || field === "patterns") {
        if (!useLowdb) {
          throw new Error("白名单配置需要 lowdb，请先打开下方「迁移到 lowdb」");
        }
        if (field === "whitelist") {
          rule.whitelistMode = value === true;
          if (!rule.whitelistPatterns) rule.whitelistPatterns = [];
        } else {
          const patterns = [...new Set(splitPanelLines(value))].slice(0, 100);
          for (const pattern of patterns) {
            try {
              new RegExp(pattern, "i");
            } catch {
              throw new Error(`无效的正则表达式: ${pattern}`);
            }
          }
          rule.whitelistPatterns = patterns;
        }
      }
      if (!saveShiftRule(sourceId, rule)) throw new Error(`保存规则失败: ${sourceId}`);
    }
    // 触发型动作最后执行，确保同批提交的输入项已落入待提交状态
    for (const trigger of triggers) {
      if (trigger === "entities_refresh") await refreshDialogEntities(true);
      else if (trigger === "new_create") await panelCreateRule();
      else if (trigger === "import_confirm") await panelImportRules();
      else if (trigger === "clean_broken") panelCleanBrokenRules();
      else if (trigger === "migrate_lowdb") {
        if (!(await migrateToLowdb())) throw new Error("迁移失败或无需迁移（已是 lowdb）");
      } else if (trigger === "backup_start") await panelStartBackup();
      else if (trigger === "backup_resume") {
        const taskId = panelPending.backupResumeId.trim();
        if (!taskId) throw new Error("请先填写要恢复的备份任务 ID");
        if (!BackupManager.getBackupStatus(taskId)) {
          throw new Error(`未找到备份任务: ${taskId}`);
        }
        await BackupManager.resumeBackup(taskId);
      }
    }
  },
};

class ShiftPlugin extends Plugin {
  cleanup(): void {
    cleanupGroupBuffers();
    BackupManager.cleanup();
    ruleCache.clear();
    if (sqliteDb) {
      sqliteDb.close();
      sqliteDb = null;
    }
    if (lowdb?.write) {
      void lowdb.write().catch(() => {});
    }
    lowdb = null;
  }

  description: string = `智能转发助手 - 自动转发消息到指定目标\n\n${help_text}`;
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    shift: async (msg) => {
      const client = await getGlobalClient();
      if (!client) {
        await msg.edit({
          text: "❌ <b>客户端未初始化</b>",
          parseMode: "html",
        });
        return;
      }

      await dbReady;

      // 标准参数解析模式
      const lines = msg.message?.trim()?.split(/\r?\n/g) || [];
      const parts = lines?.[0]?.split(/\s+/) || [];
      const [, ...args] = parts; // 跳过命令本身
      const sub = (args[0] || "").toLowerCase();

      // 无参数时显示帮助
      if (!sub) {
        await msg.edit({
          text: HELP_TEXT,
          parseMode: "html",
          linkPreview: false,
        });
        return;
      }

      // 处理 help 命令
      if (sub === "help" || sub === "h") {
        await msg.edit({
          text: HELP_TEXT,
          parseMode: "html",
          linkPreview: false,
        });
        return;
      }

      try {
        // Migrate command - 迁移到 lowdb
        if (sub === "migrate") {
          if (await migrateToLowdb()) {
            await msg.edit({
              text: `✅ <b>成功迁移到 lowdb 数据库</b>\n\n性能提升，功能增强！`,
              parseMode: "html",
            });
          } else {
            await msg.edit({
              text: `❌ <b>迁移失败或无需迁移</b>`,
              parseMode: "html",
            });
          }
          return;
        }

        // Export command - 导出规则
        if (sub === "export") {
          const rules = await exportRules();
          const rulesJson = rules; // exportRules 已返回 JSON 字符串，避免二次 stringify
          const base64Data = Buffer.from(rulesJson, "utf-8").toString("base64");
          await msg.edit({
            text: `📤 <b>导出的规则配置：</b>\n\n<code>${htmlEscape(base64Data)}</code>\n\n💡 复制上述 Base64 编码数据用于导入`,
            parseMode: "html",
          });
          return;
        }

        // Clean command - 清理损坏规则
        if (sub === "clean") {
          let cleanedCount = 0;
          if (useLowdb && lowdb) {
            const validRules: { [key: string]: ShiftRule } = {};
            for (const [sourceId, rule] of Object.entries(lowdb.data.rules)) {
              try {
                if (
                  rule &&
                  typeof rule === "object" &&
                  (rule as any).target_id
                ) {
                  validRules[sourceId] = rule as ShiftRule;
                } else {
                  cleanedCount++;
                }
              } catch {
                cleanedCount++;
              }
            }
            lowdb.data.rules = validRules;
            await lowdb.write();
            ruleCache.clear();
          }

          await msg.edit({
            text: `✅ <b>清理完成</b>\n\n已清理 ${cleanedCount} 个损坏规则`,
            parseMode: "html",
          });
          return;
        }

        // Import command - 导入规则
        if (sub === "import") {
          const inputData = lines.slice(1).join("\n").trim();
          if (inputData.length > 1024 * 1024) { await msg.edit({ text: "❌ <b>导入数据过大（上限 1MB）</b>", parseMode: "html" }); return; }
          if (!inputData) {
            await msg.edit({
              text: `❌ <b>请在第二行提供数据</b>\n\n<b>用法：</b>\n<code>${mainPrefix}shift import\n[Base64编码数据]</code>`,
              parseMode: "html",
            });
            return;
          }

          try {
            let jsonData: string;

            // 尝试Base64解码
            try {
              jsonData = Buffer.from(inputData, "base64").toString("utf-8");
              // 验证是否为有效JSON
              JSON.parse(jsonData);
            } catch {
              // 如果Base64解码失败，尝试直接作为JSON处理
              jsonData = inputData;
            }

            await importRules(jsonData, false);
            await msg.edit({
              text: `✅ <b>成功导入规则配置</b>`,
              parseMode: "html",
            });
          } catch (error: any) {
            await msg.edit({
              text: `❌ <b>导入失败</b>\n\n${htmlEscape(error?.message || "请检查配置数据格式是否正确")}`,
              parseMode: "html",
            });
          }
          return;
        }

        // Set command - create forwarding rule
        if (sub === "set" || sub === "s") {
          const params = args.slice(1);
          if (params.length < 1) {
            await msg.edit({
              text: `❌ <b>参数不足</b>\n\n<b>用法：</b>\n<code>${mainPrefix}shift set [源] [目标] [选项...]</code>\n<code>${mainPrefix}shift set [目标] [选项...]</code> - 使用当前对话作为源`,
              parseMode: "html",
            });
            return;
          }

          let sourceInput: string;
          let targetInput: string;
          let options: Set<string>;
          let extraTokens: string[] = [];

          if (
            params.length === 1 ||
            params.slice(1).every((opt) => AVAILABLE_OPTIONS.has(opt) || isExtraOptionToken(opt))
          ) {
            // shift set [目标] [选项...]：当前对话作为源
            sourceInput = "here";
            targetInput = params[0];
            options = new Set(
              params.slice(1).filter((opt) => AVAILABLE_OPTIONS.has(opt))
            );
            extraTokens = params.slice(1).filter(isExtraOptionToken);
          } else {
            sourceInput = params[0];
            targetInput = params[1];
            options = new Set(
              params.slice(2).filter((opt) => AVAILABLE_OPTIONS.has(opt))
            );
            extraTokens = params.slice(2).filter(isExtraOptionToken);
          }
          const [realTargetInput, ...rest] =
            targetInput
              ?.split(/\s*[|｜]\s*/g)
              .map((i) => i.trim())
              .filter((i) => i.length > 0) || [];
          targetInput = realTargetInput;
          const replyTo = rest?.[0];
          if (replyTo) {
            options.add(`replyTo:${replyTo}`);
          }

          // Resolve source
          let source: any;
          try {
            if (
              sourceInput.toLowerCase() === "here" ||
              sourceInput.toLowerCase() === "me"
            ) {
              const chatId = msg.chatId ? Number(msg.chatId.toString()) : 0;
              source = await client.getEntity(chatId);
            } else {
              const chatId = msg.chatId ? Number(msg.chatId.toString()) : 0;
              source = await resolveTarget(client, sourceInput, chatId);
            }
          } catch (error: any) {
            await msg.edit({
              text: `❌ <b>源对话无效</b>\n\n请检查频道/群组ID或用户名格式`,
              parseMode: "html",
            });
            return;
          }

          // Resolve target
          let target: any;
          try {
            const chatId = msg.chatId ? Number(msg.chatId.toString()) : 0;
            target = await resolveTarget(client, targetInput, chatId);
          } catch (error: any) {
            await msg.edit({
              text: `❌ <b>目标对话无效</b>\n\n请检查频道/群组ID或用户名格式`,
              parseMode: "html",
            });
            return;
          }

          const sourceId = normalizeChatId(source);
          const targetId = normalizeChatId(target);

          // Check for circular forwarding
          const { isCircular, message: circularMsg } = await isCircularForward(
            sourceId,
            targetId,
            new Map([
              [sourceId, stripHtmlText(getDisplayName(source))],
              [targetId, stripHtmlText(getDisplayName(target))],
            ])
          );
          if (isCircular) {
            await msg.edit({
              text: `❌ <b>循环转发检测</b>\n\n${htmlEscape(circularMsg)}`,
              parseMode: "html",
            });
            return;
          }

          let sourceDisplay: string | undefined;
          let targetDisplay: string | undefined;

          if (useLowdb) {
            try {
              const [formattedSource, formattedTarget] = await Promise.all([
                formatEntity(source),
                formatEntity(target),
              ]);
              sourceDisplay = formattedSource.display;
              targetDisplay = formattedTarget.display;
            } catch (error) {
              console.warn("[SHIFT] 无法格式化实体显示名称:", error);
            }
          }

          const rule: ShiftRule = {
            target_id: targetId,
            options: Array.from(options),
            target_type: source.className === "User" ? "user" : "chat",
            paused: false,
            created_at: new Date().toISOString(),
            filters: [],
          };
          applyExtraOptionTokens(rule, extraTokens);

          if (useLowdb) {
            rule.source_display =
              sourceDisplay || htmlEscape(getDisplayName(source));
            rule.target_display =
              targetDisplay || htmlEscape(getDisplayName(target));
          }

          if (saveShiftRule(sourceId, rule)) {
            await msg.edit({
              text: `成功设置转发: ${
                sourceDisplay || htmlEscape(getDisplayName(source))
              } -> ${targetDisplay || htmlEscape(getDisplayName(target))}`,
              parseMode: "html",
            });
          } else {
            await msg.edit({
              text: "❌ <b>保存转发规则失败</b>",
              parseMode: "html",
            });
          }
          return;
        }

        // List command
        if (sub === "list" || sub === "ls") {
          const allRules = getAllShiftRules();
          if (allRules.length === 0) {
            await msg.edit({
              text: `🚫 <b>暂无转发规则</b>\n\n💡 使用 <code>${mainPrefix}shift set</code> 命令创建新的转发规则`,
              parseMode: "html",
            });
            return;
          }

          let output = `✨ 智能转发规则管理\n━━━━━━━━━━━━━━━━━━━━━━\n`;

          for (let i = 0; i < allRules.length; i++) {
            const { sourceId, rule } = allRules[i];
            const status = rule.paused ? "⏸️ 已暂停" : "▶️ 运行中";
            let handle_edited;
            try {
              if (!msg.client) continue;
              let replyTo = undefined;
              const options = [];
              if (rule.options && rule.options.length > 0) {
                for (const option of rule.options) {
                  if (option.startsWith("replyTo:")) {
                    const replyToStr = option.replace("replyTo:", "").trim();
                    const replyToNum = parseInt(replyToStr);
                    if (!isNaN(replyToNum)) {
                      replyTo = replyToNum;
                    }
                  } else if (option === "handle_edited") {
                    handle_edited = true;
                  } else {
                    options.push(option);
                  }
                }
              }

              let sourceDisplayHtml: string;
              let targetDisplayHtml: string;

              if (useLowdb && rule.source_display && rule.target_display) {
                sourceDisplayHtml = rule.source_display;
                targetDisplayHtml = rule.target_display;
              } else {
                const sourceEntity = await msg.client.getEntity(
                  Number(sourceId)
                );
                const targetEntity = await msg.client.getEntity(
                  Number(rule.target_id)
                );
                sourceDisplayHtml = htmlEscape(getDisplayName(sourceEntity));
                targetDisplayHtml = htmlEscape(getDisplayName(targetEntity));
              }

              output += `${i + 1}. ${status}\n`;
              output += `   📤 源: ${sourceDisplayHtml}\n`;
              output += `   📥 目标: ${targetDisplayHtml}\n`;
              if (replyTo) {
                output += `   📬 回复: ${replyTo}\n`;
              }
              if (handle_edited) {
                output += `   ✏️ 监听编辑的消息\n`;
              }
              output += `   🎯 类型: ${options.join(", ") || "all"}\n`;
              if (rule.whitelistMode) {
                output += `   ✅ 白名单: ${rule.whitelistPatterns?.length || 0} 个正则\n`;
              } else {
                output += `   🛡️ 过滤: ${(rule.filters || []).length} 个关键词\n`;
              }
              output += "\n";
            } catch (error) {
              output += `${i + 1}. ⚠️ 规则损坏 (${sourceId})\n\n`;
            }
          }

          await msg.edit({ text: output, parseMode: "html" });
          return;
        }

        // Delete command
        if (sub === "del" || sub === "delete" || sub === "d") {
          if (args.length < 2) {
            await msg.edit({ text: "请提供序号" });
            return;
          }

          const allRules = getAllShiftRules();
          const { indices } = parseIndices(args[1], allRules.length);

          let deletedCount = 0;
          for (const index of indices.sort((a, b) => b - a)) {
            const { sourceId } = allRules[index];
            if (deleteShiftRule(sourceId)) {
              deletedCount++;
            }
          }

          await msg.edit({
            text: `✅ <b>成功删除 ${deletedCount} 条规则</b>`,
            parseMode: "html",
          });
          return;
        }

        // Pause/Resume commands
        if (sub === "pause" || sub === "resume") {
          if (args.length < 2) {
            await msg.edit({
              text: `❌ <b>参数不足</b>\n\n<b>用法：</b> <code>${mainPrefix}shift ${sub} [序号]</code>`,
              parseMode: "html",
            });
            return;
          }

          const allRules = getAllShiftRules();
          const { indices } = parseIndices(args[1], allRules.length);
          const pause = sub === "pause";

          let count = 0;
          for (const index of indices) {
            const { sourceId, rule } = allRules[index];
            rule.paused = pause;
            if (saveShiftRule(sourceId, rule)) {
              count++;
            }
          }

          const actionLabel = htmlEscape(sub);
          await msg.edit({
            text: `✅ <b>成功${actionLabel} ${count} 条规则</b>`,
            parseMode: "html",
          });
          return;
        }

        // Stats command
        if (sub === "stats") {
          try {
            let rows: any[] = [];

            if (useLowdb && lowdb) {
              // 从 lowdb 读取统计
              const stats = lowdb.data.stats;
              for (const [date, sources] of Object.entries(stats)) {
                for (const [sourceId, data] of Object.entries(sources as any)) {
                  rows.push({
                    stats_key: `shift.stats.${sourceId}.${date}`,
                    stats_data: JSON.stringify(data),
                  });
                }
              }
            } else if (sqliteDb) {
              // 从 SQLite 读取
              const stmt = sqliteDb.prepare("SELECT * FROM shift_stats");
              rows = stmt.all() as any[];
            }

            if (rows.length === 0) {
              await msg.edit({
                text: "📊 <b>暂无转发统计数据</b>",
                parseMode: "html",
              });
              return;
            }

            const channelStats: {
              [key: number]: {
                total: number;
                dates: { [key: string]: number };
              };
            } = {};

            for (const row of rows) {
              try {
                const parts = row.stats_key.split(".");
                const sourceId = parseInt(parts[2]);
                const date = parts[3];

                if (!channelStats[sourceId]) {
                  channelStats[sourceId] = { total: 0, dates: {} };
                }

                const dailyStats = JSON.parse(row.stats_data);
                const dailyTotal = dailyStats.total || 0;
                channelStats[sourceId].total += dailyTotal;
                channelStats[sourceId].dates[date] = dailyTotal;
              } catch (error) {
                continue;
              }
            }

            let output = "📊 转发统计报告\n\n";
            for (const [sourceId, stats] of Object.entries(channelStats)) {
              try {
                if (!msg.client) continue;
                const sourceEntity = await msg.client.getEntity(
                  parseInt(sourceId)
                );
                output += `📤 源: ${htmlEscape(
                  getDisplayName(sourceEntity)
                )}\n`;
                output += `📈 总转发: ${stats.total} 条\n`;

                const recentDates = Object.keys(stats.dates)
                  .sort()
                  .reverse()
                  .slice(0, 7);
                if (recentDates.length > 0) {
                  output += "📅 最近7天:\n";
                  for (const date of recentDates) {
                    output += `  - ${date}: ${stats.dates[date]} 条\n`;
                  }
                }
                output += "\n";
              } catch (error) {
                output += `📤 源: ID ${htmlEscape(
                  String(sourceId)
                )}\n📈 总转发: ${stats.total} 条\n\n`;
              }
            }

            await msg.edit({ text: output, parseMode: "html" });
          } catch (error: any) {
            await msg.edit({
              text: `❌ <b>获取统计数据失败</b>\n\n请稍后重试或联系管理员`,
              parseMode: "html",
            });
          }
          return;
        }

        // Filter command
        if (sub === "filter" || sub === "f") {
          if (args.length < 3) {
            await msg.edit({
              text: `❌ <b>参数不足</b>\n\n<b>用法：</b>\n<code>${mainPrefix}shift filter [序号] add/del/list [关键词...]</code>`,
              parseMode: "html",
            });
            return;
          }

          const indicesStr = args[1];
          const action = args[2];
          const keywords = args.slice(3);

          const allRules = getAllShiftRules();
          const { indices } = parseIndices(indicesStr, allRules.length);

          if (indices.length === 0) {
            await msg.edit({
              text: `❌ <b>无效的序号: ${htmlEscape(indicesStr)}</b>`,
              parseMode: "html",
            });
            return;
          }

          let updatedCount = 0;
          for (const index of indices) {
            const { sourceId, rule } = allRules[index];
            const filters = new Set(rule.filters || []);

            if (action === "add") {
              keywords.forEach((keyword) => filters.add(keyword));
              rule.filters = Array.from(filters);
              if (saveShiftRule(sourceId, rule)) {
                updatedCount++;
              }
            } else if (action === "del") {
              keywords.forEach((keyword) => filters.delete(keyword));
              rule.filters = Array.from(filters);
              if (saveShiftRule(sourceId, rule)) {
                updatedCount++;
              }
            } else if (action === "list") {
              const filterList =
                rule.filters && rule.filters.length > 0 ? rule.filters : ["无过滤词"];
              await msg.edit({
                text: `规则 ${index + 1} 的过滤词：\n${filterList
                  .map((f) => `• ${htmlEscape(String(f))}`)
                  .join("\n")}`,
                parseMode: "html",
              });
              return;
            } else {
              await msg.edit({
                text: `无效的操作: ${htmlEscape(
                  String(action)
                )}，支持: add, del, list`,
                parseMode: "html",
              });
              return;
            }
          }

          if (action === "add" || action === "del") {
            await msg.edit({
              text: `✅ <b>已为 ${updatedCount} 条规则更新过滤词</b>`,
              parseMode: "html",
            });
          }
          return;
        }

        if (sub === "whitelist" || sub === "wl") {
          if (args.length < 3) {
            await msg.edit({
              text: `❌ <b>参数不足</b>\n\n<b>用法：</b>\n<code>${mainPrefix}shift whitelist [序号] enable/disable/add/del/list [正则...]</code>`,
              parseMode: "html",
            });
            return;
          }

          const indicesStr = args[1];
          const action = args[2];
          const patterns = args.slice(3);

          const allRules = getAllShiftRules();
          const { indices } = parseIndices(indicesStr, allRules.length);

          if (indices.length === 0) {
            await msg.edit({
              text: `❌ <b>无效的序号: ${htmlEscape(indicesStr)}</b>`,
              parseMode: "html",
            });
            return;
          }

          let updatedCount = 0;
          for (const index of indices) {
            const { sourceId, rule } = allRules[index];

            if (action === "enable") {
              rule.whitelistMode = true;
              if (!rule.whitelistPatterns) {
                rule.whitelistPatterns = [];
              }
              if (saveShiftRule(sourceId, rule)) {
                updatedCount++;
              }
            } else if (action === "disable") {
              rule.whitelistMode = false;
              if (saveShiftRule(sourceId, rule)) {
                updatedCount++;
              }
            } else if (action === "add") {
              if (!rule.whitelistPatterns) {
                rule.whitelistPatterns = [];
              }
              const whitelistSet = new Set(rule.whitelistPatterns);
              patterns.forEach((pattern) => whitelistSet.add(pattern));
              rule.whitelistPatterns = Array.from(whitelistSet);
              if (saveShiftRule(sourceId, rule)) {
                updatedCount++;
              }
            } else if (action === "del") {
              if (rule.whitelistPatterns) {
                const whitelistSet = new Set(rule.whitelistPatterns);
                patterns.forEach((pattern) => whitelistSet.delete(pattern));
                rule.whitelistPatterns = Array.from(whitelistSet);
                if (saveShiftRule(sourceId, rule)) {
                  updatedCount++;
                }
              }
            } else if (action === "list") {
              const mode = rule.whitelistMode ? "✅ 已启用" : "❌ 已禁用";
              const patternList =
                rule.whitelistPatterns && rule.whitelistPatterns.length > 0
                  ? rule.whitelistPatterns
                  : ["无白名单正则"];
              await msg.edit({
                text: `规则 ${index + 1} 的白名单配置：\n\n模式: ${mode}\n\n正则列表：\n${patternList
                  .map((p) => `• <code>${htmlEscape(String(p))}</code>`)
                  .join("\n")}`,
                parseMode: "html",
              });
              return;
            } else {
              await msg.edit({
                text: `无效的操作: ${htmlEscape(
                  String(action)
                )}，支持: enable, disable, add, del, list`,
                parseMode: "html",
              });
              return;
            }
          }

          if (action === "enable") {
            await msg.edit({
              text: `✅ <b>已为 ${updatedCount} 条规则启用白名单模式</b>`,
              parseMode: "html",
            });
          } else if (action === "disable") {
            await msg.edit({
              text: `✅ <b>已为 ${updatedCount} 条规则禁用白名单模式</b>`,
              parseMode: "html",
            });
          } else if (action === "add" || action === "del") {
            await msg.edit({
              text: `✅ <b>已为 ${updatedCount} 条规则更新白名单正则</b>`,
              parseMode: "html",
            });
          }
          return;
        }

        // Backup command - 增强版备份功能
        if (sub === "backup") {
          const action = args[1];

          // 查看备份状态
          if (action === "status") {
            const taskId = args[2];
            if (!taskId) {
              await msg.edit({
                text: `❌ <b>请提供任务ID</b>`,
                parseMode: "html",
              });
              return;
            }

            const task = BackupManager.getBackupStatus(taskId);
            if (!task) {
              await msg.edit({
                text: `❌ <b>未找到任务: ${htmlEscape(taskId)}</b>`,
                parseMode: "html",
              });
              return;
            }

            const progress =
              task.totalMessages > 0
                ? Math.round(
                    (task.processedMessages / task.totalMessages) * 100
                  )
                : 0;

            await msg.edit({
              text:
                `📊 <b>备份任务状态</b>\n\n` +
                `任务ID: <code>${taskId}</code>\n` +
                `状态: ${task.status}\n` +
                `进度: ${progress}% (${task.processedMessages}/${task.totalMessages})\n` +
                `失败: ${task.failedMessages} 条\n` +
                `开始时间: ${task.startedAt}`,
              parseMode: "html",
            });
            return;
          }

          // 恢复备份任务
          if (action === "resume") {
            const taskId = args[2];
            if (!taskId) {
              await msg.edit({
                text: `❌ <b>请提供任务ID</b>`,
                parseMode: "html",
              });
              return;
            }

            await BackupManager.resumeBackup(taskId);
            await msg.edit({
              text: `✅ <b>已恢复备份任务: ${htmlEscape(taskId)}</b>`,
              parseMode: "html",
            });
            return;
          }

          // 开始新备份
          // 解析 --asc 参数（正序：旧→新）
          const hasAsc = args.some((a: string) => a === "--asc");
          const filteredArgs = args.filter((a: string) => a !== "--asc");

          if (filteredArgs.length < 3) {
            await msg.edit({
              text: `❌ <b>参数不足</b>\n\n<b>用法：</b> <code>${mainPrefix}shift backup [源] [目标] [--asc]</code>\n\n<b>--asc</b>：正序备份（旧→新），默认为倒序（新→旧）`,
              parseMode: "html",
            });
            return;
          }

          const sourceInput = filteredArgs[1];
          const targetInput = filteredArgs[2];

          let source: any;
          let target: any;

          try {
            if (!msg.client) {
              await msg.edit({ text: "客户端未初始化" });
              return;
            }
            const chatId = msg.chatId ? Number(msg.chatId.toString()) : 0;
            source = await resolveTarget(msg.client, sourceInput, chatId);
            target = await resolveTarget(msg.client, targetInput, chatId);
          } catch (error: any) {
            await msg.edit({
              text: `❌ <b>解析对话失败</b>\n\n请检查频道/群组ID格式是否正确`,
              parseMode: "html",
            });
            return;
          }

          // 使用新的 BackupManager
          const orderLabel = hasAsc ? "正序（旧→新）" : "倒序（新→旧）";
          const progressMsg = await msg.edit({
            text: `🔄 <b>开始备份</b>（${orderLabel}）\n\n从 ${htmlEscape(
              getDisplayName(source)
            )} 到 ${htmlEscape(getDisplayName(target))} 的历史消息...`,
            parseMode: "html",
          });

          const sourceId = normalizeChatId(source);
          const targetId = normalizeChatId(target);

          // 启动备份任务
          const taskId = await BackupManager.startBackup(sourceId, targetId, {
            batchSize: 50,
            delayMs: 500,
            reverse: hasAsc,
            onProgress: async (current, total) => {
              if (current % 50 === 0 && progressMsg) {
                await progressMsg.edit({
                  text:
                    `🔄 <b>备份进行中...</b>\n\n` +
                    `进度: ${Math.round(
                      (current / total) * 100
                    )}% (${current}/${total})`,
                  parseMode: "html",
                });
              }
            },
            onComplete: async (stats) => {
              if (progressMsg) {
                await progressMsg.edit({
                  text:
                    `✅ <b>备份完成！</b>\n\n` +
                    `共处理 ${stats.processedMessages} 条消息，失败 ${stats.failedMessages} 条\n` +
                    `任务ID: <code>${taskId}</code>`,
                  parseMode: "html",
                });
              }
            },
          });

          if (progressMsg) {
            await progressMsg.edit({
              text: `✅ <b>备份任务已启动</b>\n\n任务ID: <code>${taskId}</code>\n使用 <code>${mainPrefix}shift backup status ${taskId}</code> 查看进度`,
              parseMode: "html",
            });
          }
          return;
        }
      } catch (error: any) {
        console.error("[SHIFT] 命令执行失败:", error);
        await msg.edit({
          text: `❌ <b>命令执行失败</b>\n\n请检查命令格式或稍后重试`,
          parseMode: "html",
        });
      }
    },
  };
  listenMessageHandlerIgnoreEdited: boolean = false;
  listenMessageHandler?:
    | ((msg: Api.Message, options?: { isEdited?: boolean }) => Promise<void>)
    | undefined = shiftMessageListener;

  panelAdapter: PanelSettingsAdapter = shiftPanelAdapter;

}

// Update stats function
function updateStats(
  sourceId: number,
  targetId: number,
  messageType: string
): void {
  try {
    const today = new Date().toISOString().split("T")[0];
    const statsKey = `shift.stats.${sourceId}.${today}`;

    if (useLowdb && lowdb) {
      // 更新 lowdb 统计
      if (!lowdb.data.stats[today]) {
        lowdb.data.stats[today] = {};
      }
      if (!lowdb.data.stats[today][String(sourceId)]) {
        lowdb.data.stats[today][String(sourceId)] = { total: 0 };
      }

      const stats = lowdb.data.stats[today][String(sourceId)];
      stats.total = (stats.total || 0) + 1;
      stats[messageType] = (stats[messageType] || 0) + 1;

      // 批量写入优化
      if (stats.total % 10 === 0) {
        lowdb.write();
      }
    } else if (sqliteDb) {
      // 更新 SQLite 统计
      const stmt = sqliteDb.prepare(
        "SELECT stats_data FROM shift_stats WHERE stats_key = ?"
      );
      const row = stmt.get(statsKey) as any;

      let stats: any = { total: 0 };
      if (row) {
        stats = JSON.parse(row.stats_data);
      }

      stats.total = (stats.total || 0) + 1;
      stats[messageType] = (stats[messageType] || 0) + 1;

      const saveStmt = sqliteDb.prepare(`
        INSERT OR REPLACE INTO shift_stats (stats_key, stats_data)
        VALUES (?, ?)
      `);

      saveStmt.run(statsKey, JSON.stringify(stats));
    }
    pruneOldStats();
  } catch (error) {
    console.error(`[SHIFT] Error updating stats:`, error);
  }
}

// Check if message is filtered
async function isMessageFiltered(
  message: any,
  sourceId: number
): Promise<boolean> {
  const rule = await getShiftRule(sourceId);
  if (!rule) return false;

  if (rule.whitelistMode) {
    if (!rule.whitelistPatterns || rule.whitelistPatterns.length === 0) {
      return true;
    }
    if (!message.text) return true;
    const text = message.text;
    return !rule.whitelistPatterns.some((pattern) => {
      try {
        const regex = new RegExp(pattern, "i");
        return regex.test(text);
      } catch (e) {
        console.error(`[SHIFT] 无效的正则表达式: ${pattern}`, e);
        return false;
      }
    });
  }

  const keywords = rule.filters;
  if (!keywords || keywords.length === 0 || !message.text) return false;

  const text = message.text.toLowerCase();
  return keywords.some((keyword) => text.includes(keyword.toLowerCase()));
}

// Get chat ID from message
function getChatIdFromMessage(message: any, isEdited?: boolean): number | null {
  if (
    isEdited &&
    message.peerId?.channelId &&
    message.fwdFrom?.channelPost &&
    message.fwdFrom?.fromId?.channelId
  ) {
    message.id = message.fwdFrom?.channelPost;
    const channelId =
      message.fwdFrom.fromId.channelId.value ||
      message.fwdFrom.fromId.channelId;
    return ensureChannelId(channelId);
  }
  if (message.chatId) {
    return Number(message.chatId);
  }
  if (message.peerId) {
    if (message.peerId.channelId) {
      return ensureChannelId(message.peerId.channelId);
    } else if (message.peerId.chatId) {
      return -Number(message.peerId.chatId);
    } else if (message.peerId.userId) {
      return Number(message.peerId.userId);
    }
  }

  return null;
}


/** 自定义后缀：原生转发改不了文件名，下载后以新文件名重传（不转码，保留原属性/caption/实体）。 */
async function sendRenamedDocument(
  client: TelegramClient, message: any, toChatId: number, rule: ShiftRule,
  options?: { silent?: boolean; replyTo?: number }
): Promise<number | null> {
  const doc = getDocument(message);
  const ext = normalizeExt(rule.customExt || "");
  if (!doc || !ext) return null;
  const oldName = getFileName(message) || `file.${getFileExt(message) || "bin"}`;
  const newName = applyCustomExt(oldName, ext, rule.customExtMode);
  const tmp = path.join(os.tmpdir(), `shift-rename-${Date.now()}-${Math.random().toString(36).slice(2)}`);
  try {
    await client.downloadMedia(message, { outputFile: tmp } as any);
    const size = fs.statSync(tmp).size;
    const uploaded = await client.uploadFile({ file: new CustomFile(newName, size, tmp), workers: 2 } as any);
    const attrs = (doc.attributes || []).filter((a: any) => a?.className !== "DocumentAttributeFilename");
    attrs.push(new Api.DocumentAttributeFilename({ fileName: newName }));
    const toEntity = await getEntityWithHash(client, toChatId);
    const result: any = await client.invoke(new Api.messages.SendMedia({
      peer: toEntity,
      media: new Api.InputMediaUploadedDocument({
        file: uploaded,
        mimeType: doc.mimeType || "application/octet-stream",
        attributes: attrs,
        ...(message?.media?.spoiler ? { spoiler: true } : {}),
      } as any),
      message: String(message?.message ?? ""),
      entities: message?.entities,
      silent: options?.silent,
      ...(options?.replyTo ? { replyTo: new Api.InputReplyToMessage({ replyToMsgId: options.replyTo, topMsgId: options.replyTo }) } : {}),
    } as any));
    const upd = result?.updates?.find((u: any) => u?.message?.id);
    console.log(`[SHIFT] 改后缀重传: ${oldName} -> ${newName}, to=${toChatId}`);
    return upd ? Number(upd.message.id) : null;
  } finally {
    try { fs.unlinkSync(tmp); } catch {}
  }
}

// Forward message using universal access hash handler
async function shiftForwardMessage(
  client: TelegramClient,
  fromChatId: number,
  toChatId: number,
  messageId: number,
  depth: number = 0,
  options?: any
): Promise<void> {
  if (depth > 5) {
    console.log(`[SHIFT] 转发深度超限: ${depth}`);
    return;
  }

  try {
    let forwarded: any;
    let renamedId: number | null = null;
    if (options?.message && options?.rule?.customExt && getDocument(options.message)) {
      try {
        renamedId = await sendRenamedDocument(client, options.message, toChatId, options.rule, options);
      } catch (e) {
        console.error("[SHIFT] 改后缀重传失败，回退原生转发（原文件名）:", e);
      }
    }
    if (!renamedId) {
      forwarded = await safeForwardMessage(client, fromChatId, toChatId, messageId, {
        maxRetries: 3,
        silent: options?.silent,
        replyTo: options?.replyTo,
      });
    }

    console.log(
      `[SHIFT] 转发成功: ${fromChatId} -> ${toChatId}, msg=${messageId}, depth=${depth}`
    );

    // Check for chained forwarding：目标对话中是新消息 ID，必须用转发返回的 ID
    if (!getShiftConfig().enableChainForwarding) return;
    const nextRule = await getShiftRule(toChatId);
    const forwardedId = renamedId || forwarded?.[0]?.id;
    if (nextRule && !nextRule.paused && nextRule.target_id && forwardedId) {
      let nextMessage: any = undefined;
      if (nextRule.customExt) {
        try {
          const entity = await getEntityWithHash(client, toChatId);
          [nextMessage] = await safeGetMessages(client, entity, { ids: [Number(forwardedId)] });
        } catch {}
      }
      await shiftForwardMessage(
        client,
        toChatId,
        nextRule.target_id,
        Number(forwardedId),
        depth + 1,
        { silent: options?.silent, message: nextMessage, rule: nextRule }
      );
    }
  } catch (error) {
    console.error(
      `[SHIFT] 转发失败: ${fromChatId} -> ${toChatId}, msg=${messageId}`,
      error
    );
    throw error;
  }
}

// Message handler for automatic forwarding
async function handleIncomingMessage(
  message: any,
  isEdited?: boolean
): Promise<void> {
  try {
    if (!message) {
      return;
    }

    const sourceId = getChatIdFromMessage(message, isEdited);
    if (!sourceId) {
      return;
    }

    const rule = await getShiftRule(sourceId);
    if (!rule || rule.paused) {
      return;
    }

    const targetId = rule.target_id;
    if (!targetId) {
      return;
    }

    // Check content protection
    if (message.chat?.noforwards) {
      console.log(
        `[SHIFT] 源聊天 ${
          rule.source_display || sourceId
        } 开启了内容保护，删除转发规则`
      );
      deleteShiftRule(sourceId);
      return;
    }

    // Check message filtering
    if (await isMessageFiltered(message, sourceId)) {
      console.log(`[SHIFT] 消息被过滤: ${rule.source_display || sourceId}`);
      return;
    }

    const extrasReason = await ruleExtrasRejectReason(message, rule);
    if (extrasReason) {
      console.log(`[SHIFT] 细致筛选不匹配(${extrasReason}): ${rule.source_display || sourceId}`);
      return;
    }

    // Check message type
    const options = rule.options;

    if (isEdited && !(options && options.includes("handle_edited"))) {
      console.log(`[SHIFT] 编辑消息被忽略: ${rule.source_display || sourceId}`);
      return;
    }

    const messageTypes = [];
    if (Array.isArray(options) && options.length > 0) {
      for (const option of options) {
        if (
          !option.startsWith("replyTo:") &&
          !["all", "silent", "handle_edited"].includes(option)
        ) {
          messageTypes.push(option);
        }
      }
    }
    const messageType = getMediaType(message);
    if (messageTypes.length > 0 && !messageTypes.includes(messageType)) {
      console.log(
        `[SHIFT] 消息类型不匹配: ${messageType} not in ${options}, ${
          rule.source_display || sourceId
        }`
      );
      return;
    }

    // Grouped album handling: buffer and forward whole group
    const hasGroup = !!(message as any).groupedId;
    let replyTo = undefined as number | undefined;
    if (options && options.length > 0) {
      for (const option of options) {
        if (option.startsWith("replyTo:")) {
          const replyToStr = option.replace("replyTo:", "").trim();
          const replyToNum = parseInt(replyToStr);
          if (!isNaN(replyToNum)) {
            replyTo = replyToNum;
          }
          break;
        }
      }
    }
    if (hasGroup && !rule.customExt) {
      const shouldForward =
        messageTypes.length === 0 || messageTypes.includes(messageType);
      enqueueGroupMessage(
        message,
        sourceId,
        targetId,
        { silent: options?.includes("silent"), replyTo },
        shouldForward
      );
      return;
    }

    // Execute forwarding
    console.log(
      `[SHIFT] 开始转发: ${rule.source_display || sourceId} -> ${
        rule.target_display || targetId
      }, msg=${message.id}`
    );
    const client = await getGlobalClient();
    await shiftForwardMessage(
      client,
      sourceId,
      targetId,
      message.id,
      undefined,
      {
        silent: options?.includes("silent"),
        replyTo,
        message,
        rule,
      }
    );

    // Update stats
    updateStats(sourceId, targetId, messageType);
  } catch (error) {
    console.error(`[SHIFT] 处理消息时出错: ${error}`);
  }
}

export default new ShiftPlugin();
