//! Musegram 远程插件第 3 组（16 个）Rust 转写：
//! aban, acron, admin_board, aff, annualreport, atadmins, atall,
//! audio_to_voice, autodel, autodelcmd, autorepeat, bin, checkin, clean,
//! clean_member, clear_sticker。
//! 命令/别名/子命令/数据文件路径对齐 musegram-current/plugins-available/<名>.ts。
//! 已知核心缺口（trait/Ctx 无对应接口，代码内如实处理，见各处注释）：
//! - 面板 UI（panelAdapter）未实现；面板写入的配置文件照常读取并按其生效。
//! - 核心分发对主人已匹配命令直接 return、不再调 on_message，故 autodelcmd
//!   监听不到绝大多数自己发出的命令消息（逻辑已实现，待核心放行后生效）。
//! - acron cmd 类型：发送命令消息后靠核心收到自己消息时分发，无直接分发接口。
//! - autodel 原版 SQLite 经 python3 sqlite3 读写（与 convert 组同法），
//!   无 python3 时降级 Store JSON（assets/autodel/autodel.json），不假装兼容。

use crate::plugin::{Cmd, Ctx, Plugin};
use async_trait::async_trait;
use grammers_client::media::Attribute;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::tl::{enums, functions, types};
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(Aban::default()),
        Arc::new(Acron::default()),
        Arc::new(AdminBoard),
        Arc::new(Aff),
        Arc::new(AnnualReport),
        Arc::new(AtAdmins),
        Arc::new(AtAll),
        Arc::new(AudioToVoice),
        Arc::new(Autodel::default()),
        Arc::new(AutodelCmd::default()),
        Arc::new(Autorepeat::default()),
        Arc::new(Bin),
        Arc::new(Checkin::default()),
        Arc::new(Clean),
        Arc::new(CleanMember::default()),
        Arc::new(ClearSticker),
    ]
}

// ---------------------------------------------------------------- 通用 helpers

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
fn now_s() -> i64 { now_ms() / 1000 }

static RNG: AtomicU64 = AtomicU64::new(0);
fn rand_u64() -> u64 {
    let mut x = RNG.load(Ordering::Relaxed);
    if x == 0 { x = (now_ms() as u64) ^ 0x9e3779b97f4a7c15; }
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    RNG.store(x, Ordering::Relaxed);
    x
}
fn rand_range(lo: i64, hi: i64) -> i64 { // [lo, hi]
    if hi <= lo { return lo; }
    lo + (rand_u64() % ((hi - lo + 1) as u64)) as i64
}

async fn sleep_ms(ms: u64) { if ms > 0 { tokio::time::sleep(Duration::from_millis(ms)).await; } }

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn unesc(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
        .replace("&#39;", "'").replace("&nbsp;", " ").replace("&amp;", "&")
}
fn utf16_len(s: &str) -> i32 { s.encode_utf16().count() as i32 }
fn trunc_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "..." }
}

/// 极简 HTML -> (纯文本, entities)：b/strong/i/em/u/s/strike/del/code/pre/
/// blockquote(expandable)/spoiler/a href（含 tg://user?id= 提及）/br。
/// grammers html feature 未开启，故自备（与 builtin_core 同法）。
fn html_parse(html: &str) -> (String, Vec<enums::MessageEntity>) {
    let mut text = String::new();
    let mut entities: Vec<enums::MessageEntity> = Vec::new();
    let mut stack: Vec<(String, i32, Option<String>)> = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix('<') {
            if let Some(end) = stripped.find('>') {
                let tag_raw = &stripped[..end];
                rest = &stripped[end + 1..];
                let closing = tag_raw.starts_with('/');
                let body = tag_raw.trim_start_matches('/').trim();
                let name = body.split_whitespace().next().unwrap_or("").to_lowercase();
                if name == "br" {
                    if !closing { text.push('\n'); }
                    continue;
                }
                if !closing {
                    let href = if name == "a" {
                        body.split("href=").nth(1).map(|v| {
                            let v = v.trim();
                            let v = v.strip_prefix('"').or_else(|| v.strip_prefix('\'')).unwrap_or(v);
                            unesc(v.split(['"', '\'', ' ']).next().unwrap_or(""))
                        })
                    } else { None };
                    let expandable = name == "blockquote" && body.contains("expandable");
                    stack.push((if expandable { "blockquote-expandable".into() } else { name },
                                utf16_len(&text), href));
                } else {
                    let want: Vec<&str> = if name == "blockquote" {
                        vec!["blockquote", "blockquote-expandable"]
                    } else { vec![name.as_str()] };
                    if let Some(pos) = stack.iter().rposition(|(t, _, _)| want.contains(&t.as_str())) {
                        let (tag, offset, href) = stack.remove(pos);
                        let length = utf16_len(&text) - offset;
                        if length > 0 {
                            let e: Option<enums::MessageEntity> = match tag.as_str() {
                                "b" | "strong" => Some(types::MessageEntityBold { offset, length }.into()),
                                "i" | "em" => Some(types::MessageEntityItalic { offset, length }.into()),
                                "u" => Some(types::MessageEntityUnderline { offset, length }.into()),
                                "s" | "strike" | "del" => Some(types::MessageEntityStrike { offset, length }.into()),
                                "code" => Some(types::MessageEntityCode { offset, length }.into()),
                                "pre" => Some(types::MessageEntityPre { offset, length, language: String::new() }.into()),
                                "blockquote" => Some(types::MessageEntityBlockquote { collapsed: false, offset, length }.into()),
                                "blockquote-expandable" => Some(types::MessageEntityBlockquote { collapsed: true, offset, length }.into()),
                                "spoiler" => Some(types::MessageEntitySpoiler { offset, length }.into()),
                                "a" => href.map(|url| {
                                    if let Some(id) = url.strip_prefix("tg://user?id=")
                                        .and_then(|v| v.parse::<i64>().ok()) {
                                        types::InputMessageEntityMentionName {
                                            offset, length,
                                            user_id: types::InputUser { user_id: id, access_hash: 0 }.into(),
                                        }.into()
                                    } else {
                                        types::MessageEntityTextUrl { offset, length, url }.into()
                                    }
                                }),
                                _ => None,
                            };
                            if let Some(e) = e { entities.push(e); }
                        }
                    }
                }
                continue;
            }
        }
        // 文本段：到下一个 '<'（按 char 边界，避免中文/emoji 首字切片 panic）
        let next = rest.char_indices().skip(1).find(|(_, c)| *c == '<')
            .map(|(i, _)| i).unwrap_or(rest.len());
        text.push_str(&unesc(&rest[..next]));
        rest = &rest[next..];
    }
    (text, entities)
}

fn html_msg(html: &str) -> InputMessage {
    let (text, entities) = html_parse(html);
    InputMessage::new().text(text).fmt_entities(entities)
}
fn html_msg_np(html: &str) -> InputMessage {
    let (text, entities) = html_parse(html);
    InputMessage::new().text(text).fmt_entities(entities).link_preview(false)
}
async fn edit_html(_ctx: &Ctx, msg: &Message, html: &str) {
    if msg.edit(html_msg(html)).await.is_err() {
        let _ = msg.reply(html_msg(html)).await;
    }
}
async fn edit_html_np(_ctx: &Ctx, msg: &Message, html: &str) {
    if msg.edit(html_msg_np(html)).await.is_err() {
        let _ = msg.reply(html_msg_np(html)).await;
    }
}
async fn edit_text(_ctx: &Ctx, msg: &Message, text: &str) {
    if msg.edit(text.to_string()).await.is_err() {
        let _ = msg.reply(text.to_string()).await;
    }
}
fn split_chunks(text: &str, max: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut cur = String::new();
    for line in text.split('\n') {
        if !cur.is_empty() && cur.chars().count() + 1 + line.chars().count() > max {
            chunks.push(std::mem::take(&mut cur));
        }
        if line.chars().count() > max {
            if !cur.is_empty() { chunks.push(std::mem::take(&mut cur)); }
            let mut rest: Vec<char> = line.chars().collect();
            while rest.len() > max {
                chunks.push(rest.drain(..max).collect());
            }
            cur = rest.into_iter().collect();
            continue;
        }
        if !cur.is_empty() { cur.push('\n'); }
        cur.push_str(line);
    }
    if !cur.is_empty() || chunks.is_empty() { chunks.push(cur); }
    chunks
}
/// 长文本：首段编辑命令消息，其余逐条回复（HTML）
async fn edit_long_html(ctx: &Ctx, msg: &Message, html: &str) {
    let chunks = split_chunks(html, 3500);
    for (i, c) in chunks.iter().enumerate() {
        if i == 0 { edit_html(ctx, msg, c).await; }
        else { let _ = msg.reply(html_msg(c)).await; }
    }
}

fn flood_wait_secs(s: &str) -> Option<u64> {
    let idx = s.find("FLOOD_WAIT")?;
    let tail = &s[idx + 10..];
    let digits: String = tail.chars().skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}
fn err_code(s: &str) -> String {
    // 从 "rpc error 400: CHAT_ADMIN_REQUIRED (...)" 一类里抽大写错误码
    let mut best = String::new();
    for tok in s.split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')) {
        if tok.len() > best.len() && tok.contains('_') { best = tok.to_string(); }
    }
    if best.is_empty() { s.chars().take(80).collect() } else { best }
}

fn marked_of(id: PeerId) -> i64 { id.bot_api_dialog_id().unwrap_or_else(|| id.bare_id_unchecked()) }
fn raw_msg(msg: &Message) -> Option<&types::Message> {
    match &msg.raw { enums::Message::Message(m) => Some(m), _ => None }
}
fn msg_date(msg: &Message) -> i32 {
    match &msg.raw {
        enums::Message::Message(m) => m.date,
        enums::Message::Service(m) => m.date,
        _ => 0,
    }
}
async fn peer_ref_of(msg: &Message) -> PeerRef {
    match msg.peer_ref().await {
        Ok(Some(r)) => r,
        _ => msg.peer_id().to_ambient_ref(),
    }
}
fn self_ref() -> PeerRef { PeerId::self_user().to_ambient_ref() }
fn ref_from_marked(n: i64, auth: Option<i64>) -> Option<PeerRef> {
    let pid = PeerId::from_bot_api_dialog_id(n)?;
    Some(match auth {
        Some(h) if h != 0 => PeerRef { id: pid, auth: PeerAuth::from_hash(h) },
        _ => pid.to_ambient_ref(),
    })
}
fn user_ref(id: i64, auth: Option<i64>) -> PeerRef {
    let pid = PeerId::user_unchecked(id);
    match auth {
        Some(h) if h != 0 => PeerRef { id: pid, auth: PeerAuth::from_hash(h) },
        _ => pid.to_ambient_ref(),
    }
}
/// 目标字符串 me/@用户名/t.me 链接/数字 marked id -> PeerRef
async fn resolve_target(ctx: &Ctx, target: &str) -> Result<PeerRef, String> {
    let t = target.trim();
    if t == "me" || t.eq_ignore_ascii_case("self") { return Ok(self_ref()); }
    if let Ok(n) = t.parse::<i64>() {
        if n == ctx.me_id { return Ok(self_ref()); }
        return ref_from_marked(n, None).ok_or_else(|| format!("无效的对话 ID: {t}"));
    }
    let name = t.trim_start_matches('@')
        .trim_start_matches("https://t.me/").trim_start_matches("http://t.me/")
        .trim_start_matches("t.me/").split('/').next().unwrap_or("");
    match ctx.client.resolve_username(name).await {
        Ok(Some(peer)) => match peer.to_ref().await {
            Ok(Some(r)) => Ok(r),
            _ => Err(format!("无法获取 @{name} 的 peer ref")),
        },
        Ok(None) => Err(format!("无法解析目标: {t}")),
        Err(e) => Err(format!("无法解析目标 {t}: {}", err_code(&e.to_string()))),
    }
}
async fn delete_msgs(ctx: &Ctx, peer: PeerRef, ids: &[i32]) -> Result<usize, String> {
    let mut n = 0;
    for chunk in ids.chunks(100) {
        ctx.client.delete_messages(peer, chunk).await.map_err(|e| e.to_string())?;
        n += chunk.len();
    }
    Ok(n)
}
fn spawn_auto_delete(ctx: Ctx, peer: PeerRef, id: i32, secs: u64) {
    if secs == 0 { return; }
    let c = ctx;
    tokio::spawn(async move {
        sleep_ms(secs * 1000).await;
        let _ = c.client.delete_messages(peer, &[id]).await;
    });
}

// ---- 时间（Asia/Shanghai = UTC+8，无夏令时）----
fn fmt_ts(ts_s: i64, offset_secs: i64, fmt: &str) -> String {
    chrono::DateTime::from_timestamp(ts_s + offset_secs, 0)
        .map(|d| d.format(fmt).to_string()).unwrap_or_default()
}
fn fmt_sh(ts_s: i64) -> String { fmt_ts(ts_s, 8 * 3600, "%Y-%m-%d %H:%M:%S") }
fn sh_parts(ts_s: i64) -> (i32, u32, u32, u32, u32, u32, u32) {
    use chrono::{Datelike, Timelike};
    let d = chrono::DateTime::from_timestamp(ts_s + 8 * 3600, 0)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).unwrap());
    (d.year(), d.month(), d.day(), d.hour(), d.minute(), d.second(),
     d.weekday().num_days_from_sunday())
}
fn sh_date_str(ts_s: i64) -> String { fmt_ts(ts_s, 8 * 3600, "%Y-%m-%d") }
/// 上海时间某日 00:00 的 unix 秒
fn sh_day_start(ts_s: i64) -> i64 { (ts_s + 8 * 3600) / 86400 * 86400 - 8 * 3600 }

// ---- JSON 小工具 ----
fn obj_of(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(|x| x.as_object().cloned()).unwrap_or_default()
}
fn v_i64(v: Option<&Value>) -> Option<i64> {
    v.and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
}
fn v_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str().map(|s| s.to_string()))
}
fn v_bool(v: Option<&Value>) -> Option<bool> { v.and_then(|x| x.as_bool()) }
fn read_json_file(root: &Path, rel: &str) -> Value {
    std::fs::read_to_string(root.join(rel)).ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}
fn write_json_file(root: &Path, rel: &str, v: &Value) -> anyhow::Result<()> {
    let p = root.join(rel);
    if let Some(parent) = p.parent() { std::fs::create_dir_all(parent)?; }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}
fn prefixes(root: &Path) -> Vec<String> { crate::config::prefixes(root) }

// ---------------------------------------------------------------- 实体信息（raw TL）

#[derive(Clone, Default)]
struct UInfo {
    id: i64, name: String, username: Option<String>,
    bot: bool, deleted: bool, scam: bool, fake: bool, premium: bool,
    access_hash: Option<i64>, status: Option<enums::UserStatus>,
}
fn uinfo_of(u: &enums::User) -> Option<UInfo> {
    let enums::User::User(t) = u else { return None };
    let name = [t.first_name.clone(), t.last_name.clone()].into_iter().flatten()
        .collect::<Vec<_>>().join(" ");
    Some(UInfo {
        id: t.id,
        name: if name.trim().is_empty() { t.id.to_string() } else { name },
        username: t.username.clone(),
        bot: t.bot, deleted: t.deleted, scam: t.scam, fake: t.fake, premium: t.premium,
        access_hash: t.access_hash, status: t.status.clone(),
    })
}
#[derive(Clone, Default)]
#[allow(dead_code)]
struct CInfo {
    marked: i64, bare: i64, kind: &'static str, // chat | channel
    title: String, username: Option<String>,
    broadcast: bool, megagroup: bool, creator: bool, left: bool,
    admin_ban: Option<bool>, admin_delete: Option<bool>,
    access_hash: Option<i64>, participants_count: Option<i32>,
}
fn admin_rights_of(r: &Option<enums::ChatAdminRights>) -> (Option<bool>, Option<bool>) {
    match r {
        Some(enums::ChatAdminRights::Rights(x)) => (Some(x.ban_users), Some(x.delete_messages)),
        None => (None, None),
    }
}
fn cinfo_of(c: &enums::Chat) -> Option<CInfo> {
    match c {
        enums::Chat::Chat(t) => {
            let (b, d) = admin_rights_of(&t.admin_rights);
            Some(CInfo {
                marked: -t.id, bare: t.id, kind: "chat", title: t.title.clone(),
                username: None, broadcast: false, megagroup: false,
                creator: t.creator, left: t.left, admin_ban: b, admin_delete: d,
                access_hash: None, participants_count: Some(t.participants_count),
            })
        }
        enums::Chat::Channel(t) => {
            let (b, d) = admin_rights_of(&t.admin_rights);
            Some(CInfo {
                marked: -(1_000_000_000_000 + t.id), bare: t.id, kind: "channel",
                title: t.title.clone(), username: t.username.clone(),
                broadcast: t.broadcast, megagroup: t.megagroup,
                creator: t.creator, left: t.left, admin_ban: b, admin_delete: d,
                access_hash: t.access_hash, participants_count: t.participants_count,
            })
        }
        enums::Chat::ChannelForbidden(t) => Some(CInfo {
            marked: -(1_000_000_000_000 + t.id), bare: t.id, kind: "channel",
            title: t.title.clone(), username: None, broadcast: t.broadcast,
            megagroup: t.megagroup, creator: false, left: true,
            admin_ban: None, admin_delete: None, access_hash: Some(t.access_hash),
            participants_count: None,
        }),
        enums::Chat::Forbidden(t) => Some(CInfo {
            marked: -t.id, bare: t.id, kind: "chat", title: t.title.clone(),
            username: None, broadcast: false, megagroup: false, creator: false,
            left: true, admin_ban: None, admin_delete: None, access_hash: None,
            participants_count: None,
        }),
        _ => None,
    }
}
#[allow(dead_code)]
impl CInfo {
    fn peer_ref(&self) -> PeerRef { ref_from_marked(self.marked, self.access_hash).unwrap_or_else(self_ref) }
    fn is_group(&self) -> bool { self.kind == "chat" || self.megagroup }
}

/// 按 PeerRef 拉实体信息（user 返回 UInfo 包装在 CInfo 不合适，故分开）
async fn fetch_chat_info(ctx: &Ctx, r: PeerRef) -> Result<CInfo, String> {
    let bare = r.id.bare_id().ok_or("无法解析实体 ID")?;
    let chats: Vec<enums::Chat> = match r.id.kind() {
        PeerKind::Chat => {
            let res = ctx.client.invoke(&functions::messages::GetChats { id: vec![bare] })
                .await.map_err(|e| e.to_string())?;
            match res {
                enums::messages::Chats::Chats(c) => c.chats,
                enums::messages::Chats::Slice(c) => c.chats,
            }
        }
        PeerKind::Channel => {
            let res = ctx.client.invoke(&functions::channels::GetChannels { id: vec![r.into()] })
                .await.map_err(|e| e.to_string())?;
            match res {
                enums::messages::Chats::Chats(c) => c.chats,
                enums::messages::Chats::Slice(c) => c.chats,
            }
        }
        PeerKind::User => return Err("目标是用户，不是群组/频道".into()),
    };
    chats.iter().filter_map(cinfo_of).find(|c| c.bare == bare)
        .or_else(|| chats.iter().filter_map(cinfo_of).next())
        .ok_or_else(|| "找不到该群组/频道".to_string())
}
async fn fetch_user_info(ctx: &Ctx, r: PeerRef) -> Result<UInfo, String> {
    let res = ctx.client.invoke(&functions::users::GetUsers { id: vec![r.into()] })
        .await.map_err(|e| e.to_string())?;
    res.iter().filter_map(uinfo_of).next().ok_or_else(|| "找不到该用户".to_string())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role { Creator, Admin, Member, Banned, Left }
#[derive(Clone)]
#[allow(dead_code)]
struct Part {
    user_id: Option<i64>,      // 频道封禁对象可能是频道/群，此时 None
    peer_marked: i64,
    role: Role,
    rank: Option<String>,
    kicked_by: Option<i64>,
    banned_view: bool,
    left_flag: bool,
    admin_ban: bool,
    date: i32,
}
fn part_of_channel(p: &enums::ChannelParticipant) -> Part {
    match p {
        enums::ChannelParticipant::Creator(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Creator,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: true, date: 0,
        },
        enums::ChannelParticipant::Admin(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Admin,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: matches!(&t.admin_rights, enums::ChatAdminRights::Rights(x) if x.ban_users),
            date: t.date,
        },
        enums::ChannelParticipant::Participant(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Member,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: false, date: t.date,
        },
        enums::ChannelParticipant::ParticipantSelf(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Member,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: false, date: t.date,
        },
        enums::ChannelParticipant::Banned(t) => Part {
            user_id: match &t.peer { enums::Peer::User(u) => Some(u.user_id), _ => None },
            peer_marked: marked_of(PeerId::from(&t.peer)), role: Role::Banned,
            rank: t.rank.clone(), kicked_by: Some(t.kicked_by),
            banned_view: matches!(&t.banned_rights, enums::ChatBannedRights::Rights(x) if x.view_messages),
            left_flag: t.left, admin_ban: false, date: t.date,
        },
        enums::ChannelParticipant::Left(t) => Part {
            user_id: match &t.peer { enums::Peer::User(u) => Some(u.user_id), _ => None },
            peer_marked: marked_of(PeerId::from(&t.peer)), role: Role::Left,
            rank: None, kicked_by: None, banned_view: false, left_flag: true,
            admin_ban: false, date: 0,
        },
    }
}
fn part_of_chat(p: &enums::ChatParticipant) -> Part {
    match p {
        enums::ChatParticipant::Creator(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Creator,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: true, date: 0,
        },
        enums::ChatParticipant::Admin(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Admin,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: true, date: t.date,
        },
        enums::ChatParticipant::Participant(t) => Part {
            user_id: Some(t.user_id), peer_marked: t.user_id, role: Role::Member,
            rank: t.rank.clone(), kicked_by: None, banned_view: false, left_flag: false,
            admin_ban: false, date: t.date,
        },
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum PartFilter { Recent, Admins, Banned, Kicked }
fn tl_filter(f: PartFilter) -> enums::ChannelParticipantsFilter {
    match f {
        PartFilter::Recent => enums::ChannelParticipantsFilter::ChannelParticipantsRecent,
        PartFilter::Admins => enums::ChannelParticipantsFilter::ChannelParticipantsAdmins,
        PartFilter::Banned => types::ChannelParticipantsBanned { q: String::new() }.into(),
        PartFilter::Kicked => types::ChannelParticipantsKicked { q: String::new() }.into(),
    }
}
/// 拉成员（频道分页；基础群走 GetFullChat）。limit=0 不限（上限 50000）。
/// 返回 (成员, 用户表, 群表)
async fn fetch_participants(ctx: &Ctx, r: PeerRef, filter: PartFilter, limit: usize)
    -> Result<(Vec<Part>, HashMap<i64, UInfo>, HashMap<i64, CInfo>), String>
{
    let mut users: HashMap<i64, UInfo> = HashMap::new();
    let mut chats: HashMap<i64, CInfo> = HashMap::new();
    match r.id.kind() {
        PeerKind::Channel => {
            let mut parts: Vec<Part> = Vec::new();
            let mut offset: i32 = 0;
            loop {
                let want = if limit == 0 { 200 } else { (limit - parts.len()).min(200) };
                if want == 0 { break; }
                let res = ctx.client.invoke(&functions::channels::GetParticipants {
                    channel: r.into(), filter: tl_filter(filter),
                    offset, limit: want as i32, hash: 0,
                }).await.map_err(|e| e.to_string())?;
                let enums::channels::ChannelParticipants::Participants(p) = res else {
                    break;
                };
                for u in &p.users { if let Some(ui) = uinfo_of(u) { users.insert(ui.id, ui); } }
                for c in &p.chats { if let Some(ci) = cinfo_of(c) { chats.insert(ci.marked, ci); } }
                let got = p.participants.len();
                parts.extend(p.participants.iter().map(part_of_channel));
                offset += got as i32;
                if got < want || offset >= 50000 { break; }
                if limit > 0 && parts.len() >= limit { break; }
            }
            Ok((parts, users, chats))
        }
        PeerKind::Chat => {
            let bare = r.id.bare_id().ok_or("无法解析群 ID")?;
            let res = ctx.client.invoke(&functions::messages::GetFullChat { chat_id: bare })
                .await.map_err(|e| e.to_string())?;
            let enums::messages::ChatFull::Full(full) = res;
            for u in &full.users { if let Some(ui) = uinfo_of(u) { users.insert(ui.id, ui); } }
            for c in &full.chats { if let Some(ci) = cinfo_of(c) { chats.insert(ci.marked, ci); } }
            let mut parts = Vec::new();
            if let enums::ChatFull::Full(chat) = &full.full_chat {
                match &chat.participants {
                    enums::ChatParticipants::Participants(cp) => {
                        parts = cp.participants.iter().map(part_of_chat).collect();
                    }
                    enums::ChatParticipants::Forbidden(cp) => {
                        if let Some(sp) = &cp.self_participant { parts.push(part_of_chat(sp)); }
                    }
                }
            }
            if filter == PartFilter::Admins {
                parts.retain(|p| matches!(p.role, Role::Creator | Role::Admin));
            }
            if limit > 0 { parts.truncate(limit); }
            Ok((parts, users, chats))
        }
        PeerKind::User => Err("目标是用户，不是群组/频道".into()),
    }
}
/// 单个成员状态（频道 GetParticipant；基础群从成员表找）
async fn fetch_participant(ctx: &Ctx, chat: PeerRef, user: PeerRef) -> Result<Option<Part>, String> {
    match chat.id.kind() {
        PeerKind::Channel => {
            let res = ctx.client.invoke(&functions::channels::GetParticipant {
                channel: chat.into(), participant: user.into(),
            }).await.map_err(|e| e.to_string())?;
            let enums::channels::ChannelParticipant::Participant(p) = res;
            Ok(Some(part_of_channel(&p.participant)))
        }
        PeerKind::Chat => {
            let uid = user.id.bare_id().unwrap_or(0);
            let (parts, _, _) = fetch_participants(ctx, chat, PartFilter::Recent, 0).await?;
            Ok(parts.into_iter().find(|p| p.user_id == Some(uid)))
        }
        PeerKind::User => Err("目标是用户，不是群组/频道".into()),
    }
}

#[derive(Clone)]
#[allow(dead_code)]
struct Dlg {
    marked: i64, bare: i64, kind: PeerKind, title: String, username: Option<String>,
    broadcast: bool, megagroup: bool, bot: bool, deleted: bool,
    peer_ref: PeerRef, folder_id: Option<i32>,
    creator: bool, admin_ban: Option<bool>, admin_delete: Option<bool>,
}
/// 对话列表（folder: None=主列表，Some(1)=归档）。raw GetDialogs 分页。
async fn fetch_dialogs(ctx: &Ctx, folder: Option<i32>) -> Result<Vec<Dlg>, String> {
    let mut out: Vec<Dlg> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let (mut off_date, mut off_id) = (0i32, 0i32);
    let mut off_peer = enums::InputPeer::Empty;
    loop {
        let res = ctx.client.invoke(&functions::messages::GetDialogs {
            exclude_pinned: false, folder_id: folder,
            offset_date: off_date, offset_id: off_id,
            offset_peer: off_peer.clone(), limit: 100, hash: 0,
        }).await.map_err(|e| e.to_string())?;
        let (dialogs, messages, chats, users, total) = match res {
            enums::messages::Dialogs::Dialogs(d) => (d.dialogs, d.messages, d.chats, d.users, None),
            enums::messages::Dialogs::Slice(d) => (d.dialogs, d.messages, d.chats, d.users, Some(d.count)),
            enums::messages::Dialogs::NotModified(_) => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None),
        };
        if dialogs.is_empty() { break; }
        let mut umap: HashMap<i64, UInfo> = HashMap::new();
        for u in &users { if let Some(ui) = uinfo_of(u) { umap.insert(ui.id, ui); } }
        let mut cmap: HashMap<i64, CInfo> = HashMap::new();
        for c in &chats { if let Some(ci) = cinfo_of(c) { cmap.insert(ci.marked, ci); } }
        let mut msg_date: HashMap<i32, i32> = HashMap::new();
        for m in &messages {
            match m {
                enums::Message::Message(t) => { msg_date.insert(t.id, t.date); }
                enums::Message::Service(t) => { msg_date.insert(t.id, t.date); }
                _ => {}
            }
        }
        let mut last: Option<(i32, i32, PeerRef)> = None;
        for d in &dialogs {
            let enums::Dialog::Dialog(t) = d else { continue };
            let pid = PeerId::from(&t.peer);
            let marked = marked_of(pid);
            let (title, username, broadcast, megagroup, bot, deleted, auth, creator, admin_ban, admin_delete) = match pid.kind() {
                PeerKind::User => match umap.get(&pid.bare_id_unchecked()) {
                    Some(u) => (u.name.clone(), u.username.clone(), false, false, u.bot, u.deleted, u.access_hash, false, None, None),
                    None => (marked.to_string(), None, false, false, false, false, None, false, None, None),
                },
                _ => match cmap.get(&marked) {
                    Some(c) => (c.title.clone(), c.username.clone(), c.broadcast, c.megagroup, false, false, c.access_hash, c.creator, c.admin_ban, c.admin_delete),
                    None => (marked.to_string(), None, false, false, false, false, None, false, None, None),
                },
            };
            let pref = ref_from_marked(marked, auth).unwrap_or_else(self_ref);
            last = Some((t.top_message, msg_date.get(&t.top_message).copied().unwrap_or(0), pref));
            if seen.insert(marked) {
                out.push(Dlg {
                    marked, bare: pid.bare_id_unchecked(), kind: pid.kind(), title, username, broadcast, megagroup,
                    bot, deleted, peer_ref: pref, folder_id: t.folder_id,
                    creator, admin_ban, admin_delete,
                });
            }
        }
        if let Some(total) = total { if out.len() >= total as usize { break; } }
        match last {
            Some((id, date, pref)) if dialogs.len() >= 100 => {
                off_id = id; off_date = date; off_peer = pref.into();
            }
            _ => break,
        }
        if out.len() > 20000 { break; }
    }
    Ok(out)
}
async fn fetch_all_dialogs(ctx: &Ctx) -> Vec<Dlg> {
    let mut all = fetch_dialogs(ctx, None).await.unwrap_or_default();
    let mut seen: HashSet<i64> = all.iter().map(|d| d.marked).collect();
    if let Ok(arch) = fetch_dialogs(ctx, Some(1)).await {
        for d in arch { if seen.insert(d.marked) { all.push(d); } }
    }
    all
}

#[derive(Clone, Default)]
#[allow(dead_code)]
struct RawMsg {
    id: i32, out: bool, sender: Option<i64>, date: i32, text: String,
    has_media: bool, is_sticker: bool, audio: Option<(bool, i32, String)>, // (voice, duration, mime)
    buttons: Vec<(String, Vec<u8>)>,
    entities: Option<Vec<enums::MessageEntity>>,
    doc: Option<types::Document>,
    reply_to: Option<i32>,
}
fn raw_msg_of(m: &enums::Message) -> Option<RawMsg> {
    let enums::Message::Message(t) = m else { return None };
    let (mut is_sticker, mut audio, mut doc) = (false, None, None);
    if let Some(enums::MessageMedia::Document(d)) = &t.media {
        if let Some(enums::Document::Document(dd)) = &d.document {
            doc = Some(dd.clone());
            for a in &dd.attributes {
                match a {
                    enums::DocumentAttribute::Sticker(_) => is_sticker = true,
                    enums::DocumentAttribute::Audio(x) => {
                        audio = Some((x.voice, x.duration, dd.mime_type.clone()));
                    }
                    _ => {}
                }
            }
            if audio.is_none() && dd.mime_type.starts_with("audio/") {
                audio = Some((false, 0, dd.mime_type.clone()));
            }
        }
    }
    let mut buttons = Vec::new();
    if let Some(enums::ReplyMarkup::ReplyInlineMarkup(rm)) = &t.reply_markup {
        for row in &rm.rows {
            let enums::KeyboardInlineButtonRow::Row(r) = row;
            for b in &r.buttons {
                let enums::KeyboardInlineButton::Button(btn) = b;
                if let enums::InlineButtonType::Callback(cb) = &btn.r#type {
                    buttons.push((btn.text.clone(), cb.data.clone()));
                }
            }
        }
    }
    Some(RawMsg {
        id: t.id, out: t.out,
        sender: t.from_id.as_ref().and_then(|p| PeerId::from(p).bare_id()),
        date: t.date, text: t.message.clone(),
        has_media: t.media.is_some(), is_sticker, audio, buttons,
        entities: t.entities.clone(), doc,
        reply_to: match &t.reply_to {
            Some(enums::MessageReplyHeader::Header(h)) => h.reply_to_msg_id,
            _ => None,
        },
    })
}
fn unpack_msgs(r: enums::messages::Messages) -> (Vec<RawMsg>, i32) {
    match r {
        enums::messages::Messages::Messages(t) => {
            let v: Vec<RawMsg> = t.messages.iter().filter_map(raw_msg_of).collect();
            let n = v.len() as i32; (v, n)
        }
        enums::messages::Messages::Slice(t) => {
            (t.messages.iter().filter_map(raw_msg_of).collect(), t.count)
        }
        enums::messages::Messages::ChannelMessages(t) => {
            (t.messages.iter().filter_map(raw_msg_of).collect(), t.count)
        }
        enums::messages::Messages::NotModified(_) => (vec![], 0),
    }
}
async fn fetch_history(ctx: &Ctx, peer: PeerRef, offset_id: i32, limit: i32)
    -> Result<Vec<RawMsg>, String>
{
    let res = ctx.client.invoke(&functions::messages::GetHistory {
        peer: peer.into(), offset_id, offset_date: 0, add_offset: 0,
        limit, max_id: 0, min_id: 0, hash: 0,
    }).await.map_err(|e| e.to_string())?;
    Ok(unpack_msgs(res).0)
}
async fn search_msgs(ctx: &Ctx, peer: PeerRef, from_user: Option<i64>,
                     min_date: i32, max_date: i32, offset_id: i32, limit: i32)
    -> Result<(Vec<RawMsg>, i32), String>
{
    let res = ctx.client.invoke(&functions::messages::Search {
        peer: peer.into(), q: String::new(),
        from_id: from_user.map(|id| user_ref(id, None).into()),
        saved_peer_id: None, saved_reaction: None, top_msg_id: None,
        filter: types::InputMessagesFilterEmpty {}.into(),
        min_date, max_date, offset_id, add_offset: 0, limit,
        max_id: 0, min_id: 0, hash: 0,
    }).await.map_err(|e| e.to_string())?;
    Ok(unpack_msgs(res))
}

// ============================================================ aban
fn banned_rights(view: bool, until: i32) -> enums::ChatBannedRights {
    types::ChatBannedRights {
        view_messages: view,
        send_messages: true,
        send_media: true,
        send_stickers: true,
        send_gifs: true,
        send_games: true,
        send_inline: true,
        embed_links: true,
        send_polls: true,
        change_info: true,
        invite_users: true,
        pin_messages: true,
        manage_topics: true,
        send_photos: true,
        send_videos: true,
        send_roundvideos: true,
        send_audios: true,
        send_voices: true,
        send_docs: true,
        send_plain: true,
        edit_rank: true,
        send_reactions: true,
        manage_linked_peers: true,
        until_date: until,
    }
    .into()
}

fn empty_rights() -> enums::ChatBannedRights {
    types::ChatBannedRights {
        view_messages: false,
        send_messages: false,
        send_media: false,
        send_stickers: false,
        send_gifs: false,
        send_games: false,
        send_inline: false,
        embed_links: false,
        send_polls: false,
        change_info: false,
        invite_users: false,
        pin_messages: false,
        manage_topics: false,
        send_photos: false,
        send_videos: false,
        send_roundvideos: false,
        send_audios: false,
        send_voices: false,
        send_docs: false,
        send_plain: false,
        edit_rank: false,
        send_reactions: false,
        manage_linked_peers: false,
        until_date: 0,
    }
    .into()
}

async fn edit_banned(ctx: &Ctx, chat: PeerRef, user: PeerRef, rights: enums::ChatBannedRights) -> Result<(), String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let req = functions::channels::EditBanned {
            channel: chat.into(),
            participant: user.into(),
            banned_rights: rights.clone(),
        };
        match ctx.client.invoke(&req).await {
            Ok(_) => return Ok(()),
            Err(e) => {
                let msg = e.to_string();
                if attempt == 1 {
                    if let Some(w) = flood_wait_secs(&msg) {
                        if w <= 8 {
                            sleep_ms((w + 1) * 1000).await;
                            continue;
                        }
                    }
                }
                return Err(msg);
            }
        }
    }
}

