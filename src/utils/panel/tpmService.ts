/**
 * Musegram Panel — TPM service layer (no MessageContext dependency).
 * Mirrors full `.tpm` capability for the WebApp API.
 */

import fs from "fs";
import path from "path";
import { openStore } from "@utils/lowdbStore";
import { loadPlugins, loadUserPlugin, unloadUserPlugin, getPluginLoadStates } from "@utils/pluginManager";
import { syncPluginPanelAdapters } from "./settingsRegistry";
import { logger } from "@utils/logger";
import type {
  TpmBuiltinPlugin,
  TpmInstalledPlugin,
  TpmPluginSource,
  TpmRemotePlugin,
} from "./types";
import { listLoadedPlugins } from "./helpService";
import { EventEmitter } from "events";
import {
  OFFICIAL_INDEX_URL,
  getPluginCatalog,
  getPluginState,
  installPluginByName,
  updatePluginByName,
  uninstallPluginByName,
  enablePluginByName,
  disablePluginByName,
  listEnabledPluginNames,
  listDisabledPluginNames,
  getRegisteredSources,
  addRegisteredSource,
  removeRegisteredSource,
  fetchAndValidateSource,
  inspectUploadedPlugin,
  isHighRiskPlugin,
  installUploadedPlugin,
  MAX_UPLOAD_FILES_PER_BATCH,
  type PluginCatalog,
  type UploadedPluginCandidate,
  type InstallOutcome,
  type UninstallOutcome,
} from "@utils/pluginCatalog";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { isBuiltinPlugin, listBuiltinPlugins } from "@utils/builtinPlugins";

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
    if (!fs.existsSync(fp)) {
      fp = path.join(process.cwd(), "src", "plugin", `${name}.ts`);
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
  /** Source tabs for the store: official first, then third-party, then local. */
  sources: TpmPluginSource[];
}> {
  const [{ catalog, customSource, origin, sources, bySource }, db] =
    await Promise.all([getPluginCatalog(), getDatabase()]);
  const local = new Set(listLocalPluginFiles());
  const kw = keyword.trim().toLowerCase();
  const matches = (name: string) => {
    if (!kw) return true;
    const desc = catalog[name]?.desc || "";
    return name.toLowerCase().includes(kw) || desc.toLowerCase().includes(kw);
  };
  // Store is grouped by source (tabbed, never mixed): every source lists
  // its own entries, including same-name entries shadowed by a later
  // source. Install/update still resolve through the merged catalog.
  let installed = 0;
  let localOnly = 0;
  let remoteOnly = 0;
  let thirdParty = 0;
  const items: TpmRemotePlugin[] = [];
  const seenEnabled = new Set<string>();
  for (const src of sources) {
    const group = bySource[src.id] || {};
    for (const name of Object.keys(group).sort((a, b) => a.localeCompare(b))) {
      if (!matches(name)) continue;
      const info = group[name];
      const winner = catalog[name];
      const state = getPluginState(name, catalog);
      const isWinner =
        !!winner && winner.sourceId === src.id && winner.url === info.url;
      let status: TpmRemotePlugin["status"] = "remote";
      if (state.enabled && isWinner && !seenEnabled.has(name)) {
        seenEnabled.add(name);
        if (state.thirdParty) {
          status = "local";
          localOnly++;
        } else {
          status = "installed";
          installed++;
        }
      } else if (state.installedDisabled && isWinner) {
        status = "disabled";
        installed++;
      } else if (!state.enabled) {
        remoteOnly++;
      }
      const itemThirdParty = !src.official || state.thirdParty;
      if (itemThirdParty && isWinner) thirdParty++;
      items.push({
        name,
        url: info?.url || "",
        desc: cleanDesc(info?.desc) || descFromLocalFile(name) || "暂无描述",
        status,
        source: src.official ? "official" : "custom",
        sourceId: src.id,
        sourceName: src.name,
        author: info?.author,
        permissions: info?.permissions,
        conflictWithOfficial: !!info?.conflictWithOfficial,
        minMusegramVersion: info?.minMusegramVersion,
        localVersion: state.localVersion,
        remoteVersion: info?.version || null,
        thirdParty: itemThirdParty,
        hasUpdate: isWinner ? state.hasUpdate : false,
        auto: state.auto,
        autoKinds: state.autoKinds,
        lazy: getPluginLoadStates()[name]?.lazy,
        loaded: getPluginLoadStates()[name]?.loaded,
      });
    }
  }

  const localAll = new Set([...local, ...listDisabledPluginNames()]);
  for (const name of localAll) {
    if (isBuiltinPlugin(name)) continue;
    if (catalog[name]) continue;
    if (!matches(name)) continue;
    const state = getPluginState(name, catalog);
    localOnly++;
    thirdParty++;
    items.push({
      name,
      url: db.data[name]?.url || "",
      desc: cleanDesc(db.data[name]?.desc) || descFromLocalFile(name) || "本地插件",
      status: state.installedDisabled ? "disabled" : "local",
      auto: state.auto,
      autoKinds: state.autoKinds,
      lazy: getPluginLoadStates()[name]?.lazy,
      loaded: getPluginLoadStates()[name]?.loaded,
      source: "custom",
      sourceId: "local",
      sourceName: "本地第三方",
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
  const sourceTabs: TpmPluginSource[] = sources.map((x) => ({ ...x }));
  const localCount = items.filter((x) => x.sourceId === "local").length;
  if (localCount > 0) {
    sourceTabs.push({
      id: "local",
      name: "本地第三方",
      author: "本地",
      url: "",
      official: false,
      legacy: false,
      formatVersion: 0,
      pluginCount: localCount,
      warnings: [],
    });
  }
  return {
    total: items.length,
    installed,
    localOnly,
    remoteOnly,
    thirdParty,
    items,
    customSource,
    origin,
    sources: sourceTabs,
  };
}

export async function tpmListInstalled(verbose = false): Promise<{
  count: number;
  items: TpmInstalledPlugin[];
}> {
  const db = await getDatabase();
  const { catalog } = await rebuildPluginDb(db);
  const local = [
    ...new Set([...listLocalPluginFiles(), ...listDisabledPluginNames()]),
  ].filter((n) => !isBuiltinPlugin(n));
  const items: TpmInstalledPlugin[] = local
    .sort((a, b) => a.localeCompare(b))
    .map((name) => {
      const rec = db.data[name];
      const state = getPluginState(name, catalog);
      const filePath = state.enabled
        ? path.join(PLUGIN_PATH, `${name}.ts`)
        : path.join(process.cwd(), "plugins-disabled", `${name}.ts`);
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
        enabled: state.enabled,
        auto: state.auto,
        autoKinds: state.autoKinds,
        url: rec?.url || catalog[name]?.url,
        desc: cleanDesc(rec?.desc || catalog[name]?.desc) || descFromLocalFile(name) || undefined,
        updatedAt: rec?._updatedAt,
        hasFile: fs.existsSync(filePath),
        fileSize,
        localVersion: state.localVersion,
        remoteVersion: state.remoteVersion,
        thirdParty: state.thirdParty,
        hasUpdate: state.hasUpdate,
        sourceId: catalog[name]?.sourceId || "local",
        sourceName: catalog[name]?.sourceName || "本地第三方",
        author: catalog[name]?.author,
        permissions: catalog[name]?.permissions,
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
  opts?: { confirmHighRisk?: boolean },
): Promise<{
  ok: string[];
  failed: Array<{ name: string; error: string }>;
  details: InstallOutcome[];
  skippedHighRisk: string[];
}> {
  return withLock(async () => {
    const { catalog } = await getPluginCatalog();
    const ok: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const details: InstallOutcome[] = [];
    const installAll =
      names.length === 1 && names[0].toLowerCase() === "all";
    const skippedHighRisk = installAll
      ? Object.keys(catalog).filter((name) =>
          isHighRiskPlugin(name, catalog[name]),
        )
      : [];
    const targets = installAll
      ? Object.keys(catalog).filter(
          (name) => !isHighRiskPlugin(name, catalog[name]),
        )
      : names;

    for (const raw of targets) {
      const name = raw.trim();
      if (!name) continue;
      try {
        const outcome = await installPluginByName(name, catalog, {
          confirmHighRisk: opts?.confirmHighRisk,
        });
        await recordInstalled(name, catalog);
        // Auto side-effect plugins install disabled: never load here.
        if (outcome.enabled) await incrementalLoad(name);
        ok.push(name);
        details.push(outcome);
      } catch (e: unknown) {
        failed.push({
          name,
          error: e instanceof Error ? e.message : String(e),
        });
      }
    }
    return { ok, failed, details, skippedHighRisk };
  });
}

export async function tpmEnable(names: string[]): Promise<{
  ok: string[];
  failed: Array<{ name: string; error: string }>;
}> {
  return withLock(async () => {
    const ok: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    for (const raw of names) {
      const name = raw.trim();
      if (!name) continue;
      try {
        enablePluginByName(name);
        await incrementalLoad(name);
        ok.push(name);
      } catch (e: unknown) {
        failed.push({
          name,
          error: e instanceof Error ? e.message : String(e),
        });
      }
    }
    return { ok, failed };
  });
}

export async function tpmDisable(names: string[]): Promise<{
  ok: string[];
  failed: Array<{ name: string; error: string }>;
}> {
  return withLock(async () => {
    const ok: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    for (const raw of names) {
      const name = raw.trim();
      if (!name) continue;
      try {
        await incrementalUnload(name);
        disablePluginByName(name);
        ok.push(name);
      } catch (e: unknown) {
        failed.push({
          name,
          error: e instanceof Error ? e.message : String(e),
        });
      }
    }
    return { ok, failed };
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
  sources: TpmPluginSource[];
}> {
  const [{ sources }, registered] = await Promise.all([
    getPluginCatalog(),
    getRegisteredSources(),
  ]);
  return {
    official: OFFICIAL_INDEX_URL,
    custom: registered[0]?.url || null,
    sources: sources.map((x) => ({ ...x })),
  };
}

/** Add one third-party source after manifest validation. */
export async function tpmSetSource(url: string): Promise<void> {
  const raw = url.trim();
  if (!raw) throw new Error("URL 不能为空");
  try {
    new URL(raw);
  } catch {
    throw new Error("URL 格式无效");
  }
  const parsed = await fetchAndValidateSource(raw);
  await addRegisteredSource(raw, {
    id: parsed.meta.id,
    name: parsed.meta.name,
  });
}

/** Remove one third-party source by id/URL; no argument clears all. */
export async function tpmRemoveSource(idOrUrl?: string): Promise<void> {
  await removeRegisteredSource(idOrUrl);
}

export async function tpmClearSource(): Promise<void> {
  await removeRegisteredSource();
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

/**
 * Official built-in plugins, read-only store view: every built-in
 * (core, toggleable, self-use) with label/description/commands and
 * current enabled state. No install/uninstall from here; toggles live
 * in panel Settings -> 内置插件.
 */
export async function tpmListBuiltin(): Promise<{
  count: number;
  items: TpmBuiltinPlugin[];
}> {
  const loaded = new Map<string, { description: string; commands: string[] }>();
  try {
    for (const x of await listLoadedPlugins()) {
      loaded.set(x.name, { description: x.description, commands: x.commands });
    }
  } catch { /* ignore */ }
  const items = listBuiltinPlugins().map((x) => {
    const live = loaded.get(x.name);
    return {
      name: x.name,
      label: x.label,
      desc: cleanDesc(live?.description) || descFromLocalFile(x.name) || x.label,
      commands: live?.commands || [],
      core: x.core,
      selfUse: !!x.selfUse,
      auto: !!x.auto,
      enabled: x.enabled,
    };
  });
  return { count: items.length, items };
}

export type { UploadedPluginCandidate };

export interface UploadedPluginFile {
  fileName: string;
  content: string;
}

function normalizeUploadFiles(files: unknown): UploadedPluginFile[] {
  if (!Array.isArray(files) || !files.length) {
    throw new Error("缺少 files（请选择要上传的 .ts 文件）");
  }
  if (files.length > MAX_UPLOAD_FILES_PER_BATCH) {
    throw new Error(
      `单批最多 ${MAX_UPLOAD_FILES_PER_BATCH} 个文件，本次 ${files.length} 个，请分批上传`,
    );
  }
  return files.map((f) => {
    const item = (f || {}) as Record<string, unknown>;
    return {
      fileName: String(item.fileName || ""),
      content: typeof item.content === "string" ? item.content : "",
    };
  });
}

/**
 * Inspect a batch of user-picked .ts files (panel 批量上传 -> 检测):
 * per-file plugin shape / version / commands / auto badge / conflicts,
 * plus batch-internal duplicate names and command clashes. Writes
 * nothing; the user then picks which candidates to install.
 */
export async function tpmInspectUploads(files: unknown): Promise<{
  count: number;
  installable: number;
  items: UploadedPluginCandidate[];
}> {
  const list = normalizeUploadFiles(files);
  let catalog: PluginCatalog = {};
  try {
    catalog = (await getPluginCatalog()).catalog;
  } catch {
    catalog = {};
  }
  const items = list.map((f) => inspectUploadedPlugin(f.fileName, f.content, catalog));
  const seenNames = new Map<string, string>();
  const seenCommands = new Map<string, string>();
  for (const item of items) {
    if (item.name) {
      const first = seenNames.get(item.name);
      if (first) {
        item.installable = false;
        item.landsAs = null;
        item.reasons.push(`本批内与 ${first} 重名（同为插件 ${item.name}），仅保留第一个可装`);
      } else {
        seenNames.set(item.name, item.fileName);
      }
    }
    for (const cmd of item.commands) {
      const owner = seenCommands.get(cmd);
      if (owner && owner !== item.name) {
        item.conflicts.push(`命令 .${cmd} 与本批插件 ${owner} 冲突`);
      } else if (!owner) {
        seenCommands.set(cmd, item.name);
      }
    }
  }
  return {
    count: items.length,
    installable: items.filter((x) => x.installable).length,
    items,
  };
}

/**
 * Install the selected uploaded files one by one (incremental load per
 * plugin, never a full reload). Auto side-effect plugins land in
 * plugins-disabled/ and are not loaded here; explicit enable only.
 */
export async function tpmInstallUploads(files: unknown): Promise<{
  ok: string[];
  failed: Array<{ name: string; error: string }>;
  details: InstallOutcome[];
}> {
  const list = normalizeUploadFiles(files);
  return withLock(async () => {
    let catalog: PluginCatalog = {};
    try {
      catalog = (await getPluginCatalog()).catalog;
    } catch {
      catalog = {};
    }
    const ok: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const details: InstallOutcome[] = [];
    const seen = new Set<string>();
    for (const file of list) {
      const label = file.fileName || "(未命名文件)";
      try {
        const candidate = inspectUploadedPlugin(file.fileName, file.content, catalog);
        if (candidate.name && seen.has(candidate.name)) {
          throw new Error(`本批内重名插件 ${candidate.name}，已跳过后一份`);
        }
        if (candidate.name) seen.add(candidate.name);
        const outcome = installUploadedPlugin(file.fileName, file.content, catalog);
        try {
          const db = await getDatabase();
          db.data[outcome.name] = {
            url: db.data[outcome.name]?.url || "",
            desc: candidate.desc || db.data[outcome.name]?.desc,
            _updatedAt: Date.now(),
          };
          await db.write();
        } catch (e) {
          logger.error(`[panel-tpm] record upload ${outcome.name} failed`, e);
        }
        if (outcome.enabled) {
          try {
            await incrementalLoad(outcome.name);
          } catch (e) {
            throw new Error(
              `文件已写入 plugins/${outcome.name}.ts，但增量加载失败：${e instanceof Error ? e.message : String(e)}（已安排全量重载兜底）`,
            );
          }
        }
        ok.push(outcome.name);
        details.push(outcome);
      } catch (e: unknown) {
        failed.push({
          name: label,
          error: e instanceof Error ? e.message : String(e),
        });
      }
    }
    return { ok, failed, details };
  });
}
