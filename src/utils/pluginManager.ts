import path from "path";
import fs from "fs";
import { isValidPlugin, Plugin, type PanelSettingsAdapter } from "@utils/pluginBase";
import { NewMessageEvent, NewMessage } from "teleproto/events";
import { AliasDB } from "./aliasDB";
import { Api } from "teleproto";
import { cronManager } from "./cronManager";
import {
  EditedMessage,
  EditedMessageEvent,
} from "teleproto/events/EditedMessage";
import type { MusegramRuntime } from "./runtimeManager";
import {
  getCurrentGeneration,
  getGlobalClient,
  reloadRuntime,
  tryGetCurrentRuntime,
} from "./runtimeAccess";
import type { GenerationContext } from "./generationContext";
import { getDisabledBuiltins, isBuiltinPlugin } from "./builtinPlugins";
import {
  enqueueAndWait,
  registerWorkbenchHandler,
  type WorkbenchTask,
} from "./workbench";

type ClientEventBuilder = NonNullable<Parameters<MusegramRuntime["client"]["removeEventHandler"]>[1]>;

type MessageWithText = Api.Message & {
  text?: string;
};

type MutableMessageWithText = MessageWithText & {
  message: string;
  text: string;
};

type PluginEntry = {
  original?: string;
  aliasFinal?: string;
  plugin: Plugin;
  builtin?: boolean;
};

const validPlugins: Plugin[] = [];
const plugins: Map<string, PluginEntry> = new Map();
const loadedPluginFiles: Set<string> = new Set();

interface PluginRecord {
  plugin: Plugin;
  file: string;
  builtin: boolean;
  /** Per-plugin child scope: unload disposes only this plugin resources. */
  context: GenerationContext;
  /** Lazy stub: enabled but body not required yet (pure-command user plugins). */
  lazy?: boolean;
  loaded: boolean;
  runtime?: MusegramRuntime;
  loading?: Promise<Plugin>;
  /** listenMessage/event/cron hooks already registered for this record. */
  hooksRegistered?: boolean;
  cronRegistered?: boolean;
}
const pluginRecords = new Map<string, PluginRecord>();
let pluginLoadDepth = 0;

const USER_PLUGIN_PATH = path.join(process.cwd(), "plugins");
const DEFAUTL_PLUGIN_PATH = path.join(process.cwd(), "src", "plugin");
const PROJECT_ROOT = process.cwd();
const CACHE_PURGE_EXCLUDE = new Set<string>([
  path.resolve(PROJECT_ROOT, "src/utils/pluginManager.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/pluginManager.js"),
  path.resolve(PROJECT_ROOT, "src/utils/pluginBase.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/pluginBase.js"),
  path.resolve(PROJECT_ROOT, "src/utils/cronManager.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/cronManager.js"),
  path.resolve(PROJECT_ROOT, "src/utils/runtimeManager.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/runtimeManager.js"),
  path.resolve(PROJECT_ROOT, "src/utils/runtimeAccess.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/runtimeAccess.js"),
  // Logger overrides console.* once at startup. Purging it on reload caused
  // the new Logger class to capture the already-wrapped console.log as
  // "original", stacking another wrapper every reload (visible as nested
  // timestamps in PM2 logs).
  path.resolve(PROJECT_ROOT, "src/utils/logger.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/logger.js"),
  // channelGapBreaker holds the per-channel failure window + cooldown map.
  // Purging it on reload reset the 6h cooldown state, allowing the breaker
  // to re-fire repeatedly for the same channel within minutes. Also avoids
  // a split-brain where runtimeManager (excluded) and logger (was purged)
  // referenced different module instances.
  path.resolve(PROJECT_ROOT, "src/utils/channelGapBreaker.ts"),
  path.resolve(PROJECT_ROOT, "src/utils/channelGapBreaker.js"),
  // Shared CJS helpers used by precompiled plugins. Purging this on reload
  // is harmless (stateless) but wasteful — every plugin re-require()s it.
  path.resolve(PROJECT_ROOT, "scripts/cjs-helpers.js"),
]);

let prefixes = [".", "。", "$"];
const envPrefixes =
  process.env.MUSEGRAM_PREFIX?.split(/\s+/g).filter((p) => p.length > 0) || [];
if (envPrefixes.length > 0) {
  prefixes = envPrefixes;
} else if (process.env.NODE_ENV === "development") {
  prefixes = ["!", "！"];
}
console.log(
  `[PREFIXES] ${prefixes.join(" ")} (${envPrefixes.length > 0 ? "" : "可"}使用环境变量 MUSEGRAM_PREFIX 覆盖, 多个前缀用空格分隔)`
);

function getPrefixes(): string[] {
  return prefixes;
}

function setPrefixes(newList: string[]): void {
  prefixes = newList;
}

function normalizePath(filePath: string): string {
  return path.resolve(filePath);
}

function isProjectFile(filePath: string): boolean {
  const normalized = normalizePath(filePath);
  return normalized.startsWith(PROJECT_ROOT + path.sep);
}

function shouldPurgeCache(filePath: string): boolean {
  if (!filePath) return false;
  const normalized = normalizePath(filePath);
  if (!isProjectFile(normalized)) return false;
  // Panel 服务是进程级单例（bot 长轮询、HTTP、隧道）。reload 清掉
  // 其模块缓存会让旧实例成孤儿继续运行、新实例再起一份：bot 双
  // 轮询互踢 409、HTTP 端口漂移（2026-12-21 实测）。整目录排除。
  if (normalized.startsWith(path.resolve(PROJECT_ROOT, "src/utils/panel") + path.sep)) return false;
  if (CACHE_PURGE_EXCLUDE.has(normalized)) return false;
  if (normalized.includes(`${path.sep}node_modules${path.sep}`)) return false;
  if (!/\.(ts|js|cjs|mjs|cts|mts)$/.test(normalized)) return false;
  return true;
}

function collectModuleSubtree(moduleId: string, visited = new Set<string>()): Set<string> {
  const resolved = require.resolve(moduleId);
  const mod = require.cache[resolved];
  if (!mod) return visited;
  if (visited.has(mod.id)) return visited;
  visited.add(mod.id);

  for (const child of mod.children || []) {
    if (child?.id && shouldPurgeCache(child.id)) {
      collectModuleSubtree(child.id, visited);
    }
  }

  return visited;
}

