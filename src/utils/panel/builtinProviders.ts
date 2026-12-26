/**
 * Built-in Panel settings providers for core Musegram plugins.
 * These do not modify original plugins — they adapt existing files/APIs.
 */

import fs from "fs";
import path from "path";
import { openStore, type Store } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import {
  getPrefixes,
  setPrefixes,
  loadPlugins,
} from "@utils/pluginManager";
import { logger } from "@utils/logger";
import {
  registerPanelSettings,
  unregisterPanelSettings,
} from "./settingsRegistry";
import {
  readPanelConfig,
  updatePanelConfig,
  maskToken,
} from "./configStore";
import type { PanelSettingField } from "./types";
import {
  listWorkbenchTasks,
  workbenchAction,
  workbenchFloodWaitLeft,
  effectivePriority,
} from "@utils/workbench";

const BUILTIN_IDS = [
  "builtin-plugins",
  "panel",
  "prefix",
  "status",
  "alias",
  "sudo",
  "env",
  "tpm",
  "openlist",
  "workbench",
] as const;

function writeEnvKey(key: string, value: string): boolean {
  try {
    const envPath = path.join(process.cwd(), ".env");
    let content = fs.existsSync(envPath)
      ? fs.readFileSync(envPath, "utf-8")
      : "";
    const line = `${key}="${value.replace(/"/g, '\\"')}"`;
    const re = new RegExp(`^[ \\t]*${key}\\s*=.*$`, "m");
    if (re.test(content)) content = content.replace(re, line);
    else {
      if (content && !content.endsWith("\n")) content += "\n";
      content += line + "\n";
    }
    fs.writeFileSync(envPath, content, "utf-8");
    return true;
  } catch (e: unknown) {
    logger.warn(`[panel] write .env ${key} failed`, e);
    return false;
  }
}

function registerPanelSelf(): void {
  registerPanelSettings({
    id: "panel",
    title: "Panel 本体",
    description: "管理小程序开关、Bot Token、公网地址与绑定端口",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "enabled",
        label: "启用 Panel",
        type: "boolean",
        description: "关闭后 Bot 与 HTTP 服务会停止",
      },
      {
        key: "botToken",
        label: "Bot Token",
        type: "password",
        secret: true,
        description: "用于小程序的 Bot API Token",
      },
      {
        key: "publicBaseUrl",
        label: "公网 HTTPS 地址",
        type: "string",
        placeholder: "https://panel.example.com",
        description: "Telegram WebApp 必须是 HTTPS 公网 URL",
      },
      {
        key: "bindHost",
        label: "监听地址",
        type: "string",
        default: "0.0.0.0",
        pickOptions: [
          { value: "0.0.0.0", label: "0.0.0.0", sub: "所有网卡" },
          { value: "127.0.0.1", label: "127.0.0.1", sub: "仅本机" },
        ],
        pickManualLabel: "手动输入 IP…",
      },
      {
        key: "bindPort",
        label: "监听端口",
        type: "number",
        min: 1,
        max: 65535,
        default: 8787,
      },
      {
        key: "displayName",
        label: "显示名称",
        type: "string",
        default: "Musegram Panel",
      },
    ],
    getValues: async () => {
      const cfg = await readPanelConfig();
      return {
        enabled: cfg.enabled,
        botToken: cfg.botToken ? maskToken(cfg.botToken) : "",
        publicBaseUrl: cfg.publicBaseUrl,
        bindHost: cfg.bindHost,
        bindPort: cfg.bindPort,
        displayName: cfg.displayName,
      };
    },
    setValues: async (patch: Record<string, unknown>) => {
      const next: Record<string, unknown> = { ...patch };
      if (typeof next.botToken === "string" && next.botToken.includes("••••")) {
        delete next.botToken;
      }
      if (typeof next.bindPort === "string") {
        next.bindPort = Number(next.bindPort);
      }
      await updatePanelConfig(next as Parameters<typeof updatePanelConfig>[0]);
      // Hot-apply runtime via controller (dynamic import avoids cycle).
      const { applyPanelRuntimeFromConfig } = require("./controller");
      await applyPanelRuntimeFromConfig();
    },
  });
}

