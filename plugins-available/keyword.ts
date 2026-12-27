// @musegram-plugin-version: 1.1.1
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import { TelegramClient } from "teleproto";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import path from "path";
import Database from "better-sqlite3";
import { htmlEscape } from "@utils/htmlEscape";

import { getPrefixes } from "@utils/pluginManager";
import { banUser } from "@utils/banUtils";

const mainPrefix = getPrefixes()[0];

interface KeywordTaskData {
  task_id?: number;
  cid: number;
  key: string;
  msg: string;
  include: boolean;
  regexp: boolean;
  exact: boolean;
  case: boolean;
  ignore_forward: boolean;
  reply: boolean;
  delete: boolean;
  ban: number;
  restrict: number;
  delay_delete: number;
  source_delay_delete: number;
}

// ReDoS 防护：限制长度并拒绝嵌套量词/回溯引用/环视（存量任务在匹配时同样校验）
function isSafeRegex(key: string): boolean {
  if (!key || key.length > 200) return false;
  if (/\\[1-9]/.test(key)) return false; // backreference
  if (/\(\?[=!<]/.test(key)) return false; // lookaround
  if (/\([^)]*[+*][^)]*\)\s*(?:[+*]|\{)/.test(key)) return false; // nested quantifier e.g. (a+)+
  if (/(?:[+*]|\{\d+,?\d*\})\s*(?:[+*]|\{)/.test(key)) return false; // stacked quantifier
  try { new RegExp(key); } catch { return false; }
  return true;
}
const regexCache = new Map<string, RegExp>();
function safeRegex(key: string, ci: boolean): RegExp | null {
  if (!isSafeRegex(key)) return null;
  const ck = (ci ? "i:" : "s:") + key;
  let r = regexCache.get(ck);
  if (!r) {
    if (regexCache.size > 200) regexCache.clear();
    r = new RegExp(key, ci ? "i" : "");
    regexCache.set(ck, r);
  }
  return r;
}

class KeywordTask {
  task_id?: number;
  cid: number;
  key: string;
  msg: string;
  include: boolean;
  regexp: boolean;
  exact: boolean;
  case: boolean;
  ignore_forward: boolean;
  reply: boolean;
  delete: boolean;
  ban: number;
  restrict: number;
  delay_delete: number;
  source_delay_delete: number;

  constructor(data: KeywordTaskData) {
    this.task_id = data.task_id;
    this.cid = data.cid;
    this.key = data.key;
    this.msg = data.msg;
    this.include = data.include ?? true;
    this.regexp = data.regexp ?? false;
    this.exact = data.exact ?? false;
    this.case = data.case ?? false;
    this.ignore_forward = data.ignore_forward ?? false;
    this.reply = data.reply ?? true;
    this.delete = data.delete ?? false;
    this.ban = data.ban ?? 0;
    this.restrict = data.restrict ?? 0;
    this.delay_delete = data.delay_delete ?? 0;
    this.source_delay_delete = data.source_delay_delete ?? 0;
  }

  export(): KeywordTaskData {
    return {
      task_id: this.task_id,
      cid: this.cid,
      key: this.key,
      msg: this.msg,
      include: this.include,
      regexp: this.regexp,
      exact: this.exact,
      case: this.case,
      ignore_forward: this.ignore_forward,
      reply: this.reply,
      delete: this.delete,
      ban: this.ban,
      restrict: this.restrict,
      delay_delete: this.delay_delete,
      source_delay_delete: this.source_delay_delete,
    };
  }

  exportStr(showAll: boolean = false): string {
    let text = `${codeTag(this.task_id ?? "")}`;
    text += ` - ${codeTag(this.key)} - `;
    if (showAll) {
      text += `${codeTag(this.cid)} - `;
    }
    text += `${htmlEscape(this.msg)}`;
    return text;
  }

  checkNeedReply(message: Api.Message): boolean {
    const text =
      message.message ||
      (message.media && "caption" in message.media
        ? String(message.media.caption || "")
        : "");
    if (!text) return false;

    if (this.ignore_forward && message.fwdFrom) {
      return false;
    }

    let messageText = text;
    let key = this.key;

    if (this.regexp) {
      const regex = safeRegex(key, !this.case);
      if (!regex) return false;
      return regex.test(messageText.slice(0, 2000));
    }

    if (!this.case) {
      messageText = messageText.toLowerCase();
      key = key.toLowerCase();
    }

    if (this.include && messageText.includes(key)) {
      return true;
    }

    return this.exact && messageText === key;
  }

  replaceReply(message: Api.Message): string {
    let text = this.msg;

    if (message.fromId && "userId" in message.fromId) {
      const userId = Number(message.fromId.userId);
      const sender = message.sender as any;
      const firstName = sender?.firstName || sender?.first_name || "User";
      text = text.replace(
        "$mention",
        `<a href="tg://user?id=${userId}">${htmlEscape(firstName)}</a>`
      );
      text = text.replace("$code_id", String(userId));
      text = text.replace("$code_name", htmlEscape(firstName));
    } else {
      text = text.replace("$mention", "");
      text = text.replace("$code_id", "");
      text = text.replace("$code_name", "");
    }

    if (this.delay_delete) {
      text = text.replace("$delay_delete", String(this.delay_delete));
    } else {
      text = text.replace("$delay_delete", "");
    }

    return text;
  }

  async processKeyword(message: Api.Message): Promise<void> {
    try {
      const text = this.replaceReply(message);
      const client = await getGlobalClient();

      let sentMsg: Api.Message | null = null;
      // 回复内容绝不作为主人命令执行；以命令前缀开头时插入零宽空格防误触发
      let outText = text;
      const prefixes = getPrefixes();
      if (prefixes.some((pfx) => pfx && outText.trimStart().startsWith(pfx))) {
        const i = outText.search(/\S/);
        outText = outText.slice(0, i + 1) + "\u200b" + outText.slice(i + 1);
      }
      if (outText.trim()) {
        try {
          const sendOptions: any = { message: outText, parseMode: "html" };
          if (this.reply && message.id) sendOptions.replyTo = message.id;
          sentMsg = await client.sendMessage(message.peerId, sendOptions);
        } catch (error) {
          console.error("Reply message error:", error);
        }
      }

      // ban / restrict（需群管理员权限；untilDate 至少 60s，避免 TG 把 <30s 当永久）
      if ((this.ban > 0 || this.restrict > 0) && !message.out && message.senderId) {
        try {
          const secs = Math.min(Math.max(this.ban || this.restrict, 60), 366 * 24 * 3600);
          const until = Math.floor(Date.now() / 1000) + secs;
          const participant: any = (message as any).sender || message.senderId;
          if (this.ban > 0) {
            await banUser(client, (await message.getInputChat()) as any, participant, until);
          } else {
            const channel = await client.getInputEntity((await message.getInputChat()) as any);
            const user = await client.getInputEntity(participant as any);
            await client.invoke(new Api.channels.EditBanned({
              channel: channel as any,
              participant: user as any,
              bannedRights: new Api.ChatBannedRights({
                untilDate: until, viewMessages: false, sendMessages: true,
                sendMedia: true, sendStickers: true, sendGifs: true, sendGames: true,
                sendInline: true, sendPolls: true, changeInfo: true, inviteUsers: true, pinMessages: true,
              }),
            }));
          }
        } catch (error) {
          console.error("Keyword ban/restrict error:", error);
        }
      }

      if (this.delete) {
        try {
          if (this.source_delay_delete > 0) {
            const sourceTimer = setTimeout(async () => {
              pendingDeleteTimers.delete(sourceTimer);
              try {
                await client.deleteMessages(message.peerId, [message.id], {
                  revoke: true,
                });
              } catch (error) {
                console.error("Delayed delete message error:", error);
              }
            }, this.source_delay_delete * 1000);
            pendingDeleteTimers.add(sourceTimer);
          } else {
            await client.deleteMessages(message.peerId, [message.id], {
              revoke: true,
            });
          }
        } catch (error) {
          console.error("Delete message error:", error);
        }
      }

      if (this.delay_delete > 0 && sentMsg) {
        const replyTimer = setTimeout(async () => {
          pendingDeleteTimers.delete(replyTimer);
          try {
            await client.deleteMessages(message.peerId, [sentMsg!.id], {
              revoke: true,
            });
          } catch (error) {
            console.error("Delayed delete reply error:", error);
          }
        }, this.delay_delete * 1000);
        pendingDeleteTimers.add(replyTimer);
      }
    } catch (error) {
      console.error("Process keyword error:", error);
    }
  }

  parseTask(text: string): void {
    const data = text.split("\n+++\n");
    if (data.length < 2) {
      throw new Error("任务格式无效：第 1 段关键词与第 2 段回复内容须以单独一行 +++ 分隔");
    }

    for (const part of data) {
      if (part === "") {
        throw new Error("任务格式无效：存在空段（+++ 分隔的每段不能为空）");
      }
    }

    this.key = data[0];
    this.msg = data[1];

    if (data.length > 2) {
      const options = data[2].split(" ");
      for (const option of options) {
        if (option.startsWith("include")) {
          this.include = true;
        } else if (option.startsWith("exact")) {
          this.include = false;
          this.exact = true;
        } else if (option.startsWith("regexp")) {
          this.regexp = true;
        } else if (option.startsWith("case")) {
          this.case = true;
        } else if (option.startsWith("ignore_forward")) {
          this.ignore_forward = true;
        } else if (option.trim() !== "") {
          throw new Error(`任务格式无效：第 3 段匹配选项「${option}」未知（可用 include/exact/regexp/case/ignore_forward）`);
        }
      }

      if (this.include && this.exact) {
        throw new Error("不能同时设置include和exact选项");
      }
    }

    if (data.length > 3) {
      const actions = data[3].split(" ");
      for (const action of actions) {
        if (action.startsWith("reply")) {
          this.reply = true;
        } else if (action.startsWith("delete")) {
          this.delete = true;
        } else if (action.startsWith("ban")) {
          this.ban = parseInt(action.replace("ban", "")) || 0;
        } else if (action.startsWith("restrict")) {
          this.restrict = parseInt(action.replace("restrict", "")) || 0;
        } else if (action.trim() !== "") {
          throw new Error(`任务格式无效：第 4 段执行动作「${action}」未知（可用 delete/ban<秒>/restrict<秒>）`);
        }
      }
    }

    if (data.length > 4) {
      this.delay_delete = parseInt(data[4]) || 0;
    }

    if (data.length > 5) {
      this.source_delay_delete = parseInt(data[5]) || 0;
    }

    if (this.key.length > 500 || this.msg.length > 4000) throw new Error("关键词或回复过长");
    if (this.regexp && !isSafeRegex(this.key)) throw new Error("正则不安全或无效（上限200字符，禁止嵌套量词/回溯引用/环视）");
    for (const v of [this.ban, this.restrict]) {
      if (v !== 0 && (v < 60 || v > 366 * 24 * 3600)) throw new Error("ban/restrict 秒数须为 60~31622400");
    }
    if (this.delay_delete < 0 || this.source_delay_delete < 0 || this.delay_delete > 86400 || this.source_delay_delete > 86400) {
      throw new Error("延迟删除秒数须为 0~86400");
    }
  }
}

let db = new Database(
  path.join(createDirectoryInAssets("keyword"), "keyword.db")
);
if (db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS keyword_tasks (
      task_id INTEGER PRIMARY KEY,
      cid INTEGER NOT NULL,
      key TEXT NOT NULL,
      msg TEXT NOT NULL,
      include INTEGER DEFAULT 1,
      regexp INTEGER DEFAULT 0,
      exact INTEGER DEFAULT 0,
      case_sensitive INTEGER DEFAULT 0,
      ignore_forward INTEGER DEFAULT 0,
      reply INTEGER DEFAULT 1,
      delete_msg INTEGER DEFAULT 0,
      ban INTEGER DEFAULT 0,
      restrict INTEGER DEFAULT 0,
      delay_delete INTEGER DEFAULT 0,
      source_delay_delete INTEGER DEFAULT 0
    )
  `);

  db.exec(`
    CREATE TABLE IF NOT EXISTS keyword_alias (
      from_cid INTEGER PRIMARY KEY,
      to_cid INTEGER NOT NULL
    )
  `);

  db.exec(`
    CREATE TABLE IF NOT EXISTS keyword_meta (
      key TEXT PRIMARY KEY,
      value TEXT NOT NULL
    )
  `);
}

// ==================== 面板配置（默认值与原行为一致：启用、冷却 5 秒） ====================
const panelConfig = { enabled: false, cooldown_sec: 5 }; // 新装默认关；存量 meta/任务在 loadPanelConfig 中等价恢复

function loadPanelConfig(): void {
  if (!db) return;
  try {
    const rows = db.prepare("SELECT key, value FROM keyword_meta").all() as any[];
    if (!rows.some((r: any) => r.key === "enabled")) {
      // 无 enabled 记录：已有任务的存量库等价保持启用；全新库保持默认关
      const n = db.prepare("SELECT COUNT(*) AS n FROM keyword_tasks").get() as any;
      panelConfig.enabled = Number(n?.n || 0) > 0;
    }
    for (const row of rows) {
      if (row.key === "enabled") panelConfig.enabled = row.value !== "0";
      if (row.key === "cooldown_sec") {
        const v = Number(row.value);
        if (Number.isFinite(v)) {
          panelConfig.cooldown_sec = Math.min(3600, Math.max(0, Math.round(v)));
        }
      }
    }
  } catch (error) {
    console.error("[keyword] 面板配置加载失败，使用默认值:", error);
  }
}

function savePanelConfig(): void {
  if (!db) return;
  const stmt = db.prepare(
    "INSERT OR REPLACE INTO keyword_meta (key, value) VALUES (?, ?)"
  );
  stmt.run("enabled", panelConfig.enabled ? "1" : "0");
  stmt.run("cooldown_sec", String(panelConfig.cooldown_sec));
}
loadPanelConfig();

function codeTag(text: string | number): string {
  return `<code>${htmlEscape(String(text))}</code>`;
}

// 跟踪延迟删除定时器，确保 reload 时可以清理
const pendingDeleteTimers = new Set<ReturnType<typeof setTimeout>>();

class KeywordAlias {
  add(fromCid: number, toCid: number): void {
    if (!db) return;
    const stmt = db.prepare(`
      INSERT OR REPLACE INTO keyword_alias (from_cid, to_cid)
      VALUES (?, ?)
    `);
    stmt.run(fromCid, toCid);
  }

  remove(fromCid: number): void {
    if (!db) return;
    const stmt = db.prepare("DELETE FROM keyword_alias WHERE from_cid = ?");
    stmt.run(fromCid);
  }

  get(fromCid: number): number | undefined {
    if (!db) return undefined;
    const stmt = db.prepare(
      "SELECT to_cid FROM keyword_alias WHERE from_cid = ?"
    );
    const row = stmt.get(fromCid) as any;
    return row ? row.to_cid : undefined;
  }
}

class KeywordTasks {
  private tasks: KeywordTask[] = [];

  constructor() {
    this.loadFromDB();
  }

  add(task: KeywordTask): void {
    if (!this.tasks.some((t) => t.task_id === task.task_id)) {
      this.tasks.push(task);
    }
  }

  remove(taskId: number): boolean {
    const taskIndex = this.tasks.findIndex((t) => t.task_id === taskId);
    if (taskIndex !== -1) {
      this.tasks.splice(taskIndex, 1);
      return true;
    }
    return false;
  }

  removeByIds(taskIds: number[]): { success: number; failed: number } {
    let success = 0;
    let failed = 0;

    for (const taskId of taskIds) {
      if (this.remove(taskId)) {
        success++;
      } else {
        failed++;
      }
    }

    return { success, failed };
  }

  get(taskId: number): KeywordTask | undefined {
    return this.tasks.find((task) => task.task_id === taskId);
  }

  getAll(): KeywordTask[] {
    return this.tasks;
  }

  getAllIds(): number[] {
    return this.tasks.map((task) => task.task_id!);
  }

  printAllTasks(showAll: boolean = false, cid: number = 0): string {
    const tasksToShow = showAll
      ? this.tasks
      : this.tasks.filter((task) => task.cid === cid);

    if (tasksToShow.length === 0) {
      return showAll
        ? "ℹ️ 当前没有任何关键词任务"
        : "ℹ️ 当前聊天没有任何关键词任务";
    }

    return tasksToShow.map((task) => task.exportStr(showAll)).join("\n");
  }

  saveToDB(): void {
    if (!db) return;

    const stmt = db.prepare(`
      INSERT OR REPLACE INTO keyword_tasks (
        task_id, cid, key, msg, include, regexp, exact, case_sensitive,
        ignore_forward, reply, delete_msg, ban, restrict, delay_delete, source_delay_delete
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    `);

    const tx = db.transaction(() => {
    db.prepare("DELETE FROM keyword_tasks").run();
    for (const task of this.tasks) {
      stmt.run(
        task.task_id,
        task.cid,
        task.key,
        task.msg,
        task.include ? 1 : 0,
        task.regexp ? 1 : 0,
        task.exact ? 1 : 0,
        task.case ? 1 : 0,
        task.ignore_forward ? 1 : 0,
        task.reply ? 1 : 0,
        task.delete ? 1 : 0,
        task.ban,
        task.restrict,
        task.delay_delete,
        task.source_delay_delete
      );
    }
    });
    tx();
  }

  loadFromDB(): void {
    if (!db) return;

    const stmt = db.prepare("SELECT * FROM keyword_tasks");
    const rows = stmt.all() as any[];

    this.tasks = rows.map(
      (row) =>
        new KeywordTask({
          task_id: row.task_id,
          cid: row.cid,
          key: row.key,
          msg: row.msg,
          include: row.include === 1,
          regexp: row.regexp === 1,
          exact: row.exact === 1,
          case: row.case_sensitive === 1,
          ignore_forward: row.ignore_forward === 1,
          reply: true, // reply 列保留兼容，恒以回复形式发送
          delete: row.delete_msg === 1,
          ban: row.ban,
          restrict: row.restrict,
          delay_delete: row.delay_delete,
          source_delay_delete: row.source_delay_delete,
        })
    );
  }

  getNextTaskId(): number {
    return this.tasks.length > 0
      ? Math.max(...this.tasks.map((t) => t.task_id!)) + 1
      : 1;
  }

  getTasksForChat(cid: number): KeywordTask[] {
    return this.tasks.filter((task) => task.cid === cid);
  }

  private cooldown = new Map<string, number>();
  private passCooldown(task: KeywordTask, message: Api.Message): boolean {
    const k = `${task.task_id}:${message.senderId ?? ""}:${message.chatId ?? ""}`;
    const now = Date.now();
    if (now - (this.cooldown.get(k) || 0) < panelConfig.cooldown_sec * 1000) return false;
    if (this.cooldown.size > 5000) this.cooldown.clear();
    this.cooldown.set(k, now);
    return true;
  }
  async checkAndReply(message: Api.Message): Promise<void> {
    if (!panelConfig.enabled) return;
    try {
      const chatId = getChatId(message);
      if (!chatId || chatId === 0) return;

      const aliasId = keywordAlias.get(chatId);
      if (aliasId) {
        const aliasTasks = this.getTasksForChat(aliasId);
        for (const task of aliasTasks) {
          if (task.checkNeedReply(message) && this.passCooldown(task, message)) {
            await task.processKeyword(message);
          }
        }
      }

      const tasks = this.getTasksForChat(chatId);
      for (const task of tasks) {
        if (task.checkNeedReply(message) && this.passCooldown(task, message)) {
          await task.processKeyword(message);
        }
      }
    } catch (error) {
      console.error("Check and reply error:", error);
    }
  }
}

// (cooldown helper attached via prototype-free method below)
function toNumber(value: any): number {
  if (typeof value === "number") return value;
  if (typeof value === "bigint") return Number(value);
  if (typeof value === "string") return parseInt(value, 10) || 0;
  return 0;
}

function getChatId(msg: Api.Message): number {
  try {
    if (msg.chat?.id) {
      return Number(msg.chat.id);
    } else if (msg.peerId) {
      return Number(msg.peerId.toString());
    } else if (msg.chatId) {
      return Number(msg.chatId.toString());
    } else {
      return 0;
    }
  } catch (error) {
    console.error("Get chat ID error:", error);
    return 0;
  }
}

const keywordAlias = new KeywordAlias();
const keywordTasks = new KeywordTasks();

function parseTaskIds(idsStr: string): number[] {
  const idList = idsStr.split(",");
  const result: number[] = [];

  for (const id of idList) {
    const num = parseInt(id.trim());
    if (isNaN(num)) {
      throw new Error("请输入正确的参数");
    }
    result.push(num);
  }

  return result;
}

const help_text = `🔑 <b>keyword - 关键词自动回复/处置</b>

在当前聊天添加任务后，他人消息（正文或媒体说明）命中关键词即自动回复，并可删除原消息、封禁或限制发送者。自己发出的消息不触发。面板可调总开关与冷却（默认开启、冷却 5 秒：同一任务对同一用户在冷却内只触发一次），任务增删在聊天内用命令。

<b>📋 基础命令：</b>
• <code>${mainPrefix}keyword</code> / <code>help</code> / <code>h</code> - 显示本帮助
• <code>${mainPrefix}keyword list</code> - 查看当前聊天的任务（ID · 关键词 · 回复内容）
• <code>${mainPrefix}keyword list all</code> - 查看所有聊天的任务（另含聊天 ID）
• <code>${mainPrefix}keyword rm 1,2,3</code> - 按 ID 批量删除任务（英文逗号分隔）
• <code>${mainPrefix}keyword alias</code> - 查看当前聊天继承了哪个聊天的任务
• <code>${mainPrefix}keyword alias &lt;聊天ID&gt;</code> - 继承该聊天的任务（与本聊天任务同时检查，只继承一层，不能继承自己）
• <code>${mainPrefix}keyword alias rm</code> - 删除继承设置

<b>📝 添加任务（在目标聊天内发送，各段以单独一行 +++ 分隔）：</b>
<code>${mainPrefix}keyword 关键词
+++
回复内容
+++
匹配选项
+++
执行动作
+++
回复延迟删除秒数
+++
原消息延迟删除秒数</code>
后四段可省略；省略时默认包含匹配、回复触发消息、不删除、不封禁/限制。

<b>🎯 匹配选项（第 3 段，空格分隔）：</b>
• <code>include</code> - 包含匹配（默认）
• <code>exact</code> - 整条消息精确匹配（与 include 不能同写）
• <code>regexp</code> - 正则匹配（只查消息前 2000 字；正则上限 200 字，禁止嵌套量词/回溯引用/环视）
• <code>case</code> - 区分大小写（默认不区分）
• <code>ignore_forward</code> - 忽略转发消息

<b>⚡ 执行动作（第 4 段，空格分隔）：</b>
• 回复内容恒以回复形式发送（旧任务写的 <code>reply</code> 仍兼容接受；回复内容为空时不发送）
• <code>delete</code> - 删除触发消息
• <code>ban&lt;秒&gt;</code> - 封禁发送者，如 <code>ban3600</code>（60~31622400 秒，需管理员封禁权限）
• <code>restrict&lt;秒&gt;</code> - 限制发送者发言等权限，如 <code>restrict600</code>（范围同上；与 ban 同写时只执行 ban）
• 第 5/6 段为延迟删除秒数（0~86400，0 或省略为不延迟删除；原消息延迟删除只在写了 delete 时生效）

<b>🔤 回复内容变量（每种只替换第一次出现）：</b>
• <code>$mention</code> - @提及触发用户
• <code>$code_id</code> - 触发用户 ID
• <code>$code_name</code> - 触发用户名字
• <code>$delay_delete</code> - 回复延迟删除秒数

<b>📖 示例：</b>
<code>${mainPrefix}keyword 你好
+++
欢迎！$mention</code>

<code>${mainPrefix}keyword \\d{11}
+++
🚫 请勿发送手机号码
+++
regexp
+++
delete
+++
10</code>

<b>⚠️ 注意事项：</b>
• 关键词上限 500 字、回复上限 4000 字、任务总数上限 500 个；删除最大 ID 的任务后该 ID 可能被新任务复用
• 正则按 JavaScript 语法书写，如 <code>\\d</code> 表示数字
• 封禁/限制需要当前账号在该群有相应管理员权限`;

const keyword = async (msg: Api.Message) => {
  try {
    const messageText = msg.message || "";
    const args = messageText.split(" ").slice(1) || [];
    const spaceIndex = messageText.indexOf(" ");
    const fullArgs =
      spaceIndex !== -1 ? messageText.substring(spaceIndex + 1) : "";

    if (args.length === 0 || args[0] === "h" || args[0] === "help") {
      const helpText = help_text;

      await msg.edit({
        text: helpText,
        parseMode: "html",
      });
      return;
    }

    if (args.length === 1) {
      if (args[0] === "list") {
        const chatId = getChatId(msg);
        const taskList = keywordTasks.printAllTasks(false, chatId);
        await msg.edit({
          text: `<b>当前聊天的关键词任务：</b>\n\n${taskList}`,
          parseMode: "html",
        });
        return;
      } else if (args[0] === "alias") {
        const chatId = getChatId(msg) || 0;
        const aliasId = keywordAlias.get(chatId);
        if (aliasId) {
          await msg.edit({
            text: `🔗 当前群组继承自：<code>${aliasId}</code>`,
            parseMode: "html",
          });
        } else {
          await msg.edit({
            text: "ℹ️ 当前群组没有继承设置",
          });
        }
        return;
      }
    }

    if (args.length === 2) {
      if (args[0] === "rm") {
        try {
          const idList = parseTaskIds(args[1]);
          const result = keywordTasks.removeByIds(idList);
          keywordTasks.saveToDB();
          await msg.edit({
            text: `✅ 已删除任务成功 <code>${result.success}</code> 个，失败 <code>${result.failed}</code> 个。`,
            parseMode: "html",
          });
        } catch (error: any) {
          await msg.edit({
            text: `❌ <b>参数错误:</b> ${htmlEscape(error.message || error)}`,
            parseMode: "html",
          });
        }
        return;
      } else if (args[0] === "list" && args[1] === "all") {
        const taskList = keywordTasks.printAllTasks(true);
        await msg.edit({
          text: `<b>所有关键词任务：</b>\n\n${taskList}`,
          parseMode: "html",
        });
        return;
      } else if (args[0] === "alias") {
        const chatId = getChatId(msg) || 0;
        if (args[1] === "rm") {
          if (!keywordAlias.get(chatId)) {
            await msg.edit({
              text: "ℹ️ 当前群组没有继承设置",
            });
            return;
          }
          keywordAlias.remove(chatId);
          await msg.edit({
            text: "✅ 已删除继承设置",
          });
        } else {
          try {
            const cid = Number(args[1]);
            if (!Number.isSafeInteger(cid) || cid === 0 || cid === chatId) throw new Error("请输入正确的群组ID（不能继承自己）");
            keywordAlias.add(chatId, cid);
            await msg.edit({
              text: `✅ 已添加继承：<code>${cid}</code>`,
              parseMode: "html",
            });
          } catch (error: any) {
            await msg.edit({
              text: `❌ <b>参数错误:</b> ${htmlEscape(
                error.message || "请输入正确的参数"
              )}`,
              parseMode: "html",
            });
          }
        }
        return;
      }
    }

    let chatId: number;
    try {
      if (msg.chat?.id) {
        chatId = Number(msg.chat.id);
      } else if (msg.peerId) {
        chatId = Number(msg.peerId.toString());
      } else if (msg.chatId) {
        chatId = Number(msg.chatId.toString());
      } else {
        chatId = 0;
      }
    } catch (error) {
      chatId = 0;
    }

    if (!chatId || chatId === 0) {
      await msg.edit({ text: "❌ 无法获取聊天ID，请重试。" });
      return;
    }

    const task = new KeywordTask({
      task_id: keywordTasks.getNextTaskId(),
      cid: chatId,
      key: "",
      msg: "",
      include: true,
      regexp: false,
      exact: false,
      case: false,
      ignore_forward: false,
      reply: true,
      delete: false,
      ban: 0,
      restrict: 0,
      delay_delete: 0,
      source_delay_delete: 0,
    });

    try {
      if (keywordTasks.getAll().length >= 500) throw new Error("任务数量已达上限 500");
      task.parseTask(fullArgs);
      keywordTasks.add(task);
      keywordTasks.saveToDB();
      await msg.edit({
        text: `✅ 已添加关键词任务，ID 为 <code>${task.task_id}</code>。`,
        parseMode: "html",
      });
    } catch (error: any) {
      await msg.edit({
        text: `❌ <b>参数错误:</b> ${htmlEscape(error.message || error)}`,
        parseMode: "html",
      });
    }
  } catch (error: any) {
    console.error("Keyword plugin error:", error);
    await msg.edit({
      text: `❌ 操作失败：${error.message || error}`,
    });
  }
};

class KeywordPlugin extends Plugin {
  cleanup(): void {
    for (const timer of pendingDeleteTimers) {
      clearTimeout(timer);
    }
    pendingDeleteTimers.clear();
    try {
      if (db && typeof db.close === "function") {
        db.close();
        db = null as any;
      }
    } catch (error) {
      console.error("Failed to close keyword DB:", error);
      db = null as any;
    }
  }

  description: string = `关键词自动回复/删除/封禁管理\n\n${help_text}`;

  panelAdapter: PanelSettingsAdapter = {
    id: "keyword",
    title: "keyword 关键词回复",
    description: "命中关键词自动回复/删除/封禁；总开关与冷却可在面板调，任务增删仍在目标聊天内用命令（任务带封禁等动作，不在面板直接改）。",
    category: "插件配置",
    icon: "🔑",
    getSchema: (): PanelSettingField[] => [
      { key: "task_count", label: "关键词任务", type: "status" },
      { key: "chat_count", label: "覆盖聊天", type: "status" },
      { key: "alias_count", label: "继承关系", type: "status" },
      { key: "enabled", label: "启用关键词回复", type: "boolean" },
      { key: "cooldown_sec", label: "同一用户触发冷却（秒）", type: "number", min: 0, max: 3600,
        description: "同一任务对同一用户在此间隔内只触发一次" },
      { key: "task_list", label: "任务列表（只读）", type: "textarea", readonly: true, maxLength: 10000,
        description: "每行 ID · 聊天ID · 关键词 · 动作；增删任务请在聊天内用命令" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      const tasks = keywordTasks.getAll();
      const chats = new Set(tasks.map((t) => t.cid));
      let aliasCount = 0;
      try {
        const row = db?.prepare("SELECT COUNT(*) AS n FROM keyword_alias").get() as any;
        aliasCount = Number(row?.n || 0);
      } catch { /* status only */ }
      const lines = tasks.slice(0, 100).map((t) => {
        const actions = [
          "回复",
          t.delete ? "删原消息" : "",
          t.ban ? `封禁${t.ban}秒` : "",
          t.restrict ? `限制${t.restrict}秒` : "",
        ].filter(Boolean).join("/") || "无动作";
        const key = t.key.length > 40 ? `${t.key.slice(0, 40)}…` : t.key;
        return `#${t.task_id} · ${t.cid} · ${key} · ${actions}`;
      });
      if (tasks.length > 100) lines.push(`…共 ${tasks.length} 个，仅显示前 100 个`);
      return {
        task_count: `${tasks.length} 个`,
        chat_count: `${chats.size} 个`,
        alias_count: `${aliasCount} 条`,
        enabled: panelConfig.enabled,
        cooldown_sec: panelConfig.cooldown_sec,
        task_list: lines.length ? lines.join("\n") : "暂无任务",
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      let changed = false;
      if (typeof patch.enabled === "boolean") {
        panelConfig.enabled = patch.enabled;
        changed = true;
      }
      if (typeof patch.cooldown_sec === "number" && Number.isFinite(patch.cooldown_sec)) {
        panelConfig.cooldown_sec = Math.min(3600, Math.max(0, Math.round(patch.cooldown_sec)));
        changed = true;
      }
      if (changed) savePanelConfig();
    },
  };
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    keyword,
  };
  listenMessageHandler?: ((msg: Api.Message) => Promise<void>) | undefined =
    async (message) => {
      try {
        const text =
          message.message ||
          (message.media && "caption" in message.media
            ? String(message.media.caption || "")
            : "");
        if (!text) {
          return;
        }

        if (message.out) {
          return;
        }

        await keywordTasks.checkAndReply(message);
      } catch (error) {
        console.error("Process keyword message error:", error);
      }
    };
}

export default new KeywordPlugin();

export async function processKeywordMessage(
  message: Api.Message
): Promise<void> {
  try {
    const text =
      message.message ||
      (message.media && "caption" in message.media
        ? String(message.media.caption || "")
        : "");
    if (!text) {
      return;
    }

    if (message.out) {
      return;
    }

    await keywordTasks.checkAndReply(message);
  } catch (error) {
    console.error("Process keyword message error:", error);
  }
}
