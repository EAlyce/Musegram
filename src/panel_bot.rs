//! 面板 Bot（docs/panel-api.md §6.1 转写）。
//!
//! 长轮询 Bot API，无 webhook。配置读 `assets/panel/config.jsonl`
//! （botToken / enabled / admins / displayName / publicBaseUrl），每轮轮询
//! 前重读，改配置（启停、换 token、改管理员、改 URL/显示名）无需重启进程
//! 即可热生效。白名单 = owner（`ctx.me_id`）+ `admins[]`，白名单外完全
//! 静默（callback 只空 ack 防转圈）。
//!
//! 接入方式（main.rs 需加一行，本文件不改其他文件）：
//! `mod panel_bot;` 后 `tokio::spawn(panel_bot::run(ctx.clone()));`

use crate::plugin::Ctx;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const REPLY_KEYBOARD_VERSION: i64 = 4;
const POLL_TIMEOUT_SEC: u64 = 25;

// ---------------------------------------------------------------- 配置

#[derive(Clone, Default)]
struct PanelCfg {
    enabled: bool,
    bot_token: String,
    admins: Vec<i64>,
    display_name: String,
    public_base_url: String,
    reply_keyboard_version: i64,
}

impl PanelCfg {
    /// web_app 按钮/菜单按钮用的 URL；非 https 返回 None（Bot API 要求 https）。
    fn web_app_url(&self) -> Option<String> {
        let base = self.public_base_url.trim().trim_end_matches('/');
        if base.starts_with("https://") && base.len() > "https://".len() {
            Some(format!("{base}/"))
        } else {
            None
        }
    }
    fn is_admin(&self, owner_id: i64, user_id: i64) -> bool {
        user_id == owner_id || self.admins.contains(&user_id)
    }
    /// 配置指纹：变化时重跑 deleteWebhook/setMyName/setMyCommands/菜单按钮。
    fn apply_key(&self) -> String {
        format!(
            "{}\n{}\n{}",
            self.bot_token, self.display_name, self.public_base_url
        )
    }
}

/// 读 assets/panel/config.jsonl（lowdb 快照行 + 后续行浅合并，与 store.rs
/// 同口径）；jsonl 不存在时回退 config.json。读不到返回默认（enabled=false）。
fn read_panel_config(root: &std::path::Path) -> (PanelCfg, Value) {
    let mut data = Value::Object(Default::default());
    let jsonl = root.join("assets/panel/config.jsonl");
    let text = std::fs::read_to_string(&jsonl)
        .or_else(|_| std::fs::read_to_string(root.join("assets/panel/config.json")))
        .unwrap_or_default();
    for line in text.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            match (&mut data, v) {
                (Value::Object(a), Value::Object(b)) => {
                    for (k, val) in b {
                        a.insert(k, val);
                    }
                }
                (d, v) => *d = v,
            }
        }
    }
    let admins = data
        .get("admins")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.as_i64()
                        .or_else(|| item.get("userId").and_then(|v| v.as_i64()))
                })
                .filter(|id| *id > 0)
                .collect()
        })
        .unwrap_or_default();
    let cfg = PanelCfg {
        enabled: data.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
        bot_token: data
            .get("botToken")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        admins,
        display_name: data
            .get("displayName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Musegram Panel".to_string()),
        public_base_url: data
            .get("publicBaseUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .trim_end_matches('/')
            .to_string(),
        reply_keyboard_version: data
            .get("replyKeyboardVersion")
            .and_then(|v| v.as_i64())
            .unwrap_or(0),
    };
    (cfg, data)
}

// ---------------------------------------------------------------- Bot API

#[derive(Debug)]
struct ApiError {
    code: Option<i64>,
    description: String,
    retry_after: Option<u64>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(c) => write!(f, "Bot API {c}: {}", self.description),
            None => write!(f, "{}", self.description),
        }
    }
}

#[derive(Clone)]
struct Bot {
    http: reqwest::Client,
    token: String,
}

impl Bot {
    async fn call(&self, method: &str, params: Value) -> Result<Value, ApiError> {
        let url = format!("https://api.telegram.org/bot{}/{method}", self.token);
        let resp = self
            .http
            .post(&url)
            .json(&params)
            .timeout(Duration::from_secs(POLL_TIMEOUT_SEC + 15))
            .send()
            .await
            .map_err(|e| ApiError {
                code: None,
                // reqwest 错误文本可能带含 token 的 URL，只报类别不报原文。
                description: if e.is_timeout() {
                    "请求超时".into()
                } else if e.is_connect() {
                    "连接失败".into()
                } else {
                    "网络错误".into()
                },
                retry_after: None,
            })?;
        let body: Value = resp.json().await.map_err(|_| ApiError {
            code: None,
            description: "响应不是 JSON".into(),
            retry_after: None,
        })?;
        if body.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(body.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(ApiError {
                code: body.get("error_code").and_then(|v| v.as_i64()),
                description: body
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未知错误")
                    .to_string(),
                retry_after: body
                    .pointer("/parameters/retry_after")
                    .and_then(|v| v.as_u64()),
            })
        }
    }

