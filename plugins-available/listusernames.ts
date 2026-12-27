// @musegram-plugin-version: 1.0.2
import { Plugin } from "@utils/pluginBase";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import { getPrefixes } from "@utils/pluginManager";

import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

// HTML转义函数（必需）
const codeTag = (text: string | number): string => `<code>${htmlEscape(String(text))}</code>`;

const help_text = `📋 <b>listusernames - 列出我管理的公开群组/频道</b>

<b>命令格式：</b>
<code>${mainPrefix}listusernames</code>（无参数；多余参数会被忽略）

<b>功能说明：</b>
• 列出当前账号担任管理员的公开群组/频道（不等于全部为自己创建）
• 每项显示标题、类型（频道/群组）、@用户名与 ID，末尾附频道/群组数量统计
• 没有公开群组/频道时提示为空；按频道/群组分组显示，列表过长时分段发送`;

class ListUsernamesPlugin extends Plugin {

  description = help_text;
  
  cmdHandlers = {
    listusernames: async (msg: Api.Message): Promise<void> => {
      try {
        const client = await getGlobalClient();
        if (!client) {
          await msg.edit({ text: "❌ 客户端未就绪", parseMode: "html" });
          return;
        }

        // 发送处理中提示
        await msg.edit({ 
          text: "🔄 <b>正在获取公开群组/频道列表...</b>", 
          parseMode: "html" 
        });

        // 调用Telegram API获取公开频道
        const result = await client.invoke(
          new Api.channels.GetAdminedPublicChannels({})
        );

        if (!result.chats || result.chats.length === 0) {
          await msg.edit({ 
            text: "📭 <b>没有找到公开群组/频道</b>\n\n您目前没有拥有任何公开群组或频道",
            parseMode: "html" 
          });
          return;
        }

        // 按频道/群组分组构建，逐项分段发送不硬切 HTML
        const channels = result.chats.filter((chat: any) => chat.broadcast);
        const groups = result.chats.filter((chat: any) => !chat.broadcast);
        const entry = (chat: any, index: number) => {
          const title = chat.title ? htmlEscape(chat.title) : "未知标题";
          const username = chat.username ? `@${chat.username}` : "无用户名";
          const chatId = chat.id ? chat.id.toString() : "未知ID";
          return `<b>${index + 1}.</b> ${title}\n   👤 用户名: ${codeTag(username)}\n   🆔 ID: ${codeTag(chatId)}`;
        };
        const sections: string[] = [
          `📋 <b>我管理的公开群组/频道</b>\n\n共找到 <b>${result.chats.length}</b> 个（频道 ${channels.length} · 群组 ${groups.length}）：`,
        ];
        if (channels.length) sections.push(`📢 <b>频道（${channels.length}）</b>\n\n` + channels.map(entry).join("\n\n"));
        if (groups.length) sections.push(`👥 <b>群组（${groups.length}）</b>\n\n` + groups.map(entry).join("\n\n"));
        sections.push(`📊 <b>统计信息：</b>频道 ${channels.length} · 群组 ${groups.length} · 总计 ${result.chats.length}`);
        const chunks: string[] = [];
        let cur = "";
        for (const sec of sections) {
          for (const block of sec.split("\n\n")) {
            if (cur && (cur + "\n\n" + block).length > 4000) { chunks.push(cur); cur = block; }
            else cur += (cur ? "\n\n" : "") + block;
          }
        }
        if (cur) chunks.push(cur);
        await msg.edit({ text: chunks[0], parseMode: "html" });
        for (let i = 1; i < chunks.length; i++) {
          await client.sendMessage(msg.peerId, { message: chunks[i], parseMode: "html", replyTo: msg.id });
        }

      } catch (error: any) {
        console.error("[listusernames] 错误:", error);
        
        let errorMessage = "❌ <b>获取列表失败</b>\n\n";
        
        if (error.message?.includes("AUTH_KEY_UNREGISTERED")) {
          errorMessage += "会话已失效，请重新登录";
        } else if (error.message?.includes("FLOOD_WAIT")) {
          const waitTime = parseInt(error.message.match(/\d+/)?.[0] || "60");
          errorMessage += `请求过于频繁，请等待 ${waitTime} 秒后重试`;
        } else if (error.message?.includes("CHANNEL_PRIVATE")) {
          errorMessage += "无法访问私有频道，请确保机器人有相应权限";
        } else {
          errorMessage += `错误信息: ${htmlEscape(error.message || "未知错误")}`;
        }

        await msg.edit({ 
          text: errorMessage, 
          parseMode: "html" 
        });
      }
    }
  };
}

export default new ListUsernamesPlugin();
