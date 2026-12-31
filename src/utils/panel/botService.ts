/**
 * Musegram Panel — companion Bot (telegraf) that opens the WebApp.
 * Properly handles bot lifecycle to avoid 409 Conflict on restart.
 */

import { Telegraf, Markup } from "telegraf";
import fs from "fs";
import path from "path";
import { logger } from "@utils/logger";
import { readPanelConfig, updatePanelConfig } from "./configStore";
import { getOwnerId } from "./owner";
import { webAppUrl } from "./menuButton";
import { systemResourceLines } from "./systemResources";

export { systemResourceLines };

// 状态放 globalThis：runtime reload 会清 require 缓存重载本模块，
// 模块级变量会让旧 Telegraf 实例成孤儿继续轮询，与新实例互相
// 409 踢下线（2026-12-21 实测双轮询环 attempt 成对递增）。
// 与 lowdbStore 同一手法，进程内永远只有一份 bot 状态。
interface PanelBotState {
  bot: Telegraf | null;
  botTokenRunning: string;
  launchPromise: Promise<void> | null;
  lifecycleChain: Promise<void>;
  botGeneration: number;
}
const STATE_KEY = Symbol.for("musegram.panelBot.state");
const S: PanelBotState = ((globalThis as Record<symbol, unknown>)[STATE_KEY] ??=
  {
    bot: null,
    botTokenRunning: "",
    launchPromise: null,
    lifecycleChain: Promise.resolve(),
    botGeneration: 0,
  } satisfies PanelBotState) as PanelBotState;

/** 暴露当前运行的 Telegraf 实例（供 menuButton 模块按需调用 Bot API）。 */
export function getTelegrafInstance(): Telegraf | null {
  return S.bot;
}

/**
 * Get HTTP/HTTPS agent with proxy from environment variables.
 * Supports HTTP_PROXY, HTTPS_PROXY, ALL_PROXY, and SOCKS_PROXY.
 */
function getProxyAgent(): any {
  try {
    // Check standard env vars (case-insensitive)
    const httpProxy = process.env.HTTP_PROXY || process.env.http_proxy;
    const httpsProxy = process.env.HTTPS_PROXY || process.env.https_proxy;
    const allProxy = process.env.ALL_PROXY || process.env.all_proxy;
    const socksProxy = process.env.SOCKS_PROXY || process.env.socks_proxy;

    // For HTTPS requests (Telegram Bot API uses HTTPS), prefer HTTPS_PROXY
    const proxyUrl = httpsProxy || httpProxy || allProxy || socksProxy;
    if (!proxyUrl) return undefined;

    const url = new URL(proxyUrl);
    const host = url.hostname;
    const port = Number(url.port);
    const username = url.username ? decodeURIComponent(url.username) : undefined;
    const password = url.password ? decodeURIComponent(url.password) : undefined;

    if (!host || !port) {
      logger.warn("[panel-bot] 环境变量代理 URL 格式无效，缺少 host 或 port:", proxyUrl);
      return undefined;
    }

    const protocol = url.protocol.toLowerCase();

    // For telegraf, we need an HTTP/HTTPS agent
    // SOCKS proxies need special handling (e.g., socks-proxy-agent package)
    if (protocol === "socks5:" || protocol === "socks4:") {
      logger.warn(
        "[panel-bot] SOCKS 代理需要 socks-proxy-agent 包支持，当前仅支持 HTTP/HTTPS 代理。建议配置 HTTP_PROXY/HTTPS_PROXY 环境变量。"
      );
      return undefined;
    }

    if (protocol === "http:" || protocol === "https:") {
      const auth = username && password ? `${username}:${password}@` : "";
      const proxyAddress = `${protocol}//${auth}${host}:${port}`;

      // Telegram Bot API 使用 HTTPS，因此必须用 HttpsProxyAgent
      // (HttpsProxyAgent 通过 CONNECT 隧道代理 HTTPS 请求)
      const { HttpsProxyAgent } = require("https-proxy-agent");

      return new HttpsProxyAgent(proxyAddress);
    }

    logger.warn("[panel-bot] 不支持的代理协议:", protocol);
    return undefined;
  } catch (e: unknown) {
    logger.warn("[panel-bot] 解析环境变量代理失败:", e);
    return undefined;
  }
}

export function isBotRunning(): boolean {
  return !!S.bot;
}


