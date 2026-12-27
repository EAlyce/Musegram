// @musegram-plugin-version: 1.1.0
//@ts-nocheck
import { getPrefixes } from "@utils/pluginManager";
import { Plugin } from "@utils/pluginBase";
import { Api } from "teleproto";
import { sleep } from "teleproto/Helpers";
import { safeGetMessages } from "@utils/safeGetMessages";

import { htmlEscape } from "@utils/htmlEscape";
import { withBotLock, prepareBot, botBaselineId, clearBotRelayState } from "@utils/botRelay";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const bots = {
  default: "@music_v1bot",
  vk: "@vkmusic_bot",
  ym: "@ttaudiobot",
};

const pluginName = "music_bot";

const commandName = `${mainPrefix}${pluginName}`;

const botReady = new Map<string, boolean>();
const NETEASE_BOT = "Music163bot";

const help_text = `
🎵 <b>music_bot - 多音源音乐搜索</b>

把关键词发给第三方音乐 bot，自动点选第一个结果并把音频发回当前聊天（不提供候选列表选择）。

<b>命令（关键词可含空格）：</b>
• <code>${mainPrefix}mbs &lt;关键词&gt;</code> - 综合搜索（${bots.default}；关键词里带音源名如「洛天依 网易云」由该 bot 自行识别）
• <code>${mainPrefix}mbkg &lt;关键词&gt;</code> - 酷狗源
• <code>${mainPrefix}mbkw &lt;关键词&gt;</code> - 酷我源
• <code>${mainPrefix}mbqq &lt;关键词&gt;</code> - QQ 音乐源
• <code>${mainPrefix}mbne &lt;关键词&gt;</code> - 网易云源
• <code>${mainPrefix}mbvk &lt;关键词&gt;</code> - VK 源（${bots.vk}）
• <code>${mainPrefix}mbym &lt;关键词&gt;</code> - YouTube Music 源（${bots.ym}）
• <code>${commandName} search|kugou|kuwo|qq|netease|vk|ym &lt;关键词&gt;</code> - 上述各音源的等价写法（子命令不区分大小写）\n• <code>${mainPrefix}netease &lt;关键词/歌曲ID/网易云链接&gt;</code> - 网易云（@${NETEASE_BOT}；纯数字按歌曲 ID，链接解析 song id）

<b>注意事项：</b>
• 依赖 ${Object.values(bots).join(", ")} 与 @${NETEASE_BOT} 等第三方 bot，关键词会发送给对应 bot；首次使用会解除拉黑并永久静音该 bot；mbym 会给关键词附加适配后缀以便该 bot 返回歌词版结果
• 关键词上限 200 字，开头的 <code>/</code> 会被去掉；无关键词或子命令无效时显示本帮助
• bot 无响应时先打开对应 bot 点 Start 再重试`;

async function searchAndSendMusic(
  msg: Api.Message,
  action: string,
  keyword: string,
  bot: string,
  displayKeyword?: string
) {
  return withBotLock(bot, () => searchAndSendMusicInner(msg, action, keyword, bot, displayKeyword));
}

