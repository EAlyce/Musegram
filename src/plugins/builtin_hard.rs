//! 第2组内置难件：collectbot / kitt / leech / panel(命令侧) / sudo / sure /
//! switch / theme / tpm(编译内置启停三态)。
//! 语义对齐 musegram-current/src/plugin/*.ts；做不到处返回明确错误，不假装成功。
use crate::plugin::{Cmd, Ctx, Plugin};
use async_trait::async_trait;
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::tl;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(CollectBot::new()),
        Arc::new(Kitt),
        Arc::new(Leech),
        Arc::new(Panel),
        Arc::new(Sudo),
        Arc::new(Sure),
        Arc::new(Switch),
        Arc::new(Theme),
        Arc::new(Tpm),
    ]
}

// ───────────────────────── 通用 ─────────────────────────

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn code(s: &str) -> String { format!("<code>{}</code>", esc(s)) }
fn now_ms() -> i64 { chrono::Utc::now().timestamp_millis() }
fn now_s() -> i64 { chrono::Utc::now().timestamp() }

fn prefixes(ctx: &Ctx) -> Vec<String> {
    if let Ok(v) = std::env::var("MUSEGRAM_PREFIX") {
        let p: Vec<String> = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        if !p.is_empty() { return p; }
    }
    if let Ok(env) = std::fs::read_to_string(ctx.root.join(".env")) {
        for line in env.lines() {
            if let Some(v) = line.strip_prefix("MUSEGRAM_PREFIX=") {
                let p: Vec<String> = v.trim().trim_matches('"').split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                if !p.is_empty() { return p; }
            }
        }
    }
    vec![".".to_string()]
}
fn main_prefix(ctx: &Ctx) -> String { prefixes(ctx).into_iter().next().unwrap_or_else(|| ".".into()) }

/// 内置插件分类（对齐 utils/builtinPlugins.ts）：(name,label,core,auto,self_use)
pub const BUILTINS: &[(&str, &str, bool, bool, bool)] = &[
    ("help", "帮助", true, false, false),
    ("panel", "Bot 面板", true, false, false),
    ("tpm", "插件管理器", true, false, false),
    ("prefix", "命令前缀", true, false, false),
    ("alias", "命令别名", true, false, false),
    ("reload", "重启", true, false, false),
    ("update", "框架更新", true, false, false),
    ("bf", "备份恢复", false, false, false),
    ("debug", "调试", false, false, false),
    ("exec", "执行系统命令", false, false, false),
    ("kitt", "K.I.T.T 触发器", false, true, false),
    ("leech", "Leech 下载", false, false, false),
    ("loglevel", "日志级别", false, false, false),
    ("memory", "内存监控", false, true, false),
    ("ping", "Ping", false, false, false),
    ("re", "复读", false, false, false),
    ("sendLog", "发送日志", false, false, false),
    ("sudo", "Sudo 权限", false, true, false),
    ("sure", "Sure 代发权限", false, true, false),
    ("switch", "版本切换", false, false, false),
    ("theme", "主题转换", false, true, false),
    ("watchdog", "掉线看门狗", false, true, false),
    ("collectbot", "收藏接管", false, true, true),
    ("dig", "DNS 查询", false, false, true),
    ("keep_online", "保活心跳", false, true, true),
];
fn builtin_info(name: &str) -> Option<&'static (&'static str, &'static str, bool, bool, bool)> {
    BUILTINS.iter().find(|b| b.0 == name)
}
const BUILTIN_CFG: &str = "assets/builtin/config.json";

fn builtin_cfg(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(BUILTIN_CFG);
    if !v.is_object() { v = json!({}); }
    // 一次性迁移（对齐原版）：已有安装且未迁移时，auto 非自用内置保持开启。
    if v.get("autoDefaultsMigrated").and_then(|x| x.as_bool()) != Some(true) {
        let existing = ctx.root.join("config.json").exists()
            || std::fs::read_dir(ctx.root.join("assets"))
                .map(|mut d| d.any(|e| e.map(|e| e.file_name() != "builtin").unwrap_or(false)))
                .unwrap_or(false);
        if existing {
            let disabled: HashSet<String> = arr_strs(v.get("disabled")).into_iter().collect();
            let mut enabled = arr_strs(v.get("enabled"));
            for b in BUILTINS {
                if b.3 && !b.2 && !b.4 && !disabled.contains(b.0) && !enabled.iter().any(|x| x == b.0) {
                    enabled.push(b.0.to_string());
                }
            }
            if let Some(o) = v.as_object_mut() {
                o.insert("enabled".into(), json!(enabled));
                o.insert("autoDefaultsMigrated".into(), json!(true));
            }
            let _ = ctx.store.set(BUILTIN_CFG, v.clone());
        }
    }
    v
}
fn arr_strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}
fn builtin_enabled(ctx: &Ctx, name: &str) -> bool {
    let Some(info) = builtin_info(name) else { return false };
    if info.2 { return true; }
    let cfg = builtin_cfg(ctx);
    let disabled = arr_strs(cfg.get("disabled"));
    let enabled = arr_strs(cfg.get("enabled"));
    if disabled.iter().any(|x| x == name) { return false; }
    if info.3 || info.4 { return enabled.iter().any(|x| x == name); }
    true
}
fn set_builtin_enabled(ctx: &Ctx, name: &str, enable: bool) -> anyhow::Result<()> {
    let info = builtin_info(name).ok_or_else(|| anyhow::anyhow!("不是内置插件: {name}"))?;
    if info.2 { anyhow::bail!("插件 {name} 为核心内置，始终启用"); }
    let mut cfg = builtin_cfg(ctx);
    let mut disabled: Vec<String> = arr_strs(cfg.get("disabled")).into_iter().filter(|x| x != name).collect();
    let mut enabled: Vec<String> = arr_strs(cfg.get("enabled")).into_iter().filter(|x| x != name).collect();
    if enable {
        if info.3 || info.4 { enabled.push(name.to_string()); }
    } else if !(info.3 || info.4) {
        disabled.push(name.to_string());
    }
    disabled.sort(); enabled.sort();
    if let Some(o) = cfg.as_object_mut() {
        o.insert("disabled".into(), json!(disabled));
        o.insert("enabled".into(), json!(enabled));
    }
    ctx.store.set(BUILTIN_CFG, cfg)
}

fn obj_mut(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() { *v = json!({}); }
    v.as_object_mut().unwrap()
}
fn get_arr<'a>(v: &'a Value, key: &str) -> Vec<Value> {
    v.get(key).and_then(|x| x.as_array()).cloned().unwrap_or_default()
}

type PeerRef = grammers_session::types::PeerRef;
async fn peer_ref_of(ctx: &Ctx, msg: &Message) -> Option<PeerRef> {
    let _ = ctx;
    match msg.peer() {
        Some(p) => p.to_ref().await.ok().flatten(),
        None => None,
    }
}
fn sender_bare(msg: &Message) -> Option<i64> { msg.sender_id().map(|p| p.bare_id_unchecked()) }
fn peer_bare(msg: &Message) -> Option<i64> { Some(msg.peer_id().bare_id_unchecked()) }

async fn get_reply_msg(ctx: &Ctx, msg: &Message) -> Option<Message> {
    let rid = msg.reply_to_message_id()?;
    let pref = peer_ref_of(ctx, msg).await?;
    let msgs = ctx.client.get_messages_by_id(pref, &[rid]).await.ok()?;
    msgs.into_iter().next().flatten()
}

/// 以主人身份在同一对话重发（sudo/sure/kitt run 的分发路径：
/// 核心收到自己发出的命令消息后按主人 ID 触发 on_command）。
async fn send_own(ctx: &Ctx, msg: &Message, text: &str) -> anyhow::Result<Message> {
    let pref = peer_ref_of(ctx, msg).await
        .ok_or_else(|| anyhow::anyhow!("无法解析当前对话 peer"))?;
    Ok(ctx.client.send_message(pref, text).await?)
}

async fn resolve_username(ctx: &Ctx, name: &str) -> Option<(i64, String, PeerRef)> {
    let peer = ctx.client.resolve_username(name.trim_start_matches('@')).await.ok().flatten()?;
    let id = peer.id().bare_id_unchecked();
    let display = peer.name().unwrap_or_default().to_string();
    let pref = peer.to_ref().await.ok().flatten()?;
    Some((id, display, pref))
}

/// 解析 add/del 目标：显式 @username/数字 id，或回复消息的发送者。
async fn resolve_target(ctx: &Ctx, msg: &Message, token: Option<&str>) -> Result<(i64, String), String> {
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        if let Ok(id) = t.parse::<i64>() {
            return Ok((id, format!("<a href=\"tg://user?id={id}\">{id}</a>")));
        }
        return match resolve_username(ctx, t).await {
            Some((id, name, _)) => Ok((id, format!("{} <a href=\"tg://user?id={id}\">{id}</a>", esc(&name)))),
            None => Err("无法获取用户信息".to_string()),
        };
    }
    let reply = get_reply_msg(ctx, msg).await.ok_or("请回复目标用户的消息或带上 uid/@username".to_string())?;
    let uid = sender_bare(&reply).ok_or("无法获取用户 ID".to_string())?;
    let name = reply.sender().map(|p| p.name().unwrap_or_default().to_string()).unwrap_or_default();
    Ok((uid, format!("{} <a href=\"tg://user?id={uid}\">{uid}</a>", esc(&name)).trim().to_string()))
}

async fn send_long(ctx: &Ctx, msg: &Message, text: &str) {
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        if cur.len() + line.len() + 1 > 3900 && !cur.is_empty() {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() { cur.push('\n'); }
        cur.push_str(line);
    }
    if !cur.is_empty() || chunks.is_empty() { chunks.push(cur); }
    for (i, c) in chunks.iter().enumerate() {
        if i == 0 {
            let _ = ctx.edit_or_reply(msg, c).await;
        } else {
            let _ = msg.reply(c.as_str()).await;
        }
    }
}

fn media_kind(msg: &Message) -> Option<&'static str> {
    match msg.media()? {
        Media::Photo(_) => Some("photo"),
        Media::Document(d) => Some(if d.mime_type().unwrap_or("").starts_with("video/") { "video" } else { "document" }),
        _ => None,
    }
}
fn media_key(msg: &Message) -> Option<String> {
    match msg.media()? {
        Media::Photo(p) => Some(format!("photo:{}", p.id())),
        Media::Document(d) => Some(format!("doc:{}", d.id())),
        _ => None,
    }
}

// ───────────────────────── collectbot ─────────────────────────

fn collect_category(ext: &str) -> &'static str {
    match ext {
        ".apk" => "安卓APK",
        ".exe" | ".msi" => "安装包",
        ".zip" | ".7z" | ".rar" | ".tar" | ".gz" => "压缩包",
        ".jpg" | ".jpeg" | ".png" | ".gif" | ".webp" | ".heic" => "图片",
        ".mp4" | ".mkv" | ".ts" | ".mov" | ".webm" | ".avi" => "视频",
        ".mp3" | ".flac" | ".ogg" | ".wav" | ".m4a" => "音频",
        ".pdf" | ".txt" | ".md" | ".epub" | ".docx" | ".xlsx" | ".pptx" => "文档",
        _ => "其他",
    }
}
fn collect_bot_id() -> Option<i64> {
    std::env::var("COLLECTBOT_BOT_ID").ok().and_then(|v| v.trim().parse().ok())
}
fn collect_base() -> PathBuf {
    PathBuf::from(std::env::var("COLLECTBOT_BASE_DIR").unwrap_or_else(|_| "/root/Openlist".into()))
}
fn collect_state_dir(ctx: &Ctx) -> PathBuf {
    std::env::var("COLLECTBOT_STATE_DIR").map(PathBuf::from)
        .unwrap_or_else(|_| ctx.root.join("assets/collectbot"))
}
fn fmt_size(n: u64) -> String {
    if n >= 1_048_576 { format!("{:.1} MB", n as f64 / 1_048_576.0) }
    else { format!("{} KB", ((n as f64 / 1024.0).round() as u64).max(1)) }
}

