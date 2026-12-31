/**
 * Musegram Panel — lightweight HTTP server (Node http, no express dep).
 * Serves WebApp static assets + JSON API + SSE.
 * Self-healing: auto port retry, token validation, tunnel persistence, auth recovery.
 */

import http from "http";
import crypto from "crypto";
import fs from "fs";
import path from "path";
import zlib from "zlib";
import { URL } from "url";
import { logger } from "@utils/logger";
import { readDisplayVersion } from "@utils/musegramInfoHelper";
import { listCommands, getPrefixes } from "@utils/pluginManager";
import {
  readPanelConfig,
  updatePanelConfig,
  addPanelAdmin,
  removePanelAdmin,
  listPanelAdmins,
  maskToken,
} from "./configStore";
import {
  validateWebAppInitData,
  issueSessionToken,
  verifySessionToken,
  isPanelAdminUser,
  generateAppTokenSecret,
  generateSessionSecret,
  buildAppPairingToken,
  verifyAppTokenSecret,
} from "./auth";
import { getOwnerId } from "./owner";
import {
  listPanelSettingsProviders,
  getProviderSnapshot,
  applyProviderValues,
} from "./settingsRegistry";
import * as tpm from "./tpmService";
import * as openlist from "./openlistService";
import * as help from "./helpService";
import * as tools from "./pluginToolsService";
import type { PanelSession, PanelStatusSnapshot } from "./types";
import { getMenuButtonState } from "./menuButton";
import { getTunnelStatus, isFallbackTunnelActive } from "./cloudflareTunnel";
import { readMergedLog } from "@utils/logFile";
import { listWorkbenchTasks, workbenchFloodWaitLeft, effectivePriority } from "@utils/workbench";
import { sampleSystemResources } from "./systemResources";

const WEBAPP_DIR = path.join(__dirname, "webapp");
const MIME: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".svg": "image/svg+xml",
  ".json": "application/json; charset=utf-8",
  ".ico": "image/x-icon",
  ".woff2": "font/woff2",
};

type ApiResult = {
  status: number;
  body: unknown;
};

/**
 * Settings visibility: system providers and alwaysShow service configs
 * always show; plugin providers only while that plugin is loaded.
 * The list endpoint and the single-provider GET/PUT share this predicate
 * so a hidden provider cannot be read or written by direct URL.
 */
function isSettingsProviderVisible(
  x: { id: string; category?: string; alwaysShow?: boolean },
  loadedPluginNames: Set<string>,
): boolean {
  if (x.category === "系统") return true;
  if (x.alwaysShow) return true;
  return loadedPluginNames.has(x.id);
}

async function visibleSettingsProvider(id: string): Promise<boolean> {
  const provider = listPanelSettingsProviders().find((x) => x.id === id);
  if (!provider) return false;
  if (provider.category === "系统" || provider.alwaysShow) return true;
  const loaded = new Set((await help.listLoadedPlugins()).map((x) => x.name));
  return isSettingsProviderVisible(provider, loaded);
}

let server: http.Server | null = null;
let runningMeta: { host: string; port: number } | null = null;

// Self-healing constants
const MAX_PORT_RETRIES = 20;
const PORT_RETRY_DELAY_MS = 500;
const MAX_TUNNEL_RETRIES = 5;
const TUNNEL_RETRY_BASE_DELAY_MS = 3000;

function corsHeaders(req?: http.IncomingMessage): Record<string, string> {
  const origin = req?.headers.origin;
  if (!origin) return {};
  try {
    const url = new URL(origin);
    const host = req?.headers.host || "";
    const allowed =
      url.host === host ||
      url.hostname === "telegram.org" ||
      url.hostname.endsWith(".telegram.org") ||
      url.hostname === "localhost" ||
      url.hostname === "127.0.0.1";
    if (!allowed) return {};
    return {
      "Access-Control-Allow-Origin": origin,
      "Access-Control-Allow-Headers":
        "Content-Type, Authorization, X-Telegram-Init-Data",
      "Access-Control-Allow-Methods": "GET,POST,PUT,DELETE,OPTIONS",
      Vary: "Origin",
    };
  } catch {
    return {};
  }
}

function sendJson(
  res: http.ServerResponse,
  status: number,
  body: unknown,
  req?: http.IncomingMessage,
): void {
  const data = JSON.stringify(body);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "no-store",
    ...corsHeaders(req),
  });
  res.end(data);
}

function sendText(
  res: http.ServerResponse,
  status: number,
  text: string,
  type = "text/plain; charset=utf-8",
): void {
  res.writeHead(status, {
    "Content-Type": type,
    "Cache-Control": "no-store",
  });
  res.end(text);
}

async function readBody(
  req: http.IncomingMessage,
  maxBytes = 2_000_000,
): Promise<string> {
  const chunks: Buffer[] = [];
  let total = 0;
  for await (const chunk of req) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    total += buf.length;
    if (total > maxBytes) {
      throw new Error(
        `请求体过大（上限 ${Math.round(maxBytes / 1024 / 1024)} MB），请减少单批文件数量或大小`,
      );
    }
    chunks.push(buf);
  }
  return Buffer.concat(chunks).toString("utf8");
}

async function parseJsonBody(
  req: http.IncomingMessage,
  maxBytes?: number,
): Promise<Record<string, unknown>> {
  const raw = await readBody(req, maxBytes);
  if (!raw) return {};
  const data = JSON.parse(raw) as unknown;
  if (!data || typeof data !== "object" || Array.isArray(data)) {
    throw new Error("JSON body must be an object");
  }
  return data as Record<string, unknown>;
}

function getBearer(req: http.IncomingMessage): string | null {
  const h = req.headers.authorization || "";
  const m = /^Bearer\s+(.+)$/i.exec(h);
  return m ? m[1].trim() : null;
}

async function requireSession(
  req: http.IncomingMessage,
): Promise<PanelSession> {
  const token = getBearer(req);
  const session = await verifySessionToken(token);
  if (!session) {
    const err = new Error("未登录或会话已过期") as Error & { status?: number };
    err.status = 401;
    throw err;
  }
  const gate = await isPanelAdminUser(session.userId);
  if (!gate.allowed) {
    const err = new Error(gate.reason || "无权限") as Error & {
      status?: number;
    };
    err.status = 403;
    throw err;
  }
  return session;
}


/* OpenList preview/download links: media elements and the system
 * downloader cannot send the session Authorization header, so the
 * panel issues short-lived HMAC links instead of exposing the
 * session token in a URL. The signature binds the purpose
 * (preview vs download), the exact path list, and the expiry, so a
 * preview link cannot be replayed as a download or retargeted at
 * another file. */
const OPENLIST_LINK_TTL_MS = 30 * 60 * 1000;

async function signOpenListLink(
  purpose: "preview" | "download",
  paths: string[],
): Promise<string> {
  const cfg = await readPanelConfig();
  const exp = Date.now() + OPENLIST_LINK_TTL_MS;
  const sig = crypto
    .createHmac("sha256", cfg.sessionSecret)
    .update(`openlist-${purpose}\n${paths.join("\n")}\n${exp}`)
    .digest("hex");
  const qs = paths.map((p) => `path=${encodeURIComponent(p)}`).join("&");
  return `/api/openlist/${purpose}?${qs}&exp=${exp}&sig=${sig}`;
}

