import { Plugin } from "@utils/pluginBase";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import * as fs from "fs/promises";
import * as path from "path";
import { randomBytes } from "crypto";
import { enqueueWorkbench, registerWorkbenchHandler, listWorkbenchTasks, type WorkbenchTask } from "@utils/workbench";

const BOT_ID = process.env.COLLECTBOT_BOT_ID || "";
const BASE = process.env.COLLECTBOT_BASE_DIR || "/root/Openlist";
const CAT: Record<string, string> = {
  ".apk": "安卓APK", ".exe": "安装包", ".msi": "安装包",
  ".zip": "压缩包", ".7z": "压缩包", ".rar": "压缩包", ".tar": "压缩包", ".gz": "压缩包",
  ".jpg": "图片", ".jpeg": "图片", ".png": "图片", ".gif": "图片", ".webp": "图片",
  ".mp4": "视频", ".mkv": "视频", ".ts": "视频", ".mov": "视频", ".webm": "视频",
  ".mp3": "音频", ".flac": "音频", ".ogg": "音频",
  ".pdf": "文档", ".txt": "文档", ".md": "文档",
};

const OWNER = Number(process.env.COLLECTBOT_OWNER_ID || 0);
let _token = "";
async function botApi(method: string, body: any): Promise<any> {
  if (!_token) {
    const src = await fs.readFile(process.env.COLLECTBOT_TOKEN_SOURCE || "/opt/tg-collect/bot.py", "utf8");
    _token = (src.match(/TOKEN\s*=\s*["']([^"']+)["']/) || [])[1] || "";
  }
  let lastErr: any = null;
  for (let attempt = 1; attempt <= 3; attempt++) {
    try {
      const r = await fetch(`https://api.telegram.org/bot${_token}/${method}`, {
        method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
        signal: AbortSignal.timeout(15000),
      });
      const j: any = await r.json().catch(() => ({}));
      if (j?.ok) return j;
      lastErr = new Error(`${method} ${r.status} ${j?.description || ""}`);
      const retryAfter = Number(j?.parameters?.retry_after || 0);
      if (retryAfter) await new Promise((res) => setTimeout(res, retryAfter * 1000));
    } catch (e: any) { lastErr = e; }
    if (attempt < 3) await new Promise((res) => setTimeout(res, attempt * 2000));
  }
  console.error(`[collectbot] botApi ${method} failed after retries:`, lastErr?.message || lastErr);
  return {};
}
const fmt = (n: number) => n >= 1048576 ? `${(n/1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n/1024))} KB`;
const esc = (s: string) => s.replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;");
const sleep = (ms: number) => new Promise((res) => setTimeout(res, ms));

// 并发下载上限：相册/批量转发会同时涌入几十条，无上限并发会互相抢
// 连接与 file reference，且同名文件（同毫秒生成的 file_<ts>.jpg）
// 共用同一 dest/.part 互相截断覆盖，是「下载为空」的主因。
const MAX_CONCURRENT = 3;
let activeDownloads = 0;
const downloadWaiters: Array<() => void> = [];
async function acquireSlot(): Promise<void> {
  if (activeDownloads < MAX_CONCURRENT) { activeDownloads++; return; }
  await new Promise<void>((res) => downloadWaiters.push(res));
  activeDownloads++;
}
function releaseSlot(): void {
  activeDownloads = Math.max(0, activeDownloads - 1);
  const next = downloadWaiters.shift();
  if (next) next();
}

// 同一消息去重（新消息+编辑事件可能重复触发）
const seenMessageIds = new Set<string>();
function markSeen(key: string): boolean {
  if (seenMessageIds.has(key)) return true;
  seenMessageIds.add(key);
  if (seenMessageIds.size > 2000) {
    for (const k of seenMessageIds) { seenMessageIds.delete(k); if (seenMessageIds.size <= 1000) break; }
  }
  return false;
}

