import { execFileSync } from "child_process";
import fs from "fs";
import path from "path";

function buildCleanEnv(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env };
  // 当前进程若由包管理器启动，会携带 npm_* 环境变量，子进程继承可能报错。
  for (const key of Object.keys(env)) {
    if (/^npm_(config_|package_|lifecycle_|command)/i.test(key)) {
      delete env[key];
    }
  }
  return env;
}

function resolvePnpm(): { cmd: string; prefix: string[] } {
  const besideNode = path.join(path.dirname(process.execPath), "pnpm");
  if (fs.existsSync(besideNode)) return { cmd: besideNode, prefix: [] };
  for (const dir of (process.env.PATH || "").split(path.delimiter)) {
    if (dir && fs.existsSync(path.join(dir, "pnpm"))) return { cmd: "pnpm", prefix: [] };
  }
  const corepack = path.join(path.dirname(process.execPath), "corepack");
  if (fs.existsSync(corepack)) return { cmd: corepack, prefix: ["pnpm"] };
  return { cmd: "pnpm", prefix: [] };
}

function runPnpm(args: string[]): void {
  const { cmd, prefix } = resolvePnpm();
  execFileSync(cmd, [...prefix, ...args], {
    cwd: path.resolve(process.cwd()),
    env: buildCleanEnv(),
    stdio: "pipe",
    encoding: "utf-8",
  });
}

/**
 * pnpm_install - 安装指定的包（pnpm add）
 * @param pkg 包名
 * @param version 版本号（可选）
 */
export function pnpm_install(pkg: string, version?: string) {
  const fullName = version ? pkg + "@" + version : pkg;
  try {
    require.resolve(pkg);
    console.log('Package "' + pkg + '" is already installed.');
  } catch {
    console.log("Installing " + fullName + "...");
    try {
      runPnpm(["add", fullName]);
      console.log('Package "' + fullName + '" installed successfully.');
    } catch (error: any) {
      const stderr = error?.stderr?.toString?.() || error?.message || String(error);
      console.error("Failed to install " + fullName + ": " + stderr);
      throw error;
    }
  }
}

export function pnpm_install_project_dependencies() {
  console.log("Installing project dependencies...");
  try {
    const frozen = fs.existsSync(path.join(process.cwd(), "pnpm-lock.yaml"));
    // Runtime install only: devDependencies (@types/*, typescript) are
    // not needed to run Musegram. Dynamic plugin deps go through
    // pnpm_install() above (pnpm add, saved to dependencies by default).
    runPnpm(
      frozen
        ? ["install", "--prod", "--frozen-lockfile"]
        : ["install", "--prod"],
    );
    console.log("Project dependencies installed successfully.");
  } catch (error: any) {
    const stderr = error?.stderr?.toString?.() || error?.message || String(error);
    console.error("Failed to install project dependencies: " + stderr);
    throw error;
  }
}
