import { spawn } from "child_process";
import { Plugin, type PluginRuntimeContext } from "@utils/pluginBase";
import { Api } from "teleproto";
import type { GenerationContext } from "@utils/generationContext";
import { tryGetCurrentGenerationContext } from "@utils/runtimeManager";
import { getPrefixes } from "@utils/pluginManager";
const mainPrefix = getPrefixes()[0];


function truncate(text: string, max = 3500) {
  if (text.length <= max) return text;
  return text.slice(0, max) + "\n\n…(输出过长，已截断)";
}

type ExecResult = {
  stdout: string;
  stderr: string;
};

function abortError(reason?: unknown): Error {
  if (reason instanceof Error) return reason;
  if (typeof reason === "string") return new Error(reason);
  return new Error("Command aborted");
}

function parseCommand(command: string): { file: string; args: string[] } | null {
  const tokens: string[] = [];
  let current = "";
  let inQuotes = false;
  let quoteChar = "";

  for (let i = 0; i < command.length; i++) {
    const char = command[i];

    if ((char === '"' || char === "'") && !inQuotes) {
      inQuotes = true;
      quoteChar = char;
    } else if (char === quoteChar && inQuotes) {
      inQuotes = false;
      quoteChar = "";
    } else if (char === " " && !inQuotes) {
      if (current) {
        tokens.push(current);
        current = "";
      }
    } else {
      current += char;
    }
  }
  if (current) tokens.push(current);

  if (tokens.length === 0) return null;
  return { file: tokens[0], args: tokens.slice(1) };
}

function runOwnedExec(command: string, lifecycle: GenerationContext): Promise<ExecResult> {
  const parsed = parseCommand(command);
  if (!parsed) {
    return Promise.reject(new Error("Empty command"));
  }
  const { file, args } = parsed;

  return lifecycle.runTask(
    async (signal) =>
      await new Promise<ExecResult>((resolve, reject) => {
        let settled = false;

        const finish = (callback: () => void): void => {
          if (settled) return;
          settled = true;
          signal.removeEventListener("abort", onAbort);
          callback();
        };

        const child = lifecycle.trackChildProcess(spawn(file, args, {
          detached: process.platform !== "win32",
        }), {
          label: "exec:command",
        });
        const killTree = () => {
          if (child.killed || child.exitCode !== null) return;
          try {
            if (process.platform !== "win32" && child.pid) process.kill(-child.pid, "SIGTERM");
            else child.kill();
          } catch {
            child.kill();
          }
        };
        let stdout = "";
        let stderr = "";
        let outputBytes = 0;
        const onData = (target: "stdout" | "stderr") => (chunk: Buffer) => {
          outputBytes += chunk.length;
          if (outputBytes > 10 * 1024 * 1024) {
            killTree();
            finish(() => reject(new Error("命令输出超过 10 MiB 上限")));
            return;
          }
          if (target === "stdout") stdout += chunk.toString();
          else stderr += chunk.toString();
        };
        child.stdout?.on("data", onData("stdout"));
        child.stderr?.on("data", onData("stderr"));
        const timer = setTimeout(() => {
          killTree();
          finish(() => reject(new Error("命令执行超时（10 分钟）")));
        }, 10 * 60 * 1000);
        timer.unref?.();
        child.once("close", (code) => {
          clearTimeout(timer);
          if (code === 0) finish(() => resolve({ stdout, stderr }));
          else finish(() => reject(Object.assign(new Error(`命令退出码 ${code}`), { stdout, stderr })));
        });

        const onAbort = (): void => {
          killTree();
          finish(() => reject(abortError(signal.reason)));
        };

        signal.addEventListener("abort", onAbort, { once: true });
        child.once("error", (error) => { clearTimeout(timer); finish(() => reject(error)); });

        if (signal.aborted) {
          onAbort();
        }
      }),
    { label: "exec:shell-command" }
  );
}

