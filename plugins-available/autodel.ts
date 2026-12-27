// @musegram-plugin-version: 1.1.1
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { getGlobalClient, type GenerationContext } from "@utils/runtimeManager";
import { Api } from "teleproto";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import Database from "better-sqlite3";
import path from "path";

import { safeGetMe } from "@utils/authGuards";
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

/** 会话键：带标记的 peer id（与面板点选的对话 ID 一致）。
 * 旧版用 msg.peerId.toString()，对 Peer 对象恒为 "[object Object]"，
 * 所有聊天的单聊设置实际共用一键、等效全局，loadExistingSettings 中等价迁移。 */
function chatKeyOf(msg: Api.Message): string {
  const peer: any = msg.peerId;
  if (peer?.userId !== undefined) return String(peer.userId);
  if (peer?.channelId !== undefined) return `-100${peer.channelId}`;
  if (peer?.chatId !== undefined) return `-${peer.chatId}`;
  return String((msg as any).chatId ?? "");
}


const HELP_TEXT = `🕒 <b>定时自动删除消息</b><br/><br/>
<b>命令</b>（本插件按聊天删自己全部消息；只删命令消息用 autodelcmd）<br/>
• <code>${mainPrefix}autodel [时间] [global]</code> 设置自动删除<br/>
• <code>${mainPrefix}autodel list</code> 查看当前设置<br/>
• <code>${mainPrefix}autodel cancel [global]</code> 取消设置<br/><br/>
<b>时间格式</b><br/>
• 数字与单位连写：<code>30seconds</code>、<code>5minutes</code>、<code>2hours</code>、<code>1days</code><br/>
• 简写：<code>30s</code>、<code>5m</code>、<code>2h</code>、<code>1d</code><br/>
• 中文：<code>30秒</code>、<code>5分</code>/<code>5分钟</code>、<code>2小时</code>/<code>2时</code>、<code>1天</code><br/><br/>
<b>示例</b><br/>
• <code>${mainPrefix}autodel 30s</code><br/>
• <code>${mainPrefix}autodel 5分钟 global</code>（设置全局）<br/><br/>
<b>⚠️ 安全说明</b><br/>
• 只会删除您自己发送的消息<br/>
• 最小删除时间为5秒`;

class AutoDelPlugin extends Plugin {
  cleanup(): void {
    if (this.db) {
      try {
        this.db.close();
      } catch {}
    }
    this.db = null;
    this.settings.clear();
    this.lifecycle = null;
    this.initPromise = null;
  }

  description: string = HELP_TEXT;
  private db: Database.Database | null = null;
  private settings: Map<string, number> = new Map();
  private lifecycle: GenerationContext | null = null;
  private panelChat = "";
  private panelChatSeconds = "300";
  private panelResult = "";
  private initPromise: Promise<void> | null = null;

  async setup(context: { lifecycle: GenerationContext }): Promise<void> {
    this.lifecycle = context.lifecycle;
    // Singleton plugin: the constructor's initDatabase() only runs once, but
    // cleanup() nulls this.db and clears this.settings on every reload. Without
    // re-initializing here, autodel silently stops working after .reload (db is
    // null, settings empty) until a full process restart. Re-init on every load.
    if (!this.db) {
      await this.ensureDatabase();
    }
  }