struct CollectBot {
    sem: Arc<tokio::sync::Semaphore>,
    reg_lock: Arc<tokio::sync::Mutex<()>>,
    scanning: Arc<std::sync::Mutex<bool>>,
}
impl CollectBot {
    fn new() -> Self {
        Self {
            sem: Arc::new(tokio::sync::Semaphore::new(3)),
            reg_lock: Arc::new(tokio::sync::Mutex::new(())),
            scanning: Arc::new(std::sync::Mutex::new(false)),
        }
    }
    fn registry(ctx: &Ctx) -> Value {
        let p = collect_state_dir(ctx).join("processed.json");
        std::fs::read_to_string(&p).ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}))
    }
    async fn mark_processed(&self, ctx: &Ctx, msg_id: i32, dest: &Path, size: u64, kind: &str) {
        let _g = self.reg_lock.lock().await;
        let mut reg = Self::registry(ctx);
        obj_mut(&mut reg).insert(msg_id.to_string(), json!({
            "dest": dest.to_string_lossy(), "size": size, "kind": kind,
            "at": chrono::Utc::now().to_rfc3339(),
        }));
        let dir = collect_state_dir(ctx);
        let _ = std::fs::create_dir_all(&dir);
        let tmp = dir.join("processed.json.tmp");
        if std::fs::write(&tmp, reg.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("processed.json"));
        }
    }
    async fn bot_peer_ref(ctx: &Ctx, bot_id: i64) -> Option<PeerRef> {
        let mut dialogs = ctx.client.iter_dialogs();
        while let Ok(Some(d)) = dialogs.next().await {
            if d.peer_id().bare_id_unchecked() == bot_id {
                return Some(d.peer_ref());
            }
        }
        grammers_session::types::PeerId::user(bot_id).map(|p| p.to_ambient_ref())
    }
    async fn bot_notify(ctx: &Ctx, text: &str, edit_id: Option<i64>) -> Option<i64> {
        let owner: i64 = std::env::var("COLLECTBOT_OWNER_ID").ok()?.parse().ok()?;
        if owner == 0 { return None; }
        let token = {
            let src_path = std::env::var("COLLECTBOT_TOKEN_SOURCE")
                .unwrap_or_else(|_| "/opt/tg-collect/bot.py".into());
            let src = std::fs::read_to_string(src_path).ok()?;
            let re = regex::Regex::new(r#"TOKEN\s*=\s*["']([^"']+)["']"#).ok()?;
            re.captures(&src)?.get(1)?.as_str().to_string()
        };
        let (method, body) = match edit_id {
            Some(mid) => ("editMessageText", json!({"chat_id": owner, "message_id": mid, "parse_mode": "HTML", "text": text})),
            None => ("sendMessage", json!({"chat_id": owner, "parse_mode": "HTML", "text": text})),
        };
        for attempt in 0..3 {
            if attempt > 0 { tokio::time::sleep(std::time::Duration::from_secs(attempt * 2)).await; }
            let r = ctx.http.post(format!("https://api.telegram.org/bot{token}/{method}"))
                .json(&body).timeout(std::time::Duration::from_secs(15)).send().await;
            if let Ok(resp) = r {
                if let Ok(j) = resp.json::<Value>().await {
                    if j.get("ok").and_then(|x| x.as_bool()) == Some(true) {
                        return j.pointer("/result/message_id").and_then(|x| x.as_i64()).or(edit_id);
                    }
                    if let Some(ra) = j.pointer("/parameters/retry_after").and_then(|x| x.as_u64()) {
                        tokio::time::sleep(std::time::Duration::from_secs(ra)).await;
                    }
                }
            }
        }
        None
    }
    /// 下载保存一条媒体消息；返回 (dest,size,kind)。已收录返回 None。
    async fn save_media(&self, ctx: &Ctx, msg: &Message, quiet: bool) -> anyhow::Result<Option<(PathBuf, u64, &'static str)>> {
        let kind = media_kind(msg).ok_or_else(|| anyhow::anyhow!("无媒体"))?;
        if Self::registry(ctx).get(msg.id().to_string()).is_some() { return Ok(None); }
        let (mut file_name, mime, total) = match msg.media() {
            Some(Media::Document(d)) => (
                d.name().unwrap_or("").to_string(),
                d.mime_type().unwrap_or("").to_string(),
                d.size().unwrap_or(0) as u64,
            ),
            Some(Media::Photo(p)) => (String::new(), "image/jpeg".to_string(), p.size().unwrap_or(0) as u64),
            _ => (String::new(), String::new(), 0),
        };
        const MAX: u64 = 4 * 1024 * 1024 * 1024;
        if total > MAX { anyhow::bail!("文件过大 ({})，超过上限 4 GB，已跳过", fmt_size(total)); }
        if file_name.is_empty() {
            let ext0 = if mime.starts_with("video/") { ".mp4" }
                else if mime.starts_with("audio/") { ".mp3" }
                else if mime.starts_with("image/") { ".jpg" } else { "" };
            file_name = format!("file_{}_{}{}", now_ms(), msg.id(), ext0);
        }
        file_name = Path::new(&file_name.replace('\\', "/"))
            .file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        if file_name.is_empty() || file_name == "." || file_name == ".." {
            file_name = format!("file_{}_{}", now_ms(), msg.id());
        }
        let ext = Path::new(&file_name).extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
        let cat = collect_category(&ext);
        let dir = collect_base().join(cat);
        std::fs::create_dir_all(&dir)?;
        // 原子预留目标路径（wx 占位），同名自动加后缀
        let stem = Path::new(&file_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let mut dest: Option<PathBuf> = None;
        for cand in [
            file_name.clone(),
            format!("{stem}_{}{ext}", msg.id()),
            format!("{stem}_{}_{}{ext}", msg.id(), now_ms()),
            format!("{stem}_{}_{:06x}{ext}", msg.id(), rand::random::<u32>() & 0xffffff),
        ] {
            let p = dir.join(&cand);
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(_) => { dest = Some(p); break; }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let dest = dest.ok_or_else(|| anyhow::anyhow!("无法预留目标路径"))?;
        let short: String = file_name.chars().take(40).collect();
        let note_id = if quiet { None } else {
            Self::bot_notify(ctx, &format!("⏳ 下载中 · {}{}", esc(&short),
                if total > 0 { format!(" ({})", fmt_size(total)) } else { String::new() }), None).await
        };
        let part = dest.with_extension(format!("{}.{:06x}.part", msg.id(), rand::random::<u32>() & 0xffffff));
        let _permit = self.sem.acquire().await.unwrap();
        let mut cur = msg.clone();
        let mut last_err: Option<anyhow::Error> = None;
        let mut saved: u64 = 0;
        for attempt in 1..=3 {
            let _ = std::fs::remove_file(&part);
            match cur.download_media(&part).await {
                Ok(true) => {
                    let size = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                    if size == 0 {
                        last_err = Some(anyhow::anyhow!("下载为空（attempt {attempt}/3）"));
                    } else if size > MAX {
                        let _ = std::fs::remove_file(&part);
                        last_err = Some(anyhow::anyhow!("文件过大 ({})，超过上限 4 GB，已删除", fmt_size(size)));
                        break;
                    } else { saved = size; last_err = None; break; }
                }
                Ok(false) => { last_err = Some(anyhow::anyhow!("消息无可下载媒体")); break; }
                Err(e) => { last_err = Some(e.into()); }
            }
            if attempt < 3 {
                tokio::time::sleep(std::time::Duration::from_secs(attempt * 2)).await;
                // 刷新消息拿新 file reference
                if let Some(pref) = peer_ref_of(ctx, &cur).await {
                    if let Ok(msgs) = ctx.client.get_messages_by_id(pref, &[cur.id()]).await {
                        if let Some(Some(fresh)) = msgs.into_iter().next() { cur = fresh; }
                    }
                }
            }
        }
        if let Some(e) = last_err {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&dest);
            let err_text = format!("❌ 保存失败: {} · {}", esc(&short), esc(&e.to_string()));
            if Self::bot_notify(ctx, &err_text, note_id).await.is_none() && !quiet {
                let _ = Self::bot_notify(ctx, &err_text, None).await;
            }
            return Err(e);
        }
        std::fs::rename(&part, &dest)?;
        self.mark_processed(ctx, msg.id(), &dest, saved, kind).await;
        let rel = dest.strip_prefix(collect_base()).unwrap_or(&dest).to_string_lossy().replace('\\', "/");
        let base_url = std::env::var("COLLECTBOT_PUBLIC_BASE_URL").unwrap_or_else(|_| "https://example.com/".into());
        let link = format!("{}{}", base_url, rel.split('/').map(|s| url_encode(s)).collect::<Vec<_>>().join("/"));
        let text = format!("✅ <a href=\"{}\">{}</a> ({})", esc(&link),
            esc(&format!("{cat}/{}", dest.file_name().unwrap_or_default().to_string_lossy())), fmt_size(saved));
        if Self::bot_notify(ctx, &text, note_id).await.is_none() {
            let _ = Self::bot_notify(ctx, &text, None).await;
        }
        Ok(Some((dest, saved, kind)))
    }
    async fn scan(&self, ctx: &Ctx, since_ms: i64, label: &str) -> (usize, usize, usize, usize) {
        // (scanned, media, skipped, saved)
        let Some(bot_id) = collect_bot_id() else { return (0, 0, 0, 0) };
        {
            let mut g = self.scanning.lock().unwrap();
            if *g { return (0, 0, 0, 0); }
            *g = true;
        }
        let result = async {
            let Some(pref) = Self::bot_peer_ref(ctx, bot_id).await else {
                anyhow::bail!("无法解析收藏 bot 实体 {bot_id}");
            };
            let reg = Self::registry(ctx);
            let mut found: Vec<Message> = Vec::new();
            let (mut scanned, mut media) = (0usize, 0usize);
            let mut iter = ctx.client.iter_messages(pref).limit(3000);
            while let Some(m) = iter.next().await? {
                if m.date().as_second() * 1000 < since_ms { continue; }
                scanned += 1;
                if !m.outgoing() || media_kind(&m).is_none() { continue; }
                media += 1;
                found.push(m);
            }
            found.sort_by_key(|m| m.id());
            let mut skipped = 0usize;
            let mut saved = 0usize;
            for m in &found {
                if reg.get(m.id().to_string()).is_some() { skipped += 1; continue; }
                match self.save_media(ctx, m, true).await {
                    Ok(Some(_)) => saved += 1,
                    Ok(None) => skipped += 1,
                    Err(e) => eprintln!("[collectbot] 补收失败 msg={}: {e}", m.id()),
                }
            }
            eprintln!("[collectbot] 历史扫描({label}): 扫 {scanned} 媒体 {media} 跳过 {skipped} 保存 {saved}");
            Ok::<_, anyhow::Error>((scanned, media, skipped, saved))
        }.await;
        *self.scanning.lock().unwrap() = false;
        result.unwrap_or_else(|e| { eprintln!("[collectbot] 历史扫描失败({label}): {e}"); (0, 0, 0, 0) })
    }
}
fn url_encode(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

#[async_trait]
impl Plugin for CollectBot {
    fn name(&self) -> &'static str { "collectbot" }
    fn desc(&self) -> &'static str { "收藏 bot 接管：监听媒体下载归类到 OpenList，5 分钟补扫" }
    fn commands(&self) -> &'static [&'static str] { &["collectscan"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "收藏 bot 接管（默认关闭，须在内置插件中手动启用）\n.collectscan [分钟] - 手动补扫最近 N 分钟（默认 180）\n.collectscan compare <源> - 对比诊断（只读）\n自动行为：监听收藏 bot 媒体、每 5 分钟补扫、启动补扫，下载归类到 OpenList\n单文件上限 4GB；需环境变量 COLLECTBOT_BOT_ID 等配置，未配置时不动作".into()
    }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "collectbot") || collect_bot_id().is_none() { return Ok(()); }
        let this = CollectBot { sem: self.sem.clone(), reg_lock: self.reg_lock.clone(), scanning: self.scanning.clone() };
        let ctx = ctx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            this.scan(&ctx, now_ms() - 180 * 60 * 1000, "启动").await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                if builtin_enabled(&ctx, "collectbot") {
                    this.scan(&ctx, now_ms() - 20 * 60 * 1000, "定时").await;
                }
            }
        });
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "collectbot") { return Ok(()); }
        let Some(bot_id) = collect_bot_id() else { return Ok(()) };
        if peer_bare(msg) != Some(bot_id) || !msg.outgoing() || media_kind(msg).is_none() { return Ok(()); }
        // 注：原版经 workbench durable inbox 入队；Rust 核心无 workbench，
        // 这里直接下载 + processed 登记去重，崩溃窗口靠 5 分钟补扫兜底。
        if let Err(e) = self.save_media(ctx, msg, false).await {
            eprintln!("[collectbot] 保存失败 msg={}: {e}", msg.id());
        }
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "collectbot") { return Ok(()); }
        let parts: Vec<&str> = cmd.args.split_whitespace().collect();
        if parts.first() == Some(&"compare") {
            let Some(src) = parts.get(1) else {
                ctx.edit_or_reply(cmd.msg, "用法: .collectscan compare <源>").await?;
                return Ok(());
            };
            let bot_id = collect_bot_id().ok_or_else(|| anyhow::anyhow!("未配置 COLLECTBOT_BOT_ID"))?;
            let bot_ref = Self::bot_peer_ref(ctx, bot_id).await
                .ok_or_else(|| anyhow::anyhow!("无法解析收藏 bot 实体 {bot_id}"))?;
            let mut bot_keys: HashSet<String> = HashSet::new();
            let mut iter = ctx.client.iter_messages(bot_ref).limit(3000);
            while let Some(m) = iter.next().await? {
                if let Some(k) = media_key(&m) { bot_keys.insert(k); }
            }
            let src_ref = if let Ok(id) = src.parse::<i64>() {
                Self::bot_peer_ref(ctx, id).await
            } else {
                resolve_username(ctx, src).await.map(|(_, _, r)| r)
            }.ok_or_else(|| anyhow::anyhow!("无法解析源 {src}"))?;
            // shift 定向备份 pendingIds 优先（与原版一致）
            let mut src_msgs: Vec<Message> = Vec::new();
            let shift_path = ctx.root.join("assets/shift/shift_v2.jsonl");
            let mut pending: Vec<i32> = Vec::new();
            if let Ok(text) = std::fs::read_to_string(&shift_path) {
                for line in text.lines() {
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        if let Some(backups) = v.get("backups").and_then(|b| b.as_object()) {
                            for t in backups.values() {
                                if t.get("sourceLabel").and_then(|x| x.as_str()) == Some(src) {
                                    if let Some(ids) = t.get("pendingIds").and_then(|x| x.as_array()) {
                                        pending = ids.iter().filter_map(|x| x.as_i64().map(|n| n as i32)).collect();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !pending.is_empty() {
                for chunk in pending.chunks(100) {
                    if let Ok(msgs) = ctx.client.get_messages_by_id(src_ref, chunk).await {
                        src_msgs.extend(msgs.into_iter().flatten());
                    }
                }
            } else {
                let mut iter = ctx.client.iter_messages(src_ref).limit(3000);
                while let Some(m) = iter.next().await? { src_msgs.push(m); }
            }
            let src_media: Vec<&Message> = src_msgs.iter().filter(|m| media_kind(m).is_some()).collect();
            let missing: Vec<String> = src_media.iter()
                .filter(|m| media_key(m).map(|k| !bot_keys.contains(&k)).unwrap_or(false))
                .map(|m| format!("{}:{}", m.id(), media_kind(m).unwrap_or("?"))).collect();
            ctx.edit_or_reply(cmd.msg, &format!("对比 {src}：源媒体 {}，缺 {} 条{}",
                src_media.len(), missing.len(),
                if missing.is_empty() { String::new() } else { format!("\n{}", missing.join(", ")) })).await?;
            return Ok(());
        }
        let minutes: i64 = parts.first().and_then(|s| s.parse().ok())
            .filter(|n| *n > 0).map(|n: i64| n.min(60 * 24 * 30)).unwrap_or(180);
        ctx.edit_or_reply(cmd.msg, &format!("⏳ 扫描收藏 bot 最近 {minutes} 分钟历史补收媒体…")).await?;
        let (_scanned, media, skipped, saved) = self.scan(ctx, now_ms() - minutes * 60 * 1000, "手动").await;
        ctx.edit_or_reply(cmd.msg, &format!("✅ 补收保存 {saved} 条（媒体 {media}，已收录跳过 {skipped}）")).await?;
        Ok(())
    }
}

// ───────────────────────── kitt ─────────────────────────
// 规则存储与原版一致；JS 执行为简单表达式子集（见 eval_expr），
// 子集外语法明确报错并跳过该任务，不假装执行。

const KITT_CFG: &str = "assets/kitt/kitt_config.json";

#[derive(Clone, Debug, PartialEq)]
enum Val { Null, Bool(bool), Num(f64), Str(String), Arr(Vec<Val>) }
impl Val {
    fn truthy(&self) -> bool {
        match self {
            Val::Null => false,
            Val::Bool(b) => *b,
            Val::Num(n) => *n != 0.0 && !n.is_nan(),
            Val::Str(s) => !s.is_empty(),
            Val::Arr(_) => true,
        }
    }
    fn to_string_js(&self) -> String {
        match self {
            Val::Null => "null".into(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => if n.fract() == 0.0 { format!("{}", *n as i64) } else { n.to_string() },
            Val::Str(s) => s.clone(),
            Val::Arr(a) => a.iter().map(|v| v.to_string_js()).collect::<Vec<_>>().join(","),
        }
    }
}

struct KittEnv {
    text: String,
    msg_id: i64,
    outgoing: bool,
    peer_id: i64,
    sender_id: i64,
    sender_name: String,
    sender_username: Option<String>,
    chat_name: String,
    reply_text: Option<String>,
}
impl KittEnv {
    fn from_msg(msg: &Message) -> Self {
        let (username, name) = match msg.sender() {
            Some(Peer::User(u)) => (u.username().map(|s| s.to_string()), u.full_name()),
            Some(p) => (None, p.name().unwrap_or_default().to_string()),
            None => (None, String::new()),
        };
        Self {
            text: msg.text().to_string(),
            msg_id: msg.id() as i64,
            outgoing: msg.outgoing(),
            peer_id: peer_bare(msg).unwrap_or(0),
            sender_id: sender_bare(msg).unwrap_or(0),
            sender_name: name,
            sender_username: username,
            chat_name: msg.peer().map(|p| p.name().unwrap_or_default().to_string()).unwrap_or_default(),
            reply_text: None,
        }
    }
    fn lookup(&self, path: &[String]) -> Result<Val, String> {
        let joined = path.join(".");
        Ok(match joined.as_str() {
            "msg.text" | "msg.message" => Val::Str(self.text.clone()),
            "msg.id" => Val::Num(self.msg_id as f64),
            "msg.out" | "msg.outgoing" => Val::Bool(self.outgoing),
            "msg.chatId" | "msg.peerId" | "chat.id" => Val::Num(self.peer_id as f64),
            "msg.senderId" | "sender.id" => Val::Num(self.sender_id as f64),
            "sender.username" | "msg.sender.username" => self.sender_username.clone().map(Val::Str).unwrap_or(Val::Null),
            "sender.firstName" | "sender.name" | "msg.sender.firstName" => Val::Str(self.sender_name.clone()),
            "chat.title" | "chat.name" => Val::Str(self.chat_name.clone()),
            "msg.fwdFrom" | "msg.forward" => Val::Null, // grammers 高层 API 未暴露转发头，按无转发处理
            "isEdited" => Val::Bool(false),
            "reply.text" | "reply.message" => self.reply_text.clone().map(Val::Str).unwrap_or(Val::Null),
            "undefined" | "null" => Val::Null,
            "true" => Val::Bool(true),
            "false" => Val::Bool(false),
            _ => return Err(format!("不支持的标识符: {joined}（kitt Rust 子集）")),
        })
    }
}

struct ExprParser<'a> {
    chars: Vec<char>,
    pos: usize,
    env: &'a KittEnv,
}
impl<'a> ExprParser<'a> {
    fn new(src: &str, env: &'a KittEnv) -> Self {
        Self { chars: src.chars().collect(), pos: 0, env }
    }
    fn skip_ws(&mut self) { while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() { self.pos += 1; } }
    fn peek(&mut self) -> Option<char> { self.skip_ws(); self.chars.get(self.pos).copied() }
    fn eat(&mut self, s: &str) -> bool {
        self.skip_ws();
        let sc: Vec<char> = s.chars().collect();
        if self.chars.len() - self.pos >= sc.len() && self.chars[self.pos..self.pos + sc.len()] == sc[..] {
            // 避免把 === 吃成 == 后残留、把 && 吃成 & 等
            self.pos += sc.len();
            true
        } else { false }
    }
    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.eat(s) { Ok(()) } else { Err(format!("期望 {s}，位置 {}", self.pos)) }
    }
    fn parse(&mut self) -> Result<Val, String> {
        let v = self.parse_ternary()?;
        self.skip_ws();
        if self.pos < self.chars.len() {
            return Err(format!("不支持的语法，残留: {}", self.chars[self.pos..].iter().collect::<String>()));
        }
        Ok(v)
    }
    fn parse_ternary(&mut self) -> Result<Val, String> {
        let cond = self.parse_or()?;
        if self.eat("?") && !self.eat(".") {
            let a = self.parse_ternary()?;
            self.expect(":")?;
            let b = self.parse_ternary()?;
            return Ok(if cond.truthy() { a } else { b });
        }
        Ok(cond)
    }
    fn parse_or(&mut self) -> Result<Val, String> {
        let mut v = self.parse_and()?;
        while self.eat("||") {
            let r = self.parse_and()?;
            v = if v.truthy() { v } else { r };
        }
        Ok(v)
    }
    fn parse_and(&mut self) -> Result<Val, String> {
        let mut v = self.parse_cmp()?;
        while self.eat("&&") {
            let r = self.parse_cmp()?;
            v = if v.truthy() { r } else { v };
        }
        Ok(v)
    }
    fn parse_cmp(&mut self) -> Result<Val, String> {
        let mut v = self.parse_add()?;
        loop {
            let op = if self.eat("===") { "===" } else if self.eat("!==") { "!==" }
                else if self.eat("==") { "==" } else if self.eat("!=") { "!=" }
                else if self.eat(">=") { ">=" } else if self.eat("<=") { "<=" }
                else if self.eat(">") { ">" } else if self.eat("<") { "<" } else { break };
            let r = self.parse_add()?;
            v = Val::Bool(match op {
                "===" | "==" => val_eq(&v, &r),
                "!==" | "!=" => !val_eq(&v, &r),
                ">" => val_num(&v) > val_num(&r),
                "<" => val_num(&v) < val_num(&r),
                ">=" => val_num(&v) >= val_num(&r),
                _ => val_num(&v) <= val_num(&r),
            });
        }
        Ok(v)
    }
    fn parse_add(&mut self) -> Result<Val, String> {
        let mut v = self.parse_mul()?;
        loop {
            if self.eat("+") {
                let r = self.parse_mul()?;
                v = match (&v, &r) {
                    (Val::Str(_), _) | (_, Val::Str(_)) => Val::Str(format!("{}{}", v.to_string_js(), r.to_string_js())),
                    _ => Val::Num(val_num(&v) + val_num(&r)),
                };
            } else if self.eat("-") {
                let r = self.parse_mul()?;
                v = Val::Num(val_num(&v) - val_num(&r));
            } else { break; }
        }
        Ok(v)
    }
    fn parse_mul(&mut self) -> Result<Val, String> {
        let mut v = self.parse_unary()?;
        loop {
            if self.eat("*") { let r = self.parse_unary()?; v = Val::Num(val_num(&v) * val_num(&r)); }
            else if self.eat("/") { let r = self.parse_unary()?; v = Val::Num(val_num(&v) / val_num(&r)); }
            else if self.eat("%") { let r = self.parse_unary()?; v = Val::Num(val_num(&v) % val_num(&r)); }
            else { break; }
        }
        Ok(v)
    }
    fn parse_unary(&mut self) -> Result<Val, String> {
        if self.eat("!") { return Ok(Val::Bool(!self.parse_unary()?.truthy())); }
        if self.eat("-") { return Ok(Val::Num(-val_num(&self.parse_unary()?))); }
        if self.eat("await") { return self.parse_unary(); }
        self.parse_postfix()
    }
    fn parse_postfix(&mut self) -> Result<Val, String> {
        let mut v = self.parse_primary()?;
        loop {
            // 方法调用 .includes/.startsWith/.endsWith/.toString/.length
            let save = self.pos;
            if self.eat(".") || self.eat("?.") {
                let name = self.parse_ident()?;
                match name.as_str() {
                    "length" => {
                        v = Val::Num(match &v {
                            Val::Str(s) => s.chars().count() as f64,
                            Val::Arr(a) => a.len() as f64,
                            _ => return Err("length 仅支持字符串/数组".into()),
                        });
                        continue;
                    }
                    "includes" | "startsWith" | "endsWith" | "toString" | "trim" | "toLowerCase" | "toUpperCase" => {
                        self.expect("(")?;
                        let arg = if self.peek() == Some(')') { Val::Null } else { self.parse_ternary()? };
                        self.expect(")")?;
                        v = match name.as_str() {
                            "includes" => Val::Bool(match &v {
                                Val::Arr(a) => a.iter().any(|x| val_eq(x, &arg)),
                                Val::Str(s) => s.contains(&arg.to_string_js()),
                                _ => false,
                            }),
                            "startsWith" => Val::Bool(v.to_string_js().starts_with(&arg.to_string_js())),
                            "endsWith" => Val::Bool(v.to_string_js().ends_with(&arg.to_string_js())),
                            "trim" => Val::Str(v.to_string_js().trim().to_string()),
                            "toLowerCase" => Val::Str(v.to_string_js().to_lowercase()),
                            "toUpperCase" => Val::Str(v.to_string_js().to_uppercase()),
                            _ => Val::Str(v.to_string_js()),
                        };
                        continue;
                    }
                    _ => { self.pos = save; break; }
                }
            } else { break; }
        }
        Ok(v)
    }
    fn parse_ident(&mut self) -> Result<String, String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.chars.len()
            && (self.chars[self.pos].is_alphanumeric() || self.chars[self.pos] == '_' || self.chars[self.pos] == '$') {
            self.pos += 1;
        }
        if start == self.pos { return Err(format!("期望标识符，位置 {}", self.pos)); }
        Ok(self.chars[start..self.pos].iter().collect())
    }
    fn parse_string(&mut self, quote: char) -> Result<Val, String> {
        // 当前字符为引号
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.chars.len() {
            let c = self.chars[self.pos];
            if c == '\\' && self.pos + 1 < self.chars.len() {
                let n = self.chars[self.pos + 1];
                out.push(match n { 'n' => '\n', 't' => '\t', 'r' => '\r', other => other });
                self.pos += 2;
                continue;
            }
            if quote == '`' && c == '$' && self.chars.get(self.pos + 1) == Some(&'{') {
                self.pos += 2;
                let v = self.parse_ternary()?;
                self.expect("}")?;
                out.push_str(&v.to_string_js());
                continue;
            }
            if c == quote { self.pos += 1; return Ok(Val::Str(out)); }
            out.push(c);
            self.pos += 1;
        }
        Err("字符串未闭合".into())
    }
    fn parse_primary(&mut self) -> Result<Val, String> {
        self.skip_ws();
        let Some(c) = self.chars.get(self.pos).copied() else { return Err("表达式意外结束".into()) };
        if c == '(' {
            self.pos += 1;
            let v = self.parse_ternary()?;
            self.expect(")")?;
            return Ok(v);
        }
        if c == '[' {
            self.pos += 1;
            let mut items = Vec::new();
            if self.peek() != Some(']') {
                loop {
                    items.push(self.parse_ternary()?);
                    if !self.eat(",") { break; }
                }
            }
            self.expect("]")?;
            return Ok(Val::Arr(items));
        }
        if c == '\'' || c == '"' || c == '`' {
            return self.parse_string(c);
        }
        if c.is_ascii_digit() || (c == '.' && self.chars.get(self.pos + 1).map(|x| x.is_ascii_digit()).unwrap_or(false)) {
            let start = self.pos;
            while self.pos < self.chars.len()
                && (self.chars[self.pos].is_ascii_digit() || self.chars[self.pos] == '.') {
                self.pos += 1;
            }
            let s: String = self.chars[start..self.pos].iter().collect();
            return s.parse::<f64>().map(Val::Num).map_err(|_| format!("数字解析失败: {s}"));
        }
        if c == '/' {
            return Err("正则字面量不在 kitt Rust 子集内".into());
        }
        // 标识符路径 / 特殊函数
        let first = self.parse_ident()?;
        if first == "dayjs" {
            self.expect("(")?; self.expect(")")?;
            self.expect(".")?;
            let m = self.parse_ident()?;
            self.expect("(")?; self.expect(")")?;
            let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
            let now = chrono::Utc::now().with_timezone(&tz);
            use chrono::{Datelike, Timelike};
            return Ok(Val::Num(match m.as_str() {
                "day" => now.weekday().num_days_from_sunday() as f64,
                "hour" => now.hour() as f64,
                "minute" => now.minute() as f64,
                "date" => now.day() as f64,
                "month" => (now.month() - 1) as f64,
                "year" => now.year() as f64,
                _ => return Err(format!("dayjs().{m}() 不在子集内")),
            }));
        }
        if first == "Date" {
            self.expect(".")?;
            let m = self.parse_ident()?;
            if m == "now" {
                self.expect("(")?; self.expect(")")?;
                return Ok(Val::Num(now_ms() as f64));
            }
            return Err(format!("Date.{m} 不在子集内"));
        }
        if first == "formatEntity" {
            // (await formatEntity(msg.sender)).display 的内层；display 在 postfix 外处理不了，
            // 这里直接返回展示字符串，.display 由调用方剥离（见 eval_expr 预处理）
            self.expect("(")?;
            let _ = self.parse_ternary()?;
            self.expect(")")?;
            return Ok(Val::Str(format!("{} <a href=\"tg://user?id={}\">{}</a>",
                esc(&self.env.sender_name), self.env.sender_id, self.env.sender_id)));
        }
        let mut path = vec![first];
        loop {
            let save = self.pos;
            if self.eat("?.") || self.eat(".") {
                match self.parse_ident() {
                    Ok(name) => {
                        // 方法名交给 postfix
                        if ["includes", "startsWith", "endsWith", "toString", "length", "trim", "toLowerCase", "toUpperCase"].contains(&name.as_str()) {
                            self.pos = save;
                            break;
                        }
                        path.push(name);
                    }
                    Err(_) => { self.pos = save; break; }
                }
            } else { break; }
        }
        self.env.lookup(&path)
    }
}
fn val_eq(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Num(x), Val::Str(s)) | (Val::Str(s), Val::Num(x)) => s.parse::<f64>().map(|y| *x == y).unwrap_or(false),
        _ => a == b,
    }
}
fn val_num(v: &Val) -> f64 {
    match v {
        Val::Num(n) => *n,
        Val::Bool(b) => if *b { 1.0 } else { 0.0 },
        Val::Str(s) => s.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}
fn eval_expr(src: &str, env: &KittEnv) -> Result<Val, String> {
    let mut s = src.trim().trim_end_matches(';').trim().to_string();
    if let Some(rest) = s.strip_prefix("return ") { s = rest.trim().to_string(); }
    // (await formatEntity(x)).display -> formatEntity(x)
    s = s.replace("(await formatEntity(", "formatEntity(").replace(")).display", ")");
    ExprParser::new(&s, env).parse()
}

/// 按分号切语句（尊重引号/模板/括号层级）
fn split_stmts(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' { if let Some(n) = chars.next() { cur.push(n); } }
            else if c == q { quote = None; }
            continue;
        }
        match c {
            '\'' | '"' | '`' => { quote = Some(c); cur.push(c); }
            '(' | '[' | '{' => { depth += 1; cur.push(c); }
            ')' | ']' | '}' => { depth -= 1; cur.push(c); }
            ';' if depth <= 0 => { out.push(std::mem::take(&mut cur)); }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() { out.push(cur); }
    out.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

/// 提取 call(...) 的第一个参数原文（对象字面量取 message/text 字段表达式）
fn first_arg(stmt: &str) -> Option<String> {
    let open = stmt.find('(')?;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut chars = stmt[open..].char_indices();
    let mut end = None;
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' { let _ = chars.next(); }
            else if c == q { quote = None; }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => { depth -= 1; if depth == 0 { end = Some(open + i); break; } }
            _ => {}
        }
    }
    let inner = &stmt[open + 1..end?];
    let inner = inner.trim();
    if inner.starts_with('{') {
        for key in ["message:", "text:"] {
            if let Some(pos) = inner.find(key) {
                let rest = inner[pos + key.len()..].trim();
                // 取到顶层逗号或结尾 }
                let mut d = 0i32;
                let mut q: Option<char> = None;
                for (i, c) in rest.char_indices() {
                    if let Some(qq) = q {
                        if c == qq { q = None; }
                        continue;
                    }
                    match c {
                        '\'' | '"' | '`' => q = Some(c),
                        '(' | '[' | '{' => d += 1,
                        ')' | ']' => d -= 1,
                        '}' if d == 0 => return Some(rest[..i].trim().to_string()),
                        ',' if d == 0 => return Some(rest[..i].trim().to_string()),
                        _ => {}
                    }
                }
                return Some(rest.trim_end_matches('}').trim().to_string());
            }
        }
        return None;
    }
    // 顶层逗号前
    let mut d = 0i32;
    let mut q: Option<char> = None;
    for (i, c) in inner.char_indices() {
        if let Some(qq) = q { if c == qq { q = None; } continue; }
        match c {
            '\'' | '"' | '`' => q = Some(c),
            '(' | '[' | '{' => d += 1,
            ')' | ']' | '}' => d -= 1,
            ',' if d == 0 => return Some(inner[..i].trim().to_string()),
            _ => {}
        }
    }
    Some(inner.to_string())
}

