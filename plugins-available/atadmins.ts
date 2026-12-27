// @musegram-plugin-version: 1.1.1
import { getPrefixes } from "@utils/pluginManager";
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { openStore, type Store } from "@utils/lowdbStore";
import path from "path";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";

import { htmlEscape } from "@utils/htmlEscape";

// 获取命令前缀
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

// HTML转义工具
// 帮助文档
const help_text = `👮 <b>一键 AT 管理员</b>

<b>📝 功能描述:</b>
• 🔔 <b>管理员召唤</b>：一键艾特群组内所有管理员
• 💬 <b>自定义消息</b>：可附带自定义召唤消息
• 📦 <b>智能分片</b>：自动分片避免消息过长
• 🤖 <b>过滤机器人</b>：自动排除机器人和已删除用户

<b>🔧 使用方法:</b>
• <code>${mainPrefix}atadmins</code> - 使用默认消息召唤管理员
• <code>${mainPrefix}atadmins [消息内容]</code> - 附带自定义消息召唤

<b>💡 示例:</b>
• <code>${mainPrefix}atadmins</code> - 默认召唤
• <code>${mainPrefix}atadmins 请查看置顶消息</code> - 自定义消息召唤
• <code>${mainPrefix}atadmins 紧急情况需要处理</code> - 紧急召唤

<b>⚠️ 注意事项:</b>
• 仅限群组使用，私聊无效
• 需要获取群组管理员权限
• 召唤后是否删除命令消息由面板开关决定（新装默认关，存量保留原设置）
• <code>help</code> 是保留字：附言恰为 help 时显示帮助，不召唤
• 支持回复消息时召唤管理员`;

// ==================== 面板配置（默认值与原硬编码一致） ====================
const PANEL_DEFAULTS = {
  default_message: "召唤本群所有管理员",
  delete_command: false, // 新装默认关；存量 panel_config 原值保留
  delete_delay_sec: 3,
  chunk_max_count: 25,
  chunk_max_length: 3500,
  send_interval_ms: 800,
};
const panelConfig = { ...PANEL_DEFAULTS };
let panelStore: Store<typeof PANEL_DEFAULTS> | null = null;
let panelLoaded: Promise<void> | null = null;

function applyPanelConfig(patch: Record<string, unknown>): void {
  if (typeof patch.default_message === "string" && patch.default_message.trim()) {
    panelConfig.default_message = patch.default_message.trim().slice(0, 200);
  }
  if (typeof patch.delete_command === "boolean") panelConfig.delete_command = patch.delete_command;
  const num = (v: unknown, min: number, max: number) => {
    const n = typeof v === "string" && v.trim() !== "" ? Number(v) : v;
    return typeof n === "number" && Number.isFinite(n) ? Math.min(max, Math.max(min, Math.round(n))) : null;
  };
  const delay = num(patch.delete_delay_sec, 0, 60);
  if (delay !== null) panelConfig.delete_delay_sec = delay;
  const count = num(patch.chunk_max_count, 1, 100);
  if (count !== null) panelConfig.chunk_max_count = count;
  const length = num(patch.chunk_max_length, 500, 4000);
  if (length !== null) panelConfig.chunk_max_length = length;
  const interval = num(patch.send_interval_ms, 0, 5000);
  if (interval !== null) panelConfig.send_interval_ms = interval;
}

async function ensurePanelConfig(): Promise<void> {
  if (!panelLoaded) {
    panelLoaded = (async () => {
      try {
        const dir = createDirectoryInAssets("atadmins");
        panelStore = await openStore(path.join(dir, "panel_config.json"), { ...PANEL_DEFAULTS });
        applyPanelConfig(panelStore.data as Record<string, unknown>);
      } catch (error) {
        console.error("[atadmins] 面板配置加载失败，使用默认值:", error);
        panelStore = null;
      }
    })();
  }
  await panelLoaded;
}

async function savePanelConfig(): Promise<void> {
  await ensurePanelConfig();
  if (!panelStore) return;
  Object.assign(panelStore.data, panelConfig);
  await panelStore.write();
}

// Timer tracking for safe cleanup
const pendingTimers = new Set<ReturnType<typeof setTimeout>>();

function scheduleTimer(fn: () => void, ms: number): ReturnType<typeof setTimeout> {
  const t = setTimeout(() => {
    pendingTimers.delete(t);
    fn();
  }, ms);
  pendingTimers.add(t);
  return t;
}

class AtAdminsPlugin extends Plugin {

