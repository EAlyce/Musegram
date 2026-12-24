import { execSync } from "child_process";
import fs from "fs";
import path from "path";

/**
 * 版本号唯一来源：package.json 的 version。
 * help / update / 登录设备显示 / User-Agent 全部读这里，不再硬编码。
 * GitHub Release 标签由 daily-release workflow 按此版本打（v<version>）。
 */
const APP_NAME = "Musegram";

function readVersion(): string {
  try {
    const packagePath = path.join(process.cwd(), "package.json");
    const packageData = JSON.parse(fs.readFileSync(packagePath, "utf-8"));
    return packageData.version || "未知版本";
  } catch (error) {
    console.error("Failed to read version:", error);
    return "未知版本";
  }
}

function readDisplayVersion(): string {
  const version = readVersion();
  try {
    // Deployed instances copy files into an older checkout, so git HEAD
    // there is stale; deploy writes the real commit to .build-commit.
    const stamp = fs.readFileSync(path.join(process.cwd(), ".build-commit"), "utf-8").trim();
    if (stamp) return `${version}(${stamp.slice(0, 7)})`;
  } catch { /* no stamp: fall through to git */ }
  try {
    const commit = execSync("git rev-parse --short HEAD", {
      cwd: process.cwd(),
      encoding: "utf-8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return commit ? `${version}(${commit})` : version;
  } catch {
    return version;
  }
}

/** 设备名只写应用名，版本走 appVersion，避免设备页出现两行版本号对不上。 */
function readAppName(): string {
  try {
    const rawJson = fs.readFileSync(path.join(process.cwd(), "config.json"), "utf-8");
    const configured = JSON.parse(rawJson).app_name;
    if (!configured) return APP_NAME;
    return configured;
  } catch {
    return APP_NAME;
  }
}

/**
 * Telegram 登录设备参数（设备页显示）。
 * deviceModel=应用名，appVersion=package.json 版本，systemVersion=真实运行时。
 * 不设置时协议库默认 appVersion="1.0"，会和真实版本不一致。
 */
function readDeviceParams(): {
  deviceModel: string;
  systemVersion: string;
  appVersion: string;
} {
  return {
    deviceModel: readAppName(),
    systemVersion: `Node ${process.version} ${process.platform}/${process.arch}`,
    appVersion: readVersion(),
  };
}

function userAgent(component: string): string {
  return `${APP_NAME}-${component}/${readVersion()}`;
}

export { APP_NAME, readVersion, readDisplayVersion, readAppName, readDeviceParams, userAgent };
