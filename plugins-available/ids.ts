// @musegram-plugin-version: 1.0.2
import { Plugin } from "@utils/pluginBase";
import { getGlobalClient } from "@utils/runtimeManager";
import { getPrefixes } from "@utils/pluginManager";
import { Api } from "teleproto";
import { safeGetReplyMessage } from "@utils/safeGetMessages";
import { safeGetMe } from "@utils/authGuards";
import { htmlEscape } from "@utils/htmlEscape";
import { withFloodRetry } from "@utils/tgApi";

const codeTag = (text: string | number): string => `<code>${htmlEscape(String(text))}</code>`;

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

const help_text = `🆔 <b>用户信息查询插件</b>

<b>使用方式：</b>
• <code>${mainPrefix}ids</code> - 显示自己的信息
• <code>${mainPrefix}ids @用户名</code> - 查询指定用户信息
• <code>${mainPrefix}ids 用户ID</code> - 通过ID查询用户信息
• 回复消息后使用 <code>${mainPrefix}ids</code> - 查询被回复用户信息

<b>显示信息包括：</b>
• 用户名和显示名称
• 用户ID、注册时间、DC
• <b>入群时间</b>（仅群组有效）
• 共同群组数量
• 用户简介
• 三种跳转链接

<b>支持格式：</b>
• @用户名、用户名、t.me 链接、用户ID、频道ID、回复消息`;

type CacheEntry = { at: number; value: any };
const CACHE_TTL_MS = 60_000;
const CACHE_MAX = 100;

class IdsPlugin extends Plugin {
  description: string = `用户信息查询插件\n\n${help_text}`;

  private readonly ID_DATA_POINTS: [number, number][] = [
    [0, 1376438400], [50000000, 1400000000], [150000000, 1451606400],
    [350000000, 1483228800], [500000000, 1514764800], [900000000, 1559347200],
    [1100000000, 1585699200], [1450000000, 1609459200], [2150000000, 1640995200],
    [5100000000, 1654041600], [5600000000, 1672531200], [6800000000, 1704067200],
    [7800000000, 1735689600], [8500000000, 1767225600]
  ];

