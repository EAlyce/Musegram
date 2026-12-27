// @musegram-plugin-version: 1.0.2
import { Plugin } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import { Api } from "teleproto";
import { getGlobalClient } from "@utils/runtimeManager";
import * as fs from "fs/promises";
import * as path from "path";
import axios from "axios";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";

import { exec, execFile } from "child_process";
import { promisify } from "util";
import { safeGetReplyMessage } from "@utils/safeGetMessages";

import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const pluginName = "openlist";
const commandName = `${mainPrefix}${pluginName}`;

const execAsync = promisify(exec);
const execFileAsync = promisify(execFile);
const GH_BASE_DOWNLOAD = "https://github.com/OpenListTeam/OpenList/releases/latest/download";

const codeTag = (text: unknown): string => `<code>${htmlEscape(text)}</code>`;
const preTag = (text: unknown): string => `<pre>${htmlEscape(text)}</pre>`;

/**
 * 将 Telegram 提供的文件名压缩为一个安全路径段。
 * 先统一 Windows/Unix 分隔符再取 basename，并拒绝特殊点目录。
 */
function sanitizeMediaFileName(input: unknown): string {
  const normalized = String(input ?? "")
    .replace(/\\/g, "/")
    .replace(/[\u0000-\u001f\u007f]/g, "");
  const base = path.posix.basename(normalized).trim().replace(/[. ]+$/g, "");
  const extension = path.posix.extname(base).slice(0, 32);
  const stem = path.posix.basename(base, extension).trim();
  if (!stem || stem === "." || stem === "..") {
    return `file_${Date.now()}${extension}`;
  }
  const maxStemLength = Math.max(1, 255 - extension.length);
  return `${stem.slice(0, maxStemLength)}${extension}`;
}

const helpText = `⚙️ <b>openlist - OpenList 安装与文件保存</b>

在服务器上安装/管理 OpenList（Linux + systemd，需 curl、tar 及相应权限），并把 Telegram 文件保存到本机或 OpenList 挂载目录。别名命令 <code>${mainPrefix}op</code> 与 <code>${commandName}</code> 等价。

<b>🔧 服务管理（仅限收藏夹）：</b>
• <code>${commandName} install [目录]</code> - 下载最新版安装并注册 systemd 服务、随机生成管理员账号；目录须为绝对路径，省略为 <code>/opt/openlist</code>，填 <code>/data</code> 实际装到 <code>/data/openlist</code>
• <code>${commandName} update</code> - 更新到最新版并重启服务
• <code>${commandName} uninstall confirm</code> - 停止服务并删除整个安装目录（含 data 配置，不可恢复，请先 backup；不带 confirm 只提示将删路径）
• <code>${commandName} status</code> - 查看服务/端口状态与账号信息
• <code>${commandName} setport &lt;端口&gt;</code> - 修改配置端口（scheme.http_port）并重启；save/status/登录均读配置端口，改后仍可用
• <code>${commandName} backup</code> - 把 data 目录备份到 <code>/opt/openlist_backups/backup_时间/</code>
• <code>${commandName} restore [备份目录名]</code> - 停服务后恢复 data 并启动（省略则用最新备份；只填目录名不填路径，会覆盖现有配置）

<b>🔑 账户（仅限收藏夹）：</b>
• <code>${commandName} admin setuser &lt;用户名&gt;</code> - 修改管理员用户名
• <code>${commandName} admin setpass &lt;密码&gt;</code> - 修改管理员密码
• <code>${commandName} admin random</code> - 随机重置管理员账号密码
• <code>${commandName} login &lt;用户名&gt; &lt;密码&gt;</code> - 手动保存上传用的账号信息（不验证是否正确；密码会明文存服务器，请勿在群组发送）

<b>📁 文件保存（任意聊天，回复文件/图片/视频后发送）：</b>
• <code>${commandName} save</code> - 无默认路径时存到服务器 <code>/root/Openlist/</code>；设了默认路径则上传到该 OpenList 目录
• <code>${commandName} save &lt;OpenList目录&gt;</code> - 上传到指定挂载目录（路径不能含空格；经本机接口、端口读配置，需已保存正确账号；面板同机 OpenList 文件管理免登录，与本插件命令是两条线）
• <code>${commandName} setdefault &lt;OpenList目录&gt;</code> - 设置 save 的默认上传目录；不填参数则清空、恢复存本机
• <code>${commandName}</code>（或未知子命令）- 显示本帮助`;

class OpenListPlugin extends Plugin {

