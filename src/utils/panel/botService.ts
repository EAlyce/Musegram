/**
 * TeleBox Panel — companion Bot (telegraf) that opens the WebApp.
 * Properly handles bot lifecycle to avoid 409 Conflict on restart.
 */

import { Telegraf, Markup } from "telegraf";
import { logger } from "@utils/logger";
import { readPanelConfig } from "./configStore";
import { getOwnerId } from "./owner";
import { webAppUrl } from "./menuButton";

let bot: Telegraf | null = null;
let botTokenRunning = "";
let launchPromise: Promise<void> | null = null;

/** 暴露当前运行的 Telegraf 实例（供 menuButton 模块按需调用 Bot API）。 */
export function getTelegrafInstance(): Telegraf | null {
  return bot;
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
  return !!bot;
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
    [Markup.button.callback("📊 状态", "panel:status"), Markup.button.callback("🧩 插件", "panel:plugins")],
    [Markup.button.callback("🔄 重启", "panel:restart"), Markup.button.callback("📜 日志", "panel:logs")],
    [Markup.button.callback("❓ 帮助", "panel:help")],
  ];
  if (baseUrl && /^https:\/\//i.test(baseUrl)) {
    rows.push([Markup.button.webApp("🎛️ 打开小程序", webAppUrl(baseUrl)) as never]);
  }
  return Markup.inlineKeyboard(rows as never);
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
    connected = "✅ 已连接";
  } catch {
    connected = "❌ 探活失败";
  }
  return [
    `🎛️ <b>${escapeHtml(cfg.displayName || "TeleBox Panel")}</b>`,
    `版本：<code>${escapeHtml(version)}</code>`,
    `运行时长：${formatUptime(process.uptime())}`,
    `插件：${pluginCount} 个 / 命令 ${commandCount} 条`,
    `MTProto：${connected}`,
    cfg.botUsername ? `面板 Bot：@${escapeHtml(cfg.botUsername)}` : "",
  ].filter(Boolean).join("\n");
}

function pluginsText(): string {
  try {
    const pm = require("@utils/pluginManager");
    const entries = pm.listPluginEntries() as Array<{
      plugin: { name?: string; cmdHandlers?: Record<string, unknown> };
      builtin?: boolean;
    }>;
    const lines = entries.map((e) => {
      const name = e.plugin.name || "(未命名)";
      const cmds = e.plugin.cmdHandlers ? Object.keys(e.plugin.cmdHandlers).length : 0;
      return `• ${escapeHtml(name)}（${cmds} 命令${e.builtin ? "，系统" : ""}）`;
    });
    const head = `🧩 <b>已加载插件 ${entries.length} 个</b>\n`;
    let body = lines.join("\n");
    if (head.length + body.length > 3500) {
      body = body.slice(0, 3400) + "\n…（已截断）";
    }
    return head + body;
  } catch (e) {
    return `❌ 读取插件列表失败：${escapeHtml(e instanceof Error ? e.message : String(e))}`;
  }
}

function logsText(): string {
  try {
    const fs = require("fs");
    const path = require("path");
    const dir = path.join(process.cwd(), "logs");
    const files = (fs.readdirSync(dir) as string[])
      .filter((f) => f.endsWith(".log"))
      .map((f) => ({ f, mtime: fs.statSync(path.join(dir, f)).mtimeMs }))
      .sort((a, b) => b.mtime - a.mtime);
    const pick = (prefix: string) => files.find((x) => x.f.startsWith(prefix));
    const parts: string[] = [];
    for (const prefix of ["out", "error"]) {
      const hit = pick(prefix);
      if (!hit) continue;
      const raw = fs.readFileSync(path.join(dir, hit.f), "utf8") as string;
      const tail = tailLines(raw, 20, 1500);
      if (tail) parts.push(`<b>${escapeHtml(hit.f)}</b>\n<pre>${escapeHtml(tail)}</pre>`);
    }
    return parts.length ? `📜 <b>日志尾部</b>\n${parts.join("\n")}` : "📜 暂无日志文件";
  } catch (e) {
    return `❌ 读取日志失败：${escapeHtml(e instanceof Error ? e.message : String(e))}`;
  }
}

const BOT_HELP = [
  "❓ <b>面板帮助</b>",
  "按钮或指令都可以：",
  "/status — 状态（版本/时长/插件/连接）",
  "/plugins — 插件列表",
  "/restart — 重载插件（需确认）",
  "/logs — 日志尾部",
  "/help — 本帮助",
  "",
  "在 telebox 里管理面板本身：",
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
    logger.warn("[panel-bot] notify after reload failed", e);
  }
}

