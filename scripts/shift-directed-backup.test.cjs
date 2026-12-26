'use strict';
// Run: node scripts/run-tsx.cjs --test scripts/shift-directed-backup.test.cjs
// 虚拟化测试：假 Telegram 客户端，不向真实聊天发任何消息。
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test, before } = require('node:test');

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shift-backup-test-'));
process.chdir(tmp);

let shift;
let BackupManager;
const forwarded = [];
let floodOnceFor = null;
let failFor = new Set();
const messages = [];
for (let id = 1; id <= 10; id++) {
  messages.push({ id, message: `m${id}` });
}
messages[1].photo = {}; // 2
messages[3].photo = {}; // 4
messages[5].photo = {}; // 6
messages[7].video = { attributes: [{ className: 'DocumentAttributeVideo' }] }; // 8
messages[8].document = { attributes: [{ className: 'DocumentAttributeFilename', fileName: 'a.zip' }] }; // 9

const fakeClient = {
  async getEntity(id) { return { className: 'Channel', id: Math.abs(Number(id)) }; },
  async getMessages(_entity, { limit, offsetId }) {
    const sorted = [...messages].sort((a, b) => b.id - a.id)
      .filter((m) => !offsetId || m.id < offsetId);
    return sorted.slice(0, limit);
  },
  async invoke(req) {
    const id = req.id[0];
    if (floodOnceFor === id) { floodOnceFor = null; throw new Error('FLOOD_WAIT_1'); }
    if (failFor.has(id)) throw new Error('CHAT_FORWARDS_RESTRICTED');
    forwarded.push(id);
    return { updates: [] };
  },
};

async function waitStatus(taskId, statuses, timeoutMs = 15000) {
  const t0 = Date.now();
  for (;;) {
    const task = BackupManager.getBackupStatus(taskId);
    if (task && statuses.includes(task.status)) return task;
    if (Date.now() - t0 > timeoutMs) throw new Error(`timeout waiting ${statuses} got ${task?.status}`);
    await new Promise((r) => setTimeout(r, 50));
  }
}

before(async () => {
  shift = require('../plugins-available/shift.ts');
  BackupManager = shift.BackupManager;
  BackupManager.clientOverride = fakeClient;
  const rl = BackupManager.rateLimiter;
  rl.baseDelay = 0; rl.currentDelay = 0; rl.minDelay = 0;
  await new Promise((r) => setTimeout(r, 300)); // dbReady
});

test('types/limit/classify/flood parsing', () => {
  assert.deepEqual(shift.normalizeDirectedTypes(['photo', 'video', 'photo']), ['photo', 'video']);
  assert.deepEqual(shift.normalizeDirectedTypes([]), ['all']);
  assert.throws(() => shift.normalizeDirectedTypes(['nope']), /无效的消息类型/);
  assert.equal(shift.parseDirectedLimit('all'), 'all');
  assert.equal(shift.parseDirectedLimit('25'), 25);
  assert.throws(() => shift.parseDirectedLimit('0'), /正整数/);
  assert.equal(shift.classifyDirectedMessage({ photo: {} }), 'photo');
  assert.equal(shift.classifyDirectedMessage({ document: { attributes: [{ className: 'DocumentAttributeAudio', voice: true }] } }), 'voice');
  assert.equal(shift.classifyDirectedMessage({ message: 'hi' }), 'text');
  assert.equal(shift.floodWaitSecondsOf(new Error('FLOOD_WAIT_42')), 42);
});

test('source equals target rejected', async () => {
  await assert.rejects(
    BackupManager.createDirected({ sourceId: -1001, targetId: -1001 }),
    /不能是同一个对话/
  );
});

test('recent N matching types, old-to-new, persisted', async () => {
  forwarded.length = 0;
  const taskId = await BackupManager.createDirected({
    sourceId: -1001, targetId: -1002, types: ['photo'], limit: 2,
  });
  const task = await waitStatus(taskId, ['completed']);
  assert.deepEqual(forwarded, [4, 6]); // 最近 2 张图片，旧→新
  assert.equal(task.processedMessages, 2);
  assert.equal(task.lastMessageId, 6);
  const onDisk = fs.readFileSync(path.join(tmp, 'assets/shift/shift_v2.jsonl'), 'utf8');
  assert.ok(onDisk.includes(taskId), 'task persisted to lowdb');
});