async function verifyOpenListLink(
  purpose: "preview" | "download",
  url: URL,
): Promise<string[] | null> {
  const paths = url.searchParams.getAll("path").filter(Boolean);
  const exp = Number(url.searchParams.get("exp"));
  const sig = url.searchParams.get("sig") || "";
  if (!paths.length || !Number.isFinite(exp) || exp < Date.now() || !sig) return null;
  const cfg = await readPanelConfig();
  const expect = crypto
    .createHmac("sha256", cfg.sessionSecret)
    .update(`openlist-${purpose}\n${paths.join("\n")}\n${exp}`)
    .digest("hex");
  const a = Buffer.from(expect);
  const b = Buffer.from(sig);
  if (a.length !== b.length || !crypto.timingSafeEqual(a, b)) return null;
  return paths;
}

/** Shared streaming handler for signed preview (inline) and download
 * (attachment; folder / multi-path packs a zip) responses. */
async function handleOpenListStream(
  req: http.IncomingMessage,
  res: http.ServerResponse,
  url: URL,
  purpose: "preview" | "download",
): Promise<void> {
  const verb = purpose === "preview" ? "预览" : "下载";
  // Either a signed link or a normal panel session.
  let paths = await verifyOpenListLink(purpose, url);
  if (!paths) {
    try {
      await requireSession(req);
      paths = url.searchParams.getAll("path").filter(Boolean);
    } catch (e: unknown) {
      const err = e as Error & { status?: number };
      sendJson(res, err.status || 401, { error: err.message || "未授权" }, req);
      return;
    }
  }
  try {
    const range = typeof req.headers.range === "string" ? req.headers.range : undefined;
    const file =
      purpose === "preview"
        ? await openlist.openOpenListPreview({ path: paths[0], range })
        : await openlist.openOpenListDownload({ paths, range });
    if (file.status !== 200 && file.status !== 206) {
      file.stream.destroy();
      sendJson(res, file.status >= 400 && file.status < 600 ? file.status : 502, {
        error: `${verb}失败：OpenList 返回 HTTP ${file.status}`,
      }, req);
      return;
    }
    res.writeHead(file.status, file.headers);
    req.on("close", () => file.stream.destroy());
    file.stream.on("error", (e: Error) => {
      logger.warn(`OpenList ${verb}流中断：${e.message}`);
      res.destroy();
    });
    file.stream.pipe(res);
  } catch (e: unknown) {
    const err = e as Error & { status?: number };
    if (!res.headersSent) {
      sendJson(res, err.status || 500, { error: err.message || `${verb}失败` }, req);
    } else {
      res.destroy();
    }
  }
}


/* Panel result files (command output files): signed short-lived
 * download links, same HMAC pattern as OpenList, so the system
 * downloader / share sheet can fetch without the session header. */
const RESULT_LINK_TTL_MS = 30 * 60 * 1000;

async function signResultFileLink(id: string): Promise<string> {
  const cfg = await readPanelConfig();
  const exp = Date.now() + RESULT_LINK_TTL_MS;
  const sig = crypto.createHmac("sha256", cfg.sessionSecret)
    .update(`result-file\n${id}\n${exp}`).digest("hex");
  return `/api/tools/files/download?id=${encodeURIComponent(id)}&exp=${exp}&sig=${sig}`;
}

async function handleResultFileDownload(
  req: http.IncomingMessage, res: http.ServerResponse, url: URL,
): Promise<void> {
  const id = url.searchParams.get("id") || "";
  const exp = Number(url.searchParams.get("exp"));
  const sig = url.searchParams.get("sig") || "";
  let ok = false;
  if (id && Number.isFinite(exp) && exp >= Date.now() && sig) {
    const cfg = await readPanelConfig();
    const expect = crypto.createHmac("sha256", cfg.sessionSecret)
      .update(`result-file\n${id}\n${exp}`).digest("hex");
    const a = Buffer.from(expect), b = Buffer.from(sig);
    ok = a.length === b.length && crypto.timingSafeEqual(a, b);
  }
  if (!ok) {
    try {
      const session = await requireSession(req);
      ok = (await isPanelAdminUser(session.userId)).isOwner;
    } catch { ok = false; }
  }
  const hit = ok ? tools.resolveResultFile(id) : null;
  if (!hit) { sendJson(res, 404, { error: "文件不存在或链接已过期" }, req); return; }
  res.writeHead(200, {
    "Content-Type": "application/octet-stream",
    "Content-Length": String(hit.size),
    "Content-Disposition":
      `attachment; filename*=UTF-8''${encodeURIComponent(hit.name)}`,
    "Cache-Control": "no-store",
  });
  const stream = fs.createReadStream(hit.filePath);
  req.on("close", () => stream.destroy());
  stream.on("error", () => res.destroy());
  stream.pipe(res);
}

// MTProto 探活缓存：主页自动刷新每 10 秒一次，getMe 不必每次都打；
// 手动刷新（?manual=1）强制探活。资源占用则每次请求都现场采样。
let mtprotoCache: { at: number; connected: boolean | null; label: string } | null = null;
async function probeMtproto(force: boolean): Promise<{ connected: boolean | null; label: string }> {
  if (!force && mtprotoCache && Date.now() - mtprotoCache.at < 30_000) {
    return { connected: mtprotoCache.connected, label: mtprotoCache.label };
  }
  let connected: boolean | null = null;
  let label = "未知";
  try {
    const { getGlobalClient } = require("@utils/runtimeManager");
    const client = await getGlobalClient();
    await Promise.race([
      client.getMe(),
      new Promise((_, reject) => setTimeout(() => reject(new Error("timeout")), 3000)),
    ]);
    connected = true;
    label = "✅ 已连接";
  } catch {
    connected = false;
    label = "❌ 探活失败";
  }
  mtprotoCache = { at: Date.now(), connected, label };
  return { connected, label };
}

async function buildStatus(manual = false): Promise<PanelStatusSnapshot> {
  const cfg = await readPanelConfig();
  const ownerId = await getOwnerId();
  const { isBotRunning } = require("./botService");
  const mb = getMenuButtonState();
  const [resources, mtproto, loaded] = await Promise.all([
    sampleSystemResources(),
    probeMtproto(manual),
    help.listLoadedPlugins().catch(() => []),
  ]);
  const pluginCount = loaded.length;
  const builtinCount = loaded.filter((x) => x.isSystem).length;
  const wbNow = Date.now();
  const workbench = (await listWorkbenchTasks(50).catch(() => []))
    .filter((t) => ["queued", "running", "paused"].includes(t.status))
    .map((t) => ({
      id: t.id,
      lane: t.lane,
      label: t.label,
      status: t.status,
      bucket:
        t.status === "running"
          ? "Running"
          : t.status === "queued" && t.nextRunAt && t.nextRunAt > wbNow
            ? "Waiting"
            : t.status === "queued"
              ? "Pending"
              : "Paused",
      nextRunAt: t.nextRunAt || null,
      priority: effectivePriority(t, wbNow),
      needsHuman: !!t.needsHuman,
      error: t.error || "",
    }));
  return {
    enabled: cfg.enabled,
    botConfigured: !!cfg.botToken,
    botRunning: isBotRunning(),
    httpRunning: !!server?.listening,
    publicBaseUrl: cfg.publicBaseUrl,
    bind: `${cfg.bindHost}:${cfg.bindPort}`,
    adminCount: cfg.admins.length + (ownerId ? 1 : 0),
    ownerId,
    version: readDisplayVersion(),
    pluginCount,
    commandCount: listCommands().length,
    builtinCount,
    prefixes: getPrefixes(),
    menuButtonBound: mb.bound,
    menuButtonUrl: mb.url,
    menuButtonError: mb.error,
    displayName: cfg.displayName || "Musegram Panel",
    uptimeSec: Math.floor(process.uptime()),
    botUsername: cfg.botUsername || "",
    mtproto,
    resources,
    workbench,
    workbenchFloodWait: workbenchFloodWaitLeft(),
    tunnelKind: getTunnelStatus().kind,
    fallbackTunnelEnabled: cfg.fallbackTunnelEnabled === true,
  };
}

