/**
 * Musegram Panel — plugin tools service.
 * Native status/action endpoints backing the visual panel UIs for the
 * speedtest / ssh / sub / sunremove plugins. Command execution itself
 * still goes through the plugins (help/run) so semantics stay identical;
 * this service only adds what a chat command cannot show well:
 * structured status, sunremove group picking/preview (needs group
 * context), ssh password change without putting the password in a
 * Telegram message, and sub restore from a panel file upload.
 * All routes are owner-only (enforced in httpServer).
 */
import { exec, execFile } from "child_process";
import fs from "fs";
import os from "os";
import path from "path";
import { promisify } from "util";
import crypto from "crypto";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import { safeGetMe } from "@utils/authGuards";

const execAsync = promisify(exec);
const execFileAsync = promisify(execFile);

async function sh(cmd: string, timeout = 30_000): Promise<string> {
  const { stdout } = await execAsync(cmd, {
    shell: "/bin/bash",
    timeout,
    maxBuffer: 16 * 1024 * 1024,
  });
  return stdout;
}
async function shOk(cmd: string, timeout = 30_000): Promise<string> {
  try { return await sh(cmd, timeout); } catch (e: any) {
    return String(e?.stdout || "");
  }
}

/* ================= speedtest ================= */

export async function speedtestStatus(): Promise<Record<string, unknown>> {
  const assetsDir = path.join(process.cwd(), "assets", "speedtest");
  const exeName = process.platform === "win32" ? "speedtest.exe" : "speedtest";
  const exe = path.join(assetsDir, exeName);
  let cliVersion = "";
  let cliInstalled = fs.existsSync(exe);
  if (cliInstalled) {
    try {
      const { stdout } = await execFileAsync(exe, ["--version"], { timeout: 10_000 });
      cliVersion = stdout.trim().split("\n")[0] || "";
    } catch { cliVersion = "版本读取失败"; }
  }
  const systemCli = (await shOk("command -v speedtest || true")).trim();
  return { cliInstalled, cliVersion, systemCli: systemCli || null };
}

/* ================= ssh ================= */

export async function sshStatus(): Promise<Record<string, unknown>> {
  const eff = await shOk("sshd -T 2>/dev/null || /usr/sbin/sshd -T 2>/dev/null || true");
  const pick = (key: string): string => {
    const m = eff.match(new RegExp(`^${key} (.+)$`, "m"));
    return m ? m[1].trim() : "";
  };
  const service = (await shOk(
    "systemctl is-active ssh 2>/dev/null || systemctl is-active sshd 2>/dev/null || echo unknown",
  )).trim().split("\n")[0];
  const home = os.homedir();
  const authKeysPath = path.join(home, ".ssh", "authorized_keys");
  const keys: Array<{ type: string; comment: string; fingerprint: string }> = [];
  if (fs.existsSync(authKeysPath)) {
    const lines = fs.readFileSync(authKeysPath, "utf8").split("\n").filter((l) => l.trim() && !l.trim().startsWith("#"));
    for (const line of lines) {
      const parts = line.trim().split(/\s+/);
      let fingerprint = "";
      try {
        const tmp = path.join(os.tmpdir(), `mg-key-${process.pid}.pub`);
        fs.writeFileSync(tmp, line.trim() + "\n", { mode: 0o600 });
        const { stdout } = await execFileAsync("ssh-keygen", ["-lf", tmp], { timeout: 5_000 });
        fingerprint = stdout.trim().split(/\s+/)[1] || "";
        fs.rmSync(tmp, { force: true });
      } catch { /* fingerprint best-effort */ }
      keys.push({
        type: parts[0] || "",
        comment: parts.slice(2).join(" "),
        fingerprint,
      });
    }
  }
  const banned = (await shOk(
    "fail2ban-client status sshd 2>/dev/null | grep 'Currently banned' || true",
  )).match(/(\d+)\s*$/)?.[1];
  return {
    service,
    port: pick("port"),
    passwordAuth: pick("passwordauthentication"),
    pubkeyAuth: pick("pubkeyauthentication"),
    permitRootLogin: pick("permitrootlogin"),
    keys,
    bannedCount: banned ? Number(banned) : null,
  };
}

