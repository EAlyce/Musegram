/**
 * Musegram Panel — OpenList config + upload service.
 *
 * Config lives in assets/panel/openlist.json (gitignored, file 600):
 * base URL / username / password / token / default path. Credentials
 * are only ever entered by the user in the panel settings page; they
 * are masked in every API response and never written to the repo.
 *
 * OpenList API used here:
 *   POST /api/auth/login  {username, password} -> data.token
 *   GET  /api/me          Authorization: <token>
 *   POST /api/fs/list     {path, page, per_page} -> data.content[]
 *   PUT  /api/fs/put      Authorization + File-Path headers, raw body
 *   POST /api/fs/mkdir    {path}
 *   POST /api/fs/rename   {path, name}
 *   POST /api/fs/move     {src_dir, dst_dir, names[]}
 *   POST /api/fs/copy     {src_dir, dst_dir, names[]}
 *   POST /api/fs/remove   {dir, names[]}
 *
 * Deletes go to a per-mount trash directory (.musegram-trash) by
 * default; trash records live in assets/panel/openlist-trash.json
 * (600) and expire after trashRetentionDays (default 30).
 * A directly filled Token skips the login step.
 *
 * Local direct mode (default "auto"): when an OpenList service runs on
 * the same host, Musegram (already root there) reads its data directory
 * config + the static admin token from its sqlite DB and talks to
 * 127.0.0.1 directly — no address/username/password to fill, and no
 * login round-trip (which 2FA would block anyway). Hosts without a
 * local OpenList fall back to the manual config below.
 */

import fs from "fs";
import path from "path";
import crypto from "crypto";
import axios from "axios";
import type { Readable } from "stream";
import { openStore, type Store } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { logger } from "@utils/logger";

export type OpenListConnectionMode = "auto" | "local" | "manual";

export interface OpenListConfig {
  /** auto = local service first, manual fallback; local/manual force one. */
  connectionMode: OpenListConnectionMode;
  baseUrl: string;
  username: string;
  password: string;
  token: string;
  defaultPath: string;
  /** Seconds; login / test / list only. Upload bodies are not timed out. */
  timeoutSec: number;
  /** Delete moves items into the per-mount trash directory first. */
  trashEnabled: boolean;
  /** Days a trashed item is kept before automatic purge (1-365). */
  trashRetentionDays: number;
  /** Set on the resolved (effective) config only; never persisted. */
  authSource?: "local" | "manual";
}

export const OPENLIST_DEFAULTS: OpenListConfig = {
  connectionMode: "auto",
  baseUrl: "",
  username: "",
  password: "",
  token: "",
  defaultPath: "/",
  timeoutSec: 120,
  trashEnabled: true,
  trashRetentionDays: 30,
};

export const OPENLIST_LIMITS = {
  baseUrlMaxLength: 500,
  usernameMaxLength: 200,
  secretMaxLength: 2000,
  pathMaxLength: 500,
  timeoutMinSec: 5,
  timeoutMaxSec: 3600,
  trashRetentionMinDays: 1,
  trashRetentionMaxDays: 365,
} as const;

let db: Store<OpenListConfig> | null = null;
let dbPromise: Promise<Store<OpenListConfig>> | null = null;

function configPath(): string {
  return path.join(createDirectoryInAssets("panel"), "openlist.json");
}

function tightenPermissions(file: string): void {
  try {
    fs.chmodSync(path.dirname(file), 0o700);
  } catch {
    /* ignore */
  }
  // lowdb store persists "<name>.json" as "<name>.jsonl"; lock both.
  for (const candidate of [file, file.endsWith(".json") ? file + "l" : file]) {
    try {
      if (fs.existsSync(candidate)) fs.chmodSync(candidate, 0o600);
    } catch {
      /* ignore */
    }
  }
}

async function getDb(): Promise<Store<OpenListConfig>> {
  if (db) return db;
  if (!dbPromise) {
    dbPromise = (async () => {
      const instance = await openStore<OpenListConfig>(configPath(), {
        ...OPENLIST_DEFAULTS,
      });
      let dirty = false;
      const data = instance.data as unknown as Record<string, unknown>;
      for (const [k, v] of Object.entries(OPENLIST_DEFAULTS)) {
        if (data[k] === undefined) {
          data[k] = v;
          dirty = true;
        }
      }
      if (dirty) await instance.write();
      tightenPermissions(configPath());
      db = instance;
      return instance;
    })();
  }
  return dbPromise;
}

/** Normalize a user-entered OpenList directory: leading /, no . or .. */
export function normalizeOpenListPath(raw: unknown): string {
  const text = String(raw ?? "").trim().slice(0, OPENLIST_LIMITS.pathMaxLength);
  const parts = text
    .split("/")
    .map((p) => p.trim())
    .filter((p) => p && p !== "." && p !== "..");
  return "/" + parts.join("/");
}

function normalizeBaseUrl(raw: unknown): string {
  return String(raw ?? "")
    .trim()
    .slice(0, OPENLIST_LIMITS.baseUrlMaxLength)
    .replace(/\/+$/, "");
}

function clampTimeout(raw: unknown): number {
  let n = typeof raw === "number" ? raw : Number(raw);
  if (!Number.isFinite(n)) n = OPENLIST_DEFAULTS.timeoutSec;
  return Math.min(
    OPENLIST_LIMITS.timeoutMaxSec,
    Math.max(OPENLIST_LIMITS.timeoutMinSec, Math.round(n)),
  );
}

function clampTrashRetention(raw: unknown): number {
  let n = typeof raw === "number" ? raw : Number(raw);
  if (!Number.isFinite(n)) n = OPENLIST_DEFAULTS.trashRetentionDays;
  return Math.min(
    OPENLIST_LIMITS.trashRetentionMaxDays,
    Math.max(OPENLIST_LIMITS.trashRetentionMinDays, Math.round(n)),
  );
}

export async function readOpenListConfig(): Promise<OpenListConfig> {
  const instance = await getDb();
  const cfg = { ...OPENLIST_DEFAULTS, ...instance.data };
  cfg.connectionMode =
    cfg.connectionMode === "local" || cfg.connectionMode === "manual"
      ? cfg.connectionMode
      : "auto";
  cfg.baseUrl = normalizeBaseUrl(cfg.baseUrl);
  cfg.defaultPath = normalizeOpenListPath(cfg.defaultPath || "/");
  cfg.timeoutSec = clampTimeout(cfg.timeoutSec);
  cfg.trashEnabled = cfg.trashEnabled !== false;
  cfg.trashRetentionDays = clampTrashRetention(cfg.trashRetentionDays);
  return cfg;
}

export async function updateOpenListConfig(
  patch: Record<string, unknown>,
): Promise<OpenListConfig> {
  const instance = await getDb();
  const next: OpenListConfig = { ...OPENLIST_DEFAULTS, ...instance.data };
  if (
    patch.connectionMode === "auto" ||
    patch.connectionMode === "local" ||
    patch.connectionMode === "manual"
  ) {
    next.connectionMode = patch.connectionMode;
  }
  if (typeof patch.baseUrl === "string") next.baseUrl = normalizeBaseUrl(patch.baseUrl);
  if (typeof patch.username === "string") {
    next.username = patch.username.trim().slice(0, OPENLIST_LIMITS.usernameMaxLength);
  }
  // Masked placeholders never overwrite the stored secret (the settings
  // registry already strips them; this is the second line of defence).
  if (typeof patch.password === "string" && !patch.password.includes("••••")) {
    next.password = patch.password.slice(0, OPENLIST_LIMITS.secretMaxLength);
  }
  if (typeof patch.token === "string" && !patch.token.includes("••••")) {
    next.token = patch.token.trim().slice(0, OPENLIST_LIMITS.secretMaxLength);
  }
  if (typeof patch.defaultPath === "string") {
    next.defaultPath = normalizeOpenListPath(patch.defaultPath);
  }
  if (patch.timeoutSec !== undefined) next.timeoutSec = clampTimeout(patch.timeoutSec);
  if (typeof patch.trashEnabled === "boolean") next.trashEnabled = patch.trashEnabled;
  if (patch.trashRetentionDays !== undefined) {
    next.trashRetentionDays = clampTrashRetention(patch.trashRetentionDays);
  }
  instance.data = next;
  await instance.write();
  tightenPermissions(configPath());
  loginCache = null;
  return readOpenListConfig();
}