function registerMenuHandlers(instance: Telegraf): void {
  const replyMenu = async (ctx: any, text?: string) => {
    const cfg = await readPanelConfig();
    await ctx.reply(text || (await statusText()), {
      parse_mode: "HTML",
      ...mainKeyboard(cfg.publicBaseUrl || cfg.tunnelUrl || ""),
    });
  };

  instance.start(async (ctx) => {
    try {
      if (!(await isOwner(ctx.from?.id))) return; // 非主人静默忽略
      await replyMenu(ctx);
    } catch (e) {
      logger.error("[panel-bot] /start failed", e);
    }
  });

  const textCmd = (name: string, fn: (ctx: any) => Promise<void>) => {
    instance.command(name, async (ctx) => {
      try {
        if (!(await isOwner(ctx.from?.id))) return;
        await fn(ctx);
      } catch (e) {
        logger.error(`[panel-bot] /${name} failed`, e);
      }
    });
  };

  textCmd("panel", async (ctx) => replyMenu(ctx));
  textCmd("status", async (ctx) => replyMenu(ctx, await statusText()));
  textCmd("plugins", async (ctx) => replyMenu(ctx, pluginsText()));
  textCmd("logs", async (ctx) => replyMenu(ctx, logsText()));
  textCmd("help", async (ctx) => replyMenu(ctx, BOT_HELP));
  textCmd("whoami", async (ctx) => {
    await ctx.reply(`userId: ${ctx.from?.id}\nowner: yes`);
  });
  textCmd("restart", async (ctx) => {
    await ctx.reply("确认重载 telebox 插件？（不掉登录，约几秒）", {
      ...Markup.inlineKeyboard([
        [Markup.button.callback("✅ 确认重载", "panel:restart:confirm"), Markup.button.callback("取消", "panel:restart:cancel")],
      ]),
    });
  });

  instance.action(/^panel:(.+)$/, async (ctx) => {
    try {
      if (!(await isOwner(ctx.from?.id))) {
        await ctx.answerCbQuery().catch(() => undefined);
        return;
      }
      const action = (ctx.match as RegExpMatchArray)[1];
      await ctx.answerCbQuery().catch(() => undefined);
      if (action === "status") return replyMenu(ctx, await statusText());
      if (action === "plugins") return replyMenu(ctx, pluginsText());
      if (action === "logs") return replyMenu(ctx, logsText());
      if (action === "help") return replyMenu(ctx, BOT_HELP);
      if (action === "restart") {
        await ctx.reply("确认重载 telebox 插件？（不掉登录，约几秒）", {
          ...Markup.inlineKeyboard([
            [Markup.button.callback("✅ 确认重载", "panel:restart:confirm"), Markup.button.callback("取消", "panel:restart:cancel")],
          ]),
        });
        return;
      }
      if (action === "restart:cancel") {
        await ctx.reply("已取消");
        return;
      }
      if (action === "restart:confirm") {
        const cfg = await readPanelConfig();
        const ownerId = await getOwnerId();
        await ctx.reply("🔄 正在重载插件…");
        const start = Date.now();
        try {
          const { reloadRuntime } = require("@utils/runtimeManager");
          await reloadRuntime();
          if (ownerId && cfg.botToken) {
            await notifyOwnerViaBotApi(cfg.botToken, ownerId, `✅ 重载完成，耗时 ${Date.now() - start}ms`);
          }
        } catch (e) {
          logger.error("[panel-bot] reload failed", e);
          if (ownerId && cfg.botToken) {
            await notifyOwnerViaBotApi(cfg.botToken, ownerId, `❌ 重载失败：${escapeHtml(e instanceof Error ? e.message : String(e))}`);
          }
        }
        return;
      }
    } catch (e) {
      logger.error("[panel-bot] action failed", e);
    }
  });
}

export async function startPanelBot(): Promise<void> {
  const cfg = await readPanelConfig();
  if (!cfg.enabled) {
    await stopPanelBot();
    return;
  }
  if (!cfg.botToken) {
    logger.warn("[panel-bot] enabled but botToken empty — skip start");
    await stopPanelBot();
    return;
  }
  if (bot && botTokenRunning === cfg.botToken) {
    return;
  }
  await stopPanelBot();

  const proxyAgent = getProxyAgent();
  const instance = new Telegraf(cfg.botToken, {
    telegram: proxyAgent
        ? {
            agent: proxyAgent,
          }
        : undefined,
  });
  const token = cfg.botToken;

  registerMenuHandlers(instance);

  instance.catch((err) => {
    logger.error("[panel-bot] telegraf error", err);
  });

  instance.telegram
    .setMyCommands([
      { command: "start", description: "打开面板菜单" },
      { command: "status", description: "状态" },
      { command: "plugins", description: "插件列表" },
      { command: "restart", description: "重载插件" },
      { command: "logs", description: "日志尾部" },
      { command: "help", description: "帮助" },
    ])
    .catch((e: unknown) => logger.warn("[panel-bot] setMyCommands failed", e));

  // Launch and track the promise — it resolves when bot is stopped
  launchPromise = instance.launch({ dropPendingUpdates: true }).then(
    () => {
      logger.info("[panel-bot] launch promise resolved (bot stopped)");
    },
    (e: unknown) => {
      logger.error("[panel-bot] launch failed", e);
    },
  );

  bot = instance;
  botTokenRunning = token;
  logger.info("[panel-bot] started");
}

export async function stopPanelBot(): Promise<void> {
  const instance = bot;
  bot = null;
  botTokenRunning = "";
  if (!instance) return;

  try {
    // Signal the polling loop to stop
    instance.stop("panel-stop");
  } catch (e: unknown) {
    logger.warn("[panel-bot] stop error", e);
  }

  // Wait for the launch promise to resolve (polling actually stopped)
  if (launchPromise) {
    try {
      await Promise.race([
        launchPromise,
        new Promise((r) => setTimeout(r, 3000)), // fallback timeout
      ]);
    } catch {
      // ignore timeout
    }
    launchPromise = null;
  }

  // Small delay to ensure Telegram sees the connection fully closed
  await new Promise((r) => setTimeout(r, 500));

  logger.info("[panel-bot] stopped");
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}