/** Change root password via chpasswd stdin — never in argv/logs/TG. */
export async function sshChangePassword(password: string): Promise<{ ok: true }> {
  if (!password || password.length < 8) throw new Error("密码至少 8 位");
  if (/[\r\n:]/.test(password)) throw new Error("密码不能包含换行或冒号");
  if (process.platform !== "linux" || !process.getuid || process.getuid() !== 0) {
    throw new Error("需要 Linux root 权限");
  }
  await new Promise<void>((resolve, reject) => {
    const child = execFile("chpasswd", [], (err) => {
      if (err) reject(new Error("修改密码失败: " + err.message));
      else resolve();
    });
    child.stdin?.end(`root:${password}\n`);
  });
  return { ok: true };
}

/* ================= sub (Sub-Store) ================= */

const SUB_DATA_DIR = "/root/sub-store-data";
const SUB_COMPOSE_DIR = "/root/sub-store";

async function subRunMode(): Promise<"node" | "docker" | "none"> {
  const nodeActive = (await shOk("systemctl is-active sub-store-node 2>/dev/null || true")).trim() === "active";
  if (nodeActive) return "node";
  const names = await shOk("docker ps --format '{{.Names}}' 2>/dev/null || true");
  if (names.split("\n").map((x) => x.trim()).includes("sub-store")) return "docker";
  return "none";
}

async function httpCode(url: string): Promise<number> {
  const out = await shOk(`curl -s -o /dev/null -w '%{http_code}' --max-time 5 ${url} || echo 000`);
  return Number(out.trim()) || 0;
}

export async function subStatus(): Promise<Record<string, unknown>> {
  const mode = await subRunMode();
  const [frontCode, backCode, autoTimer, dataSize, versionLog] = await Promise.all([
    httpCode("http://127.0.0.1:3001/"),
    httpCode("http://127.0.0.1:3000/"),
    shOk("systemctl is-enabled sub-store-autoupdate.timer 2>/dev/null || echo disabled"),
    shOk(`du -sh ${SUB_DATA_DIR} 2>/dev/null | cut -f1 || echo -`),
    mode === "docker"
      ? shOk("docker logs sub-store 2>&1 | grep 'Sub-Store -- v' | head -1 || true")
      : shOk("journalctl -u sub-store-node --no-pager -n 300 2>/dev/null | grep 'Sub-Store -- v' | tail -1 || true"),
  ]);
  const version = versionLog.match(/Sub-Store -- (v[\d.]+)/)?.[1] || (mode === "none" ? "未运行" : "未知版本");
  return {
    mode,
    version,
    frontend: frontCode,
    backend: backCode,
    autoupdate: autoTimer.trim() === "enabled",
    dataSize: dataSize.trim() || "-",
    dataExists: fs.existsSync(SUB_DATA_DIR),
    dockerInstalled: !!(await shOk("command -v docker || true")).trim(),
  };
}

