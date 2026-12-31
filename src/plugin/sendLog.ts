import { Plugin } from "@utils/pluginBase";
import { getPrefixes } from "@utils/pluginManager";
import os from "os";
import path from "path";
import fs from "fs/promises";
import { SendLogDB } from "@utils/sendLogDB";
import { Api } from "teleproto";
import { htmlEscape } from "@utils/htmlEscape";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];


async function findLogFiles(): Promise<{
  outLog: string | null;
  errLog: string | null;
}> {
  const possiblePaths = [
    // 单流合并日志（ecosystem log_file）
    path.join(process.cwd(), "logs/musegram.log"),
    // PM2_LOG_DIR 自定义路径（同 ecosystem 命名）
    process.env.PM2_LOG_DIR
      ? path.join(process.env.PM2_LOG_DIR, "musegram-out.log")
      : null,
    process.env.PM2_LOG_DIR
      ? path.join(process.env.PM2_LOG_DIR, "musegram-error.log")
      : null,
    // PM2 默认路径
    path.join(os.homedir(), ".pm2/logs/musegram-out.log"),
    path.join(os.homedir(), ".pm2/logs/musegram-error.log"),
    path.join(os.homedir(), ".pm2/logs/musegram-err.log"),
    // 系统日志路径
    "/var/log/musegram/out.log",
    "/var/log/musegram/error.log",
  ].filter((p): p is string => typeof p === "string");

  let outLog: string | null = null;
  let errLog: string | null = null;

  for (const logPath of possiblePaths) {
    try {
      await fs.access(logPath);
      const fileName = path.basename(logPath).toLowerCase();

      if (fileName === "musegram.log" && !outLog) {
        outLog = logPath; // 合并单文件：发送后不再单独发 error
        errLog = errLog || logPath;
      } else if (fileName.includes("out") && !outLog) {
        outLog = logPath;
      } else if (
        (fileName.includes("err") || fileName.includes("error")) &&
        !errLog
      ) {
        errLog = logPath;
      }
    } catch {
      // 文件不存在，继续检查下一个
    }
  }

  return { outLog, errLog };
}

