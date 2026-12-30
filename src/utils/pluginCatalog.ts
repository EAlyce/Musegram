/**
 * Shared official-plugin catalog logic for TPM (`.tpm`) and the panel store.
 *
 * Single-repo layout:
 *   plugins-available/<name>.ts  official plugins, downloaded but not enabled
 *   plugins/<name>.ts            enabled plugins (loader scans this directory)
 *   plugins.json                 local copy of the official manifest
 *   backups/third-party/         third-party / locally modified copies kept
 *                                before an update overwrites them, and on
 *                                uninstall of a third-party plugin
 *
 * Remote manifest: EAlyce/Musegram main/plugins.json; the local
 * plugins.json is the offline fallback.
 *
 * Third-party sources follow docs/third-party-plugin-source.md (format v1):
 * an envelope manifest ({ formatVersion, source, plugins }) or the legacy
 * flat plugin map. Multiple sources may be registered; later sources win
 * name conflicts, third-party sources win over the official source, and
 * every third-party entry stays marked third-party. Downloads are
 * SHA-256 verified whenever the manifest declares a hash.
 */
import fs from "fs";
import path from "path";
import axios from "axios";
import { createHash } from "crypto";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { userAgent } from "@utils/musegramInfoHelper";
import { isBuiltinPlugin } from "@utils/builtinPlugins";

export const OFFICIAL_INDEX_URL =
  process.env.MUSEGRAM_PLUGINS_INDEX_URL ||
  "https://raw.githubusercontent.com/EAlyce/Musegram/main/plugins.json";

export type PluginRisk = "low" | "medium" | "high";

export const HIGH_RISK_PLUGIN_NAMES = new Set([
  "aban",
  "acron",
  "clean",
  "clean_member",
  "da",
  "dme",
  "exec",
  "git",
  "keyword",
  "openlist",
  "pmcaptcha",
  "shift",
  "speedtest",
  "ssh",
  "sub",
  "warp",
]);

export function isHighRiskPlugin(
  name: string,
  entry?: Pick<CatalogEntry, "risk" | "permissions"> | null,
): boolean {
  return (
    entry?.risk === "high" ||
    HIGH_RISK_PLUGIN_NAMES.has(name) ||
    !!entry?.permissions?.some((x) => x === "exec" || x === "credentials")
  );
}

export interface CatalogEntry {
  url: string;
  desc?: string;
  version?: string;
  sha256?: string;
  risk?: PluginRisk;
  hashHistory?: Record<string, string[]>;
  /** "official" for the single-repo manifest; anything else is third-party. */
  source?: string;
  /** Owning source id ("official" or a third-party source id). */
  sourceId?: string;
  sourceName?: string;
  author?: string;
  license?: string;
  homepage?: string;
  minMusegramVersion?: string;
  permissions?: string[];
  commands?: string[];
  dependencies?: string[];
  /** True when this entry shadows a same-name official plugin. */
  conflictWithOfficial?: boolean;
}
export type PluginCatalog = Record<string, CatalogEntry>;

/** Metadata of one plugin source (official or third-party). */
export interface PluginSourceInfo {
  id: string;
  name: string;
  author: string;
  homepage?: string;
  description?: string;
  /** Registered URL (repository or manifest); official = index URL. */
  url: string;
  official: boolean;
  /** Legacy flat manifest without the v1 envelope. */
  legacy: boolean;
  formatVersion: number;
  pluginCount: number;
  /** Set when the source could not be fetched or validated. */
  error?: string;
  warnings: string[];
}

export interface CatalogResult {
  catalog: PluginCatalog;
  /** Where the official part came from. */
  origin: "official" | "local" | "none";
  /** First registered third-party source URL (legacy field). */
  customSource: string | null;
  /** Official source first, then third-party sources in register order. */
  sources: PluginSourceInfo[];
  /** Entries grouped by owning source id, before conflict resolution. */
  bySource: Record<string, PluginCatalog>;
}

export interface PluginState {
  name: string;
  /** Present in plugins/ (enabled). */
  enabled: boolean;
  /** Installed into plugins-disabled/ (auto side-effect, not enabled). */
  installedDisabled: boolean;
  /** Local copy registers listener/cron/timer/setup automation. */
  auto: boolean;
  autoKinds: string[];
  /** Present in plugins-available/ (downloaded, not enabled). */
  available: boolean;
  /** Version of the enabled copy, else of the available copy. */
  localVersion: string | null;
  remoteVersion: string | null;
  thirdParty: boolean;
  modified: boolean;
  risk?: PluginRisk;
  hasUpdate: boolean;
  inCatalog: boolean;
}

export interface InstallOutcome {
  name: string;
  action:
    | "remote"
    | "local"
    | "local-newer"
    | "already"
    | "updated"
    | "installed-disabled";
  /** Whether the plugin is enabled (loaded) after this operation. */
  enabled: boolean;
  /** Auto side-effect plugin (listener/cron/timer/setup automation). */
  auto?: boolean;
  autoKinds?: string[];
  version: string | null;
  remoteVersion: string | null;
  thirdParty: boolean;
  risk?: PluginRisk;
  /** Set when a third-party / locally modified copy was backed up first. */
  backupPath?: string;
  /** Non-fatal notes, e.g. legacy manifest without a hash to verify. */
  warning?: string;
  sourceId?: string;
  sourceName?: string;
  author?: string;
  permissions?: string[];
}

export interface UninstallOutcome {
  name: string;
  thirdParty: boolean;
  /** Where the file was moved (relative to the Musegram directory). */
  movedTo: string;
}

const VERSION_RE = /^\/\/ @musegram-plugin-version:\s*(\d+\.\d+\.\d+)\s*$/m;
export const SOURCE_FORMAT_VERSION = 1;
export const MAX_PLUGINS_PER_SOURCE = 500;
export const MAX_PLUGIN_FILE_BYTES = 2 * 1024 * 1024;
export const PLUGIN_PERMISSIONS = [
  "network",
  "filesystem",
  "exec",
  "telegram-admin",
  "credentials",
] as const;
const SEMVER_RE = /^\d+\.\d+\.\d+$/;
const SHA256_RE = /^[0-9a-f]{64}$/;
const SOURCE_ID_RE = /^[a-z0-9][a-z0-9_-]*$/;
const REQUEST_TIMEOUT_MS = 20000;
const MAX_RETRIES = 4;
const RETRYABLE_STATUS = new Set([429, 502, 503, 504]);

export function pluginsDir(): string {
  return path.join(process.cwd(), "plugins");
}
export function availableDir(): string {
  return path.join(process.cwd(), "plugins-available");
}
/**
 * Installed-but-not-enabled user plugins. Auto side-effect third-party
 * plugins land here on install and are only moved into plugins/ (and
 * loaded) when the user explicitly enables them (`.tpm enable <name>`
 * or the panel store button). The loader never scans this directory.
 */
export function disabledDir(): string {
  return path.join(process.cwd(), "plugins-disabled");
}
export function thirdPartyBackupDir(): string {
  return path.join(process.cwd(), "backups", "third-party");
}
export function localManifestPath(): string {
  return path.join(process.cwd(), "plugins.json");
}
export function enabledPluginPath(name: string): string {
  return path.join(pluginsDir(), `${name}.ts`);
}
export function availablePluginPath(name: string): string {
  return path.join(availableDir(), `${name}.ts`);
}
export function disabledPluginPath(name: string): string {
  return path.join(disabledDir(), `${name}.ts`);
}

/**
 * Classify plugin source by side effect. Auto = acts without a user
 * command: message listener, cron/timer task, or setup-time automation.
 * Pure command plugins (cmdHandlers only) are not auto and keep the
 * historical install-and-enable behaviour. Conservative on purpose:
 * a false positive only lands the plugin installed-but-disabled, the
 * user can still enable it explicitly.
 */
