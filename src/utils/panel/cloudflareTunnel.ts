/**
 * Musegram Panel — Cloudflare Tunnel (cloudflared) manager.
 * Auto-starts cloudflared, captures the trycloudflare.com URL.
 * Auto-downloads cloudflared binary if not present.
 * Auto-restarts on unexpected exit with exponential backoff.
 */

import { spawn, ChildProcess } from "child_process";
import fs from "fs";
import path from "path";
import crypto from "crypto";
import { logger } from "@utils/logger";
import { readPanelConfig } from "./configStore";

let tunnelProc: ChildProcess | null = null;
let capturedUrl: string | null = null;
let urlResolve: ((url: string) => void) | null = null;
let starting = false;
let intentionalStop = false;
let restartAttempts = 0;
let restartTimeout: NodeJS.Timeout | null = null;
let urlListener: ((url: string, kind: TunnelKind) => void) | null = null;
type TunnelKind = "cloudflare" | "fallback";
let activeKind: TunnelKind | null = null;
let healthTimer: NodeJS.Timeout | null = null;
let healthFailures = 0;
let rebuilding = false;
let suppressExitRestart = false;
let lastHealthOkAt = 0;
const HEALTH_INTERVAL_MS = 60000;
const HEALTH_TIMEOUT_MS = 10000;
const HEALTH_FAIL_THRESHOLD = 2;

export function setTunnelUrlListener(fn: ((url: string, kind: TunnelKind) => void) | null): void {
  urlListener = fn;
}
const MAX_RESTART_ATTEMPTS = 10;
// 429 防限流：分钟级指数退避 1/2/4/8/16/30 分钟封顶，状态落盘，
// 进程重启后不立即重打 Cloudflare。
const BASE_RESTART_DELAY_MS = 60000;
const MAX_RESTART_DELAY_MS = 1800000; // 30 minutes
const STATE_FILE = path.join(process.cwd(), "assets", "panel", "tunnel-state.json");
let rateLimitedUntil = 0;
let lastPort = 8787;
function loadState(): void { try { const j=JSON.parse(fs.readFileSync(STATE_FILE,"utf-8")); rateLimitedUntil=j.rateLimitedUntil||0; restartAttempts=j.attempts||0; } catch {} }
function saveState(): void { try { fs.mkdirSync(path.dirname(STATE_FILE),{recursive:true}); fs.writeFileSync(STATE_FILE, JSON.stringify({rateLimitedUntil,attempts:restartAttempts})); } catch {} }
loadState();

const ASSETS_DIR = path.join(process.cwd(), "assets", "panel", "cloudflared");
const BINARY_PATH = path.join(ASSETS_DIR, "cloudflared");
const VERSION_FILE = path.join(ASSETS_DIR, "version.txt");
const CLOUDFLARED_VERSION = "2026.12.2";
const CLOUDFLARED_SHA256: Record<string, string> = {
  amd64: "758796d8fdea3c095a6899865e50a7a80b99d12d63a6e0e881ac14dcb1da51c2",
  arm64: "4dcab96c353485a9b7f3919c2762f2875560553469460c821a696b6f16e2d947",
};
function cloudflaredSpec(): { url: string; sha256: string } {
  const arch = process.arch === "x64" ? "amd64" : process.arch === "arm64" ? "arm64" : "";
  const sha256 = CLOUDFLARED_SHA256[arch];
  if (!arch || !sha256) {
    throw new Error(`cloudflared pinned build unavailable for arch ${process.arch}`);
  }
  return {
    url: `https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED_VERSION}/cloudflared-linux-${arch}`,
    sha256,
  };
}
function sha256FileSync(file: string): string {
  return crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}
async function fallbackTunnelEnabled(): Promise<boolean> {
  try {
    return (await readPanelConfig()).fallbackTunnelEnabled === true;
  } catch {
    return false;
  }
}

/**
 * Kill orphaned cloudflared tunnel processes from previous bot instances.
 * When the bot is OOM-killed or crashes, child cloudflared processes are
 * left running indefinitely, accumulating memory. This scans for any
 * cloudflared process spawned from our assets directory and kills it.
 */