// 已收录登记表：同 session 转发（如 shift 定向备份）不会给本 session
// 回送 UpdateNewMessage，监听收不到，只能靠历史扫描补收；登记表防重复保存。
const STATE_DIR = process.env.COLLECTBOT_STATE_DIR || path.join(process.cwd(), "assets", "collectbot");
const REGISTRY_FILE = path.join(STATE_DIR, "processed.json");
type Registry = Record<string, { dest: string; size: number; kind: string; at: string }>;
let registryCache: Registry | null = null;
let registryWrite: Promise<void> = Promise.resolve();
async function loadRegistry(): Promise<Registry> {
  if (registryCache) return registryCache;
  try {
    registryCache = JSON.parse(await fs.readFile(REGISTRY_FILE, "utf8")) as Registry;
  } catch { registryCache = {}; }
  return registryCache;
}
async function markProcessed(msgId: number, dest: string, size: number, kind: string): Promise<void> {
  const reg = await loadRegistry();
  reg[String(msgId)] = { dest, size, kind, at: new Date().toISOString() };
  registryWrite = registryWrite.then(async () => {
    await fs.mkdir(STATE_DIR, { recursive: true });
    const tmp = `${REGISTRY_FILE}.tmp`;
    await fs.writeFile(tmp, JSON.stringify(reg), "utf8");
    await fs.rename(tmp, REGISTRY_FILE);
  }).catch((e) => console.error("[collectbot] 登记表落盘失败:", e));
  await registryWrite;
}
export function classifyMedia(msg: any): "photo" | "video" | "document" | null {
  const media = msg?.media;
  if (!media) return null;
  if (media.photo) return "photo";
  const doc = media.document;
  if (!doc) return null;
  return String(doc.mimeType || "").startsWith("video/") ? "video" : "document";
}

/**
 * 原子预留目标路径：用 open(wx) 占位，同名不同文件自动加后缀，
 * 并发下绝不共用同一 dest（旧实现 access 检查后下载，竞态覆盖）。
 */
export async function reserveDest(dir: string, fileName: string, msgId: number): Promise<string> {
  const ext = path.posix.extname(fileName);
  const base = path.posix.basename(fileName, ext);
  const candidates = [
    fileName,
    `${base}_${msgId}${ext}`,
    `${base}_${msgId}_${Date.now()}${ext}`,
    `${base}_${msgId}_${randomBytes(3).toString("hex")}${ext}`,
  ];
  for (const name of candidates) {
    const dest = path.join(dir, name);
    try {
      const handle = await fs.open(dest, "wx");
      await handle.close();
      return dest;
    } catch (e: any) {
      if (e?.code !== "EEXIST") throw e;
    }
  }
  return path.join(dir, `${base}_${msgId}_${randomBytes(6).toString("hex")}${ext}`);
}

let botPeerCache: any = null;
async function resolveBotPeer(client: any): Promise<any> {
  if (botPeerCache) return botPeerCache;
  try { botPeerCache = await client.getEntity(BOT_ID); return botPeerCache; } catch {}
  const dialogs = await client.getDialogs({ limit: 500 });
  for (const d of dialogs || []) {
    if (String(d.id) === BOT_ID || String(d.entity?.id) === BOT_ID) {
      botPeerCache = d.entity;
      return botPeerCache;
    }
  }
  throw new Error(`无法解析收藏 bot 实体 ${BOT_ID}`);
}

class CollectBotPlugin extends Plugin {
  description = [
    "收藏 bot 接管（默认关闭，须在内置插件中手动启用）",
    ".collectscan [分钟] - 手动补扫最近 N 分钟（默认 180）",
    ".collectscan compare <源> - 对比诊断（只读）",
    "自动行为：监听收藏 bot 媒体、每 5 分钟补扫、启动补扫，经收件箱队列下载归类到 OpenList",
    "单文件上限 4GB；需环境变量 COLLECTBOT_BOT_ID 等配置，未配置时不动作",
  ].join("\n");
  listenMessageHandler = async (msg: Api.Message): Promise<void> => {
    const peer: any = msg.peerId as any;
    const peerId = String(peer?.userId ?? peer?.channelId ?? peer?.chatId ?? "");
    if (!BOT_ID || peerId !== BOT_ID || !msg.out || !msg.media) return;
    const kind = classifyMedia(msg);
    if (!kind) return;
    // durable inbox：先落盘入队再处理，成功才 ack；崩溃重启重放未 ack
    await enqueueWorkbench({
      lane: "inbox",
      kind: "collectbot-inbox",
      label: `收藏收录 ${kind} msg=${msg.id}`,
      payload: { msgId: Number(msg.id), peerId, mediaKind: kind, source: "listener", date: Number(msg.date || 0) },
      idempotencyKey: `collectbot:${peerId}:${msg.id}`,
      maxAttempts: 3,
    });
  };