export function classifyPluginSource(content: string): {
  auto: boolean;
  kinds: string[];
} {
  const kinds: string[] = [];
  if (/\blistenMessageHandler(?!IgnoreEdited)\b/.test(content)) {
    kinds.push("监听");
  }
  if (
    /^\s+cronTasks\s*[?:=]/m.test(content) ||
    /cronManager|from\s+["']cron["']|node-cron|scheduleJob/.test(content)
  ) {
    kinds.push("定时");
  }
  if (/(?<!lifecycle\.)\bsetInterval\s*\(/.test(content)) {
    kinds.push("定时");
  }
  if (/^\s+(async\s+)?setup\s*\(/m.test(content)) {
    kinds.push("启动自动执行");
  }
  const uniq = [...new Set(kinds)];
  return { auto: uniq.length > 0, kinds: uniq };
}

export function hashContent(content: string): string {
  return createHash("sha256").update(content, "utf8").digest("hex");
}

export function parseVersionHeader(content: string): string | null {
  const m = content.match(VERSION_RE);
  return m ? m[1] : null;
}

/** SemVer numeric compare. Returns >0 if a>b, <0 if a<b, 0 if equal/invalid. */
export function compareVersions(a?: string | null, b?: string | null): number {
  if (!a || !b) return 0;
  const pa = a.split(".").map((n) => parseInt(n, 10) || 0);
  const pb = b.split(".").map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < 3; i++) {
    if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) - (pb[i] || 0);
  }
  return 0;
}

export function isValidPluginName(name: string): boolean {
  return /^[A-Za-z0-9][A-Za-z0-9_\-]*$/.test(name);
}

function listTsNames(dir: string): string[] {
  try {
    if (!fs.existsSync(dir)) return [];
    return fs
      .readdirSync(dir)
      .filter(
        (f) =>
          f.endsWith(".ts") &&
          !f.includes("backup") &&
          !f.endsWith(".d.ts") &&
          !f.endsWith(".deployed") &&
          !f.startsWith("_"),
      )
      .map((f) => f.replace(/\.ts$/, ""));
  } catch {
    return [];
  }
}
export function listEnabledPluginNames(): string[] {
  return listTsNames(pluginsDir());
}
export function listAvailablePluginNames(): string[] {
  return listTsNames(availableDir());
}
export function listDisabledPluginNames(): string[] {
  return listTsNames(disabledDir());
}

let localManifestCache: { mtimeMs: number; data: PluginCatalog } | null = null;
export function readLocalManifest(): PluginCatalog {
  try {
    const filePath = localManifestPath();
    const mtimeMs = fs.statSync(filePath).mtimeMs;
    if (localManifestCache && localManifestCache.mtimeMs === mtimeMs) {
      return localManifestCache.data;
    }
    const data = JSON.parse(fs.readFileSync(filePath, "utf8"));
    const manifest = data && typeof data === "object" ? data : {};
    localManifestCache = { mtimeMs, data: manifest };
    return manifest;
  } catch {
    return {};
  }
}

export function mergeHashHistory(
  ...sources: Array<Record<string, string | string[]> | undefined>
): Record<string, string[]> {
  const merged: Record<string, string[]> = {};
  for (const source of sources) {
    if (!source || typeof source !== "object" || Array.isArray(source)) continue;
    for (const [version, hashes] of Object.entries(source)) {
      if (!SEMVER_RE.test(version)) continue;
      const list = (Array.isArray(hashes) ? hashes : [hashes]).filter(
        (x): x is string =>
          typeof x === "string" && SHA256_RE.test(x.toLowerCase()),
      );
      if (!list.length) continue;
      const target = merged[version] || (merged[version] = []);
      for (const hash of list) {
        const normalized = hash.toLowerCase();
        if (!target.includes(normalized) && target.length < 50) {
          target.push(normalized);
        }
      }
    }
  }
  const sorted: Record<string, string[]> = {};
  for (const version of Object.keys(merged).sort(compareVersions)) {
    sorted[version] = merged[version];
  }
  return sorted;
}

export function syncLocalManifestEntry(name: string, entry: CatalogEntry): void {
  try {
    const manifest = readLocalManifest();
    const previous = manifest[name];
    const hashHistory = mergeHashHistory(
      previous?.hashHistory,
      entry.hashHistory,
      entry.version && entry.sha256
        ? { [entry.version]: [entry.sha256] }
        : undefined,
    );
    manifest[name] = {
      version: entry.version,
      desc: entry.desc || previous?.desc || "",
      sha256: entry.sha256,
      risk: entry.risk || previous?.risk,
      hashHistory: Object.keys(hashHistory).length ? hashHistory : undefined,
      source: entry.source || "official",
      url: entry.url,
    };
    const sorted: PluginCatalog = {};
    for (const key of Object.keys(manifest).sort((a, b) => a.localeCompare(b))) {
      sorted[key] = manifest[key];
    }
    fs.writeFileSync(localManifestPath(), JSON.stringify(sorted, null, 2) + "\n", "utf8");
  } catch (e) {
    console.error(`[pluginCatalog] 同步本地清单失败 ${name}:`, e);
  }
}

export function normalizeGithubUrl(input: string): string {
  try {
    const parsed = new URL(input);
    if (parsed.hostname === "github.com") {
      const parts = parsed.pathname.split("/").filter(Boolean);
      if (parts.length >= 5 && parts[2] === "blob") {
        const [owner, repo, , branch, ...rest] = parts;
        return `https://raw.githubusercontent.com/${owner}/${repo}/${branch}/${rest.join("/")}`;
      }
      return input;
    }
    if (parsed.hostname === "raw.githubusercontent.com") {
      parsed.search = "";
      return parsed.toString();
    }
    return input;
  } catch {
    return input;
  }
}

export function convertGithubToRawIndexUrl(url: string): string {
  try {
    const parsed = new URL(url);
    if (parsed.hostname === "github.com") {
      const parts = parsed.pathname.split("/").filter(Boolean);
      if (parts.length >= 2) {
        const [owner, repo, ...rest] = parts;
        const branch =
          rest.length >= 1 && rest[0] !== "blob" && rest[0] !== "tree"
            ? rest[0]
            : "main";
        return `https://raw.githubusercontent.com/${owner}/${repo}/${branch}/plugins.json`;
      }
    }
    return url;
  } catch {
    return url;
  }
}

export async function fetchWithRetry<T>(
  url: string,
  options?: { responseType?: "json" | "text"; timeout?: number },
): Promise<{ status: number; data: T }> {
  let lastError: unknown;
  const normalized = normalizeGithubUrl(url);
  for (let attempt = 0; attempt <= MAX_RETRIES; attempt++) {
    try {
      const res = await axios.get(normalized, {
        timeout: options?.timeout ?? REQUEST_TIMEOUT_MS,
        responseType: options?.responseType === "text" ? "text" : "json",
        validateStatus: () => true,
        headers: {
          "User-Agent": userAgent("TPM"),
          Accept: "application/json, text/plain, */*",
        },
      });
      if (RETRYABLE_STATUS.has(res.status) && attempt < MAX_RETRIES) {
        await new Promise((r) => setTimeout(r, 600 * Math.pow(2, attempt)));
        continue;
      }
      return { status: res.status, data: res.data as T };
    } catch (error) {
      lastError = error;
      const status = axios.isAxiosError(error) ? error.response?.status : undefined;
      if (status && !RETRYABLE_STATUS.has(status)) throw error;
      if (attempt < MAX_RETRIES) {
        await new Promise((r) => setTimeout(r, 600 * Math.pow(2, attempt)));
        continue;
      }
      throw error;
    }
  }
  throw lastError instanceof Error ? lastError : new Error(String(lastError));
}

export function getCustomSourceConfigPath(): string {
  return path.join(createDirectoryInAssets("tpm"), "source.json");
}
export function getSourcesConfigPath(): string {
  return path.join(createDirectoryInAssets("tpm"), "sources.json");
}

export interface RegisteredSource {
  url: string;
  /** Source id learned at registration; refreshed on each fetch. */
  id?: string;
  name?: string;
  addedAt?: number;
}

function writeSourcesConfig(list: RegisteredSource[]): void {
  fs.writeFileSync(
    getSourcesConfigPath(),
    JSON.stringify({ sources: list }, null, 2) + "\n",
    "utf8",
  );
  // The legacy single-source file is superseded by sources.json.
  try {
    const legacy = getCustomSourceConfigPath();
    if (fs.existsSync(legacy)) fs.unlinkSync(legacy);
  } catch { /* ignore */ }
}

/**
 * Registered third-party sources in register order. The legacy
 * single-source config (source.json) is migrated to sources.json on read.
 */
export async function getRegisteredSources(): Promise<RegisteredSource[]> {
  try {
    const cfgPath = getSourcesConfigPath();
    if (fs.existsSync(cfgPath)) {
      const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf-8"));
      const list = Array.isArray(cfg?.sources) ? cfg.sources : [];
      return list.filter(
        (x: any) => x && typeof x.url === "string" && x.url.trim(),
      );
    }
    const legacyPath = getCustomSourceConfigPath();
    if (fs.existsSync(legacyPath)) {
      const cfg = JSON.parse(fs.readFileSync(legacyPath, "utf-8"));
      if (cfg?.url) {
        const list = [{ url: String(cfg.url), addedAt: Date.now() }];
        writeSourcesConfig(list);
        return list;
      }
    }
  } catch { /* fall through to empty */ }
  return [];
}

export async function addRegisteredSource(
  url: string,
  meta?: { id?: string; name?: string },
): Promise<RegisteredSource[]> {
  const list = await getRegisteredSources();
  const indexUrl = convertGithubToRawIndexUrl(url);
  const existing = list.find(
    (x) => convertGithubToRawIndexUrl(x.url) === indexUrl,
  );
  if (existing) {
    if (meta?.id) existing.id = meta.id;
    if (meta?.name) existing.name = meta.name;
  } else {
    list.push({ url, id: meta?.id, name: meta?.name, addedAt: Date.now() });
  }
  writeSourcesConfig(list);
  return list;
}

/** Remove one source by id or URL; without argument clears all. */
export async function removeRegisteredSource(
  idOrUrl?: string,
): Promise<{ removed: RegisteredSource[]; remaining: RegisteredSource[] }> {
  const list = await getRegisteredSources();
  if (!idOrUrl) {
    writeSourcesConfig([]);
    return { removed: list, remaining: [] };
  }
  const key = idOrUrl.trim();
  const removed = list.filter(
    (x) =>
      x.id === key ||
      x.url === key ||
      convertGithubToRawIndexUrl(x.url) === convertGithubToRawIndexUrl(key),
  );
  const remaining = list.filter((x) => !removed.includes(x));
  writeSourcesConfig(remaining);
  return { removed, remaining };
}

/** Legacy single-source accessors, kept for existing callers. */
export async function getCustomSourceConfig(): Promise<{ url: string } | null> {
  const list = await getRegisteredSources();
  return list.length ? { url: list[0].url } : null;
}
export async function setCustomSourceConfig(url: string): Promise<void> {
  await addRegisteredSource(url);
}
export async function clearCustomSourceConfig(): Promise<void> {
  await removeRegisteredSource();
}

async function fetchIndex(url: string): Promise<unknown | null> {
  try {
    // 防 CDN 缓存：raw 清单删除插件后缓存最长数分钟，全部安装会装已删插件报错
    const bust = url.includes("?") ? `&t=${Date.now()}` : `?t=${Date.now()}`;
    const res = await fetchWithRetry<unknown>(url + bust);
    if (res.status === 200 && res.data && typeof res.data === "object") {
      return res.data;
    }
  } catch {
    /* caller falls back */
  }
  return null;
}

function cleanManifestDesc(raw: unknown): string {
  if (typeof raw !== "string") return "";
  const t = raw
    .replace(/<[^>]+>/g, "")
    .replace(/[ \t]+/g, " ")
    .replace(/\s*\n\s*/g, " ")
    .trim();
  return t.length > 120 ? t.slice(0, 120) + "…" : t;
}

function isHttpsUrl(raw: unknown): raw is string {
  if (typeof raw !== "string") return false;
  try {
    const u = new URL(raw);
    if (u.username || u.password) return false;
    if (u.protocol === "https:") return true;
    // Local development sources only; remote sources must use HTTPS.
    return (
      u.protocol === "http:" &&
      (u.hostname === "localhost" || u.hostname === "127.0.0.1")
    );
  } catch {
    return false;
  }
}

/** Derive a source id/author from a GitHub repository or manifest URL. */
export function deriveSourceIdentity(url: string): {
  id: string;
  name: string;
  author: string;
} {
  try {
    const u = new URL(convertGithubToRawIndexUrl(url));
    const parts = u.pathname.split("/").filter(Boolean);
    if (
      (u.hostname === "raw.githubusercontent.com" ||
        u.hostname === "github.com") &&
      parts.length >= 2
    ) {
      const [owner, repo] = parts;
      const id = `${owner}-${repo}`
        .toLowerCase()
        .replace(/[^a-z0-9_-]+/g, "-")
        .replace(/^-+|-+$/g, "");
      return { id: id || "third-party", name: repo, author: owner };
    }
    const host = u.hostname.replace(/[^a-z0-9]+/gi, "-").toLowerCase();
    return { id: host || "third-party", name: u.hostname, author: u.hostname };
  } catch {
    return { id: "third-party", name: "第三方源", author: "未知" };
  }
}

export interface ParsedSourceManifest {
  meta: Omit<PluginSourceInfo, "url" | "pluginCount" | "error">;
  plugins: PluginCatalog;
  warnings: string[];
  errors: string[];
}

/**
 * Validate and normalize one source manifest (format v1 envelope or legacy
 * flat map). Invalid entries are dropped with a warning; structural
 * problems are reported as errors and yield no plugins. Third-party
 * manifests can never claim official status.
 */
export function validateSourceManifest(
  data: unknown,
  opts: { url: string; official?: boolean },
): ParsedSourceManifest {
  const warnings: string[] = [];
  const errors: string[] = [];
  const identity = deriveSourceIdentity(opts.url);
  const fail = (
    meta: ParsedSourceManifest["meta"],
  ): ParsedSourceManifest => ({ meta, plugins: {}, warnings, errors });

  if (!data || typeof data !== "object" || Array.isArray(data)) {
    errors.push("清单不是 JSON 对象");
    return fail({
      id: opts.official ? "official" : identity.id,
      name: opts.official ? "官方源" : identity.name,
      author: opts.official ? "EAlyce" : identity.author,
      official: !!opts.official,
      legacy: true,
      formatVersion: 0,
      warnings,
    });
  }

  const root = data as Record<string, any>;
  const envelope =
    root.plugins && typeof root.plugins === "object" && !Array.isArray(root.plugins)
      ? root
      : null;
  const legacy = !envelope;
  const rawPlugins: Record<string, any> = envelope ? envelope.plugins : root;

  let meta: ParsedSourceManifest["meta"];
  if (opts.official) {
    meta = {
      id: "official",
      name: "官方源",
      author: "EAlyce",
      homepage: "https://github.com/EAlyce/Musegram",
      description: "Musegram 官方插件，随框架单仓分发",
      official: true,
      legacy,
      formatVersion: envelope ? Number(envelope.formatVersion) || 0 : 0,
      warnings,
    };
  } else if (envelope) {
    const formatVersion = Number(envelope.formatVersion);
    const src = envelope.source && typeof envelope.source === "object"
      ? envelope.source
      : {};
    const id = typeof src.id === "string" ? src.id.trim().toLowerCase() : "";
    meta = {
      id: SOURCE_ID_RE.test(id) && id !== "official" ? id : identity.id,
      name:
        typeof src.name === "string" && src.name.trim()
          ? src.name.trim().slice(0, 40)
          : identity.name,
      author:
        typeof src.author === "string" && src.author.trim()
          ? src.author.trim().slice(0, 40)
          : identity.author,
      homepage: isHttpsUrl(src.homepage) ? src.homepage : undefined,
      description: cleanManifestDesc(src.description) || undefined,
      official: false,
      legacy: false,
      formatVersion: Number.isFinite(formatVersion) ? formatVersion : 0,
      warnings,
    };
    if (!Number.isFinite(formatVersion) || formatVersion < 1) {
      errors.push("清单缺少有效的 formatVersion");
    } else if (formatVersion > SOURCE_FORMAT_VERSION) {
      errors.push(
        `清单格式版本 ${formatVersion} 高于框架支持的 ${SOURCE_FORMAT_VERSION}，请升级 Musegram`,
      );
    }
    if (id === "official") warnings.push("第三方源不得使用 official 作为源 id，已改判");
    if (!SOURCE_ID_RE.test(id)) warnings.push("source.id 不合规，已按仓库地址推导");
    if (typeof src.name !== "string" || !src.name.trim())
      warnings.push("source.name 缺失，已按仓库名推导");
    if (typeof src.author !== "string" || !src.author.trim())
      warnings.push("source.author 缺失，已按仓库作者推导");
  } else {
    meta = {
      id: identity.id,
      name: identity.name,
      author: identity.author,
      official: false,
      legacy: true,
      formatVersion: 0,
      warnings,
    };
    warnings.push("旧格式清单（无信封），建议源作者升级到标准格式 v1");
  }
  if (errors.length) return fail(meta);

  const names = Object.keys(rawPlugins);
  if (names.length > MAX_PLUGINS_PER_SOURCE) {
    errors.push(`插件数 ${names.length} 超过单源上限 ${MAX_PLUGINS_PER_SOURCE}`);
    return fail(meta);
  }

  const plugins: PluginCatalog = {};
  for (const name of names) {
    const raw = rawPlugins[name];
    if (!isValidPluginName(name)) {
      warnings.push(`${name}: 插件名不合规，已剔除`);
      continue;
    }
    if (isBuiltinPlugin(name)) {
      // Built-in system plugins never enter the store and cannot be
      // shadowed by a same-name source entry.
      warnings.push(`${name}: 内置系统插件，不进商城，已剔除`);
      continue;
    }
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      warnings.push(`${name}: 条目不是对象，已剔除`);
      continue;
    }
    const url = normalizeGithubUrl(String(raw.url || ""));
    if (!isHttpsUrl(url)) {
      warnings.push(`${name}: url 不是合法 HTTPS 直链，已剔除`);
      continue;
    }
    const version =
      typeof raw.version === "string" && SEMVER_RE.test(raw.version)
        ? raw.version
        : undefined;
    if (!version && !legacy) {
      warnings.push(`${name}: version 不是 SemVer，已剔除`);
      continue;
    }
    if (!version) warnings.push(`${name}: 缺少 version，按旧格式兼容`);
    const sha256 =
      typeof raw.sha256 === "string" && SHA256_RE.test(raw.sha256.toLowerCase())
        ? raw.sha256.toLowerCase()
        : undefined;
    if (!sha256) {
      warnings.push(`${name}: sha256 缺失或不合规，已剔除，拒绝下载`);
      continue;
    }
    if (raw.source === "official" && !opts.official) {
      warnings.push(`${name}: 第三方条目自称 official，已改判第三方`);
    }
    const permissions = Array.isArray(raw.permissions)
      ? raw.permissions.filter((x: any) =>
          (PLUGIN_PERMISSIONS as readonly string[]).includes(x),
        )
      : undefined;
    const declaredRisk: PluginRisk | undefined = ["low", "medium", "high"].includes(
      raw.risk,
    )
      ? raw.risk
      : undefined;
    if (raw.risk !== undefined && !declaredRisk) {
      warnings.push(`${name}: risk 不合规，已按权限与插件名推导`);
    }
    const risk: PluginRisk =
      declaredRisk === "high" ||
      HIGH_RISK_PLUGIN_NAMES.has(name) ||
      permissions?.some((x: string) => x === "exec" || x === "credentials")
        ? "high"
        : declaredRisk ||
          (permissions?.some(
            (x: string) => x === "telegram-admin" || x === "filesystem",
          )
            ? "medium"
            : legacy
              ? "medium"
              : "low");
    const hashHistory = mergeHashHistory(
      raw.hashHistory && typeof raw.hashHistory === "object"
        ? raw.hashHistory
        : undefined,
      version ? { [version]: [sha256] } : undefined,
    );
    plugins[name] = {
      url,
      desc: cleanManifestDesc(raw.desc),
      version,
      sha256,
      risk,
      hashHistory: Object.keys(hashHistory).length ? hashHistory : undefined,
      source: opts.official ? "official" : "third-party",
      sourceId: meta.id,
      sourceName: meta.name,
      author:
        typeof raw.author === "string" && raw.author.trim()
          ? raw.author.trim().slice(0, 40)
          : meta.author,
      license:
        typeof raw.license === "string" ? raw.license.slice(0, 40) : undefined,
      homepage: isHttpsUrl(raw.homepage) ? raw.homepage : meta.homepage,
      minMusegramVersion:
        typeof raw.minMusegramVersion === "string" &&
        SEMVER_RE.test(raw.minMusegramVersion)
          ? raw.minMusegramVersion
          : undefined,
      permissions: permissions?.length ? permissions : undefined,
      commands: Array.isArray(raw.commands)
        ? raw.commands.filter((x: any) => typeof x === "string").slice(0, 20)
        : undefined,
      dependencies: Array.isArray(raw.dependencies)
        ? raw.dependencies
            .filter((x: any) => typeof x === "string")
            .slice(0, 20)
        : undefined,
    };
  }
  return { meta, plugins, warnings, errors };
}

