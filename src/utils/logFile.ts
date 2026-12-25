/**
 * Merged single-stream log access (PagerMaid-style: one log file).
 *
 * Runtime writes stdout+stderr into one file via pm2 `log_file`
 * (logs/musegram.log). Older installs split out.log/error.log; when the
 * merged file does not exist yet we merge the legacy pair by their pm2
 * timestamp prefix so viewers still see one chronological page.
 */
import fs from "fs";
import path from "path";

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
    .replace(/((?:token|api[_-]?key|secret|password)\s*[:=]\s*)\S+/gi, "$1[已遮罩]");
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
  if (fs.existsSync(merged) && fs.statSync(merged).size > 0) {
    lines = toLines(readTail(merged));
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