function killOrphanedCloudflared(): void {
  try {
    const { execFileSync } = require("child_process");
    // pgrep matches full command line; our cloudflared is invoked as
    // "<assets>/panel/cloudflared/cloudflared tunnel --url http://localhost:..."
    let pids: string[] = [];
    try {
      const out = execFileSync("pgrep", ["-f", `${BINARY_PATH} tunnel`], {
        encoding: "utf-8",
        stdio: ["pipe", "pipe", "pipe"],
      }).trim();
      if (out) pids = out.split("\n").filter(Boolean);
    } catch {
      // pgrep returns non-zero when no matches — that's fine
      return;
    }
    const ownPid = process.pid;
    for (const pidStr of pids) {
      const pid = parseInt(pidStr, 10);
      if (pid && pid !== ownPid) {
        try {
          process.kill(pid, "SIGTERM");
          logger.info(`[panel-tunnel] killed orphaned cloudflared PID: ${pid}`);
        } catch {
          // Process may have already exited
        }
      }
    }
  } catch {
    // Non-fatal — best-effort cleanup
  }
}

function ensureAssetsDir(): void {
  if (!fs.existsSync(ASSETS_DIR)) {
    fs.mkdirSync(ASSETS_DIR, { recursive: true });
  }
}

async function downloadCloudflared(): Promise<string> {
  const spec = cloudflaredSpec();
  ensureAssetsDir();
  const tmpPath = BINARY_PATH + ".tmp";

  logger.info("[panel-tunnel] downloading cloudflared...");

  return new Promise((resolve, reject) => {
    const https = require("https");

    function doRequest(url: string, file: fs.WriteStream) {
      https.get(url, (res: any) => {
        // Follow redirects (301, 302, 303, 307, 308)
        if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
          logger.debug(`[panel-tunnel] redirect to: ${res.headers.location}`);
          file.close();
          // Create new file stream for the redirected request
          const newFile = fs.createWriteStream(tmpPath);
          doRequest(res.headers.location, newFile);
          return;
        }
        if (res.statusCode !== 200) {
          file.close();
          fs.unlinkSync(tmpPath);
          reject(new Error(`HTTP ${res.statusCode}`));
          return;
        }

        let downloaded = 0;
        res.on("data", (chunk: Buffer) => {
          downloaded += chunk.length;
        });

        res.pipe(file);

        file.on("finish", () => {
          file.close();
          if (downloaded < 1_000_000) { // cloudflared should be ~8MB
            fs.unlinkSync(tmpPath);
            reject(new Error(`Downloaded file too small: ${downloaded} bytes`));
            return;
          }
          finishDownload(tmpPath, resolve, reject);
        });
      }).on("error", (e: Error) => {
        file.close();
        if (fs.existsSync(tmpPath)) fs.unlinkSync(tmpPath);
        reject(e);
      });
    }

    const file = fs.createWriteStream(tmpPath);
    doRequest(spec.url, file);
  });
}

function finishDownload(tmpPath: string, resolve: (v: string) => void, reject: (e: Error) => void): void {
  try {
    const actual = sha256FileSync(tmpPath);
    if (actual !== cloudflaredSpec().sha256) {
      fs.unlinkSync(tmpPath);
      reject(new Error(`cloudflared ${CLOUDFLARED_VERSION} sha256 mismatch`));
      return;
    }
  } catch (e) {
    try { fs.unlinkSync(tmpPath); } catch {}
    reject(e instanceof Error ? e : new Error(String(e)));
    return;
  }
  fs.chmodSync(tmpPath, 0o755);
  fs.renameSync(tmpPath, BINARY_PATH);
  fs.writeFileSync(VERSION_FILE, CLOUDFLARED_VERSION);
  logger.info(`[panel-tunnel] cloudflared ${CLOUDFLARED_VERSION} downloaded, sha256 verified`);
  resolve(BINARY_PATH);
}

function getCloudflaredPath(): string {
  if (!fs.existsSync(BINARY_PATH)) return "";
  try {
    if (sha256FileSync(BINARY_PATH) !== cloudflaredSpec().sha256) return "";
    const { execFileSync } = require("child_process");
    execFileSync(BINARY_PATH, ["version"], { stdio: "ignore" });
    return BINARY_PATH;
  } catch {
    return "";
  }
}