/** Fetch, validate and register one third-party source. Throws on failure. */
export async function fetchAndValidateSource(
  url: string,
): Promise<ParsedSourceManifest & { indexUrl: string }> {
  const indexUrl = convertGithubToRawIndexUrl(url);
  const res = await fetchWithRetry<unknown>(indexUrl, { timeout: 15000 });
  if (res.status !== 200 || !res.data || typeof res.data !== "object") {
    throw new Error(`无法验证插件源 (HTTP ${res.status})，请确保仓库包含 plugins.json`);
  }
  const parsed = validateSourceManifest(res.data, { url });
  if (parsed.errors.length) {
    throw new Error(`插件源清单不合规: ${parsed.errors.join("；")}`);
  }
  if (!Object.keys(parsed.plugins).length) {
    throw new Error("插件源清单中没有可用插件条目");
  }
  return { ...parsed, indexUrl };
}

/**
 * Official catalog (single repo, local manifest fallback) merged with all
 * registered third-party sources. Later sources win name conflicts and
 * third-party sources win over the official source; shadowed official
 * entries are flagged conflictWithOfficial on the winning entry. A source
 * that fails to fetch is reported in `sources` and does not affect others.
 */
export async function getPluginCatalog(): Promise<CatalogResult> {
  const sources: PluginSourceInfo[] = [];
  const bySource: Record<string, PluginCatalog> = {};
  const merged: PluginCatalog = {};

  let officialData = await fetchIndex(OFFICIAL_INDEX_URL);
  let origin: CatalogResult["origin"] = "official";
  if (!officialData) {
    const local = readLocalManifest();
    if (Object.keys(local).length > 0) {
      officialData = local;
      origin = "local";
    }
  }
  if (officialData) {
    const parsed = validateSourceManifest(officialData, {
      url: OFFICIAL_INDEX_URL,
      official: true,
    });
    bySource["official"] = parsed.plugins;
    for (const [name, entry] of Object.entries(parsed.plugins)) {
      merged[name] = entry;
    }
    sources.push({
      ...parsed.meta,
      url: OFFICIAL_INDEX_URL,
      pluginCount: Object.keys(parsed.plugins).length,
      error: parsed.errors.length ? parsed.errors.join("；") : undefined,
    });
  } else {
    origin = "none";
    bySource["official"] = {};
    sources.push({
      id: "official",
      name: "官方源",
      author: "EAlyce",
      url: OFFICIAL_INDEX_URL,
      official: true,
      legacy: true,
      formatVersion: 0,
      pluginCount: 0,
      error: "官方清单拉取失败且无本地清单",
      warnings: [],
    });
  }
  const officialNames = new Set(Object.keys(bySource["official"]));

  const registered = await getRegisteredSources();
  for (const reg of registered) {
    const indexUrl = convertGithubToRawIndexUrl(reg.url);
    const data = await fetchIndex(indexUrl);
    if (!data) {
      const identity = deriveSourceIdentity(reg.url);
      const id = reg.id || identity.id;
      bySource[id] = bySource[id] || {};
      sources.push({
        id,
        name: reg.name || identity.name,
        author: identity.author,
        url: reg.url,
        official: false,
        legacy: true,
        formatVersion: 0,
        pluginCount: 0,
        error: "清单拉取失败",
        warnings: [],
      });
      continue;
    }
    const parsed = validateSourceManifest(data, { url: reg.url });
    const id = parsed.meta.id;
    // Two registered sources resolving to the same id: keep both listed,
    // entries merge under that id with the later source winning.
    bySource[id] = { ...(bySource[id] || {}), ...parsed.plugins };
    for (const [name, entry] of Object.entries(parsed.plugins)) {
      merged[name] = officialNames.has(name)
        ? { ...entry, conflictWithOfficial: true }
        : entry;
    }
    sources.push({
      ...parsed.meta,
      url: reg.url,
      pluginCount: Object.keys(parsed.plugins).length,
      error: parsed.errors.length ? parsed.errors.join("；") : undefined,
    });
  }

  return {
    catalog: merged,
    origin,
    customSource: registered[0]?.url || null,
    sources,
    bySource,
  };
}