function purgeModuleCache(modulePaths: Iterable<string>): void {
  const idsToDelete = new Set<string>();

  for (const filePath of modulePaths) {
    try {
      const resolved = require.resolve(filePath);
      if (!shouldPurgeCache(resolved)) continue;
      idsToDelete.add(resolved);
      const subtree = collectModuleSubtree(resolved);
      for (const id of subtree) {
        if (shouldPurgeCache(id)) {
          idsToDelete.add(id);
        }
      }
    } catch {
      // ignore unresolved files during cleanup
    }
  }

  for (const id of idsToDelete) {
    delete require.cache[id];
  }

  if (idsToDelete.size > 0) {
    console.log(`[RELOAD] Purged ${idsToDelete.size} module cache entries.`);
  }
}

function dynamicRequireWithDeps(filePath: string) {
  try {
    const normalized = normalizePath(filePath);
    loadedPluginFiles.add(normalized);
    delete require.cache[require.resolve(normalized)];
    return require(normalized);
  } catch (err) {
    console.error(`Failed to require ${filePath}:`, err);
    return null;
  }
}

function registerPluginCommands(record: PluginRecord, aliasList: Array<{ original: string; final: string }>): void {
  const { plugin, builtin } = record;
  for (const cmd of Object.keys(plugin.cmdHandlers)) {
    const existing = plugins.get(cmd);
    // Full-load order is user plugins first, builtin second: builtin wins
    // command collisions. Incremental user load must not shadow builtin.
    if (!existing || builtin || !existing.builtin) {
      plugins.set(cmd, { plugin, builtin });
    }
    for (const rec of aliasList.filter(
      (r) => r.final === cmd || r.final.startsWith(cmd + " ")
    )) {
      const ex = plugins.get(rec.original);
      if (!ex || builtin || !ex.builtin) {
        plugins.set(rec.original, { plugin, original: cmd, aliasFinal: rec.final, builtin });
      }
    }
  }
}

function readAliasList(): Array<{ original: string; final: string }> {
  const aliasDB = new AliasDB();
  const aliasList = aliasDB.list();
  aliasDB.close();
  return aliasList;
}

/**
 * Reverse migration for installs that went through the short-lived
 * "all official plugins built-in" layout: feature plugins the user had
 * switched on in Settings (assets/builtin/config.json `enabled`) are
 * restored as installed+enabled user plugins (plugins/<name>.ts copied
 * from plugins-available/), so their enabled set is unchanged. Names
 * that are still built-in are left alone. Idempotent: migrated names
 * are removed from the built-in config.
 */
function migrateOfficialBuiltinBackToStore(): void {
  try {
    const cfgFile = path.join(process.cwd(), "assets", "builtin", "config.json");
    if (!fs.existsSync(cfgFile)) return;
    const cfg = JSON.parse(fs.readFileSync(cfgFile, "utf8"));
    if (!Array.isArray(cfg.enabled)) return;
    const availDir = path.join(process.cwd(), "plugins-available");
    const keep: string[] = [];
    let changed = false;
    for (const name of cfg.enabled) {
      const avail = path.join(availDir, `${name}.ts`);
      if (typeof name !== "string" || isBuiltinPlugin(name) || !fs.existsSync(avail)) {
        keep.push(name);
        continue;
      }
      const dest = path.join(USER_PLUGIN_PATH, `${name}.ts`);
      fs.mkdirSync(USER_PLUGIN_PATH, { recursive: true });
      if (!fs.existsSync(dest)) fs.copyFileSync(avail, dest);
      changed = true;
      console.log(`[PLUGIN] 官方功能插件 ${name} 已恢复为远程插件并保持开启`);
    }
    if (changed) {
      cfg.enabled = keep;
      if (Array.isArray(cfg.disabled)) {
        cfg.disabled = cfg.disabled.filter(
          (n: unknown) => typeof n !== "string" || isBuiltinPlugin(n) || !fs.existsSync(path.join(availDir, `${n}.ts`)),
        );
      }
      fs.writeFileSync(cfgFile, JSON.stringify(cfg, null, 2) + "\n", "utf8");
    }
  } catch (e) {
    console.error("[PLUGIN] official store migration failed", e);
  }
}


// ── Lazy loading ──────────────────────────────────────────────────────
// Pure-command user plugins (no listener/cron/timer/setup/eventHandlers)
// are registered as stubs at startup: only command names + description
// are parsed statically from source, the plugin body is NOT required.
// First command invocation transparently loads the body, runs setup,
// registers listeners/cron (none for pure-command, by classification)
// and dispatches to the real handler — behaviour identical to eager
// loading, minus the idle memory. Auto side-effect plugins and all
// built-ins stay eager so listeners never miss events. If static
// parsing cannot find the command table, fall back to eager loading.

