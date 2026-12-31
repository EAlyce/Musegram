//! Musegram Panel HTTP 后端（axum 转写，依据 docs/panel-api.md 的 67 条路由盘点）。
//!
//! 兼容要点：session token 两段 HMAC、initData 校验、app 配对串 mg1 AES-256-GCM、
//! OpenList/结果文件签名串、错误形状 `{error}`、CORS 规则，均按盘点文档逐字复刻。
//! 配置读 `assets/panel/config.json`（Store 自动映射到 config.jsonl）。
//! 动态 TS 插件已取消：TPM 更新/上传走待编译目录等价机制（见 tpm_update_all 注释），文案如实说明不假装热装。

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
    /// TPM 更新/上传单飞锁（旧 withLock 语义）
    tpm_lock: Arc<tokio::sync::Mutex<()>>,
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

fn authority_host(authority: &str) -> &str {
    let authority = authority.split('/').next().unwrap_or("");
    if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 [::1]:8787
        return rest.split(']').next().unwrap_or("");
    }
    authority.split(':').next().unwrap_or("")
}
fn cors_allowed(headers: &HeaderMap) -> Option<String> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?.to_string();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let authority = origin.split("://").nth(1).unwrap_or("");
    let hostname = authority_host(authority);
    // 同域判定只比主机名，端口不限（面板 8443/隧道转发时 Host 常不带端口）
    if (!hostname.is_empty() && hostname.eq_ignore_ascii_case(authority_host(host)))
        || hostname == "telegram.org" || hostname.ends_with(".telegram.org")
        || hostname == "localhost" || hostname == "127.0.0.1" || hostname == "::1"
    { Some(origin) } else { None }
}
/// 尾斜杠规范化：/api/me/ -> /api/me，// -> /，保留 query。
fn normalized_uri(uri: &Uri) -> Option<Uri> {
    let path = uri.path();
    if path.len() <= 1 || !path.ends_with('/') { return None; }
    let trimmed = path.trim_end_matches('/');
    let trimmed = if trimmed.is_empty() { "/" } else { trimmed };
    let new_uri = match uri.query() {
        Some(q) => format!("{trimmed}?{q}"),
        None => trimmed.to_string(),
    };
    new_uri.parse::<Uri>().ok()
}
async fn cors_and_log(State(_app): State<App>, mut req: axum::extract::Request, next: Next) -> Response {
    if let Some(uri) = normalized_uri(req.uri()) { *req.uri_mut() = uri; }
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
        "botRunning": crate::panel_bot::bot_running(),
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
        "menuButtonBound": s_of(&cfg, "publicBaseUrl").starts_with("https://"),
        "menuButtonUrl": s_of(&cfg, "publicBaseUrl"),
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
    // systemd 部署日志在 journal：文件源无内容时读 journalctl
    // （unit 名 env MUSEGRAM_JOURNAL_UNIT，默认 musegram）
    let file_has_content = files.iter().any(|f| {
        std::fs::metadata(f).map(|m| m.len() > 0).unwrap_or(false)
    });
    if !file_has_content {
        let unit = std::env::var("MUSEGRAM_JOURNAL_UNIT")
            .unwrap_or_else(|_| "musegram".to_string());
        if let Ok(out) = std::process::Command::new("journalctl")
            .args(["-u", &unit, "-n", &limit.max(300).to_string(),
                   "--no-pager", "-o", "short-iso"])
            .output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if !text.trim().is_empty() {
                    used_file = format!("journal:{unit}");
                    for line in text.lines() {
                        let upper = line.to_uppercase();
                        let lv = if upper.contains("ERROR") { "ERROR" }
                            else if upper.contains("WARN") { "WARN" }
                            else if upper.contains("DEBUG") { "DEBUG" } else { "INFO" };
                        all.push((lv.to_string(), line.to_string()));
                    }
                }
            }
        }
    }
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
// Rust 版插件为编译内置：install/enable/disable/uninstall 维护统一
// 三态记录（未安装/已安装未启用/已启用），主分发按状态即时门禁
// 命令与 on_message；内置插件开关走 assets/builtin/config.json。