function readFileOrNull(filePath: string): string | null {
  try {
    return fs.existsSync(filePath) ? fs.readFileSync(filePath, "utf8") : null;
  } catch {
    return null;
  }
}

/**
 * Classify one plugin against the catalog.
 * Third-party when: not in the official catalog, catalog source is not
 * official, or the enabled copy's hash differs from the manifest hash while
 * its header version is the same as (or missing vs) the manifest version
 * (locally modified / replaced copy). An older official copy awaiting
 * update is not third-party.
 */
export function getPluginState(name: string, catalog: PluginCatalog): PluginState {
  const entry = catalog[name];
  const enabledContent = readFileOrNull(enabledPluginPath(name));
  const disabledContent = readFileOrNull(disabledPluginPath(name));
  const availableContent = readFileOrNull(availablePluginPath(name));
  const enabledVersion = enabledContent ? parseVersionHeader(enabledContent) : null;
  const availableVersion = availableContent
    ? parseVersionHeader(availableContent)
    : null;
  const remoteVersion = entry?.version || null;

  // Pre-merge enabled copies have no version header. If the body matches
  // the official available copy (ignoring the header line) or matches the
  // manifest hash once the header is injected, it is the official copy at
  // that version, not a third-party modification.
  const stripHeader = (content: string) =>
    content.replace(/^\/\/ @musegram-plugin-version:\s*\d+\.\d+\.\d+\s*\n/, "");
  let matchesOfficialBody = false;
  if (enabledContent !== null && entry && (!entry.source || entry.source === "official")) {
    if (
      availableContent !== null &&
      stripHeader(enabledContent) === stripHeader(availableContent)
    ) {
      matchesOfficialBody = true;
    } else if (
      entry.sha256 &&
      !enabledVersion &&
      remoteVersion &&
      hashContent(
        `// @musegram-plugin-version: ${remoteVersion}\n${enabledContent}`,
      ) === entry.sha256
    ) {
      matchesOfficialBody = true;
    }
  }
  const disabledVersion = disabledContent
    ? parseVersionHeader(disabledContent)
    : null;
  const localVersion =
    enabledVersion ||
    disabledVersion ||
    (matchesOfficialBody ? availableVersion || remoteVersion : null) ||
    availableVersion;
  const localContent = enabledContent ?? disabledContent;
  const cls = localContent
    ? classifyPluginSource(localContent)
    : { auto: false, kinds: [] as string[] };

  const officialEntry =
    !!entry && (!entry.source || entry.source === "official");
  const knownHashes = new Set<string>();
  if (officialEntry) {
    if (entry.sha256) knownHashes.add(entry.sha256.toLowerCase());
    for (const hashes of Object.values(entry.hashHistory || {})) {
      for (const hash of hashes) knownHashes.add(hash.toLowerCase());
    }
  }
  let thirdParty = false;
  let modified = false;
  if (disabledContent !== null && enabledContent === null) {
    if (!entry || !officialEntry) {
      thirdParty = true;
    } else if (!knownHashes.has(hashContent(disabledContent))) {
      thirdParty = true;
      modified = true;
    }
  }
  if (enabledContent !== null) {
    if (!entry || !officialEntry) {
      thirdParty = true;
    } else if (
      !matchesOfficialBody &&
      !knownHashes.has(hashContent(enabledContent))
    ) {
      thirdParty = true;
      modified = true;
    }
  }
  if (
    enabledContent === null &&
    disabledContent === null &&
    availableContent !== null
  ) {
    if (!entry) {
      thirdParty = true;
    } else if (
      officialEntry &&
      !knownHashes.has(hashContent(availableContent))
    ) {
      thirdParty = true;
      modified = true;
    }
  }

  const hasUpdate =
    (enabledContent !== null || disabledContent !== null) &&
    !!remoteVersion &&
    (compareVersions(remoteVersion, localVersion) > 0 || modified);

  return {
    name,
    enabled: enabledContent !== null,
    installedDisabled: disabledContent !== null && enabledContent === null,
    auto: cls.auto,
    autoKinds: cls.kinds,
    available: availableContent !== null,
    localVersion,
    remoteVersion,
    thirdParty,
    modified,
    risk: entry?.risk || (HIGH_RISK_PLUGIN_NAMES.has(name) ? "high" : undefined),
    hasUpdate,
    inCatalog: !!entry,
  };
}