async fn kitt_exec_action(ctx: &Ctx, msg: &Message, env: &KittEnv, action: &str) -> Result<(), String> {
    for raw in split_stmts(action) {
        let mut stmt = raw.trim().to_string();
        // try { ... } catch (e) {} 剥壳（内部失败忽略，与原版语义一致）
        let mut ignore_err = false;
        if stmt.starts_with("try") {
            if let (Some(a), Some(b)) = (stmt.find('{'), stmt.rfind('}')) {
                // 取第一个 {...} 块
                let mut d = 0i32;
                let mut end = b;
                for (i, c) in stmt[a..].char_indices() {
                    match c { '{' => d += 1, '}' => { d -= 1; if d == 0 { end = a + i; break; } } _ => {} }
                }
                stmt = stmt[a + 1..end].trim().to_string();
                ignore_err = true;
                // 块内可能多语句，递归
                let r = Box::pin(kitt_exec_action(ctx, msg, env, &stmt)).await;
                if r.is_err() && !ignore_err { return r; }
                continue;
            }
        }
        let s = stmt.trim_start_matches("await ").trim();
        let result: Result<(), String> = async {
            if s.starts_with("msg.reply") || s.starts_with("msg.respond") {
                let arg = first_arg(s).ok_or("msg.reply 参数解析失败")?;
                let text = eval_expr(&arg, env)?.to_string_js();
                msg.reply(text.as_str()).await.map_err(|e| e.to_string())?;
            } else if s.starts_with("msg.edit") {
                let arg = first_arg(s).ok_or("msg.edit 参数解析失败")?;
                let text = eval_expr(&arg, env)?.to_string_js();
                msg.edit(text.as_str()).await.map_err(|e| e.to_string())?;
            } else if s.starts_with("msg.delete") {
                msg.delete().await.map_err(|e| e.to_string())?;
            } else if s.starts_with("run(") || s.starts_with("run (") {
                let arg = first_arg(s).ok_or("run 参数解析失败")?;
                let text = eval_expr(&arg, env)?.to_string_js();
                send_own(ctx, msg, &text).await.map_err(|e| e.to_string())?;
            } else if s.starts_with("sleep(") {
                let arg = first_arg(s).ok_or("sleep 参数解析失败")?;
                let ms = val_num(&eval_expr(&arg, env)?).max(0.0) as u64;
                tokio::time::sleep(std::time::Duration::from_millis(ms.min(60_000))).await;
            } else if s.is_empty() {
            } else {
                return Err(format!("不支持的执行语句（kitt Rust 子集）: {}", &s[..s.len().min(80)]));
            }
            Ok(())
        }.await;
        if let Err(e) = result {
            if !ignore_err { return Err(e); }
        }
    }
    Ok(())
}

struct Kitt;
#[async_trait]
impl Plugin for Kitt {
    fn name(&self) -> &'static str { "kitt" }
    fn desc(&self) -> &'static str { "K.I.T.T 高级触发器：JS 匹配 -> 执行（Rust 子集）" }
    fn commands(&self) -> &'static [&'static str] { &["kitt"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        ".kitt add [备注] - 添加任务（新任务默认禁用；三行式：备注/匹配逻辑/执行逻辑）\n.kitt ls [-v] - 列出任务\n.kitt rm [id] - 移除\n.kitt on [id] - 启用\n.kitt off [id] - 禁用\n注：Rust 版 JS 为表达式子集（msg.text/sender.username/chatId、includes/startsWith、dayjs().day()、&&/||/=== 等；执行支持 msg.reply/edit/delete、run、sleep、formatEntity），子集外语法明确报错跳过".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "kitt") { return Ok(()); }
        let full = cmd.msg.text().to_string();
        let lines: Vec<&str> = full.lines().collect();
        let first = lines.first().copied().unwrap_or("");
        let args: Vec<&str> = first.split_whitespace().collect();
        let sub = args.get(1).copied().unwrap_or("");
        let mut db = ctx.store.get(KITT_CFG);
        if !db.is_object() { db = json!({"tasks": [], "index": "0"}); }
        match sub {
            "add" => {
                let remark = args[2..].join(" ");
                let (Some(match_), Some(action)) = (lines.get(1), lines.get(2)) else {
                    ctx.edit_or_reply(cmd.msg, "❌ 三行式格式：第一行 .kitt add [备注]，第二行匹配逻辑，第三行执行逻辑").await?;
                    return Ok(());
                };
                let idx: i64 = db.get("index").and_then(|v| v.as_str()).and_then(|s| s.parse().ok()).unwrap_or(0) + 1;
                obj_mut(&mut db).insert("index".into(), json!(idx.to_string()));
                let mut tasks = get_arr(&db, "tasks");
                tasks.push(json!({"id": idx.to_string(), "remark": remark,
                    "match": match_.trim(), "action": action.trim(), "status": "0"}));
                obj_mut(&mut db).insert("tasks".into(), json!(tasks));
                ctx.store.set(KITT_CFG, db)?;
                ctx.edit_or_reply(cmd.msg, &format!("任务 {} 已添加（默认禁用，发 <code>.kitt on {idx}</code> 启用）", code(&idx.to_string()))).await?;
            }
            "ls" => {
                let verbose = args.get(2).map(|a| *a == "-v" || *a == "--verbose").unwrap_or(false);
                let tasks = get_arr(&db, "tasks");
                if tasks.is_empty() {
                    ctx.edit_or_reply(cmd.msg, "当前没有任何任务").await?;
                    return Ok(());
                }
                let fmt_task = |t: &Value| {
                    let id = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let remark = t.get("remark").and_then(|v| v.as_str()).unwrap_or("");
                    let mut s = format!("- [{}] {}", code(id), esc(remark));
                    if verbose {
                        s += &format!("\n<pre>.kitt add {}\n{}\n{}</pre>", esc(remark),
                            esc(t.get("match").and_then(|v| v.as_str()).unwrap_or("")),
                            esc(t.get("action").and_then(|v| v.as_str()).unwrap_or("")));
                    }
                    s
                };
                let enabled: Vec<String> = tasks.iter()
                    .filter(|t| t.get("status").and_then(|v| v.as_str()) != Some("0")).map(fmt_task).collect();
                let disabled: Vec<String> = tasks.iter()
                    .filter(|t| t.get("status").and_then(|v| v.as_str()) == Some("0")).map(fmt_task).collect();
                let mut text = String::new();
                if !verbose { text += "💡 可使用 <code>.kitt ls -v</code> 查看详情(⚠️ 可能包含隐私)\n\n"; }
                if !enabled.is_empty() { text += &format!("🔛 已启用的任务：\n\n{}", enabled.join("\n")); }
                if !disabled.is_empty() {
                    if !text.is_empty() && !text.ends_with("\n\n") { text += "\n\n"; }
                    text += &format!("⏹ 已禁用的任务：\n\n{}", disabled.join("\n"));
                }
                send_long(ctx, cmd.msg, &text).await;
            }
            "rm" | "on" | "off" => {
                let Some(id) = args.get(2) else {
                    ctx.edit_or_reply(cmd.msg, &format!("用法: .kitt {sub} [id]")).await?;
                    return Ok(());
                };
                let mut tasks = get_arr(&db, "tasks");
                let pos = tasks.iter().position(|t| t.get("id").and_then(|v| v.as_str()) == Some(id));
                let Some(pos) = pos else {
                    ctx.edit_or_reply(cmd.msg, &format!("任务 {} 不存在", code(id))).await?;
                    return Ok(());
                };
                match sub {
                    "rm" => { tasks.remove(pos); }
                    "off" => { obj_mut(&mut tasks[pos]).insert("status".into(), json!("0")); }
                    _ => { obj_mut(&mut tasks[pos]).remove("status"); }
                }
                obj_mut(&mut db).insert("tasks".into(), json!(tasks));
                ctx.store.set(KITT_CFG, db)?;
                let verb = match sub { "rm" => "已删除", "off" => "已禁用", _ => "已启用" };
                ctx.edit_or_reply(cmd.msg, &format!("任务 {} {verb}", code(id))).await?;
            }
            _ => {
                let head = if sub.is_empty() { String::new() } else { format!("❌ 未知子命令: {}\n\n", code(sub)) };
                ctx.edit_or_reply(cmd.msg, &format!("{head}{}", self.help())).await?;
            }
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "kitt") { return Ok(()); }
        let db = ctx.store.get(KITT_CFG);
        let tasks = get_arr(&db, "tasks");
        if tasks.is_empty() { return Ok(()); }
        let mut env = KittEnv::from_msg(msg);
        if msg.reply_to_message_id().is_some() {
            env.reply_text = get_reply_msg(ctx, msg).await.map(|m| m.text().to_string());
        }
        for t in &tasks {
            if t.get("status").and_then(|v| v.as_str()) == Some("0") { continue; }
            let id = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let match_src = t.get("match").and_then(|v| v.as_str()).unwrap_or("");
            let action_src = t.get("action").and_then(|v| v.as_str()).unwrap_or("");
            match eval_expr(match_src, &env) {
                Ok(v) if v.truthy() => {
                    if let Err(e) = kitt_exec_action(ctx, msg, &env, action_src).await {
                        eprintln!("[KITT] 任务 {id} 执行时出错: {e}");
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("[KITT] 任务 {id} 匹配时出错: {e}"),
            }
        }
        Ok(())
    }
}

// ───────────────────────── leech ─────────────────────────
// 原版为 SQLite（assets/leech/leech.db）；Rust 依赖无 rusqlite，
// 改存 Store JSON（assets/leech/leech.json -> .jsonl），字段对齐 leech_jobs/messages/actions。

const LEECH_CFG: &str = "assets/leech/leech.json";
struct Leech;
fn leech_db(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(LEECH_CFG);
    if !v.is_object() { v = json!({"jobs": [], "messages": [], "actions": [], "next_job": 1}); }
    v
}
fn leech_log(db: &mut Value, action: &str, status: &str, actor: &str, details: Value) {
    let mut actions = get_arr(db, "actions");
    actions.push(json!({
        "action_id": format!("leech_{}", now_ms()), "action": action, "status": status,
        "timestamp": chrono::Utc::now().to_rfc3339(), "actor": actor, "details": details,
    }));
    if actions.len() > 1000 { actions.drain(..actions.len() - 1000); }
    obj_mut(db).insert("actions".into(), json!(actions));
}
fn split_args_quoted(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' { if let Some(n) = chars.next() { cur.push(n); } }
            else if c == q { quote = None; }
            else { cur.push(c); }
        } else if c == '"' || c == '\'' { quote = Some(c); }
        else if c.is_whitespace() {
            if !cur.is_empty() { out.push(std::mem::take(&mut cur)); }
        } else { cur.push(c); }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}
fn parse_date_range(from: Option<&str>, to: Option<&str>) -> Result<(i64, i64, String), String> {
    let (Some(f), Some(t)) = (from, to) else {
        return Err("--from/--to 必填（YYYY-MM-DD）".into());
    };
    let parse = |s: &str, end: bool| -> Result<i64, String> {
        let d = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_err(|_| format!("日期格式无效: {s}（YYYY-MM-DD）"))?;
        let dt = if end { d.and_hms_opt(23, 59, 59) } else { d.and_hms_opt(0, 0, 0) }
            .ok_or("日期无效")?;
        // 按 Asia/Shanghai 解释
        Ok(dt.and_utc().timestamp() - 8 * 3600)
    };
    Ok((parse(f, false)?, parse(t, true)?, format!("{f} ~ {t}")))
}

#[async_trait]
impl Plugin for Leech {
    fn name(&self) -> &'static str { "leech" }
    fn desc(&self) -> &'static str { "抓取聊天消息入本地存储" }
    fn commands(&self) -> &'static [&'static str] { &["leech"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "<b>Musegram Leech</b>：抓取聊天消息入本地存储\n<code>.leech session</code> - 检查当前 Telegram session\n<code>.leech chat &lt;目标&gt; --from YYYY-MM-DD --to YYYY-MM-DD</code> - 抓取日期范围内消息（--from/--to 必填）\n<code>.leech chat here --from 2026-01-01 --to 2026-01-31 --limit 500 --batch 100</code> - 示例\n<code>.leech jobs [limit]</code> - 查看最近任务\n<code>.leech stats</code> - 查看保存统计\n<code>.leech db</code> - 显示本地存储路径\n<code>.leech help</code> - 本帮助\n目标支持 @username、数字 ID、t.me 链接、here（当前聊天）。".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "leech") { return Ok(()); }
        let args = split_args_quoted(cmd.args);
        let sub = args.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "help".into());
        let actor = sender_bare(cmd.msg).unwrap_or(ctx.me_id).to_string();
        let mut db = leech_db(ctx);
        leech_log(&mut db, &format!("command.{sub}"), "start", &actor, json!({"raw": cmd.msg.text()}));
        let result: anyhow::Result<()> = async {
            match sub.as_str() {
                "help" => { ctx.edit_or_reply(cmd.msg, &self.help()).await?; }
                "session" => {
                    let me = ctx.client.get_me().await?;
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "✅ Telegram session OK\n· ID: {}\n· Username: {}\n· Name: {}",
                        code(&me.id().bare_id_unchecked().to_string()),
                        code(me.username().unwrap_or("N/A")),
                        code(&me.full_name()))).await?;
                }
                "db" => {
                    ctx.edit_or_reply(cmd.msg, &format!("🗄️ Leech 存储（Rust 版 JSON，非原版 SQLite）:\n{}",
                        code(&ctx.root.join("assets/leech/leech.jsonl").to_string_lossy()))).await?;
                }
                "jobs" => {
                    let limit: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10).clamp(1, 20);
                    let jobs = get_arr(&db, "jobs");
                    if jobs.is_empty() {
                        ctx.edit_or_reply(cmd.msg, "📭 No leech jobs yet.").await?;
                    } else {
                        let lines: Vec<String> = jobs.iter().rev().take(limit).map(|j| format!(
                            "#{} | {} | {} | saved={} | range={}-{}",
                            j.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                            j.get("status").and_then(|v| v.as_str()).unwrap_or(""),
                            esc(j.get("chat_title").and_then(|v| v.as_str())
                                .unwrap_or_else(|| j.get("target").and_then(|v| v.as_str()).unwrap_or(""))),
                            j.get("saved_count").and_then(|v| v.as_i64()).unwrap_or(0),
                            j.get("from_ts").and_then(|v| v.as_i64()).unwrap_or(0),
                            j.get("to_ts").and_then(|v| v.as_i64()).unwrap_or(0),
                        )).collect();
                        ctx.edit_or_reply(cmd.msg, &format!("<b>Recent Leech Jobs</b>\n<pre>{}</pre>", lines.join("\n"))).await?;
                    }
                }
                "stats" => {
                    let msgs = get_arr(&db, "messages");
                    let jobs = get_arr(&db, "jobs");
                    let dates: Vec<i64> = msgs.iter().filter_map(|m| m.get("date_ts").and_then(|v| v.as_i64())).collect();
                    let fmt_ts = |t: Option<i64>| t.and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                        .map(|d| d.to_rfc3339()).unwrap_or_else(|| "N/A".into());
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "<b>Leech Stats</b>\n· Messages: {}\n· Jobs: {}\n· First message: {}\n· Last message: {}\n· Last job: {}\n· DB: {}",
                        code(&msgs.len().to_string()), code(&jobs.len().to_string()),
                        code(&fmt_ts(dates.iter().min().copied())),
                        code(&fmt_ts(dates.iter().max().copied())),
                        code(jobs.last().and_then(|j| j.get("status")).and_then(|v| v.as_str()).unwrap_or("N/A")),
                        code(&ctx.root.join("assets/leech/leech.jsonl").to_string_lossy()))).await?;
                }
                "chat" => {
                    // flags
                    let mut positional: Vec<String> = Vec::new();
                    let mut flags: std::collections::HashMap<String, String> = Default::default();
                    let rest = &args[1..];
                    let mut i = 0;
                    while i < rest.len() {
                        let t = &rest[i];
                        if let Some(raw) = t.strip_prefix("--") {
                            if let Some((k, v)) = raw.split_once('=') {
                                flags.insert(k.to_string(), v.to_string());
                            } else if i + 1 < rest.len() && !rest[i + 1].starts_with("--") {
                                flags.insert(raw.to_string(), rest[i + 1].clone());
                                i += 1;
                            } else { flags.insert(raw.to_string(), "true".into()); }
                        } else if t.len() == 2 && t.starts_with('-') && !t[1..].chars().all(|c| c.is_ascii_digit()) {
                            let key = match &t[1..] { "f" => "from", "t" => "to", "l" => "limit", "b" => "batch", other => other };
                            if i + 1 < rest.len() { flags.insert(key.to_string(), rest[i + 1].clone()); i += 1; }
                        } else { positional.push(t.clone()); }
                        i += 1;
                    }
                    let target = positional.first().cloned().unwrap_or_else(|| "here".into());
                    let (from_ts, to_ts, label) = parse_date_range(
                        flags.get("from").map(|s| s.as_str()),
                        flags.get("to").map(|s| s.as_str()),
                    ).map_err(|e| anyhow::anyhow!(e))?;
                    let batch: i64 = flags.get("batch").and_then(|s| s.parse().ok()).unwrap_or(100).clamp(1, 100);
                    let limit: Option<usize> = flags.get("limit").and_then(|s| s.parse::<usize>().ok()).filter(|n| *n > 0);
                    let (pref, chat_id, chat_title) = if target == "here" {
                        let pref = peer_ref_of(ctx, cmd.msg).await
                            .ok_or_else(|| anyhow::anyhow!("无法解析当前对话"))?;
                        (pref, peer_bare(cmd.msg).unwrap_or(0),
                         cmd.msg.peer().map(|p| p.name().unwrap_or_default().to_string()).unwrap_or_default())
                    } else if let Ok(id) = target.parse::<i64>() {
                        let pref = CollectBot::bot_peer_ref(ctx, id).await
                            .ok_or_else(|| anyhow::anyhow!("无法解析目标 {target}"))?;
                        (pref, id, target.clone())
                    } else {
                        let name = target.trim_start_matches('@')
                            .trim_start_matches("https://t.me/").trim_start_matches("t.me/")
                            .split('/').next().unwrap_or("");
                        let (id, title, pref) = resolve_username(ctx, name).await
                            .ok_or_else(|| anyhow::anyhow!("无法解析目标 {target}"))?;
                        (pref, id, title)
                    };
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "⏳ Leech started\n· Target: {}\n· Range: {}\n· Batch: {}\n· Limit: {}",
                        code(&target), code(&label), code(&batch.to_string()),
                        code(&limit.map(|n| n.to_string()).unwrap_or_else(|| "unlimited".into())))).await?;
                    let job_id = db.get("next_job").and_then(|v| v.as_i64()).unwrap_or(1);
                    obj_mut(&mut db).insert("next_job".into(), json!(job_id + 1));
                    let mut messages = get_arr(&db, "messages");
                    let mut seen: HashSet<(i64, i64)> = messages.iter().filter_map(|m| {
                        Some((m.get("chat_id")?.as_str()?.parse().ok()?, m.get("message_id")?.as_i64()?))
                    }).collect();
                    let (mut scanned, mut saved) = (0usize, 0usize);
                    let mut stopped = "history_exhausted";
                    let mut iter = ctx.client.iter_messages(pref).limit(limit.unwrap_or(100_000));
                    while let Some(m) = iter.next().await? {
                        let ts = m.date().as_second();
                        if ts < from_ts { stopped = "date_range_exhausted"; break; }
                        if ts > to_ts { continue; }
                        scanned += 1;
                        if let Some(l) = limit { if saved >= l { stopped = "limit_reached"; break; } }
                        if !seen.insert((chat_id, m.id() as i64)) { continue; }
                        messages.push(json!({
                            "chat_id": chat_id.to_string(), "message_id": m.id(),
                            "first_job_id": job_id, "last_job_id": job_id,
                            "date_ts": ts, "date_iso": m.date().to_string(),
                            "sender_id": sender_bare(&m).map(|x| x.to_string()),
                            "sender_name": m.sender().map(|p| p.name().unwrap_or_default().to_string()),
                            "message_text": m.text(),
                            "media_type": media_kind(&m),
                            "reply_to_msg_id": m.reply_to_message_id(),
                            "is_out": if m.outgoing() { 1 } else { 0 },
                            "saved_at": chrono::Utc::now().to_rfc3339(),
                        }));
                        saved += 1;
                    }
                    obj_mut(&mut db).insert("messages".into(), json!(messages));
                    let mut jobs = get_arr(&db, "jobs");
                    jobs.push(json!({
                        "id": job_id, "target": target, "chat_id": chat_id.to_string(),
                        "chat_title": chat_title, "chat_type": "chat",
                        "from_ts": from_ts, "to_ts": to_ts, "status": "completed",
                        "requested_limit": limit, "batch_size": batch,
                        "saved_count": saved, "scanned_count": scanned,
                        "started_at": chrono::Utc::now().to_rfc3339(),
                        "finished_at": chrono::Utc::now().to_rfc3339(),
                    }));
                    obj_mut(&mut db).insert("jobs".into(), json!(jobs));
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "✅ Leech completed\n· Job: {}\n· Chat: {} ({})\n· Saved: {}\n· Scanned: {}\n· Stop: {}\n· DB: {}",
                        code(&job_id.to_string()), esc(&chat_title), code(&chat_id.to_string()),
                        code(&saved.to_string()), code(&scanned.to_string()), code(stopped),
                        code(&ctx.root.join("assets/leech/leech.jsonl").to_string_lossy()))).await?;
                }
                other => {
                    ctx.edit_or_reply(cmd.msg, &format!("❌ 未知子命令: {}\n\n{}", code(other), self.help())).await?;
                }
            }
            Ok(())
        }.await;
        match &result {
            Ok(()) => leech_log(&mut db, &format!("command.{sub}"), "success", &actor, json!({})),
            Err(e) => {
                leech_log(&mut db, &format!("command.{sub}"), "error", &actor, json!({"error": e.to_string()}));
                let _ = ctx.edit_or_reply(cmd.msg, &format!("❌ Leech error:\n{}", code(&e.to_string()))).await;
            }
        }
        ctx.store.set(LEECH_CFG, db)?;
        Ok(())
    }
}

