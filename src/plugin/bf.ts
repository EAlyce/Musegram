import { Plugin, type PluginRuntimeContext, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { Api } from "teleproto";
import { safeGetMessages } from "@utils/safeGetMessages";
import { getGlobalClient } from "@utils/runtimeManager";
import { createDirectoryInAssets } from "@utils/pathHelpers";
import * as fs from "fs";
import * as path from "path";
import * as crypto from "crypto";
import * as os from "os";
import { spawn, type ChildProcess } from "child_process";
import { openStore, type Store } from "@utils/lowdbStore";
import { getPrefixes } from "@utils/pluginManager";
import type { GenerationContext } from "@utils/generationContext";
import { tryGetCurrentGenerationContext } from "@utils/runtimeManager";
import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
// 时区设置
const CN_TIME_ZONE = "Asia/Shanghai";

function formatCN(date: Date): string {
  return date.toLocaleString("zh-CN", { timeZone: CN_TIME_ZONE });
}

async function formatEntity(
  target: any,
  mention?: boolean,
  throwErrorIfFailed?: boolean
) {
  const client = await getGlobalClient();
  if (!client) throw new Error("Telegram 客户端未初始化");
  if (!target) throw new Error("无效的目标");
  let id: any;
  let entity: any;
  try {
    entity = target?.className
      ? target
      : ((await client?.getEntity(target)) as any);
    if (!entity) throw new Error("无法获取 entity");
    id = entity.id;
    if (!id) throw new Error("无法获取 entity id");
  } catch (e: any) {
    console.error(e);
    if (throwErrorIfFailed)
      throw new Error(
        `无法获取 ${target} 的 entity: ${e?.message || "未知错误"}`
      );
  }
  const displayParts: string[] = [];

  if (entity?.title) displayParts.push(htmlEscape(entity.title));
  if (entity?.firstName) displayParts.push(htmlEscape(entity.firstName));
  if (entity?.lastName) displayParts.push(htmlEscape(entity.lastName));
  if (entity?.username)
    displayParts.push(
      mention ? `@${htmlEscape(entity.username)}` : `<code>@${htmlEscape(entity.username)}</code>`
    );

  if (id) {
    displayParts.push(
      entity instanceof Api.User
        ? `<a href="tg://user?id=${id}">${id}</a>`
        : `<a href="https://t.me/c/${id}">${id}</a>`
    );
  } else if (!target?.className) {
    displayParts.push(`<code>${htmlEscape(target)}</code>`);
  }

  return {
    id,
    entity,
    display: displayParts.join(" ").trim(),
  };
}

// 类型定义
interface BackupConfig {
  target_chat_ids: string[];
}

interface FileInfo {
  file_name: string;
  file_size: number;
  message_id: number;
  chat_id: number;
  date: string;
}

// 配置管理类
class ConfigManager {
  private static db: Store<BackupConfig> | null = null;

  static async getDB(): Promise<Store<BackupConfig>> {
    if (!this.db) {
      const configDir = createDirectoryInAssets("bf");
      const configPath = path.join(configDir, "bf_config.json");
      this.db = await openStore<BackupConfig>(configPath, { target_chat_ids: [] });
      await this.db.read();
    }
    return this.db;
  }

  static async getTargets(): Promise<string[]> {
    const db = await this.getDB();
    return db.data.target_chat_ids || [];
  }

  static async setTargets(targets: string[]): Promise<void> {
    const db = await this.getDB();
    db.data.target_chat_ids = targets;
    await db.write();
  }

  static async addTargets(newTargets: string[]): Promise<string[]> {
    const current = await this.getTargets();
    const combined = [...new Set([...current, ...newTargets])];
    await this.setTargets(combined);
    return combined;
  }

  static async removeTarget(target: string): Promise<string[]> {
    if (target === "all") {
      await this.setTargets([]);
      return [];
    }
    const current = await this.getTargets();
    const filtered = current.filter((t) => t !== target);
    await this.setTargets(filtered);
    return filtered;
  }

  static cleanup(): void {
    this.db = null;
  }
}

// 工具函数
function sanitizeFilename(filename: string): string {
  return filename.replace(/[^a-zA-Z0-9_.-]/g, "_").substring(0, 100);
}

function generateBackupName(): string {
  const timestamp = new Date()
    .toISOString()
    .replace(/[-:]/g, "")
    .replace(/\..+/, "")
    .replace("T", "_");
  const randomId = crypto.randomBytes(4).toString("hex");
  return sanitizeFilename(`musegram_backup_${timestamp}_${randomId}.tar.gz`);
}

function abortError(reason?: unknown): Error {
  if (reason instanceof Error) return reason;
  if (typeof reason === "string") return new Error(reason);
  return new Error("Backup operation aborted");
}

function throwIfAborted(lifecycle: GenerationContext): void {
  if (lifecycle.signal.aborted) {
    throw abortError(lifecycle.signal.reason);
  }
}

function trackChildProcess<T extends ChildProcess>(
  child: T,
  lifecycle: GenerationContext,
  label: string
): T {
  return lifecycle.trackChildProcess(child, { label }) as T;
}

// 创建备份压缩包
async function createBackup(
  dirs: string[],
  outputPath: string,
  lifecycle: GenerationContext
): Promise<void> {
  const tempDir = path.join(
    os.tmpdir(),
    `backup_${crypto.randomBytes(8).toString("hex")}`
  );
  const backupDir = path.join(tempDir, "musegram_backup");

  try {
    // 创建临时目录
    fs.mkdirSync(backupDir, { recursive: true });

    // 复制目录
    for (const dir of dirs) {
      if (!fs.existsSync(dir)) continue;

      const baseName = path.basename(dir);
      const targetDir = path.join(backupDir, baseName);

      if (baseName === "assets") copyConfigRecursive(dir, targetDir);
      else copyDirRecursive(dir, targetDir);
    }

    // 创建tar.gz
    await lifecycle.runTask(
      async () =>
        await new Promise<void>((resolve, reject) => {
          const tar = trackChildProcess(spawn("tar", [
            "-czf",
            outputPath,
            "-C",
            tempDir,
            "musegram_backup",
          ]), lifecycle, "bf:create-tar");

          tar.on("close", (code) => {
            if (code === 0) resolve();
            else reject(new Error(`tar exited with code ${code}`));
          });

          tar.on("error", reject);
          throwIfAborted(lifecycle);
        }),
      { label: "bf:create-tar" }
    );
  } finally {
    // 清理临时目录
    try {
      fs.rmSync(tempDir, { recursive: true, force: true });
    } catch (cleanupErr) {
      console.warn(`[bf] 临时目录清理失败: ${String(cleanupErr)}`);
    }
  }
}


const CONFIG_EXTS = new Set([".json", ".jsonl", ".db", ".sqlite", ".sqlite3", ".key", ".txt", ".pub", ".yaml", ".yml", ".toml", ".ini"]);
function copyConfigRecursive(src: string, dest: string): void {
  fs.mkdirSync(dest, { recursive: true });
  for (const entry of fs.readdirSync(src, { withFileTypes: true })) {
    if (entry.isSymbolicLink()) continue;
    const srcPath = path.join(src, entry.name);
    const destPath = path.join(dest, entry.name);
    if (entry.isDirectory()) copyConfigRecursive(srcPath, destPath);
    else if (CONFIG_EXTS.has(path.extname(entry.name).toLowerCase()) && !entry.name.includes(".bak") && !/^cache\./i.test(entry.name)) fs.copyFileSync(srcPath, destPath);
  }
}

// 递归复制目录
function copyDirRecursive(src: string, dest: string): void {
  fs.mkdirSync(dest, { recursive: true });

  const entries = fs.readdirSync(src, { withFileTypes: true });

  for (const entry of entries) {
    const srcPath = path.join(src, entry.name);
    const destPath = path.join(dest, entry.name);

    if (entry.isSymbolicLink()) {
      continue;
    } else if (entry.isDirectory()) {
      copyDirRecursive(srcPath, destPath);
    } else {
      fs.copyFileSync(srcPath, destPath);
    }
  }
}

// 解压备份文件
async function extractBackup(archivePath: string, lifecycle: GenerationContext): Promise<string> {
  const extractDir = path.join(os.tmpdir(), `extract_${Date.now()}`);
  fs.mkdirSync(extractDir, { recursive: true });

  const listTar = (args: string[]) =>
    lifecycle.runTask(
      async () =>
        await new Promise<string>((resolve, reject) => {
          const tar = trackChildProcess(spawn("tar", args), lifecycle, "bf:list-tar");
          let out = "";
          tar.stdout.on("data", (d) => { out += d; });
          tar.on("close", (code) => code === 0 ? resolve(out) : reject(new Error(`tar exited with code ${code}`)));
          tar.on("error", reject);
          throwIfAborted(lifecycle);
        }),
      { label: "bf:list-tar" }
    );
  const entries = (await listTar(["-tzf", archivePath])).split("\n").map((x) => x.trim()).filter(Boolean);
  if (entries.length === 0 || entries.length > 20000) throw new Error("备份条目数异常");
  for (const e of entries) {
    const norm = e.replace(/\/+$/, "");
    if (norm !== "musegram_backup" && !norm.startsWith("musegram_backup/")) throw new Error(`备份含非法路径: ${e}`);
    if (e.startsWith("/") || e.split("/").includes("..")) throw new Error(`备份含非法路径: ${e}`);
  }
  const verbose = await listTar(["-tvzf", archivePath]);
  for (const line of verbose.split("\n").filter(Boolean)) {
    if (line[0] !== "-" && line[0] !== "d") throw new Error("备份含链接/特殊文件，已拒绝");
  }

  await lifecycle.runTask(
    async () =>
      await new Promise<void>((resolve, reject) => {
        const tar = trackChildProcess(
          spawn("tar", ["-xzf", archivePath, "-C", extractDir, "--no-same-owner", "--no-same-permissions"]),
          lifecycle,
          "bf:extract-tar"
        );

        tar.on("close", (code) => {
          if (code === 0) resolve();
          else reject(new Error(`tar exited with code ${code}`));
        });

        tar.on("error", reject);
        throwIfAborted(lifecycle);
      }),
    { label: "bf:extract-tar" }
  );

  return extractDir;
}

// 恢复备份
async function restoreBackup(extractPath: string): Promise<void> {
  const programDir = process.cwd();
  const backupRoot = path.join(extractPath, "musegram_backup");

  if (!fs.existsSync(backupRoot)) {
    throw new Error("无效的备份文件格式");
  }

  // 创建当前状态备份
  const timestamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, -5);
  const currentBackupDir = path.join(
    programDir,
    `_restore_backup_${timestamp}`
  );
  fs.mkdirSync(currentBackupDir, { recursive: true });

  // 恢复 plugins 和 assets
  const dirs = ["plugins", "assets"];

  for (const dir of dirs) {
    const currentPath = path.join(programDir, dir);
    const backupPath = path.join(backupRoot, dir);
    const savePath = path.join(currentBackupDir, dir);

    if (fs.existsSync(currentPath)) {
      copyDirRecursive(currentPath, savePath);
      if (dir !== "assets") fs.rmSync(currentPath, { recursive: true, force: true });
    }

    // 恢复备份
    if (fs.existsSync(backupPath)) {
      copyDirRecursive(backupPath, currentPath);
    }
  }

  console.log(`恢复完成，原文件备份在: ${currentBackupDir}`);
}

