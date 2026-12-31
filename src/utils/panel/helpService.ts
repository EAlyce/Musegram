/**
 * Musegram Panel — help / plugin inventory service.
 */

import fs from "fs";
import path from "path";
import {
  getPluginEntry,
  listCommands,
  getPrefixes,
  executeCommandFromPanel,
} from "@utils/pluginManager";
import { AliasDB } from "@utils/aliasDB";
import { readDisplayVersion } from "@utils/musegramInfoHelper";
import { getPanelSettingsProvider } from "./settingsRegistry";
import type { HelpCommandInfo, LoadedPluginInfo } from "./types";
import { builtinPluginInfo, isBuiltinPlugin } from "@utils/builtinPlugins";

const SYSTEM_PLUGIN_DIR = path.join(process.cwd(), "src", "plugin");

/** Alias keys hidden from listings (still dispatchable); main name only. */
function visibleKeys(plugin: { cmdHandlers?: Record<string, unknown>; hiddenCommands?: string[] }): string[] {
  const hidden = new Set(plugin.hiddenCommands || []);
  return Object.keys(plugin.cmdHandlers || {}).filter((k) => !hidden.has(k));
}
const USER_PLUGIN_DIR = path.join(process.cwd(), "plugins");

function listSystemPluginNames(): Set<string> {
  try {
    return new Set(
      fs
        .readdirSync(SYSTEM_PLUGIN_DIR)
        .filter((f) => f.endsWith(".ts") && !f.includes(".deployed"))
        .map((f) => f.replace(/\.ts$/, "")),
    );
  } catch {
    return new Set();
  }
}

function stripHtml(input: string): string {
  return input
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/?(?:b|i|u|code|pre|a|blockquote)[^>]*>/gi, "")
    .replace(/<([^>]{1,30})>/g, "$1")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&")
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .trim();
}

async function resolveDescription(plugin: {
  description?: unknown;
  name?: string;
}): Promise<string> {
  const d = plugin.description;
  if (!d) return "暂无描述";
  if (typeof d === "string") return stripHtml(d.replace(/\\n/g, "\n"));
  if (typeof d === "function") {
    try {
      const out = await d();
      return typeof out === "string" ? stripHtml(out) : "暂无描述";
    } catch {
      return "描述生成失败";
    }
  }
  return "暂无描述";
}

export async function helpOverview(): Promise<{
  version: string;
  prefixes: string[];
  commandCount: number;
  pluginCount: number;
  systemPluginCount: number;
  userPluginCount: number;
  basicCommands: string[];
  modules: Array<{ name: string; commands: string[] }>;
}> {
  const commands = listCommands();
  const systemNames = listSystemPluginNames();
  const aliasDB = new AliasDB();
  try {
    const seenPlugins = new Map<string, Set<string>>();
    const singles: string[] = [];
    const modules: Array<{ name: string; commands: string[] }> = [];

    for (const cmd of commands) {
      const entry = getPluginEntry(cmd);
      if (!entry?.plugin?.cmdHandlers) continue;
      if ((entry as { original?: string }).original) continue;
      if (cmd.includes(" ")) continue;
      const keys = visibleKeys(entry.plugin).sort();
      const pname = entry.plugin.name || keys[0] || cmd;
      if (!seenPlugins.has(pname)) {
        seenPlugins.set(pname, new Set(keys));
      } else {
        for (const k of keys) seenPlugins.get(pname)!.add(k);
      }
      if (keys.length === 1 && keys[0] === cmd) singles.push(cmd);
    }

    for (const [name, cmds] of seenPlugins) {
      const list = Array.from(cmds).sort();
      if (list.length > 1) modules.push({ name, commands: list });
    }
    modules.sort((a, b) => a.name.localeCompare(b.name));

    let userPluginCount = 0;
    try {
      userPluginCount = fs
        .readdirSync(USER_PLUGIN_DIR)
        .filter((f) => f.endsWith(".ts") && !f.includes("backup")).length;
    } catch {
      userPluginCount = 0;
    }

    return {
      version: readDisplayVersion(),
      prefixes: getPrefixes(),
      commandCount: commands.filter((c) => {
        const e = getPluginEntry(c);
        return !e?.plugin?.hiddenCommands?.includes(c);
      }).length,
      pluginCount: seenPlugins.size,
      systemPluginCount: systemNames.size,
      userPluginCount,
      basicCommands: singles.sort(),
      modules,
    };
  } finally {
    aliasDB.close();
  }
}