// ───────────────────────── panel（命令侧） ─────────────────────────
// 面板 HTTP/bot/隧道由核心另做；这里只做命令与 assets/panel/config.json 读写。

const PANEL_CFG: &str = "assets/panel/config.json";
fn panel_cfg(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(PANEL_CFG);
    if !v.is_object() { v = json!({}); }
    let defaults = json!({
        "enabled": false, "botToken": "", "publicBaseUrl": "",
        "bindHost": "127.0.0.1", "bindPort": 8787, "admins": [],
        "displayName": "Musegram Panel", "tunnelMode": "auto",
        "tunnelUrl": "", "botUsername": "", "botId": 0,
        "fallbackTunnelEnabled": false,
    });
    for (k, val) in defaults.as_object().unwrap() {
        obj_mut(&mut v).entry(k.clone()).or_insert_with(|| val.clone());
    }
    v
}
fn panel_save(ctx: &Ctx, cfg: &mut Value) -> anyhow::Result<()> {
    obj_mut(cfg).insert("updatedAt".into(), json!(now_ms()));
    ctx.store.set(PANEL_CFG, cfg.clone())
}
fn mask_token(token: &str) -> String {
    if token.is_empty() { return "(未设置)".into(); }
    if token.len() < 12 { return "***".into(); }
    let id = token.split(':').next().unwrap_or("");
    format!("{id}:••••••••")
}
struct Panel;
impl Panel {
    fn help_text(ctx: &Ctx) -> String {
        let p = main_prefix(ctx);
        format!("<b>🎛️ Musegram Panel</b>\nBot 私聊按钮面板，只认主人。\n\n<code>{p}panel</code> - 打开面板（无 bot 时提示手动设置）\n<code>{p}panel status</code> - 面板状态\n<code>{p}panel on</code> - 开启面板\n<code>{p}panel off</code> - 停用面板\n<code>{p}panel del</code> - 删除面板 bot 本地配置\n<code>{p}panel help</code> - 本帮助\n<code>{p}panel set &lt;bot_token&gt;</code> - 手动填 token\n<code>{p}panel url https://你的域名</code> - 小程序公网地址\n<code>{p}panel tunnel auto|cloudflare|manual|off</code> - 隧道模式（配置）\n<code>{p}panel tunnel fallback on|off</code> - 备选隧道开关（配置）\n<code>{p}panel port 8787</code> - 面板端口\n<code>{p}panel bind 0.0.0.0</code> - 绑定地址\n<code>{p}panel name 显示名</code> - 显示名\n<code>{p}panel admin add [userid]</code> - 添加小程序额外管理员\n<code>{p}panel admin del [userid]</code> - 删除小程序额外管理员\n<code>{p}panel admin list</code> - 列出小程序额外管理员\n<code>{p}panel open</code> - 小程序入口说明")
    }
    fn status_text(ctx: &Ctx, cfg: &Value) -> String {
        let g = |k: &str| cfg.get(k);
        let token = g("botToken").and_then(|v| v.as_str()).unwrap_or("");
        format!("<b>🎛️ Panel 状态</b>\n• 开关: {}\n• Bot: {}{}\n• 监听: {}:{}\n• Tunnel 模式: {}\n• 备选隧道: {}\n• 公网: {}\n• 显示名: {}\n• Owner: {}\n• 额外管理员: {} 人\n<i>HTTP/bot/隧道运行状态由核心面板服务提供，命令侧只读配置。</i>",
            if g("enabled").and_then(|v| v.as_bool()).unwrap_or(false) { "✅ 开" } else { "❌ 关" },
            mask_token(token),
            g("botUsername").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                .map(|u| format!(" (@{})", esc(u))).unwrap_or_default(),
            g("bindHost").and_then(|v| v.as_str()).unwrap_or("127.0.0.1"),
            g("bindPort").and_then(|v| v.as_i64()).unwrap_or(8787),
            g("tunnelMode").and_then(|v| v.as_str()).unwrap_or("auto"),
            if g("fallbackTunnelEnabled").and_then(|v| v.as_bool()).unwrap_or(false) { "✅ 已手动开启" } else { "❌ 关（默认）" },
            g("publicBaseUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(esc).unwrap_or_else(|| "未设置".into()),
            esc(g("displayName").and_then(|v| v.as_str()).unwrap_or("Musegram Panel")),
            ctx.me_id,
            get_arr(cfg, "admins").len())
    }
}
#[async_trait]
impl Plugin for Panel {
    fn name(&self) -> &'static str { "panel" }
    fn desc(&self) -> &'static str { "Bot 私聊按钮面板（命令侧）" }
    fn commands(&self) -> &'static [&'static str] { &["panel"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String { ".panel status/on/off/del/set/url/port/bind/name/admin/open - 面板管理".into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let p = main_prefix(ctx);
        let parts: Vec<&str> = cmd.args.split_whitespace().collect();
        let sub = parts.first().map(|s| s.to_lowercase()).unwrap_or_default();
        let rest = &parts[usize::min(1, parts.len())..];
        let mut cfg = panel_cfg(ctx);
        let token = cfg.get("botToken").and_then(|v| v.as_str()).unwrap_or("").to_string();
        match sub.as_str() {
            "help" | "h" => { ctx.edit_or_reply(cmd.msg, &Self::help_text(ctx)).await?; }
            "" => {
                if token.is_empty() {
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "❌ 还没有面板 bot。Rust 版命令侧未实现向 @BotFather 自动申请，请先在 @BotFather 创建 bot 后发 <code>{p}panel set &lt;bot_token&gt;</code>，再发 <code>{p}panel on</code>。")).await?;
                } else {
                    obj_mut(&mut cfg).insert("enabled".into(), json!(true));
                    // 不覆盖显式 manual/off 隧道选择
                    let mode = cfg.get("tunnelMode").and_then(|v| v.as_str()).unwrap_or("auto").to_string();
                    let url = cfg.get("publicBaseUrl").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if mode != "manual" && mode != "off" && (url.is_empty() || url.contains("trycloudflare.com")) {
                        obj_mut(&mut cfg).insert("tunnelMode".into(), json!("auto"));
                    }
                    panel_save(ctx, &mut cfg)?;
                    let username = cfg.get("botUsername").and_then(|v| v.as_str()).unwrap_or("");
                    let link = if username.is_empty() {
                        "Bot 已配置，用户名未记录，去 @BotFather /mybots 查看。".to_string()
                    } else {
                        format!("👉 打开面板 Bot：<a href=\"https://t.me/{0}\">@{0}</a>\n点开后发 /start 用按钮管理。", esc(username))
                    };
                    ctx.edit_or_reply(cmd.msg, &format!("✅ 面板已开启（配置已写入，HTTP/bot 由核心拉起）\n{link}")).await?;
                }
            }
            "status" | "st" => { ctx.edit_or_reply(cmd.msg, &Self::status_text(ctx, &cfg)).await?; }
            "on" | "enable" | "start" => {
                if token.is_empty() {
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "❌ 未配置 Bot Token，无法开启。Rust 版命令侧未实现向 @BotFather 自动申请，请先 <code>{p}panel set &lt;bot_token&gt;</code>。")).await?;
                } else {
                    obj_mut(&mut cfg).insert("enabled".into(), json!(true));
                    panel_save(ctx, &mut cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("✅ Panel 已开启（配置）\n• 监听: {}:{}\n<i>HTTP/bot/隧道由核心面板服务按配置拉起。</i>",
                        cfg.get("bindHost").and_then(|v| v.as_str()).unwrap_or("127.0.0.1"),
                        cfg.get("bindPort").and_then(|v| v.as_i64()).unwrap_or(8787))).await?;
                }
            }
            "off" | "disable" | "stop" => {
                obj_mut(&mut cfg).insert("enabled".into(), json!(false));
                panel_save(ctx, &mut cfg)?;
                ctx.edit_or_reply(cmd.msg, "✅ Panel 已关闭（配置；核心将停 HTTP/bot/隧道）").await?;
            }
            "del" | "delete" => {
                if token.is_empty() {
                    ctx.edit_or_reply(cmd.msg, &format!("还没有面板 bot，无需删除。发 <code>{p}panel set &lt;bot_token&gt;</code> 配置。")).await?;
                } else {
                    let username = cfg.get("botUsername").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    for k in ["botToken", "botUsername"] {
                        obj_mut(&mut cfg).insert(k.into(), json!(""));
                    }
                    obj_mut(&mut cfg).insert("botId".into(), json!(0));
                    obj_mut(&mut cfg).insert("enabled".into(), json!(false));
                    panel_save(ctx, &mut cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "✅ 已清理本地面板 bot 配置{}。\n⚠️ Rust 版命令侧未实现向 @BotFather 注销 bot，如需彻底删除请手动在 @BotFather /deletebot。",
                        if username.is_empty() { String::new() } else { format!(" (@{})", esc(&username)) })).await?;
                }
            }
            "set" | "token" => {
                let t = rest.join(" ");
                if !t.contains(':') {
                    ctx.edit_or_reply(cmd.msg, &format!("❌ 请提供 Bot Token\n<code>{p}panel set 123456:AA...</code>")).await?;
                } else {
                    let bot_id: i64 = t.split(':').next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    obj_mut(&mut cfg).insert("botToken".into(), json!(t.trim()));
                    obj_mut(&mut cfg).insert("botId".into(), json!(bot_id));
                    panel_save(ctx, &mut cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("✅ 已设置 Bot Token: {}", code(&mask_token(t.trim())))).await?;
                }
            }
            "url" | "base" => {
                let url = rest.join(" ").trim_end_matches('/').to_string();
                if url.is_empty() {
                    ctx.edit_or_reply(cmd.msg, &format!("❌ 请提供 HTTPS 公网地址\n<code>{p}panel url https://panel.example.com</code>")).await?;
                } else if !url.to_lowercase().starts_with("https://") {
                    ctx.edit_or_reply(cmd.msg, "❌ Telegram WebApp 要求 <b>https://</b> 公网地址").await?;
                } else {
                    obj_mut(&mut cfg).insert("publicBaseUrl".into(), json!(url));
                    panel_save(ctx, &mut cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("✅ 公网地址: {}", code(&url))).await?;
                }
            }
            "tunnel" => {
                let action = rest.first().map(|s| s.to_lowercase()).unwrap_or_default();
                match action.as_str() {
                    "auto" | "cloudflare" | "cf" | "on" => {
                        obj_mut(&mut cfg).insert("tunnelMode".into(),
                            json!(if action == "auto" { "auto" } else { "cloudflare" }));
                        panel_save(ctx, &mut cfg)?;
                        ctx.edit_or_reply(cmd.msg, "✅ Tunnel 模式已写入配置（隧道进程由核心面板服务拉起）").await?;
                    }
                    "off" => {
                        obj_mut(&mut cfg).insert("tunnelMode".into(), json!("off"));
                        panel_save(ctx, &mut cfg)?;
                        ctx.edit_or_reply(cmd.msg, "✅ Tunnel 模式: <b>关闭</b>（使用手动 URL）").await?;
                    }
                    "manual" => {
                        obj_mut(&mut cfg).insert("tunnelMode".into(), json!("manual"));
                        panel_save(ctx, &mut cfg)?;
                        ctx.edit_or_reply(cmd.msg, &format!("✅ Tunnel 模式: <b>手动</b>（需自行配 <code>{p}panel url</code>）")).await?;
                    }
                    "fallback" => {
                        let fb = rest.get(1).map(|s| s.to_lowercase()).unwrap_or_else(|| "status".into());
                        match fb.as_str() {
                            "on" | "enable" => {
                                obj_mut(&mut cfg).insert("fallbackTunnelEnabled".into(), json!(true));
                                panel_save(ctx, &mut cfg)?;
                                ctx.edit_or_reply(cmd.msg, "✅ 备选隧道已手动开启（配置；Cloudflare 失效时才切 localhost.run）").await?;
                            }
                            "off" | "disable" => {
                                obj_mut(&mut cfg).insert("fallbackTunnelEnabled".into(), json!(false));
                                panel_save(ctx, &mut cfg)?;
                                ctx.edit_or_reply(cmd.msg, "✅ 备选隧道已关闭").await?;
                            }
                            _ => {
                                ctx.edit_or_reply(cmd.msg, &format!("🌐 备选隧道 localhost.run\n• 开关: <b>{}</b>\n<code>{p}panel tunnel fallback on</code>\n<code>{p}panel tunnel fallback off</code>",
                                    if cfg.get("fallbackTunnelEnabled").and_then(|v| v.as_bool()).unwrap_or(false) { "开" } else { "关（默认）" })).await?;
                            }
                        }
                    }
                    "status" | "st" | "" => {
                        ctx.edit_or_reply(cmd.msg, &format!("🌐 Tunnel 状态（配置）\n• 模式: <b>{}</b>\n• 最近 URL: {}\n• 备选隧道: <b>{}</b>\n<i>隧道运行状态由核心面板服务提供。</i>",
                            cfg.get("tunnelMode").and_then(|v| v.as_str()).unwrap_or("auto"),
                            cfg.get("tunnelUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(code).unwrap_or_else(|| "—".into()),
                            if cfg.get("fallbackTunnelEnabled").and_then(|v| v.as_bool()).unwrap_or(false) { "开" } else { "关（默认）" })).await?;
                    }
                    _ => {
                        ctx.edit_or_reply(cmd.msg, &format!("用法:\n<code>{p}panel tunnel auto</code>\n<code>{p}panel tunnel cloudflare</code>\n<code>{p}panel tunnel manual</code>\n<code>{p}panel tunnel off</code>\n<code>{p}panel tunnel fallback on|off</code>\n<code>{p}panel tunnel status</code>")).await?;
                    }
                }
            }
            "port" => {
                let port: i64 = rest.first().and_then(|s| s.parse().ok()).unwrap_or(0);
                if !(1..=65535).contains(&port) {
                    ctx.edit_or_reply(cmd.msg, "❌ 端口无效 (1-65535)").await?;
                } else {
                    obj_mut(&mut cfg).insert("bindPort".into(), json!(port));
                    panel_save(ctx, &mut cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("✅ 端口: {}", code(&port.to_string()))).await?;
                }
            }
            "bind" | "host" => {
                match rest.first() {
                    None => { ctx.edit_or_reply(cmd.msg, "❌ 请提供监听地址，如 0.0.0.0 或 127.0.0.1").await?; }
                    Some(host) => {
                        obj_mut(&mut cfg).insert("bindHost".into(), json!(host));
                        panel_save(ctx, &mut cfg)?;
                        ctx.edit_or_reply(cmd.msg, &format!("✅ 监听: {}", code(host))).await?;
                    }
                }
            }
            "name" => {
                let name = rest.join(" ");
                if name.is_empty() {
                    ctx.edit_or_reply(cmd.msg, "❌ 请提供显示名").await?;
                } else {
                    obj_mut(&mut cfg).insert("displayName".into(), json!(name));
                    panel_save(ctx, &mut cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("✅ 显示名: <b>{}</b>", esc(&name))).await?;
                }
            }
            "admin" | "admins" => {
                let action = rest.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "list".into());
                let mut admins = get_arr(&cfg, "admins");
                match action.as_str() {
                    "list" | "ls" => {
                        if admins.is_empty() {
                            ctx.edit_or_reply(cmd.msg, &format!("👥 Panel 管理员\n• Owner: {}（始终允许）\n• 额外: 无", code(&ctx.me_id.to_string()))).await?;
                        } else {
                            let lines: Vec<String> = admins.iter().map(|a| format!("• {}{}",
                                code(&a.get("userId").and_then(|v| v.as_i64()).unwrap_or(0).to_string()),
                                a.get("note").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                                    .map(|n| format!(" — {}", esc(n))).unwrap_or_default())).collect();
                            ctx.edit_or_reply(cmd.msg, &format!("👥 Panel 管理员\n• Owner: {}\n{}",
                                code(&ctx.me_id.to_string()), lines.join("\n"))).await?;
                        }
                    }
                    "add" => {
                        let uid: i64 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                        if uid <= 0 {
                            ctx.edit_or_reply(cmd.msg, &format!("❌ 用法: <code>{p}panel admin add &lt;userid&gt; [备注]</code>")).await?;
                        } else {
                            if !admins.iter().any(|a| a.get("userId").and_then(|v| v.as_i64()) == Some(uid)) {
                                let note = rest[2..].join(" ");
                                admins.push(json!({"userId": uid,
                                    "note": if note.is_empty() { Value::Null } else { json!(note) },
                                    "addedAt": now_ms()}));
                            }
                            obj_mut(&mut cfg).insert("admins".into(), json!(admins));
                            panel_save(ctx, &mut cfg)?;
                            ctx.edit_or_reply(cmd.msg, &format!("✅ 已添加 {}\n当前额外管理员 {} 人",
                                code(&uid.to_string()), get_arr(&cfg, "admins").len())).await?;
                        }
                    }
                    "del" | "rm" | "remove" => {
                        let uid: i64 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                        if uid <= 0 {
                            ctx.edit_or_reply(cmd.msg, &format!("❌ 用法: <code>{p}panel admin del &lt;userid&gt;</code>")).await?;
                        } else {
                            admins.retain(|a| a.get("userId").and_then(|v| v.as_i64()) != Some(uid));
                            obj_mut(&mut cfg).insert("admins".into(), json!(admins));
                            panel_save(ctx, &mut cfg)?;
                            ctx.edit_or_reply(cmd.msg, &format!("✅ 已移除 {}\n当前额外管理员 {} 人",
                                code(&uid.to_string()), get_arr(&cfg, "admins").len())).await?;
                        }
                    }
                    _ => {
                        ctx.edit_or_reply(cmd.msg, &format!("用法:\n<code>{p}panel admin list</code>\n<code>{p}panel admin add &lt;id&gt;</code>\n<code>{p}panel admin del &lt;id&gt;</code>")).await?;
                    }
                }
            }
            "open" | "link" => {
                if !cfg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
                    ctx.edit_or_reply(cmd.msg, &format!("❌ Panel 未开启，先 <code>{p}panel on</code>")).await?;
                } else {
                    let url = cfg.get("publicBaseUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                        .or_else(|| cfg.get("tunnelUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty()));
                    match url {
                        None => {
                            ctx.edit_or_reply(cmd.msg, &format!("❌ 未设置公网地址\n<code>{p}panel url https://...</code> 或 <code>{p}panel tunnel auto</code>")).await?;
                        }
                        Some(u) => {
                            ctx.edit_or_reply(cmd.msg, &format!("✅ 在 Panel Bot 中发送 /start 或 /panel 即可打开小程序\n🔗 {}", code(u))).await?;
                        }
                    }
                }
            }
            other => {
                ctx.edit_or_reply(cmd.msg, &format!("❌ 未知子命令 {}\n\n{}", code(other), Self::help_text(ctx))).await?;
            }
        }
        Ok(())
    }
}