  /** 收件箱处理：按消息 ID 重新取回消息下载保存，成功返回即 ack。 */
  handleInbox = async (task: WorkbenchTask): Promise<string> => {
    const msgId = Number(task.payload?.msgId || 0);
    const kind = String(task.payload?.mediaKind || "document");
    const reg = await loadRegistry();
    if (reg[String(msgId)]) return `已收录跳过 msg=${msgId}`;
    const client: any = await getGlobalClient();
    const peer = await resolveBotPeer(client);
    const fresh = await client.getMessages(peer, { ids: [msgId] });
    const msg = Array.isArray(fresh) ? fresh[0] : fresh;
    if (!msg?.media) throw new Error(`消息不存在或无媒体 msg=${msgId}`);
    await acquireSlot();
    try {
      const r = await this.saveMedia(msg, BOT_ID, { quiet: task.payload?.source !== "listener" });
      if (!r.ok) throw new Error(r.error || `保存失败 msg=${msgId}`);
      await markProcessed(msgId, r.dest, r.size, kind);
      return `已收录 ${r.dest} (${r.size}B)`;
    } finally { releaseSlot(); }
  };

  private saveMedia = async (msg: Api.Message, peerId: string, opts?: { quiet?: boolean }): Promise<{ ok: boolean; dest: string; size: number; kind: string; error?: string }> => {
    const doc: any = (msg.media as any).document;
    let fileName = "";
    for (const attr of doc?.attributes || [])
      if (attr.className === "DocumentAttributeFilename") fileName = attr.fileName;
    if (!fileName) {
      const mime = String(doc?.mimeType || ((msg.media as any).photo ? "image/jpeg" : ""));
      const ext0 = mime.startsWith("video/") ? ".mp4" : mime.startsWith("audio/") ? ".mp3" : mime.startsWith("image/") ? ".jpg" : "";
      // 带 msgId：同毫秒多张图片不再同名
      fileName = `file_${Date.now()}_${msg.id}${ext0}`;
    }
    fileName = path.posix.basename(fileName.replace(/\\/g, "/"));
    if (!fileName || fileName === "." || fileName === "..") fileName = `file_${Date.now()}_${msg.id}`;
    const ext = path.posix.extname(fileName).toLowerCase();
    const cat = CAT[ext] || "其他";
    const dir = path.join(BASE, cat);
    await fs.mkdir(dir, { recursive: true });
    const dest = await reserveDest(dir, fileName, Number(msg.id));
    const rel = path.relative(BASE, dest);
    const link = (process.env.COLLECTBOT_PUBLIC_BASE_URL || "https://example.com/") + rel.split(path.sep).map(encodeURIComponent).join("/");
    const client = await getGlobalClient();
    const total = Number(doc?.size ?? 0);
    const short = fileName.length > 40 ? fileName.slice(0, 40) + "…" : fileName;
    let noteId = 0;
    if (!opts?.quiet) try {
      const r = await botApi("sendMessage", {
        chat_id: OWNER, parse_mode: "HTML",
        text: `⏳ 下载中 0% · ${esc(short)}${total ? ` (${fmt(total)})` : ""}`,
      });
      noteId = r?.result?.message_id || 0;
    } catch {}
    let lastEdit = 0, lastPct = -1;
    const onProgress = async (downloaded: any, tot: any) => {
      const d = Number(downloaded?.toString?.() ?? downloaded ?? 0);
      const t = Number(tot?.toString?.() ?? tot ?? total ?? 0);
      if (!t || !noteId) return;
      const pct = Math.min(100, Math.floor(d / t * 100));
      const now = Date.now();
      if (pct === lastPct || now - lastEdit < 3000) return;
      lastPct = pct; lastEdit = now;
      try {
        await botApi("editMessageText", {
          chat_id: OWNER, message_id: noteId, parse_mode: "HTML",
          text: `⏳ 下载中 ${pct}% · ${esc(short)} (${fmt(d)} / ${fmt(t)})`,
        });
      } catch {}
    };
    const MAX_BYTES = 4 * 1024 * 1024 * 1024;
    // .part 唯一化：并发下载绝不共用临时文件
    const partDest = `${dest}.${msg.id}.${randomBytes(3).toString("hex")}.part`;
    const mediaKind = (msg.media as any).photo ? "photo" : String(doc?.mimeType || "document");
    try {
      if (total > MAX_BYTES) throw new Error(`文件过大 (${fmt(total)})，超过上限 4 GB，已跳过`);
      let media: any = msg.media;
      let lastError: any = null;
      let savedSize = 0;
      for (let attempt = 1; attempt <= 3; attempt++) {
        try {
          await fs.unlink(partDest).catch(() => {});
          await (client as any).downloadMedia(media, { outputFile: partDest, progressCallback: onProgress });
          const st = await fs.stat(partDest).catch(() => null);
          if (!st || st.size === 0) {
            throw new Error(`下载为空（attempt ${attempt}/3, media=${mediaKind}, expected=${total || "?"}, got=${st?.size ?? "无文件"}）`);
          }
          if (st.size > MAX_BYTES) {
            await fs.unlink(partDest).catch(() => {});
            throw new Error(`文件过大 (${fmt(st.size)})，超过上限 4 GB，已删除`);
          }
          savedSize = st.size;
          lastError = null;
          break;
        } catch (e: any) {
          lastError = e;
          console.error(
            `[collectbot] 下载失败 msg=${msg.id} file=${fileName} media=${mediaKind} attempt=${attempt}/3:`,
            e
          );
          if (attempt >= 3 || /文件过大/.test(String(e?.message || ""))) break;
          // 刷新消息拿新的 file reference 后退避重试
          await sleep(attempt * 2000);
          try {
            const fresh = await (client as any).getMessages(peerId, { ids: [msg.id] });
            const freshMsg = Array.isArray(fresh) ? fresh[0] : fresh;
            if (freshMsg?.media) {
              media = freshMsg.media;
              console.log(`[collectbot] 已刷新消息引用 msg=${msg.id}，重试下载`);
            }
          } catch (refreshError: any) {
            console.error(`[collectbot] 刷新消息引用失败 msg=${msg.id}:`, refreshError);
          }
        }
      }
      if (lastError) throw lastError;
      await fs.rename(partDest, dest);
      const text = `✅ <a href="${link}">${esc(cat + "/" + path.basename(dest))}</a> (${fmt(savedSize)})`;
      const edited = noteId ? await botApi("editMessageText", { chat_id: OWNER, message_id: noteId, parse_mode: "HTML", text }) : {};
      if (!edited?.ok) await botApi("sendMessage", { chat_id: OWNER, parse_mode: "HTML", text });
      console.log(`[collectbot] saved ${dest} ${savedSize} msg=${msg.id}`);
      return { ok: true, dest, size: savedSize, kind: classifyMedia(msg) || "document" };
    } catch (e: any) {
      await fs.unlink(partDest).catch(() => {});
      await fs.unlink(dest).catch(() => {}); // 清掉预留占位，不留空文件
      console.error(`[collectbot] 保存失败 msg=${msg.id} file=${fileName} media=${mediaKind}:`, e);
      const errText = `❌ 保存失败: ${esc(short)} · ${esc(String(e?.message || e))}`;
      const errEdited = noteId ? await botApi("editMessageText", { chat_id: OWNER, message_id: noteId, parse_mode: "HTML", text: errText }) : {};
      if (!errEdited?.ok && !opts?.quiet) await botApi("sendMessage", { chat_id: OWNER, parse_mode: "HTML", text: errText });
      return { ok: false, dest, size: 0, kind: classifyMedia(msg) || "document", error: String(e?.message || e) };
    }
  };

