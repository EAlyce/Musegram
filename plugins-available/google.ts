// @musegram-plugin-version: 1.0.2
/**
 * Google 搜索插件
 *
 * 命令：.google / .g
 *
 * 链路：
 *  1) 直抓 google.com/search 解析结果（机房 IP 常被 JS 挑战/验证码拦截）
 *  2) Firecrawl keyless search 回退（免 Key；查询词会发送到第三方 Firecrawl，
 *     设环境变量 GOOGLE_FIRECRAWL=off 可禁用，此时谷歌被拦就直接报错）
 *
 * 无需任何 API Key，不硬编码密钥。
 */

import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { getGlobalClient } from "@utils/runtimeManager";
import { Api } from "teleproto";
import axios from "axios";
import { htmlEscape } from "@utils/htmlEscape";
import { safeGetReplyMessage } from "@utils/safeGetMessages";
import { resolvePluginAssetFile } from "@utils/pathHelpers";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

const DEFAULT_LIMIT = 8;
const MAX_LIMIT = 15;
const FIRECRAWL_SEARCH = "https://api.firecrawl.dev/v2/search";
const UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36";

const help_text = `🔍 <b>Google 搜索</b>

<b>用法：</b>
• <code>${mainPrefix}google &lt;关键词&gt;</code>
• <code>${mainPrefix}g &lt;关键词&gt;</code>
• <code>${mainPrefix}google &lt;关键词&gt; -n 5</code> — 条数 1–${MAX_LIMIT}（默认 ${DEFAULT_LIMIT}，-n 也可写 --num）
• 回复一条消息发 <code>${mainPrefix}google</code> — 用被回复消息的文本搜索（带词则优先用带的词）

<b>链路（自动）：</b>
1. 直抓 Google 结果页（机房 IP 可能被拦截）
2. Firecrawl 免 Key 搜索回退（默认开；⚠️ 查询词会发送到第三方 Firecrawl，可在面板关闭回退或设环境变量 GOOGLE_FIRECRAWL=off 禁用，环境变量优先）`;

type SearchResult = { title: string; url: string; snippet: string };

interface GoogleConfig { firecrawl: boolean; defaultLimit: number }
let configDb: any = null;
async function getConfig(): Promise<GoogleConfig> {
  if (!configDb) {
    const file = resolvePluginAssetFile({ plugin: "google", fileName: "config.json" });
    configDb = await JSONFilePreset<GoogleConfig>(file, { firecrawl: true, defaultLimit: DEFAULT_LIMIT });
  }
  const d = configDb.data || {};
  return {
    firecrawl: d.firecrawl !== false,
    defaultLimit: Math.min(MAX_LIMIT, Math.max(1, Number(d.defaultLimit) || DEFAULT_LIMIT)),
  };
}
async function setConfig(patch: Partial<GoogleConfig>): Promise<void> {
  await getConfig();
  Object.assign(configDb.data, patch);
  await configDb.write();
}

function hostOf(url: string): string {
  try {
    return new URL(url).hostname.replace(/^www\./, "");
  } catch {
    return "";
  }
}