async function ensureCloudflared(): Promise<string> {
  const existing = getCloudflaredPath();
  if (existing) return existing;

  logger.info("[panel-tunnel] cloudflared not found, auto-downloading...");
  return downloadCloudflared();
}

function scheduleRestart(port: number, rateLimited = false): void {
  if (restartTimeout) clearTimeout(restartTimeout);
  restartAttempts++;
  // 429：分钟级指数退避 1/2/4/8/16/30 封顶并落盘，不刷 Cloudflare。
  // 普通崩溃/探活失效：5 秒起短退避封顶 60 秒，无次数上限，守护到底。
  const delay = rateLimited
    ? Math.min(BASE_RESTART_DELAY_MS * Math.pow(2, restartAttempts - 1), MAX_RESTART_DELAY_MS) + Math.floor(Math.random() * 15000)
    : Math.min(5000 * Math.pow(2, Math.min(restartAttempts - 1, 4)), 60000);
  if (rateLimited) { rateLimitedUntil = Date.now() + delay; saveState(); }
  logger.info(`[panel-tunnel] Scheduling restart attempt ${restartAttempts} in ${delay}ms${rateLimited ? " (429 cooldown)" : ""}`);
  restartTimeout = setTimeout(() => {
    restartTimeout = null;
    if (!intentionalStop) {
      startTunnel(port).catch((err) => logger.error("[panel-tunnel] Auto-restart failed:", err));
    }
  }, delay);
  restartTimeout.unref?.();
}

function probeTunnelHealth(url: string): Promise<boolean> {
  return new Promise((resolve) => {
    try {
      const https = require("https");
      const req = https.get(`${url}/api/health`, { timeout: HEALTH_TIMEOUT_MS }, (res: any) => {
        let body = "";
        res.on("data", (c: Buffer) => { body += c.toString(); });
        res.on("end", () => resolve(res.statusCode === 200 && body.includes("\"ok\":true")));
      });
      req.on("timeout", () => { req.destroy(); resolve(false); });
      req.on("error", () => resolve(false));
    } catch { resolve(false); }
  });
}

function startHealthMonitor(): void {
  if (healthTimer) return;
  healthTimer = setInterval(() => {
    void (async () => {
      if (intentionalStop || rebuilding || starting) return;
      const url = capturedUrl;
      if (!url || !tunnelProc || tunnelProc.killed) return;
      const ok = await probeTunnelHealth(url);
      if (intentionalStop || capturedUrl !== url) return;
      if (ok) {
        if (healthFailures > 0) logger.info("[panel-tunnel] health probe recovered");
        healthFailures = 0;
        lastHealthOkAt = Date.now();
        restartAttempts = 0;
        return;
      }
      healthFailures++;
      logger.warn(`[panel-tunnel] health probe failed (${healthFailures}/${HEALTH_FAIL_THRESHOLD}) kind=${activeKind} url=${url}`);
      if (healthFailures < HEALTH_FAIL_THRESHOLD) return;
      healthFailures = 0;
      rebuilding = true;
      const failedKind = activeKind;
      logger.warn(`[panel-tunnel] tunnel unhealthy, rebuilding (failed=${failedKind})`);
      suppressExitRestart = true;
      try { tunnelProc?.kill("SIGTERM"); } catch { /* ignore */ }
      tunnelProc = null;
      capturedUrl = null;
      activeKind = null;
      suppressExitRestart = false;
      try {
        if (failedKind === "cloudflare" && (await fallbackTunnelEnabled())) await startFallbackTunnel(lastPort);
        else await startTunnel(lastPort);
      } catch (e) {
        logger.warn(`[panel-tunnel] rebuild failed: ${e instanceof Error ? e.message : String(e)}`);
        scheduleRestart(lastPort);
      } finally {
        rebuilding = false;
      }
    })();
  }, HEALTH_INTERVAL_MS);
  healthTimer.unref?.();
}

