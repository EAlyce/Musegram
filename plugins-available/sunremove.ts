// @musegram-plugin-version: 1.1.1
import { Plugin, type PanelSettingsAdapter } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import { safeGetMe } from "@utils/authGuards";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

// 从 PagerMaid-Modify 的 sunremove 转写：解除本群中被自己踢掉（封禁）的用户
class SunRemovePlugin extends Plugin {
  // Panel visual UI entry (settings page custom renderer in webapp/app.js)
  panelAdapter = {
    id: "sunremove",
    title: "sunremove",
    description: "一键解除被自己做掉的用户",
    category: "插件配置",
    icon: "♻️",
    getSchema: () => [],
    getValues: async () => ({}),
    setValues: async () => {},
  };

  description = `一键解除被自己做掉的用户\n在超级群/频道里发送 <code>${mainPrefix}sunremove</code>：分页收集全部被自己封禁（kicked）的用户并逐个解除封禁，完成后汇报解除/失败数量并自动删除命令消息。只解除自己封的，别人封的不动；无参数。`;
  cmdHandlers = {
    sunremove: async (msg: Api.Message) => {
      const client = await getGlobalClient();
      const me = await safeGetMe(client);
      if (!me) return;
      const myId = Number(me.id);
      let count = 0;
      let failed = 0;
      const limit = 200;
      const MAX_COLLECT = 10000;
      try {
        // 先分页收集全部目标再逐个解除：边解除边分页会让列表收缩、offset 跳过用户
        const targets: any[] = [];
        const seen = new Set<string>();
        let offset = 0;
        while (targets.length < MAX_COLLECT) {
          const result: any = await client.invoke(
            new Api.channels.GetParticipants({
              channel: msg.peerId as any,
              filter: new Api.ChannelParticipantsKicked({ q: "" }),
              offset,
              limit,
              hash: 0 as any,
            })
          );
          const participants = result.participants || [];
          if (!participants.length) break;
          const users = new Map<string, any>((result.users || []).map((u: any) => [String(u.id), u]));
          for (const p of participants) {
            if (Number(p.kickedBy ?? 0) !== myId) continue;
            const userId = p.peer?.userId ?? p.userId;
            if (userId == null || seen.has(String(userId))) continue;
            seen.add(String(userId));
            const user = users.get(String(userId));
            targets.push(user
              ? new Api.InputPeerUser({ userId: user.id, accessHash: user.accessHash })
              : userId);
          }
          offset += participants.length;
          if (participants.length < limit) break;
        }
        const failedIds: string[] = [];
        for (const participant of targets) {
          // FloodWait 退避重试：被限流不应记失败跳过（最多重试 3 次）
          let done = false;
          for (let attempt = 0; attempt < 4 && !done; attempt++) {
            try {
              await client.invoke(
                new Api.channels.EditBanned({
                  channel: msg.peerId as any,
                  participant: participant as any,
                  bannedRights: new Api.ChatBannedRights({ untilDate: 0 }),
                })
              );
              count++;
              done = true;
            } catch (e: any) {
              const waitSec = Number(e?.seconds ?? /FLOOD_WAIT_(\d+)/.exec(String(e?.message || e))?.[1] ?? 0);
              if (waitSec > 0 && attempt < 3) {
                await new Promise((r) => setTimeout(r, (waitSec + 1) * 1000));
                continue;
              }
              failed++;
              failedIds.push(String(participant?.userId ?? participant));
              console.error("[sunremove]", e);
              done = true;
            }
          }
        }
        const failNote = failed ? `，失败 ${failed} 个（${failedIds.slice(0, 10).join(", ")}${failedIds.length > 10 ? "…" : ""}）` : "";
        await msg.edit({ text: `搞定，解除了 ${count} 个${failNote}` });
        await new Promise((r) => setTimeout(r, 2000));
        await msg.delete({ revoke: true });
      } catch (e: any) {
        await msg.edit({ text: `sunremove 失败: ${e?.message || e}` });
      }
    },
  };
}
export default new SunRemovePlugin();
