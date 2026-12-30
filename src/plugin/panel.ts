/**
 * Musegram Panel — system plugin.
 *
 * Commands:
 *   .panel              申请/打开面板（无 bot 自动向 @BotFather 申请）
 *   .panel status       面板状态
 *   .panel on|off       开关（on 无 bot 时先自动申请）
 *   .panel del          删除面板 bot 并清理本地 token
 *   .panel help         帮助
 *   .panel set <token>  手动设置 Bot Token（自动申请失败时的备用路）
 *   .panel url <https>  设置 WebApp 公网地址（小程序入口，可选）
 *   .panel tunnel ...   Cloudflare Tunnel（小程序入口，可选）
 *   .panel port/bind/name/admin/open/restart  其余原有子命令
 */

import { Plugin } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { htmlEscape } from "@utils/htmlEscape";
import { logger } from "@utils/logger";
import { Api } from "teleproto";
import {
  readPanelConfig,
  setPanelEnabled,
  setPanelBotToken,
  updatePanelConfig,
  addPanelAdmin,
  removePanelAdmin,
  listPanelAdmins,
  maskToken,
} from "@utils/panel/configStore";
import {
  applyPanelRuntimeFromConfig,
  ensurePanelProviders,
} from "@utils/panel/controller";
import { getOwnerId } from "@utils/panel/owner";
import { isBotRunning } from "@utils/panel/botService";
import { isHttpRunning, getHttpMeta } from "@utils/panel/httpServer";
import { startTunnel, stopTunnel, getTunnelUrl, isTunnelRunning, getTunnelStatus } from "@utils/panel/cloudflareTunnel";
import { getMenuButtonState } from "@utils/panel/menuButton";
import { provisionPanelBot, deletePanelBot, isProvisioning } from "@utils/panel/botFather";
import { stopPanelBot } from "@utils/panel/botService";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

const HELP = `<b>🎛️ Musegram Panel</b>
Bot 私聊按钮面板，自动向 @BotFather 申请专属机器人，只认主人。

<b>命令（扁平，一条一条复制）</b>
<code>${mainPrefix}panel</code> - 申请/打开面板（无 bot 自动申请并启用；隧道为 manual/off 时不覆盖，保留显式设置）
<code>${mainPrefix}panel status</code> - 面板状态
<code>${mainPrefix}panel on</code> - 开启面板
<code>${mainPrefix}panel off</code> - 停用面板
<code>${mainPrefix}panel del</code> - 删除面板 bot 并清理
<code>${mainPrefix}panel help</code> - 本帮助

<blockquote expandable><b>高级（可选）</b>
<code>${mainPrefix}panel set <bot_token></code> - 手动填 token
<code>${mainPrefix}panel url https://你的域名</code> - 小程序公网地址
<code>${mainPrefix}panel tunnel auto</code> - 自动隧道（默认，无自有域名时生成小程序地址）
<code>${mainPrefix}panel tunnel cloudflare</code> - Cloudflare 隧道
<code>${mainPrefix}panel tunnel manual</code> - 手动公网地址
<code>${mainPrefix}panel tunnel off</code> - 关闭隧道
<code>${mainPrefix}panel tunnel fallback on</code> - 手动开启备选隧道 localhost.run（默认关，Cloudflare 失效时才切备）
<code>${mainPrefix}panel tunnel fallback off</code> - 关闭备选隧道
<code>${mainPrefix}panel port 8787</code> - 面板端口
<code>${mainPrefix}panel bind 0.0.0.0</code> - 绑定地址
<code>${mainPrefix}panel name 显示名</code> - 显示名
<code>${mainPrefix}panel admin add [userid]</code> - 添加小程序额外管理员
<code>${mainPrefix}panel admin del [userid]</code> - 删除小程序额外管理员
<code>${mainPrefix}panel admin list</code> - 列出小程序额外管理员
<code>${mainPrefix}panel open</code> - 小程序入口说明
<code>${mainPrefix}panel restart</code> - 重启面板服务（HTTP/Bot，非插件重载、非进程重启）</blockquote>

<b>用法</b>
1. 发 <code>${mainPrefix}panel</code>，Musegram 自动申请 bot 并回复链接
2. 点开 bot 发 /start，用按钮看状态/插件/重载插件/日志；小程序入口自动生成（隧道 https 地址），点菜单按钮打开，无需域名配置
3. 不用了发 <code>${mainPrefix}panel off</code> 停用，或 <code>${mainPrefix}panel del</code> 注销 bot`;

