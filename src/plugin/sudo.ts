import { Plugin } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { Api } from "teleproto";
import { SudoDB } from "@utils/sudoDB";
import { safeGetReplyMessage } from "@utils/safeGetMessages";
import { sleep } from "teleproto/Helpers";
import {
  dealCommandPluginWithMessage,
  getCommandFromMessage,
  getPluginEntry,
} from "@utils/pluginManager";
import { AliasDB } from "@utils/aliasDB";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

// 缓存下用户设置的 sudo 前缀，减少频繁 IO
const envPrefixes =
  process.env.MUSEGRAM_SUDO_PREFIX?.split(/\s+/g).filter((p) => p.length > 0) || [];

// 简单缓存 sudo 用户 ID，减少频繁 IO
let sudoCache = { ids: [] as number[], cids: [] as number[], ts: 0 };
const SUDO_CACHE_TTL = 10_000; // 10s

function withSudoDB<T>(fn: (db: SudoDB) => T): T {
  const db = new SudoDB();
  try {
    return fn(db);
  } finally {
    db.close();
  }
}
function refreshSudoCache() {
  sudoCache.ids = withSudoDB((db) => db.ls().map((u) => u.uid));
  sudoCache.cids = withSudoDB((db) => db.lsChats().map((u) => u.id));
  sudoCache.ts = Date.now();
}
function getSudoIds() {
  if (Date.now() - sudoCache.ts > SUDO_CACHE_TTL) refreshSudoCache();
  return sudoCache.ids;
}
function getSudoCids() {
  if (Date.now() - sudoCache.ts > SUDO_CACHE_TTL) refreshSudoCache();
  return sudoCache.cids;
}

const BLOCKED_SUDO_COMMANDS = new Set([
  "exec",
  "tpm",
  "bf",
  "update",
  "ssh",
  "sudo",
  "kitt",
]);

function isBlockedSudoCommand(cmd: string): boolean {
  const candidates = new Set<string>();
  candidates.add(cmd.split(/\s+/)[0].toLowerCase());
  const entry = getPluginEntry(cmd);
  if (entry?.original)
    candidates.add(entry.original.split(/\s+/)[0].toLowerCase());
  if (entry?.aliasFinal)
    candidates.add(entry.aliasFinal.split(/\s+/)[0].toLowerCase());
  try {
    const aliasDB = new AliasDB();
    try {
      let current = cmd;
      for (let i = 0; i < 5; i++) {
        const final = aliasDB.get(current);
        if (!final) break;
        candidates.add(final.split(/\s+/)[0].toLowerCase());
        if (final === current) break;
        current = final;
      }
    } finally {
      aliasDB.close();
    }
  } catch {}
  return [...candidates].some((c) => BLOCKED_SUDO_COMMANDS.has(c));
}

function extractId(from: any): number | null {
  const raw = from?.chatId || from?.channelId || from?.userId;
  if (!raw) return null;
  const n = Number(raw);
  return Number.isFinite(n) ? n : null;
}

function buildDisplay(
  id: number,
  entity: any,
  isUser: boolean,
  mention?: boolean,
) {
  const parts: string[] = [];
  if (entity?.title) parts.push(entity.title);
  if (entity?.firstName) parts.push(entity.firstName);
  if (entity?.lastName) parts.push(entity.lastName);
  if (entity?.username)
    parts.push(
      mention ? `@${entity.username}` : `<code>@${entity.username}</code>`,
    );
  parts.push(
    isUser
      ? `<a href="tg://user?id=${id}">${id}</a>`
      : `<a href="https://t.me/c/${id}">${id}</a>`,
  );
  return parts.join(" ").trim();
}

