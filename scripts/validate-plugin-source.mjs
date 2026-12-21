#!/usr/bin/env node
/**
 * Musegram plugin source validator.
 *
 *   node scripts/validate-plugin-source.mjs <source-repo-dir>
 *   node scripts/validate-plugin-source.mjs --manifest <plugins.json>
 *   node scripts/validate-plugin-source.mjs --manifest <plugins.json> --official
 *
 * Validates a third-party plugin source repository (or a bare manifest)
 * against the standard format v1 in docs/third-party-plugin-source.md:
 * repository structure, manifest schema, entry fields, plugin file
 * headers, SHA-256 hashes and README required sections.
 * Exit code 0 = pass (warnings allowed), 1 = errors found.
 */
import fs from "fs";
import path from "path";
import { createHash } from "crypto";

const SEMVER_RE = /^\d+\.\d+\.\d+$/;
const SHA256_RE = /^[0-9a-f]{64}$/;
const SOURCE_ID_RE = /^[a-z0-9][a-z0-9_-]*$/;
const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9_-]*$/;
const VERSION_HEADER_RE = /^\/\/ @(?:musegram|telebox)-plugin-version:\s*(\d+\.\d+\.\d+)\s*$/m;
const PERMISSIONS = ["network", "filesystem", "exec", "telegram-admin", "credentials"];
const MAX_PLUGINS = 500;
const MAX_FILE_BYTES = 2 * 1024 * 1024;
const README_SECTIONS = ["添加", "插件", "配置", "安全", "许可证"];

const errors = [];
const warnings = [];
const err = (m) => errors.push(m);
const warn = (m) => warnings.push(m);

function sha256(content) {
  return createHash("sha256").update(content, "utf8").digest("hex");
}
function isHttps(raw) {
  try {
    const u = new URL(raw);
    if (u.username || u.password) return false;
    if (u.protocol === "https:") return true;
    return u.protocol === "http:" && ["localhost", "127.0.0.1"].includes(u.hostname);
  } catch {
    return false;
  }
}

function validateManifest(data, { official }) {
  if (!data || typeof data !== "object" || Array.isArray(data)) {
    err("清单不是 JSON 对象");
    return {};
  }
  const envelope =
    data.plugins && typeof data.plugins === "object" && !Array.isArray(data.plugins)
      ? data
      : null;
  if (!envelope) {
    if (!official) warn("旧格式清单（无信封），建议升级到标准格式 v1");
  } else {
    const fv = Number(data.formatVersion);
    if (!Number.isFinite(fv) || fv < 1) err("formatVersion 缺失或无效");
    else if (fv > 1) err(`formatVersion ${fv} 高于当前支持的 1`);
    const src = data.source || {};
    if (!official) {
      if (!SOURCE_ID_RE.test(String(src.id || ""))) err("source.id 不合规（小写字母/数字/-/_）");
      if (src.id === "official") err("第三方源不得使用 official 作为 source.id");
      if (!String(src.name || "").trim()) err("source.name 缺失");
      if (String(src.name || "").length > 40) warn("source.name 超过 40 字");
      if (!String(src.author || "").trim()) err("source.author 缺失");
      if (src.homepage && !isHttps(src.homepage)) err("source.homepage 不是合法 HTTPS 链接");
      if (String(src.description || "").length > 120) warn("source.description 超过 120 字");
    }
  }
  const plugins = envelope ? data.plugins : data;
  const names = Object.keys(plugins);
  if (!names.length) err("清单中没有插件条目");
  if (names.length > MAX_PLUGINS) err(`插件数 ${names.length} 超过上限 ${MAX_PLUGINS}`);
  const sorted = [...names].sort((a, b) => a.localeCompare(b));
  if (JSON.stringify(names) !== JSON.stringify(sorted))
    warn("插件条目未按名称字母序排列");

  for (const name of names) {
    const e = plugins[name];
    if (!NAME_RE.test(name)) { err(`${name}: 插件名不合规`); continue; }
    if (!e || typeof e !== "object" || Array.isArray(e)) { err(`${name}: 条目不是对象`); continue; }
    if (!isHttps(e.url)) err(`${name}: url 不是合法 HTTPS 直链`);
    else if (!String(e.url).endsWith(`/${name}.ts`))
      warn(`${name}: url 文件名与插件名不一致`);
    if (!SEMVER_RE.test(String(e.version || "")))
      (envelope || official ? err : warn)(`${name}: version 不是 SemVer`);
    if (!SHA256_RE.test(String(e.sha256 || "").toLowerCase()))
      (envelope || official ? err : warn)(`${name}: sha256 缺失或不合规`);
    if (typeof e.desc !== "string" || !e.desc.trim())
      warn(`${name}: desc 缺失，商城将显示「暂无描述」`);
    else {
      if (e.desc.length > 120) warn(`${name}: desc 超过 120 字`);
      if (/<[^>]+>/.test(e.desc)) warn(`${name}: desc 含 HTML 标签，应为纯文本`);
    }
    if (e.source === "official" && !official)
      err(`${name}: 第三方条目不得自称 official`);
    if (e.permissions !== undefined) {
      if (!Array.isArray(e.permissions)) err(`${name}: permissions 不是数组`);
      else for (const p of e.permissions)
        if (!PERMISSIONS.includes(p)) err(`${name}: 未知权限 ${p}`);
    }
    if ((e.minMusegramVersion ?? e.minTeleboxVersion) && !SEMVER_RE.test(e.minMusegramVersion ?? e.minTeleboxVersion))
      err(`${name}: minMusegramVersion 不是 SemVer`);
    if (e.homepage && !isHttps(e.homepage)) err(`${name}: homepage 不是合法 HTTPS 链接`);
  }
  return plugins;
}