export async function startTunnel(port: number): Promise<string> {
  if (starting) {
    // Wait for existing start to complete
    return new Promise((resolve) => {
      const check = () => {
        if (capturedUrl) {
          resolve(capturedUrl);
        } else {
          setTimeout(check, 500);
        }
      };
      check();
    });
  }

  // If already running with URL, return it
  if (capturedUrl && tunnelProc && !tunnelProc.killed) {
    return capturedUrl;
  }

  starting = true;
  intentionalStop = false;
  lastPort = port;
  killOrphanedCloudflared();
  if (Date.now() < rateLimitedUntil) {
    if (await fallbackTunnelEnabled()) {
      logger.warn(`[panel-tunnel] cloudflare cooling down until ${new Date(rateLimitedUntil).toISOString()}, fallback tunnel enabled by owner, switching`);
      try { const u = await startFallbackTunnel(port); starting=false; startHealthMonitor(); return u; }
      catch (e) { starting=false; scheduleRestart(port, true); throw e; }
    }
    starting = false;
    if (!restartTimeout) {
      restartTimeout = setTimeout(() => {
        restartTimeout = null;
        if (!intentionalStop) {
          startTunnel(port).catch((err) => logger.error("[panel-tunnel] Auto-restart failed:", err));
        }
      }, Math.max(1000, rateLimitedUntil - Date.now()));
      restartTimeout.unref?.();
    }
    throw new Error(`cloudflare cooling down until ${new Date(rateLimitedUntil).toISOString()}; fallback tunnel is disabled`);
  }
  try {
    const bin = await ensureCloudflared();
    logger.info(`[panel-tunnel] starting cloudflared on port ${port} via ${bin}`);
    const url = await startTunnelOnce(bin, port);
    starting = false; restartAttempts = 0; rateLimitedUntil = 0; saveState();
    activeKind = "cloudflare";
    startHealthMonitor();
    return url;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    if (await fallbackTunnelEnabled()) {
      logger.warn(`[panel-tunnel] cloudflare failed: ${msg}; fallback tunnel enabled by owner, switching`);
      try { const u = await startFallbackTunnel(port); starting=false; startHealthMonitor(); return u; }
      catch (e2) { starting=false; scheduleRestart(port, /429|rate limited/i.test(msg)); throw e2; }
    }
    starting = false;
    scheduleRestart(port, /429|rate limited/i.test(msg));
    throw e;
  }
}


const TUNNEL_BUFFER_CAP = 64 * 1024;
function appendCapped(buf: string, text: string): string {
  const next = buf + text;
  return next.length > TUNNEL_BUFFER_CAP ? next.slice(next.length - TUNNEL_BUFFER_CAP) : next;
}
// cloudflared 已知无害噪音：免责声明、ICMP ping_group_range、请求提示。
const TUNNEL_NOISE = /Thank you for trying Cloudflare Tunnel|ICMP proxy feature is disabled|ping_group_range|Requesting new quick Tunnel/;
function logTunnelChunk(source: string, text: string): void {
  for (const line of text.split("\n")) {
    const t = line.trim();
    if (!t || TUNNEL_NOISE.test(t)) continue;
    logger.debug(`[panel-tunnel] ${source}: ${t.slice(0, 500)}`);
  }
}