/** Restore Sub-Store data from an uploaded .tgz (same validation as plugin). */
export async function subRestore(buf: Buffer): Promise<{ ok: true }> {
  if (process.platform !== "linux" || !process.getuid || process.getuid() !== 0) {
    throw new Error("需要 Linux root 权限");
  }
  if (!buf.length) throw new Error("备份文件为空");
  if (buf.length > 2 * 1024 * 1024 * 1024) throw new Error("备份文件过大（>2GB），已拒绝");
  const restoreFile = `/tmp/mg-sub-restore-${Date.now()}.tgz`;
  let staging = "";
  let oldBackup = "";
  try {
    fs.writeFileSync(restoreFile, buf, { mode: 0o600 });
    const listing = await sh(`tar tzf ${restoreFile}`, 120_000);
    const entries = listing.split("\n").map((x) => x.trim()).filter(Boolean);
    if (entries.length === 0 || entries.length > 20000) throw new Error("备份条目数异常");
    for (const e of entries) {
      const norm = e.replace(/\/+$/, "");
      if (norm !== "sub-store-data" && !norm.startsWith("sub-store-data/")) {
        throw new Error(`备份含非法路径: ${e}`);
      }
      if (e.startsWith("/") || e.split("/").includes("..")) throw new Error(`备份含非法路径: ${e}`);
    }
    const verbose = await sh(`tar tvzf ${restoreFile}`, 120_000);
    for (const line of verbose.split("\n").filter(Boolean)) {
      const type = line[0];
      if (type !== "-" && type !== "d") throw new Error("备份含链接/特殊文件，已拒绝");
    }
    staging = fs.mkdtempSync("/root/.sub-restore-");
    await sh(`tar xzf ${restoreFile} -C ${staging} --no-same-owner --no-same-permissions`, 300_000);
    const stagedData = path.join(staging, "sub-store-data");
    if (!fs.existsSync(stagedData) || !fs.statSync(stagedData).isDirectory()) {
      throw new Error("备份内无 sub-store-data 目录");
    }
    const totalBytes = Number((await sh(`du -sb ${stagedData} | cut -f1`)).trim()) || 0;
    if (totalBytes > 2 * 1024 * 1024 * 1024) throw new Error("解压后数据过大（>2GB），已拒绝");
    const mode = await subRunMode();
    if (mode === "node") await sh("systemctl stop sub-store-node");
    else if (mode === "docker") await shOk("docker stop sub-store");
    try {
      if (fs.existsSync(SUB_DATA_DIR)) {
        oldBackup = `${SUB_DATA_DIR}.bak-restore-${Date.now()}`;
        fs.renameSync(SUB_DATA_DIR, oldBackup);
      }
      fs.renameSync(stagedData, SUB_DATA_DIR);
      if (mode === "node") await sh("systemctl start sub-store-node");
      else if (mode === "docker") await sh("docker start sub-store");
    } catch (e) {
      try {
        fs.rmSync(SUB_DATA_DIR, { recursive: true, force: true });
        if (oldBackup && fs.existsSync(oldBackup)) fs.renameSync(oldBackup, SUB_DATA_DIR);
        if (mode === "node") await shOk("systemctl start sub-store-node");
        else if (mode === "docker") await shOk("docker start sub-store");
      } catch { /* rollback best-effort */ }
      throw e;
    }
    if (oldBackup) fs.rmSync(oldBackup, { recursive: true, force: true });
    return { ok: true };
  } finally {
    fs.rmSync(restoreFile, { force: true });
    if (staging) fs.rmSync(staging, { recursive: true, force: true });
  }
}

/* ================= sunremove ================= */

interface SunTarget { id: string; name: string; username: string; peer: unknown }

async function collectSunTargets(chatId: string): Promise<SunTarget[]> {
  const client: any = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未连接");
  const me = await safeGetMe(client);
  if (!me) throw new Error("无法获取当前账号");
  const myId = Number(me.id);
  const entity = await client.getEntity(chatId);
  const targets: SunTarget[] = [];
  const seen = new Set<string>();
  const limit = 200;
  let offset = 0;
  while (targets.length < 10000) {
    const result: any = await client.invoke(
      new Api.channels.GetParticipants({
        channel: entity,
        filter: new Api.ChannelParticipantsKicked({ q: "" }),
        offset,
        limit,
        hash: 0 as any,
      }),
    );
    const participants = result.participants || [];
    if (!participants.length) break;
    const users = new Map<string, any>((result.users || []).map((u: any) => [String(u.id), u]));
    for (const p of participants) {
      if (Number(p.kickedBy ?? 0) !== myId) continue;
      const userId = p.peer?.userId ?? p.userId;
      if (userId == null || seen.has(String(userId))) continue;
      seen.add(String(userId));
      const user = users.get(String(userId));
      targets.push({
        id: String(userId),
        name: user ? [user.firstName, user.lastName].filter(Boolean).join(" ") : "",
        username: user?.username || "",
        peer: user
          ? new Api.InputPeerUser({ userId: user.id, accessHash: user.accessHash })
          : userId,
      });
    }
    offset += participants.length;
    if (participants.length < limit) break;
  }
  return targets;
}

/* Unban needs ban-management rights: creator, or admin with banUsers.
 * Being a plain member (or an admin without banUsers) cannot unban,
 * so those chats are not listed at all. Basic groups are excluded too:
 * the kicked-list / unban APIs only exist for supergroups & channels. */
function canUnban(e: any): boolean {
  if (!e || e.left || e.deactivated) return false;
  if (e.className !== "Channel") return false;
  return !!e.creator || !!e.adminRights?.banUsers;
}

