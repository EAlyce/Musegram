/**
 * 工作台（Workbench）：内置持久双道队列，适配 512MB 单机，不引外部队列。
 *
 * 双道串行：
 * - interactive 交互指令道：所有指令先入队再串行执行，防并发竞态与
 *   超时/API 限制导致任务丢失；调用方 await 完成，命令原语义不变。
 * - long 长任务道：shift 定向备份等长任务串行，首个接入者。
 * 两道共用 FLOOD_WAIT 全局闸门：任一任务遇到限流，闸门关闭到
 * Telegram 返回的秒数后，两道任务都等闸门打开再继续，任务不丢。
 *
 * 任务落盘（lowdb JSONL，assets/workbench/queue.jsonl）：状态机
 * queued/running/paused/completed/failed/cancelled，幂等键防重复
 * 执行，失败重试退避，进程重启自动恢复未完成任务（running 改回
 * queued 由已注册 handler 重新执行；交互指令靠 payload 里的
 * chatId/msgId 重新取回原消息执行）。
 *
 * 收件箱道（inbox，并发 3）：监听类消息先落盘入队再处理
 * （durable inbox/WAL 模式），处理成功才 ack 完成；崩溃重启重放
 * 未 ack 任务，幂等键防重复，失败退避重试、超限进死信
 * （failed/needsHuman）面板可手动重试。collectbot 收录已接入；
 * pmcaptcha/shift 实时转发仍直通（实时验证/转发不可延迟重放，
 * 且其状态各自落盘），评估结论见 collectbot 报告。
 */
import path from "path";
import { openStore, type Store } from "@utils/lowdbStore";
import { createDirectoryInAssets } from "@utils/pathHelpers";

export type WorkbenchLane = "interactive" | "long" | "inbox";
export type WorkbenchStatus =
  | "queued" | "running" | "paused" | "completed" | "failed" | "cancelled";

export interface WorkbenchTask {
  id: string;
  lane: WorkbenchLane;
  kind: string;
  label: string;
  payload?: Record<string, unknown>;
  status: WorkbenchStatus;
  idempotencyKey?: string;
  attempts: number;
  maxAttempts: number;
  createdAt: string;
  updatedAt: string;
  startedAt?: string;
  completedAt?: string;
  nextRunAt?: number | null;
  error?: string | null;
  result?: string | null;
  // ALAS 式调度字段：Enable / Command(kind+label) / NextRun(nextRunAt)
  enabled?: boolean;
  priority?: number;
  consecutiveFailures?: number;
  needsHuman?: boolean;
  repeat?: { successDelayMs?: number; failureDelayMs?: number };
}

interface WorkbenchData {
  tasks: Record<string, WorkbenchTask>;
  floodWaitUntil: number;
}

export type WorkbenchHandler = (
  task: WorkbenchTask
) => Promise<string | void>;

const handlers = new Map<string, WorkbenchHandler>();
const waiters = new Map<string, Array<{ resolve: (t: WorkbenchTask) => void; reject: (e: unknown) => void }>>();
const laneRunning: Record<WorkbenchLane, number> = { interactive: 0, long: 0, inbox: 0 };
const LANE_CONCURRENCY: Record<WorkbenchLane, number> = { interactive: 1, long: 1, inbox: 3 };
let store: Store<WorkbenchData> | null = null;
let storeReady: Promise<Store<WorkbenchData>> | null = null;
let floodWaitUntil = 0;
const MAX_RETAINED = 2000;

export function registerWorkbenchHandler(kind: string, handler: WorkbenchHandler): void {
  handlers.set(kind, handler);
  void ensureStore().then(() => {
    pump("interactive");
    pump("long");
    pump("inbox");
  }).catch((e) => console.error("[WORKBENCH] handler 注册后启动队列失败:", e));
}

