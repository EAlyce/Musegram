import { getPrefixes } from "@utils/pluginManager";
import { Plugin } from "@utils/pluginBase";
import { Api, TelegramClient } from "teleproto";
import { RPCError } from "teleproto/errors";
import { safeGetMessages, safeGetReplyMessage } from "@utils/safeGetMessages";
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

class RePlugin extends Plugin {

  description: string = `复读：回复一条消息，把它（及后续消息）原样再发一遍
<code>${mainPrefix}re</code> - 复读被回复的那条（须回复消息使用）
<code>${mainPrefix}re [消息数 N] [复读次数 M]</code> - 从被回复消息起取 N 条，整组重复 M 次（均默认 1，须正整数）
优先转发（带原作者标记）；群组禁止转发时改为复制发送（不带原作者标记）。`;
  cmdHandlers: Record<
    string,
    (msg: Api.Message, trigger?: Api.Message) => Promise<void>
  > = {
    re: async (msg, trigger) => {
      const text = (msg.text || "").trim();
      const prefix = [...getPrefixes()]
        .sort((a, b) => b.length - a.length)
        .find((p) => text.startsWith(p));
      const rest = prefix ? text.slice(prefix.length) : text;
      const args = rest.replace(/^\S+/, "").trim().split(/\s+/).filter(Boolean);
      const parsePositive = (v: string | undefined): number | null => {
        if (v === undefined) return 1;
        if (!/^\d+$/.test(v)) return null;
        const n = parseInt(v, 10);
        return n > 0 ? n : null;
      };
      const count = parsePositive(args[0]);
      const repeat = parsePositive(args[1]);
      if (count === null || repeat === null || args.length > 2) {
        await msg.edit({
          text: `参数须为正整数，用法：<code>${mainPrefix}re [消息数 N] [复读次数 M]</code>`,
          parseMode: "html",
        });
        return;
      }

      try {
        if (!msg.isReply) {
          await msg.edit({ text: "你必须回复一条消息才能够进行复读" });
          return;
        }
        let replied = await safeGetReplyMessage(msg);
        if (!replied?.peerId) {
          await msg.client?.sendMessage(msg.peerId, {
            message: "无法获取被回复的消息，请重试。",
          });
          return;
        }
        const messages = await safeGetMessages(msg.client, replied.peerId, {
          offsetId: replied!.id - 1,
          limit: count,
          reverse: true,
        });

        // 双向删除命令消息
        await msg.safeDelete({ revoke: true });
        
        // 尝试使用转发方式复读
        let forwardFailed = false;
        for (let i = 0; i < repeat; i++) {
          if (messages && messages.length > 0) {
            try {
              // 使用原始 API 以支持论坛话题 (topMsgId)
              const toPeer = await msg.getInputChat();
              const fromPeer = await replied!.getInputChat();
              const ids = messages.map((m) => m.id);
              const topMsgId =
                replied?.replyTo?.replyToTopId || replied?.replyTo?.replyToMsgId;

              await msg.client?.invoke(
                new Api.messages.ForwardMessages({
                  fromPeer,
                  id: ids,
                  toPeer,
                  // 如果在论坛话题中，指定话题的顶层消息 ID
                  ...(topMsgId ? { topMsgId } : {}),
                })
              );
            } catch (error) {
              if (error instanceof RPCError && error.errorMessage === "CHAT_FORWARDS_RESTRICTED") {
                forwardFailed = true;
                break;
              } else {
                throw error;
              }
            }
          }
        }
        
        // 如果转发失败（群组禁止转发），使用复制方式
        if (forwardFailed && messages && messages.length > 0) {
          let skipped = 0;
          for (let i = 0; i < repeat; i++) {
            for (const message of messages) {
              const copied = await this.copyMessage(msg.client!, msg.peerId, message, replied?.replyTo?.replyToTopId || replied?.replyTo?.replyToMsgId);
              if (!copied) skipped++;
            }
          }
          if (skipped > 0) {
            await msg.client?.sendMessage(msg.peerId, {
              message: `复读完成，其中 ${skipped} 条无媒体无文本消息无法复制，已跳过。`,
            });
          }
        }
      } catch (error) {
        if (error instanceof RPCError) {
          await msg.client?.sendMessage(msg.peerId, {
            message: error.message || "发生错误，无法复读消息。请稍后再试。",
          });
        } else {
          await msg.client?.sendMessage(msg.peerId, {
            message: "发生未知错误，无法复读消息。请稍后再试。",
          });
        }
      }
      if (trigger) {
        await trigger.safeDelete({ revoke: true });
      }
    },
  };

  // 复制消息内容并发送（用于禁止转发的群组）
  private async copyMessage(
    client: TelegramClient,
    peerId: any,
    message: Api.Message,
    topMsgId?: number
  ): Promise<boolean> {
    try {
      const sendOptions: any = {
        ...(topMsgId ? { replyTo: topMsgId } : {}),
      };

      // 处理不同类型的消息
      if (message.media) {
        // 有媒体的消息
        sendOptions.file = message.media;
        sendOptions.message = message.message || "";
        
        // 复制消息格式（加粗、斜体等）
        if (message.entities && message.entities.length > 0) {
          sendOptions.formattingEntities = message.entities;
        }
        
        await client.sendFile(peerId, sendOptions);
      } else if (message.message) {
        // 纯文本消息
        sendOptions.message = message.message;
        
        // 复制消息格式
        if (message.entities && message.entities.length > 0) {
          sendOptions.formattingEntities = message.entities;
        }
        
        await client.sendMessage(peerId, sendOptions);
      } else {
        return false;
      }
      return true;
    } catch (error) {
      console.error("复制消息失败:", error);
      throw error;
    }
  }
}

const plugin = new RePlugin();

export default plugin;