async function statusText(): Promise<string> {
  const cfg = await readPanelConfig();
  const ownerId = await getOwnerId();
  const meta = getHttpMeta();
  const tunnelRunning = isTunnelRunning();
  const tunnelUrl = getTunnelUrl();
  const mb = getMenuButtonState();
  const menuBtnLine = mb.bound
    ? `✅ ${htmlEscape(mb.url)}`
    : mb.error
      ? `❌ ${htmlEscape(mb.error)}`
      : "未启用";
  const lines = [
    `<b>🎛️ Panel 状态</b>`,
    `• 开关: ${cfg.enabled ? "✅ 开" : "❌ 关"}`,
    `• Bot: ${cfg.botToken ? maskToken(cfg.botToken) : "未设置"} ${isBotRunning() ? "(运行中)" : "(未运行)"}`,
    `• HTTP: ${isHttpRunning() ? `✅ ${meta?.host}:${meta?.port}` : "❌ 未运行"}`,
    `• Tunnel: ${cfg.tunnelMode === "cloudflare" || cfg.tunnelMode === "auto" ? (tunnelRunning ? `✅ ${tunnelUrl}（${getTunnelStatus().kind === "fallback" ? "备选 localhost.run" : "Cloudflare"}）` : "⏳ 启动中/自动") : cfg.tunnelMode === "manual" ? "手动模式" : "关闭"}`,
    `• 备选隧道: ${cfg.fallbackTunnelEnabled ? "✅ 已手动开启" : "❌ 关（默认）"}`,
    `• 公网: ${cfg.publicBaseUrl ? htmlEscape(cfg.publicBaseUrl) : "未设置"}`,
    `• 菜单按钮: ${menuBtnLine}`,
    `• 显示名: ${htmlEscape(cfg.displayName || "Musegram Panel")}`,
    `• Owner: ${ownerId ?? "未知"}`,
    `• 额外管理员: ${cfg.admins.length} 人`,
  ];
  return lines.join("\n");
}

class PanelPlugin extends Plugin {
  name = "panel";
  description = HELP;
  ignoreEdited = true;

  async setup(): Promise<void> {
    try {
      ensurePanelProviders();
      const cfg = await readPanelConfig();
      if (cfg.enabled) {
        const result = await applyPanelRuntimeFromConfig();
        logger.info(
          `[panel] auto-start enabled http=${result.http} bot=${result.bot}`,
        );
        if (result.warnings.length) {
          logger.warn(`[panel] warnings: ${result.warnings.join(" | ")}`);
        }
      }
    } catch (e: unknown) {
      logger.error("[panel] setup failed", e);
    }
  }

  async cleanup(): Promise<void> {
    // Panel HTTP/bot/tunnel are process-level services decoupled from the
    // plugin generation: keep them running across runtime reloads so the
    // mini-app URL and open page survive. Explicit .panel off/del and
    // applyPanelRuntimeFromConfig with enabled=false still stop them;
    // process exit closes everything.
  }