    async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        markup: Option<Value>,
        parse_mode: Option<&str>,
    ) -> Result<i64, ApiError> {
        let mut params = json!({ "chat_id": chat_id, "text": text });
        if let Some(m) = markup {
            params["reply_markup"] = m;
        }
        if let Some(p) = parse_mode {
            params["parse_mode"] = json!(p);
        }
        let result = self.call("sendMessage", params).await?;
        Ok(result.get("message_id").and_then(|v| v.as_i64()).unwrap_or(0))
    }

    async fn edit_message(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        markup: Option<Value>,
        parse_mode: Option<&str>,
    ) -> Result<(), ApiError> {
        let mut params = json!({ "chat_id": chat_id, "message_id": message_id, "text": text });
        // 不传 reply_markup 时旧键盘保留；显式传空 inline_keyboard 才能摘掉。
        params["reply_markup"] = markup.unwrap_or_else(|| json!({ "inline_keyboard": [] }));
        if let Some(p) = parse_mode {
            params["parse_mode"] = json!(p);
        }
        self.call("editMessageText", params).await.map(|_| ())
    }

    async fn answer_callback(&self, callback_id: &str) {
        let _ = self
            .call("answerCallbackQuery", json!({ "callback_query_id": callback_id }))
            .await;
    }
}

// ---------------------------------------------------------------- 键盘

fn reply_keyboard(cfg: &PanelCfg) -> Value {
    let mut rows = vec![
        json!([{ "text": "◉ 状态" }, { "text": "↻ 重启" }]),
        json!([{ "text": "▤ 日志" }, { "text": "◈ 帮助" }]),
    ];
    if let Some(url) = cfg.web_app_url() {
        rows.push(json!([{ "text": "打开小程序", "web_app": { "url": url } }]));
    }
    json!({
        "keyboard": rows,
        "resize_keyboard": true,
        "is_persistent": false,
        "one_time_keyboard": false,
    })
}

fn inline_keyboard(cfg: &PanelCfg) -> Value {
    let mut rows = vec![
        json!([
            { "text": "◉ 状态", "callback_data": "panel:status" },
            { "text": "↻ 重启", "callback_data": "panel:restart" }
        ]),
        json!([
            { "text": "▤ 日志", "callback_data": "panel:logs" },
            { "text": "◈ 帮助", "callback_data": "panel:help" }
        ]),
    ];
    if let Some(url) = cfg.web_app_url() {
        rows.push(json!([{ "text": "打开小程序", "web_app": { "url": url } }]));
    }
    json!({ "inline_keyboard": rows })
}

fn restart_confirm_keyboard() -> Value {
    json!({ "inline_keyboard": [[
        { "text": "确认重启", "callback_data": "panel:restart:confirm" },
        { "text": "取消", "callback_data": "panel:restart:cancel" }
    ]] })
}

// ---------------------------------------------------------------- 文案

fn help_text(cfg: &PanelCfg) -> String {
    let mut s = format!(
        "{}\n\n/start 打开面板菜单\n/panel 打开面板\n/status 查看状态（CPU/内存/硬盘）\n/plugins 插件管理\n/logs 查看日志尾部\n/restart 重启进程（需确认）\n/whoami 查看我的 ID 与权限\n/help 查看帮助",
        cfg.display_name
    );
    if cfg.web_app_url().is_some() {
        s.push_str("\n\n点「打开小程序」进入完整面板（商城/设置/日志）。");
    }
    s
}

fn plugins_text(cfg: &PanelCfg) -> String {
    if cfg.web_app_url().is_some() {
        "插件安装、启用、更新请在小程序商城里操作，点下方「打开小程序」进入。".to_string()
    } else {
        "插件安装、启用、更新请在面板小程序商城里操作。\n当前未配置 publicBaseUrl，小程序入口不可用。".to_string()
    }
}

fn fmt_uptime(sec: u64) -> String {
    let (d, h, m, s) = (sec / 86400, sec % 86400 / 3600, sec % 3600 / 60, sec % 60);
    if d > 0 {
        format!("{d}天{h}小时{m}分")
    } else if h > 0 {
        format!("{h}小时{m}分{s}秒")
    } else if m > 0 {
        format!("{m}分{s}秒")
    } else {
        format!("{s}秒")
    }
}

fn fmt_bytes(n: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if n as f64 >= GIB {
        format!("{:.1} GiB", n as f64 / GIB)
    } else {
        format!("{:.0} MiB", n as f64 / MIB)
    }
}