test('all history + FLOOD_WAIT waits + failure recorded + retry failed', async () => {
  forwarded.length = 0;
  floodOnceFor = 3;
  failFor = new Set([5]);
  const taskId = await BackupManager.createDirected({
    sourceId: -1001, targetId: -1002, types: ['all'], limit: 'all',
  });
  const task = await waitStatus(taskId, ['completed'], 30000);
  assert.deepEqual(forwarded, [1, 2, 3, 4, 6, 7, 8, 9, 10]);
  assert.deepEqual(task.failedIds, [5]);
  assert.equal(task.failedMessages, 1);
  failFor = new Set();
  forwarded.length = 0;
  await BackupManager.retryFailed(taskId);
  const retried = await waitStatus(taskId, ['completed']);
  assert.deepEqual(forwarded, [5]);
  assert.equal(retried.failedMessages, 0);
});

test('pause during flood wait, resume from cursor without duplicates', async () => {
  forwarded.length = 0;
  floodOnceFor = 2;
  const taskId = await BackupManager.createDirected({
    sourceId: -1001, targetId: -1002, types: ['text'], limit: 'all',
  });
  // 等第一条转完、进入 FLOOD_WAIT 后暂停
  await new Promise((r) => setTimeout(r, 400));
  await BackupManager.pauseTask(taskId);
  const paused = await waitStatus(taskId, ['paused']);
  const cursorAtPause = paused.lastMessageId;
  const forwardedAtPause = [...forwarded];
  await new Promise((r) => setTimeout(r, 1500));
  assert.deepEqual(forwarded, forwardedAtPause, 'paused task must not forward');
  await BackupManager.resumeTask(taskId);
  await waitStatus(taskId, ['completed'], 30000);
  assert.equal(new Set(forwarded).size, forwarded.length, 'no duplicates after resume');
  assert.ok(cursorAtPause === 1 || cursorAtPause === undefined);
});

test('queue serial: second task waits for first', async () => {
  forwarded.length = 0;
  floodOnceFor = 1;
  const a = await BackupManager.createDirected({ sourceId: -1001, targetId: -1002, types: ['photo'], limit: 1 });
  const b = await BackupManager.createDirected({ sourceId: -1001, targetId: -1003, types: ['video'], limit: 1 });
  await waitStatus(a, ['completed'], 30000);
  await waitStatus(b, ['completed'], 30000);
  assert.deepEqual(forwarded, [6, 8]);
});

test('logFile reads rotated files and redacts secrets', () => {
  const { readMergedLog, redactSecrets } = require('../src/utils/logFile.ts');
  fs.mkdirSync(path.join(tmp, 'logs'), { recursive: true });
  fs.writeFileSync(path.join(tmp, 'logs/musegram__2026-12-26_00-00-00.log'),
    '[2026-12-26 00:00:00.000] [ERROR] rotated-error-line token=abc123secret\n');
  fs.writeFileSync(path.join(tmp, 'logs/musegram.log'),
    '[2026-12-26 01:00:00.000] [INFO ] current-line\n');
  const out = readMergedLog({ limit: 100 });
  const text = out.lines.map((l) => l.text).join('\n');
  assert.ok(text.includes('rotated-error-line'), 'rotated log visible');
  assert.ok(text.includes('current-line'));
  assert.ok(!text.includes('abc123secret'), 'secret redacted');
  assert.ok(!redactSecrets('bot123456:AAEabcdefghijklmnopqrstuvwxyz123456').includes('AAE'));
});

test('collectbot reserveDest never collides under concurrency', async () => {
  const { reserveDest } = require('../src/plugin/collectbot.ts');
  const dir = path.join(tmp, 'collect');
  fs.mkdirSync(dir, { recursive: true });
  const dests = await Promise.all(
    Array.from({ length: 20 }, (_, i) => reserveDest(dir, 'file_same.jpg', 1000 + i))
  );
  assert.equal(new Set(dests).size, 20);
});

