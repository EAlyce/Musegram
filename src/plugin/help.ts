import { listCommands, getPluginEntry, getPrefixes, listPluginEntries } from "@utils/pluginManager";
import { Plugin } from "@utils/pluginBase";
import { Api } from "teleproto";
import { readDisplayVersion } from "@utils/teleboxInfoHelper";
import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const MAX_LEN = 3900;

function code(s: string) { return `<code>${htmlEscape(s)}</code>`; }
function stripPrefix(s: string) {
  for (const p of prefixes) if (s.startsWith(p)) return s.slice(p.length);
  return s.replace(/^[.。$!！]/, "");
}
async function descOf(entry: any): Promise<string> {
  const d = entry?.plugin?.description;
  if (!d) return "暂无描述信息";
  if (typeof d === "string") return d;
  try { const r = await d({ plugin: entry }); return typeof r === "string" && r ? r : "暂无描述信息"; }
  catch { return "生成描述信息出错"; }
}
function firstLine(s: string) {
  const t = s.replace(/<[^>]+>/g, "").split("\n").map(x => x.trim()).filter(Boolean)[0] || "";
  return t.length > 40 ? t.slice(0, 40) + "…" : t;
}
function chunkLines(lines: string[], budget = 3400): string[][] {
  const pages: string[][] = []; let cur: string[] = []; let len = 0;
  for (const l of lines) {
    if (len + l.length + 1 > budget && cur.length) { pages.push(cur); cur = []; len = 0; }
    cur.push(l); len += l.length + 1;
  }
  if (cur.length) pages.push(cur);
  return pages.length ? pages : [[]];
}

class HelpPlugin extends Plugin {
  description = [
    "查看帮助信息和可用命令列表",
    "",
    `${mainPrefix}help`,
    `${mainPrefix}help system`,
    `${mainPrefix}help plugins`,
    `${mainPrefix}help plugins 2`,
    `${mainPrefix}help <命令>`,
    `${mainPrefix}help search <关键词>`,
  ].join("\n");

  cmdHandlers = { help: this.handleHelp, h: this.handleHelp };