export async function sunremoveGroups(): Promise<{ items: Array<Record<string, unknown>> }> {
  const client: any = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未连接");
  const dialogs = await client.getDialogs({ limit: 500 });
  const items: Array<Record<string, unknown>> = [];
  for (const d of dialogs || []) {
    const e: any = d.entity;
    if (!canUnban(e)) continue;
    items.push({
      id: String(d.id),
      title: d.title || e.title || String(d.id),
      kind: e.broadcast ? "频道" : "群组",
      admin: true,
      creator: !!e.creator,
      members: e.participantsCount ?? null,
    });
  }
  items.sort((a, b) =>
    Number(b.creator) - Number(a.creator) ||
    String(a.title).localeCompare(String(b.title)));
  return { items };
}

/* Server-side re-check before preview/run: never trust the picked id. */
async function assertCanUnban(chatId: string): Promise<void> {
  const client: any = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未连接");
  const entity: any = await client.getEntity(chatId);
  if (!canUnban(entity)) {
    throw new Error("无权限：你不是该群组/频道的管理员，或没有封禁管理权限");
  }
}

export async function sunremovePreview(chatId: string): Promise<Record<string, unknown>> {
  if (!/^-?\d+$/.test(chatId)) throw new Error("群组 ID 无效");
  await assertCanUnban(chatId);
  const targets = await collectSunTargets(chatId);
  return {
    count: targets.length,
    items: targets.slice(0, 200).map(({ id, name, username }) => ({ id, name, username })),
    truncated: targets.length > 200,
  };
}

export async function sunremoveRun(chatId: string): Promise<Record<string, unknown>> {
  if (!/^-?\d+$/.test(chatId)) throw new Error("群组 ID 无效");
  await assertCanUnban(chatId);
  const client: any = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未连接");
  const entity = await client.getEntity(chatId);
  const targets = await collectSunTargets(chatId);
  let count = 0;
  let failed = 0;
  for (const t of targets) {
    try {
      await client.invoke(
        new Api.channels.EditBanned({
          channel: entity,
          participant: t.peer as any,
          bannedRights: new Api.ChatBannedRights({ untilDate: 0 }),
        }),
      );
      count++;
    } catch { failed++; }
  }
  return { count, failed, total: targets.length };
}


/* ================= dialog entity picker =================
 * Backs pickSource fields: the panel lists the account's own dialogs
 * so users tap a group/channel/user instead of typing ids. Cached
 * 60s; owner-only route in httpServer. */
let dialogCache: { at: number; items: Array<Record<string, unknown>> } | null = null;
export async function listDialogEntities(kind: string): Promise<{ items: Array<Record<string, unknown>> }> {
  if (!dialogCache || Date.now() - dialogCache.at > 60_000) {
    const client: any = await getGlobalClient();
    if (!client) throw new Error("Telegram 客户端未连接");
    const dialogs = await client.getDialogs({ limit: 500 });
    const items: Array<Record<string, unknown>> = [];
    for (const d of dialogs || []) {
      const e: any = d.entity;
      if (!e) continue;
      let k = "chats", badge = "对话";
      if (e.className === "User") { k = "users"; badge = e.bot ? "机器人" : "用户"; }
      else if (e.className === "Channel" && e.broadcast) { k = "channels"; badge = "频道"; }
      else if (e.className === "Channel" || e.className === "Chat") { k = "groups"; badge = "群组"; }
      const title = d.title || e.title || [e.firstName, e.lastName].filter(Boolean).join(" ") || String(d.id);
      items.push({
        value: String(d.id), label: title, kind: k, badge,
        sub: [e.username ? "@" + e.username : "", "ID " + d.id].filter(Boolean).join(" · "),
      });
    }
    dialogCache = { at: Date.now(), items };
  }
  const items = kind && kind !== "chats"
    ? dialogCache.items.filter((i) => i.kind === kind)
    : dialogCache.items;
  return { items };
}

/* ================= panel result files =================
 * Commands run from the panel send their output to Saved Messages;
 * file results (sub backup .tgz, ssh key export, speedtest photo…)
 * must also be visible in the panel. After a panel command finishes
 * we collect the media messages it sent to "me", download them into
 * temp/panel-results/ (gitignored) and hand the panel metadata for
 * a file dialog with download / delete / share. Owner-only routes
 * in httpServer; ids are random and paths are confined to the dir. */

export interface ResultFile {
  id: string;
  name: string;
  size: number;
  mtime: number;
  mime: string;
  caption: string;
}

