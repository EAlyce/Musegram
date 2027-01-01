// kittshim.c - flat C shim over QuickJS for the kitt trigger plugin.
//
// Blood FFI cannot pass a Blood closure as a C callback, so the host
// bridge is inverted: JS calls __kitt_host(op, argJson), the shim
// returns an unresolved Promise and queues the call; control returns
// to Blood with KITT_HOST_CALL, Blood performs the op (SendOp /
// env_http / sleep record) and resumes with an envelope JSON string
// ({"ok":true,"value":...} or {"ok":false,"error":"..."}), which
// resolves the Promise. Parallel host calls (Promise.all) queue in
// order and are fulfilled sequentially by Blood.
//
// One session = one fresh JSRuntime+JSContext (tasks never share
// globals). No module loader is installed, so there is no
// fs/process/require/import surface. Sandbox limits: memory limit,
// stack limit, GC threshold, interrupt handler enforcing both a
// wall-clock deadline and a step budget (interrupt invocations).
//
// Status codes returned to Blood:
//   0 DONE          out = result envelope JSON, no host calls pending
//   1 HOST_CALL     out = {"op":"...","arg":<raw JSON>}
//   2 ERROR         out = error text (syntax / interrupt / timeout /
//                   memory / deadlock / bad handle)
//   3 BUFFER        out_len = bytes needed; retry pump/logs with a
//                   bigger buffer (state is not advanced)
//   4 DONE_PENDING  out = result envelope JSON, host queue non-empty
//                   (trailing timers); call kitt_js_pump to drain
//
// All strings cross as (ptr,len) UTF-8, never NUL-terminated.

#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pthread.h>
#include "quickjs.h"

#define KITT_DONE 0
#define KITT_HOST_CALL 1
#define KITT_ERROR 2
#define KITT_BUFFER 3
#define KITT_DONE_PENDING 4

#define KITT_MAX_SESSIONS 16
#define KITT_LOG_CAP (64 * 1024)

typedef struct HostCall {
    char *op;
    char *arg;          // raw JSON text
    JSValue resolve;
    JSValue reject;
    struct HostCall *next;
} HostCall;

typedef struct Session {
    int used;
    uint64_t handle;
    JSRuntime *rt;
    JSContext *ctx;
    HostCall *head;
    HostCall *tail;
    int host_outstanding;   // head already reported to Blood
    int finished;           // done or error captured
    int is_error;
    char *result;           // envelope JSON or error text
    char *logs;
    size_t logs_len;
    int64_t deadline_ms;    // monotonic
    uint64_t timeout_ms;
    uint64_t steps;
    uint64_t max_steps;     // 0 = unlimited
    int interrupted;        // 1 = timeout, 2 = step budget
} Session;

static Session g_sessions[KITT_MAX_SESSIONS];
static uint64_t g_next_handle = 1;
static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;

static int64_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static char *dup_len(const uint8_t *p, size_t len) {
    char *s = (char *)malloc(len + 1);
    if (!s) return NULL;
    if (len) memcpy(s, p, len);
    s[len] = '\0';
    return s;
}

static Session *find_session(uint64_t handle) {
    for (int i = 0; i < KITT_MAX_SESSIONS; i++) {
        if (g_sessions[i].used && g_sessions[i].handle == handle)
            return &g_sessions[i];
    }
    return NULL;
}

static int copy_out(const char *text, uint8_t *out, size_t cap, size_t *out_len) {
    size_t len = text ? strlen(text) : 0;
    if (out_len) *out_len = len;
    if (len > cap) return KITT_BUFFER;
    if (len && out) memcpy(out, text, len);
    return -1; // fits
}

// Interrupt handler: periodic interpreter callback. Returning 1
// raises an uncatchable exception in JS.
static int interrupt_handler(JSRuntime *rt, void *opaque) {
    (void)rt;
    Session *s = (Session *)opaque;
    s->steps++;
    if (s->max_steps && s->steps > s->max_steps) {
        s->interrupted = 2;
        return 1;
    }
    if (now_ms() > s->deadline_ms) {
        s->interrupted = 1;
        return 1;
    }
    return 0;
}