function stripHtml(s: string): string {
  return s
    .replace(/<[^>]+>/g, "")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&nbsp;/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function parseLimitAndQuery(rawArgs: string[], defaultLimit = DEFAULT_LIMIT): { query: string; limit: number } {
  let limit = defaultLimit;
  const parts: string[] = [];
  for (let i = 0; i < rawArgs.length; i++) {
    const a = rawArgs[i];
    if ((a === "-n" || a === "--num") && rawArgs[i + 1]) {
      const n = parseInt(rawArgs[i + 1], 10);
      if (Number.isFinite(n)) limit = Math.min(MAX_LIMIT, Math.max(1, n));
      i++;
      continue;
    }
    parts.push(a);
  }
  return { query: parts.join(" ").trim(), limit };
}

async function fetchGoogleDirect(
  query: string,
  limit: number,
): Promise<{ results: SearchResult[]; note?: string }> {
  try {
    const { data, status } = await axios.get("https://www.google.com/search", {
      params: { q: query, num: limit, hl: "zh-CN" },
      timeout: 20_000,
      maxContentLength: 4 * 1024 * 1024,
      headers: { "User-Agent": UA, "Accept-Language": "zh-CN,zh;q=0.9" },
      validateStatus: (s: number) => s >= 200 && s < 500,
    });
    const html = String(data || "");
    if (status !== 200 || /enablejs|captcha|unusual traffic/i.test(html)) {
      return { results: [], note: "Google 直抓被拦截（JS 挑战/验证码）" };
    }
    const results: SearchResult[] = [];
    const re = /<a href="\/url\?q=([^"&]+)[^"]*"[^>]*>.*?<h3[^>]*>(.*?)<\/h3>/gis;
    let m: RegExpExecArray | null;
    while ((m = re.exec(html)) && results.length < limit) {
      const url = decodeURIComponent(m[1]);
      const title = stripHtml(m[2]);
      if (title && /^https?:\/\//.test(url)) {
        results.push({ title, url, snippet: "" });
      }
    }
    if (!results.length) return { results: [], note: "Google 页面无可解析结果" };
    return { results };
  } catch (e: unknown) {
    return {
      results: [],
      note: `Google 直抓失败: ${e instanceof Error ? e.message.slice(0, 100) : String(e)}`,
    };
  }
}

async function fetchFirecrawl(query: string, limit: number): Promise<SearchResult[]> {
  try {
    const { data, status } = await axios.post(
      FIRECRAWL_SEARCH,
      { query, limit },
      {
        timeout: 30_000,
        maxContentLength: 2 * 1024 * 1024,
        headers: { "Content-Type": "application/json" },
        validateStatus: (s: number) => s >= 200 && s < 500,
      },
    );
    if (status >= 400 || !data) return [];
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const items: any[] = Array.isArray(data?.data?.web) ? data.data.web : [];
    return items
      .filter((it) => it?.url && it?.title)
      .slice(0, limit)
      .map((it) => ({
        title: String(it.title),
        url: String(it.url),
        snippet: stripHtml(String(it.description || "")).slice(0, 280),
      }));
  } catch {
    return [];
  }
}

async function getRepliedText(msg: Api.Message): Promise<string | null> {
  if (!msg.replyTo?.replyToMsgId && !(msg as any).replyToMsgId) return null;
  try {
    const replied = await safeGetReplyMessage(msg);
    return String(replied?.text ?? replied?.message ?? "").trim();
  } catch { return ""; }
}

