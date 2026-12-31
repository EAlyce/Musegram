/**
 * Musegram Panel — runtime controller (start/stop http+bot from config).
 * Self-healing: port auto-retry, bot token validation, tunnel retry + persistence.
 */

import { logger } from "@utils/logger";
import { readPanelConfig, updatePanelConfig } from "./configStore";
import { startHttpServer, stopHttpServer, isHttpRunning, getHttpMeta, startTunnelRobust } from "./httpServer";
import { startPanelBot, stopPanelBot, isBotRunning, getTelegrafInstance } from "./botService";
import { applyMenuButton, clearMenuButton } from "./menuButton";
import {
  registerBuiltinPanelProviders,
  unregisterBuiltinPanelProviders,
} from "./builtinProviders";
import {
  registerPluginPanelAdapters,
  unregisterPluginPanelAdapters,
  syncPluginPanelAdapters,
} from "./settingsRegistry";
import { startTunnel, stopTunnel, getTunnelUrl, isTunnelRunning, setTunnelUrlListener, getTunnelStatus } from "./cloudflareTunnel";

let providersReady = false;
let tunnelListenerReady = false;

let lastTunnelKind: "cloudflare" | "fallback" | null = null;
async function notifyOwnerTunnelSwitch(text: string): Promise<void> {
  try {
    const { getGlobalClient } = require("@utils/runtimeManager");
    const client = await getGlobalClient();
    await client.sendMessage("me", { message: text });
  } catch (e) {
    logger.warn("[panel] tunnel switch notify failed", e);
  }
}
function ensureTunnelUrlListener(): void {
  if (tunnelListenerReady) return;
  tunnelListenerReady = true;
  setTunnelUrlListener((url, kind) => {
    void (async () => {
      try {
        await updatePanelConfig({ tunnelUrl: url, publicBaseUrl: url });
        const cfg = await readPanelConfig();
        if (cfg.enabled) await applyMenuButton(getTelegrafInstance(), cfg);
        logger.info(`[panel] tunnel URL updated, menu button rebound: ${url}`);
        if (kind === "fallback" && lastTunnelKind !== "fallback") {
          logger.warn(`[panel] fallback tunnel active: ${url}`);
          await notifyOwnerTunnelSwitch(`⚠️ 面板已切换到备选隧道 localhost.run：${url}\n备选隧道期间禁止生成/轮换 App Token 与修改敏感配置。关闭备选：.panel tunnel fallback off`);
        } else if (kind === "cloudflare" && lastTunnelKind === "fallback") {
          await notifyOwnerTunnelSwitch(`✅ 面板隧道已恢复 Cloudflare：${url}`);
        }
        lastTunnelKind = kind;
      } catch (e) {
        logger.warn("[panel] tunnel URL rebind failed", e);
      }
    })();
  });
}
let applying: Promise<void> | null = null;

export function ensurePanelProviders(): void {
  if (!providersReady) {
    registerBuiltinPanelProviders();
    registerPluginPanelAdapters();
    providersReady = true;
    return;
  }
  // Panel services survive runtime reloads; plugin adapters may have
  // changed with the new generation / incremental load-unload.
  syncPluginPanelAdapters();
}

export function teardownPanelProviders(): void {
  if (!providersReady) return;
  unregisterBuiltinPanelProviders();
  unregisterPluginPanelAdapters();
  providersReady = false;
}