  private scanning = false;
  /** 扫描收藏 bot 会话历史，补收监听漏掉的媒体（同 session 转发不回送事件）。 */
  scanHistory = async (sinceMs: number, label: string) => {
    const stats = { scanned: 0, media: 0, photo: 0, video: 0, document: 0, skipped: 0, saved: 0, savedPhoto: 0, savedVideo: 0, savedDocument: 0, failed: [] as Array<{ id: number; kind: string; error: string }> };
    if (!BOT_ID || this.scanning) return stats;
    this.scanning = true;
    try {
      const client: any = await getGlobalClient();
      const reg = await loadRegistry();
      const found: any[] = [];
      const peer = await resolveBotPeer(client);
      // 单次大 limit 由库内部分页；手动 offsetId 分页实测只扫到 400 条会漏
      const batch: any[] = await client.getMessages(peer, { limit: 3000 });
      for (const m of batch || []) {
        const dateMs = Number(m.date || 0) * 1000;
        if (dateMs < sinceMs) continue;
        stats.scanned++;
        if (!m.out) continue;
        (stats as any).outTotal = ((stats as any).outTotal || 0) + 1;
        if (m.fwdFrom) (stats as any).outFwd = ((stats as any).outFwd || 0) + 1;
        const kind = classifyMedia(m);
        if (!kind) { (stats as any).outNonMedia = ((stats as any).outNonMedia || 0) + 1; const mc = String(m.media?.className || "none"); (stats as any).nonMediaKinds = (stats as any).nonMediaKinds || {}; (stats as any).nonMediaKinds[mc] = ((stats as any).nonMediaKinds[mc] || 0) + 1; }
        if (!kind) continue;
        stats.media++; (stats as any)[kind]++;
        found.push(m);
      }
      found.sort((a, b) => Number(a.id) - Number(b.id));
      const todo = found.filter((m) => !reg[String(m.id)]);
      stats.skipped = found.length - todo.length;
      console.log(`[collectbot] 历史扫描(${label}): 扫 ${stats.scanned} 条，媒体 ${stats.media}（photo ${stats.photo}/video ${stats.video}/document ${stats.document}，out总 ${(stats as any).outTotal || 0}/转发 ${(stats as any).outFwd || 0}/非媒体 ${(stats as any).outNonMedia || 0} ${JSON.stringify((stats as any).nonMediaKinds || {})}），已收录跳过 ${stats.skipped}，待补收 ${todo.length}`);
      for (const m of todo) {
        const kind = classifyMedia(m) || "document";
        await enqueueWorkbench({
          lane: "inbox",
          kind: "collectbot-inbox",
          label: `收藏补收 ${kind} msg=${m.id}`,
          payload: { msgId: Number(m.id), peerId: BOT_ID, mediaKind: kind, source: label, date: Number(m.date || 0) },
          idempotencyKey: `collectbot:${BOT_ID}:${m.id}`,
          maxAttempts: 3,
        });
        stats.saved++; // 此处计入队数，实际保存结果以工作台任务状态为准
        if (kind === "photo") stats.savedPhoto++;
        else if (kind === "video") stats.savedVideo++;
        else stats.savedDocument++;
      }
      console.log(`[collectbot] 历史扫描完成(${label}): 补收入队 ${stats.saved}（photo ${stats.savedPhoto}/video ${stats.savedVideo}/document ${stats.savedDocument}），跳过已收录 ${stats.skipped}，失败 ${stats.failed.length}`);
      return stats;
    } catch (e: any) {
      console.error(`[collectbot] 历史扫描失败(${label}):`, e);
      return stats;
    } finally {
      this.scanning = false;
    }
  };