function timestampSuffix(date = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return (
    `${date.getFullYear()}${pad(date.getMonth() + 1)}${pad(date.getDate())}` +
    `-${pad(date.getHours())}${pad(date.getMinutes())}${pad(date.getSeconds())}`
  );
}

/** Copy one plugin file into backups/third-party/. Returns relative path. */
export function backupPluginFile(name: string, src: string): string {
  const dir = thirdPartyBackupDir();
  fs.mkdirSync(dir, { recursive: true });
  let dest = path.join(dir, `${name}.${timestampSuffix()}.ts`);
  let counter = 1;
  while (fs.existsSync(dest)) {
    dest = path.join(dir, `${name}.${timestampSuffix()}.${counter++}.ts`);
  }
  fs.copyFileSync(src, dest);
  return path.relative(process.cwd(), dest);
}

/** Copy the enabled file into backups/third-party/. Returns relative path. */
export function backupThirdPartyPlugin(name: string): string {
  return backupPluginFile(name, enabledPluginPath(name));
}

function ensureDirs(): void {
  fs.mkdirSync(pluginsDir(), { recursive: true });
  fs.mkdirSync(disabledDir(), { recursive: true });
  fs.mkdirSync(availableDir(), { recursive: true });
}

/**
 * Download one plugin file with trust checks: HTTPS only, size cap, and
 * SHA-256 verification whenever the manifest declares a hash. A hash
 * mismatch is rejected before anything is written. Legacy entries without
 * a hash download with a warning instead.
 */
export async function downloadVerifiedPlugin(
  name: string,
  entry: CatalogEntry,
): Promise<{ content: string; warning?: string }> {
  if (!entry?.url) throw new Error(`未找到插件 ${name} 的远程资源`);
  if (!entry.sha256 || !SHA256_RE.test(entry.sha256.toLowerCase())) {
    throw new Error(`插件 ${name} 清单未声明有效 sha256，已拒绝下载`);
  }
  if (!isHttpsUrl(normalizeGithubUrl(entry.url))) {
    throw new Error(`插件 ${name} 的下载地址不是合法 HTTPS 直链，已拒绝`);
  }
  const res = await fetchWithRetry<string>(entry.url, { responseType: "text" });
  if (res.status !== 200 || typeof res.data !== "string") {
    throw new Error(`无法下载插件 ${name} (HTTP ${res.status})`);
  }
  if (Buffer.byteLength(res.data, "utf8") > MAX_PLUGIN_FILE_BYTES) {
    throw new Error(`插件 ${name} 文件超过 ${MAX_PLUGIN_FILE_BYTES / 1024 / 1024} MB 上限，已拒绝`);
  }
  if (hashContent(res.data) !== entry.sha256.toLowerCase()) {
    throw new Error(`插件 ${name} 哈希校验失败，下载内容与清单不一致，已拒绝写入`);
  }
  return { content: res.data };
}

/**
 * Install / enable one plugin with version comparison:
 * - remote newer than local: download, enable, refresh plugins-available/
 *   and the local manifest; a third-party enabled copy is backed up first.
 * - same version: enable the local plugins-available/ copy (no download).
 * - local newer: keep and enable the local copy, never overwrite it. * Legacy catalogs without versions fall back to: local copy if present,
 * otherwise download.
 *
 * Auto side-effect rule: a plugin that registers a message listener,
 * cron/timer task or setup-time automation (e.g. auto-deleting command
 * messages) is NEVER enabled by installing. A fresh install lands in
 * plugins-disabled/ and only an explicit user action (`.tpm enable
 * <name>` / panel 启用 button) moves it into plugins/ and loads it.
 * Updating a plugin the user already enabled keeps it enabled. Pure
 * command plugins keep the historical install-and-enable behaviour.
 */
