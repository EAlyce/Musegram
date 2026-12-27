// @musegram-plugin-version: 1.4.1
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
<code>${P}gitlogin &lt;邮箱&gt; &lt;用户名&gt; &lt;Token&gt;</code> - 保存登录信息（兼容入口；推荐在面板插件配置里填 Token，避免 Token 出现在聊天记录）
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
<code>${P}gitfork &lt;owner/repo&gt;</code> - Fork 仓库
<code>${P}gitcheck</code> - 检测 Token/API 可用性（账号/权限/限额/延迟）
<code>${P}gitsearch &lt;关键词&gt;</code> - 搜索仓库
<code>${P}gitnotif</code> - 未读通知
<code>${P}gitclose &lt;owner/repo&gt; &lt;编号&gt;</code> - 关闭 Issue/PR
<code>${P}gitreopen &lt;owner/repo&gt; &lt;编号&gt;</code> - 重开 Issue/PR
<code>${P}gitgists</code> - Gist 列表
<code>${P}gitgist &lt;id&gt;</code> - 查看 Gist
<code>${P}gitgistcreate &lt;public|private&gt; &lt;文件名&gt; &lt;内容&gt;</code> - 创建 Gist
<code>${P}gitgistedit &lt;id&gt; &lt;文件名&gt; &lt;内容&gt;</code> - 编辑 Gist
<code>${P}gitgistdelete &lt;id&gt; &lt;id&gt;</code> - 删除 Gist（重复 id 确认）
<code>${P}gitdeleterepo &lt;owner/repo&gt; &lt;owner/repo&gt;</code> - 彻底删除仓库（第二参数须重复完整仓库名确认，需 delete_repo 权限）`;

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
      const m = apiError(error);
      await msg.edit({ text: `❌ <b>操作失败:</b> ${htmlEscape(m)}`, parseMode: "html" }).catch(() => {});
    }
  };
}
function apiError(e: any): string {
  const st = e?.response?.status;
  const m = e?.response?.data?.message || e?.message || String(e);
  if (st === 401) return "Token 无效或已过期，请重新生成后在面板更新";
  if (st === 403 && /rate limit/i.test(m)) return "API 限额已用完，等重置后再试";
  if (st === 403) return `权限不足（403）：${m}，检查 Token 权限范围`;
  if (st === 404) return "未找到（404）：仓库/编号不存在，或 Token 无权访问私有仓库";
  if (st === 422) return `参数不被接受（422）：${m}`;
  if (e?.code === "ECONNABORTED" || /timeout/i.test(m)) return "请求超时，检查网络或 API 地址";
  if (!e?.response) return `网络错误：${m}`;
  return m;
}
interface CheckResult { ok: boolean; account: string; scopes: string; rate: string; latency: string; repos: string; repoList: string; repoOptions: Array<{ value: string; label: string; sub?: string; badge?: string }>; at: string; }
let lastCheck: CheckResult | null = null;
let lastQuickResult = "";
let lastActionResult = "";
async function checkAvailability(): Promise<CheckResult> {
  const t0 = Date.now();
  const api = await getApi();
  const me = await api.get("/user");
  const latency = `${Date.now() - t0}ms`;
  const scopes = String(me.headers?.["x-oauth-scopes"] || "").trim() || "细粒度 Token（无 scope 头）";
  let rate = "—";
  try {
    const r = (await api.get("/rate_limit")).data?.rate;
    if (r) rate = `剩余 ${r.remaining}/${r.limit}，重置 ${new Date(r.reset * 1000).toLocaleTimeString("zh-CN", { hour12: false })}`;
  } catch {}
  let repos = "—", repoList = "";
  let repoOptions: CheckResult["repoOptions"] = [];
  try {
    const list: any[] = ((await api.get("/user/repos", { params: { per_page: 100, sort: "updated" } })).data || [])
      .filter((x: any) => x?.permissions?.push || x?.permissions?.admin || x?.permissions?.maintain);
    repos = `${list.length} 个可写仓库`;
    repoList = list.slice(0, 15).map((x: any) => `${x.full_name}${x.private ? "（私有）" : ""} ⭐${x.stargazers_count ?? 0}`).join("\n");
    repoOptions = list.map((x: any) => ({ value: x.full_name, label: x.full_name,
      sub: [x.private ? "私有" : "公开", `⭐${x.stargazers_count ?? 0}`, x.description || ""].filter(Boolean).join(" · "),
      badge: x.permissions?.admin ? "管理员" : undefined }));
  } catch (e: any) { repos = `读取失败：${apiError(e)}`; }
  lastCheck = { ok: true, repoOptions, account: `${me.data.login}${me.data.name ? `（${me.data.name}）` : ""}`, scopes, rate, latency, repos, repoList, at: new Date().toLocaleTimeString("zh-CN", { hour12: false }) };
  return lastCheck;
}
async function deleteRepo(repo: string, confirm: string): Promise<string> {
  const [owner, name] = parseRepo(repo);
  const full = `${owner}/${name}`;
  if (confirm !== full) throw new Error(`确认不一致：须输入完整仓库名 ${full} 才能删除`);
  const api = await getApi();
  // Permission pre-check: classic/OAuth tokens expose scopes in the
  // x-oauth-scopes header; deleting a repo requires delete_repo.
  // Fine-grained tokens send no scope header — the DELETE result
  // itself decides, and a 403 is reported as missing permission.
  const me = await api.get("/user");
  const scopeHeader = String(me.headers?.["x-oauth-scopes"] || "").trim();
  if (scopeHeader) {
    const scopes = scopeHeader.split(",").map((s: string) => s.trim());
    if (!scopes.includes("delete_repo"))
      throw new Error("Token 缺少 delete_repo 权限，无法删除仓库。请重新生成带 delete_repo 的 Token 后在面板更新");
  }
  // Only repos the token account administers can be deleted.
  let info: any;
  try { info = (await api.get(repoPath(full))).data; }
  catch (e: any) { throw new Error(apiError(e)); }
  if (!info?.permissions?.admin)
    throw new Error(`${full} 不是当前 Token 账号的管理员仓库，无法删除`);
  try {
    await api.delete(repoPath(full));
  } catch (e: any) {
    const st = e?.response?.status;
    if (st === 403) throw new Error("删除被拒（403）：Token 缺少删除仓库权限（经典 Token 需 delete_repo，细粒度 Token 需 Administration 写权限）");
    throw new Error(apiError(e));
  }
  // Refresh the cached list so the deleted repo disappears everywhere.
  try { await checkAvailability(); } catch { lastCheck = null; }
  const d = await ConfigManager.all();
  if (d["git_default_repo"] === full) await ConfigManager.setMany({ git_default_repo: "" });
  return full;
}
interface GistOption { value: string; label: string; sub?: string; badge?: string }
let lastGistOptions: GistOption[] = [];
let gistDraft = { filename: "", description: "", content: "", public: false };
async function listGists(): Promise<any[]> {
  const api = await getApi();
  const list: any[] = (await api.get("/gists", { params: { per_page: 100 } })).data || [];
  lastGistOptions = list.map((g: any) => {
    const files = Object.keys(g.files || {});
    return { value: g.id, label: files[0] || g.id, sub: [g.public ? "公开" : "私有", g.description || "", files.length > 1 ? `${files.length} 个文件` : ""].filter(Boolean).join(" · "), badge: g.public ? "公开" : "私有" };
  });
  return list;
}
function gistSummary(g: any): string {
  const files = Object.values(g.files || {}) as any[];
  return `${g.public ? "公开" : "私有"} · ${g.description || "无描述"}\n${g.html_url || ""}\n` +
    files.map((f: any) => `— ${f.filename}（${f.size ?? 0}B）\n${(f.content || "").slice(0, 3000)}`).join("\n");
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
    gitcheck: wrap(async (msg) => {
      const c = await checkAvailability();
      await reply(msg, `✅ <b>GitHub 可用</b>\n账号：${htmlEscape(c.account)}\n权限：${htmlEscape(c.scopes)}\n限额：${htmlEscape(c.rate)}\n延迟：${c.latency}\n仓库：${htmlEscape(c.repos)}`);
    }),
    gitsearch: wrap(async (msg, args) => {
      if (!args.length) throw new Error("用法：gitsearch <关键词>");
      const api = await getApi();
      const list: any[] = (await api.get("/search/repositories", { params: { q: args.join(" "), per_page: 15, sort: "stars" } })).data?.items || [];
      if (!list.length) { await reply(msg, "ℹ️ 没搜到仓库。"); return; }
      await reply(msg, `🔍 <b>搜索结果:</b>\n\n` + list.map((r: any) =>
        `• <code>${htmlEscape(r.full_name)}</code> ⭐${r.stargazers_count ?? 0}\n  ${htmlEscape((r.description || "").slice(0, 80))}`).join("\n\n"));
    }),
    gitnotif: wrap(async (msg) => {
      const api = await getApi();
      const list: any[] = (await api.get("/notifications", { params: { per_page: 20 } })).data || [];
      if (!list.length) { await reply(msg, "ℹ️ 没有未读通知。"); return; }
      await reply(msg, `🔔 <b>未读通知（${list.length}）:</b>\n\n` + list.map((n: any) =>
        `• ${htmlEscape(n.repository?.full_name || "")} · ${htmlEscape(n.subject?.type || "")}\n  ${htmlEscape(n.subject?.title || "")}`).join("\n\n"));
    }),
    gitclose: wrap(async (msg, args) => {
      const n = Number(args[1]);
      if (!Number.isSafeInteger(n) || n <= 0) throw new Error("编号必须是数字");
      const api = await getApi();
      await api.patch(`${repoPath(args[0])}/issues/${n}`, { state: "closed" });
      await reply(msg, `✅ 已关闭 #${n}`);
    }, true),
    gitreopen: wrap(async (msg, args) => {
      const n = Number(args[1]);
      if (!Number.isSafeInteger(n) || n <= 0) throw new Error("编号必须是数字");
      const api = await getApi();
      await api.patch(`${repoPath(args[0])}/issues/${n}`, { state: "open" });
      await reply(msg, `✅ 已重开 #${n}`);
    }, true),
    gitdeleterepo: wrap(async (msg, args) => {
      if (!args[0] || !args[1]) {
        await reply(msg, `⚠️ 彻底删除仓库不可恢复。确认请发送 <code>${P}gitdeleterepo &lt;owner/repo&gt; &lt;owner/repo&gt;</code>（重复完整仓库名）`);
        return;
      }
      const full = await deleteRepo(args[0], args[1]);
      await reply(msg, `🗑️ 已彻底删除仓库 <code>${htmlEscape(full)}</code>`);
    }, true),
    gitgists: wrap(async (msg) => {
      const list = await listGists();
      if (!list.length) { await reply(msg, "ℹ️ 没有 Gist。"); return; }
      await reply(msg, `📄 <b>Gist（${list.length}）:</b>\n\n` + list.map((g: any) =>
        `• <code>${htmlEscape(g.id)}</code> ${g.public ? "公开" : "私有"} ${htmlEscape(Object.keys(g.files || {})[0] || "")}\n  ${htmlEscape(g.description || "")}`).join("\n\n"));
    }),
    gitgist: wrap(async (msg, args) => {
      if (!args[0]) throw new Error("用法：gitgist <id>");
      const api = await getApi();
      const g = (await api.get(`/gists/${enc(args[0])}`)).data;
      await reply(msg, `📄 <b>Gist ${htmlEscape(g.id)}</b>\n${htmlEscape(gistSummary(g))}`);
    }),
    gitgistcreate: wrap(async (msg, args) => {
      const pub = (args[0] || "").toLowerCase();
      if (!["public", "private"].includes(pub) || !args[1] || args.length < 3)
        throw new Error("用法：gitgistcreate <public|private> <文件名> <内容>");
      const api = await getApi();
      const g = (await api.post("/gists", { public: pub === "public", files: { [args[1]]: { content: args.slice(2).join(" ") } } })).data;
      await listGists().catch(() => {});
      await reply(msg, `✅ 已创建 Gist <code>${htmlEscape(g.id)}</code>\n${htmlEscape(g.html_url || "")}`);
    }, true),
    gitgistedit: wrap(async (msg, args) => {
      if (!args[0] || !args[1] || args.length < 3) throw new Error("用法：gitgistedit <id> <文件名> <内容>");
      const api = await getApi();
      const g = (await api.patch(`/gists/${enc(args[0])}`, { files: { [args[1]]: { content: args.slice(2).join(" ") } } })).data;
      await listGists().catch(() => {});
      await reply(msg, `✅ 已编辑 Gist <code>${htmlEscape(g.id)}</code>\n${htmlEscape(g.html_url || "")}`);
    }, true),
    gitgistdelete: wrap(async (msg, args) => {
      if (!args[0] || args[1] !== args[0]) {
        await reply(msg, `⚠️ 删除 Gist 不可恢复。确认请发送 <code>${P}gitgistdelete &lt;id&gt; &lt;id&gt;</code>（重复 id）`);
        return;
      }
      const api = await getApi();
      await api.delete(`/gists/${enc(args[0])}`);
      await listGists().catch(() => {});
      await reply(msg, `🗑️ 已删除 Gist <code>${htmlEscape(args[0])}</code>`);
    }, true),
  };

  panelAdapter: PanelSettingsAdapter = {
    id: "git",
    title: "git GitHub 管理",
    description: "GitHub API 管理配置：仓库/PR/Issue/Release/Actions。列表为空时先点「检测」刷新可写仓库与 Gist；检测状态为内存态，重启后需重新检测。",
    category: "插件配置",
    icon: "🔀",
    getSchema: (): PanelSettingField[] => [
      { key: "status", label: "配置状态", type: "status" },
      { key: "check", label: "检测可用性", type: "action", actionLabel: "检测", description: "实测 Token/API：账号、权限、限额、延迟" },
      { key: "account", label: "账号", type: "status" },
      { key: "scopes", label: "权限范围", type: "status" },
      { key: "rate", label: "API 限额", type: "status" },
      { key: "latency", label: "延迟", type: "status" },
      { key: "repos", label: "仓库", type: "status" },
      { key: "repoList", label: "可写仓库列表", type: "textarea", readonly: true, description: "检测后刷新，最近更新在前" },
      { key: "defaultRepo", label: "默认仓库", type: "string", placeholder: "点选仓库（先点检测刷新）", pickOptions: lastCheck?.repoOptions || [], pickManualLabel: "手动输入 owner/repo…", description: "快捷操作的目标仓库，点选可写仓库；列表为空先点上方检测" },
      { key: "quickPrs", label: "PR 列表", type: "action", actionLabel: "查看" },
      { key: "quickIssues", label: "Issue 列表", type: "action", actionLabel: "查看" },
      { key: "quickReleases", label: "Release 列表", type: "action", actionLabel: "查看" },
      { key: "quickActions", label: "Actions 状态", type: "action", actionLabel: "查看" },
      { key: "quickResult", label: "快捷结果", type: "textarea", readonly: true },
      { key: "deleteRepo", label: "删除仓库", type: "action", actionLabel: "删除", actionDanger: true,
        actionPickTitle: "选择要删除的仓库",
        actionPickOptions: (lastCheck?.repoOptions || []).filter((o) => o.badge === "管理员"),
        actionConfirmInput: "将彻底删除 {value}，仓库、Issue、PR、Release 全部消失，不可恢复。输入完整仓库名确认：",
        description: "彻底删除自己管理员的仓库，需 Token 有 delete_repo 权限；列表为空先点检测" },
      { key: "gistList", label: "Gist 列表", type: "action", actionLabel: "查看", description: "刷新 Gist 列表，结果在快捷结果" },
      { key: "gistPick", label: "选择 Gist", type: "string", placeholder: "点选 Gist（先点 Gist 列表刷新）", pickOptions: lastGistOptions, pickManualLabel: "手动输入 Gist id…", description: "查看/编辑的目标 Gist" },
      { key: "gistView", label: "查看 Gist", type: "action", actionLabel: "查看", description: "内容载入下方编辑区，结果在快捷结果" },
      { key: "gistFilename", label: "Gist 文件名", type: "string", placeholder: "note.md" },
      { key: "gistDesc", label: "Gist 描述", type: "string" },
      { key: "gistContent", label: "Gist 内容", type: "textarea", maxLength: 100000 },
      { key: "gistPublic", label: "Gist 公开", type: "boolean", description: "创建时生效；关闭为私有" },
      { key: "gistCreate", label: "创建 Gist", type: "action", actionLabel: "创建" },
      { key: "gistEdit", label: "保存编辑", type: "action", actionLabel: "保存", description: "把上方文件名/描述/内容写入所选 Gist" },
      { key: "gistDelete", label: "删除 Gist", type: "action", actionLabel: "删除", actionDanger: true,
        actionPickTitle: "选择要删除的 Gist", actionPickOptions: lastGistOptions,
        actionConfirmInput: "将删除 Gist {value}，不可恢复。输入完整 Gist id 确认：",
        description: "列表为空先点 Gist 列表刷新" },
      { key: "username", label: "用户名", type: "string", description: "GitHub 用户名" },
      { key: "token", label: "Access Token", type: "password", secret: true, description: "GitHub 个人访问令牌" },
      { key: "baseUrl", label: "Git API 地址", type: "string", default: "https://api.github.com", placeholder: "https://api.github.com", pickOptions: [{ value: "https://api.github.com", label: "GitHub 官方", sub: "api.github.com" }], pickManualLabel: "手动输入企业版地址…", description: "GitHub 用 https://api.github.com" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      const d = await ConfigManager.all();
      return {
        status: d[CONFIG_KEYS.TOKEN] ? "已配置 Token" : "未配置 Token",
        account: lastCheck?.account || "未检测",
        scopes: lastCheck?.scopes || "未检测",
        rate: lastCheck?.rate || "未检测",
        latency: lastCheck ? `${lastCheck.latency}（${lastCheck.at}）` : "未检测",
        repos: lastCheck?.repos || "未检测",
        repoList: lastCheck?.repoList || "",
        defaultRepo: d["git_default_repo"] || "",
        quickResult: lastQuickResult,
        gistPick: (d["git_gist_pick"] as string) || "",
        gistFilename: gistDraft.filename, gistDesc: gistDraft.description,
        gistContent: gistDraft.content, gistPublic: gistDraft.public,
        __action_result: lastActionResult,
        __reload_schema: true,
        username: d[CONFIG_KEYS.USERNAME] || "",
        token: d[CONFIG_KEYS.TOKEN] ? "********" : "",
        baseUrl: d[CONFIG_KEYS.API_BASE_URL] || "https://api.github.com",
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      if (typeof patch.__action === "string") {
        const act = patch.__action;
        try {
          if (act === "gistList") {
            const list = await listGists();
            lastQuickResult = list.length ? list.map((g: any) => `${g.id} ${g.public ? "公开" : "私有"} ${Object.keys(g.files || {})[0] || ""} ${g.description || ""}`).join("\n") : "没有 Gist";
            lastActionResult = `✅ 共 ${list.length} 个 Gist`;
          } else if (act === "gistView") {
            const id = String((await ConfigManager.all())["git_gist_pick"] || "");
            if (!id) throw new Error("先选择 Gist");
            const api = await getApi();
            const g = (await api.get(`/gists/${enc(id)}`)).data;
            const f: any = Object.values(g.files || {})[0] || {};
            gistDraft = { filename: f.filename || "", description: g.description || "", content: f.content || "", public: !!g.public };
            lastQuickResult = gistSummary(g);
            lastActionResult = "✅ 已载入编辑区";
          } else if (act === "gistCreate") {
            if (!gistDraft.filename || !gistDraft.content) throw new Error("先填 Gist 文件名和内容");
            const api = await getApi();
            const g = (await api.post("/gists", { description: gistDraft.description, public: gistDraft.public, files: { [gistDraft.filename]: { content: gistDraft.content } } })).data;
            await ConfigManager.setMany({ git_gist_pick: g.id });
            await listGists().catch(() => {});
            lastActionResult = `✅ 已创建 Gist ${g.id}`;
          } else if (act === "gistEdit") {
            const id = String((await ConfigManager.all())["git_gist_pick"] || "");
            if (!id) throw new Error("先选择 Gist");
            if (!gistDraft.filename || !gistDraft.content) throw new Error("先填 Gist 文件名和内容");
            const api = await getApi();
            await api.patch(`/gists/${enc(id)}`, { description: gistDraft.description, files: { [gistDraft.filename]: { content: gistDraft.content } } });
            await listGists().catch(() => {});
            lastActionResult = `✅ 已保存 Gist ${id}`;
          } else if (act === "gistDelete") {
            const id = String(patch.__action_arg || "");
            if (!id || String(patch.__action_confirm || "") !== id) throw new Error("确认不一致：须输入完整 Gist id");
            const api = await getApi();
            await api.delete(`/gists/${enc(id)}`);
            if ((await ConfigManager.all())["git_gist_pick"] === id) await ConfigManager.setMany({ git_gist_pick: "" });
            await listGists().catch(() => {});
            lastActionResult = `🗑️ 已删除 Gist ${id}`;
          } else if (act === "deleteRepo") {
            const repo = String(patch.__action_arg || "");
            const confirm = String(patch.__action_confirm || "");
            const full = await deleteRepo(repo, confirm);
            lastQuickResult = "";
            lastActionResult = `🗑️ 已彻底删除 ${full}`;
          } else if (act === "check") {
            const c = await checkAvailability();
            lastActionResult = `✅ 可用：${c.account}，延迟 ${c.latency}`;
          } else if (["quickPrs", "quickIssues", "quickReleases", "quickActions"].includes(act)) {
            const repo = String((await ConfigManager.all())["git_default_repo"] || "");
            if (!repo) throw new Error("先填默认仓库 owner/repo");
            const api = await getApi();
            const base = repoPath(repo);
            if (act === "quickPrs") {
              const list: any[] = (await api.get(`${base}/pulls`, { params: { state: "open", per_page: 20 } })).data || [];
              lastQuickResult = list.length ? list.map((x: any) => `#${x.number} ${x.title}（${x.user?.login || ""}${x.draft ? "，draft" : ""}）`).join("\n") : "没有 open PR";
            } else if (act === "quickIssues") {
              const list: any[] = ((await api.get(`${base}/issues`, { params: { state: "open", per_page: 20 } })).data || []).filter((x: any) => !x.pull_request);
              lastQuickResult = list.length ? list.map((x: any) => `#${x.number} ${x.title}（${x.user?.login || ""}，评论 ${x.comments ?? 0}）`).join("\n") : "没有 open Issue";
            } else if (act === "quickReleases") {
              const list: any[] = (await api.get(`${base}/releases`, { params: { per_page: 10 } })).data || [];
              lastQuickResult = list.length ? list.map((x: any) => `${x.tag_name} ${x.name || ""}（${(x.published_at || "").slice(0, 10)}，附件 ${(x.assets || []).length}）`).join("\n") : "没有 Release";
            } else {
              const list: any[] = (await api.get(`${base}/actions/runs`, { params: { per_page: 10 } })).data?.workflow_runs || [];
              lastQuickResult = list.length ? list.map((x: any) => `${x.name} #${x.run_number} ${x.head_branch || ""} ${x.status}${x.conclusion ? "/" + x.conclusion : ""}`).join("\n") : "没有 Actions 记录";
            }
            lastActionResult = "✅ 已刷新，结果在快捷结果";
          }
        } catch (e: any) {
          lastActionResult = `❌ ${apiError(e)}`;
          if (act === "check") lastCheck = { ok: false, account: "检测失败", scopes: "—", rate: "—", latency: "—", repos: "—", repoList: "", repoOptions: lastCheck?.repoOptions || [], at: new Date().toLocaleTimeString("zh-CN", { hour12: false }) };
          throw new Error(apiError(e));
        }
        return;
      }
      const out: Record<string, string> = {};
      if (typeof patch.gistPick === "string") out["git_gist_pick"] = patch.gistPick;
      if (typeof patch.gistFilename === "string") gistDraft.filename = patch.gistFilename;
      if (typeof patch.gistDesc === "string") gistDraft.description = patch.gistDesc;
      if (typeof patch.gistContent === "string") gistDraft.content = patch.gistContent;
      if (typeof patch.gistPublic === "boolean") gistDraft.public = patch.gistPublic;
      if (typeof patch.defaultRepo === "string") { if (patch.defaultRepo) parseRepo(patch.defaultRepo); out["git_default_repo"] = patch.defaultRepo; }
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