/// 进程运行时长（秒）：Linux 用 /proc/self/stat 启动时刻 + btime 推算，
/// 失败回退到 run() 首次进入时刻。
fn process_uptime_sec() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let fallback = START.get_or_init(Instant::now).elapsed().as_secs();
    let proc_uptime = (|| -> Option<u64> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        // comm 在括号内可能含空格/括号，从最后一个 ')' 后数：starttime 是
        // 全局第 22 字段，state 为第 3 字段，故余下字段里下标 19。
        let rest = stat.rsplit(')').next()?;
        let start_ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
        let proc_stat = std::fs::read_to_string("/proc/stat").ok()?;
        let btime: u64 = proc_stat
            .lines()
            .find_map(|l| l.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        // USER_HZ 在 Linux 上实际恒为 100。
        now.checked_sub(btime + start_ticks / 100)
    })();
    proc_uptime.unwrap_or(fallback)
}

fn read_cpu_times() -> Option<(u64, u64, usize)> {
    // 返回 (total, idle+iowait, 核数)
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let mut total_idle = None;
    let mut cores = 0usize;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("cpu ") {
            let fields: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|s| s.parse().ok())
                .collect();
            if fields.len() >= 5 {
                let total: u64 = fields.iter().sum();
                total_idle = Some((total, fields[3] + fields[4]));
            }
        } else if line.starts_with("cpu")
            && line[3..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
        {
            cores += 1;
        }
    }
    total_idle.map(|(t, i)| (t, i, cores.max(1)))
}

fn read_process_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rest = stat.rsplit(')').next()?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // utime/stime 为全局第 14/15 字段，余下字段（state 起）下标 11/12。
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}

fn read_memory() -> Option<(u64, u64)> {
    // (used, total) 字节，used = MemTotal - MemAvailable（与 §3.1 同口径）
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("MemTotal:") => total = parts.next().and_then(|v| v.parse::<u64>().ok()),
            Some("MemAvailable:") => {
                available = parts.next().and_then(|v| v.parse::<u64>().ok())
            }
            _ => {}
        }
    }
    let (total, available) = (total?, available?);
    Some(((total.saturating_sub(available)) * 1024, total * 1024))
}

fn read_disk(root: &std::path::Path) -> Option<(u64, u64, u64)> {
    // (used, total, percent)，percent 取 df 的 Capacity（与 df 同口径）
    let out = std::process::Command::new("df")
        .args(["-k", "-P"])
        .arg(root)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().last()?;
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 5 {
        return None;
    }
    let total: u64 = fields[1].parse().ok()?;
    let used: u64 = fields[2].parse().ok()?;
    let percent: u64 = fields[4].trim_end_matches('%').parse().ok()?;
    Some((used * 1024, total * 1024, percent))
}

fn read_rss() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

/// MTProto 探活，30 秒缓存（与 §3.1 /api/status 同口径）。
async fn mtproto_connected(ctx: &Ctx) -> bool {
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    if let Ok(cache) = CACHE.lock() {
        if let Some((at, ok)) = *cache {
            if at.elapsed() < Duration::from_secs(30) {
                return ok;
            }
        }
    }
    let ok = tokio::time::timeout(Duration::from_secs(3), ctx.client.get_me())
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((Instant::now(), ok));
    }
    ok
}

async fn status_text(ctx: &Ctx, cfg: &PanelCfg) -> String {
    // 500ms 采样窗口算 CPU（与 §3.1 resources 同口径），与 MTProto 探活并发。
    let cpu0 = read_cpu_times();
    let proc0 = read_process_ticks();
    let sample_start = Instant::now();
    let (mtproto_ok, ()) = tokio::join!(mtproto_connected(ctx), async {
        tokio::time::sleep(Duration::from_millis(500)).await
    });
    let elapsed = sample_start.elapsed().as_secs_f64();
    let cpu_line = match (cpu0, read_cpu_times()) {
        (Some((t0, i0, cores)), Some((t1, i1, _))) if t1 > t0 => {
            let busy = 100.0 * (1.0 - (i1 - i0) as f64 / (t1 - t0) as f64);
            format!("CPU {busy:.0}%（{cores} 核）")
        }
        _ => "CPU 未知".to_string(),
    };
    let proc_cpu = match (proc0, read_process_ticks()) {
        (Some(a), Some(b)) if elapsed > 0.0 => {
            format!("{:.0}%", (b - a) as f64 / 100.0 / elapsed * 100.0)
        }
        _ => "未知".to_string(),
    };

    let mut lines = vec![
        format!("🟢 {}", cfg.display_name),
        format!("版本 v{}", env!("CARGO_PKG_VERSION")),
        format!("运行 {}", fmt_uptime(process_uptime_sec())),
        format!(
            "MTProto {}",
            if mtproto_ok { "✅ 已连接" } else { "❌ 探活失败" }
        ),
        cpu_line,
    ];
    if let Some((used, total)) = read_memory() {
        let pct = if total > 0 { used * 100 / total } else { 0 };
        lines.push(format!("内存 {} / {}（{pct}%）", fmt_bytes(used), fmt_bytes(total)));
    }
    if let Some((used, total, pct)) = read_disk(&ctx.root) {
        lines.push(format!("硬盘 {} / {}（{pct}%）", fmt_bytes(used), fmt_bytes(total)));
    }
    let rss = read_rss().map(fmt_bytes).unwrap_or_else(|| "未知".into());
    lines.push(format!("进程 CPU {proc_cpu} · RSS {rss} · PID {}", std::process::id()));
    lines.push(format!("管理员 {} 人（含 owner）", cfg.admins.len() + 1));
    if !cfg.public_base_url.is_empty() {
        lines.push(format!("面板 {}", cfg.public_base_url));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------- 日志

fn log_candidates(root: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_dir = |dir: PathBuf, filter_musegram: bool| {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                if name.ends_with(".log") && (!filter_musegram || name.contains("musegram") || name.contains("telebox")) {
                    out.push(p);
                }
            }
        }
    };
    push_dir(root.join("logs"), false);
    push_dir(PathBuf::from("/var/log/musegram"), false);
    if let Ok(home) = std::env::var("HOME") {
        push_dir(PathBuf::from(home).join(".pm2/logs"), true);
    }
    let single = root.join("musegram.log");
    if single.is_file() {
        out.push(single);
    }
    out
}