export async function installPluginByName(
  name: string,
  catalog: PluginCatalog,
  opts?: { confirmHighRisk?: boolean },
): Promise<InstallOutcome> {
  if (!isValidPluginName(name)) throw new Error(`非法插件名: ${name}`);
  if (isBuiltinPlugin(name)) {
    throw new Error(`插件 ${name} 已内置随框架启用，无需安装（设置页「内置插件」可开关）`);
  }
  ensureDirs();
  const entry = catalog[name];
  const state = getPluginState(name, catalog);
  const enabledPath = enabledPluginPath(name);
  const disabledPath = disabledPluginPath(name);
  const availablePath = availablePluginPath(name);
  const wasEnabled = state.enabled;
  if (
    entry &&
    isHighRiskPlugin(name, entry) &&
    !state.enabled &&
    !opts?.confirmHighRisk
  ) {
    throw new Error(
      `插件 ${name} 为高危插件（risk=high），未安装；单独安装需二次确认，请用 tpm i ${name} -f`,
    );
  }

  const download = async (): Promise<InstallOutcome> => {
    if (!entry?.url) throw new Error(`未找到插件 ${name} 的远程资源`);
    const { content: downloaded, warning } = await downloadVerifiedPlugin(name, entry);
    const res = { data: downloaded };
    const cls = classifyPluginSource(res.data);
    // Fresh install of an auto side-effect plugin: installed, NOT enabled.
    const landDisabled = !wasEnabled && (cls.auto || state.installedDisabled);
    let backupPath: string | undefined;
    if ((state.enabled || state.installedDisabled) && state.thirdParty) {
      backupPath = backupPluginFile(
        name,
        state.enabled ? enabledPath : disabledPath,
      );
    }
    fs.writeFileSync(landDisabled ? disabledPath : enabledPath, res.data, "utf8");
    if (!landDisabled && fs.existsSync(disabledPath)) {
      fs.unlinkSync(disabledPath);
    }
    // Official copies also refresh plugins-available/ + local manifest.
    if (!entry.source || entry.source === "official") {
      fs.writeFileSync(availablePath, res.data, "utf8");
      syncLocalManifestEntry(name, {
        ...entry,
        version: entry.version || parseVersionHeader(res.data) || undefined,
        sha256: hashContent(res.data),
      });
    }
    return {
      name,
      action: landDisabled
        ? "installed-disabled"
        : state.enabled
          ? "updated"
          : "remote",
      enabled: !landDisabled,
      auto: cls.auto,
      autoKinds: cls.kinds,
      version: parseVersionHeader(res.data) || entry.version || null,
      remoteVersion: entry.version || null,
      thirdParty: !!entry.source && entry.source !== "official",
      risk: entry.risk,
      backupPath,
      warning,
      sourceId: entry.sourceId,
      sourceName: entry.sourceName,
      author: entry.author,
      permissions: entry.permissions,
    };
  };

  const enableLocal = (action: InstallOutcome["action"]): InstallOutcome => {
    if (state.enabled) {
      return {
        name,
        action,
        enabled: true,
        auto: state.auto,
        autoKinds: state.autoKinds,
        version: state.localVersion,
        remoteVersion: state.remoteVersion,
        thirdParty: state.thirdParty,
        risk: state.risk,
      };
    }
    const srcPath = state.installedDisabled ? disabledPath : availablePath;
    const content = readFileOrNull(srcPath) || "";
    const cls = classifyPluginSource(content);
    if (cls.auto) {
      // Auto side-effect: installing never enables it.
      if (!state.installedDisabled) fs.copyFileSync(srcPath, disabledPath);
      return {
        name,
        action: "installed-disabled",
        enabled: false,
        auto: true,
        autoKinds: cls.kinds,
        version: state.localVersion,
        remoteVersion: state.remoteVersion,
        thirdParty: state.thirdParty,
        risk: state.risk,
      };
    }
    fs.copyFileSync(srcPath, enabledPath);
    if (state.installedDisabled && fs.existsSync(disabledPath)) {
      fs.unlinkSync(disabledPath);
    }
    return {
      name,
      action,
      enabled: true,
      auto: false,
      autoKinds: [],
      version: state.localVersion,
      remoteVersion: state.remoteVersion,
      thirdParty: state.thirdParty,
      risk: state.risk,
    };
  };

  if (!entry) {
    if (state.available || state.enabled || state.installedDisabled) {
      return enableLocal("local");
    }
    throw new Error(`未找到插件 ${name} 的远程资源`);
  }

  const remoteVersion = entry.version || null;
  if (remoteVersion && state.localVersion) {
    const cmp = compareVersions(remoteVersion, state.localVersion);
    if (cmp > 0) {
      // The local plugins-available/ copy is already at the remote
      // version (and matches the manifest hash): enable it locally
      // instead of downloading the same file again.
      const availableContent = readFileOrNull(availablePath);
      if (
        availableContent !== null &&
        parseVersionHeader(availableContent) === remoteVersion &&
        !!entry.sha256 &&
        hashContent(availableContent) === entry.sha256
      ) {
        let backupPath: string | undefined;
        if ((state.enabled || state.installedDisabled) && state.thirdParty) {
          backupPath = backupPluginFile(
            name,
            state.enabled ? enabledPath : disabledPath,
          );
        }
        const cls = classifyPluginSource(availableContent);
        const landDisabled = !wasEnabled && (cls.auto || state.installedDisabled);
        fs.copyFileSync(
          availablePath,
          landDisabled ? disabledPath : enabledPath,
        );
        return {
          name,
          action: landDisabled
            ? "installed-disabled"
            : state.enabled
              ? "updated"
              : "local",
          enabled: !landDisabled,
          auto: cls.auto,
          autoKinds: cls.kinds,
          version: remoteVersion,
          remoteVersion,
          thirdParty: false,
          risk: entry.risk,
          backupPath,
        };
      }
      return download();
    }
    if (cmp < 0) {
      if (state.modified) {
        const availableContent = readFileOrNull(availablePath);
        if (
          availableContent !== null &&
          entry.sha256 &&
          hashContent(availableContent) === entry.sha256 &&
          (state.enabled || state.installedDisabled)
        ) {
          const backupPath = backupPluginFile(
            name,
            state.enabled ? enabledPath : disabledPath,
          );
          const cls = classifyPluginSource(availableContent);
          const landDisabled =
            !wasEnabled && (cls.auto || state.installedDisabled);
          fs.copyFileSync(
            availablePath,
            landDisabled ? disabledPath : enabledPath,
          );
          return {
            name,
            action: landDisabled
              ? "installed-disabled"
              : state.enabled
                ? "updated"
                : "local",
            enabled: !landDisabled,
            auto: cls.auto,
            autoKinds: cls.kinds,
            version: remoteVersion,
            remoteVersion,
            thirdParty: false,
            risk: entry.risk,
            backupPath,
          };
        }
        return download();
      }
      if (state.enabled || state.available || state.installedDisabled) {
        return enableLocal("local-newer");
      }
      return download();
    }
    // Same version.
    if (state.enabled && !state.thirdParty) {
      return {
        name,
        action: "already",
        enabled: true,
        auto: state.auto,
        autoKinds: state.autoKinds,
        version: state.localVersion,
        remoteVersion,
        thirdParty: false,
        risk: entry.risk,
      };
    }
    if (state.installedDisabled && !state.modified) {
      return {
        name,
        action: "already",
        enabled: false,
        auto: state.auto,
        autoKinds: state.autoKinds,
        version: state.localVersion,
        remoteVersion,
        thirdParty: state.thirdParty,
        risk: state.risk,
      };
    }
    if (state.available) {
      const availableContent = readFileOrNull(availablePath);
      if (
        !availableContent ||
        !entry.sha256 ||
        hashContent(availableContent) !== entry.sha256
      ) {
        return download();
      }
      if ((state.enabled || state.installedDisabled) && state.thirdParty) {
        const backupPath = backupPluginFile(
          name,
          state.enabled ? enabledPath : disabledPath,
        );
        const cls = classifyPluginSource(availableContent);
        const landDisabled =
          !wasEnabled && (cls.auto || state.installedDisabled);
        fs.copyFileSync(
          availablePath,
          landDisabled ? disabledPath : enabledPath,
        );
        return {
          name,
          action: landDisabled ? "installed-disabled" : "local",
          enabled: !landDisabled,
          auto: cls.auto,
          autoKinds: cls.kinds,
          version: remoteVersion,
          remoteVersion,
          thirdParty: false,
          risk: entry.risk,
          backupPath,
        };
      }
      return enableLocal("local");
    }
    return download();
  }

  // No version information on one side (legacy/custom catalog or a local
  // copy without a header): prefer the local copy, else download. An
  // enabled copy without a header that differs from the manifest hash is
  // third-party (see getPluginState) and is not silently overwritten.
  if (state.enabled) {
    return {
      name,
      action: "already",
      enabled: true,
      auto: state.auto,
      autoKinds: state.autoKinds,
      version: state.localVersion,
      remoteVersion,
      thirdParty: state.thirdParty,
      risk: state.risk,
    };
  }
  if (state.modified) return download();
  if (state.available || state.installedDisabled) return enableLocal("local");
  return download();
}

/**
 * Explicitly enable an installed-but-disabled user plugin: move it from
 * plugins-disabled/ into plugins/. Caller loads it afterwards. This is
 * the only path that enables an auto side-effect plugin.
 */