function registerPrefix(): void {
  registerPanelSettings({
    id: "prefix",
    title: "命令前缀",
    description: "Musegram 指令前缀（写入 .env MUSEGRAM_PREFIX）",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "prefixes",
        label: "前缀列表",
        type: "string",
        description: "多个前缀用空格分隔，例如 . ！",
        required: true,
      },
    ],
    getValues: () => ({
      prefixes: getPrefixes().join(" "),
    }),
    setValues: async (patch: Record<string, unknown>) => {
      const raw = String(patch.prefixes ?? "").trim();
      if (!raw) throw new Error("至少保留一个前缀");
      const list = Array.from(
        new Set(raw.split(/\s+/).filter(Boolean)),
      );
      if (list.length === 0) throw new Error("至少保留一个前缀");
      setPrefixes(list);
      process.env.MUSEGRAM_PREFIX = list.join(" ");
      writeEnvKey("MUSEGRAM_PREFIX", list.join(" "));
      await loadPlugins();
    },
  });
}

function registerStatus(): void {
  registerPanelSettings({
    id: "status",
    title: "Status 模板",
    description: "系统状态消息自定义模板",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "template",
        label: "状态模板",
        type: "textarea",
        description: "支持 {cpu} {mem} {musegram} 等占位符",
      },
    ],
    getValues: async () => {
      const dbPath = path.join(
        createDirectoryInAssets("status"),
        "config.json",
      );
      if (!fs.existsSync(dbPath)) return { template: "" };
      try {
        const raw = JSON.parse(fs.readFileSync(dbPath, "utf-8")) as {
          template?: string;
        };
        return { template: raw.template || "" };
      } catch {
        return { template: "" };
      }
    },
    setValues: async (patch: Record<string, unknown>) => {
      const dbPath = path.join(
        createDirectoryInAssets("status"),
        "config.json",
      );
      const db = await openStore<{ template?: string }>(dbPath, {});
      if (typeof patch.template === "string") {
        db.data.template = patch.template;
        await db.write();
      }
    },
  });
}

function registerAlias(): void {
  registerPanelSettings({
    id: "alias",
    title: "命令别名",
    description: "管理命令别名映射",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "entries",
        label: "别名列表 (JSON)",
        type: "textarea",
        description: "格式: {\"原命令\": \"目标命令\"}...",
      },
    ],
    getValues: () => {
      try {
        const { AliasDB } = require("@utils/aliasDB") as {
          AliasDB: new () => {
            list: () => Array<{ original: string; final: string }>;
            set: (o: string, f: string) => void;
            del: (o: string) => boolean;
            close: () => void;
          };
        };
        const db = new AliasDB();
        try {
          const list = db.list();
          const entriesMap: Record<string, string> = {};
          for (const e of list) entriesMap[e.original] = e.final;
          return { entries: JSON.stringify(entriesMap, null, 2) };
        } finally {
          db.close();
        }
      } catch {
        return { entries: "{}" };
      }
    },
    setValues: async (patch: Record<string, unknown>) => {
      try {
        const { AliasDB } = require("@utils/aliasDB") as {
          AliasDB: new () => {
            list: () => Array<{ original: string; final: string }>;
            set: (o: string, f: string) => void;
            del: (o: string) => boolean;
            close: () => void;
          };
        };
        const db = new AliasDB();
        try {
          const entries = JSON.parse(String(patch.entries || "{}")) as Record<string, string>;
          // Clear and rebuild
          const current = db.list();
          current.forEach((e) => db.del(e.original));
          Object.entries(entries).forEach(([o, f]) => {
            if (typeof f === "string") db.set(o, f);
          });
        } finally {
          db.close();
        }
      } catch (e) {
        throw new Error("JSON 格式错误: " + (e as Error).message);
      }
    },
  });
}