test('workbench: aging, waiting NextRun, circuit breaker, idempotency', async () => {
  const wb = require('../src/utils/workbench.ts');
  // aging: old low-priority eventually outranks fresh high-priority
  const old = { priority: 10, createdAt: new Date(Date.now() - 60 * 60000).toISOString() };
  const fresh = { priority: 100, createdAt: new Date().toISOString() };
  assert.ok(wb.effectivePriority(old) > wb.effectivePriority(fresh));

  const order = [];
  wb.registerWorkbenchHandler('test-ok', async (t) => { order.push(t.label); return 'ok'; });
  const a = await wb.enqueueWorkbench({ lane: 'interactive', kind: 'test-ok', label: 'idem', idempotencyKey: 'test-idem-1' });
  const b = await wb.enqueueWorkbench({ lane: 'interactive', kind: 'test-ok', label: 'idem', idempotencyKey: 'test-idem-1' });
  assert.equal(a.id, b.id);
  await wb.enqueueAndWait({ lane: 'interactive', kind: 'test-ok', label: 'after', idempotencyKey: 'test-idem-2' });
  assert.deepEqual(order, ['idem', 'after']);

  // waiting: NextRun in future not executed until due
  const delayed = await wb.enqueueWorkbench({
    lane: 'interactive', kind: 'test-ok', label: 'delayed', nextRunAt: Date.now() + 800,
  });
  await new Promise((r) => setTimeout(r, 300));
  assert.ok(!order.includes('delayed'));
  const doneDelayed = await wb.enqueueAndWait({
    lane: 'interactive', kind: 'test-ok', label: 'delayed2', nextRunAt: Date.now() + 100,
  });
  assert.equal(doneDelayed.status, 'completed');

  // circuit breaker: repeat failing task pauses after 3 consecutive failures
  wb.registerWorkbenchHandler('test-fail', async () => { throw new Error('boom'); });
  const failing = await wb.enqueueWorkbench({
    lane: 'long', kind: 'test-fail', label: 'failing',
    repeat: { failureDelayMs: 50 },
  });
  const t0 = Date.now();
  for (;;) {
    const tasks = await wb.listWorkbenchTasks(50);
    const t = tasks.find((x) => x.id === failing.id);
    if (t && t.status === 'paused' && t.needsHuman) break;
    if (Date.now() - t0 > 10000) throw new Error('circuit breaker timeout: ' + JSON.stringify(t));
    await new Promise((r) => setTimeout(r, 100));
  }
  const retried = await wb.workbenchAction('retry', failing.id);
  assert.equal(retried.consecutiveFailures, 0);
  await wb.workbenchAction('cancel', failing.id);
});

test('pmcaptcha unblocked bot exemption: 24h expiry, mute/archive, human not exempt, partial failure', async () => {
  const pmc = require('../plugins-available/pmcaptcha.ts');
  const TTL = pmc.INITIATED_BOT_TTL_MS;
  assert.equal(TTL, 24 * 60 * 60 * 1000);
  const now = Date.now();
  // legacy plain-id entries migrate to now+24h; expired dropped
  const parsed = pmc.parseInitiatedBotEntries(
    [111, { id: 222, expiresAt: now + 1000 }, { id: 333, expiresAt: now - 1 }, 'x', null], now);
  assert.deepEqual(parsed.map((e) => e.id).sort(), [111, 222]);
  assert.equal(parsed.find((e) => e.id === 111).expiresAt, now + TTL);
  // upsert refreshes expiry, prunes expired
  const up = pmc.upsertInitiatedBotEntry(parsed, 222, now);
  assert.equal(up.find((e) => e.id === 222).expiresAt, now + TTL);
  // after 24h the exemption is gone
  assert.equal(pmc.parseInitiatedBotEntries(up, now + TTL + 1).length, 0);

  // batch: bot 1 ok, human 2 not exempt, bot 3 mute fails, bot 4 archive throws -> batch continues
  const calls = [];
  const r = await pmc.exemptUnblockedBots([1, 2, 3, 4, 5], {
    isBot: async (id) => id !== 2,
    mark: (id) => calls.push(`mark:${id}`),
    mute: async (id) => { calls.push(`mute:${id}`); return id !== 3; },
    archive: async (id) => { calls.push(`archive:${id}`); if (id === 4) throw new Error('archive boom'); return true; },
    log: () => {},
  });
  assert.deepEqual(r.exempted, [1, 3, 4, 5]);
  assert.deepEqual(r.humans, [2]);
  assert.deepEqual(r.failures, [{ id: 3, step: 'mute' }, { id: 4, step: 'archive' }]);
  assert.ok(calls.includes('mark:1') && calls.includes('mute:1') && calls.includes('archive:1'));
  assert.ok(!calls.some((c) => c.endsWith(':2')), 'human must not be marked/muted/archived');
  assert.ok(calls.includes('mark:5'), 'batch continues after partial failures');
});