async fn delete_chat_user(ctx: &Ctx, chat: PeerRef, user: PeerRef) -> Result<(), String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let req = functions::messages::DeleteChatUser {
            chat_id: chat.into(),
            user_id: user.into(),
            revoke_history: false,
        };
        match ctx.client.invoke(&req).await {
            Ok(_) => return Ok(()),
            Err(e) => {
                let msg = e.to_string();
                if attempt == 1 {
                    if let Some(w) = flood_wait_secs(&msg) {
                        if w <= 8 {
                            sleep_ms((w + 1) * 1000).await;
                            continue;
                        }
                    }
                }
                return Err(msg);
            }
        }
    }
}

struct Target {
    id: i64,
    peer_ref: PeerRef,
    name: String,
    resolved: bool,
}

async fn resolve_user_target(ctx: &Ctx, msg: &Message, token: Option<&str>) -> Result<Target, String> {
    if let Some(tok) = token {
        let tok = tok.trim();
        if let Some(name) = tok.strip_prefix('@') {
            if name.is_empty() {
                return Err("无效的用户名".into());
            }
            match ctx.client.resolve_username(name).await {
                Ok(Some(Peer::User(u))) => {
                    let id = u.id().bare_id_unchecked();
                    let pref = u.to_ref().await.ok().flatten().unwrap_or_else(|| user_ref(id, None));
                    return Ok(Target { id, peer_ref: pref, name: u.full_name(), resolved: true });
                }
                Ok(Some(_)) => return Err("目标不是用户".into()),
                Ok(None) => return Err(format!("找不到用户 @{name}")),
                Err(e) => return Err(format!("解析用户名失败：{e}")),
            }
        }
        if let Ok(id) = tok.parse::<i64>() {
            if id <= 0 {
                return Err("无效的用户 ID".into());
            }
            let pref = user_ref(id, None);
            match fetch_user_info(ctx, pref).await {
                Ok(u) => {
                    return Ok(Target {
                        id,
                        peer_ref: user_ref(id, u.access_hash),
                        name: u.name,
                        resolved: true,
                    })
                }
                Err(_) => {
                    return Ok(Target { id, peer_ref: pref, name: id.to_string(), resolved: false });
                }
            }
        }
        return Err("目标格式不正确，请使用回复、@用户名或用户 ID".into());
    }
    // 回复目标
    match msg.get_reply().await {
        Ok(Some(r)) => {
            let sid = r.sender_id().ok_or("无法获取回复消息的发送者")?;
            if sid.kind() != PeerKind::User {
                return Err("回复消息的发送者不是用户".into());
            }
            let id = sid.bare_id_unchecked();
            let pref = r.sender_ref().await.ok().flatten().unwrap_or_else(|| user_ref(id, None));
            let name = match r.sender() {
                Some(Peer::User(u)) => u.full_name(),
                _ => id.to_string(),
            };
            Ok(Target { id, peer_ref: pref, name, resolved: true })
        }
        Ok(None) => Err("请回复目标用户消息，或提供 @用户名 / 用户 ID".into()),
        Err(e) => Err(format!("获取回复消息失败：{e}")),
    }
}

fn mention_html(id: i64, name: &str) -> String {
    format!("<a href=\"tg://user?id={id}\">{}</a>", esc(name))
}

#[derive(Default)]
struct Aban {
    reported: Mutex<VecDeque<i64>>,
}

const ABAN_HELP: &str = "🛡️ <b>aban 管理工具</b>\n\n\
<b>单群操作</b>（回复目标消息，或带 @用户名 / 用户ID）\n\
• <code>.kick</code> 踢出（可重新加入）\n\
• <code>.ban</code> 封禁 + 删除其在本群消息 + 举报 spam\n\
• <code>.unban</code> 解除封禁（不解除禁言）\n\
• <code>.mute [时长]</code> 禁言，时长如 60s/5m/1h/1d，最长 366 天，不填为永久\n\
• <code>.unmute</code> 解除禁言（不解除封禁）\n\n\
<b>批量操作</b>（所有有封禁权限的群）\n\
• <code>.sb</code> 批量封禁\n\
• <code>.unsb</code> 批量解封\n\
• <code>.refresh</code> 刷新管理群缓存\n\n\
普通群仅支持 kick / ban。";

impl Aban {
    fn panel(&self, ctx: &Ctx) -> (i64, i64, usize) {
        let root = ctx.store.get("assets/aban/aban_cache.json");
        let cache = obj_of(root.get("cache"));
        let pc = cache.get("panel_config").cloned();
        let (mut msg_del, mut help_del, mut conc) = (0i64, 0i64, 4usize);
        match pc {
            Some(pc) => {
                msg_del = v_i64(pc.get("message_auto_delete")).unwrap_or(0);
                help_del = v_i64(pc.get("help_auto_delete")).unwrap_or(0);
                conc = v_i64(pc.get("batch_concurrency")).unwrap_or(4).clamp(1, 16) as usize;
            }
            None => {
                // 旧版迁移：已有缓存但无 panel 配置时默认 10/60 并落盘
                if cache.contains_key("managed_groups_v6") || cache.contains_key("managed_groups_v5") {
                    msg_del = 10;
                    help_del = 60;
                    let mut c = cache.clone();
                    c.insert(
                        "panel_config".into(),
                        json!({"message_auto_delete":10,"help_auto_delete":60,"batch_concurrency":4}),
                    );
                    let mut r = obj_of(Some(&root));
                    r.insert("cache".into(), Value::Object(c));
                    let _ = ctx.store.set("assets/aban/aban_cache.json", Value::Object(r));
                }
            }
        }
        (msg_del, help_del, conc)
    }

    async fn report_spam_once(&self, ctx: &Ctx, target: &Target) -> bool {
        {
            let mut set = self.reported.lock().unwrap();
            if set.contains(&target.id) {
                return false;
            }
            set.push_back(target.id);
            while set.len() > 1000 {
                set.pop_front();
                if set.len() <= 800 {
                    break;
                }
            }
        }
        let r1 = ctx
            .client
            .invoke(&functions::account::ReportPeer {
                peer: target.peer_ref.into(),
                reason: enums::ReportReason::InputReportReasonSpam,
                message: String::new(),
            })
            .await;
        if r1.is_err() {
            let _ = ctx
                .client
                .invoke(&functions::messages::ReportSpam { peer: target.peer_ref.into() })
                .await;
        }
        true
    }

    async fn managed_groups(&self, ctx: &Ctx, force: bool) -> Result<Vec<Dlg>, String> {
        let root = ctx.store.get("assets/aban/aban_cache.json");
        let cache = obj_of(root.get("cache"));
        let cached = cache.get("managed_groups_v6").cloned();
        let mut cached_groups: Vec<Dlg> = Vec::new();
        let mut fresh = false;
        if let Some(c) = &cached {
            let updated = v_i64(c.get("updatedAt")).unwrap_or(0);
            fresh = now_ms() - updated < 24 * 3600 * 1000;
            if let Some(arr) = c.get("groups").and_then(|g| g.as_array()) {
                for g in arr {
                    let raw = v_i64(g.get("id")).unwrap_or(0);
                    if raw <= 0 {
                        continue;
                    }
                    let kind = v_str(g.get("kind")).unwrap_or_else(|| "channel".into());
                    let marked = if kind == "chat" { -raw } else { -(1_000_000_000_000 + raw) };
                    let auth = v_str(g.get("accessHash")).and_then(|s| s.parse::<i64>().ok());
                    cached_groups.push(Dlg {
                        marked,
                        kind: if kind == "chat" { PeerKind::Chat } else { PeerKind::Channel },
                        bare: raw,
                        title: v_str(g.get("title")).unwrap_or_else(|| raw.to_string()),
                        username: None,
                        broadcast: false,
                        megagroup: kind != "chat",
                        bot: false,
                        deleted: false,
                        peer_ref: ref_from_marked(marked, auth).unwrap_or_else(self_ref),
                        folder_id: None,
                        creator: false,
                        admin_ban: Some(true),
                        admin_delete: None,
                    });
                }
            }
        }
        if !force && fresh && !cached_groups.is_empty() {
            return Ok(cached_groups);
        }
        let dlgs = fetch_all_dialogs(ctx).await;
        if dlgs.is_empty() && !cached_groups.is_empty() {
            return Ok(cached_groups);
        }
        if dlgs.is_empty() && force {
            return Err("获取对话列表失败".into());
        }
        {
                let groups: Vec<Dlg> = dlgs
                    .into_iter()
                    .filter(|d| d.kind != PeerKind::User)
                    .filter(|d| {
                        d.creator
                            || d.admin_ban == Some(true)
                            || (d.kind == PeerKind::Chat && d.admin_ban.is_some())
                    })
                    .collect();
                let recs: Vec<Value> = groups
                    .iter()
                    .map(|d| {
                        let mut m = Map::new();
                        m.insert("id".into(), json!(d.bare));
                        m.insert("title".into(), json!(d.title));
                        m.insert("kind".into(), json!(if d.kind == PeerKind::Chat { "chat" } else { "channel" }));
                        if d.peer_ref.auth != PeerAuth::default() {
                            m.insert("accessHash".into(), json!(d.peer_ref.auth.hash().to_string()));
                        }
                        Value::Object(m)
                    })
                    .collect();
                let mut c = cache.clone();
                c.insert(
                    "managed_groups_v6".into(),
                    json!({"updatedAt": now_ms(), "groups": recs}),
                );
                let mut r = obj_of(Some(&root));
                r.insert("cache".into(), Value::Object(c));
                let _ = ctx.store.set("assets/aban/aban_cache.json", Value::Object(r));
                Ok(groups)
        }
    }

    async fn single(&self, ctx: &Ctx, cmd: &Cmd<'_>, action: &str, target_tok: Option<&str>, dur: Option<i64>) {
        let (msg_del, _, _) = self.panel(ctx);
        let msg = cmd.msg;
        let chat = peer_ref_of(msg).await;
        if chat.id.kind() == PeerKind::User {
            edit_html(ctx, msg, "❌ 请在群组/频道中使用该命令").await;
            return;
        }
        let is_basic = chat.id.kind() == PeerKind::Chat;
        if is_basic && !matches!(action, "kick" | "ban") {
            edit_html(ctx, msg, "❌ 普通群仅支持 kick / ban").await;
            return;
        }
        let target = match resolve_user_target(ctx, msg, target_tok).await {
            Ok(t) => t,
            Err(e) => {
                edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                return;
            }
        };
        if target.id == ctx.me_id {
            edit_html(ctx, msg, "❌ 不能对自己执行该操作").await;
            return;
        }
        if target.id == 777000 || target.id == 42777 {
            edit_html(ctx, msg, "❌ 不能对 Telegram 系统账号执行该操作").await;
            return;
        }
        // 自身权限：明确无权限才报错，查不到继续
        let cinfo = fetch_chat_info(ctx, chat).await.ok();
        if let Some(c) = &cinfo {
            let has = c.creator || c.admin_ban == Some(true) || (is_basic && c.admin_ban.is_some());
            if !has {
                edit_html(ctx, msg, "❌ 你在本群没有封禁权限").await;
                return;
            }
        }
        if !target.resolved && !is_basic {
            // 尝试在当前群成员中找，补 access hash
            if let Ok(Some(p)) = fetch_participant(ctx, chat, target.peer_ref).await {
                if p.user_id != Some(target.id) {
                    edit_html(ctx, msg, "❌ 目标不在本群且无法解析该用户").await;
                    return;
                }
            }
        }
        // mute/unmute 前置检查
        if matches!(action, "mute" | "unmute") {
            if let Ok(Some(p)) = fetch_participant(ctx, chat, target.peer_ref).await {
                if p.banned_view {
                    edit_html(
                        ctx,
                        msg,
                        &format!("❌ {} 已被封禁，请先 .unban", mention_html(target.id, &target.name)),
                    )
                    .await;
                    return;
                }
                if action == "unmute" && !p.banned_view && p.role != Role::Banned {
                    edit_html(
                        ctx,
                        msg,
                        &format!("ℹ️ {} 当前未被禁言", mention_html(target.id, &target.name)),
                    )
                    .await;
                    return;
                }
            }
        }
        let who = mention_html(target.id, &target.name);
        let mut note = String::new();
        let result: Result<String, String> = async {
            match action {
                "kick" => {
                    if is_basic {
                        delete_chat_user(ctx, chat, target.peer_ref).await?;
                    } else {
                        let until = (now_s() + 60) as i32;
                        edit_banned(ctx, chat, target.peer_ref, banned_rights(true, until)).await?;
                        if let Err(e) = edit_banned(ctx, chat, target.peer_ref, empty_rights()).await {
                            return Ok(format!(
                                "⚠️ 已踢出 {}，但解除封禁失败（{}），对方暂时无法重新加入",
                                who,
                                esc(&err_code(&e))
                            ));
                        }
                    }
                    Ok(format!("✅ 已踢出 {who}"))
                }
                "ban" => {
                    let reported = self.report_spam_once(ctx, &target).await;
                    if is_basic {
                        delete_chat_user(ctx, chat, target.peer_ref).await?;
                    } else {
                        edit_banned(ctx, chat, target.peer_ref, banned_rights(true, 0)).await?;
                        let can_del = cinfo
                            .as_ref()
                            .map(|c| c.creator || c.admin_delete == Some(true))
                            .unwrap_or(false);
                        if can_del {
                            let r = ctx
                                .client
                                .invoke(&functions::channels::DeleteParticipantHistory {
                                    channel: chat.into(),
                                    participant: target.peer_ref.into(),
                                })
                                .await;
                            if r.is_ok() {
                                note.push_str("，已删除其在本群的消息");
                            }
                        }
                    }
                    if reported {
                        note.push_str("，已举报 spam");
                    }
                    Ok(format!("✅ 已封禁 {who}{note}"))
                }
                "unban" => {
                    edit_banned(ctx, chat, target.peer_ref, empty_rights()).await?;
                    Ok(format!("✅ 已解除封禁 {who}（禁言状态不变）"))
                }
                "mute" => {
                    let until = dur.map(|d| (now_s() + d) as i32).unwrap_or(0);
                    edit_banned(ctx, chat, target.peer_ref, banned_rights(false, until)).await?;
                    let dtext = match dur {
                        Some(d) => format!(" {} 秒", d),
                        None => "（永久）".into(),
                    };
                    Ok(format!("✅ 已禁言 {who}{dtext}"))
                }
                "unmute" => {
                    edit_banned(ctx, chat, target.peer_ref, empty_rights()).await?;
                    Ok(format!("✅ 已解除禁言 {who}（封禁状态不变）"))
                }
                _ => Err("未知操作".into()),
            }
        }
        .await;
        match result {
            Ok(text) => {
                edit_html(ctx, msg, &text).await;
                if msg_del > 0 {
                    spawn_auto_delete(ctx.clone(), chat, msg.id(), msg_del as u64);
                }
            }
            Err(e) => {
                edit_html(ctx, msg, &format!("❌ 操作失败：{}", esc(&err_code(&e)))).await;
            }
        }
    }

    async fn batch(&self, ctx: &Ctx, cmd: &Cmd<'_>, ban: bool, target_tok: Option<&str>) {
        let (_, _, conc) = self.panel(ctx);
        let msg = cmd.msg;
        let target = match resolve_user_target(ctx, msg, target_tok).await {
            Ok(t) => t,
            Err(e) => {
                edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                return;
            }
        };
        if target.id == ctx.me_id {
            edit_html(ctx, msg, "❌ 不能对自己执行该操作").await;
            return;
        }
        if target.id == 777000 || target.id == 42777 {
            edit_html(ctx, msg, "❌ 不能对 Telegram 系统账号执行该操作").await;
            return;
        }
        let groups = match self.managed_groups(ctx, false).await {
            Ok(g) => g,
            Err(e) => {
                edit_html(ctx, msg, &format!("❌ 获取管理群失败：{}", esc(&e))).await;
                return;
            }
        };
        if groups.is_empty() {
            edit_html(ctx, msg, "❌ 没有找到有封禁权限的群").await;
            return;
        }
        let who = mention_html(target.id, &target.name);
        edit_html(
            ctx,
            msg,
            &format!(
                "⏳ 正在{} {}（共 {} 个群）…",
                if ban { "批量封禁" } else { "批量解封" },
                who,
                groups.len()
            ),
        )
        .await;
        let reported = if ban { self.report_spam_once(ctx, &target).await } else { false };
        let started = Instant::now();
        let sem = Arc::new(tokio::sync::Semaphore::new(conc.max(1)));
        let mut handles = Vec::new();
        for g in &groups {
            let ctx2 = ctx.clone();
            let sem2 = sem.clone();
            let gref = g.peer_ref;
            let gkind = g.kind;
            let tref = target.peer_ref;
            handles.push(tokio::spawn(async move {
                let _permit = sem2.acquire_owned().await;
                if !ban && gkind == PeerKind::Chat {
                    return (gref, 2u8, String::new()); // skipped
                }
                let r = if gkind == PeerKind::Chat {
                    delete_chat_user(&ctx2, gref, tref).await
                } else if ban {
                    edit_banned(&ctx2, gref, tref, banned_rights(true, 0)).await
                } else {
                    edit_banned(&ctx2, gref, tref, empty_rights()).await
                };
                match r {
                    Ok(()) => (gref, 0u8, String::new()),
                    Err(e) => (gref, 1u8, err_code(&e)),
                }
            }));
        }
        let (mut ok, mut fail, mut skipped) = (0usize, 0usize, 0usize);
        let mut reasons: HashMap<String, usize> = HashMap::new();
        let mut current_ok = false;
        let cur = Some(peer_ref_of(msg).await);
        for h in handles {
            if let Ok((gref, st, reason)) = h.await {
                match st {
                    0 => {
                        ok += 1;
                        if Some(gref) == cur {
                            current_ok = true;
                        }
                    }
                    2 => skipped += 1,
                    _ => {
                        fail += 1;
                        *reasons.entry(reason).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut note = String::new();
        if ban && current_ok {
            if let Some(chat) = cur {
                if chat.id.kind() == PeerKind::Channel {
                    let can_del = fetch_chat_info(ctx, chat)
                        .await
                        .map(|c| c.creator || c.admin_delete == Some(true))
                        .unwrap_or(false);
                    if can_del {
                        let r = ctx
                            .client
                            .invoke(&functions::channels::DeleteParticipantHistory {
                                channel: chat.into(),
                                participant: target.peer_ref.into(),
                            })
                            .await;
                        if r.is_ok() {
                            note.push_str("\n已删除其在本群的消息");
                        }
                    }
                }
            }
        }
        if reported {
            note.push_str("\n已举报 spam");
        }
        if ban {
            note.push_str("\n普通群仅移除现有成员");
        }
        if skipped > 0 {
            note.push_str(&format!("\n跳过普通群 {skipped} 个（普通群无解封概念）"));
        }
        let mut reason_text = String::new();
        if fail > 0 {
            let mut v: Vec<(String, usize)> = reasons.into_iter().collect();
            v.sort_by_key(|x| std::cmp::Reverse(x.1));
            let top: Vec<String> = v.iter().take(3).map(|(k, n)| format!("{k}×{n}")).collect();
            reason_text = format!("\n失败原因：{}", esc(&top.join("，")));
        }
        let text = format!(
            "{} {} 完成：成功 {}，失败 {}{}{}\n耗时 {:.1} 秒",
            if ban { "🚫 批量封禁" } else { "✅ 批量解封" },
            who,
            ok,
            fail,
            reason_text,
            note,
            started.elapsed().as_secs_f64()
        );
        edit_html(ctx, msg, &text).await;
        if let Some(chat) = cur {
            spawn_auto_delete(ctx.clone(), chat, msg.id(), 30);
        }
    }
}

#[async_trait]
impl Plugin for Aban {
    fn name(&self) -> &'static str { "aban" }
    fn desc(&self) -> &'static str { "踢人/封禁/禁言与批量封禁管理" }
    fn commands(&self) -> &'static [&'static str] {
        &["aban", "kick", "ban", "unban", "mute", "unmute", "sb", "unsb", "refresh"]
    }
    fn help(&self) -> String { ABAN_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        if cmd.name == "aban" {
            let (_, help_del, _) = self.panel(ctx);
            edit_html(ctx, msg, ABAN_HELP).await;
            if help_del > 0 {
                spawn_auto_delete(ctx.clone(), peer_ref_of(msg).await, msg.id(), help_del as u64);
            }
            return Ok(());
        }
        if cmd.name == "refresh" {
            match self.managed_groups(ctx, true).await {
                Ok(g) => {
                    let mut lines = vec![format!("✅ 已刷新管理群缓存，共 {} 个群", g.len())];
                    for d in g.iter().take(50) {
                        lines.push(format!("• {} (<code>{}</code>)", esc(&d.title), d.marked));
                    }
                    if g.len() > 50 {
                        lines.push(format!("…等共 {} 个", g.len()));
                    }
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                }
                Err(e) => edit_html(ctx, msg, &format!("❌ 刷新失败：{}", esc(&e))).await,
            }
            return Ok(());
        }
        // 解析参数
        let mut target_tok: Option<String> = None;
        let mut dur: Option<i64> = None;
        for tok in cmd.args.split_whitespace() {
            let low = tok.to_ascii_lowercase();
            if matches!(low.as_str(), "true" | "confirm" | "false") {
                continue;
            }
            if cmd.name == "mute" {
                if let Some(cap) = parse_mute_duration(tok) {
                    match cap {
                        Ok(d) => {
                            if dur.is_none() {
                                dur = Some(d);
                            }
                            continue;
                        }
                        Err(e) => {
                            edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                            return Ok(());
                        }
                    }
                }
            }
            if target_tok.is_none() && (tok.starts_with('@') || tok.parse::<i64>().is_ok()) {
                target_tok = Some(tok.to_string());
            }
        }
        match cmd.name {
            "sb" => self.batch(ctx, &cmd, true, target_tok.as_deref()).await,
            "unsb" => self.batch(ctx, &cmd, false, target_tok.as_deref()).await,
            a => self.single(ctx, &cmd, a, target_tok.as_deref(), dur).await,
        }
        Ok(())
    }
}

/// Some(Ok(secs)) 合法时长；Some(Err) 形似时长但非法；None 不是时长
fn parse_mute_duration(tok: &str) -> Option<Result<i64, String>> {
    let bytes = tok.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i == bytes.len() {
        return None; // 纯数字是用户 ID
    }
    let unit = &tok[i..];
    if !unit.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let n: i64 = tok[..i].parse().ok()?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Some(Err(format!("时长格式不正确：{tok}（示例 60s/5m/1h/1d）"))),
    };
    let total = n * mult;
    if total <= 0 {
        return Some(Err("禁言时长必须大于 0".into()));
    }
    if total > 366 * 86400 {
        return Some(Err("禁言时长最长 366 天".into()));
    }
    Some(Ok(total))
}

// ============================================================ aff
struct Aff;

const AFF_HELP: &str = "📌 <b>aff 常用语</b>\n\
• <code>.aff</code> 发送常用语（多条时列出）\n\
• <code>.aff &lt;序号&gt;</code> 发送指定条\n\
• <code>.aff list [页码]</code> 查看列表\n\
• <code>.aff save</code> 回复一条消息保存\n\
• <code>.aff remove &lt;序号&gt;</code> 删除指定条";

impl Aff {
    fn load(&self, ctx: &Ctx) -> Vec<Value> {
        let root = ctx.store.get("assets/aff/data.json");
        let mut obj = obj_of(Some(&root));
        let mut affs: Vec<Value> = obj
            .get("affs")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        if let Some(legacy) = obj.remove("aff") {
            if let Some(text) = legacy.as_str() {
                if !text.is_empty() {
                    affs.push(json!({"text": text, "web_page": text.contains("http://") || text.contains("https://")}));
                }
            } else if legacy.is_object() {
                affs.push(legacy);
            }
            obj.insert("affs".into(), Value::Array(affs.clone()));
            let _ = ctx.store.set("assets/aff/data.json", Value::Object(obj));
        }
        affs
    }
    fn save(&self, ctx: &Ctx, affs: &[Value]) {
        let _ = ctx.store
            .set("assets/aff/data.json", json!({"affs": affs}));
    }
    async fn send_one(&self, ctx: &Ctx, msg: &Message, entry: &Value) {
        let text = v_str(entry.get("text")).unwrap_or_default();
        let web = v_bool(entry.get("web_page")).unwrap_or(false);
        if web {
            edit_html_np(ctx, msg, &text).await;
        } else {
            edit_html(ctx, msg, &text).await;
        }
    }
}

#[async_trait]
impl Plugin for Aff {
    fn name(&self) -> &'static str { "aff" }
    fn desc(&self) -> &'static str { "保存与发送常用语" }
    fn help(&self) -> String { AFF_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let args: Vec<&str> = cmd.args.split_whitespace().collect();
        let mut affs = self.load(ctx);
        match args.first().copied() {
            None => {
                if affs.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 还没有保存常用语，回复一条消息用 <code>.aff save</code> 保存").await;
                } else if affs.len() == 1 {
                    self.send_one(ctx, msg, &affs[0].clone()).await;
                } else {
                    let mut lines = vec![format!("📌 共 {} 条常用语，用 <code>.aff &lt;序号&gt;</code> 发送：", affs.len())];
                    for (i, e) in affs.iter().enumerate() {
                        let t = v_str(e.get("text")).unwrap_or_default();
                        let flat: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                        lines.push(format!("{}. {}", i + 1, esc(&trunc_chars(&flat, 30))));
                    }
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                }
            }
            Some("list") => {
                let page: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
                let total_pages = affs.len().div_ceil(50).max(1);
                let page = page.min(total_pages);
                let start = (page - 1) * 50;
                let mut lines = vec![format!("📌 常用语列表（第 {page}/{total_pages} 页，共 {} 条）", affs.len())];
                for (i, e) in affs.iter().enumerate().skip(start).take(50) {
                    let t = v_str(e.get("text")).unwrap_or_default();
                    let flat: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    lines.push(format!("{}. {}", i + 1, esc(&trunc_chars(&flat, 30))));
                }
                if affs.is_empty() {
                    lines.push("（空）".into());
                }
                edit_long_html(ctx, msg, &lines.join("\n")).await;
            }
            Some("save") => {
                if affs.len() >= 100 {
                    edit_html(ctx, msg, "❌ 最多保存 100 条常用语").await;
                    return Ok(());
                }
                match msg.get_reply().await {
                    Ok(Some(r)) => {
                        let text = r.text().to_string();
                        if text.trim().is_empty() {
                            edit_html(ctx, msg, "❌ 回复的消息没有文本").await;
                            return Ok(());
                        }
                        if text.chars().count() > 4000 {
                            edit_html(ctx, msg, "❌ 文本超过 4000 字").await;
                            return Ok(());
                        }
                        let web = text.contains("http://") || text.contains("https://");
                        affs.push(json!({"text": text, "web_page": web, "created_at": now_ms()}));
                        let idx = affs.len();
                        self.save(ctx, &affs);
                        edit_html(ctx, msg, &format!("✅ 已保存为第 {idx} 条常用语")).await;
                    }
                    _ => edit_html(ctx, msg, "❌ 请回复一条消息再用 <code>.aff save</code>").await,
                }
            }
            Some("remove") => {
                let idx: Option<usize> = args.get(1).and_then(|s| s.parse().ok());
                match idx {
                    Some(i) if i >= 1 && i <= affs.len() => {
                        affs.remove(i - 1);
                        self.save(ctx, &affs);
                        edit_html(ctx, msg, &format!("✅ 已删除第 {i} 条，剩余 {} 条", affs.len())).await;
                    }
                    _ => edit_html(ctx, msg, "❌ 序号不正确").await,
                }
            }
            Some(s) => {
                if let Ok(i) = s.parse::<usize>() {
                    if i >= 1 && i <= affs.len() {
                        self.send_one(ctx, msg, &affs[i - 1].clone()).await;
                    } else {
                        edit_html(ctx, msg, "❌ 序号不正确").await;
                    }
                } else {
                    edit_html(ctx, msg, AFF_HELP).await;
                }
            }
        }
        Ok(())
    }
}

// ============================================================ annualreport
struct AnnualReport;

#[async_trait]
impl Plugin for AnnualReport {
    fn name(&self) -> &'static str { "annualreport" }
    fn desc(&self) -> &'static str { "生成年度报告" }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        if !cmd.args.trim().is_empty() {
            edit_html(ctx, msg, "❌ 该命令不需要参数").await;
            return Ok(());
        }
        edit_text(ctx, msg, "🔄 加载中请稍候。。。").await;
        // stats
        let root = ctx.store.get("assets/annualreport/stats.json");
        let mut obj = obj_of(Some(&root));
        let start_time = v_i64(obj.get("startTime")).unwrap_or_else(now_ms);
        let count = v_i64(obj.get("reportCount")).unwrap_or(0) + 1;
        obj.insert("startTime".into(), json!(start_time));
        obj.insert("reportCount".into(), json!(count));
        let _ = ctx.store.set("assets/annualreport/stats.json", Value::Object(obj));
        // 年份：1 月用上一年
        let (y, mo, ..) = sh_parts(now_s());
        let year = if mo == 1 { y - 1 } else { y };
        // 陪伴天数
        let license = ctx.root.join("LICENSE");
        let since_ms = std::fs::metadata(&license)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(start_time);
        let days = ((now_ms() - since_ms).max(0)) / 86_400_000;
        // 插件数
        let mut plugin_count = 0usize;
        for dir in ["plugins", "src/plugin"] {
            if let Ok(rd) = std::fs::read_dir(ctx.root.join(dir)) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.ends_with(".ts") && !name.starts_with('.') {
                        plugin_count += 1;
                    }
                }
            }
        }
        // 对话统计
        let (mut privates, mut groups, mut bots, mut channels) = (0, 0, 0, 0);
        {
            let dlgs = fetch_all_dialogs(ctx).await;
            for d in &dlgs {
                match d.kind {
                    PeerKind::User => {
                        if d.bot {
                            bots += 1;
                        } else {
                            privates += 1;
                        }
                    }
                    PeerKind::Chat => groups += 1,
                    PeerKind::Channel => {
                        if d.megagroup {
                            groups += 1;
                        } else {
                            channels += 1;
                        }
                    }
                }
            }
        }
        // 拉黑数
        let mut blocked = 0i64;
        if let Ok(res) = ctx
            .client
            .invoke(&functions::contacts::GetBlocked {
                my_stories_from: false,
                offset: 0,
                limit: 1,
            })
            .await
        {
            blocked = match &res {
                enums::contacts::Blocked::Slice(t) => t.count as i64,
                enums::contacts::Blocked::Blocked(t) => t.blocked.len() as i64,
            };
        }
        // 自己
        let me = fetch_user_info(ctx, self_ref()).await.ok();
        let (display, premium) = match &me {
            Some(u) => {
                let d = match &u.username {
                    Some(un) => format!("@{un}"),
                    None => u.name.clone(),
                };
                (d, u.premium)
            }
            None => ("未知用户".into(), false),
        };
        // 一言
        let mut quote = "“生活明朗，万物可爱。” —— 季羡林".to_string();
        if let Ok(resp) = ctx
            .http
            .get("https://v1.hitokoto.cn/?charset=utf-8")
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(h) = v_str(v.get("hitokoto")) {
                    let from = v_str(v.get("from")).unwrap_or_default();
                    let who = v_str(v.get("from_who")).unwrap_or_default();
                    quote = format!("“{h}” —— {who}「{from}」");
                }
            }
        }
        let blocked_text = if blocked < 20 {
            "你的账户真的很干净"
        } else {
            "愿明年的spam少一些"
        };
        let premium_text = if premium { "，尊贵的 Premium 会员" } else { "" };
        let text = format!(
            "🎉 <b>{year} 年度报告</b>\n\n\
            你好，{}{}\n\
            这是 Musegram 陪伴你的第 <b>{days}</b> 天\n\
            已安装插件 <b>{plugin_count}</b> 个，这是第 <b>{count}</b> 次生成年度报告\n\n\
            📬 对话概览\n\
            • 私聊联系人：{privates}\n\
            • 群组：{groups}\n\
            • 频道：{channels}\n\
            • Bot：{bots}\n\
            • 已拉黑：{blocked}（{blocked_text}）\n\n\
            {}\n\n\
            #{year}年度报告",
            esc(&display),
            premium_text,
            esc(&quote)
        );
        edit_html(ctx, msg, &text).await;
        Ok(())
    }
}