function registerSudo(): void {
  registerPanelSettings({
    id: "sudo",
    title: "Sudo 用户",
    description: "可使用 userbot 命令的授权用户与对话白名单",
    category: "权限",
    getSchema: (): PanelSettingField[] => [
      {
        key: "users",
        label: "Sudo 用户 (JSON)",
        type: "textarea",
        description: "格式: [{ \"uid\": 123456, \"username\": \"user\" }]",
      },
      {
        key: "chats",
        label: "对话白名单 (JSON)",
        type: "textarea",
        description: "格式: [{ \"id\": -100123456, \"name\": \"群组\" }]",
      },
    ],
    getValues: () => {
      try {
        const { SudoDB } = require("@utils/sudoDB") as {
          SudoDB: new () => {
            ls: () => Array<{ uid: number; username: string }>;
            lsChats: () => Array<{ id: number; name: string }>;
            close: () => void;
          };
        };
        const db = new SudoDB();
        try {
          return {
            users: JSON.stringify(db.ls(), null, 2),
            chats: JSON.stringify(db.lsChats(), null, 2),
          };
        } finally {
          db.close();
        }
      } catch {
        return { users: "[]", chats: "[]" };
      }
    },
    setValues: async (patch: Record<string, unknown>) => {
      try {
        const { SudoDB } = require("@utils/sudoDB") as {
          SudoDB: new () => {
            ls: () => Array<{ uid: number; username: string }>;
            lsChats: () => Array<{ id: number; name: string }>;
            add: (uid: number, username: string) => void;
            del: (uid: number) => boolean;
            addChat: (id: number, name: string) => void;
            delChat: (id: number) => boolean;
            close: () => void;
          };
        };
        const db = new SudoDB();
        try {
          // Users
          const users = JSON.parse(String(patch.users || "[]")) as Array<{ uid: number; username?: string }>;
          const currentUsers = db.ls();
          currentUsers.forEach((u) => db.del(u.uid));
          users.forEach((u) => {
            if (u && typeof u.uid === "number") db.add(u.uid, u.username || "");
          });

          // Chats
          const chats = JSON.parse(String(patch.chats || "[]")) as Array<{ id: number; name?: string }>;
          const currentChats = db.lsChats();
          currentChats.forEach((c) => db.delChat(c.id));
          chats.forEach((c) => {
            if (c && typeof c.id === "number") db.addChat(c.id, c.name || "");
          });
        } finally {
          db.close();
        }
      } catch (e) {
        throw new Error("JSON 格式错误: " + (e as Error).message);
      }
    },
  });
}

function registerEnv(): void {
  registerPanelSettings({
    id: "env",
    title: "运行环境",
    description: "常用环境开关（写入 .env）",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "MUSEGRAM_CMD_IGNORE_EDITED",
        label: "忽略编辑消息命令",
        type: "boolean",
        description: "对应 MUSEGRAM_CMD_IGNORE_EDITED",
      },
      {
        key: "NODE_ENV",
        label: "NODE_ENV",
        type: "select",
        options: [
          { value: "production", label: "production" },
          { value: "development", label: "development" },
        ],
      },
    ],
    getValues: () => ({
      MUSEGRAM_CMD_IGNORE_EDITED:
        (process.env.MUSEGRAM_CMD_IGNORE_EDITED || "true").toLowerCase() !== "false",
      NODE_ENV: process.env.NODE_ENV || "production",
    }),
    setValues: async (patch: Record<string, unknown>) => {
      if (patch.MUSEGRAM_CMD_IGNORE_EDITED !== undefined) {
        const v = patch.MUSEGRAM_CMD_IGNORE_EDITED ? "true" : "false";
        process.env.MUSEGRAM_CMD_IGNORE_EDITED = v;
        writeEnvKey("MUSEGRAM_CMD_IGNORE_EDITED", v);
      }
      if (typeof patch.NODE_ENV === "string" && patch.NODE_ENV) {
        process.env.NODE_ENV = patch.NODE_ENV;
        writeEnvKey("NODE_ENV", patch.NODE_ENV);
      }
    },
  });
}

function registerTpm(): void {
  registerPanelSettings({
    id: "tpm",
    title: "TPM 插件管理",
    description: "自定义插件源、批量更新等设置",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "customSourceUrl",
        label: "添加第三方插件源 URL",
        type: "string",
        placeholder: "https://raw.githubusercontent.com/.../plugins.json",
        description: "可添加多个第三方源，商城按源标签页收纳；此处填仓库或清单 URL 后保存即添加",
      },
      {
        key: "clearCustomSource",
        label: "一键清空全部第三方源",
        type: "boolean",
        description: "开启后保存即清空全部第三方插件源，恢复仅使用官方源",
      },
    ],
    getValues: async () => {
      try {
        const { tpmGetSource } = require("./tpmService");
        const src = await tpmGetSource();
        return { customSourceUrl: src.custom || "", clearCustomSource: false };
      } catch {
        return { customSourceUrl: "", clearCustomSource: false };
      }
    },
    setValues: async (patch: Record<string, unknown>) => {
      const { tpmSetSource, tpmClearSource } = require("./tpmService");
      const url = String(patch.customSourceUrl || "").trim();
      if (patch.clearCustomSource === true) {
        await tpmClearSource();
      } else if (url) {
        await tpmSetSource(url);
      }
    },
  });
}