async function ensureStore(): Promise<Store<WorkbenchData>> {
  if (store) return store;
  if (!storeReady) {
    storeReady = (async () => {
      const file = path.join(createDirectoryInAssets("workbench"), "queue.json");
      const s = await openStore<WorkbenchData>(file, { tasks: {}, floodWaitUntil: 0 });
      store = s;
      floodWaitUntil = Number(s.data.floodWaitUntil) || 0;
      // 进程重启恢复：running 视为中断。已用尽尝试次数的任务不再重放：
      // 交互指令 maxAttempts=1，.restart 这类退出进程的指令执行中途
      // 进程必然退出，若无条件改回排队，重启后会再次执行并再次退出，
      // 形成无限重启循环。尝试次数未用尽的才改回 queued 重新执行。
      let recovered = 0;
      for (const task of Object.values(s.data.tasks || {})) {
        if (task.status === "running") {
          task.updatedAt = new Date().toISOString();
          if ((task.attempts || 0) >= Math.max(1, task.maxAttempts || 1)) {
            task.status = "failed";
            task.completedAt = task.updatedAt;
            task.error = "进程重启时任务已中断且尝试次数用尽，不再重放";
            console.warn(`[WORKBENCH] 中断任务 ${task.id} (${task.lane}/${task.kind} ${task.label}) 已尝试 ${task.attempts}/${task.maxAttempts} 次，标记失败不再重放`);
          } else {
            task.status = "queued";
            recovered++;
            console.warn(`[WORKBENCH] 恢复中断任务 ${task.id} (${task.lane}/${task.kind} ${task.label})，改回排队`);
          }
        }
      }
      await s.write();
      prune(s);
      console.log(
        `[WORKBENCH] 队列就绪：排队 ${Object.values(s.data.tasks).filter((t) => t.status === "queued").length} 个，恢复 ${recovered} 个`
      );
      return s;
    })();
  }
  return storeReady;
}

function prune(s: Store<WorkbenchData>): void {
  const tasks = Object.values(s.data.tasks || {});
  if (tasks.length <= MAX_RETAINED) return;
  const done = tasks
    .filter((t) => ["completed", "failed", "cancelled"].includes(t.status))
    .sort((a, b) => String(a.createdAt).localeCompare(String(b.createdAt)));
  let excess = tasks.length - MAX_RETAINED;
  for (const t of done) {
    if (excess <= 0) break;
    delete s.data.tasks[t.id];
    excess--;
  }
  void s.write().catch(() => undefined);
}

async function persist(task: WorkbenchTask): Promise<void> {
  const s = await ensureStore();
  task.updatedAt = new Date().toISOString();
  s.data.tasks[task.id] = JSON.parse(JSON.stringify(task));
  await s.write();
}

export function floodWaitSecondsOf(error: unknown): number | null {
  const msg = error instanceof Error ? error.message : String(error ?? "");
  const m = msg.match(/FLOOD_WAIT_(\d+)/i) || msg.match(/FLOOD_WAIT[^\d]*(\d+)/i);
  if (m) return Math.max(1, Number(m[1]) || 1);
  const sec = Number((error as any)?.seconds);
  if (/FLOOD/i.test(msg) && Number.isFinite(sec) && sec > 0) return Math.ceil(sec);
  return null;
}

/** 全局限流闸门：任一任务触发 FLOOD_WAIT，两道一起等。 */
export async function noteFloodWait(seconds: number, source: string): Promise<void> {
  floodWaitUntil = Math.max(floodWaitUntil, Date.now() + seconds * 1000);
  const s = await ensureStore();
  s.data.floodWaitUntil = floodWaitUntil;
  await s.write().catch(() => undefined);
  console.warn(`[WORKBENCH] FLOOD_WAIT 全局闸门关闭 ${seconds} 秒（来源 ${source}），双道任务等待后自动继续`);
}

export function workbenchFloodWaitLeft(): number {
  return Math.max(0, Math.ceil((floodWaitUntil - Date.now()) / 1000));
}

async function waitGate(task: WorkbenchTask): Promise<void> {
  for (;;) {
    const left = floodWaitUntil - Date.now();
    if (left <= 0) return;
    if (task.status !== "running") return;
    await new Promise((r) => setTimeout(r, Math.min(left, 1000)));
  }
}