// ============================================================ atadmins / atall
fn panel_cfg(ctx: &Ctx, plugin: &str) -> Map<String, Value> {
    let v = ctx.store.get(&format!("assets/{plugin}/panel_config.json"));
    obj_of(Some(&v))
}

async fn fetch_admins(ctx: &Ctx, chat: PeerRef) -> Result<(Vec<(Part, UInfo)>, usize), String> {
    let (parts, users, _) = fetch_participants(ctx, chat, PartFilter::Admins, 0).await?;
    let mut out = Vec::new();
    let mut bot_count = 0;
    for p in parts {
        if let Some(uid) = p.user_id {
            if let Some(u) = users.get(&uid) {
                if u.bot {
                    bot_count += 1;
                    continue;
                }
                if u.deleted {
                    continue;
                }
                out.push((p, u.clone()));
            }
        }
    }
    Ok((out, bot_count))
}

struct AtAdmins;

const ATADMINS_HELP: &str = "📣 <b>atadmins 召唤管理员</b>\n\
• <code>.atadmins [附言]</code> 在群内 @ 所有管理员\n\
仅限群组/超级群/频道使用。";

#[async_trait]
impl Plugin for AtAdmins {
    fn name(&self) -> &'static str { "atadmins" }
    fn desc(&self) -> &'static str { "@ 本群所有管理员" }
    fn help(&self) -> String { ATADMINS_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let args = cmd.args.trim();
        if args.split_whitespace().next() == Some("help") {
            edit_html(ctx, msg, ATADMINS_HELP).await;
            return Ok(());
        }
        let chat = peer_ref_of(msg).await;
        if chat.id.kind() == PeerKind::User {
            edit_html(ctx, msg, "❌ 请在群组/频道中使用该命令").await;
            return Ok(());
        }
        let cfg = panel_cfg(ctx, "atadmins");
        let default_msg = v_str(cfg.get("default_message"))
            .unwrap_or_else(|| "召唤本群所有管理员".into());
        let header: String = if args.is_empty() {
            default_msg.chars().take(200).collect()
        } else {
            args.chars().take(200).collect()
        };
        let delete_command = v_bool(cfg.get("delete_command")).unwrap_or(false);
        let delete_delay = v_i64(cfg.get("delete_delay_sec")).unwrap_or(3).clamp(0, 60) as u64;
        let chunk_count = v_i64(cfg.get("chunk_max_count")).unwrap_or(25).clamp(1, 100) as usize;
        let chunk_len = v_i64(cfg.get("chunk_max_length")).unwrap_or(3500).clamp(500, 4000) as usize;
        let interval = v_i64(cfg.get("send_interval_ms")).unwrap_or(800).clamp(0, 5000) as u64;
        let (admins, bot_count) = match fetch_admins(ctx, chat).await {
            Ok(v) => v,
            Err(e) => {
                edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await;
                return Ok(());
            }
        };
        if admins.is_empty() {
            edit_html(
                ctx,
                msg,
                &format!("ℹ️ 本群没有可召唤的管理员（Bot 管理员 {bot_count} 个）"),
            )
            .await;
            return Ok(());
        }
        let mentions: Vec<String> = admins
            .iter()
            .map(|(_, u)| mention_html(u.id, &u.name))
            .collect();
        // 分块
        let mut chunks: Vec<String> = Vec::new();
        let mut cur: Vec<String> = Vec::new();
        let mut cur_len = 0usize;
        for m in mentions {
            let add = m.chars().count() + 2;
            if !cur.is_empty() && (cur.len() >= chunk_count || cur_len + add > chunk_len) {
                chunks.push(cur.join(", "));
                cur = Vec::new();
                cur_len = 0;
            }
            cur_len += add;
            cur.push(m);
        }
        if !cur.is_empty() {
            chunks.push(cur.join(", "));
        }
        let reply_to = msg.reply_to_message_id();
        for (i, chunk) in chunks.iter().enumerate() {
            let text = format!("{}：\n\n{}", esc(&header), chunk);
            let mut im = html_msg(&text);
            if let Some(rid) = reply_to {
                im = im.reply_to(Some(rid));
            }
            let _ = i;
            if let Err(e) = ctx.client.send_message(chat, im).await {
                edit_html(ctx, msg, &format!("❌ 发送失败：{}", esc(&map_admin_err(&e.to_string())))).await;
                return Ok(());
            }
            if interval > 0 {
                sleep_ms(interval).await;
            }
        }
        if delete_command {
            spawn_auto_delete(ctx.clone(), chat, msg.id(), delete_delay);
        } else {
            let _ = ctx.client.delete_messages(chat, &[msg.id()]).await;
        }
        Ok(())
    }
}

fn map_admin_err(e: &str) -> String {
    let code = err_code(e);
    match code.as_str() {
        "CHAT_ADMIN_REQUIRED" => "需要管理员权限".into(),
        "CHANNEL_PRIVATE" => "频道为私有或无权访问".into(),
        "USER_NOT_PARTICIPANT" => "你不是该群成员".into(),
        _ => {
            if let Some(w) = flood_wait_secs(e) {
                format!("触发限流，请等待 {w} 秒")
            } else {
                e.to_string()
            }
        }
    }
}

struct AtAll;

const ATALL_HELP: &str = "📣 <b>atall @所有人</b>\n\
• <code>.atall</code> @ 本群所有成员\n\n\
⚠️ <b>极高封号风险</b>：频繁 @所有人极易被举报封号，请谨慎使用。";

#[async_trait]
impl Plugin for AtAll {
    fn name(&self) -> &'static str { "atall" }
    fn desc(&self) -> &'static str { "@ 本群所有成员（高封号风险）" }
    fn help(&self) -> String { ATALL_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let args = cmd.args.trim();
        if args == "help" {
            edit_html(ctx, msg, ATALL_HELP).await;
            return Ok(());
        }
        if !args.is_empty() {
            edit_html(ctx, msg, "❌ 该命令不接受参数").await;
            return Ok(());
        }
        let chat = peer_ref_of(msg).await;
        if chat.id.kind() == PeerKind::User {
            edit_html(ctx, msg, "❌ 请在群组/频道中使用该命令").await;
            return Ok(());
        }
        let cfg = panel_cfg(ctx, "atall");
        let header: String = v_str(cfg.get("header"))
            .unwrap_or_else(|| "@所有人:".into())
            .chars()
            .take(100)
            .collect();
        let skip_bots = v_bool(cfg.get("skip_bots")).unwrap_or(true);
        let split_len = v_i64(cfg.get("split_length")).unwrap_or(4000).clamp(500, 4000) as usize;
        let interval = v_i64(cfg.get("send_interval_ms")).unwrap_or(500).clamp(0, 5000) as u64;
        edit_html(ctx, msg, "⏳ 正在获取成员列表…").await;
        let (parts, users, _) = match fetch_participants(ctx, chat, PartFilter::Recent, 0).await {
            Ok(v) => v,
            Err(e) => {
                edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await;
                return Ok(());
            }
        };
        let mut mentions: Vec<String> = Vec::new();
        for p in &parts {
            if let Some(uid) = p.user_id {
                if let Some(u) = users.get(&uid) {
                    if skip_bots && u.bot {
                        continue;
                    }
                    if let Some(un) = &u.username {
                        mentions.push(format!("@{un}"));
                    } else if !u.name.is_empty() {
                        mentions.push(mention_html(u.id, &u.name));
                    }
                }
            }
        }
        if mentions.is_empty() {
            edit_html(ctx, msg, "ℹ️ 没有可 @ 的成员").await;
            return Ok(());
        }
        let mut chunks: Vec<String> = Vec::new();
        let mut cur = String::new();
        for m in mentions {
            if !cur.is_empty() && cur.chars().count() + m.chars().count() + 1 > split_len {
                chunks.push(cur.clone());
                cur.clear();
            }
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(&m);
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        let cmd_id = msg.id();
        edit_html(ctx, msg, &format!("⏳ 正在发送（共 {} 条）…", chunks.len())).await;
        for (i, chunk) in chunks.iter().enumerate() {
            let text = format!("<b>{}</b>\n{}", esc(&header), chunk);
            let mut im = html_msg(&text);
            if i == 0 {
                im = im.reply_to(Some(cmd_id));
            }
            if let Err(e) = ctx.client.send_message(chat, im).await {
                edit_html(ctx, msg, &format!("❌ 发送失败：{}", esc(&map_admin_err(&e.to_string())))).await;
                return Ok(());
            }
            if interval > 0 && i + 1 < chunks.len() {
                sleep_ms(interval).await;
            }
        }
        let _ = ctx.client.delete_messages(chat, &[cmd_id]).await;
        Ok(())
    }
}

// ============================================================ audio_to_voice
struct AudioToVoice;

fn raw_audio_of(msg: &Message) -> Option<(bool, i32, String)> {
    raw_msg_of(&msg.raw).and_then(|m| m.audio)
}

#[async_trait]
impl Plugin for AudioToVoice {
    fn name(&self) -> &'static str { "audio_to_voice" }
    fn desc(&self) -> &'static str { "将音频文件转换为语音消息" }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        // 来源：回复消息优先，其次命令消息本身
        let mut source: Option<Message> = None;
        let mut source_is_cmd = false;
        if let Ok(Some(r)) = msg.get_reply().await {
            if raw_audio_of(&r).is_some() {
                source = Some(r);
            }
        }
        if source.is_none() && raw_audio_of(msg).is_some() {
            source = Some(msg.clone());
            source_is_cmd = true;
        }
        let Some(src) = source else {
            edit_html(ctx, msg, "请回复一个音乐文件").await;
            return Ok(());
        };
        let (_, duration, _) = raw_audio_of(&src).unwrap_or((false, 0, String::new()));
        // ffmpeg 检查
        let ff_ok = tokio::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ff_ok {
            edit_html(ctx, msg, "❌ 未找到 ffmpeg，请先安装 ffmpeg 后重试").await;
            return Ok(());
        }
        let chat = peer_ref_of(msg).await;
        let status_id = if source_is_cmd {
            match ctx.client.send_message(chat, html_msg("⏳ 正在转换为语音消息…")).await {
                Ok(m) => Some(m.id()),
                Err(_) => None,
            }
        } else {
            edit_html(ctx, msg, "⏳ 正在转换为语音消息…").await;
            Some(msg.id())
        };
        let dir = ctx.root.join("temp/audio_to_voice");
        let _ = std::fs::create_dir_all(&dir);
        let uniq = format!("{}_{}", now_ms(), rand_u64() % 1_000_000);
        let input = dir.join(format!("audio_{uniq}"));
        let output = dir.join(format!("voice_{uniq}.ogg"));
        let cleanup = |input: &PathBuf, output: &PathBuf| {
            let _ = std::fs::remove_file(input);
            let _ = std::fs::remove_file(output);
        };
        let fail = |ctx: &Ctx, chat: PeerRef, status_id: Option<i32>, text: String| {
            let ctx = ctx.clone();
            async move {
                if let Some(id) = status_id {
                    let _ = ctx.client.edit_message(chat, id, html_msg(&format!("❌ 转换为语音消息失败：{}", esc(&text)))).await;
                }
            }
        };
        // 下载
        let downloaded = src.download_media(&input).await.unwrap_or(false);
        if !downloaded {
            cleanup(&input, &output);
            fail(ctx, chat, status_id, "下载音频失败".into()).await;
            return Ok(());
        }
        // 转码
        let trans = tokio::time::timeout(
            Duration::from_secs(180),
            tokio::process::Command::new("ffmpeg")
                .args(["-y", "-i"])
                .arg(&input)
                .args(["-vn", "-acodec", "libopus", "-b:a", "64k", "-ar", "48000", "-ac", "1"])
                .arg(&output)
                .output(),
        )
        .await;
        let trans_ok = matches!(&trans, Ok(Ok(o)) if o.status.success());
        if !trans_ok {
            cleanup(&input, &output);
            fail(ctx, chat, status_id, "ffmpeg 转码失败".into()).await;
            return Ok(());
        }
        // 发送语音
        let uploaded = match ctx.client.upload_file(&output).await {
            Ok(u) => u,
            Err(e) => {
                cleanup(&input, &output);
                fail(ctx, chat, status_id, format!("上传失败：{e}")).await;
                return Ok(());
            }
        };
        let mut im = InputMessage::new()
            .text("")
            .document(uploaded)
            .attribute(Attribute::Voice {
                duration: Duration::from_secs(duration.max(0) as u64),
                waveform: Some(Vec::new()),
            });
        let reply_id = if source_is_cmd { status_id } else { Some(src.id()) };
        if let Some(rid) = reply_id {
            im = im.reply_to(Some(rid));
        }
        match ctx.client.send_message(chat, im).await {
            Ok(_) => {
                cleanup(&input, &output);
                if let Some(id) = status_id {
                    let _ = ctx.client.delete_messages(chat, &[id]).await;
                }
                if source_is_cmd {
                    let _ = ctx.client.delete_messages(chat, &[msg.id()]).await;
                }
            }
            Err(e) => {
                cleanup(&input, &output);
                fail(ctx, chat, status_id, format!("发送语音失败：{e}")).await;
            }
        }
        Ok(())
    }
}

// ============================================================ bin
struct Bin;

const BIN_HELP: &str = "💳 <b>bin 查询</b>\n\
• <code>.bin &lt;6-8位BIN&gt;</code> 查询卡 BIN 信息\n\n\
⚠️ BIN 会发送到 Bincheck / Binlist 外部服务查询。";

fn bin_level(brand: &str) -> &'static str {
    let b = brand.to_ascii_uppercase();
    for lv in ["BUSINESS", "CORPORATE", "PLATINUM", "GOLD", "CLASSIC", "SIGNATURE", "INFINITE", "WORLD", "PREMIUM"] {
        if b.contains(lv) {
            return lv;
        }
    }
    "—"
}

fn currency_zh(code: &str) -> String {
    let name = match code {
        "CNY" => "人民币",
        "USD" => "美元",
        "EUR" => "欧元",
        "GBP" => "英镑",
        "JPY" => "日元",
        "HKD" => "港币",
        "TWD" => "新台币",
        "KRW" => "韩元",
        "SGD" => "新加坡元",
        "AUD" => "澳元",
        "CAD" => "加元",
        "CHF" => "瑞士法郎",
        "RUB" => "卢布",
        "INR" => "印度卢比",
        _ => "",
    };
    if name.is_empty() {
        code.to_string()
    } else {
        format!("{name} ({code})")
    }
}

#[async_trait]
impl Plugin for Bin {
    fn name(&self) -> &'static str { "bin" }
    fn desc(&self) -> &'static str { "查询银行卡 BIN 信息" }
    fn help(&self) -> String { BIN_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let args: Vec<&str> = cmd.args.split_whitespace().collect();
        if args.is_empty() || args[0] == "help" {
            edit_html(ctx, msg, BIN_HELP).await;
            return Ok(());
        }
        if args.len() > 1 {
            edit_html(ctx, msg, "❌ 只能查询一个 BIN").await;
            return Ok(());
        }
        let bin = args[0];
        if !bin.chars().all(|c| c.is_ascii_digit()) || !(6..=8).contains(&bin.len()) {
            edit_html(ctx, msg, "❌ BIN 须为 6-8 位数字").await;
            return Ok(());
        }
        edit_html(ctx, msg, "⏳ 查询中…").await;
        // Bincheck
        let mut bc_brand = String::new();
        let mut bc_bank = String::new();
        let mut bc_country = String::new();
        if let Ok(resp) = ctx
            .http
            .get(format!("https://bincheck.io/details/{}", &bin[..6]))
            .timeout(Duration::from_secs(8))
            .send()
            .await
        {
            if let Ok(html) = resp.text().await {
                if let Some(desc) = extract_og_description(&html) {
                    let low = desc.to_ascii_lowercase();
                    if let Some(p) = low.find("valid bin number ") {
                        let rest = &desc[p + "valid bin number ".len()..];
                        let rest_low = rest.to_ascii_lowercase();
                        if let Some(q) = rest_low.find(" issued by ") {
                            bc_brand = rest[..q].trim().to_string();
                            let rest2 = &rest[q + " issued by ".len()..];
                            let rest2_low = rest2.to_ascii_lowercase();
                            if let Some(r) = rest2_low.rfind(" in ") {
                                bc_bank = rest2[..r].trim().to_string();
                                bc_country = rest2[r + 4..].trim().trim_end_matches('.').to_string();
                            }
                        }
                    }
                }
            }
        }
        // Binlist（必须成功）
        let resp = ctx
            .http
            .get(format!("https://lookup.binlist.net/{bin}"))
            .header("Accept-Version", "3")
            .timeout(Duration::from_secs(10))
            .send()
            .await;
        let data: Value = match resp {
            Ok(r) => {
                let status = r.status();
                if status.as_u16() == 404 {
                    edit_html(ctx, msg, "❌ 未找到该 BIN 的信息").await;
                    return Ok(());
                }
                if status.as_u16() == 429 {
                    edit_html(ctx, msg, "❌ 查询过于频繁（429），请稍后再试").await;
                    return Ok(());
                }
                match r.json::<Value>().await {
                    Ok(v) => v,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ 查询失败：{}", esc(&e.to_string()))).await;
                        return Ok(());
                    }
                }
            }
            Err(e) => {
                let text = if e.is_timeout() {
                    "查询超时".to_string()
                } else {
                    e.to_string()
                };
                edit_html(ctx, msg, &format!("❌ 查询失败：{}", esc(&text))).await;
                return Ok(());
            }
        };
        let scheme_raw = v_str(data.get("scheme")).unwrap_or_default();
        let scheme = match scheme_raw.to_ascii_lowercase().as_str() {
            "mastercard" => "Master Card".to_string(),
            "amex" => "American Express".to_string(),
            "unionpay" => "UnionPay".to_string(),
            "" => bc_brand.clone(),
            s => {
                let mut c = s.chars();
                match c.next() {
                    Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                    None => String::new(),
                }
            }
        };
        let brand = v_str(data.get("brand")).unwrap_or_else(|| bc_brand.clone());
        let level = bin_level(&brand);
        let type_raw = v_str(data.get("type")).unwrap_or_default();
        let type_zh = match type_raw.as_str() {
            "credit" => "贷记卡",
            "debit" => "借记卡",
            "charge" => "签账卡",
            "prepaid" => "预付卡",
            other => other,
        };
        let country_obj = obj_of(data.get("country"));
        let mut country = v_str(country_obj.get("name")).unwrap_or_else(|| bc_country.clone());
        if country.contains("Taiwan") {
            country = "台湾".into();
        }
        country = country.replace(" (Province of China)", "");
        let currency = v_str(country_obj.get("currency")).unwrap_or_default();
        let bank_obj = obj_of(data.get("bank"));
        let mut bank = v_str(bank_obj.get("name")).unwrap_or_else(|| bc_bank.clone());
        bank = bank.to_ascii_uppercase();
        bank = bank.replace(", LIMITED", " LTD").replace(" LIMITED", " LTD");
        let prepaid = v_bool(data.get("prepaid")).unwrap_or(false);
        let business = brand.to_ascii_uppercase().contains("BUSINESS")
            || brand.to_ascii_uppercase().contains("CORPORATE");
        let text = format!(
            "💳 <b>BIN 查询结果</b>\n\
            BIN：<code>{bin}</code>\n\
            卡组织：{}\n\
            类型：{}\n\
            等级：{level}\n\
            国家/地区：{}\n\
            货币：{}\n\
            发卡行：{}\n\
            预付卡：{}\n\
            商务卡：{}\n\
            <i>数据来源：Bincheck / Binlist</i>",
            esc(&scheme),
            esc(if type_zh.is_empty() { "—" } else { type_zh }),
            esc(if country.is_empty() { "—" } else { &country }),
            esc(&currency_zh(&currency)),
            esc(if bank.is_empty() { "—" } else { &bank }),
            if prepaid { "✓" } else { "×" },
            if business { "✓" } else { "×" },
        );
        edit_html(ctx, msg, &text).await;
        Ok(())
    }
}

fn extract_og_description(html: &str) -> Option<String> {
    let marker = "og:description";
    let pos = html.find(marker)?;
    let rest = &html[pos..];
    let cpos = rest.find("content=\"")?;
    let rest = &rest[cpos + 9..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

// ============================================================ clear_sticker
struct ClearSticker;

#[async_trait]
impl Plugin for ClearSticker {
    fn name(&self) -> &'static str { "clear_sticker" }
    fn desc(&self) -> &'static str { "批量删除群内贴纸消息" }
    fn commands(&self) -> &'static [&'static str] { &["clear_sticker", "cs"] }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let args: Vec<&str> = cmd.args.split_whitespace().collect();
        if args.len() > 1 {
            edit_html(ctx, msg, "❌ 参数过多，用法：<code>.clear_sticker [数量]</code>").await;
            return Ok(());
        }
        let max: usize = match args.first() {
            None => 2000,
            Some(s) => match s.parse::<usize>() {
                Ok(n) if n > 0 => n.min(2000),
                _ => {
                    edit_html(ctx, msg, "❌ 数量须为正整数").await;
                    return Ok(());
                }
            },
        };
        let chat = peer_ref_of(msg).await;
        if chat.id.kind() == PeerKind::User {
            edit_html(ctx, msg, "❌ 请在群组/频道中使用该命令").await;
            return Ok(());
        }
        let mut deleted = 0usize;
        let mut offset_id = 0i32;
        let mut scanned = 0usize;
        loop {
            let batch = match fetch_history(ctx, chat, offset_id, 100).await {
                Ok(msgs) => msgs,
                Err(e) => {
                    edit_html(ctx, msg, &format!("❌ 获取历史消息失败：{}", esc(&err_code(&e)))).await;
                    return Ok(());
                }
            };
            if batch.is_empty() {
                break;
            }
            scanned += batch.len();
            offset_id = batch.last().map(|m| m.id).unwrap_or(0);
            let stickers: Vec<i32> = batch
                .iter()
                .filter(|m| m.is_sticker && m.id != msg.id())
                .map(|m| m.id)
                .take(max - deleted)
                .collect();
            if !stickers.is_empty() {
                match delete_msgs(ctx, chat, &stickers).await {
                    Ok(n) => deleted += n,
                    Err(e) => {
                        edit_html(
                            ctx,
                            msg,
                            &format!("❌ 删除失败（已删 {deleted} 条）：{}", esc(&err_code(&e))),
                        )
                        .await;
                        return Ok(());
                    }
                }
            }
            edit_html(
                ctx,
                msg,
                &format!("⏳ 已扫描 {scanned} 条，已删除贴纸 {deleted}/{max}…"),
            )
            .await;
            if deleted >= max || batch.len() < 100 {
                break;
            }
            sleep_ms(1200).await;
        }
        if deleted == 0 {
            edit_html(ctx, msg, "ℹ️ 未找到贴纸消息。").await;
        } else {
            let cap_note = if deleted >= max { "（已达上限）" } else { "" };
            edit_html(ctx, msg, &format!("✅ 已删除 {deleted} 条贴纸消息{cap_note}")).await;
            spawn_auto_delete(ctx.clone(), chat, msg.id(), 3);
        }
        Ok(())
    }
}

// ============================================================ admin_board
struct AdminBoard;

const ADMIN_BOARD_HELP: &str = "📋 <b>admin_board 管理员看板</b>\n\
• <code>.admin_board ls [目标]</code> 管理员活跃榜\n\
• <code>.admin_board tail [N] [目标]</code> 末尾 N 名（未锁定）\n\
• <code>.admin_board rm N [目标] [confirm]</code> 撤销末尾 N 名管理员（需 confirm 执行）\n\
• <code>.admin_board lock &lt;用户列表&gt; [目标]</code> 锁定席位（逗号分隔）\n\
• <code>.admin_board unlock &lt;用户列表&gt; [目标]</code> 解锁\n\
• <code>.admin_board clear [目标]</code> 清除该群活跃缓存\n\
目标可为群 ID 或 @用户名，省略为当前群。";

struct AdminStat {
    uid: i64,
    name: String,
    username: Option<String>,
    rank: String,
    locked: bool,
    creator: bool,
    avg: f64,
    last: i64,
}

fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 1469598103934665603;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

fn admin_comment(st: &AdminStat) -> &'static str {
    if st.locked {
        return ["席位已锁定，稳如泰山", "免死金牌在手", "锁定席位，谁也动不了"][(hash_str(&st.uid.to_string()) % 3) as usize];
    }
    if st.avg >= 50.0 {
        ["话痨本痨，群聊发动机", "消息刷屏机", "活跃度爆表"][(hash_str(&st.name) % 3) as usize]
    } else if st.avg >= 10.0 {
        ["稳定输出，群内中坚", "日常活跃，靠谱", "存在感拉满"][(hash_str(&st.name) % 3) as usize]
    } else if st.avg >= 1.0 {
        ["偶尔冒泡", "低调潜水，偶尔发言", "佛系管理员"][(hash_str(&st.name) % 3) as usize]
    } else if st.last > 0 && now_s() - st.last > 30 * 86400 {
        ["消失已久，查无此人", "长期失联", "幽灵管理员"][(hash_str(&st.name) % 3) as usize]
    } else {
        ["近乎隐身", "安静如鸡", "潜水艇本艇"][(hash_str(&st.name) % 3) as usize]
    }
}

