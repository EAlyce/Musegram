#!/usr/bin/env node
/**
 * Musegram official plugin manifest tool.
 *
 *   node scripts/plugin-manifest.mjs generate
 *   node scripts/plugin-manifest.mjs check
 *   node scripts/plugin-manifest.mjs bump <name> [patch|minor|major]
 *
 * Source of truth: plugins-available/*.ts (each file carries a
 * `// @musegram-plugin-version: x.y.z` header) + plugins.json
 * (version / desc / sha256 / source / url per plugin).
 * `generate` also refreshes the README plugin count/list markers.
 */
import fs from "fs";
import path from "path";
import { createHash } from "crypto";
import { fileURLToPath } from "url";
import { execFileSync } from "child_process";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const AVAILABLE_DIR = path.join(ROOT, "plugins-available");
const MANIFEST_PATH = path.join(ROOT, "plugins.json");
const README_PATH = path.join(ROOT, "README.md");
const RAW_PREFIX = "https://raw.githubusercontent.com/EAlyce/Musegram";
const PINNED_URL_RE =
  /^https:\/\/raw\.githubusercontent\.com\/EAlyce\/Musegram\/([0-9a-f]{40})\/plugins-available\/([A-Za-z0-9][A-Za-z0-9_\-]*)\.ts$/;
const HIGH_RISK_PLUGIN_NAMES = new Set([
  "aban",
  "acron",
  "clean",
  "clean_member",
  "da",
  "dme",
  "exec",
  "git",
  "keyword",
  "openlist",
  "pmcaptcha",
  "shift",
  "speedtest",
  "ssh",
  "sub",
  "warp",
]);
const PLUGIN_RISKS = new Set(["low", "medium", "high"]);
const VERSION_RE = /^\/\/ @musegram-plugin-version:\s*(\d+\.\d+\.\d+)\s*$/m;
const DEFAULT_VERSION = "1.0.0";

function sha256(content) {
  return createHash("sha256").update(content, "utf8").digest("hex");
}

function listPluginNames() {
  if (!fs.existsSync(AVAILABLE_DIR)) return [];
  return fs
    .readdirSync(AVAILABLE_DIR)
    .filter((f) => f.endsWith(".ts") && !f.endsWith(".d.ts"))
    .map((f) => f.replace(/\.ts$/, ""))
    .sort((a, b) => a.localeCompare(b));
}

function pluginFile(name) {
  return path.join(AVAILABLE_DIR, `${name}.ts`);
}

function readManifest() {
  try {
    const data = JSON.parse(fs.readFileSync(MANIFEST_PATH, "utf8"));
    return data && typeof data === "object" ? data : {};
  } catch {
    return {};
  }
}

/** Clean a description: strip HTML / template placeholders, first line, cap length. */
export function cleanDesc(raw, max = 120) {
  if (!raw) return "";
  let t = String(raw)
    .replace(/\\n/g, "\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<[^>]+>/g, "")
    .replace(/\$\{[^}]*\}/g, "")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&")
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/[ \t]+/g, " ")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  t = t.split("\n").map((x) => x.trim()).filter(Boolean)[0] || "";
  return t.length > max ? t.slice(0, max) + "…" : t;
}

/** Fallback description from the plugin source `description` field. */
function descFromSource(content) {
  const head = content.slice(0, 20000);
  const m =
    head.match(/description\s*[:=]\s*`([^`]{2,600})`/) ||
    head.match(/description\s*[:=]\s*"([^"]{2,600})"/) ||
    head.match(/description\s*[:=]\s*'([^']{2,600})'/) ||
    head.match(/(?:const|let)\s+(?:HELP_TEXT|help_text|helpText)\s*(?::[^=]+)?=\s*`([^`]{2,600})`/);
  return m ? cleanDesc(m[1]) : "";
}

