import { Plugin, isValidPlugin } from "@utils/pluginBase";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import path from "path";
import fs from "fs";
import { Api } from "teleproto";
import { safeGetReplyMessage } from "@utils/safeGetMessages";
import { openStore } from "@utils/lowdbStore";
import { getPrefixes } from "@utils/pluginManager";
import { tryGetCurrentGenerationContext } from "@utils/runtimeManager";
import { htmlEscape } from "@utils/htmlEscape";
import {
  sendOrEditMessage,
  reloadAndFinalize,
} from "@utils/postReloadMessage";
import {
  getPluginCatalog,
  getPluginState,
  installPluginByName,
  updatePluginByName,
  uninstallPluginByName,
  enablePluginByName,
  disablePluginByName,
  classifyPluginSource,
  disabledPluginPath,
  listEnabledPluginNames,
  addRegisteredSource,
  removeRegisteredSource,
  fetchAndValidateSource,
  hashContent,
  isHighRiskPlugin,
  type PluginCatalog,
  type InstallOutcome,
} from "@utils/pluginCatalog";
import {
  isBuiltinPlugin,
  builtinPluginInfo,
  setBuiltinEnabled,
} from "@utils/builtinPlugins";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const MAX_MESSAGE_LENGTH = 4000;

interface PluginRecord {
  url: string;
  desc?: string;
  _updatedAt: number;
  /** sha256 of content last written by TPM install/update; used to detect local edits */
  _contentHash?: string;
}

type Database = Record<string, PluginRecord>;

const PLUGIN_PATH = path.join(process.cwd(), "plugins");
const REPO_LINK = "https://github.com/EAlyce/Musegram";

class EntityManager {
  private count = 0;
  private readonly LIMIT = 100;
  private readonly IMPORTANT_TAGS = ['blockquote', 'a', 'b', 'i', 'u'];
  
  canAdd(tag: string): boolean {
    if (this.IMPORTANT_TAGS.includes(tag)) {
      return true;
    }
    return this.count < this.LIMIT;
  }
  
  add(tag: string) {
    this.count++;
  }
  
  getCount(): number {
    return this.count;
  }
  
  hasReachedLimit(): boolean {
    return this.count >= this.LIMIT;
  }
}

function codeTag(value: string): string {
  return `<code>${htmlEscape(value)}</code>`;
}

function hashPluginContent(content: string): string {
  return hashContent(content);
}

function formatInstallOutcome(outcome: InstallOutcome): string {
  const version = outcome.version ? ` v${outcome.version}` : "";
  const lines: string[] = [];
  if (outcome.action === "installed-disabled" || outcome.enabled === false) {
    lines.push(
      `插件 ${outcome.name}${version} 已安装，未启用（自动${outcome.autoKinds?.length ? outcome.autoKinds.join("/") : "副作用"}类插件禁止默认启用）`,
    );
    lines.push(`启用: ${mainPrefix}tpm enable ${outcome.name}`);
  } else if (outcome.action === "remote") {
    lines.push(`插件 ${outcome.name}${version} 已从远程下载并启用`);
  } else if (outcome.action === "updated") {
    lines.push(`插件 ${outcome.name} 已更新到${version || "远程版本"}并重新加载`);
  } else if (outcome.action === "local-newer") {
    const remote = outcome.remoteVersion ? `，远程为 v${outcome.remoteVersion}` : "";
    lines.push(
      `插件 ${outcome.name} 本地版本${version}高于远程${remote}，未覆盖，已启用本地副本`,
    );
  } else if (outcome.action === "already") {
    lines.push(`插件 ${outcome.name}${version} 已启用，无需重复安装`);
    if (outcome.thirdParty) {
      lines.push(`⚠️ 该插件为 [第三方] 版本，未覆盖`);
    }
  } else {
    lines.push(`插件 ${outcome.name}${version} 已用本地副本启用（与远程版本一致）`);
  }
  if (outcome.backupPath) {
    lines.push(`⚠️ 原 [第三方] 版本已备份到: ${outcome.backupPath}`);
  }
  if (outcome.thirdParty && outcome.sourceName) {
    const perms = outcome.permissions?.length
      ? ` · 权限: ${outcome.permissions.join("/")}`
      : "";
    lines.push(
      `[第三方] 来源: ${outcome.sourceName}${outcome.author ? ` · 作者: ${outcome.author}` : ""}${perms}`,
    );
  }
  if (outcome.risk === "high") lines.push(`⚠️ 高危插件（risk=high）`);
  if (outcome.warning) lines.push(`⚠️ ${outcome.warning}`);
  return lines.join("\n");
}

async function recordInstalledPlugin(
  name: string,
  catalog: PluginCatalog,
): Promise<void> {
  try {
    const db = await getDatabase();
    const entry = catalog[name];
    const filePath = path.join(PLUGIN_PATH, `${name}.ts`);
    const content = fs.existsSync(filePath)
      ? fs.readFileSync(filePath, "utf8")
      : "";
    db.data[name] = {
      url: entry?.url || db.data[name]?.url || "",
      desc: entry?.desc || db.data[name]?.desc,
      _updatedAt: Date.now(),
      ...(content ? { _contentHash: hashPluginContent(content) } : {}),
    };
    await db.write();
  } catch (error) {
    console.error(`[TPM] 记录插件信息失败: ${error}`);
  }
}

/**
 * 在调用 loadPlugins() 之后写最终状态消息。
 * 委托 @utils/postReloadMessage.reloadAndFinalize：
 * snapshot peerId+msgId → reload → 用新 client 编辑最终文案。
 */

async function updateProgressMessage(
  msg: Api.Message,
  text: string,
  options?: { parseMode?: string; linkPreview?: boolean }
): Promise<boolean> {
  const messageOptions = {
    text,
    parseMode: options?.parseMode || undefined,
    linkPreview: options?.linkPreview !== false,
  };

  try {
    await msg.edit(messageOptions);
    return true;
  } catch (error) {
    console.log(`[TPM] 编辑进度消息失败，静默继续: ${error}`);
    return false;
  }
}

function splitLongText(text: string, maxLength: number = MAX_MESSAGE_LENGTH): string[] {
  if (text.length <= maxLength) {
    return [text];
  }

  const messages: string[] = [];
  const lines = text.split('\n');
  let currentMessage = '';

  for (const line of lines) {
    if (line.length > maxLength) {
      if (currentMessage) {
        messages.push(currentMessage);
        currentMessage = '';
      }
      for (let i = 0; i < line.length; i += maxLength) {
        messages.push(line.substring(i, i + maxLength));
      }
      continue;
    }

    if (currentMessage.length + line.length + 1 > maxLength) {
      messages.push(currentMessage);
      currentMessage = line;
    } else {
      currentMessage += (currentMessage ? '\n' : '') + line;
    }
  }

  if (currentMessage) {
    messages.push(currentMessage);
  }

  return messages;
}

