//! Musegram Panel HTTP 后端（axum 转写，依据 docs/panel-api.md 的 67 条路由盘点）。
//!
//! 兼容要点：session token 两段 HMAC、initData 校验、app 配对串 mg1 AES-256-GCM、
//! OpenList/结果文件签名串、错误形状 `{error}`、CORS 规则，均按盘点文档逐字复刻。
//! 配置读 `assets/panel/config.json`（Store 自动映射到 config.jsonl）。
//! 未实现路由返回明确 501 JSON，不假装成功（见文件末尾 not_implemented 列表注释）。

use crate::config::prefixes;
use crate::plugin::{Cmd, Ctx, Registry};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MASK: &str = "••••••••";
const JSON_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone)]
struct App {
    ctx: Ctx,
    registry: Arc<Registry>,
    started: Instant,
    /// app 登录失败限流：ip -> 失败时间戳(ms)
    app_fail: Arc<Mutex<HashMap<String, Vec<i64>>>>,
    /// MTProto 探活缓存：(时刻, 是否连通)
    mtproto_cache: Arc<Mutex<Option<(Instant, bool)>>>,
    /// OpenList 手动登录 token 缓存：key -> (token, 过期 ms)
    ol_login_cache: Arc<Mutex<HashMap<String, (String, i64)>>>,
    /// entities 缓存：(时刻, items)
    entities_cache: Arc<Mutex<Option<(Instant, Vec<Value>)>>>,
}

// ---------- 基础工具 ----------

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
fn b64u(data: &[u8]) -> String { URL_SAFE_NO_PAD.encode(data) }
fn b64u_decode(s: &str) -> Option<Vec<u8>> { URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok() }
fn hex_encode(data: &[u8]) -> String { data.iter().map(|b| format!("{b:02x}")).collect() }
fn sha256_hex(data: &[u8]) -> String { hex_encode(&Sha256::digest(data)) }
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false; }
    let mut diff = 0u8;
    for i in 0..a.len() { diff |= a[i] ^ b[i]; }
    diff == 0
}
fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac key");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}
fn rand_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn json_resp(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, axum::Json(body)).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}
fn ok(body: Value) -> Response { json_resp(StatusCode::OK, body) }
fn err(status: u16, msg: impl Into<String>) -> Response {
    json_resp(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), json!({"error": msg.into()}))
}
fn err501(what: &str) -> Response {
    err(501, format!("未实现：{what}（Rust 版尚未转写此功能）"))
}

/// 解析 JSON body：必须是对象，默认上限 2MB（limit 可调）。
fn body_obj(bytes: &Bytes, limit: usize) -> Result<Value, Response> {
    if bytes.len() > limit { return Err(err(413, "请求体过大")); }
    if bytes.is_empty() { return Ok(json!({})); }
    let v: Value = serde_json::from_slice(bytes).map_err(|e| err(400, format!("JSON 解析失败: {e}")))?;
    if !v.is_object() { return Err(err(400, "JSON body must be an object")); }
    Ok(v)
}
fn s_of<'a>(v: &'a Value, key: &str) -> &'a str { v.get(key).and_then(|x| x.as_str()).unwrap_or("") }
fn i_of(v: &Value, key: &str) -> i64 { v.get(key).and_then(|x| x.as_i64()).unwrap_or(0) }
fn b_of(v: &Value, key: &str) -> bool { v.get(key).and_then(|x| x.as_bool()).unwrap_or(false) }

/// 解析 query string，保留重复键（如 download 的多个 path）。
fn query_pairs(uri: &Uri) -> Vec<(String, String)> {
    let q = uri.query().unwrap_or("");
    q.split('&').filter(|p| !p.is_empty()).map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (urlencoding::decode(k).map(|c| c.into_owned()).unwrap_or_else(|_| k.to_string()),
         urlencoding::decode(v.replace('+', " ").as_str()).map(|c| c.into_owned()).unwrap_or_else(|_| v.to_string()))
    }).collect()
}
fn q1(pairs: &[(String, String)], key: &str) -> Option<String> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}
fn q_all(pairs: &[(String, String)], key: &str) -> Vec<String> {
    pairs.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect()
}

#[cfg(unix)]
fn chmod600(path: &FsPath) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn chmod600(_path: &FsPath) {}

// ---------- Panel 配置 ----------

const PANEL_CFG: &str = "assets/panel/config.json";

fn panel_cfg(app: &App) -> Value {
    let mut cfg = app.ctx.store.get(PANEL_CFG);
    if !cfg.is_object() { cfg = json!({}); }
    // sessionSecret 缺失或过短自动生成（与旧版一致）
    if s_of(&cfg, "sessionSecret").len() < 24 {
        cfg["sessionSecret"] = json!(hex_encode(&rand_bytes(32)));
        let _ = save_panel_cfg(app, &cfg);
    }
    cfg
}
fn save_panel_cfg(app: &App, cfg: &Value) -> anyhow::Result<()> {
    let mut cfg = cfg.clone();
    cfg["updatedAt"] = json!(now_ms());
    if let Some(u) = cfg.get("publicBaseUrl").and_then(|v| v.as_str()) {
        cfg["publicBaseUrl"] = json!(u.trim().trim_end_matches('/'));
    }
    if let Some(t) = cfg.get("botToken").and_then(|v| v.as_str()) {
        cfg["botToken"] = json!(t.trim());
    }
    let port = cfg.get("bindPort").and_then(|v| v.as_i64()).unwrap_or(0);
    if !(1..=65535).contains(&port) { cfg["bindPort"] = json!(8787); }
    app.ctx.store.set(PANEL_CFG, cfg)?;
    chmod600(&app.ctx.root.join("assets/panel/config.jsonl"));
    Ok(())
}
fn cfg_str(cfg: &Value, key: &str, default: &str) -> String {
    let v = s_of(cfg, key);
    if v.is_empty() { default.to_string() } else { v.to_string() }
}
fn admins_of(cfg: &Value) -> Vec<Value> {
    cfg.get("admins").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}
fn is_admin(app: &App, cfg: &Value, uid: i64) -> bool {
    uid != 0 && (uid == app.ctx.me_id || admins_of(cfg).iter().any(|a| i_of(a, "userId") == uid))
}
fn fallback_active(cfg: &Value) -> bool {
    // 隧道子系统未转写：以配置里记录的 tunnelKind 为准
    s_of(cfg, "tunnelKind") == "fallback"
}
fn fallback_guard(cfg: &Value) -> Option<Response> {
    if fallback_active(cfg) {
        Some(err(403, "备选隧道期间禁止此敏感操作，请先执行 .panel tunnel fallback off 关闭备选隧道"))
    } else { None }
}
fn mask_token(token: &str) -> String {
    if token.is_empty() { return "(未设置)".into(); }
    if token.chars().count() < 12 { return "***".into(); }
    let id = token.split(':').next().unwrap_or("");
    format!("{id}:••••••••")
}

// ---------- Session token（两段 HMAC，类 JWT 无 header） ----------

#[derive(Clone)]
struct Session { uid: i64, username: String, first_name: String, exp: i64 }

fn issue_session(cfg: &Value, uid: i64, username: &str, first_name: &str, ttl_ms: i64) -> (String, i64) {
    let exp = now_ms() + ttl_ms;
    let payload = json!({"uid": uid, "u": username, "n": first_name, "exp": exp});
    let payload_b64 = b64u(payload.to_string().as_bytes());
    let sig = hmac_sha256(s_of(cfg, "sessionSecret").as_bytes(), payload_b64.as_bytes());
    (format!("{payload_b64}.{}", b64u(&sig)), exp)
}
fn verify_session(cfg: &Value, token: &str) -> Option<Session> {
    let (payload_b64, sig_b64) = token.split_once('.')?;
    let expect = hmac_sha256(s_of(cfg, "sessionSecret").as_bytes(), payload_b64.as_bytes());
    let got = b64u_decode(sig_b64)?;
    if !ct_eq(&expect, &got) { return None; }
    let payload: Value = serde_json::from_slice(&b64u_decode(payload_b64)?).ok()?;
    let exp = i_of(&payload, "exp");
    if exp <= now_ms() { return None; }
    Some(Session {
        uid: i_of(&payload, "uid"),
        username: s_of(&payload, "u").to_string(),
        first_name: s_of(&payload, "n").to_string(),
        exp,
    })
}
fn bearer(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") { Some(token.trim().to_string()) } else { None }
}
/// 管理员门禁（owner_only 时再要求 owner 本人）。每请求复查 admins 名单。
fn require(app: &App, headers: &HeaderMap, owner_only: bool) -> Result<(Value, Session), Response> {
    let cfg = panel_cfg(app);
    let session = bearer(headers).and_then(|t| verify_session(&cfg, &t))
        .ok_or_else(|| err(401, "未登录或会话已过期"))?;
    if !is_admin(app, &cfg, session.uid) { return Err(err(403, "你不是 Panel 管理员")); }
    if owner_only && session.uid != app.ctx.me_id { return Err(err(403, "仅 Owner 可执行此操作")); }
    Ok((cfg, session))
}

// ---------- CORS（§2.6） ----------

fn cors_allowed(headers: &HeaderMap) -> Option<String> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?.to_string();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let authority = origin.split("://").nth(1).unwrap_or("");
    let hostname = authority.split([':', '/']).next().unwrap_or("");
    if authority == host
        || hostname == "telegram.org" || hostname.ends_with(".telegram.org")
        || hostname == "localhost" || hostname == "127.0.0.1"
    { Some(origin) } else { None }
}
async fn cors_and_log(State(_app): State<App>, mut req: axum::extract::Request, next: Next) -> Response {
    // 尾斜杠规范化（/api/me/ 等价 /api/me）
    let path = req.uri().path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        let trimmed = path.trim_end_matches('/');
        let new_uri = match req.uri().query() {
            Some(q) => format!("{trimmed}?{q}"),
            None => trimmed.to_string(),
        };
        if let Ok(uri) = new_uri.parse::<Uri>() { *req.uri_mut() = uri; }
    }
    let origin = cors_allowed(req.headers());
    let method = req.method().clone();
    let log_path = req.uri().path().to_string();
    let t0 = Instant::now();
    let mut resp = if method == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    if let Some(origin) = origin {
        let h = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&origin) { h.insert("access-control-allow-origin", v); }
        h.insert("access-control-allow-headers", HeaderValue::from_static("Content-Type, Authorization, X-Telegram-Init-Data"));
        h.insert("access-control-allow-methods", HeaderValue::from_static("GET,POST,PUT,DELETE,OPTIONS"));
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    let status = resp.status().as_u16();
    if method != Method::GET || status >= 400 {
        tracing::info!("[PANEL] {} {} -> {} ({}ms)", method, log_path, status, t0.elapsed().as_millis());
    }
    resp
}

// ---------- Auth：Telegram initData / App 配对 ----------

async fn auth_telegram(State(app): State<App>, bytes: Bytes) -> Response {
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let cfg = panel_cfg(&app);
    if !b_of(&cfg, "enabled") { return err(503, "Panel 未启用"); }
    let bot_token = s_of(&cfg, "botToken");
    if bot_token.is_empty() { return err(503, "未配置 Bot Token"); }
    let init_data = s_of(&body, "initData");
    if init_data.is_empty() { return err(400, "缺少 initData"); }
    // 官方校验：hash/auth_date/user 重复即拒；其余 key=value 排序 \n 连接
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in init_data.split('&') {
        if part.is_empty() { continue; }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        let k = urlencoding::decode(k).map(|c| c.into_owned()).unwrap_or_else(|_| k.to_string());
        let v = urlencoding::decode(v).map(|c| c.into_owned()).unwrap_or_else(|_| v.to_string());
        pairs.push((k, v));
    }
    for key in ["hash", "auth_date", "user"] {
        if pairs.iter().filter(|(k, _)| k == key).count() > 1 {
            return err(401, "initData 校验失败");
        }
    }
    let hash = match pairs.iter().find(|(k, _)| k == "hash") { Some((_, v)) => v.clone(), None => return err(401, "initData 校验失败") };
    let mut rest: Vec<&(String, String)> = pairs.iter().filter(|(k, _)| k != "hash").collect();
    rest.sort_by(|a, b| a.0.cmp(&b.0));
    let dcs = rest.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n");
    let secret = hmac_sha256(b"WebAppData", bot_token.as_bytes());
    let calc = hex_encode(&hmac_sha256(&secret, dcs.as_bytes()));
    if !ct_eq(calc.as_bytes(), hash.to_lowercase().as_bytes()) { return err(401, "initData 校验失败"); }
    let auth_date: i64 = pairs.iter().find(|(k, _)| k == "auth_date")
        .and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let age = now_ms() / 1000 - auth_date;
    if !(-60..=86400).contains(&age) { return err(401, "initData 已过期"); }
    let user: Value = match pairs.iter().find(|(k, _)| k == "user")
        .and_then(|(_, v)| serde_json::from_str(v).ok()) {
        Some(u) => u, None => return err(401, "initData 校验失败"),
    };
    let uid = i_of(&user, "id");
    if !is_admin(&app, &cfg, uid) { return err(403, "你不是 Panel 管理员"); }
    let username = s_of(&user, "username").to_string();
    let first_name = s_of(&user, "first_name").to_string();
    let (token, exp) = issue_session(&cfg, uid, &username, &first_name, 12 * 3600 * 1000);
    ok(json!({
        "token": token, "exp": exp,
        "user": {"id": uid, "username": username, "firstName": first_name, "isOwner": uid == app.ctx.me_id},
    }))
}

/// mg1 配对串：mg1.<b64url(iv)>.<b64url(AES-256-GCM 密文+tag)>，
/// 明文 {v:1,u:publicBaseUrl,s:secret}，密钥 SHA256("musegram-app-pairing-v1")。
fn pairing_token(cfg: &Value) -> String {
    let secret = s_of(cfg, "appTokenSecret");
    let plain = json!({"v": 1, "u": s_of(cfg, "publicBaseUrl"), "s": secret}).to_string();
    let key = Sha256::digest(b"musegram-app-pairing-v1");
    let cipher = Aes256Gcm::new_from_slice(&key).expect("aes key");
    let iv = rand_bytes(12);
    let ct = cipher.encrypt(Nonce::from_slice(&iv), plain.as_bytes()).unwrap_or_default();
    format!("mg1.{}.{}", b64u(&iv), b64u(&ct))
}
fn pairing_secret(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    if parts.next()? != "mg1" { return None; }
    let iv = b64u_decode(parts.next()?)?;
    let ct = b64u_decode(parts.next()?)?;
    if iv.len() != 12 { return None; }
    let key = Sha256::digest(b"musegram-app-pairing-v1");
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let plain = cipher.decrypt(Nonce::from_slice(&iv), ct.as_ref()).ok()?;
    let v: Value = serde_json::from_slice(&plain).ok()?;
    let s = s_of(&v, "s");
    if s.is_empty() { None } else { Some(s.to_string()) }
}

async fn auth_app(State(app): State<App>, headers: HeaderMap,
                  ConnectInfo(addr): ConnectInfo<SocketAddr>, bytes: Bytes) -> Response {
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let cfg = panel_cfg(&app);
    if !b_of(&cfg, "enabled") { return err(503, "Panel 未启用"); }
    let secret = s_of(&cfg, "appTokenSecret");
    if secret.is_empty() { return err(503, "未生成 App Token"); }
    if app.ctx.me_id == 0 { return err(503, "Owner 未知（MTProto 未连接）"); }
    // 按 IP 限流：10 分钟内失败 5 次后 429（隧道后取 X-Forwarded-For 首项）
    let ip = headers.get("x-forwarded-for").and_then(|h| h.to_str().ok())
        .and_then(|v| v.split(',').next()).map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()).unwrap_or_else(|| addr.ip().to_string());
    {
        let mut fails = app.app_fail.lock().unwrap();
        let list = fails.entry(ip.clone()).or_default();
        let cutoff = now_ms() - 10 * 60 * 1000;
        list.retain(|t| *t > cutoff);
        if list.len() >= 5 { return err(429, "失败次数过多，请稍后再试"); }
    }
    let presented = s_of(&body, "token");
    let candidate = if presented.starts_with("mg1.") {
        pairing_secret(presented).unwrap_or_default()
    } else { presented.to_string() };
    if candidate.is_empty() || !ct_eq(candidate.as_bytes(), secret.as_bytes()) {
        app.app_fail.lock().unwrap().entry(ip).or_default().push(now_ms());
        return err(401, "App Token 无效");
    }
    app.app_fail.lock().unwrap().remove(&ip);
    let (token, exp) = issue_session(&cfg, app.ctx.me_id, "app", "Musegram App", 30 * 24 * 3600 * 1000);
    ok(json!({"token": token, "exp": exp}))
}