/** Ensure the version header exists; returns { content, version, changed }. */
function ensureVersionHeader(content, fallbackVersion) {
  const m = content.match(VERSION_RE);
  if (m) return { content, version: m[1], changed: false };
  const version = fallbackVersion || DEFAULT_VERSION;
  return {
    content: `// @musegram-plugin-version: ${version}\n${content}`,
    version,
    changed: true,
  };
}

function setVersionHeader(content, version) {
  if (VERSION_RE.test(content)) {
    return content.replace(VERSION_RE, `// @musegram-plugin-version: ${version}`);
  }
  return `// @musegram-plugin-version: ${version}\n${content}`;
}

function bumpVersion(version, level) {
  const [major, minor, patch] = version.split(".").map((n) => parseInt(n, 10) || 0);
  if (level === "major") return `${major + 1}.0.0`;
  if (level === "minor") return `${major}.${minor + 1}.0`;
  return `${major}.${minor}.${patch + 1}`;
}

let cachedHead;
function gitHead() {
  if (cachedHead !== undefined) return cachedHead;
  try {
    const head = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: ROOT,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    cachedHead = /^[0-9a-f]{40}$/.test(head) ? head : null;
  } catch {
    cachedHead = null;
  }
  return cachedHead;
}

function resolvePin(oldEntry) {
  const head = gitHead();
  if (head) return head;
  const match = String(oldEntry?.url || "").match(PINNED_URL_RE);
  if (match) return match[1];
  throw new Error("无法取得 git HEAD，拒绝生成未固定 commit 的插件 URL");
}

function warnIfPluginsDirty() {
  try {
    const dirty = execFileSync(
      "git",
      ["status", "--porcelain", "--", "plugins-available"],
      { cwd: ROOT, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] },
    ).trim();
    if (dirty) {
      console.warn(
        "plugins-available 有未提交改动：URL 固定为当前 HEAD，先提交插件改动，再重新运行 generate 固定新 commit 后提交 plugins.json，否则下载哈希校验会拒绝",
      );
    }
  } catch {}
}

function mergeHashHistory(oldEntry, version, hash) {
  const merged = {};
  const add = (v, hashes) => {
    if (!/^\d+\.\d+\.\d+$/.test(v || "")) return;
    const list = (Array.isArray(hashes) ? hashes : [hashes]).filter(
      (x) => typeof x === "string" && /^[0-9a-f]{64}$/.test(x),
    );
    if (!list.length) return;
    merged[v] = merged[v] || [];
    for (const item of list) {
      if (!merged[v].includes(item) && merged[v].length < 50) merged[v].push(item);
    }
  };
  if (oldEntry?.hashHistory && typeof oldEntry.hashHistory === "object") {
    for (const [v, hashes] of Object.entries(oldEntry.hashHistory)) add(v, hashes);
  }
  add(oldEntry?.version, oldEntry?.sha256);
  add(version, hash);
  const sorted = {};
  const compare = (a, b) => {
    const pa = a.split(".").map(Number);
    const pb = b.split(".").map(Number);
    return pa[0] - pb[0] || pa[1] - pb[1] || pa[2] - pb[2];
  };
  for (const v of Object.keys(merged).sort(compare)) sorted[v] = merged[v];
  return sorted;
}

function buildEntry(name, content, version, oldEntry) {
  const desc = cleanDesc(oldEntry?.desc) || descFromSource(content);
  const hash = sha256(content);
  const risk = HIGH_RISK_PLUGIN_NAMES.has(name)
    ? "high"
    : PLUGIN_RISKS.has(oldEntry?.risk)
      ? oldEntry.risk
      : "medium";
  return {
    version,
    desc,
    sha256: hash,
    risk,
    hashHistory: mergeHashHistory(oldEntry, version, hash),
    source: "official",
    url: `${RAW_PREFIX}/${resolvePin(oldEntry)}/plugins-available/${name}.ts`,
  };
}