async function sendLongMessage(
  msg: Api.Message,
  text: string,
  options?: { parseMode?: string; linkPreview?: boolean },
  isEdit: boolean = true,
  footer?: string
): Promise<void> {
  const messages = splitLongText(text);
  
  if (messages.length === 0) {
    return;
  }

  const messageOptions = {
    parseMode: options?.parseMode || undefined,
    linkPreview: options?.linkPreview !== false,
  };

  // Footer must go on the LAST part. Appending to part[0] overflows Telegram's
  // 4096 limit when the body already spans multiple messages, so the repo link
  // (and totals) get truncated / never reach the user-visible last bubble.
  if (footer) {
    const lastIdx = messages.length - 1;
    const candidate = `${messages[lastIdx]}\n${footer}`;
    if (candidate.length <= MAX_MESSAGE_LENGTH) {
      messages[lastIdx] = candidate;
    } else {
      messages.push(footer.replace(/^\n+/, ""));
    }
  }

  const firstMessage = messages[0];

  if (isEdit) {
    try {
      await msg.edit({
        text: firstMessage,
        ...messageOptions,
      });
    } catch (error) {
      await msg.client?.sendMessage(msg.peerId, {
        message: firstMessage,
        ...messageOptions,
        replyTo: msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId,
      });
    }
  } else {
    await msg.client?.sendMessage(msg.peerId, {
      message: firstMessage,
      ...messageOptions,
      replyTo: msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId,
    });
  }

  for (let i = 1; i < messages.length; i++) {
    await msg.reply({
      message: messages[i],
      ...messageOptions,
    });
  }
}


/** Local plugin .ts basenames under plugins/ (exclude backups / types). */
function listLocalPluginNames(): string[] {
  return listEnabledPluginNames();
}

/**
 * Always rebuild the installed-plugin DB from disk + remote catalog.
 * Scans plugins/*.ts, fetches remote plugins.json, and writes a fresh
 * record set so tpm ls / update always reflect reality.
 */
async function rebuildPluginDb(
  db: Awaited<ReturnType<typeof getDatabase>>,
): Promise<{ count: number; catalog: PluginCatalog; origin: string }> {
  const localNames = listLocalPluginNames();
  const { catalog, origin } = await getPluginCatalog();
  if (Object.keys(catalog).length === 0) {
    console.error("[TPM] 获取远程插件目录失败，重建使用旧记录");
    return { count: 0, catalog, origin };
  }

  const now = Date.now();
  const oldData = JSON.parse(JSON.stringify(db.data));
  db.data = {};

  for (const name of localNames) {
    const entry = catalog[name];
    if (entry?.url) {
      db.data[name] = {
        url: entry.url,
        desc: entry.desc || oldData[name]?.desc || "暂无描述",
        _updatedAt: oldData[name]?._updatedAt || now,
        ...(oldData[name]?._contentHash
          ? { _contentHash: oldData[name]._contentHash }
          : {}),
      };
    } else if (oldData[name]) {
      db.data[name] = { ...oldData[name] };
      console.log(`[TPM] 本地插件 ${name} 无远程记录，保留旧记录`);
    } else {
      console.log(`[TPM] 本地插件 ${name} 无远程记录且无旧记录，跳过`);
    }
  }

  await db.write();
  console.log(`[TPM] 插件数据库已重建: ${Object.keys(db.data).length} 条记录 (${localNames.length} 个本地文件)`);
  return { count: Object.keys(db.data).length, catalog, origin };
}

async function getDatabase() {
  const filePath = path.join(createDirectoryInAssets("tpm"), "plugins.json");
  const db = await openStore<Database>(filePath, {});
  return db;
}

async function getMediaFileName(msg: any): Promise<string> {
  const metadata = msg.media as any;
  const attributes = metadata?.document?.attributes;
  if (!attributes || attributes.length === 0) {
    throw new Error("Message media has no document attributes");
  }
  return attributes[0].fileName;
}

async function lifecycleDelay(ms: number, label: string): Promise<void> {
  const lifecycle = tryGetCurrentGenerationContext();
  if (lifecycle) {
    await lifecycle.delay(ms, { label });
    return;
  }
  await new Promise((resolve) => setTimeout(resolve, ms));
}

async function installRemotePlugin(
  plugin: string,
  msg: Api.Message,
  confirmHighRisk = false,
) {
  const statusMsg = await sendOrEditMessage(msg, `正在安装插件 ${plugin}...`);
  const { catalog, origin } = await getPluginCatalog();
  if (Object.keys(catalog).length === 0 && !fs.existsSync(path.join(process.cwd(), "plugins-available", `${plugin}.ts`))) {
    await sendOrEditMessage(statusMsg, "无法获取远程插件库（官方和自定义源均失败）");
    return;
  }
  try {
    const outcome = await installPluginByName(plugin, catalog, {
      confirmHighRisk,
    });
    await recordInstalledPlugin(plugin, catalog);
    const offlineNote =
      origin === "local"
        ? "\n（远程清单不可达，已用本地清单/本地副本）"
        : "";
    await reloadAndFinalize(
      statusMsg,
      formatInstallOutcome(outcome) + offlineNote,
    );
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    await sendOrEditMessage(
      statusMsg,
      isHighRiskPlugin(plugin, catalog[plugin]) && !confirmHighRisk
        ? `⚠️ 插件 ${plugin} 为高危插件（risk=high），未安装。\n二次确认安装请再发: ${mainPrefix}tpm i ${plugin} -f`
        : message,
    );
  }
}

async function installAllPlugins(msg: Api.Message) {
  const statusMsg = await sendOrEditMessage(msg, "🔍 正在获取远程插件列表...");
  try {
    const { catalog } = await getPluginCatalog();
    const plugins = Object.keys(catalog);
    if (plugins.length === 0) {
      await sendOrEditMessage(statusMsg, "❌ 无法获取远程插件库（官方和自定义源均失败）");
      return;
    }
    const skippedHighRisk = plugins.filter((name) =>
      isHighRiskPlugin(name, catalog[name]),
    );
    const targets = plugins.filter(
      (name) => !isHighRiskPlugin(name, catalog[name]),
    );
    await installPluginBatch(targets, catalog, statusMsg, {
      skippedHighRisk,
    });
  } catch (error) {
    await sendOrEditMessage(statusMsg, `❌ 批量安装失败: ${error}`);
    console.error("[TPM] 批量安装插件失败:", error);
  }
}

async function installMultiplePlugins(
  pluginNames: string[],
  msg: Api.Message,
  confirmHighRisk = false,
) {
  if (pluginNames.length === 0) {
    await sendOrEditMessage(msg, "❌ 未提供要安装的插件名称");
    return;
  }
  const statusMsg = await sendOrEditMessage(msg, "🔍 正在获取远程插件列表...", {
    parseMode: "html",
  });
  try {
    const { catalog } = await getPluginCatalog();
    if (Object.keys(catalog).length === 0) {
      await sendOrEditMessage(statusMsg, "❌ 无法获取远程插件库");
      return;
    }
    await installPluginBatch(pluginNames, catalog, statusMsg, {
      confirmHighRisk,
    });
  } catch (error) {
    await sendOrEditMessage(statusMsg, `❌ 批量安装失败: ${error}`);
    console.error("[TPM] 批量安装插件失败:", error);
  }
}