// ───────────────────────── sudo / sure ─────────────────────────
// 原版为 SQLite（assets/sudo/sudo.db、assets/sure/sure.db）；Rust 无 rusqlite，
// 改存 Store JSON，表结构对应 users/chats(/msgs)。

fn whitelist_cfg(ctx: &Ctx, path: &str) -> Value {
    let mut v = ctx.store.get(path);
    if !v.is_object() { v = json!({"users": [], "chats": [], "msgs": [], "next_msg": 1}); }
    v
}
fn wl_ids(cfg: &Value, key: &str, id_key: &str) -> Vec<i64> {
    get_arr(cfg, key).iter().filter_map(|u| u.get(id_key).and_then(|v| v.as_i64())).collect()
}

/// sudo/sure 共用命令：add/del/ls、chat add/del/ls（sure 另有 msg，单独处理）
async fn whitelist_command(
    ctx: &Ctx, cmd: Cmd<'_>, path: &str, label: &'static str,
) -> anyhow::Result<bool> {
    // 返回 true 表示已处理
    let p = main_prefix(ctx);
    let parts: Vec<&str> = cmd.args.split_whitespace().collect();
    let sub = parts.first().copied().unwrap_or("");
    let mut cfg = whitelist_cfg(ctx, path);
    let warn = |cfg: &Value| -> String {
        if get_arr(cfg, "chats").is_empty() {
            format!("\n⚠️ 未设置对话白名单，{label} 默认拒绝所有对话。请先在目标对话执行 <code>{p}{label} chat add</code> 设置对话白名单。")
        } else { String::new() }
    };
    match sub {
        "add" | "del" => {
            match resolve_target(ctx, cmd.msg, parts.get(1).copied()).await {
                Err(e) => { ctx.edit_or_reply(cmd.msg, &e).await?; }
                Ok((uid, display)) => {
                    let mut users = get_arr(&cfg, "users");
                    users.retain(|u| u.get("uid").and_then(|v| v.as_i64()) != Some(uid));
                    if sub == "add" { users.push(json!({"uid": uid, "username": display})); }
                    users.sort_by_key(|u| u.get("uid").and_then(|v| v.as_i64()).unwrap_or(0));
                    obj_mut(&mut cfg).insert("users".into(), json!(users));
                    ctx.store.set(path, cfg.clone())?;
                    let w = if sub == "add" { warn(&cfg) } else { String::new() };
                    ctx.edit_or_reply(cmd.msg, &format!("已{}: {display}{w}",
                        if sub == "add" { "添加" } else { "删除" })).await?;
                    if w.is_empty() {
                        let m = cmd.msg.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(if label == "sudo" { 2 } else { 5 })).await;
                            let _ = m.delete().await;
                        });
                    }
                }
            }
            Ok(true)
        }
        "ls" => {
            let users = get_arr(&cfg, "users");
            let w = warn(&cfg);
            if users.is_empty() {
                ctx.edit_or_reply(cmd.msg, &format!("当前没有任何用户{w}")).await?;
            } else {
                let lines: Vec<String> = users.iter()
                    .map(|u| format!("- {}", u.get("username").and_then(|v| v.as_str()).unwrap_or("")))
                    .collect();
                send_long(ctx, cmd.msg, &format!("当前用户列表：\n{}{w}", lines.join("\n"))).await;
            }
            Ok(true)
        }
        "chat" => {
            let action = parts.get(1).copied().unwrap_or("");
            match action {
                "add" | "del" => {
                    let (cid, display) = if let Some(t) = parts.get(2) {
                        if let Ok(id) = t.parse::<i64>() {
                            (id, format!("<a href=\"https://t.me/c/{id}\">{id}</a>"))
                        } else {
                            match resolve_username(ctx, t).await {
                                Some((id, name, _)) => (id, format!("{} <a href=\"https://t.me/c/{id}\">{id}</a>", esc(&name))),
                                None => {
                                    ctx.edit_or_reply(cmd.msg, "无法获取对话信息").await?;
                                    return Ok(true);
                                }
                            }
                        }
                    } else {
                        let Some(cid) = peer_bare(cmd.msg) else {
                            ctx.edit_or_reply(cmd.msg, "无法获取对话 ID").await?;
                            return Ok(true);
                        };
                        let name = cmd.msg.peer().map(|p| p.name().unwrap_or_default().to_string()).unwrap_or_default();
                        (cid, format!("{} <a href=\"https://t.me/c/{cid}\">{cid}</a>", esc(&name)).trim().to_string())
                    };
                    let mut chats = get_arr(&cfg, "chats");
                    chats.retain(|c| c.get("id").and_then(|v| v.as_i64()) != Some(cid));
                    if action == "add" { chats.push(json!({"id": cid, "name": display})); }
                    chats.sort_by_key(|c| c.get("id").and_then(|v| v.as_i64()).unwrap_or(0));
                    obj_mut(&mut cfg).insert("chats".into(), json!(chats));
                    ctx.store.set(path, cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("已{}: {display}",
                        if action == "add" { "添加" } else { "删除" })).await?;
                    let m = cmd.msg.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(if label == "sudo" { 2 } else { 5 })).await;
                        let _ = m.delete().await;
                    });
                    Ok(true)
                }
                "ls" => {
                    let chats = get_arr(&cfg, "chats");
                    if chats.is_empty() {
                        ctx.edit_or_reply(cmd.msg, &format!(
                            "⚠️ 未设置对话白名单，{label} 默认拒绝所有对话。请先在目标对话执行 <code>{p}{label} chat add</code> 设置对话白名单。")).await?;
                    } else {
                        let lines: Vec<String> = chats.iter()
                            .map(|c| format!("- {}", c.get("name").and_then(|v| v.as_str()).unwrap_or("")))
                            .collect();
                        send_long(ctx, cmd.msg, &format!("对话白名单列表：\n{}", lines.join("\n"))).await;
                    }
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

const SUDO_CFG: &str = "assets/sudo/sudo.json";
const BLOCKED_SUDO: &[&str] = &["exec", "tpm", "bf", "update", "ssh", "sudo", "kitt"];
fn sudo_blocked(ctx: &Ctx, cmd_name: &str) -> bool {
    let mut candidates: HashSet<String> = HashSet::new();
    candidates.insert(cmd_name.to_lowercase());
    // 别名解析（assets/alias/alias.json，兼容 {aliases:{}} 与平铺 map 两种形状）
    let alias_cfg = ctx.store.get("assets/alias/alias.json");
    let map = alias_cfg.get("aliases").cloned().unwrap_or(alias_cfg);
    let mut current = cmd_name.to_string();
    for _ in 0..5 {
        let Some(final_) = map.get(&current).and_then(|v| v.as_str()) else { break };
        let first = final_.split_whitespace().next().unwrap_or("").to_lowercase();
        candidates.insert(first.clone());
        if first == current { break; }
        current = first;
    }
    candidates.iter().any(|c| BLOCKED_SUDO.contains(&c.as_str()))
}
struct Sudo;
#[async_trait]
impl Plugin for Sudo {
    fn name(&self) -> &'static str { "sudo" }
    fn desc(&self) -> &'static str { "赋予其他用户使用全部 bot 命令的权限" }
    fn commands(&self) -> &'static [&'static str] { &["sudo"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "赋予其他用户使用全部 bot 命令的权限（只想让对方发指定消息用 sure）\n.sudo add (回复目标用户的消息或带上 uid/@username) - 添加用户\n.sudo del (回复目标用户的消息或带上 uid/@username) - 删除用户\n.sudo ls - 列出所有用户\n⚠️ 未设置对话白名单时默认拒绝所有对话；sudo 委托禁止 exec/tpm/bf/update/ssh/sudo/kitt（含别名）\n.sudo chat add (在当前对话中使用 或带上 id/@name) - 添加对话到白名单\n.sudo chat del - 从白名单删除对话\n.sudo chat ls - 列出对话白名单".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "sudo") { return Ok(()); }
        let msg = cmd.msg;
        if !whitelist_command(ctx, cmd, SUDO_CFG, "sudo").await? {
            let p = main_prefix(ctx);
            ctx.edit_or_reply(msg, &format!(
                "❌ 未知命令\n用法: <code>{p}sudo add|del|ls</code>、<code>{p}sudo chat add|del|ls</code>")).await?;
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "sudo") { return Ok(()); }
        let (Some(uid), Some(cid)) = (sender_bare(msg), peer_bare(msg)) else { return Ok(()) };
        if uid == ctx.me_id { return Ok(()); }
        let cfg = whitelist_cfg(ctx, SUDO_CFG);
        if !wl_ids(&cfg, "users", "uid").contains(&uid) { return Ok(()); }
        let cids = wl_ids(&cfg, "chats", "id");
        if cids.is_empty() || !cids.contains(&cid) { return Ok(()); }
        let env_prefixes: Vec<String> = std::env::var("MUSEGRAM_SUDO_PREFIX")
            .map(|v| v.split_whitespace().map(|s| s.to_string()).collect()).unwrap_or_default();
        let prefs = if env_prefixes.is_empty() { prefixes(ctx) } else { env_prefixes };
        let text = msg.text();
        let Some((pref, rest)) = prefs.iter().find_map(|p| text.strip_prefix(p.as_str()).map(|r| (p.clone(), r))) else {
            return Ok(());
        };
        let cmd_name = rest.split_whitespace().next().unwrap_or("");
        if cmd_name.is_empty() { return Ok(()); }
        if sudo_blocked(ctx, cmd_name) {
            eprintln!("[sudo] blocked delegated command .{cmd_name} from uid={uid}");
            return Ok(());
        }
        // 重写为正常命令前缀后以主人身份重发，核心按主人 ID 分发
        let main = main_prefix(ctx);
        let _ = pref;
        send_own(ctx, msg, &format!("{main}{rest}")).await?;
        Ok(())
    }
}

const SURE_CFG: &str = "assets/sure/sure.json";
fn after_tokens(text: &str, n: usize) -> String {
    let mut count = 0;
    let mut in_tok = false;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if in_tok {
                count += 1;
                in_tok = false;
                if count == n { return text[i..].trim().to_string(); }
            }
        } else { in_tok = true; }
    }
    String::new()
}
struct Sure;
#[async_trait]
impl Plugin for Sure {
    fn name(&self) -> &'static str { "sure" }
    fn desc(&self) -> &'static str { "赋予其他用户以 bot 身份发送白名单消息的权限" }
    fn commands(&self) -> &'static [&'static str] { &["sure"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "赋予其他用户以 bot 身份发送白名单消息(支持重定向)的权限（给全部命令权限用 sudo）\n.sure add/del/ls - 用户白名单\n.sure chat add/del/ls - 对话白名单（未设置默认拒绝所有对话）\n.sure msg add 消息 - 添加消息白名单（_command:/sb 匹配 /sb 与 /sb uid）\n.sure msg redirect ID 重定向消息 - 设置重定向（空即清除）\n.sure msg del ID - 删除消息白名单\n.sure msg ls - 列出消息白名单\n命中后以 bot 身份重发，触发消息 5 秒后删除。".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "sure") { return Ok(()); }
        let p = main_prefix(ctx);
        let full = cmd.msg.text().to_string();
        let parts: Vec<&str> = cmd.args.split_whitespace().collect();
        if parts.first() == Some(&"msg") {
            let action = parts.get(1).copied().unwrap_or("");
            let mut cfg = whitelist_cfg(ctx, SURE_CFG);
            let mut msgs = get_arr(&cfg, "msgs");
            match action {
                "add" => {
                    let input = after_tokens(&full, 3);
                    if input.is_empty() {
                        ctx.edit_or_reply(cmd.msg, "请提供消息内容").await?;
                        return Ok(());
                    }
                    if let Some(existing) = msgs.iter_mut().find(|m| m.get("msg").and_then(|v| v.as_str()) == Some(input.as_str())) {
                        obj_mut(existing).insert("redirect".into(), Value::Null);
                    } else {
                        let id = cfg.get("next_msg").and_then(|v| v.as_i64()).unwrap_or(1);
                        obj_mut(&mut cfg).insert("next_msg".into(), json!(id + 1));
                        msgs.push(json!({"id": id, "msg": input, "redirect": Value::Null}));
                    }
                    obj_mut(&mut cfg).insert("msgs".into(), json!(msgs));
                    ctx.store.set(SURE_CFG, cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("已添加: {}", code(&input))).await?;
                }
                "del" => {
                    let Some(id) = parts.get(2).and_then(|s| s.parse::<i64>().ok()) else {
                        ctx.edit_or_reply(cmd.msg, "请提供正确的消息 ID").await?;
                        return Ok(());
                    };
                    msgs.retain(|m| m.get("id").and_then(|v| v.as_i64()) != Some(id));
                    obj_mut(&mut cfg).insert("msgs".into(), json!(msgs));
                    ctx.store.set(SURE_CFG, cfg)?;
                    ctx.edit_or_reply(cmd.msg, &format!("已删除: {}", code(&id.to_string()))).await?;
                }
                "redirect" => {
                    let Some(id) = parts.get(2).and_then(|s| s.parse::<i64>().ok()) else {
                        ctx.edit_or_reply(cmd.msg, "请提供正确的消息 ID").await?;
                        return Ok(());
                    };
                    let input = after_tokens(&full, 4);
                    let Some(entry) = msgs.iter_mut().find(|m| m.get("id").and_then(|v| v.as_i64()) == Some(id)) else {
                        ctx.edit_or_reply(cmd.msg, &format!("找不到 ID 为 {id} 的消息")).await?;
                        return Ok(());
                    };
                    let raw = entry.get("msg").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    obj_mut(entry).insert("redirect".into(),
                        if input.is_empty() { Value::Null } else { json!(input) });
                    obj_mut(&mut cfg).insert("msgs".into(), json!(msgs));
                    ctx.store.set(SURE_CFG, cfg)?;
                    if input.is_empty() {
                        ctx.edit_or_reply(cmd.msg, &format!("已清除 {} 的重定向", code(&raw))).await?;
                    } else {
                        ctx.edit_or_reply(cmd.msg, &format!("已添加: {}", code(&format!("{raw} -> {input}")))).await?;
                    }
                }
                "ls" => {
                    if msgs.is_empty() {
                        ctx.edit_or_reply(cmd.msg, "⚠️ 未设置消息白名单 需设置消息白名单方可使用").await?;
                    } else {
                        let lines: Vec<String> = msgs.iter().map(|m| format!("{}: {}{}",
                            code(&m.get("id").and_then(|v| v.as_i64()).unwrap_or(0).to_string()),
                            code(m.get("msg").and_then(|v| v.as_str()).unwrap_or("")),
                            m.get("redirect").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                                .map(|r| format!(" -> {}", code(r))).unwrap_or_default())).collect();
                        send_long(ctx, cmd.msg, &format!("消息白名单列表：\n{}", lines.join("\n"))).await;
                    }
                }
                _ => {
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "❌ 未知命令\n用法: <code>{p}sure msg add|redirect|del|ls</code>")).await?;
                }
            }
            return Ok(());
        }
        let msg = cmd.msg;
        if !whitelist_command(ctx, cmd, SURE_CFG, "sure").await? {
            ctx.edit_or_reply(msg, &format!(
                "❌ 未知命令\n用法: <code>{p}sure add|del|ls</code>、<code>{p}sure chat add|del|ls</code>、<code>{p}sure msg add|redirect|del|ls</code>")).await?;
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "sure") { return Ok(()); }
        let (Some(uid), Some(cid)) = (sender_bare(msg), peer_bare(msg)) else { return Ok(()) };
        if uid == ctx.me_id { return Ok(()); }
        let cfg = whitelist_cfg(ctx, SURE_CFG);
        if !wl_ids(&cfg, "users", "uid").contains(&uid) { return Ok(()); }
        let cids = wl_ids(&cfg, "chats", "id");
        if cids.is_empty() || !cids.contains(&cid) { return Ok(()); }
        let text = msg.text();
        let mut replaced: Option<String> = None;
        let mut matched: Option<Value> = None;
        for m in get_arr(&cfg, "msgs") {
            let raw = m.get("msg").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(prefix) = raw.strip_prefix("_command:") {
                if text.starts_with(prefix) {
                    let suffix = &text[prefix.len()..];
                    if suffix.is_empty() || suffix.starts_with(' ') {
                        if let Some(r) = m.get("redirect").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                            replaced = Some(format!("{r}{suffix}"));
                        }
                        matched = Some(m);
                        break;
                    }
                }
            } else if raw == text {
                matched = Some(m);
                break;
            }
        }
        let Some(m) = matched else { return Ok(()) };
        let message = replaced
            .or_else(|| m.get("redirect").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string()))
            .unwrap_or_else(|| text.to_string());
        send_own(ctx, msg, &message).await?;
        let trigger = msg.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let _ = trigger.delete().await;
        });
        Ok(())
    }
}

// ───────────────────────── switch ─────────────────────────

struct Switch;
#[async_trait]
impl Plugin for Switch {
    fn name(&self) -> &'static str { "switch" }
    fn desc(&self) -> &'static str { "版本切换：在两个 Musegram 版本间互切" }
    fn commands(&self) -> &'static [&'static str] { &["switch"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "版本切换：在两个 Musegram 版本间互切（session 直转不重新登录，插件配置迁移）\n.switch go - 切到另一个版本\n.switch status - 查看当前版本与切换状态\n.switch help - 本帮助".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "switch") { return Ok(()); }
        let p = main_prefix(ctx);
        let sub = cmd.args.split_whitespace().next().unwrap_or("").to_lowercase();
        match sub.as_str() {
            "" | "help" => {
                ctx.edit_or_reply(cmd.msg, &format!(
                    "🔄 版本切换\n\n在 Musegram (Rust/grammers) 和 Musegram (TypeScript/teleproto) 之间切换。\n\n1. <code>{p}switch go</code> - 切到另一个版本\n2. <code>{p}switch status</code> - 查看状态\n\n再切回来：再发一次 <code>{p}switch go</code> 即可。")).await?;
            }
            "status" => {
                ctx.edit_or_reply(cmd.msg, &format!(
                    "📊 版本状态\n\n当前运行： 🦀 Musegram (Rust/grammers)\n另一边： 🟦 Musegram (TypeScript/teleproto)\n\n切过去：<code>{p}switch go</code>")).await?;
            }
            "go" => {
                // 原版靠 TS 侧 versionSwitchController（session 互转+同步插件+拉起目标版本）；
                // Rust 版无该控制器，明确报错，不假装切换。session 单活约束见 docs/grammers.md。
                ctx.edit_or_reply(cmd.msg,
                    "❌ Rust 版未实现 .switch go 自动切换（无 versionSwitchController）。\n手动切换：先停 Rust 版，再启动 TypeScript 版（同一 session 不能两处同时在线，否则 AUTH_KEY_DUPLICATED 作废）。").await?;
            }
            other => {
                ctx.edit_or_reply(cmd.msg, &format!("不知道 {} 是什么命令。\n\n{}", code(other), self.help())).await?;
            }
        }
        Ok(())
    }
}