function writeManifest(manifest) {
  const sorted = {};
  for (const name of Object.keys(manifest).sort((a, b) => a.localeCompare(b))) {
    sorted[name] = manifest[name];
  }
  fs.writeFileSync(MANIFEST_PATH, JSON.stringify(sorted, null, 2) + "\n", "utf8");
  return sorted;
}

function refreshReadme(manifest) {
  if (!fs.existsSync(README_PATH)) return false;
  let readme = fs.readFileSync(README_PATH, "utf8");
  const names = Object.keys(manifest).sort((a, b) => a.localeCompare(b));
  let changed = false;
  if (/<!-- PLUGIN_COUNT -->/.test(readme)) {
    const next = readme.replace(
      /<!-- PLUGIN_COUNT -->.*?<!-- \/PLUGIN_COUNT -->/g,
      `<!-- PLUGIN_COUNT -->${names.length}<!-- /PLUGIN_COUNT -->`,
    );
    changed = changed || next !== readme;
    readme = next;
  }
  if (/<!-- PLUGIN_LIST -->/.test(readme)) {
    const lines = names.map((name) => {
      const e = manifest[name];
      const desc = e.desc ? ` — ${e.desc}` : "";
      return `- \`${name}\` v${e.version}${desc}`;
    });
    const next = readme.replace(
      /<!-- PLUGIN_LIST -->[\s\S]*?<!-- \/PLUGIN_LIST -->/,
      `<!-- PLUGIN_LIST -->\n${lines.join("\n")}\n<!-- /PLUGIN_LIST -->`,
    );
    changed = changed || next !== readme;
    readme = next;
  }
  if (changed) fs.writeFileSync(README_PATH, readme, "utf8");
  return changed;
}

function generate() {
  const old = readManifest();
  const manifest = {};
  let injected = 0;
  for (const name of listPluginNames()) {
    let content = fs.readFileSync(pluginFile(name), "utf8");
    const ensured = ensureVersionHeader(content, old[name]?.version);
    if (ensured.changed) {
      content = ensured.content;
      fs.writeFileSync(pluginFile(name), content, "utf8");
      injected++;
    }
    manifest[name] = buildEntry(name, content, ensured.version, old[name]);
  }
  warnIfPluginsDirty();
  const sorted = writeManifest(manifest);
  const readmeChanged = refreshReadme(sorted);
  console.log(
    `plugins.json generated: ${Object.keys(sorted).length} plugins, ` +
      `${injected} version headers injected, README ${readmeChanged ? "updated" : "unchanged"}`,
  );
}