const fn = async (msg: Api.Message) => {
  console.log("SendLog plugin triggered");

  const parts = msg.message.trim().split(/\s+/);
  if (parts.length >= 2 && parts[1] !== "set" && parts[1] !== "clean") {
    await msg.edit({
      text: `❌ 未知子命令: <code>${htmlEscape(parts[1])}</code>，未发送日志\n<code>${mainPrefix}sendlog</code> - 发送日志\n<code>${mainPrefix}sendlog set &lt;对话 ID|@用户名|me&gt;</code> - 设置发送目标\n<code>${mainPrefix}sendlog clean</code> - 清理日志文件`,
      parseMode: "html",
    });
    return;
  }
  if (parts.length >= 2 && parts[1] === "set") {
    const target = parts[2];
    if (!target) {
      await msg.edit({ text: `用法: ${mainPrefix}sendlog set &lt;对话 ID|@用户名|me&gt;`, parseMode: "html" });
      return;
    }
    if (target !== "me") {
      try {
        const entity = await msg.client?.getEntity(target);
        if (!entity) throw new Error("not resolvable");
      } catch {
        await msg.edit({ text: `❌ 目标无法解析，未保存：<code>${htmlEscape(target)}</code>（可用对话 ID、@用户名或 me）`, parseMode: "html" });
        return;
      }
    }
    const db = new SendLogDB();
    db.setTarget(target);
    db.close();
    // 不暴露具体目标
    await msg.edit({ text: `✅ 已设置日志发送目标` });
    return;
  }

  if (parts.length >= 2 && parts[1] === "clean") {
    await msg.edit({ text: `🔍 正在搜索日志文件...` });

    const { outLog, errLog } = await findLogFiles();
    console.log("Found logs for cleaning:", { outLog, errLog });

    if (!outLog && !errLog) {
      await msg.edit({
        text: "❌ 未找到日志文件\n\n已检查路径:\n• ./logs/musegram.log（合并日志）\n• $PM2_LOG_DIR/musegram-out.log / musegram-error.log（如已设置）\n• ~/.pm2/logs/musegram-out.log / musegram-error.log / musegram-err.log\n• /var/log/musegram/out.log / error.log",
      });
      return;
    }

    const results: string[] = [];
    let cleanedCount = 0;

    if (outLog) {
      try {
        const stats = await fs.stat(outLog);
        const sizeKB = Math.round(stats.size / 1024);
        await fs.unlink(outLog);
        results.push(`✅ 已删除输出日志 (${sizeKB}KB)`);
        cleanedCount++;
      } catch (error: any) {
        results.push(`❌ 删除输出日志失败: ${error.message?.substring(0, 50) || "未知错误"}`);
      }
    }

    if (errLog && errLog !== outLog) {
      try {
        const stats = await fs.stat(errLog);
        const sizeKB = Math.round(stats.size / 1024);
        await fs.unlink(errLog);
        results.push(`✅ 已删除错误日志 (${sizeKB}KB)`);
        cleanedCount++;
      } catch (error: any) {
        results.push(`❌ 删除错误日志失败: ${error.message?.substring(0, 50) || "未知错误"}`);
      }
    }

    const summaryText = [
      cleanedCount > 0 ? "🗑️ 日志清理完成" : "⚠️ 日志清理失败",
      "",
      ...results,
      "",
      cleanedCount > 0 ? `📊 已清理 ${cleanedCount} 个日志文件` : "💡 建议检查日志文件路径和权限",
    ].join("\n");

    await msg.edit({ text: summaryText });
    return;
  }

  let target: string | number = "me";
  const db = new SendLogDB();
  target = db.getTarget();
  db.close();

  try {
    // 初始响应不显示目标
    await msg.edit({ text: `🔍 正在搜索日志文件...` });

    const { outLog, errLog } = await findLogFiles();
    console.log("Found logs:", { outLog, errLog });

    if (!outLog && !errLog) {
      await msg.edit({
        text: "❌ 未找到日志文件\n\n已检查路径:\n• ./logs/musegram.log（合并日志）\n• $PM2_LOG_DIR/musegram-out.log / musegram-error.log（如已设置）\n• ~/.pm2/logs/musegram-out.log / musegram-error.log / musegram-err.log\n• /var/log/musegram/out.log / error.log\n\n建议:\n• 检查 systemd 服务状态（systemctl status musegram）\n• 确认日志文件路径",
      });
      return;
    }

    let sentCount = 0;
    const results: string[] = [];

    // 发送输出日志
    if (outLog) {
      try {
        const stats = await fs.stat(outLog);
        const sizeKB = Math.round(stats.size / 1024);
        console.log(`Sending output log: ${outLog} (${sizeKB}KB) to ${target}`);

        if (stats.size > 50 * 1024 * 1024) {
          results.push(`⚠️ 输出日志过大 (${sizeKB}KB)，已跳过`);
        } else {
          await msg.client?.sendFile(target, {
            file: outLog,
            caption: `📄 日志 ${path.basename(outLog)} (${sizeKB}KB)`,
          });
          results.push(`✅ 日志已发送 (${sizeKB}KB)`);
          sentCount++;
        }
      } catch (error: any) {
        console.error("Error sending output log:", error);
        results.push(
          `❌ 输出日志发送失败: ${
            error.message?.substring(0, 50) || "未知错误"
          }`
        );
      }
    }

    // 发送错误日志（合并单文件时与 outLog 相同，跳过）
    if (errLog && errLog !== outLog) {
      try {
        const stats = await fs.stat(errLog);
        const sizeKB = Math.round(stats.size / 1024);
        console.log(`Sending error log: ${errLog} (${sizeKB}KB) to ${target}`);

        if (stats.size > 50 * 1024 * 1024) {
          results.push(`⚠️ 错误日志过大 (${sizeKB}KB)，已跳过`);
        } else {
          await msg.client?.sendFile(target, {
            file: errLog,
            caption: `🚨 错误日志 ${path.basename(errLog)} (${sizeKB}KB)`,
          });
          results.push(`✅ 错误日志已发送 (${sizeKB}KB)`);
          sentCount++;
        }
      } catch (error: any) {
        console.error("Error sending error log:", error);
        results.push(
          `❌ 错误日志发送失败: ${
            error.message?.substring(0, 50) || "未知错误"
          }`
        );
      }
    }

    const summaryText = [
      sentCount > 0 ? "📋 日志发送完成" : "⚠️ 日志发送失败",
      "",
      ...results,
      "",
      sentCount > 0 ? `📱 日志文件已发送` : "💡 建议检查日志文件路径和权限",
    ].join("\n");

    await msg.edit({ text: summaryText });
  } catch (error: any) {
    console.error("SendLog plugin error:", error);
    const errorMsg =
      error.message?.length > 100
        ? error.message.substring(0, 100) + "..."
        : error.message;
    await msg.edit({
      text: `❌ 日志发送失败\n\n错误信息: ${
        errorMsg || "未知错误"
      }\n\n可能的解决方案:\n• 检查文件权限\n• 确认 systemd 服务状态（systemctl status musegram）\n• 重启 Musegram 服务`,
    });
  }
};

class SendLogPlugin extends Plugin {

  description: string = `发送日志文件到收藏夹或自定义目标\n<code>${mainPrefix}sendlog</code> 发送日志文件\n<code>${mainPrefix}sendlog set &lt;对话 ID|@用户名|me&gt;</code> 设置发送目标 (默认 me)\n<code>${mainPrefix}sendlog clean</code> 清理日志文件\n日志等级用 <code>${mainPrefix}loglevel</code>`;
  hiddenCommands = ["log"];
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    sendlog: fn,
    log: fn,
  };
}

export default new SendLogPlugin();