fn app_token_view(cfg: &Value) -> Value {
    json!({
        "configured": !s_of(cfg, "appTokenSecret").is_empty(),
        "pairingToken": if s_of(cfg, "appTokenSecret").is_empty() { Value::Null } else { json!(pairing_token(cfg)) },
        "publicBaseUrl": s_of(cfg, "publicBaseUrl"),
        "createdAt": i_of(cfg, "appTokenCreatedAt"),
    })
}
async fn app_token_get(State(app): State<App>, headers: HeaderMap) -> Response {
    let (mut cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    if let Some(r) = fallback_guard(&cfg) { return r; }
    if s_of(&cfg, "appTokenSecret").is_empty() {
        cfg["appTokenSecret"] = json!(b64u(&rand_bytes(32)));
        cfg["appTokenCreatedAt"] = json!(now_ms());
        if let Err(e) = save_panel_cfg(&app, &cfg) { return err(500, e.to_string()); }
    }
    ok(app_token_view(&cfg))
}
async fn app_token_post(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = body_obj(&bytes, JSON_LIMIT) { return r; }
    let (mut cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    if let Some(r) = fallback_guard(&cfg) { return r; }
    cfg["appTokenSecret"] = json!(b64u(&rand_bytes(32)));
    cfg["appTokenCreatedAt"] = json!(now_ms());
    cfg["sessionSecret"] = json!(hex_encode(&rand_bytes(32))); // 轮换使所有 session 失效
    if let Err(e) = save_panel_cfg(&app, &cfg) { return err(500, e.to_string()); }
    ok(app_token_view(&cfg))
}
async fn app_token_delete(State(app): State<App>, headers: HeaderMap) -> Response {
    let (mut cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    cfg["appTokenSecret"] = json!("");
    cfg["appTokenCreatedAt"] = json!(0);
    cfg["sessionSecret"] = json!(hex_encode(&rand_bytes(32)));
    if let Err(e) = save_panel_cfg(&app, &cfg) { return err(500, e.to_string()); }
    ok(json!({"configured": false}))
}

// ---------- health / me / status / logs ----------

async fn health(State(app): State<App>) -> Response {
    let cfg = panel_cfg(&app);
    ok(json!({"ok": true, "enabled": b_of(&cfg, "enabled"),
              "name": cfg_str(&cfg, "displayName", "Musegram Panel")}))
}
async fn me(State(app): State<App>, headers: HeaderMap) -> Response {
    let (_, s) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    ok(json!({"id": s.uid, "username": s.username, "firstName": s.first_name,
              "isOwner": s.uid == app.ctx.me_id, "exp": s.exp}))
}

fn read_cpu_times() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let nums: Vec<u64> = line.split_whitespace().skip(1).filter_map(|n| n.parse().ok()).collect();
    if nums.len() < 4 { return None; }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    Some((nums.iter().sum(), idle))
}
async fn resources(root: &FsPath) -> Value {
    let (t1, i1) = read_cpu_times().unwrap_or((0, 0));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (t2, i2) = read_cpu_times().unwrap_or((0, 0));
    let cpu_percent = if t2 > t1 {
        ((t2 - t1).saturating_sub(i2 - i1)) as f64 / (t2 - t1) as f64 * 100.0
    } else { 0.0 };
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mem_kb = |key: &str| -> u64 {
        meminfo.lines().find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1)).and_then(|n| n.parse().ok()).unwrap_or(0)
    };
    let mem_total = mem_kb("MemTotal:") * 1024;
    let mem_avail = mem_kb("MemAvailable:") * 1024;
    let mem_used = mem_total.saturating_sub(mem_avail);
    // 硬盘：df -k -P（percent 与 df 同口径）
    let (mut disk_total, mut disk_used) = (0u64, 0u64);
    if let Ok(out) = std::process::Command::new("df").args(["-k", "-P"]).arg(root).output() {
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(line) = text.lines().nth(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 3 {
                disk_total = f[1].parse::<u64>().unwrap_or(0) * 1024;
                disk_used = f[2].parse::<u64>().unwrap_or(0) * 1024;
            }
        }
    }
    let rss = std::fs::read_to_string("/proc/self/status").unwrap_or_default()
        .lines().find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1)).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0) * 1024;
    let pct = |used: u64, total: u64| if total > 0 { used as f64 / total as f64 * 100.0 } else { 0.0 };
    json!({
        "cpu": {"percent": (cpu_percent * 10.0).round() / 10.0, "cores": cores},
        "memory": {"percent": pct(mem_used, mem_total), "used": mem_used, "total": mem_total},
        "disk": {"percent": pct(disk_used, disk_total), "used": disk_used, "total": disk_total},
        // Rust 无 JS heap 口径：heapUsed/heapTotal 以 RSS 充填
        "process": {"cpuPercent": 0, "rss": rss, "heapUsed": rss, "heapTotal": rss,
                    "memoryPercent": pct(rss, mem_total), "pid": std::process::id(), "uptimeSec": 0},
        "sampledAt": now_ms(),
    })
}

fn workbench_tasks(app: &App) -> Vec<Value> {
    let path = app.ctx.root.join("assets/workbench/queue.jsonl");
    let tasks: Vec<Value> = std::fs::read_to_string(&path).ok()
        .and_then(|s| s.lines().last().and_then(|l| serde_json::from_str(l).ok()))
        .unwrap_or_default();
    tasks.iter().filter(|t| matches!(s_of(t, "status"), "pending" | "running" | "paused"))
        .take(50).map(|t| {
            let status = s_of(t, "status");
            json!({
                "id": s_of(t, "id"), "lane": s_of(t, "kind"),
                "label": s_of(t, "kind"), "status": status,
                "bucket": match status { "running" => "Running", "paused" => "Paused", _ => "Pending" },
                "nextRunAt": Value::Null, "priority": 0, "needsHuman": false, "error": Value::Null,
            })
        }).collect()
}

async fn status(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    let (cfg, _) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    let manual = q1(&query_pairs(&uri), "manual").as_deref() == Some("1");
    let connected = {
        let cached = *app.mtproto_cache.lock().unwrap();
        if !manual {
            if let Some((at, ok)) = cached {
                if at.elapsed() < Duration::from_secs(30) { Some(ok) } else { None }
            } else { None }
        } else { None }
    };
    let connected = match connected {
        Some(v) => v,
        None => {
            let ok = tokio::time::timeout(Duration::from_secs(3), app.ctx.client.get_me()).await
                .map(|r| r.is_ok()).unwrap_or(false);
            *app.mtproto_cache.lock().unwrap() = Some((Instant::now(), ok));
            ok
        }
    };
    let plugin_count = app.registry.plugins.len();
    let command_count: usize = app.registry.plugins.iter()
        .map(|p| p.commands().len() + usize::from(p.alias().is_some())).sum();
    let builtin_count = app.registry.plugins.iter().filter(|p| p.builtin()).count();
    let mut res = resources(&app.ctx.root).await;
    res["process"]["uptimeSec"] = json!(app.started.elapsed().as_secs());
    ok(json!({
        "enabled": b_of(&cfg, "enabled"),
        "botConfigured": !s_of(&cfg, "botToken").is_empty(),
        "botRunning": false, // 面板 bot 子系统未转写
        "httpRunning": true,
        "publicBaseUrl": s_of(&cfg, "publicBaseUrl"),
        "bind": format!("{}:{}", cfg_str(&cfg, "bindHost", "127.0.0.1"),
                        cfg.get("bindPort").and_then(|v| v.as_i64()).unwrap_or(8787)),
        "adminCount": admins_of(&cfg).len() + 1,
        "ownerId": app.ctx.me_id,
        "version": VERSION,
        "pluginCount": plugin_count,
        "commandCount": command_count,
        "builtinCount": builtin_count,
        "prefixes": prefixes(&app.ctx.root),
        "menuButtonBound": false, "menuButtonUrl": "",
        "displayName": cfg_str(&cfg, "displayName", "Musegram Panel"),
        "uptimeSec": app.started.elapsed().as_secs(),
        "botUsername": s_of(&cfg, "botUsername"),
        "mtproto": {"connected": connected,
                    "label": if connected { "✅ 已连接" } else { "❌ 探活失败" }},
        "resources": res,
        "workbench": workbench_tasks(&app),
        "workbenchFloodWait": Value::Null,
        "tunnelKind": cfg.get("tunnelKind").cloned().unwrap_or(Value::Null),
        "fallbackTunnelEnabled": b_of(&cfg, "fallbackTunnelEnabled"),
    }))
}

async fn logs(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let pairs = query_pairs(&uri);
    let limit: usize = q1(&pairs, "limit").and_then(|v| v.parse().ok()).unwrap_or(300).min(5000);
    let level = q1(&pairs, "level").unwrap_or_else(|| "ALL".into()).to_uppercase();
    let q = q1(&pairs, "q").unwrap_or_default().to_lowercase();
    // 合并日志源：logs/musegram.log 与 ~/.pm2/logs/*（sendLog 同口径）
    let mut files: Vec<PathBuf> = vec![app.ctx.root.join("logs/musegram.log")];
    if let Ok(home) = std::env::var("HOME") {
        if let Ok(rd) = std::fs::read_dir(PathBuf::from(home).join(".pm2/logs")) {
            let mut pm2: Vec<PathBuf> = rd.flatten().map(|e| e.path())
                .filter(|p| p.extension().map(|e| e == "log").unwrap_or(false)).collect();
            pm2.sort();
            files.extend(pm2);
        }
    }
    let mut all: Vec<(String, String)> = Vec::new();
    let mut used_file = String::new();
    for f in &files {
        if let Ok(text) = std::fs::read_to_string(f) {
            used_file = f.display().to_string();
            for line in text.lines() {
                let upper = line.to_uppercase();
                let lv = if upper.contains("ERROR") || upper.contains("ERR]") { "ERROR" }
                    else if upper.contains("WARN") { "WARN" }
                    else if upper.contains("DEBUG") { "DEBUG" } else { "INFO" };
                all.push((lv.to_string(), line.to_string()));
            }
        }
    }
    let mut counts = Map::new();
    for lv in ["ALL", "DEBUG", "INFO", "WARN", "ERROR"] {
        counts.insert(lv.into(), json!(if lv == "ALL" { all.len() }
            else { all.iter().filter(|(l, _)| l == lv).count() }));
    }
    let filtered: Vec<Value> = all.iter()
        .filter(|(l, t)| (level == "ALL" || *l == level)
            && (q.is_empty() || t.to_lowercase().contains(&q)))
        .rev().take(limit).collect::<Vec<_>>().into_iter().rev()
        .map(|(l, t)| json!({"level": l, "text": t})).collect();
    ok(json!({"file": used_file, "lines": filtered, "counts": counts}))
}

// ---------- TPM（编译内置三态，状态存 assets/tpm/） ----------
//
// Rust 版插件为编译内置：install/enable/disable/uninstall 只维护
// assets/tpm/state.jsonl 的三态记录（未安装/已安装未启用/已启用），
// 实际加载集合由编译期 Registry 决定，启停在下次构建/重启时由主程序按状态过滤。

const TPM_STATE: &str = "assets/tpm/state.json";
fn tpm_state(app: &App) -> Value {
    let mut v = app.ctx.store.get(TPM_STATE);
    if !v.is_object() { v = json!({}); }
    if !v.get("plugins").map(|p| p.is_object()).unwrap_or(false) { v["plugins"] = json!({}); }
    if !v.get("sources").map(|p| p.is_array()).unwrap_or(false) { v["sources"] = json!([]); }
    v
}
fn tpm_save(app: &App, state: &Value) -> Result<(), Response> {
    app.ctx.store.set(TPM_STATE, state.clone()).map_err(|e| err(500, e.to_string()))?;
    // 同步重建 assets/tpm/plugins.json 记录（旧版 installed 接口行为）
    let _ = app.ctx.store.set("assets/tpm/plugins.json", state.clone());
    Ok(())
}
/// 三态：installed / disabled(已安装未启用) / remote(未安装)。内置插件默认已安装且启用。
fn plugin_state(app: &App, state: &Value, name: &str) -> &'static str {
    match state["plugins"].get(name).and_then(|p| p.get("state")).and_then(|s| s.as_str()) {
        Some("enabled") => "installed",
        Some("disabled") => "disabled",
        Some("uninstalled") => "remote",
        _ => if app.registry.plugins.iter().any(|p| p.name() == name) { "installed" } else { "remote" },
    }
}
fn tpm_item(app: &App, state: &Value, p: &Arc<dyn crate::plugin::Plugin>) -> Value {
    let st = plugin_state(app, state, p.name());
    json!({
        "name": p.name(), "url": "", "desc": p.desc(), "status": st,
        "auto": false, "autoKinds": [], "lazy": false,
        "loaded": st == "installed", "source": "builtin", "sourceId": "official",
        "sourceName": "官方", "author": "", "permissions": [],
        "conflictWithOfficial": false, "minMusegramVersion": "",
        "localVersion": VERSION, "remoteVersion": "", "thirdParty": false, "hasUpdate": false,
        "builtin": p.builtin(), "commands": p.commands(),
    })
}
fn names_from(body: &Value) -> Option<Vec<String>> {
    if let Some(arr) = body.get("names").and_then(|v| v.as_array()) {
        return Some(arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect());
    }
    body.get("name").and_then(|v| v.as_str()).map(|s| vec![s.to_string()])
}

async fn tpm_search(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let q = q1(&query_pairs(&uri), "q").unwrap_or_default().to_lowercase();
    let state = tpm_state(&app);
    let items: Vec<Value> = app.registry.plugins.iter()
        .filter(|p| q.is_empty() || p.name().to_lowercase().contains(&q)
            || p.desc().to_lowercase().contains(&q))
        .map(|p| tpm_item(&app, &state, p)).collect();
    let installed = items.iter().filter(|i| s_of(i, "status") != "remote").count();
    let mut sources = vec![json!({"id": "official", "name": "官方", "official": true,
        "pluginCount": app.registry.plugins.len()})];
    if let Some(arr) = state["sources"].as_array() { sources.extend(arr.iter().cloned()); }
    ok(json!({
        "total": items.len(), "installed": installed, "localOnly": installed,
        "remoteOnly": items.len() - installed, "thirdParty": 0,
        "items": items, "customSource": Value::Null, "origin": "builtin", "sources": sources,
    }))
}
async fn tpm_builtin(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let state = tpm_state(&app);
    let items: Vec<Value> = app.registry.plugins.iter().filter(|p| p.builtin()).map(|p| json!({
        "name": p.name(), "label": p.name(), "desc": p.desc(), "commands": p.commands(),
        "core": false, "selfUse": false, "auto": false,
        "enabled": plugin_state(&app, &state, p.name()) == "installed",
    })).collect();
    ok(json!({"count": items.len(), "items": items}))
}
async fn tpm_installed(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let verbose = q1(&query_pairs(&uri), "verbose").as_deref() == Some("1");
    let state = tpm_state(&app);
    let _ = tpm_save(&app, &state); // 重建 plugins.json 记录
    let items: Vec<Value> = app.registry.plugins.iter()
        .filter(|p| plugin_state(&app, &state, p.name()) != "remote")
        .map(|p| {
            let mut item = tpm_item(&app, &state, p);
            if verbose { item["fileSize"] = json!(0); }
            item
        }).collect();
    ok(json!({"count": items.len(), "items": items}))
}
/// install/enable/disable/uninstall 共用状态机迁移。
async fn tpm_transition(app: &App, headers: &HeaderMap, bytes: &Bytes, action: &str) -> Response {
    if let Err(r) = require(app, headers, false) { return r; }
    let body = match body_obj(bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let names = match names_from(&body) {
        Some(n) if !n.is_empty() => n,
        _ => return err(400, "缺少 names"),
    };
    let mut state = tpm_state(app);
    let targets: Vec<String> = if names == ["all"] {
        match action {
            "install" => app.registry.names().iter().map(|s| s.to_string()).collect(),
            "uninstall" => app.registry.plugins.iter()
                .filter(|p| plugin_state(app, &state, p.name()) == "installed")
                .map(|p| p.name().to_string()).collect(),
            _ => names.clone(),
        }
    } else { names };
    let (mut ok_list, mut failed, mut details) = (vec![], vec![], vec![]);
    for name in &targets {
        if !app.registry.plugins.iter().any(|p| p.name() == name) {
            failed.push(json!({"name": name, "error": "插件不存在于编译内置清单（远程插件安装未转写）"}));
            continue;
        }
        let cur = plugin_state(app, &state, name);
        let next = match (action, cur) {
            ("install", _) => "enabled",
            ("enable", "disabled") | ("enable", "installed") => "enabled",
            ("disable", _) => "disabled",
            ("uninstall", _) => "uninstalled",
            _ => cur,
        };
        if action == "enable" && cur == "remote" {
            failed.push(json!({"name": name, "error": "插件未安装"}));
            continue;
        }
        state["plugins"][name] = json!({"state": next, "updatedAt": now_ms()});
        ok_list.push(json!(name));
        details.push(json!({"name": name, "state": next,
            "movedTo": if action == "uninstall" { json!("assets/tpm/state.jsonl") } else { Value::Null }}));
    }
    if let Err(r) = tpm_save(app, &state) { return r; }
    let mut out = json!({"ok": ok_list, "failed": failed, "details": details});
    if action == "install" { out["skippedHighRisk"] = json!([]); }
    ok(out)
}
async fn tpm_install(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    tpm_transition(&app, &headers, &bytes, "install").await
}
async fn tpm_enable(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    tpm_transition(&app, &headers, &bytes, "enable").await
}
async fn tpm_disable(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    tpm_transition(&app, &headers, &bytes, "disable").await
}
async fn tpm_uninstall(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    tpm_transition(&app, &headers, &bytes, "uninstall").await
}
async fn tpm_source_get(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let state = tpm_state(&app);
    let custom = state["sources"].as_array().cloned().unwrap_or_default();
    let mut sources = vec![json!({"id": "official", "name": "官方", "author": "", "homepage": "",
        "description": "编译内置插件", "url": "", "official": true, "legacy": false,
        "formatVersion": 1, "pluginCount": app.registry.plugins.len(), "error": Value::Null, "warnings": []})];
    sources.extend(custom.iter().cloned());
    ok(json!({"official": sources[0].clone(),
              "custom": custom.first().cloned().unwrap_or(Value::Null), "sources": sources}))
}
async fn tpm_source_post(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let mut state = tpm_state(&app);
    if s_of(&body, "action") == "remove" {
        let id = s_of(&body, "id").to_string();
        let url = s_of(&body, "url").to_string();
        if let Some(arr) = state["sources"].as_array_mut() {
            arr.retain(|s| s_of(s, "id") != id && s_of(s, "url") != url);
        }
    } else if body.get("url").map(|v| v.is_null() || v.as_str() == Some("")).unwrap_or(false) {
        state["sources"] = json!([]);
    } else {
        let url = s_of(&body, "url").to_string();
        if url.is_empty() { return err(400, "缺少 url"); }
        // 添加前拉取并校验清单
        let resp = app.ctx.http.get(&url).timeout(Duration::from_secs(15)).send().await;
        let manifest: Value = match resp {
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(v) => v, Err(e) => return err(400, format!("源清单解析失败: {e}")),
            },
            Ok(r) => return err(400, format!("源拉取失败: HTTP {}", r.status())),
            Err(e) => return err(400, format!("源拉取失败: {e}")),
        };
        let count = manifest.get("plugins").and_then(|p| p.as_array()).map(|a| a.len())
            .or_else(|| manifest.as_array().map(|a| a.len())).unwrap_or(0);
        let id = format!("custom-{}", &sha256_hex(url.as_bytes())[..8]);
        let entry = json!({"id": id, "name": s_of(&manifest, "name"), "author": s_of(&manifest, "author"),
            "homepage": s_of(&manifest, "homepage"), "description": s_of(&manifest, "description"),
            "url": url, "official": false, "legacy": false, "formatVersion": 1,
            "pluginCount": count, "error": Value::Null, "warnings": []});
        if let Some(arr) = state["sources"].as_array_mut() {
            arr.retain(|s| s_of(s, "url") != url);
            arr.push(entry);
        }
    }
    if let Err(r) = tpm_save(&app, &state) { return r; }
    tpm_source_get(State(app), headers).await
}
async fn tpm_source_file(State(app): State<App>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return err(400, "插件名不合法");
    }
    let path = app.ctx.root.join(format!("plugins/{name}.ts"));
    match std::fs::read_to_string(&path) {
        Ok(content) => ok(json!({"name": name, "size": content.len(), "content": content})),
        Err(_) => err(404, "插件源码不存在（Rust 版为编译内置，无 .ts 源码）"),
    }
}
async fn tpm_upload_inspect(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, 120 * 1024 * 1024) { Ok(v) => v, Err(r) => return r };
    let files = body.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if files.len() > 50 { return err(400, "单次最多 50 个文件"); }
    let mut seen: Vec<String> = Vec::new();
    let items: Vec<Value> = files.iter().map(|f| {
        let file_name = s_of(f, "fileName").to_string();
        let content = s_of(f, "content");
        let name = file_name.trim_end_matches(".ts").trim_end_matches(".js").to_string();
        let dup = seen.contains(&name);
        seen.push(name.clone());
        let conflict = app.registry.plugins.iter().any(|p| p.name() == name);
        json!({
            "fileName": file_name, "name": name, "size": content.len(),
            "installable": !dup && content.len() <= 2 * 1024 * 1024,
            "duplicate": dup, "conflictWithOfficial": conflict,
            "auto": content.contains("listenMessageHandler") || content.contains("cronTasks"),
            "error": if dup { json!("批内重名") } else { Value::Null },
        })
    }).collect();
    let installable = items.iter().filter(|i| b_of(i, "installable")).count();
    ok(json!({"count": items.len(), "installable": installable, "items": items}))
}

