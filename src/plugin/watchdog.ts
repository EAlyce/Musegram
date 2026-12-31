import { Plugin } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import { openStore } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import { htmlEscape } from "@utils/htmlEscape";
import path from "path";
import fs from "fs";
import { randomBytes } from "crypto";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0] || ".";

interface WatchdogConfig {
  enabled: boolean;
  email: string;
  ntfyTopic: string;
  heartbeatUrl: string;
  heartbeatIntervalMin: number;
}

const DEFAULT_CONFIG: WatchdogConfig = {
  enabled: false,
  email: "",
  ntfyTopic: "",
  heartbeatUrl: "",
  heartbeatIntervalMin: 5,
};
const dir = createDirectoryInAssets("watchdog");
if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
const configPath = path.join(dir, "watchdog_config.json");

let db: { data: WatchdogConfig; write(): Promise<void> } | null = null;
let dbReady: Promise<void> | null = null;
function ensureDb(): Promise<void> {
  if (!dbReady) {
    dbReady = (async () => {
      db = (await openStore(configPath, { ...DEFAULT_CONFIG })) as any;
      db!.data = { ...DEFAULT_CONFIG, ...db!.data };
      console.log("[watchdog] config ready", JSON.stringify({ enabled: db!.data.enabled, email: db!.data.email ? "***" : "", ntfy: !!db!.data.ntfyTopic, heartbeat: !!db!.data.heartbeatUrl }));
      restartHeartbeatTimer(true);
    })();
  }
  return dbReady;
}
void ensureDb();

async function save() { await ensureDb(); await db!.write(); }
function cfg(): WatchdogConfig { return db?.data ?? { ...DEFAULT_CONFIG }; }

function maskEmail(email: string): string {
  return email ? email.replace(/^(.{1,2})[^@]*(@.*)$/, "$1***$2") : "";
}
function maskTopic(topic: string): string {
  if (!topic) return "";
  return topic.length <= 8 ? "***" : `${topic.slice(0, 4)}***${topic.slice(-2)}`;
}
function maskUrl(url: string): string {
  try {
    const u = new URL(url);
    return `${u.protocol}//${u.host}/***`;
  } catch {
    return "***";
  }
}
let selfUserId: string | null = null;
async function isSavedMessages(msg: Api.Message): Promise<boolean> {
  try {
    if (!selfUserId) {
      const client: any = msg.client || (await getGlobalClient());
      const me = await client.getMe();
      selfUserId = me.id.toString();
    }
    const peer: any = msg.peerId;
    const peerUserId =
      peer && typeof peer === "object" && "userId" in peer
        ? peer.userId?.toString()
        : null;
    const chatId = msg.chatId ? msg.chatId.toString() : null;
    return peerUserId === selfUserId || chatId === selfUserId;
  } catch {
    return false;
  }
}
let heartbeatTimer: ReturnType<typeof setInterval> | null = null;
let lastHeartbeat = 0;
let lastHeartbeatOk: boolean | null = null;
async function pingHeartbeat(): Promise<boolean> {
  await ensureDb();
  const url = cfg().heartbeatUrl;
  if (!url) return false;
  try {
    const res = await fetch(url, {
      method: "GET",
      signal: AbortSignal.timeout(15000),
    });
    lastHeartbeat = Date.now();
    lastHeartbeatOk = res.ok;
    console.log(`[watchdog] heartbeat -> ${res.status}`);
    return res.ok;
  } catch (e) {
    lastHeartbeat = Date.now();
    lastHeartbeatOk = false;
    console.error(
      "[watchdog] heartbeat failed",
      e instanceof Error ? e.name : "unknown",
    );
    return false;
  }
}
function restartHeartbeatTimer(pingNow = false): void {
  if (heartbeatTimer) {
    clearInterval(heartbeatTimer);
    heartbeatTimer = null;
  }
  const c = cfg();
  if (!c.heartbeatUrl) return;
  const mins = Math.min(
    60,
    Math.max(1, Math.floor(c.heartbeatIntervalMin) || 5),
  );
  heartbeatTimer = setInterval(() => {
    void pingHeartbeat();
  }, mins * 60_000);
  heartbeatTimer.unref?.();
  if (pingNow) void pingHeartbeat();
}