async function startTunnelOnce(bin: string, port: number): Promise<string> {
  return new Promise((resolve, reject) => {
    // 局部 urlResolve：避免模块级单例被上一次启动的 30s 超时回调误清，
    // 导致新隧道捕获 URL 后 Promise 不 resolve、新链接无法及时持久化/绑定。
    let urlResolve: ((url: string) => void) | null = null;
    const urlPromise = new Promise<string>((res) => {
      urlResolve = res;
    });

    let urlCaptured = false;
    let stdoutBuffer = "";
    let stderrBuffer = "";

    try {
      // Use --loglevel info to get the URL in the info box output (stderr)
      // Debug level is too verbose and may not capture the URL box properly
      tunnelProc = spawn(bin, ["tunnel", "--url", `http://localhost:${port}`, "--no-autoupdate", "--loglevel", "info"], {
        stdio: ["ignore", "pipe", "pipe"],
        detached: false,
      });

      const checkAndCapture = (text: string, source: "stdout" | "stderr"): boolean => {
        // Multiple patterns to catch the URL
        const patterns = [
          /https:\/\/[a-z0-9-]+\.trycloudflare\.com/,  // Standard
          /\|.*https:\/\/[a-z0-9-]+\.trycloudflare\.com.*\|/,  // Table format
          /https:\/\/[a-z0-9-]+\.trycloudflare\.com[^\s|]*/,  // With path
        ];
        for (const pattern of patterns) {
          const match = text.match(pattern);
          if (match) {
            let url = match[0];
            // Clean up table format
            url = url.replace(/^.*\|\s*/, "").replace(/\s*\|.*$/, "");
            if (url.startsWith("https://")) {
              const changed = capturedUrl !== url;
              capturedUrl = url;
              activeKind = "cloudflare";
              if (changed && urlListener) {
                try { urlListener(url, "cloudflare"); } catch { /* ignore */ }
              }
              logger.info(`[panel-tunnel] captured URL from ${source}: ${capturedUrl}`);
              // 无论从 data 事件还是 buffer 轮询捕获，都立即 resolve，
              // 否则 Promise 会一直挂起（要等 30s 超时才继续），
              // 导致新 URL 不能及时持久化、miniapp 按钮不更新。
              if (urlResolve) {
                urlResolve(capturedUrl);
                urlResolve = null;
              }
              return true;
            }
          }
        }
        return false;
      };

      tunnelProc.stdout?.on("data", (chunk) => {
        const text = chunk.toString();
        stdoutBuffer = appendCapped(stdoutBuffer, text);
        logTunnelChunk("stdout", text);
        if (!urlCaptured && checkAndCapture(text, "stdout")) {
          urlCaptured = true;
          if (urlResolve && capturedUrl) {
            urlResolve(capturedUrl);
            urlResolve = null;
          }
        }
      });

      tunnelProc.stderr?.on("data", (chunk) => {
        const text = chunk.toString();
        stderrBuffer = appendCapped(stderrBuffer, text); if (text.includes("429") && urlResolve) { urlResolve=null; try{tunnelProc?.kill("SIGTERM");}catch{} reject(new Error("cloudflare quick tunnel rate limited (429)")); }
        logTunnelChunk("stderr", text);
        if (!urlCaptured && checkAndCapture(text, "stderr")) {
          urlCaptured = true;
          if (urlResolve && capturedUrl) {
            urlResolve(capturedUrl);
            urlResolve = null;
          }
        }
      });

      tunnelProc.on("error", (err) => {
        logger.error("[panel-tunnel] spawn error", err);
        if (urlResolve) {
          urlResolve = null;
          reject(err);
        }
      });

      const thisProc = tunnelProc;
      tunnelProc.on("exit", (code, signal) => {
        logger.warn(`[panel-tunnel] process exited: code=${code} signal=${signal}`);
        if (tunnelProc !== thisProc) return; // 已被新隧道接管，旧进程退出不干预
        // If process exited but we didn't get URL, check buffers one more time
        if (!urlCaptured) {
          // 全量 buffer 只进 debug 且截断尾部，避免 429 时 WARN 刷屏进 error.log。
          logger.debug(`[panel-tunnel] stdout tail: ${stdoutBuffer.slice(-2000)}`);
          logger.debug(`[panel-tunnel] stderr tail: ${stderrBuffer.slice(-2000)}`);
          checkAndCapture(stdoutBuffer, "stdout");
          checkAndCapture(stderrBuffer, "stderr");
        }
        tunnelProc = null;
        const hadUrl = !!capturedUrl;
        capturedUrl = null;
        activeKind = null;
        if (!hadUrl && urlResolve) {
          urlResolve = null;
          reject(new Error(`cloudflared exited with code ${code}`));
        }
        // 守护：意外退出自动重启（短退避）；探活重建主动 kill 时不重复调度。
        if (!intentionalStop && hadUrl && !suppressExitRestart) {
          scheduleRestart(port);
        }
      });

      // Also handle the case where process stays alive but URL takes longer
      // Check buffers periodically while process is running
      let bufferCheckCount = 0;
      const bufferCheckInterval = setInterval(() => {
        if (tunnelProc && !tunnelProc.killed && !urlCaptured) {
          bufferCheckCount++;
          checkAndCapture(stdoutBuffer, "stdout");
          checkAndCapture(stderrBuffer, "stderr");
          if (urlCaptured) {
            clearInterval(bufferCheckInterval);
          } else if (bufferCheckCount > 10) { // Stop checking after ~10 seconds
            clearInterval(bufferCheckInterval);
          }
        } else {
          clearInterval(bufferCheckInterval);
        }
      }, 1000);

      // Timeout fallback
      setTimeout(() => {
        clearInterval(bufferCheckInterval);
        if (urlResolve) {
          // One final check on buffers
          if (!urlCaptured) {
            checkAndCapture(stdoutBuffer, "stdout");
            checkAndCapture(stderrBuffer, "stderr");
          }
          urlResolve = null;
          if (capturedUrl) {
            resolve(capturedUrl);
          } else if (tunnelProc && !tunnelProc.killed) {
            // Process still alive but no URL yet - wait more instead of rejecting
            logger.warn("[panel-tunnel] Process alive but no URL yet, extending wait...");
            // Don't reject, let the process continue running
          } else {
            reject(new Error("Timed out waiting for tunnel URL"));
          }
        }
        starting = false;
      }, 30000);

      urlPromise.then(resolve).catch(reject);
    } catch (e) {
      starting = false;
      reject(e);
    }
  });
}