static void append_log(Session *s, const char *text, size_t len) {
    if (s->logs_len >= KITT_LOG_CAP) return;
    if (s->logs_len + len + 1 > KITT_LOG_CAP)
        len = KITT_LOG_CAP - s->logs_len - 1;
    char *nb = (char *)realloc(s->logs, s->logs_len + len + 2);
    if (!nb) return;
    s->logs = nb;
    memcpy(s->logs + s->logs_len, text, len);
    s->logs_len += len;
    s->logs[s->logs_len++] = '\n';
    s->logs[s->logs_len] = '\0';
}

// __kitt_log(str) -> undefined; console.* lands here.
static JSValue js_log(JSContext *ctx, JSValueConst this_val,
                      int argc, JSValueConst *argv) {
    (void)this_val;
    Session *s = (Session *)JS_GetContextOpaque(ctx);
    if (s && argc >= 1) {
        size_t len = 0;
        const char *text = JS_ToCStringLen(ctx, &len, argv[0]);
        if (text) {
            append_log(s, text, len);
            JS_FreeCString(ctx, text);
        }
    }
    return JS_UNDEFINED;
}

// __kitt_host(op, argJson) -> Promise<envelopeJson>
static JSValue js_host(JSContext *ctx, JSValueConst this_val,
                       int argc, JSValueConst *argv) {
    (void)this_val;
    Session *s = (Session *)JS_GetContextOpaque(ctx);
    if (!s || argc < 2)
        return JS_ThrowTypeError(ctx, "__kitt_host(op, argJson)");
    size_t op_len = 0, arg_len = 0;
    const char *op = JS_ToCStringLen(ctx, &op_len, argv[0]);
    const char *arg = JS_ToCStringLen(ctx, &arg_len, argv[1]);
    if (!op || !arg) {
        if (op) JS_FreeCString(ctx, op);
        if (arg) JS_FreeCString(ctx, arg);
        return JS_EXCEPTION;
    }
    HostCall *call = (HostCall *)calloc(1, sizeof(HostCall));
    if (!call) {
        JS_FreeCString(ctx, op);
        JS_FreeCString(ctx, arg);
        return JS_ThrowOutOfMemory(ctx);
    }
    call->op = dup_len((const uint8_t *)op, op_len);
    call->arg = dup_len((const uint8_t *)arg, arg_len);
    JS_FreeCString(ctx, op);
    JS_FreeCString(ctx, arg);
    JSValue resolving[2];
    JSValue promise = JS_NewPromiseCapability(ctx, resolving);
    if (JS_IsException(promise)) {
        free(call->op);
        free(call->arg);
        free(call);
        return promise;
    }
    call->resolve = resolving[0];
    call->reject = resolving[1];
    if (s->tail) s->tail->next = call;
    else s->head = call;
    s->tail = call;
    return promise;
}

static void free_host_queue(Session *s) {
    HostCall *call = s->head;
    while (call) {
        HostCall *next = call->next;
        JS_FreeValue(s->ctx, call->resolve);
        JS_FreeValue(s->ctx, call->reject);
        free(call->op);
        free(call->arg);
        free(call);
        call = next;
    }
    s->head = s->tail = NULL;
    s->host_outstanding = 0;
}

static void session_destroy(Session *s) {
    if (s->ctx) {
        free_host_queue(s);
        JS_FreeContext(s->ctx);
    }
    if (s->rt) JS_FreeRuntime(s->rt);
    free(s->result);
    free(s->logs);
    memset(s, 0, sizeof(*s));
}