async function installPluginBatch(
  pluginNames: string[],
  catalog: PluginCatalog,
  statusMsg: Api.Message,
  opts?: { confirmHighRisk?: boolean; skippedHighRisk?: string[] },
): Promise<void> {
  const totalPlugins = pluginNames.length;
  let installedCount = 0;
  let failedCount = 0;
  const failedPlugins: string[] = [];
  const backupNotes: string[] = [];
  const disabledNames: string[] = [];

  await sendOrEditMessage(
    statusMsg,
    `📦 开始安装 ${totalPlugins} 个插件...\n\n🔄 进度: 0/${totalPlugins} (0%)`,
    { parseMode: "html" },
  );

  for (let i = 0; i < pluginNames.length; i++) {
    const pluginName = pluginNames[i];
    const progress = Math.round(((i + 1) / totalPlugins) * 100);
    const progressBar = htmlEscape(generateProgressBar(progress));
    try {
      if ([0, pluginNames.length - 1].includes(i) || i % 2 === 0) {
        await sendOrEditMessage(
          statusMsg,
          `📦 正在安装插件: ${codeTag(pluginName)}\n\n${progressBar}\n🔄 进度: ${i + 1}/${totalPlugins} (${progress}%)\n✅ 成功: ${installedCount}\n❌ 失败: ${failedCount}`,
          { parseMode: "html" },
        );
      }
      const outcome = await installPluginByName(pluginName, catalog, {
        confirmHighRisk: opts?.confirmHighRisk,
      });
      await recordInstalledPlugin(pluginName, catalog);
      if (outcome.backupPath) {
        backupNotes.push(`${pluginName} [第三方] 备份: ${outcome.backupPath}`);
      }
      if (outcome.enabled === false) disabledNames.push(pluginName);
      installedCount++;
      await lifecycleDelay(100, "tpm:batch-install-throttle");
    } catch (error) {
      failedCount++;
      failedPlugins.push(
        `${pluginName} (${error instanceof Error ? error.message : String(error)})`,
      );
      console.error(`[TPM] 安装插件 ${pluginName} 失败:`, error);
    }
  }

  let resultMsg = `🎉 <b>批量安装完成!</b>\n\n${generateProgressBar(100)}\n\n📊 <b>安装统计:</b>\n✅ 成功安装: ${installedCount}/${totalPlugins}\n❌ 安装失败: ${failedCount}/${totalPlugins}`;
  if (backupNotes.length > 0) {
    resultMsg += `\n\n⚠️ <b>第三方版本备份:</b>\n• ${backupNotes.slice(0, 5).map(htmlEscape).join("\n• ")}`;
  }
  if (failedPlugins.length > 0) {
    const failedList = failedPlugins.slice(0, 5).map(htmlEscape).join("\n• ");
    const moreFailures =
      failedPlugins.length > 5
        ? `\n• ... 还有 ${failedPlugins.length - 5} 个失败`
        : "";
    resultMsg += `\n\n❌ <b>失败列表:</b>\n• ${failedList}${moreFailures}`;
  }
  if (opts?.skippedHighRisk?.length) {
    resultMsg += `\n\n⚠️ <b>已跳过高危插件（risk=high）:</b>\n• ${opts.skippedHighRisk.map(htmlEscape).join("\n• ")}\n单独安装需二次确认: <code>${mainPrefix}tpm i 插件名 -f</code>`;
  }
  if (disabledNames.length > 0) {
    resultMsg += `\n\n⏸ <b>已安装未启用（自动类，禁止默认启用）:</b>\n• ${disabledNames.slice(0, 10).map(htmlEscape).join("\n• ")}\n逐个启用: <code>${mainPrefix}tpm enable 插件名</code>`;
  }
  resultMsg += `\n\n🔄 插件已重新加载，可以开始使用!`;
  await reloadAndFinalize(statusMsg, resultMsg, { parseMode: "html" });
}

function generateProgressBar(percentage: number, length: number = 20): string {
  const filled = Math.round((percentage / 100) * length);
  const empty = length - filled;
  const bar = "█".repeat(filled) + "░".repeat(empty);
  return `🔄 当前进度: [${bar}] ${percentage}%`;
}

async function installPlugin(args: string[], msg: Api.Message) {
  if (args.length === 1) {
    if (msg.isReply) {
      const replied = await safeGetReplyMessage(msg);
      if (replied?.media) {
        const fileName = await getMediaFileName(replied);
        
        if (!fileName.endsWith(".ts")) {
          await sendOrEditMessage(msg, `❌ 文件格式错误\n文件不是有效插件`);
          return;
        }
        
        const pluginName = fileName.replace(".ts", "");
        const statusMsg = await sendOrEditMessage(msg, `🔍 正在验证插件 ${pluginName} ...`);
        // Land in plugins-disabled first: auto side-effect plugins must
        // not be enabled by installing; pure command plugins move on.
        fs.mkdirSync(path.dirname(disabledPluginPath(pluginName)), {
          recursive: true,
        });
        const filePath = disabledPluginPath(pluginName);

        await msg.client?.downloadMedia(replied, { outputFile: filePath });
        
        try {
          const pluginModule = require(filePath);
          const pluginInstance = pluginModule.default || pluginModule;
          
          if (!isValidPlugin(pluginInstance)) {
            if (fs.existsSync(filePath)) {
              fs.unlinkSync(filePath);
            }
            await sendOrEditMessage(statusMsg, `❌ 插件验证失败\n文件不是有效插件`);
            return;
          }
        } catch (error) {
          if (fs.existsSync(filePath)) {
            fs.unlinkSync(filePath);
          }
          await sendOrEditMessage(statusMsg, `❌ 插件加载失败\n错误信息:\n${error instanceof Error ? error.message : String(error)}`);
          return;
        }

        await sendOrEditMessage(statusMsg, `✅ 验证通过，正在安装插件 ${pluginName} ...`);

        let overrideMessage = "";
        try {
          const db = await getDatabase();
          if (db.data[pluginName]) {
            delete db.data[pluginName];
            await db.write();
            overrideMessage = `\n⚠️ 已覆盖之前已安装的远程插件\n若需保持更新, 请 ${codeTag(`${mainPrefix}tpm i ${pluginName}`)}`;
            console.log(`[TPM] 已从数据库中清除同名插件记录: ${pluginName}`);
          }
        } catch (error) {
          console.error(`[TPM] 清除数据库记录失败: ${error}`);
        }

        const cls = classifyPluginSource(
          fs.readFileSync(filePath, "utf8"),
        );
        if (cls.auto) {
          await reloadAndFinalize(
            statusMsg,
            `✅ 插件 ${htmlEscape(pluginName)} 已安装，未启用（自动${cls.kinds.join("/")}类插件禁止默认启用）\n启用: <code>${mainPrefix}tpm enable ${htmlEscape(pluginName)}</code>${overrideMessage}`,
            { parseMode: "html" }
          );
        } else {
          fs.mkdirSync(PLUGIN_PATH, { recursive: true });
          fs.renameSync(filePath, path.join(PLUGIN_PATH, fileName));
          await reloadAndFinalize(
            statusMsg,
            `✅ 插件 ${htmlEscape(pluginName)} 已安装并加载成功${overrideMessage}`,
            { parseMode: "html" }
          );
        }
      } else {
        await sendOrEditMessage(msg, "请回复一个插件文件");
      }
    } else {
      await sendOrEditMessage(msg, "请回复某个插件文件或提供 tpm 包名");
    }
  } else {
    const confirmHighRisk = args.includes("-f") || args.includes("--force");
    const pluginNames = args
      .slice(1)
      .filter((name) => name !== "-f" && name !== "--force");

    if (pluginNames.length === 1 && pluginNames[0] === "all") {
      await installAllPlugins(msg);
    } else if (pluginNames.length === 1) {
      await installRemotePlugin(pluginNames[0], msg, confirmHighRisk);
    } else {
      await installMultiplePlugins(pluginNames, msg, confirmHighRisk);
    }
  }
}