async function startFallbackTunnel(port: number): Promise<string> {
  return new Promise((resolve, reject) => {
    const proc = spawn("ssh", ["-T","-o","StrictHostKeyChecking=no","-o","UserKnownHostsFile=/dev/null","-o","ServerAliveInterval=30","-o","ExitOnForwardFailure=yes","-R",`80:127.0.0.1:${port}`,"nokey@localhost.run"], { stdio: ["ignore","pipe","pipe"] });
    tunnelProc = proc;
    let buf = ""; let done = false;
    const onData = (chunk: Buffer) => {
      buf += chunk.toString();
      const m = buf.match(/https:\/\/[a-z0-9]+\.app\.lhr\.life/);
      if (m && !done) {
        done = true;
        activeKind = "fallback";
        const changed = capturedUrl !== m[0];
        capturedUrl = m[0];
        if (changed && urlListener) { try { urlListener(m[0], "fallback"); } catch {} }
        logger.info(`[panel-tunnel] fallback tunnel ready: ${m[0]}`);
        startHealthMonitor();
        resolve(m[0]);
      }
    };
    proc.stdout?.on("data", onData);
    proc.stderr?.on("data", onData);
    proc.on("error", (err) => { if (!done) { done=true; reject(err); } });
    proc.on("exit", (code) => {
      logger.warn(`[panel-tunnel] fallback tunnel exited code=${code}`);
      if (tunnelProc !== proc) return;
      tunnelProc = null;
      const hadUrl = !!capturedUrl;
      capturedUrl = null;
      activeKind = null;
      if (!done) { done=true; reject(new Error(`fallback tunnel exited ${code}`)); }
      else if (!intentionalStop && hadUrl && !suppressExitRestart) scheduleRestart(lastPort);
    });
    setTimeout(() => { if (!done) { done=true; try{proc.kill("SIGTERM");}catch{} reject(new Error("fallback tunnel timeout")); } }, 30000);
  });
}

export function stopTunnel(): void {
  intentionalStop = true;
  if (healthTimer) { clearInterval(healthTimer); healthTimer = null; }
  healthFailures = 0;
  activeKind = null;
  if (restartTimeout) {
    clearTimeout(restartTimeout);
    restartTimeout = null;
  }
  if (tunnelProc && !tunnelProc.killed) {
    try {
      tunnelProc.kill("SIGTERM");
    } catch {
      /* ignore */
    }
    tunnelProc = null;
  }
  capturedUrl = null;
  starting = false;
  restartAttempts = 0;
}

export function getTunnelUrl(): string | null {
  return capturedUrl;
}

export function isTunnelRunning(): boolean {
  return !!tunnelProc && !tunnelProc.killed && !!capturedUrl;
}

export function isFallbackTunnelActive(): boolean {
  return activeKind === "fallback" && !!capturedUrl && !!tunnelProc && !tunnelProc.killed;
}

export function getTunnelStatus(): { running: boolean; url: string | null; kind: TunnelKind | null; lastHealthOkAt: number } {
  return { running: isTunnelRunning(), url: capturedUrl, kind: activeKind, lastHealthOkAt };
}