impl AdminBoard {
    fn locks(&self, ctx: &Ctx, marked: i64, bare: i64) -> HashSet<i64> {
        let root = ctx.store.get("assets/admin_board/seat_locks.json");
        let seats = obj_of(root.get("lockedSeats"));
        let mut out = HashSet::new();
        for key in [marked.to_string(), bare.to_string()] {
            if let Some(arr) = seats.get(&key).and_then(|v| v.as_array()) {
                for v in arr {
                    if let Some(id) = v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                        out.insert(id);
                    }
                }
            }
        }
        out
    }
    fn save_locks(&self, ctx: &Ctx, marked: i64, set: &HashSet<i64>) {
        let root = ctx.store.get("assets/admin_board/seat_locks.json");
        let mut obj = obj_of(Some(&root));
        let mut seats = obj_of(obj.get("lockedSeats"));
        if set.is_empty() {
            seats.remove(&marked.to_string());
        } else {
            let mut ids: Vec<i64> = set.iter().copied().collect();
            ids.sort();
            seats.insert(
                marked.to_string(),
                Value::Array(ids.iter().map(|i| json!(i.to_string())).collect()),
            );
        }
        obj.insert("lockedSeats".into(), Value::Object(seats));
        let _ = ctx.store.set("assets/admin_board/seat_locks.json", Value::Object(obj));
    }

    async fn stats(
        &self,
        ctx: &Ctx,
        msg: &Message,
        chat: PeerRef,
        use_cache: bool,
    ) -> Result<(Vec<AdminStat>, usize, usize), String> {
        let (parts, users, _) = fetch_participants(ctx, chat, PartFilter::Admins, 0).await?;
        let marked = marked_of(chat.id);
        let bare = chat.id.bare_id_unchecked();
        let locks = self.locks(ctx, marked, bare);
        let total = parts.len();
        let mut bots = 0usize;
        let mut admins: Vec<(Part, UInfo)> = Vec::new();
        for p in parts {
            if let Some(uid) = p.user_id {
                if let Some(u) = users.get(&uid) {
                    if u.bot {
                        bots += 1;
                        continue;
                    }
                    admins.push((p, u.clone()));
                }
            }
        }
        if admins.is_empty() {
            return Err(format!("本群没有非 Bot 管理员（共 {total} 名管理员，其中 Bot {bots} 个）"));
        }
        // avg 缓存
        let cache_root = ctx.store.get("assets/admin_board/avg_cache.json");
        let mut values = obj_of(cache_root.get("values"));
        let mut stats = Vec::new();
        for (i, (p, u)) in admins.iter().enumerate() {
            if i % 10 == 0 {
                edit_html(ctx, msg, &format!("⏳ 正在统计管理员活跃度 {}/{}\u{2026}", i, admins.len())).await;
            }
            let key = format!("{marked}:{}", u.id);
            let mut avg: Option<f64> = None;
            if use_cache {
                if let Some(entry) = values.get(&key) {
                    let updated = v_i64(entry.get("updatedAt")).unwrap_or(0);
                    if now_ms() - updated < 86_400_000 {
                        avg = entry.get("avgPerDay").and_then(|v| v.as_f64());
                    }
                }
            }
            let mut last = 0i64;
            if let Ok((msgs, _)) = search_msgs(ctx, chat, Some(u.id), 0, 0, 0, 1).await {
                if let Some(m) = msgs.first() {
                    last = m.date as i64;
                }
            }
            if avg.is_none() {
                let since = (now_s() - 7 * 86400) as i32;
                let count = search_msgs(ctx, chat, Some(u.id), since, 0, 0, 1)
                    .await
                    .map(|(_, c)| c)
                    .unwrap_or(0);
                let a = count as f64 / 7.0;
                avg = Some(a);
                values.insert(
                    key,
                    json!({"updatedAt": now_ms(), "avgPerDay": a, "name": u.name, "username": u.username}),
                );
            }
            stats.push(AdminStat {
                uid: u.id,
                name: u.name.clone(),
                username: u.username.clone(),
                rank: p.rank.clone().filter(|r| !r.is_empty()).unwrap_or_else(|| "无".into()),
                locked: locks.contains(&u.id),
                creator: p.role == Role::Creator,
                avg: avg.unwrap_or(0.0),
                last,
            });
        }
        let mut root_obj = obj_of(Some(&cache_root));
        root_obj.insert("values".into(), Value::Object(values));
        let _ = ctx.store.set("assets/admin_board/avg_cache.json", Value::Object(root_obj));
        stats.sort_by(|a, b| {
            b.avg
                .partial_cmp(&a.avg)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.last.cmp(&a.last))
                .then(a.name.cmp(&b.name))
        });
        Ok((stats, total, bots))
    }

    fn render(&self, title: &str, stats: &[AdminStat], total: usize, bots: usize) -> String {
        let mut lines = vec![format!(
            "📋 <b>{}</b>（管理员 {} 名，Bot {} 个，下表 {} 名）",
            esc(title),
            total,
            bots,
            stats.len()
        )];
        for (i, st) in stats.iter().enumerate() {
            let un = st
                .username
                .as_ref()
                .map(|u| format!(" @{u}"))
                .unwrap_or_default();
            let lock = if st.locked { " 🔒" } else { "" };
            let last = if st.last > 0 {
                fmt_sh(st.last)
            } else {
                "无记录".into()
            };
            lines.push(format!(
                "{}. {}{} (<code>{}</code>) 头衔：{}{}\n   周均 {:.1} 条/天 · 最后发言 {} · {}",
                i + 1,
                esc(&st.name),
                esc(&un),
                st.uid,
                esc(&st.rank),
                lock,
                st.avg,
                last,
                admin_comment(st)
            ));
        }
        lines.join("\n")
    }
}

async fn resolve_group_target(ctx: &Ctx, msg: &Message, tok: Option<&str>) -> Result<PeerRef, String> {
    let chat = match tok {
        Some(t) => resolve_target(ctx, t).await?,
        None => peer_ref_of(msg).await,
    };
    if chat.id.kind() == PeerKind::User {
        return Err("目标不是群组/频道".into());
    }
    Ok(chat)
}

#[async_trait]
impl Plugin for AdminBoard {
    fn name(&self) -> &'static str { "admin_board" }
    fn desc(&self) -> &'static str { "管理员活跃看板与席位管理" }
    fn help(&self) -> String { ADMIN_BOARD_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        let sub = toks.first().copied().unwrap_or("help");
        let rest = &toks[1.min(toks.len())..];
        match sub {
            "help" => edit_html(ctx, msg, ADMIN_BOARD_HELP).await,
            "ls" => {
                let target = rest.first().copied();
                let chat = match resolve_group_target(ctx, msg, target).await {
                    Ok(c) => c,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                match self.stats(ctx, msg, chat, true).await {
                    Ok((stats, total, bots)) => {
                        let title = fetch_chat_info(ctx, chat)
                            .await
                            .map(|c| c.title)
                            .unwrap_or_else(|_| "管理员看板".into());
                        edit_long_html(ctx, msg, &self.render(&title, &stats, total, bots)).await;
                    }
                    Err(e) => edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await,
                }
            }
            "tail" => {
                let mut n = 10usize;
                let mut target: Option<&str> = None;
                for t in rest {
                    if let Ok(v) = t.parse::<usize>() {
                        if v > 0 && !t.starts_with('-') {
                            n = v.min(200);
                            continue;
                        }
                    }
                    target = Some(t);
                }
                let chat = match resolve_group_target(ctx, msg, target).await {
                    Ok(c) => c,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                match self.stats(ctx, msg, chat, true).await {
                    Ok((stats, total, bots)) => {
                        let unlocked: Vec<&AdminStat> =
                            stats.iter().filter(|s| !s.locked).collect();
                        let tail: Vec<AdminStat> = unlocked
                            .iter()
                            .rev()
                            .take(n)
                            .map(|s| AdminStat {
                                uid: s.uid,
                                name: s.name.clone(),
                                username: s.username.clone(),
                                rank: s.rank.clone(),
                                locked: s.locked,
                                creator: s.creator,
                                avg: s.avg,
                                last: s.last,
                            })
                            .collect();
                        let title = format!("末尾 {} 名（未锁定）", tail.len());
                        edit_long_html(ctx, msg, &self.render(&title, &tail, total, bots)).await;
                    }
                    Err(e) => edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await,
                }
            }
            "rm" => {
                let confirm = rest.last().copied() == Some("confirm");
                let mut n: Option<usize> = None;
                let mut target: Option<&str> = None;
                for t in rest {
                    if *t == "confirm" {
                        continue;
                    }
                    if n.is_none() {
                        if let Ok(v) = t.parse::<usize>() {
                            if v > 0 && v <= 200 {
                                n = Some(v);
                                continue;
                            }
                        }
                    }
                    target = Some(t);
                }
                let Some(n) = n else {
                    edit_html(ctx, msg, "❌ 用法：<code>.admin_board rm N [目标] [confirm]</code>，N 为 1-200").await;
                    return Ok(());
                };
                let chat = match resolve_group_target(ctx, msg, target).await {
                    Ok(c) => c,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                let (stats, total, bots) = match self.stats(ctx, msg, chat, !confirm).await {
                    Ok(v) => v,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await;
                        return Ok(());
                    }
                };
                let candidates: Vec<&AdminStat> = stats
                    .iter()
                    .filter(|s| !s.locked && !s.creator && s.uid != ctx.me_id)
                    .rev()
                    .take(n)
                    .collect();
                if candidates.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 没有可撤销的管理员（均已锁定/群主/本人）").await;
                    return Ok(());
                }
                if !confirm {
                    let mut text = self.render("撤销预览（未执行）", &candidates.iter().map(|s| AdminStat {
                        uid: s.uid, name: s.name.clone(), username: s.username.clone(),
                        rank: s.rank.clone(), locked: s.locked, creator: s.creator,
                        avg: s.avg, last: s.last,
                    }).collect::<Vec<_>>(), total, bots);
                    text.push_str("\n\n⚠️ 以上为预览，确认执行请在命令末尾加 <code>confirm</code>");
                    edit_long_html(ctx, msg, &text).await;
                    return Ok(());
                }
                let marked = marked_of(chat.id);
                let bare = chat.id.bare_id_unchecked();
                let mut ok = 0usize;
                let mut fails: Vec<String> = Vec::new();
                for st in &candidates {
                    // 执行前复查锁定/本人/群主
                    let locks = self.locks(ctx, marked, bare);
                    if locks.contains(&st.uid) || st.uid == ctx.me_id || st.creator {
                        fails.push(format!("{}：已跳过（锁定/本人/群主）", esc(&st.name)));
                        continue;
                    }
                    let uref = user_ref(st.uid, None);
                    let r: Result<(), String> = if chat.id.kind() == PeerKind::Channel {
                        ctx.client
                            .set_admin_rights(chat, uref)
                            .rank(String::new())
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    } else {
                        ctx.client
                            .invoke(&functions::messages::EditChatAdmin {
                                chat_id: bare,
                                user_id: uref.into(),
                                is_admin: false,
                            })
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    };
                    match r {
                        Ok(()) => ok += 1,
                        Err(e) => fails.push(format!("{}：{}", esc(&st.name), esc(&map_admin_err(&e)))),
                    }
                }
                let mut text = format!("✅ 已撤销 {} 名管理员，失败 {} 名", ok, fails.len());
                if !fails.is_empty() {
                    text.push_str(&format!("\n{}", fails.join("\n")));
                }
                edit_long_html(ctx, msg, &text).await;
            }
            "lock" | "unlock" => {
                let Some(users_tok) = rest.first().copied() else {
                    edit_html(ctx, msg, "❌ 用法：<code>.admin_board lock &lt;用户列表&gt; [目标]</code>").await;
                    return Ok(());
                };
                let target = rest.get(1).copied();
                let chat = match resolve_group_target(ctx, msg, target).await {
                    Ok(c) => c,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                let marked = marked_of(chat.id);
                let bare = chat.id.bare_id_unchecked();
                let mut set = self.locks(ctx, marked, bare);
                let items: Vec<&str> = users_tok
                    .split([',', '，'])
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect();
                if items.len() > 100 {
                    edit_html(ctx, msg, "❌ 一次最多处理 100 个用户").await;
                    return Ok(());
                }
                let mut done = 0usize;
                let mut fails: Vec<String> = Vec::new();
                let mut seen = HashSet::new();
                for item in items {
                    if !seen.insert(item.to_string()) {
                        continue;
                    }
                    let uid: Option<i64> = if let Some(name) = item.strip_prefix('@') {
                        match ctx.client.resolve_username(name).await {
                            Ok(Some(Peer::User(u))) => Some(u.id().bare_id_unchecked()),
                            _ => None,
                        }
                    } else {
                        item.parse::<i64>().ok().filter(|v| *v > 0)
                    };
                    match uid {
                        Some(id) => {
                            if sub == "lock" {
                                set.insert(id);
                            } else {
                                set.remove(&id);
                            }
                            done += 1;
                        }
                        None => fails.push(item.to_string()),
                    }
                }
                self.save_locks(ctx, marked, &set);
                let mut text = format!(
                    "✅ 已{} {} 个席位，当前锁定 {} 个",
                    if sub == "lock" { "锁定" } else { "解锁" },
                    done,
                    set.len()
                );
                if !fails.is_empty() {
                    text.push_str(&format!("\n❌ 无法解析：{}", esc(&fails.join(", "))));
                }
                edit_html(ctx, msg, &text).await;
            }
            "clear" => {
                let target = rest.first().copied();
                let chat = match resolve_group_target(ctx, msg, target).await {
                    Ok(c) => c,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                let marked = marked_of(chat.id);
                let root = ctx.store.get("assets/admin_board/avg_cache.json");
                let mut values = obj_of(root.get("values"));
                let prefix = format!("{marked}:");
                let before = values.len();
                values.retain(|k, _| !k.starts_with(&prefix));
                let removed = before - values.len();
                let mut obj = obj_of(Some(&root));
                obj.insert("values".into(), Value::Object(values));
                let _ = ctx.store.set("assets/admin_board/avg_cache.json", Value::Object(obj));
                edit_html(ctx, msg, &format!("✅ 已清除该群 {removed} 条活跃缓存（锁定席位不受影响）")).await;
            }
            _ => edit_html(ctx, msg, ADMIN_BOARD_HELP).await,
        }
        Ok(())
    }
}

// ============================================================ clean
struct Clean;

const CLEAN_HELP: &str = "🧹 <b>clean 清理工具</b>\n\
• <code>.clean deleted-pm [rm]</code> 已注销私聊（rm 执行删除）\n\
• <code>.clean deleted-member [rm]</code> 本群已注销成员\n\
• <code>.clean blocked-pm [all|search]</code> 解除拉黑（search 预览，all 含 Bot/诈骗）\n\
• <code>.clean blocked-member [all|search]</code> 解除本群封禁（默认仅自己封的）";

async fn delete_history_all(ctx: &Ctx, peer: PeerRef) -> Result<(), String> {
    loop {
        let res = ctx
            .client
            .invoke(&functions::messages::DeleteHistory {
                just_clear: false,
                revoke: false,
                peer: peer.into(),
                max_id: i32::MAX,
                min_date: None,
                max_date: None,
            })
            .await
            .map_err(|e| e.to_string())?;
        let enums::messages::AffectedHistory::History(h) = res;
        if h.offset <= 0 {
            return Ok(());
        }
    }
}

#[async_trait]
impl Plugin for Clean {
    fn name(&self) -> &'static str { "clean" }
    fn desc(&self) -> &'static str { "清理已注销账号与解除拉黑/封禁" }
    fn help(&self) -> String { CLEAN_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        if toks.is_empty() || toks[0] == "help" {
            edit_html(ctx, msg, CLEAN_HELP).await;
            return Ok(());
        }
        // 归一化子命令
        let (sub, rest): (String, &[&str]) = match toks[0] {
            "deleted-pm" | "deleted-member" | "blocked-pm" | "blocked-member" => {
                (toks[0].to_string(), &toks[1..])
            }
            "deleted" if toks.len() >= 2 && matches!(toks[1], "pm" | "member") => {
                (format!("deleted-{}", toks[1]), &toks[2..])
            }
            "blocked" if toks.len() >= 2 && matches!(toks[1], "pm" | "member") => {
                (format!("blocked-{}", toks[1]), &toks[2..])
            }
            _ => {
                edit_html(ctx, msg, CLEAN_HELP).await;
                return Ok(());
            }
        };
        match sub.as_str() {
            "deleted-pm" => {
                let rm = rest.first().copied() == Some("rm");
                if rest.len() > 1 || (!rest.is_empty() && !rm) {
                    edit_html(ctx, msg, "❌ 参数不正确").await;
                    return Ok(());
                }
                edit_html(ctx, msg, "⏳ 正在扫描已注销私聊…").await;
                let dlgs = fetch_all_dialogs(ctx).await;
                let dead: Vec<&Dlg> = dlgs
                    .iter()
                    .filter(|d| d.kind == PeerKind::User && d.deleted)
                    .collect();
                if dead.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 没有已注销的私聊").await;
                    return Ok(());
                }
                if !rm {
                    let mut lines = vec![format!("👻 共 {} 个已注销私聊（预览）：", dead.len())];
                    for d in dead.iter().take(15) {
                        lines.push(format!("• {} (<code>{}</code>)", esc(&d.title), d.marked));
                    }
                    if dead.len() > 15 {
                        lines.push(format!("…等共 {} 个", dead.len()));
                    }
                    lines.push("执行删除：<code>.clean deleted-pm rm</code>".into());
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                    return Ok(());
                }
                let (mut ok, mut fail) = (0usize, 0usize);
                for d in &dead {
                    match delete_history_all(ctx, d.peer_ref).await {
                        Ok(()) => ok += 1,
                        Err(_) => fail += 1,
                    }
                    sleep_ms(150).await;
                }
                edit_html(ctx, msg, &format!("✅ 已删除 {ok} 个已注销私聊，失败 {fail} 个")).await;
            }
            "deleted-member" => {
                let rm = rest.first().copied() == Some("rm");
                if rest.len() > 1 || (!rest.is_empty() && !rm) {
                    edit_html(ctx, msg, "❌ 参数不正确").await;
                    return Ok(());
                }
                let chat = peer_ref_of(msg).await;
                if chat.id.kind() == PeerKind::User {
                    edit_html(ctx, msg, "❌ 请在群组/频道中使用该命令").await;
                    return Ok(());
                }
                edit_html(ctx, msg, "⏳ 正在扫描已注销成员…").await;
                let (parts, users, _) = match fetch_participants(ctx, chat, PartFilter::Recent, 0).await {
                    Ok(v) => v,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await;
                        return Ok(());
                    }
                };
                let dead: Vec<UInfo> = parts
                    .iter()
                    .filter_map(|p| p.user_id)
                    .filter_map(|uid| users.get(&uid))
                    .filter(|u| u.deleted)
                    .cloned()
                    .collect();
                if dead.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 本群没有已注销成员").await;
                    return Ok(());
                }
                if !rm {
                    let mut lines = vec![format!("👻 本群共 {} 名已注销成员（预览）：", dead.len())];
                    for u in dead.iter().take(15) {
                        lines.push(format!("• {} (<code>{}</code>)", esc(&u.name), u.id));
                    }
                    if dead.len() > 15 {
                        lines.push(format!("…等共 {} 名", dead.len()));
                    }
                    lines.push("执行移除：<code>.clean deleted-member rm</code>".into());
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                    return Ok(());
                }
                // 权限
                let can = fetch_chat_info(ctx, chat)
                    .await
                    .map(|c| c.creator || c.admin_ban == Some(true) || (chat.id.kind() == PeerKind::Chat && c.admin_ban.is_some()))
                    .unwrap_or(false);
                if !can {
                    edit_html(ctx, msg, "❌ 你在本群没有封禁权限，无法移除成员").await;
                    return Ok(());
                }
                let (mut ok, mut fail) = (0usize, 0usize);
                let mut marks: Vec<String> = Vec::new();
                for u in &dead {
                    let uref = user_ref(u.id, u.access_hash);
                    let r = if chat.id.kind() == PeerKind::Channel {
                        match edit_banned(ctx, chat, uref, banned_rights(true, 0)).await {
                            Ok(()) => edit_banned(ctx, chat, uref, empty_rights()).await,
                            Err(e) => Err(e),
                        }
                    } else {
                        delete_chat_user(ctx, chat, uref).await
                    };
                    match r {
                        Ok(()) => {
                            ok += 1;
                            if marks.len() < 15 {
                                marks.push(format!("✅ {} (<code>{}</code>)", esc(&u.name), u.id));
                            }
                        }
                        Err(e) => {
                            fail += 1;
                            if marks.len() < 15 {
                                marks.push(format!("❌ {}：{}", esc(&u.name), esc(&err_code(&e))));
                            }
                        }
                    }
                }
                let mut text = format!("🧹 已注销成员 {} 名，移除成功 {ok}，失败 {fail}", dead.len());
                if !marks.is_empty() {
                    text.push_str(&format!("\n{}", marks.join("\n")));
                }
                edit_long_html(ctx, msg, &text).await;
            }
            "blocked-pm" => {
                let mode = rest.first().copied().unwrap_or("");
                if rest.len() > 1 || !matches!(mode, "" | "all" | "search") {
                    edit_html(ctx, msg, "❌ 参数不正确").await;
                    return Ok(());
                }
                edit_html(ctx, msg, "⏳ 正在拉取拉黑列表…").await;
                let mut blocked: Vec<UInfo> = Vec::new();
                let mut offset = 0i32;
                loop {
                    let res = ctx
                        .client
                        .invoke(&functions::contacts::GetBlocked {
                            my_stories_from: false,
                            offset,
                            limit: 100,
                        })
                        .await;
                    let res = match res {
                        Ok(r) => r,
                        Err(e) => {
                            let es = e.to_string();
                            if let Some(w) = flood_wait_secs(&es) {
                                if w <= 300 {
                                    sleep_ms((w + 1) * 1000).await;
                                    continue;
                                }
                            }
                            edit_html(ctx, msg, &format!("❌ 拉取失败：{}", esc(&err_code(&es)))).await;
                            return Ok(());
                        }
                    };
                    let (list, users, total) = match &res {
                        enums::contacts::Blocked::Blocked(t) => {
                            (&t.blocked, &t.users, t.blocked.len() as i32)
                        }
                        enums::contacts::Blocked::Slice(t) => (&t.blocked, &t.users, t.count),
                    };
                    let mut umap: HashMap<i64, UInfo> = HashMap::new();
                    for u in users {
                        if let Some(ui) = uinfo_of(u) {
                            umap.insert(ui.id, ui);
                        }
                    }
                    let got = list.len();
                    for b in list {
                        let enums::PeerBlocked::Blocked(pb) = b;
                        if let enums::Peer::User(pu) = &pb.peer_id {
                            if let Some(u) = umap.get(&pu.user_id) {
                                blocked.push(u.clone());
                            } else {
                                blocked.push(UInfo { id: pu.user_id, name: pu.user_id.to_string(), ..Default::default() });
                            }
                        }
                    }
                    offset += got as i32;
                    if got < 100 || offset >= total || blocked.len() >= 10000 {
                        break;
                    }
                }
                if blocked.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 拉黑列表为空").await;
                    return Ok(());
                }
                let smart_skip = |u: &UInfo| u.bot || u.scam || u.fake;
                if mode == "search" {
                    let skip = blocked.iter().filter(|u| smart_skip(u)).count();
                    let mut lines = vec![format!(
                        "🚫 共拉黑 {} 人，其中智能模式将跳过 {} 人（Bot/诈骗/假冒）",
                        blocked.len(),
                        skip
                    )];
                    for u in blocked.iter().take(15) {
                        let mut flags = String::new();
                        if u.bot { flags.push_str(" [Bot]"); }
                        if u.scam { flags.push_str(" [scam]"); }
                        if u.fake { flags.push_str(" [fake]"); }
                        lines.push(format!("• {} (<code>{}</code>){}", esc(&u.name), u.id, flags));
                    }
                    if blocked.len() > 15 {
                        lines.push(format!("…等共 {} 人", blocked.len()));
                    }
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                    return Ok(());
                }
                let all = mode == "all";
                let targets: Vec<UInfo> = blocked
                    .iter()
                    .filter(|u| all || !smart_skip(u))
                    .cloned()
                    .collect();
                let skipped = blocked.len() - targets.len();
                let started = Instant::now();
                let (mut ok, mut fail, mut consec_err) = (0usize, 0usize, 0u32);
                for (i, u) in targets.iter().enumerate() {
                    let uref = user_ref(u.id, u.access_hash);
                    let mut r = ctx
                        .client
                        .invoke(&functions::contacts::Unblock { my_stories_from: false, id: uref.into() })
                        .await
                        .map(|_| ())
                        .map_err(|e| e.to_string());
                    if let Err(e) = &r {
                        if let Some(w) = flood_wait_secs(e) {
                            if w <= 300 {
                                sleep_ms((w + 1) * 1000).await;
                                r = ctx
                                    .client
                                    .invoke(&functions::contacts::Unblock { my_stories_from: false, id: uref.into() })
                                    .await
                                    .map(|_| ())
                                    .map_err(|e| e.to_string());
                            }
                        }
                    }
                    match r {
                        Ok(()) => {
                            ok += 1;
                            consec_err = 0;
                        }
                        Err(_) => {
                            fail += 1;
                            consec_err += 1;
                        }
                    }
                    if (i + 1) % 10 == 0 || i + 1 == targets.len() {
                        let pct = (i + 1) * 100 / targets.len().max(1);
                        let bar: String = "█".repeat(pct / 5) + &"░".repeat(20 - pct / 5);
                        let eta = if i > 0 {
                            started.elapsed().as_secs() * (targets.len() - i - 1) as u64 / (i + 1) as u64
                        } else {
                            0
                        };
                        edit_html(
                            ctx,
                            msg,
                            &format!(
                                "⏳ 解除拉黑 {}/{} [{bar}] {pct}%\n成功 {ok} · 失败 {fail} · 预计剩余 {eta} 秒",
                                i + 1,
                                targets.len()
                            ),
                        )
                        .await;
                    }
                    let mut delay: u64 = if u.bot {
                        1500
                    } else if u.scam || u.fake {
                        800
                    } else {
                        200
                    };
                    if all {
                        delay = delay.max(1000);
                    }
                    if consec_err > 0 {
                        delay = delay.saturating_mul(1 + consec_err as u64).min(5000);
                    }
                    sleep_ms(delay.min(5000)).await;
                }
                let rate = if ok + fail > 0 {
                    ok as f64 * 100.0 / (ok + fail) as f64
                } else {
                    100.0
                };
                edit_html(
                    ctx,
                    msg,
                    &format!(
                        "✅ 解除拉黑完成：成功 {ok}，失败 {fail}，智能跳过 {skipped}，成功率 {rate:.1}%"
                    ),
                )
                .await;
            }
            "blocked-member" => {
                let mode = rest.first().copied().unwrap_or("");
                if rest.len() > 1 || !matches!(mode, "" | "all" | "search") {
                    edit_html(ctx, msg, "❌ 参数不正确").await;
                    return Ok(());
                }
                let chat = peer_ref_of(msg).await;
                if chat.id.kind() != PeerKind::Channel {
                    edit_html(ctx, msg, "❌ 请在超级群/频道中使用该命令（普通群无封禁列表）").await;
                    return Ok(());
                }
                edit_html(ctx, msg, "⏳ 正在拉取封禁列表…").await;
                let (parts, users, chats) = match fetch_participants(ctx, chat, PartFilter::Banned, 0).await {
                    Ok(v) => v,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await;
                        return Ok(());
                    }
                };
                let all = mode == "all";
                let targets: Vec<&Part> = parts
                    .iter()
                    .filter(|p| all || p.kicked_by == Some(ctx.me_id))
                    .collect();
                if targets.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 没有符合条件的封禁成员").await;
                    sleep_ms(3000).await;
                    let _ = ctx.client.delete_messages(chat, &[msg.id()]).await;
                    return Ok(());
                }
                if mode == "search" {
                    let mut lines = vec![format!(
                        "🚫 智能范围（仅自己封禁）共 {} 个封禁对象（预览）：",
                        targets.len()
                    )];
                    for p in targets.iter().take(15) {
                        let name = p
                            .user_id
                            .and_then(|uid| users.get(&uid))
                            .map(|u| u.name.clone())
                            .or_else(|| chats.get(&p.peer_marked).map(|c| c.title.clone()))
                            .unwrap_or_else(|| p.peer_marked.to_string());
                        lines.push(format!("• {} (<code>{}</code>)", esc(&name), p.peer_marked));
                    }
                    if targets.len() > 15 {
                        lines.push(format!("…等共 {} 个", targets.len()));
                    }
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                    return Ok(());
                }
                let (mut ok, mut fail) = (0usize, 0usize);
                let (mut n_user, mut n_chan, mut n_chat) = (0usize, 0usize, 0usize);
                for p in &targets {
                    let auth = p
                        .user_id
                        .and_then(|uid| users.get(&uid))
                        .and_then(|u| u.access_hash)
                        .or_else(|| chats.get(&p.peer_marked).and_then(|c| c.access_hash));
                    let Some(pref) = ref_from_marked(p.peer_marked, auth) else {
                        fail += 1;
                        continue;
                    };
                    match pref.id.kind() {
                        PeerKind::User => n_user += 1,
                        PeerKind::Channel => n_chan += 1,
                        PeerKind::Chat => n_chat += 1,
                    }
                    match edit_banned(ctx, chat, pref, empty_rights()).await {
                        Ok(()) => ok += 1,
                        Err(_) => fail += 1,
                    }
                    sleep_ms(500).await;
                }
                edit_html(
                    ctx,
                    msg,
                    &format!(
                        "✅ 解除封禁完成：成功 {ok}，失败 {fail}（用户 {n_user} · 频道 {n_chan} · 群 {n_chat}）"
                    ),
                )
                .await;
                spawn_auto_delete(ctx.clone(), chat, msg.id(), 5);
            }
            _ => edit_html(ctx, msg, CLEAN_HELP).await,
        }
        Ok(())
    }
}

// ============================================================ clean_member
#[derive(Default)]
struct CleanMember {
    running: Mutex<HashSet<i64>>,
}

const CLEAN_MEMBER_HELP: &str = "🧹 <b>clean_member 批量清理成员</b>\n\
用法：<code>.clean_member &lt;模式&gt; &lt;参数&gt; [chat:-100xxx] [limit:N] [search]</code>\n\
• 模式 1：超过 N 天未上线\n\
• 模式 2：近 N 天无发言\n\
• 模式 3：总发言少于 N 条\n\
• 模式 4：已注销账号（无参数）\n\
• 模式 5：全部普通成员（无参数）\n\
<code>search</code> 仅预览不执行。仅限超级群，管理员始终受保护。";

fn last_online_text(status: &Option<enums::UserStatus>) -> (String, Option<i64>) {
    // 返回 (描述, 未上线天数)；None 表示未知不选中
    match status {
        Some(enums::UserStatus::Online(_)) => ("在线".into(), Some(0)),
        Some(enums::UserStatus::Recently(_)) => ("最近在线".into(), Some(0)),
        Some(enums::UserStatus::Offline(t)) => {
            let days = (now_s() - t.was_online as i64).max(0) / 86400;
            (fmt_sh(t.was_online as i64), Some(days))
        }
        Some(enums::UserStatus::LastWeek(_)) => ("一周内".into(), Some(7)),
        Some(enums::UserStatus::LastMonth(_)) => ("一月内".into(), Some(30)),
        _ => ("未知".into(), None),
    }
}

fn csv_cell(s: &str) -> String {
    let mut v = s.to_string();
    if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        v = format!("'{v}");
    }
    if v.contains([',', '"', '\n', '\r']) {
        v = format!("\"{}\"", v.replace('"', "\"\""));
    }
    v
}

#[async_trait]
impl Plugin for CleanMember {
    fn name(&self) -> &'static str { "clean_member" }
    fn desc(&self) -> &'static str { "按条件批量清理超级群成员" }
    fn help(&self) -> String { CLEAN_MEMBER_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        if toks.is_empty() || matches!(toks[0], "help" | "h") {
            edit_html(ctx, msg, CLEAN_MEMBER_HELP).await;
            return Ok(());
        }
        let mode: i64 = match toks[0].parse() {
            Ok(m) if (1..=5).contains(&m) => m,
            _ => {
                edit_html(ctx, msg, CLEAN_MEMBER_HELP).await;
                return Ok(());
            }
        };
        let mut param: Option<i64> = None;
        let mut chat_tok: Option<String> = None;
        let mut limit: Option<usize> = None;
        let mut search = false;
        for t in &toks[1..] {
            if *t == "search" {
                search = true;
            } else if let Some(v) = t.strip_prefix("chat:") {
                chat_tok = Some(v.to_string());
            } else if let Some(v) = t.strip_prefix("limit:") {
                match v.parse::<usize>() {
                    Ok(n) if n > 0 => limit = Some(n),
                    _ => {
                        edit_html(ctx, msg, "❌ limit 须为正整数").await;
                        return Ok(());
                    }
                }
            } else if let Ok(n) = t.parse::<i64>() {
                if param.is_some() {
                    edit_html(ctx, msg, "❌ 参数过多").await;
                    return Ok(());
                }
                param = Some(n);
            } else {
                edit_html(ctx, msg, &format!("❌ 未知参数：{}", esc(t))).await;
                return Ok(());
            }
        }
        if (1..=3).contains(&mode) {
            match param {
                Some(n) if n > 0 => {}
                _ => {
                    edit_html(ctx, msg, "❌ 该模式需要一个正整数参数").await;
                    return Ok(());
                }
            }
        } else if param.is_some() {
            edit_html(ctx, msg, "❌ 该模式不需要数字参数").await;
            return Ok(());
        }
        let chat = match &chat_tok {
            Some(t) => match resolve_target(ctx, t).await {
                Ok(c) => c,
                Err(e) => {
                    edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                    return Ok(());
                }
            },
            None => peer_ref_of(msg).await,
        };
        if chat.id.kind() != PeerKind::Channel {
            edit_html(ctx, msg, "❌ 仅支持超级群").await;
            return Ok(());
        }
        let cinfo = fetch_chat_info(ctx, chat).await.ok();
        if let Some(c) = &cinfo {
            if !c.megagroup {
                edit_html(ctx, msg, "❌ 仅支持超级群（广播频道不支持）").await;
                return Ok(());
            }
        }
        let marked = marked_of(chat.id);
        let inserted = self.running.lock().unwrap().insert(marked);
        if !inserted {
            edit_html(ctx, msg, "❌ 该群已有清理任务在运行").await;
            return Ok(());
        }
        let result = self
            .run(ctx, msg, chat, mode, param.unwrap_or(0), limit, search)
            .await;
        self.running.lock().unwrap().remove(&marked);
        if let Err(e) = result {
            edit_html(ctx, msg, &format!("❌ {}", esc(&map_admin_err(&e)))).await;
        }
        Ok(())
    }
}