// ---------- 帮助 / 已加载插件 / 面板运行指令 ----------

fn command_list(app: &App) -> Vec<(String, Arc<dyn crate::plugin::Plugin>)> {
    let mut out = Vec::new();
    for p in &app.registry.plugins {
        for c in p.commands() { out.push((c.to_string(), p.clone())); }
        if let Some(a) = p.alias() { out.push((a.to_string(), p.clone())); }
    }
    out
}
async fn help(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let cmds = command_list(&app);
    let modules: Vec<Value> = app.registry.plugins.iter().map(|p| json!({
        "name": p.name(), "commands": p.commands(),
    })).collect();
    let system = app.registry.plugins.iter().filter(|p| p.builtin()).count();
    ok(json!({
        "version": VERSION, "prefixes": prefixes(&app.ctx.root),
        "commandCount": cmds.len(), "pluginCount": app.registry.plugins.len(),
        "systemPluginCount": system,
        "userPluginCount": app.registry.plugins.len() - system,
        "basicCommands": [], "modules": modules,
    }))
}
const DANGEROUS_CMDS: &[&str] = &["exec", "restart", "update", "switch", "tpm", "ban", "sb",
    "kick", "mute", "clean", "clean_member", "sunremove", "autodel", "sudo", "sure",
    "panel", "prefix", "alias", "sendlog", "bf", "debug", "loglevel", "watchdog"];
fn is_dangerous(cmd: &str, usage: &str) -> bool {
    if DANGEROUS_CMDS.contains(&cmd) { return true; }
    let u = usage.to_lowercase();
    ["删除", "卸载", "封禁", "delete", "remove", "ban", "kick", "mute", "clean", "purge"]
        .iter().any(|w| u.contains(w))
}
async fn help_all(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let pref = prefixes(&app.ctx.root).into_iter().next().unwrap_or_else(|| ".".into());
    let mut plugins: Vec<_> = app.registry.plugins.iter().collect();
    plugins.sort_by_key(|p| !p.builtin());
    let groups: Vec<Value> = plugins.iter().map(|p| {
        let commands: Vec<Value> = p.commands().iter().map(|c| json!({
            "name": c, "usage": format!("{pref}{c}"), "argsHint": "",
            "display": format!("{pref}{c}"), "help": p.help(),
            "needsArgs": false, "dangerous": is_dangerous(c, &p.help()),
        })).collect();
        json!({
            "name": p.name(), "isBuiltin": p.builtin(), "label": p.name(),
            "description": p.desc(), "notes": "", "commands": commands,
            "hasCron": false, "hasSettings": provider_visible(&app, p.name()),
            "settingsId": if provider_visible(&app, p.name()) { json!(p.name()) } else { Value::Null },
        })
    }).collect();
    ok(json!({"version": VERSION, "prefix": pref, "groups": groups}))
}
async fn help_command(State(app): State<App>, headers: HeaderMap, Path(command): Path<String>) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    match app.registry.find_command(&command) {
        Some(p) => ok(json!({
            "command": command,
            "aliases": p.alias().map(|a| vec![a]).unwrap_or_default(),
            "description": p.desc(), "handlers": p.commands(),
            "hasCron": false, "pluginName": p.name(), "isSystem": p.builtin(),
        })),
        None => err(404, "命令不存在"),
    }
}
async fn plugins_list(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let mut plugins: Vec<_> = app.registry.plugins.iter().collect();
    plugins.sort_by_key(|p| !p.builtin());
    let items: Vec<Value> = plugins.iter().map(|p| json!({
        "name": p.name(), "commands": p.commands(), "description": p.desc(),
        "isSystem": p.builtin(), "hasSettings": provider_visible(&app, p.name()),
        "hasCron": false,
    })).collect();
    ok(json!({"items": items}))
}

/// 结果文件目录 temp/panel-results/（700），文件名为 <id>__<原名>。
fn results_dir(app: &App) -> PathBuf {
    let dir = app.ctx.root.join("temp/panel-results");
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    dir
}
fn result_file_path(app: &App, id: &str) -> Option<PathBuf> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    let dir = results_dir(app);
    let rd = std::fs::read_dir(&dir).ok()?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with(&format!("{id}__")) {
            let p = e.path();
            if p.canonicalize().ok()?.starts_with(dir.canonicalize().ok()?) { return Some(p); }
        }
    }
    None
}

/// 以主人账号在收藏夹执行指令：发送指令消息后直接调插件 on_command，
/// 再收集其后新消息文本与媒体文件。注意：主循环 update 分发可能重复执行
/// 同一条自发指令，主程序需做 panel 自发消息抑制（见报告）。
async fn run_command(app: &App, command: &str, args: &str) -> Result<Value, Response> {
    let plugin = app.registry.find_command(command)
        .ok_or_else(|| err(404, format!("命令 {command} 不存在")))?;
    let pref = prefixes(&app.ctx.root).into_iter().next().unwrap_or_else(|| ".".into());
    let text = if args.is_empty() { format!("{pref}{command}") } else { format!("{pref}{command} {args}") };
    let me_ref = grammers_session::types::PeerId::self_user().to_ambient_ref();
    let sent = app.ctx.client.send_message(me_ref, text.as_str()).await
        .map_err(|e| err(502, format!("发送指令消息失败: {e}")))?;
    let sent_id = sent.id();
    let exec = plugin.on_command(&app.ctx, Cmd { name: command, args, msg: &sent });
    let exec_result = tokio::time::timeout(Duration::from_secs(600), exec).await;
    let mut result_text = String::new();
    let mut files: Vec<Value> = Vec::new();
    // 轮询收藏夹收集指令之后的消息（3 轮 × 500ms）
    for round in 0..3 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut hist = app.ctx.client.iter_messages(me_ref).limit(30);
        let mut texts: Vec<String> = Vec::new();
        let mut medias = Vec::new();
        loop {
            match hist.next().await {
                Ok(Some(m)) => {
                    if m.id() <= sent_id { break; }
                    if !m.text().is_empty() { texts.push(m.text().to_string()); }
                    if m.media().is_some() { medias.push(m); }
                }
                _ => break,
            }
        }
        texts.reverse();
        if !texts.is_empty() { result_text = texts.join("\n"); }
        if round == 2 {
            for m in medias {
                if let Some(media) = m.media() {
                    let id = format!("{:x}{}", now_ms(), &hex_encode(&rand_bytes(4)));
                    let name = format!("file-{}", m.id());
                    let path = results_dir(app).join(format!("{id}__{name}"));
                    if app.ctx.client.download_media(&media, &path).await.is_ok() {
                        let size = std::fs::metadata(&path).map(|md| md.len()).unwrap_or(0);
                        if size <= 512 * 1024 * 1024 {
                            files.push(json!({"id": id, "name": name, "size": size,
                                "mtime": now_ms(), "mime": "application/octet-stream", "caption": m.text()}));
                        } else { let _ = std::fs::remove_file(&path); }
                    }
                }
            }
        }
        if !result_text.is_empty() && round >= 1 { break; }
    }
    match exec_result {
        Ok(Ok(())) => Ok(json!({"command": command, "text": result_text,
            "result": result_text, "messageId": sent_id, "files": files})),
        Ok(Err(e)) => Err(err(500, format!("指令执行失败: {e}"))),
        Err(_) => Err(err(504, "指令执行超时")),
    }
}
async fn help_run(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let command = s_of(&body, "command").to_string();
    let args = s_of(&body, "args").to_string();
    if command.is_empty() || !command.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return err(400, "命令名不合法");
    }
    if args.chars().count() > 500 || args.contains('\n') { return err(400, "args 过长或含换行"); }
    let plugin = match app.registry.find_command(&command) {
        Some(p) => p, None => return err(404, "命令不存在"),
    };
    if is_dangerous(&command, &plugin.help()) && !b_of(&body, "confirm") {
        return err(400, "危险指令需要二次确认");
    }
    match run_command(&app, &command, &args).await { Ok(v) => ok(v), Err(r) => r }
}

// ---------- 设置项 providers（§5） ----------

struct Provider { id: &'static str, title: &'static str, desc: &'static str,
                  category: &'static str, always_show: bool }
const PROVIDERS: &[Provider] = &[
    Provider { id: "builtin-plugins", title: "内置插件", desc: "内置插件启停", category: "系统", always_show: false },
    Provider { id: "panel", title: "Panel 本体", desc: "面板开关与连接", category: "系统", always_show: false },
    Provider { id: "prefix", title: "命令前缀", desc: "指令前缀", category: "系统", always_show: false },
    Provider { id: "status", title: "Status 模板", desc: ".status 输出模板", category: "系统", always_show: false },
    Provider { id: "alias", title: "命令别名", desc: "别名映射", category: "系统", always_show: false },
    Provider { id: "env", title: "运行环境", desc: ".env 环境变量", category: "系统", always_show: false },
    Provider { id: "tpm", title: "TPM 插件管理", desc: "第三方插件源", category: "系统", always_show: false },
    Provider { id: "workbench", title: "工作台队列", desc: "后台任务队列", category: "系统", always_show: false },
    Provider { id: "sudo", title: "Sudo 用户", desc: "委托执行名单", category: "权限", always_show: false },
    Provider { id: "openlist", title: "OpenList", desc: "文件管理连接", category: "插件配置", always_show: true },
    Provider { id: "loglevel", title: "日志等级", desc: "logger 等级", category: "插件配置", always_show: false },
    Provider { id: "watchdog", title: "掉线看门狗", desc: "掉线通知", category: "插件配置", always_show: false },
    Provider { id: "update", title: "框架更新", desc: "自动更新", category: "插件配置", always_show: false },
    Provider { id: "memory", title: "内存守护", desc: "leakfix 阈值", category: "插件配置", always_show: false },
    Provider { id: "kitt", title: "K.I.T.T 触发器", desc: "消息触发任务", category: "插件配置", always_show: false },
    Provider { id: "sendLog", title: "发送日志", desc: "日志发送目标", category: "插件配置", always_show: false },
];
fn provider_visible(app: &App, id: &str) -> bool {
    match PROVIDERS.iter().find(|p| p.id.eq_ignore_ascii_case(id)) {
        Some(p) => p.category == "系统" || p.always_show
            || app.registry.plugins.iter().any(|pl| pl.name().eq_ignore_ascii_case(p.id)),
        None => app.registry.plugins.iter().any(|pl| pl.name() == id),
    }
}
fn field(key: &str, label: &str, ty: &str) -> Value {
    json!({"key": key, "label": label, "type": ty})
}
fn field_extra(key: &str, label: &str, ty: &str, extra: Value) -> Value {
    let mut f = field(key, label, ty);
    if let (Value::Object(a), Value::Object(b)) = (&mut f, extra) {
        for (k, v) in b { a.insert(k, v); }
    }
    f
}

fn env_file(app: &App) -> Vec<(String, String)> {
    std::fs::read_to_string(app.ctx.root.join(".env")).unwrap_or_default().lines()
        .filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string()))
        .collect()
}
fn env_set(app: &App, updates: &[(&str, String)]) -> anyhow::Result<()> {
    let path = app.ctx.root.join(".env");
    let mut lines: Vec<String> = std::fs::read_to_string(&path).unwrap_or_default()
        .lines().map(|s| s.to_string()).collect();
    for (key, value) in updates {
        let prefix = format!("{key}=");
        if let Some(line) = lines.iter_mut().find(|l| l.starts_with(&prefix)) {
            *line = format!("{key}={value}");
        } else { lines.push(format!("{key}={value}")); }
    }
    std::fs::write(&path, lines.join("\n") + "\n")?;
    Ok(())
}

