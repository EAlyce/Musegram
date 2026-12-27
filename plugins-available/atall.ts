// @musegram-plugin-version: 1.1.1
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { openStore, type Store } from "@utils/lowdbStore";
import path from "path";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import { getPrefixes } from "@utils/pluginManager";

import { htmlEscape } from "@utils/htmlEscape";

// HTML转义函数
// 消息分割函数（限制调整为4000字符）
const splitMessagesByMention = (mentions: string[], maxLength = 4000): string[] => {
  const messages: string[] = [];
  let currentMessage = "";
  
  for (const mention of mentions) {
    // 如果当前消息为空，直接添加第一个mention
    if (currentMessage === "") {
      currentMessage = mention;
    } 
    // 如果添加下一个mention后不会超过限制，则添加空格和mention
    else if (currentMessage.length + 1 + mention.length <= maxLength) {
      currentMessage += " " + mention;
    } 
    // 否则保存当前消息，开始新消息
    else {
      messages.push(currentMessage);
      currentMessage = mention;
    }
  }
  
  // 添加最后一个消息
  if (currentMessage) {
    messages.push(currentMessage);
  }
  
  return messages;
};

// ==================== 面板配置（默认值与原硬编码一致） ====================
const PANEL_DEFAULTS = {
  header: "@所有人:",
  skip_bots: true,
  split_length: 4000,
  send_interval_ms: 500,
};
const panelConfig = { ...PANEL_DEFAULTS };
let panelStore: Store<typeof PANEL_DEFAULTS> | null = null;
let panelLoaded: Promise<void> | null = null;

function applyPanelConfig(patch: Record<string, unknown>): void {
  if (typeof patch.header === "string" && patch.header.trim()) {
    panelConfig.header = patch.header.trim().slice(0, 100);
  }
  if (typeof patch.skip_bots === "boolean") panelConfig.skip_bots = patch.skip_bots;
  const num = (v: unknown, min: number, max: number) => {
    const n = typeof v === "string" && v.trim() !== "" ? Number(v) : v;
    return typeof n === "number" && Number.isFinite(n) ? Math.min(max, Math.max(min, Math.round(n))) : null;
  };
  const split = num(patch.split_length, 500, 4000);
  if (split !== null) panelConfig.split_length = split;
  const interval = num(patch.send_interval_ms, 0, 5000);
  if (interval !== null) panelConfig.send_interval_ms = interval;
}

