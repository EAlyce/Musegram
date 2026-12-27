/**
 * 第三方 bot 中继共享工具（music_bot / parsehub 共用）。
 * 同一 bot 串行锁、首次解除拉黑+永久静音、baseline 最新消息 id。
 */
import { Api } from "teleproto";
import { safeGetMessages } from "@utils/safeGetMessages";

const botQueues = new Map<string, Promise<void>>();
const botPrepared = new Set<string>();

/** 同一 bot 串行执行，避免并发时回复/媒体串话。 */
export function withBotLock<T>(bot: string, fn: () => Promise<T>): Promise<T> {
  const prev = botQueues.get(bot) || Promise.resolve();
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  botQueues.set(bot, prev.then(() => gate));
  return prev.then(fn).finally(() => release());
}

/** 首次使用解除拉黑并永久静音该 bot（每进程一次）。 */
export async function prepareBot(client: any, bot: string): Promise<void> {
  if (botPrepared.has(bot)) return;
  botPrepared.add(bot);
  try {
    await client.invoke(new Api.contacts.Unblock({ id: bot }));
  } catch {}
  try {
    const inputPeer = await client.getInputEntity(bot);
    await client.invoke(
      new Api.account.UpdateNotifySettings({
        peer: new Api.InputNotifyPeer({ peer: inputPeer }) as any,
        settings: new Api.InputPeerNotifySettings({
          silent: true,
          muteUntil: 2147483647,
        }),
      }),
    );
  } catch {}
}

/** 发送前 bot 对话的最新消息 id，只认之后的新回复，防串到旧结果。 */
export async function botBaselineId(client: any, bot: string): Promise<number> {
  try {
    const before = await safeGetMessages(client, bot, { limit: 1 });
    return Math.max(0, ...before.map((m: any) => Number(m.id) || 0));
  } catch {
    return 0;
  }
}

export function clearBotRelayState(): void {
  botQueues.clear();
  botPrepared.clear();
}