/** Values for the settings page: secrets masked, never echoed back. */
export async function openListSettingsValues(): Promise<Record<string, unknown>> {
  const cfg = await readOpenListConfig();
  return {
    connectionMode: cfg.connectionMode,
    baseUrl: cfg.baseUrl,
    username: cfg.username,
    password: cfg.password ? "••••••••" : "",
    token: cfg.token ? "••••••••" : "",
    defaultPath: cfg.defaultPath,
    timeoutSec: cfg.timeoutSec,
    trashEnabled: cfg.trashEnabled,
    trashRetentionDays: cfg.trashRetentionDays,
  };
}

interface OpenListEnvelope<T> {
  code?: number;
  message?: string;
  data?: T;
}


/* ===== Local OpenList direct connection (no login) ===== */

export interface LocalOpenList {
  baseUrl: string;
  token: string;
  dataDir: string;
  port: number;
}

let localCache: { at: number; value: LocalOpenList | null } | null = null;

function localCandidateDataDirs(): string[] {
  const dirs = [
    process.env.MUSEGRAM_OPENLIST_DATA_DIR || "",
    process.env.OPENLIST_DATA_DIR || "",
    "/opt/openlist/data",
    "/usr/local/openlist/data",
    "/etc/openlist/data",
    "/opt/alist/data",
    "/root/openlist/data",
    path.join(process.env.HOME || "/root", "openlist", "data"),
    path.join(process.cwd(), "openlist", "data"),
  ].filter(Boolean);
  return Array.from(new Set(dirs));
}

/** Read the static admin token OpenList keeps in its settings table. */
function readLocalToken(dbFile: string, tablePrefix: string): string {
  // node:sqlite is built into Node >= 22.5; older runtimes just miss out.
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const { DatabaseSync } = require("node:sqlite") as typeof import("node:sqlite");
  const db = new DatabaseSync(dbFile, { readOnly: true });
  try {
    const row = db
      .prepare(`SELECT value FROM ${tablePrefix}setting_items WHERE key = ?`)
      .get("token") as { value?: unknown } | undefined;
    return typeof row?.value === "string" ? row.value.trim() : "";
  } finally {
    db.close();
  }
}

async function probeLocalDir(dataDir: string): Promise<LocalOpenList | null> {
  const configFile = path.join(dataDir, "config.json");
  if (!fs.existsSync(configFile)) return null;
  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(fs.readFileSync(configFile, "utf8")) as Record<string, unknown>;
  } catch {
    return null;
  }
  const scheme = (parsed.scheme || {}) as Record<string, unknown>;
  const port = Number(scheme.http_port) || 5244;
  if (port <= 0 || port > 65535) return null;
  const database = (parsed.database || {}) as Record<string, unknown>;
  if (database.type && database.type !== "sqlite3") return null;
  const rawDb = String(database.db_file || "data.db");
  const dbCandidates = path.isAbsolute(rawDb)
    ? [rawDb]
    : [
        path.join(dataDir, rawDb),
        path.join(path.dirname(dataDir), rawDb),
        path.join(dataDir, path.basename(rawDb)),
      ];
  const dbFile = dbCandidates.find((p) => fs.existsSync(p));
  if (!dbFile) return null;
  const prefixRaw = String(database.table_prefix || "x_");
  const tablePrefix = /^[A-Za-z0-9_]+$/.test(prefixRaw) ? prefixRaw : "x_";
  let token = "";
  try {
    token = readLocalToken(dbFile, tablePrefix);
  } catch (e) {
    logger.debug(`[openlist] local token read failed in ${dataDir}: ${String(e)}`);
    return null;
  }
  if (!token) return null;
  const baseUrl = `http://127.0.0.1:${port}`;
  try {
    const res = await axios.get(`${baseUrl}/ping`, {
      timeout: 1500,
      validateStatus: () => true,
    });
    if (res.status !== 200 || String(res.data).trim() !== "pong") return null;
  } catch {
    return null;
  }
  return { baseUrl, token, dataDir, port };
}

/** Detect an OpenList service on this host; cached for 30 seconds. */
export async function detectLocalOpenList(
  force = false,
): Promise<LocalOpenList | null> {
  if (!force && localCache && Date.now() - localCache.at < 30_000) {
    return localCache.value;
  }
  let value: LocalOpenList | null = null;
  for (const dir of localCandidateDataDirs()) {
    value = await probeLocalDir(dir).catch(() => null);
    if (value) break;
  }
  if (value && (!localCache?.value || localCache.value.baseUrl !== value.baseUrl)) {
    logger.info(
      `[openlist] local service detected at ${value.baseUrl} (data ${value.dataDir}), direct no-login mode`,
    );
  }
  localCache = { at: Date.now(), value };
  return value;
}

export async function localOpenListStatusText(): Promise<string> {
  const local = await detectLocalOpenList();
  return local
    ? `已检测到本机 OpenList（${local.baseUrl}），免登录直连，无需填写下方地址与账号`
    : "未检测到本机 OpenList，请填写下方地址与账号（或在本机安装 OpenList 后自动直连）";
}

/**
 * Effective config for API calls: local direct connection when available
 * (auto/local), otherwise the manual settings. The local token is read
 * fresh from the OpenList DB and never persisted into Musegram config.
 */
export async function resolveOpenListConfig(): Promise<OpenListConfig> {
  const cfg = await readOpenListConfig();
  if (cfg.connectionMode === "manual") return { ...cfg, authSource: "manual" };
  const local = await detectLocalOpenList();
  if (local) {
    return {
      ...cfg,
      baseUrl: local.baseUrl,
      username: "",
      password: "",
      token: local.token,
      authSource: "local",
    };
  }
  return { ...cfg, authSource: "manual" };
}

function requireBaseUrl(cfg: OpenListConfig): string {
  if (!cfg.baseUrl) {
    throw new Error(
      cfg.connectionMode === "local"
        ? "未检测到本机 OpenList 服务，请确认本机 OpenList 正在运行，或把连接方式改为自动/手动配置"
        : "未检测到本机 OpenList，且未填写手动地址，请在设置里填写 OpenList 地址与账号",
    );
  }
  let parsed: URL;
  try {
    parsed = new URL(cfg.baseUrl);
  } catch {
    throw new Error(`OpenList 地址格式无效：${cfg.baseUrl}（需形如 https://example.com:5244）`);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(`OpenList 地址只支持 http/https：${cfg.baseUrl}`);
  }
  return cfg.baseUrl;
}

/** Turn an axios/OpenList failure into a specific, actionable reason. */
function describeError(e: unknown, cfg: OpenListConfig, action: string): Error {
  const err = e as {
    response?: { status?: number; data?: unknown };
    code?: string;
    message?: string;
  };
  const status = err.response?.status;
  const data = err.response?.data as OpenListEnvelope<unknown> | string | undefined;
  const serverMsg =
    data && typeof data === "object" && typeof data.message === "string"
      ? data.message
      : typeof data === "string" && data.trim()
        ? data.trim().slice(0, 200)
        : "";
  if (status === 401) {
    return new Error(
      `${action}失败：OpenList 拒绝鉴权（HTTP 401）${serverMsg ? `，服务端信息：${serverMsg}` : ""}。请检查用户名/密码，或 Token 是否过期`,
    );
  }
  if (status === 403) {
    return new Error(
      `${action}失败：无权限（HTTP 403）${serverMsg ? `，服务端信息：${serverMsg}` : ""}。请确认该账号对目标目录有写入权限`,
    );
  }
  if (status === 404) {
    return new Error(
      `${action}失败：路径不存在（HTTP 404）${serverMsg ? `，服务端信息：${serverMsg}` : ""}。请检查默认路径/目标目录是否存在`,
    );
  }
  if (status === 413) {
    return new Error(`${action}失败：文件过大被服务端拒绝（HTTP 413）`);
  }
  if (status) {
    return new Error(
      `${action}失败：OpenList 返回 HTTP ${status}${serverMsg ? `，服务端信息：${serverMsg}` : ""}`,
    );
  }
  if (err.code === "ECONNREFUSED" || err.code === "ENOTFOUND" || err.code === "EAI_AGAIN") {
    return new Error(`${action}失败：连不上 OpenList 地址 ${cfg.baseUrl}（${err.code}），请检查地址与端口`);
  }
  if (err.code === "ECONNABORTED" || err.code === "ETIMEDOUT") {
    return new Error(`${action}失败：请求 OpenList 超时（${cfg.timeoutSec} 秒），请检查网络或调大超时`);
  }
  return new Error(`${action}失败：${err.message || String(e)}`);
}