impl CleanMember {
    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        ctx: &Ctx,
        msg: &Message,
        chat: PeerRef,
        mode: i64,
        param: i64,
        limit: Option<usize>,
        search: bool,
    ) -> Result<(), String> {
        let marked = marked_of(chat.id);
        // 面板配置
        let cfg = read_json_file(&ctx.root, "assets/clean_member/clean_member_cache/panel_config.json");
        let _scan_batch = v_i64(cfg.get("scan_batch_size")).unwrap_or(200).clamp(50, 500);
        let remove_interval = v_i64(cfg.get("remove_interval_ms")).unwrap_or(1000).clamp(0, 10000) as u64;
        let unban_wait = v_i64(cfg.get("unban_wait_ms")).unwrap_or(2000).clamp(0, 15000) as u64;
        let flood_max = v_i64(cfg.get("flood_max_wait_sec")).unwrap_or(120).clamp(0, 600) as u64;
        // 管理员与权限
        let (admin_parts, _, _) = fetch_participants(ctx, chat, PartFilter::Admins, 0).await?;
        if admin_parts.is_empty() {
            return Err("无法获取管理员列表".into());
        }
        let admin_ids: HashSet<i64> = admin_parts.iter().filter_map(|p| p.user_id).collect();
        let self_part = admin_parts.iter().find(|p| p.user_id == Some(ctx.me_id));
        let Some(self_part) = self_part else {
            return Err("你不是该群管理员".into());
        };
        if !search && !(self_part.role == Role::Creator || self_part.admin_ban) {
            return Err("你没有封禁权限".into());
        }
        edit_html(ctx, msg, "⏳ 正在扫描成员…").await;
        let (parts, users, _) = fetch_participants(ctx, chat, PartFilter::Recent, 0).await?;
        let scanned = parts.len();
        let mut targets: Vec<(UInfo, String)> = Vec::new();
        let mut skipped_admin = 0usize;
        let mut skipped_err = 0usize;
        let mut seen: HashSet<i64> = HashSet::new();
        let mut last_progress = Instant::now();
        for (i, p) in parts.iter().enumerate() {
            if !search {
                if let Some(l) = limit {
                    if targets.len() >= l {
                        break;
                    }
                }
            }
            let Some(uid) = p.user_id else { continue };
            if !seen.insert(uid) {
                continue;
            }
            if admin_ids.contains(&uid) || uid == ctx.me_id {
                skipped_admin += 1;
                continue;
            }
            let Some(u) = users.get(&uid) else { continue };
            if last_progress.elapsed() > Duration::from_secs(2) {
                last_progress = Instant::now();
                edit_html(
                    ctx,
                    msg,
                    &format!("⏳ 扫描中 {}/{scanned}，已命中 {}…", i + 1, targets.len()),
                )
                .await;
            }
            let (last_text, offline_days) = last_online_text(&u.status);
            let hit = match mode {
                1 => offline_days.map(|d| d > param).unwrap_or(false),
                2 => {
                    let since = (now_s() - param * 86400) as i32;
                    match search_msgs(ctx, chat, Some(uid), since, 0, 0, 1).await {
                        Ok((_, c)) => c == 0,
                        Err(_) => {
                            skipped_err += 1;
                            false
                        }
                    }
                }
                3 => match search_msgs(ctx, chat, Some(uid), 0, 0, 0, 1).await {
                    Ok((_, c)) => (c as i64) < param,
                    Err(_) => {
                        skipped_err += 1;
                        false
                    }
                },
                4 => u.deleted,
                5 => true,
                _ => false,
            };
            if hit {
                targets.push((u.clone(), last_text));
                if search {
                    if let Some(l) = limit {
                        if targets.len() >= l {
                            break;
                        }
                    }
                }
            }
        }
        // CSV 报告
        let dir = ctx.root.join("assets/clean_member/clean_member_cache");
        let _ = std::fs::create_dir_all(&dir);
        let day = sh_date_str(now_s());
        let report_name = format!(
            "report_{marked}_{mode}_{day}_{}_{}.csv",
            now_ms(),
            rand_u64() % 100000
        );
        let mut csv = String::from("\u{feff}user_id,name,username,last_online\n");
        for (u, last) in &targets {
            csv.push_str(&format!(
                "{},{},{},{}\n",
                u.id,
                csv_cell(&u.name),
                csv_cell(u.username.as_deref().unwrap_or("")),
                csv_cell(last)
            ));
        }
        let _ = std::fs::write(dir.join(&report_name), &csv);
        if search {
            let mut text = format!(
                "🔍 预览完成：扫描 {scanned}，命中 {}，跳过管理员 {skipped_admin}，跳过错误 {skipped_err}\n报告：<code>{report_name}</code>",
                targets.len()
            );
            for (u, last) in targets.iter().take(15) {
                text.push_str(&format!(
                    "\n• {} (<code>{}</code>) 最后在线 {}",
                    esc(&u.name),
                    u.id,
                    esc(last)
                ));
            }
            if targets.len() > 15 {
                text.push_str(&format!("\n…等共 {} 人", targets.len()));
            }
            let param_text = if (1..=3).contains(&mode) {
                format!(" {param}")
            } else {
                String::new()
            };
            text.push_str(&format!(
                "\n执行清理：<code>.clean_member {mode}{param_text} chat:{marked}</code>"
            ));
            edit_long_html(ctx, msg, &text).await;
            return Ok(());
        }
        // 执行移除
        let (mut removed, mut failed) = (0usize, 0usize);
        let mut failed_list: Vec<(UInfo, String)> = Vec::new();
        let mut last_progress = Instant::now();
        for (i, (u, _)) in targets.iter().enumerate() {
            if last_progress.elapsed() > Duration::from_secs(2) {
                last_progress = Instant::now();
                edit_html(
                    ctx,
                    msg,
                    &format!(
                        "⏳ 移除中 {}/{}，成功 {removed}，失败 {failed}…",
                        i + 1,
                        targets.len()
                    ),
                )
                .await;
            }
            let uref = user_ref(u.id, u.access_hash);
            let mut attempt = 0;
            let r: Result<(), String> = loop {
                attempt += 1;
                let until = (now_s() + 60) as i32;
                match edit_banned(ctx, chat, uref, banned_rights(true, until)).await {
                    Ok(()) => {
                        sleep_ms(unban_wait + (rand_u64() % 1000)).await;
                        break edit_banned(ctx, chat, uref, empty_rights()).await;
                    }
                    Err(e) => {
                        let code = err_code(&e);
                        if code.contains("USER_NOT_PARTICIPANT") {
                            break Ok(());
                        }
                        if attempt <= 3 {
                            if let Some(w) = flood_wait_secs(&e) {
                                if w <= flood_max {
                                    sleep_ms((w + 1) * 1000).await;
                                    continue;
                                }
                            }
                        }
                        break Err(e);
                    }
                }
            };
            match r {
                Ok(()) => removed += 1,
                Err(e) => {
                    failed += 1;
                    failed_list.push((u.clone(), err_code(&e)));
                }
            }
            sleep_ms(remove_interval + (rand_u64() % 500)).await;
        }
        // 失败报告发收藏夹
        let mut fail_note = String::new();
        if !failed_list.is_empty() {
            let fail_name = format!("failed_{marked}_{}_{}.csv", now_ms(), rand_u64() % 100000);
            let mut fcsv = String::from("\u{feff}user_id,name,username,error\n");
            for (u, e) in &failed_list {
                fcsv.push_str(&format!(
                    "{},{},{},{}\n",
                    u.id,
                    csv_cell(&u.name),
                    csv_cell(u.username.as_deref().unwrap_or("")),
                    csv_cell(e)
                ));
            }
            let fpath = dir.join(&fail_name);
            let _ = std::fs::write(&fpath, &fcsv);
            match ctx.client.upload_file(&fpath).await {
                Ok(up) => {
                    let im = InputMessage::new()
                        .text(format!("clean_member 失败报告（{failed} 人）"))
                        .document(up)
                        .attribute(Attribute::FileName(fail_name.clone()));
                    match ctx.client.send_message(self_ref(), im).await {
                        Ok(_) => fail_note = format!("\n失败报告已发送到收藏夹：<code>{fail_name}</code>"),
                        Err(_) => {
                            fail_note = format!(
                                "\n失败报告附件发送失败，文件在 <code>assets/clean_member/clean_member_cache/{fail_name}</code>"
                            )
                        }
                    }
                }
                Err(_) => {
                    fail_note = format!(
                        "\n失败报告附件上传失败，文件在 <code>assets/clean_member/clean_member_cache/{fail_name}</code>"
                    )
                }
            }
        }
        let rate = if removed + failed > 0 {
            removed as f64 * 100.0 / (removed + failed) as f64
        } else {
            100.0
        };
        edit_html(
            ctx,
            msg,
            &format!(
                "✅ 清理完成：扫描 {scanned}，命中 {}，移除 {removed}，失败 {failed}，跳过管理员 {skipped_admin}，跳过错误 {skipped_err}，成功率 {rate:.1}%\n报告：<code>{report_name}</code>{fail_note}",
                targets.len()
            ),
        )
        .await;
        Ok(())
    }
}

// ============================================================ autodel
#[derive(Default)]
struct Autodel {
    cache: Mutex<Option<HashMap<String, i64>>>,
}

const AUTODEL_HELP: &str = "⏱️ <b>autodel 自动删除自己消息</b>\n\
• <code>.autodel &lt;时间&gt; [global]</code> 设置（本群或全局）\n\
• <code>.autodel list</code> 查看设置\n\
• <code>.autodel cancel [global]</code> 取消\n\
时间示例：30s / 5m / 2h / 1d / 30秒 / 5分钟 / 2小时 / 1天，最小 5 秒。";

fn parse_autodel_time(s: &str) -> Option<i64> {
    let s = s.trim().to_ascii_lowercase();
    let units: &[(&str, i64)] = &[
        ("seconds", 1), ("second", 1), ("secs", 1), ("sec", 1), ("s", 1), ("秒", 1),
        ("minutes", 60), ("minute", 60), ("mins", 60), ("min", 60), ("m", 60),
        ("分钟", 60), ("分", 60),
        ("hours", 3600), ("hour", 3600), ("hrs", 3600), ("hr", 3600), ("h", 3600),
        ("小时", 3600), ("时", 3600),
        ("days", 86400), ("day", 86400), ("d", 86400), ("天", 86400),
    ];
    for (unit, mult) in units {
        if let Some(num) = s.strip_suffix(unit) {
            if let Ok(n) = num.trim().parse::<i64>() {
                return Some(n * mult);
            }
        }
    }
    None
}

impl Autodel {
    async fn load(&self, ctx: &Ctx) -> HashMap<String, i64> {
        if let Some(c) = self.cache.lock().unwrap().clone() {
            return c;
        }
        let mut map = self.load_db(ctx).await.unwrap_or_else(|| {
            let v = ctx.store.get("assets/autodel/autodel.json");
            let settings = obj_of(v.get("settings"));
            settings
                .iter()
                .filter_map(|(k, val)| val.as_i64().map(|n| (k.clone(), n)))
                .collect()
        });
        if let Some(v) = map.remove("[object Object]") {
            map.insert("0".into(), v);
            self.persist(ctx, &map).await;
        }
        *self.cache.lock().unwrap() = Some(map.clone());
        map
    }
    async fn load_db(&self, ctx: &Ctx) -> Option<HashMap<String, i64>> {
        let db = ctx.root.join("assets/autodel/autodel.db");
        if !db.exists() {
            return None;
        }
        let script = "import sqlite3,sys,json\n\
            con=sqlite3.connect(sys.argv[1])\n\
            try:\n rows=con.execute('SELECT chat_id, seconds FROM autodel_settings').fetchall()\n\
            except Exception:\n rows=[]\n\
            print(json.dumps({str(k):int(v) for k,v in rows}))";
        let out = tokio::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(&db)
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let v: Value = serde_json::from_slice(&out.stdout).ok()?;
        let obj = obj_of(Some(&v));
        Some(
            obj.iter()
                .filter_map(|(k, val)| val.as_i64().map(|n| (k.clone(), n)))
                .collect(),
        )
    }
    async fn persist(&self, ctx: &Ctx, map: &HashMap<String, i64>) {
        let dir = ctx.root.join("assets/autodel");
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("autodel.db");
        let payload = serde_json::to_string(map).unwrap_or_else(|_| "{}".into());
        let script = "import sqlite3,sys,json\n\
            con=sqlite3.connect(sys.argv[1])\n\
            con.execute('CREATE TABLE IF NOT EXISTS autodel_settings(chat_id TEXT PRIMARY KEY, seconds INTEGER)')\n\
            data=json.loads(sys.argv[2])\n\
            con.execute('DELETE FROM autodel_settings')\n\
            con.executemany('INSERT INTO autodel_settings(chat_id,seconds) VALUES(?,?)', list(data.items()))\n\
            con.commit()";
        let ok = tokio::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(&db)
            .arg(&payload)
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            // 无 python3 时降级 Store JSON（不与原 SQLite 兼容，如实降级）
            let _ = ctx.store.set(
                "assets/autodel/autodel.json",
                json!({"settings": map}),
            );
        }
        *self.cache.lock().unwrap() = Some(map.clone());
    }
}

#[async_trait]
impl Plugin for Autodel {
    fn name(&self) -> &'static str { "autodel" }
    fn desc(&self) -> &'static str { "自动删除自己发送的消息" }
    fn help(&self) -> String { AUTODEL_HELP.to_string() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let _ = self.load(ctx).await;
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        let text = msg.text();
        if text.is_empty() || text.starts_with('.') || text.starts_with(',') {
            return Ok(());
        }
        let mine = msg.outgoing()
            || msg.sender_id().and_then(|p| p.bare_id()) == Some(ctx.me_id);
        if !mine {
            return Ok(());
        }
        let settings = self.load(ctx).await;
        let key = marked_of(msg.peer_id()).to_string();
        let secs = settings.get(&key).or_else(|| settings.get("0")).copied();
        if let Some(secs) = secs {
            if secs > 0 {
                let ctx2 = ctx.clone();
                let chat = peer_ref_of(msg).await;
                let id = msg.id();
                tokio::spawn(async move {
                    sleep_ms((secs as u64) * 1000).await;
                    if chat.id.kind() == PeerKind::Channel {
                        let _ = delete_msgs(&ctx2, chat, &[id]).await;
                    } else {
                        // 原版 revoke=false：仅删自己一侧
                        let _ = ctx2
                            .client
                            .invoke(&functions::messages::DeleteMessages {
                                revoke: false,
                                id: vec![id],
                            })
                            .await;
                    }
                });
            }
        }
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        let mut settings = self.load(ctx).await;
        let key = marked_of(msg.peer_id()).to_string();
        match toks.first().copied() {
            None | Some("help") => edit_html(ctx, msg, AUTODEL_HELP).await,
            Some("list") => {
                if settings.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 尚未设置自动删除").await;
                } else {
                    let mut lines = vec!["⏱️ <b>自动删除设置</b>".to_string()];
                    let mut items: Vec<(&String, &i64)> = settings.iter().collect();
                    items.sort();
                    for (k, v) in items {
                        let label = if k == "0" { "全局".to_string() } else { k.clone() };
                        lines.push(format!("• {}：{} 秒", esc(&label), v));
                    }
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                }
            }
            Some("cancel") => {
                let global = toks.get(1).copied() == Some("global");
                let k = if global { "0".to_string() } else { key };
                if settings.remove(&k).is_some() {
                    self.persist(ctx, &settings).await;
                    edit_html(
                        ctx,
                        msg,
                        if global { "✅ 已取消全局自动删除" } else { "✅ 已取消本群自动删除" },
                    )
                    .await;
                } else {
                    edit_html(ctx, msg, "ℹ️ 当前没有自动删除设置").await;
                }
            }
            Some(t) => {
                let global = toks.get(1).copied() == Some("global");
                match parse_autodel_time(t) {
                    Some(secs) if secs >= 5 => {
                        let k = if global { "0".to_string() } else { key };
                        settings.insert(k, secs);
                        self.persist(ctx, &settings).await;
                        edit_html(
                            ctx,
                            msg,
                            &format!(
                                "✅ 已设置{}自动删除：自己消息将在 {secs} 秒后删除",
                                if global { "全局" } else { "本群" }
                            ),
                        )
                        .await;
                    }
                    Some(_) => edit_html(ctx, msg, "❌ 时间最小 5 秒").await,
                    None => edit_html(ctx, msg, AUTODEL_HELP).await,
                }
            }
        }
        Ok(())
    }
}

// ============================================================ autodelcmd
#[derive(Default)]
struct AutodelCmd {
    started: AtomicBool,
}

const AUTODELCMD_HELP: &str = "🧹 <b>autodelcmd 命令消息自动删除</b>\n\
• <code>.autodelcmd status</code> 查看状态\n\
• <code>.autodelcmd on/off</code> 开关\n\
• <code>.autodelcmd list</code> 规则列表\n\
• <code>.autodelcmd add &lt;命令&gt; &lt;秒&gt; [参数...] [-r] [-e]</code> 添加规则（-r 连响应一起删，-e 精确匹配）\n\
• <code>.autodelcmd del &lt;ID&gt;</code> 删除规则\n\
• <code>.autodelcmd show &lt;命令&gt;</code> 查看某命令规则\n\
• <code>.autodelcmd reset confirm</code> 重置为默认规则并关闭";

#[derive(Clone)]
struct AdcRule {
    id: i64,
    command: String,
    delay: i64,
    parameters: Vec<String>,
    delete_response: bool,
    exact: bool,
    enabled: bool,
}

fn adc_default_rules() -> Vec<Value> {
    let mut rules = Vec::new();
    let mut id = 0;
    let mut push = |rules: &mut Vec<Value>, cmd: &str, delay: i64, params: &[&str], resp: bool| {
        id += 1;
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("command".into(), json!(cmd));
        m.insert("delay".into(), json!(delay));
        if !params.is_empty() {
            m.insert("parameters".into(), json!(params));
        }
        if resp {
            m.insert("deleteResponse".into(), json!(true));
        }
        rules.push(Value::Object(m));
    };
    for c in ["lang", "alias", "reload", "tpm"] {
        push(&mut rules, c, 10, &[], false);
    }
    push(&mut rules, "eat", 10, &["set"], false);
    push(&mut rules, "tpm", 120, &["s", "search", "ls", "i", "install"], false);
    for c in ["h", "help"] {
        push(&mut rules, c, 120, &[], true);
    }
    for c in ["dc", "ip", "ping", "pingdc", "sysinfo", "whois", "bf", "update", "trace", "service"] {
        push(&mut rules, c, 120, &[], false);
    }
    for c in ["s", "speedtest", "spt", "v"] {
        push(&mut rules, c, 120, &[], true);
    }
    rules
}

fn adc_rule_of(v: &Value) -> Option<AdcRule> {
    Some(AdcRule {
        id: v_i64(v.get("id")).unwrap_or(0),
        command: v_str(v.get("command"))?,
        delay: v_i64(v.get("delay")).unwrap_or(60).clamp(1, 86400),
        parameters: v
            .get("parameters")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default(),
        delete_response: v_bool(v.get("deleteResponse")).unwrap_or(false),
        exact: v_bool(v.get("exactMatch")).unwrap_or(false),
        enabled: v_bool(v.get("enabled")).unwrap_or(true),
    })
}

fn adc_rule_json(r: &AdcRule) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(r.id));
    m.insert("command".into(), json!(r.command));
    m.insert("delay".into(), json!(r.delay));
    if !r.parameters.is_empty() {
        m.insert("parameters".into(), json!(r.parameters));
    }
    if r.delete_response {
        m.insert("deleteResponse".into(), json!(true));
    }
    if r.exact {
        m.insert("exactMatch".into(), json!(true));
    }
    if !r.enabled {
        m.insert("enabled".into(), json!(false));
    }
    Value::Object(m)
}

impl AutodelCmd {
    fn load(&self, ctx: &Ctx) -> (bool, Vec<AdcRule>) {
        let v = read_json_file(&ctx.root, "assets/autodelcmd/config.json");
        let obj = obj_of(Some(&v));
        let enabled = v_bool(obj.get("enabled")).unwrap_or(false);
        let version = v_i64(obj.get("configVersion")).unwrap_or(0);
        let mut rules: Vec<AdcRule> = obj
            .get("customRules")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().filter_map(adc_rule_of).collect())
            .unwrap_or_default();
        let mut changed = false;
        if rules.is_empty() && version == 0 {
            rules = adc_default_rules().iter().filter_map(adc_rule_of).collect();
            changed = true;
        } else if version < 1 {
            // 迁移：补齐缺失默认规则
            let key = |r: &AdcRule| {
                format!(
                    "{}:{}:{}",
                    r.command,
                    r.parameters.join(","),
                    if r.exact { "exact" } else { "normal" }
                )
            };
            let existing: HashSet<String> = rules.iter().map(key).collect();
            for d in adc_default_rules().iter().filter_map(adc_rule_of) {
                if !existing.contains(&key(&d)) {
                    rules.push(d);
                }
            }
            changed = true;
        }
        // 补 ID
        let mut next = rules.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        for r in rules.iter_mut() {
            if r.id <= 0 {
                r.id = next;
                next += 1;
                changed = true;
            }
        }
        if changed {
            self.save(ctx, enabled, &rules);
        }
        (enabled, rules)
    }
    fn save(&self, ctx: &Ctx, enabled: bool, rules: &[AdcRule]) {
        let v = json!({
            "enabled": enabled,
            "customRules": rules.iter().map(adc_rule_json).collect::<Vec<_>>(),
            "configVersion": 1,
        });
        let _ = write_json_file(&ctx.root, "assets/autodelcmd/config.json", &v);
    }
    fn exit_records(&self, ctx: &Ctx) -> Vec<Value> {
        let v = read_json_file(&ctx.root, "temp/autodelcmd_exit_msgs.json");
        v.as_array().cloned().unwrap_or_default()
    }
    fn save_exit_records(&self, ctx: &Ctx, recs: &[Value]) {
        let _ = write_json_file(
            &ctx.root,
            "temp/autodelcmd_exit_msgs.json",
            &Value::Array(recs.to_vec()),
        );
    }
    fn add_exit_record(&self, ctx: &Ctx, cid: i64, mid: i32) {
        let mut recs = self.exit_records(ctx);
        let cutoff = now_ms() - 24 * 3600 * 1000;
        recs.retain(|r| v_i64(r.get("timestamp")).unwrap_or(0) > cutoff);
        recs.retain(|r| !(v_i64(r.get("cid")) == Some(cid) && v_i64(r.get("mid")) == Some(mid as i64)));
        recs.push(json!({"cid": cid, "mid": mid, "timestamp": now_ms()}));
        self.save_exit_records(ctx, &recs);
    }
    #[allow(dead_code)]
    fn remove_exit_record(&self, ctx: &Ctx, cid: i64, mid: i32) {
        let mut recs = self.exit_records(ctx);
        recs.retain(|r| !(v_i64(r.get("cid")) == Some(cid) && v_i64(r.get("mid")) == Some(mid as i64)));
        self.save_exit_records(ctx, &recs);
    }
}

#[async_trait]
impl Plugin for AutodelCmd {
    fn name(&self) -> &'static str { "autodelcmd" }
    fn desc(&self) -> &'static str { "自动删除命令消息（及响应）" }
    fn help(&self) -> String { AUTODELCMD_HELP.to_string() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let _ = self.load(ctx);
        let recs = self.exit_records(ctx);
        if !recs.is_empty() {
            self.save_exit_records(ctx, &[]);
            let ctx2 = ctx.clone();
            tokio::spawn(async move {
                sleep_ms(10_000).await;
                for r in &recs {
                    if let (Some(cid), Some(mid)) = (v_i64(r.get("cid")), v_i64(r.get("mid"))) {
                        if let Some(pref) = ref_from_marked(cid, None) {
                            let _ = delete_msgs(&ctx2, pref, &[mid as i32]).await;
                        }
                    }
                }
            });
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        // 注意：核心分发对已匹配的主人命令不调 on_message，本监听主要覆盖
        // 未被核心匹配的命令/别名；逻辑与原版一致，待核心放行后全量生效。
        let (enabled, rules) = self.load(ctx);
        if !enabled {
            return Ok(());
        }
        let saved = msg.peer_id().kind() == PeerKind::User
            && msg.peer_id().bare_id() == Some(ctx.me_id);
        if !msg.outgoing() && !saved {
            return Ok(());
        }
        let text = msg.text().trim().to_string();
        let mut rest: Option<&str> = None;
        for p in prefixes(&ctx.root) {
            if let Some(r) = text.strip_prefix(&p) {
                rest = Some(r);
                break;
            }
        }
        let Some(rest) = rest else { return Ok(()) };
        let mut parts = rest.split_whitespace();
        let Some(name_raw) = parts.next() else { return Ok(()) };
        let mut name = name_raw.to_ascii_lowercase();
        let params: Vec<String> = parts.map(|s| s.to_ascii_lowercase()).collect();
        // 别名解析（Rust 侧 alias.json）
        let alias_v = ctx.store.get("assets/alias/alias.json");
        if let Some(arr) = alias_v.get("aliases").and_then(|a| a.as_array()) {
            for a in arr {
                if v_str(a.get("original")).as_deref() == Some(name.as_str()) {
                    if let Some(fin) = v_str(a.get("final")) {
                        name = fin.to_ascii_lowercase();
                    }
                    break;
                }
            }
        }
        let active: Vec<&AdcRule> = rules
            .iter()
            .filter(|r| r.enabled && r.command.eq_ignore_ascii_case(&name))
            .collect();
        let rule = active
            .iter()
            .find(|r| {
                !r.parameters.is_empty()
                    && params
                        .first()
                        .map(|p| r.parameters.iter().any(|x| x.eq_ignore_ascii_case(p)))
                        .unwrap_or(false)
            })
            .or_else(|| {
                if params.is_empty() {
                    active.iter().find(|r| r.exact && r.parameters.is_empty())
                } else {
                    None
                }
            })
            .or_else(|| active.iter().find(|r| !r.exact && r.parameters.is_empty()));
        let Some(rule) = rule else { return Ok(()) };
        let delay = rule.delay.clamp(1, 86400) as u64;
        let delete_response = rule.delete_response;
        let chat = peer_ref_of(msg).await;
        let cid = marked_of(msg.peer_id());
        let mid = msg.id();
        self.add_exit_record(ctx, cid, mid);
        let ctx2 = ctx.clone();
        let this_exit = (cid, mid);
        tokio::spawn(async move {
            sleep_ms(delay * 1000).await;
            if delete_response {
                if let Ok(hist) = fetch_history(&ctx2, chat, 0, 100).await {
                    let mut resp: Vec<i32> = hist
                        .iter()
                        .filter(|m| {
                            if saved {
                                m.id > mid
                            } else {
                                m.out && m.id != mid
                            }
                        })
                        .map(|m| m.id)
                        .take(3)
                        .collect();
                    resp.sort();
                    let _ = delete_msgs(&ctx2, chat, &resp).await;
                }
            }
            let _ = delete_msgs(&ctx2, chat, &[mid]).await;
            // 清理 exit 记录
            let v = read_json_file(&ctx2.root, "temp/autodelcmd_exit_msgs.json");
            let mut recs = v.as_array().cloned().unwrap_or_default();
            recs.retain(|r| {
                !(v_i64(r.get("cid")) == Some(this_exit.0)
                    && v_i64(r.get("mid")) == Some(this_exit.1 as i64))
            });
            let _ = write_json_file(
                &ctx2.root,
                "temp/autodelcmd_exit_msgs.json",
                &Value::Array(recs),
            );
        });
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        let (enabled, mut rules) = self.load(ctx);
        match toks.first().copied() {
            Some("status") => {
                let active = rules.iter().filter(|r| r.enabled).count();
                edit_html(
                    ctx,
                    msg,
                    &format!(
                        "{} autodelcmd 当前{}，规则 {} 条（启用 {} 条）",
                        if enabled { "🟢" } else { "🔴" },
                        if enabled { "已开启" } else { "已关闭" },
                        rules.len(),
                        active
                    ),
                )
                .await;
            }
            Some("on") => {
                self.save(ctx, true, &rules);
                let active = rules.iter().filter(|r| r.enabled).count();
                let resp = rules.iter().filter(|r| r.enabled && r.delete_response).count();
                edit_html(
                    ctx,
                    msg,
                    &format!("✅ autodelcmd 已开启（启用 {active}/{} 条规则，其中连响应删除 {resp} 条）", rules.len()),
                )
                .await;
            }
            Some("off") => {
                self.save(ctx, false, &rules);
                edit_html(ctx, msg, "✅ autodelcmd 已关闭").await;
            }
            Some("list") => {
                let mut lines = vec![format!("🧹 <b>autodelcmd 规则</b>（共 {} 条）", rules.len())];
                for r in rules.iter().take(100) {
                    let mut icons = String::new();
                    if r.delete_response { icons.push_str(" 🔄"); }
                    if r.exact { icons.push_str(" 🎯"); }
                    if !r.enabled { icons.push_str(" ⏸️"); }
                    let params = if r.parameters.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", r.parameters.join(", "))
                    };
                    lines.push(format!(
                        "#{}. <code>.{}</code>{} {} 秒{}",
                        r.id,
                        esc(&r.command),
                        esc(&params),
                        r.delay,
                        icons
                    ));
                }
                if rules.len() > 100 {
                    lines.push(format!("…等共 {} 条", rules.len()));
                }
                edit_long_html(ctx, msg, &lines.join("\n")).await;
            }
            Some("add") => {
                // add <command> <delay> [params...] [-r|--response] [-e|--exact]
                let rest = &toks[1..];
                if rest.len() < 2 {
                    edit_html(ctx, msg, "❌ 用法：<code>.autodelcmd add &lt;命令&gt; &lt;秒&gt; [参数...] [-r] [-e]</code>").await;
                    return Ok(());
                }
                let command = rest[0].trim_start_matches('.').to_ascii_lowercase();
                let delay: i64 = match rest[1].parse() {
                    Ok(d) => d,
                    Err(_) => {
                        edit_html(ctx, msg, "❌ 延迟须为秒数").await;
                        return Ok(());
                    }
                };
                if !(1..=86400).contains(&delay) {
                    edit_html(ctx, msg, "❌ 延迟范围 1-86400 秒").await;
                    return Ok(());
                }
                let mut params: Vec<String> = Vec::new();
                let (mut resp, mut exact) = (false, false);
                for t in &rest[2..] {
                    match *t {
                        "-r" | "--response" => resp = true,
                        "-e" | "--exact" => exact = true,
                        _ => params.push(t.to_ascii_lowercase()),
                    }
                }
                if exact && !params.is_empty() {
                    edit_html(ctx, msg, "❌ 精确匹配不能与参数同时使用").await;
                    return Ok(());
                }
                if rules.len() >= 200 {
                    edit_html(ctx, msg, "❌ 最多 200 条规则").await;
                    return Ok(());
                }
                // 冲突检查
                for r in &rules {
                    if !r.command.eq_ignore_ascii_case(&command) {
                        continue;
                    }
                    if !params.is_empty() && !r.parameters.is_empty() {
                        let overlap = params
                            .iter()
                            .any(|p| r.parameters.iter().any(|x| x.eq_ignore_ascii_case(p)));
                        if overlap && (r.delay != delay || r.delete_response != resp) {
                            edit_html(
                                ctx,
                                msg,
                                &format!(
                                    "❌ 与规则 #{} 冲突（同命令同参数但延迟/响应设置不同），先 <code>.autodelcmd del {}</code>",
                                    r.id, r.id
                                ),
                            )
                            .await;
                            return Ok(());
                        }
                    }
                    if params.is_empty() && r.parameters.is_empty() && r.exact == exact
                        && (r.delay != delay || r.delete_response != resp) {
                            edit_html(
                                ctx,
                                msg,
                                &format!(
                                    "❌ 与规则 #{} 冲突（同命令同匹配模式但延迟/响应设置不同），先 <code>.autodelcmd del {}</code>",
                                    r.id, r.id
                                ),
                            )
                            .await;
                            return Ok(());
                        }
                }
                // 合并同命令/延迟/响应/精确且带参数的规则
                if !params.is_empty() {
                    if let Some(r) = rules.iter_mut().find(|r| {
                        r.command.eq_ignore_ascii_case(&command)
                            && r.delay == delay
                            && r.delete_response == resp
                            && r.exact == exact
                            && !r.parameters.is_empty()
                    }) {
                        for p in params {
                            if !r.parameters.contains(&p) {
                                r.parameters.push(p);
                            }
                        }
                        let id = r.id;
                        self.save(ctx, enabled, &rules);
                        edit_html(ctx, msg, &format!("✅ 已合并到规则 #{id}")).await;
                        return Ok(());
                    }
                }
                rules.retain(|r| {
                    !(r.command.eq_ignore_ascii_case(&command)
                        && r.delay == delay
                        && r.delete_response == resp
                        && r.exact == exact
                        && r.parameters == params)
                });
                let id = rules.iter().map(|r| r.id).max().unwrap_or(0) + 1;
                rules.push(AdcRule {
                    id,
                    command: command.clone(),
                    delay,
                    parameters: params,
                    delete_response: resp,
                    exact,
                    enabled: true,
                });
                self.save(ctx, enabled, &rules);
                edit_html(ctx, msg, &format!("✅ 已添加规则 #{id}：<code>.{command}</code> {delay} 秒后删除")).await;
            }
            Some("del") => {
                let id: Option<i64> = toks.get(1).and_then(|s| s.parse().ok());
                match id {
                    Some(id) if rules.iter().any(|r| r.id == id) => {
                        rules.retain(|r| r.id != id);
                        self.save(ctx, enabled, &rules);
                        edit_html(ctx, msg, &format!("✅ 已删除规则 #{id}")).await;
                    }
                    _ => edit_html(ctx, msg, "❌ 规则 ID 不存在").await,
                }
            }
            Some("show") => {
                let Some(name) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 用法：<code>.autodelcmd show &lt;命令&gt;</code>").await;
                    return Ok(());
                };
                let name = name.trim_start_matches('.');
                let matched: Vec<&AdcRule> = rules
                    .iter()
                    .filter(|r| r.command.eq_ignore_ascii_case(name))
                    .collect();
                if matched.is_empty() {
                    edit_html(ctx, msg, &format!("ℹ️ 命令 <code>.{}</code> 没有规则", esc(name))).await;
                } else {
                    let mut lines = vec![format!("🧹 <code>.{}</code> 的规则：", esc(name))];
                    for r in matched {
                        lines.push(format!(
                            "#{}. {} 秒{}{}{}",
                            r.id,
                            r.delay,
                            if r.parameters.is_empty() {
                                String::new()
                            } else {
                                format!(" 参数 [{}]", r.parameters.join(", "))
                            },
                            if r.delete_response { " 🔄" } else { "" },
                            if r.exact { " 🎯" } else { "" }
                        ));
                    }
                    edit_long_html(ctx, msg, &lines.join("\n")).await;
                }
            }
            Some("reset") => {
                if toks.get(1).copied() == Some("confirm") {
                    let rules = adc_default_rules()
                        .iter()
                        .filter_map(adc_rule_of)
                        .collect::<Vec<_>>();
                    self.save(ctx, false, &rules);
                    edit_html(ctx, msg, "✅ 已重置为默认规则并关闭 autodelcmd").await;
                } else {
                    edit_html(ctx, msg, "⚠️ 重置将恢复默认规则并关闭，确认请用 <code>.autodelcmd reset confirm</code>").await;
                }
            }
            _ => edit_html(ctx, msg, AUTODELCMD_HELP).await,
        }
        Ok(())
    }
}