async function uninstallPlugin(plugin: string, msg: Api.Message) {
  if (!plugin) {
    await sendOrEditMessage(msg, "请提供要卸载的插件名称");
    return;
  }
  const statusMsg = await sendOrEditMessage(msg, `正在卸载插件 ${plugin}...`);
  const { catalog } = await getPluginCatalog();
  let finalText: string;
  try {
    const outcome = uninstallPluginByName(plugin, catalog);
    try {
      const db = await getDatabase();
      if (db.data[plugin]) {
        delete db.data[plugin];
        await db.write();
      }
    } catch (error) {
      console.error(`[TPM] 删除插件数据库记录失败: ${error}`);
    }
    finalText = outcome.thirdParty
      ? `插件 ${plugin} [第三方] 已卸载，文件已移入备份: ${outcome.movedTo}`
      : `插件 ${plugin} 已卸载，文件已移回 ${outcome.movedTo}`;
  } catch (error) {
    finalText = error instanceof Error ? error.message : String(error);
  }
  await reloadAndFinalize(statusMsg, finalText);
}

async function uninstallMultiplePlugins(
  pluginNames: string[],
  msg: Api.Message,
) {
  if (!pluginNames || pluginNames.length === 0) {
    await sendOrEditMessage(msg, "请提供要卸载的插件名称");
    return;
  }
  const { catalog } = await getPluginCatalog();
  const results: { name: string; success: boolean; reason?: string; movedTo?: string; thirdParty?: boolean }[] = [];
  const statusMsg = await sendOrEditMessage(
    msg,
    `开始卸载 ${pluginNames.length} 个插件...\n${generateProgressBar(0)} 0/${pluginNames.length}`,
  );
  const db = await getDatabase();
  for (let i = 0; i < pluginNames.length; i++) {
    const pluginName = pluginNames[i].trim();
    if (!pluginName) {
      results.push({ name: pluginNames[i], success: false, reason: "插件名称为空" });
    } else {
      try {
        const outcome = uninstallPluginByName(pluginName, catalog);
        if (db.data[pluginName]) delete db.data[pluginName];
        results.push({
          name: pluginName,
          success: true,
          movedTo: outcome.movedTo,
          thirdParty: outcome.thirdParty,
        });
      } catch (error) {
        results.push({
          name: pluginName,
          success: false,
          reason: error instanceof Error ? error.message : String(error),
        });
      }
    }
    await sendOrEditMessage(
      statusMsg,
      `卸载插件中...\n${generateProgressBar(Math.round(((i + 1) / pluginNames.length) * 100))} ${i + 1}/${pluginNames.length}\n当前: ${pluginName}`,
    );
  }
  await db.write();

  const success = results.filter((r) => r.success);
  const failed = results.filter((r) => !r.success);
  let resultText = `\n📊 卸载完成\n\n✅ 成功: ${success.length}\n❌ 失败: ${failed.length}\n\n`;
  if (success.length > 0) {
    resultText += `✅ 已卸载:\n${success
      .map((r) => `  • ${r.name}${r.thirdParty ? " [第三方]" : ""} → ${r.movedTo}`)
      .join("\n")}\n\n`;
  }
  if (failed.length > 0) {
    resultText += `❌ 卸载失败:\n${failed.map((r) => `  • ${r.name}: ${r.reason}`).join("\n")}`;
  }
  await reloadAndFinalize(statusMsg, resultText);
}

async function uninstallAllPlugins(msg: Api.Message) {
  try {
    const statusMsg = await sendOrEditMessage(msg, "⚠️ 正在卸载全部插件并刷新缓存...");
    const { catalog } = await getPluginCatalog();
    const localNames = listLocalPluginNames();
    let movedOfficial = 0;
    const thirdPartyBackups: string[] = [];
    const failed: string[] = [];
    for (const name of localNames) {
      try {
        const outcome = uninstallPluginByName(name, catalog);
        if (outcome.thirdParty) thirdPartyBackups.push(`${name} → ${outcome.movedTo}`);
        else movedOfficial++;
      } catch (e) {
        failed.push(`${name} (${e instanceof Error ? e.message : String(e)})`);
      }
    }
    try {
      const db = await getDatabase();
      for (const k of Object.keys(db.data)) delete db.data[k];
      await db.write();
    } catch (e) {
      console.error("[TPM] 清空数据库失败:", e);
    }
    let text =
      `✅ 已卸载全部插件并刷新缓存\n\n` +
      `📦 官方插件移回 plugins-available/: ${movedOfficial}\n` +
      `🗄 [第三方] 插件移入备份: ${thirdPartyBackups.length}`;
    if (thirdPartyBackups.length) {
      text += `\n• ${thirdPartyBackups.slice(0, 10).map(htmlEscape).join("\n• ")}`;
      if (thirdPartyBackups.length > 10)
        text += `\n• ... 还有 ${thirdPartyBackups.length - 10} 个`;
    }
    if (failed.length) {
      text += `\n❌ 失败: ${failed.length}\n• ${failed.slice(0, 10).map(htmlEscape).join("\n• ")}`;
    }
    await reloadAndFinalize(statusMsg, text, { parseMode: "html" });
  } catch (error) {
    console.error("[TPM] 清空插件目录失败:", error);
    await sendOrEditMessage(msg, `❌ 清空插件目录失败: ${error}`);
  }
}

async function uploadPlugin(args: string[], msg: Api.Message) {
  const pluginName = args[1];
  if (!pluginName) {
    await sendOrEditMessage(msg, "请提供插件名称");
    return;
  }
  const pluginPath = path.join(PLUGIN_PATH, `${pluginName}.ts`);
  if (!fs.existsSync(pluginPath)) {
    await sendOrEditMessage(msg, `未找到插件 ${pluginName}`);
    return;
  }
  
  const statusMsg = await sendOrEditMessage(msg, `正在上传插件 ${pluginName}...`);
  
  const sendOptions: any = {
    file: pluginPath,
    thumb: path.join(process.cwd(), "musegram.png"),
    caption: `**Musegram plugin ${pluginName}.**`,
  };

  if (msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId) {
    sendOptions.replyTo = msg.replyTo?.replyToTopId || msg.replyTo?.replyToMsgId;
  }

  await msg.client?.sendFile(msg.peerId, sendOptions);
  
  if (statusMsg.id !== msg.id) {
    await statusMsg.delete({ revoke: false });
  } else {
    await msg.delete({ revoke: false });
  }
}

