// @musegram-plugin-version: 1.1.1
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { Api } from "teleproto";
import { getPrefixes } from "@utils/pluginManager";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";
import * as path from "path";
import { resolvePluginAssetFile } from "@utils/pathHelpers";
import axios from "axios";
import * as fs from "fs";
import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const P = prefixes[0];

const help_text = `⚙️ <b>Git 插件（GitHub API）</b>

<code>${P}git</code> - 帮助与登录状态
<code>${P}gitlogin &lt;邮箱&gt; &lt;用户名&gt; &lt;Token&gt;</code> - 保存登录信息
<code>${P}gitrepos [用户名]</code> - 仓库列表（默认自己有编辑权限的）
<code>${P}gitrepo &lt;owner/repo&gt;</code> - 仓库详情
<code>${P}gitprs &lt;owner/repo&gt; [open|closed|all]</code> - PR 列表
<code>${P}gitpr &lt;owner/repo&gt; &lt;编号&gt;</code> - PR 详情
<code>${P}gitmerge &lt;owner/repo&gt; &lt;编号&gt;</code> - 合并 PR
<code>${P}gitmergeall &lt;owner/repo&gt; confirm</code> - 批量合并可合并 PR
<code>${P}gitissues &lt;owner/repo&gt; [open|closed|all]</code> - Issue 列表
<code>${P}gitissue &lt;owner/repo&gt; &lt;编号&gt;</code> - Issue 详情
<code>${P}gitreleases &lt;owner/repo&gt;</code> - Release 列表
<code>${P}gitcommits &lt;owner/repo&gt; [分支]</code> - 最近提交
<code>${P}gitbranches &lt;owner/repo&gt;</code> - 分支列表
<code>${P}gittags &lt;owner/repo&gt;</code> - Tag 列表
<code>${P}gitactions &lt;owner/repo&gt;</code> - Actions 运行状态
<code>${P}gitstar &lt;owner/repo&gt;</code> - Star 仓库
<code>${P}gitunstar &lt;owner/repo&gt;</code> - 取消 Star
<code>${P}gitfork &lt;owner/repo&gt;</code> - Fork 仓库`;

const CONFIG_KEYS = { EMAIL: "git_email", USERNAME: "git_username", TOKEN: "git_token", API_BASE_URL: "git_api_base_url" };
const DEFAULT_CONFIG: Record<string, string> = {
  [CONFIG_KEYS.EMAIL]: "", [CONFIG_KEYS.USERNAME]: "", [CONFIG_KEYS.TOKEN]: "",
  [CONFIG_KEYS.API_BASE_URL]: "https://api.github.com",
};

function chmod600(file: string) {
  try { fs.chmodSync(path.dirname(file), 0o700); } catch {}
  try { fs.chmodSync(file, 0o600); } catch {}
}
function validBaseUrl(u: string): boolean {
  try { const x = new URL(u); return x.protocol === "https:" && !x.username && !x.password && !x.search; } catch { return false; }
}

class ConfigManager {
  private static db: any = null;
  private static initialized = false;
  private static configPath = "";
  private static initPromise: Promise<void> | null = null;
  private static async init(): Promise<void> {
    if (this.initialized) return;
    if (this.initPromise) return this.initPromise;
    this.initPromise = this.doInit().finally(() => { this.initPromise = null; });
    return this.initPromise;
  }
  private static async doInit(): Promise<void> {
    try {
      const configPath = resolvePluginAssetFile({
        plugin: "git", fileName: "config.json",
        legacyDirs: ["git_PR", "git_manager"],
        legacyFiles: [
          { dir: "git_PR", fileName: "config.json" },
          { dir: "git_manager", fileName: "config.json" },
        ],
      });
      this.configPath = configPath;
      this.db = await JSONFilePreset<Record<string, any>>(configPath, { ...DEFAULT_CONFIG });
      chmod600(configPath);
      this.initialized = true;
    } catch (error) { console.error("[git] 初始化配置失败:", error); }
  }
  static async get(key: string): Promise<string> {
    await this.init();
    return this.db?.data[key] ?? DEFAULT_CONFIG[key] ?? "";
  }
  static async setMany(patch: Record<string, string>): Promise<boolean> {
    await this.init();
    if (!this.db) return false;
    Object.assign(this.db.data, patch);
    await this.db.write();
    chmod600(this.configPath);
    return true;
  }
  static async all(): Promise<Record<string, any>> { await this.init(); return this.db?.data || {}; }
}