// ───────────────────────── theme ─────────────────────────
// 四格式（attheme/tdesktop/tgx/ios）解析与渲染 + cloud-settings JSON；
// 颜色键跨格式用常用别名表映射并保留原键。原版 4750 行的壁纸优先级/合并
// 细节（移动端壁纸永不取 Desktop 等）只保留主干，见报告未实现项。

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ThemeFmt { Android, Desktop, Tgx, Ios }
impl ThemeFmt {
    fn label(self) -> &'static str {
        match self {
            ThemeFmt::Android => "Android · .attheme",
            ThemeFmt::Desktop => "Desktop · .tdesktop-theme",
            ThemeFmt::Tgx => "TGX · .tgx-theme",
            ThemeFmt::Ios => "iOS · .tgios-theme",
        }
    }
    fn ext(self) -> &'static str {
        match self {
            ThemeFmt::Android => ".attheme",
            ThemeFmt::Desktop => ".tdesktop-theme",
            ThemeFmt::Tgx => ".tgx-theme",
            ThemeFmt::Ios => ".tgios-theme",
        }
    }
    fn api_name(self) -> &'static str {
        match self {
            ThemeFmt::Android => "android",
            ThemeFmt::Desktop => "tdesktop",
            ThemeFmt::Tgx => "macos",
            ThemeFmt::Ios => "ios",
        }
    }
}
#[derive(Clone, Default)]
struct ThemeDoc {
    fmt: Option<ThemeFmt>,
    colors: BTreeMap<String, String>, // key -> #RRGGBB / #AARRGGBB
    wallpaper: Option<Vec<u8>>,
    wallpaper_slug: Option<String>,
    based_on: Option<String>,
}

fn parse_color(raw: &str) -> Option<String> {
    let s = raw.trim().trim_end_matches(';').trim();
    if let Some(h) = s.strip_prefix('#') {
        if [6, 8].contains(&h.len()) && h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("#{h}"));
        }
        if h.len() == 3 && h.chars().all(|c| c.is_ascii_hexdigit()) {
            let c: Vec<char> = h.chars().collect();
            return Some(format!("#{0}{0}{1}{1}{2}{2}", c[0], c[1], c[2]));
        }
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if [6, 8].contains(&hex.len()) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("#{hex}"));
        }
        return None;
    }
    if [6, 8].contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
        && s.chars().any(|c| c.is_ascii_alphabetic()) {
        return Some(format!("#{s}"));
    }
    // 有符号/无符号十进制整数（attheme）
    if let Ok(n) = s.parse::<i64>() {
        let u = n as u32;
        let (a, r, g, b) = ((u >> 24) & 0xff, (u >> 16) & 0xff, (u >> 8) & 0xff, u & 0xff);
        return Some(if a > 0 && a < 255 {
            format!("#{a:02x}{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}")
        });
    }
    if let Some(m) = regex::Regex::new(r"^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)").ok()
        .and_then(|re| re.captures(s).map(|c| (c[1].to_string(), c[2].to_string(), c[3].to_string()))) {
        let (r, g, b): (u32, u32, u32) = (m.0.parse().ok()?, m.1.parse().ok()?, m.2.parse().ok()?);
        return Some(format!("#{:02x}{:02x}{:02x}", r.min(255), g.min(255), b.min(255)));
    }
    None
}
fn color_to_signed(hex: &str) -> i32 {
    let h = hex.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0);
    if h.len() == 6 { (0xff00_0000 | v) as i32 } else { v as i32 }
}
fn is_jpeg(b: &[u8]) -> bool { b.len() >= 3 && b[0] == 0xff && b[1] == 0xd8 && b[2] == 0xff }
fn is_png(b: &[u8]) -> bool { b.len() >= 4 && &b[..4] == b"\x89PNG" }
fn normalize_wallpaper(raw: &[u8]) -> Option<Vec<u8>> {
    let mut b = raw;
    if b.starts_with(b"WPS\n") { b = &b[4..]; }
    if b.ends_with(b"\nWPE\n") { b = &b[..b.len() - 5]; }
    else if b.ends_with(b"WPE\n") { b = &b[..b.len() - 4]; }
    if is_jpeg(b) || is_png(b) { return Some(b.to_vec()); }
    // 搜索内嵌图片签名
    for i in 0..b.len().saturating_sub(3) {
        if is_jpeg(&b[i..]) || is_png(&b[i..]) { return Some(b[i..].to_vec()); }
    }
    None
}

fn crc32(buf: &[u8]) -> u32 {
    let mut c: u32 = !0;
    for &byte in buf {
        c ^= byte as u32;
        for _ in 0..8 { c = (c >> 1) ^ (0xedb8_8320 & (0u32).wrapping_sub(c & 1)); }
    }
    !c
}
fn make_zip_store(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut centrals = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let nb = name.as_bytes();
        let mut local = Vec::new();
        local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // flags
        local.extend_from_slice(&0u16.to_le_bytes()); // method store
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(nb);
        local.extend_from_slice(data);
        out.extend_from_slice(&local);
        let mut central = Vec::new();
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(nb);
        centrals.extend_from_slice(&central);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&centrals);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(centrals.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}
/// 解析 ZIP 本地条目（仅 store 方法；deflate 条目跳过并在结果中缺失）
fn parse_zip_store(buf: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut i = 0usize;
    let u16le = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let u32le = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize;
    while i + 30 <= buf.len() && &buf[i..i + 4] == b"PK\x03\x04" {
        let method = u16le(buf, i + 8);
        let comp = u32le(buf, i + 18);
        let nlen = u16le(buf, i + 26);
        let elen = u16le(buf, i + 28);
        let name = String::from_utf8_lossy(&buf[i + 30..(i + 30 + nlen).min(buf.len())]).to_string();
        let start = i + 30 + nlen + elen;
        let end = (start + comp).min(buf.len());
        if method == 0 && !name.contains("..") && !name.starts_with('/') {
            out.insert(name.clone(), buf[start..end].to_vec());
            if let Some(base) = name.rsplit('/').next() {
                out.entry(base.to_string()).or_insert_with(|| buf[start..end].to_vec());
            }
        }
        if comp == 0 && method != 0 { break; } // data descriptor 场景无法靠本地头推进
        i = end;
    }
    out
}

fn parse_attheme(buf: &[u8]) -> Option<ThemeDoc> {
    let wps = buf.windows(4).position(|w| w == b"WPS\n");
    let text_end = wps.unwrap_or(buf.len());
    let text = String::from_utf8_lossy(&buf[..text_end]);
    let mut colors = BTreeMap::new();
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with("//") || s == "end" { continue; }
        let Some(eq) = s.find('=') else { continue };
        let key = s[..eq].trim();
        if key == "wallpaperFileOffset" || key.is_empty() { continue; }
        if let Some(c) = parse_color(&s[eq + 1..]) { colors.insert(key.to_string(), c); }
    }
    if colors.is_empty() { return None; }
    let wallpaper = wps.and_then(|i| normalize_wallpaper(&buf[i + 4..]));
    Some(ThemeDoc { fmt: Some(ThemeFmt::Android), colors, wallpaper, ..Default::default() })
}
fn parse_desktop_text(text: &str) -> BTreeMap<String, String> {
    let mut raw: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with("//") { continue; }
        let no_comment = s.split("//").next().unwrap_or(s);
        for part in no_comment.split(';') {
            let part = part.trim();
            let Some(col) = part.find(':') else { continue };
            let key = part[..col].trim();
            let val = part[col + 1..].trim();
            if key.is_empty() || val.is_empty() || key.eq_ignore_ascii_case("wallpaper") { continue; }
            raw.insert(key.to_string(), val.to_string());
        }
    }
    // 别名多轮解析
    let mut colors = BTreeMap::new();
    for (k, v) in &raw {
        let mut cur = v.clone();
        for _ in 0..12 {
            if let Some(c) = parse_color(&cur) {
                colors.insert(k.clone(), c);
                break;
            }
            match raw.get(&cur) {
                Some(next) => cur = next.clone(),
                None => break,
            }
        }
    }
    colors
}
fn parse_desktop(buf: &[u8]) -> Option<ThemeDoc> {
    if buf.starts_with(b"PK\x03\x04") {
        let files = parse_zip_store(buf);
        let color_buf = files.iter()
            .find(|(n, _)| n.to_lowercase().ends_with("colors.tdesktop-theme")
                || n.to_lowercase().ends_with(".tdesktop-palette"))
            .map(|(_, v)| v.clone())
            .or_else(|| files.values().find(|v| !is_jpeg(v) && !is_png(v)).cloned())?;
        let colors = parse_desktop_text(&String::from_utf8_lossy(&color_buf));
        if colors.is_empty() { return None; }
        let wallpaper = files.values().find_map(|v| normalize_wallpaper(v));
        return Some(ThemeDoc { fmt: Some(ThemeFmt::Desktop), colors, wallpaper, ..Default::default() });
    }
    let text = String::from_utf8_lossy(buf);
    let colors = parse_desktop_text(&text);
    if colors.is_empty() { return None; }
    let slug = regex::Regex::new(r"t\.me/bg/([A-Za-z0-9_\-]+)").ok()
        .and_then(|re| re.captures(&text).map(|c| c[1].to_string()));
    Some(ThemeDoc { fmt: Some(ThemeFmt::Desktop), colors, wallpaper_slug: slug, ..Default::default() })
}
fn parse_tgx(buf: &[u8]) -> Option<ThemeDoc> {
    let text = String::from_utf8_lossy(buf);
    let mut colors = BTreeMap::new();
    let mut slug = None;
    let mut based_on = None;
    let mut section = "";
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") { continue; }
        if ["!", "@", "#"].contains(&line) { section = line; continue; }
        if section == "!" {
            if let Some(v) = line.strip_prefix("wallpaper:") {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if v.len() > 8 { slug = Some(v.to_string()); }
            }
            continue;
        }
        if section == "@" {
            if let Some(v) = line.strip_prefix("dark:") {
                based_on = Some(if ["1", "true"].contains(&v.trim()) { "night" } else { "day" }.to_string());
            }
            continue;
        }
        let Some(col) = line.rfind(':') else { continue };
        let val = line[col + 1..].trim();
        let Some(c) = parse_color(val) else { continue };
        for k in line[..col].split(',') {
            let k = k.trim();
            if !k.is_empty() { colors.insert(k.to_string(), c.clone()); }
        }
    }
    if colors.is_empty() && slug.is_none() {
        // JSON 兜底
        return parse_json_colors(buf, ThemeFmt::Tgx);
    }
    Some(ThemeDoc { fmt: Some(ThemeFmt::Tgx), colors, wallpaper_slug: slug, based_on, ..Default::default() })
}
fn parse_ios(buf: &[u8]) -> Option<ThemeDoc> {
    let text = String::from_utf8_lossy(buf);
    if !(text.contains("basedOn:") || text.contains("navBar:") || text.contains("chatList:")) {
        return parse_json_colors(buf, ThemeFmt::Ios);
    }
    let mut colors = BTreeMap::new();
    let mut slug = None;
    let mut based_on = None;
    let mut stack: Vec<String> = Vec::new();
    for raw in text.lines() {
        if raw.trim().is_empty() { continue; }
        let indent = raw.len() - raw.trim_start().len();
        let level = indent / 2;
        while stack.len() > level { stack.pop(); }
        let line = raw.trim();
        let Some(col) = line.find(':') else { continue };
        let key = line[..col].trim().to_string();
        let val = line[col + 1..].trim().to_string();
        if val.is_empty() || ["true", "false", "clear", "light", "dark"].contains(&val.as_str()) {
            if key == "basedOn" { based_on = Some(val.clone()); }
            if stack.len() == level { stack.push(key); } else { stack[level] = key; stack.truncate(level + 1); }
            continue;
        }
        if key == "basedOn" { based_on = Some(val.clone()); continue; }
        if key == "defaultWallpaper" {
            let first = val.split_whitespace().next().unwrap_or("");
            if first.len() > 8 && parse_color(first).is_none() {
                slug = Some(first.to_string());
            } else if let Some(c) = parse_color(first) {
                colors.insert("chat.defaultWallpaper".into(), c);
            }
            continue;
        }
        if let Some(c) = parse_color(&val) {
            let mut path = stack[..level.min(stack.len())].to_vec();
            path.push(key.clone());
            colors.insert(path.join("."), c.clone());
            colors.entry(key).or_insert(c);
        }
    }
    if colors.is_empty() && slug.is_none() { return None; }
    Some(ThemeDoc { fmt: Some(ThemeFmt::Ios), colors, wallpaper_slug: slug, based_on, ..Default::default() })
}
fn parse_json_colors(buf: &[u8], fmt: ThemeFmt) -> Option<ThemeDoc> {
    let v: Value = serde_json::from_slice(buf).ok()?;
    let obj = v.as_object()?;
    let mut colors = BTreeMap::new();
    for (k, val) in obj {
        if let Some(s) = val.as_str() {
            if let Some(c) = parse_color(s) { colors.insert(k.clone(), c); }
        }
    }
    if colors.is_empty() { return None; }
    Some(ThemeDoc { fmt: Some(fmt), colors, ..Default::default() })
}
fn parse_cloud_json(buf: &[u8]) -> Option<ThemeDoc> {
    let v: Value = serde_json::from_slice(buf).ok()?;
    let settings = if v.get("musegramExport").and_then(|x| x.as_str()) == Some("cloud-theme-settings") {
        v.get("settings")?.clone()
    } else if v.get("accentColor").is_some() {
        v.clone()
    } else {
        v.get("settings")?.clone()
    };
    let accent = settings.get("accentColor").and_then(|x| x.as_i64())?;
    let mut colors = BTreeMap::new();
    let accent_hex = parse_color(&accent.to_string())?;
    for k in ["windowBackgroundWhiteBlueText", "actionBarDefault", "accent", "primaryColor"] {
        colors.insert(k.to_string(), accent_hex.clone());
    }
    if let Some(out) = settings.get("outboxAccentColor").and_then(|x| x.as_i64()) {
        if let Some(c) = parse_color(&out.to_string()) {
            colors.insert("chat_outBubble".into(), c);
        }
    }
    let slug = settings.pointer("/wallpaper/slug").and_then(|x| x.as_str()).map(|s| s.to_string())
        .or_else(|| v.pointer("/palettePreview/wallpaperSlug").and_then(|x| x.as_str()).map(|s| s.to_string()));
    Some(ThemeDoc { fmt: Some(ThemeFmt::Android), colors, wallpaper_slug: slug, ..Default::default() })
}
fn detect_fmt(buf: &[u8]) -> Option<ThemeFmt> {
    if buf.starts_with(b"PK\x03\x04") { return Some(ThemeFmt::Desktop); }
    let head = String::from_utf8_lossy(&buf[..buf.len().min(4096)]).to_string();
    let t = head.trim();
    if t.starts_with('!') || (head.contains("\n#\n") && head.contains("bubbleIn_background")) {
        return Some(ThemeFmt::Tgx);
    }
    if (head.contains("basedOn:") || t.starts_with("name:"))
        && (head.contains("navBar:") || head.contains("chatList:")) {
        return Some(ThemeFmt::Ios);
    }
    if t.starts_with('{') { return Some(ThemeFmt::Android); } // cloud json / legacy
    if buf.windows(4).any(|w| w == b"WPS\n")
        || head.lines().any(|l| regex::Regex::new(r"^[A-Za-z0-9_]+=").map(|re| re.is_match(l.trim())).unwrap_or(false)) {
        return Some(ThemeFmt::Android);
    }
    if head.lines().any(|l| l.contains(':') && l.contains(';')) {
        return Some(ThemeFmt::Desktop);
    }
    None
}
fn parse_theme(buf: &[u8], hint: Option<ThemeFmt>) -> Option<ThemeDoc> {
    if let Some(doc) = parse_cloud_json(buf) { return Some(doc); }
    match hint.or_else(|| detect_fmt(buf))? {
        ThemeFmt::Android => parse_attheme(buf),
        ThemeFmt::Desktop => parse_desktop(buf),
        ThemeFmt::Tgx => parse_tgx(buf),
        ThemeFmt::Ios => parse_ios(buf),
    }
}

/// 常用键别名（android <-> desktop/tgx/ios），渲染前补齐缺失键
fn expand_aliases(colors: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    const ALIASES: &[(&str, &str)] = &[
        ("windowBackgroundWhite", "windowBg"),
        ("windowBackgroundWhite", "chatListBackground"),
        ("windowBackgroundWhite", "list.plainBg"),
        ("windowBackgroundWhiteBlackText", "windowFg"),
        ("windowBackgroundWhiteBlackText", "list.primaryText"),
        ("windowBackgroundWhiteBlueText", "primaryColor"),
        ("windowBackgroundWhiteBlueText", "accent"),
        ("windowBackgroundWhiteBlueText", "list.accent"),
        ("actionBarDefault", "titleBg"),
        ("actionBarDefault", "headerBackground"),
        ("chat_inBubble", "msgInBg"),
        ("chat_inBubble", "bubbleIn_background"),
        ("chat_outBubble", "msgOutBg"),
        ("chat_outBubble", "bubbleOut_background"),
        ("chat_messageTextIn", "msgInFg"),
        ("chat_messageTextOut", "msgOutFg"),
        ("windowBackgroundGray", "windowBgOver"),
        ("divider", "separatorFg"),
    ];
    let mut out = colors.clone();
    for (a, b) in ALIASES {
        if let Some(v) = colors.get(*a) { out.entry(b.to_string()).or_insert_with(|| v.clone()); }
        if let Some(v) = colors.get(*b) { out.entry(a.to_string()).or_insert_with(|| v.clone()); }
    }
    out
}
fn render_theme(doc: &ThemeDoc, target: ThemeFmt, title: &str) -> Vec<u8> {
    let colors = expand_aliases(&doc.colors);
    match target {
        ThemeFmt::Android => {
            let mut lines: Vec<String> = colors.iter()
                .filter(|(k, _)| !k.contains('.'))
                .map(|(k, v)| format!("{k}={}", color_to_signed(v))).collect();
            let text = lines.join("\n") + "\n";
            let _ = &mut lines;
            match &doc.wallpaper {
                Some(wp) => {
                    let offset = text.len() + "wallpaperFileOffset=".len()
                        + (text.len() + 22).to_string().len() + 1;
                    let mut out = format!("wallpaperFileOffset={offset}\n{text}").into_bytes();
                    out.extend_from_slice(b"WPS\n");
                    out.extend_from_slice(wp);
                    out.extend_from_slice(b"\nWPE\n");
                    out
                }
                None => format!("wallpaperFileOffset=-1\n{text}").into_bytes(),
            }
        }
        ThemeFmt::Desktop => {
            let mut text = String::new();
            for (k, v) in colors.iter().filter(|(k, _)| !k.contains('.')) {
                text += &format!("{k}: {};\n", &v[..7.min(v.len())]);
            }
            if doc.wallpaper.is_none() {
                if let Some(slug) = &doc.wallpaper_slug {
                    text += &format!("wallpaper: t.me/bg/{slug};\n");
                }
            }
            match &doc.wallpaper {
                Some(wp) => {
                    let bg_name = if is_png(wp) { "background.png" } else { "background.jpg" };
                    make_zip_store(&[("colors.tdesktop-theme", text.as_bytes()), (bg_name, wp)])
                }
                None => text.into_bytes(),
            }
        }
        ThemeFmt::Tgx => {
            let dark = doc.based_on.as_deref().map(|b| b.contains("night") || b.contains("dark")).unwrap_or(false);
            let mut text = format!("!\nname: {title}\n");
            if let Some(slug) = &doc.wallpaper_slug { text += &format!("wallpaper: {slug}\n"); }
            text += &format!("@\ndark: {}\n#\n", if dark { 1 } else { 0 });
            for (k, v) in colors.iter().filter(|(k, _)| !k.contains('.')) {
                text += &format!("{k}: {}\n", &v[..7.min(v.len())]);
            }
            text.into_bytes()
        }
        ThemeFmt::Ios => {
            let based = doc.based_on.clone().unwrap_or_else(|| "day".into());
            let mut text = format!("name: {title}\nbasedOn: {based}\nchat:\n");
            if let Some(slug) = &doc.wallpaper_slug {
                text += &format!("  defaultWallpaper: {slug} blur: 0 motion: true\n");
            }
            text += "list:\n";
            for (k, v) in &colors {
                let hex = v.trim_start_matches('#');
                let hex = if hex.len() == 8 { &hex[2..] } else { hex };
                if let Some(leaf) = k.strip_prefix("list.") {
                    text += &format!("  {leaf}: {hex}\n");
                }
            }
            // 其余键平铺在 root 段（本插件解析器可回读；官方 iOS 对未知键忽略）
            text += "root:\n";
            for (k, v) in colors.iter().filter(|(k, _)| !k.contains('.')) {
                let hex = v.trim_start_matches('#');
                let hex = if hex.len() == 8 { &hex[2..] } else { hex };
                text += &format!("  {k}: {hex}\n");
            }
            text.into_bytes()
        }
    }
}
fn cloud_settings_json(doc: &ThemeDoc, title: &str) -> String {
    let colors = expand_aliases(&doc.colors);
    let pick = |keys: &[&str]| keys.iter().find_map(|k| colors.get(*k)).cloned();
    let accent = pick(&["windowBackgroundWhiteBlueText", "primaryColor", "accent", "actionBarDefault"])
        .unwrap_or_else(|| "#3390ec".into());
    let outbox = pick(&["chat_outBubble", "msgOutBg", "bubbleOut_background"]).unwrap_or_else(|| accent.clone());
    let bg = pick(&["windowBackgroundWhite", "windowBg", "chatListBackground"]).unwrap_or_else(|| "#ffffff".into());
    let dark = {
        let h = bg.trim_start_matches('#');
        let v = u32::from_str_radix(&h[h.len().saturating_sub(6)..], 16).unwrap_or(0xffffff);
        let (r, g, b) = ((v >> 16) & 0xff, (v >> 8) & 0xff, v & 0xff);
        (r * 299 + g * 587 + b * 114) / 1000 < 128
    };
    json!({
        "musegramExport": "cloud-theme-settings",
        "title": title,
        "settings": {
            "_": "themeSettings",
            "baseTheme": if dark { "baseThemeNight" } else { "baseThemeDay" },
            "accentColor": color_to_signed(&accent),
            "outboxAccentColor": color_to_signed(&outbox),
            "messageColors": [color_to_signed(&outbox)],
            "wallpaper": doc.wallpaper_slug.as_ref().map(|s| json!({"slug": s})),
        },
        "palettePreview": {
            "accent": accent, "outbox": outbox, "background": bg, "dark": dark,
            "basedOn": if dark { "night" } else { "day" },
            "wallpaperSlug": doc.wallpaper_slug,
        },
    }).to_string()
}