async function ensurePanelConfig(): Promise<void> {
  if (!panelLoaded) {
    panelLoaded = (async () => {
      try {
        const dir = createDirectoryInAssets("atall");
        panelStore = await openStore(path.join(dir, "panel_config.json"), { ...PANEL_DEFAULTS });
        applyPanelConfig(panelStore.data as Record<string, unknown>);
      } catch (error) {
        console.error("[atall] 面板配置加载失败，使用默认值:", error);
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

// 帮助文本
const help_text = `📢 <b>AtAll</b>

📝 <b>功能描述:</b>
• 一键@群组中的所有成员
• 自动处理无用户名用户
• 智能消息分割

🔧 <b>使用方法:</b>
• <code>${getPrefixes()[0]}atall</code> - @群组中的所有成员（无参数，带参数报错不召唤；标题、跳过机器人、分条长度与间隔在面板配置）
• <code>${getPrefixes()[0]}atall help</code> - 查看本帮助

⚠️ <b>注意事项:</b>
• 极大封号风险，后果自负
• 大群组中可能会生成很多条消息；成员列表以 Telegram 返回为准，超大群可能取不全
• 一般来说你可以通过置顶消息来提醒所有人的`;

class AtAllPlugin extends Plugin {

  description = help_text;

  panelAdapter: PanelSettingsAdapter = {
    id: "atall",
    title: "atall @所有人",
    description: "一键 @ 群组所有成员；召唤动作仍在群内用命令执行，面板只调发送参数。",
    category: "插件配置",
    icon: "📢",
    getSchema: (): PanelSettingField[] => [
      { key: "usage", label: "召唤方式", type: "status", description: "在目标群内发送命令，面板不直接召唤" },
      { key: "header", label: "消息标题", type: "string", maxLength: 100 },
      { key: "skip_bots", label: "跳过机器人", type: "boolean" },
      { key: "split_length", label: "单条最大字符", type: "string", placeholder: "点选",
        pickOptions: [{ value: "1000", label: "1000" }, { value: "2000", label: "2000" }, { value: "3500", label: "3500" }, { value: "4000", label: "4000" }], pickManualLabel: "手动输入字符数（500-4000）…" },
      { key: "send_interval_ms", label: "分条发送间隔（毫秒）", type: "string", placeholder: "点选",
        pickOptions: [{ value: "0", label: "0" }, { value: "500", label: "500" }, { value: "1000", label: "1000" }, { value: "2000", label: "2000" }], pickManualLabel: "手动输入毫秒（0-5000）…" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      await ensurePanelConfig();
      return { usage: `${getPrefixes()[0]}atall`, ...panelConfig,
        split_length: String(panelConfig.split_length),
        send_interval_ms: String(panelConfig.send_interval_ms) };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      await ensurePanelConfig();
      applyPanelConfig(patch);
      await savePanelConfig();
    },
  };
  
  cmdHandlers = {
    atall: async (msg: Api.Message) => {
      try {
        const args = (msg.message || "").trim().split(/\s+/).slice(1).filter(Boolean);
        if (args.length === 1 && args[0].toLowerCase() === "help") {
          await msg.edit({ text: help_text, parseMode: "html" });
          return;
        }
        if (args.length > 0) {
          await msg.edit({ text: `❌ 本命令无参数，带参数不召唤。直接发送 <code>${getPrefixes()[0]}atall</code>`, parseMode: "html" });
          return;
        }
        await ensurePanelConfig();
        const client = await getGlobalClient();
        if (!client) {
          await msg.edit({ text: "❌ 无法获取客户端", parseMode: "html" });
          return;
        }

        // 获取当前聊天
        const chat = await msg.getChat();
        if (!chat || !("id" in chat)) {
          await msg.edit({ text: "❌ 此命令只能在群组中使用", parseMode: "html" });
          return;
        }

        const chatId = String(chat.id);
        
        // 显示处理中
        const processingMsg = (await msg.edit({
          text: "🔄 正在获取群组成员列表...",
          parseMode: "html"
        })) ?? msg;

        // 获取所有群组成员
        const participants = await client.getParticipants(chatId, {});
        
        if (!participants || participants.length === 0) {
          await processingMsg.edit({ 
            text: "❌ 无法获取群组成员或群组为空", 
            parseMode: "html" 
          });
          return;
        }

        // 生成@列表
        let mentionList: string[] = [];
        
        for (const participant of participants) {
          // 跳过机器人（面板可关，默认跳过）
          if (panelConfig.skip_bots && participant.bot) continue;
          
          if ("username" in participant && participant.username) {
            mentionList.push(`@${participant.username}`);
          } else {
            // 无用户名，使用mention链接
            let displayName = "";
            if ("firstName" in participant && participant.firstName) {
              displayName = participant.firstName;
              if ("lastName" in participant && participant.lastName) {
                displayName += ` ${participant.lastName}`;
              }
            } else if ("title" in participant && participant.title) {
              displayName = String(participant.title);
            } else {
              continue;
            }
            
            // 使用Telegram mention链接
            mentionList.push(`<a href="tg://user?id=${participant.id}">${htmlEscape(displayName)}</a>`);
          }
        }

        if (mentionList.length === 0) {
          await processingMsg.edit({ 
            text: "❌ 没有可@的成员", 
            parseMode: "html" 
          });
          return;
        }

        // 更新处理状态
        await processingMsg.edit({
          text: `🔄 正在生成@列表... (${mentionList.length} 个成员)`,
          parseMode: "html"
        });

        // 分割消息（基于mention单位），限制调整为4000
        const messageParts = splitMessagesByMention(mentionList, panelConfig.split_length);
        
        // 删除处理中消息
        await processingMsg.delete({ revoke: true }).catch(() => {});
        
        // 发送所有消息部分
        for (let i = 0; i < messageParts.length; i++) {
          const part = messageParts[i];
          
          // 在每条消息开头加上"@所有人:"标题
          const messageContent = `<b>${htmlEscape(panelConfig.header)}</b>\n${part}`;
          
          await client.sendMessage(chatId, {
            message: messageContent,
            parseMode: "html",
            replyTo: i === 0 ? msg.id : undefined
          });
          
          // 为避免消息发送过快，添加短暂延迟
          if (i < messageParts.length - 1) {
            await new Promise(resolve => setTimeout(resolve, panelConfig.send_interval_ms));
          }
        }

      } catch (error: any) {
        console.error("[AtAll Plugin] Error:", error);
        
        let errorMessage = "❌ <b>发生错误:</b> ";
        if (error.message?.includes("CHAT_ADMIN_REQUIRED")) {
          errorMessage += "需要管理员权限来获取成员列表";
        } else if (error.message?.includes("USER_NOT_PARTICIPANT")) {
          errorMessage += "不是群组成员";
        } else if (error.message?.includes("CHANNEL_PRIVATE")) {
          errorMessage += "无法访问私有频道";
        } else {
          errorMessage += htmlEscape(error.message || "未知错误");
        }
        
        await msg.edit({ 
          text: errorMessage, 
          parseMode: "html" 
        });
      }
    }
  };
}

export default new AtAllPlugin();