async function getApi() {
  const baseURL = await ConfigManager.get(CONFIG_KEYS.API_BASE_URL);
  if (!validBaseUrl(baseURL)) throw new Error("API 地址无效（须为 https 且无凭据/查询串），已拒绝发送 Token");
  const token = await ConfigManager.get(CONFIG_KEYS.TOKEN);
  if (!token) throw new Error(`请先使用 ${P}gitlogin 登录，或在面板插件配置里填 Token`);
  return axios.create({
    timeout: 30000, baseURL,
    headers: {
      Authorization: `Bearer ${token}`,
      Accept: "application/vnd.github+json",
      "User-Agent": "musegram-git-plugin",
      "X-GitHub-Api-Version": "2022-11-28",
    },
  });
}

function parseRepo(s: string): [string, string] {
  const parts = (s || "").split("/");
  if (parts.length !== 2 || !/^[A-Za-z0-9_.-]+$/.test(parts[0]) || !/^[A-Za-z0-9_.-]+$/.test(parts[1]))
    throw new Error("仓库名格式应为 owner/repo，例如 octocat/Hello-World");
  return [parts[0], parts[1]];
}
const enc = encodeURIComponent;
function repoPath(s: string): string { const [o, r] = parseRepo(s); return `/repos/${enc(o)}/${enc(r)}`; }
function argsOf(msg: Api.Message): string[] {
  const parts = (msg.text || "").trim().split(/\s+/g);
  return parts.slice(1);
}
async function reply(msg: Api.Message, text: string) {
  const MAX = 4096;
  if (text.length <= MAX) { await msg.edit({ text, parseMode: "html" }); return; }
  const lines = text.split("\n"); const chunks: string[] = []; let cur = "";
  for (const line of lines) {
    if ((cur + (cur ? "\n" : "") + line).length > MAX) { chunks.push(cur); cur = line; }
    else cur += (cur ? "\n" : "") + line;
  }
  if (cur) chunks.push(cur);
  await msg.edit({ text: chunks[0] + `\n\n📄 (1/${chunks.length})`, parseMode: "html" });
  for (let i = 1; i < chunks.length; i++)
    await msg.reply({ message: chunks[i] + `\n\n📄 (${i + 1}/${chunks.length})`, parseMode: "html" });
}
function wrap(fn: (msg: Api.Message, args: string[]) => Promise<void>, ownerOnly = false) {
  return async (msg: Api.Message, trigger?: Api.Message) => {
    try {
      if (ownerOnly && trigger) {
        await msg.edit({ text: "⛔ 该命令仅主人本人可直接使用，sudo/代触发已拒绝。", parseMode: "html" });
        return;
      }
      await fn(msg, argsOf(msg));
    } catch (error: any) {
      const m = error?.response?.data?.message || error?.message || String(error);
      await msg.edit({ text: `❌ <b>操作失败:</b> ${htmlEscape(m)}`, parseMode: "html" }).catch(() => {});
    }
  };
}
const stateArg = (s?: string) => (["open", "closed", "all"].includes((s || "").toLowerCase()) ? s!.toLowerCase() : "open");

class GitPlugin extends Plugin {
  description: string = `GitHub API 管理：仓库/PR/Issue/Release/Commit/分支/Actions\n\n${help_text}`;