// --- Self-healing helpers ---

/** Find available port starting from preferred, retrying on EADDRINUSE */
async function findAvailablePort(
  preferredPort: number,
  host: string,
  maxRetries = MAX_PORT_RETRIES,
): Promise<number> {
  for (let attempt = 0; attempt <= maxRetries; attempt++) {
    const port = preferredPort + attempt;
    try {
      await testPort(host, port);
      if (attempt > 0) {
        logger.info(`[panel-http] Auto-selected available port ${port} (tried ${preferredPort})`);
      }
      return port;
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e);
      if (msg.includes("EADDRINUSE") || msg.includes("address already in use")) {
        if (attempt < maxRetries) {
          logger.warn(`[panel-http] Port ${port} in use, trying ${port + 1}...`);
          await sleep(PORT_RETRY_DELAY_MS);
          continue;
        }
      }
      throw e;
    }
  }
  throw new Error(`No available port in range ${preferredPort}-${preferredPort + maxRetries}`);
}

function testPort(host: string, port: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const testServer = http.createServer();
    testServer.once("error", (err) => {
      testServer.close();
      reject(err);
    });
    testServer.once("listening", () => {
      testServer.close(() => resolve());
    });
    testServer.listen(port, host);
  });
}

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

/** Persist tunnel URL to config (fire-and-forget with logging) */
async function persistTunnelUrl(tunnelUrl: string, cfgPort: number): Promise<void> {
  try {
    await updatePanelConfig({ tunnelUrl, publicBaseUrl: tunnelUrl });
    logger.info(`[panel] Tunnel URL persisted: ${tunnelUrl}`);
  } catch (e) {
    logger.error("[panel] Failed to persist tunnel URL", e);
  }
}

/** Robust tunnel start with retries and URL persistence */
export async function startTunnelRobust(port: number): Promise<string | null> {
  // 单次尝试：429 退避与备选隧道由 cloudflareTunnel 内部处理，
  // 不在此秒级重试加重限流。失败返回 null，后台按分钟级退避恢复。
  try {
    const { startTunnel } = require("./cloudflareTunnel");
    const url = await startTunnel(port);
    if (url) { await persistTunnelUrl(url, port); return url; }
    return null;
  } catch (e: unknown) {
    logger.warn(`[panel-tunnel] start failed (background backoff scheduled): ${e instanceof Error ? e.message : String(e)}`);
    return null;
  }
}

/* App-token exchange rate limit: 5 failures / 10 min per IP. */
const appAuthFails = new Map<string, number[]>();
function appAuthRateOk(ip: string): boolean {
  const now = Date.now();
  const arr = (appAuthFails.get(ip) || []).filter((t) => now - t < 600_000);
  appAuthFails.set(ip, arr);
  return arr.length < 5;
}
function appAuthRecordFail(ip: string): void {
  const arr = appAuthFails.get(ip) || [];
  arr.push(Date.now());
  appAuthFails.set(ip, arr);
}

function fallbackGuard(): ApiResult | null {
  if (!isFallbackTunnelActive()) return null;
  return {
    status: 403,
    body: { error: "当前为备选隧道 localhost.run，禁止生成/轮换 App Token 与修改敏感配置；请等待 Cloudflare 隧道恢复，或发 .panel tunnel fallback off 关闭备选隧道" },
  };
}

