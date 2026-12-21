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
 * A directly filled Token skips the login step.
 */

import fs from "fs";
import path from "path";
import crypto from "crypto";
import axios from "axios";
import type { Readable } from "stream";
import { openStore, type Store } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { logger } from "@utils/logger";

export interface OpenListConfig {
  baseUrl: string;
  username: string;
  password: string;
  token: string;
  defaultPath: string;
  /** Seconds; login / test / list only. Upload bodies are not timed out. */
  timeoutSec: number;
}

export const OPENLIST_DEFAULTS: OpenListConfig = {
  baseUrl: "",
  username: "",
  password: "",
  token: "",
  defaultPath: "/",
  timeoutSec: 120,
};

export const OPENLIST_LIMITS = {
  baseUrlMaxLength: 500,
  usernameMaxLength: 200,
  secretMaxLength: 2000,
  pathMaxLength: 500,
  timeoutMinSec: 5,
  timeoutMaxSec: 3600,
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

export async function readOpenListConfig(): Promise<OpenListConfig> {
  const instance = await getDb();
  const cfg = { ...OPENLIST_DEFAULTS, ...instance.data };
  cfg.baseUrl = normalizeBaseUrl(cfg.baseUrl);
  cfg.defaultPath = normalizeOpenListPath(cfg.defaultPath || "/");
  cfg.timeoutSec = clampTimeout(cfg.timeoutSec);
  return cfg;
}

export async function updateOpenListConfig(
  patch: Record<string, unknown>,
): Promise<OpenListConfig> {
  const instance = await getDb();
  const next: OpenListConfig = { ...OPENLIST_DEFAULTS, ...instance.data };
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
    baseUrl: cfg.baseUrl,
    username: cfg.username,
    password: cfg.password ? "••••••••" : "",
    token: cfg.token ? "••••••••" : "",
    defaultPath: cfg.defaultPath,
    timeoutSec: cfg.timeoutSec,
  };
}

interface OpenListEnvelope<T> {
  code?: number;
  message?: string;
  data?: T;
}

function requireBaseUrl(cfg: OpenListConfig): string {
  if (!cfg.baseUrl) throw new Error("未填写 OpenList 地址，请先在上方填写并等待生效");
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

/** Run an OpenList call; on 401 with password login available, re-login once. */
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
  authMode: "token" | "password";
}> {
  const cfg = await readOpenListConfig();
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
    message: `连接正常${me?.username ? `，账号 ${me.username}` : ""}，默认路径 ${cfg.defaultPath} 可访问`,
    username: me?.username,
    defaultPath: cfg.defaultPath,
    authMode: cfg.token ? "token" : "password",
  };
}

export async function listOpenListDirs(rawPath: unknown): Promise<{
  path: string;
  parent: string | null;
  dirs: Array<{ name: string; path: string }>;
}> {
  const cfg = await readOpenListConfig();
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
  const cfg = await readOpenListConfig();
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