  cmdHandlers = {
    git: wrap(async (msg) => {
      const user = await ConfigManager.get(CONFIG_KEYS.USERNAME);
      const hasToken = !!(await ConfigManager.get(CONFIG_KEYS.TOKEN));
      await reply(msg, help_text + `\n\n登录状态：${hasToken ? `✅ 已保存 Token${user ? `（${htmlEscape(user)}）` : ""}` : "❌ 未登录"}`);
    }),
    gitlogin: wrap(async (msg, args) => {
      if (args.length < 3) { await reply(msg, `❌ <b>参数不足</b>\n\n<b>格式:</b> <code>${P}gitlogin &lt;邮箱&gt; &lt;用户名&gt; &lt;Token&gt;</code>`); return; }
      const [email, username, token] = args;
      if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email) || !/^[A-Za-z0-9-]{1,39}$/.test(username) || token.length < 10 || token.length > 512) {
        await reply(msg, "❌ 邮箱/用户名/Token 格式无效"); return;
      }
      await ConfigManager.setMany({ [CONFIG_KEYS.EMAIL]: email, [CONFIG_KEYS.USERNAME]: username, [CONFIG_KEYS.TOKEN]: token });
      await reply(msg, "✅ <b>登录信息已保存</b>（配置文件已设 600；Token 曾出现在聊天中，建议用细粒度、最小权限 Token）");
    }, true),
    gitrepos: wrap(async (msg, args) => {
      const api = await getApi();
      let repos: any[];
      if (args[0]) {
        if (!/^[A-Za-z0-9-]{1,39}$/.test(args[0])) throw new Error("用户名格式无效");
        repos = (await api.get(`/users/${enc(args[0])}/repos`, { params: { per_page: 100, sort: "updated" } })).data || [];
      } else {
        repos = ((await api.get(`/user/repos`, { params: { per_page: 100, sort: "updated" } })).data || [])
          .filter((r: any) => r?.permissions?.push || r?.permissions?.admin || r?.permissions?.maintain);
      }
      if (!repos.length) { await reply(msg, "ℹ️ 未找到仓库。"); return; }
      await reply(msg, `🗂️ <b>仓库（${repos.length}）:</b>\n\n` + repos.map((r: any) =>
        `• <code>${htmlEscape(r.full_name)}</code>${r.private ? " 🔒" : ""} ⭐${r.stargazers_count ?? 0}`).join("\n"));
    }),
    gitrepo: wrap(async (msg, args) => {
      const api = await getApi();
      const r = (await api.get(repoPath(args[0]))).data;
      await reply(msg, `🗂️ <b>${htmlEscape(r.full_name)}</b>${r.private ? " 🔒" : ""}\n${htmlEscape(r.description || "")}\n\n⭐ ${r.stargazers_count} · 🍴 ${r.forks_count} · 👀 ${r.watchers_count} · Issue ${r.open_issues_count}\n默认分支 <code>${htmlEscape(r.default_branch || "")}</code> · 语言 ${htmlEscape(r.language || "-")} · 大小 ${Math.round((r.size || 0) / 1024)}MB\n更新 ${htmlEscape(r.updated_at || "")}\n${htmlEscape(r.html_url || "")}`);
    }),
    gitprs: wrap(async (msg, args) => {
      const api = await getApi();
      const list: any[] = (await api.get(`${repoPath(args[0])}/pulls`, { params: { state: stateArg(args[1]), per_page: 30 } })).data || [];
      if (!list.length) { await reply(msg, `ℹ️ <code>${htmlEscape(args[0])}</code> 没有 ${stateArg(args[1])} PR。`); return; }
      const lines: string[] = [];
      for (const item of list) {
        let flag = "";
        if (item.state === "open") {
          try {
            const pr = (await api.get(`${repoPath(args[0])}/pulls/${item.number}`)).data;
            flag = pr.mergeable === true ? " ✅ 可合并" : pr.mergeable === false ? ` ⛔ 不可合并(${pr.mergeable_state || "unknown"})` : " ❓ 未知";
          } catch {}
        }
        lines.push(`• <b>#${item.number}</b> ${htmlEscape(item.title)}\n  ${htmlEscape(item.user?.login || "")} · ${item.state}${item.draft ? " · draft" : ""}${flag}`);
      }
      await reply(msg, `📬 <b>${htmlEscape(args[0])} PR:</b>\n\n` + lines.join("\n\n"));
    }),
    gitpr: wrap(async (msg, args) => {
      const n = Number(args[1]);
      if (!Number.isSafeInteger(n) || n <= 0) throw new Error("PR 编号必须是数字");
      const api = await getApi();
      const pr = (await api.get(`${repoPath(args[0])}/pulls/${n}`)).data;
      await reply(msg, `📬 <b>#${pr.number} ${htmlEscape(pr.title)}</b>\n${htmlEscape(pr.user?.login || "")} · ${pr.state}${pr.merged ? " · 已合并" : ""}${pr.draft ? " · draft" : ""}\n<code>${htmlEscape(pr.head?.label || "")}</code> → <code>${htmlEscape(pr.base?.label || "")}</code>\n+${pr.additions ?? 0} -${pr.deletions ?? 0} · ${pr.changed_files ?? 0} 文件 · 评论 ${pr.comments ?? 0}\n可合并：${pr.mergeable === true ? "✅" : pr.mergeable === false ? "⛔ " + htmlEscape(pr.mergeable_state || "") : "❓"}\n${htmlEscape(pr.html_url || "")}`);
    }),
    gitmerge: wrap(async (msg, args) => {
      const n = Number(args[1]);
      if (!Number.isSafeInteger(n) || n <= 0) throw new Error("PR 编号必须是数字");
      const api = await getApi();
      await api.put(`${repoPath(args[0])}/pulls/${n}/merge`);
      await reply(msg, `✅ 成功合并 PR #${n}`);
    }, true),
    gitmergeall: wrap(async (msg, args) => {
      if (args[1] !== "confirm") { await reply(msg, `⚠️ 批量合并不可撤销。确认请发送 <code>${P}gitmergeall ${htmlEscape(args[0] || "")} confirm</code>`); return; }
      const api = await getApi();
      const base = repoPath(args[0]);
      const list: any[] = (await api.get(`${base}/pulls`, { params: { state: "open", per_page: 50 } })).data || [];
      const mergeable: any[] = [];
      for (const item of list) {
        try { const pr = (await api.get(`${base}/pulls/${item.number}`)).data; if (pr.mergeable) mergeable.push(item); } catch {}
      }
      if (!mergeable.length) { await reply(msg, "ℹ️ 没有可自动合并的 PR。"); return; }
      mergeable.sort((a, b) => a.number - b.number);
      let report = `🔀 <b>批量合并 ${htmlEscape(args[0])}:</b>\n\n`; let ok = 0, fail = 0;
      for (const pr of mergeable) {
        try { await api.put(`${base}/pulls/${pr.number}/merge`); report += `✅ #${pr.number} ${htmlEscape(pr.title)}\n`; ok++; }
        catch (e: any) { report += `❌ #${pr.number} ${htmlEscape(e?.response?.data?.message || e.message)}\n`; fail++; }
        await reply(msg, report + `\n🔄 ${ok + fail}/${mergeable.length}...`);
      }
      await reply(msg, report + `\n🎉 完成：${ok} 成功，${fail} 失败。`);
    }, true),
    gitissues: wrap(async (msg, args) => {
      const api = await getApi();
      const list: any[] = ((await api.get(`${repoPath(args[0])}/issues`, { params: { state: stateArg(args[1]), per_page: 30 } })).data || [])
        .filter((x: any) => !x.pull_request);
      if (!list.length) { await reply(msg, `ℹ️ <code>${htmlEscape(args[0])}</code> 没有 ${stateArg(args[1])} Issue。`); return; }
      await reply(msg, `🐛 <b>${htmlEscape(args[0])} Issue:</b>\n\n` + list.map((x: any) =>
        `• <b>#${x.number}</b> ${htmlEscape(x.title)}\n  ${htmlEscape(x.user?.login || "")} · ${x.state} · 💬${x.comments ?? 0}`).join("\n\n"));
    }),
    gitissue: wrap(async (msg, args) => {
      const n = Number(args[1]);
      if (!Number.isSafeInteger(n) || n <= 0) throw new Error("Issue 编号必须是数字");
      const api = await getApi();
      const x = (await api.get(`${repoPath(args[0])}/issues/${n}`)).data;
      await reply(msg, `🐛 <b>#${x.number} ${htmlEscape(x.title)}</b>\n${htmlEscape(x.user?.login || "")} · ${x.state} · 💬${x.comments ?? 0}\n${htmlEscape((x.body || "").slice(0, 1000))}\n${htmlEscape(x.html_url || "")}`);
    }),
    gitreleases: wrap(async (msg, args) => {
      const api = await getApi();
      const list: any[] = (await api.get(`${repoPath(args[0])}/releases`, { params: { per_page: 15 } })).data || [];
      if (!list.length) { await reply(msg, "ℹ️ 没有 Release。"); return; }
      await reply(msg, `🏷️ <b>${htmlEscape(args[0])} Release:</b>\n\n` + list.map((r: any) =>
        `• <b>${htmlEscape(r.tag_name)}</b> ${htmlEscape(r.name || "")}${r.prerelease ? " (pre)" : ""}${r.draft ? " (draft)" : ""}\n  ${htmlEscape(r.published_at || "")} · 附件 ${(r.assets || []).length}`).join("\n\n"));
    }),
    gitcommits: wrap(async (msg, args) => {
      const api = await getApi();
      const params: any = { per_page: 15 };
      if (args[1]) params.sha = args[1];
      const list: any[] = (await api.get(`${repoPath(args[0])}/commits`, { params })).data || [];
      if (!list.length) { await reply(msg, "ℹ️ 没有提交。"); return; }
      await reply(msg, `📝 <b>${htmlEscape(args[0])} 最近提交:</b>\n\n` + list.map((c: any) =>
        `• <code>${htmlEscape((c.sha || "").slice(0, 7))}</code> ${htmlEscape((c.commit?.message || "").split("\n")[0])}\n  ${htmlEscape(c.commit?.author?.name || "")} · ${htmlEscape(c.commit?.author?.date || "")}`).join("\n\n"));
    }),
    gitbranches: wrap(async (msg, args) => {
      const api = await getApi();
      const list: any[] = (await api.get(`${repoPath(args[0])}/branches`, { params: { per_page: 100 } })).data || [];
      await reply(msg, `🌿 <b>${htmlEscape(args[0])} 分支（${list.length}）:</b>\n\n` + list.map((b: any) =>
        `• <code>${htmlEscape(b.name)}</code>${b.protected ? " 🔒" : ""}`).join("\n"));
    }),
    gittags: wrap(async (msg, args) => {
      const api = await getApi();
      const list: any[] = (await api.get(`${repoPath(args[0])}/tags`, { params: { per_page: 50 } })).data || [];
      if (!list.length) { await reply(msg, "ℹ️ 没有 Tag。"); return; }
      await reply(msg, `🏷️ <b>${htmlEscape(args[0])} Tag（${list.length}）:</b>\n\n` + list.map((t: any) =>
        `• <code>${htmlEscape(t.name)}</code>`).join("\n"));
    }),
    gitactions: wrap(async (msg, args) => {
      const api = await getApi();
      const data = (await api.get(`${repoPath(args[0])}/actions/runs`, { params: { per_page: 15 } })).data;
      const list: any[] = data?.workflow_runs || [];
      if (!list.length) { await reply(msg, "ℹ️ 没有 Actions 运行记录。"); return; }
      const icon = (r: any) => r.status !== "completed" ? "🔄" : r.conclusion === "success" ? "✅" : r.conclusion === "failure" ? "❌" : "⚪";
      await reply(msg, `⚙️ <b>${htmlEscape(args[0])} Actions:</b>\n\n` + list.map((r: any) =>
        `${icon(r)} <b>${htmlEscape(r.name || "")}</b> #${r.run_number}\n  ${htmlEscape(r.head_branch || "")} · ${r.status}${r.conclusion ? "/" + r.conclusion : ""} · ${htmlEscape(r.created_at || "")}`).join("\n\n"));
    }),
    gitstar: wrap(async (msg, args) => {
      const api = await getApi();
      await api.put(`/user/starred${repoPath(args[0]).replace("/repos", "")}`);
      await reply(msg, `⭐ 已 Star <code>${htmlEscape(args[0])}</code>`);
    }, true),
    gitunstar: wrap(async (msg, args) => {
      const api = await getApi();
      await api.delete(`/user/starred${repoPath(args[0]).replace("/repos", "")}`);
      await reply(msg, `☆ 已取消 Star <code>${htmlEscape(args[0])}</code>`);
    }, true),
    gitfork: wrap(async (msg, args) => {
      const api = await getApi();
      const r = (await api.post(`${repoPath(args[0])}/forks`)).data;
      await reply(msg, `🍴 已 Fork 到 <code>${htmlEscape(r.full_name || "")}</code>\n${htmlEscape(r.html_url || "")}`);
    }, true),
  };

  panelAdapter: PanelSettingsAdapter = {
    id: "git",
    title: "git GitHub 管理",
    description: "GitHub API 管理配置：仓库/PR/Issue/Release/Actions",
    category: "插件配置",
    icon: "🔀",
    getSchema: (): PanelSettingField[] => [
      { key: "status", label: "配置状态", type: "status" },
      { key: "username", label: "用户名", type: "string", description: "GitHub 用户名" },
      { key: "token", label: "Access Token", type: "password", secret: true, description: "GitHub 个人访问令牌" },
      { key: "baseUrl", label: "Git API 地址", type: "string", default: "https://api.github.com", placeholder: "https://api.github.com", description: "GitHub 用 https://api.github.com" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      const d = await ConfigManager.all();
      return {
        status: d[CONFIG_KEYS.TOKEN] ? "已配置 Token" : "未配置 Token",
        username: d[CONFIG_KEYS.USERNAME] || "",
        token: d[CONFIG_KEYS.TOKEN] ? "********" : "",
        baseUrl: d[CONFIG_KEYS.API_BASE_URL] || "https://api.github.com",
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      const out: Record<string, string> = {};
      if (typeof patch.username === "string") out[CONFIG_KEYS.USERNAME] = patch.username;
      if (typeof patch.token === "string" && patch.token && !patch.token.startsWith("*")) out[CONFIG_KEYS.TOKEN] = patch.token;
      if (typeof patch.baseUrl === "string" && patch.baseUrl) {
        if (!validBaseUrl(patch.baseUrl)) throw new Error("API 地址须为 https 且无凭据/查询串");
        out[CONFIG_KEYS.API_BASE_URL] = patch.baseUrl.replace(/\/$/, "");
      }
      if (Object.keys(out).length) await ConfigManager.setMany(out);
    },
  };
}

export default new GitPlugin();