// Extract "message\nstack" (or the string itself) from the pending
// JS exception. Caller frees.
static char *exception_text(JSContext *ctx) {
    JSValue exc = JS_GetException(ctx);
    char *out = NULL;
    if (JS_IsObject(exc)) {
        JSValue msg = JS_GetPropertyStr(ctx, exc, "message");
        JSValue stack = JS_GetPropertyStr(ctx, exc, "stack");
        const char *msg_s = JS_IsString(msg) ? JS_ToCString(ctx, msg) : NULL;
        const char *stack_s = JS_IsString(stack) ? JS_ToCString(ctx, stack) : NULL;
        if (msg_s && msg_s[0] && stack_s && stack_s[0]) {
            size_t need = strlen(msg_s) + strlen(stack_s) + 2;
            out = (char *)malloc(need);
            if (out) snprintf(out, need, "%s\n%s", msg_s, stack_s);
        } else if (msg_s && msg_s[0]) out = dup_len((const uint8_t *)msg_s, strlen(msg_s));
        else if (stack_s && stack_s[0]) out = dup_len((const uint8_t *)stack_s, strlen(stack_s));
        if (msg_s) JS_FreeCString(ctx, msg_s);
        if (stack_s) JS_FreeCString(ctx, stack_s);
        JS_FreeValue(ctx, msg);
        JS_FreeValue(ctx, stack);
    }
    if (!out) {
        const char *s = JS_ToCString(ctx, exc);
        if (s) {
            out = dup_len((const uint8_t *)s, strlen(s));
            JS_FreeCString(ctx, s);
        }
    }
    JS_FreeValue(ctx, exc);
    if (!out) out = dup_len((const uint8_t *)"未知 JS 错误", strlen("未知 JS 错误"));
    return out;
}

static void finish_error(Session *s, char *text) {
    free(s->result);
    s->result = text;
    s->finished = 1;
    s->is_error = 1;
}

static void finish_interrupt_error(Session *s) {
    char buf[160];
    if (s->interrupted == 2) {
        snprintf(buf, sizeof(buf),
                 "JS 执行超过步数上限（%llu 步）",
                 (unsigned long long)s->max_steps);
    } else {
        snprintf(buf, sizeof(buf),
                 "JS 执行超时（%llu ms 上限）",
                 (unsigned long long)s->timeout_ms);
    }
    finish_error(s, dup_len((const uint8_t *)buf, strlen(buf)));
}

// Check globalThis.__kitt_done; capture it as the result envelope.
static void check_done(Session *s) {
    if (s->finished) return;
    // The interrupt exception is catchable by the result promise;
    // the sandbox verdict overrides whatever JS made of it.
    if (s->interrupted) {
        finish_interrupt_error(s);
        return;
    }
    JSValue global = JS_GetGlobalObject(s->ctx);
    JSValue done = JS_GetPropertyStr(s->ctx, global, "__kitt_done");
    JS_FreeValue(s->ctx, global);
    if (JS_IsString(done)) {
        size_t len = 0;
        const char *text = JS_ToCStringLen(s->ctx, &len, done);
        if (text) {
            free(s->result);
            s->result = dup_len((const uint8_t *)text, len);
            s->finished = 1;
            s->is_error = 0;
            JS_FreeCString(s->ctx, text);
        }
    }
    JS_FreeValue(s->ctx, done);
}

