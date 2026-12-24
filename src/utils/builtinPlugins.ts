/**
 * Built-in (system) plugins: shipped in src/plugin/, never listed in
 * the plugin store. Classification standard: a plugin is built-in only
 * when it depends on framework-internal state, restores/protects the
 * framework itself, or is system-level infrastructure (help, panel,
 * tpm, alias, prefix, backup/restore bf, watchdog, exec, ...). Core
 * plugins cannot be disabled; the rest toggle in panel Settings ->
 * 内置插件. Independent feature plugins that can be uninstalled
 * without affecting the framework (music_bot, kkp, ...) are
 * NOT built-in: they ship in plugins-available/ and are installed /
 * uninstalled from the official remote source in the store.
 *
 * Auto side-effect built-ins (message listeners / cron / timers /
 * setup-time automation, e.g. watchdog) and owner self-use plugins
 * default OFF for fresh installs and must be switched on explicitly
 * (panel Settings -> 内置插件 or `.tpm enable <name>`); a disabled
 * built-in is never loaded, so its listeners cannot fire. Existing
 * installs keep their current effective state via migration seeding.
 * Pure command system plugins keep historical default-on behaviour.
 */
import fs from "fs";
import path from "path";
import { createDirectoryInAssets } from "@utils/pathHelpers";

export interface BuiltinPluginInfo {
  name: string;
  label: string;
  /** Core plugins are always on and cannot be toggled. */
  core: boolean;
  /**
   * Owner self-use plugins moved out of the store: still shipped as
   * built-in, but default OFF for other installs (opt in via panel
   * Settings -> 内置插件). Never listed in the store catalog.
   */
  selfUse?: boolean;
  /**
   * Auto side-effect plugin: registers a message listener, cron/timer
   * task or setup-time automation that acts without a user command.
   * Such plugins must never be enabled by default or by installing;
   * the user enables them explicitly.
   */
  auto?: boolean;
}

/** Built-ins that default OFF (opt-in via Settings). */
function defaultsOff(x: BuiltinPluginInfo): boolean {
  return !!x.selfUse || !!x.auto;
}

export const BUILTIN_PLUGINS: BuiltinPluginInfo[] = [
  // Core: framework infrastructure, always enabled.
  { name: "help", label: "帮助", core: true },
  { name: "panel", label: "Bot 面板", core: true },
  { name: "tpm", label: "插件管理器", core: true },
  { name: "prefix", label: "命令前缀", core: true },
  { name: "alias", label: "命令别名", core: true },
  { name: "reload", label: "重载", core: true },
  { name: "update", label: "框架更新", core: true },
  // Toggleable system plugins.
  { name: "bf", label: "备份恢复", core: false },
  { name: "debug", label: "调试", core: false },
  { name: "exec", label: "执行系统命令", core: false },
  { name: "kitt", label: "K.I.T.T 触发器", core: false, auto: true },
  { name: "leech", label: "Leech 下载", core: false },
  { name: "loglevel", label: "日志级别", core: false },
  { name: "memory", label: "内存监控", core: false, auto: true },
  { name: "ping", label: "Ping", core: false },
  { name: "re", label: "复读", core: false },
  { name: "sendLog", label: "发送日志", core: false },
  { name: "sudo", label: "Sudo 权限", core: false, auto: true },
  { name: "sure", label: "Sure 代发权限", core: false, auto: true },
  { name: "switch", label: "版本切换", core: false },
  { name: "theme", label: "主题转换", core: false, auto: true },
  { name: "watchdog", label: "掉线看门狗", core: false, auto: true },
  // Self-use: owner plugins, built-in but default off, not in store.
  { name: "collectbot", label: "收藏接管", core: false, selfUse: true, auto: true },
  { name: "dig", label: "DNS 查询", core: false, selfUse: true },
  { name: "keep_online", label: "保活心跳", core: false, selfUse: true, auto: true }
];

const BUILTIN_NAMES = new Set(BUILTIN_PLUGINS.map((x) => x.name));

export function isBuiltinPlugin(name: string): boolean {
  return BUILTIN_NAMES.has(name);
}

export function builtinPluginInfo(
  name: string,
): BuiltinPluginInfo | undefined {
  return BUILTIN_PLUGINS.find((x) => x.name === name);
}

function configPath(): string {
  return path.join(createDirectoryInAssets("builtin"), "config.json");
}

interface BuiltinConfig {
  disabled: string[];
  /** Self-use built-ins explicitly switched on (they default off). */
  enabled: string[];
  /** Auto side-effect default-off migration already applied. */
  autoDefaultsMigrated?: boolean;
}

