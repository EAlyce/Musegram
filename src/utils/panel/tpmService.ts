/**
 * TeleBox Panel — TPM service layer (no MessageContext dependency).
 * Mirrors full `.tpm` capability for the WebApp API.
 */

import fs from "fs";
import path from "path";
import { openStore } from "@utils/lowdbStore";
import { loadPlugins, loadUserPlugin, unloadUserPlugin } from "@utils/pluginManager";
import { syncPluginPanelAdapters } from "./settingsRegistry";
import { logger } from "@utils/logger";
import type { TpmInstalledPlugin, TpmRemotePlugin } from "./types";
import { listLoadedPlugins } from "./helpService";
import { EventEmitter } from "events";
import {
  OFFICIAL_INDEX_URL,
  getPluginCatalog,
  getPluginState,
  installPluginByName,
  updatePluginByName,
  uninstallPluginByName,
  listEnabledPluginNames,
  getCustomSourceConfig,
  setCustomSourceConfig,
  clearCustomSourceConfig,
  convertGithubToRawIndexUrl,
  fetchWithRetry,
  type PluginCatalog,
  type InstallOutcome,
  type UninstallOutcome,
} from "@utils/pluginCatalog";
import { createDirectoryInAssets } from "@utils/pathHelpers";

export const tpmUpdateEmitter = new EventEmitter();
export const TPM_UPDATE_EVENT = "progress";

const PLUGIN_PATH = path.join(process.cwd(), "plugins");

interface PluginRecord {
  url: string;
  desc?: string;
  _updatedAt: number;
  _contentHash?: string;
}
type Database = Record<string, PluginRecord>;
export type { InstallOutcome, UninstallOutcome };

let opLock: Promise<unknown> = Promise.resolve();