  // 短时缓存：同一目标 60 秒内重复查询不再打接口，上限 100 条防无界增长
  private cache = new Map<string, CacheEntry>();
  private cacheGet(key: string): any {
    const e = this.cache.get(key);
    if (!e) return undefined;
    if (Date.now() - e.at > CACHE_TTL_MS) { this.cache.delete(key); return undefined; }
    return e.value;
  }
  private cacheSet(key: string, value: any) {
    if (this.cache.size >= CACHE_MAX) {
      const oldest = this.cache.keys().next().value;
      if (oldest !== undefined) this.cache.delete(oldest);
    }
    this.cache.set(key, { at: Date.now(), value });
  }

  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    ids: async (msg: Api.Message) => {
      const client = await getGlobalClient();
      if (!client) {
        await msg.edit({ text: "❌ 客户端未初始化", parseMode: "html" });
        return;
      }
      const parts = (msg.text?.trim().split(/\r?\n/)[0] || "").split(/\s+/);
      const target = parts[1] || "";
      if (target === "help" || target === "h") {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }

      // 查询快时不发「正在查询」占位，省一次编辑往返；超过 700ms 才提示
      let hintTimer: ReturnType<typeof setTimeout> | null = setTimeout(() => {
        msg.edit({ text: "🔍 <b>正在查询用户信息...</b>", parseMode: "html" }).catch(() => {});
      }, 700);

      try {
        let entity: any = null;
        let targetId: number | null = null;

        if (target) {
          const r = await this.parseTarget(client, target);
          entity = r.entity; targetId = r.id;
        } else {
          const reply = await safeGetReplyMessage(msg).catch(() => null);
          if (reply) {
            const sid = (reply as any).senderId ?? (reply as any).fwdFrom?.fromId?.userId ?? (reply as any).fwdFrom?.fromId?.channelId;
            if (sid) {
              targetId = Number(sid);
              entity = (reply as any).sender || null;
            } else {
              throw new Error("无法识别被回复消息的发送者（匿名管理员或隐藏来源）");
            }
          }
        }

        if (!entity && !targetId) {
          const me = await safeGetMe(client);
          if (!me) return;
          entity = me; targetId = Number(me.id);
        }
        if (!targetId) throw new Error("无法获取用户信息");

        const result = await this.queryAndFormat(client, entity, targetId, msg);
        if (hintTimer) { clearTimeout(hintTimer); hintTimer = null; }
        await this.sendLongMessage(msg, result);
      } catch (error: any) {
        if (hintTimer) { clearTimeout(hintTimer); hintTimer = null; }
        await msg.edit({ text: `❌ <b>查询失败:</b> ${htmlEscape(this.friendlyError(error))}`, parseMode: "html" }).catch(() => {});
      }
    }
  };

  private friendlyError(error: any): string {
    const m = String(error?.message || error || "未知错误");
    if (/USERNAME_NOT_OCCUPIED|USERNAME_INVALID/.test(m)) return "该用户名不存在";
    if (/PEER_ID_INVALID|USER_ID_INVALID|CHANNEL_INVALID/.test(m)) return "该 ID 无效或不在可查询范围";
    if (/FLOOD_WAIT_(\d+)/.test(m)) return `请求过于频繁，请 ${m.match(/FLOOD_WAIT_(\d+)/)![1]} 秒后重试`;
    if (/CHANNEL_PRIVATE/.test(m)) return "该频道/群组为私有，无法查询";
    return m;
  }

  private getPreciseRegDate(userId: number): string {
    if (userId < 0) return "频道/群组";
    const pts = this.ID_DATA_POINTS;
    let lower = pts[0], upper = pts[pts.length - 1];
    if (userId <= pts[0][0]) { lower = pts[0]; upper = pts[1]; }
    else if (userId >= pts[pts.length - 1][0]) { lower = pts[pts.length - 2]; upper = pts[pts.length - 1]; }
    else {
      for (let i = 0; i < pts.length - 1; i++) {
        if (userId >= pts[i][0] && userId <= pts[i + 1][0]) { lower = pts[i]; upper = pts[i + 1]; break; }
      }
    }
    const ts = lower[1] + (userId - lower[0]) * (upper[1] - lower[1]) / (upper[0] - lower[0]);
    const d = new Date(ts * 1000);
    return `${d.getFullYear()}年${d.getMonth() + 1}月`;
  }

  private getUsernames(e: any): string[] {
    const names = new Set<string>();
    if (typeof e?.username === "string" && e.username) names.add(e.username);
    for (const entry of e?.usernames || []) {
      if (typeof entry?.username === "string" && entry.username && entry.active !== false) names.add(entry.username);
    }
    return [...names];
  }

  private entityKind(e: any, id: number): "user" | "channel" | "chat" {
    const cn = e?.className || "";
    if (cn === "Channel") return "channel";
    if (cn === "Chat" || cn === "ChatForbidden") return "chat";
    if (cn === "User" || cn === "UserEmpty") return "user";
    return id < 0 ? "channel" : "user";
  }

  private async parseTarget(client: any, target: string): Promise<{ entity: any; id: number }> {
    const tgId = target.match(/^tg:\/\/user\?id=(\d+)$/i);
    const raw = tgId ? tgId[1] : target.replace(/^https?:\/\/t\.me\//i, "").replace(/^@/, "").split(/[/?#]/)[0];
    if (/^-?\d+$/.test(raw)) {
      const id = Number(raw);
      const cached = this.cacheGet(`entity:${id}`);
      if (cached) return { entity: cached, id };
      try {
        const e = await withFloodRetry(() => client.getEntity(id), { maxWaitSec: 30 });
        this.cacheSet(`entity:${id}`, e);
        return { entity: e, id: Number(e.id) * (id < 0 ? -1 : 1) === id ? id : Number(e.id) };
      } catch { return { entity: null, id }; }
    }
    if (!/^[A-Za-z][A-Za-z0-9_]{3,}$/.test(raw)) throw new Error("无效格式");
    const cached = this.cacheGet(`name:${raw.toLowerCase()}`);
    if (cached) return cached;
    const resolved = await withFloodRetry(
      () => client.invoke(new Api.contacts.ResolveUsername({ username: raw })), { maxWaitSec: 30 });
    const e = resolved.users?.find((u: any) => u.className !== "UserEmpty") || resolved.chats?.[0];
    if (!e) throw new Error("未找到该用户名对应的用户");
    const out = { entity: e, id: Number(e.id) * (e.className === "Channel" || e.className === "Chat" ? -1 : 1) };
    this.cacheSet(`name:${raw.toLowerCase()}`, out);
    return out;
  }

  private async queryAndFormat(client: any, entity: any, id: number, msg: Api.Message): Promise<string> {
    if (!entity) {
      try { entity = await withFloodRetry(() => client.getEntity(id), { maxWaitSec: 30 }); } catch {}
    }
    const kind = this.entityKind(entity, id);
    if (kind === "user") return this.formatUser(await this.getUserInfo(client, entity, Math.abs(id), msg));
    return this.formatChat(await this.getChatInfo(client, entity, id, kind));
  }

  private async getUserInfo(client: any, user: any, userId: number, msg: Api.Message): Promise<any> {
    const cached = this.cacheGet(`full:${userId}`);
    const inGroup = !!(msg.isGroup || msg.isChannel);
    // GetFullUser 与入群时间并行请求，不再串行等待
    const [full, participant] = await Promise.all([
      cached !== undefined ? Promise.resolve(cached)
        : withFloodRetry(() => client.invoke(new Api.users.GetFullUser({ id: userId })), { maxWaitSec: 30 })
            .then((r: any) => { this.cacheSet(`full:${userId}`, r); return r; })
            .catch(() => null),
      inGroup
        ? withFloodRetry(() => client.invoke(new Api.channels.GetParticipant({ channel: msg.peerId, participant: userId })), { maxWaitSec: 30 }).catch(() => null)
        : Promise.resolve(null),
    ]);

    const fullUser = full?.users?.find((c: any) => Number(c.id) === userId) || full?.users?.[0] || user;
    const usernames = this.getUsernames(fullUser);
    let joinedDate: string | null = null;
    const pDate = (participant?.participant as any)?.date;
    if (pDate) {
      const jd = new Date(pDate * 1000);
      const p = (n: number) => n.toString().padStart(2, "0");
      joinedDate = `${jd.getFullYear()}-${p(jd.getMonth() + 1)}-${p(jd.getDate())} ${p(jd.getHours())}:${p(jd.getMinutes())}`;
    }
    const photo = fullUser?.photo;
    const dc = !photo || photo.className === "UserProfilePhotoEmpty" ? "无头像"
      : photo.dcId ? `DC${photo.dcId}` : "未知";

    return {
      id: userId, usernames, username: usernames[0] || null,
      firstName: fullUser?.firstName || null, lastName: fullUser?.lastName || null,
      isBot: !!fullUser?.bot, isVerified: !!fullUser?.verified, isPremium: !!fullUser?.premium,
      isScam: !!fullUser?.scam, isFake: !!fullUser?.fake, isDeleted: !!fullUser?.deleted,
      isRestricted: !!fullUser?.restricted, isContact: !!fullUser?.contact,
      isMutual: !!fullUser?.mutualContact, phone: fullUser?.phone || null,
      status: this.statusText(fullUser?.status), dc,
      bio: full?.fullUser?.about ?? null,
      commonChats: full?.fullUser ? (full.fullUser.commonChatsCount ?? 0) : null,
      blocked: full?.fullUser?.blocked ?? null,
      regDate: this.getPreciseRegDate(userId), joinedDate,
    };
  }

  private statusText(status: any): string | null {
    if (!status) return null;
    switch (status.className) {
      case "UserStatusOnline": return "在线";
      case "UserStatusOffline": {
        const d = new Date(status.wasOnline * 1000);
        const p = (n: number) => n.toString().padStart(2, "0");
        return `离线（最后在线 ${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}）`;
      }
      case "UserStatusRecently": return "最近在线";
      case "UserStatusLastWeek": return "一周内在线";
      case "UserStatusLastMonth": return "一月内在线";
      case "UserStatusEmpty": return "隐藏在线状态";
      default: return null;
    }
  }

  private formatUser(info: any): string {
    const displayName = info.firstName
      ? `${info.firstName}${info.lastName ? " " + info.lastName : ""}`
      : info.username ? `@${info.username}` : `用户 ${info.id}`;
    const usernameInfo = info.usernames.length ? info.usernames.map((u: string) => `@${u}`).join("、") : "无用户名";
    const tags: string[] = [];
    if (info.isBot) tags.push("🤖 机器人");
    if (info.isVerified) tags.push("✅ 已验证");
    if (info.isPremium) tags.push("⭐ Premium");
    if (info.isScam) tags.push("⚠️ 诈骗");
    if (info.isFake) tags.push("❌ 虚假");
    if (info.isDeleted) tags.push("🗑 已注销");
    if (info.isRestricted) tags.push("🚫 受限");
    let bio = info.bio || "无简介";
    if (bio.length > 200) bio = bio.substring(0, 200) + "...";
    const link1 = `tg://user?id=${info.id}`;
    const link2 = info.username ? `https://t.me/${info.username}` : `https://t.me/@id${info.id}`;
    const link3 = `tg://openmessage?user_id=${info.id}`;

    let r = `👤 <b>${htmlEscape(displayName)}</b>\n\n<b>基本信息：</b>\n`;
    r += `• 类型：${codeTag(info.isBot ? "机器人" : "用户")}\n`;
    r += `• 用户名：${codeTag(usernameInfo)}\n`;
    r += `• 用户ID：${codeTag(info.id)}\n`;
    r += `• 注册时间：${codeTag(`${info.regDate} (±2月)`)}\n`;
    if (info.joinedDate) r += `• 入群时间：${codeTag(info.joinedDate)}\n`;
    r += `• DC：${codeTag(info.dc)}\n`;
    r += `• 共同群：${codeTag(info.commonChats === null ? "未知" : `${info.commonChats} 个`)}\n`;
    if (info.status) r += `• 在线状态：${codeTag(info.status)}\n`;
    if (info.isContact || info.isMutual) r += `• 关系：${codeTag(info.isMutual ? "互相关注的联系人" : "联系人")}\n`;
    if (info.blocked) r += `• 关系：${codeTag("已被我拉黑")}\n`;
    if (info.phone) r += `• 电话：${codeTag("+" + info.phone)}\n`;
    if (tags.length) r += `• 状态：${tags.join(" ")}\n`;
    r += `\n<b>简介：</b>\n${codeTag(bio)}\n`;
    r += `\n<b>跳转链接：</b>\n• <a href="${htmlEscape(link1)}">用户资料</a>\n• <a href="${htmlEscape(link2)}">聊天链接</a>\n• <a href="${htmlEscape(link3)}">打开消息</a>\n`;
    r += `\n<b>链接文本：</b>\n• ${codeTag(link1)}\n• ${codeTag(link2)}\n• ${codeTag(link3)}`;
    return r;
  }

  private async getChatInfo(client: any, entity: any, id: number, kind: string): Promise<any> {
    let full: any = null;
    if (kind === "channel" && entity) {
      const cached = this.cacheGet(`fullchat:${id}`);
      full = cached !== undefined ? cached
        : await withFloodRetry(() => client.invoke(new Api.channels.GetFullChannel({ channel: entity })), { maxWaitSec: 30 })
            .then((r: any) => { this.cacheSet(`fullchat:${id}`, r); return r; })
            .catch(() => null);
      const fresh = full?.chats?.find((c: any) => Number(c.id) === Math.abs(id)) || full?.chats?.[0];
      if (fresh) entity = fresh;
    }
    const usernames = this.getUsernames(entity);
    const photo = entity?.photo;
    return {
      id, kind, entity, usernames, username: usernames[0] || null,
      title: entity?.title || `频道/群组 ${id}`,
      isBroadcast: !!entity?.broadcast, isMegagroup: !!entity?.megagroup,
      isVerified: !!entity?.verified, isScam: !!entity?.scam, isFake: !!entity?.fake,
      members: full?.fullChat?.participantsCount ?? entity?.participantsCount ?? null,
      bio: full?.fullChat?.about ?? null,
      dc: !photo || photo.className === "ChatPhotoEmpty" ? "无头像" : photo.dcId ? `DC${photo.dcId}` : "未知",
      created: entity?.date ? new Date(entity.date * 1000) : null,
    };
  }

  private formatChat(info: any): string {
    const type = info.kind === "chat" ? "普通群组" : info.isBroadcast ? "频道" : info.isMegagroup ? "超级群组" : "频道/群组";
    const usernameInfo = info.usernames.length ? info.usernames.map((u: string) => `@${u}`).join("、") : "无用户名（私有）";
    const tags: string[] = [];
    if (info.isVerified) tags.push("✅ 已验证");
    if (info.isScam) tags.push("⚠️ 诈骗");
    if (info.isFake) tags.push("❌ 虚假");
    let bio = info.bio || "无简介";
    if (bio.length > 200) bio = bio.substring(0, 200) + "...";
    const link = info.username ? `https://t.me/${info.username}` : null;
    let r = `📢 <b>${htmlEscape(info.title)}</b>\n\n<b>基本信息：</b>\n`;
    r += `• 类型：${codeTag(type)}\n`;
    r += `• 用户名：${codeTag(usernameInfo)}\n`;
    r += `• ID：${codeTag(info.id)}\n`;
    if (info.created) {
      const d = info.created, p = (n: number) => n.toString().padStart(2, "0");
      r += `• 创建时间：${codeTag(`${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`)}\n`;
    }
    r += `• DC：${codeTag(info.dc)}\n`;
    r += `• 成员数：${codeTag(info.members === null ? "未知" : `${info.members} 人`)}\n`;
    if (tags.length) r += `• 状态：${tags.join(" ")}\n`;
    r += `\n<b>简介：</b>\n${codeTag(bio)}`;
    if (link) r += `\n\n<b>跳转链接：</b>\n• <a href="${htmlEscape(link)}">打开${type}</a>\n\n<b>链接文本：</b>\n• ${codeTag(link)}`;
    return r;
  }

  private async sendLongMessage(msg: Api.Message, text: string) {
    if (text.length <= 4096) { await msg.edit({ text, parseMode: "html" }); return; }
    // 按行分片，避免切断 HTML 标签
    const parts: string[] = [];
    let cur = "";
    for (const line of text.split("\n")) {
      if (cur.length + line.length + 1 > 4000 && cur) { parts.push(cur); cur = ""; }
      cur += (cur ? "\n" : "") + line;
    }
    if (cur) parts.push(cur);
    for (let i = 0; i < parts.length; i++) {
      const body = `${parts[i]}\n\n📄 (${i + 1}/${parts.length})`;
      if (i === 0) await msg.edit({ text: body, parseMode: "html" });
      else await msg.reply({ message: body, parseMode: "html" });
    }
  }
}

export default new IdsPlugin();
