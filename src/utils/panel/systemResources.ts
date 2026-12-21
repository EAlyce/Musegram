/**
 * Musegram Panel — 实时资源占用采样（bot 状态与小程序主页共用同一口径）。
 * bot 聊天框点击状态时采样一次；小程序主页手动刷新采样、可见时每 10 秒自动刷新。
 */

import * as fs from "fs";
import * as os from "os";

export interface UsageSnapshot {
  percent: number;
  used: number;
  total: number;
}

export interface SystemResources {
  /** 全部 CPU 核心总和占用（0-100%，非单核口径） */
  cpu: { percent: number; cores: number } | null;
  memory: UsageSnapshot | null;
  disk: UsageSnapshot | null;
  /** Musegram 进程本身占用：CPU 为全部核心总和口径，内存为 RSS */
  process: {
    cpuPercent: number;
    rss: number;
    heapUsed: number;
    heapTotal: number;
    memoryPercent: number;
    pid: number;
    uptimeSec: number;
  } | null;
  sampledAt: number;
}

export function formatGB(bytes: number): string {
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

export function formatMB(bytes: number): string {
  return bytes >= 1024 ** 3 ? formatGB(bytes) : `${(bytes / 1024 ** 2).toFixed(0)} MB`;
}

function cpuTimesTotal(): { idle: number; total: number; cores: number } {
  const cpus = os.cpus();
  let idle = 0;
  let total = 0;
  for (const cpu of cpus) {
    idle += cpu.times.idle;
    total += cpu.times.user + cpu.times.nice + cpu.times.sys + cpu.times.idle + cpu.times.irq;
  }
  return { idle, total, cores: cpus.length };
}

function memoryUsage(): UsageSnapshot {
  // Linux 用 MemAvailable 口径（与 free/htop 一致），os.freemem 不含可回收缓存会虚高。
  try {
    const meminfo = fs.readFileSync("/proc/meminfo", "utf8");
    const totalKb = Number(/MemTotal:\s+(\d+) kB/.exec(meminfo)?.[1]);
    const availKb = Number(/MemAvailable:\s+(\d+) kB/.exec(meminfo)?.[1]);
    if (totalKb > 0 && availKb >= 0) {
      const total = totalKb * 1024;
      const used = total - availKb * 1024;
      return { percent: (used / total) * 100, used, total };
    }
  } catch { /* 非 Linux 走 os 口径 */ }
  const total = os.totalmem();
  const used = total - os.freemem();
  return { percent: total > 0 ? (used / total) * 100 : 0, used, total };
}

function diskUsage(): UsageSnapshot | null {
  try {
    const st = fs.statfsSync(process.cwd());
    const total = st.blocks * st.bsize;
    const used = total - st.bfree * st.bsize;
    const avail = st.bavail * st.bsize;
    // 与 df Use% 同口径：used / (used + avail)
    const percent = used + avail > 0 ? (used / (used + avail)) * 100 : 0;
    return { percent, used, total };
  } catch {
    return null;
  }
}

/**
 * 一次采样同时测系统 CPU 与 Musegram 进程 CPU（同一时间窗，口径可比）。
 * 进程 CPU = 进程 CPU 时间增量 / (窗口时长 × 核心数)，与系统总和同为 0-100%。
 */
export async function sampleSystemResources(sampleMs = 500): Promise<SystemResources> {
  const cpuA = cpuTimesTotal();
  const procA = process.cpuUsage();
  const t0 = Date.now();
  await new Promise((r) => setTimeout(r, sampleMs));
  const elapsedMs = Math.max(1, Date.now() - t0);
  const cpuB = cpuTimesTotal();
  const procDelta = process.cpuUsage(procA);

  const totalDelta = cpuB.total - cpuA.total;
  const idleDelta = cpuB.idle - cpuA.idle;
  const cpu = totalDelta > 0
    ? {
        percent: Math.min(100, Math.max(0, (1 - idleDelta / totalDelta) * 100)),
        cores: cpuB.cores,
      }
    : null;

  const memory = (() => { try { return memoryUsage(); } catch { return null; } })();
  const mem = process.memoryUsage();
  const procCpuPercent = Math.min(
    100,
    Math.max(0, ((procDelta.user + procDelta.system) / (elapsedMs * 1000 * Math.max(1, cpuB.cores))) * 100),
  );

  return {
    cpu,
    memory,
    disk: diskUsage(),
    process: {
      cpuPercent: procCpuPercent,
      rss: mem.rss,
      heapUsed: mem.heapUsed,
      heapTotal: mem.heapTotal,
      memoryPercent: memory && memory.total > 0 ? (mem.rss / memory.total) * 100 : 0,
      pid: process.pid,
      uptimeSec: Math.floor(process.uptime()),
    },
    sampledAt: Date.now(),
  };
}

/** bot 状态消息用的文本行（点击时采样一次，不自动刷新）。 */
export async function systemResourceLines(): Promise<string[]> {
  const r = await sampleSystemResources().catch(() => null);
  if (!r) return [];
  const lines: string[] = [];
  if (r.cpu) lines.push(`CPU：${r.cpu.percent.toFixed(1)}%（${r.cpu.cores} 核总和）`);
  if (r.memory) lines.push(`内存：${r.memory.percent.toFixed(1)}%（${formatGB(r.memory.used)} / ${formatGB(r.memory.total)}）`);
  if (r.disk) lines.push(`硬盘：${r.disk.percent.toFixed(1)}%（${formatGB(r.disk.used)} / ${formatGB(r.disk.total)}）`);
  if (r.process) lines.push(`Musegram 占用：CPU ${r.process.cpuPercent.toFixed(1)}% · 内存 ${formatMB(r.process.rss)}（占系统 ${r.process.memoryPercent.toFixed(1)}%）`);
  return lines;
}