export async function applyPanelRuntimeFromConfig(): Promise<{
  enabled: boolean;
  http: boolean;
  bot: boolean;
  bind: string | null;
  tunnelRunning: boolean;
  tunnelUrl: string | null;
  warnings: string[];
}> {
  if (applying) {
    await applying;
  }
  let resolve!: () => void;
  applying = new Promise<void>((r) => {
    resolve = r;
  });
  try {
    ensurePanelProviders();
    ensureTunnelUrlListener();
    const cfg = await readPanelConfig();
    const warnings: string[] = [];

    if (!cfg.enabled) {
      stopTunnel();
      // Panel 关闭 → 主动清掉 Chat Menu Button，恢复 Telegram 默认。
      // 必须在 stopPanelBot 之前调，clearMenuButton 内部会通过 getTelegrafInstance 拿活实例。
      await clearMenuButton(getTelegrafInstance());
      await stopPanelBot();
      await stopHttpServer();
      return {
        enabled: false,
        http: false,
        bot: false,
        bind: null,
        tunnelRunning: false,
        tunnelUrl: null,
        warnings,
      };
    }

    // 2) Validate bot token early - clear warning if set
    if (!cfg.botToken) {
      warnings.push("未设置 bot token（发 .panel 自动申请，或 .panel set <token> 手动填）");
    }

    // 3) Start HTTP server FIRST (tunnel needs a target to proxy)
    // Uses self-healing port retry (see httpServer.ts)
    try {
      await startHttpServer(cfg.bindHost || "127.0.0.1", cfg.bindPort || 8787);
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e);
      warnings.push(`HTTP 启动失败: ${msg}`);
      logger.error("[panel] http start failed", e);
    }

    // 4) Handle tunnel mode - robust start with retries + URL persistence
    // Only proceed with tunnel/bot if botToken is configured
    if (cfg.botToken) {
      // startTunnelRobust lives in httpServer to keep tunnel helpers together,
      // but the controller already imports httpServer above — no runtime cycle.
      // auto（默认）：已配自有 HTTPS（域名/证书）则不走隧道；
      // 否则自动起 cloudflared quick tunnel，免注册生成 https 地址，
      // 用户发 .panel 后零配置即可用小程序。旧 trycloudflare 地址不算自有 HTTPS。
      const hasOwnHttps =
        !!cfg.publicBaseUrl && !cfg.publicBaseUrl.includes("trycloudflare.com") && !cfg.publicBaseUrl.includes("lhr.life");
      const effectiveTunnel =
        cfg.tunnelMode === "auto"
          ? hasOwnHttps
            ? "manual"
            : "cloudflare"
          : cfg.tunnelMode;
      if (effectiveTunnel === "cloudflare") {
        // Reuse a live tunnel: restarting it changes the public URL and
        // kills the open mini-app page. Only start when not running.
        if (isTunnelRunning() && getTunnelUrl() && getTunnelStatus().kind === "fallback" && !cfg.fallbackTunnelEnabled) {
          stopTunnel();
          void startTunnelRobust(getHttpMeta()?.port || cfg.bindPort || 8787);
          warnings.push("⏳ 备选隧道已关闭，Cloudflare 隧道后台启动中");
        } else if (isTunnelRunning() && getTunnelUrl()) {
          logger.info(`[panel] Tunnel ready (${getTunnelStatus().kind}): ${getTunnelUrl()}`);
        } else {
          // 隧道启动放后台：此前 await 隧道重试曾把全量重载拖到 80s+。
          // URL 就绪后 tunnel listener 自动持久化并重绑菜单按钮。
          void startTunnelRobust(getHttpMeta()?.port || cfg.bindPort || 8787);
          warnings.push("⏳ 隧道后台启动中，小程序稍后自动恢复，按钮菜单不受影响");
        }
      } else if (effectiveTunnel === "manual") {
        stopTunnel();
        if (!cfg.publicBaseUrl) {
          warnings.push("手动模式下未设置公网 HTTPS（.panel url https://...），小程序入口不可用，按钮菜单不受影响");
        } else if (!/^https:\/\//i.test(cfg.publicBaseUrl)) {
          warnings.push("publicBaseUrl 必须是 https:// 开头");
        }
      } else {
        stopTunnel();
        // tunnelMode === "off"
        if (!cfg.publicBaseUrl) {
          warnings.push("未设置公网 HTTPS，小程序入口不可用，按钮菜单不受影响（可选 .panel url https://...）");
        } else if (!/^https:\/\//i.test(cfg.publicBaseUrl)) {
          warnings.push("publicBaseUrl 必须是 https:// 开头");
        }
      }

      // 5) Start bot AFTER HTTP + tunnel are set up (bot needs publicBaseUrl for WebApp button)
      try {
        await startPanelBot();
      } catch (e: unknown) {
        const msg = e instanceof Error ? e.message : String(e);
        warnings.push(`Bot 启动失败: ${msg}`);
        logger.error("[panel] bot start failed", e);
      }
    }

    // 6) 显式同步 Chat Menu Button。它必须在 startPanelBot 之外调用，因为
    // startPanelBot 在 botTokenRunning === cfg.botToken 时会早返回（URL 改了但
    // token 没改），而我们仍然需要重绑 ☰ 按钮。同时也覆盖 enabled=true 路径下的
    // 首次绑定 / 清空 URL 退化为清除 / 非 https 校验失败状态。
    // 注意：startTunnelRobust 可能在步骤 4 通过 persistTunnelUrl 更新了
    // publicBaseUrl（隧道 URL 变动后），这里必须重新读取最新配置，否则
    // applyMenuButton 会继续用旧 URL 绑定按钮，导致 miniapp 入口不更新。
    const latestCfg = await readPanelConfig();
    void applyMenuButton(getTelegrafInstance(), latestCfg).catch(() => undefined);

    const meta = getHttpMeta();
    return {
      enabled: true,
      http: isHttpRunning(),
      bot: isBotRunning(),
      bind: meta ? `${meta.host}:${meta.port}` : null,
      tunnelRunning: isTunnelRunning(),
      tunnelUrl: getTunnelUrl(),
      warnings,
    };
  } finally {
    resolve();
    applying = null;
  }
}

export async function shutdownPanelRuntime(): Promise<void> {
  await stopPanelBot();
  await stopHttpServer();
  stopTunnel();
  teardownPanelProviders();
}