  setup = async (): Promise<void> => {
    // 启动后补扫近 3 小时：覆盖停机/重启期间同 session 转发漏收的媒体
    setTimeout(() => { void this.scanHistory(Date.now() - 180 * 60 * 1000, "启动"); }, 10000);
    const cmp = process.env.COLLECTBOT_COMPARE;
    if (cmp) setTimeout(() => {
      void this.cmdHandlers.collectscan({ text: `.collectscan compare ${cmp}`, edit: async () => undefined } as any)
        .catch((e) => console.error("[collectbot] 对比诊断失败:", e));
    }, 15000);
  };

  cronTasks = {
    collectbot_scan: {
      cron: "0 */5 * * * *",
      description: "每 5 分钟扫描收藏 bot 最近 20 分钟历史，补收同 session 转发漏掉的媒体",
      handler: async () => { await this.scanHistory(Date.now() - 20 * 60 * 1000, "定时"); },
    },
  };

  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    collectscan: async (msg) => {
      const parts = (msg.text || "").trim().split(/\s+/);
      if (parts[1] === "compare" && parts[2]) {
        const client: any = await getGlobalClient();
        const mediaKey = (m: any) => {
          const d = m.media?.document; const ph = m.media?.photo;
          return d ? `doc:${d.id}` : ph ? `photo:${ph.id}` : null;
        };
        const botPeer = await resolveBotPeer(client);
        const botMsgs: any[] = await client.getMessages(botPeer, { limit: 3000 });
        const botKeys = new Set(botMsgs.map(mediaKey).filter(Boolean));
        const srcPeer = await client.getEntity(parts[2]);
        let srcMsgs: any[] = await client.getMessages(srcPeer, { limit: 3000 });
        try {
          const shiftData = JSON.parse(await fs.readFile(path.join(process.cwd(), "assets", "shift", "shift_v2.jsonl"), "utf8"));
          const tasks = Object.values(shiftData.backups || {}) as any[];
          const task = tasks.filter((t) => t.sourceLabel === parts[2]).sort((a, b) => String(b.createdAt).localeCompare(String(a.createdAt)))[0];
          if (task?.pendingIds?.length) {
            srcMsgs = await client.getMessages(srcPeer, { ids: task.pendingIds });
            console.log(`[collectbot] 对比按 shift 任务 ${task.id} pendingIds ${task.pendingIds.length} 条取源消息，实际取回 ${srcMsgs.length} 条`);
          }
        } catch (e) { console.error("[collectbot] 对比读取 shift 任务失败:", e); }
        const srcMedia = srcMsgs.filter((m: any) => classifyMedia(m));
        const missing = srcMedia.filter((m: any) => !botKeys.has(mediaKey(m)));
        const classCounts: Record<string, number> = {};
        for (const m of srcMsgs) { const c = String(m.media?.className || "none"); classCounts[c] = (classCounts[c] || 0) + 1; }
        console.log(`[collectbot] 对比源消息 media 类型分布: ${JSON.stringify(classCounts)}，classifyMedia 计数 photo=${srcMedia.filter((m: any) => classifyMedia(m) === "photo").length} video=${srcMedia.filter((m: any) => classifyMedia(m) === "video").length} document=${srcMedia.filter((m: any) => classifyMedia(m) === "document").length}`);
        console.log(`[collectbot] 对比 ${parts[2]}: 源媒体 ${srcMedia.length}，bot 已有 ${srcMedia.length - missing.length}，缺 ${missing.length}: ` +
          missing.map((m: any) => `${m.id}:${classifyMedia(m)}:${m.media?.document?.mimeType || m.media?.className}`).join(", "));
        await msg.edit({ text: `对比 ${parts[2]}：源媒体 ${srcMedia.length}，缺 ${missing.length} 条，明细见日志`, parseMode: "html" }).catch(() => undefined);
        return;
      }
      const arg = Number(parts[1] || 180);
      const minutes = Number.isFinite(arg) && arg > 0 ? Math.min(arg, 60 * 24 * 30) : 180;
      await msg.edit({ text: `⏳ 扫描收藏 bot 最近 ${minutes} 分钟历史补收媒体…`, parseMode: "html" }).catch(() => undefined);
      const stats = await this.scanHistory(Date.now() - minutes * 60 * 1000, "手动");
      await msg.edit({
        text: `✅ 补收入队 ${stats.saved} 条（媒体 ${stats.media}：photo ${stats.photo}/video ${stats.video}，已收录跳过 ${stats.skipped}），收件箱队列处理中，面板工作台可看进度/死信`,
        parseMode: "html",
      }).catch(() => undefined);
    },
  };
}
const collectBotPlugin = new CollectBotPlugin();
registerWorkbenchHandler("collectbot-inbox", (task) => collectBotPlugin.handleInbox(task));
export default collectBotPlugin;