/// provider 的 schema 与当前 values（secret 已脱敏）。
fn provider_schema_values(app: &App, id: &str) -> Option<(Vec<Value>, Value)> {
    let store = &app.ctx.store;
    match id {
        "builtin-plugins" => {
            let state = tpm_state(app);
            let mut schema = vec![];
            let mut values = Map::new();
            for p in app.registry.plugins.iter().filter(|p| p.builtin()) {
                schema.push(field(p.name(), p.name(), "boolean"));
                values.insert(p.name().into(),
                    json!(plugin_state(app, &state, p.name()) == "installed"));
            }
            Some((schema, Value::Object(values)))
        }
        "panel" => {
            let cfg = panel_cfg(app);
            Some((vec![
                field("enabled", "启用 Panel", "boolean"),
                field_extra("botToken", "Bot Token", "password", json!({"secret": true})),
                field("publicBaseUrl", "公网地址", "string"),
                field_extra("bindHost", "监听地址", "string",
                    json!({"pickOptions": [{"value": "0.0.0.0", "label": "0.0.0.0"}, {"value": "127.0.0.1", "label": "127.0.0.1"}]})),
                field_extra("bindPort", "监听端口", "number", json!({"min": 1, "max": 65535, "step": 1})),
                field("displayName", "显示名", "string"),
            ], json!({
                "enabled": b_of(&cfg, "enabled"),
                "botToken": if s_of(&cfg, "botToken").is_empty() { "" } else { MASK },
                "publicBaseUrl": s_of(&cfg, "publicBaseUrl"),
                "bindHost": cfg_str(&cfg, "bindHost", "127.0.0.1"),
                "bindPort": cfg.get("bindPort").and_then(|v| v.as_i64()).unwrap_or(8787),
                "displayName": cfg_str(&cfg, "displayName", "Musegram Panel"),
            })))
        }
        "prefix" => Some((vec![field("prefixes", "命令前缀（空格分隔）", "string")],
            json!({"prefixes": prefixes(&app.ctx.root).join(" ")}))),
        "status" => {
            let v = store.get("assets/status/config.json");
            Some((vec![field("template", "模板", "textarea")],
                  json!({"template": s_of(&v, "template")})))
        }
        "alias" => {
            let v = store.get("assets/panel/alias.json");
            let entries = v.get("entries").cloned().unwrap_or(json!({}));
            Some((vec![field("entries", "别名（JSON {原:目标}）", "textarea")],
                  json!({"entries": serde_json::to_string_pretty(&entries).unwrap_or_default()})))
        }
        "sudo" => {
            let v = store.get("assets/sudo/config.json");
            let users = v.get("users").cloned().unwrap_or(json!([]));
            let chats = v.get("chats").cloned().unwrap_or(json!([]));
            let scope = if chats.as_array().map(|a| a.is_empty()).unwrap_or(true) {
                "⚠️ 对话白名单为空，全部对话可用"
            } else { "仅白名单对话可用" };
            Some((vec![
                field("chatScope", "对话范围", "status"),
                field("users", "用户（JSON [{uid,username}]）", "textarea"),
                field("chats", "对话（JSON [{id,name}]）", "textarea"),
            ], json!({
                "chatScope": scope,
                "users": serde_json::to_string_pretty(&users).unwrap_or_default(),
                "chats": serde_json::to_string_pretty(&chats).unwrap_or_default(),
            })))
        }
        "env" => {
            let env = env_file(app);
            let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
            Some((vec![
                field("MUSEGRAM_CMD_IGNORE_EDITED", "忽略编辑后的指令", "boolean"),
                field_extra("NODE_ENV", "NODE_ENV", "select",
                    json!({"options": [{"value": "production", "label": "production"},
                                       {"value": "development", "label": "development"}]})),
            ], json!({
                "MUSEGRAM_CMD_IGNORE_EDITED": get("MUSEGRAM_CMD_IGNORE_EDITED") == "true",
                "NODE_ENV": ({ let v = get("NODE_ENV"); if v.is_empty() { "production".to_string() } else { v } }),
            })))
        }
        "tpm" => {
            let state = tpm_state(app);
            let first = state["sources"].as_array().and_then(|a| a.first())
                .map(|s| s_of(s, "url").to_string()).unwrap_or_default();
            Some((vec![
                field("customSourceUrl", "第三方源 URL", "string"),
                field("clearCustomSource", "清空全部第三方源", "boolean"),
            ], json!({"customSourceUrl": first, "clearCustomSource": false})))
        }
        "openlist" => {
            let v = openlist_cfg(app);
            let secret = |k: &str| if s_of(&v, k).is_empty() { "" } else { MASK };
            Some((vec![
                field_extra("connectionMode", "连接模式", "select", json!({"options": [
                    {"value": "auto", "label": "auto（本机优先）"},
                    {"value": "local", "label": "local（强制本机）"},
                    {"value": "manual", "label": "manual（强制手动）"}]})),
                field("baseUrl", "地址", "string"),
                field("username", "用户名", "string"),
                field_extra("password", "密码", "password", json!({"secret": true})),
                field_extra("token", "Token（优先于账密）", "password", json!({"secret": true})),
                field("defaultPath", "默认路径", "string"),
                field("trashEnabled", "回收站", "boolean"),
                field_extra("trashRetentionDays", "回收站保留天数", "number", json!({"min": 1, "max": 365, "step": 1})),
                field_extra("timeoutSec", "超时（秒）", "number", json!({"min": 5, "max": 3600, "step": 1})),
            ], json!({
                "connectionMode": cfg_str(&v, "connectionMode", "auto"),
                "baseUrl": s_of(&v, "baseUrl"), "username": s_of(&v, "username"),
                "password": secret("password"), "token": secret("token"),
                "defaultPath": cfg_str(&v, "defaultPath", "/"),
                "trashEnabled": v.get("trashEnabled").and_then(|x| x.as_bool()).unwrap_or(true),
                "trashRetentionDays": v.get("trashRetentionDays").and_then(|x| x.as_i64()).unwrap_or(30),
                "timeoutSec": v.get("timeoutSec").and_then(|x| x.as_i64()).unwrap_or(120),
            })))
        }
        "workbench" => {
            let tasks = workbench_tasks(app);
            let overview = tasks.iter().map(|t| format!("{} {} {}",
                s_of(t, "id"), s_of(t, "lane"), s_of(t, "status"))).collect::<Vec<_>>().join("\n");
            Some((vec![
                field_extra("workbench_overview", "队列概览", "textarea", json!({"readonly": true})),
                field("workbench_action", "动作 pause:/resume:/cancel:/retry:/delete:<任务ID>", "string"),
            ], json!({"workbench_overview": overview, "workbench_action": "",
                      "workbench_tasks": tasks, "workbench_flood_wait": Value::Null})))
        }
        "loglevel" => {
            let level = std::fs::read_to_string(app.ctx.root.join(".loglevel"))
                .map(|s| s.trim().to_string()).unwrap_or_else(|_| "info".into());
            Some((vec![field_extra("level", "日志等级", "string", json!({"pickOptions": (["debug", "info", "warning", "error", "silent"].iter()
                    .map(|l| json!({"value": l, "label": l})).collect::<Vec<_>>())}))],
                json!({"level": level})))
        }
        "watchdog" => {
            let v = store.get("assets/watchdog/watchdog_config.json");
            Some((vec![
                field("enabled", "启用", "boolean"),
                field("email", "通知邮箱", "string"),
                field("ntfyTopic", "ntfy Topic", "string"),
                field_extra("testNotify", "发送测试通知", "action", json!({"actionLabel": "发送测试"})),
            ], json!({"enabled": b_of(&v, "enabled"), "email": s_of(&v, "email"),
                      "ntfyTopic": s_of(&v, "ntfyTopic")})))
        }
        "update" => {
            let path = std::env::var("HOME").map(|h| PathBuf::from(h).join(".musegram/auto_update.json"))
                .unwrap_or_else(|_| app.ctx.root.join("assets/panel/auto_update.json"));
            let v: Value = std::fs::read_to_string(&path).ok()
                .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}));
            Some((vec![
                field("version", "当前版本", "status"),
                field("autoEnabled", "自动更新", "boolean"),
            ], json!({"version": VERSION, "autoEnabled": b_of(&v, "autoEnabled")})))
        }
        "memory" => {
            let v = store.get("assets/health/reload/config.json");
            Some((vec![
                field("leakfixEnabled", "leakfix", "boolean"),
                field_extra("preset", "预设", "string", json!({"pickOptions": (["safe", "normal", "aggressive"].iter()
                        .map(|l| json!({"value": l, "label": l})).collect::<Vec<_>>())})),
                field("memoryThreshold", "内存阈值", "number"),
                field("rssThreshold", "RSS 阈值", "number"),
                field("runtimeGrowthThreshold", "运行时增长阈值", "number"),
                field("silentEnabled", "静默", "boolean"),
            ], json!({
                "leakfixEnabled": b_of(&v, "leakfixEnabled"),
                "preset": cfg_str(&v, "preset", "normal"),
                "memoryThreshold": v.get("memoryThreshold").cloned().unwrap_or(json!(0)),
                "rssThreshold": v.get("rssThreshold").cloned().unwrap_or(json!(0)),
                "runtimeGrowthThreshold": v.get("runtimeGrowthThreshold").cloned().unwrap_or(json!(0)),
                "silentEnabled": b_of(&v, "silentEnabled"),
            })))
        }
        "kitt" => {
            let v = store.get("assets/kitt/kitt_config.json");
            let tasks = v.get("tasks").cloned().unwrap_or(json!([]));
            Some((vec![
                field_extra("tasks", "任务", "textarea", json!({"readonly": true})),
                field("taskAction", "动作 on:/off:/rm:<任务ID>", "string"),
            ], json!({"tasks": serde_json::to_string_pretty(&tasks).unwrap_or_default(),
                      "taskAction": ""})))
        }
        "sendLog" => {
            let v = store.get("assets/panel/sendlog.json");
            let target = s_of(&v, "target");
            Some((vec![
                field("currentTarget", "当前目标", "status"),
                field_extra("target", "发送目标", "string",
                    json!({"pickOptions": [{"value": "me", "label": "收藏夹"}]})),
            ], json!({"currentTarget": if target.is_empty() { "收藏夹" } else { target },
                      "target": target})))
        }
        _ => {
            // 插件 adapter：值存 assets/<id>/panel_config.json，通用透传
            if app.registry.plugins.iter().any(|p| p.name() == id) {
                let v = store.get(&format!("assets/{id}/panel_config.json"));
                Some((vec![], if v.is_object() { v } else { json!({}) }))
            } else { None }
        }
    }
}

/// 服务端写入清洗（applyProviderValues）：脱敏占位丢弃、数值钳制、布尔/选择校验、字符串截断。
fn clean_patch(schema: &[Value], patch: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let obj = match patch.as_object() { Some(o) => o, None => return out };
    for (key, value) in obj {
        if value.as_str() == Some(MASK) { continue; }
        let f = schema.iter().find(|f| s_of(f, "key") == key);
        let ty = f.map(|f| s_of(f, "type")).unwrap_or("");
        let cleaned = match ty {
            "number" => {
                let n = value.as_f64().or_else(|| value.as_str().and_then(|s| s.parse().ok()));
                match n {
                    Some(n) => {
                        let min = f.and_then(|f| f.get("min")).and_then(|v| v.as_f64()).unwrap_or(-1e9);
                        let max = f.and_then(|f| f.get("max")).and_then(|v| v.as_f64()).unwrap_or(1e9);
                        let step = f.and_then(|f| f.get("step")).and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let mut n = n.clamp(min, max);
                        if step == 1.0 { n = n.round(); }
                        json!(n)
                    }
                    None => continue,
                }
            }
            "boolean" => json!(matches!(value, Value::Bool(true))
                || value.as_str() == Some("true") || value.as_i64() == Some(1)),
            "select" => {
                let options: Vec<String> = f.and_then(|f| f.get("options")).and_then(|o| o.as_array())
                    .map(|a| a.iter().map(|o| s_of(o, "value").to_string()).collect()).unwrap_or_default();
                let v = value.as_str().unwrap_or("");
                if options.iter().any(|o| o == v) { json!(v) }
                else if let Some(first) = options.first() { json!(first) } else { continue; }
            }
            "string" | "textarea" | "password" | "json" | "provider-list" | "prompt-map"
            | "tag-list" | "user-list" => {
                let s = match value { Value::String(s) => s.clone(), other => other.to_string() };
                let max = f.and_then(|f| f.get("maxLength")).and_then(|v| v.as_u64())
                    .unwrap_or(if ty == "textarea" || ty == "provider-list" { 20000 } else { 2000 }) as usize;
                json!(s.chars().take(max).collect::<String>())
            }
            "status" | "section" | "action" => continue,
            _ => value.clone(),
        };
        out.insert(key.clone(), cleaned);
    }
    out
}

async fn provider_apply(app: &App, id: &str, patch: Map<String, Value>) -> Result<Value, Response> {
    let store = &app.ctx.store;
    let get = |k: &str| patch.get(k).cloned();
    let mut extra = Map::new();
    match id {
        "builtin-plugins" => {
            let mut state = tpm_state(app);
            for (name, v) in &patch {
                if app.registry.plugins.iter().any(|p| p.name() == name && p.builtin()) {
                    state["plugins"][name] = json!({
                        "state": if v.as_bool().unwrap_or(false) { "enabled" } else { "disabled" },
                        "updatedAt": now_ms()});
                }
            }
            tpm_save(app, &state)?;
        }
        "panel" => {
            let mut cfg = panel_cfg(app);
            for key in ["enabled", "publicBaseUrl", "bindHost", "bindPort", "displayName"] {
                if let Some(v) = get(key) { cfg[key] = v; }
            }
            if let Some(t) = get("botToken").and_then(|v| v.as_str().map(|s| s.to_string())) {
                if !t.contains('•') { cfg["botToken"] = json!(t); }
            }
            save_panel_cfg(app, &cfg).map_err(|e| err(500, e.to_string()))?;
            extra.insert("__action_result".into(),
                json!("Panel 配置已保存（bindHost/bindPort 变更需重启进程生效）"));
        }
        "prefix" => {
            if let Some(v) = get("prefixes").and_then(|v| v.as_str().map(|s| s.to_string())) {
                let list: Vec<String> = v.split(|c: char| c.is_whitespace() || c == ',')
                    .map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                if list.is_empty() { return Err(err(400, "至少保留一个前缀")); }
                env_set(app, &[("MUSEGRAM_PREFIX", list.join(","))])
                    .map_err(|e| err(500, e.to_string()))?;
            }
        }
        "status" => {
            if let Some(v) = get("template") {
                store.update("assets/status/config.json", |c| { c["template"] = v; })
                    .map_err(|e| err(500, e.to_string()))?;
            }
        }
        "alias" => {
            if let Some(v) = get("entries").and_then(|v| v.as_str().map(|s| s.to_string())) {
                let parsed: Value = serde_json::from_str(&v)
                    .map_err(|e| err(400, format!("别名 JSON 不合法: {e}")))?;
                if !parsed.is_object() { return Err(err(400, "别名须为 JSON 对象")); }
                store.set("assets/panel/alias.json", json!({"entries": parsed}))
                    .map_err(|e| err(500, e.to_string()))?;
            }
        }
        "sudo" => {
            let mut cfg = store.get("assets/sudo/config.json");
            for key in ["users", "chats"] {
                if let Some(v) = get(key).and_then(|v| v.as_str().map(|s| s.to_string())) {
                    let parsed: Value = serde_json::from_str(&v)
                        .map_err(|e| err(400, format!("{key} JSON 不合法: {e}")))?;
                    cfg[key] = parsed;
                }
            }
            store.set("assets/sudo/config.json", cfg).map_err(|e| err(500, e.to_string()))?;
        }
        "env" => {
            let mut updates: Vec<(&str, String)> = vec![];
            if let Some(v) = get("MUSEGRAM_CMD_IGNORE_EDITED") {
                updates.push(("MUSEGRAM_CMD_IGNORE_EDITED",
                    if v.as_bool().unwrap_or(false) { "true".into() } else { "false".into() }));
            }
            if let Some(v) = get("NODE_ENV").and_then(|v| v.as_str().map(|s| s.to_string())) {
                updates.push(("NODE_ENV", v));
            }
            env_set(app, &updates).map_err(|e| err(500, e.to_string()))?;
            extra.insert("__action_result".into(), json!("已写入 .env，重启后生效"));
        }
        "tpm" => {
            let mut state = tpm_state(app);
            if get("clearCustomSource").and_then(|v| v.as_bool()).unwrap_or(false) {
                state["sources"] = json!([]);
            } else if let Some(url) = get("customSourceUrl")
                .and_then(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()) {
                let id = format!("custom-{}", &sha256_hex(url.as_bytes())[..8]);
                if let Some(arr) = state["sources"].as_array_mut() {
                    arr.retain(|s| s_of(s, "url") != url);
                    arr.push(json!({"id": id, "name": "", "url": url, "official": false,
                        "pluginCount": 0, "error": Value::Null, "warnings": []}));
                }
            }
            tpm_save(app, &state)?;
        }
        "openlist" => {
            let mut cfg = openlist_cfg(app);
            for (key, v) in &patch {
                if (key == "password" || key == "token") && v.as_str() == Some("") {
                    if let Value::Object(ref mut o) = cfg { o.remove(key); }
                } else { cfg[key] = v.clone(); }
            }
            store.set("assets/panel/openlist.json", cfg).map_err(|e| err(500, e.to_string()))?;
            chmod600(&app.ctx.root.join("assets/panel/openlist.jsonl"));
        }
        "workbench" => {
            if let Some(action) = get("workbench_action")
                .and_then(|v| v.as_str().map(|s| s.to_string())).filter(|s| !s.is_empty()) {
                let (verb, task_id) = action.split_once(':')
                    .ok_or_else(|| err(400, "workbench_action 格式应为 <动作>:<任务ID>"))?;
                let path = app.ctx.root.join("assets/workbench/queue.jsonl");
                let mut tasks: Vec<Value> = std::fs::read_to_string(&path).ok()
                    .and_then(|s| s.lines().last().and_then(|l| serde_json::from_str(l).ok()))
                    .unwrap_or_default();
                match verb {
                    "delete" => tasks.retain(|t| s_of(t, "id") != task_id),
                    "pause" | "resume" | "cancel" | "retry" => {
                        let next = match verb { "pause" => "paused", "cancel" => "cancelled", _ => "pending" };
                        let mut found = false;
                        for t in tasks.iter_mut() {
                            if s_of(t, "id") == task_id { t["status"] = json!(next); found = true; }
                        }
                        if !found { return Err(err(404, "任务不存在")); }
                    }
                    _ => return Err(err(400, "未知 workbench 动作")),
                }
                std::fs::write(&path, serde_json::to_string(&tasks).unwrap_or_default() + "\n")
                    .map_err(|e| err(500, e.to_string()))?;
                extra.insert("__action_result".into(), json!(format!("已执行 {action}")));
            }
        }
        "loglevel" => {
            if let Some(v) = get("level").and_then(|v| v.as_str().map(|s| s.to_string())) {
                if !["debug", "info", "warning", "error", "silent"].contains(&v.as_str()) {
                    return Err(err(400, "日志等级不合法"));
                }
                std::fs::write(app.ctx.root.join(".loglevel"), v + "\n")
                    .map_err(|e| err(500, e.to_string()))?;
            }
        }
        "watchdog" => {
            let mut cfg = store.get("assets/watchdog/watchdog_config.json");
            for key in ["enabled", "email", "ntfyTopic"] {
                if let Some(v) = get(key) { cfg[key] = v; }
            }
            // 设置邮箱/topic 即自动开启
            if patch.contains_key("email") || patch.contains_key("ntfyTopic") {
                cfg["enabled"] = json!(true);
            }
            store.set("assets/watchdog/watchdog_config.json", cfg.clone())
                .map_err(|e| err(500, e.to_string()))?;
            if patch.get("__action").and_then(|v| v.as_str()) == Some("testNotify") {
                let mut results = vec![];
                let topic = s_of(&cfg, "ntfyTopic");
                if !topic.is_empty() {
                    let r = app.ctx.http.post(format!("https://ntfy.sh/{topic}"))
                        .body("Musegram watchdog 测试通知").send().await;
                    results.push(if r.map(|r| r.status().is_success()).unwrap_or(false) {
                        "ntfy 已发送" } else { "ntfy 发送失败" });
                }
                let email = s_of(&cfg, "email");
                if !email.is_empty() {
                    let r = app.ctx.http.post(format!("https://formsubmit.co/ajax/{email}"))
                        .json(&json!({"subject": "Musegram watchdog 测试", "message": "测试通知"}))
                        .send().await;
                    results.push(if r.map(|r| r.status().is_success()).unwrap_or(false) {
                        "邮件已发送" } else { "邮件发送失败" });
                }
                extra.insert("__action_result".into(),
                    json!(if results.is_empty() { "未配置通知渠道".to_string() } else { results.join("；") }));
            }
        }
        "update" => {
            let path = std::env::var("HOME").map(|h| PathBuf::from(h).join(".musegram/auto_update.json"))
                .unwrap_or_else(|_| app.ctx.root.join("assets/panel/auto_update.json"));
            if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
            let mut cfg: Value = std::fs::read_to_string(&path).ok()
                .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}));
            if let Some(v) = get("autoEnabled") { cfg["autoEnabled"] = v; }
            std::fs::write(&path, cfg.to_string()).map_err(|e| err(500, e.to_string()))?;
        }
        "memory" => {
            let mut cfg = store.get("assets/health/reload/config.json");
            for (k, v) in &patch { cfg[k] = v.clone(); }
            store.set("assets/health/reload/config.json", cfg).map_err(|e| err(500, e.to_string()))?;
        }
        "kitt" => {
            if let Some(action) = get("taskAction")
                .and_then(|v| v.as_str().map(|s| s.to_string())).filter(|s| !s.is_empty()) {
                let (verb, task_id) = action.split_once(':')
                    .ok_or_else(|| err(400, "taskAction 格式应为 on:/off:/rm:<任务ID>"))?;
                let mut cfg = store.get("assets/kitt/kitt_config.json");
                if !cfg["tasks"].is_array() { cfg["tasks"] = json!([]); }
                match verb {
                    "rm" => if let Some(arr) = cfg["tasks"].as_array_mut() {
                        arr.retain(|t| s_of(t, "id") != task_id);
                    },
                    "on" | "off" => {
                        let mut found = false;
                        if let Some(arr) = cfg["tasks"].as_array_mut() {
                            for t in arr.iter_mut() {
                                if s_of(t, "id") == task_id { t["enabled"] = json!(verb == "on"); found = true; }
                            }
                        }
                        if !found { return Err(err(404, "任务不存在")); }
                    }
                    _ => return Err(err(400, "未知 kitt 动作")),
                }
                store.set("assets/kitt/kitt_config.json", cfg).map_err(|e| err(500, e.to_string()))?;
                extra.insert("__action_result".into(), json!(format!("已执行 {action}")));
            }
        }
        "sendLog" => {
            if let Some(v) = get("target") {
                store.set("assets/panel/sendlog.json", json!({"target": v}))
                    .map_err(|e| err(500, e.to_string()))?;
            }
        }
        _ => {
            // 插件 adapter 通用透传
            let rel = format!("assets/{id}/panel_config.json");
            let mut cfg = store.get(&rel);
            if !cfg.is_object() { cfg = json!({}); }
            for (k, v) in &patch { cfg[k] = v.clone(); }
            store.set(&rel, cfg).map_err(|e| err(500, e.to_string()))?;
        }
    }
    Ok(Value::Object(extra))
}