async function search(msg: Api.Message) {
  const text = msg.message;
  const parts = text.trim().split(/\s+/);
  const keyword = parts.length > 2 ? parts[2].toLowerCase() : "";
  
  try {
    const statusMsg = await sendOrEditMessage(msg, keyword ? `🔍 正在搜索插件: ${keyword}` : "🔍 正在获取插件列表...");
    const { catalog: remotePlugins } = await getPluginCatalog();
    if (Object.keys(remotePlugins).length === 0) {
      await sendOrEditMessage(statusMsg, "❌ 无法获取远程插件库");
      return;
    }
    const pluginNames = Object.keys(remotePlugins);

    const localPlugins = new Set<string>();
    try {
      if (fs.existsSync(PLUGIN_PATH)) {
        const files = fs.readdirSync(PLUGIN_PATH);
        files.forEach((file) => {
          if (file.endsWith(".ts") && !file.includes("backup")) {
            localPlugins.add(file.replace(".ts", ""));
          }
        });
      }
    } catch (error) {
      console.error("[TPM] 读取本地插件失败:", error);
    }

    const db = await getDatabase();
    const dbPlugins = db.data;

    const localOnlyNames = [...localPlugins].filter(
      (name) => !remotePlugins[name] && !isBuiltinPlugin(name),
    );
    const allNames = [...pluginNames, ...localOnlyNames];
    const filteredPlugins = keyword
      ? allNames.filter(name => {
          const pluginData = remotePlugins[name];
          const nameMatch = name.toLowerCase().includes(keyword);
          const descMatch = pluginData?.desc?.toLowerCase().includes(keyword) || false;
          return nameMatch || descMatch;
        })
      : allNames;
    
    const totalPlugins = filteredPlugins.length;
    
    if (totalPlugins === 0 && keyword) {
      await sendOrEditMessage(statusMsg, `🔍 未找到包含 "<b>${htmlEscape(keyword)}</b>" 的插件`, { parseMode: "html" });
      return;
    }

    let installedCount = 0;
    let localOnlyCount = 0;
    let notInstalledCount = 0;
    let thirdPartyCount = 0;

    const entityMgr = new EntityManager();
    
    // 预留重要标签的位置
    entityMgr.add('b'); // 标题
    entityMgr.add('b'); // 统计标题
    entityMgr.add('b'); // 搜索关键词
    entityMgr.add('b'); // 搜索结果标题
    entityMgr.add('blockquote'); // 插件列表
    entityMgr.add('b'); // 快捷操作标题
    entityMgr.add('code'); // 第一个命令
    entityMgr.add('code'); // 第二个命令
    entityMgr.add('code'); // 第三个命令
    entityMgr.add('code'); // 第四个命令
    entityMgr.add('code'); // 第五个命令
    entityMgr.add('code'); // 第六个命令
    entityMgr.add('b'); // 仓库标题

    const highlightMatch = (text: string) => {
      const escapedText = htmlEscape(text);
      if (!keyword) return escapedText;
      const escapedKeyword = htmlEscape(keyword);
      const regex = new RegExp(`(${escapedKeyword.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')})`, 'gi');
      return escapedText.replace(regex, '<b>$1</b>');
    };

    function getPluginStatus(pluginName: string) {
      const hasLocal = localPlugins.has(pluginName);
      const state = getPluginState(pluginName, remotePlugins);
      if (state.thirdParty) thirdPartyCount++;
      if (hasLocal && state.inCatalog && !state.thirdParty) {
        installedCount++;
        return { status: "✅", label: "已安装", state } as const;
      } else if (hasLocal) {
        localOnlyCount++;
        return { status: "🔶", label: "本地", state } as const;
      } else {
        notInstalledCount++;
        return { status: "❌", label: "未安装", state } as const;
      }
    }

    const pluginLines: string[] = [];
    for (const plugin of filteredPlugins) {
      const pluginData = remotePlugins[plugin];
      const { status, state } = getPluginStatus(plugin);
      const description = pluginData?.desc || dbPlugins[plugin]?.desc || "暂无描述";
      
      const highlightedName = highlightMatch(plugin);
      const highlightedDesc = highlightMatch(description);
      
      const allowCodeTag = entityMgr.canAdd('code');
      const nameTag = allowCodeTag && !keyword ? codeTag(plugin) : highlightedName;
      
      const versionTag = state.remoteVersion
        ? ` v${state.remoteVersion}${state.hasUpdate ? ` (本地 v${state.localVersion || "?"}，有更新)` : ""}`
        : state.localVersion
          ? ` v${state.localVersion}`
          : "";
      const thirdPartyTag = state.modified
        ? " [已修改/第三方]"
        : state.thirdParty
          ? " [第三方]"
          : "";
      const riskTag = isHighRiskPlugin(plugin, pluginData) ? " [高危]" : "";
      pluginLines.push(`${status} ${nameTag}${thirdPartyTag}${riskTag}${versionTag} - ${highlightedDesc}`);
      
      if (allowCodeTag) {
        entityMgr.add('code');
      }
      
      if (keyword) {
        entityMgr.add('b');
      }
    }

    let statsInfo = `📊 <b>插件统计:</b>\n`;
    if (keyword) {
      statsInfo += `• 搜索关键词: "<b>${htmlEscape(keyword)}</b>"\n`;
    }
    statsInfo += `• 总计: ${totalPlugins} 个插件\n`;
    statsInfo += `• ✅ 已安装: ${installedCount} 个\n`;
    statsInfo += `• 🔶 本地同名: ${localOnlyCount} 个\n`;
    statsInfo += `• ❌ 未安装: ${notInstalledCount} 个\n`;
    statsInfo += `• ⚠️ [第三方]: ${thirdPartyCount} 个`;

    const installTip = `\n💡 <b>快捷操作:</b>\n` +
      `• <code>${mainPrefix}tpm i [名称1] [名称2 ...]</code> 安装/批量安装\n` +
      `• <code>${mainPrefix}tpm i all</code> 全部安装（跳过高危）\n` +
      `• <code>${mainPrefix}tpm update</code> 更新已装\n` +
      `• <code>${mainPrefix}tpm ls</code> 查看记录\n` +
      `• <code>${mainPrefix}tpm rm [名称]</code> 卸载\n` +
      `• <code>${mainPrefix}tpm rm all</code> 卸载全部（官方移回 plugins-available，第三方移入备份）`;

    const repoLink = `\n🔗 <b>插件仓库:</b> <a href="${REPO_LINK}">Musegram</a>`;

    const title = keyword ? `🔍 搜索 "${htmlEscape(keyword)}" 结果` : `🔍 远程插件列表`;
    const fullMessage = [
      `${title}`,
      `━━━━━━━━━━━━━━━━━`,
      "",
      statsInfo,
      "",
      keyword ? `📦 <b>搜索结果:</b>` : `📦 <b>插件详情:</b>`,
      `<blockquote expandable>${pluginLines.join("\n")}</blockquote>`,
    ].join("\n");

    const footer = installTip + repoLink;

    await sendLongMessage(statusMsg, fullMessage, { parseMode: "html", linkPreview: false }, true, footer);
  } catch (error) {
    console.error("[TPM] 搜索插件失败:", error);
    await sendOrEditMessage(msg, `❌ 搜索插件失败: ${error}`);
  }
}