// Run pending Promise jobs until the queue drains, a host call is
// waiting, or the deadline passes. Then report the session state.
static int pump(Session *s, uint8_t *out, size_t cap, size_t *out_len) {
    if (!s->host_outstanding) {
        for (;;) {
            JSContext *pctx = NULL;
            int rc = JS_ExecutePendingJob(s->rt, &pctx);
            if (rc < 0) {
                if (s->interrupted) {
                    finish_interrupt_error(s);
                } else if (!s->finished) {
                    // A job threw outside the result promise (timer
                    // callback etc.); only fatal before main result.
                    char *text = exception_text(s->ctx);
                    if (s->result) {
                        append_log(s, text, strlen(text));
                        free(text);
                    } else {
                        finish_error(s, text);
                    }
                } else {
                    char *text = exception_text(s->ctx);
                    append_log(s, text, strlen(text));
                    free(text);
                }
                break;
            }
            if (rc == 0) break; // no more jobs
            if (now_ms() > s->deadline_ms && !s->finished) {
                s->interrupted = 1;
                finish_interrupt_error(s);
                break;
            }
        }
        check_done(s);
    }
    if (s->finished && s->is_error) {
        int rc = copy_out(s->result, out, cap, out_len);
        return rc == KITT_BUFFER ? KITT_BUFFER : KITT_ERROR;
    }
    if (s->head) {
        if (s->finished) {
            // Main result ready but trailing host calls (timers)
            // remain; report result once, Blood drains via pump.
            if (!s->host_outstanding) {
                s->host_outstanding = 2; // result reported
                int rc = copy_out(s->result, out, cap, out_len);
                if (rc == KITT_BUFFER) {
                    s->host_outstanding = 0;
                    return KITT_BUFFER;
                }
                return KITT_DONE_PENDING;
            }
            if (s->host_outstanding == 2) {
                s->host_outstanding = 0; // fall through to HOST_CALL
            }
        }
        // Serialize {"op":...,"arg":<raw>} with JSON string escaping
        // for op (op names are fixed identifiers, escape anyway).
        HostCall *call = s->head;
        size_t need = strlen(call->op) * 2 + strlen(call->arg) + 24;
        char *buf = (char *)malloc(need);
        if (!buf) {
            finish_error(s, dup_len((const uint8_t *)"kitt shim OOM", 13));
            int rc = copy_out(s->result, out, cap, out_len);
            return rc == KITT_BUFFER ? KITT_BUFFER : KITT_ERROR;
        }
        char *w = buf;
        w += sprintf(w, "{\"op\":\"");
        for (const char *p = call->op; *p; p++) {
            if (*p == '"' || *p == '\\') *w++ = '\\';
            *w++ = *p;
        }
        w += sprintf(w, "\",\"arg\":%s}", call->arg[0] ? call->arg : "null");
        int rc = copy_out(buf, out, cap, out_len);
        free(buf);
        if (rc == KITT_BUFFER) return KITT_BUFFER;
        s->host_outstanding = 1;
        return KITT_HOST_CALL;
    }
    if (s->finished) {
        int rc = copy_out(s->result, out, cap, out_len);
        return rc == KITT_BUFFER ? KITT_BUFFER : KITT_DONE;
    }
    // No jobs, no host calls, main promise never settled.
    finish_error(s, dup_len((const uint8_t *)
        "JS 任务未完成且无待处理宿主调用（Promise 永不 settle）",
        strlen("JS 任务未完成且无待处理宿主调用（Promise 永不 settle）")));
    int rc = copy_out(s->result, out, cap, out_len);
    return rc == KITT_BUFFER ? KITT_BUFFER : KITT_ERROR;
}

