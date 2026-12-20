import { Api, TelegramClient } from "teleproto";

/**
 * Shared Telegram API helpers for plugins.
 * Plugins import teleproto directly, so no Api.* method is unreachable;
 * this module exists so common patterns (flood retry, peer resolve,
 * spam report, block, common-chats) are written once instead of per plugin.
 */

export function floodWaitSeconds(error: unknown): number | null {
  const msg = String((error as any)?.message ?? error ?? "");
  const m = msg.match(/FLOOD_WAIT_(\d+)|A wait of (\d+) seconds is required/i);
  if (!m) return null;
  return Number(m[1] ?? m[2]);
}

export async function withFloodRetry<T>(
  fn: () => Promise<T>,
  opts: { attempts?: number; maxWaitSec?: number } = {}
): Promise<T> {
  const attempts = opts.attempts ?? 3;
  const maxWait = opts.maxWaitSec ?? 60;
  let last: unknown;
  for (let i = 0; i < attempts; i++) {
    try { return await fn(); } catch (e) {
      last = e;
      const wait = floodWaitSeconds(e);
      if (wait === null || wait > maxWait || i === attempts - 1) throw e;
      await new Promise(r => setTimeout(r, (wait + 1) * 1000));
    }
  }
  throw last;
}

/** Resolve @username / numeric id / t.me link to a user id, or null. */
export async function resolveUserId(client: TelegramClient, arg: string): Promise<number | null> {
  const raw = arg.trim().replace(/^https?:\/\/t\.me\//i, "").replace(/^@/, "");
  if (/^\d+$/.test(raw)) { const n = Number(raw); return n > 0 ? n : null; }
  if (!raw) return null;
  try {
    const res = await client.invoke(new Api.contacts.ResolveUsername({ username: raw })) as any;
    const user = res?.users?.[0];
    return user && !(user instanceof Api.UserEmpty) ? Number(user.id) : null;
  } catch { return null; }
}

export async function getCommonChatsCount(client: TelegramClient, userId: number): Promise<number | null> {
  try {
    const res = await client.invoke(new Api.users.GetFullUser({ id: userId as any })) as any;
    return res?.fullUser?.commonChatsCount ?? 0;
  } catch { return null; }
}

/** Report spam: account.ReportPeer first, messages.ReportSpam fallback. */
export async function reportSpam(
  client: TelegramClient,
  peer: any,
  message = "骚扰广告"
): Promise<boolean> {
  try {
    await withFloodRetry(() => client.invoke(new Api.account.ReportPeer({
      peer, reason: new Api.InputReportReasonSpam(), message,
    })));
    return true;
  } catch {
    try {
      await withFloodRetry(() => client.invoke(new Api.messages.ReportSpam({ peer })));
      return true;
    } catch { return false; }
  }
}

export async function blockUser(client: TelegramClient, peer: any): Promise<boolean> {
  try { await withFloodRetry(() => client.invoke(new Api.contacts.Block({ id: peer }))); return true; }
  catch { return false; }
}

export async function unblockUser(client: TelegramClient, peer: any): Promise<boolean> {
  try { await withFloodRetry(() => client.invoke(new Api.contacts.Unblock({ id: peer }))); return true; }
  catch { return false; }
}

/** Edit a command message into a result, optionally auto-delete after seconds. */
export async function editResult(
  msg: Api.Message,
  text: string,
  opts: { parseMode?: string; autoDeleteSec?: number } = {}
): Promise<void> {
  try {
    await msg.edit({ text, parseMode: (opts.parseMode ?? "html") as any });
  } catch { /* message may be gone; result display is best-effort */ }
  if (opts.autoDeleteSec && opts.autoDeleteSec > 0) {
    setTimeout(() => { msg.delete({ revoke: true }).catch(() => {}); }, opts.autoDeleteSec * 1000);
  }
}

/** Full user info (common chats, blocked, about) or null. */
export async function getFullUser(client: TelegramClient, userId: number): Promise<any | null> {
  try {
    const res = await client.invoke(new Api.users.GetFullUser({ id: userId as any })) as any;
    return res?.fullUser ?? null;
  } catch { return null; }
}

/** Channel/supergroup participant info, or null if not a participant / error. */
export async function getParticipant(client: TelegramClient, channel: any, user: any): Promise<any | null> {
  try {
    const res = await client.invoke(new Api.channels.GetParticipant({ channel, participant: user })) as any;
    return res?.participant ?? null;
  } catch { return null; }
}

/** Ban (untilDate=0 permanent) / mute via EditBanned; returns success. */
export async function editBanned(
  client: TelegramClient, channel: any, user: any,
  rights: { viewMessages?: boolean; sendMessages?: boolean; untilDate?: number }
): Promise<boolean> {
  try {
    await withFloodRetry(() => client.invoke(new Api.channels.EditBanned({
      channel,
      participant: user,
      bannedRights: new Api.ChatBannedRights({
        viewMessages: rights.viewMessages ?? false,
        sendMessages: rights.sendMessages ?? false,
        untilDate: rights.untilDate ?? 0,
      }),
    })));
    return true;
  } catch { return false; }
}

/** Archive/unarchive a chat (folder 1 = archive, 0 = main). */
export async function setArchived(client: TelegramClient, peer: any, archived: boolean): Promise<boolean> {
  try {
    await client.invoke(new Api.folders.EditPeerFolders({
      folderPeers: [new Api.InputFolderPeer({ peer, folderId: archived ? 1 : 0 })],
    }));
    return true;
  } catch { return false; }
}

/** Mute/unmute notifications for a peer (muteUntil: unix ts, 0 = unmute). */
export async function setMuted(client: TelegramClient, peer: any, muteUntil: number): Promise<boolean> {
  try {
    await client.invoke(new Api.account.UpdateNotifySettings({
      peer: new Api.InputNotifyPeer({ peer }) as any,
      settings: new Api.InputPeerNotifySettings({ muteUntil, showPreviews: muteUntil === 0, silent: muteUntil !== 0 }),
    }));
    return true;
  } catch { return false; }
}
