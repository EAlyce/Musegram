/**
 * Built-in (system) plugins: shipped in src/plugin/, enabled by default,
 * never listed in the plugin store. Core plugins cannot be disabled;
 * the rest can be toggled in panel Settings -> 内置插件.
 *
 * Classification: framework infrastructure, account/permission safety,
 * runtime protection, or version-coupled basics. Ordinary feature
 * plugins stay in the store (plugins-available/).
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
  { name: "agent", label: "Agent 智能体", core: false },
  { name: "bf", label: "备份恢复", core: false },
  { name: "debug", label: "调试", core: false },
  { name: "exec", label: "执行系统命令", core: false },
  { name: "kitt", label: "K.I.T.T 触发器", core: false },
  { name: "leech", label: "Leech 下载", core: false },
  { name: "loglevel", label: "日志级别", core: false },
  { name: "memory", label: "内存监控", core: false },
  { name: "ping", label: "Ping", core: false },
  { name: "re", label: "复读", core: false },
  { name: "sendLog", label: "发送日志", core: false },
  { name: "sudo", label: "Sudo 权限", core: false },
  { name: "sure", label: "Sure 代发权限", core: false },
  { name: "switch", label: "版本切换", core: false },
  { name: "watchdog", label: "掉线看门狗", core: false },
  // Self-use: owner plugins, built-in but default off, not in store.
  { name: "collectbot", label: "收藏接管", core: false, selfUse: true },
  { name: "dig", label: "DNS 查询", core: false, selfUse: true },
  { name: "keep_online", label: "保活心跳", core: false, selfUse: true },
  { name: "music_hub", label: "音乐搜索", core: false, selfUse: true },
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
}

function readConfig(): BuiltinConfig {
  try {
    const cfg = JSON.parse(fs.readFileSync(configPath(), "utf8"));
    const pick = (v: unknown): string[] =>
      Array.isArray(v)
        ? v.filter(
            (n: unknown): n is string =>
              typeof n === "string" &&
              BUILTIN_PLUGINS.some((x) => x.name === n && !x.core),
          )
        : [];
    return { disabled: pick(cfg?.disabled), enabled: pick(cfg?.enabled) };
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
    if (x.selfUse && !cfg.enabled.includes(x.name)) disabled.add(x.name);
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
    if (info.selfUse) cfg.enabled.push(name);
  } else if (!info.selfUse) {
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