export async function enqueueWorkbench(opts: {
  lane: WorkbenchLane;
  kind: string;
  label: string;
  payload?: Record<string, unknown>;
  idempotencyKey?: string;
  maxAttempts?: number;
  priority?: number;
  repeat?: { successDelayMs?: number; failureDelayMs?: number };
  nextRunAt?: number | null;
}): Promise<WorkbenchTask> {
  const s = await ensureStore();
  if (opts.idempotencyKey) {
    const existing = Object.values(s.data.tasks).find(
      (t) =>
        t.idempotencyKey === opts.idempotencyKey &&
        ["queued", "running", "paused", "completed"].includes(t.status)
    );
    if (existing) {
      console.log(`[WORKBENCH] 幂等命中 ${opts.idempotencyKey} -> ${existing.id} (${existing.status})，不重复执行`);
      return existing;
    }
  }
  const now = new Date().toISOString();
  const task: WorkbenchTask = {
    id: `wb_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`,
    lane: opts.lane,
    kind: opts.kind,
    label: opts.label,
    payload: opts.payload,
    status: "queued",
    idempotencyKey: opts.idempotencyKey,
    attempts: 0,
    maxAttempts: Math.max(1, opts.maxAttempts ?? 1),
    enabled: true,
    priority: opts.priority ?? (opts.lane === "interactive" ? 100 : opts.lane === "inbox" ? 60 : 50),
    consecutiveFailures: 0,
    repeat: opts.repeat,
    nextRunAt: opts.nextRunAt,
    createdAt: now,
    updatedAt: now,
  };
  await persist(task);
  console.log(`[WORKBENCH] 入队 ${task.id} [${task.lane}] ${task.kind} ${task.label}`);
  pump(task.lane);
  return task;
}

/** 入队并等完成（交互指令道：语义与直接执行一致，只是串行排队）。 */
export async function enqueueAndWait(
  opts: Parameters<typeof enqueueWorkbench>[0]
): Promise<WorkbenchTask> {
  const task = await enqueueWorkbench(opts);
  if (["completed", "failed", "cancelled"].includes(task.status)) return task;
  return new Promise<WorkbenchTask>((resolve, reject) => {
    const list = waiters.get(task.id) || [];
    list.push({ resolve, reject });
    waiters.set(task.id, list);
  });
}

function settleWaiters(task: WorkbenchTask): void {
  const list = waiters.get(task.id);
  if (!list) return;
  waiters.delete(task.id);
  for (const w of list) w.resolve(task);
}

const laneWaiters: Record<WorkbenchLane, Array<() => void>> = {
  interactive: [],
  long: [],
  inbox: [],
};
function notifyLane(lane: WorkbenchLane): void {
  for (const wake of laneWaiters[lane].splice(0)) wake();
}
function waitLane(lane: WorkbenchLane, ms: number): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, ms);
    timer.unref?.();
    laneWaiters[lane].push(() => {
      clearTimeout(timer);
      resolve();
    });
  });
}

/**
 * 有效优先级 = 基础优先级 + aging 提升（每等 1 分钟 +2，上限 +120）。
 * 避开 ALAS issue #6310 的坑：只按固定优先级排序会饿死低优先级
 * 任务；aging 保证等得越久越靠前，低优先级任务最迟在提升封顶后
 * 按创建时间轮转，不会永久排不上。
 */
export function effectivePriority(task: WorkbenchTask, now = Date.now()): number {
  const waitedMin = Math.max(0, (now - Date.parse(task.createdAt)) / 60_000);
  return (task.priority ?? 50) + Math.min(120, Math.floor(waitedMin) * 2);
}

/** ALAS 式统一调度器：每道一个常驻循环，取任务→执行→记录→再取，永不退出。
 *  pending 按有效优先级排序，waiting 按 NextRun 升序到点才执行；
 *  队列空时空档等待，可被新任务/配置变更（enqueue/action）打断重排。 */
function pump(lane: WorkbenchLane): void {
  notifyLane(lane);
  while (laneRunning[lane] < LANE_CONCURRENCY[lane]) {
    laneRunning[lane]++;
    void laneLoop(lane);
  }
}