export function enablePluginByName(name: string): {
  name: string;
  alreadyEnabled: boolean;
} {
  if (!isValidPluginName(name)) throw new Error(`非法插件名: ${name}`);
  if (isBuiltinPlugin(name)) {
    throw new Error(`插件 ${name} 为内置插件，在设置页「内置插件」开关`);
  }
  ensureDirs();
  const src = disabledPluginPath(name);
  const dest = enabledPluginPath(name);
  if (fs.existsSync(dest)) return { name, alreadyEnabled: true };
  if (!fs.existsSync(src)) {
    // Explicit enable of an official feature plugin that is only
    // downloaded (plugins-available/): copy it into plugins/. This is
    // a deliberate user command, so auto side-effect plugins may be
    // enabled this way; installing alone never enables them.
    const avail = availablePluginPath(name);
    if (fs.existsSync(avail)) {
      fs.copyFileSync(avail, dest);
      return { name, alreadyEnabled: false };
    }
    throw new Error(`插件 ${name} 未安装，先用 .tpm i ${name} 安装`);
  }
  fs.renameSync(src, dest);
  return { name, alreadyEnabled: false };
}

/** Explicitly disable an enabled user plugin (move back, keep file). */
export function disablePluginByName(name: string): {
  name: string;
  alreadyDisabled: boolean;
} {
  if (!isValidPluginName(name)) throw new Error(`非法插件名: ${name}`);
  if (isBuiltinPlugin(name)) {
    throw new Error(`插件 ${name} 为内置插件，在设置页「内置插件」开关`);
  }
  ensureDirs();
  const src = enabledPluginPath(name);
  const dest = disabledPluginPath(name);
  if (!fs.existsSync(src)) {
    if (fs.existsSync(dest)) return { name, alreadyDisabled: true };
    throw new Error(`插件 ${name} 未安装`);
  }
  if (fs.existsSync(dest)) fs.unlinkSync(dest);
  fs.renameSync(src, dest);
  return { name, alreadyDisabled: false };
}

/**
 * Update one enabled plugin. Returns null when there is nothing to update
 * (no newer remote version; with `force`, a same-version third-party copy
 * is also overwritten after backup). Legacy catalogs without versions
 * compare file content.
 */
export async function updatePluginByName(
  name: string,
  catalog: PluginCatalog,
  opts?: { force?: boolean },
): Promise<InstallOutcome | null> {
  if (!isValidPluginName(name)) throw new Error(`非法插件名: ${name}`);
  const entry = catalog[name];
  const state = getPluginState(name, catalog);
  if ((!state.enabled && !state.installedDisabled) || !entry?.url) return null;

  if (entry.version && state.localVersion) {
    const cmp = compareVersions(entry.version, state.localVersion);
    if (cmp > 0) {
      return installPluginByName(name, catalog, { confirmHighRisk: true });
    }
    if (cmp <= 0 && opts?.force && state.thirdParty) {
      return installPluginByName(name, catalog, { confirmHighRisk: true });
    }
    return null;
  }

  // Legacy / custom catalog without versions: content comparison.
  const { content: downloaded, warning } = await downloadVerifiedPlugin(name, entry);
  const res = { data: downloaded };
  const targetPath = state.enabled
    ? enabledPluginPath(name)
    : disabledPluginPath(name);
  const current = readFileOrNull(targetPath) || "";
  if (hashContent(current) === hashContent(res.data)) return null;
  if (state.thirdParty && !opts?.force) return null;
  let backupPath: string | undefined;
  if (state.thirdParty && (state.enabled || state.installedDisabled)) {
    backupPath = backupPluginFile(
      name,
      state.enabled ? enabledPluginPath(name) : disabledPluginPath(name),
    );
  }
  ensureDirs();
  fs.writeFileSync(targetPath, res.data, "utf8");
  if (!entry.source || entry.source === "official") {
    fs.writeFileSync(availablePluginPath(name), res.data, "utf8");
    syncLocalManifestEntry(name, {
      ...entry,
      version: parseVersionHeader(res.data) || undefined,
      sha256: hashContent(res.data),
    });
  }
  const cls = classifyPluginSource(res.data);
  return {
    name,
    action: "updated",
    enabled: state.enabled,
    auto: cls.auto,
    autoKinds: cls.kinds,
    version: parseVersionHeader(res.data) || entry.version || null,
    remoteVersion: entry.version || null,
    thirdParty: !!entry.source && entry.source !== "official",
    risk: entry.risk,
    backupPath,
    warning,
    sourceId: entry.sourceId,
    sourceName: entry.sourceName,
    author: entry.author,
    permissions: entry.permissions,
  };
}

/**
 * Uninstall: official plugins move back to plugins-available/, third-party
 * plugins move into backups/third-party/ with a timestamp. Files are never
 * deleted outright.
 */
export function uninstallPluginByName(
  name: string,
  catalog: PluginCatalog,
): UninstallOutcome {
  if (!isValidPluginName(name)) throw new Error(`非法插件名: ${name}`);
  const state = getPluginState(name, catalog);
  const src = fs.existsSync(enabledPluginPath(name))
    ? enabledPluginPath(name)
    : disabledPluginPath(name);
  if (!fs.existsSync(src)) throw new Error(`未找到插件 ${name}`);
  ensureDirs();

  if (state.thirdParty) {
    const dir = thirdPartyBackupDir();
    fs.mkdirSync(dir, { recursive: true });
    let dest = path.join(dir, `${name}.${timestampSuffix()}.ts`);
    let counter = 1;
    while (fs.existsSync(dest)) {
      dest = path.join(dir, `${name}.${timestampSuffix()}.${counter++}.ts`);
    }
    fs.renameSync(src, dest);
    return { name, thirdParty: true, movedTo: path.relative(process.cwd(), dest) };
  }

  const dest = availablePluginPath(name);
  const existing = readFileOrNull(dest);
  const enabledContent = readFileOrNull(src) || "";
  if (existing !== null) {
    const existingVersion = parseVersionHeader(existing);
    const enabledVersion = parseVersionHeader(enabledContent);
    // Keep the newer official copy in plugins-available/.
    if (compareVersions(existingVersion, enabledVersion) > 0) {
      fs.unlinkSync(src);
      return {
        name,
        thirdParty: false,
        movedTo: path.relative(process.cwd(), dest),
      };
    }
  }
  fs.renameSync(src, dest);
  return { name, thirdParty: false, movedTo: path.relative(process.cwd(), dest) };
}

/* ------------------------------------------------------------------ */
/* Panel batch upload: user-supplied .ts files, inspect then install.  */
/* ------------------------------------------------------------------ */

/** Single-batch cap for panel plugin uploads. */
export const MAX_UPLOAD_FILES_PER_BATCH = 50;

export interface UploadedPluginCandidate {
  /** Original file name as picked by the user (basename only). */
  fileName: string;
  /** Plugin name derived from the file name ("" when unusable). */
  name: string;
  sizeBytes: number;
  /** Looks like a Musegram plugin (cmdHandlers + Plugin subclass/default export). */
  isPlugin: boolean;
  /** May be selected for install. */
  installable: boolean;
  /** Why it cannot be installed (empty when installable). */
  reasons: string[];
  version: string | null;
  desc: string;
  commands: string[];
  auto: boolean;
  autoKinds: string[];
  /** Human-readable conflict / overwrite notes, shown before install. */
  conflicts: string[];
  /** Existing state the upload would land on. */
  existing: "enabled" | "disabled" | "available" | "builtin" | "none";
  /** Catalog version when the name exists in a source manifest. */
  catalogVersion: string | null;
  /** Where the file lands if installed now. */
  landsAs: "enabled" | "disabled" | null;
}

/**
 * Best-effort command names from a plugin source: keys of the
 * cmdHandlers object literal plus `this.cmdHandlers["x"] = ...`
 * registrations. Display/conflict detection only; the loader is the
 * authority once the plugin actually loads.
 */