function readConfigRaw(cfg: any): BuiltinConfig {
  const pick = (v: unknown): string[] =>
    Array.isArray(v)
      ? v.filter(
          (n: unknown): n is string =>
            typeof n === "string" &&
            BUILTIN_PLUGINS.some((x) => x.name === n && !x.core),
        )
      : [];
  return {
    disabled: pick(cfg?.disabled),
    enabled: pick(cfg?.enabled),
    autoDefaultsMigrated: !!cfg?.autoDefaultsMigrated,
  };
}

/**
 * One-time migration for the auto-plugin default-off rule: installs that
 * already existed when system auto plugins (sudo/sure/kitt/memory/
 * watchdog) still defaulted ON keep their current effective state
 * (seeded into `enabled`, unless explicitly disabled); fresh installs
 * get the new default OFF. Runs once, guarded by the marker flag.
 */
let autoMigrationChecked = false;
function ensureAutoDefaultsMigration(): void {
  if (autoMigrationChecked) return;
  autoMigrationChecked = true;
  try {
    const file = configPath();
    const exists = fs.existsSync(file);
    const raw = exists ? JSON.parse(fs.readFileSync(file, "utf8")) : null;
    if (raw?.autoDefaultsMigrated) return;
    const assetsDir = path.join(process.cwd(), "assets");
    const existingInstall =
      exists ||
      fs.existsSync(path.join(process.cwd(), "config.json")) ||
      (fs.existsSync(assetsDir) &&
        fs.readdirSync(assetsDir).some((x) => x !== "builtin")) ||
      (() => {
        try {
          return fs
            .readdirSync(path.join(process.cwd(), "plugins"))
            .some((x) => x.endsWith(".ts"));
        } catch {
          return false;
        }
      })();
    const cfg = readConfigRaw(raw);
    if (existingInstall) {
      for (const x of BUILTIN_PLUGINS) {
        if (
          x.auto &&
          !x.core &&
          !x.selfUse &&
          !cfg.disabled.includes(x.name) &&
          !cfg.enabled.includes(x.name)
        ) {
          cfg.enabled.push(x.name);
        }
      }
    }
    cfg.autoDefaultsMigrated = true;
    writeConfig(cfg);
  } catch {
    /* migration is best-effort; defaults still apply */
  }
}

function readConfig(): BuiltinConfig {
  ensureAutoDefaultsMigration();
  try {
    return readConfigRaw(JSON.parse(fs.readFileSync(configPath(), "utf8")));
  } catch {
    return { disabled: [], enabled: [] };
  }
}

function writeConfig(cfg: BuiltinConfig): void {
  fs.writeFileSync(
    configPath(),
    JSON.stringify(
      {
        disabled: [...new Set(cfg.disabled)].sort(),
        enabled: [...new Set(cfg.enabled)].sort(),
        ...(cfg.autoDefaultsMigrated ? { autoDefaultsMigrated: true } : {}),
      },
      null,
      2,
    ) + "\n",
    "utf8",
  );
}

/** Names of toggleable built-in plugins currently switched off. */
export function getDisabledBuiltins(): Set<string> {
  const cfg = readConfig();
  const disabled = new Set(cfg.disabled);
  for (const x of BUILTIN_PLUGINS) {
    if (defaultsOff(x) && !cfg.enabled.includes(x.name)) disabled.add(x.name);
  }
  return disabled;
}

export function isBuiltinEnabled(name: string): boolean {
  const info = builtinPluginInfo(name);
  if (!info) return false;
  if (info.core) return true;
  return !getDisabledBuiltins().has(name);
}

/** Toggle one built-in plugin. Core plugins always stay enabled. */
export function setBuiltinEnabled(name: string, enabled: boolean): void {
  const info = builtinPluginInfo(name);
  if (!info || info.core) return;
  const cfg = readConfig();
  cfg.disabled = cfg.disabled.filter((n) => n !== name);
  cfg.enabled = cfg.enabled.filter((n) => n !== name);
  if (enabled) {
    if (defaultsOff(info)) cfg.enabled.push(name);
  } else if (!defaultsOff(info)) {
    cfg.disabled.push(name);
  }
  writeConfig(cfg);
}

export function listBuiltinPlugins(): Array<
  BuiltinPluginInfo & { enabled: boolean }
> {
  const disabled = getDisabledBuiltins();
  return BUILTIN_PLUGINS.map((x) => ({
    ...x,
    enabled: x.core || !disabled.has(x.name),
  }));
}