let loginCache: { key: string; token: string; expiresAt: number } | null = null;

async function login(cfg: OpenListConfig): Promise<string> {
  const base = requireBaseUrl(cfg);
  if (!cfg.username || !cfg.password) {
    throw new Error("未填写 Token，也未填写完整的用户名/密码，无法登录 OpenList");
  }
  const key = crypto
    .createHash("sha256")
    .update(`${base}\n${cfg.username}\n${cfg.password}`)
    .digest("hex");
  if (loginCache && loginCache.key === key && loginCache.expiresAt > Date.now()) {
    return loginCache.token;
  }
  let res;
  try {
    res = await axios.post<OpenListEnvelope<{ token?: string }>>(
      `${base}/api/auth/login`,
      { username: cfg.username, password: cfg.password },
      { timeout: cfg.timeoutSec * 1000, validateStatus: () => true },
    );
  } catch (e) {
    throw describeError(e, cfg, "登录 OpenList");
  }
  const token = res.data?.data?.token;
  if (res.status !== 200 || res.data?.code !== 200 || !token) {
    throw describeError(
      { response: { status: res.status, data: res.data } },
      cfg,
      "登录 OpenList",
    );
  }
  loginCache = { key, token, expiresAt: Date.now() + 10 * 60 * 1000 };
  return token;
}

async function resolveToken(cfg: OpenListConfig, forceLogin = false): Promise<string> {
  if (cfg.token && !forceLogin) return cfg.token;
  if (forceLogin) loginCache = null;
  return login(cfg);
}

/** Run an OpenList call; on 401 re-login once, or re-read the local token. */
async function withToken<T>(
  cfg: OpenListConfig,
  action: string,
  run: (token: string) => Promise<{ status: number; data: OpenListEnvelope<T> }>,
): Promise<T> {
  let token = await resolveToken(cfg);
  let res: { status: number; data: OpenListEnvelope<T> };
  try {
    res = await run(token);
  } catch (e) {
    throw describeError(e, cfg, action);
  }
  if (
    (res.status === 401 || res.data?.code === 401) &&
    cfg.authSource === "local"
  ) {
    // Static token may have been rotated in OpenList; re-read it once.
    const fresh = await detectLocalOpenList(true);
    if (fresh && fresh.token !== token) {
      try {
        res = await run(fresh.token);
      } catch (e) {
        throw describeError(e, cfg, action);
      }
    }
  } else if (
    (res.status === 401 || res.data?.code === 401) &&
    cfg.username &&
    cfg.password
  ) {
    token = await resolveToken(cfg, true);
    try {
      res = await run(token);
    } catch (e) {
      throw describeError(e, cfg, action);
    }
  }
  if (res.status !== 200 || (res.data?.code !== undefined && res.data.code !== 200)) {
    throw describeError(
      { response: { status: res.status, data: res.data } },
      cfg,
      action,
    );
  }
  return res.data.data as T;
}

export async function testOpenListConnection(): Promise<{
  ok: true;
  message: string;
  username?: string;
  defaultPath: string;
  authMode: "local" | "token" | "password";
}> {
  const cfg = await resolveOpenListConfig();
  const base = requireBaseUrl(cfg);
  const me = await withToken<{ username?: string }>(cfg, "测试连接", (token) =>
    axios.get(`${base}/api/me`, {
      headers: { Authorization: token },
      timeout: cfg.timeoutSec * 1000,
      validateStatus: () => true,
    }),
  );
  // Also verify the configured default path is listable.
  await listOpenListDirs(cfg.defaultPath);
  return {
    ok: true,
    message: `连接正常${cfg.authSource === "local" ? "（本机直连，免登录）" : ""}${me?.username ? `，账号 ${me.username}` : ""}，默认路径 ${cfg.defaultPath} 可访问`,
    username: me?.username,
    defaultPath: cfg.defaultPath,
    authMode: cfg.authSource === "local" ? "local" : cfg.token ? "token" : "password",
  };
}

export async function listOpenListDirs(rawPath: unknown): Promise<{
  path: string;
  parent: string | null;
  dirs: Array<{ name: string; path: string }>;
}> {
  const cfg = await resolveOpenListConfig();
  const base = requireBaseUrl(cfg);
  const dirPath = normalizeOpenListPath(rawPath ?? cfg.defaultPath);
  const data = await withToken<{
    content?: Array<{ name?: string; is_dir?: boolean }>;
  }>(cfg, `列目录 ${dirPath}`, (token) =>
    axios.post(
      `${base}/api/fs/list`,
      { path: dirPath, password: "", page: 1, per_page: 200, refresh: false },
      {
        headers: { Authorization: token },
        timeout: cfg.timeoutSec * 1000,
        validateStatus: () => true,
      },
    ),
  );
  const dirs = (data?.content || [])
    .filter((x) => x && x.is_dir && typeof x.name === "string" && x.name)
    .map((x) => ({
      name: String(x.name),
      path: normalizeOpenListPath(`${dirPath}/${x.name}`),
    }))
    .sort((a, b) => a.name.localeCompare(b.name, "zh-CN"));
  const parent =
    dirPath === "/"
      ? null
      : normalizeOpenListPath(dirPath.split("/").slice(0, -1).join("/") || "/");
  return { path: dirPath, parent, dirs };
}

export function sanitizeUploadFileName(raw: unknown): string {
  const base = path.basename(String(raw ?? "").trim()).slice(0, 255);
  if (!base || base === "." || base === ".." || /[/\\]/.test(base)) {
    throw new Error(`文件名无效：${String(raw ?? "")}`);
  }
  return base;
}

/**
 * Stream one file into OpenList via PUT /api/fs/put. The body is the
 * panel request stream itself, so large files never sit in memory.
 */
export async function uploadToOpenList(opts: {
  dirPath: unknown;
  fileName: unknown;
  body: Readable;
  contentLength: number;
}): Promise<{ ok: true; path: string; size: number }> {
  const cfg = await resolveOpenListConfig();
  const base = requireBaseUrl(cfg);
  const dirPath = normalizeOpenListPath(opts.dirPath ?? cfg.defaultPath);
  const fileName = sanitizeUploadFileName(opts.fileName);
  const fullPath = normalizeOpenListPath(`${dirPath}/${fileName}`);
  if (!Number.isFinite(opts.contentLength) || opts.contentLength < 0) {
    throw new Error("缺少文件大小（Content-Length），无法上传");
  }

  const put = async (token: string) =>
    axios.put<OpenListEnvelope<unknown>>(`${base}/api/fs/put`, opts.body, {
      headers: {
        Authorization: token,
        "File-Path": encodeURIComponent(fullPath),
        "Content-Type": "application/octet-stream",
        "Content-Length": String(opts.contentLength),
        "As-Task": "false",
      },
      // Upload bodies are not timed out; timeoutSec covers login/list.
      timeout: 0,
      maxBodyLength: Infinity,
      maxContentLength: Infinity,
      validateStatus: () => true,
    });

  let token = await resolveToken(cfg);
  if (!cfg.token) {
    // Preflight the cached login token before consuming the upload
    // stream: an expired token can still be refreshed at this point.
    try {
      const me = await axios.get(`${base}/api/me`, {
        headers: { Authorization: token },
        timeout: cfg.timeoutSec * 1000,
        validateStatus: () => true,
      });
      if (me.status === 401 || me.data?.code === 401) {
        token = await resolveToken(cfg, true);
      }
    } catch {
      /* the PUT below reports the concrete failure */
    }
  }
  let res;
  try {
    res = await put(token);
  } catch (e) {
    throw describeError(e, cfg, `上传 ${fileName}`);
  }
  if (
    (res.status === 401 || res.data?.code === 401) &&
    cfg.username &&
    cfg.password &&
    !cfg.token
  ) {
    // The request stream is already consumed; a retry would send an
    // empty body. Surface the auth failure so the user re-picks the
    // file after fixing credentials instead of silently uploading 0 B.
    loginCache = null;
    throw describeError(
      { response: { status: res.status, data: res.data } },
      cfg,
      `上传 ${fileName}（登录态已失效，请重新选择文件上传）`,
    );
  }
  if (res.status !== 200 || (res.data?.code !== undefined && res.data.code !== 200)) {
    throw describeError(
      { response: { status: res.status, data: res.data } },
      cfg,
      `上传 ${fileName} 到 ${dirPath}`,
    );
  }
  logger.info(`[panel-openlist] uploaded ${fullPath} (${opts.contentLength} bytes)`);
  return { ok: true, path: fullPath, size: opts.contentLength };
}