// 面板 bot 点重启后进程退出，原消息无人回写会永远停在「正在重启」。
// 重启前把 chat/message id 与时间戳落盘，启动后编辑原消息回报耗时。
const BOT_RESTART_FILE = path.join(process.cwd(), "temp", "exit", "bot-restart.json");

function persistBotRestart(chatId: number, messageId: number): void {
  try {
    fs.mkdirSync(path.dirname(BOT_RESTART_FILE), { recursive: true });
    fs.writeFileSync(BOT_RESTART_FILE, JSON.stringify({ chatId, messageId, time: Date.now() }), "utf-8");
  } catch (e) {
    logger.warn("[panel-bot] persist restart marker failed", e);
  }
}

async function reportBotRestart(instance: Telegraf): Promise<void> {
  let payload: { chatId?: number; messageId?: number; time?: number };
  try {
    if (!fs.existsSync(BOT_RESTART_FILE)) return;
    payload = JSON.parse(fs.readFileSync(BOT_RESTART_FILE, "utf-8"));
  } catch {
    try { fs.unlinkSync(BOT_RESTART_FILE); } catch { /* ignore */ }
    return;
  }
  const chatId = Number(payload.chatId);
  const messageId = Number(payload.messageId);
  const startedAt = Number(payload.time);
  if (!Number.isFinite(chatId) || !Number.isFinite(messageId) || !Number.isFinite(startedAt)) {
    try { fs.unlinkSync(BOT_RESTART_FILE); } catch { /* ignore */ }
    return;
  }
  const elapsedSec = Math.max(0, (Date.now() - startedAt) / 1000);
  const text = `✅ 重启完成，耗时 ${elapsedSec.toFixed(1)} 秒`;
  for (const delay of [0, 1500, 3000, 6000]) {
    if (delay) await new Promise((r) => setTimeout(r, delay));
    try {
      await instance.telegram.editMessageText(chatId, messageId, undefined, text);
      try { fs.unlinkSync(BOT_RESTART_FILE); } catch { /* ignore */ }
      logger.info(`[panel-bot] restart reported, elapsed ${elapsedSec.toFixed(1)}s`);
      return;
    } catch (e) {
      if (/message is not modified/i.test(String((e as Error)?.message || e))) {
        try { fs.unlinkSync(BOT_RESTART_FILE); } catch { /* ignore */ }
        return;
      }
      logger.warn("[panel-bot] edit restart message failed, will retry", e);
    }
  }
  try { fs.unlinkSync(BOT_RESTART_FILE); } catch { /* ignore */ }
}

// ---- Bot 私聊菜单（只认主人） ----