async function handleAddDel(
  msg: Api.Message,
  target: string,
  action: "add" | "del",
) {
  let entity: any;
  let uid: any;
  let display: any;
  if (target) {
    try {
      entity = await msg.client?.getEntity(target);
      uid = entity?.id;
      if (!uid) {
        await msg.edit({ text: "无法获取用户 ID" });
        return;
      }
      uid = Number(uid);
      display = buildDisplay(uid, entity, entity instanceof Api.User);
    } catch {
      await msg.edit({ text: "无法获取用户信息" });
      return;
    }
  } else {
    if (!msg.isReply) {
      await msg.edit({ text: "请回复目标用户的消息或带上 uid/@username" });
      return;
    }
    const reply = await safeGetReplyMessage(msg);
    if (!reply) {
      await msg.edit({ text: "无法获取回复消息" });
      return;
    }
    uid = extractId(reply.fromId as any);
    if (!uid) {
      await msg.edit({ text: "无法获取用户 ID" });
      return;
    }
    try {
      entity = await msg.client?.getEntity(uid);
    } catch {
      /* ignore */
    }
    display = buildDisplay(uid, entity, !!(reply.fromId as any)?.userId);
  }

  let warn = "";
  withSudoDB((db) => {
    if (action === "add") db.add(uid, display);
    else db.del(uid);
    if (action === "add" && db.lsChats().length === 0)
      warn = `\n⚠️ 未设置对话白名单，sudo 默认拒绝所有对话。请先在目标对话执行 <code>${mainPrefix}sudo chat add</code> 设置对话白名单。`;
  });
  sudoCache.ts = 0;

  await msg.edit({
    text: `已${action === "add" ? "添加" : "删除"}: ${display}${warn}`,
    parseMode: "html",
  });
  if (!warn) {
    await sleep(2000);
    await msg.delete({ revoke: false });
  }
}

async function handleList(msg: Api.Message) {
  const users = withSudoDB((db) => db.ls());
  const chats = withSudoDB((db) => db.lsChats());
  const warn =
    chats.length === 0
      ? `\n⚠️ 未设置对话白名单，sudo 默认拒绝所有对话。请先在目标对话执行 <code>${mainPrefix}sudo chat add</code> 设置对话白名单。`
      : "";
  if (users.length === 0) {
    await msg.edit({ text: `当前没有任何用户${warn}`, parseMode: "html" });
    return;
  }
  await msg.edit({
    text: `当前用户列表：\n${users.map((u) => "- " + u.username).join("\n")}${warn}`,
    parseMode: "html",
  });
}
async function handleChatAddDel(
  msg: Api.Message,
  target: any,
  action: "add" | "del",
) {
  let entity: any;
  let cid: any;
  let display: any;
  if (target) {
    try {
      entity = await msg.client?.getEntity(target);
      cid = entity?.id;
      if (!cid) {
        await msg.edit({ text: "无法获取对话 ID" });
        return;
      }
      cid = Number(cid);
      display = buildDisplay(cid, entity, entity instanceof Api.User);
    } catch {
      await msg.edit({ text: "无法获取对话信息" });
      return;
    }
  } else {
    cid = extractId(msg.peerId as any);
    if (!cid) {
      await msg.edit({ text: "无法获取对话 ID" });
      return;
    }
    try {
      entity = await msg.client?.getEntity(cid);
    } catch {
      /* ignore */
    }
    display = buildDisplay(cid, entity, !!(msg.peerId as any)?.userId);
  }

  withSudoDB((db) => {
    if (action === "add") db.addChat(cid, display);
    else db.delChat(cid);
  });
  sudoCache.ts = 0; // 失效缓存

  await msg.edit({
    text: `已${action === "add" ? "添加" : "删除"}: ${display}`,
    parseMode: "html",
  });
  await sleep(2000);
  await msg.delete({ revoke: false });
}
async function handleChatList(msg: Api.Message) {
  const chats = withSudoDB((db) => db.lsChats());
  if (chats.length === 0) {
    await msg.edit({
      text: `⚠️ 未设置对话白名单，sudo 默认拒绝所有对话。请先在目标对话执行 <code>${mainPrefix}sudo chat add</code> 设置对话白名单。`,
      parseMode: "html",
    });
    return;
  }
  await msg.edit({
    text: `对话白名单列表：\n${chats.map((c) => "- " + c.name).join("\n")}`,
    parseMode: "html",
  });
}
class sudoPlugin extends Plugin {
  cleanup(): void {
    // 真实资源清理：清空模块级 sudo 运行时缓存。
    sudoCache.ids = [];
    sudoCache.cids = [];
    sudoCache.ts = 0;
  }