const help_text = `<code>${mainPrefix}bf</code> - 标准备份（plugins + 插件配置）
<code>${mainPrefix}bf all</code> - 全量备份（整个程序目录，排除 node_modules/.git/session/temp/logs）
<code>${mainPrefix}bf set 对话ID</code> - 添加备份发送目标（持久）
<code>${mainPrefix}bf to 对话ID</code> - 仅本次备份发送到目标对话
<code>${mainPrefix}bf del 对话ID</code> - 删除一个备份发送目标
<code>${mainPrefix}bf del all</code> - 清空全部备份发送目标（注意与 <code>bf all</code> 全量备份不同）
<code>${mainPrefix}hf</code> - 回复 .tar.gz 备份文件消息后发送，恢复备份并自动重载插件
<code>${mainPrefix}hf help</code> - 查看恢复说明
未知参数只显示本帮助，不执行备份。无发送目标时备份发到收藏夹。`;

/** set/to 共用：解析对话 ID 列表，100 开头频道 ID 自动补负号 */
function parseTargetIds(raw: string[]): string[] {
  return raw
    .join(" ")
    .replace(/,/g, " ")
    .split(/\s+/)
    .filter(Boolean)
    .filter((id) => /^-?\d+$/.test(id))
    .map((id) => (/^100\d+$/.test(id) ? `-${id}` : id));
}