async fn settings_list(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let mut items: Vec<Value> = PROVIDERS.iter().filter(|p| provider_visible(&app, p.id))
        .map(|p| json!({"id": p.id, "title": p.title, "description": p.desc, "category": p.category}))
        .collect();
    for p in &app.registry.plugins {
        if !PROVIDERS.iter().any(|pr| pr.id.eq_ignore_ascii_case(p.name())) {
            items.push(json!({"id": p.name(), "title": p.name(),
                "description": p.desc(), "category": "插件配置"}));
        }
    }
    ok(json!({"items": items}))
}
fn provider_meta(app: &App, id: &str) -> Option<(String, String, String)> {
    if let Some(p) = PROVIDERS.iter().find(|p| p.id == id) {
        return Some((p.title.into(), p.desc.into(), p.category.into()));
    }
    app.registry.plugins.iter().find(|p| p.name() == id)
        .map(|p| (p.name().into(), p.desc().into(), "插件配置".into()))
}
async fn settings_get(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    if !provider_visible(&app, &id) { return err(404, "设置项不存在"); }
    match (provider_meta(&app, &id), provider_schema_values(&app, &id)) {
        (Some((title, desc, cat)), Some((schema, values))) => ok(json!({
            "id": id, "title": title, "description": desc, "category": cat,
            "schema": schema, "values": values,
        })),
        _ => err(404, "设置项不存在"),
    }
}
async fn settings_put(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>, bytes: Bytes) -> Response {
    let (cfg, _) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    if let Some(r) = fallback_guard(&cfg) { return r; }
    if !provider_visible(&app, &id) { return err(404, "设置项不存在"); }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let (schema, _) = match provider_schema_values(&app, &id) {
        Some(v) => v, None => return err(404, "设置项不存在"),
    };
    let mut patch = clean_patch(&schema, &body);
    // 动作约定键透传给 provider
    for key in ["__action", "__action_arg", "__action_confirm"] {
        if let Some(v) = body.get(key) { patch.insert(key.into(), v.clone()); }
    }
    match provider_apply(&app, &id, patch).await {
        Ok(extra) => {
            let (_, mut values) = provider_schema_values(&app, &id).unwrap_or((vec![], json!({})));
            if let (Value::Object(a), Value::Object(b)) = (&mut values, extra) {
                for (k, v) in b { a.insert(k, v); }
            }
            ok(json!({"ok": true, "values": values}))
        }
        Err(r) => r,
    }
}

// ---------- 管理员与 Panel 配置 ----------

async fn admins_get(State(app): State<App>, headers: HeaderMap) -> Response {
    let (cfg, _) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    ok(json!({"ownerId": app.ctx.me_id, "admins": admins_of(&cfg)}))
}
async fn admins_post(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    let (mut cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    if let Some(r) = fallback_guard(&cfg) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let uid = i_of(&body, "userId");
    if uid <= 0 { return err(400, "userId 须为正数"); }
    let mut admins = admins_of(&cfg);
    if !admins.iter().any(|a| i_of(a, "userId") == uid) {
        let mut entry = json!({"userId": uid, "addedAt": now_ms()});
        if let Some(note) = body.get("note").and_then(|v| v.as_str()) {
            if !note.is_empty() { entry["note"] = json!(note); }
        }
        admins.push(entry);
        cfg["admins"] = json!(admins);
        if let Err(e) = save_panel_cfg(&app, &cfg) { return err(500, e.to_string()); }
    }
    ok(json!({"admins": admins_of(&cfg)}))
}
async fn admins_delete(State(app): State<App>, headers: HeaderMap, Path(user_id): Path<i64>) -> Response {
    let (mut cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    if let Some(r) = fallback_guard(&cfg) { return r; }
    let admins: Vec<Value> = admins_of(&cfg).into_iter()
        .filter(|a| i_of(a, "userId") != user_id).collect();
    cfg["admins"] = json!(admins);
    if let Err(e) = save_panel_cfg(&app, &cfg) { return err(500, e.to_string()); }
    ok(json!({"admins": admins_of(&cfg)}))
}
fn config_view(cfg: &Value, full: bool) -> Value {
    let mut v = json!({
        "enabled": b_of(cfg, "enabled"),
        "botToken": mask_token(s_of(cfg, "botToken")),
        "publicBaseUrl": s_of(cfg, "publicBaseUrl"),
        "bindHost": cfg_str(cfg, "bindHost", "127.0.0.1"),
        "bindPort": cfg.get("bindPort").and_then(|x| x.as_i64()).unwrap_or(8787),
        "displayName": cfg_str(cfg, "displayName", "Musegram Panel"),
        "tunnelMode": cfg_str(cfg, "tunnelMode", "auto"),
        "tunnelUrl": s_of(cfg, "tunnelUrl"),
        "tunnelRunning": false,
        "tunnelCurrentUrl": s_of(cfg, "tunnelUrl"),
        "tunnelKind": cfg.get("tunnelKind").cloned().unwrap_or(Value::Null),
        "fallbackTunnelEnabled": b_of(cfg, "fallbackTunnelEnabled"),
    });
    if full {
        v["adminCount"] = json!(admins_of(cfg).len() + 1);
        v["updatedAt"] = json!(i_of(cfg, "updatedAt"));
    }
    v
}
async fn config_get(State(app): State<App>, headers: HeaderMap) -> Response {
    let (cfg, _) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    ok(config_view(&cfg, true))
}
async fn config_put(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    let (mut cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    // 备选隧道守卫：仅放行恰为 {fallbackTunnelEnabled:false}
    if fallback_active(&cfg) {
        let only_off = body.as_object().map(|o| o.len() == 1
            && o.get("fallbackTunnelEnabled").and_then(|v| v.as_bool()) == Some(false))
            .unwrap_or(false);
        if !only_off {
            return err(403, "备选隧道期间禁止此敏感操作，请先执行 .panel tunnel fallback off 关闭备选隧道");
        }
    }
    // 白名单（旧版无白名单可写任意字段，Rust 版收紧，见盘点 §3.7 注）
    for key in ["enabled", "publicBaseUrl", "bindHost", "bindPort", "displayName",
                "tunnelMode", "fallbackTunnelEnabled"] {
        if let Some(v) = body.get(key) { cfg[key] = v.clone(); }
    }
    if let Some(t) = body.get("botToken").and_then(|v| v.as_str()) {
        if !t.contains('•') { cfg["botToken"] = json!(t); }
    }
    if let Err(e) = save_panel_cfg(&app, &cfg) { return err(500, e.to_string()); }
    ok(config_view(&cfg, false))
}

// ---------- 插件工具（全部 Owner） ----------

fn tool_plugin_gate(app: &App, plugin: &str) -> Result<(), Response> {
    if app.registry.plugins.iter().any(|p| p.name() == plugin) { Ok(()) }
    else { Err(err(404, format!("插件 {plugin} 未安装"))) }
}
fn run_cmd_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}
async fn tools_speedtest_status(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "speedtest") { return r; }
    let local = app.ctx.root.join("assets/speedtest/speedtest");
    let (cli, version, system) = if local.exists() {
        (true, run_cmd_output(&local.display().to_string(), &["--version"])
            .map(|s| s.trim().to_string()).unwrap_or_default(), false)
    } else if let Some(v) = run_cmd_output("speedtest", &["--version"]) {
        (true, v.trim().to_string(), true)
    } else { (false, String::new(), false) };
    ok(json!({"cliInstalled": cli, "cliVersion": version, "systemCli": system}))
}
async fn tools_ssh_status(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "ssh") { return r; }
    let sshd_t = run_cmd_output("sshd", &["-T"]).unwrap_or_default();
    let get = |key: &str| sshd_t.lines()
        .find(|l| l.to_lowercase().starts_with(&format!("{key} ")))
        .map(|l| l.split_whitespace().nth(1).unwrap_or("").to_string()).unwrap_or_default();
    let service = ["ssh", "sshd"].iter()
        .find(|s| run_cmd_output("systemctl", &["is-active", s])
            .map(|o| o.trim() == "active").unwrap_or(false))
        .map(|s| s.to_string()).unwrap_or_default();
    let mut keys = vec![];
    if let Ok(home) = std::env::var("HOME") {
        let ak = PathBuf::from(&home).join(".ssh/authorized_keys");
        if let Ok(text) = std::fs::read_to_string(&ak) {
            for line in text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() >= 2 {
                    let fp = run_cmd_output("ssh-keygen", &["-lf", &ak.display().to_string()])
                        .unwrap_or_default();
                    keys.push(json!({"type": f[0], "comment": f.get(2).copied().unwrap_or(""),
                        "fingerprint": fp.lines().nth(keys.len())
                            .and_then(|l| l.split_whitespace().nth(1)).unwrap_or("")}));
                }
            }
        }
    }
    let banned = run_cmd_output("fail2ban-client", &["status", "sshd"])
        .and_then(|o| o.lines().find(|l| l.contains("Currently banned"))
            .and_then(|l| l.split(':').nth(1)).and_then(|n| n.trim().parse::<i64>().ok()))
        .unwrap_or(0);
    ok(json!({
        "service": service,
        "port": get("port").parse::<i64>().unwrap_or(22),
        "passwordAuth": get("passwordauthentication") == "yes",
        "pubkeyAuth": get("pubkeyauthentication") == "yes",
        "permitRootLogin": get("permitrootlogin"),
        "keys": keys, "bannedCount": banned,
    }))
}
async fn tools_ssh_passwd(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    let (cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    if let Some(r) = fallback_guard(&cfg) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "ssh") { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let password = s_of(&body, "password");
    if password.chars().count() < 8 || password.contains('\n') || password.contains(':') {
        return err(400, "密码至少 8 位且不能含换行或冒号");
    }
    let uid = std::fs::read_to_string("/proc/self/status").unwrap_or_default()
        .lines().find(|l| l.starts_with("Uid:"))
        .and_then(|l| l.split_whitespace().nth(1)).and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(1);
    if uid != 0 { return err(403, "仅 root 运行进程可改 root 密码"); }
    // chpasswd stdin 传密码，不进 argv/日志
    let child = std::process::Command::new("chpasswd")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null()).spawn();
    match child {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(format!("root:{password}\n").as_bytes());
            }
            match child.wait() {
                Ok(s) if s.success() => ok(json!({"ok": true})),
                _ => err(500, "chpasswd 执行失败"),
            }
        }
        Err(e) => err(500, format!("chpasswd 启动失败: {e}")),
    }
}
fn dir_size(path: &FsPath) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() { total += dir_size(&p); }
            else { total += e.metadata().map(|m| m.len()).unwrap_or(0); }
        }
    }
    total
}
async fn tools_sub_status(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "sub") { return r; }
    let probe = |port: u16| {
        let http = app.ctx.http.clone();
        async move {
            http.get(format!("http://127.0.0.1:{port}/")).timeout(Duration::from_secs(3))
                .send().await.map(|r| r.status().as_u16()).unwrap_or(0)
        }
    };
    let (frontend, backend) = tokio::join!(probe(3001), probe(3000));
    let docker = run_cmd_output("which", &["docker"]).map(|s| !s.trim().is_empty()).unwrap_or(false);
    let data_dir = app.ctx.root.join("sub-store-data");
    let mode = if frontend > 0 || backend > 0 { "node" } else if docker { "docker" } else { "none" };
    ok(json!({
        "mode": mode, "version": "", "frontend": frontend, "backend": backend,
        "autoupdate": false, "dataSize": dir_size(&data_dir),
        "dataExists": data_dir.exists(), "dockerInstalled": docker,
    }))
}
async fn tools_entities(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    let kind = q1(&query_pairs(&uri), "kind").unwrap_or_default();
    let cached = {
        let c = app.entities_cache.lock().unwrap();
        c.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60))
            .map(|(_, items)| items.clone())
    };
    let items = match cached {
        Some(v) => v,
        None => {
            let mut out = vec![];
            let mut dialogs = app.ctx.client.iter_dialogs();
            loop {
                match dialogs.next().await {
                    Ok(Some(d)) => {
                        let pid = d.peer_id();
                        let k = format!("{:?}", pid.kind()).to_lowercase();
                        out.push(json!({
                            "value": pid.bot_api_dialog_id(), "label": d.peer.name(),
                            "kind": k, "badge": k, "sub": "",
                        }));
                        if out.len() >= 500 { break; }
                    }
                    _ => break,
                }
            }
            *app.entities_cache.lock().unwrap() = Some((Instant::now(), out.clone()));
            out
        }
    };
    let filtered: Vec<Value> = if kind.is_empty() { items } else {
        items.into_iter().filter(|i| {
            let k = s_of(i, "kind");
            match kind.as_str() {
                "chats" => true,
                "groups" => k.contains("chat") || k.contains("channel"),
                "channels" => k.contains("channel"),
                "users" => k.contains("user"),
                _ => true,
            }
        }).collect()
    };
    ok(json!({"items": filtered}))
}
fn signed_result_url(cfg: &Value, id: &str) -> String {
    let exp = now_ms() + 30 * 60 * 1000;
    let sig = hex_encode(&hmac_sha256(s_of(cfg, "sessionSecret").as_bytes(),
        format!("result-file\n{id}\n{exp}").as_bytes()));
    format!("/api/tools/files/download?id={}&exp={exp}&sig={sig}",
        urlencoding::encode(id))
}
async fn tools_files_link(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    let (cfg, _) = match require(&app, &headers, true) { Ok(v) => v, Err(r) => return r };
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let id = s_of(&body, "id");
    match result_file_path(&app, id) {
        Some(p) => {
            let name = p.file_name().unwrap_or_default().to_string_lossy()
                .splitn(2, "__").nth(1).unwrap_or("file").to_string();
            ok(json!({"url": signed_result_url(&cfg, id), "name": name}))
        }
        None => err(404, "文件不存在"),
    }
}
async fn tools_files_delete(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    match result_file_path(&app, s_of(&body, "id")) {
        Some(p) => match std::fs::remove_file(&p) {
            Ok(()) => ok(json!({"ok": true})),
            Err(e) => err(500, e.to_string()),
        },
        None => err(404, "文件不存在"),
    }
}
async fn tools_files_download(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    let pairs = query_pairs(&uri);
    let id = q1(&pairs, "id").unwrap_or_default();
    let cfg = panel_cfg(&app);
    let signed_ok = (|| {
        let exp: i64 = q1(&pairs, "exp")?.parse().ok()?;
        let sig = q1(&pairs, "sig")?;
        if exp <= now_ms() { return None; }
        let expect = hex_encode(&hmac_sha256(s_of(&cfg, "sessionSecret").as_bytes(),
            format!("result-file\n{id}\n{exp}").as_bytes()));
        if ct_eq(expect.as_bytes(), sig.as_bytes()) { Some(()) } else { None }
    })().is_some();
    if !signed_ok && require(&app, &headers, true).is_err() {
        return err(404, "文件不存在或链接已过期");
    }
    match result_file_path(&app, &id).and_then(|p| std::fs::read(&p).ok().map(|b| (p, b))) {
        Some((p, bytes)) => {
            let name = p.file_name().unwrap_or_default().to_string_lossy()
                .splitn(2, "__").nth(1).unwrap_or("file").to_string();
            file_response(bytes, "application/octet-stream", Some(&name), None)
        }
        None => err(404, "文件不存在或链接已过期"),
    }
}
async fn tools_run(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let command = s_of(&body, "command").to_string();
    if !["speedtest", "st", "ssh", "sub"].contains(&command.as_str()) {
        return err(400, "命令不在工具白名单内");
    }
    let plugin_name = if command == "st" { "speedtest" } else { &command };
    if let Err(r) = tool_plugin_gate(&app, plugin_name) { return r; }
    let args = s_of(&body, "args").to_string();
    if args.chars().count() > 500 || args.contains('\n') { return err(400, "args 过长或含换行"); }
    match run_command(&app, &command, &args).await { Ok(v) => ok(v), Err(r) => r }
}
fn file_response(bytes: Vec<u8>, mime: &str, download_name: Option<&str>,
                 extra: Option<Vec<(&str, String)>>) -> Response {
    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(mime) { h.insert(header::CONTENT_TYPE, v); }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    if let Some(name) = download_name {
        let disp = format!("attachment; filename*=UTF-8''{}", urlencoding::encode(name));
        if let Ok(v) = HeaderValue::from_str(&disp) { h.insert(header::CONTENT_DISPOSITION, v); }
    }
    if let Some(extra) = extra {
        for (k, v) in extra {
            if let (Ok(name), Ok(val)) = (k.parse::<header::HeaderName>(), HeaderValue::from_str(&v)) {
                h.insert(name, val);
            }
        }
    }
    resp
}