export function extractPluginCommands(content: string): string[] {
  const commands = new Set<string>();
  for (const m of content.matchAll(
    /cmdHandlers\s*\[\s*["'`]([A-Za-z0-9_\-]+)["'`]\s*\]\s*=/g,
  )) {
    commands.add(m[1]);
  }
  const start = content.search(/cmdHandlers\b[\s\S]{0,300}?=\s*\{/);
  if (start >= 0) {
    const open = content.indexOf("{", start);
    let depth = 0;
    let end = -1;
    for (let i = open; i < content.length; i++) {
      const ch = content[i];
      if (ch === "{") depth++;
      else if (ch === "}") {
        depth--;
        if (depth === 0) {
          end = i;
          break;
        }
      }
    }
    if (end > open) {
      const body = content.slice(open + 1, end);
      // Keys at depth 1: `name`, `name:`, `"name":`, `'name':`.
      let d = 0;
      let token = "";
      const flush = () => {
        const t = token.trim();
        token = "";
        if (!t) return;
        const m = t.match(
          /^(?:["'`]([A-Za-z0-9_\-]+)["'`]|([A-Za-z_$][A-Za-z0-9_$]*))\s*(?::[\s\S]*)?$/,
        );
        if (m) commands.add(m[1] || m[2]);
      };
      for (let i = 0; i < body.length; i++) {
        const ch = body[i];
        if (ch === "{" || ch === "[" || ch === "(") d++;
        else if (ch === "}" || ch === "]" || ch === ")") d--;
        if (ch === "," && d === 0) flush();
        else if (d === 0) token += ch;
        else if (token && !token.includes(":")) token += ch;
      }
      flush();
    }
  }
  return [...commands].slice(0, 100);
}

function descFromUploadedSource(content: string): string {
  const head = content.slice(0, 20000);
  const m =
    head.match(/description\s*[:=]\s*`([^`]{2,400})`/) ||
    head.match(/description\s*[:=]\s*"([^"]{2,400})"/) ||
    head.match(/description\s*[:=]\s*'([^']{2,400})'/);
  if (!m) return "";
  const first = m[1]
    .replace(/\\n/g, "\n")
    .replace(/<[^>]+>/g, "")
    .split("\n")
    .map((x) => x.trim())
    .filter(Boolean)[0];
  return first ? first.slice(0, 120) : "";
}

/** Command -> owning plugin, across enabled + installed-disabled files. */
function existingCommandOwners(excludeName: string): Map<string, string> {
  const owners = new Map<string, string>();
  for (const dir of [pluginsDir(), disabledDir()]) {
    for (const name of listTsNames(dir)) {
      if (name === excludeName) continue;
      const content = readFileOrNull(path.join(dir, `${name}.ts`));
      if (!content) continue;
      for (const cmd of extractPluginCommands(content)) {
        if (!owners.has(cmd)) owners.set(cmd, name);
      }
    }
  }
  return owners;
}

/**
 * Inspect one user-uploaded .ts file without writing anything:
 * plugin shape, version, commands, auto side-effect classification
 * (classifyPluginSource) and conflicts against what is already here.
 */
export function inspectUploadedPlugin(
  fileName: string,
  content: string,
  catalog: PluginCatalog,
): UploadedPluginCandidate {
  const base = path.basename(String(fileName || "")).trim();
  const sizeBytes = Buffer.byteLength(content || "", "utf8");
  const reasons: string[] = [];
  const conflicts: string[] = [];

  let name = "";
  if (!base.toLowerCase().endsWith(".ts") || base.toLowerCase().endsWith(".d.ts")) {
    reasons.push("不是 .ts 插件文件");
  } else {
    name = base.slice(0, -3);
    if (!isValidPluginName(name)) {
      reasons.push(`插件名不合规：${name || "(空)"}（仅字母/数字/_/-，且以字母或数字开头）`);
      name = "";
    }
  }
  if (sizeBytes > MAX_PLUGIN_FILE_BYTES) {
    reasons.push(
      `文件 ${(sizeBytes / 1024 / 1024).toFixed(2)} MB 超过单文件 ${MAX_PLUGIN_FILE_BYTES / 1024 / 1024} MB 上限`,
    );
  }
  if (!content || !content.trim()) reasons.push("文件内容为空");

  const isPlugin =
    /\bcmdHandlers\b/.test(content || "") &&
    (/\bextends\s+Plugin\b/.test(content || "") ||
      /\bexport\s+default\b/.test(content || ""));
  if (content && content.trim() && !isPlugin) {
    reasons.push("非插件文件：未检测到 Plugin 子类与 cmdHandlers");
  }

  const cls = content ? classifyPluginSource(content) : { auto: false, kinds: [] };
  const commands = content ? extractPluginCommands(content) : [];
  const version = content ? parseVersionHeader(content) : null;
  const entry = name ? catalog[name] : undefined;

  let existing: UploadedPluginCandidate["existing"] = "none";
  if (name && isBuiltinPlugin(name)) {
    existing = "builtin";
    reasons.push(`与内置插件 ${name} 同名，内置插件在设置页「内置插件」开关，不能上传覆盖`);
  } else if (name) {
    const enabledContent = readFileOrNull(enabledPluginPath(name));
    const disabledContent = readFileOrNull(disabledPluginPath(name));
    const availableContent = readFileOrNull(availablePluginPath(name));
    if (enabledContent !== null) {
      existing = "enabled";
      conflicts.push(
        hashContent(enabledContent) === hashContent(content)
          ? "与已启用版本内容相同，安装将原样覆盖"
          : "将覆盖已启用插件，覆盖前自动备份原文件到 backups/third-party/",
      );
    } else if (disabledContent !== null) {
      existing = "disabled";
      conflicts.push("已安装但未启用，上传将覆盖该副本（覆盖前自动备份），仍需手动启用");
    } else if (availableContent !== null) {
      existing = "available";
      conflicts.push("官方源已有同名插件（未安装），上传版将作为本地第三方插件安装");
    }
    if (entry) {
      const src =
        !entry.source || entry.source === "official"
          ? "官方源"
          : `第三方源${entry.sourceName ? `「${entry.sourceName}」` : ""}`;
      conflicts.push(
        `${src}清单中有同名插件${entry.version ? ` v${entry.version}` : ""}，上传版不写入清单，后续商城更新可能覆盖上传版`,
      );
    }
    if (commands.length) {
      const owners = existingCommandOwners(name);
      for (const cmd of commands) {
        const owner = owners.get(cmd);
        if (owner) conflicts.push(`命令 .${cmd} 与已安装插件 ${owner} 冲突`);
      }
    }
  }
  if (cls.auto) {
    conflicts.push(
      `自动类插件（${cls.kinds.join("/")}）：安装后默认不启用，须在商城点「启用」或发 .tpm enable ${name || "<name>"} 手动启用`,
    );
  }

  const installable = reasons.length === 0 && !!name && isPlugin;
  const landsAs = !installable
    ? null
    : existing === "enabled"
      ? "enabled"
      : cls.auto || existing === "disabled"
        ? "disabled"
        : "enabled";

  return {
    fileName: base,
    name,
    sizeBytes,
    isPlugin,
    installable,
    reasons,
    version,
    desc: content ? descFromUploadedSource(content) : "",
    commands,
    auto: cls.auto,
    autoKinds: cls.kinds,
    conflicts,
    existing,
    catalogVersion: entry?.version || null,
    landsAs,
  };
}

/**
 * Install one user-uploaded plugin file. Same landing rules as
 * installPluginByName: a fresh auto side-effect plugin (or one that
 * was installed-but-disabled) lands in plugins-disabled/ and is never
 * enabled by installing; updating an already-enabled plugin keeps it
 * enabled; a pure-command fresh install lands enabled. Any existing
 * copy that would be overwritten or removed is backed up first into
 * backups/third-party/. plugins-available/ and plugins.json are left
 * untouched: an upload is a local third-party copy.
 */
export function installUploadedPlugin(
  fileName: string,
  content: string,
  catalog: PluginCatalog,
): InstallOutcome {
  const candidate = inspectUploadedPlugin(fileName, content, catalog);
  if (!candidate.installable) {
    throw new Error(
      `${candidate.fileName || fileName}：${candidate.reasons.join("；") || "不可安装"}`,
    );
  }
  const name = candidate.name;
  ensureDirs();
  const enabledPath = enabledPluginPath(name);
  const disabledPath = disabledPluginPath(name);
  const wasEnabled = fs.existsSync(enabledPath);
  const wasDisabled = fs.existsSync(disabledPath);
  const landDisabled = !wasEnabled && (candidate.auto || wasDisabled);

  let backupPath: string | undefined;
  if (wasEnabled) backupPath = backupPluginFile(name, enabledPath);
  if (wasDisabled && (landDisabled || !wasEnabled)) {
    // The disabled copy is about to be overwritten or removed.
    const p = backupPluginFile(name, disabledPath);
    if (!backupPath) backupPath = p;
  }

  fs.writeFileSync(landDisabled ? disabledPath : enabledPath, content, "utf8");
  if (!landDisabled && wasDisabled) fs.unlinkSync(disabledPath);

  return {
    name,
    action: landDisabled
      ? "installed-disabled"
      : wasEnabled
        ? "updated"
        : "remote",
    enabled: !landDisabled,
    auto: candidate.auto,
    autoKinds: candidate.autoKinds,
    version: candidate.version,
    remoteVersion: candidate.catalogVersion,
    thirdParty: true,
    backupPath,
    sourceName: "本地上传",
  };
}
