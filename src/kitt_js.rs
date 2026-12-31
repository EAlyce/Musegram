//! kitt 用户 JavaScript 引擎（QuickJS via rquickjs）。
//!
//! 语义对齐旧版 `src/plugin/kitt.ts` 的 `exec()`：
//! 用户代码是 async 函数体（可用 `return` / `await`），上下文变量为
//! `msg, chat, sender, trigger, reply, client, _, axios, formatEntity,
//! sleep, dayjs, run, Api, isEdited`。匹配逻辑返回真值即匹配，执行逻辑
//! 直接执行。每次匹配/执行都新建独立 Runtime+Context，任务间不共享全局。
//!
//! 沙箱：无 fs/process/require/import（不装 module loader），内存上限、
//! 栈上限、CPU 中断（interrupt handler 按 deadline）+ 整体 tokio 超时。
//! 宿主能力只经 [`KittHost::call`] 的 op 通道暴露（msg.reply 等、http、
//! run、formatEntity），参数/返回值均为 JSON。
//!
//! 需要的依赖（由整合方加进 Cargo.toml）：
//! `rquickjs = { version = "0.15", features = ["futures", "parallel"] }`
//! （parallel 使 AsyncRuntime/AsyncContext 可跨线程 Send，插件在 tokio
//! 多线程运行时里 spawn 执行必需。）其余 tokio/serde_json/async-trait
//! 均为现有依赖。

use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 宿主能力通道。`op` 见模块文档与 JS 预置层；返回 Err(String) 时
/// JS 侧抛 `Error(String)`，用户代码可 try/catch。
#[async_trait]
pub trait KittHost: Send + Sync {
    async fn call(&self, op: &str, arg: Value) -> Result<Value, String>;
}

/// 一次执行的输入。msg/chat/sender/reply/trigger 为 JSON 对象
/// （字段约定见 builtin_hard 的 kitt_env_json；reply/trigger 可为 null）。
#[derive(Clone, Debug, Default)]
pub struct KittInput {
    pub msg: Value,
    pub chat: Value,
    pub sender: Value,
    pub reply: Value,
    pub trigger: Value,
    pub is_edited: bool,
}

#[derive(Clone, Debug)]
pub struct KittLimits {
    /// 整体超时（含 await 宿主/http/sleep）。
    pub timeout: Duration,
    /// QuickJS 堆内存上限（字节）。
    pub memory_bytes: usize,
    /// QuickJS 栈上限（字节）。
    pub stack_bytes: usize,
}

impl Default for KittLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            memory_bytes: 32 << 20,
            stack_bytes: 512 << 10,
        }
    }
}

impl KittLimits {
    /// 匹配逻辑：短超时，避免一条慢规则拖住每条消息。
    pub fn match_phase() -> Self {
        Self { timeout: Duration::from_secs(10), ..Self::default() }
    }
    /// 执行逻辑：允许 sleep/http，故放宽。
    pub fn action_phase() -> Self {
        Self::default()
    }
}

#[derive(Clone, Debug)]
pub struct KittOutcome {
    /// 返回值真值（匹配阶段用）。
    pub truthy: bool,
    /// 返回值的 JSON 化结果（undefined/function 等为 null）。
    pub value: Value,
}

/// 执行一段 kitt 用户代码（async 函数体）。
pub async fn run_kitt_js(
    host: Arc<dyn KittHost>,
    input: &KittInput,
    code: &str,
    limits: &KittLimits,
) -> Result<KittOutcome, String> {
    use rquickjs::{prelude::*, AsyncContext, AsyncRuntime, Function, Promise};

    let deadline = Instant::now() + limits.timeout;
    let rt = AsyncRuntime::new().map_err(|e| format!("JS 运行时创建失败: {e}"))?;
    rt.set_memory_limit(limits.memory_bytes).await;
    rt.set_max_stack_size(limits.stack_bytes).await;
    rt.set_gc_threshold(8 << 20).await;
    // CPU 死循环中断：解释器定期回调，过期返回 true 抛不可捕获异常。
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline))).await;
    let ctx = AsyncContext::full(&rt)
        .await
        .map_err(|e| format!("JS 上下文创建失败: {e}"))?;

    let input_json = json!({
        "msg": input.msg, "chat": input.chat, "sender": input.sender,
        "reply": input.reply, "trigger": input.trigger,
        "isEdited": input.is_edited,
    })
    .to_string();
    let wrapped = format!(
        "(async () => {{ const {{msg, chat, sender, trigger, reply, client, _, axios, \
         formatEntity, sleep, dayjs, run, Api, isEdited}} = __kitt_env;\n{code}\n}})()"
    );
    // 结果统一收敛为 JSON 字符串：{ok, truthy, value} 或 {ok:false, error}。
    let script = format!(
        "Promise.resolve().then(() => {wrapped}).then(\
           (v) => JSON.stringify({{ ok: true, truthy: !!v, value: __kitt_serialize(v) }}),\
           (e) => JSON.stringify({{ ok: false, error: String((e && e.message) || e) + (e && e.stack ? \"\\n\" + e.stack : \"\") }}))"
    );

    let host_call = {
        let host = host.clone();
        move |op: String, arg_json: String| {
            let host = host.clone();
            async move {
                let arg: Value = serde_json::from_str(&arg_json).unwrap_or(Value::Null);
                // sleep 在引擎层实现（不经宿主），上限 60s 与旧子集一致。
                let result = if op == "sleep" {
                    let ms = arg.get("ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let ms = ms.clamp(0.0, 60_000.0) as u64;
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    Ok(Value::Null)
                } else {
                    host.call(&op, arg).await
                };
                let envelope = match result {
                    Ok(v) => json!({ "ok": true, "value": v }),
                    Err(e) => json!({ "ok": false, "error": e }),
                };
                Ok::<String, rquickjs::Error>(envelope.to_string())
            }
        }
    };

    let eval_fut = ctx.async_with(async move |ctx| {
        let globals = ctx.globals();
        globals
            .set("__kitt_input_json", input_json)
            .map_err(|e| format!("注入输入失败: {e}"))?;
        let host_fn = Function::new(ctx.clone(), Async(host_call))
            .map_err(|e| format!("注册宿主函数失败: {e}"))?;
        globals
            .set("__kitt_host", host_fn)
            .map_err(|e| format!("注册宿主函数失败: {e}"))?;
        let log_fn = Function::new(ctx.clone(), |s: String| {
            eprintln!("[KITT] {s}");
        })
        .map_err(|e| format!("注册 console 失败: {e}"))?;
        globals
            .set("__kitt_log", log_fn)
            .map_err(|e| format!("注册 console 失败: {e}"))?;
        ctx.eval::<(), _>(PRELUDE)
            .map_err(|e| format!("JS 预置层加载失败: {}", js_err(&ctx, &e)))?;
        let promise: Promise = ctx
            .eval(script.as_str())
            .map_err(|e| format!("JS 语法/求值错误: {}", js_err(&ctx, &e)))?;
        let text: String = promise
            .into_future::<String>()
            .await
            .map_err(|e| format!("JS 执行错误: {}", js_err(&ctx, &e)))?;
        Ok::<String, String>(text)
    });

    let text = match tokio::time::timeout(limits.timeout, eval_fut).await {
        Ok(Ok(Ok(text))) => text,
        Ok(Ok(Err(e))) => return Err(e),
        Ok(Err(job_err)) => return Err(format!("JS 任务错误: {job_err}")),
        Err(_) => {
            return Err(format!(
                "JS 执行超时（{}s 上限）",
                limits.timeout.as_secs()
            ))
        }
    };
    // 主逻辑已完成；给 setTimeout 等尾随任务一个宽限期排空，
    // 超过宽限直接丢弃（旧版 Node 进程会一直跑，沙箱按次回收）。
    let grace = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(15));
    if !grace.is_zero() {
        let _ = tokio::time::timeout(grace, rt.idle()).await;
    }

    let out: Value = serde_json::from_str(&text).map_err(|e| format!("JS 结果解析失败: {e}"))?;
    if out.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return Err(out
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("未知 JS 错误")
            .to_string());
    }
    Ok(KittOutcome {
        truthy: out.get("truthy").and_then(|v| v.as_bool()).unwrap_or(false),
        value: out.get("value").cloned().unwrap_or(Value::Null),
    })
}

