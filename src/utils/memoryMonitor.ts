/**
 * 进程内存监控：每 5 分钟采样 heap/rss/external 打日志，超阈值 WARN，
 * heap 超 400MB 时写一次堆快照到 logs/ 供事后定位泄漏（每进程至多一次）。
 * 背景：2026-12-20 两次 heap OOM、pm2 内存重启 7 次，当时无采样无快照。
 */
import * as fs from "fs";
import * as path from "path";
import * as v8 from "v8";

const SAMPLE_MS = 5 * 60 * 1000;
const WARN_HEAP_MB = 350;
const WARN_RSS_MB = 450;
const SNAPSHOT_HEAP_MB = 400;

let started = false;
let snapshotTaken = false;
let lastHeapMb = 0;

function mb(bytes: number): number {
  return Math.round((bytes / 1024 / 1024) * 10) / 10;
}

export function startMemoryMonitor(): void {
  if (started) return;
  started = true;
  const timer = setInterval(() => {
    try {
      const u = process.memoryUsage();
      const heapMb = mb(u.heapUsed);
      const rssMb = mb(u.rss);
      const delta = Math.round((heapMb - lastHeapMb) * 10) / 10;
      lastHeapMb = heapMb;
      const line = `[MEM] heap ${heapMb}MB (delta ${delta >= 0 ? "+" : ""}${delta}) rss ${rssMb}MB external ${mb(u.external)}MB arrayBuffers ${mb(u.arrayBuffers)}MB`;
      if (heapMb >= WARN_HEAP_MB || rssMb >= WARN_RSS_MB) {
        console.warn(`${line} WARN over threshold heap>=${WARN_HEAP_MB}MB or rss>=${WARN_RSS_MB}MB`);
      } else {
        console.log(line);
      }
      if (!snapshotTaken && heapMb >= SNAPSHOT_HEAP_MB) {
        snapshotTaken = true;
        const dir = path.join(process.cwd(), "logs");
        fs.mkdirSync(dir, { recursive: true });
        const file = path.join(dir, `heap-${new Date().toISOString().replace(/[:.]/g, "-")}.heapsnapshot`);
        v8.writeHeapSnapshot(file);
        console.warn(`[MEM] heap over ${SNAPSHOT_HEAP_MB}MB, heap snapshot written: ${file}`);
      }
    } catch (e) {
      console.error("[MEM] sample failed:", e);
    }
  }, SAMPLE_MS);
  timer.unref();
}
