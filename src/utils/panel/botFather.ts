/**
 * Musegram Panel — BotFather 自动申请/删除机器人。
 *
 * 用户发 .panel 时，以 userbot 账号向官方 @BotFather 走 /newbot 对话，
 * 自动起名、解析 token。只在用户显式触发时申请，带互斥锁与频率限制。
 */

import crypto from "crypto";
import { Api } from "teleproto";
import { conversation } from "@utils/conversation";
import { getGlobalClient } from "@utils/runtimeManager";
import { logger } from "@utils/logger";
import { readPanelConfig, updatePanelConfig } from "./configStore";

const STEP_TIMEOUT_MS = 30_000;
const MAX_USERNAME_TRIES = 5;
const MIN_ATTEMPT_INTERVAL_MS = 60_000;
const DISPLAY_NAME = "Musegram Panel";

let provisioning = false;
let deleting = false;

export function isProvisioning(): boolean {
  return provisioning;
}

/** musegram_<6位小写字母数字>_bot（新申请；已有 bot 用户名不可改，保留原用户名） */
export function randomBotUsername(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
  const bytes = crypto.randomBytes(6);
  let suffix = "";
  for (const b of bytes) suffix += alphabet[b % alphabet.length];
  return `musegram_${suffix}_bot`;
}

export type BotFatherReplyKind =
  | "success"
  | "taken"
  | "invalid"
  | "limit"
  | "ask_name"
  | "ask_username"
  | "deleted"
  | "unknown";

const TOKEN_RE = /\b(\d{6,}:[A-Za-z0-9_-]{30,})\b/;
const TME_RE = /t\.me\/([A-Za-z][A-Za-z0-9_]{4,31})/i;

export function parseBotToken(text: string): string | null {
  const m = text.match(TOKEN_RE);
  return m ? m[1] : null;
}

export function parseBotUsername(text: string, fallback?: string): string | null {
  const m = text.match(TME_RE);
  if (m) return m[1];
  return fallback ?? null;
}