export async function helpCommandDetail(
  command: string,
): Promise<HelpCommandInfo | null> {
  const cmd = command.trim().toLowerCase();
  if (!cmd) return null;
  const entry = getPluginEntry(cmd);
  if (!entry?.plugin) return null;

  const aliasDB = new AliasDB();
  try {
    const handlers = visibleKeys(entry.plugin).sort();
    const aliases = aliasDB.getOriginal(cmd) || [];
    const description = await resolveDescription(entry.plugin);
    const systemNames = listSystemPluginNames();
    const pluginName = entry.plugin.name || handlers[0] || cmd;
    return {
      command: cmd,
      aliases,
      description,
      handlers,
      hasCron: !!(
        entry.plugin.cronTasks && Object.keys(entry.plugin.cronTasks).length
      ),
      pluginName,
      isSystem: isBuiltinPlugin(pluginName) || systemNames.has(pluginName),
    };
  } finally {
    aliasDB.close();
  }
}

export async function listLoadedPlugins(): Promise<LoadedPluginInfo[]> {
  const commands = listCommands();
  const systemNames = listSystemPluginNames();
  const byPlugin = new Map<
    string,
    {
      plugin: {
        name?: string;
        description?: unknown;
        cmdHandlers: Record<string, unknown>;
        hiddenCommands?: string[];
        cronTasks?: Record<string, unknown>;
      };
      commands: Set<string>;
    }
  >();

  for (const cmd of commands) {
    const entry = getPluginEntry(cmd);
    if (!entry?.plugin) continue;
    if ((entry as { original?: string }).original) continue;
    const pname =
      entry.plugin.name ||
      Object.keys(entry.plugin.cmdHandlers || {})[0] ||
      cmd;
    let bucket = byPlugin.get(pname);
    if (!bucket) {
      bucket = { plugin: entry.plugin, commands: new Set() };
      byPlugin.set(pname, bucket);
    }
    for (const h of visibleKeys(entry.plugin)) {
      bucket.commands.add(h);
    }
  }

  const out: LoadedPluginInfo[] = [];
  for (const [name, bucket] of byPlugin) {
    const description = await resolveDescription(bucket.plugin);
    out.push({
      name,
      commands: Array.from(bucket.commands).sort(),
      description,
      isSystem: isBuiltinPlugin(name) || systemNames.has(name),
      hasSettings: !!getPanelSettingsProvider(name),
      hasCron: !!(
        bucket.plugin.cronTasks && Object.keys(bucket.plugin.cronTasks).length
      ),
    });
  }
  return out.sort((a, b) => {
    if (a.isSystem !== b.isSystem) return a.isSystem ? -1 : 1;
    return a.name.localeCompare(b.name);
  });
}

/** Commands that mutate state or are hard to undo: confirm before running. */
const DANGEROUS_COMMANDS = new Set([
  "exec", "restart", "update", "switch", "tpm", "ban", "sb", "kick", "mute",
  "clean", "clean_member", "sunremove", "autodel",
  "sudo", "sure", "panel", "prefix", "alias",
  "sendlog", "bf", "debug", "loglevel", "watchdog",
]);
const DANGEROUS_WORDS =
  /(删除|卸载|封禁|踢出|禁言|清空|清除|重置|重启|重载|更新|覆盖|执行|shell|rm\b|del\b|delete|remove|ban|kick|mute|clean|purge)/i;

export interface HelpRunnableCommand {
  /** Handler name without prefix, e.g. "watchdog". */
  name: string;
  /** Full usage line from the plugin description, e.g. ".watchdog on". */
  usage: string;
  /** Argument hint after the command name, empty when none. */
  argsHint: string;
  /** Command + args only, e.g. ".mute [time]". */
  display: string;
  /** Explanation text after the command/args, may be empty. */
  help: string;
  needsArgs: boolean;
  dangerous: boolean;
}

export interface HelpPluginGroup {
  name: string;
  isBuiltin: boolean;
  label?: string;
  description: string;
  /** Description lines that are not per-command usage (intro/notes). */
  notes: string;
  commands: HelpRunnableCommand[];
  hasCron: boolean;
  hasSettings: boolean;
  /** Settings provider id when this plugin is configurable in 设置. */
  settingsId?: string;
}

