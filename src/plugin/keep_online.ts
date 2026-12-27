import { getPrefixes } from "@utils/pluginManager";
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { getGlobalClient } from "@utils/runtimeManager";
import { Api } from "teleproto";
import { createDirectoryInTemp } from "@utils/pathHelpers";
import fs from "fs";
import path from "path";

import { safeGetMe } from "@utils/authGuards";
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

const pluginName = "keep_online";

const commandName = `${mainPrefix}${pluginName}`;

const file = path.join(createDirectoryInTemp("keep_online"), "keep_online.txt");
const help_text = `保活心跳：每分钟第 55 秒调用一次 getMe，并把时间戳原子写入 <code>temp/keep_online/keep_online.txt</code>。
外部看门狗（如宿主机 crontab）定时读该文件时间戳，判断离线是否超过阈值（如两分钟）并决定是否重启服务；路径与文件名是外部脚本契约，不要改名。
<code>${commandName}</code> - 查看最近一次心跳时间（只读，不改变 cron 节奏）。cron 随插件启用默认运行，属其本职。`;

function lastHeartbeat(): string {
  try {
    const ts = Number(fs.readFileSync(file, "utf-8").trim());
    if (!Number.isFinite(ts) || ts <= 0) return "无记录";
    return `${new Date(ts * 1000).toLocaleString("zh-CN", { hour12: false })}（${Math.max(0, Math.round(Date.now() / 1000 - ts))} 秒前）`;
  } catch {
    return "无记录（下一分钟自动生成）";
  }
}

class KeepOnlinePlugin extends Plugin {
  cmdHandlers: Record<
    string,
    (msg: Api.Message, trigger?: Api.Message) => Promise<void>
  > = {
    keep_online: async (msg: Api.Message, trigger?: Api.Message) => {
      await msg.edit({
        text: `💓 <b>保活心跳</b>\n最近心跳：${lastHeartbeat()}\n文件：<code>temp/keep_online/keep_online.txt</code>`,
        parseMode: "html",
      });
    },
  };
  description: string = `${help_text}`;
  panelAdapter: PanelSettingsAdapter = {
    id: "keep_online",
    title: "keep_online 保活心跳",
    description: "保活心跳状态（只读）。每分钟写时间戳到 temp/keep_online/keep_online.txt，供外部看门狗判活。",
    category: "插件配置",
    icon: "💓",
    getSchema: (): PanelSettingField[] => [
      { key: "heartbeat", label: "最近心跳", type: "status" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => ({ heartbeat: lastHeartbeat() }),
    setValues: async (): Promise<void> => {},
  };
  cronTasks = {
    keep_online: {
      cron: "55 * * * * *",
      description: `${help_text}`,
      handler: async (client: Api.Client) => {
        try {
          await safeGetMe(client);
          const timestamp = Date.now() / 1000;
          await fs.promises.writeFile(file + ".tmp", `${timestamp.toFixed(0)}`, "utf-8");
          await fs.promises.rename(file + ".tmp", file);
        } catch (e) {
          console.error("[keep_online] 心跳失败:", e instanceof Error ? e.message : e);
        }
      },
    },
  };
}

export default new KeepOnlinePlugin();