async function routeApi(
  req: http.IncomingMessage,
  url: URL,
  method: string,
): Promise<ApiResult> {
  const p = url.pathname.replace(/\/+$/, "") || "/";

  // Auth: exchange Telegram initData → session token
  if (method === "POST" && p === "/api/auth/telegram") {
    const body = await parseJsonBody(req);
    const initData = String(body.initData || "");
    const cfg = await readPanelConfig();
    if (!cfg.enabled) return { status: 503, body: { error: "Panel 未启用" } };
    if (!cfg.botToken) {
      return { status: 503, body: { error: "未配置 Bot Token" } };
    }
    const result = validateWebAppInitData(initData, cfg.botToken);
    if (!result.ok) return { status: 401, body: { error: result.error } };
    const gate = await isPanelAdminUser(result.user.userId);
    if (!gate.allowed) {
      return { status: 403, body: { error: "你不是 Panel 管理员" } };
    }
    const token = await issueSessionToken(result.user);
    return {
      status: 200,
      body: {
        token,
        user: {
          id: result.user.userId,
          username: result.user.username,
          firstName: result.user.firstName,
          isOwner: gate.isOwner,
        },
        exp: result.user.exp,
      },
    };
  }

  // Auth: exchange app (APK) pairing token → long-lived session token
  if (method === "POST" && p === "/api/auth/app") {
    const ip = req.socket.remoteAddress || "unknown";
    if (!appAuthRateOk(ip)) {
      return { status: 429, body: { error: "尝试过于频繁，请稍后再试" } };
    }
    const body = await parseJsonBody(req);
    const cfg = await readPanelConfig();
    if (!cfg.enabled) return { status: 503, body: { error: "Panel 未启用" } };
    if (!cfg.appTokenSecret) {
      return { status: 503, body: { error: "App 登录未启用，请先在面板首页生成 Token" } };
    }
    const ok = await verifyAppTokenSecret(String(body.token || ""));
    if (!ok) {
      appAuthRecordFail(ip);
      return { status: 401, body: { error: "Token 无效或已轮换" } };
    }
    const ownerId = await getOwnerId();
    if (!ownerId) return { status: 503, body: { error: "Owner 未知，无法签发会话" } };
    const exp = Date.now() + 30 * 24 * 60 * 60 * 1000;
    const token = await issueSessionToken({
      userId: ownerId,
      username: "app",
      firstName: "Musegram App",
      exp,
    });
    return { status: 200, body: { token, exp } };
  }

  // Public health (no auth) — minimal
  if (method === "GET" && p === "/api/health") {
    const cfg = await readPanelConfig();
    return {
      status: 200,
      body: {
        ok: true,
        enabled: cfg.enabled,
        name: cfg.displayName,
      },
    };
  }

  // Everything else requires session
  const session = await requireSession(req);

  if (method === "GET" && p === "/api/me") {
    const gate = await isPanelAdminUser(session.userId);
    return {
      status: 200,
      body: {
        id: session.userId,
        username: session.username,
        firstName: session.firstName,
        isOwner: gate.isOwner,
        exp: session.exp,
      },
    };
  }

  // ---- App (APK) pairing token: owner only, shown on homepage ----
  if (p === "/api/app-token" && (method === "GET" || method === "POST" || method === "DELETE")) {
    const gate = await isPanelAdminUser(session.userId);
    if (!gate.isOwner) return { status: 403, body: { error: "仅 Owner 可管理 App Token" } };
    if (method === "GET" || method === "POST") {
      const blocked = fallbackGuard();
      if (blocked) return blocked;
    }
    let cfg = await readPanelConfig();
    if (method === "DELETE") {
      cfg = await updatePanelConfig({ appTokenSecret: "", appTokenCreatedAt: 0, sessionSecret: generateSessionSecret() });
      return { status: 200, body: { configured: false } };
    }
    if (method === "POST") {
      cfg = await updatePanelConfig({
        appTokenSecret: generateAppTokenSecret(),
        appTokenCreatedAt: Date.now(),
        sessionSecret: generateSessionSecret(),
      });
    } else if (!cfg.appTokenSecret) {
      cfg = await updatePanelConfig({
        appTokenSecret: generateAppTokenSecret(),
        appTokenCreatedAt: Date.now(),
      });
    }
    return {
      status: 200,
      body: {
        configured: true,
        pairingToken: buildAppPairingToken(cfg.publicBaseUrl, cfg.appTokenSecret),
        publicBaseUrl: cfg.publicBaseUrl,
        createdAt: cfg.appTokenCreatedAt,
      },
    };
  }

  if (method === "GET" && p === "/api/status") {
    return { status: 200, body: await buildStatus(url.searchParams.get("manual") === "1") };
  }

  // ---- Logs: one merged page (level filter + search) ----
  if (method === "GET" && p === "/api/logs") {
    const limit = Number(url.searchParams.get("limit") || 300);
    return {
      status: 200,
      body: readMergedLog({
        limit: Number.isFinite(limit) ? limit : 300,
        level: url.searchParams.get("level") || "ALL",
        query: url.searchParams.get("q") || "",
      }),
    };
  }

  // ---- TPM ----
  if (method === "GET" && p === "/api/tpm/search") {
    const q = url.searchParams.get("q") || "";
    return { status: 200, body: await tpm.tpmSearch(q) };
  }
  if (method === "GET" && p === "/api/tpm/builtin") {
    return { status: 200, body: await tpm.tpmListBuiltin() };
  }
  if (method === "GET" && p === "/api/tpm/installed") {
    const verbose = url.searchParams.get("verbose") === "1";
    return { status: 200, body: await tpm.tpmListInstalled(verbose) };
  }
  if (method === "POST" && p === "/api/tpm/install") {
    const body = await parseJsonBody(req);
    const names = Array.isArray(body.names)
      ? body.names.map(String)
      : body.name
        ? [String(body.name)]
        : [];
    if (!names.length) return { status: 400, body: { error: "缺少 names" } };
    return { status: 200, body: await tpm.tpmInstall(names) };
  }
  if (method === "POST" && p === "/api/tpm/enable") {
    const body = await parseJsonBody(req);
    const names = Array.isArray(body.names)
      ? body.names.map(String)
      : body.name
        ? [String(body.name)]
        : [];
    return { status: 200, body: await tpm.tpmEnable(names) };
  }
  if (method === "POST" && p === "/api/tpm/disable") {
    const body = await parseJsonBody(req);
    const names = Array.isArray(body.names)
      ? body.names.map(String)
      : body.name
        ? [String(body.name)]
        : [];
    return { status: 200, body: await tpm.tpmDisable(names) };
  }
  if (method === "POST" && p === "/api/tpm/uninstall") {
    const body = await parseJsonBody(req);
    const names = Array.isArray(body.names)
      ? body.names.map(String)
      : body.name
        ? [String(body.name)]
        : [];
    if (!names.length) return { status: 400, body: { error: "缺少 names" } };
    return { status: 200, body: await tpm.tpmUninstall(names) };
  }
  if (method === "POST" && p === "/api/tpm/update") {
    return { status: 200, body: await tpm.tpmUpdateAll() };
  }
  if (method === "GET" && p === "/api/tpm/source") {
    return { status: 200, body: await tpm.tpmGetSource() };
  }
  if (method === "POST" && p === "/api/tpm/source") {
    const body = await parseJsonBody(req);
    if (body.action === "remove") {
      await tpm.tpmRemoveSource(
        body.id ? String(body.id) : body.url ? String(body.url) : undefined,
      );
      return { status: 200, body: await tpm.tpmGetSource() };
    }
    if (body.url === null || body.url === "") {
      await tpm.tpmClearSource();
      return { status: 200, body: await tpm.tpmGetSource() };
    }
    await tpm.tpmSetSource(String(body.url || ""));
    return { status: 200, body: await tpm.tpmGetSource() };
  }
  if (method === "GET" && p.startsWith("/api/tpm/source-file/")) {
    const name = decodeURIComponent(p.slice("/api/tpm/source-file/".length));
    return { status: 200, body: await tpm.tpmReadPluginSource(name) };
  }
  // Batch upload: up to 50 files x 2 MB of .ts text in one JSON body.
  if (method === "POST" && p === "/api/tpm/upload/inspect") {
    const body = await parseJsonBody(req, 120 * 1024 * 1024);
    return { status: 200, body: await tpm.tpmInspectUploads(body.files) };
  }
  if (method === "POST" && p === "/api/tpm/upload/install") {
    const body = await parseJsonBody(req, 120 * 1024 * 1024);
    return { status: 200, body: await tpm.tpmInstallUploads(body.files) };
  }

  // ---- OpenList (config in Settings -> 插件配置 -> OpenList) ----
  if (method === "POST" && p === "/api/openlist/test") {
    return { status: 200, body: await openlist.testOpenListConnection() };
  }
  if (method === "GET" && p === "/api/openlist/dirs") {
    return {
      status: 200,
      body: await openlist.listOpenListDirs(url.searchParams.get("path") || undefined),
    };
  }
  if (method === "GET" && p === "/api/openlist/list") {
    return {
      status: 200,
      body: await openlist.listOpenListEntries({
        path: url.searchParams.get("path") || undefined,
        page: url.searchParams.get("page") || undefined,
        perPage: url.searchParams.get("per_page") || undefined,
        refresh: url.searchParams.get("refresh") || undefined,
      }),
    };
  }
  if (method === "GET" && p === "/api/openlist/get") {
    const detail = await openlist.getOpenListEntry(url.searchParams.get("path") || "");
    return {
      status: 200,
      body: {
        ...detail,
        previewUrl: detail.entry.isDir
          ? null
          : await signOpenListLink("preview", [detail.entry.path]),
        // Files download directly; folders pack into a zip.
        downloadUrl: await signOpenListLink("download", [detail.entry.path]),
        downloadName: openlist.openListDownloadName(
          [detail.entry.path],
          detail.entry.isDir,
        ),
      },
    };
  }
  // Issue a signed download link for one file/folder or a multi-select
  // batch (packed server-side into one zip). Session required here;
  // the returned link itself is short-lived and path-bound.
  if (method === "POST" && p === "/api/openlist/download-link") {
    const body = await parseJsonBody(req);
    const paths = openlist.normalizeDownloadPaths(body.paths);
    let singleIsDir = false;
    if (paths.length === 1) {
      const detail = await openlist.getOpenListEntry(paths[0]);
      singleIsDir = detail.entry.isDir;
    }
    return {
      status: 200,
      body: {
        url: await signOpenListLink("download", paths),
        name: openlist.openListDownloadName(paths, singleIsDir),
        count: paths.length,
        packed: paths.length > 1 || singleIsDir,
      },
    };
  }
  if (method === "GET" && p === "/api/openlist/search") {
    return {
      status: 200,
      body: await openlist.searchOpenListEntries({
        parent: url.searchParams.get("parent") || undefined,
        keyword: url.searchParams.get("keyword") || "",
        scope: url.searchParams.get("scope") || undefined,
        page: url.searchParams.get("page") || undefined,
        perPage: url.searchParams.get("per_page") || undefined,
      }),
    };
  }
  if (method === "POST" && p === "/api/openlist/mkdir") {
    const body = await parseJsonBody(req);
    return {
      status: 200,
      body: await openlist.mkdirOpenList({ path: body.path, name: body.name }),
    };
  }
  if (method === "POST" && p === "/api/openlist/rename") {
    const body = await parseJsonBody(req);
    return {
      status: 200,
      body: await openlist.renameOpenList({ path: body.path, name: body.name }),
    };
  }
  if (method === "POST" && p === "/api/openlist/remove") {
    const body = await parseJsonBody(req);
    return {
      status: 200,
      body: await openlist.removeOpenListToTrash({
        dir: body.dir,
        names: body.names,
      }),
    };
  }
  if (method === "POST" && p === "/api/openlist/move") {
    const body = await parseJsonBody(req);
    return {
      status: 200,
      body: await openlist.moveOpenList({
        srcDir: body.srcDir,
        dstDir: body.dstDir,
        names: body.names,
      }),
    };
  }
  if (method === "POST" && p === "/api/openlist/copy") {
    const body = await parseJsonBody(req);
    return {
      status: 200,
      body: await openlist.copyOpenList({
        srcDir: body.srcDir,
        dstDir: body.dstDir,
        names: body.names,
      }),
    };
  }
  if (method === "GET" && p === "/api/openlist/trash") {
    return { status: 200, body: await openlist.listOpenListTrash() };
  }
  if (method === "POST" && p === "/api/openlist/trash/restore") {
    const body = await parseJsonBody(req);
    return {
      status: 200,
      body: await openlist.restoreOpenListTrash(body.id),
    };
  }
  if (method === "POST" && p === "/api/openlist/trash/purge") {
    const body = await parseJsonBody(req);
    return { status: 200, body: await openlist.purgeOpenListTrash(body.id) };
  }
  if (method === "POST" && p === "/api/openlist/trash/empty") {
    return { status: 200, body: await openlist.emptyOpenListTrash() };
  }
  if (method === "PUT" && p === "/api/openlist/upload") {
    const contentLength = Number(req.headers["content-length"]);
    if (!Number.isFinite(contentLength) || contentLength < 0) {
      return { status: 411, body: { error: "缺少文件大小（Content-Length），无法上传" } };
    }
    // Raw file body, streamed straight through to OpenList.
    try {
      return {
        status: 200,
        body: await openlist.uploadToOpenList({
          dirPath: url.searchParams.get("dir") || undefined,
          fileName: url.searchParams.get("name") || "",
          body: req,
          contentLength,
        }),
      };
    } catch (e) {
      // Drain whatever the client is still sending (bounded) so the
      // specific failure reason reaches the panel instead of a reset.
      await Promise.race([
        new Promise<void>((resolve) => {
          req.once("end", resolve);
          req.once("error", resolve);
          req.resume();
        }),
        new Promise<void>((resolve) => setTimeout(resolve, 3000)),
      ]);
      throw e;
    }
  }

  // ---- Help / plugins ----
  if (method === "GET" && p === "/api/help") {
    return { status: 200, body: await help.helpOverview() };
  }
  if (method === "GET" && p === "/api/help/all") {
    return { status: 200, body: await help.helpAll() };
  }
  if (method === "POST" && p === "/api/help/run") {
    // Running commands acts as the owner account: owner only, panel
    // admins are not enough. Session itself comes from initData sign-in.
    const gate = await isPanelAdminUser(session.userId);
    if (!gate.isOwner) {
      return { status: 403, body: { error: "仅主人可从面板运行指令" } };
    }
    const body = await parseJsonBody(req);
    try {
      const out = await help.runHelpCommand({
        command: String(body.command || ""),
        args: body.args != null ? String(body.args) : "",
        confirm: body.confirm === true,
      });
      const files = await tools.collectResultFiles(out.messageId).catch(() => []);
      return { status: 200, body: { ...out, files } };
    } catch (e) {
      return {
        status: 400,
        body: { error: e instanceof Error ? e.message : String(e) },
      };
    }
  }
  if (method === "GET" && p.startsWith("/api/help/")) {
    const command = decodeURIComponent(p.slice("/api/help/".length));
    const detail = await help.helpCommandDetail(command);
    if (!detail) return { status: 404, body: { error: "未找到命令" } };
    return { status: 200, body: detail };
  }
  if (method === "GET" && p === "/api/plugins") {
    return { status: 200, body: { items: await help.listLoadedPlugins() } };
  }


  // ---- Plugin tools (speedtest/ssh/sub/sunremove visual UIs): owner only ----
  if (p.startsWith("/api/tools/")) {
    const gate = await isPanelAdminUser(session.userId);
    if (!gate.isOwner) {
      return { status: 403, body: { error: "仅主人可使用插件工具" } };
    }
    // Uninstalled plugin = no tool API (same rule as settings visibility:
    // not installed, not shown, not reachable). entities/files are generic
    // owner-only result-file helpers, not tied to one plugin.
    const toolPlugin = p.split("/")[3] || "";
    if (["speedtest", "ssh", "sub", "sunremove"].includes(toolPlugin)) {
      const loaded = new Set((await help.listLoadedPlugins()).map((x) => x.name));
      if (!loaded.has(toolPlugin)) {
        return { status: 404, body: { error: `插件 ${toolPlugin} 未安装` } };
      }
    }
    try {
      if (method === "GET" && p === "/api/tools/speedtest/status") {
        return { status: 200, body: await tools.speedtestStatus() };
      }
      if (method === "GET" && p === "/api/tools/ssh/status") {
        return { status: 200, body: await tools.sshStatus() };
      }
      if (method === "POST" && p === "/api/tools/ssh/passwd") {
        const blocked = fallbackGuard();
        if (blocked) return blocked;
        const body = await parseJsonBody(req);
        return { status: 200, body: await tools.sshChangePassword(String(body.password || "")) };
      }
      if (method === "GET" && p === "/api/tools/sub/status") {
        return { status: 200, body: await tools.subStatus() };
      }
      if (method === "POST" && p === "/api/tools/sub/restore") {
        const chunks: Buffer[] = [];
        let total = 0;
        for await (const chunk of req) {
          const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
          total += buf.length;
          if (total > 512 * 1024 * 1024) throw new Error("备份文件过大（上限 512MB）");
          chunks.push(buf);
        }
        return { status: 200, body: await tools.subRestore(Buffer.concat(chunks)) };
      }
      if (method === "GET" && p === "/api/tools/entities") {
        return { status: 200, body: await tools.listDialogEntities(url.searchParams.get("kind") || "chats") };
      }
      if (method === "GET" && p === "/api/tools/sunremove/groups") {
        return { status: 200, body: await tools.sunremoveGroups() };
      }
      if (method === "GET" && p === "/api/tools/sunremove/preview") {
        return { status: 200, body: await tools.sunremovePreview(url.searchParams.get("chatId") || "") };
      }
      if (method === "POST" && p === "/api/tools/sunremove/run") {
        const body = await parseJsonBody(req);
        return { status: 200, body: await tools.sunremoveRun(String(body.chatId || "")) };
      }
      if (method === "POST" && p === "/api/tools/files/link") {
        const body = await parseJsonBody(req);
        const hit = tools.resolveResultFile(String(body.id || ""));
        if (!hit) return { status: 404, body: { error: "文件不存在" } };
        return { status: 200, body: { url: await signResultFileLink(String(body.id)), name: hit.name } };
      }
      if (method === "POST" && p === "/api/tools/files/delete") {
        const body = await parseJsonBody(req);
        if (!tools.deleteResultFile(String(body.id || ""))) {
          return { status: 404, body: { error: "文件不存在" } };
        }
        return { status: 200, body: { ok: true } };
      }
      if (method === "POST" && p === "/api/tools/run") {
        const body = await parseJsonBody(req);
        const command = String(body.command || "");
        if (!["speedtest", "st", "ssh", "sub"].includes(command)) {
          return { status: 400, body: { error: "不支持的插件指令" } };
        }
        const runPlugin = command === "st" ? "speedtest" : command;
        const loadedForRun = new Set((await help.listLoadedPlugins()).map((x) => x.name));
        if (!loadedForRun.has(runPlugin)) {
          return { status: 404, body: { error: `插件 ${runPlugin} 未安装` } };
        }
        const out = await help.runHelpCommand({
          command,
          args: body.args != null ? String(body.args) : "",
          confirm: body.confirm === true,
          timeoutMs: 600_000,
        });
        const files = await tools.collectResultFiles(out.messageId).catch(() => []);
        return { status: 200, body: { ...out, files } };
      }
      return { status: 404, body: { error: "未找到工具接口" } };
    } catch (e) {
      return { status: 400, body: { error: e instanceof Error ? e.message : String(e) } };
    }
  }

  // ---- Settings hooks ----
  if (method === "GET" && p === "/api/settings") {
    // Show only settings for plugins that are currently loaded/installed.
    // Plugin adapters are already registered via registerPluginPanelAdapters()
    // during ensurePanelProviders(), so listPanelSettingsProviders() already
    // includes them. DO NOT also add getPluginPanelAdapters() here — that
    // would duplicate every plugin adapter entry.
    const loadedPlugins = await help.listLoadedPlugins();
    const loadedPluginNames = new Set(loadedPlugins.map(p => p.name));
    
    const builtinProviders = listPanelSettingsProviders();
    const allProviders = [...builtinProviders];
    
    const list = allProviders
      .filter((x) => isSettingsProviderVisible(x, loadedPluginNames))
      .map((x) => ({
        id: x.id,
        title: x.title,
        description: x.description,
        category: x.category || "其他",
      }));
    return { status: 200, body: { items: list } };
  }
  if (method === "GET" && p.startsWith("/api/settings/")) {
    const id = decodeURIComponent(p.slice("/api/settings/".length));
    if (!(await visibleSettingsProvider(id))) {
      return { status: 404, body: { error: `未找到设置提供者: ${id}` } };
    }
    return { status: 200, body: await getProviderSnapshot(id) };
  }
  if (method === "PUT" && p.startsWith("/api/settings/")) {
    const blocked = fallbackGuard();
    if (blocked) return blocked;
    const id = decodeURIComponent(p.slice("/api/settings/".length));
    if (!(await visibleSettingsProvider(id))) {
      return { status: 404, body: { error: `未找到设置提供者: ${id}` } };
    }
    const body = await parseJsonBody(req);
    const values = await applyProviderValues(id, body);
    return { status: 200, body: { ok: true, values } };
  }

  // ---- Admins (owner-preferred; any panel admin can list) ----
  if (method === "GET" && p === "/api/admins") {
    const ownerId = await getOwnerId();
    const admins = await listPanelAdmins();
    return {
      status: 200,
      body: {
        ownerId,
        admins,
      },
    };
  }
  if (method === "POST" && p === "/api/admins") {
    const blocked = fallbackGuard();
    if (blocked) return blocked;
    const gate = await isPanelAdminUser(session.userId);
    if (!gate.isOwner) {
      return { status: 403, body: { error: "仅 owner 可添加管理员" } };
    }
    const body = await parseJsonBody(req);
    const userId = Number(body.userId);
    const admins = await addPanelAdmin(userId, body.note ? String(body.note) : undefined);
    return { status: 200, body: { admins } };
  }
  if (method === "DELETE" && p.startsWith("/api/admins/")) {
    const blocked = fallbackGuard();
    if (blocked) return blocked;
    const gate = await isPanelAdminUser(session.userId);
    if (!gate.isOwner) {
      return { status: 403, body: { error: "仅 owner 可删除管理员" } };
    }
    const userId = Number(decodeURIComponent(p.slice("/api/admins/".length)));
    const admins = await removePanelAdmin(userId);
    return { status: 200, body: { admins } };
  }

  // ---- Panel config (owner) ----
  if (method === "GET" && p === "/api/config") {
    const cfg = await readPanelConfig();
    const { isTunnelRunning, getTunnelUrl } = require("./cloudflareTunnel");
    return {
      status: 200,
      body: {
        enabled: cfg.enabled,
        botToken: maskToken(cfg.botToken),
        publicBaseUrl: cfg.publicBaseUrl,
        bindHost: cfg.bindHost,
        bindPort: cfg.bindPort,
        displayName: cfg.displayName,
        adminCount: cfg.admins.length,
        updatedAt: cfg.updatedAt,
        tunnelMode: cfg.tunnelMode,
        tunnelUrl: cfg.tunnelUrl,
        tunnelRunning: isTunnelRunning(),
        tunnelCurrentUrl: getTunnelUrl(),
        tunnelKind: getTunnelStatus().kind,
        fallbackTunnelEnabled: cfg.fallbackTunnelEnabled === true,
      },
    };
  }
  if (method === "PUT" && p === "/api/config") {
    const gate = await isPanelAdminUser(session.userId);
    if (!gate.isOwner) {
      return { status: 403, body: { error: "仅 owner 可修改 panel 配置" } };
    }
    const body = await parseJsonBody(req);
    if (isFallbackTunnelActive()) {
      const keys = Object.keys(body);
      const onlyDisableFallback = keys.length === 1 && keys[0] === "fallbackTunnelEnabled" && body.fallbackTunnelEnabled === false;
      if (!onlyDisableFallback) {
        const blocked = fallbackGuard();
        if (blocked) return blocked;
      }
    }
    if (typeof body.botToken === "string" && body.botToken.includes("••••")) {
      delete body.botToken;
    }
    const cfg = await updatePanelConfig(
      body as Parameters<typeof updatePanelConfig>[0],
    );
    const { applyPanelRuntimeFromConfig } = require("./controller");
    await applyPanelRuntimeFromConfig();
    const { isTunnelRunning, getTunnelUrl } = require("./cloudflareTunnel");
    return {
      status: 200,
      body: {
        enabled: cfg.enabled,
        botToken: maskToken(cfg.botToken),
        publicBaseUrl: cfg.publicBaseUrl,
        bindHost: cfg.bindHost,
        bindPort: cfg.bindPort,
        displayName: cfg.displayName,
        tunnelMode: cfg.tunnelMode,
        tunnelUrl: cfg.tunnelUrl,
        tunnelRunning: isTunnelRunning(),
        tunnelCurrentUrl: getTunnelUrl(),
        tunnelKind: getTunnelStatus().kind,
        fallbackTunnelEnabled: cfg.fallbackTunnelEnabled === true,
      },
    };
  }

  return {
    status: 404,
    body: { error: `未知 API: ${method} ${p}`, user: session.userId },
  };
}