/// 与 .tpm 命令共用统一规范格式（crate::plugin::normalize_tpm_state），
/// 面板与命令互不覆盖；保存走 Store::update 原子合并。
fn tpm_state(app: &App) -> Value {
    crate::plugin::tpm_state(&app.ctx.store)
}
fn tpm_save(app: &App, state: &Value) -> Result<(), Response> {
    let incoming = crate::plugin::normalize_tpm_state(state.clone());
    crate::plugin::tpm_update(&app.ctx.store, |fresh| {
        // 按插件名合并记录（保留并发写入的其他插件/sources），
        // 不再整文件覆盖；也不再把 state 写进 assets/tpm/plugins.json
        // （那是 .tpm 的 {name:{url,desc}} 记录文件）。
        if let (Some(dst), Some(src)) = (fresh["plugins"].as_object_mut(),
                                         incoming["plugins"].as_object()) {
            for (name, rec) in src { dst.insert(name.clone(), rec.clone()); }
        }
        // sources 不在此合并（清空/增删源走 tpm_update_sources 原子写，
        // 长耗时更新保存时不回滚期间的源变更）
    }).map_err(|e| err(500, e.to_string()))?;
    Ok(())
}
fn tpm_save_sources(app: &App, sources: Value) -> Result<(), Response> {
    crate::plugin::tpm_update(&app.ctx.store, |fresh| {
        fresh["sources"] = sources;
    }).map_err(|e| err(500, e.to_string()))?;
    Ok(())
}
/// 三态：installed(已启用) / disabled(已安装未启用) / remote(未安装)。
/// 内置插件读真实 builtin 开关；远程未记录默认 installed（与主分发一致）。
fn plugin_state(app: &App, state: &Value, name: &str) -> &'static str {
    if crate::plugin::builtin_info(name).is_some() {
        return if crate::plugin::builtin_enabled(&app.ctx.store, &app.ctx.root, name) {
            "installed"
        } else { "disabled" };
    }
    match crate::plugin::tpm_recorded_state(state, name) {
        Some("disabled") => "disabled",
        Some("uninstalled") => "remote",
        _ => "installed",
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
    let items: Vec<Value> = app.registry.plugins.iter().filter(|p| p.builtin()).map(|p| {
        let info = crate::plugin::builtin_info(p.name());
        json!({
            "name": p.name(),
            "label": info.map(|i| i.1).unwrap_or(p.name()),
            "desc": p.desc(), "commands": p.commands(),
            "core": info.map(|i| i.2).unwrap_or(false),
            "auto": info.map(|i| i.3).unwrap_or(false),
            "selfUse": info.map(|i| i.4).unwrap_or(false),
            "enabled": crate::plugin::builtin_enabled(&app.ctx.store, &app.ctx.root, p.name()),
        })
    }).collect();
    ok(json!({"count": items.len(), "items": items}))
}
async fn tpm_installed(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let verbose = q1(&query_pairs(&uri), "verbose").as_deref() == Some("1");
    let state = tpm_state(&app);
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
        let Some(plugin) = app.registry.plugins.iter().find(|p| p.name() == name) else {
            failed.push(json!({"name": name, "error": "插件不存在于编译内置清单（远程插件安装未转写）"}));
            continue;
        };
        // 内置插件走真实 builtin 开关，不写 tpm 三态；core 不可关/卸载
        if plugin.builtin() || crate::plugin::builtin_info(name).is_some() {
            let info = crate::plugin::builtin_info(name);
            if info.map(|i| i.2).unwrap_or(false) && action != "install" && action != "enable" {
                failed.push(json!({"name": name, "error": "核心内置插件始终启用，不可停用/卸载"}));
                continue;
            }
            if action == "uninstall" {
                failed.push(json!({"name": name, "error": "内置插件不可卸载，可停用"}));
                continue;
            }
            let enable = action != "disable";
            match crate::plugin::set_builtin_enabled(&app.ctx.store, &app.ctx.root, name, enable) {
                Ok(()) => {
                    ok_list.push(json!(name));
                    details.push(json!({"name": name,
                        "state": if enable { "enabled" } else { "disabled" },
                        "movedTo": Value::Null}));
                }
                Err(e) => failed.push(json!({"name": name, "error": e.to_string()})),
            }
            continue;
        }
        let cur = plugin_state(app, &state, name);
        let next = match (action, cur) {
            ("install", _) => "enabled",
            // 未记录默认启用，enable 直接记录启用（不再报未安装）
            ("enable", _) => "enabled",
            ("disable", _) => "disabled",
            ("uninstall", _) => "uninstalled",
            _ => cur,
        };
        // 保留既有附加字段（version/pendingState 等）
        state = crate::plugin::tpm_set_state(state, name, next);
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
    if let Err(r) = tpm_save_sources(&app, state["sources"].clone()) { return r; }
    tpm_source_get(State(app), headers).await
}
async fn tpm_source_file(State(app): State<App>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return err(400, "插件名不合法");
    }
    // 已启用目录优先，其次待编译/待编译禁用目录（上传与更新落点）
    for rel in [format!("plugins/{name}.ts"),
                format!("{PENDING_DIR}/{name}.ts"),
                format!("{PENDING_DISABLED_DIR}/{name}.ts")] {
        if let Ok(content) = std::fs::read_to_string(app.ctx.root.join(&rel)) {
            return ok(json!({"name": name, "size": content.len(), "content": content}));
        }
    }
    err(404, "插件源码不存在（Rust 版为编译内置，待编译目录中也无此源码）")
}
async fn tpm_upload_inspect(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, 120 * 1024 * 1024) { Ok(v) => v, Err(r) => return r };
    let files = match normalize_upload_files(&body) { Ok(f) => f, Err(r) => return r };
    // 与安装共用同一候选检测（形态/版本/命令/auto/冲突），清单拉取失败不阻断检测
    let catalog = fetch_catalog(&app, 10).await;
    let state = tpm_state(&app);
    let mut seen_names: Vec<(String, String)> = Vec::new();
    let mut seen_cmds: Vec<(String, String)> = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    for (file_name, content) in &files {
        let mut cand = inspect_upload(&app, &state, &catalog, file_name, content);
        let mut duplicate = false;
        if !cand.name.is_empty() {
            if let Some((_, first)) = seen_names.iter().find(|(n, _)| *n == cand.name) {
                duplicate = true;
                cand.installable = false;
                cand.lands_disabled = None;
                cand.reasons.push(format!(
                    "本批内与 {first} 重名（同为插件 {}），仅保留第一个可装", cand.name));
            } else {
                seen_names.push((cand.name.clone(), cand.file_name.clone()));
            }
        }
        for cmd in cand.commands.clone() {
            if let Some((_, owner)) = seen_cmds.iter().find(|(c, _)| *c == cmd) {
                if *owner != cand.name {
                    cand.conflicts.push(format!("命令 .{cmd} 与本批插件 {owner} 冲突"));
                }
            } else {
                seen_cmds.push((cmd, cand.name.clone()));
            }
        }
        let mut item = cand.to_json();
        item["duplicate"] = json!(duplicate);
        items.push(item);
    }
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
/// 再收集其后新消息文本与媒体文件。自发消息抑制：发送前登记内容标记、
/// 发送后登记消息 ID，主分发命中即跳过，只执行一次。
async fn run_command(app: &App, command: &str, args: &str) -> Result<Value, Response> {
    let plugin = app.registry.find_command(command)
        .ok_or_else(|| err(404, format!("命令 {command} 不存在")))?;
    if !crate::plugin::plugin_enabled(&app.ctx.store, &app.ctx.root, plugin.as_ref()) {
        return Err(err(403, format!("插件 {} 未启用", plugin.name())));
    }
    let pref = prefixes(&app.ctx.root).into_iter().next().unwrap_or_else(|| ".".into());
    let text = if args.is_empty() { format!("{pref}{command}") } else { format!("{pref}{command} {args}") };
    let me_ref = grammers_session::types::PeerId::self_user().to_ambient_ref();
    app.ctx.panel_sent.lock().unwrap().register_text(&text, crate::plugin::now_ms());
    let sent = match app.ctx.client.send_message(me_ref, text.as_str()).await {
        Ok(m) => m,
        Err(e) => {
            // 发送失败撤掉内容标记，避免误杀用户随后手发的同名命令
            let _ = app.ctx.panel_sent.lock().unwrap()
                .consume(&text, i32::MIN, crate::plugin::now_ms());
            return Err(err(502, format!("发送指令消息失败: {e}")));
        }
    };
    let sent_id = sent.id();
    app.ctx.panel_sent.lock().unwrap()
        .register_id(&text, sent_id, crate::plugin::now_ms());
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
                    let id = format!("{:x}{}", now_ms(), hex_encode(&rand_bytes(4)));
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

/// 插件 adapter 真实配置文件映射（面板改动落到插件实际读取的文件）。
fn adapter_target(id: &str) -> Option<(String, Option<&'static str>)> {
    let (path, sub): (&str, Option<&str>) = match id {
        "aban" => ("assets/aban/aban_cache.json", Some("panel_config")),
        "acron" => ("assets/acron/config.json", None),
        "clean_member" => ("assets/clean_member/clean_member_cache.json", Some("panel_config")),
        "fbi" => ("assets/fbi/db.json", None),
        "gif" => ("assets/gif/config.json", None),
        "google" => ("assets/google/config.json", None),
        "git" => ("assets/git/config.json", None),
        "pic_to_sticker" => ("assets/pic_to_sticker/config.json", None),
        "keyword" => ("assets/keyword/keyword.json", None),
        "mode" => ("assets/mode/config.json", None),
        "music" => ("assets/music/music_config.json", None),
        "name" => ("assets/name/name.json", None),
        "pmcaptcha" => ("assets/pmcaptcha/pmcaptcha_config.json", None),
        "checkin" => ("assets/checkin/checkin_config.json", None),
        _ => return None,
    };
    Some((path.to_string(), sub))
}

/// 从插件组 schema 表取 schema + defaults，并叠加真实配置文件现值。
fn adapter_schema_values(app: &App, id: &str) -> (Vec<Value>, Value) {
    use crate::plugins::{remote_a, remote_b, remote_c};
    let found = remote_a::panel_schema(id)
        .map(|(_, s)| (s, remote_a::panel_defaults(id)))
        .or_else(|| remote_b::panel_schema(id).map(|(_, s)| (s, remote_b::panel_defaults(id))))
        .or_else(|| remote_c::panel_schema(id).map(|(_, s)| (s, remote_c::panel_defaults(id))));
    let (schema, mut values) = found.unwrap_or((vec![], json!({})));
    if !values.is_object() { values = json!({}); }
    if let Some((path, subkey)) = adapter_target(id) {
        let real = app.ctx.store.get(&path);
        let src = match subkey { Some(sk) => real.get(sk).cloned(), None => Some(real) };
        if let (Some(dst), Some(src)) = (values.as_object_mut(), src.as_ref().and_then(|v| v.as_object())) {
            for f in &schema {
                let k = s_of(f, "key");
                let rk = if id == "music" && !k.starts_with("music_") {
                    format!("music_{k}")
                } else { k.to_string() };
                if let Some(v) = src.get(&rk) { dst.insert(k.to_string(), v.clone()); }
            }
        }
    }
    (schema, values)
}

fn provider_schema_values(app: &App, id: &str) -> Option<(Vec<Value>, Value)> {
    let store = &app.ctx.store;
    match id {
        "builtin-plugins" => {
            let mut schema = vec![];
            let mut values = Map::new();
            for p in app.registry.plugins.iter().filter(|p| p.builtin()) {
                let info = crate::plugin::builtin_info(p.name());
                let label = match info {
                    Some(i) => {
                        let mut marks = vec![];
                        if i.2 { marks.push("核心"); }
                        if i.4 { marks.push("自用"); }
                        if i.3 { marks.push("自动"); }
                        if marks.is_empty() { i.1.to_string() }
                        else { format!("{}（{}）", i.1, marks.join("/")) }
                    }
                    None => p.name().to_string(),
                };
                schema.push(field(p.name(), &label, "boolean"));
                values.insert(p.name().into(), json!(
                    crate::plugin::builtin_enabled(&app.ctx.store, &app.ctx.root, p.name())));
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
            // 真实文件 assets/alias/alias.json（.alias 命令同文件）
            let entries: Map<String, Value> = crate::plugin::alias_list(store)
                .into_iter().map(|(a, t)| (a, json!(t))).collect();
            Some((vec![field("entries", "别名（JSON {别名:原命令}）", "textarea")],
                  json!({"entries": serde_json::to_string_pretty(&Value::Object(entries)).unwrap_or_default()})))
        }
        "sudo" => {
            let v = store.get("assets/sudo/sudo.json");
            let users = v.get("users").cloned().unwrap_or(json!([]));
            let chats = v.get("chats").cloned().unwrap_or(json!([]));
            let scope = if chats.as_array().map(|a| a.is_empty()).unwrap_or(true) {
                "⚠️ 对话白名单为空，默认拒绝所有对话"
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
            ], json!({"version": VERSION, "autoEnabled": b_of(&v, "enabled")})))
        }
        "memory" => {
            let v = store.get("assets/health/config.json");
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
                // preset 按真实阈值反推（文件里无 preset 字段）
                "preset": match (v.get("memoryThreshold").and_then(|x| x.as_i64()),
                                 v.get("rssThreshold").and_then(|x| x.as_i64())) {
                    (Some(120), Some(420)) => "safe",
                    (Some(220), Some(768)) => "aggressive",
                    _ => "normal",
                },
                "memoryThreshold": v.get("memoryThreshold").cloned().unwrap_or(json!(150)),
                "rssThreshold": v.get("rssThreshold").cloned().unwrap_or(json!(512)),
                "runtimeGrowthThreshold": v.get("runtimeGrowthThreshold").cloned().unwrap_or(json!(120)),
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
            let v = store.get("assets/sendlog/sendlog.json");
            let target = s_of(&v, "target");
            Some((vec![
                field("currentTarget", "当前目标", "status"),
                field_extra("target", "发送目标", "string",
                    json!({"pickOptions": [{"value": "me", "label": "收藏夹"}]})),
            ], json!({"currentTarget": if target.is_empty() { "收藏夹" } else { target },
                      "target": target})))
        }
        _ => {
            // 插件 adapter：schema 来自各插件组 PANEL_SCHEMAS，值以 defaults 为底
            // 合并真实配置文件（adapter_target）与 panel_config 透传文件。
            if app.registry.plugins.iter().any(|p| p.name() == id) {
                let (schema, mut values) = adapter_schema_values(app, id);
                let pc = store.get(&format!("assets/{id}/panel_config.json"));
                if let (Some(dst), Some(src)) = (values.as_object_mut(), pc.as_object()) {
                    for (k, v) in src { dst.insert(k.clone(), v.clone()); }
                }
                Some((schema, values))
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
            "tag-list" | "user-list" => {
                // 列表类型存数组，不存字符串：数组原样保留（截断条数），
                // 字符串尝试按 JSON 数组解析，tag-list 再按逗号/换行切分
                match value {
                    Value::Array(arr) => json!(arr.iter().take(1000).cloned().collect::<Vec<_>>()),
                    Value::String(text) => {
                        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(text) {
                            json!(arr.into_iter().take(1000).collect::<Vec<_>>())
                        } else if ty == "tag-list" {
                            json!(text.split([',', '\n'])
                                .map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
                                .take(1000).collect::<Vec<_>>())
                        } else if text.trim().is_empty() {
                            json!([])
                        } else {
                            continue;
                        }
                    }
                    _ => continue,
                }
            }
            "string" | "textarea" | "password" | "json" | "provider-list" | "prompt-map" => {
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
            // 写真实 builtin 开关（assets/builtin/config.json），core 忽略
            for (name, v) in &patch {
                if app.registry.plugins.iter().any(|p| p.name() == name && p.builtin())
                    && !crate::plugin::builtin_info(name).map(|i| i.2).unwrap_or(false) {
                    crate::plugin::set_builtin_enabled(
                        &app.ctx.store, &app.ctx.root, name, v.as_bool().unwrap_or(false))
                        .map_err(|e| err(500, e.to_string()))?;
                }
            }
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
                let Some(obj) = parsed.as_object() else {
                    return Err(err(400, "别名须为 JSON 对象 {别名:原命令}"));
                };
                // 写回 .alias 命令的实际格式 aliases 数组
                let arr: Vec<Value> = obj.iter()
                    .filter_map(|(a, t)| t.as_str().map(|t| json!({"original": a, "final": t})))
                    .collect();
                store.set("assets/alias/alias.json", json!({"aliases": arr}))
                    .map_err(|e| err(500, e.to_string()))?;
            }
        }
        "sudo" => {
            let mut cfg = store.get("assets/sudo/sudo.json");
            for key in ["users", "chats"] {
                if let Some(v) = get(key).and_then(|v| v.as_str().map(|s| s.to_string())) {
                    let parsed: Value = serde_json::from_str(&v)
                        .map_err(|e| err(400, format!("{key} JSON 不合法: {e}")))?;
                    cfg[key] = parsed;
                }
            }
            store.set("assets/sudo/sudo.json", cfg).map_err(|e| err(500, e.to_string()))?;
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
            tpm_save_sources(app, state["sources"].clone())?;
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
            if let Some(v) = get("autoEnabled") { cfg["enabled"] = v; }
            std::fs::write(&path, cfg.to_string()).map_err(|e| err(500, e.to_string()))?;
        }
        "memory" => {
            // 真实文件 assets/health/config.json（.memory 命令同文件）；
            // preset 不是插件字段，按 .memory mode 预设映射阈值
            let mut cfg = store.get("assets/health/config.json");
            if !cfg.is_object() { cfg = json!({}); }
            for (k, v) in &patch {
                if k == "preset" {
                    let preset = match v.as_str() {
                        Some("safe") => Some((120, 420, 80)),
                        Some("normal") => Some((150, 512, 120)),
                        Some("aggressive") => Some((220, 768, 180)),
                        _ => None,
                    };
                    if let Some((heap, rss, growth)) = preset {
                        cfg["memoryThreshold"] = json!(heap);
                        cfg["rssThreshold"] = json!(rss);
                        cfg["runtimeGrowthThreshold"] = json!(growth);
                    }
                } else if ["leakfixEnabled", "memoryThreshold", "rssThreshold",
                           "runtimeGrowthThreshold", "silentEnabled"].contains(&k.as_str()) {
                    cfg[k] = v.clone();
                }
            }
            store.set("assets/health/config.json", cfg).map_err(|e| err(500, e.to_string()))?;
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
                store.update("assets/sendlog/sendlog.json", |cfg| {
                    if !cfg.is_object() { *cfg = json!({}); }
                    cfg["target"] = v;
                }).map_err(|e| err(500, e.to_string()))?;
            }
        }
        _ => {
            // 插件 adapter：写入真实配置文件（adapter_target 映射）并镜像 panel_config
            let rel = format!("assets/{id}/panel_config.json");
            let mut cfg = store.get(&rel);
            if !cfg.is_object() { cfg = json!({}); }
            for (k, v) in &patch { cfg[k] = v.clone(); }
            store.set(&rel, cfg).map_err(|e| err(500, e.to_string()))?;
            if let Some((path, subkey)) = adapter_target(id) {
                let mut real = store.get(&path);
                if !real.is_object() { real = json!({}); }
                let target = match subkey {
                    Some(sk) => {
                        if !real[sk].is_object() { real[sk] = json!({}); }
                        &mut real[sk]
                    }
                    None => &mut real,
                };
                for (k, v) in &patch {
                    let key = if id == "music" && !k.starts_with("music_") {
                        format!("music_{k}")
                    } else { k.clone() };
                    target[key] = v.clone();
                }
                store.set(&path, real).map_err(|e| err(500, e.to_string()))?;
            }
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

const WEBAPP_INDEX: &str = include_str!("../assets/panel/webapp/index.html");
const WEBAPP_APP_JS: &str = include_str!("../assets/panel/webapp/app.js");
const WEBAPP_STYLES: &str = include_str!("../assets/panel/webapp/styles.css");
const WEBAPP_SW: &str = include_str!("../assets/panel/webapp/sw.js");
const WEBAPP_LOGO: &[u8] = include_bytes!("../assets/panel/webapp/logo-circle.png");

fn webapp_dir(app: &App) -> PathBuf { app.ctx.root.join("assets/panel/webapp") }
fn embedded_webapp(name: &str) -> Option<&'static [u8]> {
    match name {
        "index.html" => Some(WEBAPP_INDEX.as_bytes()),
        "app.js" => Some(WEBAPP_APP_JS.as_bytes()),
        "styles.css" => Some(WEBAPP_STYLES.as_bytes()),
        "sw.js" => Some(WEBAPP_SW.as_bytes()),
        "logo-circle.png" => Some(WEBAPP_LOGO),
        _ => None,
    }
}
fn webapp_bytes(app: &App, name: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = embedded_webapp(name) { return Some(bytes.to_vec()); }
    std::fs::read(webapp_dir(app).join(name)).ok()
}
fn rendered_index() -> Vec<u8> {
    let app_sha = sha256_hex(WEBAPP_APP_JS.as_bytes());
    let css_sha = sha256_hex(WEBAPP_STYLES.as_bytes());
    let mut html = WEBAPP_INDEX
        .replace("app.js?v=__MG_SHELL__", &format!("app.js?v={VERSION}-{}", &app_sha[..12]))
        .replace("styles.css?v=__MG_SHELL__", &format!("styles.css?v={VERSION}-{}", &css_sha[..12]));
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
async fn app_manifest(State(_app): State<App>, headers: HeaderMap) -> Response {
    let mut files = vec![];
    let index = rendered_index();
    files.push(json!({"path": "/index.html", "size": index.len(), "sha256": sha256_hex(&index)}));
    for name in ["app.js", "styles.css", "logo-circle.png"] {
        let bytes = embedded_webapp(name).unwrap_or(&[]);
        files.push(json!({"path": format!("/{name}"), "size": bytes.len(), "sha256": sha256_hex(bytes)}));
    }
    let body = json!({"version": VERSION, "files": files}).to_string().into_bytes();
    static_response(&headers, body, "application/json", "no-cache, must-revalidate")
}
async fn fallback_handler(State(app): State<App>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path().to_string();
    if path.starts_with("/api") {
        let cfg = panel_cfg(&app);
        let user = bearer(&headers).and_then(|t| verify_session(&cfg, &t))
            .map(|s| json!(s.uid)).unwrap_or(Value::Null);
        return json_resp(StatusCode::NOT_FOUND,
            json!({"error": format!("未知 API: {method} {path}"), "user": user}));
    }
    if path == "/logo.png" || path == "/logo-circle.png" {
        return static_response(&headers, WEBAPP_LOGO.to_vec(), "image/png", "public, max-age=3600");
    }
    if path == "/" || path == "/index.html" {
        return static_response(&headers, rendered_index(),
            "text/html; charset=utf-8", "no-store");
    }
    let rel = path.trim_start_matches('/');
    if !rel.split('/').any(|s| s == "..") {
        if let Some(bytes) = webapp_bytes(&app, rel) {
            let cache = if rel == "sw.js" { "no-store" } else { "no-cache, must-revalidate" };
            return static_response(&headers, bytes, mime_of(rel), cache);
        }
    }
    static_response(&headers, rendered_index(), "text/html; charset=utf-8", "no-store")
}

// ---------- TPM 全量更新 / 上传安装（待编译等价机制） ----------
//
// Rust 版插件为编译内置，动态 TS 运行时已取消。旧 Node 语义中「下载/上传
// .ts 到 plugins/ 并热加载」在此等价为：同等校验（形态/版本/命令冲突/
// auto 分类/覆盖备份/SHA-256）后把源码存入待编译目录
// （plugins-pending/，auto 或已禁用落 plugins-pending-disabled/），
// 记录进 assets/tpm/state.jsonl，下次构建/发版转写编译后生效；当前运行
// 的编译版本不变，返回文案（details[].warning 与顶层 note）如实说明，
// 不假装已热装。更新与上传共用单飞锁（旧 withLock 语义）。

const PENDING_DIR: &str = "plugins-pending";
const PENDING_DISABLED_DIR: &str = "plugins-pending-disabled";
const PENDING_NOTE: &str = "Rust 版插件为编译内置：源码已校验并存入待编译目录，下次构建/发版时转写编译后生效；当前运行版本不变，未热加载";
const MAX_PLUGIN_BYTES: usize = 2 * 1024 * 1024;
const OFFICIAL_INDEX_URL: &str =
    "https://raw.githubusercontent.com/EAlyce/Musegram/main/plugins.json";

fn valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}
fn pending_path(app: &App, name: &str, disabled: bool) -> PathBuf {
    app.ctx.root.join(if disabled { PENDING_DISABLED_DIR } else { PENDING_DIR })
        .join(format!("{name}.ts"))
}
fn write_atomic(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    let tmp = PathBuf::from(format!("{}.tmp-{}-{}", path.display(), std::process::id(), now_ms()));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => { let _ = std::fs::remove_file(&tmp); Err(e) }
    }
}
/// 覆盖前备份到 backups/third-party/<name>.<ts>.ts，返回相对路径。
fn backup_pending(app: &App, name: &str, src: &FsPath) -> Option<String> {
    if !src.is_file() { return None; }
    let dir = app.ctx.root.join("backups/third-party");
    std::fs::create_dir_all(&dir).ok()?;
    let mut dest = dir.join(format!("{name}.{}.ts", now_ms()));
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("{name}.{}.{n}.ts", now_ms()));
        n += 1;
    }
    std::fs::copy(src, &dest).ok()?;
    Some(format!("backups/third-party/{}", dest.file_name()?.to_string_lossy()))
}
fn parse_version_header(content: &str) -> Option<String> {
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix("// @musegram-plugin-version:") {
            let v = rest.trim();
            if v.split('.').count() == 3 && v.chars().all(|c| c.is_ascii_digit() || c == '.') {
                return Some(v.to_string());
            }
        }
    }
    None
}
fn cmp_version(a: &str, b: &str) -> i32 {
    let pa: Vec<i64> = a.split('.').map(|x| x.parse().unwrap_or(0)).collect();
    let pb: Vec<i64> = b.split('.').map(|x| x.parse().unwrap_or(0)).collect();
    for i in 0..3 {
        let d = pa.get(i).copied().unwrap_or(0) - pb.get(i).copied().unwrap_or(0);
        if d != 0 { return d.signum() as i32; }
    }
    0
}
fn is_plugin_source(content: &str) -> bool {
    content.contains("cmdHandlers")
        && (content.contains("extends Plugin") || content.contains("export default"))
}
/// auto 副作用分类（对齐旧 classifyPluginSource：监听/定时/启动自动执行）。
fn classify_auto(content: &str) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = Vec::new();
    if content.replace("listenMessageHandlerIgnoreEdited", "").contains("listenMessageHandler") {
        kinds.push("监听");
    }
    let cron = content.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("cronTasks") && t[9..].trim_start().starts_with(['?', ':', '='])
    }) || ["cronManager", "node-cron", "scheduleJob", "setInterval("]
        .iter().any(|k| content.contains(k));
    if cron { kinds.push("定时"); }
    if content.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("setup(") || t.starts_with("async setup(")
    }) {
        kinds.push("启动自动执行");
    }
    kinds
}
/// 从源码提取命令名（cmdHandlers 对象键 + cmdHandlers["x"]= 注册），
/// 仅供冲突检测/展示，编译期注册表才是权威。
fn extract_commands(content: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |out: &mut Vec<String>, name: &str| {
        let name = name.trim().trim_matches(['"', '\'', '`']);
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && !out.iter().any(|x| x == name) && out.len() < 100 {
            out.push(name.to_string());
        }
    };
    let mut rest = content;
    while let Some(i) = rest.find("cmdHandlers[") {
        rest = &rest[i + 12..];
        let t = rest.trim_start();
        if let Some(q) = t.chars().next().filter(|c| ['"', '\'', '`'].contains(c)) {
            if let Some(end) = t[1..].find(q) { push(&mut out, &t[1..1 + end]); }
        }
    }
    if let Some(i) = content.find("cmdHandlers") {
        if let Some(open_rel) = content[i..].find('{') {
            let body_start = i + open_rel + 1;
            let bytes = content.as_bytes();
            let (mut depth, mut quote, mut esc) = (1i32, 0u8, false);
            let mut end = content.len();
            for j in body_start..bytes.len() {
                let c = bytes[j];
                if quote != 0 {
                    if esc { esc = false; } else if c == b'\\' { esc = true; }
                    else if c == quote { quote = 0; }
                    continue;
                }
                match c {
                    b'"' | b'\'' | b'`' => quote = c,
                    b'{' | b'[' | b'(' => depth += 1,
                    b'}' | b']' | b')' => { depth -= 1; if depth == 0 { end = j; break; } }
                    _ => {}
                }
            }
            // 顶层逗号切分，取每段键名（name: / "name": / name() {}）
            let body = &content[body_start..end];
            let (mut d, mut q, mut e2, mut seg_start) = (0i32, 0u8, false, 0usize);
            let bb = body.as_bytes();
            let mut segments: Vec<&str> = Vec::new();
            for j in 0..bb.len() {
                let c = bb[j];
                if q != 0 {
                    if e2 { e2 = false; } else if c == b'\\' { e2 = true; }
                    else if c == q { q = 0; }
                    continue;
                }
                match c {
                    b'"' | b'\'' | b'`' => q = c,
                    b'{' | b'[' | b'(' => d += 1,
                    b'}' | b']' | b')' => d -= 1,
                    b',' if d == 0 => { segments.push(&body[seg_start..j]); seg_start = j + 1; }
                    _ => {}
                }
            }
            segments.push(&body[seg_start..]);
            for seg in segments {
                // 方法简写 async qux() {} 取末词；键值对取冒号前
                let key = seg.split([':', '(']).next().unwrap_or("")
                    .trim().rsplit(char::is_whitespace).next().unwrap_or("");
                // 值含冒号的段键名在冒号前；无冒号且非方法简写视为表达式，跳过
                if seg.contains(':') || seg.contains('(') { push(&mut out, key); }
            }
        }
    }
    out
}
fn desc_from_source(content: &str) -> String {
    let head: String = content.chars().take(20000).collect();
    for marker in ["description:", "description =", "description="] {
        if let Some(i) = head.find(marker) {
            let rest = head[i + marker.len()..].trim_start();
            if let Some(q) = rest.chars().next().filter(|c| ['`', '"', '\''].contains(c)) {
                if let Some(end) = rest[1..].find(q) {
                    let raw = &rest[1..1 + end];
                    let cleaned = raw.replace("\\n", "\n");
                    let first = cleaned.lines()
                        .map(|x| x.trim()).find(|x| !x.is_empty()).unwrap_or("");
                    return first.chars().take(120).collect();
                }
            }
        }
    }
    String::new()
}