/* ===== P1: browse + preview (read-only) ===== */

export interface OpenListEntry {
  name: string;
  path: string;
  isDir: boolean;
  size: number;
  modified: string;
  thumb?: string;
}

interface RawOpenListObj {
  name?: string;
  is_dir?: boolean;
  size?: number;
  modified?: string;
  thumb?: string;
  parent?: string;
  raw_url?: string;
}

function parentOf(p: string): string | null {
  if (p === "/") return null;
  return normalizeOpenListPath(p.split("/").slice(0, -1).join("/") || "/");
}

function toEntry(raw: RawOpenListObj, dirPath: string): OpenListEntry | null {
  const name = typeof raw?.name === "string" ? raw.name : "";
  if (!name) return null;
  const entry: OpenListEntry = {
    name,
    path: normalizeOpenListPath(`${dirPath}/${name}`),
    isDir: !!raw.is_dir,
    size: Number.isFinite(raw.size) ? Number(raw.size) : 0,
    modified: typeof raw.modified === "string" ? raw.modified : "",
  };
  if (typeof raw.thumb === "string" && raw.thumb) entry.thumb = raw.thumb;
  return entry;
}

function clampPage(raw: unknown): number {
  const n = Math.floor(Number(raw));
  return Number.isFinite(n) && n >= 1 ? n : 1;
}

function clampPerPage(raw: unknown): number {
  const n = Math.floor(Number(raw));
  if (!Number.isFinite(n) || n < 1) return 200;
  return Math.min(500, n);
}

export async function listOpenListEntries(opts: {
  path?: unknown;
  page?: unknown;
  perPage?: unknown;
  refresh?: unknown;
}): Promise<{
  path: string;
  parent: string | null;
  entries: OpenListEntry[];
  total: number;
  page: number;
  perPage: number;
}> {
  const cfg = await resolveOpenListConfig();
  const base = requireBaseUrl(cfg);
  const dirPath = normalizeOpenListPath(opts.path ?? cfg.defaultPath);
  const page = clampPage(opts.page);
  const perPage = clampPerPage(opts.perPage);
  const data = await withToken<{
    content?: RawOpenListObj[];
    total?: number;
  }>(cfg, `列目录 ${dirPath}`, (token) =>
    axios.post(
      `${base}/api/fs/list`,
      {
        path: dirPath,
        password: "",
        page,
        per_page: perPage,
        refresh: opts.refresh === true || opts.refresh === "1",
      },
      {
        headers: { Authorization: token },
        timeout: cfg.timeoutSec * 1000,
        validateStatus: () => true,
      },
    ),
  );
  const entries = (data?.content || [])
    .map((x) => toEntry(x, dirPath))
    .filter((x): x is OpenListEntry => !!x);
  return {
    path: dirPath,
    parent: parentOf(dirPath),
    entries,
    total: Number.isFinite(data?.total) ? Number(data?.total) : entries.length,
    page,
    perPage,
  };
}

async function fsGet(
  cfg: OpenListConfig,
  filePath: string,
): Promise<RawOpenListObj> {
  const base = requireBaseUrl(cfg);
  return withToken<RawOpenListObj>(cfg, `读取 ${filePath}`, (token) =>
    axios.post(
      `${base}/api/fs/get`,
      { path: filePath, password: "" },
      {
        headers: { Authorization: token },
        timeout: cfg.timeoutSec * 1000,
        validateStatus: () => true,
      },
    ),
  );
}

export async function getOpenListEntry(rawPath: unknown): Promise<{
  entry: OpenListEntry;
  parent: string | null;
}> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const filePath = normalizeOpenListPath(rawPath);
  if (filePath === "/") throw new Error("根目录没有单个文件详情");
  const data = await fsGet(cfg, filePath);
  const parent = parentOf(filePath) || "/";
  const name = filePath.split("/").pop() || "";
  const entry = toEntry({ ...data, name: data?.name || name }, parent);
  if (!entry) throw new Error(`读取 ${filePath} 失败：服务端未返回文件信息`);
  entry.path = filePath;
  return { entry, parent: parentOf(filePath) };
}

export async function searchOpenListEntries(opts: {
  parent?: unknown;
  keyword?: unknown;
  scope?: unknown;
  page?: unknown;
  perPage?: unknown;
}): Promise<{
  parent: string;
  keyword: string;
  entries: OpenListEntry[];
  total: number;
  page: number;
  perPage: number;
}> {
  const cfg = await resolveOpenListConfig();
  const base = requireBaseUrl(cfg);
  const parent = normalizeOpenListPath(opts.parent ?? "/");
  const keyword = String(opts.keyword ?? "").trim().slice(0, 200);
  if (!keyword) throw new Error("请输入搜索关键词");
  const scopeNum = Math.floor(Number(opts.scope));
  const scope = scopeNum === 1 || scopeNum === 2 ? scopeNum : 0;
  const page = clampPage(opts.page);
  const perPage = clampPerPage(opts.perPage);
  let data: { content?: RawOpenListObj[]; total?: number };
  try {
    data = await withToken<{ content?: RawOpenListObj[]; total?: number }>(
      cfg,
      `搜索 ${keyword}`,
      (token) =>
        axios.post(
          `${base}/api/fs/search`,
          { parent, keywords: keyword, scope, page, per_page: perPage, password: "" },
          {
            headers: { Authorization: token },
            timeout: cfg.timeoutSec * 1000,
            validateStatus: () => true,
          },
        ),
    );
  } catch (e) {
    // OpenList search needs a search index; with search_index=none it
    // answers "search not available". Fall back to a bounded recursive
    // listing so panel search works on a default install too.
    if (!String((e as Error)?.message || e).includes("search not available")) throw e;
    const found: OpenListEntry[] = [];
    const queue: Array<{ path: string; depth: number }> = [{ path: parent, depth: 0 }];
    const seen = new Set<string>([parent]);
    let scanned = 0;
    while (queue.length && scanned < 200) {
      const cur = queue.shift() as { path: string; depth: number };
      scanned++;
      let listing;
      try {
        listing = await listOpenListEntries({ path: cur.path, page: 1, perPage: 500 });
      } catch {
        continue;
      }
      for (const entry of listing.entries) {
        if (entry.name.toLowerCase().includes(keyword.toLowerCase())) found.push(entry);
        if (entry.isDir && cur.depth < 6 && !seen.has(entry.path)) {
          seen.add(entry.path);
          queue.push({ path: entry.path, depth: cur.depth + 1 });
        }
      }
    }
    const start = (page - 1) * perPage;
    return {
      parent,
      keyword,
      entries: found.slice(start, start + perPage),
      total: found.length,
      page,
      perPage,
    };
  }
  const entries = (data?.content || [])
    .map((x) =>
      toEntry(x, normalizeOpenListPath(x.parent || parent)),
    )
    .filter((x): x is OpenListEntry => !!x);
  return {
    parent,
    keyword,
    entries,
    total: Number.isFinite(data?.total) ? Number(data?.total) : entries.length,
    page,
    perPage,
  };
}

const PREVIEW_MIME: Record<string, string> = {
  ".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg",
  ".gif": "image/gif", ".webp": "image/webp", ".bmp": "image/bmp",
  ".svg": "image/svg+xml", ".avif": "image/avif", ".ico": "image/x-icon",
  ".mp4": "video/mp4", ".webm": "video/webm", ".mov": "video/quicktime",
  ".m4v": "video/x-m4v", ".mkv": "video/x-matroska",
  ".mp3": "audio/mpeg", ".m4a": "audio/mp4", ".aac": "audio/aac",
  ".ogg": "audio/ogg", ".wav": "audio/wav", ".flac": "audio/flac",
  ".pdf": "application/pdf",
  ".txt": "text/plain; charset=utf-8", ".log": "text/plain; charset=utf-8",
  ".md": "text/plain; charset=utf-8", ".json": "text/plain; charset=utf-8",
  ".js": "text/plain; charset=utf-8", ".ts": "text/plain; charset=utf-8",
  ".css": "text/plain; charset=utf-8", ".html": "text/plain; charset=utf-8",
  ".xml": "text/plain; charset=utf-8", ".yml": "text/plain; charset=utf-8",
  ".yaml": "text/plain; charset=utf-8", ".csv": "text/plain; charset=utf-8",
  ".ini": "text/plain; charset=utf-8", ".sh": "text/plain; charset=utf-8",
  ".py": "text/plain; charset=utf-8",
};