async function showPluginRecords(msg: Api.Message, verbose?: boolean) {
  try {
    const statusMsg = await sendOrEditMessage(msg, "📚 正在读取插件数据...");
    const db = await getDatabase();
    const { catalog } = await rebuildPluginDb(db);
    const dbNames = Object.keys(db.data).filter((n) => !isBuiltinPlugin(n));

    let filePlugins: string[] = [];
    try {
      if (fs.existsSync(PLUGIN_PATH)) {
        filePlugins = fs
          .readdirSync(PLUGIN_PATH)
          .filter(
            (f) =>
              f.endsWith(".ts") &&
              !f.includes("backup") &&
              !f.endsWith(".d.ts") &&
              !f.startsWith("_")
          )
          .map((f) => f.replace(/\.ts$/, ""))
          .filter((n) => !isBuiltinPlugin(n));
      }
    } catch (err) {
      console.error("[TPM] 读取本地插件目录失败:", err);
    }

    const notInDb = filePlugins.filter((n) => !dbNames.includes(n));

    const sortedPlugins = dbNames
      .map((name) => ({ name, ...db.data[name] }))
      .sort((a, b) => a._updatedAt - b._updatedAt);

    const entityMgr = new EntityManager();
    
    entityMgr.add('b');
    entityMgr.add('b');
    entityMgr.add('b');
    entityMgr.add('b');
    entityMgr.add('b');
    entityMgr.add('blockquote');
    entityMgr.add('blockquote');

    const dbLinesSimple: string[] = [];
    const dbLinesVerbose: string[] = [];
    
    for (const p of sortedPlugins) {
      const allowCodeTag = entityMgr.canAdd('code');
      
      const state = getPluginState(p.name, catalog);
      const stateTag = `${state.modified ? " [已修改/第三方]" : state.thirdParty ? " [第三方]" : ""}${state.risk === "high" ? " [高危]" : ""}${state.localVersion ? ` v${state.localVersion}` : ""}${state.hasUpdate ? ` (远程 v${state.remoteVersion}，有更新)` : ""}`;
      if (verbose) {
        const updateTime = new Date(p._updatedAt).toLocaleString("zh-CN");
        const desc = p.desc ? `\n📝 ${htmlEscape(p.desc)}` : "";
        const nameTag = allowCodeTag ? codeTag(p.name) : htmlEscape(p.name);
        const urlTag = allowCodeTag ? codeTag(p.url) : htmlEscape(p.url);
        dbLinesVerbose.push(`${nameTag}${stateTag} 🕒 ${updateTime}${desc}\n🔗 ${urlTag}`);
        
        if (allowCodeTag) {
          entityMgr.add('code');
          entityMgr.add('code');
        }
      } else {
        const nameTag = allowCodeTag ? codeTag(p.name) : htmlEscape(p.name);
        dbLinesSimple.push(`${nameTag}${stateTag}${p.desc ? ` - ${htmlEscape(p.desc)}` : ""}`);
        
        if (allowCodeTag) {
          entityMgr.add('code');
        }
      }
    }

    const localLinesSimple: string[] = [];
    const localLinesVerbose: string[] = [];
    
    for (const name of notInDb) {
      const allowCodeTag = entityMgr.canAdd('code');
      const localState = getPluginState(name, catalog);
      const nameTag =
        (allowCodeTag ? codeTag(name) : htmlEscape(name)) +
        (localState.modified
          ? " [已修改/第三方]"
          : localState.thirdParty
            ? " [第三方]"
            : "") +
        (localState.risk === "high" ? " [高危]" : "") +
        (localState.localVersion ? ` v${localState.localVersion}` : "");
      
      if (verbose) {
        const filePath = path.join(PLUGIN_PATH, `${name}.ts`);
        let mtime = "未知";
        try {
          const stat = fs.statSync(filePath);
          mtime = stat.mtime.toLocaleString("zh-CN");
        } catch (statErr) {
          console.debug(`[tpm] stat 失败于 ${name}: ${String(statErr)}`);
        }
        localLinesVerbose.push(`${nameTag} 🗄 ${mtime}`);
      } else {
        localLinesSimple.push(nameTag);
      }
      
      if (allowCodeTag) {
        entityMgr.add('code');
      }
    }

    const tip = verbose
      ? ""
      : `💡 可使用 <code>${mainPrefix}tpm ls -v</code> 查看详情信息`;

    const dbLines = verbose ? dbLinesVerbose : dbLinesSimple;
    const localLines = verbose ? localLinesVerbose : localLinesSimple;

    const messageParts: string[] = [];
    
    messageParts.push(`📚 <b>插件记录</b>`);
    messageParts.push(`━━━━━━━━━━━━━━━━━`);
    
    if (tip) {
      messageParts.push("", tip);
      entityMgr.add('code');
    }
    
    if (dbNames.length > 0) {
      messageParts.push("", `📦 <b>远程插件记录 (${dbNames.length}个):</b>`);
      messageParts.push(`<blockquote expandable>${dbLines.join("\n")}</blockquote>`);
    } else {
      messageParts.push("", `📦 <b>远程插件记录:</b> (空)`);
    }
    
    if (notInDb.length > 0) {
      messageParts.push("", `🗂 <b>本地插件 (${notInDb.length}个):</b>`);
      messageParts.push(`<blockquote expandable>${localLines.join("\n")}</blockquote>`);
    }
    
    const footer = [
      "",
      `━━━━━━━━━━━━━━━━━`,
      `📊 总计: ${dbNames.length + notInDb.length} 个插件`,
      "", `🔗 <b>插件仓库:</b> <a href="${REPO_LINK}">Musegram</a>`,
    ].join("\n");
    const fullMessage = messageParts.join("\n");
    
    await sendLongMessage(statusMsg, fullMessage, { parseMode: "html", linkPreview: false }, true, footer);
  } catch (error) {
    console.error("[TPM] 读取插件数据库失败:", error);
    await sendOrEditMessage(msg, `❌ 读取数据库失败: ${error}`);
  }
}