export function formatUptime(sec: number): string {
  const s = Math.floor(sec);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}天${h}小时${m}分`;
  if (h > 0) return `${h}小时${m}分`;
  return `${m}分${s % 60}秒`;
}

export function tailLines(text: string, maxLines: number, maxChars: number): string {
  const lines = text.split("\n").filter((l) => l.trim().length > 0);
  let out = lines.slice(-maxLines).join("\n");
  if (out.length > maxChars) out = out.slice(out.length - maxChars);
  return out;
}

async function isOwner(uid: number | undefined): Promise<boolean> {
  if (!uid) return false;
  const ownerId = await getOwnerId();
  return ownerId != null && uid === ownerId;
}

function mainKeyboard(baseUrl: string) {
  const rows: ReturnType<typeof Markup.button.callback>[][] = [
    [Markup.button.callback("◉ 状态", "panel:status"), Markup.button.callback("↻ 重启", "panel:restart")],
    [Markup.button.callback("▤ 日志", "panel:logs"), Markup.button.callback("◈ 帮助", "panel:help")],
  ];
  if (baseUrl && /^https:\/\//i.test(baseUrl)) {
    rows.push([Markup.button.webApp("▦ 打开小程序", webAppUrl(baseUrl)) as never]);
  }
  return Markup.inlineKeyboard(rows as never);
}

// 输入栏菜单：回复键盘（与左下角小程序菜单按钮是两个独立控件）。
// 关键参数（2026-12-21 对齐 Ar 截图的四宫格按钮）：
// is_persistent 必须为 false。true 表示普通键盘收起时也常驻展开
// 自定义键盘，客户端便不显示输入栏右侧的四宫格切换按钮；
// false 时键盘可收起，输入栏右侧出现四宫格按钮，点开即菜单。
// one_time_keyboard 为 false：点一次菜单项后键盘不失效，
// 四宫格按钮长期保留。
function replyMenuKeyboard(baseUrl: string) {
  const rows: { text: string; web_app?: { url: string } }[][] = [
    [{ text: "◉ 状态" }, { text: "↻ 重启" }],
    [{ text: "▤ 日志" }, { text: "◈ 帮助" }],
  ];
  if (baseUrl && /^https:\/\//i.test(baseUrl)) {
    rows.push([{ text: "▦ 打开小程序", web_app: { url: webAppUrl(baseUrl) } }]);
  }
  return {
    reply_markup: {
      keyboard: rows,
      resize_keyboard: true,
      is_persistent: false,
      one_time_keyboard: false,
      selective: false,
      input_field_placeholder: "输入消息",
    },
  };
}


async function statusText(): Promise<string> {
  const cfg = await readPanelConfig();
  let version = "未知";
  try {
    // eslint-disable-next-line @typescript-eslint/no-var-requires
    version = require("../../../package.json").version || version;
  } catch {
    /* ignore */
  }
  let pluginCount = 0;
  let commandCount = 0;
  try {
    const pm = require("@utils/pluginManager");
    pluginCount = pm.listPluginEntries().length;
    commandCount = pm.listCommands().length;
  } catch {
    /* ignore */
  }
  let connected = "未知";
  try {
    const { getGlobalClient } = require("@utils/runtimeManager");
    const client = await getGlobalClient();
    await Promise.race([
      client.getMe(),
      new Promise((_, reject) => setTimeout(() => reject(new Error("timeout")), 3000)),
    ]);
    connected = "● 已连接";
  } catch {
    connected = "○ 探活失败";
  }
  return [
    `▦ <b>${escapeHtml(cfg.displayName || "Musegram Panel")}</b>`,
    `版本：<code>${escapeHtml(version)}</code>`,
    `运行时长：${formatUptime(process.uptime())}`,
    `插件：${pluginCount} 个 / 命令 ${commandCount} 条`,
    `MTProto：${connected}`,
    ...(await systemResourceLines()),
  ].filter(Boolean).join("\n");
}

function logsText(): string {
  try {
    const { readMergedLog } = require("@utils/logFile");
    const { file, lines } = readMergedLog({ limit: 30 });
    if (!lines.length) return "▤ 暂无日志";
    const tail = tailLines(lines.map((l: { text: string }) => l.text).join("\n"), 30, 3200);
    return `▤ <b>日志</b>（${escapeHtml(file)}）\n<pre>${escapeHtml(tail)}</pre>`;
  } catch (e) {
    return `✕ 读取日志失败：${escapeHtml(e instanceof Error ? e.message : String(e))}`;
  }
}

const BOT_HELP = [
  "◈ <b>面板帮助</b>",
  "按钮或指令都可以：",
  "/start — 打开面板菜单",
  "/status — 状态（版本/时长/连接/CPU/内存/硬盘/Musegram 占用）",
  "/restart — 重启进程（systemd 自动拉起，需确认）",
  "/logs — 日志尾部",
  "/help — 本帮助",
  "",
  "在 Musegram 里管理面板本身：",
  ".panel — 申请/打开面板",
  ".panel status — 面板状态",
  ".panel off — 停用面板",
  ".panel del — 删除面板 bot 并清理",
].join("\n");

async function notifyOwnerViaBotApi(token: string, chatId: number, text: string): Promise<void> {
  try {
    await fetch(`https://api.telegram.org/bot${token}/sendMessage`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ chat_id: chatId, text, parse_mode: "HTML" }),
      signal: AbortSignal.timeout(15000),
    });
  } catch (e) {
    logger.warn("[panel-bot] notify after restart failed", e);
  }
}