// ============================================================ autorepeat
#[derive(Default)]
#[allow(clippy::type_complexity)]
struct Autorepeat {
    state: Mutex<HashMap<i64, Vec<(String, i64, i64)>>>, // group -> (text, sender, ts)
    started: AtomicBool,
}

const AUTOREPEAT_HELP: &str = "🔁 <b>autorepeat 自动复读</b>\n\
• <code>.autorepeat on [群]</code> 开启\n\
• <code>.autorepeat off [群]</code> 关闭\n\
• <code>.autorepeat allon/alloff</code> 全部群开关\n\
• <code>.autorepeat list [页码]</code> 已开启群列表\n\
• <code>.autorepeat set &lt;秒&gt; &lt;人数&gt;</code> 触发窗口与人数\n\
群可回复转发消息指定，或填群 ID / @用户名。";

impl Autorepeat {
    fn load(&self, ctx: &Ctx) -> Map<String, Value> {
        let v = ctx.store.get("assets/autorepeat/autorepeat.json");
        obj_of(Some(&v))
    }
    fn save(&self, ctx: &Ctx, obj: &Map<String, Value>) {
        let _ = ctx.store
            .set("assets/autorepeat/autorepeat.json", Value::Object(obj.clone()));
    }
    fn settings(&self, obj: &Map<String, Value>) -> (Vec<i64>, i64) {
        let cache = obj_of(obj.get("cache"));
        let groups: Vec<i64> = cache
            .get("autorepeat_settings")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
                    .collect()
            })
            .unwrap_or_default();
        let panel = obj_of(cache.get("panel_config"));
        let auto_del = v_i64(panel.get("message_auto_delete")).unwrap_or(0);
        (groups, auto_del)
    }
    fn write_groups(&self, ctx: &Ctx, groups: &[i64]) {
        let mut obj = self.load(ctx);
        let mut cache = obj_of(obj.get("cache"));
        if !cache.contains_key("panel_config") {
            // 旧版迁移：已有数据无 panel 配置时默认 30
            let legacy = cache.contains_key("autorepeat_settings") || obj.contains_key("daily_history");
            cache.insert(
                "panel_config".into(),
                json!({"message_auto_delete": if legacy { 30 } else { 0 }}),
            );
        }
        cache.insert("autorepeat_settings".into(), json!(groups));
        obj.insert("cache".into(), Value::Object(cache));
        self.save(ctx, &obj);
    }
    fn trigger_cfg(&self, obj: &Map<String, Value>) -> (i64, usize) {
        let t = obj_of(obj.get("trigger_config"));
        (
            v_i64(t.get("timeWindow")).unwrap_or(300),
            v_i64(t.get("minUsers")).unwrap_or(5).max(1) as usize,
        )
    }
    async fn resolve_group(&self, ctx: &Ctx, msg: &Message, tok: Option<&str>) -> Result<PeerRef, String> {
        let chat = if let Some(t) = tok {
            if let Ok(n) = t.parse::<i64>() {
                if n < 0 {
                    ref_from_marked(n, None).ok_or("无效的群 ID")?
                } else {
                    return Err("群 ID 应为负数".into());
                }
            } else {
                resolve_target(ctx, t).await?
            }
        } else if let Ok(Some(r)) = msg.get_reply().await {
            // 回复转发消息指定群
            let fwd_peer = raw_msg(&r).and_then(|m| match &m.fwd_from {
                Some(enums::MessageFwdHeader::Header(h)) => h
                    .from_id
                    .as_ref()
                    .map(PeerId::from),
                _ => None,
            });
            match fwd_peer {
                Some(pid) if pid.kind() != PeerKind::User => pid.to_ambient_ref(),
                _ => peer_ref_of(msg).await,
            }
        } else {
            peer_ref_of(msg).await
        };
        if chat.id.kind() == PeerKind::User {
            return Err("目标不是群组".into());
        }
        if chat.id.kind() == PeerKind::Channel {
            if let Ok(c) = fetch_chat_info(ctx, chat).await {
                if !c.megagroup {
                    return Err("目标是广播频道，不是群组".into());
                }
            }
        }
        Ok(chat)
    }
}

#[async_trait]
impl Plugin for Autorepeat {
    fn name(&self) -> &'static str { "autorepeat" }
    fn desc(&self) -> &'static str { "群内多人复读时自动跟读一次" }
    fn help(&self) -> String { AUTOREPEAT_HELP.to_string() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let ctx2 = ctx.clone();
        // 清理任务：每分钟清理过期近期消息（状态在插件实例内，此处仅做日切检查落盘）
        tokio::spawn(async move {
            loop {
                sleep_ms(60_000).await;
                let v = ctx2.store.get("assets/autorepeat/autorepeat.json");
                let mut obj = obj_of(Some(&v));
                let today = sh_date_str(now_s());
                if v_str(obj.get("last_day_check")).as_deref() != Some(today.as_str()) {
                    obj.insert("daily_history".into(), json!({}));
                    obj.insert("last_day_check".into(), json!(today));
                    let _ = ctx2.store
                        .set("assets/autorepeat/autorepeat.json", Value::Object(obj));
                }
            }
        });
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if msg.outgoing() {
            return Ok(());
        }
        let date = msg_date(msg) as i64;
        if date > 0 && now_s() - date > 60 {
            return Ok(());
        }
        let text = msg.text().to_string();
        if text.trim().is_empty() {
            return Ok(());
        }
        let Some(sender) = msg.sender_id() else { return Ok(()) };
        if sender.kind() != PeerKind::User {
            return Ok(());
        }
        let sender_id = sender.bare_id_unchecked();
        if sender_id == ctx.me_id {
            return Ok(());
        }
        // bot 检查
        if let Some(Peer::User(u)) = msg.sender() {
            if u.is_bot() {
                return Ok(());
            }
        }
        let group = marked_of(msg.peer_id());
        let obj = self.load(ctx);
        let (groups, _) = self.settings(&obj);
        if !groups.contains(&group) {
            return Ok(());
        }
        let (window, min_users) = self.trigger_cfg(&obj);
        let now = now_s();
        let distinct = {
            let mut state = self.state.lock().unwrap();
            let entry = state.entry(group).or_default();
            entry.retain(|(_, _, ts)| now - ts <= window);
            entry.push((text.clone(), sender_id, now));
            let senders: HashSet<i64> = entry
                .iter()
                .filter(|(t, _, _)| t == &text)
                .map(|(_, s, _)| *s)
                .collect();
            senders.len()
        };
        if distinct < min_users {
            return Ok(());
        }
        // 每日去重
        let today = sh_date_str(now);
        let mut obj = self.load(ctx);
        if v_str(obj.get("last_day_check")).as_deref() != Some(today.as_str()) {
            obj.insert("daily_history".into(), json!({}));
            obj.insert("last_day_check".into(), json!(today));
        }
        let content_key = if text.chars().count() <= 50 {
            text.clone()
        } else {
            format!("{}{}", text.chars().take(50).collect::<String>(), text.chars().count())
        };
        let mut history = obj_of(obj.get("daily_history"));
        let gkey = group.to_string();
        let mut keys: Vec<String> = history
            .get(&gkey)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        if keys.contains(&content_key) {
            self.save(ctx, &obj);
            return Ok(());
        }
        keys.push(content_key);
        history.insert(gkey, json!(keys));
        obj.insert("daily_history".into(), Value::Object(history));
        self.save(ctx, &obj);
        // 发送复读（失败不回滚标记，与原版一致）
        let chat = peer_ref_of(msg).await;
        let _ = ctx.client.send_message(chat, text).await;
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        let obj = self.load(ctx);
        let (mut groups, auto_del) = self.settings(&obj);
        let chat = peer_ref_of(msg).await;
        let finish = |ctx: &Ctx, secs: u64| {
            if secs > 0 {
                spawn_auto_delete(ctx.clone(), chat, msg.id(), secs);
            }
        };
        match toks.first().copied() {
            None => {
                if chat.id.kind() != PeerKind::User {
                    let marked = marked_of(chat.id);
                    let on = groups.contains(&marked);
                    edit_html(
                        ctx,
                        msg,
                        &format!("🔁 本群自动复读当前{}", if on { "已开启" } else { "未开启" }),
                    )
                    .await;
                } else {
                    edit_html(ctx, msg, AUTOREPEAT_HELP).await;
                }
            }
            Some("help") => edit_html(ctx, msg, AUTOREPEAT_HELP).await,
            Some("on") | Some("off") => {
                let on = toks[0] == "on";
                match self.resolve_group(ctx, msg, toks.get(1).copied()).await {
                    Ok(g) => {
                        let marked = marked_of(g.id);
                        if on {
                            if !groups.contains(&marked) {
                                groups.push(marked);
                            }
                        } else {
                            groups.retain(|x| *x != marked);
                        }
                        self.write_groups(ctx, &groups);
                        edit_html(
                            ctx,
                            msg,
                            &format!(
                                "✅ 已{}群 <code>{marked}</code> 的自动复读",
                                if on { "开启" } else { "关闭" }
                            ),
                        )
                        .await;
                        finish(ctx, 3);
                    }
                    Err(e) => edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await,
                }
            }
            Some("allon") => {
                edit_html(ctx, msg, "⏳ 正在扫描全部群…").await;
                let dlgs = fetch_all_dialogs(ctx).await;
                let mut added = 0usize;
                for d in &dlgs {
                    let is_group = d.kind == PeerKind::Chat
                        || (d.kind == PeerKind::Channel && d.megagroup);
                    if is_group && !groups.contains(&d.marked) {
                        groups.push(d.marked);
                        added += 1;
                    }
                }
                self.write_groups(ctx, &groups);
                edit_html(
                    ctx,
                    msg,
                    &format!("✅ 已开启全部群自动复读（新增 {added} 个，共 {} 个）", groups.len()),
                )
                .await;
            }
            Some("alloff") => {
                let n = groups.len();
                groups.clear();
                self.write_groups(ctx, &groups);
                edit_html(ctx, msg, &format!("✅ 已关闭全部群自动复读（共 {n} 个）")).await;
                finish(ctx, if auto_del > 0 { auto_del as u64 } else { 3 });
            }
            Some("list") => {
                let page: usize = toks.get(1).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
                let total_pages = groups.len().div_ceil(20).max(1);
                let page = page.min(total_pages);
                let dlgs = fetch_all_dialogs(ctx).await;
                let titles: HashMap<i64, String> =
                    dlgs.iter().map(|d| (d.marked, d.title.clone())).collect();
                let mut lines = vec![format!(
                    "🔁 已开启自动复读的群（第 {page}/{total_pages} 页，共 {} 个）",
                    groups.len()
                )];
                for (i, g) in groups.iter().enumerate().skip((page - 1) * 20).take(20) {
                    let title = titles.get(g).cloned().unwrap_or_else(|| g.to_string());
                    lines.push(format!("{}. {} (<code>{g}</code>)", i + 1, esc(&title)));
                }
                if groups.is_empty() {
                    lines.push("（空）".into());
                }
                edit_long_html(ctx, msg, &lines.join("\n")).await;
            }
            Some("set") => {
                let secs: Option<i64> = toks.get(1).and_then(|s| s.parse().ok());
                let users: Option<i64> = toks.get(2).and_then(|s| s.parse().ok());
                match (secs, users) {
                    (Some(s), Some(u)) if s > 0 && u > 0 => {
                        let mut obj = self.load(ctx);
                        obj.insert(
                            "trigger_config".into(),
                            json!({"timeWindow": s, "minUsers": u}),
                        );
                        self.save(ctx, &obj);
                        edit_html(ctx, msg, &format!("✅ 触发条件已设置：{s} 秒内 {u} 人复读")).await;
                    }
                    _ => {
                        edit_html(ctx, msg, "❌ 用法：<code>.autorepeat set &lt;秒&gt; &lt;人数&gt;</code>")
                            .await
                    }
                }
            }
            _ => edit_html(ctx, msg, AUTOREPEAT_HELP).await,
        }
        Ok(())
    }
}

// ============================================================ acron
#[derive(Default)]
#[allow(dead_code)]
struct Acron {
    started: AtomicBool,
    last_fired: Mutex<HashMap<String, i64>>,
}

const ACRON_HELP: &str = "⏰ <b>acron 定时任务</b>（cron 为 6 段：秒 分 时 日 月 周）\n\
• <code>.acron list [all] [类型]</code> / <code>.acron la</code> 任务列表\n\
• <code>.acron send &lt;cron&gt; &lt;目标&gt; [备注]</code> 回复文本消息创建定时发送\n\
• <code>.acron cmd &lt;cron&gt; &lt;目标&gt; [备注]</code> 换行后写命令\n\
• <code>.acron copy/forward &lt;cron&gt; &lt;目标&gt; [备注]</code> 回复源消息\n\
• <code>.acron del &lt;cron&gt; &lt;目标&gt; &lt;消息ID&gt; [备注]</code>\n\
• <code>.acron del_re &lt;cron&gt; &lt;目标&gt; &lt;条数&gt; &lt;正则&gt; [备注]</code>\n\
• <code>.acron pin &lt;cron&gt; &lt;目标&gt; &lt;消息ID&gt; &lt;通知0/1&gt; &lt;单侧0/1&gt; [备注]</code>\n\
• <code>.acron unpin &lt;cron&gt; &lt;目标&gt; &lt;消息ID&gt; [备注]</code>\n\
• <code>.acron rm/disable/enable &lt;ID&gt;</code>\n\
目标可为 ID / @用户名 / me，可用 <code>目标|回复ID</code> 指定回复。";

struct CronExpr {
    sec: Vec<bool>,
    min: Vec<bool>,
    hour: Vec<bool>,
    dom: Vec<bool>,
    month: Vec<bool>,
    dow: Vec<bool>,
    dom_restricted: bool,
    dow_restricted: bool,
}

fn parse_cron_field(field: &str, lo: i64, hi: i64, names: &[&str]) -> Result<Vec<bool>, String> {
    let mut out = vec![false; (hi + 1) as usize];
    let val = |s: &str| -> Result<i64, String> {
        if let Ok(n) = s.parse::<i64>() {
            return Ok(n);
        }
        let up = s.to_ascii_uppercase();
        for (i, name) in names.iter().enumerate() {
            if *name == up {
                return Ok(lo + i as i64);
            }
        }
        Err(format!("cron 字段无效：{s}"))
    };
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<i64>().map_err(|_| "cron 步长无效".to_string())?),
            None => (part, 1),
        };
        if step <= 0 {
            return Err("cron 步长须大于 0".into());
        }
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((x, y)) = range.split_once('-') {
            (val(x)?, val(y)?)
        } else {
            let v = val(range)?;
            (v, v)
        };
        if a < lo || b > hi || a > b {
            return Err(format!("cron 取值超出范围：{part}"));
        }
        let mut i = a;
        while i <= b {
            out[i as usize] = true;
            i += step;
        }
    }
    Ok(out)
}

fn parse_cron(expr: &str) -> Result<CronExpr, String> {
    let f: Vec<&str> = expr.split_whitespace().collect();
    if f.len() != 6 {
        return Err("cron 须为 6 段：秒 分 时 日 月 周".into());
    }
    let months = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
    let dows = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    let mut dow = parse_cron_field(f[5], 0, 7, &dows)?;
    if dow.len() > 7 && dow[7] {
        dow[0] = true;
    }
    Ok(CronExpr {
        sec: parse_cron_field(f[0], 0, 59, &[])?,
        min: parse_cron_field(f[1], 0, 59, &[])?,
        hour: parse_cron_field(f[2], 0, 23, &[])?,
        dom: parse_cron_field(f[3], 1, 31, &[])?,
        month: parse_cron_field(f[4], 1, 12, &months)?,
        dow,
        dom_restricted: f[3] != "*",
        dow_restricted: f[5] != "*",
    })
}

fn parts_offset(ts_s: i64, offset: i64) -> (i32, u32, u32, u32, u32, u32, u32) {
    use chrono::{Datelike, Timelike};
    let d = chrono::DateTime::from_timestamp(ts_s + offset, 0)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).unwrap());
    (
        d.year(),
        d.month(),
        d.day(),
        d.hour(),
        d.minute(),
        d.second(),
        d.weekday().num_days_from_sunday(),
    )
}

impl CronExpr {
    fn day_match(&self, dom: u32, dow: u32) -> bool {
        let d = self.dom.get(dom as usize).copied().unwrap_or(false);
        let w = self.dow.get(dow as usize).copied().unwrap_or(false);
        match (self.dom_restricted, self.dow_restricted) {
            (true, true) => d || w,
            (true, false) => d,
            (false, true) => w,
            (false, false) => true,
        }
    }
    fn matches(&self, ts: i64, offset: i64) -> bool {
        let (_, mo, d, h, mi, s, wd) = parts_offset(ts, offset);
        self.sec[s as usize]
            && self.min[mi as usize]
            && self.hour[h as usize]
            && self.month[mo as usize]
            && self.day_match(d, wd)
    }
    fn next_run(&self, from: i64, offset: i64) -> Option<i64> {
        let mut t = from + 1;
        let limit = from + 400 * 86400;
        while t <= limit {
            let (_, mo, d, h, mi, s, wd) = parts_offset(t, offset);
            if self.month[mo as usize]
                && self.day_match(d, wd)
                && self.hour[h as usize]
                && self.min[mi as usize]
            {
                for cand in s..60 {
                    if self.sec[cand as usize] {
                        return Some(t - s as i64 + cand as i64);
                    }
                }
            }
            t += 60 - s as i64;
        }
        None
    }
}

fn tz_offset(name: &str) -> i64 {
    // 无 chrono-tz：常用时区精确/固定偏移近似（夏令时不精确）
    match name {
        "Asia/Shanghai" | "Asia/Singapore" | "Asia/Chongqing" => 8 * 3600,
        "Asia/Tokyo" => 9 * 3600,
        "UTC" | "Etc/UTC" | "Europe/London" => 0,
        "America/New_York" => -5 * 3600,
        "America/Los_Angeles" => -8 * 3600,
        "Europe/Berlin" | "Europe/Paris" => 3600,
        "Australia/Sydney" => 10 * 3600,
        "Pacific/Auckland" => 12 * 3600,
        _ => 8 * 3600,
    }
}

fn entity_to_json(e: &enums::MessageEntity) -> Option<Value> {
    let (ty, offset, length, extra): (&str, i32, i32, Option<(&str, Value)>) = match e {
        enums::MessageEntity::Bold(t) => ("bold", t.offset, t.length, None),
        enums::MessageEntity::Italic(t) => ("italic", t.offset, t.length, None),
        enums::MessageEntity::Underline(t) => ("underline", t.offset, t.length, None),
        enums::MessageEntity::Strike(t) => ("strike", t.offset, t.length, None),
        enums::MessageEntity::Code(t) => ("code", t.offset, t.length, None),
        enums::MessageEntity::Pre(t) => (
            "pre",
            t.offset,
            t.length,
            Some(("language", json!(t.language))),
        ),
        enums::MessageEntity::Blockquote(t) => (
            "blockquote",
            t.offset,
            t.length,
            Some(("collapsed", json!(t.collapsed))),
        ),
        enums::MessageEntity::Spoiler(t) => ("spoiler", t.offset, t.length, None),
        enums::MessageEntity::TextUrl(t) => (
            "textUrl",
            t.offset,
            t.length,
            Some(("url", json!(t.url))),
        ),
        enums::MessageEntity::MentionName(t) => (
            "mentionName",
            t.offset,
            t.length,
            Some(("userId", json!(t.user_id))),
        ),
        _ => return None,
    };
    let mut m = Map::new();
    m.insert("type".into(), json!(ty));
    m.insert("offset".into(), json!(offset));
    m.insert("length".into(), json!(length));
    if let Some((k, v)) = extra {
        m.insert(k.into(), v);
    }
    Some(Value::Object(m))
}

fn json_to_entity(v: &Value) -> Option<enums::MessageEntity> {
    let offset = v_i64(v.get("offset"))? as i32;
    let length = v_i64(v.get("length"))? as i32;
    let ty = v_str(v.get("type"))
        .or_else(|| v_str(v.get("className")))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let e: enums::MessageEntity = if ty.contains("bold") {
        types::MessageEntityBold { offset, length }.into()
    } else if ty.contains("italic") {
        types::MessageEntityItalic { offset, length }.into()
    } else if ty.contains("underline") {
        types::MessageEntityUnderline { offset, length }.into()
    } else if ty.contains("strike") {
        types::MessageEntityStrike { offset, length }.into()
    } else if ty.contains("pre") {
        types::MessageEntityPre {
            offset,
            length,
            language: v_str(v.get("language")).unwrap_or_default(),
        }
        .into()
    } else if ty.contains("code") {
        types::MessageEntityCode { offset, length }.into()
    } else if ty.contains("blockquote") {
        types::MessageEntityBlockquote {
            collapsed: v_bool(v.get("collapsed")).unwrap_or(false),
            offset,
            length,
        }
        .into()
    } else if ty.contains("spoiler") {
        types::MessageEntitySpoiler { offset, length }.into()
    } else if ty.contains("texturl") || ty.contains("text_url") {
        types::MessageEntityTextUrl {
            offset,
            length,
            url: v_str(v.get("url"))?,
        }
        .into()
    } else if ty.contains("mentionname") || ty.contains("mention_name") {
        let uid = v_i64(v.get("userId")).or_else(|| {
            v.get("userId")
                .and_then(|u| v_i64(u.get("userId")).or_else(|| u.as_str().and_then(|s| s.parse().ok())))
        })?;
        types::InputMessageEntityMentionName {
            offset,
            length,
            user_id: types::InputUser { user_id: uid, access_hash: 0 }.into(),
        }
        .into()
    } else {
        return None;
    };
    Some(e)
}