export async function updateAllPlugins(
  msg: Api.Message,
  opts?: { silent?: boolean; force?: boolean; only?: string },
): Promise<{ failedCount: number; statusPeerId?: any; statusMsgId?: number }> {
  const silent = !!opts?.silent;
  const force = !!opts?.force;
  let statusMsg: Api.Message = msg;
  let canEdit = !silent;
  if (!silent) {
    statusMsg = await sendOrEditMessage(msg, "🔍 正在检查待更新的插件...");
  }

  try {
    const db = await getDatabase();
    const { catalog, origin } = await rebuildPluginDb(db);
    const enabledNames = listLocalPluginNames();
    const targets = opts?.only
      ? enabledNames.filter((name) => name === opts.only)
      : enabledNames;

    if (opts?.only && targets.length === 0) {
      if (!silent) {
        await sendOrEditMessage(
          statusMsg,
          `📦 插件 ${opts.only} 未启用，无可更新内容。可用 <code>${mainPrefix}tpm i ${opts.only}</code> 启用。`,
          { parseMode: "html" },
        );
      }
      return { failedCount: 0 };
    }
    if (targets.length === 0) {
      if (!silent) {
        await sendOrEditMessage(
          statusMsg,
          "📦 没有可更新的插件记录\n\n" +
            "本地 plugins 目录为空。\n" +
            `可用 <code>${mainPrefix}tpm install &lt;插件名&gt;</code> 安装后再更新。`,
        );
      }
      return { failedCount: 0 };
    }

    let updatedCount = 0;
    let failedCount = 0;
    let skipCount = 0;
    const failedPlugins: string[] = [];
    const updatedLines: string[] = [];
    const thirdPartyLines: string[] = [];

    if (canEdit) {
      canEdit = await updateProgressMessage(
        statusMsg,
        `📦 开始更新 ${targets.length} 个插件...\n\n🔄 进度: 0/${targets.length} (0%)`,
        { parseMode: "html" },
      );
    }

    for (let i = 0; i < targets.length; i++) {
      const pluginName = targets[i];
      const progress = Math.round(((i + 1) / targets.length) * 100);
      const progressBar = htmlEscape(generateProgressBar(progress));
      try {
        if (canEdit && ([0, targets.length - 1].includes(i) || i % 2 === 0)) {
          canEdit = await updateProgressMessage(
            statusMsg,
            `📦 正在更新插件: ${codeTag(pluginName)}\n\n${progressBar}\n🔄 进度: ${i + 1}/${targets.length} (${progress}%)\n✅ 成功: ${updatedCount}\n⏭️ 跳过: ${skipCount}\n❌ 失败: ${failedCount}`,
            { parseMode: "html" },
          );
        }
        const stateBefore = getPluginState(pluginName, catalog);
        const outcome = await updatePluginByName(pluginName, catalog, { force });
        if (!outcome) {
          skipCount++;
          if (stateBefore.thirdParty) {
            thirdPartyLines.push(
              `${pluginName} ${stateBefore.modified ? "[已修改/第三方]" : "[第三方]"}${stateBefore.localVersion ? ` v${stateBefore.localVersion}` : ""}：未覆盖${force ? "" : `（强制恢复官方版: ${mainPrefix}tpm update ${pluginName} -f）`}`,
            );
          }
          continue;
        }
        await recordInstalledPlugin(pluginName, catalog);
        updatedCount++;
        updatedLines.push(
          `${pluginName}${outcome.version ? ` → v${outcome.version}` : ""}`,
        );
        if (outcome.backupPath) {
          thirdPartyLines.push(
            `${pluginName} [第三方] 原版本已备份到: ${outcome.backupPath}`,
          );
        }
        await lifecycleDelay(100, "tpm:update-throttle");
      } catch (error) {
        failedCount++;
        failedPlugins.push(
          `${pluginName} (${error instanceof Error ? error.message : String(error)})`,
        );
        console.error(`[TPM] 更新插件 ${pluginName} 失败:`, error);
      }
    }

    const statusPeerId =
      statusMsg.chatId != null ? String(statusMsg.chatId) : statusMsg.peerId;
    const statusMsgId = statusMsg.id;

    if (updatedCount === 0 && silent) {
      console.log("[TPM] 更新跳过: 无变化，跳过 reload");
      return { failedCount: 0, statusPeerId, statusMsgId };
    }

    let finalText = `✅ 更新完成 (成功${updatedCount}个, 跳过${skipCount}个, 失败${failedCount}个)`;
    if (updatedLines.length > 0) {
      finalText += `\n\n📦 已更新:\n• ${updatedLines.slice(0, 20).map(htmlEscape).join("\n• ")}`;
      if (updatedLines.length > 20)
        finalText += `\n• ... 还有 ${updatedLines.length - 20} 个`;
    }
    if (thirdPartyLines.length > 0) {
      finalText += `\n\n⚠️ [第三方] 插件:\n• ${thirdPartyLines.slice(0, 20).map(htmlEscape).join("\n• ")}`;
      if (thirdPartyLines.length > 20)
        finalText += `\n• ... 还有 ${thirdPartyLines.length - 20} 个`;
    }
    if (failedPlugins.length > 0) {
      finalText += `\n\n❌ 失败:\n• ${failedPlugins.slice(0, 10).map(htmlEscape).join("\n• ")}`;
    }
    if (origin === "local") {
      finalText += "\n\n（远程清单不可达，已用本地清单）";
    }

    if (silent) {
      if (updatedCount > 0) {
        try {
          const { loadPlugins } = require("@utils/pluginManager");
          await loadPlugins();
        } catch (e) {
          console.error("[TPM] silent reload failed:", e);
        }
      }
    } else {
      await reloadAndFinalize(statusMsg, finalText, { parseMode: "html" });
    }
    console.log(`[TPM] 更新完成。统计: 成功${updatedCount}个, 跳过${skipCount}个, 失败${failedCount}个`);
    return { failedCount, statusPeerId, statusMsgId };
  } catch (error) {
    console.error("[TPM] 一键更新失败:", error);
    if (!silent) {
      try {
        await statusMsg.edit({
          text: `❌ 一键更新失败: ${htmlEscape(String(error))}`,
          parseMode: "html",
        });
      } catch (editError) {
        console.log(`[TPM] 错误消息编辑失败: ${editError}`);
      }
    }
    return { failedCount: 1, statusPeerId: statusMsg?.peerId, statusMsgId: statusMsg?.id };
  }
}

async function handleSourceCommand(args: string[], msg: Api.Message): Promise<void> {
  const subCmd = args[1];

  if (!subCmd) {
    const { sources } = await getPluginCatalog();
    const lines = sources.map((src) => {
      const tag = src.official ? "官方源" : "[第三方源]";
      const state = src.error
        ? `拉取失败: ${src.error}`
        : `${src.pluginCount} 个插件${src.legacy && !src.official ? " · 旧格式" : ""}`;
      return `${tag} <b>${htmlEscape(src.name)}</b> (${codeTag(src.id)})\n作者: ${htmlEscape(src.author)} · ${htmlEscape(state)}\n${codeTag(src.url)}`;
    });
    await sendOrEditMessage(
      msg,
      `🗄️ <b>插件源</b>\n\n${lines.join("\n\n")}\n\n添加: <code>${mainPrefix}tpm source add &lt;仓库URL&gt;</code>\n移除单个: <code>${mainPrefix}tpm source remove &lt;源id&gt;</code>\n清除全部第三方源: <code>${mainPrefix}tpm source remove all</code>`,
      { parseMode: "html" },
    );
    return;
  }

  if (subCmd === "add") {
    const url = args[2];
    if (!url) {
      await sendOrEditMessage(msg, "❌ 请提供 GitHub 仓库地址\n如: <code>tpm source add https://github.com/xxx/xxx</code>", { parseMode: "html" });
      return;
    }
    try {
      new URL(url);
    } catch {
      await sendOrEditMessage(msg, "❌ URL 格式无效");
      return;
    }
    const statusMsg = await sendOrEditMessage(msg, "🔍 正在验证第三方插件源...");
    try {
      const parsed = await fetchAndValidateSource(url);
      await addRegisteredSource(url, {
        id: parsed.meta.id,
        name: parsed.meta.name,
      });
      const count = Object.keys(parsed.plugins).length;
      const warn = parsed.warnings.length
        ? `\n⚠️ ${parsed.warnings.slice(0, 5).map(htmlEscape).join("\n⚠️ ")}`
        : "";
      await reloadAndFinalize(
        statusMsg,
        `✅ <b>第三方插件源已添加</b>\n\n[第三方源] <b>${htmlEscape(parsed.meta.name)}</b> (${codeTag(parsed.meta.id)})\n作者: ${htmlEscape(parsed.meta.author)} · ${count} 个插件${parsed.meta.legacy ? " · 旧格式" : ""}\n🔗 ${codeTag(url)}${warn}\n\n💡 商城按源标签页收纳；同名插件优先使用后添加源版本，第三方插件红色标记`,
        { parseMode: "html" },
      );
    } catch (error: unknown) {
      await sendOrEditMessage(
        statusMsg,
        `❌ 第三方插件源验证失败: ${htmlEscape(error instanceof Error ? error.message : String(error))}\n请确认仓库可访问且包含符合标准格式的 plugins.json`,
        { parseMode: "html" },
      );
    }
    return;
  }

  if (subCmd === "remove") {
    const target = args[2];
    if (!target) {
      const { sources } = await getPluginCatalog();
      const third = sources.filter((x) => !x.official);
      await sendOrEditMessage(
        msg,
        `❌ 请指定要移除的源 id，未清除任何源\n移除单个: <code>${mainPrefix}tpm source remove &lt;源id&gt;</code>\n清除全部第三方源: <code>${mainPrefix}tpm source remove all</code>${third.length ? `\n当前第三方源: ${third.map((x) => codeTag(x.id)).join("、")}` : "\n当前没有第三方源"}`,
        { parseMode: "html" },
      );
      return;
    }
    const { removed, remaining } = await removeRegisteredSource(
      target === "all" ? undefined : target,
    );
    if (!removed.length) {
      await sendOrEditMessage(
        msg,
        target === "all"
          ? "当前没有设置第三方插件源"
          : `未找到第三方插件源: ${codeTag(target)}`,
        { parseMode: "html" },
      );
      return;
    }
    await reloadAndFinalize(
      await sendOrEditMessage(msg, "🗑️ 正在移除第三方插件源..."),
      `✅ 已移除 ${removed.length} 个第三方插件源，剩余 ${remaining.length} 个`,
    );
    return;
  }

  await sendOrEditMessage(msg, `❌ 未知 source 子命令: ${codeTag(subCmd)}\n\n用法:\n• <code>${mainPrefix}tpm source add &lt;url&gt;</code> - 添加第三方源\n• <code>${mainPrefix}tpm source remove &lt;源id&gt;</code> - 移除单个\n• <code>${mainPrefix}tpm source remove all</code> - 清除全部第三方源\n• <code>${mainPrefix}tpm source</code> - 查看全部插件源`, { parseMode: "html" });
}

