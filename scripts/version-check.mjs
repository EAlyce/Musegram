#!/usr/bin/env node
// 统一版本校验：主版本唯一来源 package.json，各端引用必须一致。
// 用法: node scripts/version-check.mjs [vX.Y.Z]
import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (f) => fs.readFileSync(path.join(root, f), "utf-8");
const fail = [];
const pkg = JSON.parse(read("package.json"));
const version = pkg.version;
if (!/^\d+\.\d+\.\d+$/.test(version || "")) fail.push(`package.json version 不是 SemVer: ${version}`);

// Android 构建必须从 package.json 读主版本，文件名带版本_时间
const buildSh = read("android/build.sh");
if (!buildSh.includes("../package.json")) fail.push("android/build.sh 未从 ../package.json 读主版本");
if (!buildSh.includes('Musegram-${VERSION_NAME}.apk')) fail.push("android/build.sh 产物名不是 Musegram-<版本>_<时间>.apk");
if (/VERSION_CODE="\$\(\( \$\(date \+%s\)/.test(buildSh)) fail.push("versionCode 必须由 BUILD_TS 确定性推导，不得用当前时间另算");

// AndroidManifest 只是占位，构建时覆盖；禁止把真实版本写死进去冒充来源
const manifest = read("android/AndroidManifest.xml");
const mName = manifest.match(/android:versionName="([^"]*)"/)?.[1];
if (mName && mName !== "1.0.0" && !mName.startsWith(version)) {
  fail.push(`AndroidManifest versionName=${mName} 与主版本 ${version} 不一致（应为占位 1.0.0，构建时覆盖）`);
}

// 面板/帮助等运行时显示必须走 musegramInfoHelper，不得硬编码版本
const helper = read("src/utils/musegramInfoHelper.ts");
if (!helper.includes("package.json")) fail.push("musegramInfoHelper 未读 package.json");

// 文档必须存在且写明唯一来源
const doc = read("docs/VERSIONING.md");
if (!doc.includes("package.json") || !doc.includes("Musegram-x.y.z_")) fail.push("docs/VERSIONING.md 缺少统一规则说明");

// 可选：标签与主版本一致
const tag = process.argv[2];
if (tag && tag !== `v${version}`) fail.push(`标签 ${tag} 与主版本 v${version} 不一致`);

if (fail.length) {
  console.error("版本校验失败:\n- " + fail.join("\n- "));
  process.exit(1);
}
console.log(`版本校验通过: 主版本 ${version}` + (tag ? `，标签 ${tag} 一致` : ""));
