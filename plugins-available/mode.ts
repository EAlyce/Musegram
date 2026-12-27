// @musegram-plugin-version: 1.1.2
/**
 * @file messageMode.ts
 * @description 消息格式化插件（支持 per-chat 模式、全局模式、白名单、黑名单、频道身份）
 */

"use strict";

import _ from "lodash";
import { getPrefixes } from "@utils/pluginManager";
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { Api } from "teleproto";
import {
  resolvePluginAssetFile,
} from "@utils/pathHelpers";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";
import * as path from "path";

import { htmlEscape } from "@utils/htmlEscape";

/* ===================== prefix ===================== */

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

const pluginName = "mode";
const commandName = `${mainPrefix}${pluginName}`;

/* ===================== Help Menu ===================== */

const help_text = `
📌 <b>消息模式插件</b>

自己发出的纯文本消息会被自动编辑套上格式（命令与 <code>/</code> 开头的消息跳过；原有排版实体会丢失，只保留纯文本）。

🧭 查看当前会话模式、全局模式与黑白名单状态
<code>${commandName}</code>

🎨 设置当前会话模式（模式名不区分大小写）
<code>${commandName} del</code> 删除线
<code>${commandName} bold</code> 加粗
<code>${commandName} italic</code> 斜体
<code>${commandName} underline</code> 下划线
<code>${commandName} mask</code> 遮罩（剧透）
<code>${commandName} all</code> 全格式（下划线+加粗+斜体+删除线，不含遮罩）
<code>${commandName} off</code> 本会话不单独设置（回退到全局模式；全局也为 off 时不处理）

📍 白名单 / 黑名单（作用于当前会话，不接受会话 ID 参数；各上限 1000）
<code>${commandName} whitelist add</code> / <code>remove</code> / <code>list</code>
<code>${commandName} blacklist add</code> / <code>remove</code> / <code>list</code>
白名单非空时只处理白名单会话；黑名单会话一律不处理。全局模式、黑白名单与单个会话模式也可在面板点选调整。编辑失败（消息已删/无权限）时静默跳过。

🌐 全局模式（应用于未单独设置模式的会话，模式取值同上）
<code>${commandName} global</code> 查看
<code>${commandName} global del</code> / <code>bold</code> / <code>italic</code> / <code>underline</code> / <code>mask</code> / <code>all</code> / <code>off</code> 设置

未知参数时显示本帮助。`;

/* ===================== 模式枚举 ===================== */

enum Mode {
  OFF = "off",
  DEL = "del",
  BOLD = "bold",
  ITALIC = "italic",
  UNDERLINE = "underline",
  MASK = "mask",
  ALL = "all",
}

/* ===================== MarkdownV2 转义 ===================== */

const escHtml = (text: string): string =>
  text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");