async function handleSearch(msg: Api.Message): Promise<void> {
  const client = await getGlobalClient();
  if (!client) {
    await msg.edit({ text: "❌ 客户端未初始化", parseMode: "html" });
    return;
  }
  const parts = String(msg.text ?? "").trim().split(/\s+/).filter(Boolean);
  const rawArgs = parts.slice(1);
  const sub = (rawArgs[0] || "").toLowerCase();
  if (sub === "help" || sub === "h") {
    await msg.edit({ text: help_text, parseMode: "html" });
    return;
  }
  const cfg = await getConfig();
  let { query, limit } = parseLimitAndQuery(rawArgs, cfg.defaultLimit);
  if (!query) {
    const replied = await getRepliedText(msg);
    if (replied === null) {
      await msg.edit({ text: help_text, parseMode: "html" });
      return;
    }
    if (!replied) {
      await msg.edit({ text: "❌ 被回复的消息没有文本，无法搜索", parseMode: "html" });
      return;
    }
    query = replied.replace(/\s+/g, " ").slice(0, 200);
  }
  if (query.length > 200) {
    await msg.edit({ text: "❌ 关键词过长（最多 200 字符）", parseMode: "html" });
    return;
  }

  await msg.edit({
    text: `⏳ 正在搜索 <code>${htmlEscape(query)}</code>…`,
    parseMode: "html",
  });
  const started = Date.now();
  const notes: string[] = [];
  let source = "Google";
  let results: SearchResult[] = [];

  const direct = await fetchGoogleDirect(query, limit);
  if (direct.results.length) {
    results = direct.results;
  } else {
    if (direct.note) notes.push(direct.note);
    if (process.env.GOOGLE_FIRECRAWL !== "off" && cfg.firecrawl) {
      results = await fetchFirecrawl(query, limit);
      if (results.length) {
        source = "Firecrawl 回退";
        notes.push("⚠️ 查询词已发送到第三方 Firecrawl（面板可关闭回退，GOOGLE_FIRECRAWL=off 亦可禁用）");
      }
    }
  }

  const elapsed = Date.now() - started;
  const footer = `🌐 <a href="https://www.google.com/search?q=${encodeURIComponent(query)}">在 Google 打开</a>`;
  if (!results.length) {
    await msg.edit({
      text:
        `🔍 <b>Google</b> · <code>${htmlEscape(query)}</code>\n⏱ ${elapsed}ms · 0 条\n\n⚠️ 没有找到结果。` +
        (notes.length
          ? `\n<blockquote expandable>${htmlEscape(notes.join("\n"))}</blockquote>`
          : "") +
        `\n\n${footer}`,
      parseMode: "html",
      linkPreview: false,
    });
    return;
  }

  const blocks = results.map((r, i) => {
    const title = r.title.length > 120 ? `${r.title.slice(0, 120)}…` : r.title;
    const body = [`🔗 ${htmlEscape(r.url)}`];
    if (hostOf(r.url)) body.push(`🏷 ${htmlEscape(hostOf(r.url))}`);
    if (r.snippet) body.push("", htmlEscape(r.snippet));
    return `<b>${i + 1}.</b> <a href="${htmlEscape(r.url)}">${htmlEscape(title)}</a>\n<blockquote expandable>${body.join("\n")}</blockquote>`;
  });
  const header = `🔍 <b>Google</b> · <code>${htmlEscape(query)}</code>\n⏱ ${elapsed}ms · ${results.length} 条 · ${source}\n\n`;
  const tail = (notes.length
    ? `\n<blockquote expandable>ℹ️ ${htmlEscape(notes.join("；"))}</blockquote>` : "") + `\n\n${footer}`;
  // 按条目拼装控制总长，不硬切 HTML；放不下的条目整条省略并注明
  let text = header;
  let shown = 0;
  for (const block of blocks) {
    const sep = shown ? "\n" : "";
    if ((text + sep + block + tail).length > 4000) break;
    text += sep + block;
    shown++;
  }
  if (shown < blocks.length) text += `\n…另有 ${blocks.length - shown} 条因长度省略`;
  text += tail;
  await msg.edit({ text, parseMode: "html", linkPreview: false });
}

class GooglePlugin extends Plugin {
  name = "google";
  description = `Google 搜索（直抓 + Firecrawl 回退）\n\n${help_text}`;

  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    google: async (msg) => handleSearch(msg),
    g: async (msg) => handleSearch(msg),
  };

  panelAdapter: PanelSettingsAdapter = {
    id: "google",
    title: "google 搜索",
    description: "Google 搜索配置。Firecrawl 回退默认开，查询词会发送到第三方 Firecrawl；环境变量 GOOGLE_FIRECRAWL=off 优先于面板开关。",
    category: "插件配置",
    icon: "🔍",
    getSchema: (): PanelSettingField[] => [
      { key: "firecrawl", label: "Firecrawl 回退", type: "boolean", default: true,
        description: "直抓被拦时回退第三方 Firecrawl（查询词会发送给它）；关闭后被拦只报错" },
      { key: "defaultLimit", label: "默认条数", type: "select",
        options: [3, 5, 8, 10, 15].map((n) => ({ value: String(n), label: `${n} 条` })),
        description: "命令带 -n 时以命令为准" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      const cfg = await getConfig();
      return { firecrawl: cfg.firecrawl, defaultLimit: String(cfg.defaultLimit) };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      const out: Partial<GoogleConfig> = {};
      if (typeof patch.firecrawl === "boolean") out.firecrawl = patch.firecrawl;
      const n = Number(patch.defaultLimit);
      if (Number.isFinite(n) && n >= 1) out.defaultLimit = Math.min(MAX_LIMIT, Math.floor(n));
      if (Object.keys(out).length) await setConfig(out);
    },
  };
}

export default new GooglePlugin();