#[derive(Clone)]
struct CatalogEntry {
    url: String,
    version: Option<String>,
    sha256: Option<String>,
    desc: String,
    risk: Option<String>,
    author: Option<String>,
    permissions: Vec<String>,
    source_id: String,
    source_name: String,
    third_party: bool,
}
fn https_ok(url: &str) -> bool {
    if let Some(rest) = url.strip_prefix("https://") {
        !rest.is_empty() && !rest.contains('@')
    } else if let Some(rest) = url.strip_prefix("http://") {
        rest.starts_with("localhost") || rest.starts_with("127.0.0.1")
    } else { false }
}
/// github.com/owner/repo[/branch] -> raw plugins.json；blob 链接 -> raw 文件。
fn github_index_url(url: &str) -> String {
    let Some(rest) = url.strip_prefix("https://github.com/") else { return url.to_string() };
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 5 && parts[2] == "blob" {
        return format!("https://raw.githubusercontent.com/{}/{}/{}/{}",
            parts[0], parts[1], parts[3], parts[4..].join("/"));
    }
    if parts.len() >= 2 {
        let branch = if parts.len() >= 3 && parts[2] != "blob" && parts[2] != "tree" {
            parts[2]
        } else { "main" };
        // 已是具体文件路径（带扩展名）时不改写
        if parts.last().map(|s| s.contains('.')).unwrap_or(false) && parts.len() > 2 {
            return url.to_string();
        }
        return format!("https://raw.githubusercontent.com/{}/{}/{branch}/plugins.json",
            parts[0], parts[1]);
    }
    url.to_string()
}
fn parse_manifest(v: &Value, source_id: &str, source_name: &str, third_party: bool,
                  out: &mut HashMap<String, CatalogEntry>) {
    // 信封 {plugins:{...}|[...]} 或旧扁平 map
    let node = v.get("plugins").filter(|p| p.is_object() || p.is_array()).unwrap_or(v);
    let add = |name: &str, e: &Value, out: &mut HashMap<String, CatalogEntry>| {
        if !valid_plugin_name(name) || out.len() >= 500 && !out.contains_key(name) { return; }
        let url = s_of(e, "url").to_string();
        if !https_ok(&url) { return; }
        let version = e.get("version").and_then(|x| x.as_str())
            .filter(|s| s.split('.').count() == 3
                && s.chars().all(|c| c.is_ascii_digit() || c == '.'))
            .map(|s| s.to_string());
        let sha256 = e.get("sha256").and_then(|x| x.as_str())
            .map(|s| s.to_lowercase())
            .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
        out.insert(name.to_string(), CatalogEntry {
            url, version, sha256,
            desc: s_of(e, "desc").to_string(),
            risk: e.get("risk").and_then(|x| x.as_str()).map(|s| s.to_string()),
            author: e.get("author").and_then(|x| x.as_str()).map(|s| s.to_string()),
            permissions: e.get("permissions").and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default(),
            source_id: source_id.to_string(),
            source_name: source_name.to_string(),
            third_party,
        });
    };
    if let Some(obj) = node.as_object() {
        for (name, e) in obj { if e.is_object() { add(name, e, out); } }
    } else if let Some(arr) = node.as_array() {
        for e in arr { add(s_of(e, "name"), e, out); }
    }
}
async fn fetch_manifest(app: &App, url: &str, timeout_secs: u64) -> Option<Value> {
    let index = github_index_url(url);
    let bust = if index.contains('?') { format!("&t={}", now_ms()) } else { format!("?t={}", now_ms()) };
    let resp = app.ctx.http.get(format!("{index}{bust}"))
        .header(header::USER_AGENT, format!("Musegram/{VERSION} TPM"))
        .timeout(Duration::from_secs(timeout_secs)).send().await.ok()?;
    if !resp.status().is_success() { return None; }
    let bytes = resp.bytes().await.ok()?;
    if bytes.len() > 16 * 1024 * 1024 { return None; }
    serde_json::from_slice(&bytes).ok()
}
/// 官方清单（拉取失败回退本地 plugins.json）+ 已注册第三方源，后者覆盖同名。
async fn fetch_catalog(app: &App, timeout_secs: u64) -> HashMap<String, CatalogEntry> {
    let mut catalog = HashMap::new();
    let official_url = std::env::var("MUSEGRAM_PLUGINS_INDEX_URL")
        .unwrap_or_else(|_| OFFICIAL_INDEX_URL.to_string());
    let official = match fetch_manifest(app, &official_url, timeout_secs).await {
        Some(v) => Some(v),
        None => std::fs::read(app.ctx.root.join("plugins.json")).ok()
            .and_then(|b| serde_json::from_slice(&b).ok()),
    };
    if let Some(v) = official { parse_manifest(&v, "official", "官方源", false, &mut catalog); }
    let state = tpm_state(app);
    if let Some(sources) = state["sources"].as_array() {
        for src in sources {
            let url = s_of(src, "url");
            if url.is_empty() { continue; }
            if let Some(v) = fetch_manifest(app, url, timeout_secs).await {
                let meta = v.get("source");
                let id = meta.and_then(|m| m.get("id")).and_then(|x| x.as_str())
                    .unwrap_or_else(|| s_of(src, "id"));
                let name = meta.and_then(|m| m.get("name")).and_then(|x| x.as_str())
                    .unwrap_or_else(|| s_of(src, "name"));
                parse_manifest(&v,
                    if id.is_empty() { "custom" } else { id },
                    if name.is_empty() { "第三方源" } else { name },
                    true, &mut catalog);
            }
        }
    }
    catalog
}
async fn download_plugin(app: &App, entry: &CatalogEntry) -> Result<String, String> {
    if !https_ok(&entry.url) { return Err("插件下载地址不是 HTTPS，已拒绝".into()); }
    let resp = app.ctx.http.get(&entry.url)
        .header(header::USER_AGENT, format!("Musegram/{VERSION} TPM"))
        .timeout(Duration::from_secs(30)).send().await
        .map_err(|e| format!("下载失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败: HTTP {}", resp.status().as_u16()));
    }
    if resp.content_length().map(|n| n as usize > MAX_PLUGIN_BYTES).unwrap_or(false) {
        return Err("插件文件超过 2MB 上限，已拒绝".into());
    }
    let bytes = resp.bytes().await.map_err(|e| format!("下载失败: {e}"))?;
    if bytes.len() > MAX_PLUGIN_BYTES { return Err("插件文件超过 2MB 上限，已拒绝".into()); }
    if let Some(expect) = &entry.sha256 {
        if sha256_hex(&bytes) != *expect {
            return Err("SHA-256 校验不通过，已拒绝写入".into());
        }
    }
    let content = String::from_utf8(bytes.to_vec())
        .map_err(|_| "插件文件不是 UTF-8 文本，已拒绝".to_string())?;
    if !is_plugin_source(&content) {
        return Err("下载内容非插件形态（无 Plugin 子类/cmdHandlers），已拒绝".into());
    }
    Ok(content)
}
/// 合并写入 state["plugins"][name] 记录（保留既有字段）。
fn tpm_record(state: &mut Value, name: &str, fields: Value) {
    if let Some(plugins) = state["plugins"].as_object_mut() {
        let entry = plugins.entry(name.to_string()).or_insert_with(|| json!({}));
        if !entry.is_object() { *entry = json!({}); }
        if let (Value::Object(dst), Value::Object(src)) = (entry, fields) {
            for (k, v) in src { dst.insert(k, v); }
        }
    }
}
fn outcome_json(name: &str, action: &str, enabled: bool, auto_kinds: &[&str],
                version: Option<&str>, remote_version: Option<&str>, third_party: bool,
                backup_path: Option<&str>, source_id: &str, source_name: &str,
                author: Option<&str>, risk: Option<&str>, permissions: &[String],
                pending_path: &str) -> Value {
    let mut o = json!({
        "name": name, "action": action, "enabled": enabled,
        "auto": !auto_kinds.is_empty(), "autoKinds": auto_kinds,
        "version": version, "remoteVersion": remote_version,
        "thirdParty": third_party, "warning": PENDING_NOTE,
        "sourceId": source_id, "sourceName": source_name,
        "permissions": permissions,
        "pendingCompile": true, "pendingPath": pending_path,
    });
    if let Some(b) = backup_path { o["backupPath"] = json!(b); }
    if let Some(a) = author { o["author"] = json!(a); }
    if let Some(r) = risk { o["risk"] = json!(r); }
    o
}