// ---- 公益推送通道 ----
// 邮件: FormSubmit (formsubmit.co) 零注册公益转发。首次使用该邮箱会收到一封激活确认邮件，点确认后后续告警直达收件箱。
// ntfy: ntfy.sh 公共实例，topic 即频道，装 ntfy App 订阅同一 topic 即可收推送。
async function sendEmail(email: string, subject: string, body: string): Promise<boolean> {
  try {
    const res = await fetch(`https://formsubmit.co/ajax/${encodeURIComponent(email)}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Accept: "application/json", Origin: "https://github.com", Referer: "https://github.com/EAlyce/Musegram" },
      body: JSON.stringify({ _subject: subject, _template: "box", message: body, _captcha: "false" }),
      signal: AbortSignal.timeout(20000),
    });
    const text = await res.text();
    console.log(`[watchdog] email -> ${res.status} ${text.slice(0, 200)}`);
    return res.ok;
  } catch (e) {
    console.error("[watchdog] email failed", e);
    return false;
  }
}

async function sendNtfy(topic: string, title: string, body: string): Promise<boolean> {
  try {
    const res = await fetch("https://ntfy.sh/", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ topic, title, message: body, priority: 4, tags: ["warning"] }),
      signal: AbortSignal.timeout(20000),
    });
    console.log(`[watchdog] ntfy -> ${res.status}`);
    return res.ok;
  } catch (e) {
    console.error("[watchdog] ntfy failed", e);
    return false;
  }
}

async function notify(subject: string, body: string): Promise<string[]> {
  const c = cfg();
  const results: string[] = [];
  if (c.email) results.push(`邮件${(await sendEmail(c.email, subject, body)) ? "✅" : "❌"}`);
  if (c.ntfyTopic) results.push(`ntfy${(await sendNtfy(c.ntfyTopic, subject, body)) ? "✅" : "❌"}`);
  return results;
}

// ---- 探活状态机 ----
let failStreak = 0;
let downSince: number | null = null;
let lastCheck = 0;
const FAIL_THRESHOLD = 3; // 5 分钟一次，连续 3 次失败（约 15 分钟）判定掉线

async function probe() {
  await ensureDb();
  const c = cfg();
  if (!c.enabled) return;
  lastCheck = Date.now();
  try {
    const client = await getGlobalClient();
    await client.getMe();
    if (downSince !== null) {
      const mins = Math.round((Date.now() - downSince) / 60000);
      downSince = null;
      failStreak = 0;
      console.log("[watchdog] recovered");
      await notify("✅ Musegram 已恢复在线", `Musegram 已恢复在线。\n掉线时长约 ${mins} 分钟。\n恢复时间：${new Date().toLocaleString("zh-CN", { timeZone: "Asia/Shanghai" })}`);
    } else {
      failStreak = 0;
    }
  } catch (e) {
    failStreak++;
    console.warn(`[watchdog] probe failed ${failStreak}/${FAIL_THRESHOLD}`, e);
    if (failStreak >= FAIL_THRESHOLD && downSince === null) {
      downSince = Date.now();
      await notify("⚠️ Musegram 掉线告警", `Musegram 探活连续失败 ${failStreak} 次，可能已掉线（session 失效/网络中断/进程异常）。\n时间：${new Date().toLocaleString("zh-CN", { timeZone: "Asia/Shanghai" })}\n请检查服务器上 Musegram 进程与登录状态。`);
    }
  }
}

const help_text = `<b>🐕 掉线看门狗</b>

每 5 分钟探活一次，连续 3 次失败判定掉线，通过公益推送通道告警（邮件 + ntfy），恢复后通知一次，同一故障不重复刷。另可设置外部心跳 URL 定时 GET ping（healthchecks.io/Uptime Kuma push），进程停了由外部服务先发现；未配置不启用。设置类命令只能在收藏夹（Saved Messages）执行，回显打码。

<b>命令（扁平，一条一条复制）：</b>
<code>${mainPrefix}watchdog</code> - 查看状态
<code>${mainPrefix}watchdog on</code> - 开启看门狗
<code>${mainPrefix}watchdog off</code> - 关闭看门狗
<code>${mainPrefix}watchdog email 你的邮箱</code> - 设置告警邮箱（仅收藏夹执行，设置即自动开启看门狗）
<code>${mainPrefix}watchdog ntfy gen</code> - 随机生成 ntfy topic 并设置（仅收藏夹执行，完整 topic 单独发到收藏夹）
<code>${mainPrefix}watchdog ntfy 随机topic串</code> - 设置 ntfy 推送频道（仅收藏夹执行，设置即自动开启看门狗）
<code>${mainPrefix}watchdog heartbeat 心跳URL [间隔分钟]</code> - 设置外部心跳定时 GET ping（仅收藏夹执行，间隔 1-60 分钟默认 5，独立于探活开关）
<code>${mainPrefix}watchdog heartbeat off</code> - 关闭外部心跳
<code>${mainPrefix}watchdog test</code> - 发一条测试通知

<b>邮件怎么收：</b>填邮箱即可，零注册。首次会收到 formsubmit.co 的激活确认邮件，点确认后告警邮件直达收件箱（转发 QQ 邮箱也行）。
<b>ntfy 怎么收：</b>手机装 ntfy App，订阅 topic（用 <code>${mainPrefix}watchdog ntfy gen</code> 随机生成长串，别人猜不到），掉线推送到手机。`;

class WatchdogPlugin extends Plugin {
  cleanup(): void {
    if (heartbeatTimer) {
      clearInterval(heartbeatTimer);
      heartbeatTimer = null;
    }
  }
  description = help_text;
  cronTasks = {
    watchdog: {
      cron: "0 */5 * * * *",
      description: help_text,
      handler: async () => { await probe(); },
    },
  };
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    watchdog: async (msg) => {
      await ensureDb();
      const parts = (msg.text || "").trim().split(/\s+/).slice(1);
      const sub = (parts[0] || "").toLowerCase();
      const arg = parts[1] || "";
      const edit = async (text: string) => { await msg.edit({ text, parseMode: "html" }); };
      const c = cfg();
      if (
        ["on", "off", "email", "ntfy", "heartbeat"].includes(sub) &&
        !(await isSavedMessages(msg))
      ) {
        await edit(
          "🔒 设置命令只能在收藏夹（Saved Messages）执行，请到收藏夹再发这条命令。",
        );
        return;
      }
      if (sub === "on") { c.enabled = true; await save(); await edit(`✅ 看门狗已开启（每 5 分钟探活）${!c.email && !c.ntfyTopic ? "\n⚠️ 尚未设置邮箱或 ntfy topic，告警无处发送，先设置通道" : ""}`); return; }
      if (sub === "off") { c.enabled = false; await save(); await edit("❌ 看门狗已关闭"); return; }
      if (sub === "email") {
        if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(arg)) { await edit(`用法：<code>${mainPrefix}watchdog email 你的邮箱</code>`); return; }
        c.email = arg; c.enabled = true; await save();
        await edit(`✅ 告警邮箱已设置：${htmlEscape(maskEmail(arg))}\n首次会收到 formsubmit.co 激活确认邮件，点确认后生效。发 <code>${mainPrefix}watchdog test</code> 验证。`);
        return;
      }
      if (sub === "ntfy") {
        if (arg.toLowerCase() === "gen") {
          const topic = `musegram-${randomBytes(24).toString("base64url")}`;
          c.ntfyTopic = topic; c.enabled = true; await save();
          try {
            await msg.client?.sendMessage("me", {
              message: `ntfy topic（完整，请在 ntfy App 订阅后妥善保存）：\n<code>${htmlEscape(topic)}</code>`,
              parseMode: "html",
            });
          } catch {}
          await edit(`✅ ntfy topic 已随机生成并设置：<code>${htmlEscape(maskTopic(topic))}</code>\n完整 topic 已单独发到收藏夹，手机装 ntfy App 订阅它即可收推送。`);
          return;
        }
        if (!/^[A-Za-z0-9_-]{6,64}$/.test(arg)) { await edit(`用法：<code>${mainPrefix}watchdog ntfy gen</code> 随机生成，或 <code>${mainPrefix}watchdog ntfy 随机topic串</code>（6-64 位字母数字，用随机长串）`); return; }
        c.ntfyTopic = arg; c.enabled = true; await save();
        await edit(`✅ ntfy topic 已设置：<code>${htmlEscape(maskTopic(arg))}</code>\n手机装 ntfy App 订阅此 topic 即可收推送。`);
        return;
      }
      if (sub === "heartbeat") {
        if (arg.toLowerCase() === "off" || arg.toLowerCase() === "clear") {
          c.heartbeatUrl = ""; await save(); restartHeartbeatTimer();
          await edit("❌ 外部心跳已关闭");
          return;
        }
        let parsed: URL | null = null;
        try { parsed = new URL(arg); } catch {}
        if (!parsed || (parsed.protocol !== "https:" && parsed.protocol !== "http:")) {
          await edit(`用法：<code>${mainPrefix}watchdog heartbeat 心跳URL [间隔分钟]</code>（healthchecks.io/Uptime Kuma push 地址，间隔 1-60 分钟默认 5）`);
          return;
        }
        const minsRaw = parts[2] ? Number(parts[2]) : 5;
        if (!Number.isFinite(minsRaw) || minsRaw < 1 || minsRaw > 60) {
          await edit("间隔须为 1-60 分钟");
          return;
        }
        c.heartbeatUrl = arg;
        c.heartbeatIntervalMin = Math.floor(minsRaw);
        await save();
        restartHeartbeatTimer();
        const ok = await pingHeartbeat();
        await edit(`✅ 外部心跳已设置：<code>${htmlEscape(maskUrl(arg))}</code>，每 ${c.heartbeatIntervalMin} 分钟 GET ping 一次（独立于探活开关）\n首次 ping：${ok ? "✅ 成功" : "❌ 失败，请检查 URL"}`);
        return;
      }
      if (sub === "test") {
        if (!c.email && !c.ntfyTopic) { await edit("还没设置邮箱或 ntfy topic，先设置再测试。"); return; }
        const r = await notify("🐕 Musegram 看门狗测试通知", `这是一条测试通知，收到说明推送通道正常。\n时间：${new Date().toLocaleString("zh-CN", { timeZone: "Asia/Shanghai" })}`);
        await edit(`测试通知已发：${r.join("、")}`);
        return;
      }
      if (sub) {
        await edit(`❌ 未知子命令: <code>${htmlEscape(sub)}</code>\n\n${help_text}`);
        return;
      }
      const maskedEmail = maskEmail(c.email);
      const heartbeatText = c.heartbeatUrl
        ? `${htmlEscape(maskUrl(c.heartbeatUrl))}（每 ${Math.min(60, Math.max(1, Math.floor(c.heartbeatIntervalMin) || 5))} 分钟，上次 ping：${lastHeartbeat ? `${new Date(lastHeartbeat).toLocaleString("zh-CN", { timeZone: "Asia/Shanghai" })} ${lastHeartbeatOk ? "✅" : "❌"}` : "暂无"}）`
        : "未设置";
      await edit(`<b>🐕 看门狗状态</b>\n开关：${c.enabled ? "✅ 开" : "❌ 关"}\n邮箱：${maskedEmail ? htmlEscape(maskedEmail) : "未设置"}\nntfy：${c.ntfyTopic ? htmlEscape(maskTopic(c.ntfyTopic)) : "未设置"}\n外部心跳：${heartbeatText}\n状态：${downSince ? "⚠️ 掉线中" : "✅ 在线"}\n上次探活：${lastCheck ? new Date(lastCheck).toLocaleString("zh-CN", { timeZone: "Asia/Shanghai" }) : "暂无"}${c.enabled && !c.email && !c.ntfyTopic ? "\n⚠️ 已开启但未设置告警通道，告警无处发送" : ""}\n\n${help_text}`);
    },
  };
}

export default new WatchdogPlugin();
