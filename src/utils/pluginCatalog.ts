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
 * Remote manifest: EAlyce/telebox main/plugins.json. The retired
 * EAlyce/telebox-plugins manifest is kept as a one-cycle fallback, and the
 * local plugins.json is the offline fallback.
 */
import fs from "fs";
import path from "path";
import axios from "axios";
import { createHash } from "crypto";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { userAgent } from "@utils/teleboxInfoHelper";

export const OFFICIAL_INDEX_URL =
  process.env.TELEBOX_PLUGINS_INDEX_URL ||
  "https://raw.githubusercontent.com/EAlyce/telebox/main/plugins.json";
export const LEGACY_INDEX_URL =
  process.env.TELEBOX_PLUGINS_FALLBACK_URL ||
  "https://raw.githubusercontent.com/EAlyce/telebox-plugins/main/plugins.json";

export interface CatalogEntry {
  url: string;
  desc?: string;
  version?: string;
  sha256?: string;
  /** "official" for the single-repo manifest; anything else is third-party. */
  source?: string;
}
export type PluginCatalog = Record<string, CatalogEntry>;

export interface CatalogResult {
  catalog: PluginCatalog;
  /** Where the official part came from. */
  origin: "official" | "legacy" | "local" | "none";
  customSource: string | null;
}

export interface PluginState {
  name: string;
  /** Present in plugins/ (enabled). */
  enabled: boolean;
  /** Present in plugins-available/ (downloaded, not enabled). */
  available: boolean;
  /** Version of the enabled copy, else of the available copy. */
  localVersion: string | null;
  remoteVersion: string | null;
  thirdParty: boolean;
  hasUpdate: boolean;
  inCatalog: boolean;
}

export interface InstallOutcome {
  name: string;
  action: "remote" | "local" | "local-newer" | "already" | "updated";
  version: string | null;
  remoteVersion: string | null;
  thirdParty: boolean;
  /** Set when a third-party / locally modified copy was backed up first. */
  backupPath?: string;
}

export interface UninstallOutcome {
  name: string;
  thirdParty: boolean;
  /** Where the file was moved (relative to the telebox directory). */
  movedTo: string;
}

const VERSION_RE = /^\/\/ @telebox-plugin-version:\s*(\d+\.\d+\.\d+)\s*$/m;
const REQUEST_TIMEOUT_MS = 20000;
const MAX_RETRIES = 4;
const RETRYABLE_STATUS = new Set([429, 502, 503, 504]);