function registerBuiltinPlugins(): void {
  const { listBuiltinPlugins, setBuiltinEnabled } =
    require("@utils/builtinPlugins") as typeof import("@utils/builtinPlugins");
  registerPanelSettings({
    id: "builtin-plugins",
    title: "内置插件",
    description: "系统级插件随框架内置，不进商城；核心插件不可关，官方/自用/自动监听定时类插件默认关闭，必须手动开启，保存后重载生效",
    category: "系统",
    getSchema: (): PanelSettingField[] =>
      listBuiltinPlugins().map((x) => ({
        key: x.name,
        label: `${x.label} (${x.name})${x.core ? " · 核心" : x.selfUse ? " · 自用" : ""}${x.auto ? " · 自动" : ""}`,
        type: "boolean" as const,
        description: x.core ? "核心插件，始终启用" : x.auto ? "自动监听/定时类插件，默认关闭，手动开启后保存重载生效" : x.selfUse ? "自用内置插件，默认关闭，开启后保存重载生效" : "关闭后保存重载即停用",
      })),
    getValues: async () => {
      const out: Record<string, unknown> = {};
      for (const x of listBuiltinPlugins()) out[x.name] = x.enabled;
      return out;
    },
    setValues: async (patch: Record<string, unknown>) => {
      let changed = false;
      for (const x of listBuiltinPlugins()) {
        if (x.core) continue;
        const v = patch[x.name];
        if (typeof v === "boolean" && v !== x.enabled) {
          setBuiltinEnabled(x.name, v);
          changed = true;
        }
      }
      if (changed) {
        // Full reload applies enable/disable of built-in plugins.
        setTimeout(() => {
          loadPlugins().catch((e) =>
            logger.error("[panel] builtin toggle reload failed", e),
          );
        }, 600).unref?.();
      }
    },
  });
}

function registerOpenList(): void {
  const {
    openListSettingsValues,
    updateOpenListConfig,
    localOpenListStatusText,
    OPENLIST_DEFAULTS,
    OPENLIST_LIMITS,
  } = require("./openlistService") as typeof import("./openlistService");
  registerPanelSettings({
    id: "openlist",
    title: "OpenList",
    description: "OpenList 网盘配置、文件浏览预览与管理：本机装有 OpenList 时自动免登录直连；远程服务填地址后可用用户名/密码登录，或直接填 Token；密码与 Token 脱敏保存、不回显",
    category: "插件配置",
    alwaysShow: true,
    getSchema: async (): Promise<PanelSettingField[]> => [
      {
        key: "connectionMode",
        label: "连接方式",
        type: "select",
        options: [
          { value: "auto", label: "自动（本机优先）" },
          { value: "local", label: "本机直连（免登录）" },
          { value: "manual", label: "手动配置" },
        ],
        default: OPENLIST_DEFAULTS.connectionMode,
        description: await localOpenListStatusText(),
      },
      {
        key: "baseUrl",
        collapseWhen: { key: "connectionMode", equals: "local" },
        label: "OpenList 地址",
        type: "string",
        placeholder: "https://example.com:5244",
        default: OPENLIST_DEFAULTS.baseUrl,
        maxLength: OPENLIST_LIMITS.baseUrlMaxLength,
        description: "OpenList 服务地址，含端口（如有），不要带末尾斜杠",
      },
      {
        key: "username",
        collapseWhen: { key: "connectionMode", equals: "local" },
        label: "用户名",
        type: "string",
        placeholder: "admin",
        default: OPENLIST_DEFAULTS.username,
        maxLength: OPENLIST_LIMITS.usernameMaxLength,
        description: "用用户名/密码登录时填写；已填 Token 可留空",
      },
      {
        key: "password",
        collapseWhen: { key: "connectionMode", equals: "local" },
        label: "密码",
        type: "password",
        secret: true,
        default: "",
        maxLength: OPENLIST_LIMITS.secretMaxLength,
        description: "脱敏保存不回显；修改时先清空再输入新密码，清空即删除已存密码",
      },
      {
        key: "token",
        collapseWhen: { key: "connectionMode", equals: "local" },
        label: "Token",
        type: "password",
        secret: true,
        default: "",
        maxLength: OPENLIST_LIMITS.secretMaxLength,
        description: "OpenList 后台生成的 Token，填了则优先用 Token、不走密码登录；脱敏保存不回显，修改时先清空再输入，清空即删除",
      },
      {
        key: "defaultPath",
        label: "默认上传路径",
        type: "string",
        placeholder: "/",
        default: OPENLIST_DEFAULTS.defaultPath,
        maxLength: OPENLIST_LIMITS.pathMaxLength,
        description: "上传区默认打开的目录，可在上传时改选其他目录",
      },
      {
        key: "trashEnabled",
        label: "删除进回收站",
        type: "boolean",
        default: OPENLIST_DEFAULTS.trashEnabled,
        description: "开启后删除的文件先移入各挂载的 .musegram-trash 目录，可恢复；关闭后删除即彻底删除",
      },
      {
        key: "trashRetentionDays",
        label: "回收站保留天数",
        type: "number",
        min: OPENLIST_LIMITS.trashRetentionMinDays,
        max: OPENLIST_LIMITS.trashRetentionMaxDays,
        default: OPENLIST_DEFAULTS.trashRetentionDays,
        description: "回收站文件超过天数后自动彻底删除，每天检查一次",
      },
      {
        key: "timeoutSec",
        label: "请求超时（秒）",
        type: "number",
        min: OPENLIST_LIMITS.timeoutMinSec,
        max: OPENLIST_LIMITS.timeoutMaxSec,
        default: OPENLIST_DEFAULTS.timeoutSec,
        description: "登录、测试连接、列目录的超时；文件上传本体不限时",
      },
    ],
    getValues: async () => openListSettingsValues(),
    setValues: async (patch: Record<string, unknown>) => {
      await updateOpenListConfig(patch);
    },
  });
}