// ---------- OpenList（代理上游 API，本机直连读 token） ----------

fn openlist_cfg(app: &App) -> Value {
    let v = app.ctx.store.get("assets/panel/openlist.json");
    if v.is_object() { v } else { json!({}) }
}
fn normalize_ol_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." { continue; }
        parts.push(seg);
    }
    let joined = format!("/{}", parts.join("/"));
    joined.chars().take(500).collect()
}
fn ol_parent(path: &str) -> String {
    let p = normalize_ol_path(path);
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => p[..i].to_string(),
    }
}
fn ol_basename(path: &str) -> String {
    normalize_ol_path(path).rsplit('/').next().unwrap_or("").to_string()
}
fn ol_join(dir: &str, name: &str) -> String {
    let d = normalize_ol_path(dir);
    if d == "/" { format!("/{name}") } else { format!("{d}/{name}") }
}

struct OlClient { base: String, token: String, mode: &'static str, timeout: Duration }

/// 本机直连探测：候选数据目录读 config.json（端口/表前缀）+ sqlite setting_items 的 token。
/// sqlite 读取走系统 sqlite3 CLI（无 rusqlite 依赖时的实现，见报告）。
fn ol_local_probe(app: &App) -> Option<(String, String)> {
    let mut candidates: Vec<PathBuf> = vec![];
    for var in ["MUSEGRAM_OPENLIST_DATA_DIR", "OPENLIST_DATA_DIR"] {
        if let Ok(v) = std::env::var(var) { candidates.push(PathBuf::from(v)); }
    }
    for p in ["/opt/openlist/data", "/usr/local/openlist/data", "/etc/openlist/data",
              "/opt/alist/data", "/root/openlist/data"] {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(home) = std::env::var("HOME") { candidates.push(PathBuf::from(home).join("openlist/data")); }
    candidates.push(app.ctx.root.join("openlist/data"));
    for dir in candidates {
        let cfg_text = match std::fs::read_to_string(dir.join("config.json")) {
            Ok(t) => t, Err(_) => continue,
        };
        let cfg: Value = match serde_json::from_str(&cfg_text) { Ok(v) => v, Err(_) => continue };
        if s_of(&cfg["database"], "type") != "sqlite3" && !s_of(&cfg["database"], "type").is_empty() {
            continue;
        }
        let port = cfg["scheme"].get("http_port").and_then(|v| v.as_i64()).unwrap_or(5244);
        let prefix = cfg_str(&cfg["database"], "table_prefix", "x_");
        let db_file = cfg_str(&cfg["database"], "db_file", "data.db");
        let db_path = if FsPath::new(&db_file).is_absolute() { PathBuf::from(&db_file) }
            else { dir.join(&db_file) };
        if !db_path.exists() { continue; }
        // 表名来自本地 config 的 table_prefix，限定字符集防注入
        if !prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { continue; }
        let sql = format!("SELECT value FROM {prefix}setting_items WHERE key='token' LIMIT 1;");
        let token = run_cmd_output("sqlite3",
            &["-readonly", "-noheader", "-list", &db_path.display().to_string(), &sql])
            .map(|s| s.trim().to_string()).unwrap_or_default();
        if token.is_empty() { continue; }
        return Some((format!("http://127.0.0.1:{port}"), token));
    }
    None
}

async fn ol_resolve(app: &App, force_relogin: bool) -> Result<OlClient, Response> {
    let cfg = openlist_cfg(app);
    let mode = cfg_str(&cfg, "connectionMode", "auto");
    let timeout = Duration::from_secs(
        cfg.get("timeoutSec").and_then(|v| v.as_i64()).unwrap_or(120).clamp(5, 3600) as u64);
    if mode != "manual" {
        if let Some((base, token)) = ol_local_probe(app) {
            // /ping 回 pong 才算数
            let ping = app.ctx.http.get(format!("{base}/ping"))
                .timeout(Duration::from_secs(3)).send().await;
            if let Ok(r) = ping {
                if r.text().await.map(|t| t.trim() == "pong").unwrap_or(false) {
                    return Ok(OlClient { base, token, mode: "local", timeout });
                }
            }
        }
        if mode == "local" {
            return Err(err(502, "本机 OpenList 探测失败（未找到数据目录或 /ping 无响应）"));
        }
    }
    // 手动模式：Token 优先，否则账密登录（缓存 10 分钟）
    let base = s_of(&cfg, "baseUrl").trim_end_matches('/').to_string();
    if base.is_empty() { return Err(err(503, "未配置 OpenList（本机探测失败且无手动地址）")); }
    let token = s_of(&cfg, "token");
    if !token.is_empty() {
        return Ok(OlClient { base, token: token.to_string(), mode: "token", timeout });
    }
    let (username, password) = (s_of(&cfg, "username"), s_of(&cfg, "password"));
    if username.is_empty() || password.is_empty() {
        return Err(err(503, "未配置 OpenList Token 或账密"));
    }
    let cache_key = sha256_hex(format!("{base}\n{username}\n{password}").as_bytes());
    if !force_relogin {
        let cache = app.ol_login_cache.lock().unwrap();
        if let Some((t, exp)) = cache.get(&cache_key) {
            if *exp > now_ms() {
                return Ok(OlClient { base, token: t.clone(), mode: "password", timeout });
            }
        }
    }
    let resp = app.ctx.http.post(format!("{base}/api/auth/login"))
        .json(&json!({"username": username, "password": password}))
        .timeout(timeout).send().await
        .map_err(|e| err(502, format!("OpenList 登录失败: {e}")))?;
    let body: Value = resp.json().await.map_err(|e| err(502, format!("OpenList 登录响应异常: {e}")))?;
    let token = s_of(&body["data"], "token").to_string();
    if token.is_empty() {
        return Err(err(502, format!("OpenList 登录失败: {}", s_of(&body, "message"))));
    }
    app.ol_login_cache.lock().unwrap()
        .insert(cache_key, (token.clone(), now_ms() + 10 * 60 * 1000));
    Ok(OlClient { base, token, mode: "password", timeout })
}

/// 上游 JSON API 调用；401 时重读 token/重新登录重试一次。
async fn ol_api(app: &App, path: &str, body: Value) -> Result<Value, Response> {
    for attempt in 0..2 {
        let client = ol_resolve(app, attempt > 0).await?;
        let resp = app.ctx.http.post(format!("{}{path}", client.base))
            .header(header::AUTHORIZATION, &client.token)
            .json(&body).timeout(client.timeout).send().await
            .map_err(|e| err(502, format!("OpenList 请求失败: {e}")))?;
        if resp.status() == StatusCode::UNAUTHORIZED && attempt == 0 { continue; }
        let v: Value = resp.json().await
            .map_err(|e| err(502, format!("OpenList 响应异常: {e}")))?;
        let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
        if code == 401 && attempt == 0 { continue; }
        if code != 200 {
            return Err(err(502, format!("OpenList: {}", s_of(&v, "message"))));
        }
        return Ok(v.get("data").cloned().unwrap_or(Value::Null));
    }
    Err(err(502, "OpenList 鉴权失败"))
}
async fn ol_me(app: &App) -> Result<(OlClient, Value), Response> {
    let client = ol_resolve(app, false).await?;
    let resp = app.ctx.http.get(format!("{}/api/me", client.base))
        .header(header::AUTHORIZATION, &client.token)
        .timeout(client.timeout).send().await
        .map_err(|e| err(502, format!("OpenList 请求失败: {e}")))?;
    let v: Value = resp.json().await.map_err(|e| err(502, e.to_string()))?;
    if v.get("code").and_then(|c| c.as_i64()) != Some(200) {
        return Err(err(502, format!("OpenList: {}", s_of(&v, "message"))));
    }
    Ok((client, v.get("data").cloned().unwrap_or(Value::Null)))
}
fn ol_entry(parent: &str, item: &Value) -> Value {
    let name = s_of(item, "name").to_string();
    let mut e = json!({
        "name": name, "path": ol_join(parent, &name),
        "isDir": b_of(item, "is_dir"), "size": i_of(item, "size"),
        "modified": s_of(item, "modified"),
    });
    if let Some(thumb) = item.get("thumb").and_then(|v| v.as_str()) {
        if !thumb.is_empty() { e["thumb"] = json!(thumb); }
    }
    e
}
async fn ol_list(app: &App, path: &str, page: i64, per_page: i64, refresh: bool)
    -> Result<(Vec<Value>, i64), Response> {
    let data = ol_api(app, "/api/fs/list", json!({
        "path": path, "password": "", "page": page, "per_page": per_page, "refresh": refresh,
    })).await?;
    let content = data.get("content").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let total = data.get("total").and_then(|v| v.as_i64()).unwrap_or(content.len() as i64);
    Ok((content.iter().map(|i| ol_entry(path, i)).collect(), total))
}
fn ol_default_path(app: &App) -> String {
    normalize_ol_path(&cfg_str(&openlist_cfg(app), "defaultPath", "/"))
}
fn ol_sign(cfg: &Value, purpose: &str, paths: &[String], exp: i64) -> String {
    let msg = format!("openlist-{purpose}\n{}\n{exp}", paths.join("\n"));
    hex_encode(&hmac_sha256(s_of(cfg, "sessionSecret").as_bytes(), msg.as_bytes()))
}
fn ol_signed_url(cfg: &Value, purpose: &str, paths: &[String]) -> String {
    let exp = now_ms() + 30 * 60 * 1000;
    let sig = ol_sign(cfg, purpose, paths, exp);
    let qs = paths.iter().map(|p| format!("path={}", urlencoding::encode(p)))
        .collect::<Vec<_>>().join("&");
    format!("/api/openlist/{purpose}?{qs}&exp={exp}&sig={sig}")
}
/// 签名或管理员 session 二选一。
fn ol_gate(app: &App, headers: &HeaderMap, purpose: &str, paths: &[String], pairs: &[(String, String)])
    -> Result<(), Response> {
    let cfg = panel_cfg(app);
    if let (Some(exp), Some(sig)) = (q1(pairs, "exp"), q1(pairs, "sig")) {
        if let Ok(exp) = exp.parse::<i64>() {
            if exp > now_ms() && ct_eq(ol_sign(&cfg, purpose, paths, exp).as_bytes(), sig.as_bytes()) {
                return Ok(());
            }
        }
    }
    require(app, headers, false).map(|_| ())
}

async fn openlist_test(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    if let Err(r) = body_obj(&bytes, JSON_LIMIT) { return r; }
    match ol_me(&app).await {
        Ok((client, me)) => {
            let default_path = ol_default_path(&app);
            let list_ok = ol_list(&app, &default_path, 1, 1, false).await.is_ok();
            ok(json!({
                "ok": list_ok,
                "message": if list_ok { "连接正常" } else { "默认路径不可列" },
                "username": s_of(&me, "username"),
                "defaultPath": default_path, "authMode": client.mode,
            }))
        }
        Err(r) => r,
    }
}
async fn openlist_dirs(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let path = q1(&query_pairs(&uri), "path")
        .map(|p| normalize_ol_path(&p)).unwrap_or_else(|| ol_default_path(&app));
    match ol_list(&app, &path, 1, 500, false).await {
        Ok((entries, _)) => {
            let dirs: Vec<Value> = entries.iter().filter(|e| b_of(e, "isDir"))
                .map(|e| json!({"name": s_of(e, "name"), "path": s_of(e, "path")})).collect();
            ok(json!({"path": path, "parent": ol_parent(&path), "dirs": dirs}))
        }
        Err(r) => r,
    }
}
async fn openlist_list(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let pairs = query_pairs(&uri);
    let path = q1(&pairs, "path").map(|p| normalize_ol_path(&p))
        .unwrap_or_else(|| ol_default_path(&app));
    let page: i64 = q1(&pairs, "page").and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    let per_page: i64 = q1(&pairs, "per_page").and_then(|v| v.parse().ok())
        .unwrap_or(200).clamp(1, 500);
    let refresh = q1(&pairs, "refresh").as_deref() == Some("1");
    match ol_list(&app, &path, page, per_page, refresh).await {
        Ok((entries, total)) => ok(json!({
            "path": path, "parent": ol_parent(&path), "entries": entries,
            "total": total, "page": page, "perPage": per_page,
        })),
        Err(r) => r,
    }
}
async fn openlist_get(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    let (cfg, _) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    let path = q1(&query_pairs(&uri), "path").map(|p| normalize_ol_path(&p))
        .unwrap_or_else(|| ol_default_path(&app));
    match ol_api(&app, "/api/fs/get", json!({"path": path, "password": ""})).await {
        Ok(data) => {
            let is_dir = b_of(&data, "is_dir");
            let entry = json!({"name": s_of(&data, "name"), "path": path, "isDir": is_dir,
                "size": i_of(&data, "size"), "modified": s_of(&data, "modified")});
            ok(json!({
                "entry": entry, "parent": ol_parent(&path),
                "previewUrl": if is_dir { Value::Null }
                    else { json!(ol_signed_url(&cfg, "preview", std::slice::from_ref(&path))) },
                "downloadUrl": ol_signed_url(&cfg, "download", std::slice::from_ref(&path)),
                "downloadName": ol_basename(&path),
            }))
        }
        Err(r) => r,
    }
}
async fn openlist_download_link(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    let (cfg, _) = match require(&app, &headers, false) { Ok(v) => v, Err(r) => return r };
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let paths: Vec<String> = body.get("paths").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(normalize_ol_path)).collect())
        .unwrap_or_default();
    if paths.is_empty() || paths.len() > 200 { return err(400, "paths 须为 1-200 项"); }
    if paths.iter().any(|p| p == "/" || p.contains(".musegram-trash")) {
        return err(400, "禁止下载根目录或回收站内文件");
    }
    let packed = paths.len() > 1;
    let name = if packed { "archive.zip".to_string() } else { ol_basename(&paths[0]) };
    ok(json!({
        "url": format!("{}{}", s_of(&cfg, "publicBaseUrl"), ol_signed_url(&cfg, "download", &paths)),
        "name": name, "count": paths.len(), "packed": packed,
    }))
}
async fn openlist_search(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let pairs = query_pairs(&uri);
    let parent = q1(&pairs, "parent").map(|p| normalize_ol_path(&p))
        .unwrap_or_else(|| ol_default_path(&app));
    let keyword = q1(&pairs, "keyword").unwrap_or_default();
    let scope: i64 = q1(&pairs, "scope").and_then(|v| v.parse().ok()).unwrap_or(0);
    let page: i64 = q1(&pairs, "page").and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    let per_page: i64 = q1(&pairs, "per_page").and_then(|v| v.parse().ok())
        .unwrap_or(200).clamp(1, 500);
    let upstream = ol_api(&app, "/api/fs/search", json!({
        "parent": parent, "keywords": keyword, "scope": scope,
        "page": page, "per_page": per_page,
    })).await;
    match upstream {
        Ok(data) => {
            let content = data.get("content").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let entries: Vec<Value> = content.iter().map(|i| {
                let p = normalize_ol_path(s_of(i, "parent"));
                ol_entry(&p, i)
            }).collect();
            let total = data.get("total").and_then(|v| v.as_i64()).unwrap_or(entries.len() as i64);
            ok(json!({"parent": parent, "keyword": keyword, "entries": entries,
                      "total": total, "page": page, "perPage": per_page}))
        }
        Err(_) => {
            // 上游无搜索索引：有界递归列目录回退（≤200 目录、深 ≤6）
            let kw = keyword.to_lowercase();
            let mut found: Vec<Value> = Vec::new();
            let mut stack: Vec<(String, usize)> = vec![(parent.clone(), 0)];
            let mut visited = 0usize;
            while let Some((dir, depth)) = stack.pop() {
                if visited >= 200 { break; }
                visited += 1;
                if let Ok((entries, _)) = ol_list(&app, &dir, 1, 500, false).await {
                    for e in entries {
                        if s_of(&e, "name").to_lowercase().contains(&kw) { found.push(e.clone()); }
                        if b_of(&e, "isDir") && depth < 6 {
                            stack.push((s_of(&e, "path").to_string(), depth + 1));
                        }
                    }
                }
            }
            let total = found.len() as i64;
            let start = ((page - 1) * per_page) as usize;
            let entries: Vec<Value> = found.into_iter().skip(start).take(per_page as usize).collect();
            ok(json!({"parent": parent, "keyword": keyword, "entries": entries,
                      "total": total, "page": page, "perPage": per_page}))
        }
    }
}
fn valid_segment(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && name != "." && name != ".."
        && name != ".musegram-trash"
}
async fn openlist_mkdir(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let name = s_of(&body, "name");
    if !valid_segment(name) { return err(400, "目录名不合法"); }
    let full = ol_join(&normalize_ol_path(s_of(&body, "path")), name);
    match ol_api(&app, "/api/fs/mkdir", json!({"path": full})).await {
        Ok(_) => ok(json!({"ok": true, "path": full})),
        Err(r) => r,
    }
}
async fn openlist_rename(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let path = normalize_ol_path(s_of(&body, "path"));
    let name = s_of(&body, "name");
    if path == "/" || path.contains(".musegram-trash") { return err(400, "禁止重命名根目录或回收站内文件"); }
    if !valid_segment(name) { return err(400, "新名称不合法"); }
    match ol_api(&app, "/api/fs/rename", json!({"name": name, "path": path})).await {
        Ok(_) => ok(json!({"ok": true, "path": ol_join(&ol_parent(&path), name), "name": name})),
        Err(r) => r,
    }
}
async fn openlist_move_copy(app: &App, headers: &HeaderMap, bytes: &Bytes, copy: bool) -> Response {
    if let Err(r) = require(app, headers, false) { return r; }
    let body = match body_obj(bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let src = normalize_ol_path(s_of(&body, "srcDir"));
    let dst = normalize_ol_path(s_of(&body, "dstDir"));
    let names: Vec<String> = body.get("names").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    if names.is_empty() || names.len() > 100 { return err(400, "names 须为 1-100 项"); }
    if names.iter().any(|n| !valid_segment(n)) { return err(400, "文件名不合法"); }
    // 预检：源存在、不移入自身子树、目标无同名，任一冲突整批不动
    let (src_entries, _) = match ol_list(app, &src, 1, 500, false).await {
        Ok(v) => v, Err(r) => return r,
    };
    let (dst_entries, _) = match ol_list(app, &dst, 1, 500, false).await {
        Ok(v) => v, Err(r) => return r,
    };
    for name in &names {
        if !src_entries.iter().any(|e| s_of(e, "name") == name) {
            return err(404, format!("源文件不存在: {name}"));
        }
        if dst_entries.iter().any(|e| s_of(e, "name") == name) {
            return err(409, format!("目标已存在同名文件: {name}"));
        }
        let full = ol_join(&src, name);
        if dst == full || dst.starts_with(&format!("{full}/")) {
            return err(400, "不能移入自身子树");
        }
    }
    let endpoint = if copy { "/api/fs/copy" } else { "/api/fs/move" };
    match ol_api(app, endpoint, json!({"src_dir": src, "dst_dir": dst, "names": names})).await {
        Ok(_) => ok(json!({"ok": true, "srcDir": src, "dstDir": dst, "names": names})),
        Err(r) => r,
    }
}
async fn openlist_move(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    openlist_move_copy(&app, &headers, &bytes, false).await
}
async fn openlist_copy(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    openlist_move_copy(&app, &headers, &bytes, true).await
}

// ----- OpenList 回收站 -----
const TRASH_FILE: &str = "assets/panel/openlist-trash.json";
fn trash_entries(app: &App) -> Vec<Value> {
    app.ctx.store.get(TRASH_FILE).get("entries").and_then(|v| v.as_array())
        .cloned().unwrap_or_default()
}
fn trash_save(app: &App, entries: &[Value]) {
    let _ = app.ctx.store.set(TRASH_FILE, json!({"entries": entries}));
    chmod600(&app.ctx.root.join("assets/panel/openlist-trash.jsonl"));
}
fn trash_cfg(app: &App) -> (bool, i64) {
    let cfg = openlist_cfg(app);
    (cfg.get("trashEnabled").and_then(|v| v.as_bool()).unwrap_or(true),
     cfg.get("trashRetentionDays").and_then(|v| v.as_i64()).unwrap_or(30).clamp(1, 365))
}
fn trash_dir_for(path: &str) -> String {
    let p = normalize_ol_path(path);
    let mount = p.split('/').nth(1).unwrap_or("");
    if mount.is_empty() { "/.musegram-trash".into() } else { format!("/{mount}/.musegram-trash") }
}
async fn trash_purge_entry(app: &App, entry: &Value) -> bool {
    let trash_path = s_of(entry, "trashPath");
    ol_api(app, "/api/fs/remove", json!({
        "dir": ol_parent(trash_path), "names": [ol_basename(trash_path)],
    })).await.is_ok()
}
async fn trash_cleanup_expired(app: &App) {
    let mut entries = trash_entries(app);
    let now = now_ms();
    let mut keep = Vec::new();
    for e in entries.drain(..) {
        if i_of(&e, "expiresAt") > 0 && i_of(&e, "expiresAt") <= now {
            let _ = trash_purge_entry(app, &e).await; // 文件已不存在也直接丢弃记录
        } else { keep.push(e); }
    }
    trash_save(app, &keep);
}

async fn openlist_remove(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let dir = normalize_ol_path(s_of(&body, "dir"));
    let names: Vec<String> = body.get("names").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    if names.is_empty() || names.len() > 100 { return err(400, "names 须为 1-100 项"); }
    if dir.contains(".musegram-trash") { return err(400, "回收站内文件请用回收站接口处理"); }
    let (trash_enabled, retention) = trash_cfg(&app);
    let (mut trashed, mut removed, mut failed) = (vec![], vec![], vec![]);
    let (src_entries, _) = ol_list(&app, &dir, 1, 500, false).await.unwrap_or_default();
    for name in &names {
        if !valid_segment(name) {
            failed.push(json!({"name": name, "error": "文件名不合法"}));
            continue;
        }
        let full = ol_join(&dir, name);
        if !trash_enabled {
            match ol_api(&app, "/api/fs/remove", json!({"dir": dir, "names": [name]})).await {
                Ok(_) => removed.push(json!(name)),
                Err(_) => failed.push(json!({"name": name, "error": "删除失败"})),
            }
            continue;
        }
        let trash_dir = trash_dir_for(&full);
        let _ = ol_api(&app, "/api/fs/mkdir", json!({"path": trash_dir})).await;
        // 同名冲突时加时间戳后缀
        let (existing, _) = ol_list(&app, &trash_dir, 1, 500, false).await.unwrap_or_default();
        let mut trash_name = name.clone();
        if existing.iter().any(|e| s_of(e, "name") == name) {
            trash_name = format!("{name}.{}", now_ms());
        }
        let moved = ol_api(&app, "/api/fs/move",
            json!({"src_dir": dir, "dst_dir": trash_dir, "names": [name]})).await;
        match moved {
            Ok(_) => {
                if trash_name != *name {
                    let _ = ol_api(&app, "/api/fs/rename",
                        json!({"name": trash_name, "path": ol_join(&trash_dir, name)})).await;
                }
                let meta = src_entries.iter().find(|e| s_of(e, "name") == name);
                let mut entries = trash_entries(&app);
                entries.push(json!({
                    "id": uuid::Uuid::new_v4().to_string(), "name": name,
                    "originalPath": full, "trashPath": ol_join(&trash_dir, &trash_name),
                    "isDir": meta.map(|m| b_of(m, "isDir")).unwrap_or(false),
                    "size": meta.map(|m| i_of(m, "size")).unwrap_or(0),
                    "deletedAt": now_ms(),
                    "expiresAt": now_ms() + retention * 24 * 3600 * 1000,
                }));
                trash_save(&app, &entries);
                trashed.push(json!(name));
            }
            Err(_) => failed.push(json!({"name": name, "error": "移入回收站失败"})),
        }
    }
    ok(json!({"ok": failed.is_empty(), "trashed": trashed, "removed": removed,
              "failed": failed, "trashEnabled": trash_enabled,
              "trashRetentionDays": retention}))
}
async fn openlist_trash_list(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    trash_cleanup_expired(&app).await;
    let (enabled, retention) = trash_cfg(&app);
    let now = now_ms();
    let entries: Vec<Value> = trash_entries(&app).into_iter().map(|mut e| {
        e["remainingDays"] = json!(((i_of(&e, "expiresAt") - now).max(0) as f64
            / (24.0 * 3600.0 * 1000.0)).ceil() as i64);
        e
    }).collect();
    ok(json!({"entries": entries, "total": entries.len(),
              "trashEnabled": enabled, "trashRetentionDays": retention}))
}
async fn openlist_trash_restore(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let id = s_of(&body, "id").to_string();
    let entries = trash_entries(&app);
    let entry = match entries.iter().find(|e| s_of(e, "id") == id) {
        Some(e) => e.clone(), None => return err(404, "回收站条目不存在"),
    };
    let original = s_of(&entry, "originalPath").to_string();
    let parent = ol_parent(&original);
    // 原目录不存在则逐级重建
    let mut cur = String::new();
    for seg in parent.split('/').filter(|s| !s.is_empty()) {
        cur = format!("{cur}/{seg}");
        let _ = ol_api(&app, "/api/fs/mkdir", json!({"path": cur})).await;
    }
    let trash_path = s_of(&entry, "trashPath").to_string();
    let trash_name = ol_basename(&trash_path);
    let name = s_of(&entry, "name").to_string();
    let (existing, _) = ol_list(&app, &parent, 1, 500, false).await.unwrap_or_default();
    let conflict = existing.iter().any(|e| s_of(e, "name") == name);
    if let Err(r) = ol_api(&app, "/api/fs/move", json!({
        "src_dir": ol_parent(&trash_path), "dst_dir": parent, "names": [trash_name],
    })).await { return r; }
    let mut final_name = name.clone();
    let mut renamed = false;
    if trash_name != name || conflict {
        final_name = if conflict { format!("{name}.{}", now_ms()) } else { name.clone() };
        renamed = conflict;
        let _ = ol_api(&app, "/api/fs/rename",
            json!({"name": final_name, "path": ol_join(&parent, &trash_name)})).await;
    }
    let keep: Vec<Value> = entries.into_iter().filter(|e| s_of(e, "id") != id).collect();
    trash_save(&app, &keep);
    ok(json!({"ok": true, "path": ol_join(&parent, &final_name),
              "name": final_name, "renamed": renamed}))
}
async fn openlist_trash_purge(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    let id = s_of(&body, "id").to_string();
    let entries = trash_entries(&app);
    let entry = match entries.iter().find(|e| s_of(e, "id") == id) {
        Some(e) => e.clone(), None => return err(404, "回收站条目不存在"),
    };
    trash_purge_entry(&app, &entry).await;
    let keep: Vec<Value> = entries.into_iter().filter(|e| s_of(e, "id") != id).collect();
    trash_save(&app, &keep);
    ok(json!({"ok": true}))
}
async fn openlist_trash_empty(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    if let Err(r) = body_obj(&bytes, JSON_LIMIT) { return r; }
    let entries = trash_entries(&app);
    let (mut purged, mut failed) = (0, vec![]);
    for e in &entries {
        if trash_purge_entry(&app, e).await { purged += 1; }
        else { failed.push(json!(s_of(e, "id"))); }
    }
    trash_save(&app, &[]);
    ok(json!({"ok": failed.is_empty(), "purged": purged, "failed": failed}))
}

// ----- OpenList 上传 / 预览 / 下载 -----
async fn openlist_upload(State(app): State<App>, headers: HeaderMap, uri: Uri, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    if !headers.contains_key(header::CONTENT_LENGTH) {
        return err(411, "缺少 Content-Length");
    }
    let pairs = query_pairs(&uri);
    let dir = q1(&pairs, "dir").map(|p| normalize_ol_path(&p))
        .unwrap_or_else(|| ol_default_path(&app));
    let name = q1(&pairs, "name").unwrap_or_default();
    if !valid_segment(&name) { return err(400, "文件名不合法"); }
    let full = ol_join(&dir, &name);
    // 上传前预检刷新 token（流已消费不可重试）；注：当前为整包缓冲转发，
    // reqwest 启用 stream feature 后可改真流式，见报告。
    let client = match ol_resolve(&app, false).await { Ok(c) => c, Err(r) => return r };
    let _ = ol_me(&app).await;
    let size = bytes.len();
    let resp = app.ctx.http.put(format!("{}/api/fs/put", client.base))
        .header(header::AUTHORIZATION, &client.token)
        .header("File-Path", urlencoding::encode(&full).into_owned())
        .header("As-Task", "false")
        .body(bytes.to_vec()).send().await;
    match resp {
        Ok(r) => {
            let v: Value = r.json().await.unwrap_or(json!({}));
            if v.get("code").and_then(|c| c.as_i64()) == Some(200) {
                ok(json!({"ok": true, "path": full, "size": size}))
            } else {
                err(502, format!("OpenList 上传失败: {}", s_of(&v, "message")))
            }
        }
        Err(e) => err(502, format!("OpenList 上传失败: {e}")),
    }
}
fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "html" => "text/html; charset=utf-8", "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8", "json" => "application/json",
        "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "gif" => "image/gif",
        "webp" => "image/webp", "svg" => "image/svg+xml", "ico" => "image/x-icon",
        "woff2" => "font/woff2", "pdf" => "application/pdf",
        "mp4" => "video/mp4", "webm" => "video/webm", "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg", "ogg" => "audio/ogg", "wav" => "audio/wav",
        "flac" => "audio/flac", "txt" | "md" | "log" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
/// 取上游文件字节：fs/get 的 raw_url 优先，无则拼 /d<逐段编码>。透传 Range。
async fn ol_fetch_file(app: &App, path: &str, range: Option<&str>)
    -> Result<(StatusCode, Vec<u8>, Option<String>), Response> {
    let data = ol_api(app, "/api/fs/get", json!({"path": path, "password": ""})).await?;
    if b_of(&data, "is_dir") { return Err(err(400, "目录不可直接下载/预览")); }
    let client = ol_resolve(app, false).await?;
    let raw = s_of(&data, "raw_url");
    let url = if !raw.is_empty() {
        if raw.starts_with("http") { raw.to_string() } else { format!("{}{raw}", client.base) }
    } else {
        let encoded = path.split('/').map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>().join("/");
        format!("{}/d{encoded}", client.base)
    };
    let mut req = app.ctx.http.get(&url).header(header::AUTHORIZATION, &client.token);
    if let Some(r) = range { req = req.header(header::RANGE, r); }
    let resp = req.send().await.map_err(|e| err(502, format!("OpenList 下载失败: {e}")))?;
    let status = resp.status();
    let content_range = resp.headers().get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok()).map(|s| s.to_string());
    let bytes = resp.bytes().await.map_err(|e| err(502, e.to_string()))?;
    if !status.is_success() && status != StatusCode::PARTIAL_CONTENT {
        return Err(err(502, format!("OpenList 下载失败: HTTP {status}")));
    }
    Ok((status, bytes.to_vec(), content_range))
}
async fn openlist_preview(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    let pairs = query_pairs(&uri);
    let path = q1(&pairs, "path").map(|p| normalize_ol_path(&p)).unwrap_or_default();
    if path == "/" { return err(400, "缺少 path"); }
    if let Err(r) = ol_gate(&app, &headers, "preview", std::slice::from_ref(&path), &pairs) {
        return r;
    }
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    match ol_fetch_file(&app, &path, range).await {
        Ok((status, bytes, content_range)) => {
            let mut resp = file_response(bytes, mime_of(&path), None,
                content_range.map(|cr| vec![("content-range", cr)]));
            *resp.status_mut() = status;
            resp
        }
        Err(r) => r,
    }
}
async fn openlist_download(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    let pairs = query_pairs(&uri);
    let paths: Vec<String> = q_all(&pairs, "path").iter().map(|p| normalize_ol_path(p)).collect();
    if paths.is_empty() { return err(400, "缺少 path"); }
    if let Err(r) = ol_gate(&app, &headers, "download", &paths, &pairs) { return r; }
    // 单文件直下（支持 Range）
    if paths.len() == 1 {
        let data = ol_api(&app, "/api/fs/get", json!({"path": paths[0], "password": ""})).await;
        if let Ok(data) = &data {
            if !b_of(data, "is_dir") {
                let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
                return match ol_fetch_file(&app, &paths[0], range).await {
                    Ok((status, bytes, content_range)) => {
                        let mut resp = file_response(bytes, mime_of(&paths[0]),
                            Some(&ol_basename(&paths[0])),
                            content_range.map(|cr| vec![("content-range", cr)]));
                        *resp.status_mut() = status;
                        resp
                    }
                    Err(r) => r,
                };
            }
        }
    }
    // 目录/多选：递归收集后打包 zip（deflate level 1，≤5000 文件、深 ≤32、跳过回收站）
    let mut files: Vec<(String, String)> = Vec::new(); // (zip 内路径, 上游路径)
    let mut stack: Vec<(String, String, usize)> = paths.iter()
        .map(|p| (p.clone(), ol_basename(p), 0)).collect();
    while let Some((path, zip_path, depth)) = stack.pop() {
        if files.len() >= 5000 { break; }
        if path.contains(".musegram-trash") { continue; }
        let data = match ol_api(&app, "/api/fs/get", json!({"path": path, "password": ""})).await {
            Ok(d) => d, Err(_) => continue,
        };
        if b_of(&data, "is_dir") {
            if depth >= 32 { continue; }
            if let Ok((entries, _)) = ol_list(&app, &path, 1, 500, false).await {
                for e in entries {
                    stack.push((s_of(&e, "path").to_string(),
                        format!("{zip_path}/{}", s_of(&e, "name")), depth + 1));
                }
            }
        } else {
            files.push((zip_path, path));
        }
    }
    if files.is_empty() { return err(404, "没有可下载的文件"); }
    let mut zip_buf: Vec<u8> = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(1));
        let mut used: Vec<String> = Vec::new();
        for (zip_path, upstream) in &files {
            let mut name = zip_path.clone();
            let mut n = 1;
            while used.contains(&name) {
                n += 1;
                name = format!("{zip_path} ({n})");
            }
            used.push(name.clone());
            match ol_fetch_file(&app, upstream, None).await {
                Ok((_, bytes, _)) => {
                    if writer.start_file(&name, options).is_ok() {
                        let _ = writer.write_all(&bytes);
                    }
                }
                Err(_) => continue,
            }
        }
        let _ = writer.finish();
    }
    let zip_name = if paths.len() == 1 {
        format!("{}.zip", ol_basename(&paths[0]))
    } else { "archive.zip".to_string() };
    file_response(zip_buf, "application/zip", Some(&zip_name), None)
}