function registerMenuHandlers(instance: Telegraf): void {
  // 白名单门：主人 + 面板管理员（cfg.admins）之外完全不回复，静默忽略。
  // callback_query 只做无文案 ack，避免客户端按钮一直转圈，不发任何消息。
  instance.use(async (ctx, next) => {
    const uid = ctx.from?.id;
    if (!uid) return;
    try {
      const { isPanelAdminUser } = require("./auth");
      const gate = await isPanelAdminUser(uid);
      if (!gate.allowed) {
        if (ctx.callbackQuery) await ctx.answerCbQuery().catch(() => undefined);
        return;
      }
    } catch {
      return; // 校验异常时 fail-closed，同样静默
    }
    return next();
  });

  const replyMenu = async (ctx: any, text?: string) => {
    const cfg = await readPanelConfig();
    await ctx.reply(text || (await statusText()), {
      parse_mode: "HTML",
      ...mainKeyboard(cfg.publicBaseUrl || cfg.tunnelUrl || ""),
    });
  };

  instance.start(async (ctx) => {
    try {
      const cfg = await readPanelConfig();
      await ctx.reply(await statusText(), {
        parse_mode: "HTML",
        ...replyMenuKeyboard(cfg.publicBaseUrl || cfg.tunnelUrl || ""),
      });
    } catch (e) {
      logger.error("[panel-bot] /start failed", e);
    }
  });

  const textCmd = (name: string, fn: (ctx: any) => Promise<void>) => {
    instance.command(name, async (ctx) => {
      try {
        await fn(ctx);
      } catch (e) {
        logger.error(`[panel-bot] /${name} failed`, e);
      }
    });
  };

  textCmd("panel", async (ctx) => replyMenu(ctx));
  textCmd("status", async (ctx) => replyMenu(ctx, await statusText()));
  textCmd("plugins", async (ctx) => replyMenu(ctx, "◧ 插件管理请打开小程序商城页。"));
  textCmd("logs", async (ctx) => replyMenu(ctx, logsText()));
  textCmd("help", async (ctx) => replyMenu(ctx, BOT_HELP));
  textCmd("whoami", async (ctx) => {
    await ctx.reply(`userId: ${ctx.from?.id}\nrole: ${(await isOwner(ctx.from?.id)) ? "owner" : "admin"}`);
  });
  const confirmRestart = async (ctx: any) => {
    await ctx.reply("确认重启 Musegram 进程？（退出后由 systemd 拉起，期间短暂离线）", {
      ...Markup.inlineKeyboard([
        [Markup.button.callback("✓ 确认重启", "panel:restart:confirm"), Markup.button.callback("✕ 取消", "panel:restart:cancel")],
      ]),
    });
  };
  textCmd("restart", confirmRestart);

  // 回复键盘菜单按钮（发送的是普通文本消息）。
  const hearsCmd = (label: string, fn: (ctx: any) => Promise<void>) => {
    instance.hears(label, async (ctx) => {
      try {
        await fn(ctx);
      } catch (e) {
        logger.error(`[panel-bot] hears ${label} failed`, e);
      }
    });
  };
  // 新纯色几何标签 + 旧彩色 emoji 标签兼容（旧键盘未刷新时仍可点）
  for (const l of ["◉ 状态", "📊 状态"]) hearsCmd(l, async (ctx) => replyMenu(ctx, await statusText()));
  for (const l of ["▤ 日志", "📜 日志"]) hearsCmd(l, async (ctx) => replyMenu(ctx, logsText()));
  for (const l of ["◈ 帮助", "❓ 帮助"]) hearsCmd(l, async (ctx) => replyMenu(ctx, BOT_HELP));
  hearsCmd("↻ 重启", confirmRestart);

  instance.action(/^panel:(.+)$/, async (ctx) => {
    try {
      const action = (ctx.match as RegExpMatchArray)[1];
      await ctx.answerCbQuery().catch(() => undefined);
      if (action === "status") return replyMenu(ctx, await statusText());
      if (action === "plugins") return replyMenu(ctx, "◧ 插件管理请打开小程序商城页。");
      if (action === "logs") return replyMenu(ctx, logsText());
      if (action === "help") return replyMenu(ctx, BOT_HELP);
      if (action === "restart") {
        await ctx.reply("确认重启 Musegram 进程？（退出后由 systemd 拉起，期间短暂离线）", {
          ...Markup.inlineKeyboard([
            [Markup.button.callback("✓ 确认重启", "panel:restart:confirm"), Markup.button.callback("✕ 取消", "panel:restart:cancel")],
          ]),
        });
        return;
      }
      if (action === "restart:cancel") {
        await ctx.reply("已取消");
        return;
      }
      if (action === "restart:confirm") {
        const sent = await ctx.reply("↻ 正在重启进程（systemd 自动拉起）…");
        persistBotRestart(sent.chat.id, sent.message_id);
        setTimeout(() => process.exit(0), 500);
        return;
      }
    } catch (e) {
      logger.error("[panel-bot] action failed", e);
    }
  });
}