  description: string = `\nOpenList 管理\n\n${helpText}`;
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    openlist: async (msg: Api.Message) => {
      await this.handleCommand(msg);
    },
    op: async (msg: Api.Message) => {
      await this.handleCommand(msg);
    },
  };

  private async handleCommand(msg: Api.Message) {
    const args = (msg.message || "").trim().split(/\s+/);
    const sub = args[1] || "";

    switch (sub) {
      case "install":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await msg.edit({ text: "正在准备安装..." });
        await this.handleInstall(msg, args[2]);
        break;
      case "update":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await msg.edit({ text: "正在准备更新..." });
        await this.handleUpdate(msg);
        break;
      case "uninstall":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await this.handleUninstall(msg, args[2]);
        break;
      case "status":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await this.handleStatus(msg);
        break;
      case "backup":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await msg.edit({ text: "正在准备备份..." });
        await this.handleBackup(msg);
        break;
      case "restore":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await msg.edit({ text: "正在准备恢复..." });
        await this.handleRestore(msg, args[2]);
        break;
      case "admin":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await this.handleAdmin(msg, args.slice(2));
        break;
      case "setport":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await this.handleSetPort(msg, args[2]);
        break;
      case "save":
        await this.handleSave(msg, args[2]);
        break;
      case "login":
        if (!(await this.isSavedMessages(msg))) {
          await msg.edit({ text: "⚠️ 此命令仅限在「收藏夹」中使用" });
          return;
        }
        await this.handleLogin(msg, args[2], args[3]);
        break;
      case "setdefault":
        await this.handleSetDefault(msg, args[2]);
        break;
      default:
        await msg.edit({ text: helpText, parseMode: "html" });
    }
  }

  private async handleInstall(msg: Api.Message, dirArg?: string) {
    try {
      if (process.platform !== "linux") {
        await msg.edit({ text: "仅支持 Linux（systemd）环境" });
        return;
      }

      const hasSystemd = await this.hasCmd("systemctl");
      const hasCurl = await this.hasCmd("curl");
      const hasTar = await this.hasCmd("tar");
      if (!hasSystemd || !hasCurl || !hasTar) {
        const missing = [
          !hasSystemd ? "systemctl" : "",
          !hasCurl ? "curl" : "",
          !hasTar ? "tar" : "",
        ]
          .filter(Boolean)
          .join(", ");
        await msg.edit({ text: `缺少依赖：${missing}` });
        return;
      }

      const arch = this.mapArch(process.arch);
      if (!arch) {
        await msg.edit({ text: `暂不支持当前架构：${process.arch}` });
        return;
      }

      const sanitized = this.sanitizeInstallPath(dirArg);
      if (!sanitized.ok) {
        await msg.edit({ text: `⚠️ ${sanitized.reason}`, parseMode: "html" });
        return;
      }
      const installPath = sanitized.path;

      if (await this.fileExists(`${installPath}/openlist`)) {
        await msg.edit({ text: `检测到已安装于：${codeTag(installPath)}\n请使用：${codeTag(`${commandName} update`)}`, parseMode: "html" });
        return;
      }

      await msg.edit({ text: `开始安装到：${codeTag(installPath)}`, parseMode: "html" });
      await execAsync(`mkdir -p "${installPath}"`);

      const tarPath = "/tmp/openlist.tar.gz";
      const url = `${GH_BASE_DOWNLOAD}/openlist-linux-musl-${arch}.tar.gz`;
      await execAsync(
        `curl -L --connect-timeout 10 --retry 3 --retry-delay 3 "${url}" -o "${tarPath}"`
      );
      await execAsync(`tar zxf "${tarPath}" -C "${installPath}/"`);
      await execAsync(`chmod +x "${installPath}/openlist"`);

      const serviceContent = [
        "[Unit]",
        "Description=OpenList service",
        "After=network.target",
        "",
        "[Service]",
        "Type=simple",
        `WorkingDirectory=${installPath}`,
        `ExecStart=${installPath}/openlist server`,
        "KillMode=process",
        "",
        "[Install]",
        "WantedBy=multi-user.target",
        "",
      ].join("\n");

      await execAsync(
        `bash -lc 'cat > /etc/systemd/system/openlist.service <<\"EOF\"\n${serviceContent}\nEOF'`
      );
      await execAsync(`systemctl daemon-reload`);
      await execAsync(`systemctl enable openlist`);
      await execAsync(`systemctl restart openlist`);

      const { stdout: randOut } = await execAsync(
        `bash -lc 'cd "${installPath}" && ./openlist admin random 2>&1 || true'`
      );
      const userMatch = randOut.match(/username:\s*(\S+)/i);
      const passMatch = randOut.match(/password:\s*(\S+)/i);
      const username = userMatch ? userMatch[1] : "";
      const password = passMatch ? passMatch[1] : "";

      // 自动保存初始凭证
      if (username && password) {
        await this.updateStoredCredentials(username, password);
      }

      const { stdout: verOut } = await execAsync(
        `bash -lc '"${installPath}/openlist" version 2>&1 || true'`
      );
      const verMatch = verOut.match(/Version:\s*([^\s]+)/);
      const version = verMatch ? verMatch[1] : "";

      let ip = "";
      try {
        const { stdout } = await execAsync(
          `bash -lc 'hostname -I 2>/dev/null | awk "{print $1}"'`
        );
        ip = (stdout || "").trim();
      } catch {}

      const lines: string[] = [];
      lines.push("安装完成");
      if (version) lines.push(`版本: ${version}`);
      lines.push(`目录: ${installPath}`);
      lines.push(`访问: http://${ip || "服务器IP"}:${await this.getPort()}/`);
      if (username && password) {
        lines.push(`账号: ${username}`);
        lines.push(`密码: ${password}`);
      }
      await msg.edit({ text: lines.join("\n") });
    } catch (error: any) {
      await msg.edit({ text: `安装失败: ${htmlEscape(error?.message || error)}`, parseMode: "html" });
    }
  }

  private async handleUpdate(msg: Api.Message) {
    try {
      if (process.platform !== "linux") {
        await msg.edit({ text: "仅支持 Linux（systemd）环境" });
        return;
      }

      const hasSystemd = await this.hasCmd("systemctl");
      const hasCurl = await this.hasCmd("curl");
      const hasTar = await this.hasCmd("tar");
      if (!hasSystemd || !hasCurl || !hasTar) {
        const missing = [
          !hasSystemd ? "systemctl" : "",
          !hasCurl ? "curl" : "",
          !hasTar ? "tar" : "",
        ]
          .filter(Boolean)
          .join(", ");
        await msg.edit({ text: `缺少依赖：${missing}` });
        return;
      }

      const arch = this.mapArch(process.arch);
      if (!arch) {
        await msg.edit({ text: `暂不支持当前架构：${process.arch}` });
        return;
      }

      const installPath = await this.detectInstalledPath();
      if (!(await this.fileExists(`${installPath}/openlist`))) {
        await msg.edit({ text: `未检测到已安装版本。可使用：${commandName} install` });
        return;
      }

      await msg.edit({ text: "开始更新..." });
      const tarPath = "/tmp/openlist.tar.gz";
      const url = `${GH_BASE_DOWNLOAD}/openlist-linux-musl-${arch}.tar.gz`;
      await execAsync(
        `curl -L --connect-timeout 10 --retry 3 --retry-delay 3 "${url}" -o "${tarPath}"`
      );

      await execAsync(`systemctl stop openlist || true`);
      await execAsync(`cp "${installPath}/openlist" /tmp/openlist.bak || true`);
      await execAsync(`tar zxf "${tarPath}" -C "${installPath}/"`);
      await execAsync(`chmod +x "${installPath}/openlist"`);
      await execAsync(`systemctl restart openlist`);

      const { stdout: verOut } = await execAsync(
        `bash -lc '"${installPath}/openlist" version 2>&1 || true'`
      );
      const verMatch = verOut.match(/Version:\s*([^\s]+)/);
      const version = verMatch ? verMatch[1] : "";
      await msg.edit({ text: `更新完成${version ? `，版本: ${version}` : ""}` });
    } catch (error: any) {
      await msg.edit({ text: `更新失败: ${error?.message || error}` });
    }
  }

  private async handleUninstall(msg: Api.Message, confirm?: string) {
    try {
      if (process.platform !== "linux") {
        await msg.edit({ text: "仅支持 Linux（systemd）环境" });
        return;
      }

      const installPath = await this.detectInstalledPath();
      if (confirm !== "confirm") {
        await msg.edit({
          text: `⚠️ 卸载将停止服务并删除整个安装目录 ${codeTag(installPath)}（含 data 配置，不可恢复，请先 backup）。\n确认请发送 <code>${commandName} uninstall confirm</code>`,
          parseMode: "html",
        });
        return;
      }
      await msg.edit({ text: `正在卸载 ${codeTag(installPath)}...`, parseMode: "html" });
      const existed = await this.fileExists(`${installPath}/openlist`);
      await execAsync(`systemctl stop openlist || true`);
      await execAsync(`systemctl disable openlist || true`);
      await execAsync(`rm -f /etc/systemd/system/openlist.service || true`);
      await execAsync(`systemctl daemon-reload || true`);
      if (existed) {
        await execAsync(`rm -rf "${installPath}"`);
      }
      await msg.edit({ text: "已卸载" });
    } catch (error: any) {
      await msg.edit({ text: `卸载失败: ${error?.message || error}` });
    }
  }

  private async handleBackup(msg: Api.Message) {
    try {
      const installPath = await this.detectInstalledPath();
      if (!(await this.dirExists(`${installPath}/data`))) {
        await msg.edit({ text: `未找到配置目录：${codeTag(`${installPath}/data`)}`, parseMode: "html" });
        return;
      }

      const backupBaseDir = "/opt/openlist_backups";
      const { stdout: dateOut } = await execAsync(
        `bash -lc 'date +%Y%m%d_%H%M%S'`
      );
      const backupDir = `${backupBaseDir}/backup_${(dateOut || "").trim()}`;
      await execAsync(`mkdir -p "${backupDir}"`);
      await execAsync(`cp -r "${installPath}/data" "${backupDir}/"`);

      await msg.edit({ text: `备份成功\n目录: ${codeTag(backupDir)}`, parseMode: "html" });
    } catch (error: any) {
      await msg.edit({ text: `备份失败: ${htmlEscape(error?.message || error)}`, parseMode: "html" });
    }
  }

  private async handleRestore(msg: Api.Message, backupName?: string) {
    try {
      const installPath = await this.detectInstalledPath();
      const backupBaseDir = "/opt/openlist_backups";
      let targetBackupDir = "";

      if (backupName) {
        const safeBackupName = this.sanitizeBackupName(backupName);
        if (!safeBackupName) {
          await msg.edit({ text: "无效的备份名：仅允许备份目录名本身（字母、数字、点、下划线、短横线），不允许路径分隔符或 .." });
          return;
        }
        targetBackupDir = path.join(backupBaseDir, safeBackupName);
      } else {
        const { stdout: latestOut } = await execAsync(
          `bash -lc 'ls -t "${backupBaseDir}" 2>/dev/null | head -n1'`
        );
        const latest = (latestOut || "").trim();
        const safeLatest = this.sanitizeBackupName(latest);
        if (!safeLatest) {
          await msg.edit({ text: `未找到任何备份于：${codeTag(backupBaseDir)}`, parseMode: "html" });
          return;
        }
        targetBackupDir = path.join(backupBaseDir, safeLatest);
      }

      if (!(await this.dirExists(`${targetBackupDir}/data`))) {
        await msg.edit({ text: `无效的备份目录：${codeTag(targetBackupDir)}`, parseMode: "html" });
        return;
      }

      await msg.edit({ text: `将从 ${codeTag(targetBackupDir)} 恢复...`, parseMode: "html" });
      await execAsync(`systemctl stop openlist || true`);
      await execAsync(`cp -r "${targetBackupDir}/data" "${installPath}/"`);
      await execAsync(`systemctl start openlist`);

      await msg.edit({ text: "恢复成功" });
    } catch (error: any) {
      await msg.edit({ text: `恢复失败: ${htmlEscape(error?.message || error)}`, parseMode: "html" });
    }
  }

  private async handleAdmin(msg: Api.Message, adminArgs: string[]) {
    try {
      const installPath = await this.detectInstalledPath();
      if (!(await this.fileExists(`${installPath}/openlist`))) {
        await msg.edit({ text: "未检测到 OpenList 安装" });
        return;
      }

      const sub = adminArgs[0] || "";
      const arg = adminArgs[1] || "";
      let commandArgs: string[] = [];
      let displayCommand = "";

      // 记录需要更新的凭证
      let newUser = "";
      let newPass = "";

      switch (sub) {
        case "setuser":
          if (!arg) {
            await msg.edit({ text: "用法: admin setuser [新用户名]" });
            return;
          }
          commandArgs = ["admin", "setuser", arg];
          displayCommand = `admin setuser ${arg}`;
          newUser = arg;
          break;
        case "setpass":
          if (!arg) {
            await msg.edit({ text: "用法: admin setpass [新密码]" });
            return;
          }
          commandArgs = ["admin", "set", arg]; // 原脚本中使用 'set' 而非 'setpass'
          displayCommand = "admin set <新密码>";
          newPass = arg;
          break;
        case "random":
          commandArgs = ["admin", "random"];
          displayCommand = "admin random";
          break;
        default:
          await msg.edit({ text: helpText, parseMode: "html" });
          return;
      }

      await msg.edit({ text: `正在执行: ${displayCommand}` });
      const stdout = await this.runOpenListCommand(installPath, commandArgs);

      // 如果是 random，解析输出
      if (sub === "random") {
        const userMatch = stdout.match(/username:\s*(\S+)/i);
        const passMatch = stdout.match(/password:\s*(\S+)/i);
        if (userMatch) newUser = userMatch[1];
        if (passMatch) newPass = passMatch[1];
      }

      // 更新本地凭证
      if (newUser || newPass) {
        await this.updateStoredCredentials(newUser, newPass);
        await msg.edit({ text: `执行结果:\n\n${preTag((stdout || "").trim())}\n\n✅ 凭证已同步更新`, parseMode: "html" });
      } else {
        await msg.edit({ text: `执行结果:\n\n${preTag((stdout || "").trim())}`, parseMode: "html" });
      }
    } catch (error: any) {
      await msg.edit({ text: `管理命令失败: ${htmlEscape(error?.message || error)}`, parseMode: "html" });
    }
  }

  private async handleLogin(msg: Api.Message, user?: string, pass?: string) {
    if (!user || !pass) {
      await msg.edit({ text: `用法: ${commandName} login [用户名] [密码]` });
      return;
    }
    await this.updateStoredCredentials(user, pass);
    await msg.edit({ text: "✅ 账号信息已保存，可以尝试上传文件了。" });
  }

  private async handleSetDefault(msg: Api.Message, path?: string) {
    const db = await this.getDb();
    if (!path) {
      // 清空默认路径，恢复为宿主机路径
      await db.update((data) => {
        data.defaultPath = "";
      });
      await msg.edit({ text: "✅ 默认上传路径已清空，将恢复为宿主机 /root/Openlist 路径。" });
      return;
    }
    await db.update((data) => {
      data.defaultPath = path;
    });
    await msg.edit({ text: `✅ 默认上传路径已设置为: ${codeTag(path)}\n\n现在使用 ${codeTag(`${commandName} save`)} 时若不指定路径，将默认上传到此位置。`, parseMode: "html" });
  }

  private async updateStoredCredentials(user?: string, pass?: string) {
    const db = await this.getDb();
    await db.update((data) => {
      if (user) data.username = user;
      if (pass) data.password = pass;
    });
  }

  private async getDb() {
    const dbPath = path.join(createDirectoryInAssets("openlist"), "credentials.json");
    return await JSONFilePreset(dbPath, { username: "", password: "", defaultPath: "" });
  }

  /** 读 OpenList 配置端口 scheme.http_port，读不到回退 5244。 */
  private async getPort(): Promise<number> {
    try {
      const installPath = await this.detectInstalledPath();
      const raw = await fs.readFile(`${installPath}/data/config.json`, "utf-8");
      const port = Number(JSON.parse(raw)?.scheme?.http_port);
      if (Number.isInteger(port) && port >= 1 && port <= 65535) return port;
    } catch {}
    return 5244;
  }

  private async handleSetPort(msg: Api.Message, portArg?: string) {
    try {
      const port = Number(portArg);
      if (!portArg || !/^\d+$/.test(portArg) || port < 1 || port > 65535) {
        await msg.edit({ text: `用法: ${commandName} setport [端口号 1~65535]` });
        return;
      }

      const installPath = await this.detectInstalledPath();
      const configPath = `${installPath}/data/config.json`;
      if (!(await this.fileExists(configPath))) {
        await msg.edit({ text: "未找到配置文件，请先确保 OpenList 已成功运行一次。" });
        return;
      }

      await msg.edit({ text: `正在修改端口为 ${port}...` });
      const config = JSON.parse(await fs.readFile(configPath, "utf-8"));
      config.scheme = { ...(config.scheme || {}), http_port: port };
      await execAsync(`systemctl stop openlist || true`);
      await fs.writeFile(configPath, JSON.stringify(config, null, 2), "utf-8");
      await execAsync(`systemctl start openlist`);

      await msg.edit({ text: `端口已修改为 ${port}，服务已重启。save/status 将按新端口工作。` });
    } catch (error: any) {
      await msg.edit({ text: `端口修改失败: ${error?.message || error}` });
    }
  }

  private async handleSave(msg: Api.Message, targetPath?: string) {
    try {
      const replyToMsg = await safeGetReplyMessage(msg);
      if (!replyToMsg || !replyToMsg.media) {
        await msg.edit({ text: "请回复一个文件、图片或视频来保存。" });
        return;
      }

      // 确定最终保存路径
      let finalPath = targetPath;
      if (!finalPath) {
        // 尝试读取默认路径
        const db = await this.getDb();
        finalPath = db.data.defaultPath || "";
      }

      const media = replyToMsg.media;
      let fileName = "";

      if (media instanceof Api.MessageMediaPhoto) {
        fileName = `photo_${Date.now()}.jpg`;
      } else if (media instanceof Api.MessageMediaDocument && media.document instanceof Api.Document) {
        const doc = media.document;
        const fileNameAttr = doc.attributes.find(
          (attr): attr is Api.DocumentAttributeFilename =>
            attr instanceof Api.DocumentAttributeFilename
        );

        if (fileNameAttr) {
          fileName = sanitizeMediaFileName(fileNameAttr.fileName);
        } else {
          // 根据 mimeType 推断后缀
          let ext = "";
          switch (doc.mimeType) {
            case "video/mp4": ext = ".mp4"; break;
            case "video/x-matroska": ext = ".mkv"; break;
            case "video/quicktime": ext = ".mov"; break;
            case "audio/mpeg": ext = ".mp3"; break;
            case "audio/ogg": ext = ".ogg"; break;
            case "audio/x-wav": ext = ".wav"; break;
            case "image/jpeg": ext = ".jpg"; break;
            case "image/png": ext = ".png"; break;
            case "image/webp": ext = ".webp"; break;
            case "image/gif": ext = ".gif"; break;
            case "application/pdf": ext = ".pdf"; break;
            case "application/zip": ext = ".zip"; break;
            default: ext = "";
          }
          fileName = `file_${Date.now()}${ext}`;
        }
      } else {
        // 其他媒体类型，暂时命名为 media_xxx
        fileName = `media_${Date.now()}`;
      }

      // DocumentAttributeFilename 由发送者控制，必须压成单个安全路径段，
      // 避免 `../` 或绝对路径逃逸 /root/Openlist 或改变 OpenList 目标目录。
      fileName = sanitizeMediaFileName(fileName);

      await msg.edit({ text: `正在下载: ${htmlEscape(fileName)}`, parseMode: "html" });

      const client = await getGlobalClient();
      const buffer = await client.downloadMedia(replyToMsg.media);

      if (!buffer || !(buffer instanceof Buffer)) {
        await msg.edit({ text: "文件下载失败或格式不支持。" });
        return;
      }

      if (finalPath) {
        await this.uploadToOpenList(msg, buffer, fileName, finalPath);
      } else {
        const saveDir = "/root/Openlist";
        await fs.mkdir(saveDir, { recursive: true });
        const savePath = path.join(saveDir, fileName);
        await fs.writeFile(savePath, buffer);
        await msg.edit({ text: `文件已保存到: ${codeTag(savePath)}`, parseMode: "html" });
      }
    } catch (error: any) {
      await msg.edit({ text: `文件保存失败: ${htmlEscape(error?.message || error)}`, parseMode: "html" });
    }
  }

  private async uploadToOpenList(msg: Api.Message, buffer: Buffer, fileName: string, targetDir: string) {
    try {
      await msg.edit({ text: "正在登录 OpenList API..." });
      const credentials = await this.getOpenListCredentials();
      if (!credentials) {
        throw new Error("未找到 OpenList 凭证。\n请使用以下命令手动配置：\n`op login [用户名] [密码]`");
      }

      const token = await this.getOpenListToken(credentials.username, credentials.password);
      if (!token) {
        throw new Error("登录 OpenList 失败");
      }

      // 处理路径，确保是 API 友好的格式
      let fullPath = path.join(targetDir, fileName).replace(/\\/g, "/");
      if (!fullPath.startsWith("/")) fullPath = "/" + fullPath;
      // 移除多余的斜杠
      fullPath = fullPath.replace(/\/+/g, "/");

      await msg.edit({ text: `正在上传到: ${codeTag(fullPath)}`, parseMode: "html" });

      const apiUrl = `http://127.0.0.1:${await this.getPort()}/api/fs/put`;
      
      // 注意：Header 中的中文路径需要编码
      await axios.put(apiUrl, buffer, {
        headers: {
          "Authorization": token,
          "File-Path": encodeURIComponent(fullPath),
          "path": encodeURIComponent(fullPath), 
          "Content-Type": "application/octet-stream",
          "As-Task": "false"
        },
        maxBodyLength: Infinity,
        maxContentLength: Infinity
      });

      await msg.edit({ text: `✅ 文件已上传到 OpenList: ${codeTag(fullPath)}`, parseMode: "html" });

    } catch (error: any) {
      console.error("OpenList Upload Error:", error?.response?.status || "", error?.message || error);
      const errMsg = error?.response?.data?.message || error.message || "未知错误";
      throw new Error(`上传失败: ${errMsg}`);
    }
  }

  private async getOpenListCredentials() {
    // 1. Get DB credentials
    let dbUser = "";
    let dbPass = "";
    try {
      const db = await this.getDb();
      dbUser = db.data.username;
      dbPass = db.data.password;
    } catch (e) {}

    // 2. Get Config credentials
    let configUser = "";
    let configPass = "";
    const installPath = await this.detectInstalledPath();
    const configPath = `${installPath}/data/config.json`;

    if (await this.fileExists(configPath)) {
      try {
        let configContent = "";
        try {
          configContent = await fs.readFile(configPath, "utf-8");
        } catch {
          const { stdout } = await execAsync(`cat "${configPath}" 2>/dev/null`);
          configContent = stdout;
        }

        if (configContent) {
          const config = JSON.parse(configContent);
          if (config.users && config.users.length > 0) {
            configUser = config.users[0].username;
            configPass = config.users[0].password;
          }
        }
      } catch (e) {
        console.error("Error reading config:", e);
      }
    }

    // 3. Merge (Prefer DB)
    // If DB is missing username but has password (e.g. after setpass), use config username
    const finalUser = dbUser || configUser;
    // If DB is missing password but has username (e.g. after setuser), use config password (if available/valid)
    const finalPass = dbPass || configPass;

    if (finalUser && finalPass) {
      // Auto-sync if we had to combine sources
      if (!dbUser || !dbPass) {
        await this.updateStoredCredentials(finalUser, finalPass);
      }
      return { username: finalUser, password: finalPass };
    }
    
    return null;
  }

  private async getOpenListToken(username: string, password: string): Promise<string> {
    try {
      const response = await axios.post(`http://127.0.0.1:${await this.getPort()}/api/auth/login`, {
        username,
        password
      });
      if (response.data && response.data.code === 200) {
        return response.data.data.token;
      }
      throw new Error(response.data?.message || "Login failed");
    } catch (error) {
      throw error;
    }
  }

  private async handleStatus(msg: Api.Message) {
    try {
      if (process.platform !== "linux") {
        await msg.edit({ text: "仅支持 Linux（systemd）环境" });
        return;
      }
      const installPath = await this.detectInstalledPath();
      const installed = await this.fileExists(`${installPath}/openlist`);
      const { stdout: activeOut } = await execAsync(
        `bash -lc 'systemctl is-active openlist 2>/dev/null || true'`
      );
      const status = (activeOut || "").trim() || "unknown";

      const cfgPort = await this.getPort();
      const { stdout: portOut } = await execAsync(
        `bash -lc '(ss -tlnp 2>/dev/null || netstat -tlnp 2>/dev/null) | grep -q ":${cfgPort} " && echo listen || echo closed'`
      );
      const port = (portOut || "").trim();

      let version = "";
      if (installed) {
        try {
          const { stdout: verOut } = await execAsync(
            `bash -lc '"${installPath}/openlist" version 2>&1 | grep -E "^Version:" || true'`
          );
          const m = verOut.match(/Version:\s*([^\s]+)/);
          version = m ? m[1] : "";
        } catch {}
      }

      let publicIp = "";
      try {
        const { stdout: ipOut } = await execAsync(
          `bash -lc 'curl -s4 --connect-timeout 5 ip.sb || curl -s4 --connect-timeout 5 ifconfig.me'`
        );
        publicIp = (ipOut || "").trim();
      } catch {}

      const lines: string[] = [];
      lines.push(`<b>状态:</b> ${installed ? `已安装` : "未安装"}`);
      lines.push(`<b>服务:</b> ${status}`);
      if (version) lines.push(`<b>版本:</b> ${version}`);
      lines.push(`<b>端口:</b> ${cfgPort}（${port}）`);
      if (publicIp && port === "listen") {
        const url = `http://${publicIp}:${cfgPort}/`;
        lines.push(`<b>链接:</b> <a href="${htmlEscape(url)}">${htmlEscape(url)}</a>`);
      }

      // 显示用户账户信息
      const configPath = `${installPath}/data/config.json`;
      if (await this.fileExists(configPath)) {
        try {
          const configContent = await fs.readFile(configPath, "utf-8");
          const config = JSON.parse(configContent);
          if (config.users && config.users.length > 0) {
            lines.push("\n<b>账户信息:</b>");
            config.users.forEach((user: any, index: number) => {
              lines.push(`${index + 1}. <b>用户:</b> ${htmlEscape(user.username)} | <b>密码:</b> ${htmlEscape(user.password)}`);
            });
          }
        } catch (e) {
          lines.push("\n无法解析账户信息。");
        }
      }

      await msg.edit({ text: lines.join("\n"), parseMode: "html" });
    } catch (error: any) {
      await msg.edit({ text: `状态获取失败: ${htmlEscape(error?.message || error)}`, parseMode: "html" });
    }
  }

  private mapArch(nodeArch: string): string | null {
    const map: Record<string, string> = {
      x64: "amd64",
      arm64: "arm64",
      s390x: "s390x",
      loong64: "loong64",
    };
    return map[nodeArch] || null;
  }

  private async runOpenListCommand(installPath: string, args: string[]): Promise<string> {
    const executable = path.join(installPath, "openlist");
    try {
      const { stdout, stderr } = await execFileAsync(executable, args, {
        cwd: installPath,
        encoding: "utf-8",
        timeout: 30_000,
        maxBuffer: 4 * 1024 * 1024,
        windowsHide: true,
      });
      return `${String(stdout || "")}${String(stderr || "")}`;
    } catch (error: unknown) {
      const execError = error as { stdout?: unknown; stderr?: unknown };
      const output = `${String(execError.stdout || "")}${String(execError.stderr || "")}`.trim();
      throw new Error(output || "OpenList 命令执行失败");
    }
  }

  private normalizeInstallPath(input: string): string {
    let p = input.replace(/\/+$/, "");
    if (!p.endsWith("/openlist")) p = `${p}/openlist`;
    return p;
  }

  /**
   * 校验并归一化用户传入的安装目录。
   * 安装目录会被直接拼接进双引号包裹的 shell 字符串中执行，
   * 若不过滤会导致命令注入（如传入 `"; rm -rf / #` 或包含 `"` `` `$` `\` 等字符）。
   * 仅允许绝对路径、白名单字符（字母/数字/./-/_），且不允许 `..` 路径穿越。
   */
  private sanitizeInstallPath(input: string | undefined): { ok: true; path: string } | { ok: false; reason: string } {
    if (!input || !input.trim()) {
      return { ok: true, path: "/opt/openlist" };
    }
    const raw = input.trim();
    if (!raw.startsWith("/")) {
      return { ok: false, reason: "安装目录必须是绝对路径（以 / 开头）" };
    }
    if (!/^[A-Za-z0-9._/-]+$/.test(raw)) {
      return { ok: false, reason: "安装目录包含非法字符（仅允许字母、数字、. _ - /）" };
    }
    if (raw.includes("..")) {
      return { ok: false, reason: "安装目录不允许包含路径穿越（..）" };
    }
    return { ok: true, path: this.normalizeInstallPath(raw) };
  }

  private sanitizeDetectedInstallPath(input: string): string | null {
    const raw = input.trim().replace(/\/+$/g, "");
    if (!raw.startsWith("/")) return null;
    if (!/^[A-Za-z0-9._/-]+$/.test(raw)) return null;
    if (raw.includes("..")) return null;
    const normalized = path.posix.normalize(raw);
    if (normalized === "/") return null;
    return normalized;
  }

  private sanitizeBackupName(input: string): string | null {
    const name = input.trim();
    if (!name || name.includes("/") || name.includes("\\") || name.includes("..")) return null;
    if (!/^[A-Za-z0-9._-]+$/.test(name)) return null;
    return name;
  }

  private async detectInstalledPath(): Promise<string> {
    try {
      const { stdout } = await execAsync(
        `bash -lc 'grep -E "^WorkingDirectory=" /etc/systemd/system/openlist.service 2>/dev/null | head -n1 | cut -d= -f2'`
      );
      const p = (stdout || "").trim();
      if (p) {
        const safePath = this.sanitizeDetectedInstallPath(p);
        if (safePath) return safePath;
        console.error(`[openlist] Ignoring unsafe WorkingDirectory from service file: ${p}`);
      }
    } catch {}
    return "/opt/openlist";
  }

  private async hasCmd(cmd: string): Promise<boolean> {
    try {
      await execAsync(`bash -lc 'command -v ${cmd} >/dev/null 2>&1'`);
      return true;
    } catch {
      return false;
    }
  }

  private async dirExists(path: string): Promise<boolean> {
    try {
      const { stdout } = await execAsync(
        `bash -lc '[ -d "${path}" ] && echo 1 || echo 0'`
      );
      return stdout.trim() === "1";
    } catch {
      return false;
    }
  }

  private async isSavedMessages(msg: Api.Message): Promise<boolean> {
    const client = await getGlobalClient();
    const me = await client?.getMe();
    if (!me || !msg.peerId) return false;

    return (
      "userId" in msg.peerId &&
      msg.peerId.userId?.toString() === me.id.toString()
    );
  }

  private async fileExists(path: string): Promise<boolean> {
    try {
      const { stdout } = await execAsync(
        `bash -lc '[ -f "${path}" ] && echo 1 || echo 0'`
      );
      return stdout.trim() === "1";
    } catch {
      return false;
    }
  }
}

export default new OpenListPlugin();