/// 最新日志文件尾 30 行 / 3200 字，HTML <pre>（§6.1 /logs）。
fn logs_html(root: &std::path::Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let newest = log_candidates(root)
        .into_iter()
        .filter_map(|p| {
            let modified = std::fs::metadata(&p).ok()?.modified().ok()?;
            Some((modified, p))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p);
    let Some(path) = newest else {
        return "暂无日志文件（logs/、/var/log/musegram/、~/.pm2/logs/ 均未找到）。".to_string();
    };
    let tail = (|| -> Option<String> {
        let mut f = std::fs::File::open(&path).ok()?;
        let len = f.metadata().ok()?.len();
        let start = len.saturating_sub(256 * 1024);
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    })()
    .unwrap_or_default();
    let lines: Vec<&str> = tail.lines().collect();
    let mut text = lines[lines.len().saturating_sub(30)..].join("\n");
    if text.chars().count() > 3200 {
        // 从尾部保留 3200 字，并切到下一个换行处避免半行。
        let cut = text.char_indices().nth(text.chars().count() - 3200).map(|(i, _)| i).unwrap_or(0);
        text = text[cut..].to_string();
        if let Some(nl) = text.find('\n') {
            text = text[nl + 1..].to_string();
        }
    }
    if text.trim().is_empty() {
        text = "（日志为空）".to_string();
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let escaped = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("📜 {name}（尾 30 行）\n<pre>{escaped}</pre>")
}

// ---------------------------------------------------------------- 重启

fn restart_marker_path(root: &std::path::Path) -> PathBuf {
    root.join("temp/exit/bot-restart.json")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

static BOT_RUNNING: AtomicBool = AtomicBool::new(false);
/// 面板 bot 是否在长轮询（enabled 且有 token），供面板 status 真实显示。
pub fn bot_running() -> bool {
    BOT_RUNNING.load(Ordering::Relaxed)
}
/// 面板 bot 持久状态：getUpdates offset、已处理重启 updateId、
/// setMyName 成功/退避记录。跨重启有效，防重放与 429 反复重试。
const BOT_STATE: &str = "assets/panel/bot_state.json";
fn token_hash(token: &str) -> String {
    // 非安全用途的指纹（区分 token 是否变化），不存 token 原文
    let mut h: u64 = 0xcbf29ce484222325;
    for b in token.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}
fn bot_state(ctx: &Ctx) -> Value {
    ctx.store.get(BOT_STATE)
}
fn bot_state_update(ctx: &Ctx, f: impl FnOnce(&mut Value)) {
    let _ = ctx.store.update(BOT_STATE, |v| {
        if !v.is_object() { *v = json!({}); }
        f(v);
    });
}

/// 确认重启：回「正在重启」→ 落盘 temp/exit/bot-restart.json → 500ms 后
/// exit(0) 靠 systemd 拉起（§6.1）。管理员（非 owner）同样可触发。
async fn do_restart(ctx: &Ctx, bot: &Bot, chat_id: i64, message_id: i64,
                    update_id: i64, next_offset: i64) {
    let mut report_message_id = message_id;
    if bot
        .edit_message(chat_id, message_id, "🔄 正在重启…", None, None)
        .await
        .is_err()
    {
        if let Ok(id) = bot.send_message(chat_id, "🔄 正在重启…", None, None).await {
            report_message_id = id;
        }
    }
    let marker = restart_marker_path(&ctx.root);
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let payload = json!({ "chatId": chat_id, "messageId": report_message_id,
                          "time": now_ms(), "updateId": update_id });
    if let Err(e) = std::fs::write(&marker, payload.to_string()) {
        tracing::warn!("[PANEL-BOT] 写重启标记失败: {e}");
    }
    // exit 前确认 getUpdates offset 并持久化：重启后不重放本次确认回调
    let _ = bot.call("getUpdates",
        json!({ "offset": next_offset, "timeout": 0, "limit": 1 })).await;
    bot_state_update(ctx, |v| {
        v["tokenHash"] = json!(token_hash(&bot.token));
        v["offset"] = json!(next_offset);
        v["lastRestartUpdateId"] = json!(update_id);
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    tracing::info!("[PANEL-BOT] 按面板 bot 指令重启进程");
    ctx.sync_updates().await;
    std::process::exit(0);
}

/// 启动时检查重启标记：编辑原消息回报耗时，0/1.5/3/6 秒重试，
/// 成功或 message-not-modified 即删标记（§6.1）。
async fn report_restart(ctx: Ctx, bot: Bot, cfg: PanelCfg) {
    let marker = restart_marker_path(&ctx.root);
    let Ok(text) = std::fs::read_to_string(&marker) else { return };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        let _ = std::fs::remove_file(&marker);
        return;
    };
    let (Some(chat_id), Some(message_id)) = (
        v.get("chatId").and_then(|x| x.as_i64()),
        v.get("messageId").and_then(|x| x.as_i64()),
    ) else {
        let _ = std::fs::remove_file(&marker);
        return;
    };
    // time 为 ms epoch（旧版 Date.now()）；若是秒级也兼容。
    let mut started_ms = v.get("time").and_then(|x| x.as_i64()).unwrap_or(0);
    if started_ms > 0 && started_ms < 100_000_000_000 {
        started_ms *= 1000;
    }
    let elapsed_sec = ((now_ms() - started_ms).max(0) as f64) / 1000.0;
    let elapsed_text = if elapsed_sec < 60.0 {
        format!("{elapsed_sec:.1} 秒")
    } else {
        fmt_uptime(elapsed_sec as u64)
    };
    let text = format!("✅ 重启完成，耗时 {elapsed_text}");
    for delay_ms in [0u64, 1500, 3000, 6000] {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        match bot
            .edit_message(chat_id, message_id, &text, Some(inline_keyboard(&cfg)), None)
            .await
        {
            Ok(()) => {
                let _ = std::fs::remove_file(&marker);
                return;
            }
            Err(e) if e.description.contains("message is not modified") => {
                let _ = std::fs::remove_file(&marker);
                return;
            }
            Err(e) => {
                tracing::warn!("[PANEL-BOT] 回报重启耗时失败（将重试）: {e}");
            }
        }
    }
}

// ---------------------------------------------------------------- 更新处理

enum Action {
    Start,
    Panel,
    Status,
    Plugins,
    Logs,
    Help,
    Whoami,
    Restart,
}

fn parse_action(text: &str) -> Option<Action> {
    let text = text.trim();
    // 回复键盘文本与旧 emoji 标签都兼容（§6.1）。
    match text {
        "◉ 状态" | "📊 状态" => return Some(Action::Status),
        "▤ 日志" | "📜 日志" => return Some(Action::Logs),
        "◈ 帮助" | "❓ 帮助" => return Some(Action::Help),
        "↻ 重启" => return Some(Action::Restart),
        _ => {}
    }
    let first = text.split_whitespace().next()?;
    let cmd = first.strip_prefix('/')?;
    let cmd = cmd.split('@').next().unwrap_or("").to_ascii_lowercase();
    match cmd.as_str() {
        "start" => Some(Action::Start),
        "panel" => Some(Action::Panel),
        "status" => Some(Action::Status),
        "plugins" => Some(Action::Plugins),
        "logs" => Some(Action::Logs),
        "help" => Some(Action::Help),
        "whoami" => Some(Action::Whoami),
        "restart" => Some(Action::Restart),
        _ => None,
    }
}

/// 生成某动作的回复 (文本, parse_mode)。键盘由调用方按场景选回复/内联。
async fn action_reply(ctx: &Ctx, cfg: &PanelCfg, action: &Action, user: &Value) -> (String, Option<&'static str>) {
    match action {
        Action::Start | Action::Panel | Action::Status => {
            (status_text(ctx, cfg).await, None)
        }
        Action::Plugins => (plugins_text(cfg), None),
        Action::Logs => (logs_html(&ctx.root), Some("HTML")),
        Action::Help => (help_text(cfg), None),
        Action::Whoami => {
            let id = user.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let role = if id == ctx.me_id { "owner" } else { "admin" };
            let mut s = format!("ID: {id}\n权限: {role}");
            if let Some(username) = user.get("username").and_then(|v| v.as_str()) {
                s.push_str(&format!("\n用户名: @{username}"));
            }
            if let Some(name) = user.get("first_name").and_then(|v| v.as_str()) {
                s.push_str(&format!("\n昵称: {name}"));
            }
            (s, None)
        }
        Action::Restart => (
            "⚠️ 确认重启 Musegram 进程？\n重启期间面板与命令短暂不可用，完成后会在此消息回报耗时。"
                .to_string(),
            None,
        ),
    }
}

async fn handle_message(ctx: &Ctx, bot: &Bot, cfg: &PanelCfg, msg: &Value) {
    let Some(user) = msg.get("from") else { return };
    let Some(user_id) = user.get("id").and_then(|v| v.as_i64()) else { return };
    if !cfg.is_admin(ctx.me_id, user_id) {
        return; // 白名单外静默
    }
    let Some(chat_id) = msg.pointer("/chat/id").and_then(|v| v.as_i64()) else { return };
    let Some(text) = msg.get("text").and_then(|v| v.as_str()) else { return };
    let Some(action) = parse_action(text) else { return };
    let (reply, parse_mode) = action_reply(ctx, cfg, &action, user).await;
    // /start 带回复键盘（输入栏四宫格），/restart 带二次确认内联按钮，
    // 其余带内联键盘。
    let markup = match action {
        Action::Start => reply_keyboard(cfg),
        Action::Restart => restart_confirm_keyboard(),
        _ => inline_keyboard(cfg),
    };
    if let Err(e) = bot.send_message(chat_id, &reply, Some(markup), parse_mode).await {
        tracing::warn!("[PANEL-BOT] 回复消息失败: {e}");
    }
}

async fn handle_callback(ctx: &Ctx, bot: &Bot, cfg: &PanelCfg, cb: &Value,
                         update_id: i64, next_offset: i64) {
    let callback_id = cb.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let user = cb.get("from").cloned().unwrap_or(Value::Null);
    let user_id = user.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    if !cfg.is_admin(ctx.me_id, user_id) {
        bot.answer_callback(callback_id).await; // 空 ack 防转圈，其余静默
        return;
    }
    let data = cb.get("data").and_then(|v| v.as_str()).unwrap_or("");
    let chat_id = cb.pointer("/message/chat/id").and_then(|v| v.as_i64());
    let message_id = cb.pointer("/message/message_id").and_then(|v| v.as_i64());
    bot.answer_callback(callback_id).await;
    let (Some(chat_id), Some(message_id)) = (chat_id, message_id) else { return };

    match data {
        "panel:restart:confirm" => {
            // 已处理过的重启确认（重放）直接跳过
            let last = bot_state(ctx).get("lastRestartUpdateId")
                .and_then(|v| v.as_i64()).unwrap_or(-1);
            if update_id > 0 && update_id <= last {
                tracing::warn!("[PANEL-BOT] 忽略重放的重启确认 update_id={update_id}");
                return;
            }
            do_restart(ctx, bot, chat_id, message_id, update_id, next_offset).await
        }
        "panel:restart:cancel" => {
            let _ = bot
                .edit_message(chat_id, message_id, "已取消重启。", Some(inline_keyboard(cfg)), None)
                .await;
        }
        "panel:status" | "panel:plugins" | "panel:logs" | "panel:help" | "panel:restart" => {
            let action = match data {
                "panel:status" => Action::Status,
                "panel:plugins" => Action::Plugins,
                "panel:logs" => Action::Logs,
                "panel:help" => Action::Help,
                _ => Action::Restart,
            };
            let (reply, parse_mode) = action_reply(ctx, cfg, &action, &user).await;
            let markup = if matches!(action, Action::Restart) {
                restart_confirm_keyboard()
            } else {
                inline_keyboard(cfg)
            };
            // 优先编辑原消息；编辑失败（消息太旧/已删等）则新发一条，
            // message-not-modified 说明内容没变，不重复发。
            if let Err(e) = bot
                .edit_message(chat_id, message_id, &reply, Some(markup.clone()), parse_mode)
                .await
            {
                if !e.description.contains("message is not modified") {
                    let _ = bot.send_message(chat_id, &reply, Some(markup), parse_mode).await;
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- 启动编排

fn bot_commands() -> Value {
    json!([
        { "command": "start", "description": "打开面板菜单" },
        { "command": "status", "description": "查看状态（CPU/内存/硬盘）" },
        { "command": "restart", "description": "重启进程（需确认）" },
        { "command": "logs", "description": "查看日志尾部" },
        { "command": "help", "description": "查看帮助" }
    ])
}

/// token/URL/显示名变化时跑一遍：删 webhook、同步显示名、注册命令菜单
/// （默认/zh/all_private_chats/两者组合四种范围）、绑菜单按钮
/// （默认范围 + owner 私聊）、回复键盘版本落后时给 owner 推新键盘。
async fn apply_setup(ctx: &Ctx, bot: &Bot, cfg: &PanelCfg, raw_config: &Value) {
    if let Err(e) = bot.call("deleteWebhook", json!({ "drop_pending_updates": true })).await {
        tracing::warn!("[PANEL-BOT] deleteWebhook 失败: {e}");
    }
    // setMyName：同名同 token 已成功跳过；429 后按 retry_after 退避，
    // 状态持久化，重启不反复重试（Bot API 对改名限流很严）。
    {
        let st = bot_state(ctx);
        let rec = st.get("setMyName").cloned().unwrap_or(Value::Null);
        let same = rec.get("name").and_then(|v| v.as_str()) == Some(cfg.display_name.as_str())
            && rec.get("tokenHash").and_then(|v| v.as_str()) == Some(token_hash(&bot.token).as_str());
        let retry_after = rec.get("retryAfter").and_then(|v| v.as_i64()).unwrap_or(0);
        if same && rec.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            tracing::debug!("[PANEL-BOT] setMyName 已同步，跳过");
        } else if same && retry_after > now_ms() {
            tracing::info!("[PANEL-BOT] setMyName 退避中，{} 后再试",
                (retry_after - now_ms()) / 1000);
        } else {
            match bot.call("setMyName", json!({ "name": cfg.display_name })).await {
                Ok(_) => bot_state_update(ctx, |v| {
                    v["setMyName"] = json!({ "name": cfg.display_name,
                        "tokenHash": token_hash(&bot.token), "ok": true, "at": now_ms() });
                }),
                Err(e) => {
                    let wait_sec = e.retry_after.map(|s| s as i64)
                        .unwrap_or(if e.code == Some(429) { 3600 } else { 300 });
                    tracing::warn!("[PANEL-BOT] setMyName 失败（{wait_sec}s 后再试）: {e}");
                    bot_state_update(ctx, |v| {
                        v["setMyName"] = json!({ "name": cfg.display_name,
                            "tokenHash": token_hash(&bot.token), "ok": false,
                            "retryAfter": now_ms() + wait_sec * 1000 });
                    });
                }
            }
        }
    }
    let commands = bot_commands();
    for params in [
        json!({ "commands": commands }),
        json!({ "commands": commands, "language_code": "zh" }),
        json!({ "commands": commands, "scope": { "type": "all_private_chats" } }),
        json!({
            "commands": commands,
            "scope": { "type": "all_private_chats" },
            "language_code": "zh"
        }),
    ] {
        if let Err(e) = bot.call("setMyCommands", params).await {
            tracing::warn!("[PANEL-BOT] setMyCommands 失败: {e}");
        }
    }
    // 菜单按钮：有 https URL 绑 web_app（文本「·」是 Bot API 接受的最小
    // 文本），否则清回 default。默认范围与 owner 私聊各设一次。
    let menu_button = match cfg.web_app_url() {
        Some(url) => json!({ "type": "web_app", "text": "·", "web_app": { "url": url } }),
        None => json!({ "type": "default" }),
    };
    for params in [
        json!({ "menu_button": menu_button }),
        json!({ "chat_id": ctx.me_id, "menu_button": menu_button }),
    ] {
        if let Err(e) = bot.call("setChatMenuButton", params).await {
            tracing::warn!("[PANEL-BOT] setChatMenuButton 失败: {e}");
        }
    }
    // 回复键盘布局版本落后：主动给 owner 发一条带新键盘的消息并记版本。
    if cfg.reply_keyboard_version < REPLY_KEYBOARD_VERSION {
        let sent = bot
            .send_message(
                ctx.me_id,
                &format!("{} 面板键盘已更新，点下方按钮或发 /start 打开菜单。", cfg.display_name),
                Some(reply_keyboard(cfg)),
                None,
            )
            .await;
        match sent {
            Ok(_) => {
                let mut updated = raw_config.clone();
                if let Value::Object(map) = &mut updated {
                    map.insert(
                        "replyKeyboardVersion".to_string(),
                        json!(REPLY_KEYBOARD_VERSION),
                    );
                    if let Err(e) = ctx.store.set("assets/panel/config.json", updated) {
                        tracing::warn!("[PANEL-BOT] 写 replyKeyboardVersion 失败: {e}");
                    }
                }
            }
            Err(e) => {
                tracing::warn!("[PANEL-BOT] 推送新回复键盘失败（owner 可能未启动 bot）: {e}");
            }
        }
    }
}

/// 面板 bot 主循环。enabled=false 或无 botToken 时静默等待配置变化；
/// 正常时长轮询 getUpdates。永不返回（重启走 process::exit）。
pub async fn run(ctx: Ctx) {
    let _ = process_uptime_sec(); // 尽早锚定运行时长回退值
    // 代理：reqwest 读 HTTPS_PROXY/HTTP_PROXY/ALL_PROXY 环境变量（http/https
    // 代理）；socks 不支持（Cargo 未启用 socks feature），明确 warn。
    let has_http_proxy = ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "https_proxy", "http_proxy", "all_proxy"]
        .iter()
        .any(|k| std::env::var(k).map(|v| !v.is_empty()).unwrap_or(false));
    let has_socks_proxy = ["SOCKS_PROXY", "socks_proxy"]
        .iter()
        .any(|k| std::env::var(k).map(|v| !v.is_empty()).unwrap_or(false));
    if has_socks_proxy && !has_http_proxy {
        tracing::warn!("[PANEL-BOT] 仅配置了 SOCKS_PROXY，面板 bot 不支持 socks 代理，将直连 Bot API");
    }

    let mut offset: i64 = 0;
    let mut applied_key: Option<String> = None;
    let mut failures: u32 = 0;
    let mut restart_reported = false;

    loop {
        let (cfg, raw_config) = read_panel_config(&ctx.root);
        if !cfg.enabled || cfg.bot_token.is_empty() {
            BOT_RUNNING.store(false, Ordering::Relaxed);
            applied_key = None;
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        BOT_RUNNING.store(true, Ordering::Relaxed);
        let bot = Bot { http: ctx.http.clone(), token: cfg.bot_token.clone() };

        if applied_key.as_deref() != Some(cfg.apply_key().as_str()) {
            let token_changed = applied_key
                .as_deref()
                .map(|k| !k.starts_with(&format!("{}\n", cfg.bot_token)))
                .unwrap_or(true);
            if token_changed {
                // 恢复持久 offset（同 token），防重启重放旧 update
                let st = bot_state(&ctx);
                offset = if st.get("tokenHash").and_then(|v| v.as_str())
                    == Some(token_hash(&cfg.bot_token).as_str()) {
                    st.get("offset").and_then(|v| v.as_i64()).unwrap_or(0)
                } else { 0 };
            }
            apply_setup(&ctx, &bot, &cfg, &raw_config).await;
            applied_key = Some(cfg.apply_key());
            tracing::info!("[PANEL-BOT] 面板 bot 已启动（长轮询）");
            if !restart_reported {
                restart_reported = true;
                tokio::spawn(report_restart(ctx.clone(), bot.clone(), cfg.clone()));
            }
        }

        let updates = bot
            .call(
                "getUpdates",
                json!({
                    "offset": offset,
                    "timeout": POLL_TIMEOUT_SEC,
                    "allowed_updates": ["message", "callback_query"]
                }),
            )
            .await;
        match updates {
            Ok(Value::Array(list)) => {
                failures = 0;
                for update in list {
                    let update_id = update.get("update_id").and_then(|v| v.as_i64()).unwrap_or(0);
                    if update_id > 0 {
                        offset = offset.max(update_id + 1);
                    }
                    let next_offset = offset;
                    let (ctx, bot, cfg) = (ctx.clone(), bot.clone(), cfg.clone());
                    tokio::spawn(async move {
                        if let Some(msg) = update.get("message") {
                            handle_message(&ctx, &bot, &cfg, msg).await;
                        } else if let Some(cb) = update.get("callback_query") {
                            handle_callback(&ctx, &bot, &cfg, cb, update_id, next_offset).await;
                        }
                    });
                }
                // 持久 offset（下次启动恢复，不重放）
                let (off, hash) = (offset, token_hash(&cfg.bot_token));
                bot_state_update(&ctx, |v| {
                    v["tokenHash"] = json!(hash);
                    v["offset"] = json!(off);
                });
            }
            Ok(_) => {
                failures = 0;
            }
            Err(e) => {
                failures += 1;
                // 409（另一实例在轮询）/429/5xx/网络错误指数退避 2s 起封顶
                // 60s，30 次后封顶 5 分钟；401/404（token 无效）降频等待
                // 配置被修正，每轮仍重读配置。
                let delay = if let Some(retry_after) = e.retry_after {
                    Duration::from_secs(retry_after.max(1))
                } else if matches!(e.code, Some(401) | Some(404)) {
                    tracing::error!("[PANEL-BOT] botToken 无效，等待配置修正: {e}");
                    Duration::from_secs(30)
                } else {
                    let cap = if failures > 30 { 300 } else { 60 };
                    Duration::from_secs((1u64 << failures.min(6)).min(cap))
                };
                if failures <= 3 || failures % 10 == 0 {
                    tracing::warn!("[PANEL-BOT] getUpdates 失败（第 {failures} 次，{delay:?} 后重试）: {e}");
                }
                tokio::time::sleep(delay).await;
            }
        }
    }
}