const escMd = (text: string): string =>
  text.replace(/([_*[\]()~`>#+\-=|{}.!\\])/g, "\\$1");

/* ===================== 各种格式渲染器 ===================== */

const Renderers: Record<Mode, (t: string) => string> = {
  [Mode.OFF]: (t) => t,
  [Mode.DEL]: (t) => `<s>${t}</s>`,
  [Mode.BOLD]: (t) => `<b>${t}</b>`,
  [Mode.ITALIC]: (t) => `<i>${t}</i>`,
  [Mode.UNDERLINE]: (t) => `<u>${t}</u>`,
  [Mode.MASK]: (t) => `<span class="tg-spoiler">${t}</span>`,
  [Mode.ALL]: (t) => `<u><b><i><s>${t}</s></i></b></u>`,
};

/* ===================== chatId 解析 ===================== */
// msg.peerId 是 Peer 对象，直接 toString() 恒为 "[object Object]"，
// 旧版本因此把所有会话的配置串成一份。必须取 peer 内的真实 id。
const LEGACY_CHAT_ID = "[object Object]";
function resolveChatId(msg: Api.Message): string | null {
  const chatId = (msg as any).chatId;
  if (chatId !== undefined && chatId !== null && String(chatId) !== LEGACY_CHAT_ID) {
    return String(chatId);
  }
  const peer: any = msg.peerId;
  if (peer) {
    const id = peer.userId ?? peer.chatId ?? peer.channelId;
    if (id !== undefined && id !== null) return String(id);
  }
  const chat: any = (msg as any).chat;
  if (chat?.id !== undefined && chat?.id !== null) return String(chat.id);
  return null;
}

/* ===================== 插件主体 ===================== */

class MessageModePlugin extends Plugin {
  name = "mode";
  description: string = `📌 消息模式插件\n\n${help_text}`;
  private db: any;
  private pendingChatPick = "";
  private pendingChatMode: Mode = Mode.OFF;

  constructor() {
    super();
  }

  cleanup(): void {
    // 引用重置：清空实例级 db / cache / manager 引用，便于 reload 后重新初始化。
    this.db = null;
  }

  async setup(): Promise<void> {
    await this.initDB();
  }

  panelAdapter: PanelSettingsAdapter = {
    id: "mode",
    title: "mode 消息模式",
    description: "自己发送的消息自动套格式；全局模式、黑白名单与单个会话模式均可在面板调。白名单非空时只处理白名单会话。编辑失败（消息已删/无权限）时静默跳过。",
    category: "插件配置",
    icon: "📌",
    getSchema: (): PanelSettingField[] => [
      { key: "chat_mode_count", label: "已单独设置模式的会话", type: "status" },
      { key: "chat_modes", label: "各会话模式", type: "textarea", readonly: true, description: "会话 ID = 模式，只读展示" },
      { key: "chat_pick", label: "选择会话", type: "string", placeholder: "点选会话", pickSource: "chats", pickManualLabel: "手动输入会话ID…", description: "先选会话，再在下方选模式并点应用" },
      { key: "chat_mode", label: "该会话模式", type: "select", options: [
        { value: "off", label: "关闭（回退全局）" },
        { value: "del", label: "删除线" },
        { value: "bold", label: "加粗" },
        { value: "italic", label: "斜体" },
        { value: "underline", label: "下划线" },
        { value: "mask", label: "遮罩" },
        { value: "all", label: "全格式" },
      ] },
      { key: "apply_chat_mode", label: "应用会话模式", type: "action", actionLabel: "应用", description: "把所选模式写入所选会话，与会话内 mode 命令等价" },
      { key: "global_mode", label: "全局模式", type: "select", options: [
        { value: "off", label: "关闭" },
        { value: "del", label: "删除线" },
        { value: "bold", label: "加粗" },
        { value: "italic", label: "斜体" },
        { value: "underline", label: "下划线" },
        { value: "mask", label: "遮罩" },
        { value: "all", label: "全格式" },
      ] },
      { key: "whitelist", label: "白名单会话", type: "tag-list", tagPlaceholder: "手动添加会话ID", pickSource: "chats",
        description: "只填数字会话 ID；非空时仅这些会话启用" },
      { key: "blacklist", label: "黑名单会话", type: "tag-list", tagPlaceholder: "手动添加会话ID", pickSource: "chats",
        description: "只填数字会话 ID；这些会话禁用" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      if (!this.db) await this.initDB();
      const chats = Object.keys(this.db.data.chats || {})
        .filter((id) => id !== LEGACY_CHAT_ID);
      const ids = (list: string[]) =>
        (list || []).filter((id) => id !== LEGACY_CHAT_ID).join(" ");
      return {
        chat_mode_count: `${chats.length} 个`,
        chat_modes: chats.map((id) => `${id} = ${this.db.data.chats[id]}`).join("\n") || "无",
        chat_pick: this.pendingChatPick || "",
        chat_mode: this.pendingChatMode || Mode.OFF,
        global_mode: this.db.data.globalMode || Mode.OFF,
        whitelist: ids(this.db.data.whitelist),
        blacklist: ids(this.db.data.blacklist),
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      if (!this.db) await this.initDB();
      if (typeof patch.chat_pick === "string") this.pendingChatPick = patch.chat_pick.trim();
      if (typeof patch.chat_mode === "string"
        && Object.values(Mode).includes(patch.chat_mode as Mode)) {
        this.pendingChatMode = patch.chat_mode as Mode;
      }
      if (patch.__action === "apply_chat_mode") {
        const id = (this.pendingChatPick || "").trim();
        if (!/^-?\d+$/.test(id)) throw new Error("先点选会话（或手动输入数字会话 ID）");
        await this.setChatMode(id, this.pendingChatMode || Mode.OFF);
        return;
      }
      let changed = false;
      if (typeof patch.global_mode === "string"
        && Object.values(Mode).includes(patch.global_mode as Mode)) {
        this.db.data.globalMode = patch.global_mode as Mode;
        changed = true;
      }
      // tag-list 以空格分隔回传；只保留数字 ID。显式编辑即迁移：
      // 旧串条目不再保留（与命令 add/remove 的迁移行为一致）。
      const parseIds = (v: unknown): string[] | null => {
        if (typeof v !== "string") return null;
        return [...new Set(v.split(/\s+/).filter((id) => /^-?\d+$/.test(id)))].slice(0, 1000);
      };
      const white = parseIds(patch.whitelist);
      if (white) { this.db.data.whitelist = white; changed = true; }
      const black = parseIds(patch.blacklist);
      if (black) { this.db.data.blacklist = black; changed = true; }
      if (changed) await this.db.write();
    },
  };

  /* ===================== 初始化数据库 ===================== */

  private async initDB() {
    const dbPath = resolvePluginAssetFile({
      plugin: "mode",
      fileName: "config.json",
      legacyDirs: ["messageMode"],
      legacyFiles: [{ dir: "messageMode", fileName: "config.json" }],
    });

    this.db = await JSONFilePreset(dbPath, {
      chats: {},        // per-chat 模式
      whitelist: [],    // 白名单 chat_id[]
      blacklist: [],    // 黑名单 chat_id[]
      globalMode: Mode.OFF, // 全局模式
    });
  }

  /* ===================== per-chat 模式读取与设置 ===================== */

  private getChatMode(chatId: string): Mode {
    // 旧串数据保留为默认：本会话未单独设置时沿用旧值，设置后以本会话为准
    return this.db.data.chats[chatId] || this.db.data.chats[LEGACY_CHAT_ID] || Mode.OFF;
  }

  private async setChatMode(chatId: string, mode: Mode) {
    this.db.data.chats[chatId] = mode;
    await this.db.write();
  }

  /* ===================== 白名单 / 黑名单 ===================== */

  private isWhite(chatId: string): boolean {
    // 旧串条目保留为默认（此前对所有会话生效），显式增删时迁移到正确 key
    return this.db.data.whitelist.includes(chatId) || this.db.data.whitelist.includes(LEGACY_CHAT_ID);
  }

  private isBlack(chatId: string): boolean {
    return this.db.data.blacklist.includes(chatId) || this.db.data.blacklist.includes(LEGACY_CHAT_ID);
  }

  /* ===================== 命令处理 ===================== */

  cmdHandlers: Record<string, (msg: Api.Message, trigger?: Api.Message) => Promise<void>> = {
    mode: async (msg: Api.Message) => {
      if (!this.db) await this.initDB();
      const args = msg.message.split(/\s+/);
      const chatId = resolveChatId(msg);
      if (!chatId) return;

      /* ======== 查询模式 ======== */
      if (args.length === 1) {
        const mode = this.getChatMode(chatId);
        const global = this.db.data.globalMode;
        const white = this.isWhite(chatId);
        const black = this.isBlack(chatId);

        await msg.edit({
          text: `🔍 <b>当前会话模式：</b> <code>${mode}</code>\n` +
            `🌐 <b>全局模式：</b> <code>${global}</code>\n` +
            `⚪ <b>白名单：</b> ${white ? "✔ 是" : "✖ 否"}\n` +
            `⚫ <b>黑名单：</b> ${black ? "✔ 是" : "✖ 否"}\n`,
          parseMode: "html",
        });
        return;
      }

      /* ======== whitelist / blacklist ======== */

      if (args[1] === "whitelist") {
        await this.handleWhiteList(msg, args, chatId);
        return;
      }

      if (args[1] === "blacklist") {
        await this.handleBlackList(msg, args, chatId);
        return;
      }

      /* ======== global 模式 ======== */
      if (args[1] === "global") {
        await this.handleGlobalMode(msg, args);
        return;
      }

      /* ======== 设置当前聊天模式 ======== */

      const modeStr = args[1].toLowerCase();

      if (!Object.values(Mode).includes(modeStr as Mode)) {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }

      await this.setChatMode(chatId, modeStr as Mode);

      await msg.edit({
        text: `✅ 已将本会话模式设置为： <b>${modeStr}</b>`,
        parseMode: "html",
      });
      return;
    },
  };

  /* ===================== 白名单处理 ===================== */

  private async handleWhiteList(msg: Api.Message, args: string[], chatId: string): Promise<void> {
    const list = this.db.data.whitelist;
    // 显式增删即迁移：去掉旧串条目，只保留正确 key，避免继续串所有会话
    if (args[2] === "add" || args[2] === "remove") _.remove(list, (x: string) => x === LEGACY_CHAT_ID);

    switch (args[2]) {
      case "add":
        if (list.length >= 1000 && !list.includes(chatId)) {
          await msg.edit({ text: "❌ 白名单已达上限 (1000)", parseMode: "html" });
          return;
        }
        if (!list.includes(chatId)) list.push(chatId);
        await this.db.write();
        await msg.edit({
          text: `✔ 已将本会话加入白名单`,
          parseMode: "html",
        });
        return;

      case "remove":
        _.remove(list, (x) => x === chatId);
        await this.db.write();
        await msg.edit({
          text: `✔ 已将本会话移出白名单`,
          parseMode: "html",
        });
        return;

      case "list":
        await msg.edit({
          text: `⚪ 白名单列表：\n<code>${htmlEscape(list.join("\n")) || "空"}</code>`,
          parseMode: "html",
        });
        return;

      default:
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
    }
  }

  /* ===================== 黑名单处理 ===================== */

  private async handleBlackList(msg: Api.Message, args: string[], chatId: string): Promise<void> {
    const list = this.db.data.blacklist;
    if (args[2] === "add" || args[2] === "remove") _.remove(list, (x: string) => x === LEGACY_CHAT_ID);

    switch (args[2]) {
      case "add":
        if (list.length >= 1000 && !list.includes(chatId)) {
          await msg.edit({ text: "❌ 黑名单已达上限 (1000)", parseMode: "html" });
          return;
        }
        if (!list.includes(chatId)) list.push(chatId);
        await this.db.write();
        await msg.edit({
          text: `✔ 已将本会话加入黑名单`,
          parseMode: "html",
        });
        return;

      case "remove":
        _.remove(list, (x) => x === chatId);
        await this.db.write();
        await msg.edit({
          text: `✔ 已将本会话移出黑名单`,
          parseMode: "html",
        });
        return;

      case "list":
        await msg.edit({
          text: `⚫ 黑名单列表：\n<code>${htmlEscape(list.join("\n")) || "空"}</code>`,
          parseMode: "html",
        });
        return;

      default:
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
    }
  }

  /* ===================== 全局模式处理 ===================== */

  private async handleGlobalMode(msg: Api.Message, args: string[]): Promise<void> {
    if (args.length === 2) {
      const g = this.db.data.globalMode;
      await msg.edit({
        text: `🌐 <b>全局模式：</b> <code>${g}</code>`,
        parseMode: "html",
      });
      return;
    }

    const modeStr = args[2].toLowerCase();

    if (!Object.values(Mode).includes(modeStr as Mode)) {
      await msg.edit({ text: help_text, parseMode: "html" });
      return;
    }

    this.db.data.globalMode = modeStr as Mode;
    await this.db.write();

    await msg.edit({
      text: `🌐 全局模式已更新为：<b>${modeStr}</b>`,
      parseMode: "html",
    });
    return;
  }

  /* ===================== 监听所有消息 ===================== */

  listenMessageHandler = async (msg: Api.Message) => {
    if (!this.db) await this.initDB();
    const savedMessage = (msg as any).savedPeerId;
    if (!(msg.out || savedMessage)) return;
    if (!msg.text) return;

    const chatId = resolveChatId(msg);
    if (!chatId) return;

    /* ======== 白名单优先级（只处理白名单） ======== */
    if (this.db.data.whitelist.length > 0 && !this.isWhite(chatId)) {
      return;
    }

    /* ======== 黑名单 ======== */
    if (this.isBlack(chatId)) {
      return;
    }

    /* ======== 当前聊天模式 ======== */
    let mode = this.getChatMode(chatId);

    /* 如果当前模式为 off → 使用 globalMode */
    if (mode === Mode.OFF) {
      mode = this.db.data.globalMode;
      if (mode === Mode.OFF) return; // 全局也关闭
    }

    const raw = msg.text.trim();

    /* 跳过命令（动态前缀或 / 开头） */
    const dynamicPrefixes = getPrefixes();
    if (raw.startsWith("/") || dynamicPrefixes.some((p) => raw.startsWith(p))) return;

    // 遮罩模式使用 MarkdownV2，其它模式使用 HTML
    if (mode === Mode.MASK) {
      const escaped = escMd(raw);
      const styled = `||${escaped}||`;
      try {
        await msg.edit({ text: styled, parseMode: "markdownv2" });
      } catch (err) {
        console.error("消息编辑失败：", err);
      }
      return;
    }

    const escaped = escHtml(raw);
    const styled = Renderers[mode](escaped);

    try {
      /* Userbot 对自己消息可直接编辑 */
      await msg.edit({ text: styled, parseMode: "html" });
    } catch (err) {
      console.error("消息编辑失败：", err);
    }
  };

  listenMessageHandlerIgnoreEdited = true;
}

export default new MessageModePlugin();