  description: () => string = () => {
    let text = `赋予其他用户使用全部 bot 命令的权限（只想让对方发指定消息用 sure）\n<code>${mainPrefix}sudo add (回复目标用户的消息或带上 uid/@username)</code> - 添加用户\n<code>${mainPrefix}sudo del (回复目标用户的消息或带上 uid/@username)</code> - 删除用户\n<code>${mainPrefix}sudo ls</code> - 列出所有用户\n\n⚠️ 未设置对话白名单时默认拒绝所有对话，须先设置对话白名单；sudo 委托禁止 exec/tpm/bf/update/ssh/sudo/kitt（含别名），主人本人命令不受影响\n<code>${mainPrefix}sudo chat add (在当前对话中使用 或带上 id/@name)</code> - 添加对话到白名单\n<code>${mainPrefix}sudo chat del (在当前对话中使用 或带上 id/@name)</code> - 从白名单删除对话\n<code>${mainPrefix}sudo chat ls</code> - 列出对话白名单`;
    if (envPrefixes.length > 0) {
      text += `\n\n‼️当前 sudo 前缀：${envPrefixes
        .map((p) => `<code>${p}</code>`)
        .join(" ")}`;
    }
    return text;
  };
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    sudo: async (msg) => {
      const parts = msg.message.trim().split(/\s+/);
      let command = parts[1];
      if (command === "chat") {
        let subCommand = parts[2];
        if (subCommand === "add" || subCommand === "del") {
          await handleChatAddDel(msg, parts[3], subCommand);
          return;
        }
        if (subCommand === "ls") {
          await handleChatList(msg);
          return;
        }
      }
      let target = parts[2];
      if (command === "add" || command === "del") {
        await handleAddDel(msg, target, command);
        return;
      }
      if (command === "ls") {
        await handleList(msg);
        return;
      }
      await msg.edit({
        text: `❌ 未知命令\n用法: <code>${mainPrefix}sudo add|del|ls</code>、<code>${mainPrefix}sudo chat add|del|ls</code>`,
        parseMode: "html",
      });
    },
  };

  listenMessageHandler?: ((msg: Api.Message) => Promise<void>) | undefined =
    async (msg) => {
      if (msg.fwdFrom) return;
      const uid = extractId(msg.fromId as any);
      const cid = extractId(msg.peerId as any);
      if (!uid || !cid) return;
      if (!getSudoIds().includes(uid)) return;
      const cids = getSudoCids();
      if (cids.length === 0 || !cids.includes(cid)) return;
      const cmd = getCommandFromMessage(msg, envPrefixes);
      if (!cmd) return;
      if (isBlockedSudoCommand(cmd)) {
        console.warn(`[sudo] blocked delegated command .${cmd} from uid=${uid}`);
        return;
      }
      // await dealCommandPluginWithMessage({ cmd, msg });
      const sudoMsg = await msg.client?.sendMessage(msg.peerId, {
        message: msg.message,
        replyTo:
          (msg.replyTo?.forumTopic ? msg.replyTo?.replyToTopId : undefined) ||
          msg.replyToMsgId,
        formattingEntities: msg.entities,
      });
      if (sudoMsg)
        await dealCommandPluginWithMessage({
          cmd,
          msg: sudoMsg,
          trigger: msg,
          isEdited: false,
        });
    };
}
const plugin = new sudoPlugin();

export default plugin;
