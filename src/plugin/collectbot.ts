import { Plugin } from "@utils/pluginBase";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import * as fs from "fs/promises";
import * as path from "path";
import { randomBytes } from "crypto";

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

class CollectBotPlugin extends Plugin {
  description = "收藏bot接管（无命令，自动监听）：转发/发送到收藏 bot 的媒体（文档/图片）用 MTProto 下载、按扩展名归类到 OpenList 目录，一条消息编辑下载进度，完成后给出链接；单文件上限 4GB。需环境变量 COLLECTBOT_BOT_ID 等配置，未配置时不动作。";
  cmdHandlers = {};
  listenMessageHandler = async (msg: Api.Message): Promise<void> => {
    const peer: any = msg.peerId as any;
    const peerId = String(peer?.userId ?? peer?.channelId ?? peer?.chatId ?? "");
    if (!BOT_ID || peerId !== BOT_ID || !msg.out || !msg.media) return;
    if (!(msg.media as any).document && !(msg.media as any).photo) return;
    if (markSeen(`${peerId}:${msg.id}`)) {
      console.log(`[collectbot] 跳过重复消息 msg=${msg.id}`);
      return;
    }
    await acquireSlot();
    try {
      await this.saveMedia(msg, peerId);
    } finally {
      releaseSlot();
    }
  };

  private saveMedia = async (msg: Api.Message, peerId: string): Promise<void> => {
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
    try {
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
    } catch (e: any) {
      await fs.unlink(partDest).catch(() => {});
      await fs.unlink(dest).catch(() => {}); // 清掉预留占位，不留空文件
      console.error(`[collectbot] 保存失败 msg=${msg.id} file=${fileName} media=${mediaKind}:`, e);
      const errText = `❌ 保存失败: ${esc(short)} · ${esc(String(e?.message || e))}`;
      const errEdited = noteId ? await botApi("editMessageText", { chat_id: OWNER, message_id: noteId, parse_mode: "HTML", text: errText }) : {};
      if (!errEdited?.ok) await botApi("sendMessage", { chat_id: OWNER, parse_mode: "HTML", text: errText });
    }
  };
}
export default new CollectBotPlugin();