// ---------- 静态文件 / SPA / app-manifest ----------

const EMBEDDED_INDEX: &str = r#"<!DOCTYPE html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Musegram Panel</title></head>
<body style="font-family:system-ui;margin:2rem">
<h1>Musegram Panel</h1>
<p>WebApp 静态资源未部署（root/assets/panel/webapp 不存在），此为内嵌最小页。API 已运行：</p>
<pre id="h">加载中…</pre>
<script>fetch('/api/health').then(r=>r.json()).then(j=>{
document.getElementById('h').textContent=JSON.stringify(j,null,2)}).catch(e=>{
document.getElementById('h').textContent=String(e)})</script>
</body></html>"#;

fn webapp_dir(app: &App) -> PathBuf { app.ctx.root.join("assets/panel/webapp") }
fn rendered_index(app: &App) -> Vec<u8> {
    let dir = webapp_dir(app);
    let index = match std::fs::read_to_string(dir.join("index.html")) {
        Ok(s) => s, Err(_) => return EMBEDDED_INDEX.as_bytes().to_vec(),
    };
    let sha12 = |name: &str| std::fs::read(dir.join(name))
        .map(|b| sha256_hex(&b)[..12].to_string()).unwrap_or_default();
    let (app_sha, css_sha) = (sha12("app.js"), sha12("styles.css"));
    let mut html = index
        .replace("app.js\"", &format!("app.js?v={VERSION}-{app_sha}\""))
        .replace("styles.css\"", &format!("styles.css?v={VERSION}-{css_sha}\""));
    let meta = format!("<meta name=\"mg-shell\" content=\"{VERSION}|{app_sha}|{css_sha}\">");
    if let Some(pos) = html.find("</head>") { html.insert_str(pos, &meta); }
    else { html = format!("{meta}{html}"); }
    html.into_bytes()
}
fn static_response(headers: &HeaderMap, bytes: Vec<u8>, mime: &str, cache: &str) -> Response {
    let etag = format!("\"{}\"", sha256_hex(&bytes));
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&etag) { resp.headers_mut().insert(header::ETAG, v); }
        return resp;
    }
    let compressible = mime.starts_with("text/") || mime.contains("javascript");
    let accepts_gzip = headers.get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok()).map(|v| v.contains("gzip")).unwrap_or(false);
    let (body, encoding) = if compressible && bytes.len() > 1024 && accepts_gzip {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let _ = enc.write_all(&bytes);
        match enc.finish() { Ok(b) => (b, Some("gzip")), Err(_) => (bytes, None) }
    } else { (bytes, None) };
    let mut resp = (StatusCode::OK, body).into_response();
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(mime) { h.insert(header::CONTENT_TYPE, v); }
    if let Ok(v) = HeaderValue::from_str(cache) { h.insert(header::CACHE_CONTROL, v); }
    if let Ok(v) = HeaderValue::from_str(&etag) { h.insert(header::ETAG, v); }
    if let Some(enc) = encoding {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
    }
    resp
}
async fn app_manifest(State(app): State<App>, headers: HeaderMap) -> Response {
    let dir = webapp_dir(&app);
    let mut files = vec![];
    let index = rendered_index(&app);
    files.push(json!({"path": "index.html", "size": index.len(), "sha256": sha256_hex(&index)}));
    for name in ["app.js", "styles.css", "logo-circle.png"] {
        if let Ok(bytes) = std::fs::read(dir.join(name)) {
            files.push(json!({"path": name, "size": bytes.len(), "sha256": sha256_hex(&bytes)}));
        }
    }
    let body = json!({"version": VERSION, "files": files}).to_string().into_bytes();
    static_response(&headers, body, "application/json", "no-cache, must-revalidate")
}
async fn fallback_handler(State(app): State<App>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path().to_string();
    if path.starts_with("/api") {
        // 未知 API：404 {error, user}
        let cfg = panel_cfg(&app);
        let user = bearer(&headers).and_then(|t| verify_session(&cfg, &t))
            .map(|s| json!(s.uid)).unwrap_or(Value::Null);
        return json_resp(StatusCode::NOT_FOUND,
            json!({"error": format!("未知 API: {method} {path}"), "user": user}));
    }
    if path == "/logo.png" || path == "/logo-circle.png" {
        for name in ["logo-circle.png", "musegram.png"] {
            if let Ok(bytes) = std::fs::read(app.ctx.root.join(name)) {
                return static_response(&headers, bytes, "image/png", "public, max-age=3600");
            }
        }
        return err(404, "logo 不存在");
    }
    let dir = webapp_dir(&app);
    if path == "/" || path == "/index.html" {
        return static_response(&headers, rendered_index(&app),
            "text/html; charset=utf-8", "no-store");
    }
    // webapp 目录内安全拼接（防穿越）
    let rel = path.trim_start_matches('/');
    if !rel.split('/').any(|s| s == "..") {
        let file = dir.join(rel);
        if file.is_file() {
            if let Ok(bytes) = std::fs::read(&file) {
                let cache = if rel == "sw.js" { "no-store" } else { "no-cache, must-revalidate" };
                return static_response(&headers, bytes, mime_of(rel), cache);
            }
        }
    }
    // SPA 兜底
    static_response(&headers, rendered_index(&app), "text/html; charset=utf-8", "no-store")
}

