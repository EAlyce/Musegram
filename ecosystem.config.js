const path = require("path");
const { memoryBudget } = require("./scripts/memory-budget.cjs");
const budget = memoryBudget();
const major = Number(process.versions.node.split(".")[0]);
const nodeOptions = [
  `--max-old-space-size=${budget.heapMB}`,
  `--max-semi-space-size=${Math.min(64, Math.max(16, Math.round(budget.heapMB / 8)))}`,
  "--expose-gc",
  // Node 22+ localStorage 文件（teleproto/store2 加载时触碰）
  ...(major >= 22
    ? [`--localstorage-file=${path.join(__dirname, ".node-localstorage")}`]
    : []),
].join(" ");

module.exports = {
  apps: [
    {
      name: "musegram",
      // 直连 node 入口：去掉 pnpm -> sh -> run-tsx 三层包装。
      // 旧链路信号转发不可靠、pm2 默认 1.6s SIGKILL 截断优雅关机，
      // 是端口漂移与 panel bot 409 的来源之一；ELIFECYCLE 噪音也由此来。
      script: "src/index.ts",
      interpreter: "node",
      interpreter_args: "-r tsconfig-paths/register -r ./scripts/esbuild-register.cjs",
      cwd: __dirname,
      // 单流日志（PagerMaid 式单文件）：stdout+stderr 合并写入一个文件，
      // 查看时一页看全，不再分 out/error 两页。pm2-logrotate 照常轮转。
      log_file: "./logs/musegram.log",
      merge_logs: true,
      time: true,
      autorestart: true,
      max_restarts: 10,
      min_uptime: "10s",
      restart_delay: 0,
      kill_timeout: 8000,
      max_memory_restart: `${budget.restartMB}M`,
      env: {
        NODE_ENV: "production",
        UV_THREADPOOL_SIZE: String(Math.min(16, Math.max(4, require("os").cpus().length * 2))),
        NODE_OPTIONS: nodeOptions,
        // V8 编译缓存（Node 22+），加速重启/reload 的模块解析
        ...(major >= 22
          ? { NODE_COMPILE_CACHE: path.join(__dirname, ".compile-cache") }
          : {}),
      },
    },
  ],
};