  description: string = help_text;

  panelAdapter: PanelSettingsAdapter = {
    id: "atadmins",
    title: "atadmins 召唤管理员",
    description: "一键 @ 群组所有管理员；召唤动作仍在群内用命令执行，面板只调默认消息与分片参数。",
    category: "插件配置",
    icon: "👮",
    getSchema: (): PanelSettingField[] => [
      { key: "usage", label: "召唤方式", type: "status", description: "在目标群内发送命令，可附带自定义消息" },
      { key: "default_message", label: "默认召唤消息", type: "string", maxLength: 200 },
      { key: "delete_command", label: "发送后删除命令消息", type: "boolean", description: "新装默认关；存量保留原值" },
      { key: "delete_delay_sec", label: "删除延迟（秒）", type: "string", placeholder: "点选",
        pickOptions: [{ value: "0", label: "0" }, { value: "3", label: "3" }, { value: "5", label: "5" }, { value: "10", label: "10" }, { value: "30", label: "30" }], pickManualLabel: "手动输入秒数（0-60）…",
        collapseWhen: { key: "delete_command", equals: false } },
      { key: "chunk_max_count", label: "每条最多人数", type: "string", placeholder: "点选",
        pickOptions: [{ value: "10", label: "10" }, { value: "25", label: "25" }, { value: "50", label: "50" }, { value: "100", label: "100" }], pickManualLabel: "手动输入人数（1-100）…", description: "与 atall 的区别：atadmins 只召唤管理员，atall 召唤全员" },
      { key: "chunk_max_length", label: "单条最大字符", type: "string", placeholder: "点选",
        pickOptions: [{ value: "1000", label: "1000" }, { value: "2000", label: "2000" }, { value: "3500", label: "3500" }, { value: "4000", label: "4000" }], pickManualLabel: "手动输入字符数（500-4000）…" },
      { key: "send_interval_ms", label: "分条发送间隔（毫秒）", type: "string", placeholder: "点选",
        pickOptions: [{ value: "0", label: "0" }, { value: "500", label: "500" }, { value: "800", label: "800" }, { value: "1500", label: "1500" }, { value: "3000", label: "3000" }], pickManualLabel: "手动输入毫秒（0-5000）…" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      await ensurePanelConfig();
      return { usage: `${mainPrefix}atadmins`, ...panelConfig,
        delete_delay_sec: String(panelConfig.delete_delay_sec),
        chunk_max_count: String(panelConfig.chunk_max_count),
        chunk_max_length: String(panelConfig.chunk_max_length),
        send_interval_ms: String(panelConfig.send_interval_ms) };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      await ensurePanelConfig();
      applyPanelConfig(patch);
      await savePanelConfig();
    },
  };
  
  cmdHandlers: Record<string, (msg: Api.Message, trigger?: Api.Message) => Promise<void>> = {
    atadmins: async (msg: Api.Message) => {
      await ensurePanelConfig();
      const client = await getGlobalClient();
      if (!client) {
        await msg.edit({ text: "❌ 客户端未初始化", parseMode: "html" });
        return;
      }

      // 参数解析（严格按acron.ts模式）
      const lines = msg.message?.trim()?.split(/\r?\n/g) || [];
      const parts = lines?.[0]?.split(/\s+/) || [];
      const [, ...args] = parts; // 跳过命令本身
      const sub = (args[0] || "").toLowerCase();

      try {
        // 明确请求帮助时才显示
        if (sub === "help") {
          await msg.edit({
            text: help_text,
            parseMode: "html"
          });
          return;
        }

        // 执行AT管理员功能
        await this.handleAtAdmins(msg, args);
        
      } catch (error: any) {
        console.error("[atadmins] 插件执行失败:", error);
        await msg.edit({
          text: `❌ <b>操作失败:</b> ${htmlEscape(error.message)}`,
          parseMode: "html"
        });
      }
    }
  };

  // 将管理员 mention 分片，控制单条消息的最大字数与最大 mention 数
  private chunkMentions(mentions: string[], header: string, maxLen = panelConfig.chunk_max_length, maxCount = panelConfig.chunk_max_count): string[] {
    const chunks: string[] = [];
    let current = header;
    let count = 0;
    for (const m of mentions) {
      const toAdd = (count === 0 ? "" : " , ") + m;
      if (count >= maxCount || (current.length + toAdd.length) > maxLen) {
        chunks.push(current);
        current = header + m; // 新开一条
        count = 1;
      } else {
        current += toAdd;
        count++;
      }
    }
    if (count > 0) chunks.push(current);
    return chunks;
  }

  private async handleAtAdmins(msg: Api.Message, args: string[]): Promise<void> {
    const client = await getGlobalClient();
    if (!client) {
      await msg.edit({ text: "❌ 客户端未初始化", parseMode: "html" });
      return;
    }

    try {
      // 检查是否在群组中
      if (!msg.peerId || !(msg.peerId instanceof Api.PeerChannel || msg.peerId instanceof Api.PeerChat)) {
        await msg.edit({ 
          text: `❌ <b>此命令只能在群组中使用</b>\n\n💡 请在群组中使用 <code>${mainPrefix}atadmins</code> 命令`, 
          parseMode: "html" 
        });
        return;
      }

      // 获取管理员列表
      const participants = await client.getParticipants(msg.peerId, {
        filter: new Api.ChannelParticipantsAdmins()
      });

      const admins: string[] = [];
      let adminCount = 0;
      let botCount = 0;
       
      for (const user of participants) {
        if (user && !user.deleted) {
          if (user.bot) {
            botCount++;
            continue; // 跳过机器人
          }
          
          adminCount++;
          const firstName = user.firstName || "";
          const lastName = user.lastName || "";
          const fullName = `${firstName} ${lastName}`.trim() || user.username || "用户";
          const escapedName = htmlEscape(fullName);

          // Always mention the participant by numeric ID. A collectible/NFT
          // username may not be exposed as `user.username`, and a plain
          // @username cannot reliably notify it. Telegram text mentions work
          // independently of a username as long as the user is in the group.
          admins.push(`<a href="tg://user?id=${user.id}">${escapedName}</a>`);
        }
      }

      if (admins.length === 0) {
        await msg.edit({ 
          text: `❌ <b>未找到可召唤的管理员</b>\n\n📊 统计信息:\n• 总管理员: ${adminCount}\n• 机器人管理员: ${botCount}\n• 可召唤: 0\n\n💡 可能原因：所有管理员都是机器人或已删除账户`, 
          parseMode: "html" 
        });
        return;
      }

      // 获取自定义消息内容（HTML转义）
      const customMessage = args.join(" ").trim();
      const say = customMessage ? htmlEscape(customMessage) : htmlEscape(panelConfig.default_message);
      
      const header = `${say}：\n\n`;
      const chunks = this.chunkMentions(admins, header);

      // 逐条发送。HTML text mention 可按用户 ID 艾特，包括 NFT/收藏用户名。
      const baseSendOptions: any = { parseMode: "html" };
      if (msg.replyToMsgId) baseSendOptions.replyTo = msg.replyToMsgId;

      for (const part of chunks) {
        await client.sendMessage(msg.peerId, { ...baseSendOptions, message: part });
        // 小间隔，避免触发频控
        await new Promise((r) => setTimeout(r, panelConfig.send_interval_ms));
      }

      // 延迟删除命令消息（面板可关，默认 3 秒后删除）
      if (panelConfig.delete_command) {
        scheduleTimer(async () => {
          try {
            await msg.delete({ revoke: true });
          } catch (deleteError) {
            console.warn("[atadmins] 删除原消息失败:", deleteError);
          }
        }, panelConfig.delete_delay_sec * 1000);
      }
      
    } catch (error: any) {
      console.error("[atadmins] 获取管理员列表失败:", error);
      
      // 详细错误处理
      let errorText = "❌ <b>获取管理员列表失败</b>\n\n";
      
      if (error.message?.includes("CHAT_ADMIN_REQUIRED")) {
        errorText += "💡 <b>原因:</b> 机器人需要管理员权限才能获取管理员列表";
      } else if (error.message?.includes("CHANNEL_PRIVATE")) {
        errorText += "💡 <b>原因:</b> 无法访问此群组的管理员信息";
      } else if (error.message?.includes("FLOOD_WAIT")) {
        const waitTime = error.message.match(/\d+/)?.[0] || "60";
        errorText += `💡 <b>原因:</b> 请求过于频繁，请等待 ${waitTime} 秒后重试`;
      } else {
        errorText += `💡 <b>错误详情:</b> ${htmlEscape(error.message || "未知错误")}`;
      }
      
      await msg.edit({ 
        text: errorText,
        parseMode: "html"
      });
    }
  }
  cleanup(): void {
    for (const timer of pendingTimers) {
      clearTimeout(timer);
    }
    pendingTimers.clear();
  }
}

export default new AtAdminsPlugin();