/// 全量更新核心（POST 同步版与 SSE 共用）：对每个已启用插件比对清单，
/// 有新版则下载校验后存入待编译目录。进度事件形状同旧版
/// {type:start/checking/updated/unchanged/failed,name,total,version?,backupPath?,error?}。
async fn tpm_update_all(app: &App, progress: &(dyn Fn(Value) + Sync))
    -> Result<Value, String>
{
    let _guard = app.tpm_lock.lock().await;
    let mut state = tpm_state(app);
    let mut targets: Vec<String> = app.registry.plugins.iter()
        .filter(|p| !p.builtin() && plugin_state(app, &state, p.name()) == "installed")
        .map(|p| p.name().to_string()).collect();
    if let Some(plugins) = state["plugins"].as_object() {
        for (name, rec) in plugins {
            let pending_enabled = s_of(rec, "pendingState") == "enabled"
                || (s_of(rec, "state") == "enabled" && pending_path(app, name, false).is_file());
            if pending_enabled && valid_plugin_name(name) && !targets.contains(name) {
                targets.push(name.clone());
            }
        }
    }
    targets.sort();
    progress(json!({"type": "start", "total": targets.len()}));
    let catalog = fetch_catalog(app, 20).await;
    let (mut updated, mut unchanged, mut failed, mut details, mut third_party) =
        (vec![], vec![], vec![], vec![], vec![]);
    for name in &targets {
        progress(json!({"type": "checking", "name": name, "total": targets.len()}));
        let entry = match catalog.get(name) {
            Some(e) => e.clone(),
            None => {
                // 清单无此插件：本地第三方/已下架，旧版计 unchanged + thirdParty
                third_party.push(json!(name));
                unchanged.push(json!(name));
                progress(json!({"type": "unchanged", "name": name}));
                continue;
            }
        };
        if entry.third_party { third_party.push(json!(name)); }
        let dest = pending_path(app, name, false);
        let existing = std::fs::read_to_string(&dest).ok();
        let stored_version = state["plugins"].get(name)
            .and_then(|r| r.get("version")).and_then(|v| v.as_str()).map(|s| s.to_string())
            .or_else(|| existing.as_deref().and_then(parse_version_header));
        // 已有待编译副本且清单版本不高于本地：不降级、不覆盖本地修改
        if existing.is_some() {
            if let (Some(remote), Some(local)) = (&entry.version, &stored_version) {
                if cmp_version(remote, local) <= 0 {
                    unchanged.push(json!(name));
                    progress(json!({"type": "unchanged", "name": name}));
                    continue;
                }
            }
        }
        match download_plugin(app, &entry).await {
            Ok(content) => {
                if existing.as_deref().map(|c| sha256_hex(c.as_bytes()))
                    == Some(sha256_hex(content.as_bytes()))
                {
                    unchanged.push(json!(name));
                    progress(json!({"type": "unchanged", "name": name}));
                    continue;
                }
                let backup = backup_pending(app, name, &dest);
                if let Err(e) = write_atomic(&dest, content.as_bytes()) {
                    let error = format!("写入待编译目录失败: {e}");
                    failed.push(json!({"name": name, "error": error}));
                    progress(json!({"type": "failed", "name": name, "error": error}));
                    continue;
                }
                let version = parse_version_header(&content).or_else(|| entry.version.clone());
                tpm_record(&mut state, name, json!({
                    "version": version, "url": entry.url, "desc": entry.desc,
                    "sha256": sha256_hex(content.as_bytes()),
                    "pendingState": "enabled",
                    "pendingPath": format!("{PENDING_DIR}/{name}.ts"),
                    "sourceId": entry.source_id, "_updatedAt": now_ms(),
                }));
                updated.push(json!(name));
                details.push(outcome_json(name, "updated", true,
                    &classify_auto(&content), version.as_deref(),
                    entry.version.as_deref(), entry.third_party,
                    backup.as_deref(), &entry.source_id, &entry.source_name,
                    entry.author.as_deref(), entry.risk.as_deref(),
                    &entry.permissions, &format!("{PENDING_DIR}/{name}.ts")));
                progress(json!({"type": "updated", "name": name,
                    "version": version, "backupPath": backup}));
            }
            Err(error) => {
                failed.push(json!({"name": name, "error": error}));
                progress(json!({"type": "failed", "name": name, "error": error}));
            }
        }
    }
    tpm_save(app, &state).map_err(|_| "保存 TPM 状态失败".to_string())?;
    Ok(json!({
        "updated": updated, "unchanged": unchanged, "failed": failed,
        "details": details, "thirdParty": third_party,
        "pendingCompile": updated, "note": PENDING_NOTE,
    }))
}
async fn tpm_update(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    match tpm_update_all(&app, &|_| {}).await {
        Ok(v) => ok(v),
        Err(e) => err(500, e),
    }
}
/// SSE：连接即触发全量更新，connected -> progress* -> done|error（同旧版）。
async fn tpm_update_stream(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let _ = tx.send("event: connected\ndata: {}\n\n".to_string());
        let tx_progress = tx.clone();
        let progress = move |v: Value| {
            let _ = tx_progress.send(format!("event: progress\ndata: {v}\n\n"));
        };
        match tpm_update_all(&app, &progress).await {
            Ok(_) => { let _ = tx.send("event: done\ndata: {}\n\n".to_string()); }
            Err(e) => {
                let _ = tx.send(format!("event: error\ndata: {}\n\n",
                    json!({"error": e})));
            }
        }
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|s| (Ok::<Bytes, std::io::Error>(Bytes::from(s)), rx))
    });
    let mut resp = axum::body::Body::from_stream(stream).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
    h.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