async fn theme_send_file(ctx: &Ctx, msg: &Message, file_name: &str, bytes: &[u8], caption: &str) -> anyhow::Result<()> {
    let dir = ctx.root.join("temp/theme");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(file_name.replace('/', "_"));
    std::fs::write(&path, bytes)?;
    let uploaded = ctx.client.upload_file(&path).await?;
    let pref = peer_ref_of(ctx, msg).await.ok_or_else(|| anyhow::anyhow!("无法解析当前对话"))?;
    ctx.client.send_message(pref, InputMessage::new().text(caption).document(uploaded)).await?;
    let _ = std::fs::remove_file(&path);
    Ok(())
}
async fn theme_download_reply(ctx: &Ctx, msg: &Message) -> anyhow::Result<Vec<u8>> {
    let reply = get_reply_msg(ctx, msg).await
        .ok_or_else(|| anyhow::anyhow!("请回复主题文件"))?;
    if reply.media().is_none() { anyhow::bail!("请回复主题文件"); }
    let dir = ctx.root.join("temp/theme");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("dl_{}_{}", now_ms(), reply.id()));
    if !reply.download_media(&path).await? { anyhow::bail!("下载失败"); }
    let bytes = std::fs::read(&path)?;
    let _ = std::fs::remove_file(&path);
    if bytes.len() > 20 * 1024 * 1024 { anyhow::bail!("文件过大"); }
    Ok(bytes)
}
async fn theme_send_all(ctx: &Ctx, msg: &Message, title: &str, slug: &str, doc: &ThemeDoc) -> anyhow::Result<Vec<String>> {
    let mut sent = Vec::new();
    for target in [ThemeFmt::Android, ThemeFmt::Ios, ThemeFmt::Tgx, ThemeFmt::Desktop] {
        let out = render_theme(doc, target, title);
        theme_send_file(ctx, msg, &format!("{slug}{}", target.ext()), &out,
            &format!("✅ {} · {} 色 · {}KB", target.label(), doc.colors.len(),
                (out.len() / 1024).max(1))).await?;
        sent.push(target.label().to_string());
    }
    if let Some(wp) = &doc.wallpaper {
        let ext = if is_png(wp) { "png" } else { "jpg" };
        theme_send_file(ctx, msg, &format!("{slug}-chat-background.{ext}"), wp,
            "🖼️ 移动端聊天背景").await?;
    }
    let settings = cloud_settings_json(doc, title);
    theme_send_file(ctx, msg, &format!("{slug}-cloud-settings.json"), settings.as_bytes(),
        "☁️ 云端 themeSettings（Unigram / Web / WebK / WebA）").await?;
    sent.push("Cloud settings".into());
    Ok(sent)
}
/// raw TL 下载 document 字节（upload.getFile 分片）
async fn tl_download_document(ctx: &Ctx, doc: &tl::types::Document) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut offset: i64 = 0;
    loop {
        let resp = ctx.client.invoke(&tl::functions::upload::GetFile {
            precise: false,
            cdn_supported: false,
            location: tl::enums::InputFileLocation::InputDocumentFileLocation(
                tl::types::InputDocumentFileLocation {
                    id: doc.id,
                    access_hash: doc.access_hash,
                    file_reference: doc.file_reference.clone(),
                    thumb_size: String::new(),
                }),
            offset,
            limit: 512 * 1024,
        }).await?;
        match resp {
            tl::enums::upload::File::File(f) => {
                let n = f.bytes.len();
                out.extend_from_slice(&f.bytes);
                offset += n as i64;
                if n < 512 * 1024 || (doc.size > 0 && offset >= doc.size) { break; }
            }
            tl::enums::upload::File::CdnRedirect(_) => {
                anyhow::bail!("CDN 重定向下载未实现");
            }
        }
        if out.len() > 20 * 1024 * 1024 { anyhow::bail!("文件过大"); }
    }
    Ok(out)
}
fn gen_slug() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..12).map(|_| {
        let c = rng.gen_range(0..62);
        match c {
            0..=9 => (b'0' + c) as char,
            10..=35 => (b'a' + c - 10) as char,
            _ => (b'A' + c - 36) as char,
        }
    }).collect()
}

struct Theme;
impl Theme {
    async fn handle_link(&self, ctx: &Ctx, msg: &Message, slug: &str) -> anyhow::Result<()> {
        ctx.edit_or_reply(msg, &format!("⏳ {} 处理中…", esc(slug))).await?;
        let mut merged = ThemeDoc::default();
        let mut title = slug.to_string();
        let mut errors: Vec<String> = Vec::new();
        // Android 优先合并（移动端壁纸来源），其余格式补色
        for fmt in [ThemeFmt::Android, ThemeFmt::Ios, ThemeFmt::Tgx, ThemeFmt::Desktop] {
            let resp = ctx.client.invoke(&tl::functions::account::GetTheme {
                format: fmt.api_name().to_string(),
                theme: tl::enums::InputTheme::Slug(tl::types::InputThemeSlug { slug: slug.to_string() }),
            }).await;
            let theme = match resp {
                Ok(tl::enums::Theme::Theme(t)) => t,
                Err(e) => { errors.push(format!("getTheme({}): {e}", fmt.api_name())); continue; }
            };
            if !theme.title.is_empty() { title = theme.title.clone(); }
            if let Some(settings) = &theme.settings {
                for s in settings {
                    if let tl::enums::ThemeSettings::Settings(s) = s {
                        if merged.colors.is_empty() {
                            if let Some(c) = parse_color(&s.accent_color.to_string()) {
                                for k in ["windowBackgroundWhiteBlueText", "actionBarDefault", "accent"] {
                                    merged.colors.entry(k.to_string()).or_insert_with(|| c.clone());
                                }
                            }
                        }
                        if merged.wallpaper_slug.is_none() {
                            if let Some(tl::enums::WallPaper::Paper(wp)) = &s.wallpaper {
                                if wp.slug.len() > 8 { merged.wallpaper_slug = Some(wp.slug.clone()); }
                            }
                        }
                    }
                }
            }
            if let Some(tl::enums::Document::Document(doc)) = &theme.document {
                match tl_download_document(ctx, doc).await {
                    Ok(bytes) => {
                        if let Some(parsed) = parse_theme(&bytes, Some(fmt)) {
                            for (k, v) in parsed.colors {
                                merged.colors.entry(k).or_insert(v);
                            }
                            // 移动端壁纸只取 Android/iOS/TGX，Desktop 壁纸不注入移动端
                            if merged.wallpaper.is_none() && fmt != ThemeFmt::Desktop {
                                merged.wallpaper = parsed.wallpaper;
                            }
                            if merged.wallpaper_slug.is_none() {
                                merged.wallpaper_slug = parsed.wallpaper_slug;
                            }
                            if merged.based_on.is_none() { merged.based_on = parsed.based_on; }
                        }
                    }
                    Err(e) => errors.push(format!("download({}): {e}", fmt.api_name())),
                }
            }
        }
        if merged.colors.is_empty() {
            ctx.edit_or_reply(msg, &format!("❌ 无法获取主题 {}\n调试: {}",
                code(slug), esc(&errors.join(" | ")))).await?;
            return Ok(());
        }
        let sent = theme_send_all(ctx, msg, &title, slug, &merged).await?;
        ctx.edit_or_reply(msg, &format!("🎨 <b>{}</b>\n🔗 {}\n📊 合并 {} 色\n✅ 已输出: {}",
            esc(&title), code(&format!("t.me/addtheme/{slug}")),
            merged.colors.len(), sent.join(" · "))).await?;
        Ok(())
    }
    async fn handle_cloud(&self, ctx: &Ctx, msg: &Message, settings_only: bool) -> anyhow::Result<()> {
        let bytes = theme_download_reply(ctx, msg).await?;
        let doc = parse_theme(&bytes, None)
            .ok_or_else(|| anyhow::anyhow!("解析失败"))?;
        let slug = gen_slug();
        if settings_only {
            let colors = expand_aliases(&doc.colors);
            let accent = ["windowBackgroundWhiteBlueText", "primaryColor", "accent", "actionBarDefault"]
                .iter().find_map(|k| colors.get(*k)).cloned().unwrap_or_else(|| "#3390ec".into());
            let outbox = ["chat_outBubble", "msgOutBg"].iter().find_map(|k| colors.get(*k)).cloned();
            let dark = doc.based_on.as_deref().map(|b| b.contains("night")).unwrap_or(false);
            // 壁纸字节 -> 云壁纸 slug
            let mut wp_slug = doc.wallpaper_slug.clone();
            if wp_slug.is_none() {
                if let Some(wp) = &doc.wallpaper {
                    let dir = ctx.root.join("temp/theme");
                    std::fs::create_dir_all(&dir)?;
                    let ext = if is_png(wp) { "png" } else { "jpg" };
                    let path = dir.join(format!("wp_{}.{}", now_ms(), ext));
                    std::fs::write(&path, wp)?;
                    let uploaded = ctx.client.upload_file(&path).await?;
                    let _ = std::fs::remove_file(&path);
                    let resp = ctx.client.invoke(&tl::functions::account::UploadWallPaper {
                        for_chat: false,
                        file: uploaded.raw,
                        mime_type: if ext == "png" { "image/png" } else { "image/jpeg" }.to_string(),
                        settings: tl::enums::WallPaperSettings::Settings(
                            tl::types::WallPaperSettings {
                                blur: false, motion: false,
                                background_color: None, second_background_color: None,
                                third_background_color: None, fourth_background_color: None,
                                intensity: Some(50), rotation: None, emoticon: None,
                            }),
                    }).await;
                    if let Ok(tl::enums::WallPaper::Paper(w)) = resp {
                        wp_slug = Some(w.slug);
                    }
                }
            }
            let created = ctx.client.invoke(&tl::functions::account::CreateTheme {
                slug: slug.clone(),
                title: format!("Musegram Cloud ({})", if dark { "dark" } else { "light" }),
                document: None,
                settings: Some(vec![tl::enums::InputThemeSettings::Settings(
                    tl::types::InputThemeSettings {
                        message_colors_animated: false,
                        base_theme: if dark {
                            tl::enums::BaseTheme::Night
                        } else {
                            tl::enums::BaseTheme::Day
                        },
                        accent_color: color_to_signed(&accent),
                        outbox_accent_color: outbox.as_deref().map(color_to_signed),
                        message_colors: outbox.as_deref().map(|o| vec![color_to_signed(o)]),
                        wallpaper: wp_slug.as_ref().map(|s| tl::enums::InputWallPaper::Slug(
                            tl::types::InputWallPaperSlug { slug: s.clone() })),
                        wallpaper_settings: wp_slug.as_ref().map(|_| tl::enums::WallPaperSettings::Settings(
                            tl::types::WallPaperSettings {
                                blur: false, motion: true,
                                background_color: None, second_background_color: None,
                                third_background_color: None, fourth_background_color: None,
                                intensity: Some(50), rotation: None, emoticon: None,
                            })),
                    })]),
            }).await?;
            let theme_slug = match created { tl::enums::Theme::Theme(t) => t.slug };
            ctx.edit_or_reply(msg, &format!(
                "✅ <b>云端 accent 主题已创建</b>（Unigram / Web / WebK / WebA）\n\n<a href=\"https://t.me/addtheme/{theme_slug}\">https://t.me/addtheme/{theme_slug}</a>\n\n📊 {} 个颜色变量", doc.colors.len())).await?;
            return Ok(());
        }
        // 文件主题：uploadTheme -> createTheme(document)
        let fmt = doc.fmt.unwrap_or(ThemeFmt::Android);
        let rendered = render_theme(&doc, fmt, "Musegram Theme");
        let dir = ctx.root.join("temp/theme");
        std::fs::create_dir_all(&dir)?;
        let file_name = format!("theme{}", fmt.ext());
        let path = dir.join(&file_name);
        std::fs::write(&path, &rendered)?;
        let uploaded = ctx.client.upload_file(&path).await?;
        let _ = std::fs::remove_file(&path);
        let mime = match fmt {
            ThemeFmt::Android => "application/x-tgtheme-android",
            ThemeFmt::Desktop => "application/x-tgtheme-tdesktop",
            ThemeFmt::Tgx => "application/x-tgtheme-macos",
            ThemeFmt::Ios => "application/x-tgtheme-ios",
        };
        let uploaded_doc = ctx.client.invoke(&tl::functions::account::UploadTheme {
            file: uploaded.raw,
            thumb: None,
            file_name,
            mime_type: mime.to_string(),
        }).await?;
        let input_doc = match uploaded_doc {
            tl::enums::Document::Document(d) => tl::enums::InputDocument::Document(
                tl::types::InputDocument { id: d.id, access_hash: d.access_hash, file_reference: d.file_reference }),
            _ => anyhow::bail!("uploadTheme 返回空 document"),
        };
        let created = ctx.client.invoke(&tl::functions::account::CreateTheme {
            slug: slug.clone(),
            title: format!("Musegram Theme ({})", fmt.label()),
            document: Some(input_doc),
            settings: None,
        }).await?;
        let theme_slug = match created { tl::enums::Theme::Theme(t) => t.slug };
        ctx.edit_or_reply(msg, &format!(
            "✅ <b>云端主题创建成功！</b>\n\n<a href=\"https://t.me/addtheme/{theme_slug}\">https://t.me/addtheme/{theme_slug}</a>\n\n📊 {} 个颜色变量 · {}", doc.colors.len(), fmt.label())).await?;
        Ok(())
    }
}
fn theme_target_alias(s: &str) -> Option<ThemeFmt> {
    Some(match s {
        "android" | "official" | "nekogram" | "neko" | "nicegram" | "owlgram"
        | "extera" | "cherrygram" | "materialgram" => ThemeFmt::Android,
        "desktop" | "tdesktop" | "64gram" | "kotatogram" | "ayugram" => ThemeFmt::Desktop,
        "tgx" | "macos" | "mac" => ThemeFmt::Tgx,
        "ios" | "iphone" => ThemeFmt::Ios,
        _ => return None,
    })
}
#[async_trait]
impl Plugin for Theme {
    fn name(&self) -> &'static str { "theme" }
    fn desc(&self) -> &'static str { "主题转换 · 四端 + 云端" }
    fn commands(&self) -> &'static [&'static str] { &["theme"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "🎨 主题转换 · 四端 + 云端\n发送主题文件自动转换全部格式并生成云端 settings；t.me/addtheme 链接自动拉取转换。\n.theme / .theme help - 完整帮助\n.theme <客户端>（回复主题文件）- 转到指定引擎：android/desktop/tgx/macos/ios 及 Nekogram、64Gram 等别名\n.theme link t.me/addtheme/xxx - 拉取云端主题\n.theme cloud（回复文件）- 上传为云端主题\n.theme cloud-settings（回复文件）- 创建云端 accent 主题（Unigram/Web）\n.theme clients - 支持的客户端/引擎列表".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "theme") { return Ok(()); }
        let p = main_prefix(ctx);
        let parts: Vec<&str> = cmd.args.split_whitespace().collect();
        let sub = parts.first().map(|s| s.to_lowercase()).unwrap_or_default();
        match sub.as_str() {
            "" | "help" => {
                ctx.edit_or_reply(cmd.msg, &format!(
                    "<b>🎨 主题转换</b>\n\n<b>用法</b>\n• 发送主题文件 → 自动转换全部格式 + 云端 settings\n• <code>{p}theme &lt;客户端&gt;</code> (回复文件) → 转到指定引擎\n• <code>{p}theme link t.me/addtheme/xxx</code> → 拉取云端主题\n• <code>{p}theme cloud</code> (回复文件) → 上传文件主题\n• <code>{p}theme cloud-settings</code> (回复文件) → 创建云端 accent 主题（Unigram/Web）\n\n<b>官方文件格式（仅 4 种）</b>\n• <code>android</code> → .attheme\n• <code>desktop</code> → .tdesktop-theme\n• <code>tgx</code> / <code>macos</code> → .tgx-theme\n• <code>ios</code> → .tgios-theme")).await?;
            }
            "link" => {
                let Some(link) = parts.get(1) else {
                    ctx.edit_or_reply(cmd.msg, &format!("❌ 链接格式: <code>{p}theme link t.me/addtheme/xxx</code>")).await?;
                    return Ok(());
                };
                match regex::Regex::new(r"t\.me/addtheme/([A-Za-z0-9_\-\.]+)").ok()
                    .and_then(|re| re.captures(link).map(|c| c[1].to_string())) {
                    Some(slug) => self.handle_link(ctx, cmd.msg, &slug).await?,
                    None => { ctx.edit_or_reply(cmd.msg, "❌ 链接格式: t.me/addtheme/xxx").await?; }
                }
            }
            "cloud" => self.handle_cloud(ctx, cmd.msg, false).await?,
            "cloud-settings" => self.handle_cloud(ctx, cmd.msg, true).await?,
            "clients" => {
                ctx.edit_or_reply(cmd.msg, &format!(
                    "<b>支持的客户端 / 引擎</b>\n\n<b>有独立主题文件</b>\n• Android / Nekogram / Nicegram → <code>android</code> · .attheme\n• Desktop / 64Gram / Kotatogram / AyuGram → <code>desktop</code> · .tdesktop-theme\n• Telegram X / macOS → <code>tgx</code> / <code>macos</code> · .tgx-theme\n• iOS → <code>ios</code> · .tgios-theme\n\n<b>仅云端 themeSettings</b>\n• Unigram · Telegram Web / WebK / WebA → <code>{p}theme cloud-settings</code>")).await?;
            }
            "unigram" | "web" | "webk" | "weba" | "telegramweb" => {
                ctx.edit_or_reply(cmd.msg, &format!(
                    "ℹ️ <code>{sub}</code> 无独立主题文件，使用云端 themeSettings：回复主题文件发 <code>{p}theme cloud-settings</code>，或用 <code>{p}theme link t.me/addtheme/xxx</code> 附带的 settings JSON。")).await?;
            }
            _ => {
                if let Some(target) = theme_target_alias(&sub) {
                    let bytes = theme_download_reply(ctx, cmd.msg).await?;
                    let doc = parse_theme(&bytes, None)
                        .ok_or_else(|| anyhow::anyhow!("解析失败"))?;
                    let out = render_theme(&doc, target, "Musegram Theme");
                    theme_send_file(ctx, cmd.msg, &format!("theme{}", target.ext()), &out,
                        &format!("✅ 已转换 {} · {} 个颜色变量", target.label(), doc.colors.len())).await?;
                    if let Some(wp) = &doc.wallpaper {
                        if target == ThemeFmt::Ios || target == ThemeFmt::Tgx {
                            let ext = if is_png(wp) { "png" } else { "jpg" };
                            theme_send_file(ctx, cmd.msg, &format!("theme-chat-background.{ext}"), wp,
                                "🖼️ 聊天背景原图").await?;
                        }
                    }
                } else {
                    ctx.edit_or_reply(cmd.msg, &format!(
                        "❌ 未知客户端/子命令: {}\n\n可选引擎: <code>android</code> · <code>desktop</code> · <code>tgx</code> · <code>macos</code> · <code>ios</code>\n完整列表: <code>{p}theme clients</code>", code(&sub))).await?;
                }
            }
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if !builtin_enabled(ctx, "theme") { return Ok(()); }
        // 只处理自己发出的消息或收藏夹（可编辑），与原版守卫一致
        if !msg.outgoing() && peer_bare(msg) != Some(ctx.me_id) { return Ok(()); }
        let text = msg.text();
        if let Some(slug) = regex::Regex::new(r"t\.me/addtheme/([A-Za-z0-9_\-\.]+)").ok()
            .and_then(|re| re.captures(text).map(|c| c[1].to_string())) {
            // 命令消息本身由 on_command 处理，避免重复
            if text.trim_start().starts_with(&main_prefix(ctx)) { return Ok(()); }
            return self.handle_link(ctx, msg, &slug).await;
        }
        let Some(Media::Document(d)) = msg.media() else { return Ok(()) };
        let name = d.name().unwrap_or("").to_lowercase();
        let size = d.size().unwrap_or(0);
        if size == 0 || size > 5 * 1024 * 1024 { return Ok(()); }
        if ![".attheme", ".tdesktop-theme", ".tgios-theme", ".tgx-theme", ".json", ".tdesktop-palette"]
            .iter().any(|e| name.ends_with(e))
            && !name.contains("theme") && !name.contains("tgx") && !name.contains("settings") {
            return Ok(());
        }
        let dir = ctx.root.join("temp/theme");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("listen_{}_{}", now_ms(), msg.id()));
        if !msg.download_media(&path).await? { return Ok(()); }
        let bytes = std::fs::read(&path)?;
        let _ = std::fs::remove_file(&path);
        let Some(doc) = parse_theme(&bytes, None) else {
            ctx.edit_or_reply(msg, "❌ 无法识别格式，支持 .attheme / .tdesktop-theme / .tgx-theme / .tgios-theme / cloud-settings.json").await?;
            return Ok(());
        };
        let base = name.rsplit('.').nth(1).unwrap_or("theme").to_string();
        let slug: String = base.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .take(48).collect();
        let sent = theme_send_all(ctx, msg, &base, if slug.is_empty() { "theme" } else { &slug }, &doc).await?;
        ctx.edit_or_reply(msg, &format!("🎨 <b>{}</b>\n📊 {} 色\n✅ 已输出: {}",
            esc(&base), doc.colors.len(), sent.join(" · "))).await?;
        Ok(())
    }
}

