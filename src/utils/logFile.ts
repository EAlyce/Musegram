/**
 * Merged single-stream log access (PagerMaid-style: one log page).
 *
 * Under systemd stdout+stderr go to the journal (journalctl -u musegram);
 * panel/bot viewers read it back from there. Older installs wrote
 * logs/musegram.log (or split out.log/error.log); those files are still
 * read as a fallback so viewers see one chronological page either way.
 */
import fs from "fs";
import path from "path";
import zlib from "zlib";
import { execFileSync } from "child_process";

export type LogLevelName = "DEBUG" | "INFO" | "WARN" | "ERROR" | "OTHER";
export interface LogLine { level: LogLevelName; text: string }

const ANSI = /\x1b\[[0-9;]*m/g;
const LEVEL_RE = /\[(DEBUG|INFO|WARN|WARNING|ERROR|FATAL)\s*\]/;
const PM2_TS = /^(\d{4}-\d{2}-\d{2}T[\d:.]+Z?):\s?/;

/** Mask credentials wherever they surface in log text (panel + bot). */
export function redactSecrets(text: string): string {
  return text
    .replace(/bot\d+:[A-Za-z0-9_-]{20,}/g, "bot[已遮罩]")
    .replace(/\b\d{6,}:[A-Za-z0-9_-]{30,}\b/g, "[已遮罩]")
    .replace(/\bgh[pousr]_[A-Za-z0-9]{20,}\b/g, "[已遮罩]")
    .replace(/\bgithub_pat_[A-Za-z0-9_]{20,}\b/g, "[已遮罩]")
    .replace(/\bsk-[A-Za-z0-9_-]{16,}\b/g, "[已遮罩]")
    .replace(/(Bearer\s+)[A-Za-z0-9._~+/=-]{12,}/gi, "$1[已遮罩]")
    .replace(/((?:token|api[_-]?key|secret|password|session|auth[_-]?key)\s*[:=]\s*)\S+/gi, "$1[已遮罩]")
    .replace(/(\b[a-z][a-z0-9+.-]*:\/\/[^\s/@:]+:)[^\s/@]+(@)/gi, "$1[已遮罩]$2");
}

export function mergedLogPath(cwd = process.cwd()): string {
  return path.join(cwd, "logs", "musegram.log");
}

function readTail(file: string, maxBytes = 2 * 1024 * 1024): string {
  const st = fs.statSync(file);
  const start = Math.max(0, st.size - maxBytes);
  const fd = fs.openSync(file, "r");
  try {
    const buf = Buffer.alloc(st.size - start);
    fs.readSync(fd, buf, 0, buf.length, start);
    let text = buf.toString("utf8");
    if (start > 0) text = text.slice(text.indexOf("\n") + 1);
    return text;
  } finally { fs.closeSync(fd); }
}

function toLines(raw: string): LogLine[] {
  const out: LogLine[] = [];
  let prev: LogLevelName = "OTHER";
  for (const line of raw.split("\n")) {
    const text = redactSecrets(line.replace(ANSI, "").replace(PM2_TS, "").trimEnd());
    if (!text.trim()) continue;
    const m = LEVEL_RE.exec(text);
    let level: LogLevelName = prev;
    if (m) {
      const g = m[1];
      level = g === "WARNING" ? "WARN" : g === "FATAL" ? "ERROR" : (g as LogLevelName);
      prev = level;
    }
    out.push({ level, text });
  }
  return out;
}

/** One chronological page: merged file, or legacy out+error merged by time. */
export function readMergedLog(opts: { limit?: number; level?: string; query?: string } = {}): {
  file: string; lines: LogLine[]; counts: Record<LogLevelName, number>;
} {
  const dir = path.join(process.cwd(), "logs");
  const merged = mergedLogPath();
  let file = "musegram.log";
  let lines: LogLine[] = [];
  // 轮转文件一并读：旧版日志轮转后，只读当前文件会让
  // 面板/导出看不到刚轮转走的未读日志。按文件名时间序拼接尾部，
  // 总量封顶约 4MB，含 .gz 压缩轮转。
  // systemd: journal is the live log; the file below is legacy history.
  if (process.env.INVOCATION_ID) {
    for (const args of [["-u", "musegram"], ["--user", "-u", "musegram"]]) {
      try {
        const raw = execFileSync("journalctl", [...args, "--no-pager", "-o", "cat", "-n", "3000"], {
          encoding: "utf8", timeout: 5000, maxBuffer: 8 * 1024 * 1024,
        });
        if (raw.trim()) {
          const lines = toLines(raw);
          const counts: Record<LogLevelName, number> = { DEBUG: 0, INFO: 0, WARN: 0, ERROR: 0, OTHER: 0 };
          for (const l of lines) counts[l.level]++;
          const level = (opts.level || "ALL").toUpperCase();
          const q = (opts.query || "").trim().toLowerCase();
          let filtered = lines;
          if (level !== "ALL") filtered = filtered.filter((l) => l.level === level);
          if (q) filtered = filtered.filter((l) => l.text.toLowerCase().includes(q));
          const limit = Math.min(Math.max(opts.limit || 300, 1), 1000);
          return { file: "journalctl -u musegram", lines: filtered.slice(-limit), counts };
        }
      } catch { /* try next scope, then file fallback */ }
    }
  }
  const rotated = (() => {
    try {
      return fs.readdirSync(dir)
        .filter((n) => /^musegram__.*\.log(\.gz)?$/.test(n))
        .sort();
    } catch { return []; }
  })();
  if (fs.existsSync(merged) && fs.statSync(merged).size > 0) {
    const chunks: string[] = [];
    let budget = 4 * 1024 * 1024;
    const readOne = (f: string): string => {
      try {
        if (f.endsWith(".gz")) {
          const raw = zlib.gunzipSync(fs.readFileSync(f)).toString("utf8");
          return raw.length > budget ? raw.slice(raw.length - budget) : raw;
        }
        return readTail(f, Math.max(64 * 1024, budget));
      } catch { return ""; }
    };
    const current = readOne(merged);
    chunks.unshift(current);
    budget -= current.length;
    for (let i = rotated.length - 1; i >= 0 && budget > 0; i--) {
      const text = readOne(path.join(dir, rotated[i]));
      if (text) { chunks.unshift(text); budget -= text.length; }
    }
    lines = toLines(chunks.join("\n"));
    if (rotated.length) file = `musegram.log + ${rotated.length} 个轮转文件`;
  } else {
    const parts: { ts: string; line: LogLine }[] = [];
    for (const name of ["out.log", "error.log"]) {
      const f = path.join(dir, name);
      if (!fs.existsSync(f)) continue;
      for (const rawLine of readTail(f).split("\n")) {
        const ts = PM2_TS.exec(rawLine)?.[1] || "";
        const [line] = toLines(rawLine);
        if (line) parts.push({ ts, line });
      }
    }
    parts.sort((a, b) => (a.ts < b.ts ? -1 : a.ts > b.ts ? 1 : 0));
    lines = parts.map((x) => x.line);
    file = parts.length ? "out.log + error.log（旧格式合并）" : "musegram.log";
  }
  const counts: Record<LogLevelName, number> = { DEBUG: 0, INFO: 0, WARN: 0, ERROR: 0, OTHER: 0 };
  for (const l of lines) counts[l.level]++;
  const level = (opts.level || "ALL").toUpperCase();
  const q = (opts.query || "").trim().toLowerCase();
  let filtered = lines;
  if (level !== "ALL") filtered = filtered.filter((l) => l.level === level);
  if (q) filtered = filtered.filter((l) => l.text.toLowerCase().includes(q));
  const limit = Math.min(Math.max(opts.limit || 300, 1), 1000);
  return { file, lines: filtered.slice(-limit), counts };
}