export function previewMimeFor(filePath: string): string {
  return PREVIEW_MIME[path.extname(filePath).toLowerCase()] || "application/octet-stream";
}

export interface OpenListFileStream {
  status: number;
  headers: Record<string, string>;
  stream: Readable;
  name: string;
  size: number;
}

/** RFC 5987 disposition with a UTF-8 filename (Chinese names survive). */
function contentDisposition(kind: "inline" | "attachment", name: string): string {
  return `${kind}; filename*=UTF-8''${encodeURIComponent(name)}`;
}

/**
 * Stream one file through the panel: resolve raw_url via /api/fs/get,
 * then forward it so the OpenList token and any signed URL never reach
 * the browser. Range is forwarded (media seeking / resumable download);
 * the body is never buffered whole in memory.
 */
async function openFileStream(
  cfg: OpenListConfig,
  filePath: string,
  data: RawOpenListObj,
  opts: { range?: string; disposition: "inline" | "attachment"; verb: string },
): Promise<OpenListFileStream> {
  const base = requireBaseUrl(cfg);
  const name = data?.name || filePath.split("/").pop() || "file";
  const size = Number.isFinite(data?.size) ? Number(data?.size) : 0;
  const rawUrl =
    typeof data?.raw_url === "string" && data.raw_url
      ? data.raw_url
      : `${base}/d${filePath.split("/").map(encodeURIComponent).join("/")}`;
  let res;
  try {
    res = await axios.get(rawUrl, {
      responseType: "stream",
      headers: opts.range ? { Range: opts.range } : {},
      timeout: 0,
      maxContentLength: Infinity,
      maxBodyLength: Infinity,
      validateStatus: () => true,
    });
  } catch (e) {
    throw describeError(e, cfg, `${opts.verb} ${name}`);
  }
  const headers: Record<string, string> = {
    "Content-Type":
      opts.disposition === "attachment"
        ? "application/octet-stream"
        : previewMimeFor(filePath),
    "Accept-Ranges": "bytes",
    "Cache-Control": "private, no-store",
    "Content-Disposition": contentDisposition(opts.disposition, name),
  };
  for (const key of ["content-length", "content-range"]) {
    const v = res.headers?.[key];
    if (typeof v === "string" && v) {
      headers[key === "content-length" ? "Content-Length" : "Content-Range"] = v;
    }
  }
  return { status: res.status, headers, stream: res.data as Readable, name, size };
}

export async function openOpenListPreview(opts: {
  path?: unknown;
  range?: string;
}): Promise<OpenListFileStream> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const filePath = normalizeOpenListPath(opts.path);
  if (filePath === "/") throw new Error("根目录不能预览");
  const data = await fsGet(cfg, filePath);
  if (data?.is_dir) throw new Error(`${filePath} 是目录，不能预览`);
  return openFileStream(cfg, filePath, data, {
    range: opts.range,
    disposition: "inline",
    verb: "预览",
  });
}

/* ===== Download: single file direct, folder / multi-select as zip ===== */

export const OPENLIST_DOWNLOAD_MAX_PATHS = 200;
const ARCHIVE_MAX_FILES = 5000;
const ARCHIVE_MAX_DEPTH = 32;

/** Validate + normalize a download path list (shared by link issuing). */
export function normalizeDownloadPaths(raw: unknown): string[] {
  const list = Array.isArray(raw) ? raw : raw == null ? [] : [raw];
  const paths: string[] = [];
  for (const item of list) {
    const p = normalizeOpenListPath(item);
    if (p === "/") throw new Error("根目录不能整体下载，请进入目录后选择文件或文件夹");
    if (p.split("/").includes(".musegram-trash")) {
      throw new Error("回收站内的文件不能下载，请先恢复");
    }
    if (!paths.includes(p)) paths.push(p);
  }
  if (!paths.length) throw new Error("请选择要下载的文件");
  if (paths.length > OPENLIST_DOWNLOAD_MAX_PATHS) {
    throw new Error(`一次最多下载 ${OPENLIST_DOWNLOAD_MAX_PATHS} 项，请分批选择`);
  }
  return paths;
}

/**
 * Suggested download filename, deterministic from the path list so the
 * name shown when the link is issued matches the streamed response.
 * A single file keeps its name; anything packed becomes a .zip.
 * `singleIsDir` only matters for a one-path download.
 */
export function openListDownloadName(paths: string[], singleIsDir = false): string {
  const first = paths[0]?.split("/").pop() || "download";
  if (paths.length === 1) return singleIsDir ? `${first}.zip` : first;
  return `${first}-等${paths.length}项.zip`;
}

async function fsListAll(
  cfg: OpenListConfig,
  dirPath: string,
): Promise<OpenListEntry[]> {
  const base = requireBaseUrl(cfg);
  const entries: OpenListEntry[] = [];
  for (let page = 1; ; page++) {
    const data = await withToken<{ content?: RawOpenListObj[]; total?: number }>(
      cfg,
      `列目录 ${dirPath}`,
      (token) =>
        axios.post(
          `${base}/api/fs/list`,
          { path: dirPath, password: "", page, per_page: 500, refresh: false },
          {
            headers: { Authorization: token },
            timeout: cfg.timeoutSec * 1000,
            validateStatus: () => true,
          },
        ),
    );
    const batch = (data?.content || [])
      .map((x) => toEntry(x, dirPath))
      .filter((x): x is OpenListEntry => !!x);
    entries.push(...batch);
    const total = Number.isFinite(data?.total) ? Number(data?.total) : entries.length;
    if (!batch.length || entries.length >= total) return entries;
  }
}

interface ArchiveItem {
  srcPath: string;
  arcName: string;
  isDir: boolean;
  size: number;
}

/** Recursively collect zip entries; trash dirs are never packed. */
async function collectArchiveItems(
  cfg: OpenListConfig,
  paths: string[],
): Promise<ArchiveItem[]> {
  const items: ArchiveItem[] = [];
  const usedNames = new Set<string>();
  const claimName = (arcName: string, isDir: boolean): string => {
    let candidate = arcName;
    for (let n = 2; usedNames.has(candidate); n++) {
      if (isDir) {
        candidate = `${arcName.replace(/\/$/, "")} (${n})/`;
      } else {
        const dot = arcName.lastIndexOf(".");
        candidate =
          dot > arcName.lastIndexOf("/")
            ? `${arcName.slice(0, dot)} (${n})${arcName.slice(dot)}`
            : `${arcName} (${n})`;
      }
    }
    usedNames.add(candidate);
    return candidate;
  };
  const walk = async (dirPath: string, arcPrefix: string, depth: number): Promise<void> => {
    if (depth > ARCHIVE_MAX_DEPTH) {
      throw new Error(`目录层级超过 ${ARCHIVE_MAX_DEPTH} 层，无法打包：${dirPath}`);
    }
    for (const entry of await fsListAll(cfg, dirPath)) {
      if (entry.name === ".musegram-trash") continue;
      const arcName = `${arcPrefix}${entry.name}`;
      if (entry.isDir) {
        items.push({
          srcPath: entry.path,
          arcName: claimName(`${arcName}/`, true),
          isDir: true,
          size: 0,
        });
        await walk(entry.path, `${arcName}/`, depth + 1);
      } else {
        items.push({
          srcPath: entry.path,
          arcName: claimName(arcName, false),
          isDir: false,
          size: entry.size,
        });
        if (items.filter((i) => !i.isDir).length > ARCHIVE_MAX_FILES) {
          throw new Error(
            `打包文件数超过 ${ARCHIVE_MAX_FILES} 个，请缩小选择范围后分批下载`,
          );
        }
      }
    }
  };
  for (const p of paths) {
    const data = await fsGet(cfg, p);
    const name = data?.name || p.split("/").pop() || "file";
    if (data?.is_dir) {
      items.push({ srcPath: p, arcName: claimName(`${name}/`, true), isDir: true, size: 0 });
      await walk(p, `${name}/`, 1);
    } else {
      items.push({
        srcPath: p,
        arcName: claimName(name, false),
        isDir: false,
        size: Number.isFinite(data?.size) ? Number(data?.size) : 0,
      });
    }
  }
  return items;
}