async function handleExec(params: { msg: Api.Message; command: string; lifecycle: GenerationContext }) {
  const { msg, command, lifecycle } = params;

  const start = Date.now();

  await msg.edit({
    text:
      `✅ 已开始执行命令…\n` +
      `命令：\`${command}\`\n` +
      `状态：运行中 0s`,
    parseMode: "markdown",
  });

  let stopped = false;

  const timer = lifecycle.setInterval(() => {
    if (stopped) return;
    const cost = ((Date.now() - start) / 1000).toFixed(0);
    void msg.edit({
      text:
        `✅ 已开始执行命令…\n` +
        `命令：\`${command}\`\n` +
        `状态：运行中 ${cost}s`,
      parseMode: "markdown",
    }).catch(() => undefined);
  }, 2000, { label: "exec:status-interval" });

  try {
    const { stdout, stderr } = await runOwnedExec(command, lifecycle);
    stopped = true;
    clearInterval(timer);

    const costMs = Date.now() - start;

    let text =
      `✅ 执行完成（${(costMs / 1000).toFixed(2)}s）\n` +
      `命令：\`${command}\`\n\n` +
      `标准输出：\n${stdout || "(无输出)"}`;

    if (stderr) {
      text += `\n\n标准错误：\n${stderr}`;
    }

    await msg.edit({
      text: truncate(text),
      parseMode: "markdown",
    });
  } catch (error) {
    stopped = true;
    clearInterval(timer);

    const costMs = Date.now() - start;

    await msg.edit({
      text: truncate(
        `❌ 执行失败（${(costMs / 1000).toFixed(2)}s）\n` +
          `命令：\`${command}\`\n\n` +
          `错误：${String(error)}`
      ),
      parseMode: "markdown",
    });
  }
}

class ExecPlugin extends Plugin {
  private lifecycle: GenerationContext | null = null;

  setup(context: PluginRuntimeContext): void {
    this.lifecycle = context.lifecycle;
  }

  cleanup(): void {
    this.lifecycle = null;
  }

  // Resolve the lifecycle for the current command invocation. Prefers the
  // setup()-injected context but falls back to the live runtime context.
  // This guards against a race where setup() failed for an earlier plugin
  // in the load order, leaving this plugin's cmdHandlers registered but
  // its `lifecycle` field still null. Since cmdHandlers only fire from the
  // currently-installed root message handler, the active runtime context
  // is always the correct one to use.
  private resolveLifecycle(): GenerationContext {
    if (this.lifecycle && !this.lifecycle.signal.aborted) {
      return this.lifecycle;
    }
    const fallback = tryGetCurrentGenerationContext();
    if (fallback && !fallback.signal.aborted) {
      this.lifecycle = fallback;
      return fallback;
    }
    throw new Error("Exec plugin lifecycle is not initialized");
  }

  description: string = `在服务器上执行命令并返回输出
<code>${mainPrefix}exec &lt;命令&gt;</code> - 执行命令（例：<code>${mainPrefix}exec ls -la</code>）
<code>${mainPrefix}exec</code> - 显示用法
命令按空格与引号切分为程序与参数直接执行，不经 shell，管道/重定向/变量展开不生效；输出超过 3500 字截断并标注。`;
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    exec: async (msg) => {
      // Strip the matched prefix (any length), then the command token.
      // Old parse `slice(1).replace(/^\S+\s+/, "")` left a bare ".exec"
      // as command="exec" and spawned it (ENOENT); a multi-char prefix
      // also corrupted the first token.
      const text = (msg.message || "").trim();
      const prefix = [...getPrefixes()]
        .sort((a, b) => b.length - a.length)
        .find((p) => text.startsWith(p));
      const rest = prefix ? text.slice(prefix.length) : text;
      const command = rest.replace(/^\S+/, "").trim();
      if (!command) {
        await msg.edit({
          text: `用法：<code>${mainPrefix}exec &lt;命令&gt;</code>\n例：<code>${mainPrefix}exec ls -la</code>`,
          parseMode: "html",
        });
        return;
      }
      const lifecycle = this.resolveLifecycle();
      await handleExec({ msg, command, lifecycle });
    },
  };
}

export default new ExecPlugin();