// ---------- TPM 上传检测/安装（待编译等价机制） ----------

struct UploadCandidate {
    file_name: String,
    name: String,
    size: usize,
    is_plugin: bool,
    installable: bool,
    reasons: Vec<String>,
    version: Option<String>,
    desc: String,
    commands: Vec<String>,
    auto_kinds: Vec<&'static str>,
    conflicts: Vec<String>,
    existing: &'static str, // enabled|disabled|available|builtin|none
    catalog_version: Option<String>,
    lands_disabled: Option<bool>,
}
impl UploadCandidate {
    fn to_json(&self) -> Value {
        json!({
            "fileName": self.file_name, "name": self.name,
            "size": self.size, "sizeBytes": self.size,
            "isPlugin": self.is_plugin, "installable": self.installable,
            "reasons": self.reasons, "version": self.version,
            "desc": self.desc, "commands": self.commands,
            "auto": !self.auto_kinds.is_empty(), "autoKinds": self.auto_kinds,
            "conflicts": self.conflicts, "existing": self.existing,
            "catalogVersion": self.catalog_version,
            "landsAs": match self.lands_disabled {
                Some(true) => json!("disabled"),
                Some(false) => json!("enabled"),
                None => Value::Null,
            },
            "conflictWithOfficial": self.existing == "available"
                || self.catalog_version.is_some(),
            "error": if self.reasons.is_empty() { Value::Null }
                     else { json!(self.reasons.join("；")) },
        })
    }
}
fn inspect_upload(app: &App, state: &Value, catalog: &HashMap<String, CatalogEntry>,
                  file_name: &str, content: &str) -> UploadCandidate {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or("").trim().to_string();
    let size = content.len();
    let (mut reasons, mut conflicts) = (Vec::new(), Vec::new());
    let mut name = String::new();
    let lower = base.to_lowercase();
    if !lower.ends_with(".ts") || lower.ends_with(".d.ts") {
        reasons.push("不是 .ts 插件文件".into());
    } else {
        name = base[..base.len() - 3].to_string();
        if !valid_plugin_name(&name) {
            reasons.push(format!("插件名不合规：{}（仅字母/数字/_/-，且以字母或数字开头）",
                if name.is_empty() { "(空)" } else { &name }));
            name = String::new();
        }
    }
    if size > MAX_PLUGIN_BYTES {
        reasons.push(format!("文件 {:.2} MB 超过单文件 2 MB 上限",
            size as f64 / 1024.0 / 1024.0));
    }
    if content.trim().is_empty() { reasons.push("文件内容为空".into()); }
    let is_plugin = is_plugin_source(content);
    if !content.trim().is_empty() && !is_plugin {
        reasons.push("非插件文件：未检测到 Plugin 子类与 cmdHandlers".into());
    }
    let auto_kinds = classify_auto(content);
    let commands = extract_commands(content);
    let entry = if name.is_empty() { None } else { catalog.get(&name) };
    let mut existing = "none";
    if !name.is_empty() {
        if app.registry.plugins.iter().any(|p| p.name() == name && p.builtin()) {
            existing = "builtin";
            reasons.push(format!(
                "与内置插件 {name} 同名，内置插件在设置页「内置插件」开关，不能上传覆盖"));
        } else {
            let enabled_copy = pending_path(app, &name, false);
            let disabled_copy = pending_path(app, &name, true);
            let compiled_enabled = app.registry.plugins.iter().any(|p| p.name() == name)
                && plugin_state(app, state, &name) == "installed";
            if compiled_enabled || enabled_copy.is_file() {
                existing = "enabled";
                conflicts.push(if enabled_copy.is_file()
                    && std::fs::read_to_string(&enabled_copy)
                        .map(|c| sha256_hex(c.as_bytes()) == sha256_hex(content.as_bytes()))
                        .unwrap_or(false) {
                    "与待编译版本内容相同，安装将原样覆盖".into()
                } else {
                    "将覆盖待编译副本（覆盖前自动备份到 backups/third-party/）；当前编译内置版本运行不变，下次构建后生效".into()
                });
            } else if disabled_copy.is_file()
                || plugin_state(app, state, &name) == "disabled" {
                existing = "disabled";
                conflicts.push("已安装但未启用，上传将覆盖待编译禁用副本（覆盖前自动备份），编译后仍需手动启用".into());
            } else if entry.is_some() {
                existing = "available";
                conflicts.push("官方源已有同名插件（未安装），上传版将作为本地第三方插件存入待编译目录".into());
            }
            if let Some(e) = entry {
                let src = if e.third_party {
                    format!("第三方源「{}」", e.source_name)
                } else { "官方源".to_string() };
                conflicts.push(format!("{src}清单中有同名插件{}，上传版不写入清单，后续全量更新可能覆盖上传版（覆盖前自动备份）",
                    e.version.as_deref().map(|v| format!(" v{v}")).unwrap_or_default()));
            }
            for cmd in &commands {
                if let Some(owner) = app.registry.plugins.iter()
                    .find(|p| p.name() != name && p.commands().contains(&cmd.as_str())) {
                    conflicts.push(format!("命令 .{cmd} 与已安装插件 {} 冲突", owner.name()));
                }
            }
        }
    }
    if !auto_kinds.is_empty() {
        conflicts.push(format!(
            "自动类插件（{}）：存入待编译禁用目录，编译后默认不启用，须在商城点「启用」或发 .tpm enable {} 手动启用",
            auto_kinds.join("/"), if name.is_empty() { "<name>" } else { &name }));
    }
    let installable = reasons.is_empty() && !name.is_empty() && is_plugin;
    let lands_disabled = if !installable { None }
        else if existing == "enabled" { Some(false) }
        else if !auto_kinds.is_empty() || existing == "disabled" { Some(true) }
        else { Some(false) };
    UploadCandidate {
        file_name: base, name, size, is_plugin, installable, reasons,
        version: parse_version_header(content), desc: desc_from_source(content),
        commands, auto_kinds, conflicts, existing,
        catalog_version: entry.and_then(|e| e.version.clone()), lands_disabled,
    }
}
fn normalize_upload_files(body: &Value) -> Result<Vec<(String, String)>, Response> {
    let files = body.get("files").and_then(|v| v.as_array());
    match files {
        Some(f) if !f.is_empty() => {
            if f.len() > 50 {
                return Err(err(400, format!(
                    "单批最多 50 个文件，本次 {} 个，请分批上传", f.len())));
            }
            Ok(f.iter().map(|x| (
                s_of(x, "fileName").to_string(),
                x.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string(),
            )).collect())
        }
        _ => Err(err(400, "缺少 files（请选择要上传的 .ts 文件）")),
    }
}
async fn tpm_upload_install(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, false) { return r; }
    let body = match body_obj(&bytes, 120 * 1024 * 1024) { Ok(v) => v, Err(r) => return r };
    let files = match normalize_upload_files(&body) { Ok(f) => f, Err(r) => return r };
    let _guard = app.tpm_lock.lock().await;
    let catalog = fetch_catalog(&app, 15).await;
    let mut state = tpm_state(&app);
    let (mut ok_list, mut failed, mut details) = (vec![], vec![], vec![]);
    let mut seen: Vec<String> = Vec::new();
    for (file_name, content) in &files {
        let label = if file_name.is_empty() { "(未命名文件)" } else { file_name.as_str() };
        let cand = inspect_upload(&app, &state, &catalog, file_name, content);
        if !cand.name.is_empty() && seen.contains(&cand.name) {
            failed.push(json!({"name": label,
                "error": format!("本批内重名插件 {}，已跳过后一份", cand.name)}));
            continue;
        }
        if !cand.name.is_empty() { seen.push(cand.name.clone()); }
        if !cand.installable {
            failed.push(json!({"name": label, "error": format!("{}：{}",
                if cand.file_name.is_empty() { label } else { &cand.file_name },
                if cand.reasons.is_empty() { "不可安装".to_string() }
                else { cand.reasons.join("；") })}));
            continue;
        }
        let land_disabled = cand.lands_disabled.unwrap_or(false);
        let dest = pending_path(&app, &cand.name, land_disabled);
        let other = pending_path(&app, &cand.name, !land_disabled);
        let mut backup = backup_pending(&app, &cand.name, &dest);
        if other.is_file() {
            // 另一态副本将被移除，同样先备份
            if let Some(b) = backup_pending(&app, &cand.name, &other) {
                if backup.is_none() { backup = Some(b); }
            }
        }
        if let Err(e) = write_atomic(&dest, content.as_bytes()) {
            failed.push(json!({"name": label,
                "error": format!("写入待编译目录失败: {e}")}));
            continue;
        }
        if other.is_file() { let _ = std::fs::remove_file(&other); }
        let compiled = app.registry.plugins.iter().any(|p| p.name() == cand.name);
        let rel = format!("{}/{}.ts",
            if land_disabled { PENDING_DISABLED_DIR } else { PENDING_DIR }, cand.name);
        tpm_record(&mut state, &cand.name, json!({
            "state": if land_disabled { "disabled" } else { "enabled" },
            "pendingState": if land_disabled { "disabled" } else { "enabled" },
            "version": cand.version, "desc": cand.desc,
            "sha256": sha256_hex(content.as_bytes()),
            "pendingPath": rel, "sourceId": "upload", "_updatedAt": now_ms(),
        }));
        ok_list.push(json!(cand.name));
        details.push(outcome_json(&cand.name,
            if land_disabled { "installed-disabled" }
            else if cand.existing == "enabled" { "updated" } else { "remote" },
            // enabled 如实反映当前运行态：仅编译内置且已启用者为 true，
            // 新上传插件编译前未加载（见 warning/note）。
            compiled && !land_disabled
                && plugin_state(&app, &state, &cand.name) == "installed",
            &cand.auto_kinds, cand.version.as_deref(),
            cand.catalog_version.as_deref(), true, backup.as_deref(),
            "upload", "本地上传", None, None, &[], &rel));
    }
    if let Err(r) = tpm_save(&app, &state) { return r; }
    ok(json!({"ok": ok_list, "failed": failed, "details": details,
        "pendingCompile": ok_list, "note": PENDING_NOTE}))
}