/**
 * Pack the collected entries into a streaming zip. Files are fetched
 * and appended one at a time (awaiting each entry) so a folder with
 * thousands of files never opens thousands of upstream connections
 * or buffers whole files in memory. Level-1 deflate: most OpenList
 * content is already-compressed media, so CPU stays low.
 */
async function openArchiveStream(
  cfg: OpenListConfig,
  paths: string[],
): Promise<OpenListFileStream> {
  const items = await collectArchiveItems(cfg, paths);
  const zipName = openListDownloadName(paths, paths.length === 1);
  const totalSize = items.reduce((sum, i) => sum + i.size, 0);
  // archiver v8 is ESM-only; this codebase compiles to CJS.
  const { ZipArchive } = await import("archiver");
  const archive = new ZipArchive({ zlib: { level: 1 } });
  let currentSource: Readable | null = null;
  let failure: Error | null = null;
  archive.on("error", (e: Error) => {
    failure = failure || e;
  });
  // Client went away mid-download: stop pulling from OpenList too.
  archive.on("close", () => currentSource?.destroy());
  const appendAndWait = (source: Readable | Buffer, name: string): Promise<void> =>
    new Promise((resolve, reject) => {
      const onEntry = () => {
        archive.off("error", onError);
        resolve();
      };
      const onError = (e: Error) => {
        archive.off("entry", onEntry);
        reject(e);
      };
      archive.once("entry", onEntry);
      archive.once("error", onError);
      archive.append(source, { name });
    });
  void (async () => {
    try {
      for (const item of items) {
        if (archive.destroyed) return;
        if (item.isDir) {
          await appendAndWait(Buffer.alloc(0), item.arcName);
          continue;
        }
        const data = await fsGet(cfg, item.srcPath);
        const file = await openFileStream(cfg, item.srcPath, data, {
          disposition: "attachment",
          verb: "下载",
        });
        if (file.status !== 200) {
          file.stream.destroy();
          throw new Error(`下载 ${item.srcPath} 失败：OpenList 返回 HTTP ${file.status}`);
        }
        currentSource = file.stream;
        await appendAndWait(file.stream, item.arcName);
        currentSource = null;
      }
      if (failure) throw failure;
      await archive.finalize();
    } catch (e) {
      currentSource?.destroy();
      archive.destroy(e instanceof Error ? e : new Error(String(e)));
    }
  })();
  return {
    status: 200,
    headers: {
      "Content-Type": "application/zip",
      "Cache-Control": "private, no-store",
      "Content-Disposition": contentDisposition("attachment", zipName),
    },
    stream: archive as unknown as Readable,
    name: zipName,
    size: totalSize,
  };
}

/**
 * Open a download stream: one file streams directly (Range forwarded,
 * resumable); one folder or several paths stream as a zip archive.
 */
export async function openOpenListDownload(opts: {
  paths?: unknown;
  range?: string;
}): Promise<OpenListFileStream> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const paths = normalizeDownloadPaths(opts.paths);
  if (paths.length === 1) {
    const data = await fsGet(cfg, paths[0]);
    if (!data?.is_dir) {
      return openFileStream(cfg, paths[0], data, {
        range: opts.range,
        disposition: "attachment",
        verb: "下载",
      });
    }
  }
  return openArchiveStream(cfg, paths);
}

/* ===== P2: mkdir / rename / delete-to-trash (30-day auto purge) ===== */

export const OPENLIST_TRASH_DIR_NAME = ".musegram-trash";

export interface OpenListTrashEntry {
  id: string;
  name: string;
  originalPath: string;
  trashPath: string;
  isDir: boolean;
  size: number;
  deletedAt: string;
  expiresAt: string;
}

interface TrashStoreData {
  entries: OpenListTrashEntry[];
}

let trashDb: Store<TrashStoreData> | null = null;
let trashDbPromise: Promise<Store<TrashStoreData>> | null = null;

function trashStorePath(): string {
  return path.join(createDirectoryInAssets("panel"), "openlist-trash.json");
}

async function getTrashDb(): Promise<Store<TrashStoreData>> {
  if (trashDb) return trashDb;
  if (!trashDbPromise) {
    trashDbPromise = (async () => {
      const instance = await openStore<TrashStoreData>(trashStorePath(), {
        entries: [],
      });
      const data = instance.data as unknown as Record<string, unknown>;
      if (!Array.isArray(data.entries)) {
        data.entries = [];
        await instance.write();
      }
      tightenPermissions(trashStorePath());
      trashDb = instance;
      return instance;
    })();
  }
  return trashDbPromise;
}

async function readTrashEntries(): Promise<OpenListTrashEntry[]> {
  const instance = await getTrashDb();
  const raw = Array.isArray(instance.data.entries) ? instance.data.entries : [];
  // Deep-clone out of the lowdb recording proxy: callers mutate and
  // reassign these records, and aliased proxy objects corrupt fields.
  const cloned = JSON.parse(JSON.stringify(raw)) as unknown[];
  // Normalize persisted shape on load; drop malformed records instead
  // of letting one bad line break the whole trash page.
  return cloned.filter(
    (e: any): e is OpenListTrashEntry =>
      !!e &&
      typeof e.id === "string" &&
      typeof e.name === "string" &&
      typeof e.originalPath === "string" &&
      typeof e.trashPath === "string" &&
      typeof e.deletedAt === "string" &&
      typeof e.expiresAt === "string",
  );
}

async function writeTrashEntries(entries: OpenListTrashEntry[]): Promise<void> {
  const instance = await getTrashDb();
  instance.data = { entries: JSON.parse(JSON.stringify(entries)) };
  await instance.write();
  tightenPermissions(trashStorePath());
}

/** A single path segment: no separators, no . or .., bounded length. */
export function sanitizeEntryName(raw: unknown): string {
  const name = String(raw ?? "").trim().slice(0, 255);
  if (!name || name === "." || name === ".." || /[/\\]/.test(name)) {
    throw new Error(`名称无效：${String(raw ?? "")}（不能包含 / 或 \\，不能为空）`);
  }
  return name;
}

function joinOpenListPath(dir: string, name: string): string {
  return normalizeOpenListPath(`${dir}/${name}`);
}

/** Trash directory for a source dir: per mount (first path segment). */
export function trashDirFor(dirPath: string): string {
  const parts = normalizeOpenListPath(dirPath).split("/").filter(Boolean);
  if (!parts.length) return `/${OPENLIST_TRASH_DIR_NAME}`;
  return `/${parts[0]}/${OPENLIST_TRASH_DIR_NAME}`;
}

function isTrashPath(p: string): boolean {
  return normalizeOpenListPath(p)
    .split("/")
    .filter(Boolean)
    .includes(OPENLIST_TRASH_DIR_NAME);
}

async function fsPost<T>(
  cfg: OpenListConfig,
  action: string,
  endpoint: string,
  body: Record<string, unknown>,
): Promise<T> {
  const base = requireBaseUrl(cfg);
  return withToken<T>(cfg, action, (token) =>
    axios.post(`${base}${endpoint}`, body, {
      headers: { Authorization: token },
      timeout: cfg.timeoutSec * 1000,
      validateStatus: () => true,
    }),
  );
}

async function entryExists(
  cfg: OpenListConfig,
  filePath: string,
): Promise<boolean> {
  try {
    await fsGet(cfg, filePath);
    return true;
  } catch {
    return false;
  }
}

/** Create dirPath level by level; existing levels are left alone. */
async function ensureOpenListDir(
  cfg: OpenListConfig,
  dirPath: string,
): Promise<void> {
  const target = normalizeOpenListPath(dirPath);
  if (target === "/") return;
  const parts = target.split("/").filter(Boolean);
  let acc = "";
  for (const part of parts) {
    acc += `/${part}`;
    if (await entryExists(cfg, acc)) continue;
    try {
      await fsPost(cfg, `创建目录 ${acc}`, "/api/fs/mkdir", { path: acc });
    } catch (e) {
      // A concurrent create or a mount root can race us; only fail if
      // the directory still is not there afterwards.
      if (!(await entryExists(cfg, acc))) throw e;
    }
  }
}