/// 把 rquickjs 错误转成带 JS 异常信息的字符串（语法错误/中断等）。
fn js_err(ctx: &rquickjs::Ctx<'_>, e: &rquickjs::Error) -> String {
    {
        let exc = ctx.catch();
        if let Some(obj) = exc.as_object() {
            let msg = obj
                .get::<_, Option<String>>("message")
                .ok()
                .flatten()
                .unwrap_or_default();
            let stack = obj
                .get::<_, Option<String>>("stack")
                .ok()
                .flatten()
                .unwrap_or_default();
            if !stack.is_empty() {
                return stack;
            }
            if !msg.is_empty() {
                return msg;
            }
        }
        if let Some(s) = exc.as_string() {
            if let Ok(s) = s.to_string() {
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    e.to_string()
}

/// JS 预置层：构造旧版上下文变量。只依赖 __kitt_input_json /
/// __kitt_host(op, argJson)->Promise<envelopeJson> / __kitt_log。
const PRELUDE: &str = r##"
"use strict";
// 沙箱收口：QuickJS 本无 fs/process/require，这里再删掉可能存在的宿主面。
for (const k of ["process", "require", "module", "exports", "Buffer", "global"]) {
  try { delete globalThis[k]; } catch (e) {}
}
const __input = JSON.parse(__kitt_input_json);
async function __host(op, arg) {
  const env = JSON.parse(await __kitt_host(op, JSON.stringify(arg === undefined ? null : arg)));
  if (!env.ok) throw new Error(env.error || ("宿主调用失败: " + op));
  return env.value;
}
function __serialize(v) {
  if (v === undefined) return null;
  try {
    const s = JSON.stringify(v, (k, x) =>
      typeof x === "bigint" ? x.toString() :
      typeof x === "function" ? "[function]" : x);
    return s === undefined ? null : JSON.parse(s);
  } catch (e) { return String(v); }
}
globalThis.__kitt_serialize = __serialize;
globalThis.console = {
  log: (...a) => __kitt_log(a.map(x => typeof x === "string" ? x : JSON.stringify(__serialize(x))).join(" ")),
  info: (...a) => console.log(...a),
  warn: (...a) => console.log(...a),
  error: (...a) => console.log(...a),
  debug: (...a) => console.log(...a),
};
// 定时器：基于 sleep 宿主通道；主逻辑结束后的尾随任务由引擎宽限排空。
const __timers = new Map(); let __timerSeq = 0;
globalThis.setTimeout = (cb, ms, ...args) => {
  const id = ++__timerSeq; __timers.set(id, true);
  __host("sleep", { ms: Math.max(0, Number(ms) || 0) }).then(() => {
    if (__timers.delete(id) && typeof cb === "function") return cb(...args);
  }).catch(e => console.error(e));
  return id;
};
globalThis.setInterval = (cb, ms, ...args) => {
  const id = ++__timerSeq; __timers.set(id, true);
  (async () => {
    while (__timers.has(id)) {
      await __host("sleep", { ms: Math.max(1, Number(ms) || 0) });
      if (!__timers.has(id)) break;
      if (typeof cb === "function") await cb(...args);
    }
  })().catch(e => console.error(e));
  return id;
};
globalThis.clearTimeout = (id) => { __timers.delete(id); };
globalThis.clearInterval = globalThis.clearTimeout;
globalThis.queueMicrotask = globalThis.queueMicrotask || ((cb) => { Promise.resolve().then(cb); });
// btoa/atob（axios auth、arraybuffer 解码用）
const __b64chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
globalThis.btoa = (s) => {
  let out = ""; const str = String(s);
  for (let i = 0; i < str.length; i += 3) {
    const a = str.charCodeAt(i) & 255, b = i + 1 < str.length ? str.charCodeAt(i + 1) & 255 : 0,
          c = i + 2 < str.length ? str.charCodeAt(i + 2) & 255 : 0;
    out += __b64chars[a >> 2] + __b64chars[((a & 3) << 4) | (b >> 4)] +
      (i + 1 < str.length ? __b64chars[((b & 15) << 2) | (c >> 6)] : "=") +
      (i + 2 < str.length ? __b64chars[c & 63] : "=");
  }
  return out;
};
globalThis.atob = (s) => {
  const str = String(s).replace(/=+$/, ""); let out = "", buf = 0, bits = 0;
  for (const ch of str) {
    const v = __b64chars.indexOf(ch); if (v < 0) continue;
    buf = (buf << 6) | v; bits += 6;
    if (bits >= 8) { bits -= 8; out += String.fromCharCode((buf >> bits) & 255); }
  }
  return out;
};

// ── Api 桩：类可 instanceof，任意 TL 构造器访问时明确报错 ──
class __ApiMessage {}
class __ApiUser {}
class __ApiChat {}
class __ApiChannel {}
const __apiBase = { Message: __ApiMessage, User: __ApiUser, Chat: __ApiChat, Channel: __ApiChannel };
const Api = new Proxy(__apiBase, {
  get(t, k) {
    if (k in t) return t[k];
    if (typeof k === "symbol") return undefined;
    return new Proxy(function () {}, {
      get: (tt, kk) => {
        if (typeof kk === "symbol") return undefined;
        return () => { throw new Error("Api." + String(k) + "." + String(kk) + " 在 Rust 版 kitt 不支持（无 teleproto TL 构造器/client.invoke）"); };
      },
      construct: () => { throw new Error("Api." + String(k) + " 在 Rust 版 kitt 不支持（无 teleproto TL 构造器）"); },
      apply: () => { throw new Error("Api." + String(k) + " 在 Rust 版 kitt 不支持"); },
    });
  },
});

// ── entity / msg 对象构造 ──
function __entity(raw) {
  if (!raw || typeof raw !== "object") return raw === undefined ? undefined : raw;
  const e = Object.assign({}, raw);
  if (e.id !== undefined && e.id !== null) { try { e.id = BigInt(e.id); } catch (_) {} }
  const cls = e.className === "User" ? __ApiUser
    : e.className === "Channel" ? __ApiChannel : __ApiChat;
  Object.setPrototypeOf(e, cls.prototype);
  return e;
}
function __sendOpts(opts) {
  if (typeof opts === "string") return { text: opts };
  const o = opts || {};
  return {
    text: o.message !== undefined ? o.message : (o.text !== undefined ? o.text : ""),
    parseMode: o.parseMode || o.parse_mode || undefined,
    silent: !!o.silent,
    linkPreview: o.linkPreview !== false && o.link_preview !== false,
    replyTo: o.replyTo !== undefined ? o.replyTo : o.reply_to,
  };
}
function __message(raw, isMain) {
  if (!raw || typeof raw !== "object") return raw === undefined ? undefined : raw;
  const m = Object.assign({}, raw);
  Object.setPrototypeOf(m, __ApiMessage.prototype);
  m.className = "Message";
  if (m.message === undefined) m.message = m.text || "";
  Object.defineProperty(m, "text", { get() { return this.message; }, set(v) { this.message = v; }, enumerable: true });
  Object.defineProperty(m, "outgoing", { get() { return !!this.out; }, enumerable: true });
  if (m.chatId !== undefined && m.chatId !== null) { try { m.chatId = BigInt(m.chatId); } catch (_) {} }
  if (m.senderId !== undefined && m.senderId !== null) { try { m.senderId = BigInt(m.senderId); } catch (_) {} }
  if (m.replyToMsgId === undefined) m.replyToMsgId = m.replyToMessageId;
  // 只有主消息绑定动作（reply/edit/delete 作用于触发消息）；
  // reply/trigger 消息的同名方法明确报错，避免误操作主消息。
  const guard = (op) => async (opts) => {
    if (!isMain) throw new Error(op + " 仅支持主消息 msg（reply/trigger 为只读快照）");
    const sent = await __host(op, __sendOpts(opts));
    return __message(sent, false);
  };
  m.reply = guard("msg.reply");
  m.respond = guard("msg.respond");
  m.edit = async (opts) => {
    if (!isMain) throw new Error("msg.edit 仅支持主消息 msg");
    await __host("msg.edit", __sendOpts(opts));
    return m;
  };
  m.delete = async () => {
    if (!isMain) throw new Error("msg.delete 仅支持主消息 msg");
    return __host("msg.delete", {});
  };
  m.pin = async () => { if (!isMain) throw new Error("msg.pin 仅支持主消息 msg"); return __host("msg.pin", {}); };
  m.unpin = async () => { if (!isMain) throw new Error("msg.unpin 仅支持主消息 msg"); return __host("msg.unpin", {}); };
  m.markAsRead = async () => { if (!isMain) throw new Error("msg.markAsRead 仅支持主消息 msg"); return __host("msg.markAsRead", {}); };
  m.getReplyMessage = async () => __env.reply;
  m.getSender = async () => __env.sender;
  m.getChat = async () => __env.chat;
  return m;
}
const __client = {
  sendMessage: async (peer, opts) => {
    const sent = await __host("client.sendMessage", Object.assign({ peer: __target(peer) }, __sendOpts(opts)));
    return __message(sent, false);
  },
  getEntity: async (target) => __entity(await __host("client.getEntity", { target: __target(target) })),
  getMe: async () => __entity(await __host("client.getMe", {})),
  invoke: async () => { throw new Error("client.invoke 在 Rust 版 kitt 不支持（无 teleproto TL 请求）"); },
};
function __target(t) {
  if (t === undefined || t === null) return null;
  if (typeof t === "bigint") return t.toString();
  if (typeof t === "object") {
    // entity/msg.peerId 等对象：取 id/username 透传宿主解析
    const o = {};
    if (t.id !== undefined) o.id = String(t.id);
    if (t.username) o.username = t.username;
    if (t.className) o.className = t.className;
    if (t.userId !== undefined) { o.id = String(t.userId); o.className = "User"; }
    if (t.chatId !== undefined) { o.id = String(t.chatId); o.className = "Chat"; }
    if (t.channelId !== undefined) { o.id = String(t.channelId); o.className = "Channel"; }
    return o;
  }
  return t;
}
const __env = {
  msg: __message(__input.msg, true),
  chat: __entity(__input.chat),
  sender: __entity(__input.sender),
  reply: __input.reply ? __message(__input.reply, false) : undefined,
  trigger: __input.trigger ? __message(__input.trigger, false) : undefined,
  client: __client,
  isEdited: !!__input.isEdited,
  Api,
};
__env.msg.sender = __env.sender;
__env.msg.chat = __env.chat;
__env.msg.client = __client;
if (__env.reply) __env.msg.replyTo = __env.reply;

// ── formatEntity / sleep / run ──
async function formatEntity(target, mention, throwErrorIfFailed) {
  const r = await __host("formatEntity", {
    target: __target(target), mention: !!mention, throwErrorIfFailed: !!throwErrorIfFailed,
  });
  return {
    id: r && r.id !== undefined && r.id !== null ? BigInt(r.id) : undefined,
    entity: r && r.entity ? __entity(r.entity) : undefined,
    display: (r && r.display) || "",
  };
}
const sleep = (ms) => __host("sleep", { ms: Number(ms) || 0 });
const run = async (text, msg, trigger) => { await __host("run", { text: String(text) }); };

// ── dayjs 子集（固定 Asia/Shanghai，与旧 Rust 子集一致）──
const __TZ = 8 * 3600 * 1000;
class __Dayjs {
  constructor(ts) { this.$ts = ts === undefined ? Date.now() : ts; }
  _d() { return new Date(this.$ts + __TZ); }
  day() { return this._d().getUTCDay(); }
  date() { return this._d().getUTCDate(); }
  month() { return this._d().getUTCMonth(); }
  year() { return this._d().getUTCFullYear(); }
  hour() { return this._d().getUTCHours(); }
  minute() { return this._d().getUTCMinutes(); }
  second() { return this._d().getUTCSeconds(); }
  millisecond() { return this._d().getUTCMilliseconds(); }
  unix() { return Math.floor(this.$ts / 1000); }
  valueOf() { return this.$ts; }
  toDate() { return new Date(this.$ts); }
  toISOString() { return new Date(this.$ts).toISOString(); }
  clone() { return new __Dayjs(this.$ts); }
  isValid() { return Number.isFinite(this.$ts); }
  _unitMs(u) {
    return { millisecond: 1, second: 1000, minute: 60000, hour: 3600000, day: 86400000, week: 604800000 }[u];
  }
  add(n, unit) {
    const u = String(unit || "millisecond").replace(/s$/, "");
    if (u === "month" || u === "year") {
      const d = this._d();
      if (u === "month") d.setUTCMonth(d.getUTCMonth() + n); else d.setUTCFullYear(d.getUTCFullYear() + n);
      return new __Dayjs(d.getTime() - __TZ);
    }
    return new __Dayjs(this.$ts + n * (this._unitMs(u) || 1));
  }
  subtract(n, unit) { return this.add(-n, unit); }
  startOf(unit) {
    const u = String(unit || "day").replace(/s$/, ""); const d = this._d();
    if (u === "year") { d.setUTCMonth(0, 1); d.setUTCHours(0, 0, 0, 0); }
    else if (u === "month") { d.setUTCDate(1); d.setUTCHours(0, 0, 0, 0); }
    else if (u === "day" || u === "date") d.setUTCHours(0, 0, 0, 0);
    else if (u === "hour") d.setUTCMinutes(0, 0, 0);
    else if (u === "minute") d.setUTCSeconds(0, 0);
    else if (u === "second") d.setUTCMilliseconds(0);
    return new __Dayjs(d.getTime() - __TZ);
  }
  endOf(unit) {
    const u = String(unit || "day").replace(/s$/, "");
    const next = u === "year" || u === "month" ? this.startOf(u).add(1, u) : this.startOf(u).add(1, u);
    return new __Dayjs(next.$ts - 1);
  }
  isBefore(o) { return this.$ts < dayjs(o).$ts; }
  isAfter(o) { return this.$ts > dayjs(o).$ts; }
  isSame(o, unit) {
    if (!unit) return this.$ts === dayjs(o).$ts;
    return this.startOf(unit).$ts === dayjs(o).startOf(unit).$ts;
  }
  diff(o, unit) {
    const ms = this.$ts - dayjs(o).$ts;
    const u = String(unit || "millisecond").replace(/s$/, "");
    return Math.trunc(ms / (this._unitMs(u) || 1));
  }
  format(fmt) {
    const d = this._d(); const p = (n, l) => String(n).padStart(l || 2, "0");
    const map = {
      YYYY: String(d.getUTCFullYear()), YY: p(d.getUTCFullYear() % 100),
      MM: p(d.getUTCMonth() + 1), M: String(d.getUTCMonth() + 1),
      DD: p(d.getUTCDate()), D: String(d.getUTCDate()),
      HH: p(d.getUTCHours()), H: String(d.getUTCHours()),
      hh: p(d.getUTCHours() % 12 || 12), h: String(d.getUTCHours() % 12 || 12),
      mm: p(d.getUTCMinutes()), m: String(d.getUTCMinutes()),
      ss: p(d.getUTCSeconds()), s: String(d.getUTCSeconds()),
      SSS: p(d.getUTCMilliseconds(), 3), A: d.getUTCHours() < 12 ? "AM" : "PM",
      a: d.getUTCHours() < 12 ? "am" : "pm", d: String(d.getUTCDay()),
      X: String(this.unix()), x: String(this.$ts),
    };
    return String(fmt || "YYYY-MM-DDTHH:mm:ss").replace(/\[([^\]]*)\]|YYYY|YY|MM|M|DD|D|HH|H|hh|h|mm|m|ss|s|SSS|A|a|d|X|x/g,
      (m, lit) => lit !== undefined ? lit : map[m]);
  }
}
function dayjs(input) {
  if (input === undefined || input === null) return new __Dayjs();
  if (input instanceof __Dayjs) return input.clone();
  if (input instanceof Date) return new __Dayjs(input.getTime());
  if (typeof input === "number") return new __Dayjs(input);
  const t = Date.parse(String(input).replace(" ", "T"));
  return new __Dayjs(Number.isNaN(t) ? NaN : t);
}
dayjs.unix = (s) => new __Dayjs(s * 1000);
dayjs.utc = dayjs;

// ── lodash 常用子集 ──
const _ = (() => {
  const isObj = (v) => v !== null && typeof v === "object";
  const toPath = (p) => Array.isArray(p) ? p : String(p).replace(/\[(\d+)\]/g, ".$1").split(".").filter(s => s !== "");
  const get = (o, p, dflt) => {
    let cur = o;
    for (const k of toPath(p)) { if (cur === null || cur === undefined) return dflt; cur = cur[k]; }
    return cur === undefined ? dflt : cur;
  };
  const iteratee = (fn) => {
    if (typeof fn === "function") return fn;
    if (typeof fn === "string") return (o) => get(o, fn);
    if (Array.isArray(fn)) return (o) => get(o, fn[0]) === fn[1];
    if (isObj(fn)) return (o) => Object.keys(fn).every(k => get(o, k) === fn[k]);
    return (x) => x;
  };
  const eq = (a, b) => {
    if (a === b) return true;
    if (typeof a === "number" && typeof b === "number" && Number.isNaN(a) && Number.isNaN(b)) return true;
    if (!isObj(a) || !isObj(b)) return false;
    if (Array.isArray(a) !== Array.isArray(b)) return false;
    const ka = Object.keys(a), kb = Object.keys(b);
    return ka.length === kb.length && ka.every(k => eq(a[k], b[k]));
  };
  const cloneDeep = (v) => {
    if (!isObj(v)) return v;
    if (v instanceof Date) return new Date(v.getTime());
    if (Array.isArray(v)) return v.map(cloneDeep);
    const o = {}; for (const k of Object.keys(v)) o[k] = cloneDeep(v[k]); return o;
  };
  const L = {
    get, has: (o, p) => get(o, p, undefined) !== undefined,
    set: (o, p, v) => { const ks = toPath(p); let c = o;
      ks.forEach((k, i) => { if (i === ks.length - 1) c[k] = v; else { if (!isObj(c[k])) c[k] = /^\d+$/.test(ks[i + 1]) ? [] : {}; c = c[k]; } }); return o; },
    unset: (o, p) => { const ks = toPath(p); let c = o;
      for (let i = 0; i < ks.length - 1; i++) { if (!isObj(c)) return false; c = c[ks[i]]; }
      return isObj(c) ? delete c[ks[ks.length - 1]] : false; },
    pick: (o, ks) => { const r = {}; (Array.isArray(ks) ? ks : [ks]).forEach(k => { const v = get(o, k); if (v !== undefined) L.set(r, k, v); }); return r; },
    omit: (o, ks) => { const r = cloneDeep(o); (Array.isArray(ks) ? ks : [ks]).forEach(k => L.unset(r, k)); return r; },
    keys: (o) => Object.keys(o || {}), values: (o) => Object.values(o || {}),
    entries: (o) => Object.entries(o || {}), toPairs: (o) => Object.entries(o || {}),
    fromPairs: (ps) => { const o = {}; (ps || []).forEach(p => { o[p[0]] = p[1]; }); return o; },
    mapValues: (o, fn) => { const f = iteratee(fn); const r = {};
      Object.keys(o || {}).forEach(k => { r[k] = f(o[k], k, o); }); return r; },
    mapKeys: (o, fn) => { const f = iteratee(fn); const r = {};
      Object.keys(o || {}).forEach(k => { r[f(o[k], k, o)] = o[k]; }); return r; },
    invert: (o) => { const r = {}; Object.keys(o || {}).forEach(k => { r[o[k]] = k; }); return r; },
    assign: Object.assign, defaults: (o, ...srcs) => { srcs.forEach(s => {
      Object.keys(s || {}).forEach(k => { if (o[k] === undefined) o[k] = s[k]; }); }); return o; },
    merge: (o, ...srcs) => { const deep = (t, s) => { Object.keys(s || {}).forEach(k => {
      if (isObj(s[k]) && isObj(t[k]) && !Array.isArray(s[k])) deep(t[k], s[k]); else t[k] = cloneDeep(s[k]); }); };
      srcs.forEach(s => deep(o, s)); return o; },
    clone: (v) => Array.isArray(v) ? v.slice() : isObj(v) ? Object.assign({}, v) : v,
    cloneDeep, isEqual: eq,
    isEmpty: (v) => v === null || v === undefined || v === "" ||
      (Array.isArray(v) && v.length === 0) || (isObj(v) && Object.keys(v).length === 0),
    isNil: (v) => v === null || v === undefined,
    isString: (v) => typeof v === "string", isNumber: (v) => typeof v === "number",
    isArray: Array.isArray, isObject: isObj, isFunction: (v) => typeof v === "function",
    isBoolean: (v) => typeof v === "boolean", isDate: (v) => v instanceof Date,
    map: (c, fn) => { const f = iteratee(fn);
      return Array.isArray(c) ? c.map((v, i) => f(v, i, c)) : Object.keys(c || {}).map(k => f(c[k], k, c)); },
    filter: (c, fn) => { const f = iteratee(fn); return (c || []).filter((v, i) => f(v, i, c)); },
    reject: (c, fn) => { const f = iteratee(fn); return (c || []).filter((v, i) => !f(v, i, c)); },
    find: (c, fn) => { const f = iteratee(fn); return (c || []).find((v, i) => f(v, i, c)); },
    findIndex: (c, fn) => { const f = iteratee(fn); return (c || []).findIndex((v, i) => f(v, i, c)); },
    findLast: (c, fn) => { const f = iteratee(fn); const a = c || [];
      for (let i = a.length - 1; i >= 0; i--) if (f(a[i], i, a)) return a[i]; return undefined; },
    forEach: (c, fn) => { if (Array.isArray(c)) c.forEach((v, i) => fn(v, i, c));
      else Object.keys(c || {}).forEach(k => fn(c[k], k, c)); return c; },
    each: null, // 下方别名
    reduce: (c, fn, init) => (c || []).reduce(fn, init),
    groupBy: (c, fn) => { const f = iteratee(fn); const r = {};
      (c || []).forEach(v => { const k = f(v); (r[k] = r[k] || []).push(v); }); return r; },
    keyBy: (c, fn) => { const f = iteratee(fn); const r = {};
      (c || []).forEach(v => { r[f(v)] = v; }); return r; },
    countBy: (c, fn) => { const f = iteratee(fn); const r = {};
      (c || []).forEach(v => { const k = f(v); r[k] = (r[k] || 0) + 1; }); return r; },
    sortBy: (c, fns) => { const fs = (Array.isArray(fns) ? fns : [fns]).map(iteratee);
      return (c || []).slice().sort((a, b) => { for (const f of fs) {
        const x = f(a), y = f(b); if (x < y) return -1; if (x > y) return 1; } return 0; }); },
    orderBy: (c, fns, orders) => { const fs = (Array.isArray(fns) ? fns : [fns]).map(iteratee);
      const os = Array.isArray(orders) ? orders : [orders];
      return (c || []).slice().sort((a, b) => { for (let i = 0; i < fs.length; i++) {
        const x = fs[i](a), y = fs[i](b); const dir = os[i] === "desc" ? -1 : 1;
        if (x < y) return -dir; if (x > y) return dir; } return 0; }); },
    uniq: (a) => [...new Set(a || [])],
    uniqBy: (a, fn) => { const f = iteratee(fn); const seen = new Set(); const r = [];
      (a || []).forEach(v => { const k = f(v); if (!seen.has(k)) { seen.add(k); r.push(v); } }); return r; },
    flatten: (a) => (a || []).flat(1), flattenDeep: (a) => (a || []).flat(Infinity),
    compact: (a) => (a || []).filter(Boolean),
    chunk: (a, n) => { const r = []; const size = Math.max(1, n || 1);
      for (let i = 0; i < (a || []).length; i += size) r.push(a.slice(i, i + size)); return r; },
    zip: (...as) => { const len = Math.max(0, ...as.map(a => (a || []).length));
      return Array.from({ length: len }, (_, i) => as.map(a => (a || [])[i])); },
    range: (start, end, step) => { if (end === undefined) { end = start; start = 0; }
      step = step === undefined ? (end < start ? -1 : 1) : step; const r = [];
      if (step > 0) for (let i = start; i < end; i += step) r.push(i);
      else if (step < 0) for (let i = start; i > end; i += step) r.push(i); return r; },
    first: (a) => (a || [])[0], head: (a) => (a || [])[0],
    last: (a) => (a || [])[(a || []).length - 1],
    nth: (a, n) => (a || [])[n < 0 ? (a || []).length + n : n],
    take: (a, n) => (a || []).slice(0, n === undefined ? 1 : n),
    drop: (a, n) => (a || []).slice(n === undefined ? 1 : n),
    slice: (a, s, e) => (a || []).slice(s, e),
    concat: (a, ...rest) => (a || []).concat(...rest),
    join: (a, sep) => (a || []).join(sep === undefined ? "," : sep),
    includes: (c, v) => typeof c === "string" ? c.includes(v) : (c || []).includes(v),
    intersection: (a, ...rest) => L.uniq((a || []).filter(v => rest.every(r => (r || []).includes(v)))),
    difference: (a, ...rest) => (a || []).filter(v => !rest.some(r => (r || []).includes(v))),
    union: (...as) => L.uniq([].concat(...as.map(a => a || []))),
    without: (a, ...vs) => (a || []).filter(v => !vs.includes(v)),
    remove: (a, fn) => { const f = iteratee(fn); const removed = [];
      for (let i = (a || []).length - 1; i >= 0; i--) if (f(a[i], i, a)) removed.unshift(a.splice(i, 1)[0]);
      return removed; },
    sample: (a) => (a || [])[Math.floor(Math.random() * (a || []).length)],
    shuffle: (a) => { const r = (a || []).slice();
      for (let i = r.length - 1; i > 0; i--) { const j = Math.floor(Math.random() * (i + 1)); [r[i], r[j]] = [r[j], r[i]]; }
      return r; },
    sum: (a) => (a || []).reduce((s, v) => s + (Number(v) || 0), 0),
    sumBy: (a, fn) => { const f = iteratee(fn); return (a || []).reduce((s, v) => s + (Number(f(v)) || 0), 0); },
    mean: (a) => (a || []).length ? L.sum(a) / a.length : NaN,
    max: (a) => (a || []).length ? Math.max(...a) : undefined,
    min: (a) => (a || []).length ? Math.min(...a) : undefined,
    maxBy: (a, fn) => { const f = iteratee(fn); return (a || []).reduce((m, v) => m === undefined || f(v) > f(m) ? v : m, undefined); },
    minBy: (a, fn) => { const f = iteratee(fn); return (a || []).reduce((m, v) => m === undefined || f(v) < f(m) ? v : m, undefined); },
    clamp: (n, lo, hi) => Math.min(hi, Math.max(lo, n)),
    random: (lo, hi, floating) => { if (hi === undefined) { hi = lo; lo = 0; }
      const v = lo + Math.random() * (hi - lo); return floating ? v : Math.floor(v); },
    round: (n, p) => { const f = Math.pow(10, p || 0); return Math.round(n * f) / f; },
    floor: (n, p) => { const f = Math.pow(10, p || 0); return Math.floor(n * f) / f; },
    ceil: (n, p) => { const f = Math.pow(10, p || 0); return Math.ceil(n * f) / f; },
    trim: (s) => String(s).trim(), toLower: (s) => String(s).toLowerCase(),
    toUpper: (s) => String(s).toUpperCase(),
    capitalize: (s) => { s = String(s).toLowerCase(); return s.charAt(0).toUpperCase() + s.slice(1); },
    startsWith: (s, t) => String(s).startsWith(t), endsWith: (s, t) => String(s).endsWith(t),
    repeat: (s, n) => String(s).repeat(n || 0),
    padStart: (s, len, ch) => String(s).padStart(len, ch),
    padEnd: (s, len, ch) => String(s).padEnd(len, ch),
    truncate: (s, o) => { s = String(s); const len = (o && o.length) || 30;
      return s.length <= len ? s : s.slice(0, Math.max(0, len - 3)) + ((o && o.omission) || "..."); },
    split: (s, sep, limit) => String(s).split(sep, limit),
    replace: (s, pat, rep) => String(s).replace(pat, rep),
    escape: (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;"),
    unescape: (s) => String(s).replace(/&lt;/g, "<").replace(/&gt;/g, ">")
      .replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, "&"),
    camelCase: (s) => String(s).toLowerCase().replace(/[^a-zA-Z0-9]+(.)/g, (_, c) => c.toUpperCase())
      .replace(/^./, c => c.toLowerCase()),
    snakeCase: (s) => String(s).replace(/([a-z0-9])([A-Z])/g, "$1_$2").replace(/[^a-zA-Z0-9]+/g, "_").toLowerCase(),
    kebabCase: (s) => L.snakeCase(s).replace(/_/g, "-"),
    toString: (v) => v === null || v === undefined ? "" : String(v),
    toNumber: (v) => Number(v), parseInt: (s, r) => parseInt(s, r || 10),
    now: () => Date.now(),
    uniqueId: (() => { let n = 0; return (prefix) => String(prefix || "") + (++n); })(),
    debounce: (fn, wait) => { let t; return (...args) => { clearTimeout(t);
      t = setTimeout(() => fn(...args), wait || 0); }; },
    throttle: (fn, wait) => { let last = 0; return (...args) => { const now = Date.now();
      if (now - last >= (wait || 0)) { last = now; return fn(...args); } }; },
    identity: (v) => v, noop: () => undefined, constant: (v) => () => v,
    times: (n, fn) => Array.from({ length: n }, (_, i) => fn(i)),
    size: (c) => Array.isArray(c) || typeof c === "string" ? c.length : Object.keys(c || {}).length,
    every: (c, fn) => { const f = iteratee(fn); return (c || []).every((v, i) => f(v, i, c)); },
    some: (c, fn) => { const f = iteratee(fn); return (c || []).some((v, i) => f(v, i, c)); },
    partition: (c, fn) => { const f = iteratee(fn); const a = [], b = [];
      (c || []).forEach(v => (f(v) ? a : b).push(v)); return [a, b]; },
  };
  L.each = L.forEach;
  const wrap = (v) => new Proxy({ __wrapped: v }, {
    get(t, k) {
      if (k === "value") return () => t.__wrapped;
      if (k === "valueOf") return () => t.__wrapped;
      if (k === "toString") return () => String(t.__wrapped);
      if (typeof k === "string" && typeof L[k] === "function")
        return (...args) => wrap(L[k](t.__wrapped, ...args));
      return undefined;
    },
  });
  const fn = (v) => wrap(v);
  Object.assign(fn, L);
  fn.chain = (v) => wrap(v);
  fn._ = fn;
  return fn;
})();

// ── axios 子集（经宿主 http 通道）──
const axios = (() => {
  const build = (defaults) => {
    const instance = async (configOrUrl, maybeConfig) => {
      const cfg = Object.assign({}, defaults,
        typeof configOrUrl === "string" ? Object.assign({}, maybeConfig, { url: configOrUrl }) : configOrUrl);
      cfg.method = String(cfg.method || "get").toLowerCase();
      cfg.headers = Object.assign({}, defaults && defaults.headers, cfg.headers);
      let url = String(cfg.url || "");
      if (cfg.baseURL && !/^https?:\/\//i.test(url))
        url = String(cfg.baseURL).replace(/\/$/, "") + "/" + url.replace(/^\//, "");
      if (cfg.params && typeof cfg.params === "object") {
        const qs = Object.keys(cfg.params)
          .filter(k => cfg.params[k] !== undefined && cfg.params[k] !== null)
          .map(k => encodeURIComponent(k) + "=" + encodeURIComponent(
            typeof cfg.params[k] === "object" ? JSON.stringify(cfg.params[k]) : cfg.params[k]))
          .join("&");
        if (qs) url += (url.includes("?") ? "&" : "?") + qs;
      }
      let data = cfg.data;
      const headers = Object.assign({}, cfg.headers);
      if (data !== undefined && data !== null && typeof data === "object") {
        data = JSON.stringify(data);
        if (!Object.keys(headers).some(k => k.toLowerCase() === "content-type"))
          headers["Content-Type"] = "application/json";
      }
      if (cfg.auth) headers["Authorization"] = "Basic " + btoa(cfg.auth.username + ":" + cfg.auth.password);
      const resp = await __host("http", {
        method: cfg.method.toUpperCase(), url, headers,
        data: data === undefined || data === null ? null : String(data),
        timeoutMs: cfg.timeout || 0,
      });
      let respData = resp.data;
      if (cfg.responseType === "arraybuffer" && resp.dataBase64 !== undefined) {
        const bin = atob(resp.dataBase64); const buf = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) buf[i] = bin.charCodeAt(i);
        respData = buf.buffer;
      } else if (cfg.responseType !== "text" && typeof respData === "string") {
        try { respData = JSON.parse(respData); } catch (e) { /* 保持文本 */ }
      }
      const response = {
        data: respData, status: resp.status, statusText: resp.statusText || "",
        headers: resp.headers || {}, config: cfg,
      };
      const validate = cfg.validateStatus || ((s) => s >= 200 && s < 300);
      if (!validate(resp.status)) {
        const err = new Error("Request failed with status code " + resp.status);
        err.response = response; err.config = cfg; err.code = "ERR_BAD_RESPONSE";
        err.isAxiosError = true;
        throw err;
      }
      return response;
    };
    for (const m of ["get", "delete", "head", "options"])
      instance[m] = (url, config) => instance(Object.assign({}, config, { method: m, url }));
    for (const m of ["post", "put", "patch"])
      instance[m] = (url, data, config) => instance(Object.assign({}, config, { method: m, url, data }));
    instance.create = (d) => build(Object.assign({}, defaults, d));
    instance.defaults = defaults || {};
    instance.isAxiosError = (e) => !!(e && e.isAxiosError);
    instance.all = (ps) => Promise.all(ps);
    instance.spread = (fn) => (arr) => fn(...arr);
    return instance;
  };
  return build({});
})();
// fetch 兼容（常用子集，基于同一 http 通道）
globalThis.fetch = async (url, opts) => {
  opts = opts || {};
  const resp = await __host("http", {
    method: String(opts.method || "GET").toUpperCase(), url: String(url),
    headers: opts.headers || {}, data: opts.body === undefined ? null : String(opts.body),
    timeoutMs: 0,
  });
  return {
    ok: resp.status >= 200 && resp.status < 300,
    status: resp.status, statusText: resp.statusText || "",
    headers: { get: (k) => (resp.headers || {})[String(k).toLowerCase()] || null },
    text: async () => resp.data,
    json: async () => JSON.parse(resp.data),
  };
};

globalThis.__kitt_env = Object.assign(__env, {
  _, axios, formatEntity, sleep, dayjs, run,
});
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockHost {
        calls: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl KittHost for MockHost {
        async fn call(&self, op: &str, arg: Value) -> Result<Value, String> {
            self.calls.lock().unwrap().push((op.to_string(), arg.clone()));
            Ok(match op {
                "msg.reply" | "msg.respond" | "client.sendMessage" => json!({
                    "id": 99, "message": arg.get("text").cloned().unwrap_or_default(),
                    "out": true, "chatId": "-100123", "senderId": "42",
                }),
                "msg.edit" | "msg.delete" | "run" => json!(true),
                "formatEntity" => json!({
                    "id": "42",
                    "entity": {"id": "42", "className": "User", "firstName": "Alice", "username": "alice"},
                    "display": "Alice <code>@alice</code> <a href=\"tg://user?id=42\">42</a>",
                }),
                "http" => {
                    // mock：回显请求，不走网络
                    let url = arg.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    if url.contains("fail") {
                        json!({"status": 500, "statusText": "ISE", "headers": {}, "data": "{\"err\":1}"})
                    } else {
                        json!({"status": 200, "statusText": "OK",
                               "headers": {"content-type": "application/json"},
                               "data": "{\"hello\":\"world\",\"method\":\"POST\"}"})
                    }
                }
                _ => return Err(format!("未知 op: {op}")),
            })
        }
    }

    fn input() -> KittInput {
        KittInput {
            msg: json!({
                "id": 7, "message": "疯狂星期四 V我50", "out": false, "date": 1700000000,
                "chatId": "-100123", "senderId": "42", "peerId": {"className": "PeerChannel", "channelId": "123"},
                "fwdFrom": null, "replyToMsgId": null,
            }),
            chat: json!({"id": "123", "className": "Channel", "title": "测试群", "username": "testgroup"}),
            sender: json!({"id": "42", "className": "User", "firstName": "Alice", "username": "alice", "bot": false}),
            reply: Value::Null,
            trigger: Value::Null,
            is_edited: false,
        }
    }

    async fn run(code: &str) -> Result<KittOutcome, String> {
        run_with(Arc::new(MockHost::default()), code).await
    }
    async fn run_with(host: Arc<MockHost>, code: &str) -> Result<KittOutcome, String> {
        run_kitt_js(host, &input(), code, &KittLimits::match_phase()).await
    }

    #[tokio::test]
    async fn keyword_and_username_match() {
        // 旧版示范：username 白名单 + 关键词
        let out = run("return !msg.fwdFrom && ['alice', 'b'].includes(msg.sender?.username) && msg.text.includes('星期四')")
            .await.unwrap();
        assert!(out.truthy);
        let out = run("return msg.text === '不存在'").await.unwrap();
        assert!(!out.truthy);
    }

    #[tokio::test]
    async fn regex_match() {
        let out = run(r"return /V我\s*\d+/.test(msg.text) && msg.chatId.toString() === '-100123'")
            .await.unwrap();
        assert!(out.truthy);
        let out = run("const m = msg.text.match(/(\\d+)/); return m && m[1] === '50'")
            .await.unwrap();
        assert!(out.truthy);
    }

    #[tokio::test]
    async fn async_await_and_sleep() {
        let out = run("await sleep(10); const v = await Promise.resolve(41); return v + 1")
            .await.unwrap();
        assert_eq!(out.value, json!(42));
    }

    #[tokio::test]
    async fn action_reply_with_format_entity() {
        let host = Arc::new(MockHost::default());
        let out = run_with(host.clone(),
            "await msg.reply({ message: `${(await formatEntity(msg.sender)).display}, V 我 50!`, parseMode: 'html' })")
            .await.unwrap();
        assert!(!out.truthy);
        let calls = host.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "formatEntity");
        assert_eq!(calls[1].0, "msg.reply");
        assert_eq!(calls[1].1["parseMode"], json!("html"));
        assert!(calls[1].1["text"].as_str().unwrap().contains("V 我 50!"));
    }

    #[tokio::test]
    async fn run_and_delete_try_catch() {
        let host = Arc::new(MockHost::default());
        run_with(host.clone(),
            "await run('.update -f', msg); try { await msg.delete() } catch (e) {}")
            .await.unwrap();
        let ops: Vec<String> = host.calls.lock().unwrap().iter().map(|c| c.0.clone()).collect();
        assert_eq!(ops, vec!["run".to_string(), "msg.delete".to_string()]);
    }

    #[tokio::test]
    async fn axios_mock_get_post_and_error() {
        let out = run(
            "const r = await axios.post('https://example.invalid/api', {a: 1}); \
             return r.status === 200 && r.data.hello === 'world'",
        ).await.unwrap();
        assert!(out.truthy);
        let out = run(
            "try { await axios.get('https://example.invalid/fail'); return false; } \
             catch (e) { return e.response.status === 500 && e.response.data.err === 1; }",
        ).await.unwrap();
        assert!(out.truthy);
    }

    #[tokio::test]
    async fn lodash_and_dayjs_subset() {
        let out = run(
            "const users = [{name:'a',age:3},{name:'b',age:5}]; \
             return _.sumBy(users, 'age') === 8 && _.get(users, '[1].name') === 'b' \
             && _(users).map('name').join(',').value() === 'a,b' \
             && _.isEqual({x:[1]}, {x:[1]})",
        ).await.unwrap();
        assert!(out.truthy);
        // 2023-11-14T22:13:20Z = 北京时间 2023-11-15 06:13:20（星期三）
        let out = run(
            "const d = dayjs(1700000000000); \
             return d.format('YYYY-MM-DD HH:mm:ss') === '2023-11-15 06:13:20' && d.day() === 3 \
             && d.add(1, 'day').date() === 16 && dayjs().isValid()",
        ).await.unwrap();
        assert!(out.truthy);
    }

    #[tokio::test]
    async fn sandbox_no_host_access() {
        let out = run(
            "return typeof process === 'undefined' && typeof require === 'undefined' \
             && typeof Buffer === 'undefined'",
        ).await.unwrap();
        assert!(out.truthy);
    }

    #[tokio::test]
    async fn errors_surface() {
        assert!(run("return msg.").await.is_err()); // 语法错误
        let e = run("throw new Error('boom')").await.unwrap_err();
        assert!(e.contains("boom"), "{e}");
        let e = run("await client.invoke({})").await.unwrap_err();
        assert!(e.contains("不支持"), "{e}");
    }

    #[tokio::test]
    async fn cpu_loop_times_out() {
        let limits = KittLimits { timeout: Duration::from_millis(300), ..Default::default() };
        let r = run_kitt_js(Arc::new(MockHost::default()), &input(),
            "while (true) {}", &limits).await;
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn memory_limit() {
        let limits = KittLimits { memory_bytes: 4 << 20, ..KittLimits::match_phase() };
        let r = run_kitt_js(Arc::new(MockHost::default()), &input(),
            "const a = []; while (true) a.push(new Array(100000).fill('x'.repeat(100)));",
            &limits).await;
        assert!(r.is_err());
    }
}