// 插件类
class BfPlugin extends Plugin {
  private lifecycle: GenerationContext | null = null;

  setup(context: PluginRuntimeContext): void {
    this.lifecycle = context.lifecycle;
  }

  cleanup(): void {
    this.lifecycle = null;
    ConfigManager.cleanup();
  }

  private getLifecycle(): GenerationContext {
    // Prefer setup()-injected lifecycle; fall back to the live runtime context
    // if setup() was skipped due to a sibling plugin's setup failure (avoids
    // the spurious "Backup plugin lifecycle is not initialized" error).
    let lifecycle = this.lifecycle;
    if (!lifecycle || lifecycle.signal.aborted) {
      const fallback = tryGetCurrentGenerationContext();
      if (fallback && !fallback.signal.aborted) {
        this.lifecycle = fallback;
        lifecycle = fallback;
      }
    }
    if (!lifecycle) {
      throw new Error("Backup plugin lifecycle is not initialized");
    }
    throwIfAborted(lifecycle);
    return lifecycle;
  }

  description = `\n📦 备份插件\n\n${help_text}

备注（外部插件 acron，非本插件命令）：若想实现定时备份, 可安装并使用 <code>${mainPrefix}tpm i acron</code>
每天2点自动备份(调用 <code>${mainPrefix}bf</code> 命令)

<pre>${mainPrefix}acron cmd 0 0 2 * * * me 定时备份
.bf</pre>
`;