// ---------- 未实现路由（明确 501，不假装） ----------

async fn ni_tpm_update() -> Response { err501("TPM 全量更新（远程目录同步未转写，插件为编译内置）") }
async fn ni_tpm_update_stream() -> Response { err501("TPM 更新 SSE 进度流") }
async fn ni_tpm_upload_install() -> Response {
    err501("TPM 上传安装（.ts 插件运行时未转写，编译内置插件无法热装）")
}
async fn ni_sub_restore() -> Response { err501("Sub-Store 数据恢复（原始 .tgz 流）") }
async fn ni_sunremove() -> Response { err501("sunremove 工具（被踢用户名单/解除封禁）") }

// ---------- 路由与启动 ----------

fn router(app: App) -> Router {
    Router::new()
        // 3.1 Auth / 状态 / 日志
        .route("/api/auth/telegram", post(auth_telegram))
        .route("/api/auth/app", post(auth_app))
        .route("/api/health", get(health))
        .route("/api/me", get(me))
        .route("/api/app-token", get(app_token_get).post(app_token_post).delete(app_token_delete))
        .route("/api/status", get(status))
        .route("/api/logs", get(logs))
        // 3.2 TPM
        .route("/api/tpm/search", get(tpm_search))
        .route("/api/tpm/builtin", get(tpm_builtin))
        .route("/api/tpm/installed", get(tpm_installed))
        .route("/api/tpm/install", post(tpm_install))
        .route("/api/tpm/enable", post(tpm_enable))
        .route("/api/tpm/disable", post(tpm_disable))
        .route("/api/tpm/uninstall", post(tpm_uninstall))
        .route("/api/tpm/update", post(ni_tpm_update))
        .route("/api/tpm/update/stream", get(ni_tpm_update_stream))
        .route("/api/tpm/source", get(tpm_source_get).post(tpm_source_post))
        .route("/api/tpm/source-file/{name}", get(tpm_source_file))
        .route("/api/tpm/upload/inspect", post(tpm_upload_inspect))
        .route("/api/tpm/upload/install", post(ni_tpm_upload_install))
        // 3.3 OpenList
        .route("/api/openlist/test", post(openlist_test))
        .route("/api/openlist/dirs", get(openlist_dirs))
        .route("/api/openlist/list", get(openlist_list))
        .route("/api/openlist/get", get(openlist_get))
        .route("/api/openlist/download-link", post(openlist_download_link))
        .route("/api/openlist/search", get(openlist_search))
        .route("/api/openlist/mkdir", post(openlist_mkdir))
        .route("/api/openlist/rename", post(openlist_rename))
        .route("/api/openlist/remove", post(openlist_remove))
        .route("/api/openlist/move", post(openlist_move))
        .route("/api/openlist/copy", post(openlist_copy))
        .route("/api/openlist/trash", get(openlist_trash_list))
        .route("/api/openlist/trash/restore", post(openlist_trash_restore))
        .route("/api/openlist/trash/purge", post(openlist_trash_purge))
        .route("/api/openlist/trash/empty", post(openlist_trash_empty))
        .route("/api/openlist/upload", put(openlist_upload))
        .route("/api/openlist/preview", get(openlist_preview))
        .route("/api/openlist/download", get(openlist_download))
        // 3.4 帮助 / 已加载插件
        .route("/api/help", get(help))
        .route("/api/help/all", get(help_all))
        .route("/api/help/run", post(help_run))
        .route("/api/help/{command}", get(help_command))
        .route("/api/plugins", get(plugins_list))
        // 3.5 插件工具（Owner）
        .route("/api/tools/speedtest/status", get(tools_speedtest_status))
        .route("/api/tools/ssh/status", get(tools_ssh_status))
        .route("/api/tools/ssh/passwd", post(tools_ssh_passwd))
        .route("/api/tools/sub/status", get(tools_sub_status))
        .route("/api/tools/sub/restore", post(ni_sub_restore))
        .route("/api/tools/entities", get(tools_entities))
        .route("/api/tools/sunremove/groups", get(ni_sunremove))
        .route("/api/tools/sunremove/preview", get(ni_sunremove))
        .route("/api/tools/sunremove/run", post(ni_sunremove))
        .route("/api/tools/files/link", post(tools_files_link))
        .route("/api/tools/files/delete", post(tools_files_delete))
        .route("/api/tools/run", post(tools_run))
        .route("/api/tools/files/download", get(tools_files_download))
        // 3.6 设置
        .route("/api/settings", get(settings_list))
        .route("/api/settings/{id}", get(settings_get).put(settings_put))
        // 3.7 管理员与配置
        .route("/api/admins", get(admins_get).post(admins_post))
        .route("/api/admins/{userId}", delete(admins_delete))
        .route("/api/config", get(config_get).put(config_put))
        // 非 API
        .route("/app-manifest.json", get(app_manifest))
        .fallback(fallback_handler)
        .layer(axum::extract::DefaultBodyLimit::max(600 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), cors_and_log))
        .with_state(app)
}

/// 启动 Panel HTTP 服务。bindHost/bindPort 读 assets/panel/config.jsonl，
/// 端口占用时漂移 +1 重试（共 20 次，漂移不落盘）。
/// 注：enabled=false 时仍监听（health 报告 enabled，auth 返回 503），
/// 是否启停由主程序决定是否调用本函数。
pub async fn serve(ctx: Ctx, registry: Arc<Registry>) -> anyhow::Result<()> {
    let app = App {
        ctx, registry, started: Instant::now(),
        app_fail: Arc::new(Mutex::new(HashMap::new())),
        mtproto_cache: Arc::new(Mutex::new(None)),
        ol_login_cache: Arc::new(Mutex::new(HashMap::new())),
        entities_cache: Arc::new(Mutex::new(None)),
    };
    let cfg = panel_cfg(&app); // 确保 sessionSecret 已生成落盘
    let host = cfg_str(&cfg, "bindHost", "127.0.0.1");
    let mut port = cfg.get("bindPort").and_then(|v| v.as_i64()).unwrap_or(8787) as u16;
    let mut drift = 0;
    let listener = loop {
        match tokio::net::TcpListener::bind((host.as_str(), port)).await {
            Ok(l) => break l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && drift < 20 => {
                drift += 1;
                tracing::warn!("[PANEL] 端口 {port} 被占用，漂移重试");
                port += 1;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => return Err(e.into()),
        }
    };
    tracing::info!("[PANEL] HTTP 监听 {host}:{port}");
    // OpenList 回收站自动清理：启动 30 秒后及此后每 24 小时
    {
        let app2 = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            loop {
                if openlist_cfg(&app2).get("baseUrl").is_some()
                    || ol_local_probe(&app2).is_some() {
                    trash_cleanup_expired(&app2).await;
                }
                tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
            }
        });
    }
    axum::serve(listener, router(app).into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

// 未实现清单（501，共 7 条）：
//   POST /api/tpm/update、GET /api/tpm/update/stream、POST /api/tpm/upload/install、
//   POST /api/tools/sub/restore、GET /api/tools/sunremove/groups|preview、
//   POST /api/tools/sunremove/run
// 其余 60 条 API + OPTIONS 预检 + /app-manifest.json + 静态/SPA 均已实现。