async function searchAndSendMusicInner(
  msg: Api.Message,
  action: string,
  keyword: string,
  bot: string,
  displayKeyword?: string
) {
  keyword = keyword.trim().slice(0, 200);
  // 关键词以 / 开头会被目标 bot 当命令执行，去掉前导斜杠
  if (keyword.startsWith("/")) keyword = keyword.replace(/^\/+/, "").trim();
  if (
    !["search", "kugou", "kuwo", "qq", "netease", "vk", "ym"].includes(
      action
    ) ||
    !keyword
  ) {
    await msg.edit({ text: help_text, parseMode: "html" });
    return;
  }

  const client = msg.client;
  if (!client) return;

  // Give quick feedback
  try {
    await msg.edit({
      text: `🔎 搜索中：<code>${htmlEscape(displayKeyword ?? keyword)}</code>`,
      parseMode: "html",
    });
  } catch {}

  await prepareBot(client, bot);
  const baselineId = await botBaselineId(client, bot);

  const startTs = Math.floor(Date.now() / 1000);
  try {
    await client.sendMessage(bot, {
      message: ["vk", "ym"].includes(action)
        ? keyword
        : `/${action} ${keyword}`,
    });
  } catch {
    // Only on first failure, try to initialize the bot once per process
    if (!botReady.get(bot)) {
      try {
        await client.sendMessage(bot, { message: "/start" });
        botReady.set(bot, true);
        await sleep(500);
        await client.sendMessage(bot, {
          message: ["vk", "ym"].includes(action)
            ? keyword
            : `/${action} ${keyword}`,
        });
      } catch {
        try {
          await client.sendMessage(bot, { message: keyword });
        } catch {}
      }
    } else {
      try {
        await client.sendMessage(bot, { message: keyword });
      } catch {}
    }
  }

  // Wait for bot's reply that contains buttons, then click first
  let replyWithButtons: any | undefined;
  for (let i = 0; i < 15; i++) {
    await sleep(700);
    const msgs = await safeGetMessages(client, bot, { limit: 1 });
    for (const m of msgs.slice().reverse()) {
      if (!m.out && Number(m.id) > baselineId && (m.date || 0) >= startTs && (m.buttonCount || 0) > 0) {
        replyWithButtons = m;
        break;
      }
    }
    if (replyWithButtons) break;
  }

  if (!replyWithButtons) {
    await msg.edit({ text: `⚠️ 机器人未启用或未响应，请先打开 ${htmlEscape(bot)} 并点击 Start，然后重试。` });
    return;
  }

  let clicked = false;
  try {
    await replyWithButtons.click({ i: 0 });
    clicked = true;
  } catch {}
  if (!clicked) {
    try {
      await replyWithButtons.click({ row: 0, col: 0 });
      clicked = true;
    } catch {}
  }
  if (!clicked) {
    try {
      await replyWithButtons.click({ text: "1" });
      clicked = true;
    } catch {}
  }
  if (!clicked) {
    try {
      await client.sendMessage(bot, { message: "1" });
      clicked = true;
    } catch {}
  }

  // After clicking, wait for the next incoming message with media
  let mediaMsg: any | undefined;
  for (let i = 0; i < 20; i++) {
    await sleep(700);
    const msgs = await safeGetMessages(client, bot, { limit: 6 });
    for (const m of msgs.slice().reverse()) {
      if (
        !m.out &&
        Number(m.id) > Number(replyWithButtons.id || baselineId) &&
        (m.date || 0) >= (replyWithButtons.date || startTs) &&
        m.media
      ) {
        mediaMsg = m;
        break;
      }
    }
    if (mediaMsg) break;
  }

  if (!mediaMsg || !mediaMsg.media) {
    await msg.edit({ text: `❌ 未获取到音乐文件。` });
    return;
  }

  // Send the media back to the user
  if (action === "ym") {
    await client.sendFile(msg.peerId, {
      file: mediaMsg.media,
      replyTo: msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId,
    });
  } else {
    await client.sendFile(msg.peerId, {
      file: mediaMsg.media,
      caption: `🎵 ${htmlEscape(displayKeyword ?? keyword)}`,
      parseMode: "html",
      replyTo: msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId,
    });
  }

  try {
    await msg.delete();
  } catch {}
}

async function searchNeteaseAndSend(msg: Api.Message, commandToBot: string, keyword: string) {
  return withBotLock(NETEASE_BOT, async () => {
    const client = msg.client;
    if (!client) return;
    try {
      await msg.edit({ text: `🔎 搜索中：<code>${htmlEscape(keyword)}</code>`, parseMode: "html" });
    } catch {}
    await prepareBot(client, NETEASE_BOT);
    if (!botReady.get(NETEASE_BOT)) {
      try {
        await client.invoke(new Api.messages.StartBot({ bot: NETEASE_BOT, peer: NETEASE_BOT, startParam: "" }));
      } catch {
        try { await client.sendMessage(NETEASE_BOT, { message: "/start" }); } catch {}
      }
      botReady.set(NETEASE_BOT, true);
    }
    const baselineId = await botBaselineId(client, NETEASE_BOT);
    const startTs = Math.floor(Date.now() / 1000);
    try {
      await client.sendMessage(NETEASE_BOT, { message: commandToBot });
    } catch {
      try { await client.sendMessage(NETEASE_BOT, { message: commandToBot.replace(/^\/(?:search|music)\s+/, "") }); } catch {}
    }
    let replyWithButtons: any | undefined;
    let mediaMsg: any | undefined;
    for (let i = 0; i < 20 && !mediaMsg && !replyWithButtons; i++) {
      await sleep(700);
      const msgs = await safeGetMessages(client, NETEASE_BOT, { limit: 6 });
      for (const m of msgs.slice().reverse()) {
        if (!m.out && Number(m.id) > baselineId && (m.date || 0) >= startTs) {
          if (m.media) mediaMsg = m;
          else if ((m.buttonCount || 0) > 0) replyWithButtons = m;
        }
      }
    }
    if (!mediaMsg && replyWithButtons) {
      try { await replyWithButtons.click({ i: 0 }); }
      catch { try { await replyWithButtons.click({}); } catch {} }
      for (let i = 0; i < 20 && !mediaMsg; i++) {
        await sleep(700);
        const msgs = await safeGetMessages(client, NETEASE_BOT, { limit: 6 });
        for (const m of msgs.slice().reverse()) {
          if (!m.out && m.media && Number(m.id) > Number(replyWithButtons.id) && (m.date || 0) >= (replyWithButtons.date || startTs)) mediaMsg = m;
        }
      }
    }
    if (!mediaMsg?.media) {
      await msg.edit({ text: "❌ 未获取到音乐文件。" });
      return;
    }
    const botCaption = (mediaMsg.message || "").replace(/\s*via\s+@Music163bot\s*$/i, "").trim();
    await client.sendFile(msg.peerId, {
      file: mediaMsg.media,
      caption: botCaption || `🎵 ${htmlEscape(keyword)}`,
      replyTo: msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId,
    });
    try { await msg.delete(); } catch {}
  });
}