function safeJoin(base: string, rel: string): string | null {
  const target = path.normalize(path.join(base, rel));
  if (!target.startsWith(path.normalize(base + path.sep)) && target !== path.normalize(base)) {
    return null;
  }
  return target;
}

const GZIP_EXTS = new Set([".html", ".js", ".css"]);
const gzipCache = new Map<
  string,
  { mtimeMs: number; size: number; buf: Buffer }
>();

function acceptsGzip(req?: http.IncomingMessage): boolean {
  const header = req?.headers["accept-encoding"];
  if (!header) return false;
  for (const part of header.split(",")) {
    const [token, ...params] = part.trim().split(";");
    if (token.trim().toLowerCase() !== "gzip") continue;
    const q = params
      .map((x) => x.trim())
      .find((x) => x.toLowerCase().startsWith("q="));
    return !q || Number(q.slice(2)) > 0;
  }
  return false;
}

/* Shell cache-busting: index.html is rendered per request with the
 * current version + content hash injected into app.js/styles.css
 * references, and served no-store so no client (browser, Telegram
 * webview, APK optimistic cache) can stick to a stale shell. sw.js
 * is likewise no-store so a new service worker is always picked up.
 * Other shell assets carry a strong content-hash ETag and must
 * revalidate (no-cache); a changed file can never answer 304. */