impl Acron {
    fn load(&self, ctx: &Ctx) -> (String, Vec<Value>) {
        let v = ctx.store.get("assets/acron/acron_config.json");
        let seq = v_str(v.get("seq")).unwrap_or_else(|| "0".into());
        let tasks = v
            .get("tasks")
            .and_then(|t| t.as_array().cloned())
            .unwrap_or_default();
        (seq, tasks)
    }
    fn save(&self, ctx: &Ctx, seq: &str, tasks: &[Value]) {
        let _ = ctx.store.set(
            "assets/acron/acron_config.json",
            json!({"seq": seq, "tasks": tasks}),
        );
    }
    fn panel(&self, ctx: &Ctx) -> (String, i64) {
        let v = ctx.store.get("assets/acron/config.json");
        (
            v_str(v.get("timezone")).unwrap_or_else(|| "Asia/Shanghai".into()),
            v_i64(v.get("maxRetries")).unwrap_or(0).clamp(0, 10),
        )
    }
    async fn execute(&self, ctx: &Ctx, task: &Value) -> Result<String, String> {
        let ty = v_str(task.get("type")).unwrap_or_default();
        let chat_input = v_str(task.get("chatId"))
            .or_else(|| v_str(task.get("chat")))
            .ok_or("任务缺少目标")?;
        let chat = resolve_target(ctx, &chat_input).await?;
        let reply_to = v_i64(task.get("replyTo")).map(|v| v as i32);
        match ty.as_str() {
            "send" => {
                let text = v_str(task.get("message")).unwrap_or_default();
                let entities: Vec<enums::MessageEntity> = task
                    .get("entities")
                    .and_then(|e| e.as_array())
                    .map(|a| a.iter().filter_map(json_to_entity).collect())
                    .unwrap_or_default();
                let mut im = InputMessage::new().text(text).fmt_entities(entities);
                if let Some(r) = reply_to {
                    im = im.reply_to(Some(r));
                }
                ctx.client
                    .send_message(chat, im)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok("已发送".into())
            }
            "cmd" => {
                // 发送命令消息，靠核心收到自己消息时分发（无直接分发接口）
                let text = v_str(task.get("message")).unwrap_or_default();
                let mut im = InputMessage::new().text(text);
                if let Some(r) = reply_to {
                    im = im.reply_to(Some(r));
                }
                ctx.client
                    .send_message(chat, im)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok("已发送命令消息".into())
            }
            "copy" => {
                let from = v_str(task.get("fromChatId")).ok_or("缺少源聊天")?;
                let from_chat = resolve_target(ctx, &from).await?;
                let msg_id = v_i64(task.get("fromMsgId")).ok_or("缺少源消息 ID")? as i32;
                let msgs = ctx
                    .client
                    .get_messages_by_id(from_chat, &[msg_id])
                    .await
                    .map_err(|e| e.to_string())?;
                let src = msgs
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or("源消息不存在")?;
                let raw = raw_msg_of(&src.raw);
                let text = src.text().to_string();
                let entities = raw
                    .as_ref()
                    .and_then(|r| r.entities.clone())
                    .unwrap_or_default();
                if src.media().is_some() {
                    let dir = ctx.root.join("temp/acron");
                    let _ = std::fs::create_dir_all(&dir);
                    let path = dir.join(format!("copy_{}_{}", now_ms(), rand_u64() % 100000));
                    let ok = src.download_media(&path).await.unwrap_or(false);
                    if !ok {
                        return Err("下载源媒体失败".into());
                    }
                    let up = ctx
                        .client
                        .upload_file(&path)
                        .await
                        .map_err(|e| e.to_string())?;
                    let mut im = InputMessage::new()
                        .text(text)
                        .fmt_entities(entities)
                        .document(up);
                    if let Some(r) = reply_to {
                        im = im.reply_to(Some(r));
                    }
                    let r = ctx.client.send_message(chat, im).await;
                    let _ = std::fs::remove_file(&path);
                    r.map_err(|e| e.to_string())?;
                    Ok("已复制发送（含媒体）".into())
                } else {
                    let mut im = InputMessage::new().text(text).fmt_entities(entities);
                    if let Some(r) = reply_to {
                        im = im.reply_to(Some(r));
                    }
                    ctx.client
                        .send_message(chat, im)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok("已复制发送".into())
                }
            }
            "forward" => {
                let from = v_str(task.get("fromChatId")).ok_or("缺少源聊天")?;
                let from_chat = resolve_target(ctx, &from).await?;
                let msg_id = v_i64(task.get("fromMsgId")).ok_or("缺少源消息 ID")? as i32;
                ctx.client
                    .invoke(&functions::messages::ForwardMessages {
                        silent: false,
                        background: false,
                        with_my_score: false,
                        drop_author: false,
                        drop_media_captions: false,
                        from_peer: from_chat.into(),
                        id: vec![msg_id],
                        random_id: vec![rand_u64() as i64],
                        to_peer: chat.into(),
                        top_msg_id: reply_to,
                        reply_to: None,
                        schedule_date: None,
                        schedule_repeat_period: None,
                        send_as: None,
                        noforwards: false,
                        quick_reply_shortcut: None,
                        allow_paid_floodskip: false,
                        effect: None,
                        video_timestamp: None,
                        allow_paid_stars: None,
                        suggested_post: None,
                        from_ephemeral: false,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                Ok("已转发".into())
            }
            "del" => {
                let msg_id = v_i64(task.get("msgId")).ok_or("缺少消息 ID")? as i32;
                delete_msgs(ctx, chat, &[msg_id]).await?;
                Ok("已删除".into())
            }
            "del_re" => {
                let limit = v_i64(task.get("limit")).unwrap_or(100).clamp(1, 1000) as i32;
                let pattern = v_str(task.get("regex")).unwrap_or_default();
                let re = compile_user_regex(&pattern)?;
                let hist = fetch_history(ctx, chat, 0, limit).await?;
                let ids: Vec<i32> = hist
                    .iter()
                    .filter(|m| re.is_match(&m.text))
                    .map(|m| m.id)
                    .collect();
                let n = ids.len();
                if n > 0 {
                    delete_msgs(ctx, chat, &ids).await?;
                }
                Ok(format!("已删除 {n} 条匹配消息"))
            }
            "pin" => {
                let msg_id = v_i64(task.get("msgId")).ok_or("缺少消息 ID")? as i32;
                let notify = v_bool(task.get("notify")).unwrap_or(false);
                let pm_one = v_bool(task.get("pmOneSide")).unwrap_or(false);
                ctx.client
                    .invoke(&functions::messages::UpdatePinnedMessage {
                        silent: !notify,
                        unpin: false,
                        pm_oneside: pm_one,
                        peer: chat.into(),
                        id: msg_id,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                Ok("已置顶".into())
            }
            "unpin" => {
                let msg_id = v_i64(task.get("msgId")).ok_or("缺少消息 ID")? as i32;
                ctx.client
                    .invoke(&functions::messages::UpdatePinnedMessage {
                        silent: true,
                        unpin: true,
                        pm_oneside: false,
                        peer: chat.into(),
                        id: msg_id,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                Ok("已取消置顶".into())
            }
            _ => Err(format!("未知任务类型 {ty}")),
        }
    }
    async fn run_task(&self, ctx: &Ctx, task: Value) {
        let (_, max_retries) = self.panel(ctx);
        let mut attempt = 0i64;
        let result = loop {
            match self.execute(ctx, &task).await {
                Ok(r) => break Ok(r),
                Err(e) => {
                    if attempt < max_retries {
                        sleep_ms((5 * (attempt + 1) * 1000) as u64).await;
                        attempt += 1;
                        continue;
                    }
                    break Err(e);
                }
            }
        };
        let id = v_str(task.get("id")).unwrap_or_default();
        let (seq, mut tasks) = self.load(ctx);
        for t in tasks.iter_mut() {
            if v_str(t.get("id")).as_deref() == Some(id.as_str()) {
                if let Some(obj) = t.as_object_mut() {
                    obj.insert("lastRunAt".into(), json!(now_ms().to_string()));
                    match &result {
                        Ok(r) => {
                            obj.insert("lastResult".into(), json!(r));
                            obj.remove("lastError");
                        }
                        Err(e) => {
                            obj.insert("lastError".into(), json!(err_code(e)));
                        }
                    }
                }
            }
        }
        self.save(ctx, &seq, &tasks);
    }
}

fn compile_user_regex(pattern: &str) -> Result<regex::Regex, String> {
    let (pat, flags) = if pattern.starts_with('/') {
        match pattern.rfind('/') {
            Some(end) if end > 0 => (&pattern[1..end], &pattern[end + 1..]),
            _ => (pattern, ""),
        }
    } else {
        (pattern, "")
    };
    let mut inline = String::new();
    for f in flags.chars() {
        match f {
            'i' | 'm' | 's' | 'x' => inline.push(f),
            _ => {}
        }
    }
    let full = if inline.is_empty() {
        pat.to_string()
    } else {
        format!("(?{inline}){pat}")
    };
    regex::Regex::new(&full).map_err(|e| format!("正则无效：{e}"))
}

fn acron_type_label(ty: &str) -> &'static str {
    match ty {
        "send" => "发送",
        "cmd" => "命令",
        "copy" => "复制",
        "forward" => "转发",
        "del" => "删除",
        "del_re" => "正则删除",
        "pin" => "置顶",
        "unpin" => "取消置顶",
        _ => "未知",
    }
}

#[async_trait]
impl Plugin for Acron {
    fn name(&self) -> &'static str { "acron" }
    fn desc(&self) -> &'static str { "cron 定时任务" }
    fn help(&self) -> String { ACRON_HELP.to_string() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let ctx2 = ctx.clone();
        // 调度循环需要访问 last_fired：用独立静态表避免借用问题
        tokio::spawn(async move {
            let mut fired: HashMap<String, i64> = HashMap::new();
            loop {
                sleep_ms(1000).await;
                let v = ctx2.store.get("assets/acron/acron_config.json");
                let tasks = v
                    .get("tasks")
                    .and_then(|t| t.as_array().cloned())
                    .unwrap_or_default();
                if tasks.is_empty() {
                    continue;
                }
                let panel = ctx2.store.get("assets/acron/config.json");
                let tz = v_str(panel.get("timezone")).unwrap_or_else(|| "Asia/Shanghai".into());
                let offset = tz_offset(&tz);
                let now = now_s();
                for task in tasks {
                    if v_bool(task.get("disabled")).unwrap_or(false) {
                        continue;
                    }
                    let Some(cron_s) = v_str(task.get("cron")) else { continue };
                    let Ok(expr) = parse_cron(&cron_s) else { continue };
                    if !expr.matches(now, offset) {
                        continue;
                    }
                    let id = v_str(task.get("id")).unwrap_or_default();
                    if fired.get(&id) == Some(&now) {
                        continue;
                    }
                    fired.insert(id, now);
                    let ctx3 = ctx2.clone();
                    tokio::spawn(async move {
                        let acron = Acron::default();
                        acron.run_task(&ctx3, task).await;
                    });
                }
                fired.retain(|_, ts| now - *ts < 3600);
            }
        });
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let first_line = cmd.args.lines().next().unwrap_or("").trim().to_string();
        let toks: Vec<&str> = first_line.split_whitespace().collect();
        let sub = toks.first().copied().unwrap_or("help");
        let (tz_name, _) = self.panel(ctx);
        let offset = tz_offset(&tz_name);
        match sub {
            "help" => edit_html(ctx, msg, ACRON_HELP).await,
            "list" | "ls" | "la" => {
                let mut all = sub == "la";
                let mut type_filter: Option<String> = None;
                for t in &toks[1..] {
                    if *t == "all" {
                        all = true;
                    } else {
                        type_filter = Some(t.to_string());
                    }
                }
                let (_, tasks) = self.load(ctx);
                let cur = marked_of(msg.peer_id()).to_string();
                let mut shown: Vec<&Value> = tasks
                    .iter()
                    .filter(|t| {
                        if let Some(f) = &type_filter {
                            if v_str(t.get("type")).as_deref() != Some(f.as_str()) {
                                return false;
                            }
                        }
                        if all {
                            return true;
                        }
                        v_str(t.get("chatId")).as_deref() == Some(cur.as_str())
                            || v_str(t.get("chat")).as_deref() == Some(cur.as_str())
                    })
                    .collect();
                shown.sort_by_key(|t| v_bool(t.get("disabled")).unwrap_or(false));
                if shown.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 没有定时任务").await;
                    return Ok(());
                }
                let mut lines = vec![format!("⏰ <b>定时任务</b>（{} 个）", shown.len())];
                for t in shown {
                    let id = v_str(t.get("id")).unwrap_or_default();
                    let ty = v_str(t.get("type")).unwrap_or_default();
                    let cron = v_str(t.get("cron")).unwrap_or_default();
                    let disabled = v_bool(t.get("disabled")).unwrap_or(false);
                    let remark = v_str(t.get("remark")).unwrap_or_default();
                    let display = v_str(t.get("display"))
                        .or_else(|| v_str(t.get("chat")))
                        .unwrap_or_default();
                    lines.push(format!(
                        "\n#{} [{}] {}{}",
                        id,
                        acron_type_label(&ty),
                        esc(&remark),
                        if disabled { " ⏸️已禁用" } else { "" }
                    ));
                    lines.push(format!("目标：{} · cron：<code>{}</code>", esc(&display), esc(&cron)));
                    if let Some(m) = v_str(t.get("message")) {
                        lines.push(format!("内容：{}", esc(&trunc_chars(&m, 80))));
                    }
                    if !disabled {
                        if let Ok(expr) = parse_cron(&cron) {
                            if let Some(next) = expr.next_run(now_s(), offset) {
                                lines.push(format!("下次执行：{}", fmt_sh(next)));
                            }
                        }
                    }
                    if let Some(lr) = v_str(t.get("lastRunAt")).and_then(|s| s.parse::<i64>().ok()) {
                        let mut s = format!("上次执行：{}", fmt_sh(lr / 1000));
                        if let Some(r) = v_str(t.get("lastResult")) {
                            s.push_str(&format!(" · {}", esc(&r)));
                        }
                        if let Some(e) = v_str(t.get("lastError")) {
                            s.push_str(&format!(" · ❌ {}", esc(&e)));
                        }
                        lines.push(s);
                    }
                    lines.push(format!(
                        "重建：<code>.acron {} {} {}</code>",
                        ty,
                        esc(&cron),
                        esc(&v_str(t.get("chat")).unwrap_or_default())
                    ));
                }
                edit_long_html(ctx, msg, &lines.join("\n")).await;
            }
            "rm" | "disable" | "off" | "enable" | "on" => {
                let Some(id) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 请提供任务 ID").await;
                    return Ok(());
                };
                let (seq, mut tasks) = self.load(ctx);
                let pos = tasks
                    .iter()
                    .position(|t| v_str(t.get("id")).as_deref() == Some(*id));
                let Some(pos) = pos else {
                    edit_html(ctx, msg, &format!("❌ 任务 #{id} 不存在")).await;
                    return Ok(());
                };
                match sub {
                    "rm" => {
                        tasks.remove(pos);
                        self.save(ctx, &seq, &tasks);
                        edit_html(ctx, msg, &format!("✅ 已删除任务 #{id}")).await;
                    }
                    "disable" | "off" => {
                        if let Some(o) = tasks[pos].as_object_mut() {
                            o.insert("disabled".into(), json!(true));
                        }
                        self.save(ctx, &seq, &tasks);
                        edit_html(ctx, msg, &format!("⏸️ 已禁用任务 #{id}")).await;
                    }
                    _ => {
                        let cron = v_str(tasks[pos].get("cron")).unwrap_or_default();
                        match parse_cron(&cron) {
                            Ok(expr) => {
                                if let Some(o) = tasks[pos].as_object_mut() {
                                    o.remove("disabled");
                                }
                                self.save(ctx, &seq, &tasks);
                                let next = expr
                                    .next_run(now_s(), offset)
                                    .map(fmt_sh)
                                    .unwrap_or_else(|| "未知".into());
                                edit_html(
                                    ctx,
                                    msg,
                                    &format!("✅ 已启用任务 #{id}，下次执行：{next}"),
                                )
                                .await;
                            }
                            Err(e) => {
                                edit_html(ctx, msg, &format!("❌ cron 无效：{}", esc(&e))).await
                            }
                        }
                    }
                }
            }
            "send" | "cmd" | "copy" | "forward" | "del" | "del_re" | "pin" | "unpin" => {
                // toks: [sub, cron×6, chat, ...]
                if toks.len() < 8 {
                    edit_html(ctx, msg, ACRON_HELP).await;
                    return Ok(());
                }
                let cron = toks[1..7].join(" ");
                let expr = match parse_cron(&cron) {
                    Ok(e) => e,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                let chat_raw = toks[7];
                let (chat_part, reply_part) = match chat_raw.split_once(['|', '｜']) {
                    Some((a, b)) => (a, Some(b)),
                    None => (chat_raw, None),
                };
                let chat_ref = match resolve_target(ctx, chat_part).await {
                    Ok(c) => c,
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                        return Ok(());
                    }
                };
                let chat_id = marked_of(chat_ref.id).to_string();
                let display = chat_part.to_string();
                let rest = &toks[8..];
                let mut task = Map::new();
                task.insert("type".into(), json!(sub));
                task.insert("cron".into(), json!(cron));
                task.insert("chat".into(), json!(chat_part));
                task.insert("chatId".into(), json!(chat_id));
                task.insert("display".into(), json!(display));
                task.insert("createdAt".into(), json!(now_ms().to_string()));
                if let Some(r) = reply_part {
                    if let Ok(rid) = r.parse::<i64>() {
                        task.insert("replyTo".into(), json!(rid));
                    }
                }
                let remark_from = |idx: usize| -> Option<String> {
                    if rest.len() > idx {
                        Some(rest[idx..].join(" "))
                    } else {
                        None
                    }
                };
                
                let remark: Option<String> = match sub {
                    "send" => {
                        let Ok(Some(r)) = msg.get_reply().await else {
                            edit_html(ctx, msg, "❌ 请回复一条文本消息创建定时发送").await;
                            return Ok(());
                        };
                        let raw = raw_msg_of(&r.raw);
                        if raw.as_ref().map(|m| m.has_media).unwrap_or(false)
                            || raw.as_ref().map(|m| !m.buttons.is_empty()).unwrap_or(false)
                        {
                            edit_html(ctx, msg, "❌ 只能定时发送纯文本消息").await;
                            return Ok(());
                        }
                        task.insert("message".into(), json!(r.text()));
                        if let Some(ents) = raw.and_then(|m| m.entities) {
                            let arr: Vec<Value> =
                                ents.iter().filter_map(entity_to_json).collect();
                            if !arr.is_empty() {
                                task.insert("entities".into(), Value::Array(arr));
                            }
                        }
                        remark_from(0)
                    }
                    "cmd" => {
                        let body: Vec<&str> = cmd.args.lines().skip(1).collect();
                        let command_line = body.join("\n").trim().to_string();
                        if command_line.is_empty() {
                            edit_html(ctx, msg, "❌ 请在下一行写要执行的命令").await;
                            return Ok(());
                        }
                        task.insert("message".into(), json!(command_line));
                        remark_from(0)
                    }
                    "copy" | "forward" => {
                        let Ok(Some(r)) = msg.get_reply().await else {
                            edit_html(ctx, msg, "❌ 请回复源消息").await;
                            return Ok(());
                        };
                        task.insert(
                            "fromChatId".into(),
                            json!(marked_of(r.peer_id()).to_string()),
                        );
                        task.insert("fromMsgId".into(), json!(r.id()));
                        remark_from(0)
                    }
                    "del" | "unpin" => {
                        let Some(mid) = rest.first().and_then(|s| s.parse::<i64>().ok()) else {
                            edit_html(ctx, msg, "❌ 请提供消息 ID").await;
                            return Ok(());
                        };
                        task.insert("msgId".into(), json!(mid));
                        remark_from(1)
                    }
                    "del_re" => {
                        let (Some(limit), Some(pattern)) = (
                            rest.first().and_then(|s| s.parse::<i64>().ok()),
                            rest.get(1),
                        ) else {
                            edit_html(ctx, msg, "❌ 用法：del_re &lt;cron&gt; &lt;目标&gt; &lt;条数&gt; &lt;正则&gt;").await;
                            return Ok(());
                        };
                        if let Err(e) = compile_user_regex(pattern) {
                            edit_html(ctx, msg, &format!("❌ {}", esc(&e))).await;
                            return Ok(());
                        }
                        task.insert("limit".into(), json!(limit));
                        task.insert("regex".into(), json!(pattern));
                        remark_from(2)
                    }
                    "pin" => {
                        let parse_bool = |s: Option<&&str>| {
                            matches!(s.copied(), Some("1" | "true" | "yes" | "y"))
                        };
                        let Some(mid) = rest.first().and_then(|s| s.parse::<i64>().ok()) else {
                            edit_html(ctx, msg, "❌ 请提供消息 ID").await;
                            return Ok(());
                        };
                        task.insert("msgId".into(), json!(mid));
                        task.insert("notify".into(), json!(parse_bool(rest.get(1))));
                        task.insert("pmOneSide".into(), json!(parse_bool(rest.get(2))));
                        remark_from(3)
                    }
                    _ => unreachable!(),
                };
                if let Some(r) = remark {
                    if !r.is_empty() {
                        task.insert("remark".into(), json!(r));
                    }
                }
                let (seq, mut tasks) = self.load(ctx);
                let next_id = seq.parse::<i64>().unwrap_or(0) + 1;
                task.insert("id".into(), json!(next_id.to_string()));
                tasks.push(Value::Object(task));
                self.save(ctx, &next_id.to_string(), &tasks);
                let next = expr
                    .next_run(now_s(), offset)
                    .map(fmt_sh)
                    .unwrap_or_else(|| "未知".into());
                edit_html(
                    ctx,
                    msg,
                    &format!(
                        "✅ 已创建{}任务 #{next_id}，下次执行：{next}",
                        acron_type_label(sub)
                    ),
                )
                .await;
            }
            _ => edit_html(ctx, msg, ACRON_HELP).await,
        }
        Ok(())
    }
}

// ============================================================ checkin
struct PendingAdd {
    prompt_id: i32,
    sender: i64,
    expiry: i64,
    target: Value,
}

#[derive(Default)]
struct Checkin {
    pending: Mutex<HashMap<i64, PendingAdd>>,
    running: AtomicBool,
    started: AtomicBool,
}

const CHECKIN_HELP: &str = "✅ <b>checkin 自动签到</b>\n\
• <code>.checkin</code> 立即执行全部启用目标\n\
• <code>.checkin add &lt;ID&gt; &lt;名称&gt; &lt;目标&gt; [data:回调|text:按钮文字]</code> 添加（随后回复提示消息发送签到命令）\n\
• <code>.checkin del &lt;ID&gt;</code> / <code>list</code> / <code>toggle &lt;ID&gt;</code> / <code>test &lt;ID&gt;</code>\n\
• <code>.checkin time &lt;HH:MM&gt;</code> / <code>range &lt;HH:MM|off&gt;</code> / <code>delay &lt;0-60&gt;</code>\n\
• <code>.checkin bot &lt;Token&gt; &lt;ChatID|off&gt;</code> / <code>log &lt;ChatID|off&gt;</code>\n\
• <code>.checkin settings</code> / <code>reset</code>";

fn parse_hhmm(s: &str) -> Option<i64> {
    let (h, m) = s.split_once(':')?;
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.parse().ok()?;
    if (0..24).contains(&h) && (0..60).contains(&m) {
        Some(h * 60 + m)
    } else {
        None
    }
}

impl Checkin {
    fn load(&self, ctx: &Ctx) -> Map<String, Value> {
        let v = read_json_file(&ctx.root, "assets/checkin/checkin_config.json");
        let mut obj = obj_of(Some(&v));
        obj.entry("runTime").or_insert_with(|| json!("10:00"));
        obj.entry("runTimeEnd").or_insert_with(|| json!("11:30"));
        obj.entry("randomDelay").or_insert_with(|| json!(0));
        obj.entry("logChat").or_insert_with(|| json!(""));
        obj.entry("botToken").or_insert_with(|| json!(""));
        obj.entry("pushChatId").or_insert_with(|| json!(""));
        obj.entry("lastRunDate").or_insert_with(|| json!(""));
        obj.entry("targets").or_insert_with(|| json!([]));
        obj.remove("currentRunTime");
        // 旧日期格式 YYYY/M/D 归一化
        if let Some(d) = v_str(obj.get("lastRunDate")) {
            let parts: Vec<&str> = d.split('/').collect();
            if parts.len() == 3 {
                if let (Ok(y), Ok(m), Ok(dd)) = (
                    parts[0].parse::<i64>(),
                    parts[1].parse::<i64>(),
                    parts[2].parse::<i64>(),
                ) {
                    obj.insert(
                        "lastRunDate".into(),
                        json!(format!("{y:04}-{m:02}-{dd:02}")),
                    );
                }
            }
        }
        obj
    }
    fn save(&self, ctx: &Ctx, obj: &Map<String, Value>) {
        let _ = write_json_file(
            &ctx.root,
            "assets/checkin/checkin_config.json",
            &Value::Object(obj.clone()),
        );
    }
    fn targets(&self, obj: &Map<String, Value>) -> Vec<Value> {
        obj.get("targets")
            .and_then(|t| t.as_array().cloned())
            .unwrap_or_default()
    }
    /// 规划下一次运行，写入 nextRunAt/nextRunDate 并保存
    fn plan_next(&self, ctx: &Ctx, obj: &mut Map<String, Value>) {
        let now = now_s();
        let start_min = parse_hhmm(&v_str(obj.get("runTime")).unwrap_or_else(|| "10:00".into()))
            .unwrap_or(600);
        let end_raw = v_str(obj.get("runTimeEnd")).unwrap_or_default();
        let end_min = if end_raw.is_empty() {
            start_min
        } else {
            parse_hhmm(&end_raw).unwrap_or(start_min)
        };
        let delay = v_i64(obj.get("randomDelay")).unwrap_or(0).clamp(0, 60);
        let last = v_str(obj.get("lastRunDate")).unwrap_or_default();
        for offset_days in -1..=2i64 {
            let day_ts = now + offset_days * 86400;
            let date = sh_date_str(day_ts);
            if !last.is_empty() && date <= last {
                continue;
            }
            let day_start = sh_day_start(day_ts);
            let win_start = day_start + start_min * 60;
            let mut win_end = day_start + end_min * 60;
            if end_min < start_min {
                win_end += 86400;
            }
            if now > win_end {
                continue;
            }
            let from = win_start.max(now + 60);
            let from_min = (from + 59) / 60;
            let end_min_ts = win_end / 60;
            if from_min > end_min_ts {
                continue;
            }
            let chosen_min = rand_range(from_min, end_min_ts);
            let mut at = chosen_min * 60;
            if delay > 0 {
                at += rand_range(0, delay) * 60;
            }
            if at <= now {
                at = now + 60;
            }
            obj.insert("nextRunAt".into(), json!(at * 1000));
            obj.insert("nextRunDate".into(), json!(date));
            self.save(ctx, obj);
            return;
        }
        obj.remove("nextRunAt");
        obj.remove("nextRunDate");
        self.save(ctx, obj);
    }
    async fn sign_one(&self, ctx: &Ctx, target: &Value) -> (bool, String) {
        let target_s = v_str(target.get("target")).unwrap_or_default();
        let command = v_str(target.get("command")).unwrap_or_default();
        let callback = v_str(target.get("callbackData"));
        let button_text = v_str(target.get("buttonText"));
        let peer = match resolve_target(ctx, &target_s).await {
            Ok(p) => p,
            Err(e) => return (false, format!("解析目标失败：{e}")),
        };
        let sent = match ctx.client.send_message(peer, command.clone()).await {
            Ok(m) => m,
            Err(e) => return (false, format!("发送签到命令失败：{}", err_code(&e.to_string()))),
        };
        let sent_id = sent.id();
        // 轮询回复
        let mut found: Option<RawMsg> = None;
        for _ in 0..10 {
            sleep_ms(1000).await;
            if let Ok(hist) = fetch_history(ctx, peer, 0, 20).await {
                for m in hist.iter().filter(|m| !m.out && m.id > sent_id) {
                    if callback.is_none() && button_text.is_none() {
                        found = Some(m.clone());
                        break;
                    }
                    let matched = m.buttons.iter().any(|(text, data)| {
                        if let Some(cb) = &callback {
                            data == cb.as_bytes()
                        } else if let Some(bt) = &button_text {
                            text == bt
                        } else {
                            false
                        }
                    });
                    if matched {
                        found = Some(m.clone());
                        break;
                    }
                }
            }
            if found.is_some() {
                break;
            }
        }
        let Some(reply) = found else {
            return (false, "10 秒内未收到回复".into());
        };
        if callback.is_none() && button_text.is_none() {
            let text = if reply.text.is_empty() {
                "已收到回复".to_string()
            } else {
                trunc_chars(&reply.text, 200)
            };
            return (true, text);
        }
        // 点击按钮
        let btn = reply.buttons.iter().find(|(text, data)| {
            if let Some(cb) = &callback {
                data == cb.as_bytes()
            } else if let Some(bt) = &button_text {
                text == bt
            } else {
                false
            }
        });
        let Some((_, data)) = btn else {
            return (false, "未找到匹配的签到按钮".into());
        };
        let answer = ctx
            .client
            .invoke(&functions::messages::GetBotCallbackAnswer {
                game: false,
                peer: peer.into(),
                msg_id: reply.id,
                data: Some(data.clone()),
                password: None,
            })
            .await;
        match answer {
            Ok(res) => {
                let enums::messages::BotCallbackAnswer::Answer(t) = res;
                if let Some(m) = t.message {
                    if !m.trim().is_empty() {
                        return (true, trunc_chars(&m, 200));
                    }
                }
            }
            Err(e) => {
                if err_code(&e.to_string()).contains("BOT_RESPONSE_TIMEOUT") {
                    return (true, "已点击签到按钮（Bot 未响应，视为生效）".into());
                }
                return (false, format!("点击按钮失败：{}", err_code(&e.to_string())));
            }
        }
        // 等待新消息或按钮消息编辑
        let before_text = reply.text.clone();
        for _ in 0..10 {
            sleep_ms(1000).await;
            if let Ok(hist) = fetch_history(ctx, peer, 0, 20).await {
                for m in &hist {
                    if !m.out && m.id > reply.id {
                        let text = if m.text.is_empty() {
                            "已点击签到按钮".to_string()
                        } else {
                            trunc_chars(&m.text, 200)
                        };
                        return (true, text);
                    }
                    if m.id == reply.id && m.text != before_text && !m.text.is_empty() {
                        return (true, trunc_chars(&m.text, 200));
                    }
                }
            }
        }
        (true, "已点击签到按钮".into())
    }
    async fn run_targets(
        &self,
        ctx: &Ctx,
        targets: Vec<Value>,
        source: &str,
        fallback_chat: Option<PeerRef>,
    ) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut lines = Vec::new();
        let (mut ok, mut fail) = (0usize, 0usize);
        for (i, t) in targets.iter().enumerate() {
            if i > 0 {
                sleep_ms(2000).await;
            }
            let name = v_str(t.get("name")).unwrap_or_else(|| "未命名".into());
            let (success, text) = self.sign_one(ctx, t).await;
            if success {
                ok += 1;
                lines.push(format!("✅ {}：{}", esc(&name), esc(&trunc_chars(&text, 200))));
            } else {
                fail += 1;
                lines.push(format!("❌ {}：{}", esc(&name), esc(&trunc_chars(&text, 200))));
            }
        }
        self.running.store(false, Ordering::SeqCst);
        let mut report = format!(
            "✅ <b>签到报告</b> {}\n来源：{} · 成功 {ok} · 失败 {fail}\n{}",
            fmt_sh(now_s()),
            source,
            lines.join("\n")
        );
        if report.chars().count() > 3800 {
            report = report.chars().take(3800).collect();
        }
        self.send_report(ctx, &report, fallback_chat).await;
    }
    async fn send_report(&self, ctx: &Ctx, report: &str, fallback_chat: Option<PeerRef>) {
        let obj = self.load(ctx);
        let token = v_str(obj.get("botToken")).unwrap_or_default();
        let push = v_str(obj.get("pushChatId")).unwrap_or_default();
        if !token.is_empty() && !push.is_empty() {
            // Bot API 推送（不记录 token）
            let (text, entities) = html_parse(report);
            let _ = entities;
            let resp = ctx
                .http
                .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
                .timeout(Duration::from_secs(15))
                .json(&json!({
                    "chat_id": push,
                    "text": text,
                    "disable_web_page_preview": true,
                }))
                .send()
                .await;
            if let Ok(r) = resp {
                if r.status().is_success() {
                    return;
                }
            }
            // 失败回退账号发送
        }
        let log_chat = v_str(obj.get("logChat")).unwrap_or_default();
        let dest = if !log_chat.is_empty() {
            resolve_target(ctx, &log_chat).await.ok()
        } else {
            None
        }
        .or(fallback_chat)
        .unwrap_or_else(self_ref);
        let _ = ctx.client.send_message(dest, html_msg(report)).await;
    }
}

#[async_trait]
impl Plugin for Checkin {
    fn name(&self) -> &'static str { "checkin" }
    fn desc(&self) -> &'static str { "每日自动签到" }
    fn help(&self) -> String { CHECKIN_HELP.to_string() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let ctx2 = ctx.clone();
        tokio::spawn(async move {
            let checkin = Checkin::default();
            loop {
                sleep_ms(30_000).await;
                let mut obj = checkin.load(&ctx2);
                let next_at = v_i64(obj.get("nextRunAt"));
                let next_date = v_str(obj.get("nextRunDate")).unwrap_or_default();
                match next_at {
                    None => checkin.plan_next(&ctx2, &mut obj),
                    Some(at_ms) => {
                        let now = now_s();
                        if now * 1000 >= at_ms {
                            let today = sh_date_str(now);
                            if !next_date.is_empty() && today > next_date && now * 1000 - at_ms > 6 * 3600 * 1000 {
                                // 已错过：标记并重新规划
                                obj.insert("lastRunDate".into(), json!(next_date));
                                checkin.plan_next(&ctx2, &mut obj);
                            } else {
                                obj.insert("lastRunDate".into(), json!(next_date));
                                checkin.plan_next(&ctx2, &mut obj);
                                let targets: Vec<Value> = checkin
                                    .targets(&obj)
                                    .into_iter()
                                    .filter(|t| v_bool(t.get("enabled")).unwrap_or(true))
                                    .collect();
                                if !targets.is_empty() {
                                    checkin.run_targets(&ctx2, targets, "定时", None).await;
                                }
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        let chat_marked = marked_of(msg.peer_id());
        let pending = {
            let map = self.pending.lock().unwrap();
            map.get(&chat_marked).map(|p| (p.prompt_id, p.sender, p.expiry))
        };
        let Some((prompt_id, sender, expiry)) = pending else {
            return Ok(());
        };
        if now_ms() > expiry {
            self.pending.lock().unwrap().remove(&chat_marked);
            return Ok(());
        }
        if msg.reply_to_message_id() != Some(prompt_id) {
            return Ok(());
        }
        let from = msg
            .sender_id()
            .and_then(|p| p.bare_id())
            .unwrap_or(if msg.outgoing() { ctx.me_id } else { 0 });
        if from != sender {
            return Ok(());
        }
        let command = msg.text().trim().to_string();
        let chat = peer_ref_of(msg).await;
        if command.is_empty() {
            let _ = ctx
                .client
                .send_message(chat, html_msg("⚠️ 签到命令不能为空，请回复提示消息重新发送"))
                .await;
            return Ok(());
        }
        let mut target = {
            let mut map = self.pending.lock().unwrap();
            match map.remove(&chat_marked) {
                Some(p) => p.target,
                None => return Ok(()),
            }
        };
        if let Some(o) = target.as_object_mut() {
            o.insert("command".into(), json!(command));
            o.insert("enabled".into(), json!(true));
        }
        let mut obj = self.load(ctx);
        let mut targets = self.targets(&obj);
        let id = v_str(target.get("id")).unwrap_or_default();
        targets.retain(|t| v_str(t.get("id")).as_deref() != Some(id.as_str()));
        targets.push(target);
        obj.insert("targets".into(), Value::Array(targets));
        self.save(ctx, &obj);
        let _ = ctx
            .client
            .send_message(chat, html_msg(&format!("✅ 签到目标 #{id} 已保存并启用")))
            .await;
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let toks: Vec<&str> = cmd.args.split_whitespace().collect();
        let mut obj = self.load(ctx);
        let sub = toks.first().copied();
        // 兼容旧 set 前缀
        let (sub, toks_owned): (Option<&str>, Vec<&str>) = if sub == Some("set") && toks.len() > 1 {
            (Some(toks[1]), toks[1..].to_vec())
        } else {
            (sub, toks.clone())
        };
        let toks = &toks_owned;
        match sub {
            None => {
                let targets: Vec<Value> = self
                    .targets(&obj)
                    .into_iter()
                    .filter(|t| v_bool(t.get("enabled")).unwrap_or(true))
                    .collect();
                if targets.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 没有启用的签到目标，用 <code>.checkin add</code> 添加").await;
                    return Ok(());
                }
                if self.running.load(Ordering::SeqCst) {
                    edit_html(ctx, msg, "⏳ 签到正在执行中").await;
                    return Ok(());
                }
                edit_html(ctx, msg, &format!("⏳ 正在执行 {} 个签到目标…", targets.len())).await;
                let chat = peer_ref_of(msg).await;
                let cmd_id = msg.id();
                let ctx2 = ctx.clone();
                tokio::spawn(async move {
                    let checkin = Checkin::default();
                    // 与实例 running 标志分离：手动任务独立执行
                    checkin.run_targets(&ctx2, targets, "手动", Some(chat)).await;
                    let _ = ctx2.client.delete_messages(chat, &[cmd_id]).await;
                });
            }
            Some("help") => edit_html(ctx, msg, CHECKIN_HELP).await,
            Some("add") => {
                // add <ID> <name> <target> [data:x|text:x]
                if toks.len() < 4 {
                    edit_html(ctx, msg, "❌ 用法：<code>.checkin add &lt;ID&gt; &lt;名称&gt; &lt;目标&gt; [data:回调|text:按钮文字]</code>").await;
                    return Ok(());
                }
                let mut target = Map::new();
                target.insert("id".into(), json!(toks[1]));
                target.insert("name".into(), json!(toks[2]));
                target.insert("target".into(), json!(toks[3]));
                for t in &toks[4..] {
                    if let Some(v) = t.strip_prefix("data:") {
                        target.insert("callbackData".into(), json!(v));
                    } else if let Some(v) = t.strip_prefix("text:") {
                        target.insert("buttonText".into(), json!(v));
                    }
                }
                let chat = peer_ref_of(msg).await;
                match ctx
                    .client
                    .send_message(
                        chat,
                        html_msg("📝 请<b>回复本条消息</b>发送签到命令（10 分钟内有效）"),
                    )
                    .await
                {
                    Ok(prompt) => {
                        self.pending.lock().unwrap().insert(
                            marked_of(msg.peer_id()),
                            PendingAdd {
                                prompt_id: prompt.id(),
                                sender: ctx.me_id,
                                expiry: now_ms() + 10 * 60 * 1000,
                                target: Value::Object(target),
                            },
                        );
                        edit_html(ctx, msg, "⏳ 已发送提示，请回复提示消息填写签到命令").await;
                    }
                    Err(e) => {
                        edit_html(ctx, msg, &format!("❌ 发送提示失败：{}", esc(&err_code(&e.to_string())))).await
                    }
                }
            }
            Some("del") => {
                let Some(id) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 请提供目标 ID").await;
                    return Ok(());
                };
                let mut targets = self.targets(&obj);
                let before = targets.len();
                targets.retain(|t| v_str(t.get("id")).as_deref() != Some(*id));
                if targets.len() == before {
                    edit_html(ctx, msg, &format!("❌ 目标 #{id} 不存在")).await;
                } else {
                    obj.insert("targets".into(), Value::Array(targets));
                    self.save(ctx, &obj);
                    edit_html(ctx, msg, &format!("✅ 已删除签到目标 #{id}")).await;
                }
            }
            Some("list") => {
                let targets = self.targets(&obj);
                if targets.is_empty() {
                    edit_html(ctx, msg, "ℹ️ 没有签到目标").await;
                    return Ok(());
                }
                let mut lines = vec![format!("✅ <b>签到目标</b>（{} 个）", targets.len())];
                for t in &targets {
                    lines.push(format!(
                        "#{} {} → {} · 命令 <code>{}</code>{}{}",
                        v_str(t.get("id")).unwrap_or_default(),
                        esc(&v_str(t.get("name")).unwrap_or_default()),
                        esc(&v_str(t.get("target")).unwrap_or_default()),
                        esc(&v_str(t.get("command")).unwrap_or_default()),
                        if v_bool(t.get("enabled")).unwrap_or(true) { "" } else { " ⏸️已禁用" },
                        if v_str(t.get("callbackData")).is_some() || v_str(t.get("buttonText")).is_some() {
                            " 🔘按钮"
                        } else {
                            ""
                        }
                    ));
                }
                edit_long_html(ctx, msg, &lines.join("\n")).await;
            }
            Some("toggle") => {
                let Some(id) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 请提供目标 ID").await;
                    return Ok(());
                };
                let mut targets = self.targets(&obj);
                let mut found = None;
                for t in targets.iter_mut() {
                    if v_str(t.get("id")).as_deref() == Some(*id) {
                        let cur = v_bool(t.get("enabled")).unwrap_or(true);
                        if let Some(o) = t.as_object_mut() {
                            o.insert("enabled".into(), json!(!cur));
                        }
                        found = Some(!cur);
                    }
                }
                match found {
                    Some(on) => {
                        obj.insert("targets".into(), Value::Array(targets));
                        self.save(ctx, &obj);
                        edit_html(
                            ctx,
                            msg,
                            &format!("✅ 目标 #{id} 已{}", if on { "启用" } else { "禁用" }),
                        )
                        .await;
                    }
                    None => edit_html(ctx, msg, &format!("❌ 目标 #{id} 不存在")).await,
                }
            }
            Some("test") => {
                let Some(id) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 请提供目标 ID").await;
                    return Ok(());
                };
                let target = self
                    .targets(&obj)
                    .into_iter()
                    .find(|t| v_str(t.get("id")).as_deref() == Some(*id));
                match target {
                    Some(t) => {
                        edit_html(ctx, msg, &format!("⏳ 正在测试目标 #{id}…")).await;
                        let (success, text) = self.sign_one(ctx, &t).await;
                        edit_html(
                            ctx,
                            msg,
                            &format!(
                                "{} 测试 #{}：{}",
                                if success { "✅" } else { "❌" },
                                id,
                                esc(&text)
                            ),
                        )
                        .await;
                    }
                    None => edit_html(ctx, msg, &format!("❌ 目标 #{id} 不存在")).await,
                }
            }
            Some("time") => {
                let Some(t) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 用法：<code>.checkin time &lt;HH:MM&gt;</code>").await;
                    return Ok(());
                };
                if parse_hhmm(t).is_none() {
                    edit_html(ctx, msg, "❌ 时间格式须为 HH:MM").await;
                    return Ok(());
                }
                obj.insert("runTime".into(), json!(t));
                self.plan_next(ctx, &mut obj);
                edit_html(ctx, msg, &format!("✅ 签到窗口开始时间已设为 {t}")).await;
            }
            Some("range") => {
                let Some(t) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 用法：<code>.checkin range &lt;HH:MM|off&gt;</code>").await;
                    return Ok(());
                };
                if *t == "off" {
                    obj.insert("runTimeEnd".into(), json!(""));
                } else {
                    if parse_hhmm(t).is_none() {
                        edit_html(ctx, msg, "❌ 时间格式须为 HH:MM").await;
                        return Ok(());
                    }
                    let start = v_str(obj.get("runTime")).unwrap_or_else(|| "10:00".into());
                    if *t == start {
                        edit_html(ctx, msg, "❌ 窗口结束时间不能与开始相同").await;
                        return Ok(());
                    }
                    obj.insert("runTimeEnd".into(), json!(t));
                }
                self.plan_next(ctx, &mut obj);
                edit_html(ctx, msg, &format!("✅ 签到窗口结束已设为 {t}")).await;
            }
            Some("delay") => {
                let n: Option<i64> = toks.get(1).and_then(|s| s.parse().ok());
                match n {
                    Some(n) if (0..=60).contains(&n) => {
                        obj.insert("randomDelay".into(), json!(n));
                        self.plan_next(ctx, &mut obj);
                        edit_html(ctx, msg, &format!("✅ 随机延迟已设为 {n} 分钟")).await;
                    }
                    _ => edit_html(ctx, msg, "❌ 延迟范围 0-60 分钟").await,
                }
            }
            Some("bot") => {
                let (Some(token), Some(chat_id)) = (toks.get(1), toks.get(2)) else {
                    edit_html(ctx, msg, "❌ 用法：<code>.checkin bot &lt;Token&gt; &lt;ChatID|off&gt;</code>").await;
                    return Ok(());
                };
                if *chat_id == "off" {
                    obj.insert("botToken".into(), json!(""));
                    obj.insert("pushChatId".into(), json!(""));
                    self.save(ctx, &obj);
                    edit_html(ctx, msg, "✅ 已关闭 Bot 推送").await;
                } else {
                    obj.insert("botToken".into(), json!(token));
                    obj.insert("pushChatId".into(), json!(chat_id));
                    self.save(ctx, &obj);
                    edit_html(ctx, msg, "✅ Bot 推送已设置").await;
                }
            }
            Some("log") => {
                let Some(chat_id) = toks.get(1) else {
                    edit_html(ctx, msg, "❌ 用法：<code>.checkin log &lt;ChatID|off&gt;</code>").await;
                    return Ok(());
                };
                if *chat_id == "off" {
                    obj.insert("logChat".into(), json!(""));
                } else {
                    obj.insert("logChat".into(), json!(chat_id));
                }
                self.save(ctx, &obj);
                edit_html(ctx, msg, &format!("✅ 日志目标已设为 {chat_id}")).await;
            }
            Some("settings") => {
                let next = v_i64(obj.get("nextRunAt"))
                    .map(|ms| fmt_sh(ms / 1000))
                    .unwrap_or_else(|| "未规划".into());
                let text = format!(
                    "⚙️ <b>签到设置</b>\n\
                    窗口：{} - {}\n\
                    随机延迟：{} 分钟\n\
                    下次运行：{next}\n\
                    上次运行日期：{}\n\
                    日志目标：{}\n\
                    Bot 推送：{}\n\
                    目标数量：{}",
                    v_str(obj.get("runTime")).unwrap_or_default(),
                    v_str(obj.get("runTimeEnd")).unwrap_or_default(),
                    v_i64(obj.get("randomDelay")).unwrap_or(0),
                    v_str(obj.get("lastRunDate")).unwrap_or_default(),
                    esc(&v_str(obj.get("logChat")).unwrap_or_default()),
                    if v_str(obj.get("botToken")).map(|s| !s.is_empty()).unwrap_or(false) {
                        "已设置"
                    } else {
                        "未设置"
                    },
                    self.targets(&obj).len()
                );
                edit_html(ctx, msg, &text).await;
            }
            Some("reset") => {
                obj.insert("lastRunDate".into(), json!(""));
                self.plan_next(ctx, &mut obj);
                edit_html(ctx, msg, "✅ 已重置签到状态并重新规划下次运行").await;
            }
            _ => edit_html(ctx, msg, CHECKIN_HELP).await,
        }
        Ok(())
    }
}

// ================= 面板 adapter schema（对齐原版 panelAdapter.getSchema） =================
/// (插件 id, 面板标题, schema JSON 数组)。panel.rs 通用透传目前返回空 schema，
/// 接入方式：provider_schema_values 默认分支先查本表（remote_a/b/c 依次），
/// values 以 panel_defaults 为底合并 assets/<id>/panel_config.json；
/// 写入仍走通用透传，真实配置文件映射见交付报告对账表。
#[allow(dead_code)] // panel.rs 接入前暂未引用，见交付报告
pub const PANEL_SCHEMAS: &[(&str, &str, &str)] = &[
    ("aban", "aban 封禁管理", r#"[{"key":"managed_groups","label":"有封禁权的群组（缓存）","type":"status","description":"只读状态；用 .refresh 刷新"},{"key":"message_auto_delete","label":"结果消息自动删除（秒）","type":"string","description":"新装默认 0（关）；存量保留原值","placeholder":"点选秒数","pickManualLabel":"手动输入秒数（0-3600）…","pickOptions":[{"value":"0","label":"0"},{"value":"10","label":"10"},{"value":"30","label":"30"},{"value":"60","label":"60"},{"value":"300","label":"300"}]},{"key":"help_auto_delete","label":"帮助消息自动删除（秒）","type":"string","description":"新装默认 0（关）；存量保留原值","placeholder":"点选秒数","pickManualLabel":"手动输入秒数（0-3600）…","pickOptions":[{"value":"0","label":"0"},{"value":"10","label":"10"},{"value":"30","label":"30"},{"value":"60","label":"60"},{"value":"300","label":"300"}]},{"key":"batch_concurrency","label":"批量操作并发","type":"string","description":"跨群封禁/解封与目标解析并发，过高易触发 FLOOD","placeholder":"点选并发","pickManualLabel":"手动输入并发（1-16）…","pickOptions":[{"value":"1","label":"1"},{"value":"2","label":"2"},{"value":"4","label":"4"},{"value":"8","label":"8"},{"value":"16","label":"16"}]}]"#),
    ("acron", "acron", r#"[{"key":"timezone","label":"时区","type":"select","description":"全部定时任务的执行时区，修改后立即重排","default":"Asia/Shanghai","options":[{"value":"Asia/Shanghai","label":"中国标准时间 (UTC+8)"},{"value":"Asia/Tokyo","label":"日本标准时间 (UTC+9)"},{"value":"Asia/Singapore","label":"新加坡时间 (UTC+8)"},{"value":"America/New_York","label":"东部时间 (UTC-5)"},{"value":"America/Los_Angeles","label":"太平洋时间 (UTC-8)"},{"value":"Europe/London","label":"伦敦时间 (UTC+0)"},{"value":"Europe/Berlin","label":"柏林时间 (UTC+1)"},{"value":"Australia/Sydney","label":"悉尼时间 (UTC+10)"},{"value":"Pacific/Auckland","label":"奥克兰时间 (UTC+12)"},{"value":"UTC","label":"协调世界时 (UTC+0)"}]},{"key":"task_status","label":"任务状态","type":"status"},{"key":"maxRetries","label":"最大重试次数","type":"number","description":"失败重试次数，0 表示不重试；del/cmd 重试可能重复执行，按需开启","min":0,"max":10,"default":0}]"#),
    ("admin_board", "admin_board 管理员席位", r#"[{"key":"lock_status","label":"已锁定席位","type":"status"},{"key":"cache_status","label":"周日均缓存","type":"status"},{"key":"lock_list","label":"锁定名单（只读）","type":"textarea","description":"每行 对话ID: 用户ID 列表；与命令 lock/unlock 写同一 seat_locks","maxLength":10000,"readonly":true},{"key":"lock_chat","label":"目标群组","type":"string","description":"锁定/解锁作用的群组","placeholder":"点选群组","pickManualLabel":"手动输入对话 ID / @用户名…"},{"key":"lock_user","label":"目标用户","type":"string","description":"要锁定或解锁席位的管理员","placeholder":"点选用户","pickManualLabel":"手动输入用户 ID / @用户名…"},{"key":"lock_add","label":"锁定席位","type":"action","actionLabel":"锁定"},{"key":"lock_remove","label":"解锁席位","type":"action","actionLabel":"解锁"}]"#),
    ("aff", "aff 推广信息", r#"[{"key":"count","label":"已保存条目","type":"status"},{"key":"list","label":"条目列表（只读）","type":"textarea","maxLength":10000,"readonly":true},{"key":"send","label":"发送到收藏夹","type":"action","actionLabel":"发送"},{"key":"remove","label":"删除条目","type":"action","actionLabel":"删除"}]"#),
    ("atadmins", "atadmins 召唤管理员", r#"[{"key":"usage","label":"召唤方式","type":"status","description":"在目标群内发送命令，可附带自定义消息"},{"key":"default_message","label":"默认召唤消息","type":"string","maxLength":200},{"key":"delete_command","label":"发送后删除命令消息","type":"boolean","description":"新装默认关；存量保留原值"},{"key":"delete_delay_sec","label":"删除延迟（秒）","type":"string","placeholder":"点选","pickManualLabel":"手动输入秒数（0-60）…","pickOptions":[{"value":"0","label":"0"},{"value":"3","label":"3"},{"value":"5","label":"5"},{"value":"10","label":"10"},{"value":"30","label":"30"}]},{"key":"chunk_max_count","label":"每条最多人数","type":"string","description":"与 atall 的区别：atadmins 只召唤管理员，atall 召唤全员","placeholder":"点选","pickManualLabel":"手动输入人数（1-100）…","pickOptions":[{"value":"10","label":"10"},{"value":"25","label":"25"},{"value":"50","label":"50"},{"value":"100","label":"100"}]},{"key":"chunk_max_length","label":"单条最大字符","type":"string","placeholder":"点选","pickManualLabel":"手动输入字符数（500-4000）…","pickOptions":[{"value":"1000","label":"1000"},{"value":"2000","label":"2000"},{"value":"3500","label":"3500"},{"value":"4000","label":"4000"}]},{"key":"send_interval_ms","label":"分条发送间隔（毫秒）","type":"string","placeholder":"点选","pickManualLabel":"手动输入毫秒（0-5000）…","pickOptions":[{"value":"0","label":"0"},{"value":"500","label":"500"},{"value":"800","label":"800"},{"value":"1500","label":"1500"},{"value":"3000","label":"3000"}]}]"#),
    ("atall", "atall @所有人", r#"[{"key":"usage","label":"召唤方式","type":"status","description":"在目标群内发送命令，面板不直接召唤"},{"key":"header","label":"消息标题","type":"string","maxLength":100},{"key":"skip_bots","label":"跳过机器人","type":"boolean"},{"key":"split_length","label":"单条最大字符","type":"string","placeholder":"点选","pickManualLabel":"手动输入字符数（500-4000）…","pickOptions":[{"value":"1000","label":"1000"},{"value":"2000","label":"2000"},{"value":"3500","label":"3500"},{"value":"4000","label":"4000"}]},{"key":"send_interval_ms","label":"分条发送间隔（毫秒）","type":"string","placeholder":"点选","pickManualLabel":"手动输入毫秒（0-5000）…","pickOptions":[{"value":"0","label":"0"},{"value":"500","label":"500"},{"value":"1000","label":"1000"},{"value":"2000","label":"2000"}]}]"#),
    ("autodel", "autodel 定时删除", r#"[{"key":"global_status","label":"全局设置","type":"status"},{"key":"chat_count","label":"已单独配置的聊天","type":"status"},{"key":"global_seconds","label":"全局自动删除（秒）","type":"string","description":"0=取消全局；开启时最少 5 秒，只删自己发送的消息","placeholder":"点选秒数","pickManualLabel":"手动输入秒数（0 或 5-604800）…","pickOptions":[{"value":"0","label":"0"},{"value":"30","label":"30"},{"value":"300","label":"300"},{"value":"3600","label":"3600"},{"value":"86400","label":"86400"}]},{"key":"chat_list","label":"各聊天设置（只读）","type":"textarea","description":"每行 聊天ID：秒数","maxLength":10000,"readonly":true},{"key":"chat_pick","label":"单个聊天","type":"string","description":"与下方秒数配合，点应用写入该聊天设置（覆盖全局）","placeholder":"点选聊天","pickManualLabel":"手动输入聊天 ID…"},{"key":"chat_seconds","label":"该聊天自动删除（秒）","type":"string","placeholder":"点选秒数","pickManualLabel":"手动输入秒数（0 或 5-604800）…","pickOptions":[{"value":"0","label":"0"},{"value":"30","label":"30"},{"value":"300","label":"300"},{"value":"3600","label":"3600"},{"value":"86400","label":"86400"}]},{"key":"chat_apply","label":"应用到该聊天","type":"action","actionLabel":"应用"}]"#),
    ("autodelcmd", "autodelcmd 自动删除命令消息", r#"[{"key":"enabled","label":"启用自动删除","type":"boolean","description":"默认关闭；开启后按下方生效规则延迟删除命令消息"},{"key":"rule_status","label":"规则","type":"status"},{"key":"rule_list","label":"规则列表（只读）","type":"textarea","maxLength":10000,"readonly":true},{"key":"rule_toggle","label":"启停单条规则","type":"action","actionLabel":"启停"},{"key":"rule_remove","label":"删除单条规则","type":"action","actionLabel":"删除"}]"#),
    ("autorepeat", "autorepeat 自动复读", r#"[{"key":"enabled_count","label":"已开启自动复读的群组","type":"status"},{"key":"time_window","label":"触发时间窗口（秒）","type":"string","placeholder":"点选秒数","pickManualLabel":"手动输入秒数（1-86400）…","pickOptions":[{"value":"60","label":"60"},{"value":"180","label":"180"},{"value":"300","label":"300"},{"value":"600","label":"600"},{"value":"1800","label":"1800"}]},{"key":"min_users","label":"触发最少人数","type":"string","description":"窗口内不同用户发完全相同内容达到此人数才复读","placeholder":"点选人数","pickManualLabel":"手动输入人数（1-1000）…","pickOptions":[{"value":"2","label":"2"},{"value":"3","label":"3"},{"value":"5","label":"5"},{"value":"8","label":"8"},{"value":"10","label":"10"}]},{"key":"enabled_groups","label":"已开启群组","type":"tag-list","description":"点选择添加群组；移除即关闭该群，清空即全部关闭"},{"key":"message_auto_delete","label":"结果消息自动删除（秒）","type":"string","description":"新装默认 0（关）；存量保留原值","placeholder":"点选秒数","pickManualLabel":"手动输入秒数（0-3600）…","pickOptions":[{"value":"0","label":"0"},{"value":"10","label":"10"},{"value":"30","label":"30"},{"value":"60","label":"60"},{"value":"300","label":"300"}]}]"#),
    ("checkin", "checkin", r#"[{"key":"runTime","label":"开始时间","type":"string","description":"每日执行时间（上海时间），点选或手动输入","placeholder":"10:00","pickManualLabel":"手动输入 HH:MM…","default":"10:00","pickOptions":[{"value":"00:00","label":"00:00"},{"value":"00:30","label":"00:30"},{"value":"01:00","label":"01:00"},{"value":"01:30","label":"01:30"},{"value":"02:00","label":"02:00"},{"value":"02:30","label":"02:30"},{"value":"03:00","label":"03:00"},{"value":"03:30","label":"03:30"},{"value":"04:00","label":"04:00"},{"value":"04:30","label":"04:30"},{"value":"05:00","label":"05:00"},{"value":"05:30","label":"05:30"},{"value":"06:00","label":"06:00"},{"value":"06:30","label":"06:30"},{"value":"07:00","label":"07:00"},{"value":"07:30","label":"07:30"},{"value":"08:00","label":"08:00"},{"value":"08:30","label":"08:30"},{"value":"09:00","label":"09:00"},{"value":"09:30","label":"09:30"},{"value":"10:00","label":"10:00"},{"value":"10:30","label":"10:30"},{"value":"11:00","label":"11:00"},{"value":"11:30","label":"11:30"},{"value":"12:00","label":"12:00"},{"value":"12:30","label":"12:30"},{"value":"13:00","label":"13:00"},{"value":"13:30","label":"13:30"},{"value":"14:00","label":"14:00"},{"value":"14:30","label":"14:30"},{"value":"15:00","label":"15:00"},{"value":"15:30","label":"15:30"},{"value":"16:00","label":"16:00"},{"value":"16:30","label":"16:30"},{"value":"17:00","label":"17:00"},{"value":"17:30","label":"17:30"},{"value":"18:00","label":"18:00"},{"value":"18:30","label":"18:30"},{"value":"19:00","label":"19:00"},{"value":"19:30","label":"19:30"},{"value":"20:00","label":"20:00"},{"value":"20:30","label":"20:30"},{"value":"21:00","label":"21:00"},{"value":"21:30","label":"21:30"},{"value":"22:00","label":"22:00"},{"value":"22:30","label":"22:30"},{"value":"23:00","label":"23:00"},{"value":"23:30","label":"23:30"}]},{"key":"runTimeEnd","label":"结束时间","type":"string","description":"选了后在开始和结束之间随机执行，早于开始时间表示跨天","placeholder":"不填=固定时间","pickManualLabel":"手动输入 HH:MM…","pickOptions":[{"value":"","label":"不填（固定时间）"},{"value":"00:00","label":"00:00"},{"value":"00:30","label":"00:30"},{"value":"01:00","label":"01:00"},{"value":"01:30","label":"01:30"},{"value":"02:00","label":"02:00"},{"value":"02:30","label":"02:30"},{"value":"03:00","label":"03:00"},{"value":"03:30","label":"03:30"},{"value":"04:00","label":"04:00"},{"value":"04:30","label":"04:30"},{"value":"05:00","label":"05:00"},{"value":"05:30","label":"05:30"},{"value":"06:00","label":"06:00"},{"value":"06:30","label":"06:30"},{"value":"07:00","label":"07:00"},{"value":"07:30","label":"07:30"},{"value":"08:00","label":"08:00"},{"value":"08:30","label":"08:30"},{"value":"09:00","label":"09:00"},{"value":"09:30","label":"09:30"},{"value":"10:00","label":"10:00"},{"value":"10:30","label":"10:30"},{"value":"11:00","label":"11:00"},{"value":"11:30","label":"11:30"},{"value":"12:00","label":"12:00"},{"value":"12:30","label":"12:30"},{"value":"13:00","label":"13:00"},{"value":"13:30","label":"13:30"},{"value":"14:00","label":"14:00"},{"value":"14:30","label":"14:30"},{"value":"15:00","label":"15:00"},{"value":"15:30","label":"15:30"},{"value":"16:00","label":"16:00"},{"value":"16:30","label":"16:30"},{"value":"17:00","label":"17:00"},{"value":"17:30","label":"17:30"},{"value":"18:00","label":"18:00"},{"value":"18:30","label":"18:30"},{"value":"19:00","label":"19:00"},{"value":"19:30","label":"19:30"},{"value":"20:00","label":"20:00"},{"value":"20:30","label":"20:30"},{"value":"21:00","label":"21:00"},{"value":"21:30","label":"21:30"},{"value":"22:00","label":"22:00"},{"value":"22:30","label":"22:30"},{"value":"23:00","label":"23:00"},{"value":"23:30","label":"23:30"}]},{"key":"randomDelay","label":"额外随机延迟（分钟）","type":"number","description":"在计划时刻后再随机等待 0~N 分钟","min":0,"default":0},{"key":"logChat","label":"日志聊天","type":"string","description":"未配置 Bot 推送时，汇总由账号发到这里","placeholder":"点选对话","pickManualLabel":"手动输入 @用户名 / ID…"},{"key":"botToken","label":"Bot Token","type":"password","description":"可选，用 Bot 推送签到汇总"},{"key":"pushChatId","label":"Bot 推送对话","type":"string","description":"配合 Bot Token 使用","placeholder":"点选对话","pickManualLabel":"手动输入 Chat ID…"},{"key":"target_status","label":"签到目标","type":"status"},{"key":"target_list","label":"目标列表（只读）","type":"textarea","maxLength":10000,"readonly":true},{"key":"target_toggle","label":"启停目标","type":"action","actionLabel":"启停"},{"key":"target_test","label":"测试目标","type":"action","actionLabel":"测试"},{"key":"target_remove","label":"删除目标","type":"action","actionLabel":"删除"},{"key":"new_id","label":"新目标 ID","type":"string","placeholder":"如 storm"},{"key":"new_name","label":"新目标名称","type":"string","placeholder":"如 Storm签到"},{"key":"new_target","label":"新目标对话","type":"string","placeholder":"点选对话","pickManualLabel":"手动输入 @机器人 / 群组 ID…"},{"key":"new_command","label":"新目标签到命令","type":"string","placeholder":"如 /sign"},{"key":"new_matcher","label":"新目标按钮（可选）","type":"string","placeholder":"data:回调 或 text:按钮文字"},{"key":"target_add","label":"添加目标（默认启用）","type":"action","description":"添加即默认启用，将在每日窗口内自动签到","actionLabel":"添加"},{"key":"targets","label":"签到目标（高级 JSON 兜底）","type":"textarea","description":"JSON 数组，每项包含 id、name、target、command，可选 callbackData 或 buttonText，以及 enabled；日常增删启停用上方点选"}]"#),
    ("clean_member", "clean_member 成员清理", r#"[{"key":"running","label":"正在运行的清理任务","type":"status"},{"key":"reports","label":"历史报告文件","type":"status"},{"key":"scan_batch_size","label":"每批扫描人数","type":"number","min":50,"max":500},{"key":"remove_interval_ms","label":"移出间隔（毫秒）","type":"number","description":"每移出一人后的等待，另加 0~500 毫秒随机","min":0,"max":10000},{"key":"unban_wait_ms","label":"移出后解封等待（毫秒）","type":"number","description":"移出后等多久再解封，另加 0~1000 毫秒随机","min":0,"max":15000},{"key":"flood_max_wait_sec","label":"限流最大等待（秒）","type":"number","description":"FLOOD_WAIT 超过此值记为失败，不挂死任务","min":0,"max":600}]"#),
];
#[allow(dead_code)]
pub fn panel_schema(id: &str) -> Option<(&'static str, Vec<Value>)> {
    PANEL_SCHEMAS.iter().find(|(n, _, _)| *n == id).map(|(_, title, raw)| {
        (*title, serde_json::from_str(raw).unwrap_or_default())
    })
}
/// schema 中声明的默认值（values 兜底，避免面板空白）。
#[allow(dead_code)]
pub fn panel_defaults(id: &str) -> Value {
    let mut out = serde_json::Map::new();
    if let Some((_, fields)) = panel_schema(id) {
        for f in fields {
            if let (Some(k), Some(v)) = (f.get("key").and_then(|x| x.as_str()), f.get("default")) {
                out.insert(k.to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}
#[cfg(test)]
mod smoke_tests {
    use super::*;
    use std::collections::HashSet;
    #[test]
    fn group_registry_integrity() {
        let ps = plugins();
        assert_eq!(ps.len(), 16);
        let mut names = HashSet::new();
        let mut cmds = HashSet::new();
        for p in &ps {
            assert!(!p.name().is_empty());
            assert!(names.insert(p.name()), "dup plugin {}", p.name());
            assert!(!p.help().trim().is_empty(), "{} help empty", p.name());
            for c in p.commands() {
                assert!(!c.is_empty() && !c.starts_with('.') && !c.contains(char::is_whitespace), "bad cmd {c}");
                assert!(cmds.insert(*c), "dup cmd {c}");
            }
            if let Some(a) = p.alias() {
                assert_ne!(a, p.name());
                assert!(cmds.insert(a), "dup alias {a}");
            }
        }
    }
    #[test]
    fn panel_schemas_valid() {
        let known = ["string", "textarea", "password", "number", "boolean", "select",
            "status", "section", "action", "tag-list", "user-list", "json", "provider-list", "prompt-map"];
        assert_eq!(PANEL_SCHEMAS.len(), 11);
        for (id, title, _) in PANEL_SCHEMAS {
            assert!(!title.is_empty());
            let (_, fields) = panel_schema(id).unwrap_or_else(|| panic!("no schema {id}"));
            assert!(!fields.is_empty(), "{id} schema empty");
            let mut keys = HashSet::new();
            for f in &fields {
                let k = f["key"].as_str().unwrap_or("");
                assert!(!k.is_empty() && keys.insert(k.to_string()), "{id} dup/empty key {k}");
                assert!(known.contains(&f["type"].as_str().unwrap_or("")), "{id}.{k} unknown type {}", f["type"]);
                assert!(!f["label"].as_str().unwrap_or("").is_empty(), "{id}.{k} label empty");
                if f["type"] == "select" {
                    assert!(f["options"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "{id}.{k} select no options");
                }
            }
            assert!(panel_defaults(id).is_object());
        }
        assert!(panel_schema("no_such_plugin").is_none());
    }

    #[test]
    fn html_parse_chinese_emoji_no_panic() {
        // 中文/emoji 首字曾因 rest[1..] 切片 panic
        let (text, entities) = html_parse("中文😀<b>粗体🎉</b>尾巴");
        assert_eq!(text, "中文😀粗体🎉尾巴");
        assert_eq!(entities.len(), 1);
        let (text, _) = html_parse("😀");
        assert_eq!(text, "😀");
        let (text, _) = html_parse("<b>中文</b>😀<i>斜</i>");
        assert_eq!(text, "中文😀斜");
        let (text, _) = html_parse("a<b");
        assert_eq!(text, "a<b");
    }
    #[test]
    fn pure_helpers() {
        assert_eq!(esc("<a>&"), "&lt;a&gt;&amp;");
        assert_eq!(unesc("&lt;a&gt;&amp;"), "<a>&");
        assert_eq!(utf16_len("a😀"), 3);
        assert_eq!(trunc_chars("abcdef", 3), "abc...");
        assert!(now_ms() > 0);
    }
}