function getRemarkFromMsg(msg: Api.Message | string, n: number): string {
  return (typeof msg === "string" ? msg : msg?.message || "")
    .replace(new RegExp(`^\\S+${Array(n).fill("\\s+\\S+").join("")}`), "")
    .trim();
}

class MusicBotPlugin extends Plugin {
  cleanup(): void {
    botReady.clear();
    clearBotRelayState();
  }

  description: string = `\n多音源音乐搜索\n${help_text}`;
  cmdHandlers: Record<
    string,
    (msg: Api.Message, trigger?: Api.Message) => Promise<void>
  > = {
    music_bot: async (msg: Api.Message, trigger?: Api.Message) => {
      const text = msg.message || "";
      const parts = text.trim().split(/\s+/);
      const action = (parts[1] || "").toLowerCase();
      const keywordBase = getRemarkFromMsg(msg, 1);
      if (action === "vk") {
        await searchAndSendMusic(msg, action, keywordBase, bots.vk);
      } else if (action === "ym") {
        await searchAndSendMusic(msg, action, keywordBase ? `${keywordBase} lyric】` : "", bots.ym, keywordBase);
      } else {
        await searchAndSendMusic(msg, action, keywordBase, bots.default);
      }
    },
    // netease 并入：保留 .netease 命令、@Music163bot 与 ID/链接解析
    netease: async (msg: Api.Message, trigger?: Api.Message) => {
      const keyword = getRemarkFromMsg(msg, 0);
      if (!keyword) {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }
      let commandToBot = `/search ${keyword}`;
      if (/^\d+$/.test(keyword.trim())) {
        commandToBot = `/music ${keyword.trim()}`;
      } else if (keyword.includes("music.163.com")) {
        const id = (keyword.match(/(?:song\?id=|\/song\/)(\d+)/) || [])[1];
        if (id) commandToBot = `/music ${id}`;
      }
      await searchNeteaseAndSend(msg, commandToBot, keyword);
    },
    mbs: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "search";
      const keyword = getRemarkFromMsg(msg, 0);
      await searchAndSendMusic(msg, action, keyword, bots.default);
    },
    mbkw: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "kuwo";
      const keyword = getRemarkFromMsg(msg, 0);
      await searchAndSendMusic(msg, action, keyword, bots.default);
    },
    mbkg: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "kugou";
      const keyword = getRemarkFromMsg(msg, 0);
      await searchAndSendMusic(msg, action, keyword, bots.default);
    },
    mbqq: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "qq";
      const keyword = getRemarkFromMsg(msg, 0);
      await searchAndSendMusic(msg, action, keyword, bots.default);
    },
    mbne: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "netease";
      const keyword = getRemarkFromMsg(msg, 0);
      await searchAndSendMusic(msg, action, keyword, bots.default);
    },
    mbvk: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "vk";
      const keyword = getRemarkFromMsg(msg, 0);
      await searchAndSendMusic(msg, action, keyword, bots.vk);
    },
    mbym: async (msg: Api.Message, trigger?: Api.Message) => {
      const action = "ym";
      const keywordBase = getRemarkFromMsg(msg, 0);
      const keyword = keywordBase ? `${keywordBase} lyric】` : "";
      await searchAndSendMusic(msg, action, keyword, bots.ym, keywordBase);
    },
  };
}

export default new MusicBotPlugin();