function shellAssetTag(name: string): string {
  try {
    const { sha } = fileSha256(path.join(WEBAPP_DIR, name));
    return `${readDisplayVersion()}-${sha.slice(0, 12)}`;
  } catch {
    return readDisplayVersion();
  }
}

function renderIndexHtml(): Buffer {
  const raw = fs.readFileSync(path.join(WEBAPP_DIR, "index.html"), "utf8");
  const appTag = shellAssetTag("app.js");
  const cssTag = shellAssetTag("styles.css");
  const shellSig = [
    readDisplayVersion(),
    fileSha256(path.join(WEBAPP_DIR, "app.js")).sha,
    fileSha256(path.join(WEBAPP_DIR, "styles.css")).sha,
  ].join("|");
  const html = raw
    .replace(/app\.js\?v=[^"']*/g, `app.js?v=${appTag}`)
    .replace(/styles\.css\?v=[^"']*/g, `styles.css?v=${cssTag}`)
    .replace(
      "</head>",
      `<meta name="mg-shell" content="${shellSig}" />\n</head>`
    );
  return Buffer.from(html, "utf8");
}

function sendStaticFile(
  res: http.ServerResponse,
  req: http.IncomingMessage | undefined,
  filePath: string,
  ext: string,
): void {
  const stat = fs.statSync(filePath);
  const type = MIME[ext] || "application/octet-stream";
  const base = path.basename(filePath);
  const noStore = base === "index.html" || base === "sw.js";
  const headers: Record<string, string> = {
    "Content-Type": type,
    "Cache-Control": noStore
      ? "no-store, no-cache, must-revalidate"
      : "no-cache, must-revalidate",
  };
  const body: Buffer | null =
    base === "index.html" ? renderIndexHtml() : null;
  const etag = `"${
    body
      ? crypto.createHash("sha256").update(body).digest("hex").slice(0, 32)
      : fileSha256(filePath).sha.slice(0, 32)
  }"`;
  headers.ETag = etag;
  const inm = req?.headers["if-none-match"];
  if (inm && inm.split(",").some((t) => t.trim() === etag || t.trim() === "*")) {
    res.writeHead(304, headers);
    res.end();
    return;
  }
  if (!GZIP_EXTS.has(ext)) {
    const buf = body ?? fs.readFileSync(filePath);
    res.writeHead(200, { ...headers, "Content-Length": String(buf.length) });
    res.end(buf);
    return;
  }
  headers.Vary = "Accept-Encoding";
  if (!acceptsGzip(req) || (body ? body.length : stat.size) <= 1024) {
    const buf = body ?? fs.readFileSync(filePath);
    res.writeHead(200, { ...headers, "Content-Length": String(buf.length) });
    res.end(buf);
    return;
  }
  const gzKey = body ? `${filePath}#${etag}` : filePath;
  const cached = gzipCache.get(gzKey);
  const sendGz = (buf: Buffer) => {
    res.writeHead(200, {
      ...headers,
      "Content-Encoding": "gzip",
      "Content-Length": String(buf.length),
    });
    res.end(buf);
  };
  if (cached && cached.mtimeMs === stat.mtimeMs && cached.size === (body ? body.length : stat.size)) {
    sendGz(cached.buf);
    return;
  }
  const raw = body ?? fs.readFileSync(filePath);
  zlib.gzip(raw, (err, buf) => {
    if (err) {
      res.writeHead(200, { ...headers, "Content-Length": String(raw.length) });
      res.end(raw);
      return;
    }
    gzipCache.set(gzKey, { mtimeMs: stat.mtimeMs, size: raw.length, buf });
    sendGz(buf);
  });
}

/* ===== App optimistic-cache manifest =====
 * The Android app caches the panel shell (index/app.js/styles/logo)
 * locally and opens from cache instantly. On each launch it fetches
 * this manifest in the background (If-None-Match -> 304 when nothing
 * changed) and downloads only files whose sha256 differs. Public like
 * the static files themselves; contains no secrets. */
const APP_MANIFEST_FILES = ["index.html", "app.js", "styles.css"];
const shaCache = new Map<string, { mtimeMs: number; size: number; sha: string }>();

function fileSha256(filePath: string): { size: number; sha: string } {
  const stat = fs.statSync(filePath);
  const hit = shaCache.get(filePath);
  if (hit && hit.mtimeMs === stat.mtimeMs && hit.size === stat.size) {
    return { size: stat.size, sha: hit.sha };
  }
  const sha = crypto
    .createHash("sha256")
    .update(fs.readFileSync(filePath))
    .digest("hex");
  shaCache.set(filePath, { mtimeMs: stat.mtimeMs, size: stat.size, sha });
  return { size: stat.size, sha };
}

function serveAppManifest(
  res: http.ServerResponse,
  req?: http.IncomingMessage,
): void {
  const files: { path: string; size: number; sha256: string }[] = [];
  for (const name of APP_MANIFEST_FILES) {
    const fp = path.join(WEBAPP_DIR, name);
    if (!fs.existsSync(fp)) continue;
    if (name === "index.html") {
      // APK downloads the rendered index; manifest sha must match
      // the served bytes or revalidation would loop forever.
      const rendered = renderIndexHtml();
      files.push({
        path: `/${name}`,
        size: rendered.length,
        sha256: crypto.createHash("sha256").update(rendered).digest("hex"),
      });
      continue;
    }
    const { size, sha } = fileSha256(fp);
    files.push({ path: `/${name}`, size, sha256: sha });
  }
  for (const cand of ["logo-circle.png", "musegram.png"]) {
    const fp = path.join(process.cwd(), cand);
    if (fs.existsSync(fp)) {
      const { size, sha } = fileSha256(fp);
      files.push({ path: "/logo-circle.png", size, sha256: sha });
      break;
    }
  }
  const version = readDisplayVersion();
  const etag = `"${crypto
    .createHash("sha256")
    .update(version + files.map((f) => f.path + f.sha256).join(""))
    .digest("hex")
    .slice(0, 32)}"`;
  const headers: Record<string, string> = {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "no-store, no-cache, must-revalidate",
    ETag: etag,
  };
  const inm = req?.headers["if-none-match"];
  if (inm && inm.split(",").some((t) => t.trim() === etag || t.trim() === "*")) {
    res.writeHead(304, headers);
    res.end();
    return;
  }
  const data = JSON.stringify({ version, files });
  res.writeHead(200, { ...headers, "Content-Length": String(Buffer.byteLength(data)) });
  res.end(req?.method === "HEAD" ? undefined : data);
}

function serveStatic(
  res: http.ServerResponse,
  reqPath: string,
  req?: http.IncomingMessage,
): void {
  let rel = reqPath === "/" ? "/index.html" : reqPath;
  // logo convenience
  if (rel === "/logo.png" || rel === "/logo-circle.png") {
    const candidates = [
      path.join(process.cwd(), "logo-circle.png"),
      path.join(process.cwd(), "musegram.png"),
    ];
    for (const c of candidates) {
      if (fs.existsSync(c)) {
        const buf = fs.readFileSync(c);
        res.writeHead(200, {
          "Content-Type": "image/png",
          "Cache-Control": "public, max-age=3600",
        });
        res.end(buf);
        return;
      }
    }
  }

  const filePath = safeJoin(WEBAPP_DIR, rel.replace(/^\//, ""));
  if (!filePath || !fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
    // API 永不走 SPA 兜底，必须回 JSON
    if (rel === "/api" || rel.startsWith("/api/")) {
      sendJson(res, 404, { error: `未知 API: ${rel}` }, req);
      return;
    }
    // SPA fallback
    const index = path.join(WEBAPP_DIR, "index.html");
    if (fs.existsSync(index)) {
      sendStaticFile(res, req, index, ".html");
      return;
    }
    sendText(res, 404, "Not Found");
    return;
  }
  const ext = path.extname(filePath).toLowerCase();
  sendStaticFile(res, req, filePath, ext);
}

async function handleTpmUpdateStream(
  req: http.IncomingMessage,
  res: http.ServerResponse,
): Promise<void> {
  try {
    await requireSession(req);
  } catch (e: unknown) {
    const err = e as Error & { status?: number };
    sendJson(res, err.status || 401, { error: err.message || "未授权" }, req);
    return;
  }

  const { tpmUpdateEmitter, TPM_UPDATE_EVENT } = tpm;
  res.writeHead(200, {
    "Content-Type": "text/event-stream; charset=utf-8",
    "Cache-Control": "no-cache, no-transform",
    Connection: "keep-alive",
    ...corsHeaders(req),
  });
  res.write("event: connected\ndata: {}\n\n");

  const onProgress = (data: unknown) => {
    try {
      res.write(`event: progress\ndata: ${JSON.stringify(data)}\n\n`);
    } catch {
      /* ignore */
    }
  };
  tpmUpdateEmitter.on(TPM_UPDATE_EVENT, onProgress);

  const cleanup = () => {
    tpmUpdateEmitter.off(TPM_UPDATE_EVENT, onProgress);
  };
  req.on("close", cleanup);

  try {
    await tpm.tpmUpdateAll();
    cleanup();
    try {
      res.write("event: done\ndata: {}\n\n");
      res.end();
    } catch {
      /* ignore */
    }
  } catch (err: unknown) {
    cleanup();
    const message = err instanceof Error ? err.message : String(err);
    try {
      res.write(`event: error\ndata: ${JSON.stringify({ error: message })}\n\n`);
      res.end();
    } catch {
      /* ignore */
    }
  }
}

async function handler(
  req: http.IncomingMessage,
  res: http.ServerResponse,
): Promise<void> {
  try {
    const host = req.headers.host || "localhost";
    const url = new URL(req.url || "/", `http://${host}`);
    const method = (req.method || "GET").toUpperCase();

    if (method === "OPTIONS") {
      res.writeHead(204, corsHeaders(req));
      res.end();
      return;
    }

    if (url.pathname === "/api" || url.pathname.startsWith("/api/")) {
      // SSE endpoint — handles its own response
      if (method === "GET" && url.pathname === "/api/tpm/update/stream") {
        await handleTpmUpdateStream(req, res);
        return;
      }
      // OpenList preview/download streams — handle their own
      // responses (Range, attachment, zip packing).
      if (
        method === "GET" &&
        (url.pathname === "/api/openlist/preview" ||
          url.pathname === "/api/openlist/download")
      ) {
        await handleOpenListStream(
          req,
          res,
          url,
          url.pathname.endsWith("/download") ? "download" : "preview",
        );
        return;
      }
      if (method === "GET" && url.pathname === "/api/tools/files/download") {
        await handleResultFileDownload(req, res, url);
        return;
      }
      const apiT0 = Date.now();
      try {
        const result = await routeApi(req, url, method);
        // 面板操作留痕：写操作与失败必记（方法/路径/状态/耗时，不记请求体与密钥）；
        // GET 轮询不记，避免刷屏挤掉关键日志。
        if (method !== "GET" || result.status >= 400) {
          const line = `[PANEL] ${method} ${url.pathname} -> ${result.status} (${Date.now() - apiT0}ms)`;
          if (result.status >= 500) logger.error(line);
          else if (result.status >= 400) logger.warn(line);
          else logger.info(line);
        }
        sendJson(res, result.status, result.body, req);
      } catch (e: unknown) {
        const err = e as Error & { status?: number };
        const status = err.status || 500;
        logger.error(
          `[PANEL] ${method} ${url.pathname} -> ${status} (${Date.now() - apiT0}ms) 失败:`,
          e
        );
        sendJson(res, status, {
          error: err.message || "internal error",
        }, req);
      }
      return;
    }

    if ((method === "GET" || method === "HEAD") && url.pathname === "/app-manifest.json") {
      serveAppManifest(res, req);
      return;
    }

    serveStatic(res, url.pathname, req);
  } catch (e: unknown) {
    logger.error("[panel-http] handler error", e);
    try {
      sendJson(res, 500, {
        error: e instanceof Error ? e.message : "internal error",
      }, req);
    } catch {
      res.end();
    }
  }
}

export function isHttpRunning(): boolean {
  return !!(server && server.listening);
}

export function getHttpMeta(): { host: string; port: number } | null {
  return runningMeta;
}

export async function startHttpServer(
  host: string,
  port: number,
): Promise<void> {
  if (server && server.listening && runningMeta?.host === host && runningMeta?.port === port) {
    return; // already serving on the same bind: keep connections alive
  }
  if (server) {
    await stopHttpServer();
  }
  
  // Self-healing: auto-retry on EADDRINUSE (port conflict)
  let currentPort = port;
  for (let attempt = 1; attempt <= MAX_PORT_RETRIES; attempt++) {
    try {
      await new Promise<void>((resolve, reject) => {
        const s = http.createServer((req, res) => {
          void handler(req, res);
        });
        s.once("error", reject);
        s.listen(currentPort, host, () => {
          server = s;
          runningMeta = { host, port: currentPort };
          logger.info(`[panel-http] listening on http://${host}:${currentPort}`);
          openlist.startOpenListTrashAutoPurge();
          resolve();
        });
      });
      if (currentPort !== port) {
        // Do not persist a drifted port: a reverse proxy (manual domain
        // mode) points at the configured port, and persisting the drift
        // breaks it permanently. Next start retries the configured port.
        logger.warn(`[panel-http] Auto-selected alternative port ${currentPort} (original ${port} was in use); not persisting drifted port`);
      }
      return;
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e);
      const isAddrInUse = msg.includes("EADDRINUSE") || msg.includes("address already in use");
      
      if (isAddrInUse && attempt < MAX_PORT_RETRIES) {
        // Restart overlap: the old process may still hold the configured
        // port for a few seconds. Retry the same port first; only drift
        // after ~5s so a reverse proxy on the configured port keeps working.
        logger.warn(`[panel-http] Port ${currentPort} in use, retrying (${attempt}/${MAX_PORT_RETRIES})...`);
        await new Promise(r => setTimeout(r, PORT_RETRY_DELAY_MS));
        if (attempt >= 10) currentPort = port + (attempt - 9);
        continue;
      }
      throw e;
    }
  }
  
  throw new Error(`Failed to start HTTP server after ${MAX_PORT_RETRIES} port retries`);
}

export async function stopHttpServer(): Promise<void> {
  const s = server;
  server = null;
  runningMeta = null;
  if (!s) return;
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => {
      s.closeAllConnections?.();
      resolve();
    }, 2000);
    timer.unref?.();
    s.close(() => {
      clearTimeout(timer);
      resolve();
    });
  });
  logger.info("[panel-http] stopped");
}