const RESULT_DIR = path.join(process.cwd(), "temp", "panel-results");
const RESULT_MAX_BYTES = 512 * 1024 * 1024;

function resultDir(): string {
  fs.mkdirSync(RESULT_DIR, { recursive: true, mode: 0o700 });
  return RESULT_DIR;
}

function sanitizeFileName(name: string): string {
  const base = path.basename(String(name || "file")).replace(/[\0-\x1f/\\]/g, "_").trim();
  return (base || "file").slice(0, 180);
}

function metaOf(filePath: string, caption = ""): ResultFile {
  const st = fs.statSync(filePath);
  const stored = path.basename(filePath);
  const sep = stored.indexOf("__");
  return {
    id: sep > 0 ? stored.slice(0, sep) : stored,
    name: sep > 0 ? stored.slice(sep + 2) : stored,
    size: st.size,
    mtime: st.mtimeMs,
    mime: "",
    caption,
  };
}

/** Resolve a result-file id to a path inside RESULT_DIR, or null. */
export function resolveResultFile(id: string): { filePath: string; name: string; size: number } | null {
  if (!/^[a-z0-9][a-z0-9-]{7,63}$/i.test(String(id || ""))) return null;
  const dir = resultDir();
  const hit = fs.readdirSync(dir).find((n) => n.startsWith(id + "__"));
  if (!hit) return null;
  const filePath = path.join(dir, hit);
  const real = fs.realpathSync(filePath);
  if (!real.startsWith(fs.realpathSync(dir) + path.sep)) return null;
  const st = fs.statSync(real);
  if (!st.isFile()) return null;
  return { filePath: real, name: hit.slice(id.length + 2), size: st.size };
}

export function deleteResultFile(id: string): boolean {
  const hit = resolveResultFile(id);
  if (!hit) return false;
  fs.rmSync(hit.filePath, { force: true });
  return true;
}

function mediaFileInfo(msg: any): { name: string; size: number; mime: string } | null {
  const media = msg?.media;
  if (!media) return null;
  const doc = media.document;
  if (doc) {
    const attrs = doc.attributes || [];
    const nameAttr = attrs.find((a: any) => a && typeof a.fileName === "string" && a.fileName);
    const mime = String(doc.mimeType || "application/octet-stream");
    let name = nameAttr ? String(nameAttr.fileName) : "";
    if (!name) {
      const ext = mime.includes("/") ? "." + mime.split("/")[1].replace(/[^a-z0-9]/gi, "") : "";
      name = `result-${msg.id}${ext && ext.length <= 8 ? ext : ".bin"}`;
    }
    return { name: sanitizeFileName(name), size: Number(doc.size || 0), mime };
  }
  if (media.photo) return { name: `photo-${msg.id}.jpg`, size: 0, mime: "image/jpeg" };
  return null;
}

/**
 * Collect file results a panel command sent to Saved Messages after
 * `afterMessageId`. Polls briefly for late follow-up messages.
 */
export async function collectResultFiles(afterMessageId?: number): Promise<ResultFile[]> {
  if (!afterMessageId) return [];
  const client: any = await getGlobalClient();
  if (!client) return [];
  const found = new Map<number, any>();
  for (let round = 0; round < 3; round++) {
    try {
      const recent = await client.getMessages("me", { limit: 30 });
      for (const m of recent || []) {
        if (m && Number(m.id) > afterMessageId && mediaFileInfo(m)) found.set(Number(m.id), m);
      }
    } catch { /* best effort */ }
    if (found.size || round === 2) break;
    await new Promise((r) => setTimeout(r, 500));
  }
  const out: ResultFile[] = [];
  for (const msg of [...found.values()].sort((a, b) => Number(a.id) - Number(b.id))) {
    const info = mediaFileInfo(msg)!;
    if (info.size > RESULT_MAX_BYTES) continue;
    const id = Date.now().toString(36) + "-" + crypto.randomBytes(6).toString("hex");
    const dest = path.join(resultDir(), `${id}__${info.name}`);
    try {
      await client.downloadMedia(msg, { outputFile: dest });
      if (!fs.existsSync(dest)) continue;
      const meta = metaOf(dest, String(msg.message || ""));
      meta.mime = info.mime;
      out.push(meta);
    } catch {
      fs.rmSync(dest, { force: true });
    }
  }
  return out;
}
