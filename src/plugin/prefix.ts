import { Plugin } from "@utils/pluginBase";
import { Api } from "teleproto";
import { getPrefixes, loadPlugins } from "@utils/pluginManager";
import fs from "fs";
import path from "path";
import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const help_text = `🛠 <b>前缀管理</b>

• <code>${htmlEscape(mainPrefix)}prefix</code> - 查看当前前缀
• <code>${htmlEscape(mainPrefix)}prefix set &lt;前缀...&gt;</code> - 整体替换为所给前缀并持久化到 .env（空格分隔可多个，第一个为主前缀）
• <code>${htmlEscape(mainPrefix)}prefix add &lt;前缀...&gt;</code> - 追加前缀
• <code>${htmlEscape(mainPrefix)}prefix del &lt;前缀...&gt;</code> - 删除前缀（至少保留一个）`;

class PrefixPlugin extends Plugin {

  description: string = help_text;
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    prefix: async (msg) => {
      const lines = msg.text?.trim()?.split(/\r?\n/g) || [];
      const parts = lines?.[0]?.split(/\s+/) || [];
      const [, ...args] = parts;
      const sub = (args[0] || "").toLowerCase();
      if (!sub) {
        const ps = getPrefixes();
        await msg.edit({
          text: `🔧 当前前缀: ${ps
            .map((p) => `<code>${htmlEscape(p)}</code>`)
            .join(" • ")}\n用法: <code>${htmlEscape(ps[0])}prefix set . ！</code>`,
          parseMode: "html",
        });
        return;
      }
      if (sub === "help" || sub === "h") {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }
      let base: string[] | undefined;
      if (sub === "add") {
        const adds = args.slice(1).filter(Boolean);
        if (adds.length === 0) {
          await msg.edit({ text: `❌ 参数不足\n\n${help_text}`, parseMode: "html" });
          return;
        }
        base = Array.from(new Set([...getPrefixes(), ...adds]));
      }
      if (sub === "del") {
        const dels = new Set(args.slice(1).filter(Boolean));
        if (dels.size === 0) {
          await msg.edit({ text: `❌ 参数不足\n\n${help_text}`, parseMode: "html" });
          return;
        }
        base = getPrefixes().filter((p) => !dels.has(p));
        if (base.length === 0) {
          await msg.edit({ text: "❌ 至少保留一个前缀", parseMode: "html" });
          return;
        }
      }
      if (sub !== "set" && !base) {
        await msg.edit({
          text: `❌ 未知子命令 <code>${htmlEscape(sub)}</code>\n\n${help_text}`,
          parseMode: "html",
        });
        return;
      }
      const list = (base ?? args.slice(1)).filter(Boolean);
      if (list.length === 0) {
        await msg.edit({ text: `❌ 参数不足\n\n${help_text}`, parseMode: "html" });
        return;
      }
      const uniq = Array.from(new Set(list));
      const bad = uniq.find((x) => /["'\s]/.test(x) || x.includes("="));
      if (bad) {
        await msg.edit({
          text: `❌ 前缀 <code>${htmlEscape(bad)}</code> 含引号/空白/等号，无法安全写入 .env，未做任何修改`,
          parseMode: "html",
        });
        return;
      }
      const pluginManager = require("@utils/pluginManager");
      if (typeof pluginManager.setPrefixes !== "function") {
        await msg.edit({
          text: "❌ setPrefixes 不可用，前缀未生效，未写入 .env",
          parseMode: "html",
        });
        return;
      }
      pluginManager.setPrefixes(uniq);
      const value = uniq.join(" ");
      (process.env as any).MUSEGRAM_PREFIX = value;
      let persisted = true;
      try {
        const envPath = path.join(process.cwd(), ".env");
        let content = fs.existsSync(envPath) ? fs.readFileSync(envPath, "utf-8") : "";
        const line = `MUSEGRAM_PREFIX="${value}"`;
        if (/^[ \t]*MUSEGRAM_PREFIX\s*=.*$/m.test(content)) {
          content = content.replace(/^[ \t]*MUSEGRAM_PREFIX\s*=.*$/m, line);
        } else {
          if (content && !content.endsWith("\n")) content += "\n";
          content += line + "\n";
        }
        fs.writeFileSync(envPath, content, "utf-8");
      } catch (e) {
        persisted = false;
      }
      await msg.edit({
        text: `✅ 已设置前缀: ${uniq
          .map((p) => `<code>${htmlEscape(p)}</code>`)
          .join(" • ")} ${persisted ? "(已写入 .env)" : "(.env 写入失败, 仅本次生效)"}\n新主前缀用法: <code>${htmlEscape(uniq[0])}prefix</code>`,
        parseMode: "html",
      });
      await loadPlugins();
    },
  };
}

export default new PrefixPlugin();