int kitt_js_start(const uint8_t *input_json, size_t input_len,
                  const uint8_t *prelude, size_t prelude_len,
                  const uint8_t *code, size_t code_len,
                  uint64_t timeout_ms, uint64_t memory_bytes,
                  uint64_t stack_bytes, uint64_t max_steps,
                  uint64_t *handle_out,
                  uint8_t *out, size_t out_cap, size_t *out_len) {
    pthread_mutex_lock(&g_lock);
    Session *s = NULL;
    for (int i = 0; i < KITT_MAX_SESSIONS; i++) {
        if (!g_sessions[i].used) { s = &g_sessions[i]; break; }
    }
    if (!s) {
        pthread_mutex_unlock(&g_lock);
        const char *msg = "kitt JS 会话数已达上限（16）";
        int rc = copy_out(msg, out, out_cap, out_len);
        return rc == KITT_BUFFER ? KITT_BUFFER : KITT_ERROR;
    }
    memset(s, 0, sizeof(*s));
    s->used = 1;
    s->handle = g_next_handle++;
    s->timeout_ms = timeout_ms;
    s->deadline_ms = now_ms() + (int64_t)timeout_ms;
    s->max_steps = max_steps;
    if (handle_out) *handle_out = s->handle;

    s->rt = JS_NewRuntime();
    if (!s->rt) {
        finish_error(s, dup_len((const uint8_t *)"JS 运行时创建失败", strlen("JS 运行时创建失败")));
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    if (memory_bytes) JS_SetMemoryLimit(s->rt, (size_t)memory_bytes);
    if (stack_bytes) JS_SetMaxStackSize(s->rt, (size_t)stack_bytes);
    JS_SetGCThreshold(s->rt, 8u << 20);
    JS_SetInterruptHandler(s->rt, interrupt_handler, s);
    s->ctx = JS_NewContext(s->rt);
    if (!s->ctx) {
        finish_error(s, dup_len((const uint8_t *)"JS 上下文创建失败", strlen("JS 上下文创建失败")));
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    JS_SetContextOpaque(s->ctx, s);
    JSValue global = JS_GetGlobalObject(s->ctx);
    JS_SetPropertyStr(s->ctx, global, "__kitt_input_json",
                      JS_NewStringLen(s->ctx, (const char *)input_json, input_len));
    JS_SetPropertyStr(s->ctx, global, "__kitt_host",
                      JS_NewCFunction(s->ctx, js_host, "__kitt_host", 2));
    JS_SetPropertyStr(s->ctx, global, "__kitt_log",
                      JS_NewCFunction(s->ctx, js_log, "__kitt_log", 1));
    JS_FreeValue(s->ctx, global);

    JSValue v = JS_Eval(s->ctx, (const char *)prelude, prelude_len,
                        "<kitt-prelude>", JS_EVAL_TYPE_GLOBAL);
    if (JS_IsException(v)) {
        char *text = exception_text(s->ctx);
        char *wrapped = NULL;
        size_t need = strlen(text) + 32;
        wrapped = (char *)malloc(need);
        if (wrapped) snprintf(wrapped, need, "JS 预置层加载失败: %s", text);
        free(text);
        finish_error(s, wrapped ? wrapped
                                : dup_len((const uint8_t *)"JS 预置层加载失败", strlen("JS 预置层加载失败")));
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    JS_FreeValue(s->ctx, v);

    // Wrap user code as an async function body; result converges to
    // globalThis.__kitt_done as a JSON envelope string.
    const char *head =
        "Promise.resolve().then(() => (async () => { "
        "const {msg, chat, sender, trigger, reply, client, _, axios, "
        "formatEntity, sleep, dayjs, run, Api, isEdited} = __kitt_env;\n";
    const char *tail =
        "\n})()).then("
        "(v) => { globalThis.__kitt_done = JSON.stringify("
        "{ ok: true, truthy: !!v, value: __kitt_serialize(v) }); },"
        "(e) => { globalThis.__kitt_done = JSON.stringify("
        "{ ok: false, error: String((e && e.message) || e) + "
        "(e && e.stack ? \"\\n\" + e.stack : \"\") }); });";
    size_t script_len = strlen(head) + code_len + strlen(tail);
    char *script = (char *)malloc(script_len + 1);
    if (!script) {
        finish_error(s, dup_len((const uint8_t *)"kitt shim OOM", 13));
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    memcpy(script, head, strlen(head));
    memcpy(script + strlen(head), code, code_len);
    memcpy(script + strlen(head) + code_len, tail, strlen(tail) + 1);
    v = JS_Eval(s->ctx, script, script_len, "<kitt>", JS_EVAL_TYPE_GLOBAL);
    free(script);
    if (JS_IsException(v)) {
        if (s->interrupted) finish_interrupt_error(s);
        else {
            char *text = exception_text(s->ctx);
            size_t need = strlen(text) + 32;
            char *wrapped = (char *)malloc(need);
            if (wrapped) snprintf(wrapped, need, "JS 语法/求值错误: %s", text);
            free(text);
            finish_error(s, wrapped ? wrapped
                                    : dup_len((const uint8_t *)"JS 语法/求值错误", strlen("JS 语法/求值错误")));
        }
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    JS_FreeValue(s->ctx, v);
    int rc = pump(s, out, out_cap, out_len);
    pthread_mutex_unlock(&g_lock);
    return rc;
}

int kitt_js_resume(uint64_t handle, const uint8_t *envelope, size_t envelope_len,
                   uint8_t *out, size_t out_cap, size_t *out_len) {
    pthread_mutex_lock(&g_lock);
    Session *s = find_session(handle);
    if (!s) {
        pthread_mutex_unlock(&g_lock);
        const char *msg = "kitt JS 会话不存在";
        int rc = copy_out(msg, out, out_cap, out_len);
        return rc == KITT_BUFFER ? KITT_BUFFER : KITT_ERROR;
    }
    if (!s->head || s->host_outstanding != 1) {
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    if (now_ms() > s->deadline_ms && !s->finished) {
        s->interrupted = 1;
        finish_interrupt_error(s);
        int rc = pump(s, out, out_cap, out_len);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    HostCall *call = s->head;
    s->head = call->next;
    if (!s->head) s->tail = NULL;
    s->host_outstanding = 0;
    JSValue arg = JS_NewStringLen(s->ctx, (const char *)envelope, envelope_len);
    JSValue ret = JS_Call(s->ctx, call->resolve, JS_UNDEFINED, 1, &arg);
    JS_FreeValue(s->ctx, arg);
    JS_FreeValue(s->ctx, ret);
    JS_FreeValue(s->ctx, call->resolve);
    JS_FreeValue(s->ctx, call->reject);
    free(call->op);
    free(call->arg);
    free(call);
    int rc = pump(s, out, out_cap, out_len);
    pthread_mutex_unlock(&g_lock);
    return rc;
}

int kitt_js_pump(uint64_t handle, uint8_t *out, size_t out_cap, size_t *out_len) {
    pthread_mutex_lock(&g_lock);
    Session *s = find_session(handle);
    if (!s) {
        pthread_mutex_unlock(&g_lock);
        const char *msg = "kitt JS 会话不存在";
        int rc = copy_out(msg, out, out_cap, out_len);
        return rc == KITT_BUFFER ? KITT_BUFFER : KITT_ERROR;
    }
    int rc = pump(s, out, out_cap, out_len);
    pthread_mutex_unlock(&g_lock);
    return rc;
}

int kitt_js_logs(uint64_t handle, uint8_t *out, size_t out_cap, size_t *out_len) {
    pthread_mutex_lock(&g_lock);
    Session *s = find_session(handle);
    if (!s) {
        pthread_mutex_unlock(&g_lock);
        if (out_len) *out_len = 0;
        return KITT_ERROR;
    }
    int rc = copy_out(s->logs ? s->logs : "", out, out_cap, out_len);
    pthread_mutex_unlock(&g_lock);
    return rc == KITT_BUFFER ? KITT_BUFFER : KITT_DONE;
}

uint64_t kitt_js_steps(uint64_t handle) {
    pthread_mutex_lock(&g_lock);
    Session *s = find_session(handle);
    uint64_t steps = s ? s->steps : 0;
    pthread_mutex_unlock(&g_lock);
    return steps;
}

int kitt_js_abort(uint64_t handle) {
    pthread_mutex_lock(&g_lock);
    Session *s = find_session(handle);
    if (s) session_destroy(s);
    pthread_mutex_unlock(&g_lock);
    return s ? 0 : -1;
}