function validateRepoDir(dir, plugins) {
  const readmePath = path.join(dir, "README.md");
  if (!fs.existsSync(readmePath)) err("缺少 README.md");
  else {
    const readme = fs.readFileSync(readmePath, "utf8");
    for (const kw of README_SECTIONS)
      if (!readme.includes(kw)) warn(`README 缺少「${kw}」相关段落（见模板）`);
    if (!/第三方|非官方/.test(readme)) warn("README 未声明第三方/非官方属性");
  }
  if (!fs.existsSync(path.join(dir, "LICENSE"))) warn("缺少 LICENSE 文件");

  const pluginDirs = ["plugins", "plugins-available"]
    .map((d) => path.join(dir, d))
    .filter((d) => fs.existsSync(d));
  if (!pluginDirs.length) {
    warn("未找到 plugins/ 或 plugins-available/ 目录，跳过本地文件校验");
    return;
  }
  const localFiles = new Map();
  for (const d of pluginDirs)
    for (const f of fs.readdirSync(d))
      if (f.endsWith(".ts") && !f.endsWith(".d.ts"))
        localFiles.set(f.replace(/\.ts$/, ""), path.join(d, f));

  for (const [name, entry] of Object.entries(plugins)) {
    const file = localFiles.get(name);
    if (!file) { warn(`${name}: 本地无对应插件文件，跳过哈希校验`); continue; }
    const content = fs.readFileSync(file, "utf8");
    if (Buffer.byteLength(content, "utf8") > MAX_FILE_BYTES)
      err(`${name}: 文件超过 2 MB 上限`);
    const header = content.match(VERSION_HEADER_RE);
    if (!header) err(`${name}: 缺少 @musegram-plugin-version 文件头`);
    else if (entry.version && header[1] !== entry.version)
      err(`${name}: 文件头版本 ${header[1]} 与清单 ${entry.version} 不一致`);
    if (entry.sha256 && sha256(content) !== String(entry.sha256).toLowerCase())
      err(`${name}: sha256 与文件内容不一致`);
  }
  for (const name of localFiles.keys())
    if (!plugins[name]) warn(`${name}: 本地文件未登记进清单`);
}

const args = process.argv.slice(2);
const official = args.includes("--official");
const manifestIdx = args.indexOf("--manifest");
let plugins = {};
if (manifestIdx >= 0) {
  const file = args[manifestIdx + 1];
  if (!file || !fs.existsSync(file)) {
    console.error("Usage: node scripts/validate-plugin-source.mjs --manifest <plugins.json> [--official]");
    process.exit(1);
  }
  let data;
  try { data = JSON.parse(fs.readFileSync(file, "utf8")); }
  catch (e) { console.error(`清单 JSON 解析失败: ${e.message}`); process.exit(1); }
  plugins = validateManifest(data, { official });
  validateRepoDir(path.dirname(path.resolve(file)), plugins);
} else {
  const dir = args.find((a) => !a.startsWith("--"));
  if (!dir || !fs.existsSync(dir)) {
    console.error("Usage: node scripts/validate-plugin-source.mjs <source-repo-dir>");
    process.exit(1);
  }
  const manifestPath = path.join(dir, "plugins.json");
  if (!fs.existsSync(manifestPath)) {
    console.error("仓库根目录缺少 plugins.json");
    process.exit(1);
  }
  let data;
  try { data = JSON.parse(fs.readFileSync(manifestPath, "utf8")); }
  catch (e) { console.error(`清单 JSON 解析失败: ${e.message}`); process.exit(1); }
  plugins = validateManifest(data, { official });
  validateRepoDir(dir, plugins);
}

for (const w of warnings) console.log(`  WARN ${w}`);
if (errors.length) {
  console.error(`plugin source validation FAILED (${errors.length} errors, ${warnings.length} warnings):`);
  for (const e of errors) console.error(`  - ${e}`);
  process.exit(1);
}
console.log(
  `plugin source validation OK: ${Object.keys(plugins).length} plugins, ${warnings.length} warnings`,
);