  private panelBackupType = "standard";
  private panelResult = "";

  panelAdapter: PanelSettingsAdapter = {
    id: "bf",
    title: "bf 备份与恢复",
    description: "备份发送目标点选增删、备份类型二选一；恢复仍回复备份文件用 hf。无目标时发收藏夹。",
    category: "插件配置",
    icon: "📦",
    getSchema: (): PanelSettingField[] => [
      { key: "targets_status", label: "发送目标", type: "status" },
      { key: "targets", label: "备份发送目标", type: "tag-list", tagPlaceholder: "手动添加对话ID",
        pickSource: "chats", description: "点选添加；移除即删除该目标，清空即只发收藏夹" },
      { key: "backup_type", label: "备份类型", type: "select", default: "standard",
        options: [
          { value: "standard", label: "标准备份（plugins + 插件配置）" },
          { value: "all", label: "全量备份（整个程序目录）" },
        ] },
      { key: "backup_now", label: "立即备份", type: "action", actionLabel: "备份",
        description: "在收藏夹执行 bf 命令，结果与备份文件在收藏夹可见" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => {
      const targets = await ConfigManager.getTargets();
      return {
        targets_status: targets.length ? `${targets.length} 个目标` : "无目标（发收藏夹）",
        targets: targets.join(" "),
        backup_type: this.panelBackupType,
        __action_result: this.panelResult,
        __reload_schema: true,
      };
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      if (typeof patch.targets === "string") {
        const ids = parseTargetIds(patch.targets.split(/\s+/).filter(Boolean));
        await ConfigManager.setTargets([...new Set(ids)]);
      }
      if (patch.backup_type === "standard" || patch.backup_type === "all") {
        this.panelBackupType = patch.backup_type;
      }
      if (patch.__action === "backup_now") {
        const client = await getGlobalClient();
        if (!client) throw new Error("Telegram 客户端未初始化");
        await client.sendMessage("me", {
          message: this.panelBackupType === "all" ? `${mainPrefix}bf all` : `${mainPrefix}bf`,
        });
        this.panelResult = "✅ 已在收藏夹发起备份，结果见收藏夹";
      }
    },
  };

  cmdHandlers = {
    bf: async (msg: Api.Message) => {
      const lifecycle = this.getLifecycle();
      const args = (msg.message || "").trim().split(/\s+/).slice(1);
      const cmd = args[0] || "";

      // 设置目标
      if (cmd === "set") {
        if (args.length < 2) {
          await msg.edit({
            text: help_text,
            parseMode: "html",
          });
          return;
        }

        const valid = parseTargetIds(args.slice(1));

        if (valid.length === 0) {
          await msg.edit({ text: "❌ 无效的聊天ID", parseMode: "html" });
          return;
        }

        const targets = await ConfigManager.addTargets(valid);
        await msg.edit({
          text: `✅ 目标已更新: ${targets.join(", ") || "无"}`,
          parseMode: "html",
        });
        return;
      }

      // 删除目标
      if (cmd === "del") {
        if (args.length < 2) {
          await msg.edit({
            text: help_text,
            parseMode: "html",
          });
          return;
        }

        const target = args[1];
        const remaining = await ConfigManager.removeTarget(target);

        await msg.edit({
          text:
            target === "all"
              ? "✅ 已清空所有目标"
              : `✅ 已删除 ${target}\n当前目标: ${
                  remaining.join(", ") || "无"
                }`,
          parseMode: "html",
        });
        return;
      }

      // 支持一次性目标: .bf to 对话ID
      let oneTimeTargets: string[] | null = null;
      if (cmd === "to") {
        if (args.length < 2) {
          await msg.edit({
            text: help_text,
            parseMode: "html",
          });
          return;
        }
        const ids = parseTargetIds(args.slice(1));
        if (ids.length === 0) {
          await msg.edit({ text: "❌ 无效的聊天ID", parseMode: "html" });
          return;
        }
        oneTimeTargets = ids;
      }

      // 未知参数不落入备份（打错字不打包发送），只回帮助
      if (cmd !== "" && cmd !== "all" && cmd !== "to") {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }
      if (cmd === "all" && args.length > 1) {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }

      // 执行备份
      const client = await getGlobalClient();

      try {
        await msg.edit({ text: "🔄 正在创建备份...", parseMode: "html" });

        const programDir = process.cwd();
        const backupName = generateBackupName();
        const backupPath = path.join(os.tmpdir(), backupName);

        if (cmd === "all") {
          const parentDir = path.dirname(programDir);
          const dirName = path.basename(programDir);
          
          await lifecycle.runTask(
            async () =>
              await new Promise<void>((resolve, reject) => {
                  const tar = trackChildProcess(spawn("tar", [
                    "-cf",
                    "-",
                    "-C",
                    parentDir,
                    "--exclude=node_modules",
                    "--exclude=.git",
                    "--exclude=my_session",
                    "--exclude=temp",
                    "--exclude=logs",
                    dirName,
                  ], { stdio: ["pipe", "pipe", "pipe"] }), lifecycle, "bf:full-tar");

                  const gzip = trackChildProcess(
                    spawn("gzip", ["-1"], { stdio: ["pipe", "pipe", "pipe"] }),
                    lifecycle,
                    "bf:full-gzip"
                  );

                  const output = fs.createWriteStream(backupPath);

                  tar.stdout.pipe(gzip.stdin);
                  gzip.stdout.pipe(output);

                  let tarError = "";
                  let gzipError = "";
                  let settled = false;
                  tar.stderr.on("data", (d) => (tarError += d.toString()));
                  gzip.stderr.on("data", (d) => (gzipError += d.toString()));

                  const finish = (callback: () => void): void => {
                    if (settled) return;
                    settled = true;
                    callback();
                  };

                  output.on("finish", () => finish(() => resolve()));
                  output.on("error", (err) => finish(() => reject(err)));
                  tar.on("error", () => finish(() => reject(new Error(`tar process error: ${tarError}`))));
                  gzip.on("error", () => finish(() => reject(new Error(`gzip process error: ${gzipError}`))));
                  tar.on("close", (code) => {
                    if (code !== 0) finish(() => reject(new Error(`tar exited with code ${code}: ${tarError}`)));
                  });
                  gzip.on("close", (code) => {
                    if (code !== 0) finish(() => reject(new Error(`gzip exited with code ${code}: ${gzipError}`)));
                  });
                  throwIfAborted(lifecycle);
              }),
            { label: "bf:full-backup-pipeline" }
          );
        } else {
          const dirsToBackup = [
            path.join(programDir, "plugins"),
            path.join(programDir, "assets"),
          ].filter(fs.existsSync);

          if (dirsToBackup.length === 0) {
            await msg.edit({
              text: "❌ 没有找到可备份的目录",
              parseMode: "html",
            });
            return;
          }

          await createBackup(dirsToBackup, backupPath, lifecycle);
        }

        await msg.edit({ text: "📤 正在上传备份...", parseMode: "html" });

        const stats = fs.statSync(backupPath);
        const backupType = cmd === "all" ? "全量备份" : "标准备份";
        const contentDesc = cmd === "all" 
          ? "程序目录（排除node_modules等）"
          : "plugins + 插件配置";
        
        const caption =
          `📦 <b>Musegram ${backupType}</b>\n\n` +
          `🕐 <b>时间</b>: ${formatCN(new Date())}\n` +
          `📊 <b>大小</b>: ${(stats.size / 1024 / 1024).toFixed(2)} MB\n` +
          `📋 <b>内容</b>: ${contentDesc}`;

        // 上传文件
        const savedTargets = await ConfigManager.getTargets();
        const destinations =
          oneTimeTargets && oneTimeTargets.length > 0
            ? oneTimeTargets
            : savedTargets.length > 0
            ? savedTargets
            : ["me"];
        // Resolve all display names first, then send in parallel
        const destEntries = await Promise.all(
          destinations.map(async (dest) => {
            const { display } = await formatEntity(dest);
            return { dest, display };
          }),
        );
        const destDisplays = destEntries.map((e) => e.display);

        await Promise.all(
          destEntries.map(async ({ dest }) => {
            try {
              await client.sendFile(dest, {
                file: backupPath,
                caption,
                forceDocument: true,
                parseMode: "html",
              });
            } catch (err) {
              console.error(`发送到 ${dest} 失败:`, err);
              if (dest !== "me") {
                try {
                  await client.sendFile("me", {
                    file: backupPath,
                    caption: `⚠️ 发送到 ${dest} 失败\n\n${caption}`,
                    forceDocument: true,
                    parseMode: "html",
                  });
                } catch (fallbackErr) {
                  console.error(`备份回退发送到 me 也失败:`, fallbackErr);
                }
              }
            }
          }),
        );

        const backupTypeDisplay = cmd === "all" ? "全量备份" : "备份";
        const contentDisplay = cmd === "all" 
          ? "程序目录（排除node_modules等）"
          : "plugins + 插件配置";
        
        await msg.edit({
          text:
            `✅ <b>${backupTypeDisplay}完成</b>\n\n` +
            `🎯 <b>发送到</b>: ${destDisplays.join(", ")}\n` +
            `📦 <b>内容</b>: ${contentDisplay}\n` +
            `💾 <b>大小</b>: ${(stats.size / 1024 / 1024).toFixed(2)} MB`,
          parseMode: "html",
        });
      } catch (error) {
        await msg.edit({
          text: `❌ 备份失败: ${String(error)}`,
          parseMode: "html",
        });
      } finally {
        try {
          const backupName = generateBackupName().replace(/[^a-zA-Z0-9]/g, "");
          const tempFiles = fs.readdirSync(os.tmpdir()).filter(
            (f) => f.includes("musegram_backup") && f.endsWith(".tar.gz")
          );
          for (const f of tempFiles) {
            fs.unlinkSync(path.join(os.tmpdir(), f));
          }
        } catch (cleanupErr) {
          console.warn(`[bf] 临时备份文件清理失败: ${String(cleanupErr)}`);
        }
      }
    },

    hf: async (msg: Api.Message) => {
      const lifecycle = this.getLifecycle();
      const args = (msg.message || "").trim().split(/\s+/).slice(1);
      const cmd = args[0] || "";

      if (cmd === "help") {
        await msg.edit({
          text:
            "🔄 <b>Musegram 恢复系统</b>\n\n" +
            "📁 回复备份文件消息，发送 <code>hf</code> 恢复\n" +
            "📦 支持格式: .tar.gz 备份文件\n" +
            "🔄 恢复后会自动重载插件",
          parseMode: "html",
        });
        return;
      }

      if (!msg.replyTo) {
        await msg.edit({
          text: "❌ 请回复一个备份文件消息后使用 <code>hf</code>",
          parseMode: "html",
        });
        return;
      }

      const client = await getGlobalClient();

      try {
        // 获取回复的消息
        const messages = await safeGetMessages(client, msg.peerId, {
          ids: [msg.replyTo.replyToMsgId!],
        });

        const backupMsg = messages[0];
        if (!backupMsg?.file?.name?.endsWith(".tar.gz")) {
          await msg.edit({
            text: "❌ 回复的消息不是有效的备份文件",
            parseMode: "html",
          });
          return;
        }

        await msg.edit({ text: "📥 正在下载备份...", parseMode: "html" });

        // 下载文件
        const tempPath = path.join(os.tmpdir(), `restore_${Date.now()}.tar.gz`);
        const buffer = await client.downloadMedia(backupMsg);

        if (!buffer) {
          throw new Error("下载失败");
        }

        fs.writeFileSync(tempPath, buffer);

        await msg.edit({ text: "📦 正在解压备份...", parseMode: "html" });

        // 解压文件
        const extractPath = await extractBackup(tempPath, lifecycle);

        await msg.edit({ text: "🔄 正在恢复备份...", parseMode: "html" });

        // 恢复备份
        await restoreBackup(extractPath);

        // 清理临时文件
        try {
          fs.unlinkSync(tempPath);
          fs.rmSync(extractPath, { recursive: true, force: true });
        } catch (cleanupErr) {
          console.warn(`[bf] 恢复后: ${String(cleanupErr)}`);
        }

        // 尝试重载插件
        try {
          const pluginManager = require("@utils/pluginManager");
          if (pluginManager.loadPlugins) {
            await msg.edit({
              text: "✅ 恢复完成并已重载插件",
              parseMode: "html",
            });
            await pluginManager.loadPlugins();
          } else {
            await msg.edit({
              text: "✅ 恢复完成，请重启程序",
              parseMode: "html",
            });
          }
        } catch (reloadErr) {
          console.error("Failed to reload plugins after restore:", reloadErr);
          await msg.edit({
            text: "✅ 恢复完成，请重启程序",
            parseMode: "html",
          });
        }
      } catch (error) {
        await msg.edit({
          text: `❌ 恢复失败: ${String(error)}`,
          parseMode: "html",
        });
      }
    },
  };
}

export default new BfPlugin();