  private async handleHelp(msg: Api.Message) {
    try {
      const raw = (msg.text || "").trim();
      const args = raw.split(/\s+/).slice(1);
      const entries = listPluginEntries(); // deduped by plugin, with builtin flag
      const system = entries.filter(e => e.builtin);
      const user = entries.filter(e => !e.builtin);
      const cmdCount = listCommands().length;

      const pluginLine = (e: any) =>
        Object.keys(e.plugin.cmdHandlers).sort().map(c => code(mainPrefix + c)).join(" ");

      // .help  总览：系统命令一条一条列，插件命令折叠
      if (!args.length) {
        const sysLines = system.map(e => pluginLine(e));
        const userLines = user.map(e => pluginLine(e));
        const userPages = chunkLines(userLines);
        const head = [
          `🚀 <b>TeleBox v${htmlEscape(readDisplayVersion())}</b> | ${cmdCount} 个命令（系统 ${system.length} 个插件 / 用户 ${user.length} 个插件）`,
          "",
          `🛠 <b>系统命令</b>`,
          ...sysLines,
          "",
          `❕ <b>指令前缀：</b> ${prefixes.map(p => code(p)).join(" • ")}`,
          `💡 ${code(mainPrefix + "help <命令>")} 查看详情`,
          `💡 ${code(mainPrefix + "help search <关键词>")} 搜索命令`,
          `💡 ${code(mainPrefix + "help plugins")} 插件命令列表`,
          `🔗 <a href='https://github.com/EAlyce/telebox'>📦仓库</a> | <a href='https://github.com/EAlyce/telebox-plugins'>🔌插件</a>`,
        ].join("\n");
        await msg.edit({ text: head.slice(0, MAX_LEN), parseMode: "html", linkPreview: false });
        await msg.reply({
          message: `🔌 <b>插件命令</b>（第 1/${userPages.length} 页）\n<blockquote expandable>${userPages[0].join("\n")}</blockquote>` +
            (userPages.length > 1 ? `\n💡 ${code(mainPrefix + "help plugins 2")} 看下一页` : ""),
          parseMode: "html", linkPreview: false,
        });
        return;
      }

      const a0 = stripPrefix(args[0].toLowerCase());

      // .help system / plugins [页]
      if (a0 === "system" || a0 === "系统") {
        const lines = system.map(e => pluginLine(e));
        await msg.edit({ text: `🛠 <b>系统命令</b>\n${lines.join("\n")}\n\n💡 ${code(mainPrefix + "help <命令>")} 查看详情`, parseMode: "html", linkPreview: false });
        return;
      }
      if (a0 === "plugins" || a0 === "plugin" || a0 === "插件") {
        const pages = chunkLines(user.map(e => pluginLine(e)));
        const page = Math.min(Math.max(parseInt(args[1] || "1", 10) || 1, 1), pages.length);
        await msg.edit({
          text: `🔌 <b>插件命令</b>（第 ${page}/${pages.length} 页）\n${pages[page - 1].join("\n")}` +
            (page < pages.length ? `\n\n💡 ${code(mainPrefix + "help plugins " + (page + 1))} 看下一页` : ""),
          parseMode: "html", linkPreview: false,
        });
        return;
      }

      // .help search <关键词>，或未精确命中时自动搜索
      const doSearch = async (kw: string) => {
        const k = kw.toLowerCase();
        const hits: string[] = [];
        for (const e of entries) {
          const cmds = Object.keys(e.plugin.cmdHandlers);
          const d = await descOf(e);
          if (cmds.some(c => c.toLowerCase().includes(k)) || (e.plugin.name || "").toLowerCase().includes(k) || d.toLowerCase().includes(k)) {
            hits.push(`${pluginLine(e)} — ${htmlEscape(firstLine(d))}`);
          }
        }
        const text = hits.length
          ? `🔍 <b>搜索「${htmlEscape(kw)}」</b>（${hits.length} 个）\n${hits.slice(0, 50).join("\n")}` + (hits.length > 50 ? `\n…还有 ${hits.length - 50} 个，换个更具体的关键词` : "")
          : `❌ 没找到和「${htmlEscape(kw)}」相关的命令\n\n💡 ${code(mainPrefix + "help")} 查看全部命令`;
        await msg.edit({ text: text.slice(0, MAX_LEN), parseMode: "html", linkPreview: false });
      };
      if (a0 === "search" || a0 === "搜索") {
        const kw = args.slice(1).join(" ").trim();
        if (!kw) { await msg.edit({ text: `用法：\n${code(mainPrefix + "help search <关键词>")}`, parseMode: "html" }); return; }
        await doSearch(kw); return;
      }

      // 单个命令详情
      const entry = getPluginEntry(a0);
      if (!entry?.plugin) { await doSearch(a0); return; }
      const plugin: any = entry.plugin;
      let description = await descOf(entry);
      if (description.length > 3000) description = description.slice(0, 3000) + "\n…（描述过长，已截断）";
      let cronInfo = "";
      if (plugin.cronTasks && Object.keys(plugin.cronTasks).length) {
        cronInfo = "\n📅 <b>定时任务:</b>\n" + Object.entries(plugin.cronTasks)
          .map(([k, v]: any) => `• ${code(k)} ${htmlEscape(v.description || "")} ${code(v.cron || "")}`).join("\n") + "\n";
      }
      const cmds = Object.keys(plugin.cmdHandlers).sort().map(c => code(mainPrefix + c)).join("\n");
      await msg.edit({
        text: [
          `🔧 <b>${htmlEscape((plugin.name || a0).toUpperCase())}</b>${entry.builtin ? "（系统命令）" : ""}`,
          "", description, "",
          `🏷️ <b>命令:</b>`, cmds, cronInfo,
          `💡 ${code(mainPrefix + "help")} 查看所有命令`,
        ].join("\n").slice(0, MAX_LEN),
        parseMode: "html", linkPreview: false,
      });
    } catch (e: any) {
      console.error("Help plugin error:", e);
      await msg.edit({ text: `⚠️ 帮助生成失败：${code(String(e?.message || e).slice(0, 200))}\n稍后重试，或查看日志。`, parseMode: "html" }).catch(() => {});
    }
  }
}
export default new HelpPlugin();