async function setPluginEnabled(
  names: string[],
  enable: boolean,
  msg: Api.Message,
) {
  if (names.length === 0) {
    await sendOrEditMessage(
      msg,
      `请提供要${enable ? "启用" : "停用"}的插件名称`,
    );
    return;
  }
  const lines: string[] = [];
  for (const name of names) {
    try {
      const info = builtinPluginInfo(name);
      if (info) {
        if (info.core) {
          lines.push(`插件 ${name} 为核心内置，始终启用`);
          continue;
        }
        setBuiltinEnabled(name, enable);
        lines.push(`插件 ${name} 已${enable ? "启用" : "停用"}（内置）`);
      } else if (enable) {
        const r = enablePluginByName(name);
        lines.push(
          r.alreadyEnabled
            ? `插件 ${name} 已在启用状态`
            : `插件 ${name} 已启用`,
        );
      } else {
        const r = disablePluginByName(name);
        lines.push(
          r.alreadyDisabled
            ? `插件 ${name} 已在停用状态`
            : `插件 ${name} 已停用（文件保留，可随时启用）`,
        );
      }
    } catch (e) {
      lines.push(
        `插件 ${name} ${enable ? "启用" : "停用"}失败: ${e instanceof Error ? e.message : String(e)}`,
      );
    }
  }
  await reloadAndFinalize(msg, lines.join("\n"));
}

class TpmPlugin extends Plugin {

  description: string = `<b>📦 Musegram 插件管理器 (TPM)</b>

<b>🔍 查看插件:</b>
• <code>${mainPrefix}tpm search</code> (别名: <code>s</code>) - 显示远程插件列表
• <code>${mainPrefix}tpm ls</code> (别名: <code>list</code>) - 查看已安装记录
• <code>${mainPrefix}tpm ls -v</code> - 查看详细记录

<b>⬇️ 安装插件:</b>
• <code>${mainPrefix}tpm i [插件名]</code> (别名: <code>install</code>) - 安装单个插件
• <code>${mainPrefix}tpm i [插件名1] [插件名2]</code> - 安装多个插件
• <code>${mainPrefix}tpm i all</code> - 一键安装全部远程插件（跳过高危插件并列出）
• <code>${mainPrefix}tpm i [高危插件名] -f</code> - 二次确认安装单个高危插件
• <code>${mainPrefix}tpm i</code> (回复插件文件) - 安装本地插件文件
• <code>${mainPrefix}tpm enable [插件名]</code> - 启用插件（自动监听/定时类插件安装后默认关闭，必须用此指令或面板按钮启用；内置插件同样适用）
• <code>${mainPrefix}tpm disable [插件名]</code> - 停用插件（文件保留）

<b>🔄 更新插件:</b>
• <code>${mainPrefix}tpm update</code> (别名: <code>ua</code>) - 一键更新所有已启用的插件（先比远程版本，有新版才下载）
• <code>${mainPrefix}tpm update [插件名]</code> - 更新单个插件
• <code>${mainPrefix}tpm update -f</code> - 强制更新（覆盖 [第三方]/本地修改版本，覆盖前备份到 backups/third-party/ 并告知路径）

<b>🗑️ 卸载插件:</b>
• <code>${mainPrefix}tpm rm [插件名]</code> (别名: <code>remove</code>) - 卸载单个插件（官方移回 plugins-available/，[第三方] 移入 backups/ 并告知路径，不直接删除）
• <code>${mainPrefix}tpm rm [插件名1] [插件名2]</code> - 卸载多个插件
• <code>${mainPrefix}tpm rm all</code> - 卸载全部插件并刷新本地缓存

<b>⬆️ 上传插件:</b>
• <code>${mainPrefix}tpm upload [插件名]</code> (别名: <code>ul</code>) - 上传指定插件文件

<b>🗄️ 插件源:</b>
• <code>${mainPrefix}tpm source add &lt;giturl&gt;</code> - 添加第三方插件源（可多个）
• <code>${mainPrefix}tpm source remove &lt;源id&gt;</code> - 移除单个第三方源
• <code>${mainPrefix}tpm source remove all</code> - 清除全部第三方源
• <code>${mainPrefix}tpm source</code> - 查看全部插件源`;

  ignoreEdited: boolean = true;

  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    tpm: async (msg) => {
      const text = msg.message;
      const [, ...args] = text.split(" ");
      if (args.length === 0) {
        await sendOrEditMessage(msg, this.description, { parseMode: "html" });
        return;
      }
      const cmd = args[0];
      if (cmd === "install" || cmd === "i") {
        await installPlugin(args, msg);
      } else if (cmd === "enable" || cmd === "disable") {
        await setPluginEnabled(args.slice(1), cmd === "enable", msg);
      } else if (cmd === "remove" || cmd === "rm") {
        const pluginNames = args.slice(1);
        if (pluginNames.length === 0) {
          await msg.edit({ text: "请提供要卸载的插件名称" });
        } else if (pluginNames.length === 1) {
          const name = pluginNames[0].toLowerCase();
          if (name === "all") {
            await uninstallAllPlugins(msg);
          } else {
            await uninstallPlugin(pluginNames[0], msg);
          }
        } else {
          await uninstallMultiplePlugins(pluginNames, msg);
        }
      } else if (cmd == "upload" || cmd == "ul") {
        await uploadPlugin(args, msg);
      } else if (cmd === "search" || cmd === "s") {
        await search(msg);
      } else if (cmd === "list" || cmd === "ls") {
        await showPluginRecords(
          msg,
          ["-v", "--verbose"].includes(args[1])
        );
      } else if (cmd === "update" || cmd === "ua") {
        const force = args.includes("-f") || args.includes("--force");
        const only = args
          .slice(1)
          .find((a) => a !== "-f" && a !== "--force" && a.toLowerCase() !== "all");
        await updateAllPlugins(msg, { force, only });
      } else if (cmd === "source") {
        await handleSourceCommand(args, msg);
      } else {
        await sendOrEditMessage(msg, `❌ 未知命令: ${codeTag(cmd)}\n\n${this.description}`, { parseMode: "html" });
      }
    },
  };
}

export default new TpmPlugin();

if (require.main === module) {
  const args = process.argv.slice(2);
  if (args.length === 0 || args?.[0] !== "install" || args?.length < 2) {
    console.log("Usage: node tpm.ts install plugin1 plugin2 ...");
  }
  installPlugin(args, {
    edit: async ({ text }: any) => {
      console.log(text);
    },
  } as any)
    .then(() => {
      console.log("Plugins processed successfully");
    })
    .catch((error) => {
      console.error("Error processing plugins:", error);
    });
}