  private ensureDatabase(): Promise<void> {
    if (this.db) return Promise.resolve();
    if (!this.initPromise) {
      this.initPromise = this.initDatabase().finally(() => {
        this.initPromise = null;
      });
    }
    return this.initPromise;
  }
  
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    autodel: this.handleAutoDel.bind(this)
  };

  panelAdapter: PanelSettingsAdapter = {
    id: "autodel",
    title: "autodel 定时删除",
    description: "自己发送的消息到时自动删除；全局秒数可在面板调，单个聊天仍在该聊天内用命令设置。",
    category: "插件配置",
    icon: "🕒",
    getSchema: (): PanelSettingField[] => [
      { key: "global_status", label: "全局设置", type: "status" },
      { key: "chat_count", label: "已单独配置的聊天", type: "status" },
      { key: "global_seconds", label: "全局自动删除（秒）", type: "string", placeholder: "点选秒数",
        pickOptions: ["0", "30", "300", "3600", "86400"].map((v) => ({ value: v, label: v === "0" ? "0（取消全局）" : `${v} 秒` })),
        pickManualLabel: "手动输入秒数（0 或 5-604800）…",
        description: "0=取消全局；开启时最少 5 秒，只删自己发送的消息" },
      { key: "chat_list", label: "各聊天设置（只读）", type: "textarea", readonly: true, maxLength: 10000,
        description: "每行 聊天ID：秒数" },
      { key: "chat_pick", label: "单个聊天", type: "string", placeholder: "点选聊天", pickSource: "chats",
        pickManualLabel: "手动输入聊天 ID…", description: "与下方秒数配合，点应用写入该聊天设置（覆盖全局）" },
      { key: "chat_seconds", label: "该聊天自动删除（秒）", type: "string", placeholder: "点选秒数",
        pickOptions: ["0", "30", "300", "3600", "86400"].map((v) => ({ value: v, label: v === "0" ? "0（取消该聊天）" : `${v} 秒` })),
        pickManualLabel: "手动输入秒数（0 或 5-604800）…" },
      { key: "chat_apply", label: "应用到该聊天", type: "action", actionLabel: "应用" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      await this.ensureDatabase();
      const globalSeconds = this.settings.get("0") || 0;
      const chats = [...this.settings.entries()].filter(([id]) => id !== "0");
      return {
        global_status: globalSeconds ? `${globalSeconds} 秒` : "未设置",
        chat_count: `${chats.length} 个`,
        global_seconds: String(globalSeconds),
        chat_list: chats.length
          ? chats.map(([id, sec]) => `${id}：${sec} 秒`).join("\n")
          : "无",
        chat_pick: this.panelChat,
        chat_seconds: this.panelChatSeconds,
        __action_result: this.panelResult,
        __reload_schema: true,
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      if (typeof patch.chat_pick === "string") this.panelChat = patch.chat_pick.trim();
      if (patch.chat_seconds !== undefined) this.panelChatSeconds = String(patch.chat_seconds);
      if (patch.__action === "chat_apply") {
        if (!this.panelChat) throw new Error("先点选聊天");
        const sec = Math.round(Number(this.panelChatSeconds));
        if (!Number.isFinite(sec) || sec < 0 || sec > 604800 || (sec !== 0 && sec < 5)) {
          throw new Error("自动删除时间不能少于 5 秒（填 0 取消该聊天）");
        }
        await this.ensureDatabase();
        if (sec === 0) {
          this.settings.delete(this.panelChat);
          this.db?.prepare("DELETE FROM autodel_settings WHERE chat_id = ?").run(this.panelChat);
          this.panelResult = "✅ 已取消该聊天设置";
        } else {
          this.settings.set(this.panelChat, sec);
          this.db?.prepare(
            "INSERT OR REPLACE INTO autodel_settings (chat_id, seconds) VALUES (?, ?)"
          ).run(this.panelChat, sec);
          this.panelResult = `✅ 该聊天 ${sec} 秒后自动删除自己消息`;
        }
        return;
      }
      if (patch.global_seconds === undefined || !Number.isFinite(Number(patch.global_seconds))) return;
      const seconds = Math.round(Number(patch.global_seconds));
      // 与命令一致：最小 5 秒；0 表示取消全局
      if (seconds !== 0 && seconds < 5) {
        throw new Error("自动删除时间不能少于 5 秒（填 0 取消全局）");
      }
      await this.ensureDatabase();
      if (seconds === 0) {
        this.settings.delete("0");
        this.db?.prepare("DELETE FROM autodel_settings WHERE chat_id = ?").run("0");
      } else {
        this.settings.set("0", seconds);
        this.db?.prepare(
          "INSERT OR REPLACE INTO autodel_settings (chat_id, seconds) VALUES (?, ?)"
        ).run("0", seconds);
      }
    },
  };

  constructor() {
    super();
    void this.ensureDatabase();
  }

  private async initDatabase(): Promise<void> {
    try {
      const assetsDir = await createDirectoryInAssets("autodel");
      const dbPath = path.join(assetsDir, "autodel.db");
      
      this.db = new Database(dbPath);
      
      this.db.exec(`
        CREATE TABLE IF NOT EXISTS autodel_settings (
          chat_id TEXT PRIMARY KEY,
          seconds INTEGER NOT NULL
        )
      `);
      
      await this.loadExistingSettings();
    } catch (error) {
      console.error("Failed to initialize autodel database:", error);
    }
  }

  private async loadExistingSettings(): Promise<void> {
    if (!this.db) return;
    
    try {
      const settings = this.db.prepare(
        "SELECT * FROM autodel_settings"
      ).all() as { chat_id: string; seconds: number }[];
      
      for (const setting of settings) {
        this.settings.set(setting.chat_id, setting.seconds);
      }
      // 等价迁移旧 "[object Object]" 键：它过去对所有聊天生效且优先于全局，
      // 故迁移为全局键 "0" 并覆盖旧全局值，行为不变。
      const legacy = this.settings.get("[object Object]");
      if (legacy !== undefined) {
        this.settings.delete("[object Object]");
        this.settings.set("0", legacy);
        this.db.prepare("DELETE FROM autodel_settings WHERE chat_id = ?").run("[object Object]");
        this.db.prepare(
          "INSERT OR REPLACE INTO autodel_settings (chat_id, seconds) VALUES (?, ?)"
        ).run("0", legacy);
        console.log("[autodel] 已将旧单聊设置等价迁移为全局设置");
      }
    } catch (error) {
      console.error("Failed to load existing settings:", error);
    }
  }

  private async handleAutoDel(msg: Api.Message): Promise<void> {
    const args = msg.message.split(" ").slice(1);
    
    if (args.length === 0 || args[0] === "help") {
      await msg.edit({
        text: this.getHelpText(),
        parseMode: "html"
      });
      return;
    }
    
    if (args[0] === "list") {
      await this.showAutoDelSettings(msg);
      return;
    }
     
    if (args[0] === "cancel") {
      await this.cancelAutoDelSetting(msg, args.includes("global"));
      return;
    }
     
    const timeStr = args[0];
    const isGlobal = args.includes("global");
    
    const delaySeconds = this.parseTimeString(timeStr);
    if (delaySeconds === null) {
      await msg.edit({
        text: "❌ 时间格式错误，请使用如：30 seconds, 5 minutes, 2 hours, 1 days"
      });
      return;
    }
     
    // 设置自动删除配置
    await this.setAutoDelSetting(msg, delaySeconds, isGlobal);
  }

  private getHelpText(): string {
    return HELP_TEXT;
  }

  private async showAutoDelSettings(msg: Api.Message): Promise<void> {
    const chatId = chatKeyOf(msg);
    const globalSeconds = this.settings.get("0");
    const chatSeconds = this.settings.get(chatId);
    
    let text = "📋 <b>自动删除设置：</b>\n\n";
    
    if (chatSeconds) {
      text += `当前聊天：${chatSeconds} 秒\n`;
    } else if (globalSeconds) {
      text += `当前聊天：全局 ${globalSeconds} 秒\n`;
    } else {
      text += "当前聊天：未设置\n";
    }
    
    if (globalSeconds) {
      text += `全局设置：${globalSeconds} 秒`;
    } else {
      text += "全局设置：未设置";
    }
    
    await msg.edit({
      text,
      parseMode: "html"
    });
  }

  private async cancelAutoDelSetting(msg: Api.Message, isGlobal: boolean): Promise<void> {
    const chatId = isGlobal ? "0" : chatKeyOf(msg);
    
    if (!this.settings.has(chatId)) {
      await msg.edit({
        text: "❌ 未开启自动删除"
      });
      return;
    }
    
    this.settings.delete(chatId);
    
    if (this.db) {
      try {
        this.db.prepare("DELETE FROM autodel_settings WHERE chat_id = ?").run(chatId);
      } catch (error) {
        console.error("Failed to delete setting:", error);
      }
    }
    
    await msg.edit({
      text: "✅ 取消自动删除任务成功。"
    });
  }

  private async setAutoDelSetting(msg: Api.Message, seconds: number, isGlobal: boolean): Promise<void> {
    const chatId = isGlobal ? "0" : chatKeyOf(msg);
    
    // 安全限制：最小删除时间为5秒，防止滥用
    if (seconds < 5) {
      await msg.edit({
        text: "❌ 为了安全考虑，自动删除时间不能少于5秒"
      });
      return;
    }
    
    this.settings.set(chatId, seconds);
    
    if (this.db) {
      try {
        this.db.prepare(
          "INSERT OR REPLACE INTO autodel_settings (chat_id, seconds) VALUES (?, ?)"
        ).run(chatId, seconds);
      } catch (error) {
        console.error("Failed to save setting:", error);
      }
    }
    
    await msg.edit({
      text: `✅ 设置自动删除任务成功。\n⚠️ 注意：只会删除您自己发送的消息`
    });
  }

  // 监听所有消息，为符合条件的消息添加删除任务
  listenMessageHandler = async (msg: Api.Message): Promise<void> => {
    // 跳过命令消息
    if (!msg.message || msg.message.startsWith(".") || msg.message.startsWith(",")) {
      return;
    }
    
    const chatId = chatKeyOf(msg);
    const globalSeconds = this.settings.get("0");
    const chatSeconds = this.settings.get(chatId);
    
    const seconds = chatSeconds || globalSeconds;
    if (!seconds) return;
    
    // 获取当前用户ID
    const client = await getGlobalClient();
    if (!client) return;
    
    const me = await safeGetMe(client);
           if (!me) return;
    const myId = Number(me.id);
    
    // 只删除自己发送的消息
    if (!msg.fromId) {
      return;
    }
    
    let senderId: number;
    if ('userId' in msg.fromId) {
      senderId = Number(msg.fromId.userId);
    } else if (typeof msg.fromId === 'object' && 'value' in msg.fromId) {
      senderId = Number(msg.fromId.value);
    } else {
      senderId = Number(msg.fromId);
    }
    
    if (senderId !== myId) {
      return;
    }
    
    // 设置定时删除
    const lifecycle = this.lifecycle;
    if (!lifecycle || lifecycle.signal.aborted) return;
    lifecycle.setTimeout(() => {
      const task = (async () => {
        try {
          const client = await getGlobalClient();
          if (!client) return;
          
          // 只删除自己的消息，不使用revoke强制删除
          await client.deleteMessages(msg.peerId, [msg.id], {
            revoke: false
          });
        } catch (error) {
          console.error("Failed to auto delete message:", error);
        }
      })();
      lifecycle.trackTask(task, { label: "autodel:delete-message" });
      task.catch(() => undefined);
    }, seconds * 1000, { label: "autodel:delete-message-timer" });
  }

  private parseTimeString(timeStr: string): number | null {
    // 支持多种格式：
    // 英文全称/复数：30 second(s), 5 minute(s), 2 hour(s), 1 day(s)
    // 英文简写：30s, 5m, 2h, 1d, sec/secs, min/mins, hr/hrs
    // 中文单位：30秒, 5分, 5分钟, 2小时/2时, 1天（大小写与空格均可忽略）
    if (!timeStr) return null;
    const str = String(timeStr).trim();

    // 统一移除多余空格
    const compact = str.replace(/\s+/g, "");

    // 先尝试英文“数字+单位（可空格）”形式
    const matchLoose = str.match(/^\s*(\d+)\s*(seconds?|secs?|s|minutes?|mins?|m|hours?|hrs?|h|days?|d)\s*$/i);
    if (matchLoose) {
      const value = parseInt(matchLoose[1], 10);
      const unitRaw = matchLoose[2].toLowerCase();
      const unit = unitRaw as string;

      const multipliers: Record<string, number> = {
        s: 1, sec: 1, secs: 1, second: 1, seconds: 1,
        m: 60, min: 60, mins: 60, minute: 60, minutes: 60,
        h: 3600, hr: 3600, hrs: 3600, hour: 3600, hours: 3600,
        d: 86400, day: 86400, days: 86400
      };

      // 归一化到键
      const key = (
        unit === 's' || unit === 'sec' || unit === 'secs' || unit === 'second' || unit === 'seconds' ? 'seconds' :
        unit === 'm' || unit === 'min' || unit === 'mins' || unit === 'minute' || unit === 'minutes' ? 'minutes' :
        unit === 'h' || unit === 'hr' || unit === 'hrs' || unit === 'hour' || unit === 'hours' ? 'hours' :
        unit === 'd' || unit === 'day' || unit === 'days' ? 'days' : unit
      );

      const mul = multipliers[key];
      return Number.isFinite(mul) ? value * mul : null;
    }

    // 再尝试英文“紧凑简写”形式（如 30s/5m/2h/1d）
    const matchCompact = compact.match(/^(\d+)(s|sec|secs|m|min|mins|h|hr|hrs|d)$/i);
    if (matchCompact) {
      const value = parseInt(matchCompact[1], 10);
      const unit = matchCompact[2].toLowerCase();
      const multipliers: Record<string, number> = {
        s: 1, sec: 1, secs: 1,
        m: 60, min: 60, mins: 60,
        h: 3600, hr: 3600, hrs: 3600,
        d: 86400
      };
      const mul = multipliers[unit];
      return Number.isFinite(mul) ? value * mul : null;
    }

    // 中文单位（支持：秒/分/分钟/小时/时/天），也兼容中英混写无空格
    const zhMatch = compact.match(/^(\d+)(秒|分|分钟|小时|时|天)$/);
    if (zhMatch) {
      const value = parseInt(zhMatch[1], 10);
      const unit = zhMatch[2];
      const multipliers: Record<string, number> = {
        '秒': 1,
        '分': 60,
        '分钟': 60,
        '小时': 3600,
        '时': 3600,
        '天': 86400
      };
      const mul = multipliers[unit];
      return Number.isFinite(mul) ? value * mul : null;
    }

    return null;
  }
}

export default new AutoDelPlugin();