// ---------- Sub-Store 数据恢复（原始 .tgz 流，Owner） ----------

fn current_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status").unwrap_or_default()
        .lines().find(|l| l.starts_with("Uid:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse().ok()).unwrap_or(1)
}
fn run_cmd_status(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program).args(args)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .status().map(|s| s.success()).unwrap_or(false)
}
fn sub_run_mode() -> &'static str {
    if run_cmd_output("systemctl", &["is-active", "sub-store-node"])
        .map(|o| o.trim() == "active").unwrap_or(false) {
        return "node";
    }
    if run_cmd_output("docker", &["ps", "--format", "{{.Names}}"])
        .map(|o| o.lines().any(|l| l.trim() == "sub-store")).unwrap_or(false) {
        return "docker";
    }
    "none"
}
/// 校验并恢复 .tgz（同旧 subRestore：条目全在 sub-store-data/ 下、
/// 无链接/特殊文件、条目 ≤20000、解压 ≤2GB；停服务→换目录→起服务，
/// 任一步失败回滚旧数据）。返回 (HTTP 状态, 错误信息)。
fn sub_restore_blocking(bytes: Bytes) -> Result<(), (u16, String)> {
    let staging = PathBuf::from(format!("/root/.sub-restore-{}-{}",
        std::process::id(), now_ms()));
    let result = (|| -> Result<(), (u16, String)> {
        std::fs::create_dir_all(&staging)
            .map_err(|e| (500, format!("创建暂存目录失败: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&staging,
                std::fs::Permissions::from_mode(0o700));
        }
        let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
        let mut archive = tar::Archive::new(decoder);
        archive.set_preserve_permissions(false);
        archive.set_unpack_xattrs(false);
        let entries = archive.entries()
            .map_err(|e| (400, format!("备份不是有效的 .tgz: {e}")))?;
        let (mut count, mut total_bytes) = (0usize, 0u64);
        for entry in entries {
            let mut entry = entry
                .map_err(|e| (400, format!("备份读取失败: {e}")))?;
            count += 1;
            if count > 20000 { return Err((400, "备份条目数异常".into())); }
            let path = entry.path()
                .map_err(|e| (400, format!("备份含非法路径: {e}")))?.to_path_buf();
            let comps: Vec<String> = path.components().map(|c| match c {
                std::path::Component::Normal(s) => Some(s.to_string_lossy().to_string()),
                _ => None,
            }).collect::<Option<Vec<_>>>()
                .ok_or_else(|| (400, format!("备份含非法路径: {}", path.display())))?;
            if comps.first().map(|s| s.as_str()) != Some("sub-store-data") {
                return Err((400, format!("备份含非法路径: {}", path.display())));
            }
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err((400, "备份含链接/特殊文件，已拒绝".into()));
            }
            total_bytes += entry.header().size().unwrap_or(0);
            if total_bytes > 2 * 1024 * 1024 * 1024 {
                return Err((400, "解压后数据过大（>2GB），已拒绝".into()));
            }
            entry.unpack_in(&staging)
                .map_err(|e| (400, format!("备份解压失败: {e}")))?;
        }
        if count == 0 { return Err((400, "备份条目数异常".into())); }
        let staged = staging.join("sub-store-data");
        if !staged.is_dir() {
            return Err((400, "备份内无 sub-store-data 目录".into()));
        }
        let mode = sub_run_mode();
        let stop_ok = match mode {
            "node" => run_cmd_status("systemctl", &["stop", "sub-store-node"]),
            "docker" => { run_cmd_status("docker", &["stop", "sub-store"]); true }
            _ => true,
        };
        if !stop_ok {
            return Err((500, "停止 Sub-Store 服务失败，未动数据".into()));
        }
        let data_dir = PathBuf::from("/root/sub-store-data");
        let old_backup = PathBuf::from(format!(
            "/root/sub-store-data.bak-restore-{}", now_ms()));
        let had_old = data_dir.exists();
        let swap = (|| -> std::io::Result<()> {
            if had_old { std::fs::rename(&data_dir, &old_backup)?; }
            std::fs::rename(&staged, &data_dir)
        })();
        let start_ok = swap.is_ok() && match mode {
            "node" => run_cmd_status("systemctl", &["start", "sub-store-node"]),
            "docker" => run_cmd_status("docker", &["start", "sub-store"]),
            _ => true,
        };
        if swap.is_err() || !start_ok {
            // 回滚旧数据并尝试重启
            let _ = std::fs::remove_dir_all(&data_dir);
            if had_old && old_backup.exists() {
                let _ = std::fs::rename(&old_backup, &data_dir);
            }
            match mode {
                "node" => { run_cmd_status("systemctl", &["start", "sub-store-node"]); }
                "docker" => { run_cmd_status("docker", &["start", "sub-store"]); }
                _ => {}
            }
            return Err((500, if swap.is_err() {
                "替换数据目录失败，已回滚旧数据".into()
            } else {
                "恢复后启动 Sub-Store 失败，已回滚旧数据".into()
            }));
        }
        if had_old { let _ = std::fs::remove_dir_all(&old_backup); }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}
async fn tools_sub_restore(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "sub") { return r; }
    if current_uid() != 0 { return err(403, "需要 Linux root 权限"); }
    if bytes.is_empty() { return err(400, "备份文件为空"); }
    if bytes.len() > 512 * 1024 * 1024 {
        return err(413, "备份文件过大（上限 512MB）");
    }
    match tokio::task::spawn_blocking(move || sub_restore_blocking(bytes)).await {
        Ok(Ok(())) => ok(json!({"ok": true})),
        Ok(Err((status, msg))) => err(status, msg),
        Err(e) => err(500, format!("恢复任务失败: {e}")),
    }
}

// ---------- sunremove 工具（被自己踢掉的用户，Owner） ----------

use grammers_client::peer::Peer;
use grammers_client::tl::{enums, functions, types};
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};