function timestampSuffix(d = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return (
    `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}` +
    `-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`
  );
}

/** name -> name-YYYYMMDD-HHMMSS.ext, with a counter if still taken. */
async function uniqueNameInDir(
  cfg: OpenListConfig,
  dirPath: string,
  name: string,
): Promise<string> {
  if (!(await entryExists(cfg, joinOpenListPath(dirPath, name)))) return name;
  const dot = name.lastIndexOf(".");
  const stem = dot > 0 ? name.slice(0, dot) : name;
  const ext = dot > 0 ? name.slice(dot) : "";
  const stamp = timestampSuffix();
  for (let i = 0; i < 100; i++) {
    const candidate = `${stem}-${stamp}${i ? `-${i}` : ""}${ext}`;
    if (!(await entryExists(cfg, joinOpenListPath(dirPath, candidate)))) {
      return candidate;
    }
  }
  throw new Error(`目录 ${dirPath} 中同名文件过多，无法自动改名：${name}`);
}

export async function mkdirOpenList(opts: {
  path?: unknown;
  name?: unknown;
}): Promise<{ ok: true; path: string }> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const dirPath = normalizeOpenListPath(opts.path ?? cfg.defaultPath);
  const name = sanitizeEntryName(opts.name);
  if (name === OPENLIST_TRASH_DIR_NAME) {
    throw new Error(`不能手动创建回收站目录 ${OPENLIST_TRASH_DIR_NAME}`);
  }
  const fullPath = joinOpenListPath(dirPath, name);
  await fsPost(cfg, `新建文件夹 ${fullPath}`, "/api/fs/mkdir", { path: fullPath });
  logger.info(`[panel-openlist] mkdir ${fullPath}`);
  return { ok: true, path: fullPath };
}

export async function renameOpenList(opts: {
  path?: unknown;
  name?: unknown;
}): Promise<{ ok: true; path: string; name: string }> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const filePath = normalizeOpenListPath(opts.path);
  if (filePath === "/") throw new Error("不能重命名根目录");
  if (isTrashPath(filePath)) {
    throw new Error("回收站内的文件请在回收站页恢复或彻底删除，不能直接重命名");
  }
  const name = sanitizeEntryName(opts.name);
  if (name === OPENLIST_TRASH_DIR_NAME) {
    throw new Error(`不能改名为回收站目录 ${OPENLIST_TRASH_DIR_NAME}`);
  }
  await fsPost(cfg, `重命名 ${filePath}`, "/api/fs/rename", {
    path: filePath,
    name,
  });
  const parent = parentOf(filePath) || "/";
  logger.info(`[panel-openlist] rename ${filePath} -> ${name}`);
  return { ok: true, path: joinOpenListPath(parent, name), name };
}

async function moveOpenListRaw(
  cfg: OpenListConfig,
  srcDir: string,
  dstDir: string,
  names: string[],
): Promise<void> {
  await fsPost(
    cfg,
    `移动 ${names.join(", ")} 到 ${dstDir}`,
    "/api/fs/move",
    { src_dir: srcDir, dst_dir: dstDir, names },
  );
}

async function removeOpenListRaw(
  cfg: OpenListConfig,
  dir: string,
  names: string[],
): Promise<void> {
  await fsPost(
    cfg,
    `彻底删除 ${names.join(", ")}`,
    "/api/fs/remove",
    { dir, names },
  );
}

/* ===== P3: move / copy (single + batch, conflict pre-check) ===== */

async function transferOpenList(
  kind: "move" | "copy",
  opts: { srcDir?: unknown; dstDir?: unknown; names?: unknown },
): Promise<{ ok: true; srcDir: string; dstDir: string; names: string[] }> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const srcDir = normalizeOpenListPath(opts.srcDir ?? cfg.defaultPath);
  const dstDir = normalizeOpenListPath(opts.dstDir ?? cfg.defaultPath);
  const verb = kind === "move" ? "移动" : "复制";
  if (srcDir === dstDir) {
    throw new Error(`目标目录与当前目录相同，无需${verb}`);
  }
  if (isTrashPath(srcDir) || isTrashPath(dstDir)) {
    throw new Error("回收站目录不能作为移动/复制的来源或目标，回收站内文件请在回收站页恢复");
  }
  const rawNames = Array.isArray(opts.names) ? opts.names : [];
  const names = [...new Set(rawNames.map((n) => sanitizeEntryName(n)))];
  if (!names.length) throw new Error(`没有选择要${verb}的文件`);
  if (names.length > 100) throw new Error(`一次最多${verb} 100 项`);
  if (names.includes(OPENLIST_TRASH_DIR_NAME)) {
    throw new Error("不能移动或复制回收站目录本身");
  }
  // Verify every source exists and reject moving a directory into
  // itself or its own subtree before touching anything.
  for (const name of names) {
    const srcPath = joinOpenListPath(srcDir, name);
    const info = await fsGet(cfg, srcPath).catch(() => null);
    if (!info) throw new Error(`源文件不存在：${srcPath}，未做任何操作`);
    if (info.is_dir && (dstDir === srcPath || dstDir.startsWith(`${srcPath}/`))) {
      throw new Error(`不能把目录「${name}」${verb}到自身或其子目录，未做任何操作`);
    }
  }
  // Conflict pre-check: never silently overwrite same-name targets,
  // regardless of how the underlying storage driver behaves.
  const conflicts: string[] = [];
  for (const name of names) {
    if (await entryExists(cfg, joinOpenListPath(dstDir, name))) {
      conflicts.push(name);
    }
  }
  if (conflicts.length) {
    throw new Error(
      `目标目录 ${dstDir} 已有同名项：${conflicts.join("、")}，未做任何操作。请先改名或换目标目录`,
    );
  }
  await fsPost(
    cfg,
    `${verb} ${names.join(", ")} 到 ${dstDir}`,
    kind === "move" ? "/api/fs/move" : "/api/fs/copy",
    { src_dir: srcDir, dst_dir: dstDir, names },
  );
  logger.info(
    `[panel-openlist] ${kind} ${names.length} item(s) ${srcDir} -> ${dstDir}`,
  );
  return { ok: true, srcDir, dstDir, names };
}

export async function moveOpenList(opts: {
  srcDir?: unknown;
  dstDir?: unknown;
  names?: unknown;
}): Promise<{ ok: true; srcDir: string; dstDir: string; names: string[] }> {
  return transferOpenList("move", opts);
}

export async function copyOpenList(opts: {
  srcDir?: unknown;
  dstDir?: unknown;
  names?: unknown;
}): Promise<{ ok: true; srcDir: string; dstDir: string; names: string[] }> {
  return transferOpenList("copy", opts);
}