async function laneLoop(lane: WorkbenchLane): Promise<void> {
  {
    for (;;) {
      try {
        const s = await ensureStore();
        const now = Date.now();
        const queued = Object.values(s.data.tasks).filter(
          (t) => t.lane === lane && t.status === "queued" && t.enabled !== false && handlers.has(t.kind)
        );
        const pending = queued
          .filter((t) => !t.nextRunAt || t.nextRunAt <= now)
          .sort(
            (a, b) =>
              effectivePriority(b, now) - effectivePriority(a, now) ||
              String(a.createdAt).localeCompare(String(b.createdAt))
          );
        const next = pending[0];
        if (!next) {
          const waiting = queued
            .filter((t) => t.nextRunAt && t.nextRunAt > now)
            .sort((a, b) => (a.nextRunAt || 0) - (b.nextRunAt || 0))[0];
          const idleMs = waiting
            ? Math.min((waiting.nextRunAt || now) - now, 60_000)
            : 60_000;
          await waitLane(lane, Math.max(50, idleMs));
          continue;
        }
        await runTask(next);
      } catch (error) {
        console.error(`[WORKBENCH] ${lane} 道调度循环异常（继续运行）:`, error);
        await waitLane(lane, 1000);
      }
    }
  }
}

async function runTask(task: WorkbenchTask): Promise<void> {
  const handler = handlers.get(task.kind);
  if (!handler) return;
  task.status = "running";
  task.startedAt = new Date().toISOString();
  task.attempts++;
  await persist(task);
  const t0 = Date.now();
  console.log(`[WORKBENCH] 开始 ${task.id} [${task.lane}] ${task.label} (第 ${task.attempts} 次)`);
  try {
    await waitGate(task);
    if (task.status !== "running") {
      await persist(task);
      settleWaiters(task);
      return;
    }
    const result = await handler(task);
    // handler 内部可能已把任务暂停/取消（如 shift 备份暂停）：
    // 直接改 task.status，或经 workbenchAction 改落盘状态，都尊重。
    if (task.status !== "running") {
      await persist(task);
      console.log(`[WORKBENCH] 停在 ${task.status} ${task.id} ${task.label}`);
      settleWaiters(task);
      return;
    }
    const s = await ensureStore();
    const current = s.data.tasks[task.id];
    if (current && current.status !== "running") {
      Object.assign(task, current);
      settleWaiters(task);
      return;
    }
    task.consecutiveFailures = 0;
    task.needsHuman = false;
    task.result = typeof result === "string" ? result.slice(0, 500) : null;
    task.error = null;
    if (task.repeat?.successDelayMs) {
      // ALAS task_delay(success)：推迟 NextRun 后回到 waiting
      task.status = "queued";
      task.nextRunAt = Date.now() + task.repeat.successDelayMs;
      task.attempts = 0;
      await persist(task);
      console.log(`[WORKBENCH] 完成并推迟下次 ${task.id} ${task.label} NextRun=${new Date(task.nextRunAt).toISOString()}`);
    } else {
      task.status = "completed";
      task.completedAt = new Date().toISOString();
      await persist(task);
      console.log(`[WORKBENCH] 完成 ${task.id} [${task.lane}] ${task.label} (${Date.now() - t0}ms)`);
    }
    settleWaiters(task);
  } catch (error) {
    if (task.status !== "running") {
      // 外部已暂停/取消：不被失败路径覆盖
      await persist(task);
      settleWaiters(task);
      return;
    }
    const flood = floodWaitSecondsOf(error);
    if (flood !== null) {
      // 限流不算失败：关闸门、改回排队、到点自动重试，不丢任务
      await noteFloodWait(flood, task.id);
      task.status = "queued";
      task.attempts = Math.max(0, task.attempts - 1);
      task.nextRunAt = Date.now() + flood * 1000;
      task.error = `FLOOD_WAIT ${flood} 秒，等待后自动重试`;
      await persist(task);
      console.warn(`[WORKBENCH] 限流重排 ${task.id} ${task.label}：${flood} 秒后重试`);
      return;
    }
    task.error = error instanceof Error ? error.message : String(error);
    if (task.attempts < task.maxAttempts) {
      const backoff = Math.min(60_000, 1000 * 2 ** (task.attempts - 1));
      task.status = "queued";
      task.nextRunAt = Date.now() + backoff;
      await persist(task);
      console.warn(
        `[WORKBENCH] 失败重试 ${task.id} ${task.label} 第 ${task.attempts}/${task.maxAttempts} 次，${backoff}ms 后退避重试: ${task.error}`
      );
      return;
    }
    task.consecutiveFailures = (task.consecutiveFailures || 0) + 1;
    if (task.consecutiveFailures >= 3) {
      // ALAS 式熔断：连续失败 3 次暂停并请求人工接管，面板提示处理
      task.status = "paused";
      task.needsHuman = true;
      task.error = `连续失败 ${task.consecutiveFailures} 次已熔断暂停，请人工处理：${task.error}`;
      await persist(task);
      console.error(`[WORKBENCH] 熔断暂停 ${task.id} ${task.label}：连续失败 ${task.consecutiveFailures} 次，需人工处理`);
    } else if (task.repeat?.failureDelayMs) {
      task.status = "queued";
      task.nextRunAt = Date.now() + task.repeat.failureDelayMs;
      task.attempts = 0;
      await persist(task);
      console.warn(`[WORKBENCH] 失败并推迟下次 ${task.id} ${task.label} NextRun=${new Date(task.nextRunAt).toISOString()}: ${task.error}`);
    } else {
      task.status = "failed";
      task.completedAt = new Date().toISOString();
      await persist(task);
      console.error(`[WORKBENCH] 失败 ${task.id} [${task.lane}] ${task.label} (${Date.now() - t0}ms):`, error);
    }
    settleWaiters(task);
  }
}