// ───────────────────────── tpm ─────────────────────────
// 编译内置启停三态：未安装 / 已安装未启用 / 已启用。install=安装并启用。
// 状态：assets/tpm/state.json {installed:[],enabled:[]}；同时写兼容记录
// assets/tpm/plugins.json {name:{url:"",desc,_updatedAt}}（url 空=编译内置）。
// 内置插件启停走 assets/builtin/config.json（core 不可关）。
// 高危名单（原 pluginCatalog HIGH_RISK）保留：安装需 -f，i all 自动跳过。

const HIGH_RISK: &[&str] = &[
    "aban", "acron", "clean", "clean_member", "da", "dme", "exec", "git",
    "keyword", "openlist", "pmcaptcha", "shift", "speedtest", "ssh", "sub", "warp",
];
/// 原远程插件目录（现编译内置），名称与简介与原仓库一致
const REMOTE_CATALOG: &[(&str, &str)] = &[
    ("aban", "批量封禁+举报"), ("acron", "定时任务"), ("admin_board", "管理员活跃看板/锁座"),
    ("aff", "aff 多条管理"), ("annualreport", "年度报告"), ("atadmins", "@管理员"),
    ("atall", "@所有人"), ("audio_to_voice", "音频转语音"), ("autodel", "按聊天删自己全部消息"),
    ("autodelcmd", "只删命令消息规则"), ("autorepeat", "自动复读"), ("bin", "卡头查询"),
    ("checkin", "定时签到"), ("clean", "清理已删除/被封禁私聊等"), ("clean_member", "按条件清群成员"),
    ("clear_sticker", "清除贴纸"), ("convert", "繁简/Gemini 转换"), ("copy_sticker_set", "复制贴纸包"),
    ("da", "删自己在当前群全部历史"), ("dc", "查数据中心"), ("diss", "diss"),
    ("dme", "防撤回删自己消息"), ("eat", "头像合成表情图"), ("eatgif", "头像合成 GIF"),
    ("encode", "Base64/URL 编解码"), ("fbi", "跨群追踪"), ("getstickers", "回复贴纸打包 ZIP"),
    ("gif", "视频转 GIF 贴纸"), ("git", "GitHub 管理"), ("goodnight", "早晚安统计"),
    ("google", "Google 搜索"), ("gt", "翻译"), ("his", "历史消息"), ("ids", "ID 查询"),
    ("keyword", "关键词任务"), ("listusernames", "列用户名"), ("lottery", "群抽奖"),
    ("manage_admin", "管理员管理"), ("mode", "自己消息自动套格式"), ("music", "YouTube 音频下载"),
    ("music_bot", "第三方音乐 bot 中继"), ("name", "自动昵称"), ("openlist", "OpenList 管理/文件操作"),
    ("oxost", "上传 0x0.st"), ("parsehub", "解析链接"), ("pic_to_sticker", "图片转贴纸"),
    ("pmcaptcha", "私聊验证"), ("qr", "二维码生成/识别"), ("rate", "汇率"),
    ("sendat", "定时/间隔发送"), ("shift", "消息转发/定向备份"), ("soutu", "回复图片搜图"),
    ("speedtest", "测速"), ("ssh", "SSH 服务/密钥/防火墙管理"), ("sticker", "收藏贴纸"),
    ("sticker_to_pic", "贴纸转图片"), ("sub", "Sub-Store 管理"), ("sunremove", "解除封禁相关"),
    ("trace", "自动 Reaction 追踪"), ("warp", "Cloudflare WARP/WireGuard 配置"), ("weather", "天气"),
];
const TPM_STATE: &str = "assets/tpm/state.json";
const TPM_RECORDS: &str = "assets/tpm/plugins.json";

fn tpm_state(ctx: &Ctx) -> Value {
    let v = ctx.store.get(TPM_STATE);
    if v.is_object() { v } else { json!({"installed": [], "enabled": []}) }
}
fn tpm_set(ctx: &Ctx, installed: &BTreeSet<String>, enabled: &BTreeSet<String>) {
    ctx.store.set(TPM_STATE, json!({
        "installed": installed.iter().collect::<Vec<_>>(),
        "enabled": enabled.iter().collect::<Vec<_>>(),
    }));
}
fn tpm_sets(ctx: &Ctx) -> (BTreeSet<String>, BTreeSet<String>) {
    let v = tpm_state(ctx);
    let read = |k: &str| v.get(k).and_then(|x| x.as_array()).map(|a| {
        a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()
    }).unwrap_or_default();
    (read("installed"), read("enabled"))
}
fn tpm_record_install(ctx: &Ctx, name: &str, desc: &str) {
    let mut v = ctx.store.get(TPM_RECORDS);
    if !v.is_object() { v = json!({}); }
    v.as_object_mut().unwrap().insert(name.to_string(), json!({
        "url": "", "desc": desc, "_updatedAt": now_ms(),
    }));
    ctx.store.set(TPM_RECORDS, v);
}
fn tpm_record_remove(ctx: &Ctx, name: &str) {
    let mut v = ctx.store.get(TPM_RECORDS);
    if let Some(o) = v.as_object_mut() {
        o.remove(name);
        ctx.store.set(TPM_RECORDS, v);
    }
}
fn remote_desc(name: &str) -> Option<&'static str> {
    REMOTE_CATALOG.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}
fn is_high_risk(name: &str) -> bool { HIGH_RISK.contains(&name) }
fn plugin_state(ctx: &Ctx, name: &str) -> &'static str {
    if let Some(b) = builtin_info(name) {
        if b.2 { return "已启用（核心）"; }
        return if builtin_enabled(ctx, name) { "已启用（内置）" } else { "已安装未启用（内置）" };
    }
    let (installed, enabled) = tpm_sets(ctx);
    if enabled.contains(name) { "已启用" }
    else if installed.contains(name) { "已安装未启用" }
    else { "未安装" }
}

struct Tpm;
#[async_trait]
impl Plugin for Tpm {
    fn name(&self) -> &'static str { "tpm" }
    fn desc(&self) -> &'static str { "插件商城 · 编译内置启停" }
    fn commands(&self) -> &'static [&'static str] { &["tpm"] }
    fn builtin(&self) -> bool { true }
    fn help(&self) -> String {
        "🧩 TPM 插件管理（编译内置 · 启停三态）\n.tpm search [关键词] - 搜索插件商城\n.tpm ls / list [-v] - 已安装与内置状态\n.tpm i / install <插件名...> - 安装并启用（高危需加 -f）\n.tpm i all - 安装全部非高危插件\n.tpm enable <插件名...> - 启用（内置/已安装）\n.tpm disable <插件名...> - 停用（保留已安装）\n.tpm rm <插件名...> / rm all - 卸载到未安装状态\n.tpm update [插件名] - 编译内置版本说明\n.tpm source - 插件源".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let p = main_prefix(ctx);
        let parts: Vec<&str> = cmd.args.split_whitespace().collect();
        let sub = parts.first().map(|s| s.to_lowercase()).unwrap_or_default();
        let rest = &parts[1.min(parts.len())..];
        match sub.as_str() {
            "" | "help" | "h" => {
                ctx.edit_or_reply(cmd.msg, &format!(
                    "<b>🧩 TPM 插件管理</b>（编译内置 · 启停三态）\n\n<code>{p}tpm search [关键词]</code> - 搜索插件商城\n<code>{p}tpm ls [-v]</code> - 已安装与内置状态\n<code>{p}tpm i &lt;插件名...&gt;</code> - 安装并启用（高危需 <code>-f</code>）\n<code>{p}tpm i all</code> - 安装全部非高危\n<code>{p}tpm enable/disable &lt;插件名...&gt;</code> - 启用/停用\n<code>{p}tpm rm &lt;插件名...&gt;</code> - 卸载\n<code>{p}tpm update [插件名]</code> - 版本说明\n<code>{p}tpm source</code> - 插件源")).await?;
            }
            "search" | "s" => {
                let kw = rest.join(" ").to_lowercase();
                let mut lines = vec![format!("<b>🧩 插件商城</b>{}",
                    if kw.is_empty() { String::new() } else { format!(" · 搜索 {}", code(&kw)) })];
                let mut count = 0;
                for (name, desc) in REMOTE_CATALOG {
                    if !kw.is_empty() && !name.contains(&kw) && !desc.to_lowercase().contains(&kw) {
                        continue;
                    }
                    count += 1;
                    let st = plugin_state(ctx, name);
                    let icon = match st {
                        "已启用" => "✅",
                        "已安装未启用" => "⏸️",
                        _ => "⬇️",
                    };
                    lines.push(format!("{icon} <code>{name}</code>{} · {} · {st}",
                        if is_high_risk(name) { " ⚠️高危" } else { "" }, esc(desc)));
                }
                for b in BUILTINS {
                    if !kw.is_empty() && !b.0.contains(&kw) { continue; }
                    count += 1;
                    lines.push(format!("🧩 <code>{}</code>{} · 内置 · {}",
                        b.0, if is_high_risk(b.0) { " ⚠️高危" } else { "" },
                        plugin_state(ctx, b.0)));
                }
                lines.push(format!("\n共 {count} 个。安装: <code>{p}tpm i &lt;名称&gt;</code>（高危加 <code>-f</code>）"));
                send_long(ctx, cmd.msg, &lines.join("\n")).await;
            }
            "ls" | "list" => {
                let verbose = rest.iter().any(|a| *a == "-v" || *a == "--verbose");
                let (installed, enabled) = tpm_sets(ctx);
                let mut lines = vec![format!("<b>📦 已安装插件（{}）</b>", installed.len())];
                if installed.is_empty() {
                    lines.push("（无）".into());
                } else {
                    for name in &installed {
                        lines.push(format!("{} <code>{name}</code>{}{}",
                            if enabled.contains(name) { "✅" } else { "⏸️" },
                            if is_high_risk(name) { " ⚠️高危" } else { "" },
                            if verbose {
                                remote_desc(name).map(|d| format!(" · {}", esc(d))).unwrap_or_default()
                            } else { String::new() }));
                    }
                }
                lines.push("\n<b>🧩 内置插件</b>".into());
                for b in BUILTINS {
                    lines.push(format!("{} <code>{}</code> · {}{}",
                        if builtin_enabled(ctx, b.0) { "✅" } else { "⏸️" },
                        b.0, plugin_state(ctx, b.0),
                        if b.2 { " · 不可停用" } else { "" }));
                }
                send_long(ctx, cmd.msg, &lines.join("\n")).await;
            }
            "i" | "install" => {
                let force = rest.iter().any(|a| *a == "-f" || *a == "--force");
                let names: Vec<String> = rest.iter()
                    .filter(|a| **a != "-f" && **a != "--force")
                    .map(|s| s.to_lowercase()).collect();
                if names.is_empty() {
                    // 回复 .ts 文件安装：编译内置不支持动态加载，明确报错
                    if let Some(reply) = get_reply_msg(ctx, cmd.msg).await {
                        if let Some(Media::Document(d)) = reply.media() {
                            if d.name().unwrap_or("").to_lowercase().ends_with(".ts") {
                                ctx.edit_or_reply(cmd.msg,
                                    "❌ Rust 版为编译内置插件，不支持回复 .ts 文件动态安装。请用 .tpm search 查看目录后 .tpm i <名称> 启用。").await?;
                                return Ok(());
                            }
                        }
                    }
                    ctx.edit_or_reply(cmd.msg, &format!("用法: <code>{p}tpm i &lt;插件名...&gt; [-f]</code>")).await?;
                    return Ok(());
                }
                let (mut installed, mut enabled) = tpm_sets(ctx);
                let mut lines: Vec<String> = Vec::new();
                let targets: Vec<String> = if names.len() == 1 && names[0] == "all" {
                    let mut skipped = Vec::new();
                    let all: Vec<String> = REMOTE_CATALOG.iter()
                        .filter(|(n, _)| {
                            if is_high_risk(n) { skipped.push(*n); false } else { true }
                        })
                        .map(|(n, _)| n.to_string()).collect();
                    if !skipped.is_empty() {
                        lines.push(format!("⚠️ 高危已跳过（需逐个 -f）: {}",
                            skipped.iter().map(|n| code(n)).collect::<Vec<_>>().join(" ")));
                    }
                    all
                } else {
                    names
                };
                for name in &targets {
                    if let Some(b) = builtin_info(name) {
                        if b.2 {
                            lines.push(format!("ℹ️ <code>{name}</code> 核心内置，已启用"));
                        } else {
                            let _ = set_builtin_enabled(ctx, name, true);
                            lines.push(format!("✅ <code>{name}</code> 内置已启用"));
                        }
                        continue;
                    }
                    let Some(desc) = remote_desc(name) else {
                        lines.push(format!("❌ 未知插件: {}", code(name)));
                        continue;
                    };
                    if is_high_risk(name) && !force {
                        lines.push(format!("⚠️ <code>{name}</code> 为高危插件（可批量删除/执行命令类），确认后重发: <code>{p}tpm i {name} -f</code>"));
                        continue;
                    }
                    let was = enabled.contains(name);
                    installed.insert(name.clone());
                    enabled.insert(name.clone());
                    tpm_record_install(ctx, name, desc);
                    lines.push(format!("{} <code>{name}</code> {}",
                        if was { "ℹ️" } else { "✅" },
                        if was { "已是启用状态" } else { "已安装并启用" }));
                }
                tpm_set(ctx, &installed, &enabled);
                send_long(ctx, cmd.msg, &lines.join("\n")).await;
            }
            "enable" | "disable" => {
                let enable = sub == "enable";
                let names: Vec<String> = rest.iter().map(|s| s.to_lowercase()).collect();
                if names.is_empty() {
                    ctx.edit_or_reply(cmd.msg, &format!("用法: <code>{p}tpm {sub} &lt;插件名...&gt;</code>")).await?;
                    return Ok(());
                }
                let (installed, mut enabled) = tpm_sets(ctx);
                let mut lines = Vec::new();
                for name in &names {
                    if let Some(b) = builtin_info(name) {
                        if b.2 {
                            lines.push(format!("ℹ️ <code>{name}</code> 核心内置，不可{}", if enable { "重复启用" } else { "停用" }));
                        } else {
                            let _ = set_builtin_enabled(ctx, name, enable);
                            lines.push(format!("{} <code>{name}</code> 内置已{}", if enable { "✅" } else { "⏸️" }, if enable { "启用" } else { "停用" }));
                        }
                        continue;
                    }
                    if remote_desc(name).is_none() {
                        lines.push(format!("❌ 未知插件: {}", code(name)));
                        continue;
                    }
                    if enable {
                        if !installed.contains(name) {
                            lines.push(format!("❌ <code>{name}</code> 未安装，先 <code>{p}tpm i {name}</code>"));
                        } else {
                            enabled.insert(name.clone());
                            lines.push(format!("✅ <code>{name}</code> 已启用"));
                        }
                    } else if enabled.remove(name) {
                        lines.push(format!("⏸️ <code>{name}</code> 已停用（仍已安装）"));
                    } else {
                        lines.push(format!("ℹ️ <code>{name}</code> 本就未启用"));
                    }
                }
                tpm_set(ctx, &installed, &enabled);
                send_long(ctx, cmd.msg, &lines.join("\n")).await;
            }
            "rm" | "remove" | "uninstall" => {
                let names: Vec<String> = rest.iter().map(|s| s.to_lowercase()).collect();
                if names.is_empty() {
                    ctx.edit_or_reply(cmd.msg, &format!("用法: <code>{p}tpm rm &lt;插件名...|all&gt;</code>")).await?;
                    return Ok(());
                }
                let (mut installed, mut enabled) = tpm_sets(ctx);
                let mut lines = Vec::new();
                if names.len() == 1 && names[0] == "all" {
                    let n = installed.len();
                    for name in installed.iter() { tpm_record_remove(ctx, name); }
                    installed.clear();
                    enabled.clear();
                    lines.push(format!("🗑️ 已卸载全部 {n} 个插件（内置不受影响）"));
                } else {
                    for name in &names {
                        if builtin_info(name).is_some() {
                            lines.push(format!("❌ <code>{name}</code> 为内置插件，不可卸载；非核心可用 <code>{p}tpm disable {name}</code>"));
                        } else if installed.remove(name) {
                            enabled.remove(name);
                            tpm_record_remove(ctx, name);
                            lines.push(format!("🗑️ <code>{name}</code> 已卸载"));
                        } else {
                            lines.push(format!("ℹ️ <code>{name}</code> 未安装"));
                        }
                    }
                }
                tpm_set(ctx, &installed, &enabled);
                send_long(ctx, cmd.msg, &lines.join("\n")).await;
            }
            "update" | "ua" | "upgrade" => {
                ctx.edit_or_reply(cmd.msg,
                    "ℹ️ Rust 版插件为编译内置，随 Musegram 主程序版本更新，没有远程 .ts 下载更新通道。主程序更新用 .update。").await?;
            }
            "upload" | "ul" => {
                ctx.edit_or_reply(cmd.msg,
                    "❌ Rust 版为编译内置插件，没有 .ts 源码可上传，此命令不支持。").await?;
            }
            "source" => {
                match rest.first().map(|s| s.to_lowercase()).as_deref() {
                    None | Some("list") | Some("ls") => {
                        ctx.edit_or_reply(cmd.msg, &format!(
                            "<b>📚 插件源</b>\n• 官方目录（编译内置）: {} 个远程插件 + {} 个内置\n\n第三方源动态安装在 Rust 版不支持（无动态代码加载）。",
                            REMOTE_CATALOG.len(), BUILTINS.len())).await?;
                    }
                    _ => {
                        ctx.edit_or_reply(cmd.msg,
                            "❌ Rust 版不支持添加/删除第三方插件源（编译内置，无动态加载）。").await?;
                    }
                }
            }
            _ => {
                ctx.edit_or_reply(cmd.msg, &format!("❌ 未知子命令: {}\n发 <code>{p}tpm help</code> 查看用法", code(&sub))).await?;
            }
        }
        Ok(())
    }
}
