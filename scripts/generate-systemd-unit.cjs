"use strict";
const path = require("path");
const os = require("os");
const { memoryBudget } = require("./memory-budget.cjs");
const dir = path.resolve(process.argv[2] || path.join(__dirname, ".."));
const user = process.argv[3] || "";
const budget = memoryBudget();
const major = Number(process.versions.node.split(".")[0]);
const nodeOptions = [
  "--max-old-space-size=" + budget.heapMB,
  "--max-semi-space-size=" + Math.min(64, Math.max(16, Math.round(budget.heapMB / 8))),
  "--expose-gc",
  ...(major >= 22 ? ["--localstorage-file=" + path.join(dir, ".node-localstorage")] : []),
].join(" ");
const lines = [
  "[Unit]",
  "Description=Musegram Telegram userbot",
  "After=network-online.target",
  "Wants=network-online.target",
  "StartLimitIntervalSec=60",
  "StartLimitBurst=10",
  "",
  "[Service]",
  "Type=simple",
  ...(user ? ["User=" + user] : []),
  "WorkingDirectory=" + dir,
  "ExecStart=" + process.execPath + " -r tsconfig-paths/register -r ./scripts/esbuild-register.cjs src/index.ts",
  "Restart=always",
  "RestartSec=0",
  "MemoryMax=" + budget.restartMB + "M",
  "TimeoutStopSec=8",
  "KillMode=process",
  "Environment=NODE_ENV=production",
  "Environment=UV_THREADPOOL_SIZE=" + Math.min(16, Math.max(4, os.cpus().length * 2)),
  'Environment="NODE_OPTIONS=' + nodeOptions + '"',
  ...(major >= 22 ? ["Environment=NODE_COMPILE_CACHE=" + path.join(dir, ".compile-cache")] : []),
  "StandardOutput=journal",
  "StandardError=journal",
  "SyslogIdentifier=musegram",
  "",
  "[Install]",
  "WantedBy=" + (user && user !== "root" ? "default.target" : "multi-user.target"),
  "",
];
process.stdout.write(lines.join("\n"));
