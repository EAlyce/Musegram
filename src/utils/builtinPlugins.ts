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

/** Names of toggleable built-in plugins the user switched off. */
export function getDisabledBuiltins(): Set<string> {
  try {
    const cfg = JSON.parse(fs.readFileSync(configPath(), "utf8"));
    const list = Array.isArray(cfg?.disabled) ? cfg.disabled : [];
    return new Set(
      list.filter(
        (n: unknown) =>
          typeof n === "string" &&
          BUILTIN_PLUGINS.some((x) => x.name === n && !x.core),
      ),
    );
  } catch {
    return new Set();
  }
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
  const disabled = getDisabledBuiltins();
  if (enabled) disabled.delete(name);
  else disabled.add(name);
  fs.writeFileSync(
    configPath(),
    JSON.stringify({ disabled: [...disabled].sort() }, null, 2) + "\n",
    "utf8",
  );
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