function registerWorkbench(): void {
  registerPanelSettings({
    id: "workbench",
    title: "工作台队列",
    description:
      "统一调度队列：交互指令道与长任务道（shift 定向备份）串行执行，Pending 按优先级+aging 排序，Waiting 按 NextRun 到点执行，连续失败 3 次熔断暂停待人工处理",
    category: "系统",
    getSchema: (): PanelSettingField[] => [
      {
        key: "workbench_overview",
        label: "队列状态（只读）",
        type: "textarea",
        maxLength: 20000,
        description: "Pending/Running/Waiting 与 NextRun；重新打开本页或点刷新更新",
      },
      {
        key: "workbench_action",
        label: "任务操作",
        type: "string",
        placeholder: "pause:任务ID / resume:任务ID / cancel:任务ID / retry:任务ID / delete:任务ID",
        description: "面板工作台页按钮自动填写；也可手动输入",
      },
    ],
    getValues: async () => {
      const tasks = await listWorkbenchTasks(100);
      const now = Date.now();
      const summarize = (t: any) => ({
        ...t,
        effectivePriority: effectivePriority(t, now),
        bucket:
          t.status === "running"
            ? "Running"
            : t.status === "queued" && t.nextRunAt && t.nextRunAt > now
              ? "Waiting"
              : t.status === "queued"
                ? "Pending"
                : t.status,
      });
      const list = tasks.map(summarize);
      const lines = list.slice(0, 50).map((t: any) =>
        `[${t.bucket}] [${t.lane}] ${t.label} 状态=${t.status} 优先级=${t.effectivePriority}` +
        `${t.nextRunAt ? ` NextRun=${new Date(t.nextRunAt).toISOString()}` : ""}` +
        `${t.needsHuman ? " 需人工处理" : ""}${t.error ? ` 错误=${t.error}` : ""} (${t.id})`
      );
      return {
        workbench_tasks: list,
        workbench_flood_wait: workbenchFloodWaitLeft(),
        workbench_overview: lines.length ? lines.join("\n") : "",
        workbench_action: "",
      };
    },
    setValues: async (patch: Record<string, unknown>) => {
      const raw = String(patch.workbench_action || "");
      const sep = raw.indexOf(":");
      if (sep > 0) {
        await workbenchAction(raw.slice(0, sep), raw.slice(sep + 1));
      }
    },
  });
}

export function registerBuiltinPanelProviders(): void {
  registerWorkbench();
  registerBuiltinPlugins();
  registerPanelSelf();
  registerPrefix();
  registerStatus();
  registerAlias();
  registerSudo();
  registerEnv();
  registerTpm();
  registerOpenList();
}

export function unregisterBuiltinPanelProviders(): void {
  for (const id of BUILTIN_IDS) unregisterPanelSettings(id);
}