export async function removeOpenListToTrash(opts: {
  dir?: unknown;
  names?: unknown;
}): Promise<{
  ok: true;
  trashed: OpenListTrashEntry[];
  removed: string[];
  failed: Array<{ name: string; error: string }>;
  trashEnabled: boolean;
  trashRetentionDays: number;
}> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const dirPath = normalizeOpenListPath(opts.dir ?? cfg.defaultPath);
  if (isTrashPath(dirPath)) {
    throw new Error("回收站内的文件请在回收站页彻底删除，不能再次删除进回收站");
  }
  const rawNames = Array.isArray(opts.names) ? opts.names : [];
  const names = [...new Set(rawNames.map((n) => sanitizeEntryName(n)))];
  if (!names.length) throw new Error("没有选择要删除的文件");
  if (names.length > 100) throw new Error("一次最多删除 100 项");
  if (names.includes(OPENLIST_TRASH_DIR_NAME)) {
    throw new Error("不能删除回收站目录本身");
  }

  if (!cfg.trashEnabled) {
    await removeOpenListRaw(cfg, dirPath, names);
    logger.info(`[panel-openlist] removed (trash off) ${dirPath}: ${names.join(", ")}`);
    return {
      ok: true,
      trashed: [],
      removed: names,
      failed: [],
      trashEnabled: false,
      trashRetentionDays: cfg.trashRetentionDays,
    };
  }

  const trashDir = trashDirFor(dirPath);
  await ensureOpenListDir(cfg, trashDir);
  const entries = await readTrashEntries();
  const trashed: OpenListTrashEntry[] = [];
  const failed: Array<{ name: string; error: string }> = [];
  for (const name of names) {
    const originalPath = joinOpenListPath(dirPath, name);
    try {
      const info = await fsGet(cfg, originalPath);
      const storedName = await uniqueNameInDir(cfg, trashDir, name);
      let moveName = name;
      if (storedName !== name) {
        // Move keeps the source name, so rename first on collision.
        await fsPost(cfg, `删除前改名 ${originalPath}`, "/api/fs/rename", {
          path: originalPath,
          name: storedName,
        });
        moveName = storedName;
      }
      try {
        await moveOpenListRaw(cfg, dirPath, trashDir, [moveName]);
      } catch (e) {
        // Roll the collision rename back so the file keeps its name.
        if (moveName !== name) {
          await fsPost(cfg, `恢复原名 ${name}`, "/api/fs/rename", {
            path: joinOpenListPath(dirPath, moveName),
            name,
          }).catch(() => undefined);
        }
        throw e;
      }
      const now = new Date();
      const record: OpenListTrashEntry = {
        id: crypto.randomUUID(),
        name,
        originalPath,
        trashPath: joinOpenListPath(trashDir, storedName),
        isDir: !!info?.is_dir,
        size: Number.isFinite(info?.size) ? Number(info?.size) : 0,
        deletedAt: now.toISOString(),
        expiresAt: new Date(
          now.getTime() + cfg.trashRetentionDays * 24 * 60 * 60 * 1000,
        ).toISOString(),
      };
      entries.push(record);
      trashed.push(record);
    } catch (e) {
      failed.push({ name, error: (e as Error)?.message || String(e) });
    }
  }
  if (trashed.length) await writeTrashEntries(entries);
  if (trashed.length) {
    logger.info(
      `[panel-openlist] trashed ${trashed.length} item(s) from ${dirPath} -> ${trashDir}`,
    );
  }
  if (!trashed.length && failed.length) {
    throw new Error(failed.map((f) => `${f.name}：${f.error}`).join("；"));
  }
  return {
    ok: true,
    trashed,
    removed: [],
    failed,
    trashEnabled: true,
    trashRetentionDays: cfg.trashRetentionDays,
  };
}

export async function listOpenListTrash(): Promise<{
  entries: Array<OpenListTrashEntry & { remainingDays: number }>;
  total: number;
  trashEnabled: boolean;
  trashRetentionDays: number;
}> {
  const cfg = await resolveOpenListConfig();
  await autoPurgeExpiredOpenListTrash().catch(() => undefined);
  const now = Date.now();
  const entries = (await readTrashEntries())
    .sort((a, b) => b.deletedAt.localeCompare(a.deletedAt))
    .map((e) => ({
      ...e,
      remainingDays: Math.max(
        0,
        Math.ceil((new Date(e.expiresAt).getTime() - now) / 86400000),
      ),
    }));
  return {
    entries,
    total: entries.length,
    trashEnabled: cfg.trashEnabled,
    trashRetentionDays: cfg.trashRetentionDays,
  };
}

async function findTrashEntry(id: unknown): Promise<{
  entries: OpenListTrashEntry[];
  entry: OpenListTrashEntry;
}> {
  const entries = await readTrashEntries();
  const entry = entries.find((e) => e.id === String(id ?? ""));
  if (!entry) throw new Error("回收站记录不存在，可能已被恢复或清理");
  return { entries, entry };
}

export async function restoreOpenListTrash(id: unknown): Promise<{
  ok: true;
  path: string;
  name: string;
  renamed: boolean;
}> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const { entries, entry } = await findTrashEntry(id);
  const trashDir = parentOf(entry.trashPath) || "/";
  const storedName = entry.trashPath.split("/").pop() || entry.name;
  const originalDir = parentOf(entry.originalPath) || "/";
  await ensureOpenListDir(cfg, originalDir);
  const finalName = await uniqueNameInDir(cfg, originalDir, entry.name);
  let moveName = storedName;
  if (finalName !== storedName) {
    await fsPost(cfg, `恢复前改名 ${entry.name}`, "/api/fs/rename", {
      path: entry.trashPath,
      name: finalName,
    });
    moveName = finalName;
  }
  try {
    await moveOpenListRaw(cfg, trashDir, originalDir, [moveName]);
  } catch (e) {
    if (moveName !== storedName) {
      await fsPost(cfg, `恢复回收站内原名 ${storedName}`, "/api/fs/rename", {
        path: joinOpenListPath(trashDir, moveName),
        name: storedName,
      }).catch(() => undefined);
    }
    throw e;
  }
  await writeTrashEntries(entries.filter((e) => e.id !== entry.id));
  const restoredPath = joinOpenListPath(originalDir, finalName);
  logger.info(`[panel-openlist] restored ${entry.trashPath} -> ${restoredPath}`);
  return {
    ok: true,
    path: restoredPath,
    name: finalName,
    renamed: finalName !== entry.name,
  };
}

export async function purgeOpenListTrash(id: unknown): Promise<{ ok: true }> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const { entries, entry } = await findTrashEntry(id);
  const trashDir = parentOf(entry.trashPath) || "/";
  const storedName = entry.trashPath.split("/").pop() || entry.name;
  await removeOpenListRaw(cfg, trashDir, [storedName]);
  await writeTrashEntries(entries.filter((e) => e.id !== entry.id));
  logger.info(`[panel-openlist] purged trash item ${entry.name}`);
  return { ok: true };
}

export async function emptyOpenListTrash(): Promise<{
  ok: true;
  purged: number;
  failed: Array<{ name: string; error: string }>;
}> {
  const cfg = await resolveOpenListConfig();
  requireBaseUrl(cfg);
  const entries = await readTrashEntries();
  const keep: OpenListTrashEntry[] = [];
  const failed: Array<{ name: string; error: string }> = [];
  let purged = 0;
  for (const entry of entries) {
    try {
      const trashDir = parentOf(entry.trashPath) || "/";
      const storedName = entry.trashPath.split("/").pop() || entry.name;
      await removeOpenListRaw(cfg, trashDir, [storedName]);
      purged++;
    } catch (e) {
      keep.push(entry);
      failed.push({ name: entry.name, error: (e as Error)?.message || String(e) });
    }
  }
  await writeTrashEntries(keep);
  if (purged) logger.info(`[panel-openlist] emptied trash: ${purged} item(s)`);
  return { ok: true, purged, failed };
}

/**
 * Permanently delete trash items past their retention window.
 * Silent no-op when OpenList is not configured yet; per-item failures
 * keep their record and are only logged.
 */
export async function autoPurgeExpiredOpenListTrash(): Promise<{
  purged: number;
}> {
  const cfg = await resolveOpenListConfig();
  if (!cfg.baseUrl || (!cfg.token && !(cfg.username && cfg.password))) {
    return { purged: 0 };
  }
  const entries = await readTrashEntries();
  const now = Date.now();
  const expired = entries.filter(
    (e) => new Date(e.expiresAt).getTime() < now,
  );
  if (!expired.length) return { purged: 0 };
  const keep = entries.filter((e) => !expired.includes(e));
  let purged = 0;
  for (const entry of expired) {
    try {
      const trashDir = parentOf(entry.trashPath) || "/";
      const storedName = entry.trashPath.split("/").pop() || entry.name;
      await removeOpenListRaw(cfg, trashDir, [storedName]);
      purged++;
    } catch (e) {
      const msg = (e as Error)?.message || String(e);
      if (/404|not found|不存在|no such/i.test(msg)) {
        // File already gone (deleted outside the panel): drop record.
        purged++;
      } else {
        keep.push(entry);
        logger.warn(
          `[panel-openlist] trash auto-purge failed for ${entry.name}: ${msg}`,
        );
      }
    }
  }
  await writeTrashEntries(keep);
  if (purged) {
    logger.info(`[panel-openlist] trash auto-purge removed ${purged} expired item(s)`);
  }
  return { purged };
}

let trashPurgeTimerStarted = false;

/** Daily trash expiry check; also runs shortly after panel start. */
export function startOpenListTrashAutoPurge(): void {
  if (trashPurgeTimerStarted) return;
  trashPurgeTimerStarted = true;
  const run = () => {
    autoPurgeExpiredOpenListTrash().catch((e) => {
      logger.warn("[panel-openlist] trash auto-purge check failed", e);
    });
  };
  setTimeout(run, 30 * 1000).unref?.();
  setInterval(run, 24 * 60 * 60 * 1000).unref?.();
}