// ---- 生命周期串行化 + 409 退避重试 ----
// 旧实现两个真 bug：
// 1) start/stop 并发时两个实例同时 launch -> 409 Conflict；
// 2) launch 失败后 bot 仍标记为运行，startPanelBot 早返回永不重试，
//    进程重启后旧 getUpdates 长轮询（50s）在服务端未过期，新实例
//    409 后面板 bot 一直死到下次重启。
// 现在启停走同一条串行链，launch 对 409/网络错误指数退避重试，
// 非重试错误（401 等）清理状态，stop 用代次号取消重试。

function enqueueLifecycle<T>(fn: () => Promise<T>): Promise<T> {
  const run = S.lifecycleChain.then(fn, fn);
  S.lifecycleChain = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}

function isRetryableLaunchError(e: unknown): boolean {
  const code = (e as { code?: number })?.code;
  if (code === 409 || code === 429 || (typeof code === "number" && code >= 500)) return true;
  const msg = e instanceof Error ? e.message : String(e);
  return /ECONNRESET|ECONNREFUSED|ETIMEDOUT|EAI_AGAIN|fetch failed|network|socket hang up/i.test(msg);
}

async function launchWithRetry(instance: Telegraf, generation: number): Promise<void> {
  let delayMs = 2_000;
  for (let attempt = 1; ; attempt++) {
    try {
      // 启动前清 webhook 残留（webhook 与 getUpdates 互斥会 409）。
      await instance.telegram
        .deleteWebhook({ drop_pending_updates: true })
        .catch(() => undefined);
      await instance.launch({ dropPendingUpdates: true });
      logger.info("[panel-bot] launch promise resolved (bot stopped)");
      return;
    } catch (e: unknown) {
      if (generation !== S.botGeneration) return; // 已被 stop/新实例取代
      const msg = e instanceof Error ? e.message : String(e);
      if (!isRetryableLaunchError(e)) {
        logger.error(`[panel-bot] launch failed (non-retryable): ${msg}`);
        if (S.bot === instance) {
          S.bot = null;
          S.botTokenRunning = "";
        }
        return;
      }
      // 先停本实例残留轮询再重试，避免与自己撞 409。
      try { instance.stop("panel-retry"); } catch { /* 轮询未建立 */ }
      // 日志降噪：连续失败只记首末与每 10 次；30 次后降级为
      // 5 分钟一试（仍自愈，不无限刷 error.log）。
      if (attempt === 1 || attempt % 10 === 0) {
        logger.warn(
          `[panel-bot] launch attempt ${attempt} failed (${msg}); retry in ${Math.round(delayMs / 1000)}s`,
        );
      }
      await new Promise((r) => setTimeout(r, delayMs));
      if (generation !== S.botGeneration) return;
      delayMs = Math.min(delayMs * 2, attempt >= 30 ? 300_000 : 60_000);
    }
  }
}

// 输入框输入 / 时弹出的预设命令菜单。默认、中文、私聊范围都注册：
// 只注册默认范围时，部分中文客户端会取到空的语言/私聊范围而不显示。
const PRESET_COMMANDS = [
  { command: "start", description: "打开面板菜单" },
  { command: "status", description: "查看状态（CPU/内存/硬盘）" },
  { command: "restart", description: "重启进程（需确认）" },
  { command: "logs", description: "查看日志尾部" },
  { command: "help", description: "查看帮助" },
] as const;

async function registerPresetCommands(instance: Telegraf): Promise<void> {
  const variants: Array<{ scope?: { type: "all_private_chats" }; language_code?: string }> = [
    {},
    { language_code: "zh" },
    { scope: { type: "all_private_chats" } },
    { scope: { type: "all_private_chats" }, language_code: "zh" },
  ];
  const failed: string[] = [];
  for (const extra of variants) {
    const label = `${extra.scope?.type ?? "default"}/${extra.language_code ?? "-"}`;
    try {
      await instance.telegram.setMyCommands([...PRESET_COMMANDS], extra);
    } catch {
      await new Promise((r) => setTimeout(r, 1000));
      try {
        await instance.telegram.setMyCommands([...PRESET_COMMANDS], extra);
      } catch (e2) {
        failed.push(`${label}: ${e2 instanceof Error ? e2.message : String(e2)}`);
      }
    }
  }
  if (failed.length) {
    logger.warn(`[panel-bot] setMyCommands failed for ${failed.length}/${variants.length} scopes: ${failed.join("; ")}`);
  } else {
    logger.info("[panel-bot] preset / commands registered");
  }
}

