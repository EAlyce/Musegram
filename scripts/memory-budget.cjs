'use strict';
/**
 * 内存预算：面向 512MB 小机器的默认口径，env 可调。
 * MUSEGRAM_MEMORY_MB = 进程总预算（默认 512）
 *   heap 上限 = 预算 60%（512 -> 307MB），留 40% 给 native/buffer/栈，
 *   避免旧口径 heap=512 等于整机内存、GC 还没来得及回收就被 OOM 杀。
 *   systemd MemoryMax 线 = 预算 85%（512 -> 435MB），在 OOM 前优雅重启。
 * MUSEGRAM_HEAP_MB 可单独覆盖 heap 上限。
 */
function intEnv(name) {
  const v = Number(process.env[name]);
  return Number.isFinite(v) && v > 0 ? Math.floor(v) : null;
}
function memoryBudget() {
  const totalMB = Math.floor(require('os').totalmem() / 1048576);
  const autoMB = totalMB >= 16384 ? 2048 : totalMB >= 8192 ? 1024 : totalMB >= 4096 ? 768 : 512;
  const budgetMB = Math.max(256, intEnv('MUSEGRAM_MEMORY_MB') || autoMB);
  const heapMB = Math.max(128, intEnv('MUSEGRAM_HEAP_MB') || Math.round(budgetMB * 0.6));
  const restartMB = Math.max(heapMB + 32, Math.round(budgetMB * 0.85));
  return { budgetMB, heapMB, restartMB };
}
module.exports = { memoryBudget };