export async function listWorkbenchTasks(limit = 100): Promise<WorkbenchTask[]> {
  const s = await ensureStore();
  return Object.values(s.data.tasks)
    .sort((a, b) => String(b.createdAt).localeCompare(String(a.createdAt)))
    .slice(0, limit);
}

export async function workbenchAction(
  action: string,
  taskId: string
): Promise<WorkbenchTask> {
  const s = await ensureStore();
  const task = s.data.tasks[taskId];
  if (!task) throw new Error(`未找到工作台任务: ${taskId}`);
  switch (action) {
    case "enable":
      task.enabled = true;
      if (task.status === "paused" && !task.needsHuman) task.status = "queued";
      break;
    case "disable":
      task.enabled = false;
      break;
    case "pause":
      if (task.status === "queued" || task.status === "running") task.status = "paused";
      break;
    case "resume":
    case "retry":
      if (["paused", "failed"].includes(task.status)) {
        task.status = "queued";
        task.nextRunAt = null;
        task.error = null;
        if (action === "retry") {
          task.attempts = 0;
          task.consecutiveFailures = 0;
          task.needsHuman = false;
        }
      }
      break;
    case "cancel":
      if (["queued", "running", "paused"].includes(task.status)) {
        task.status = "cancelled";
        task.completedAt = new Date().toISOString();
      }
      break;
    case "delete":
      if (task.status === "running") throw new Error("任务运行中，请先暂停或取消再删除");
      delete s.data.tasks[taskId];
      await s.write();
      console.log(`[WORKBENCH] 删除任务 ${taskId} ${task.label}`);
      return task;
    default:
      throw new Error(`未知工作台操作: ${action}`);
  }
  await persist(task);
  console.log(`[WORKBENCH] 操作 ${action} ${taskId} ${task.label} -> ${task.status}`);
  pump(task.lane); // 配置变更打断空档等待并重排
  if (["cancelled", "paused"].includes(task.status)) settleWaiters(task);
  return task;
}

/** 启动时调用：恢复队列并拉起双道（handler 注册后自动泵）。 */
export async function initWorkbench(): Promise<void> {
  await ensureStore();
  pump("interactive");
  pump("long");
  pump("inbox");
}