function isAutoPluginSource(content: string): boolean {
  return (
    /\blistenMessageHandler(?!IgnoreEdited)\b/.test(content) ||
    /\beventHandlers\b/.test(content) ||
    /^\s+cronTasks\s*[?:=]/m.test(content) ||
    /cronManager|from\s+["']cron["']|node-cron|scheduleJob/.test(content) ||
    /(?<!lifecycle\.)\bsetInterval\s*\(/.test(content) ||
    /^\s+(async\s+)?setup\s*\(/m.test(content)
  );
}

/** Statically extract top-level cmdHandlers keys without executing code. */
function extractCommandNames(content: string): string[] | null {
  const m = /\bcmdHandlers\b/.exec(content);
  if (!m) return null;
  const head = content.slice(m.index + m[0].length, m.index + m[0].length + 400);
  const m2 = /=\s*\{/.exec(head);
  if (!m2) return null;
  let i = m.index + m[0].length + m2.index + m2[0].length - 1;
  const start = i;
  let depth = 0;
  let state: string | null = null;
  let esc = false;
  while (i < content.length) {
    const c = content[i];
    if (state) {
      if (esc) esc = false;
      else if (c === "\\") esc = true;
      else if (c === state) state = null;
      i++;
      continue;
    }
    if (content.startsWith("//", i)) {
      const nl = content.indexOf("\n", i);
      i = nl < 0 ? content.length : nl;
      continue;
    }
    if (content.startsWith("/*", i)) {
      const e = content.indexOf("*/", i);
      i = e < 0 ? content.length : e + 2;
      continue;
    }
    if (c === '"' || c === "'" || c === "`") state = c;
    else if (c === "{") depth++;
    else if (c === "}") {
      depth--;
      if (depth === 0) break;
    }
    i++;
  }
  if (depth !== 0) return null;
  // Strip comments (string/template aware) so a comment line between
  // entries cannot poison the prev-token check below and drop the next
  // key (music_bot .netease lazy-registration miss).
  const rawBody = content.slice(start + 1, i);
  let body = "";
  {
    let st: string | null = null;
    let es = false;
    for (let k = 0; k < rawBody.length; k++) {
      const c = rawBody[k];
      if (st) {
        body += c;
        if (es) es = false;
        else if (c === "\\") es = true;
        else if (c === st) st = null;
        continue;
      }
      if (rawBody.startsWith("//", k)) {
        const nl = rawBody.indexOf("\n", k);
        k = (nl < 0 ? rawBody.length : nl) - 1;
        body += " ";
        continue;
      }
      if (rawBody.startsWith("/*", k)) {
        const e = rawBody.indexOf("*/", k);
        k = (e < 0 ? rawBody.length : e + 2) - 1;
        body += " ";
        continue;
      }
      if (c === "\"" || c === "'" || c === "`") st = c;
      body += c;
    }
  }
  const keys: string[] = [];
  depth = 0;
  state = null;
  esc = false;
  let j = 0;
  while (j < body.length) {
    const c = body[j];
    if (state) {
      if (esc) esc = false;
      else if (c === "\\") esc = true;
      else if (c === state) state = null;
      j++;
      continue;
    }
    if (body.startsWith("//", j)) {
      const nl = body.indexOf("\n", j);
      j = nl < 0 ? body.length : nl;
      continue;
    }
    if (body.startsWith("/*", j)) {
      const e = body.indexOf("*/", j);
      j = e < 0 ? body.length : e + 2;
      continue;
    }
    if (c === '"' || c === "'" || c === "`") { state = c; j++; continue; }
    if (c === "{" || c === "[" || c === "(") depth++;
    else if (c === "}" || c === "]" || c === ")") depth--;
    else if (depth === 0) {
      const prev = body.slice(0, j).trimEnd();
      if (!prev || prev.endsWith(",") || prev.endsWith("{")) {
        // Top-level spread keys cannot be resolved statically: bail eager.
        if (/^\s*\.\.\./.test(body.slice(j))) return null;
        const mm = /^\s*([A-Za-z_$][\w$]*|"[^"]+"|'[^']+')\s*(:|,|\(|$)/.exec(body.slice(j));
        if (mm) {
          keys.push(mm[1].replace(/^["']|["']$/g, ""));
          j += mm[0].length;
          continue;
        }
      }
    }
    j++;
  }
  return keys.length ? [...new Set(keys)] : null;
}

function extractDescription(content: string, name: string, cmds: string[]): string {
  const m =
    /description[^=]*=\s*`([^`]{2,2000})`/.exec(content) ||
    /description[^=]*=\s*"([^"]{2,2000})"/.exec(content) ||
    /description[^=]*=\s*'([^']{2,2000})'/.exec(content);
  let desc = m ? m[1].replace(/\$\{[^}]*\}/g, "").trim() : "";
  if (!desc) desc = `${name} 插件`;
  return `${desc}\n命令：${cmds.map((c) => "." + c).join(" ")}（懒加载，首次指令时加载）`;
}

/** Load a lazy stub's real body once; concurrent calls share the promise. */
async function ensurePluginLoaded(record: PluginRecord): Promise<Plugin> {
  if (record.loaded) return record.plugin;
  if (record.loading) return record.loading;
  const runtime = record.runtime;
  if (!runtime) throw new Error(`插件运行时未就绪: ${record.plugin.name}`);
  record.loading = (async () => {
    const t0 = Date.now();
    const mod = dynamicRequireWithDeps(record.file);
    if (!mod) throw new Error(`插件加载失败: ${record.plugin.name}（require 报错，见日志）`);
    const plugin = mod.default;
    if (!isValidPlugin(plugin)) throw new Error(`插件不合法: ${record.plugin.name}`);
    if (!plugin.name) plugin.name = record.plugin.name;
    const stub = record.plugin;
    record.plugin = plugin;
    record.loaded = true;
    const idx = validPlugins.indexOf(stub);
    if (idx >= 0) validPlugins[idx] = plugin;
    else validPlugins.push(plugin);
    // Drop stub-only command entries the real plugin does not provide,
    // then register the real command table (aliases included).
    for (const [cmd, entry] of [...plugins.entries()]) {
      if (entry.plugin === stub) plugins.delete(cmd);
    }
    registerPluginCommands(record, readAliasList());
    try {
      await runPluginSetup(record, runtime);
    } catch (error) {
      console.error(`[LAZY] Plugin setup failed: ${plugin.name} (continuing)`, error);
    }
    dealListenMessagePlugin(runtime, record);
    dealCronPlugin(runtime, record);
    try {
      // Panel settings adapter appears only after real load; sync it in.
      const reg = require("./panel/settingsRegistry");
      reg.syncPluginPanelAdapters?.();
    } catch { /* panel optional */ }
    console.log(`[LAZY] ${plugin.name} 首次调用已加载 (${Date.now() - t0}ms)`);
    return plugin;
  })();
  try {
    return await record.loading;
  } catch (e) {
    record.loading = undefined;
    throw e;
  }
}

interface LazyMeta {
  auto: boolean;
  cmds: string[] | null;
  description: string;
  ignoreEdited: boolean;
  hasPanel: boolean;
}

const LAZY_INDEX_FILE = path.join(process.cwd(), ".plugin-cache", "lazy-index.json");
let lazyIndex: Record<string, { mtimeMs: number; size: number; meta: LazyMeta }> | null = null;
let lazyIndexDirty = false;

function loadLazyIndex(): NonNullable<typeof lazyIndex> {
  if (lazyIndex) return lazyIndex;
  try {
    lazyIndex = JSON.parse(fs.readFileSync(LAZY_INDEX_FILE, "utf8"));
  } catch {
    lazyIndex = {};
  }
  return lazyIndex!;
}

function saveLazyIndex(): void {
  if (!lazyIndexDirty || !lazyIndex) return;
  lazyIndexDirty = false;
  try {
    fs.mkdirSync(path.dirname(LAZY_INDEX_FILE), { recursive: true });
    fs.writeFileSync(LAZY_INDEX_FILE, JSON.stringify(lazyIndex), "utf8");
  } catch { /* 缓存写失败不影响运行 */ }
}

function lazyMetaFor(pluginPath: string, pluginName: string): LazyMeta | null {
  let stat: fs.Stats;
  try {
    stat = fs.statSync(pluginPath);
  } catch {
    return null;
  }
  const index = loadLazyIndex();
  const hit = index[pluginPath];
  if (hit && hit.mtimeMs === stat.mtimeMs && hit.size === stat.size) return hit.meta;
  let content: string;
  try {
    content = fs.readFileSync(pluginPath, "utf8");
  } catch {
    return null;
  }
  const cmds = extractCommandNames(content);
  const meta: LazyMeta = {
    auto: isAutoPluginSource(content),
    cmds,
    description: cmds ? extractDescription(content, pluginName, cmds) : "",
    ignoreEdited: !/ignoreEdited\s*=\s*false/.test(content),
    hasPanel: /\bpanelAdapter\b/.test(content),
  };
  index[pluginPath] = { mtimeMs: stat.mtimeMs, size: stat.size, meta };
  lazyIndexDirty = true;
  return meta;
}

function makeLazyStub(
  name: string,
  meta: LazyMeta,
  cmds: string[],
  getRecord: () => PluginRecord,
): Plugin {
  const cmdHandlers: Plugin["cmdHandlers"] = {};
  for (const cmd of cmds) {
    cmdHandlers[cmd] = async (msg, trigger) => {
      const real = await ensurePluginLoaded(getRecord());
      const handler = real.cmdHandlers[cmd];
      if (!handler) throw new Error(`插件 ${name} 未提供命令 ${cmd}`);
      await handler(msg, trigger);
    };
  }
  const stub = {
    name,
    description: meta.description,
    cmdHandlers,
    ignoreEdited: meta.ignoreEdited,
  } as unknown as Plugin;
  if (meta.hasPanel) {
    // Settings page stays visible; opening it loads the body on demand.
    (stub as Plugin).panelAdapter = {
      id: name,
      title: name,
      category: "插件配置",
      getSchema: async () => {
        const real = await ensurePluginLoaded(getRecord());
        if (!real.panelAdapter) throw new Error(`插件 ${name} 无设置页`);
        return real.panelAdapter.getSchema();
      },
      getValues: async () => {
        const real = await ensurePluginLoaded(getRecord());
        if (!real.panelAdapter) throw new Error(`插件 ${name} 无设置页`);
        return real.panelAdapter.getValues();
      },
      setValues: async (patch) => {
        const real = await ensurePluginLoaded(getRecord());
        if (!real.panelAdapter) throw new Error(`插件 ${name} 无设置页`);
        return real.panelAdapter.setValues(patch);
      },
    };
  }
  return stub;
}

/** Try to register a user plugin lazily; returns false to load eagerly. */
function tryRegisterLazy(
  pluginPath: string,
  pluginName: string,
  runtime: MusegramRuntime,
  aliasList: Array<{ original: string; final: string }>,
): boolean {
  const meta = lazyMetaFor(pluginPath, pluginName);
  if (!meta || meta.auto || !meta.cmds) return false;
  const cmds = meta.cmds;
  let record: PluginRecord;
  const stub = makeLazyStub(pluginName, meta, cmds, () => record);
  record = {
    plugin: stub,
    file: normalizePath(pluginPath),
    builtin: false,
    context: runtime.context.createChild(),
    lazy: true,
    loaded: false,
    runtime,
  };
  pluginRecords.set(record.file, record);
  validPlugins.push(stub);
  registerPluginCommands(record, aliasList);
  console.log(`[LAZY] ${pluginName} 已启用未加载（命令 ${cmds.join("/")}，首次指令时加载）`);
  return true;
}

/** Load state per plugin name, for panel store/help badges. */
function getPluginLoadStates(): Record<string, { loaded: boolean; lazy: boolean; builtin: boolean }> {
  const out: Record<string, { loaded: boolean; lazy: boolean; builtin: boolean }> = {};
  for (const r of pluginRecords.values()) {
    if (r.plugin.name) {
      out[r.plugin.name] = { loaded: r.loaded, lazy: !!r.lazy, builtin: r.builtin };
    }
  }
  return out;
}

async function setPlugins(basePath: string, runtime: MusegramRuntime) {
  const files = fs
    .readdirSync(basePath)
    .filter((file) => file.endsWith(".ts"));
  const aliasList = readAliasList();

  const disabledBuiltins =
    basePath === DEFAUTL_PLUGIN_PATH ? getDisabledBuiltins() : new Set<string>();
  for (const file of files) {
    const pluginName = path.basename(file, ".ts");
    if (disabledBuiltins.has(pluginName)) {
      console.log(`[PLUGIN] 内置插件 ${pluginName} 已在设置中关闭，跳过加载`);
      continue;
    }
    if (basePath === USER_PLUGIN_PATH && isBuiltinPlugin(pluginName)) {
      console.log(`[PLUGIN] ${pluginName} 已迁移为系统插件，跳过旧用户副本`);
      continue;
    }
    const pluginPath = path.resolve(basePath, file);
    if (basePath === USER_PLUGIN_PATH && tryRegisterLazy(pluginPath, pluginName, runtime, aliasList)) {
      continue;
    }
    const mod = dynamicRequireWithDeps(pluginPath);
    if (!mod) continue;
    const plugin = mod.default;
    if (!isValidPlugin(plugin)) continue;
    if (!plugin.name) plugin.name = path.basename(file, ".ts");
    const record: PluginRecord = {
      plugin,
      file: normalizePath(pluginPath),
      builtin: basePath === DEFAUTL_PLUGIN_PATH,
      context: runtime.context.createChild(),
      loaded: true,
      runtime,
    };
    pluginRecords.set(record.file, record);
    validPlugins.push(plugin);
    registerPluginCommands(record, aliasList);
  }
}

function isPluginLoadInProgress(): boolean {
  return pluginLoadDepth > 0;
}

function getPluginEntry(command: string): PluginEntry | undefined {
  return plugins.get(command);
}

function listPluginEntries(): PluginEntry[] {
  const seen = new Set<Plugin>();
  const out: PluginEntry[] = [];
  for (const e of plugins.values()) {
    if (e.original) continue;
    if (seen.has(e.plugin)) continue;
    seen.add(e.plugin);
    out.push(e);
  }
  return out.sort((a, b) => (a.plugin.name || "").localeCompare(b.plugin.name || ""));
}

function listCommands(): string[] {
  return Array.from(plugins.keys()).sort((a, b) => a.localeCompare(b));
}

function getCommandFromMessage(
  msg: Api.Message | string,
  diyPrefixes?: string[]
): string | null {
  let pfs = getPrefixes();
  if (diyPrefixes && diyPrefixes.length > 0) {
    pfs = diyPrefixes;
  }
  const text = typeof msg === "string" ? msg : msg.message;

  const matched = pfs.find((p) => text.startsWith(p));
  if (!matched) return null;

  const rest = text.slice(matched.length).trim();
  if (!rest) return null;

  const parts = rest.split(/\s+/).filter(Boolean);
  if (parts.length === 0) return null;

  const aliasDB = new AliasDB();
  let aliasCandidate: string | null = null;
  for (let i = parts.length; i >= 1; i--) {
    const candidate = parts.slice(0, i).join(" ");
    if (aliasDB.get(candidate)) {
      aliasCandidate = candidate;
      break;
    }
  }
  aliasDB.close();

  if (aliasCandidate) {
    return aliasCandidate;
  }

  const cmd = parts[0];
  if (/^[a-z0-9_]+$/i.test(cmd)) return cmd;

  return null;
}

const pendingCommandMsgs = new Map<
  string,
  { msg: Api.Message; trigger?: Api.Message; isEdited?: boolean }
>();
let pluginsReadyResolve: (() => void) | null = null;
const pluginsReady = new Promise<void>((resolve) => {
  pluginsReadyResolve = resolve;
});

function isOwnerCommandMessage(msg: Api.Message): boolean {
  if (msg.out) return true;
  if (msg.fwdFrom) return false;
  const peer = msg.peerId as any;
  if (!peer || peer.channelId != null || peer.chatId != null) return false;
  const peerUserId = peer.userId?.toString();
  const meId = tryGetCurrentRuntime()?.meId;
  if (!peerUserId || !meId || peerUserId !== String(meId)) return false;
  const from = msg.fromId as any;
  if (from && from.userId?.toString() !== String(meId)) return false;
  return true;
}

/** 工作台交互指令道 handler：同进程用内存消息，重启恢复靠 payload 取回原消息。 */
registerWorkbenchHandler("command", async (task: WorkbenchTask) => {
  await Promise.race([
    pluginsReady,
    new Promise((r) => setTimeout(r, 120_000)),
  ]);
  const payload = (task.payload || {}) as any;
  const key = `${payload.chatId}:${payload.msgId}:${payload.cmd}`;
  const pending = pendingCommandMsgs.get(key);
  pendingCommandMsgs.delete(key);
  let msg: Api.Message | undefined = pending?.msg;
  if (!msg) {
    const client: any = await getGlobalClient();
    const msgs = await client.getMessages(payload.chatId, { ids: [payload.msgId] });
    msg = Array.isArray(msgs) ? msgs[0] : msgs;
    if (!msg) throw new Error(`原指令消息已不存在（chat=${payload.chatId} msg=${payload.msgId}）`);
    console.log(`[WORKBENCH] 恢复指令任务 ${task.id} .${payload.cmd}，已取回原消息执行`);
  }
  if (!isOwnerCommandMessage(msg)) throw new Error(`原指令消息非主人本人发送，拒绝执行（chat=${payload.chatId} msg=${payload.msgId}）`);
  if (!pending) {
    // 重启恢复的指令：退出进程类指令（restart/exit 及其别名）绝不重放，
    // 否则每次启动都再次重启形成循环。原指令已在上个进程执行过。
    const entry = getPluginEntry(String(payload.cmd));
    const canonical = (entry?.aliasFinal || entry?.original || String(payload.cmd)).split(/\s+/)[0];
    if (canonical === "restart" || canonical === "exit") {
      console.warn(`[WORKBENCH] 恢复指令 .${payload.cmd} 为进程重启指令，跳过重放`);
      return `指令 .${payload.cmd} 已在重启前执行，不重放`;
    }
  }
  const ok = await dispatchCommandPlugin({
    cmd: String(payload.cmd),
    msg,
    trigger: pending?.trigger,
    isEdited: pending?.isEdited,
  });
  if (!ok) throw new Error(`指令 .${payload.cmd} 执行失败（见上方 [CMD] 日志）`);
  return `指令 .${payload.cmd} 执行完成`;
});

/**
 * 所有指令先入工作台交互道队列再串行执行（防并发竞态/超时丢任务），
 * 调用方等任务完成，命令原语义不变。监听类事件不走此道、直通处理。
 */
async function dealCommandPluginWithMessage(param: {
  cmd: string;
  isEdited?: boolean;
  msg: Api.Message;
  trigger?: Api.Message;
}): Promise<boolean> {
  const { cmd, msg } = param;
  if (!isOwnerCommandMessage(msg)) return false;
  if (!getPluginEntry(cmd)) return false;
  const chatId = msg.chatId ? msg.chatId.toString() : "";
  // 编辑后重发的指令是新一次执行意图：幂等键带 editDate，避免命中已完成任务被吞
  const key = `${chatId}:${msg.id}:${cmd}` +
    (param.isEdited ? `:e${(msg as any).editDate || Date.now()}` : "");
  pendingCommandMsgs.set(key, {
    msg,
    trigger: param.trigger,
    isEdited: param.isEdited,
  });
  try {
    const task = await enqueueAndWait({
      lane: "interactive",
      kind: "command",
      label: `.${cmd}`,
      payload: { cmd, chatId, msgId: msg.id },
      idempotencyKey: `command:${key}`,
      maxAttempts: 1,
    });
    return task.status === "completed";
  } finally {
    pendingCommandMsgs.delete(key);
  }
}

async function dispatchCommandPlugin(param: {
  cmd: string;
  isEdited?: boolean;
  msg: Api.Message;
  trigger?: Api.Message;
}): Promise<boolean> {
  const { cmd, msg, isEdited, trigger } = param;
  const pluginEntry = getPluginEntry(cmd);

  try {
    if (!pluginEntry) return false;

    if (isEdited && pluginEntry.plugin.ignoreEdited) {
      return true;
    }

    const original = pluginEntry.original;
    let targetCmd = original || cmd;
    let targetMsg: Api.Message = msg;

    if (original && pluginEntry.aliasFinal && pluginEntry.aliasFinal !== original) {
      const pfs = getPrefixes();
      const base = msg as MessageWithText;
      const text: string = base.message || base.text || "";
      const matched = pfs.find((p) => text.startsWith(p)) || "";
      const rest = text.slice(matched.length).trim();
      const parts = rest.split(/\s+/).filter(Boolean);

      const aliasParts = cmd.split(/\s+/).filter(Boolean);
      const finalParts = pluginEntry.aliasFinal.split(/\s+/).filter(Boolean);

      if (
        parts.length >= aliasParts.length &&
        aliasParts.every((w, idx) => parts[idx] === w)
      ) {
        const extraParts = parts.slice(aliasParts.length);
        const newRest = [...finalParts, ...extraParts].join(" ");
        const newText = matched + newRest;

        const newMsg = Object.create(Object.getPrototypeOf(base)) as MutableMessageWithText;
        Object.assign(newMsg, base);

        Object.defineProperty(newMsg, "message", {
          value: newText,
          writable: true,
          configurable: true,
        });
        Object.defineProperty(newMsg, "text", {
          value: newText,
          writable: true,
          configurable: true,
        });

        targetMsg = newMsg as Api.Message;
      }
    }

    const handler = pluginEntry.plugin.cmdHandlers[targetCmd];
    if (handler) {
      const t0 = Date.now();
      await handler(targetMsg, trigger);
      console.log(
        `[CMD] .${targetCmd} 执行完成 (${Date.now() - t0}ms) plugin=${pluginEntry.plugin.name || "unknown"}`
      );
    }
    return true;
  } catch (error) {
    console.error(`[CMD] .${cmd} 执行失败 plugin=${pluginEntry?.plugin?.name || "unknown"}:`, error);
    const errorMsg = `处理命令时出错：${error instanceof Error ? error.message : String(error)}`;
    try {
      await msg.edit({ text: errorMsg });
    } catch (editError) {
      console.error("Failed to show command error message (client may be destroyed):", editError);
    }
    return false;
  }
}

async function dealCommandPlugin(
  event: NewMessageEvent | EditedMessageEvent
): Promise<void> {
  const msg = event.message;
  if (!isOwnerCommandMessage(msg)) return;
  const cmd = getCommandFromMessage(msg);
  if (cmd) {
    const isEdited = event instanceof EditedMessageEvent;
    await dealCommandPluginWithMessage({ cmd, msg, isEdited });
  }
}

async function dealNewMsgEvent(event: NewMessageEvent): Promise<void> {
  await dealCommandPlugin(event);
}

async function dealEditedMsgEvent(event: EditedMessageEvent): Promise<void> {
  await dealCommandPlugin(event);
}

const listenerHandleEdited =
  process.env.MUSEGRAM_LISTENER_HANDLE_EDITED?.split(/\s+/g).filter(
    (p) => p.length > 0
  ) || [];

console.log(
  `[LISTENER_HANDLE_EDITED] 不忽略监听编辑的消息的插件: ${
    listenerHandleEdited.length === 0
      ? "未设置"
      : listenerHandleEdited.join(", ")
  } (可使用环境变量 MUSEGRAM_LISTENER_HANDLE_EDITED 设置, 多个插件用空格分隔)`
);


/** 有限并发执行：setup/cleanup 多为网络/IO 等待，串行是全量重载主耗时之一。 */
async function runWithConcurrency<T>(
  items: T[],
  limit: number,
  fn: (item: T) => Promise<void>,
): Promise<void> {
  let idx = 0;
  const workers = Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (idx < items.length) {
      const item = items[idx++];
      await fn(item);
    }
  });
  await Promise.all(workers);
}

async function runPluginSetup(record: PluginRecord, runtime: MusegramRuntime): Promise<void> {
  const { plugin } = record;
  if (typeof plugin.setup !== "function") return;
  await record.context.runTask(
    async () => {
      await plugin.setup?.({
        generation: runtime.generation,
        signal: record.context.signal,
        lifecycle: record.context,
      });
    },
    { label: `plugin-setup:${plugin.name || "unknown"}` }
  );
}

function trackClientEventHandler<TEvent>(
  runtime: MusegramRuntime,
  handler: (event: TEvent) => void | Promise<void>,
  eventBuilder: ClientEventBuilder,
  label: string,
  context: GenerationContext = runtime.context
): void {
  const { client } = runtime;
  context.trackListener<TEvent>(
    (trackedHandler) => client.addEventHandler(trackedHandler, eventBuilder),
    (trackedHandler) => client.removeEventHandler(trackedHandler, eventBuilder),
    (event) => {
      if (runtime.generation !== getCurrentGeneration()) return;
      return handler(event);
    },
    { label }
  );
}

function dealListenMessagePlugin(runtime: MusegramRuntime, only?: PluginRecord): void {
  const records = (only ? [only] : [...pluginRecords.values()].filter((r) => r.loaded))
    .filter((r) => !r.hooksRegistered);
  // Mark before registering: re-entry (lazy load racing full load,
  // warm-up, incremental load) must not double-register listeners.
  for (const r of records) r.hooksRegistered = true;
  for (const record of records) {
    const plugin = record.plugin;
    const messageHandler = plugin.listenMessageHandler;
    if (messageHandler) {
      trackClientEventHandler<NewMessageEvent>(
        runtime,
        async (event) => {
          try {
            await messageHandler(event.message);
          } catch (error) {
            console.error(`[LISTENER] ${plugin.name || "unknown"} NewMessage 处理失败:`, error);
          }
        },
        new NewMessage(),
        `listener:${plugin.name || "unknown"}:new-message`,
        record.context
      );
      if (
        !plugin.listenMessageHandlerIgnoreEdited ||
        (plugin.name && listenerHandleEdited.includes(plugin.name))
      ) {
        trackClientEventHandler<EditedMessageEvent>(
          runtime,
          async (event) => {
            try {
              await messageHandler(event.message, { isEdited: true });
            } catch (error) {
              console.error(`[LISTENER] ${plugin.name || "unknown"} EditedMessage 处理失败:`, error);
            }
          },
          new EditedMessage({}),
          `listener:${plugin.name || "unknown"}:edited-message`,
          record.context
        );
      }
    }
    const eventHandlers = plugin.eventHandlers;
    if (Array.isArray(eventHandlers) && eventHandlers.length > 0) {
      for (const { event, handler } of eventHandlers) {
        trackClientEventHandler(
          runtime,
          async (ev: unknown) => {
            try {
              await handler(ev);
            } catch (error) {
              console.error(`[LISTENER] ${plugin.name || "unknown"} eventHandler 处理失败:`, error);
            }
          },
          event || new NewMessage(),
          `event:${plugin.name || "unknown"}`,
          record.context
        );
      }
    }
  }
}

function dealCronPlugin(runtime: MusegramRuntime, only?: PluginRecord): void {
  const records = (only ? [only] : [...pluginRecords.values()].filter((r) => r.loaded))
    .filter((r) => !r.cronRegistered);
  for (const r of records) r.cronRegistered = true;
  for (const record of records) {
    const cronTasks = record.plugin.cronTasks;
    if (!cronTasks) continue;
    for (const key of Object.keys(cronTasks)) {
      const cronTask = cronTasks[key];
      try {
        cronManager.set(key, cronTask.cron, async () => {
          if (record.context.signal.aborted || runtime.generation !== getCurrentGeneration()) return;
          const client = await getGlobalClient();
          await cronTask.handler(client as never);
        }, record.context);
      } catch (error) {
        console.error(`[RELOAD] Cron register failed: ${key} (${record.plugin.name || "unknown"})`, error);
      }
    }
  }
}

async function runPluginCleanup(plugin: Plugin, runtime: MusegramRuntime): Promise<void> {
  const cleanup = typeof plugin.cleanup === "function"
    ? plugin.cleanup.bind(plugin)
    : async () => {};
  // Do NOT wrap cleanup in runTask — by the time cleanup runs, the runtime
  // context has already been aborted, so runTask would reject immediately
  // with "Unload generation N" / "Runtime reload", preventing all plugin
  // cleanup from executing and crashing the reload flow.
  try {
    await cleanup();
  } catch (error) {
    console.error(`[RELOAD] Plugin cleanup failed: ${plugin.name || "unknown"}`, error);
  }
}

async function unloadPluginsForRuntime(runtime: MusegramRuntime) {
  const oldRecords = [...pluginRecords.values()];
  const oldPluginFiles = [...loadedPluginFiles];

  if (!runtime.signal.aborted) {
    runtime.context.abort(`Unload generation ${runtime.generation}`);
  }

  await runWithConcurrency(oldRecords.filter((r) => r.loaded), 12, (record) =>
    runPluginCleanup(record.plugin, runtime),
  );
  // Dispose per-plugin scopes in parallel: removes listeners/cron/timers.
  await Promise.all(
    oldRecords.map((r) => r.context.dispose(5_000).catch(() => undefined))
  );

  console.log(`[RELOAD] Gen${runtime.generation} unloading plugins`);

  validPlugins.length = 0;
  plugins.clear();
  pluginRecords.clear();
  loadedPluginFiles.clear();
  purgeModuleCache(oldPluginFiles);
}


/**
 * 常用懒插件空闲预热：启动后逐个加载（默认 aban/ids/openlist，
 * MUSEGRAM_WARM_PLUGINS 逗号分隔覆盖，空串关闭），首次指令零等待。
 * 内存守卫：heap 超过上限 50% 就停，不为速度挤爆 512MB 机器。
 */
function scheduleWarmPlugins(): void {
  const raw = process.env.MUSEGRAM_WARM_PLUGINS;
  const names = (raw === undefined ? "aban,ids,openlist" : raw)
    .split(",").map((x) => x.trim()).filter(Boolean);
  if (!names.length) return;
  const timer = setTimeout(async () => {
    for (const name of names) {
      const record = [...pluginRecords.values()].find(
        (r) => r.lazy && !r.loaded && r.plugin.name === name
      );
      if (!record) continue;
      try {
        const v8 = require("v8") as typeof import("v8");
        const limit = v8.getHeapStatistics().heap_size_limit;
        if (process.memoryUsage().heapUsed > limit * 0.5) {
          console.log(`[WARM] heap 已超上限 50%，跳过预热 ${name}`);
          break;
        }
        const t0 = Date.now();
        await ensurePluginLoaded(record);
        console.log(`[WARM] ${name} 预热完成 (${Date.now() - t0}ms)`);
      } catch (e) {
        console.error(`[WARM] ${name} 预热失败:`, e);
      }
    }
  }, 5000);
  timer.unref();
}

async function loadPluginsForRuntime(runtime: MusegramRuntime) {
  pluginLoadDepth++;
  try {
    migrateOfficialBuiltinBackToStore();
    await setPlugins(USER_PLUGIN_PATH, runtime);
    saveLazyIndex();
    await setPlugins(DEFAUTL_PLUGIN_PATH, runtime);
  } finally {
    pluginLoadDepth--;
  }

  // Isolate setup failures: a single plugin setup() throwing must NOT prevent
  // subsequent plugins from being initialized.
  const setupStart = Date.now();
  await runWithConcurrency([...pluginRecords.values()].filter((r) => r.loaded), 12, async (record) => {
    try {
      await runPluginSetup(record, runtime);
    } catch (error) {
      console.error(
        `[RELOAD] Plugin setup failed: ${record.plugin.name || "unknown"} (continuing with remaining plugins)`,
        error
      );
    }
  });
  console.log(
    `[RELOAD] Plugin setup done: ${pluginRecords.size} plugins in ${Date.now() - setupStart}ms`
  );

  trackClientEventHandler<NewMessageEvent>(
    runtime,
    dealNewMsgEvent,
    new NewMessage(),
    "root:new-message"
  );
  trackClientEventHandler<EditedMessageEvent>(
    runtime,
    dealEditedMsgEvent,
    new EditedMessage({}),
    "root:edited-message"
  );
  dealListenMessagePlugin(runtime);
  dealCronPlugin(runtime);
  pluginsReadyResolve?.();
  console.log(`[RELOAD] Event handlers registered after reload`);
  scheduleWarmPlugins();
}

// ── Incremental single-plugin load/unload (panel install/uninstall) ──
// Avoids reloadRuntime(): no client reconnect, no panel HTTP/tunnel/bot
// restart, other plugins untouched. Only the target plugin scope is
// disposed / created.

function currentRuntimeOrThrow(): MusegramRuntime {
  const runtime = tryGetCurrentRuntime() as MusegramRuntime | null;
  if (!runtime || runtime.state !== "running") {
    throw new Error("runtime not running");
  }
  return runtime;
}

async function unloadPluginRecord(record: PluginRecord, runtime: MusegramRuntime): Promise<void> {
  for (const [cmd, entry] of [...plugins.entries()]) {
    if (entry.plugin === record.plugin) plugins.delete(cmd);
  }
  const idx = validPlugins.indexOf(record.plugin);
  if (idx >= 0) validPlugins.splice(idx, 1);
  pluginRecords.delete(record.file);
  loadedPluginFiles.delete(record.file);
  record.context.abort(`Plugin unloaded: ${record.plugin.name || record.file}`);
  if (record.loaded) await runPluginCleanup(record.plugin, runtime);
  await record.context.dispose(5_000).catch(() => undefined);
  try {
    delete require.cache[require.resolve(record.file)];
  } catch { /* file may already be deleted */ }
}

export async function unloadUserPlugin(name: string): Promise<boolean> {
  const runtime = currentRuntimeOrThrow();
  const file = normalizePath(path.join(USER_PLUGIN_PATH, `${name}.ts`));
  const record = pluginRecords.get(file);
  if (!record) return false;
  const t0 = Date.now();
  await unloadPluginRecord(record, runtime);
  console.log(`[RELOAD] Incremental unload ${name} in ${Date.now() - t0}ms`);
  return true;
}

export async function loadUserPlugin(name: string): Promise<void> {
  const runtime = currentRuntimeOrThrow();
  const file = normalizePath(path.join(USER_PLUGIN_PATH, `${name}.ts`));
  const t0 = Date.now();
  const existing = pluginRecords.get(file);
  if (existing) await unloadPluginRecord(existing, runtime);
  if (tryRegisterLazy(file, name, runtime, readAliasList())) {
    console.log(`[LAZY] Incremental register ${name} (stub) in ${Date.now() - t0}ms`);
    return;
  }
  const mod = dynamicRequireWithDeps(file);
  if (!mod) throw new Error(`插件加载失败: ${name}（require 报错，见日志）`);
  const plugin = mod.default;
  if (!isValidPlugin(plugin)) throw new Error(`插件不合法: ${name}`);
  if (!plugin.name) plugin.name = name;
  const record: PluginRecord = {
    plugin,
    file,
    builtin: false,
    context: runtime.context.createChild(),
    loaded: true,
    runtime,
  };
  pluginRecords.set(file, record);
  validPlugins.push(plugin);
  registerPluginCommands(record, readAliasList());
  try {
    await runPluginSetup(record, runtime);
  } catch (error) {
    console.error(`[RELOAD] Plugin setup failed: ${plugin.name || name} (continuing)`, error);
  }
  dealListenMessagePlugin(runtime, record);
  dealCronPlugin(runtime, record);
  console.log(`[RELOAD] Incremental load ${name} in ${Date.now() - t0}ms`);
}

function getPluginPanelAdapters(): PanelSettingsAdapter[] {
  const adapters: PanelSettingsAdapter[] = [];
  for (const plugin of validPlugins) {
    if (plugin.panelAdapter) {
      adapters.push(plugin.panelAdapter);
    }
  }
  return adapters;
}

async function loadPlugins(): Promise<boolean> {
  if (isPluginLoadInProgress()) {
    console.warn(
      "[RELOAD] Skip nested plugin reload while plugins are still being required. Move loadPlugins() out of module top-level initialization."
    );
    return false;
  }

  try {
    // Delegate to reloadRuntime() which handles:
    //   1. Abort the old generation context
    //   2. Unload old plugins & drain disposables
    //   3. Create a NEW generation/context/client
    //   4. Load plugins on the fresh runtime
    //
    // The old approach (unloadPluginsForRuntime + loadPluginsForRuntime on
    // the same aborted runtime) caused all runTask/trackDisposable calls in
    // the new load phase to immediately reject because the context was
    // already aborted, breaking plugin setup, event handlers, and cron tasks.
    // Access via runtimeAccess (registered by runtimeManager) — no cycle.
    await reloadRuntime();
    return true;
  } catch (error) {
    console.error("[RELOAD] loadPlugins via reloadRuntime failed:", error);
    return false;
  }
}

/**
 * Execute one command as the owner from the panel help page: send the
 * command text to Saved Messages, then run it through the same dispatch
 * path as a message the owner typed. Returns the result message text
 * after the handler finishes (handlers edit the command message).
 * Caller must enforce owner-only access.
 */
export async function executeCommandFromPanel(
  text: string,
  timeoutMs = 60000,
): Promise<{ command: string; result: string; messageId?: number }> {
  const cmd = getCommandFromMessage(text);
  if (!cmd || !getPluginEntry(cmd)) {
    throw new Error("未找到该指令");
  }
  const client: any = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未连接");
  const sent: any = await client.sendMessage("me", { message: text });
  // Handlers edit the command message into the result and usually
  // auto-delete it seconds later, so poll while running and keep the
  // latest captured text instead of reading once at the end.
  let captured = "";
  let stopped = false;
  const poll = (async () => {
    while (!stopped) {
      try {
        const msgs = await client.getMessages("me", { ids: [sent.id] });
        const t = msgs?.[0]?.message || "";
        if (t && t !== text) captured = t;
      } catch { /* message may have been auto-deleted by the handler */ }
      await new Promise((r) => setTimeout(r, 400));
    }
  })();
  let outcome: "done" | "timeout";
  try {
    outcome = await Promise.race([
      dealCommandPluginWithMessage({ cmd, msg: sent }).then(
        () => "done" as const,
      ),
      new Promise<"timeout">((resolve) =>
        setTimeout(() => resolve("timeout"), timeoutMs),
      ),
    ]);
    // Grace polls: some handlers edit/send the result just after the
    // dispatch promise resolves.
    for (let i = 0; i < 3 && !captured; i++) {
      await new Promise((r) => setTimeout(r, 400));
    }
    if (!captured) {
      // Some handlers reply with a new message instead of editing.
      try {
        const recent = await client.getMessages("me", { limit: 5 });
        const follow = (recent || [])
          .filter((m: any) => m && m.id > sent.id && m.message)
          .sort((a: any, b: any) => a.id - b.id)
          .map((m: any) => m.message);
        if (follow.length) captured = follow.join("\n\n");
      } catch { /* ignore */ }
    }
  } finally {
    stopped = true;
    void poll;
  }
  const result = captured
    ? captured
    : outcome === "timeout"
      ? "指令已发送到收藏夹执行，超时未返回结果，请到收藏夹查看"
      : "指令已执行，无输出（结果见收藏夹）";
  return { command: cmd, result, messageId: sent.id };
}

export { isBuiltinPlugin };

export {
  getPrefixes,
  setPrefixes,
  loadPlugins,
  loadPluginsForRuntime,
  unloadPluginsForRuntime,
  listCommands,
  getPluginEntry,
  listPluginEntries,
  dealCommandPluginWithMessage,
  getCommandFromMessage,
  getPluginPanelAdapters,
  getPluginLoadStates,
};