export function parseRunnableCommands(
  handlers: string[],
  description: string,
  prefix: string,
): HelpRunnableCommand[] {
  const lines = description.split("\n").map((x) => x.trim()).filter(Boolean);
  return handlers.map((name) => {
    // Find the first usage line mentioning this command.
    const usageLine = lines.find((line) => {
      const m = line.match(new RegExp(`^[^\\w]*\\${prefix}${name}(\\s|$)`, "i"));
      return !!m || line.toLowerCase().includes(`${prefix}${name} `) ||
        line.toLowerCase().endsWith(`${prefix}${name}`);
    });
    let usage = `${prefix}${name}`;
    let argsHint = "";
    let help = "";
    if (usageLine) {
      const idx = usageLine.toLowerCase().indexOf(`${prefix}${name}`);
      const tail = usageLine.slice(idx).trim();
      usage = tail;
      // Split ".mute [time] 禁言…" into display (command + arg tokens)
      // and help (explanation). Arg tokens are bracketed or non-CJK
      // tokens (on/off, <id>, key=value…); explanation starts at the
      // first CJK token or a dash/colon separator.
      const rest = tail.slice(prefix.length + name.length).trim();
      const tokens = rest.split(/\s+/).filter(Boolean);
      const argTokens: string[] = [];
      for (const tok of tokens) {
        if (/^[-—–:：]$/.test(tok)) break;
        if (/[\u4e00-\u9fff]/.test(tok) && !/^[\[<{(]/.test(tok)) break;
        argTokens.push(tok.replace(/[,，]$/, ""));
        if (argTokens.length >= 4) break;
      }
      argsHint = argTokens.join(" ");
      help = rest.slice(argsHint.length).replace(/^[\s\-—–:：、，,]+/, "").trim();
      if (!help && argTokens.length && /[\u4e00-\u9fff]/.test(rest)) {
        // Explanation was glued into arg tokens; keep it simple.
        help = "";
      }
    }
    const display = `${prefix}${name}${argsHint ? " " + argsHint : ""}`;
    const needsArgs = argsHint.length > 0;
    return {
      name,
      usage,
      argsHint,
      display,
      help,
      needsArgs,
      dangerous:
        DANGEROUS_COMMANDS.has(name) ||
        DANGEROUS_WORDS.test(usageLine || ""),
    };
  });
}

/**
 * Full help inventory for the panel help page: every loaded plugin
 * (built-in first, then user plugins) with its complete description
 * text and runnable command list.
 */
export async function helpAll(): Promise<{
  version: string;
  prefix: string;
  groups: HelpPluginGroup[];
}> {
  const prefix = getPrefixes()[0] || ".";
  const loaded = await listLoadedPlugins();
  const groups: HelpPluginGroup[] = loaded.map((p) => ({
    name: p.name,
    isBuiltin: p.isSystem,
    label: builtinPluginInfo(p.name)?.label,
    description: p.description,
    notes: p.description
      .split("\n")
      .map((x) => x.trim())
      .filter(Boolean)
      .filter(
        (line) =>
          !p.commands.some((name) =>
            new RegExp(`^[^\\w]*\\${prefix}${name}(\\s|$)`).test(line),
          ),
      )
      .join("\n"),
    commands: parseRunnableCommands(p.commands, p.description, prefix),
    hasCron: p.hasCron,
    hasSettings: p.hasSettings,
    settingsId: p.hasSettings ? p.name : undefined,
  }));
  return { version: readDisplayVersion(), prefix, groups };
}

/**
 * Run one command from the panel help page. Owner-only is enforced by
 * the HTTP layer; here we validate the command exists, cap argument
 * length, and require explicit confirmation for dangerous commands.
 */
export async function runHelpCommand(input: {
  command: string;
  args?: string;
  confirm?: boolean;
  timeoutMs?: number;
}): Promise<{ command: string; text: string; result: string; messageId?: number }> {
  const prefix = getPrefixes()[0] || ".";
  const name = String(input.command || "").trim().toLowerCase();
  if (!/^[a-z0-9_]+$/i.test(name) || !getPluginEntry(name)) {
    throw new Error("未找到该指令");
  }
  const args = String(input.args || "").trim();
  if (args.length > 500) throw new Error("参数过长");
  if (/[\r\n]/.test(args)) throw new Error("参数不能包含换行");
  const entry = getPluginEntry(name)!;
  const description = await resolveDescription(entry.plugin);
  const [parsed] = parseRunnableCommands([name], description, prefix);
  if (parsed?.dangerous && !input.confirm) {
    throw new Error("危险指令需要二次确认");
  }
  const text = `${prefix}${name}${args ? " " + args : ""}`;
  // NOTE: must stay a static import. A dynamic import() here goes through
  // the ESM loader and returns a second CJS instance of pluginManager
  // whose named exports are not detected (executeCommandFromPanel was
  // undefined -> "is not a function", 2026-12-21) and whose plugin
  // registry is empty. pluginManager is excluded from reload cache
  // purge, so the static binding is the single live instance.
  const out = await executeCommandFromPanel(text, input.timeoutMs);
  return { command: name, text, result: out.result, messageId: out.messageId };
}