export function pluginsDir(): string {
  return path.join(process.cwd(), "plugins");
}
export function availableDir(): string {
  return path.join(process.cwd(), "plugins-available");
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

/** Refresh one entry of the local manifest after a remote download. */
export function syncLocalManifestEntry(name: string, entry: CatalogEntry): void {
  try {
    const manifest = readLocalManifest();
    manifest[name] = {
      version: entry.version,
      desc: entry.desc || manifest[name]?.desc || "",
      sha256: entry.sha256,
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
export async function getCustomSourceConfig(): Promise<{ url: string } | null> {
  try {
    const cfgPath = getCustomSourceConfigPath();
    if (!fs.existsSync(cfgPath)) return null;
    const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf-8"));
    return cfg?.url ? cfg : null;
  } catch {
    return null;
  }
}
export async function setCustomSourceConfig(url: string): Promise<void> {
  fs.writeFileSync(getCustomSourceConfigPath(), JSON.stringify({ url }, null, 2));
}
export async function clearCustomSourceConfig(): Promise<void> {
  const cfgPath = getCustomSourceConfigPath();
  if (fs.existsSync(cfgPath)) fs.unlinkSync(cfgPath);
}

async function fetchIndex(url: string): Promise<PluginCatalog | null> {
  try {
    const res = await fetchWithRetry<PluginCatalog>(url);
    if (res.status === 200 && res.data && typeof res.data === "object") {
      return res.data;
    }
  } catch {
    /* caller falls back */
  }
  return null;
}

/**
 * Official catalog (single repo, legacy repo fallback, local manifest
 * fallback) merged with the optional custom source. Custom-source entries
 * are tagged source:"third-party" unless they declare their own source.
 */
export async function getPluginCatalog(): Promise<CatalogResult> {
  let catalog = await fetchIndex(OFFICIAL_INDEX_URL);
  let origin: CatalogResult["origin"] = "official";
  if (!catalog) {
    catalog = await fetchIndex(LEGACY_INDEX_URL);
    origin = "legacy";
  }
  if (!catalog) {
    const local = readLocalManifest();
    if (Object.keys(local).length > 0) {
      catalog = local;
      origin = "local";
    }
  }
  const merged: PluginCatalog = {};
  if (catalog) {
    for (const [name, entry] of Object.entries(catalog)) {
      merged[name] = { ...entry, source: entry.source || "official" };
    }
  } else {
    origin = "none";
  }

  const custom = await getCustomSourceConfig();
  if (custom) {
    const customCatalog = await fetchIndex(convertGithubToRawIndexUrl(custom.url));
    if (customCatalog) {
      for (const [name, entry] of Object.entries(customCatalog)) {
        merged[name] = { ...entry, source: entry.source || "third-party" };
      }
    }
  }
  return { catalog: merged, origin, customSource: custom?.url || null };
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
    content.replace(/^\/\/ @telebox-plugin-version:\s*\d+\.\d+\.\d+\s*\n/, "");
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
        `// @telebox-plugin-version: ${remoteVersion}\n${enabledContent}`,
      ) === entry.sha256
    ) {
      matchesOfficialBody = true;
    }
  }
  const localVersion =
    enabledVersion ||
    (matchesOfficialBody ? availableVersion || remoteVersion : null) ||
    availableVersion;

  let thirdParty = false;
  if (enabledContent !== null) {
    if (!entry || (entry.source && entry.source !== "official")) {
      thirdParty = true;
    } else if (!matchesOfficialBody) {
      const localHash = hashContent(enabledContent);
      if (
        entry.sha256 &&
        localHash !== entry.sha256 &&
        (!enabledVersion || compareVersions(enabledVersion, remoteVersion) === 0)
      ) {
        // Same version as the manifest but different content: modified.
        thirdParty = true;
      } else if (
        availableContent !== null &&
        enabledVersion &&
        availableVersion === enabledVersion &&
        stripHeader(enabledContent) !== stripHeader(availableContent)
      ) {
        // Same version as the official available copy but different body:
        // a locally modified older version awaiting update. Back it up
        // before the update overwrites it.
        thirdParty = true;
      } else if (enabledVersion) {
        // Local manifest still records the enabled version: hash mismatch
        // against it means the enabled copy was modified.
        const localEntry = readLocalManifest()[name];
        if (
          localEntry?.version === enabledVersion &&
          localEntry.sha256 &&
          localHash !== localEntry.sha256
        ) {
          thirdParty = true;
        }
      }
    }
  }

  const hasUpdate =
    enabledContent !== null &&
    !!remoteVersion &&
    compareVersions(remoteVersion, localVersion) > 0;

  return {
    name,
    enabled: enabledContent !== null,
    available: availableContent !== null,
    localVersion,
    remoteVersion,
    thirdParty,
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

/** Copy the enabled file into backups/third-party/. Returns relative path. */
export function backupThirdPartyPlugin(name: string): string {
  const src = enabledPluginPath(name);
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

function ensureDirs(): void {
  fs.mkdirSync(pluginsDir(), { recursive: true });
  fs.mkdirSync(availableDir(), { recursive: true });
}

/**
 * Install / enable one plugin with version comparison:
 * - remote newer than local: download, enable, refresh plugins-available/
 *   and the local manifest; a third-party enabled copy is backed up first.
 * - same version: enable the local plugins-available/ copy (no download).
 * - local newer: keep and enable the local copy, never overwrite it.
 * Legacy catalogs without versions fall back to: local copy if present,
 * otherwise download.
 */
export async function installPluginByName(
  name: string,
  catalog: PluginCatalog,
): Promise<InstallOutcome> {
  if (!isValidPluginName(name)) throw new Error(`非法插件名: ${name}`);
  ensureDirs();
  const entry = catalog[name];
  const state = getPluginState(name, catalog);
  const enabledPath = enabledPluginPath(name);
  const availablePath = availablePluginPath(name);

  const download = async (): Promise<InstallOutcome> => {
    if (!entry?.url) throw new Error(`未找到插件 ${name} 的远程资源`);
    const res = await fetchWithRetry<string>(entry.url, { responseType: "text" });
    if (res.status !== 200 || typeof res.data !== "string") {
      throw new Error(`无法下载插件 ${name} (HTTP ${res.status})`);
    }
    let backupPath: string | undefined;
    if (state.enabled && state.thirdParty) {
      backupPath = backupThirdPartyPlugin(name);
    }
    fs.writeFileSync(enabledPath, res.data, "utf8");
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
      action: state.enabled ? "updated" : "remote",
      version: parseVersionHeader(res.data) || entry.version || null,
      remoteVersion: entry.version || null,
      thirdParty: !!entry.source && entry.source !== "official",
      backupPath,
    };
  };

  const enableLocal = (action: InstallOutcome["action"]): InstallOutcome => {
    if (!state.enabled) {
      fs.copyFileSync(availablePath, enabledPath);
    }
    return {
      name,
      action,
      version: state.localVersion,
      remoteVersion: state.remoteVersion,
      thirdParty: state.thirdParty,
    };
  };

  if (!entry) {
    if (state.available || state.enabled) return enableLocal("local");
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
        (!entry.sha256 || hashContent(availableContent) === entry.sha256)
      ) {
        let backupPath: string | undefined;
        if (state.enabled && state.thirdParty) {
          backupPath = backupThirdPartyPlugin(name);
        }
        fs.copyFileSync(availablePath, enabledPath);
        return {
          name,
          action: state.enabled ? "updated" : "local",
          version: remoteVersion,
          remoteVersion,
          thirdParty: false,
          backupPath,
        };
      }
      return download();
    }
    if (cmp < 0) {
      if (state.enabled || state.available) return enableLocal("local-newer");
      return download();
    }
    // Same version.
    if (state.enabled && !state.thirdParty) {
      return {
        name,
        action: "already",
        version: state.localVersion,
        remoteVersion,
        thirdParty: false,
      };
    }
    if (state.available) {
      // Enabled copy is third-party at the same version: restore the
      // official local copy, backing the third-party one up first.
      let backupPath: string | undefined;
      if (state.enabled && state.thirdParty) {
        backupPath = backupThirdPartyPlugin(name);
        fs.copyFileSync(availablePath, enabledPath);
        return {
          name,
          action: "local",
          version: state.localVersion,
          remoteVersion,
          thirdParty: false,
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
      version: state.localVersion,
      remoteVersion,
      thirdParty: state.thirdParty,
    };
  }
  if (state.available) return enableLocal("local");
  return download();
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
  if (!state.enabled || !entry?.url) return null;

  if (entry.version && state.localVersion) {
    const cmp = compareVersions(entry.version, state.localVersion);
    if (cmp > 0) return installPluginByName(name, catalog);
    if (cmp === 0 && opts?.force && state.thirdParty) {
      // Force-restore the official copy at the same version (backup first).
      const outcome = await installPluginByName(name, catalog);
      return outcome;
    }
    return null;
  }

  // Legacy / custom catalog without versions: content comparison.
  const res = await fetchWithRetry<string>(entry.url, { responseType: "text" });
  if (res.status !== 200 || typeof res.data !== "string") {
    throw new Error(`无法下载插件 ${name} (HTTP ${res.status})`);
  }
  const current = readFileOrNull(enabledPluginPath(name)) || "";
  if (hashContent(current) === hashContent(res.data)) return null;
  if (state.thirdParty && !opts?.force) return null;
  let backupPath: string | undefined;
  if (state.thirdParty) backupPath = backupThirdPartyPlugin(name);
  ensureDirs();
  fs.writeFileSync(enabledPluginPath(name), res.data, "utf8");
  if (!entry.source || entry.source === "official") {
    fs.writeFileSync(availablePluginPath(name), res.data, "utf8");
    syncLocalManifestEntry(name, {
      ...entry,
      version: parseVersionHeader(res.data) || undefined,
      sha256: hashContent(res.data),
    });
  }
  return {
    name,
    action: "updated",
    version: parseVersionHeader(res.data) || entry.version || null,
    remoteVersion: entry.version || null,
    thirdParty: !!entry.source && entry.source !== "official",
    backupPath,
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
  const src = enabledPluginPath(name);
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