/** 描述清洗：剥 HTML 标签、字面量 \n 转换行、压缩空白、截断。 */
export function cleanDesc(raw?: string | null, max = 120): string {
  if (!raw) return "";
  let t = String(raw)
    .replace(/\\n/g, "\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<[^>]+>/g, "")
    .replace(/&lt;/g, "<").replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&").replace(/&quot;/g, '"').replace(/&#39;/g, "'")
    .replace(/[ \t]+/g, " ")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  // 列表只展示首段，避免长 help 撑爆卡片
  const first = t.split("\n").map((x) => x.trim()).filter(Boolean)[0] || "";
  t = first;
  return t.length > max ? t.slice(0, max) + "…" : t;
}

/** 从本地插件源码提取描述首行（description / help 文本），无则空。 */
function descFromLocalFile(name: string): string {
  try {
    let fp = path.join(PLUGIN_PATH, `${name}.ts`);
    if (!fs.existsSync(fp)) {
      fp = path.join(process.cwd(), "plugins-available", `${name}.ts`);
    }
    if (!fs.existsSync(fp)) return "";
    const src = fs.readFileSync(fp, "utf-8").slice(0, 20000);
    const m =
      src.match(/description\s*:\s*`([^`]{2,400})`/) ||
      src.match(/description\s*:\s*"([^"]{2,400})"/) ||
      src.match(/description\s*:\s*'([^']{2,400})'/) ||
      src.match(/helpText\s*=\s*`([^`]{2,400})`/);
    return m ? cleanDesc(m[1]) : "";
  } catch { return ""; }
}

/**
 * 增量热重载：单插件安装/卸载只加载/卸载该插件，不再 reloadRuntime
 * 全量重载（不重连 Telegram、不重启 panel HTTP/隧道/bot、地址不变）。
 * 增量失败时才回退到延迟全量重载。
 */
let reloadTimer: NodeJS.Timeout | null = null;
export function schedulePluginReload(delayMs = 600): void {
  if (reloadTimer) clearTimeout(reloadTimer);
  reloadTimer = setTimeout(() => {
    reloadTimer = null;
    loadPlugins().catch((e) => logger.error("[panel-tpm] deferred reload failed", e));
  }, delayMs);
  reloadTimer.unref?.();
}

async function incrementalLoad(name: string): Promise<void> {
  try {
    await loadUserPlugin(name);
    syncPluginPanelAdapters();
  } catch (e) {
    logger.error(`[panel-tpm] incremental load ${name} failed, fallback full reload`, e);
    schedulePluginReload();
    throw e;
  }
}

async function incrementalUnload(name: string): Promise<void> {
  try {
    await unloadUserPlugin(name);
    syncPluginPanelAdapters();
  } catch (e) {
    logger.error(`[panel-tpm] incremental unload ${name} failed, fallback full reload`, e);
    schedulePluginReload();
  }
}

function withLock<T>(fn: () => Promise<T>): Promise<T> {
  const run = opLock.then(fn, fn);
  opLock = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}

async function getDatabase() {
  const dbPath = path.join(createDirectoryInAssets("tpm"), "plugins.json");
  return openStore<Database>(dbPath, {});
}

function listLocalPluginFiles(): string[] {
  return listEnabledPluginNames();
}

async function rebuildPluginDb(
  db: Awaited<ReturnType<typeof getDatabase>>,
): Promise<{ count: number; catalog: PluginCatalog }> {
  const local = new Set(listLocalPluginFiles());
  const { catalog } = await getPluginCatalog();
  const next: Database = {};
  for (const name of local) {
    const remote = catalog[name];
    const old = db.data[name];
    if (remote) {
      next[name] = {
        url: remote.url,
        desc: remote.desc,
        _updatedAt: old?._updatedAt || Date.now(),
        ...(old?._contentHash ? { _contentHash: old._contentHash } : {}),
      };
    } else if (old) {
      next[name] = old;
    }
  }
  db.data = next;
  await db.write();
  return { count: Object.keys(next).length, catalog };
}

async function recordInstalled(
  name: string,
  catalog: PluginCatalog,
): Promise<void> {
  try {
    const db = await getDatabase();
    const entry = catalog[name];
    db.data[name] = {
      url: entry?.url || db.data[name]?.url || "",
      desc: entry?.desc || db.data[name]?.desc,
      _updatedAt: Date.now(),
    };
    await db.write();
  } catch (e) {
    logger.error(`[panel-tpm] record ${name} failed`, e);
  }
}

export async function tpmSearch(keyword = ""): Promise<{
  total: number;
  installed: number;
  localOnly: number;
  remoteOnly: number;
  thirdParty: number;
  items: TpmRemotePlugin[];
  customSource: string | null;
  origin: string;
}> {
  const [{ catalog, customSource, origin }, db] = await Promise.all([
    getPluginCatalog(),
    getDatabase(),
  ]);
  const local = new Set(listLocalPluginFiles());
  const kw = keyword.trim().toLowerCase();
  const matches = (name: string) => {
    if (!kw) return true;
    const desc = catalog[name]?.desc || "";
    return name.toLowerCase().includes(kw) || desc.toLowerCase().includes(kw);
  };
  const names = Object.keys(catalog).filter(matches);

  let installed = 0;
  let localOnly = 0;
  let remoteOnly = 0;
  let thirdParty = 0;
  const items: TpmRemotePlugin[] = names
    .sort((a, b) => a.localeCompare(b))
    .map((name) => {
      const info = catalog[name];
      const state = getPluginState(name, catalog);
      if (state.thirdParty) thirdParty++;
      let status: TpmRemotePlugin["status"] = "remote";
      if (state.enabled && !state.thirdParty) {
        status = "installed";
        installed++;
      } else if (state.enabled) {
        status = "local";
        localOnly++;
      } else {
        remoteOnly++;
      }
      return {
        name,
        url: info?.url || "",
        desc: cleanDesc(info?.desc) || descFromLocalFile(name) || "暂无描述",
        status,
        source:
          info?.source && info.source !== "official" ? "custom" : "official",
        localVersion: state.localVersion,
        remoteVersion: state.remoteVersion,
        thirdParty: state.thirdParty,
        hasUpdate: state.hasUpdate,
      };
    });

  for (const name of local) {
    if (catalog[name]) continue;
    if (!matches(name)) continue;
    const state = getPluginState(name, catalog);
    localOnly++;
    thirdParty++;
    items.push({
      name,
      url: db.data[name]?.url || "",
      desc: cleanDesc(db.data[name]?.desc) || descFromLocalFile(name) || "本地插件",
      status: "local",
      source: "custom",
      localVersion: state.localVersion,
      remoteVersion: null,
      thirdParty: true,
      hasUpdate: false,
    });
  }

  try {
    const loaded = await listLoadedPlugins();
    const descMap = new Map(loaded.map((x) => [x.name, cleanDesc(x.description)]));
    for (const it of items) {
      if ((!it.desc || it.desc === "暂无描述" || it.desc === "本地插件") && descMap.get(it.name)) {
        it.desc = descMap.get(it.name)!;
      }
    }
  } catch { /* ignore */ }
  return {
    total: items.length,
    installed,
    localOnly,
    remoteOnly,
    thirdParty,
    items,
    customSource,
    origin,
  };
}

export async function tpmListInstalled(verbose = false): Promise<{
  count: number;
  items: TpmInstalledPlugin[];
}> {
  const db = await getDatabase();
  const { catalog } = await rebuildPluginDb(db);
  const local = listLocalPluginFiles();
  const items: TpmInstalledPlugin[] = local
    .sort((a, b) => a.localeCompare(b))
    .map((name) => {
      const rec = db.data[name];
      const filePath = path.join(PLUGIN_PATH, `${name}.ts`);
      const state = getPluginState(name, catalog);
      let fileSize: number | undefined;
      if (verbose && fs.existsSync(filePath)) {
        try {
          fileSize = fs.statSync(filePath).size;
        } catch {
          /* ignore */
        }
      }
      return {
        name,
        url: rec?.url || catalog[name]?.url,
        desc: cleanDesc(rec?.desc || catalog[name]?.desc) || descFromLocalFile(name) || undefined,
        updatedAt: rec?._updatedAt,
        hasFile: fs.existsSync(filePath),
        fileSize,
        localVersion: state.localVersion,
        remoteVersion: state.remoteVersion,
        thirdParty: state.thirdParty,
        hasUpdate: state.hasUpdate,
      };
    });
  try {
    const loaded = await listLoadedPlugins();
    const descMap = new Map(loaded.map((x) => [x.name, cleanDesc(x.description)]));
    for (const it of items) if (!it.desc && descMap.get(it.name)) it.desc = descMap.get(it.name);
  } catch { /* ignore */ }
  return { count: items.length, items };
}

export async function tpmInstall(
  names: string[],
): Promise<{
  ok: string[];
  failed: Array<{ name: string; error: string }>;
  details: InstallOutcome[];
}> {
  return withLock(async () => {
    const { catalog } = await getPluginCatalog();
    const ok: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const details: InstallOutcome[] = [];
    const targets =
      names.length === 1 && names[0].toLowerCase() === "all"
        ? Object.keys(catalog)
        : names;

    for (const raw of targets) {
      const name = raw.trim();
      if (!name) continue;
      try {
        const outcome = await installPluginByName(name, catalog);
        await recordInstalled(name, catalog);
        await incrementalLoad(name);
        ok.push(name);
        details.push(outcome);
      } catch (e: unknown) {
        failed.push({
          name,
          error: e instanceof Error ? e.message : String(e),
        });
      }
    }
    return { ok, failed, details };
  });
}

export async function tpmUninstall(
  names: string[],
): Promise<{
  ok: string[];
  failed: Array<{ name: string; error: string }>;
  details: UninstallOutcome[];
}> {
  return withLock(async () => {
    const ok: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const details: UninstallOutcome[] = [];
    const db = await getDatabase();
    const { catalog } = await getPluginCatalog();
    const targets =
      names.length === 1 && names[0].toLowerCase() === "all"
        ? listLocalPluginFiles()
        : names;

    for (const raw of targets) {
      const name = raw.trim();
      if (!name) continue;
      try {
        await incrementalUnload(name);
        const outcome = uninstallPluginByName(name, catalog);
        delete db.data[name];
        ok.push(name);
        details.push(outcome);
      } catch (e: unknown) {
        failed.push({
          name,
          error: e instanceof Error ? e.message : String(e),
        });
      }
    }
    await db.write();
    return { ok, failed, details };
  });
}

export async function tpmUpdateAll(): Promise<{
  updated: string[];
  unchanged: string[];
  failed: Array<{ name: string; error: string }>;
  details: InstallOutcome[];
  thirdParty: string[];
}> {
  return withLock(async () => {
    const db = await getDatabase();
    const { catalog } = await rebuildPluginDb(db);
    const updated: string[] = [];
    const unchanged: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const details: InstallOutcome[] = [];
    const thirdParty: string[] = [];
    const names = listLocalPluginFiles();
    tpmUpdateEmitter.emit(TPM_UPDATE_EVENT, { type: "start", total: names.length });

    for (const name of names) {
      tpmUpdateEmitter.emit(TPM_UPDATE_EVENT, { type: "checking", name, total: names.length });
      const stateBefore = getPluginState(name, catalog);
      if (stateBefore.thirdParty) thirdParty.push(name);
      try {
        const outcome = await updatePluginByName(name, catalog);
        if (!outcome) {
          unchanged.push(name);
          tpmUpdateEmitter.emit(TPM_UPDATE_EVENT, { type: "unchanged", name });
          continue;
        }
        await recordInstalled(name, catalog);
        updated.push(name);
        details.push(outcome);
        tpmUpdateEmitter.emit(TPM_UPDATE_EVENT, {
          type: "updated",
          name,
          version: outcome.version,
          backupPath: outcome.backupPath,
        });
      } catch (e: unknown) {
        const error = e instanceof Error ? e.message : String(e);
        failed.push({ name, error });
        tpmUpdateEmitter.emit(TPM_UPDATE_EVENT, { type: "failed", name, error });
      }
    }
    for (const name of updated) {
      try { await incrementalLoad(name); }
      catch { /* fallback full reload already scheduled */ }
    }
    return { updated, unchanged, failed, details, thirdParty };
  });
}

export async function tpmGetSource(): Promise<{
  official: string;
  custom: string | null;
}> {
  const custom = await getCustomSourceConfig();
  return { official: OFFICIAL_INDEX_URL, custom: custom?.url || null };
}

export async function tpmSetSource(url: string): Promise<void> {
  const raw = url.trim();
  if (!raw) throw new Error("URL 不能为空");
  const indexUrl = convertGithubToRawIndexUrl(raw);
  const res = await fetchWithRetry<PluginCatalog>(indexUrl);
  if (res.status !== 200 || !res.data || typeof res.data !== "object") {
    throw new Error(`无法验证插件源 (HTTP ${res.status})`);
  }
  await setCustomSourceConfig(raw);
}

export async function tpmClearSource(): Promise<void> {
  await clearCustomSourceConfig();
}

export async function tpmReadPluginSource(
  name: string,
): Promise<{ name: string; content: string; size: number }> {
  const safe = name.replace(/[^a-zA-Z0-9_\-]/g, "");
  if (!safe || safe !== name) throw new Error("非法插件名");
  const fp = path.join(PLUGIN_PATH, `${safe}.ts`);
  if (!fs.existsSync(fp)) throw new Error("插件文件不存在");
  const content = fs.readFileSync(fp, "utf-8");
  return { name: safe, content, size: Buffer.byteLength(content) };
}