/// 有封禁管理权限的超级群/频道信息（创建者或 adminRights.banUsers），
/// 普通群/无权限/已离开一律 None（同旧 canUnban）。
fn can_unban_channel(t: &grammers_client::tl::types::Channel)
    -> Option<(String, &'static str, bool, Option<i32>)>
{
    if t.left { return None; }
    let ban = matches!(&t.admin_rights,
        Some(enums::ChatAdminRights::Rights(x)) if x.ban_users);
    if !t.creator && !ban { return None; }
    Some((t.title.clone(), if t.broadcast { "频道" } else { "群组" },
          t.creator, t.participants_count))
}
fn can_unban_peer(peer: &Peer) -> Option<(String, &'static str, bool, Option<i32>)> {
    match peer {
        Peer::Group(g) => match &g.raw {
            enums::Chat::Channel(t) => can_unban_channel(t),
            _ => None,
        },
        Peer::Channel(c) => can_unban_channel(&c.raw),
        _ => None,
    }
}
async fn tools_sunremove_groups(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "sunremove") { return r; }
    let mut items: Vec<Value> = Vec::new();
    let mut dialogs = app.ctx.client.iter_dialogs();
    let mut scanned = 0usize;
    loop {
        match dialogs.next().await {
            Ok(Some(d)) => {
                scanned += 1;
                if scanned > 500 { break; }
                if let Some((title, kind, creator, members)) = can_unban_peer(&d.peer) {
                    items.push(json!({
                        "id": d.peer_id().bot_api_dialog_id()
                            .unwrap_or_else(|| d.peer_id().bare_id_unchecked()).to_string(),
                        "title": title, "kind": kind, "admin": true,
                        "creator": creator, "members": members,
                    }));
                }
            }
            Ok(None) => break,
            Err(e) => return err(502, format!("获取对话列表失败: {e}")),
        }
    }
    items.sort_by(|a, b| {
        b_of(b, "creator").cmp(&b_of(a, "creator"))
            .then_with(|| s_of(a, "title").cmp(s_of(b, "title")))
    });
    ok(json!({"items": items}))
}
/// 服务端复查：chatId 合法、是超级群/频道、且有封禁管理权限。
/// 返回带 access_hash 的 PeerRef（优先对话列表，兜底 GetChannels）。
async fn sunremove_resolve(app: &App, chat_id: &str) -> Result<PeerRef, Response> {
    let id: i64 = chat_id.parse()
        .map_err(|_| err(400, "群组 ID 无效"))?;
    if chat_id.is_empty() || !chat_id.chars().enumerate()
        .all(|(i, c)| c.is_ascii_digit() || (i == 0 && c == '-')) {
        return Err(err(400, "群组 ID 无效"));
    }
    let pid = PeerId::from_bot_api_dialog_id(id)
        .ok_or_else(|| err(400, "群组 ID 无效"))?;
    if pid.kind() != PeerKind::Channel {
        return Err(err(403,
            "无权限：你不是该群组/频道的管理员，或没有封禁管理权限"));
    }
    let mut dialogs = app.ctx.client.iter_dialogs();
    let mut scanned = 0usize;
    loop {
        match dialogs.next().await {
            Ok(Some(d)) => {
                scanned += 1;
                if scanned > 500 { break; }
                if d.peer_id() == pid {
                    if can_unban_peer(&d.peer).is_none() {
                        return Err(err(403,
                            "无权限：你不是该群组/频道的管理员，或没有封禁管理权限"));
                    }
                    return Ok(d.peer_ref());
                }
            }
            Ok(None) => break,
            Err(e) => return Err(err(502, format!("获取对话列表失败: {e}"))),
        }
    }
    // 不在最近 500 对话内：ambient ref + GetChannels 复查权限
    let peer_ref = pid.to_ambient_ref();
    let res = app.ctx.client.invoke(&functions::channels::GetChannels {
        id: vec![peer_ref.into()],
    }).await.map_err(|e| err(502, format!("获取群组信息失败: {e}")))?;
    let chats = match res {
        enums::messages::Chats::Chats(c) => c.chats,
        enums::messages::Chats::Slice(c) => c.chats,
    };
    for chat in &chats {
        if let enums::Chat::Channel(t) = chat {
            if can_unban_channel(t).is_some() {
                let auth = t.access_hash.map(PeerAuth::from_hash).unwrap_or_default();
                return Ok(PeerRef { id: pid, auth });
            }
        }
    }
    Err(err(403, "无权限：你不是该群组/频道的管理员，或没有封禁管理权限"))
}
struct SunTarget { id: i64, name: String, username: String, peer_ref: PeerRef }
/// 收集被自己踢掉的用户（每页 200、上限 10000，先收集再解除防跳过）。
async fn collect_sun_targets(app: &App, chat: PeerRef)
    -> Result<Vec<SunTarget>, Response>
{
    let mut targets: Vec<SunTarget> = Vec::new();
    let mut seen: Vec<i64> = Vec::new();
    let mut offset = 0i32;
    loop {
        let res = app.ctx.client.invoke(&functions::channels::GetParticipants {
            channel: chat.into(),
            filter: types::ChannelParticipantsKicked { q: String::new() }.into(),
            offset, limit: 200, hash: 0,
        }).await.map_err(|e| err(502, format!("获取封禁列表失败: {e}")))?;
        let page = match res {
            enums::channels::ChannelParticipants::Participants(p) => p,
            _ => break,
        };
        if page.participants.is_empty() { break; }
        let page_len = page.participants.len();
        let users: HashMap<i64, (String, String, Option<i64>)> = page.users.iter()
            .filter_map(|u| match u {
                enums::User::User(t) => Some((t.id, (
                    [t.first_name.clone(), t.last_name.clone()].into_iter()
                        .flatten().collect::<Vec<_>>().join(" "),
                    t.username.clone().unwrap_or_default(),
                    t.access_hash,
                ))),
                _ => None,
            }).collect();
        for p in &page.participants {
            if let enums::ChannelParticipant::Banned(b) = p {
                if b.kicked_by != app.ctx.me_id { continue; }
                if let enums::Peer::User(u) = &b.peer {
                    let uid = u.user_id;
                    if seen.contains(&uid) { continue; }
                    seen.push(uid);
                    let (name, username, hash) = users.get(&uid).cloned()
                        .unwrap_or_default();
                    let peer_ref = match hash {
                        Some(h) if h != 0 => PeerRef {
                            id: PeerId::user_unchecked(uid),
                            auth: PeerAuth::from_hash(h),
                        },
                        _ => PeerId::user_unchecked(uid).to_ambient_ref(),
                    };
                    targets.push(SunTarget { id: uid, name, username, peer_ref });
                    if targets.len() >= 10000 { return Ok(targets); }
                }
            }
        }
        offset += page_len as i32;
        if page_len < 200 { break; }
    }
    Ok(targets)
}
async fn tools_sunremove_preview(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "sunremove") { return r; }
    let chat_id = q1(&query_pairs(&uri), "chatId").unwrap_or_default();
    let chat = match sunremove_resolve(&app, &chat_id).await {
        Ok(c) => c, Err(r) => return r,
    };
    match collect_sun_targets(&app, chat).await {
        Ok(targets) => ok(json!({
            "count": targets.len(),
            "items": targets.iter().take(200).map(|t| json!({
                "id": t.id.to_string(), "name": t.name, "username": t.username,
            })).collect::<Vec<_>>(),
            "truncated": targets.len() > 200,
        })),
        Err(r) => r,
    }
}
async fn tools_sunremove_run(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Response {
    if let Err(r) = require(&app, &headers, true) { return r; }
    if let Err(r) = tool_plugin_gate(&app, "sunremove") { return r; }
    let body = match body_obj(&bytes, JSON_LIMIT) { Ok(v) => v, Err(r) => return r };
    // 旧版 String(body.chatId || "")：数字也接受
    let chat_id = match body.get("chatId") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let chat = match sunremove_resolve(&app, &chat_id).await {
        Ok(c) => c, Err(r) => return r,
    };
    let targets = match collect_sun_targets(&app, chat).await {
        Ok(t) => t, Err(r) => return r,
    };
    let empty_rights = types::ChatBannedRights {
        view_messages: false, send_messages: false, send_media: false,
        send_stickers: false, send_gifs: false, send_games: false,
        send_inline: false, embed_links: false, send_polls: false,
        change_info: false, invite_users: false, pin_messages: false,
        manage_topics: false, send_photos: false, send_videos: false,
        send_roundvideos: false, send_audios: false, send_voices: false,
        send_docs: false, send_plain: false, edit_rank: false,
        send_reactions: false, manage_linked_peers: false,
        until_date: 0,
    };
    let (mut count, mut failed) = (0usize, 0usize);
    for t in &targets {
        let participant: enums::InputPeer = t.peer_ref.into();
        match app.ctx.client.invoke(&functions::channels::EditBanned {
            channel: chat.into(),
            participant,
            banned_rights: empty_rights.clone().into(),
        }).await {
            Ok(_) => count += 1,
            Err(_) => failed += 1,
        }
    }
    ok(json!({"count": count, "failed": failed, "total": targets.len()}))
}

// ---------- 路由与启动 ----------

fn router(app: App) -> Router {
    let inner = Router::new()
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
        .route("/api/tpm/update", post(tpm_update))
        .route("/api/tpm/update/stream", get(tpm_update_stream))
        .route("/api/tpm/source", get(tpm_source_get).post(tpm_source_post))
        .route("/api/tpm/source-file/{name}", get(tpm_source_file))
        .route("/api/tpm/upload/inspect", post(tpm_upload_inspect))
        .route("/api/tpm/upload/install", post(tpm_upload_install))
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
        .route("/api/tools/sub/restore", post(tools_sub_restore))
        .route("/api/tools/entities", get(tools_entities))
        .route("/api/tools/sunremove/groups", get(tools_sunremove_groups))
        .route("/api/tools/sunremove/preview", get(tools_sunremove_preview))
        .route("/api/tools/sunremove/run", post(tools_sunremove_run))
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
        .with_state(app.clone());
    // cors_and_log 须在内层路由匹配前改写尾斜杠 URI，故用外层
    // Router 包裹：外层中间件先规范化，再交内层按新路径路由。
    Router::new()
        .fallback_service(inner)
        .layer(middleware::from_fn_with_state(app, cors_and_log))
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
        tpm_lock: Arc::new(tokio::sync::Mutex::new(())),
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

// 67 条 API + OPTIONS 预检 + /app-manifest.json + 静态/SPA 均已实现，无 501。
// TPM 更新/上传为待编译目录等价机制（动态 TS 已取消），见 tpm_update_all。

#[cfg(test)]
mod panel_fix_tests {
    use super::*;
    #[test]
    fn trailing_slash_normalized() {
        assert_eq!(normalized_uri(&"/api/me/".parse().unwrap()).unwrap().path(), "/api/me");
        assert_eq!(normalized_uri(&"/api/settings/alias/?x=1".parse().unwrap()).unwrap().to_string(),
                   "/api/settings/alias?x=1");
        assert_eq!(normalized_uri(&"//".parse().unwrap()).unwrap().path(), "/");
        assert!(normalized_uri(&"/api/me".parse().unwrap()).is_none());
        assert!(normalized_uri(&"/".parse().unwrap()).is_none());
    }
    #[test]
    fn cors_same_host_any_port() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("panel.example.com"));
        h.insert(header::ORIGIN, HeaderValue::from_static("https://panel.example.com:8443"));
        assert!(cors_allowed(&h).is_some());
        h.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example.com:8443"));
        assert!(cors_allowed(&h).is_none());
        h.insert(header::HOST, HeaderValue::from_static("[::1]:8787"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://[::1]:3000"));
        assert!(cors_allowed(&h).is_some());
    }
    #[test]
    fn clean_patch_lists_stay_arrays() {
        let schema = vec![
            field("tags", "标签", "tag-list"),
            field("users", "用户", "user-list"),
        ];
        let patch = clean_patch(&schema, &json!({
            "tags": ["a", "b"], "users": [{"id": 1, "name": "x"}],
        }));
        assert_eq!(patch["tags"], json!(["a", "b"]));
        assert_eq!(patch["users"], json!([{"id": 1, "name": "x"}]));
        let patch = clean_patch(&schema, &json!({
            "tags": "a, b\nc", "users": "[{\"id\":2}]",
        }));
        assert_eq!(patch["tags"], json!(["a", "b", "c"]));
        assert_eq!(patch["users"], json!([{"id": 2}]));
    }
}

#[cfg(test)]
mod webapp_tests {
    use super::*;
    #[test]
    fn embedded_shell_renders_and_manifest_matches() {
        let html = String::from_utf8(rendered_index()).unwrap();
        assert!(!html.contains("__MG_SHELL__"));
        assert!(html.contains(&format!("app.js?v={VERSION}-{}", &sha256_hex(WEBAPP_APP_JS.as_bytes())[..12])));
        assert!(html.contains(&format!("styles.css?v={VERSION}-{}", &sha256_hex(WEBAPP_STYLES.as_bytes())[..12])));
        let sig = format!("{VERSION}|{}|{}", sha256_hex(WEBAPP_APP_JS.as_bytes()), sha256_hex(WEBAPP_STYLES.as_bytes()));
        assert!(html.contains(&format!("name=\"mg-shell\" content=\"{sig}\"")));
        for name in ["index.html", "app.js", "styles.css", "sw.js", "logo-circle.png"] {
            assert!(embedded_webapp(name).map(|b| !b.is_empty()).unwrap_or(false), "{name}");
        }
    }
}