/** 纯函数：分类 BotFather 回复（可 mock 单测）。 */
export function classifyBotFatherReply(text: string): BotFatherReplyKind {
  const t = text || "";
  if (parseBotToken(t)) return "success";
  if (/too many bots|bot limit|limit.*bots|maximum.*bots/i.test(t)) return "limit";
  if (/already taken|username.*taken|is taken/i.test(t)) return "taken";
  if (/choose a username|now let'?s choose.*username|username for your bot/i.test(t)) return "ask_username";
  if (/invalid username|username.*invalid|must end in|not a valid/i.test(t)) return "invalid";
  if (/choose a name|how are we going to call|name for your bot/i.test(t)) return "ask_name";
  if (/bot (?:has been |was )?deleted|successfully deleted/i.test(t)) return "deleted";
  return "unknown";
}

function summarize(text: string): string {
  return (text || "").replace(/\s+/g, " ").trim().slice(0, 200);
}

async function resolveBotFather(): Promise<Api.User> {
  const client = await getGlobalClient();
  const entity = await client.getEntity("BotFather");
  const user = entity as Api.User;
  const username = (user.username || "").toLowerCase();
  if (!user.bot || username !== "botfather") {
    throw new Error("解析到的 @BotFather 不是官方机器人，已中止申请");
  }
  return user;
}

export interface ProvisionResult {
  token: string;
  username: string;
  botId: number;
  alreadyExisted: boolean;
}

/**
 * 自动申请面板 bot。已有 token 直接返回；否则走 BotFather 对话状态机。
 * 成功后写入 panel config（token/username/botId/provisionedAt）。
 */
export async function provisionPanelBot(): Promise<ProvisionResult> {
  const cfg = await readPanelConfig();
  if (cfg.botToken) {
    return {
      token: cfg.botToken,
      username: cfg.botUsername || "",
      botId: cfg.botId || Number(cfg.botToken.split(":")[0]) || 0,
      alreadyExisted: true,
    };
  }
  if (provisioning) throw new Error("面板机器人申请中，请稍候再试");
  const sinceLast = Date.now() - (cfg.lastProvisionAttemptAt || 0);
  if (cfg.lastProvisionAttemptAt && sinceLast < MIN_ATTEMPT_INTERVAL_MS) {
    const waitSec = Math.ceil((MIN_ATTEMPT_INTERVAL_MS - sinceLast) / 1000);
    throw new Error(`申请太频繁，请 ${waitSec} 秒后再试（防 BotFather 限流）`);
  }

  provisioning = true;
  await updatePanelConfig({ lastProvisionAttemptAt: Date.now() });
  try {
    const client = await getGlobalClient();
    const botFather = await resolveBotFather();
    let result: ProvisionResult | null = null;

    await conversation(client, botFather, async (conv) => {
      // 清残留流程（不等回复）
      try {
        await conv.send("/cancel");
        await new Promise((r) => setTimeout(r, 800));
      } catch {
        /* ignore */
      }

      await conv.send("/newbot");
      const askName = await conv.getResponse(STEP_TIMEOUT_MS);
      const kind1 = classifyBotFatherReply(askName.text || "");
      if (kind1 === "limit") throw new Error("你的账号 bot 数量已达上限，请先去 @BotFather 删除不用的 bot，或用 .panel set 手动填已有 bot 的 token");
      if (kind1 !== "ask_name") {
        throw new Error(`BotFather 回复异常（等起名步）：${summarize(askName.text || "")}`);
      }

      await conv.send(DISPLAY_NAME);
      const askUsername = await conv.getResponse(STEP_TIMEOUT_MS);
      const kind2 = classifyBotFatherReply(askUsername.text || "");
      if (kind2 === "limit") throw new Error("你的账号 bot 数量已达上限，请先去 @BotFather 删除不用的 bot，或用 .panel set 手动填已有 bot 的 token");
      if (kind2 !== "ask_username") {
        throw new Error(`BotFather 回复异常（等用户名步）：${summarize(askUsername.text || "")}`);
      }

      let lastError = "";
      for (let attempt = 1; attempt <= MAX_USERNAME_TRIES; attempt++) {
        const candidate = randomBotUsername();
        await conv.send(candidate);
        const reply = await conv.getResponse(STEP_TIMEOUT_MS);
        const text = reply.text || "";
        const kind = classifyBotFatherReply(text);
        if (kind === "success") {
          const token = parseBotToken(text)!;
          const username = parseBotUsername(text, candidate) || candidate;
          result = {
            token,
            username,
            botId: Number(token.split(":")[0]) || 0,
            alreadyExisted: false,
          };
          return;
        }
        if (kind === "limit") {
          throw new Error("你的账号 bot 数量已达上限，请先去 @BotFather 删除不用的 bot，或用 .panel set 手动填已有 bot 的 token");
        }
        if (kind === "taken" || kind === "invalid") {
          lastError = `${candidate} ${kind === "taken" ? "已被占用" : "无效"}`;
          logger.info(`[panel] bot username retry: ${lastError}`);
          continue;
        }
        throw new Error(`BotFather 回复异常（等建 bot 步）：${summarize(text)}`);
      }
      throw new Error(`连续 ${MAX_USERNAME_TRIES} 次用户名不可用（${lastError}），请稍后重试`);
    });

    if (!result) throw new Error("申请流程结束但未拿到 token，请去 @BotFather 发 /mybots 查看，或重试 .panel");
    const done: ProvisionResult = result;
    await updatePanelConfig({
      botToken: done.token,
      botUsername: done.username,
      botId: done.botId,
      provisionedAt: Date.now(),
    });
    logger.info(`[panel] provisioned bot @${done.username}`);
    return done;
  } catch (e) {
    // 清理 BotFather 侧残留状态，失败不掩盖原错误
    try {
      const client = await getGlobalClient();
      const botFather = await resolveBotFather();
      await client.sendMessage(botFather, { message: "/cancel" });
    } catch {
      /* ignore */
    }
    throw e;
  } finally {
    provisioning = false;
  }
}

function buttonTexts(msg: Api.Message): string[][] {
  const markup = msg.replyMarkup;
  if (!(markup instanceof Api.ReplyInlineMarkup)) return [];
  return markup.rows.map((row) =>
    row.buttons.map((b) => (b as { text?: string }).text || ""),
  );
}

/**
 * 向 BotFather 注销面板 bot。成功才清本地配置；失败抛错并保留配置。
 */
export async function deletePanelBot(): Promise<{ username: string }> {
  const cfg = await readPanelConfig();
  const username = cfg.botUsername || "";
  if (!cfg.botToken) throw new Error("还没有面板 bot，无需删除");
  if (!username) {
    throw new Error("本地未记录 bot 用户名（可能是手动填的 token），请去 @BotFather 发 /deletebot 手动删除，再用 .panel set 清理");
  }
  if (deleting) throw new Error("删除进行中，请稍候");
  deleting = true;
  try {
    const client = await getGlobalClient();
    const botFather = await resolveBotFather();
    let deleted = false;

    await conversation(client, botFather, async (conv) => {
      try {
        await conv.send("/cancel");
        await new Promise((r) => setTimeout(r, 800));
      } catch {
        /* ignore */
      }
      await conv.send("/deletebot");
      const listMsg = await conv.getResponse(STEP_TIMEOUT_MS);
      const rows = buttonTexts(listMsg);
      let clicked = false;
      outer: for (let r = 0; r < rows.length; r++) {
        for (let c = 0; c < rows[r].length; c++) {
          if (rows[r][c].toLowerCase().includes(username.toLowerCase())) {
            await conv.clickButton(listMsg, r, c);
            clicked = true;
            break outer;
          }
        }
      }
      if (!clicked) {
        throw new Error(`BotFather 的 bot 列表里没找到 @${username}，请手动去 @BotFather 发 /deletebot 删除`);
      }

      // 确认步：按钮确认或输入确认短语
      for (let step = 0; step < 3 && !deleted; step++) {
        const reply = await conv.getResponse(STEP_TIMEOUT_MS);
        const text = reply.text || "";
        if (classifyBotFatherReply(text) === "deleted" || /deleted/i.test(text)) {
          deleted = true;
          break;
        }
        const btnRows = buttonTexts(reply);
        let acted = false;
        outer2: for (let r = 0; r < btnRows.length; r++) {
          for (let c = 0; c < btnRows[r].length; c++) {
            if (/yes|delete|sure|confirm/i.test(btnRows[r][c]) && !/no|cancel/i.test(btnRows[r][c])) {
              await conv.clickButton(reply, r, c);
              acted = true;
              break outer2;
            }
          }
        }
        if (acted) continue;
        const phrase = text.match(/["“]([^"”]{4,80})["”]/);
        if (phrase) {
          await conv.send(phrase[1]);
          continue;
        }
        throw new Error(`BotFather 删除确认步无法自动完成，回复：${summarize(text)}。请手动去 @BotFather 发 /deletebot 删除 @${username}`);
      }
    });

    if (!deleted) throw new Error(`未确认 @${username} 已删除，本地配置保留。请去 @BotFather 发 /mybots 核对`);
    await updatePanelConfig({
      botToken: "",
      botUsername: "",
      botId: 0,
      provisionedAt: 0,
      enabled: false,
    });
    logger.info(`[panel] deleted bot @${username}`);
    return { username };
  } finally {
    deleting = false;
  }
}