  cmdHandlers = {
    panel: async (msg: Api.Message) => {
      try {
        const parts = (msg.text || "").trim().split(/\s+/);
        const sub = (parts[1] || "").toLowerCase();
        const rest = parts.slice(2);

        if (sub === "help" || sub === "h") {
          await msg.edit({ text: HELP, parseMode: "html" });
          return;
        }

        if (!sub) {
          // 申请/打开面板：无 bot 自动向 @BotFather 申请，有 bot 直接给链接
          const cfg0 = await readPanelConfig();
          if (!cfg0.botToken) {
            if (isProvisioning()) {
              await msg.edit({ text: "⏳ 面板机器人申请中，请稍候…", parseMode: "html" });
              return;
            }
            await msg.edit({ text: "⏳ 正在向 @BotFather 申请面板机器人…", parseMode: "html" });
          }
          const provisioned = await provisionPanelBot();
          // 统一自动隧道：无自有 HTTPS 时切 auto，.panel 后自动起隧道配小程序
          const cfgA = await readPanelConfig();
          // Never override an explicit manual/off tunnel choice.
          if (cfgA.tunnelMode !== "manual" && cfgA.tunnelMode !== "off" &&
              (!cfgA.publicBaseUrl || cfgA.publicBaseUrl.includes("trycloudflare.com"))) {
            if (cfgA.tunnelMode !== "auto") await updatePanelConfig({ tunnelMode: "auto" });
          }
          await setPanelEnabled(true);
          const result = await applyPanelRuntimeFromConfig();
          const link = provisioned.username ? `https://t.me/${provisioned.username}` : "";
          await msg.edit({
            text:
              `✅ 面板已就绪${provisioned.alreadyExisted ? "" : "（新申请）"}\n` +
              (link ? `👉 打开面板 Bot：<a href="${link}">@${htmlEscape(provisioned.username)}</a>\n点开后发 /start 用按钮管理。\n` : "Bot 已配置，用户名未记录，去 @BotFather /mybots 查看。\n") +
              `• Bot 轮询: ${result.bot ? "✅" : "❌"}` +
              (result.warnings.length ? `\n⚠️ ${result.warnings.map(htmlEscape).join("\n⚠️ ")}` : ""),
            parseMode: "html",
          });
          return;
        }

        if (sub === "del" || sub === "delete") {
          const cfg0 = await readPanelConfig();
          if (!cfg0.botToken) {
            await msg.edit({ text: "还没有面板 bot，无需删除。发 <code>" + mainPrefix + "panel</code> 申请。", parseMode: "html" });
            return;
          }
          await msg.edit({ text: "⏳ 正在向 @BotFather 注销面板 bot…", parseMode: "html" });
          await stopPanelBot();
          try {
            const { username } = await deletePanelBot();
            await applyPanelRuntimeFromConfig();
            await msg.edit({ text: `✅ 已删除面板 bot @${htmlEscape(username)}，本地 token 已清理。`, parseMode: "html" });
          } catch (e) {
            // 删除失败：恢复运行状态，保留配置
            await applyPanelRuntimeFromConfig().catch(() => undefined);
            throw e;
          }
          return;
        }

        if (sub === "status" || sub === "st") {
          await msg.edit({ text: await statusText(), parseMode: "html" });
          return;
        }

        if (sub === "on" || sub === "enable" || sub === "start") {
          const cfgOn = await readPanelConfig();
          if (!cfgOn.botToken) {
            await msg.edit({ text: "⏳ 正在向 @BotFather 申请面板机器人…", parseMode: "html" });
            await provisionPanelBot();
          }
          const cfgB = await readPanelConfig();
          if (cfgB.tunnelMode !== "manual" && cfgB.tunnelMode !== "off" &&
              (!cfgB.publicBaseUrl || cfgB.publicBaseUrl.includes("trycloudflare.com"))) {
            if (cfgB.tunnelMode !== "auto") await updatePanelConfig({ tunnelMode: "auto" });
          }
          await setPanelEnabled(true);
          const result = await applyPanelRuntimeFromConfig();
          const warn = result.warnings.length
            ? `\n\n⚠️ ${result.warnings.map(htmlEscape).join("\n⚠️ ")}`
            : "";
          await msg.edit({
            text:
              `✅ Panel 已开启\n• HTTP: ${result.http ? "✅" : "❌"} ${result.bind ? htmlEscape(result.bind) : ""}\n• Bot: ${result.bot ? "✅" : "❌"}${warn}`,
            parseMode: "html",
          });
          return;
        }

        if (sub === "off" || sub === "disable" || sub === "stop") {
          await setPanelEnabled(false);
          await applyPanelRuntimeFromConfig();
          await msg.edit({ text: "✅ Panel 已关闭", parseMode: "html" });
          return;
        }

        if (sub === "set" || sub === "token") {
          const token = rest.join(" ").trim();
          if (!token || !token.includes(":")) {
            await msg.edit({
              text:
                `❌ 请提供 Bot Token\n<code>${mainPrefix}panel set 123456:AA...</code>`,
              parseMode: "html",
            });
            return;
          }
          await setPanelBotToken(token);
          const cfg = await readPanelConfig();
          if (cfg.enabled) await applyPanelRuntimeFromConfig();
          await msg.edit({
            text: `✅ 已设置 Bot Token: <code>${htmlEscape(maskToken(token))}</code>`,
            parseMode: "html",
          });
          return;
        }

        if (sub === "url" || sub === "base") {
          const url = rest.join(" ").trim().replace(/\/+$/, "");
          if (!url) {
            await msg.edit({
              text:
                `❌ 请提供 HTTPS 公网地址\n<code>${mainPrefix}panel url https://panel.example.com</code>`,
              parseMode: "html",
            });
            return;
          }
          if (!/^https:\/\//i.test(url)) {
            await msg.edit({
              text: "❌ Telegram WebApp 要求 <b>https://</b> 公网地址",
              parseMode: "html",
            });
            return;
          }
          await updatePanelConfig({ publicBaseUrl: url });
          const cfg = await readPanelConfig();
          if (cfg.enabled) await applyPanelRuntimeFromConfig();
          await msg.edit({
            text: `✅ 公网地址: <code>${htmlEscape(url)}</code>`,
            parseMode: "html",
          });
          return;
        }

        if (sub === "tunnel") {
          const action = (rest[0] || "").toLowerCase();
          if (action === "on" || action === "cloudflare" || action === "cf" || action === "auto") {
            await updatePanelConfig({ tunnelMode: action === "auto" ? "auto" : "cloudflare" });
            const cfg = await readPanelConfig();
            if (cfg.enabled) {
              // Trigger async tunnel start (don't await)
              applyPanelRuntimeFromConfig().catch((e) => {
                logger.error("[panel] async tunnel start failed", e);
              });
              await msg.edit({ text: "🔄 Tunnel 模式: <b>Cloudflare</b> — 后台启动中，请稍候...", parseMode: "html" });
            } else {
              await msg.edit({ text: "✅ Tunnel 模式: <b>Cloudflare</b>（面板开启时自动起隧道）", parseMode: "html" });
            }
            return;
          }
          if (action === "off") {
            await updatePanelConfig({ tunnelMode: "off" });
            const cfg = await readPanelConfig();
            if (cfg.enabled) {
              const result = await applyPanelRuntimeFromConfig();
              if (result.warnings.length) {
                await msg.edit({
                  text: `✅ Tunnel 模式: <b>关闭</b>\n⚠️ ${result.warnings.map(htmlEscape).join("\n⚠️ ")}`,
                  parseMode: "html",
                });
              } else {
                await msg.edit({ text: "✅ Tunnel 模式: <b>关闭</b>（使用手动 URL）", parseMode: "html" });
              }
            } else {
              await msg.edit({ text: "✅ Tunnel 模式: <b>关闭</b>（使用手动 URL）", parseMode: "html" });
            }
            return;
          }
          if (action === "manual") {
            await updatePanelConfig({ tunnelMode: "manual" });
            const cfg = await readPanelConfig();
            if (cfg.enabled) {
              const result = await applyPanelRuntimeFromConfig();
              if (result.warnings.length) {
                await msg.edit({
                  text: `✅ Tunnel 模式: <b>手动</b>\n⚠️ ${result.warnings.map(htmlEscape).join("\n⚠️ ")}`,
                  parseMode: "html",
                });
              } else {
                await msg.edit({ text: "✅ Tunnel 模式: <b>手动</b>（需自行配 .panel url）", parseMode: "html" });
              }
            } else {
              await msg.edit({ text: "✅ Tunnel 模式: <b>手动</b>（需自行配 .panel url）", parseMode: "html" });
            }
            return;
          }
          if (action === "fallback") {
            const fbAction = (rest[1] || "status").toLowerCase();
            if (fbAction === "on" || fbAction === "enable") {
              await updatePanelConfig({ fallbackTunnelEnabled: true });
              const cfg = await readPanelConfig();
              if (cfg.enabled && !isTunnelRunning()) {
                applyPanelRuntimeFromConfig().catch((e) => {
                  logger.error("[panel] async fallback tunnel start failed", e);
                });
                await msg.edit({ text: "✅ 备选隧道已手动开启，隧道后台启动中（Cloudflare 优先，失效才切 localhost.run）", parseMode: "html" });
              } else {
                await msg.edit({ text: "✅ 备选隧道已手动开启（Cloudflare 失效时才切 localhost.run，切换会通知收藏夹）", parseMode: "html" });
              }
              return;
            }
            if (fbAction === "off" || fbAction === "disable") {
              await updatePanelConfig({ fallbackTunnelEnabled: false });
              const cfg = await readPanelConfig();
              if (cfg.enabled) {
                applyPanelRuntimeFromConfig().catch((e) => {
                  logger.error("[panel] async tunnel restore failed", e);
                });
              }
              await msg.edit({ text: "✅ 备选隧道已关闭（当前若在备选隧道，将切回 Cloudflare）", parseMode: "html" });
              return;
            }
            const cfg = await readPanelConfig();
            await msg.edit({
              text: `🌐 备选隧道 localhost.run\n• 开关: <b>${cfg.fallbackTunnelEnabled ? "开" : "关（默认）"}</b>\n• 当前隧道: <b>${getTunnelStatus().kind || "无"}</b>\n<code>${mainPrefix}panel tunnel fallback on</code>\n<code>${mainPrefix}panel tunnel fallback off</code>`,
              parseMode: "html",
            });
            return;
          }
          if (action === "status" || action === "st" || !action) {
            const cfg = await readPanelConfig();
            const running = isTunnelRunning();
            const url = getTunnelUrl();
            await msg.edit({
              text:
                `🌐 Tunnel 状态\n` +
                `• 模式: <b>${cfg.tunnelMode}</b>\n` +
                `• 运行中: ${running ? "✅ 是" : "❌ 否"}\n` +
                `• 当前 URL: ${url ? `<code>${htmlEscape(url)}</code>` : "—"}\n` +
                `• 当前类型: <b>${getTunnelStatus().kind || "无"}</b>\n` +
                `• 备选隧道: <b>${cfg.fallbackTunnelEnabled ? "开" : "关（默认）"}</b>`,
              parseMode: "html",
            });
            return;
          }
          await msg.edit({
            text:
              `用法:\n` +
              `<code>${mainPrefix}panel tunnel auto</code> — 自动隧道（默认，免注册生成小程序地址）\n` +
              `<code>${mainPrefix}panel tunnel on</code> — 启用 Cloudflare 自动隧道\n` +
              `<code>${mainPrefix}panel tunnel off</code> — 关闭隧道\n` +
              `<code>${mainPrefix}panel tunnel manual</code> — 手动模式（自有域名：先 .panel url https://你的域名，再切 manual；完整步骤见仓库 README 域名配置说明）\n` +
              `<code>${mainPrefix}panel tunnel fallback on</code> — 手动开启备选隧道 localhost.run（默认关）\n` +
              `<code>${mainPrefix}panel tunnel fallback off</code> — 关闭备选隧道\n` +
              `<code>${mainPrefix}panel tunnel status</code> — 查看状态`,
            parseMode: "html",
          });
          return;
        }

        if (sub === "port") {
          const port = Number(rest[0]);
          if (!Number.isFinite(port) || port < 1 || port > 65535) {
            await msg.edit({ text: "❌ 端口无效 (1-65535)", parseMode: "html" });
            return;
          }
          await updatePanelConfig({ bindPort: port });
          const cfg = await readPanelConfig();
          if (cfg.enabled) await applyPanelRuntimeFromConfig();
          await msg.edit({ text: `✅ 端口: <code>${port}</code>`, parseMode: "html" });
          return;
        }

        if (sub === "bind" || sub === "host") {
          const host = rest[0]?.trim();
          if (!host) {
            await msg.edit({ text: "❌ 请提供监听地址，如 0.0.0.0 或 127.0.0.1", parseMode: "html" });
            return;
          }
          await updatePanelConfig({ bindHost: host });
          const cfg = await readPanelConfig();
          if (cfg.enabled) await applyPanelRuntimeFromConfig();
          await msg.edit({ text: `✅ 监听: <code>${htmlEscape(host)}</code>`, parseMode: "html" });
          return;
        }

        if (sub === "name") {
          const name = rest.join(" ").trim();
          if (!name) {
            await msg.edit({ text: "❌ 请提供显示名", parseMode: "html" });
            return;
          }
          await updatePanelConfig({ displayName: name });
          await msg.edit({ text: `✅ 显示名: <b>${htmlEscape(name)}</b>`, parseMode: "html" });
          return;
        }

        if (sub === "admin" || sub === "admins") {
          const action = (rest[0] || "list").toLowerCase();
          if (action === "list" || action === "ls") {
            const admins = await listPanelAdmins();
            const ownerId = await getOwnerId();
            if (!admins.length) {
              await msg.edit({
                text:
                  `👥 Panel 管理员\n• Owner: <code>${ownerId ?? "未知"}</code>（始终允许）\n• 额外: 无`,
                parseMode: "html",
              });
              return;
            }
            const lines = admins.map(
              (a) =>
                `• <code>${a.userId}</code>${a.note ? ` — ${htmlEscape(a.note)}` : ""}`,
            );
            await msg.edit({
              text:
                `👥 Panel 管理员\n• Owner: <code>${ownerId ?? "未知"}</code>\n${lines.join("\n")}`,
              parseMode: "html",
            });
            return;
          }
          if (action === "add") {
            const uid = Number(rest[1]);
            const note = rest.slice(2).join(" ").trim() || undefined;
            if (!Number.isFinite(uid) || uid <= 0) {
              await msg.edit({
                text:
                  `❌ 用法: <code>${mainPrefix}panel admin add &lt;userid&gt; [备注]</code>`,
                parseMode: "html",
              });
              return;
            }
            const admins = await addPanelAdmin(uid, note);
            await msg.edit({
              text:
                `✅ 已添加 <code>${uid}</code>\n当前额外管理员 ${admins.length} 人`,
              parseMode: "html",
            });
            return;
          }
          if (action === "del" || action === "rm" || action === "remove") {
            const uid = Number(rest[1]);
            if (!Number.isFinite(uid) || uid <= 0) {
              await msg.edit({
                text:
                  `❌ 用法: <code>${mainPrefix}panel admin del &lt;userid&gt;</code>`,
                parseMode: "html",
              });
              return;
            }
            const admins = await removePanelAdmin(uid);
            await msg.edit({
              text:
                `✅ 已移除 <code>${uid}</code>\n当前额外管理员 ${admins.length} 人`,
              parseMode: "html",
            });
            return;
          }
          await msg.edit({
            text:
              `用法:\n<code>${mainPrefix}panel admin list</code>\n<code>${mainPrefix}panel admin add &lt;id&gt;</code>\n<code>${mainPrefix}panel admin del &lt;id&gt;</code>`,
            parseMode: "html",
          });
          return;
        }

        if (sub === "open" || sub === "link") {
          const cfg = await readPanelConfig();
          if (!cfg.enabled) {
            await msg.edit({
              text: `❌ Panel 未开启，先 <code>${mainPrefix}panel on</code>`,
              parseMode: "html",
            });
            return;
          }
          // For cloudflare tunnel mode, use tunnelUrl if available
          const effectiveUrl = cfg.publicBaseUrl || cfg.tunnelUrl;
          if (!effectiveUrl) {
            await msg.edit({
              text:
                `❌ 未设置公网地址\n<code>${mainPrefix}panel url https://...</code> 或 <code>${mainPrefix}panel tunnel on</code>`,
              parseMode: "html",
            });
            return;
          }
          if (!isBotRunning()) {
            await msg.edit({
              text:
                `⚠️ Bot 未运行。检查 token 后重试 <code>${mainPrefix}panel on</code>`,
              parseMode: "html",
            });
            return;
          }
          await msg.edit({
            text:
              `✅ 在 Panel Bot 中发送 /start 或 /panel 即可打开小程序\n🔗 <code>${htmlEscape(effectiveUrl)}</code>`,
            parseMode: "html",
          });
          return;
        }

        if (sub === "restart") {
          const cfg = await readPanelConfig();
          if (!cfg.enabled) {
            await msg.edit({ text: "❌ Panel 未开启", parseMode: "html" });
            return;
          }
          const result = await applyPanelRuntimeFromConfig();
          await msg.edit({
            text:
              `✅ 面板服务已重启（HTTP/Bot）\n• HTTP: ${result.http ? "✅" : "❌"} ${result.bind || ""}\n• Bot: ${result.bot ? "✅" : "❌"}`,
            parseMode: "html",
          });
          return;
        }

        await msg.edit({
          text: `❌ 未知子命令 <code>${htmlEscape(sub)}</code>\n\n${HELP}`,
          parseMode: "html",
        });
      } catch (e: unknown) {
        logger.error("[panel] command error", e);
        await msg.edit({
          text: `❌ ${htmlEscape(e instanceof Error ? e.message : String(e))}`,
          parseMode: "html",
        });
      }
    },
  };
}

export default new PanelPlugin();