function check() {
  const errors = [];
  const manifest = readManifest();
  const names = listPluginNames();
  const manifestNames = Object.keys(manifest).sort((a, b) => a.localeCompare(b));

  for (const name of names) {
    const entry = manifest[name];
    if (!entry) {
      errors.push(`${name}: missing from plugins.json`);
      continue;
    }
    const content = fs.readFileSync(pluginFile(name), "utf8");
    const header = content.match(VERSION_RE);
    if (!header) errors.push(`${name}: missing @musegram-plugin-version header`);
    else if (header[1] !== entry.version)
      errors.push(`${name}: header version ${header[1]} != manifest ${entry.version}`);
    if (!/^\d+\.\d+\.\d+$/.test(entry.version || ""))
      errors.push(`${name}: invalid manifest version ${entry.version}`);
    if (entry.sha256 !== sha256(content))
      errors.push(`${name}: sha256 mismatch (run generate or bump)`);
    if (entry.source !== "official")
      errors.push(`${name}: source must be "official", got ${entry.source}`);
    if (!PLUGIN_RISKS.has(entry.risk))
      errors.push(`${name}: risk must be low/medium/high, got ${entry.risk}`);
    if (HIGH_RISK_PLUGIN_NAMES.has(name) && entry.risk !== "high")
      errors.push(`${name}: high-risk plugin must have risk "high"`);
    const history =
      entry.hashHistory && typeof entry.hashHistory === "object"
        ? entry.hashHistory
        : null;
    if (!history) {
      errors.push(`${name}: hashHistory missing`);
    } else {
      for (const [v, hashes] of Object.entries(history)) {
        if (!/^\d+\.\d+\.\d+$/.test(v))
          errors.push(`${name}: hashHistory version ${v} is not SemVer`);
        const list = Array.isArray(hashes) ? hashes : [hashes];
        if (!list.length || list.some((x) => !/^[0-9a-f]{64}$/.test(x || "")))
          errors.push(`${name}: hashHistory[${v}] must contain sha256 hashes`);
      }
      const current = history[entry.version];
      const currentList = Array.isArray(current) ? current : [current];
      if (!currentList.includes(entry.sha256))
        errors.push(`${name}: hashHistory must include current version sha256`);
    }
    const pinned = String(entry.url || "").match(PINNED_URL_RE);
    if (!pinned || pinned[2] !== name)
      errors.push(
        `${name}: url must pin a 40-char commit, got ${entry.url}`,
      );
    if (typeof entry.desc !== "string") errors.push(`${name}: desc must be a string`);
  }
  for (const name of manifestNames) {
    if (!names.includes(name))
      errors.push(`${name}: in plugins.json but plugins-available/${name}.ts missing`);
  }
  if (fs.existsSync(README_PATH)) {
    const readme = fs.readFileSync(README_PATH, "utf8");
    const countMatch = readme.match(/<!-- PLUGIN_COUNT -->(\d+)<!-- \/PLUGIN_COUNT -->/);
    if (countMatch && Number(countMatch[1]) !== names.length)
      errors.push(`README plugin count ${countMatch[1]} != ${names.length} (run generate)`);
    const listMatch = readme.match(/<!-- PLUGIN_LIST -->([\s\S]*?)<!-- \/PLUGIN_LIST -->/);
    if (listMatch) {
      const listed = [...listMatch[1].matchAll(/^- `([^`]+)`/gm)].map((m) => m[1]);
      if (JSON.stringify(listed) !== JSON.stringify(names))
        errors.push("README plugin list does not match plugins-available/ (run generate)");
    }
  }

  if (errors.length) {
    console.error(`plugin-manifest check FAILED (${errors.length}):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log(`plugin-manifest check OK: ${names.length} plugins, versions/hashes/headers consistent`);
}

function bump(name, level = "patch") {
  if (!name) {
    console.error("Usage: node scripts/plugin-manifest.mjs bump <name> [patch|minor|major]");
    process.exit(1);
  }
  if (!["patch", "minor", "major"].includes(level)) {
    console.error(`Invalid bump level: ${level} (patch|minor|major)`);
    process.exit(1);
  }
  const file = pluginFile(name);
  if (!fs.existsSync(file)) {
    console.error(`Plugin not found: plugins-available/${name}.ts`);
    process.exit(1);
  }
  const manifest = readManifest();
  let content = fs.readFileSync(file, "utf8");
  const ensured = ensureVersionHeader(content, manifest[name]?.version);
  const nextVersion = bumpVersion(ensured.version, level);
  content = setVersionHeader(ensured.content, nextVersion);
  fs.writeFileSync(file, content, "utf8");
  manifest[name] = buildEntry(name, content, nextVersion, manifest[name]);
  warnIfPluginsDirty();
  const sorted = writeManifest(manifest);
  refreshReadme(sorted);
  console.log(`${name}: ${ensured.version} -> ${nextVersion} (${level}), sha256 refreshed`);
}

const [cmd, ...args] = process.argv.slice(2);
if (cmd === "generate") generate();
else if (cmd === "check") check();
else if (cmd === "bump") bump(args[0], args[1] || "patch");
else {
  console.log(
    "Usage:\n" +
      "  node scripts/plugin-manifest.mjs generate\n" +
      "  node scripts/plugin-manifest.mjs check\n" +
      "  node scripts/plugin-manifest.mjs bump <name> [patch|minor|major]",
  );
  process.exit(cmd ? 1 : 0);
}