// 回复键盘布局版本：改键盘结构/参数时递增，启动后给主人私聊
// 主动下发一次（带新键盘的消息），不用等主人手动 /start 才出现
// 输入栏四宫格按钮。下发成功才记版本，失败下次启动重试。
const REPLY_KEYBOARD_VERSION = 4;

async function ensureReplyKeyboardPushed(instance: Telegraf): Promise<void> {
  try {
    const cfg = await readPanelConfig();
    if ((cfg.replyKeyboardVersion || 0) >= REPLY_KEYBOARD_VERSION) return;
    const ownerId = await getOwnerId();
    if (!ownerId) return;
    await instance.telegram.sendMessage(
      ownerId,
      "▦ 菜单已更新：点输入栏右侧四宫格按钮打开菜单（状态/重启/日志/帮助/打开小程序）。",
      replyMenuKeyboard(cfg.publicBaseUrl || cfg.tunnelUrl || ""),
    );
    await updatePanelConfig({ replyKeyboardVersion: REPLY_KEYBOARD_VERSION });
    logger.info("[panel-bot] reply keyboard (four-grid toggle) pushed to owner");
  } catch (e) {
    logger.warn("[panel-bot] push reply keyboard failed", e);
  }
}

async function startPanelBotInternal(): Promise<void> {
  const cfg = await readPanelConfig();
  if (!cfg.enabled || !cfg.botToken) {
    if (cfg.enabled && !cfg.botToken) {
      logger.warn("[panel-bot] enabled but botToken empty — skip start");
    }
    await stopPanelBotInternal();
    return;
  }
  if (S.bot && S.botTokenRunning === cfg.botToken) {
    void registerPresetCommands(S.bot);
    void ensureReplyKeyboardPushed(S.bot);
    return;
  }
  await stopPanelBotInternal();

  const proxyAgent = getProxyAgent();
  const instance = new Telegraf(cfg.botToken, {
    telegram: proxyAgent ? { agent: proxyAgent } : undefined,
  });
  registerMenuHandlers(instance);
  instance.catch((err) => {
    logger.error("[panel-bot] telegraf error", err);
  });
  void registerPresetCommands(instance);
  void ensureReplyKeyboardPushed(instance);
  // Musegram rename: sync the bot display name (username is immutable
  // on Telegram; existing bots keep their original username).
  void instance.telegram
    .setMyName(cfg.displayName || "Musegram Panel")
    .catch(() => undefined);

  const generation = ++S.botGeneration;
  S.bot = instance;
  S.botTokenRunning = cfg.botToken;
  // 后台 launch+重试，不阻塞 panel apply / 插件 setup。
  S.launchPromise = launchWithRetry(instance, generation);
  void reportBotRestart(instance);
  logger.info("[panel-bot] started");
}

async function stopPanelBotInternal(): Promise<void> {
  const instance = S.bot;
  S.bot = null;
  S.botTokenRunning = "";
  S.botGeneration++; // 取消在飞的 launch 重试
  if (!instance) return;
  if (S.launchPromise) {
    // launch 可能尚在 getMe 阶段（polling 未建立，stop 抛错）。
    // 反复尝试 stop 直到轮询真正停下，避免僵尸实例与新实例撞 409。
    let settled = false;
    void S.launchPromise.then(
      () => { settled = true; },
      () => { settled = true; },
    );
    const deadline = Date.now() + 10_000;
    while (!settled && Date.now() < deadline) {
      try { instance.stop("panel-stop"); } catch { /* polling 未建立，稍后再试 */ }
      await Promise.race([
        S.launchPromise.catch(() => undefined),
        new Promise((r) => setTimeout(r, 500)),
      ]);
    }
    if (!settled) logger.warn("[panel-bot] stop timed out after 10s, proceeding");
    S.launchPromise = null;
  } else {
    try { instance.stop("panel-stop"); } catch { /* ignore */ }
  }
  logger.info("[panel-bot] stopped");
}

export function startPanelBot(): Promise<void> {
  return enqueueLifecycle(startPanelBotInternal);
}

export function stopPanelBot(): Promise<void> {
  return enqueueLifecycle(stopPanelBotInternal);
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}
