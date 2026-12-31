//! 远程插件第 5 组（15 个）：his/ids/keyword/listusernames/lottery/manage_admin/
//! mode/music/music_bot/name/openlist/oxost/parsehub/pic_to_sticker/pmcaptcha。
//! 语义对齐 musegram-current/plugins-available/<名>.ts（命令/子命令/数据路径）。
//! 已知缺口（trait/Ctx 无对应接口，代码内如实报错或降级，详见交付报告）：
//! 面板 adapter/UI；keyword/lottery 原 SQLite 库不直读（改 JSON Store 同目录）；
//! music 专辑封面 API 与完整元数据嵌入；pmcaptcha 面板头像/实时黑名单探针/
//! 工作台 antiburst 持久队列（进程内串行队列替代）。

use crate::plugin::{Cmd, Ctx, Plugin};
use async_trait::async_trait;
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::{Peer, Role};
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(His),
        Arc::new(Ids::default()),
        Arc::new(Keyword::default()),
        Arc::new(ListUsernames),
        Arc::new(Lottery::default()),
        Arc::new(ManageAdmin),
        Arc::new(Mode),
        Arc::new(Music),
        Arc::new(MusicBot::default()),
        Arc::new(NamePlugin::default()),
        Arc::new(OpenList),
        Arc::new(Oxost),
        Arc::new(ParseHub::default()),
        Arc::new(PicToSticker),
        Arc::new(PmCaptcha::default()),
    ]
}

// ---------------------------------------------------------------- 通用 helpers

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
fn now_s() -> i64 { now_ms() / 1000 }

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn unesc(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
        .replace("&#39;", "'").replace("&amp;", "&")
}
fn utf16_len(s: &str) -> i32 { s.encode_utf16().count() as i32 }
fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}
fn trunc_plain(s: &str, n: usize) -> String { s.chars().take(n).collect() }

/// 极简 HTML -> (纯文本, entities)：b/strong/i/em/u/s/strike/del/code/pre/
/// blockquote(expandable)/a href/spoiler/br。grammers html feature 未开启，故自备。
fn html_parse(html: &str) -> (String, Vec<tl::enums::MessageEntity>) {
    let mut text = String::new();
    let mut entities: Vec<tl::enums::MessageEntity> = Vec::new();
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
                            let e: Option<tl::enums::MessageEntity> = match tag.as_str() {
                                "b" | "strong" => Some(tl::types::MessageEntityBold { offset, length }.into()),
                                "i" | "em" => Some(tl::types::MessageEntityItalic { offset, length }.into()),
                                "u" => Some(tl::types::MessageEntityUnderline { offset, length }.into()),
                                "s" | "strike" | "del" => Some(tl::types::MessageEntityStrike { offset, length }.into()),
                                "code" => Some(tl::types::MessageEntityCode { offset, length }.into()),
                                "pre" => Some(tl::types::MessageEntityPre { offset, length, language: String::new() }.into()),
                                "spoiler" => Some(tl::types::MessageEntitySpoiler { offset, length }.into()),
                                "blockquote" => Some(tl::types::MessageEntityBlockquote { collapsed: false, offset, length }.into()),
                                "blockquote-expandable" => Some(tl::types::MessageEntityBlockquote { collapsed: true, offset, length }.into()),
                                "a" => href.map(|url| tl::types::MessageEntityTextUrl { offset, length, url }.into()),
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
    InputMessage::new().text(text).fmt_entities(entities).link_preview(false)
}
async fn edit_html(msg: &Message, html: &str) -> anyhow::Result<()> {
    if msg.outgoing() && msg.edit(html_msg(html)).await.is_ok() { return Ok(()); }
    msg.reply(html_msg(html)).await?;
    Ok(())
}
async fn send_long_html(msg: &Message, html: &str) {
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in html.lines() {
        if cur.len() + line.len() + 1 > 3500 && !cur.is_empty() {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() { cur.push('\n'); }
        cur.push_str(line);
    }
    if !cur.is_empty() || chunks.is_empty() { chunks.push(cur); }
    for (i, c) in chunks.iter().enumerate() {
        if i == 0 {
            let _ = edit_html(msg, c).await;
        } else {
            let _ = msg.reply(html_msg(c)).await;
        }
    }
}

fn prefixes(ctx: &Ctx) -> Vec<String> {
    let parse = |v: &str| -> Vec<String> {
        v.trim().trim_matches('"')
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    };
    if let Ok(v) = std::env::var("MUSEGRAM_PREFIX") {
        let p = parse(&v);
        if !p.is_empty() { return p; }
    }
    if let Ok(env) = std::fs::read_to_string(ctx.root.join(".env")) {
        for line in env.lines() {
            if let Some(v) = line.trim().strip_prefix("MUSEGRAM_PREFIX=") {
                let p = parse(v);
                if !p.is_empty() { return p; }
            }
        }
    }
    vec![".".to_string()]
}

fn marked_of(id: PeerId) -> i64 {
    id.bot_api_dialog_id().unwrap_or_else(|| match id.kind() {
        PeerKind::User => id.bare_id_unchecked(),
        PeerKind::Chat => -id.bare_id_unchecked(),
        PeerKind::Channel => -(1_000_000_000_000 + id.bare_id_unchecked()),
    })
}
fn chat_marked(msg: &Message) -> i64 { marked_of(msg.peer_id()) }
fn sender_bare(msg: &Message) -> Option<i64> { msg.sender_id().map(|p| p.bare_id_unchecked()) }
fn peer_bare(msg: &Message) -> i64 { msg.peer_id().bare_id_unchecked() }
fn is_private(msg: &Message) -> bool { msg.peer_id().kind() == PeerKind::User }
fn is_saved(ctx: &Ctx, msg: &Message) -> bool { is_private(msg) && peer_bare(msg) == ctx.me_id }
fn self_ref() -> PeerRef { PeerId::self_user().to_ambient_ref() }

async fn peer_ref_of(msg: &Message) -> Option<PeerRef> {
    if let Ok(Some(r)) = msg.peer_ref().await { return Some(r); }
    if let Some(p) = msg.peer() {
        if let Ok(Some(r)) = p.to_ref().await { return Some(r); }
    }
    Some(msg.peer_id().to_ambient_ref())
}
async fn sender_ref_of(msg: &Message) -> Option<PeerRef> {
    if let Ok(Some(r)) = msg.sender_ref().await { return Some(r); }
    if let Some(p) = msg.sender() {
        if let Ok(Some(r)) = p.to_ref().await { return Some(r); }
    }
    msg.sender_id().map(|id| id.to_ambient_ref())
}
async fn get_reply(msg: &Message) -> Option<Message> {
    msg.get_reply().await.ok().flatten()
}

fn peer_ref_from_marked(n: i64) -> Option<PeerRef> {
    if let Some(id) = PeerId::from_bot_api_dialog_id(n) {
        return Some(id.to_ambient_ref());
    }
    let s = n.to_string();
    if n > 0 && s.starts_with("100") && s.len() > 3 {
        if let Ok(bare) = s[3..].parse::<i64>() {
            return PeerId::channel(bare).map(|id| id.to_ambient_ref());
        }
    }
    None
}

/// 目标字符串（数字 marked id / @用户名 / 用户名 / me）-> (PeerRef, Option<Peer>)
async fn resolve_target(ctx: &Ctx, target: &str) -> Result<(PeerRef, Option<Peer>), String> {
    let t = target.trim();
    if t == "me" || t.eq_ignore_ascii_case("self") {
        return Ok((self_ref(), None));
    }
    if let Ok(n) = t.parse::<i64>() {
        if n == ctx.me_id { return Ok((self_ref(), None)); }
        let r = peer_ref_from_marked(n).ok_or_else(|| format!("无效的对话 ID: {t}"))?;
        // 尽量经 dialogs 拿到带 access_hash 的 ref
        let mut dialogs = ctx.client.iter_dialogs();
        let mut scanned = 0;
        while scanned < 500 {
            match dialogs.next().await {
                Ok(Some(d)) => {
                    scanned += 1;
                    if marked_of(d.peer_id()) == n { return Ok((d.peer_ref(), None)); }
                }
                _ => break,
            }
        }
        return Ok((r, None));
    }
    let name = t.trim_start_matches('@');
    match ctx.client.resolve_username(name).await {
        Ok(Some(peer)) => {
            let r = peer.to_ref().await.ok().flatten()
                .ok_or_else(|| format!("无法获取 @{name} 的 peer ref"))?;
            Ok((r, Some(peer)))
        }
        Ok(None) => Err(format!("用户名 @{name} 不存在或未被占用")),
        Err(e) => Err(friendly_err(&e.to_string())),
    }
}

fn friendly_err(e: &str) -> String {
    if let Some(sec) = flood_wait_secs(e) {
        return format!("触发限流（FLOOD_WAIT），请 {sec} 秒后再试");
    }
    let up = e.to_uppercase();
    if up.contains("USERNAME_NOT_OCCUPIED") || up.contains("USERNAME_INVALID") {
        "用户名不存在或无效".into()
    } else if up.contains("PEER_ID_INVALID") || up.contains("USER_ID_INVALID") {
        "目标 ID 无效或无法访问（可能需要先有共同群/对话）".into()
    } else if up.contains("CHANNEL_PRIVATE") {
        "频道/群组为私有或无访问权限".into()
    } else if up.contains("AUTH_KEY") || up.contains("SESSION_REVOKED") {
        "登录态失效，请重新登录".into()
    } else if up.contains("CHAT_ADMIN_REQUIRED") || up.contains("ADMIN_RANK") {
        format!("权限不足：{e}")
    } else {
        e.to_string()
    }
}
fn flood_wait_secs(e: &str) -> Option<i64> {
    let up = e.to_uppercase();
    for key in ["FLOOD_WAIT_", "FLOOD_PREMIUM_WAIT_"] {
        if let Some(pos) = up.find(key) {
            let rest = &up[pos + key.len()..];
            let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = num.parse::<i64>() { return Some(n); }
        }
    }
    None
}

fn raw_user_of(peer: &Peer) -> Option<tl::types::User> {
    match peer {
        Peer::User(u) => match &u.raw {
            tl::enums::User::User(x) => Some(x.clone()),
            tl::enums::User::Empty(_) => None,
        },
        _ => None,
    }
}
fn user_display(u: &tl::types::User) -> String {
    let first = u.first_name.clone().unwrap_or_default();
    let last = u.last_name.clone().unwrap_or_default();
    let name = format!("{first} {last}").trim().to_string();
    if name.is_empty() { u.id.to_string() } else { name }
}
fn peer_display(peer: &Peer) -> String {
    peer.name().map(|s| s.to_string())
        .unwrap_or_else(|| peer.id().bare_id_unchecked().to_string())
}
fn all_usernames(peer: &Peer) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(u) = peer.username() { out.push(u.to_string()); }
    for u in peer.usernames() {
        if !out.iter().any(|x| x == u) { out.push(u.to_string()); }
    }
    out
}

/// users.getFullUser -> (full, users)
async fn full_user(ctx: &Ctx, pref: PeerRef)
    -> Option<(tl::types::UserFull, Vec<tl::enums::User>)>
{
    let res = ctx.client.invoke(&tl::functions::users::GetFullUser { id: pref.into() }).await.ok()?;
    let tl::enums::users::UserFull::Full(res) = res;
    let tl::enums::UserFull::Full(full) = res.full_user;
    Some((full, res.users))
}
fn find_raw_user(users: &[tl::enums::User], id: i64) -> Option<tl::types::User> {
    users.iter().find_map(|u| match u {
        tl::enums::User::User(x) if x.id == id => Some(x.clone()),
        _ => None,
    })
}

// ---- pmcaptcha/keyword 共用的处置原语 ----
async fn tg_block(ctx: &Ctx, pref: PeerRef) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..3 {
        match ctx.client.invoke(&tl::functions::contacts::Block { my_stories_from: false, id: pref.into() }).await {
            Ok(_) => return Ok(()),
            Err(e) => {
                last = e.to_string();
                if let Some(sec) = flood_wait_secs(&last) {
                    tokio::time::sleep(Duration::from_secs(sec.min(3600) as u64)).await;
                    continue;
                }
                break;
            }
        }
    }
    Err(last)
}
async fn tg_unblock(ctx: &Ctx, pref: PeerRef) {
    let _ = ctx.client.invoke(&tl::functions::contacts::Unblock { my_stories_from: false, id: pref.into() }).await;
}
async fn tg_report_spam(ctx: &Ctx, pref: PeerRef) -> bool {
    if ctx.client.invoke(&tl::functions::account::ReportPeer {
        peer: pref.into(),
        reason: tl::enums::ReportReason::InputReportReasonSpam,
        message: "陌生人骚扰诈骗".into(),
    }).await.is_ok() { return true; }
    ctx.client.invoke(&tl::functions::messages::ReportSpam { peer: pref.into() }).await.is_ok()
}
async fn tg_archive(ctx: &Ctx, pref: PeerRef, archive: bool) {
    let _ = ctx.client.invoke(&tl::functions::folders::EditPeerFolders {
        folder_peers: vec![tl::types::InputFolderPeer {
            peer: pref.into(),
            folder_id: if archive { 1 } else { 0 },
        }.into()],
    }).await;
}
async fn tg_mute(ctx: &Ctx, pref: PeerRef, mute: bool) {
    let _ = ctx.client.invoke(&tl::functions::account::UpdateNotifySettings {
        peer: tl::types::InputNotifyPeer { peer: pref.into() }.into(),
        settings: tl::types::InputPeerNotifySettings {
            show_previews: Some(!mute),
            silent: Some(mute),
            mute_until: Some(if mute { 2_147_483_647 } else { 0 }),
            sound: None,
            stories_muted: None,
            stories_hide_sender: None,
            stories_sound: None,
        }.into(),
    }).await;
}
async fn tg_delete_history(ctx: &Ctx, pref: PeerRef) {
    for _ in 0..100 {
        match ctx.client.invoke(&tl::functions::messages::DeleteHistory {
            just_clear: false,
            revoke: true,
            peer: pref.into(),
            max_id: 0,
            min_date: None,
            max_date: None,
        }).await {
            Ok(tl::enums::messages::AffectedHistory::History(h)) => {
                if h.offset <= 0 { break; }
            }
            Err(_) => break,
        }
    }
}
async fn delete_msgs(ctx: &Ctx, pref: PeerRef, ids: &[i32]) {
    if ids.is_empty() { return; }
    for chunk in ids.chunks(100) {
        let _ = ctx.client.delete_messages(pref, chunk).await;
    }
}
async fn forward_drop_author(ctx: &Ctx, dest: PeerRef, ids: &[i32], src: PeerRef) -> Result<usize, String> {
    let mut done = 0usize;
    for chunk in ids.chunks(100) {
        let random_id: Vec<i64> = chunk.iter().map(|_| rand::random::<i64>()).collect();
        ctx.client.invoke(&tl::functions::messages::ForwardMessages {
            silent: false,
            background: false,
            with_my_score: false,
            drop_author: true,
            drop_media_captions: false,
            from_peer: src.into(),
            id: chunk.to_vec(),
            random_id,
            to_peer: dest.into(),
            top_msg_id: None,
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
        }).await.map_err(|e| friendly_err(&e.to_string()))?;
        done += chunk.len();
    }
    Ok(done)
}
async fn pin_msg(ctx: &Ctx, pref: PeerRef, id: i32, notify: bool) {
    let _ = ctx.client.invoke(&tl::functions::messages::UpdatePinnedMessage {
        silent: !notify,
        unpin: false,
        pm_oneside: false,
        peer: pref.into(),
        id,
    }).await;
}

async fn run_cmd(prog: &str, args: &[String], cwd: Option<&Path>, timeout: Duration)
    -> anyhow::Result<(i32, String, String)>
{
    let mut c = tokio::process::Command::new(prog);
    c.args(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    if let Some(d) = cwd { c.current_dir(d); }
    let out = tokio::time::timeout(timeout, c.output()).await
        .map_err(|_| anyhow::anyhow!("{prog} 执行超时"))??;
    Ok((out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string()))
}
fn which(prog: &str) -> bool {
    std::env::var_os("PATH").map(|paths| {
        std::env::split_paths(&paths).any(|p| p.join(prog).is_file())
    }).unwrap_or(false)
}

/// 切分参数：支持双引号包裹
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut has = false;
    for ch in s.chars() {
        match ch {
            '"' => { in_q = !in_q; has = true; }
            c if c.is_whitespace() && !in_q => {
                if has || !cur.is_empty() { out.push(std::mem::take(&mut cur)); has = false; }
            }
            c => { cur.push(c); has = true; }
        }
    }
    if has || !cur.is_empty() { out.push(cur); }
    out
}
fn first_word(s: &str) -> (&str, &str) {
    let s = s.trim();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], s[i..].trim()),
        None => (s, ""),
    }
}

// ---- JSON helpers ----
fn obj_mut(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() { *v = json!({}); }
    v.as_object_mut().unwrap()
}
fn jstr(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn ji64(v: &Value, key: &str, def: i64) -> i64 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(def)
}
fn jbool(v: &Value, key: &str, def: bool) -> bool {
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(def)
}
fn jarr(v: &Value, key: &str) -> Vec<Value> {
    v.get(key).and_then(|x| x.as_array()).cloned().unwrap_or_default()
}
fn jarr_i64(v: &Value, key: &str) -> Vec<i64> {
    jarr(v, key).iter().filter_map(|x| x.as_i64()).collect()
}
fn jarr_str(v: &Value, key: &str) -> Vec<String> {
    jarr(v, key).iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()
}
fn fmt_ts_min(ts_s: i64) -> String {
    chrono::DateTime::from_timestamp(ts_s + 8 * 3600, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

fn media_label(msg: &Message) -> Option<&'static str> {
    match msg.media()? {
        Media::Photo(_) => Some("[图片]"),
        Media::Sticker(_) => Some("[贴纸]"),
        Media::Dice(_) => Some("[骰子]"),
        Media::Contact(_) => Some("[联系人]"),
        Media::Poll(_) => Some("[投票]"),
        Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_) => Some("[位置]"),
        Media::WebPage(_) => None,
        Media::Document(d) => {
            let mime = d.mime_type().unwrap_or("");
            let mut label = "[文档]";
            if let Some(tl::enums::Document::Document(doc)) = &d.raw.document {
                for a in &doc.attributes {
                    match a {
                        tl::enums::DocumentAttribute::Audio(x) => {
                            label = if x.voice { "[语音]" } else { "[音频]" };
                        }
                        tl::enums::DocumentAttribute::Video(x) => {
                            label = if x.round_message { "[视频消息]" } else { "[视频]" };
                        }
                        tl::enums::DocumentAttribute::Animated => label = "[动画]",
                        tl::enums::DocumentAttribute::Sticker(_) => label = "[贴纸]",
                        _ => {}
                    }
                }
            }
            if label == "[文档]" {
                if mime.starts_with("video/") { label = "[视频]"; }
                else if mime.starts_with("audio/") { label = "[音频]"; }
                else if mime.starts_with("image/") { label = "[图片]"; }
            }
            Some(label)
        }
        _ => Some("[媒体]"),
    }
}
fn doc_size(msg: &Message) -> Option<u64> {
    match msg.media()? {
        Media::Document(d) => d.size().map(|s| s as u64),
        Media::Sticker(s) => s.document.size().map(|x| x as u64),
        Media::Photo(p) => p.size().map(|s| s as u64),
        _ => None,
    }
}
fn sanitize_filename(name: &str) -> String {
    let base = name.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("file");
    let cleaned: String = base.chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() { "file".into() } else { trunc_plain(&cleaned, 128) }
}
async fn send_file_html(ctx: &Ctx, peer: PeerRef, path: &Path, caption_html: &str)
    -> anyhow::Result<Message>
{
    let uploaded = ctx.client.upload_file(path).await?;
    let (text, entities) = html_parse(caption_html);
    Ok(ctx.client.send_message(peer,
        InputMessage::new().text(text).fmt_entities(entities).document(uploaded)).await?)
}


/// run_cmd 的秒超时/String 结果适配（插件区统一用这个）
async fn run_cmd_t(prog: &str, args: &[String], secs: u64) -> Result<String, String> {
    match run_cmd(prog, args, None, Duration::from_secs(secs)).await {
        Ok((0, out, _)) => Ok(out),
        Ok((_, out, err)) => Err(if err.trim().is_empty() { out } else { err }),
        Err(e) => Err(e.to_string()),
    }
}

// ---------------------------------------------------------------- his
struct His;
const HIS_HELP: &str = "📜 <b>his - 查询用户在本群的历史消息</b>\n\n\
• 回复某人消息 + <code>.his</code> - 最近 30 条\n\
• 回复 + <code>.his &lt;数量&gt;</code> - 指定数量（上限 100）\n\
• <code>.his &lt;@用户名/ID&gt; [数量]</code>\n\
• <code>.his help</code> - 本帮助";

#[async_trait]
impl Plugin for His {
    fn name(&self) -> &'static str { "his" }
    fn desc(&self) -> &'static str { "查询用户在本聊天的历史消息" }
    fn commands(&self) -> &'static [&'static str] { &["his"] }
    fn help(&self) -> String { HIS_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let args = split_args(cmd.args);
        if args.first().map(|s| s == "help" || s == "h").unwrap_or(false) {
            return edit_html(cmd.msg, HIS_HELP).await;
        }
        if args.len() > 2 {
            return edit_html(cmd.msg, "❌ 参数过多，用法：<code>.his [@用户名/ID] [数量]</code>").await;
        }
        let reply = get_reply(cmd.msg).await;
        let (target_bare, target_label, count): (i64, String, usize) = match args.len() {
            0 => {
                let Some(r) = &reply else {
                    return edit_html(cmd.msg, "❌ 请回复目标用户的消息，或带上 @用户名/ID").await;
                };
                let Some(id) = sender_bare(r) else {
                    return edit_html(cmd.msg, "❌ 无法获取被回复消息的发送者").await;
                };
                let label = r.sender().map(peer_display).unwrap_or_else(|| id.to_string());
                (id, label, 30)
            }
            1 => {
                if let Ok(n) = args[0].parse::<i64>() {
                    if let Some(r) = &reply {
                        if n > 0 && n <= 100 {
                            let Some(id) = sender_bare(r) else {
                                return edit_html(cmd.msg, "❌ 无法获取被回复消息的发送者").await;
                            };
                            let label = r.sender().map(peer_display).unwrap_or_else(|| id.to_string());
                            (id, label, n as usize)
                        } else if reply.is_some() && args[0].chars().all(|c| c.is_ascii_digit()) && n <= 1000 {
                            return edit_html(cmd.msg, "❌ 数量需在 1-100 之间").await;
                        } else {
                            (n, n.to_string(), 30)
                        }
                    } else {
                        (n, n.to_string(), 30)
                    }
                } else {
                    match resolve_target(ctx, &args[0]).await {
                        Ok((pref, peer)) => {
                            let id = pref.id.bare_id_unchecked();
                            let label = peer.as_ref().map(peer_display).unwrap_or_else(|| args[0].clone());
                            (id, label, 30)
                        }
                        Err(e) => return edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                    }
                }
            }
            _ => {
                let Ok(n) = args[1].parse::<i64>() else {
                    return edit_html(cmd.msg, "❌ 数量必须是数字").await;
                };
                if !(1..=100).contains(&n) {
                    return edit_html(cmd.msg, "❌ 数量需在 1-100 之间").await;
                }
                if let Ok(id) = args[0].parse::<i64>() {
                    (id, id.to_string(), n as usize)
                } else {
                    match resolve_target(ctx, &args[0]).await {
                        Ok((pref, peer)) => {
                            let id = pref.id.bare_id_unchecked();
                            let label = peer.as_ref().map(peer_display).unwrap_or_else(|| args[0].clone());
                            (id, label, n as usize)
                        }
                        Err(e) => return edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                    }
                }
            }
        };
        let Some(pref) = peer_ref_of(cmd.msg).await else {
            return edit_html(cmd.msg, "❌ 无法解析当前对话").await;
        };
        let chat_username = cmd.msg.peer().and_then(|p| p.username().map(|s| s.to_string()));
        let marked = chat_marked(cmd.msg);
        let mut found: Vec<Message> = Vec::new();
        let mut scanned = 0usize;
        let mut iter = ctx.client.iter_messages(pref).limit(5000);
        loop {
            match iter.next().await {
                Ok(Some(m)) => {
                    scanned += 1;
                    if sender_bare(&m) == Some(target_bare) {
                        found.push(m);
                        if found.len() >= count { break; }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    return edit_html(cmd.msg, &format!("❌ 查询失败：{}", esc(&friendly_err(&e.to_string())))).await;
                }
            }
        }
        let mut out = format!("📜 <b>{}</b> 在本聊天的最近 {} 条消息（请求 {} 条，扫描 {} 条）\n",
            esc(&target_label), found.len(), count, scanned);
        if found.is_empty() {
            out.push_str("\n未找到该用户的消息（扫描上限 5000 条）。");
        }
        for m in &found {
            let label = media_label(m).unwrap_or("");
            let text = trunc(m.text(), 50);
            let body = if label.is_empty() { esc(&text) }
                else if text.is_empty() { label.to_string() }
                else { format!("{label} {}", esc(&text)) };
            let link = if let Some(u) = &chat_username {
                format!(" <a href=\"https://t.me/{}/{}\">↗</a>", esc(u), m.id())
            } else if marked < -1_000_000_000_000 {
                format!(" <a href=\"https://t.me/c/{}/{}\">↗</a>", -marked - 1_000_000_000_000, m.id())
            } else { String::new() };
            out.push_str(&format!("\n<code>{}</code> {}{}", fmt_ts_min(m.date().as_second()), body, link));
        }
        send_long_html(cmd.msg, &out).await;
        Ok(())
    }
}

// ---------------------------------------------------------------- ids
#[derive(Default)]
struct Ids { cache: Mutex<HashMap<String, (i64, String)>> }
const IDS_HELP: &str = "🆔 <b>ids - 查询用户/群组/频道信息</b>\n\n\
• <code>.ids</code> - 自己（回复某人则查对方）\n\
• <code>.ids &lt;@用户名/ID/t.me链接&gt;</code>\n\
• <code>.ids help</code> - 本帮助";

fn estimate_reg_month(id: i64) -> Option<String> {
    // 粗粒度 ID->注册年月估算表（非原版 59 点表，结果标注估算）
    const PTS: &[(i64, i32, i32)] = &[
        (10_000, 2013, 8), (1_000_000, 2014, 1), (10_000_000, 2014, 12),
        (50_000_000, 2016, 6), (100_000_000, 2017, 6), (200_000_000, 2018, 6),
        (400_000_000, 2019, 6), (700_000_000, 2020, 3), (1_000_000_000, 2020, 12),
        (1_500_000_000, 2021, 9), (2_000_000_000, 2022, 6), (3_000_000_000, 2022, 12),
        (5_000_000_000, 2023, 6), (6_000_000_000, 2024, 1), (7_000_000_000, 2024, 9),
        (8_000_000_000, 2025, 6),
    ];
    if id <= 0 { return None; }
    let to_months = |y: i32, m: i32| y * 12 + m;
    for w in PTS.windows(2) {
        let (id0, y0, m0) = w[0];
        let (id1, y1, m1) = w[1];
        if id >= id0 && id <= id1 {
            let frac = (id - id0) as f64 / (id1 - id0).max(1) as f64;
            let total = to_months(y0, m0) as f64
                + frac * (to_months(y1, m1) - to_months(y0, m0)) as f64;
            let total = total.round() as i32;
            return Some(format!("{:04}-{:02}", total / 12, (total % 12).max(1)));
        }
    }
    PTS.last().map(|(_, y, m)| format!("{y:04}-{m:02} 之后"))
}
fn status_text(u: &tl::types::User) -> String {
    match &u.status {
        Some(tl::enums::UserStatus::Online(_)) => "在线".into(),
        Some(tl::enums::UserStatus::Offline(x)) => format!("离线（{}）", fmt_ts_min(x.was_online as i64)),
        Some(tl::enums::UserStatus::Recently(_)) => "最近在线".into(),
        Some(tl::enums::UserStatus::LastWeek(_)) => "一周内在线".into(),
        Some(tl::enums::UserStatus::LastMonth(_)) => "一月内在线".into(),
        _ => "未知".into(),
    }
}

#[async_trait]
impl Plugin for Ids {
    fn name(&self) -> &'static str { "ids" }
    fn desc(&self) -> &'static str { "查询用户/群组/频道信息" }
    fn commands(&self) -> &'static [&'static str] { &["ids"] }
    fn help(&self) -> String { IDS_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        if arg == "help" || arg == "h" {
            return edit_html(cmd.msg, IDS_HELP).await;
        }
        // 归一化目标
        let mut target = arg.to_string();
        if let Some(rest) = target.strip_prefix("tg://user?id=") {
            target = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        } else if target.contains("t.me/") {
            if let Some(pos) = target.find("t.me/") {
                target = target[pos + 5..].split(['/', '?', ' ']).next().unwrap_or("").to_string();
            }
        }
        let cache_key = if target.is_empty() {
            match get_reply(cmd.msg).await {
                Some(r) => format!("reply:{}", sender_bare(&r).unwrap_or(0)),
                None => format!("self:{}", ctx.me_id),
            }
        } else { target.to_lowercase() };
        let cached = {
            let cache = self.cache.lock().unwrap();
            cache.get(&cache_key).filter(|(ts, _)| now_s() - ts < 60).map(|(_, t)| t.clone())
        };
        if let Some(text) = cached {
            let text = format!("{text}\n<i>（60 秒缓存）</i>");
            send_long_html(cmd.msg, &text).await;
            return Ok(());
        }
        let (pref, peer_opt): (PeerRef, Option<Peer>) = if target.is_empty() {
            match get_reply(cmd.msg).await {
                Some(r) => {
                    let Some(sr) = sender_ref_of(&r).await else {
                        return edit_html(cmd.msg, "❌ 无法获取被回复消息的发送者").await;
                    };
                    (sr, r.sender().cloned())
                }
                None => (self_ref(), None),
            }
        } else {
            match resolve_target(ctx, &target).await {
                Ok(x) => x,
                Err(e) => return edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
            }
        };
        let peer: Peer = match peer_opt {
            Some(p) => p,
            None => match ctx.client.resolve_peer(pref).await {
                Ok(p) => p,
                Err(e) => {
                    return edit_html(cmd.msg, &format!("❌ {}", esc(&friendly_err(&e.to_string())))).await;
                }
            },
        };
        let bare = peer.id().bare_id_unchecked();
        let marked = marked_of(peer.id());
        let usernames = all_usernames(&peer);
        let uname_line = if usernames.is_empty() { "无".to_string() }
            else { usernames.iter().map(|u| format!("@{}", esc(u))).collect::<Vec<_>>().join(" ") };
        let mut out = String::new();
        match &peer {
            Peer::User(u) => {
                let raw = raw_user_of(&peer);
                let full = full_user(ctx, pref).await;
                let raw = full.as_ref()
                    .and_then(|(_, users)| find_raw_user(users, bare))
                    .or(raw);
                let Some(raw) = raw else {
                    return edit_html(cmd.msg, "❌ 无法获取用户信息").await;
                };
                out.push_str(&format!("👤 <b>{}</b>\n", esc(&user_display(&raw))));
                out.push_str(&format!("用户名：{uname_line}\nID：<code>{bare}</code>\n"));
                let mut tags: Vec<&str> = Vec::new();
                if raw.bot { tags.push("Bot"); }
                if raw.verified { tags.push("已认证"); }
                if raw.premium { tags.push("Premium"); }
                if raw.scam { tags.push("Scam"); }
                if raw.fake { tags.push("Fake"); }
                if raw.deleted { tags.push("已注销"); }
                if raw.restricted { tags.push("受限"); }
                if !tags.is_empty() { out.push_str(&format!("标签：{}\n", tags.join(" / "))); }
                if let Some((f, _)) = &full {
                    let tl::enums::PeerSettings::Settings(settings) = &f.settings;
                    let reg = settings.registration_month.clone();
                    if let Some(rm) = reg {
                        // 官方格式 MM.YYYY
                        let parts: Vec<&str> = rm.split('.').collect();
                        if parts.len() == 2 {
                            out.push_str(&format!("注册时间：{}-{}\n", parts[1], parts[0]));
                        } else {
                            out.push_str(&format!("注册时间：{}\n", esc(&rm)));
                        }
                    } else if let Some(est) = estimate_reg_month(bare) {
                        out.push_str(&format!("注册时间：约 {est}（估算）\n"));
                    }
                    out.push_str(&format!("共同群组：{}\n", f.common_chats_count));
                    if f.blocked { out.push_str("状态：已被你拉黑\n"); }
                    if let Some(about) = &f.about {
                        if !about.is_empty() {
                            out.push_str(&format!("简介：{}\n", esc(&trunc(about, 200))));
                        }
                    }
                } else if let Some(est) = estimate_reg_month(bare) {
                    out.push_str(&format!("注册时间：约 {est}（估算）\n"));
                }
                match u.photo() {
                    Some(p) => out.push_str(&format!("头像 DC：{}\n", p.dc_id)),
                    None => out.push_str("头像：无\n"),
                }
                out.push_str(&format!("在线状态：{}\n", status_text(&raw)));
                if raw.contact { out.push_str("联系人：是\n"); }
                if raw.mutual_contact { out.push_str("双向联系人：是\n"); }
                if let Some(phone) = &raw.phone {
                    if !phone.is_empty() { out.push_str(&format!("电话：+{}\n", esc(phone))); }
                }
                // 群内加入时间
                if cmd.msg.peer_id().kind() == PeerKind::Channel {
                    if let Some(chat_ref) = peer_ref_of(cmd.msg).await {
                        if let Ok(tl::enums::channels::ChannelParticipant::Participant(p)) =
                            ctx.client.invoke(&tl::functions::channels::GetParticipant {
                                channel: chat_ref.into(),
                                participant: pref.into(),
                            }).await
                        {
                            let date = match &p.participant {
                                tl::enums::ChannelParticipant::Participant(x) => Some(x.date),
                                tl::enums::ChannelParticipant::ParticipantSelf(x) => Some(x.date),
                                tl::enums::ChannelParticipant::Admin(x) => Some(x.date),
                                _ => None,
                            };
                            if let Some(d) = date {
                                out.push_str(&format!("加入本群：{}\n", fmt_ts_min(d as i64)));
                            }
                        }
                    }
                }
                out.push_str(&format!("\n<a href=\"tg://user?id={bare}\">打开资料</a> · <a href=\"tg://openmessage?user_id={bare}\">发消息</a>"));
                if let Some(first) = usernames.first() {
                    out.push_str(&format!(" · <a href=\"https://t.me/{}\">t.me/{}</a>", esc(first), esc(first)));
                }
            }
            Peer::Group(g) => {
                let mega = g.is_megagroup();
                out.push_str(&format!("{} <b>{}</b>\n", "👥",
                    esc(g.title().unwrap_or(""))));
                out.push_str(&format!("类型：{}\n用户名：{uname_line}\nID：<code>{marked}</code>\n",
                    if mega { "超级群组" } else { "普通群组" }));
                if let tl::enums::Chat::Channel(c) = &g.raw {
                    out.push_str(&format!("创建时间：{}\n", fmt_ts_min(c.date as i64)));
                    if let Some(n) = c.participants_count {
                        out.push_str(&format!("成员数：{n}\n"));
                    }
                    let mut tags = Vec::new();
                    if c.verified { tags.push("已认证"); }
                    if c.scam { tags.push("Scam"); }
                    if c.fake { tags.push("Fake"); }
                    if !tags.is_empty() { out.push_str(&format!("标签：{}\n", tags.join(" / "))); }
                }
                if let Some(p) = g.photo() {
                    out.push_str(&format!("头像 DC：{}\n", p.dc_id));
                }
                if mega {
                    if let Ok(f) =
                        ctx.client.invoke(&tl::functions::channels::GetFullChannel {
                            channel: pref.into(),
                        }).await
                    {
                        let tl::enums::messages::ChatFull::Full(mf) = &f;
                        if let tl::enums::ChatFull::ChannelFull(cf) = &mf.full_chat {
                            if !cf.about.is_empty() {
                                out.push_str(&format!("简介：{}\n", esc(&trunc(&cf.about, 200))));
                            }
                            if let Some(n) = cf.participants_count {
                                out.push_str(&format!("成员数：{n}\n"));
                            }
                        }
                    }
                }
                if let Some(first) = usernames.first() {
                    out.push_str(&format!("\n<a href=\"https://t.me/{}\">t.me/{}</a>", esc(first), esc(first)));
                }
            }
            Peer::Channel(c) => {
                out.push_str(&format!("📢 <b>{}</b>\n", esc(c.title())));
                out.push_str(&format!("类型：频道\n用户名：{uname_line}\nID：<code>{marked}</code>\n"));
                out.push_str(&format!("创建时间：{}\n", fmt_ts_min(c.raw.date as i64)));
                if let Some(n) = c.raw.participants_count {
                    out.push_str(&format!("订阅者：{n}\n"));
                }
                let mut tags = Vec::new();
                if c.raw.verified { tags.push("已认证"); }
                if c.raw.scam { tags.push("Scam"); }
                if c.raw.fake { tags.push("Fake"); }
                if !tags.is_empty() { out.push_str(&format!("标签：{}\n", tags.join(" / "))); }
                if let Some(p) = c.photo() {
                    out.push_str(&format!("头像 DC：{}\n", p.dc_id));
                }
                if let Ok(f) =
                    ctx.client.invoke(&tl::functions::channels::GetFullChannel {
                        channel: pref.into(),
                    }).await
                {
                    let tl::enums::messages::ChatFull::Full(mf) = &f;
                    if let tl::enums::ChatFull::ChannelFull(cf) = &mf.full_chat {
                        if !cf.about.is_empty() {
                            out.push_str(&format!("简介：{}\n", esc(&trunc(&cf.about, 200))));
                        }
                        if let Some(n) = cf.participants_count {
                            out.push_str(&format!("订阅者：{n}\n"));
                        }
                    }
                }
                if let Some(first) = usernames.first() {
                    out.push_str(&format!("\n<a href=\"https://t.me/{}\">t.me/{}</a>", esc(first), esc(first)));
                }
            }
            Peer::Community(_) => {
                out.push_str(&format!("🏘 <b>{}</b>\nID：<code>{marked}</code>",
                    esc(peer.name().unwrap_or(""))));
            }
        }
        {
            let mut cache = self.cache.lock().unwrap();
            if cache.len() >= 100 { cache.clear(); }
            cache.insert(cache_key, (now_s(), out.clone()));
        }
        send_long_html(cmd.msg, &out).await;
        Ok(())
    }
}

// ---------------------------------------------------------------- listusernames
struct ListUsernames;
#[async_trait]
impl Plugin for ListUsernames {
    fn name(&self) -> &'static str { "listusernames" }
    fn desc(&self) -> &'static str { "列出自己管理的公开频道/群组用户名" }
    fn commands(&self) -> &'static [&'static str] { &["listusernames"] }
    fn help(&self) -> String {
        "📋 <b>listusernames</b> - 列出自己管理的公开频道与群组及其用户名\n用法：<code>.listusernames</code>".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let res = ctx.client.invoke(&tl::functions::channels::GetAdminedPublicChannels {
            by_location: false,
            check_limit: false,
            for_personal: false,
            for_community_peer: false,
        }).await;
        let chats = match res {
            Ok(tl::enums::messages::Chats::Chats(c)) => c.chats,
            Ok(tl::enums::messages::Chats::Slice(c)) => c.chats,
            Err(e) => {
                return edit_html(cmd.msg, &format!("❌ {}", esc(&friendly_err(&e.to_string())))).await;
            }
        };
        let mut channels: Vec<String> = Vec::new();
        let mut groups: Vec<String> = Vec::new();
        for chat in &chats {
            if let tl::enums::Chat::Channel(c) = chat {
                let uname = c.username.as_deref()
                    .map(|u| format!("@{}", esc(u))).unwrap_or_else(|| "无用户名".into());
                let line = format!("• {} {} <code>{}</code>", esc(&c.title), uname, c.id);
                if c.broadcast { channels.push(line); } else { groups.push(line); }
            }
        }
        if channels.is_empty() && groups.is_empty() {
            return edit_html(cmd.msg, "📋 没有管理中的公开频道/群组").await;
        }
        let mut out = String::from("📋 <b>我管理的公开频道/群组</b>\n");
        if !channels.is_empty() {
            out.push_str(&format!("\n📢 <b>频道（{}）</b>\n{}\n", channels.len(), channels.join("\n")));
        }
        if !groups.is_empty() {
            out.push_str(&format!("\n👥 <b>群组（{}）</b>\n{}\n", groups.len(), groups.join("\n")));
        }
        out.push_str(&format!("\n共 {} 个（频道 {} / 群组 {}）",
            channels.len() + groups.len(), channels.len(), groups.len()));
        send_long_html(cmd.msg, &out).await;
        Ok(())
    }
}

// ---------------------------------------------------------------- keyword
// 原版 SQLite assets/keyword/keyword.db；Rust 无 SQLite 依赖，改 JSON Store
// assets/keyword/keyword.json（.jsonl），旧 .db 不直读（交付报告注明）。
const KEYWORD_PATH: &str = "assets/keyword/keyword.json";
#[derive(Default)]
struct Keyword { cooldown: Mutex<HashMap<String, i64>> }
const KEYWORD_HELP: &str = "🔑 <b>keyword - 关键词自动回复/处置</b>\n\n\
添加任务（段间用单独一行 <code>+++</code> 分隔）：\n\
<code>.keyword 关键词\n+++\n回复内容\n+++\n[include|exact|regexp] [case] [ignore_forward]\n+++\n[delete] [ban秒] [restrict秒]\n+++\n[回复延迟删除秒]\n+++\n[源消息延迟删除秒]</code>\n\n\
• <code>.keyword list [all]</code> - 任务列表\n\
• <code>.keyword rm 1,2,3</code> - 删除任务\n\
• <code>.keyword alias [chat_id|rm]</code> - 本群继承另一群任务\n\
回复变量：$mention $code_id $code_name $delay_delete（各替换首次）";

fn keyword_data(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(KEYWORD_PATH);
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    o.entry("tasks").or_insert_with(|| json!([]));
    o.entry("alias").or_insert_with(|| json!({}));
    if !o.contains_key("enabled") {
        let has_tasks = o.get("tasks").and_then(|t| t.as_array()).map(|a| !a.is_empty()).unwrap_or(false);
        o.insert("enabled".into(), json!(has_tasks));
    }
    o.entry("cooldown_sec").or_insert_with(|| json!(5));
    o.entry("next_id").or_insert_with(|| json!(1));
    v
}
fn keyword_save(ctx: &Ctx, v: Value) { let _ = ctx.store.set(KEYWORD_PATH, v); }

#[async_trait]
impl Plugin for Keyword {
    fn name(&self) -> &'static str { "keyword" }
    fn desc(&self) -> &'static str { "关键词自动回复/删除/封禁" }
    fn commands(&self) -> &'static [&'static str] { &["keyword"] }
    fn help(&self) -> String { KEYWORD_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        let marked = chat_marked(cmd.msg);
        if arg.is_empty() || arg == "help" || arg == "h" {
            return edit_html(cmd.msg, KEYWORD_HELP).await;
        }
        let (sub, rest) = first_word(arg);
        let mut data = keyword_data(ctx);
        match sub {
            "list" => {
                let all = rest.trim() == "all";
                let tasks = jarr(&data, "tasks");
                let mut lines = Vec::new();
                for t in &tasks {
                    let cid = ji64(t, "cid", 0);
                    if !all && cid != marked { continue; }
                    lines.push(format!("<code>#{}</code> [{}] {} → {}{}",
                        ji64(t, "task_id", 0), cid,
                        esc(&trunc(&jstr(t, "key"), 40)),
                        esc(&trunc(&jstr(t, "msg"), 40)),
                        if jbool(t, "regexp", false) { " (regexp)" }
                        else if jbool(t, "exact", false) { " (exact)" } else { "" }));
                }
                if lines.is_empty() {
                    return edit_html(cmd.msg, "🔑 暂无关键词任务").await;
                }
                send_long_html(cmd.msg, &format!("🔑 <b>关键词任务（{}）</b>\n{}",
                    lines.len(), lines.join("\n"))).await;
                Ok(())
            }
            "rm" => {
                let ids: HashSet<i64> = rest.split(',')
                    .filter_map(|s| s.trim().parse::<i64>().ok()).collect();
                if ids.is_empty() {
                    return edit_html(cmd.msg, "❌ 用法：<code>.keyword rm 1,2,3</code>").await;
                }
                let before = jarr(&data, "tasks").len();
                let tasks: Vec<Value> = jarr(&data, "tasks").into_iter()
                    .filter(|t| !ids.contains(&ji64(t, "task_id", 0))).collect();
                let removed = before - tasks.len();
                obj_mut(&mut data).insert("tasks".into(), json!(tasks));
                keyword_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 已删除 {removed} 个任务")).await
            }
            "alias" => {
                let r = rest.trim();
                if r.is_empty() {
                    let cur = data.get("alias")
                        .and_then(|a| a.get(marked.to_string()))
                        .and_then(|x| x.as_i64());
                    return edit_html(cmd.msg, &match cur {
                        Some(to) => format!("🔑 本群继承自 <code>{to}</code> 的任务"),
                        None => "🔑 本群未设置 alias".into(),
                    }).await;
                }
                if r == "rm" {
                    if let Some(a) = obj_mut(&mut data).get_mut("alias").and_then(|x| x.as_object_mut()) {
                        a.remove(&marked.to_string());
                    }
                    keyword_save(ctx, data);
                    return edit_html(cmd.msg, "✅ 已移除本群 alias").await;
                }
                let Ok(to) = r.parse::<i64>() else {
                    return edit_html(cmd.msg, "❌ alias 目标必须是 chat_id 数字").await;
                };
                if let Some(a) = obj_mut(&mut data).get_mut("alias").and_then(|x| x.as_object_mut()) {
                    a.insert(marked.to_string(), json!(to));
                }
                keyword_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 本群将继承 <code>{to}</code> 的关键词任务")).await
            }
            _ => {
                // 添加任务：+++ 分段
                let segments: Vec<String> = arg.split("\n+++")
                    .map(|s| s.trim().trim_start_matches('\n').trim().to_string()).collect();
                // 上面 split 对 "+++\n" 的处理：段首可能残留换行已 trim；但分隔行后内容同段
                let segments: Vec<String> = segments.iter()
                    .flat_map(|s| s.split("\n+++\n").map(|x| x.trim().to_string()).collect::<Vec<_>>())
                    .collect();
                if segments.len() < 2 || segments[0].is_empty() || segments[1].is_empty() {
                    return edit_html(cmd.msg, KEYWORD_HELP).await;
                }
                let key = segments[0].clone();
                let reply_text = segments[1].clone();
                if key.chars().count() > 500 {
                    return edit_html(cmd.msg, "❌ 关键词不能超过 500 字").await;
                }
                if reply_text.chars().count() > 4000 {
                    return edit_html(cmd.msg, "❌ 回复内容不能超过 4000 字").await;
                }
                let opts = segments.get(2).cloned().unwrap_or_default();
                let actions = segments.get(3).cloned().unwrap_or_default();
                let mut exact = false;
                let mut regexp = false;
                let mut case_sensitive = false;
                let mut ignore_forward = false;
                for tok in opts.split_whitespace() {
                    match tok {
                        "include" => {}
                        "exact" => exact = true,
                        "regexp" => regexp = true,
                        "case" => case_sensitive = true,
                        "ignore_forward" => ignore_forward = true,
                        other => return edit_html(cmd.msg,
                            &format!("❌ 未知匹配选项：{}", esc(other))).await,
                    }
                }
                if exact && opts.split_whitespace().any(|t| t == "include") {
                    return edit_html(cmd.msg, "❌ include 与 exact 不能同时使用").await;
                }
                if regexp {
                    if key.chars().count() > 200 {
                        return edit_html(cmd.msg, "❌ 正则不能超过 200 字").await;
                    }
                    if key.contains("\\1") || key.contains("(?") && !key.contains("(?:") {
                        return edit_html(cmd.msg, "❌ 正则不支持反向引用/环视").await;
                    }
                    let pat = if case_sensitive { key.clone() } else { format!("(?i){key}") };
                    if regex::Regex::new(&pat).is_err() {
                        return edit_html(cmd.msg, "❌ 正则表达式无效").await;
                    }
                }
                let mut delete_msg = false;
                let mut ban = 0i64;
                let mut restrict = 0i64;
                for tok in actions.split_whitespace() {
                    if tok == "delete" { delete_msg = true; }
                    else if tok == "reply" { /* 兼容旧写法，回复始终执行 */ }
                    else if let Some(v) = tok.strip_prefix("ban") {
                        ban = v.parse().unwrap_or(0);
                        if !(60..=31_622_400).contains(&ban) {
                            return edit_html(cmd.msg, "❌ ban 秒数需在 60-31622400 之间").await;
                        }
                    } else if let Some(v) = tok.strip_prefix("restrict") {
                        restrict = v.parse().unwrap_or(0);
                        if !(60..=31_622_400).contains(&restrict) {
                            return edit_html(cmd.msg, "❌ restrict 秒数需在 60-31622400 之间").await;
                        }
                    } else {
                        return edit_html(cmd.msg, &format!("❌ 未知动作：{}", esc(tok))).await;
                    }
                }
                let delay_delete: i64 = segments.get(4)
                    .and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                let source_delay: i64 = segments.get(5)
                    .and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                if !(0..=86_400).contains(&delay_delete) || !(0..=86_400).contains(&source_delay) {
                    return edit_html(cmd.msg, "❌ 延迟删除秒数需在 0-86400 之间").await;
                }
                let mut tasks = jarr(&data, "tasks");
                if tasks.len() >= 500 {
                    return edit_html(cmd.msg, "❌ 任务总数已达上限 500").await;
                }
                let task_id = ji64(&data, "next_id", 1);
                tasks.push(json!({
                    "task_id": task_id, "cid": marked, "key": key, "msg": reply_text,
                    "include": !exact && !regexp, "regexp": regexp, "exact": exact,
                    "case_sensitive": case_sensitive, "ignore_forward": ignore_forward,
                    "reply": true, "delete_msg": delete_msg, "ban": ban, "restrict": restrict,
                    "delay_delete": delay_delete,
                    "source_delay_delete": if delete_msg { source_delay } else { 0 },
                }));
                let o = obj_mut(&mut data);
                o.insert("tasks".into(), json!(tasks));
                o.insert("next_id".into(), json!(task_id + 1));
                o.insert("enabled".into(), json!(true));
                keyword_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 已添加关键词任务 <code>#{task_id}</code>")).await
            }
        }
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if msg.outgoing() { return Ok(()); }
        let text = msg.text().to_string();
        if text.is_empty() { return Ok(()); }
        let data = keyword_data(ctx);
        if !jbool(&data, "enabled", false) { return Ok(()); }
        let marked = chat_marked(msg);
        let alias_to = data.get("alias")
            .and_then(|a| a.get(marked.to_string()))
            .and_then(|x| x.as_i64());
        let cooldown_sec = ji64(&data, "cooldown_sec", 5);
        let sender = sender_bare(msg).unwrap_or(0);
        for t in jarr(&data, "tasks") {
            let cid = ji64(&t, "cid", 0);
            if cid != marked && Some(cid) != alias_to { continue; }
            if jbool(&t, "ignore_forward", false) && matches!(&msg.raw, tl::enums::Message::Message(m) if m.fwd_from.is_some()) { continue; }
            let key = jstr(&t, "key");
            let case_sensitive = jbool(&t, "case_sensitive", false);
            let matched = if jbool(&t, "regexp", false) {
                let pat = if case_sensitive { key.clone() } else { format!("(?i){key}") };
                match regex::Regex::new(&pat) {
                    Ok(re) => re.is_match(&trunc_plain(&text, 2000)),
                    Err(_) => false,
                }
            } else if jbool(&t, "exact", false) {
                if case_sensitive { text.trim() == key }
                else { text.trim().to_lowercase() == key.to_lowercase() }
            } else if case_sensitive {
                text.contains(&key)
            } else {
                text.to_lowercase().contains(&key.to_lowercase())
            };
            if !matched { continue; }
            let cd_key = format!("{}:{sender}:{marked}", ji64(&t, "task_id", 0));
            {
                let mut cd = self.cooldown.lock().unwrap();
                let last = cd.get(&cd_key).copied().unwrap_or(0);
                if cooldown_sec > 0 && now_s() - last < cooldown_sec { continue; }
                cd.insert(cd_key, now_s());
                if cd.len() > 5000 { cd.clear(); }
            }
            let sender_name = msg.sender().map(peer_display).unwrap_or_else(|| sender.to_string());
            let delay_delete = ji64(&t, "delay_delete", 0);
            let mut reply_text = jstr(&t, "msg");
            reply_text = reply_text.replacen("$mention",
                &format!("[{}](tg://user?id={sender})", sender_name), 1);
            reply_text = reply_text.replacen("$code_id", &format!("`{sender}`"), 1);
            reply_text = reply_text.replacen("$code_name", &format!("`{sender_name}`"), 1);
            reply_text = reply_text.replacen("$delay_delete", &delay_delete.to_string(), 1);
            // 以命令前缀开头时插入零宽空格，避免被当作主人命令
            let prefs = prefixes(ctx);
            let trimmed = reply_text.trim_start();
            if prefs.iter().any(|p| trimmed.starts_with(p.as_str())) {
                let lead = reply_text.len() - trimmed.len();
                let mut chars = trimmed.char_indices();
                if let Some((_, first)) = chars.next() {
                    let pos = lead + first.len_utf8();
                    reply_text.insert(pos, '\u{200b}');
                }
            }
            let sent = msg.reply(reply_text.as_str()).await.ok();
            let pref = peer_ref_of(msg).await;
            let ban = ji64(&t, "ban", 0);
            let restrict = ji64(&t, "restrict", 0);
            if let (Some(pref), Some(sref)) = (pref, sender_ref_of(msg).await) {
                if ban > 0 {
                    let _ = ctx.client.set_banned_rights(pref, sref)
                        .view_messages(false)
                        .duration(Duration::from_secs(ban as u64)).await;
                } else if restrict > 0 {
                    let _ = ctx.client.set_banned_rights(pref, sref)
                        .send_messages(false).send_media(false).send_stickers(false)
                        .send_gifs(false).send_games(false).send_inline(false)
                        .embed_link_previews(false).send_polls(false)
                        .duration(Duration::from_secs(restrict as u64)).await;
                }
            }
            if jbool(&t, "delete_msg", false) {
                let src_delay = ji64(&t, "source_delay_delete", 0);
                if src_delay > 0 {
                    let (c, m) = (ctx.clone(), msg.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(src_delay as u64)).await;
                        if let Some(p) = peer_ref_of(&m).await {
                            delete_msgs(&c, p, &[m.id()]).await;
                        }
                    });
                } else if let Some(p) = pref {
                    delete_msgs(ctx, p, &[msg.id()]).await;
                }
            }
            if delay_delete > 0 {
                if let (Some(sent), Some(p)) = (sent, pref) {
                    let c = ctx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(delay_delete as u64)).await;
                        delete_msgs(&c, p, &[sent.id()]).await;
                    });
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- mode
const MODE_PATH: &str = "assets/mode/config.json";
struct Mode;
const MODE_HELP: &str = "✏️ <b>mode - 自己消息自动格式化</b>\n\n\
模式：off / del（删除线）/ bold / italic / underline / mask（遮罩）/ all\n\
• <code>.mode</code> - 查看当前\n\
• <code>.mode &lt;模式&gt;</code> - 设置本群\n\
• <code>.mode global [模式]</code> - 全局模式\n\
• <code>.mode whitelist add|remove|list</code>\n\
• <code>.mode blacklist add|remove|list</code>";
const MODES: &[&str] = &["off", "del", "bold", "italic", "underline", "mask", "all"];

fn mode_data(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(MODE_PATH);
    if !v.is_object() || v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        // 旧目录 messageMode 兼容
        let legacy = ctx.store.get("assets/messageMode/config.json");
        if legacy.is_object() && !legacy.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            v = legacy;
        }
    }
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    o.entry("chats").or_insert_with(|| json!({}));
    o.entry("whitelist").or_insert_with(|| json!([]));
    o.entry("blacklist").or_insert_with(|| json!([]));
    o.entry("globalMode").or_insert_with(|| json!("off"));
    v
}
fn mode_save(ctx: &Ctx, v: Value) { let _ = ctx.store.set(MODE_PATH, v); }
fn valid_mode(s: &str) -> Option<String> {
    let s = s.to_lowercase();
    if MODES.contains(&s.as_str()) { Some(s) } else { None }
}

#[async_trait]
impl Plugin for Mode {
    fn name(&self) -> &'static str { "mode" }
    fn desc(&self) -> &'static str { "自己消息自动格式化" }
    fn commands(&self) -> &'static [&'static str] { &["mode"] }
    fn help(&self) -> String { MODE_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        let marked = chat_marked(cmd.msg).to_string();
        let mut data = mode_data(ctx);
        if arg.is_empty() {
            let cur = data.get("chats").and_then(|c| c.get(&marked))
                .and_then(|x| x.as_str()).unwrap_or("off");
            let global = jstr(&data, "globalMode");
            let wl = jarr_str(&data, "whitelist");
            let bl = jarr_str(&data, "blacklist");
            return edit_html(cmd.msg, &format!(
                "✏️ 本群模式：<code>{cur}</code>\n全局模式：<code>{global}</code>\n白名单：{}（{} 个）\n黑名单：{}（{} 个）",
                if wl.contains(&marked) { "在内" } else { "不在" }, wl.len(),
                if bl.contains(&marked) { "在内" } else { "不在" }, bl.len())).await;
        }
        let (sub, rest) = first_word(arg);
        match sub.to_lowercase().as_str() {
            "help" | "h" => edit_html(cmd.msg, MODE_HELP).await,
            "global" => {
                if rest.trim().is_empty() {
                    return edit_html(cmd.msg,
                        &format!("✏️ 全局模式：<code>{}</code>", jstr(&data, "globalMode"))).await;
                }
                let Some(m) = valid_mode(rest.trim()) else {
                    return edit_html(cmd.msg, "❌ 模式须为 off/del/bold/italic/underline/mask/all").await;
                };
                obj_mut(&mut data).insert("globalMode".into(), json!(m));
                mode_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 全局模式已设为 <code>{m}</code>")).await
            }
            "whitelist" | "blacklist" => {
                let key = sub.to_lowercase();
                let action = rest.trim().to_lowercase();
                let mut list = jarr_str(&data, &key);
                match action.as_str() {
                    "add" => {
                        // 迁移 legacy "[object Object]" 条目
                        list.retain(|x| x != "[object Object]");
                        if !list.contains(&marked) {
                            if list.len() >= 1000 {
                                return edit_html(cmd.msg, "❌ 名单已达上限 1000").await;
                            }
                            list.push(marked.clone());
                        }
                        obj_mut(&mut data).insert(key.clone(), json!(list));
                        mode_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 本群已加入{key}")).await
                    }
                    "remove" | "rm" | "del" => {
                        list.retain(|x| x != &marked && x != "[object Object]");
                        obj_mut(&mut data).insert(key.clone(), json!(list));
                        mode_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 本群已移出{key}")).await
                    }
                    "list" => {
                        if list.is_empty() {
                            edit_html(cmd.msg, &format!("✏️ {key} 为空")).await
                        } else {
                            send_long_html(cmd.msg, &format!("✏️ <b>{key}（{}）</b>\n<code>{}</code>",
                                list.len(), esc(&list.join("\n")))).await;
                            Ok(())
                        }
                    }
                    _ => edit_html(cmd.msg, MODE_HELP).await,
                }
            }
            _ => {
                let Some(m) = valid_mode(arg) else {
                    return edit_html(cmd.msg, MODE_HELP).await;
                };
                if let Some(chats) = obj_mut(&mut data).get_mut("chats").and_then(|c| c.as_object_mut()) {
                    chats.insert(marked, json!(m));
                }
                mode_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 本群模式已设为 <code>{m}</code>")).await
            }
        }
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if !msg.outgoing() || sender_bare(msg) != Some(ctx.me_id) { return Ok(()); }
        if msg.media().is_some() { return Ok(()); }
        let text = msg.text().to_string();
        if text.is_empty() { return Ok(()); }
        if text.starts_with('/') { return Ok(()); }
        if prefixes(ctx).iter().any(|p| text.starts_with(p.as_str())) { return Ok(()); }
        let data = mode_data(ctx);
        let marked = chat_marked(msg).to_string();
        let wl = jarr_str(&data, "whitelist");
        let bl = jarr_str(&data, "blacklist");
        let legacy_wl = wl.iter().any(|x| x == "[object Object]");
        let legacy_bl = bl.iter().any(|x| x == "[object Object]");
        if bl.contains(&marked) || legacy_bl && !wl.contains(&marked) { return Ok(()); }
        if !wl.is_empty() && !wl.contains(&marked) && !legacy_wl { return Ok(()); }
        let chats = data.get("chats").cloned().unwrap_or(json!({}));
        let mut mode = chats.get(&marked).and_then(|x| x.as_str())
            .or_else(|| chats.get("[object Object]").and_then(|x| x.as_str()))
            .unwrap_or("off").to_string();
        if mode == "off" { mode = jstr(&data, "globalMode"); }
        if mode == "off" || !MODES.contains(&mode.as_str()) { return Ok(()); }
        let length = utf16_len(&text);
        let mk = |kind: &str| -> tl::enums::MessageEntity {
            match kind {
                "bold" => tl::types::MessageEntityBold { offset: 0, length }.into(),
                "italic" => tl::types::MessageEntityItalic { offset: 0, length }.into(),
                "underline" => tl::types::MessageEntityUnderline { offset: 0, length }.into(),
                "del" => tl::types::MessageEntityStrike { offset: 0, length }.into(),
                _ => tl::types::MessageEntitySpoiler { offset: 0, length }.into(),
            }
        };
        let entities = if mode == "all" {
            vec![mk("underline"), mk("bold"), mk("italic"), mk("del")]
        } else { vec![mk(&mode)] };
        let _ = msg.edit(InputMessage::new().text(text).fmt_entities(entities)).await;
        Ok(())
    }
}

// ---------------------------------------------------------------- manage_admin
struct ManageAdmin;
const MA_HELP: &str = "👑 <b>manage_admin - 管理员管理</b>（群组/频道内使用）\n\n\
• 回复目标 + <code>.manage_admin add [头衔]</code>\n\
• <code>.manage_admin add &lt;ID/@用户名&gt; [头衔]</code> - 设为管理员（仅 ban 权限，头衔≤16字）\n\
• <code>.manage_admin rm [ID/@用户名]</code> - 撤销管理员\n\
• <code>.manage_admin ls</code> - 管理员列表";

#[async_trait]
impl Plugin for ManageAdmin {
    fn name(&self) -> &'static str { "manage_admin" }
    fn desc(&self) -> &'static str { "群组管理员管理" }
    fn commands(&self) -> &'static [&'static str] { &["manage_admin"] }
    fn help(&self) -> String { MA_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if is_private(cmd.msg) {
            return edit_html(cmd.msg, "❌ 请在群组/频道内使用").await;
        }
        let (sub, rest) = first_word(cmd.args.trim());
        let Some(chat_ref) = peer_ref_of(cmd.msg).await else {
            return edit_html(cmd.msg, "❌ 无法解析当前对话").await;
        };
        let is_channel = cmd.msg.peer_id().kind() == PeerKind::Channel;
        match sub.to_lowercase().as_str() {
            "ls" | "list" => {
                if !is_channel {
                    return edit_html(cmd.msg, "❌ 普通群组不支持管理员列表").await;
                }
                let mut iter = ctx.client.iter_participants(chat_ref)
                    .filter(tl::enums::ChannelParticipantsFilter::ChannelParticipantsAdmins);
                let mut lines = Vec::new();
                loop {
                    match iter.next().await {
                        Ok(Some(p)) => {
                            if lines.len() >= 200 { break; }
                            let rank = match &p.role {
                                Role::Creator(c) => c.rank().unwrap_or("群主").to_string(),
                                Role::Admin(a) => a.rank().unwrap_or("管理员").to_string(),
                                _ => continue,
                            };
                            let uname = p.user.username()
                                .map(|u| format!(" @{}", esc(u))).unwrap_or_default();
                            lines.push(format!("• {} {} <code>{}</code>{}",
                                esc(&rank), esc(&p.user.full_name()),
                                p.user.id().bare_id_unchecked(), uname));
                        }
                        Ok(None) => break,
                        Err(e) => {
                            return edit_html(cmd.msg,
                                &format!("❌ {}", esc(&friendly_err(&e.to_string())))).await;
                        }
                    }
                }
                if lines.is_empty() {
                    return edit_html(cmd.msg, "👑 暂无管理员").await;
                }
                send_long_html(cmd.msg, &format!("👑 <b>管理员（{}）</b>\n{}",
                    lines.len(), lines.join("\n"))).await;
                Ok(())
            }
            "add" | "set" | "rm" | "remove" | "del" => {
                let adding = matches!(sub.to_lowercase().as_str(), "add" | "set");
                let reply = get_reply(cmd.msg).await;
                let (target_ref, target_id, title): (PeerRef, i64, String) = if let Some(r) = &reply {
                    let Some(sid) = r.sender_id() else {
                        return edit_html(cmd.msg, "❌ 无法获取目标用户（匿名管理员不可操作）").await;
                    };
                    if sid.kind() != PeerKind::User {
                        return edit_html(cmd.msg, "❌ 匿名管理员不可作为目标").await;
                    }
                    let Some(sref) = sender_ref_of(r).await else {
                        return edit_html(cmd.msg, "❌ 无法解析目标用户").await;
                    };
                    (sref, sid.bare_id_unchecked(), rest.trim().to_string())
                } else {
                    let (tok, title) = first_word(rest);
                    if tok.is_empty() {
                        return edit_html(cmd.msg, "❌ 请回复目标消息或带上 ID/@用户名").await;
                    }
                    match resolve_target(ctx, tok).await {
                        Ok((pref, _)) => {
                            if pref.id.kind() != PeerKind::User {
                                return edit_html(cmd.msg, "❌ 目标必须是用户").await;
                            }
                            (pref, pref.id.bare_id_unchecked(), title.trim().to_string())
                        }
                        Err(e) => return edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                    }
                };
                let title = trunc_plain(&title, 16);
                let result = if adding {
                    ctx.client.set_admin_rights(chat_ref, target_ref)
                        .ban_users(true).rank(title.clone()).await
                } else {
                    ctx.client.set_admin_rights(chat_ref, target_ref).rank("").await
                };
                match result {
                    Ok(()) => {
                        if adding && is_channel && !title.is_empty() {
                            tokio::time::sleep(Duration::from_millis(1200)).await;
                            let mut note = String::new();
                            if let Ok(tl::enums::channels::ChannelParticipant::Participant(p)) =
                                ctx.client.invoke(&tl::functions::channels::GetParticipant {
                                    channel: chat_ref.into(),
                                    participant: target_ref.into(),
                                }).await
                            {
                                let rank = match &p.participant {
                                    tl::enums::ChannelParticipant::Admin(a) => a.rank.clone(),
                                    tl::enums::ChannelParticipant::Creator(c) => c.rank.clone(),
                                    _ => None,
                                };
                                if rank.as_deref() != Some(title.as_str()) {
                                    note = "\n⚠️ 头衔未更新（可能需群主权限或同步延迟）".into();
                                }
                            }
                            return edit_html(cmd.msg, &format!(
                                "✅ 已将 <code>{target_id}</code> 设为管理员（仅 ban 权限）头衔：{}{note}",
                                esc(&title))).await;
                        }
                        edit_html(cmd.msg, &if adding {
                            format!("✅ 已将 <code>{target_id}</code> 设为管理员（仅 ban 权限）")
                        } else {
                            format!("✅ 已撤销 <code>{target_id}</code> 的管理员")
                        }).await
                    }
                    Err(e) => edit_html(cmd.msg,
                        &format!("❌ 操作失败：{}", esc(&friendly_err(&e.to_string())))).await,
                }
            }
            _ => edit_html(cmd.msg, MA_HELP).await,
        }
    }
}

// ---------------------------------------------------------------- lottery
// 原版 SQLite assets/lottery/lottery.db；Rust 无 SQLite 依赖，改 JSON Store
// assets/lottery/lottery.json（.jsonl），旧 .db 不直读（交付报告注明）。
const LOTTERY_PATH: &str = "assets/lottery/lottery.json";
#[derive(Default)]
struct Lottery { lock: Mutex<()> }
const LOTTERY_HELP: &str = "🎰 <b>lottery - 抽奖</b>\n\n\
• <code>.lottery create &lt;标题&gt; &lt;关键词&gt; &lt;人数上限&gt; &lt;中奖人数&gt; [奖品库] [notify] [avatar] [username] [channel=@频道]</code>\n\
• <code>.lottery draw</code> - 开奖（创建者/管理员）\n\
• <code>.lottery delete</code> - 取消抽奖\n\
• <code>.lottery status</code> / <code>.lottery list</code> - 状态/参与名单\n\
• <code>.lottery winners</code> - 最近一期中奖名单\n\
• <code>.lottery claim &lt;ID/@用户名&gt;</code> - 标记已发放\n\
• <code>.lottery expire</code> - 过期未领奖品\n\
• <code>.lottery prize create [库名]</code>（私聊）\n\
• <code>.lottery prize add &lt;库&gt; \"&lt;奖品&gt;\" &lt;库存&gt;</code>（私聊）\n\
• <code>.lottery prize list [库]</code> / <code>.lottery prize clear &lt;库|all confirm&gt;</code>（私聊）\n\
• <code>.lottery init confirm</code> - 清空历史中奖记录\n\
参与方式：在群里发送与关键词完全一致的消息";

fn lottery_data(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(LOTTERY_PATH);
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    o.entry("activities").or_insert_with(|| json!([]));
    o.entry("participants").or_insert_with(|| json!([]));
    o.entry("winners").or_insert_with(|| json!([]));
    o.entry("warehouses").or_insert_with(|| json!({}));
    o.entry("next_id").or_insert_with(|| json!(1));
    v
}
fn lottery_save(ctx: &Ctx, v: Value) { let _ = ctx.store.set(LOTTERY_PATH, v); }
fn active_lottery(data: &Value, marked: i64) -> Option<Value> {
    jarr(data, "activities").into_iter().rev().find(|a| {
        ji64(a, "chat_id", 0) == marked
            && matches!(jstr(a, "status").as_str(), "active" | "drawing")
    })
}
async fn lottery_is_admin(ctx: &Ctx, msg: &Message) -> bool {
    if sender_bare(msg) == Some(ctx.me_id) { return true; }
    if msg.peer_id().kind() != PeerKind::Channel { return false; }
    let (Some(chat_ref), Some(sref)) = (peer_ref_of(msg).await, sender_ref_of(msg).await)
    else { return false };
    match ctx.client.invoke(&tl::functions::channels::GetParticipant {
        channel: chat_ref.into(), participant: sref.into(),
    }).await {
        Ok(tl::enums::channels::ChannelParticipant::Participant(p)) => matches!(
            p.participant,
            tl::enums::ChannelParticipant::Admin(_)
                | tl::enums::ChannelParticipant::Creator(_)),
        _ => false,
    }
}
fn expire_winners(data: &mut Value) -> usize {
    let now = now_s();
    let mut n = 0;
    let winners: Vec<Value> = jarr(data, "winners").into_iter().map(|mut w| {
        if jstr(&w, "status") == "pending" {
            let exp = ji64(&w, "expire_at", 0);
            if exp > 0 && exp < now {
                obj_mut(&mut w).insert("status".into(), json!("expired"));
                n += 1;
            }
        }
        w
    }).collect();
    obj_mut(data).insert("winners".into(), json!(winners));
    n
}

impl Lottery {
    async fn draw(&self, ctx: &Ctx, chat_ref: PeerRef, marked: i64) -> Result<String, String> {
        // 原子 claim：active -> drawing（进程内锁 + 状态落盘）
        let activity = {
            let _g = self.lock.lock().unwrap();
            let mut data = lottery_data(ctx);
            let Some(mut act) = active_lottery(&data, marked) else {
                return Err("本群没有进行中的抽奖".into());
            };
            if jstr(&act, "status") == "drawing" {
                return Err("正在开奖中，请勿重复操作".into());
            }
            obj_mut(&mut act).insert("status".into(), json!("drawing"));
            let aid = ji64(&act, "id", 0);
            let acts: Vec<Value> = jarr(&data, "activities").into_iter()
                .map(|a| if ji64(&a, "id", 0) == aid { act.clone() } else { a }).collect();
            obj_mut(&mut data).insert("activities".into(), json!(acts));
            lottery_save(ctx, data);
            act
        };
        let aid = ji64(&activity, "id", 0);
        let announce_id = ji64(&activity, "announce_msg_id", 0) as i32;
        if announce_id > 0 {
            delete_msgs(ctx, chat_ref, &[announce_id]).await;
        }
        let mut data = lottery_data(ctx);
        let parts: Vec<Value> = jarr(&data, "participants").into_iter()
            .filter(|p| ji64(p, "activity_id", 0) == aid).collect();
        let title = jstr(&activity, "title");
        if parts.is_empty() {
            let acts: Vec<Value> = jarr(&data, "activities").into_iter().map(|mut a| {
                if ji64(&a, "id", 0) == aid {
                    obj_mut(&mut a).insert("status".into(), json!("completed"));
                }
                a
            }).collect();
            obj_mut(&mut data).insert("activities".into(), json!(acts));
            lottery_save(ctx, data);
            let text = format!("🎰 <b>{}</b> 开奖：无人参与，本期结束。", esc(&title));
            let _ = ctx.client.send_message(chat_ref, html_msg(&text)).await;
            return Ok(text);
        }
        // Fisher-Yates
        let mut idx: Vec<usize> = (0..parts.len()).collect();
        {
            let mut rng = rand::thread_rng();
            for i in (1..idx.len()).rev() {
                let j = rand::Rng::gen_range(&mut rng, 0..=i);
                idx.swap(i, j);
            }
        }
        let winner_count = (ji64(&activity, "winner_count", 1) as usize).min(parts.len());
        let warehouse = jstr(&activity, "warehouse");
        let mut warehouses = data.get("warehouses").cloned().unwrap_or(json!({}));
        let mut prizes: Vec<Value> = warehouses.get(&warehouse)
            .and_then(|w| w.as_array()).cloned().unwrap_or_default();
        let mut winners = jarr(&data, "winners");
        let mut lines = Vec::new();
        let mut to_send: Vec<(i64, String, usize)> = Vec::new(); // user, prize, winner idx
        for (rank, &pi) in idx.iter().take(winner_count).enumerate() {
            let p = &parts[pi];
            let uid = ji64(p, "user_id", 0);
            if winners.iter().any(|w| ji64(w, "activity_id", 0) == aid
                && ji64(w, "user_id", 0) == uid) { continue; }
            // 按库顺序发奖
            let mut prize_name = "（无奖品）".to_string();
            for pr in prizes.iter_mut() {
                let stock = ji64(pr, "stock", 0);
                if stock > 0 {
                    prize_name = jstr(pr, "name");
                    obj_mut(pr).insert("stock".into(), json!(stock - 1));
                    break;
                }
            }
            let widx = winners.len();
            winners.push(json!({
                "activity_id": aid, "user_id": uid,
                "name": jstr(p, "name"), "username": jstr(p, "username"),
                "prize": prize_name, "status": "pending",
                "time": now_s(), "expire_at": now_s() + 86_400,
            }));
            to_send.push((uid, prize_name.clone(), widx));
            lines.push(format!("{}. {} <code>{uid}</code> - {}",
                rank + 1, esc(&jstr(p, "name")), esc(&prize_name)));
        }
        if let Some(w) = warehouses.as_object_mut() {
            w.insert(warehouse.clone(), json!(prizes));
        }
        obj_mut(&mut data).insert("warehouses".into(), warehouses);
        let acts: Vec<Value> = jarr(&data, "activities").into_iter().map(|mut a| {
            if ji64(&a, "id", 0) == aid {
                obj_mut(&mut a).insert("status".into(), json!("completed"));
            }
            a
        }).collect();
        obj_mut(&mut data).insert("activities".into(), json!(acts));
        obj_mut(&mut data).insert("winners".into(), json!(winners));
        lottery_save(ctx, data);
        // 自动私发奖品，失败回 pending
        for (uid, prize, widx) in to_send {
            let pref = peer_ref_from_marked(uid).unwrap_or_else(self_ref);
            let text = format!("🎉 恭喜你在抽奖「{title}」中中奖！\n奖品：{prize}");
            if ctx.client.send_message(pref, text.as_str()).await.is_ok() {
                let mut d = lottery_data(ctx);
                let mut ws = jarr(&d, "winners");
                if let Some(w) = ws.get_mut(widx) {
                    obj_mut(w).insert("status".into(), json!("sent"));
                }
                obj_mut(&mut d).insert("winners".into(), json!(ws));
                lottery_save(ctx, d);
            }
        }
        let text = format!("🎰 <b>{}</b> 开奖结果（参与 {} 人）\n{}",
            esc(&title), parts.len(), lines.join("\n"));
        let _ = ctx.client.send_message(chat_ref, html_msg(&text)).await;
        Ok(text)
    }
}

#[async_trait]
impl Plugin for Lottery {
    fn name(&self) -> &'static str { "lottery" }
    fn desc(&self) -> &'static str { "群组抽奖" }
    fn commands(&self) -> &'static [&'static str] { &["lottery"] }
    fn help(&self) -> String { LOTTERY_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        let marked = chat_marked(cmd.msg);
        if arg.is_empty() {
            return edit_html(cmd.msg, "🎰 请使用 <code>.lottery help</code> 查看用法").await;
        }
        let (sub, rest) = first_word(arg);
        let mut data = lottery_data(ctx);
        match sub.to_lowercase().as_str() {
            "help" | "h" => edit_html(cmd.msg, LOTTERY_HELP).await,
            "init" | "initialize" => {
                if rest.trim() != "confirm" {
                    return edit_html(cmd.msg,
                        "⚠️ 将清空全部历史中奖记录，确认请用 <code>.lottery init confirm</code>").await;
                }
                obj_mut(&mut data).insert("winners".into(), json!([]));
                lottery_save(ctx, data);
                edit_html(cmd.msg, "✅ 已清空历史中奖记录").await
            }
            "create" => {
                if rest.trim() == "list" {
                    let acts = jarr(&data, "activities");
                    if acts.is_empty() {
                        return edit_html(cmd.msg, "🎰 暂无抽奖记录").await;
                    }
                    let lines: Vec<String> = acts.iter().rev().take(20).map(|a| format!(
                        "#{} {} [{}] 群 <code>{}</code>",
                        ji64(a, "id", 0), esc(&jstr(a, "title")),
                        jstr(a, "status"), ji64(a, "chat_id", 0))).collect();
                    send_long_html(cmd.msg, &format!("🎰 <b>抽奖记录</b>\n{}", lines.join("\n"))).await;
                    return Ok(());
                }
                if is_saved(ctx, cmd.msg) {
                    return edit_html(cmd.msg, "❌ 不能在收藏夹创建抽奖").await;
                }
                let parts = split_args(rest);
                if parts.len() < 4 {
                    return edit_html(cmd.msg, LOTTERY_HELP).await;
                }
                let title = trunc_plain(&parts[0], 100);
                let keyword = trunc_plain(&parts[1], 50);
                let max_p: i64 = parts[2].parse().unwrap_or(0);
                let win_c: i64 = parts[3].parse().unwrap_or(0);
                if !(1..=10_000).contains(&max_p) {
                    return edit_html(cmd.msg, "❌ 人数上限需在 1-10000 之间").await;
                }
                if win_c < 1 || win_c > max_p {
                    return edit_html(cmd.msg, "❌ 中奖人数需在 1 与人数上限之间").await;
                }
                let mut warehouse = "default".to_string();
                let mut notify = false;
                let mut need_avatar = false;
                let mut need_username = false;
                let mut channel = String::new();
                for extra in &parts[4..] {
                    match extra.as_str() {
                        "notify" => notify = true,
                        "avatar" => need_avatar = true,
                        "username" => need_username = true,
                        _ if extra.starts_with("channel=") => {
                            channel = extra.trim_start_matches("channel=").to_string();
                        }
                        _ => warehouse = extra.clone(),
                    }
                }
                // 数字奖品库按 1 起序号
                let warehouses = data.get("warehouses").cloned().unwrap_or(json!({}));
                let wh_names: Vec<String> = warehouses.as_object()
                    .map(|o| o.keys().cloned().collect()).unwrap_or_default();
                if let Ok(n) = warehouse.parse::<usize>() {
                    if n >= 1 && n <= wh_names.len() {
                        warehouse = wh_names[n - 1].clone();
                    }
                }
                let prizes = warehouses.get(&warehouse)
                    .and_then(|w| w.as_array()).cloned().unwrap_or_default();
                if prizes.is_empty() || prizes.iter().all(|p| ji64(p, "stock", 0) <= 0) {
                    return edit_html(cmd.msg, &format!(
                        "❌ 奖品库「{}」不存在或无库存，请先在私聊用 prize 命令添加",
                        esc(&warehouse))).await;
                }
                if active_lottery(&data, marked).is_some() {
                    return edit_html(cmd.msg, "❌ 本群已有进行中的抽奖").await;
                }
                let Some(chat_ref) = peer_ref_of(cmd.msg).await else {
                    return edit_html(cmd.msg, "❌ 无法解析当前对话").await;
                };
                let announce = format!(
                    "🎰 <b>{}</b>\n发送 <code>{}</code> 参与抽奖\n人数上限 {max_p}，中奖 {win_c} 人{}",
                    esc(&title), esc(&keyword),
                    if need_avatar { "\n条件：需有头像" } else { "" });
                let sent = match ctx.client.send_message(chat_ref, html_msg(&announce)).await {
                    Ok(m) => m,
                    Err(e) => return edit_html(cmd.msg,
                        &format!("❌ 发布失败：{}", esc(&friendly_err(&e.to_string())))).await,
                };
                pin_msg(ctx, chat_ref, sent.id(), notify).await;
                let aid = ji64(&data, "next_id", 1);
                let mut acts = jarr(&data, "activities");
                acts.push(json!({
                    "id": aid, "chat_id": marked, "title": title, "keyword": keyword,
                    "max_participants": max_p, "winner_count": win_c,
                    "warehouse": warehouse, "creator": ctx.me_id,
                    "status": "active", "announce_msg_id": sent.id(),
                    "need_avatar": need_avatar, "need_username": need_username,
                    "channel": channel, "delete_delay": 5, "created_at": now_s(),
                }));
                let o = obj_mut(&mut data);
                o.insert("activities".into(), json!(acts));
                o.insert("next_id".into(), json!(aid + 1));
                lottery_save(ctx, data);
                delete_msgs(ctx, chat_ref, &[cmd.msg.id()]).await;
                Ok(())
            }
            "draw" => {
                if !lottery_is_admin(ctx, cmd.msg).await {
                    return edit_html(cmd.msg, "❌ 只有创建者/群管理员可以开奖").await;
                }
                let Some(chat_ref) = peer_ref_of(cmd.msg).await else {
                    return edit_html(cmd.msg, "❌ 无法解析当前对话").await;
                };
                match self.draw(ctx, chat_ref, marked).await {
                    Ok(_) => { delete_msgs(ctx, chat_ref, &[cmd.msg.id()]).await; Ok(()) }
                    Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                }
            }
            "delete" | "cancel" => {
                if !lottery_is_admin(ctx, cmd.msg).await {
                    return edit_html(cmd.msg, "❌ 只有创建者/群管理员可以取消").await;
                }
                let Some(act) = active_lottery(&data, marked) else {
                    return edit_html(cmd.msg, "❌ 本群没有进行中的抽奖").await;
                };
                let aid = ji64(&act, "id", 0);
                let acts: Vec<Value> = jarr(&data, "activities").into_iter()
                    .filter(|a| ji64(a, "id", 0) != aid).collect();
                let parts: Vec<Value> = jarr(&data, "participants").into_iter()
                    .filter(|p| ji64(p, "activity_id", 0) != aid).collect();
                let winners: Vec<Value> = jarr(&data, "winners").into_iter()
                    .filter(|w| ji64(w, "activity_id", 0) != aid).collect();
                let o = obj_mut(&mut data);
                o.insert("activities".into(), json!(acts));
                o.insert("participants".into(), json!(parts));
                o.insert("winners".into(), json!(winners));
                lottery_save(ctx, data);
                edit_html(cmd.msg, "✅ 已取消本群抽奖").await
            }
            "status" => {
                let Some(act) = active_lottery(&data, marked) else {
                    return edit_html(cmd.msg, "🎰 本群没有进行中的抽奖").await;
                };
                let aid = ji64(&act, "id", 0);
                let count = jarr(&data, "participants").iter()
                    .filter(|p| ji64(p, "activity_id", 0) == aid).count();
                edit_html(cmd.msg, &format!(
                    "🎰 <b>{}</b>\n关键词：<code>{}</code>\n参与：{}/{}，中奖人数 {}\n状态：{}",
                    esc(&jstr(&act, "title")), esc(&jstr(&act, "keyword")),
                    count, ji64(&act, "max_participants", 0),
                    ji64(&act, "winner_count", 0), jstr(&act, "status"))).await
            }
            "list" => {
                let Some(act) = active_lottery(&data, marked)
                    .or_else(|| jarr(&data, "activities").into_iter().rev()
                        .find(|a| ji64(a, "chat_id", 0) == marked)) else {
                    return edit_html(cmd.msg, "🎰 本群没有抽奖记录").await;
                };
                let aid = ji64(&act, "id", 0);
                let parts: Vec<Value> = jarr(&data, "participants").into_iter()
                    .filter(|p| ji64(p, "activity_id", 0) == aid).collect();
                if parts.is_empty() {
                    return edit_html(cmd.msg, "🎰 暂无参与者").await;
                }
                let lines: Vec<String> = parts.iter().enumerate().map(|(i, p)| format!(
                    "{}. {} <code>{}</code>", i + 1, esc(&jstr(p, "name")),
                    ji64(p, "user_id", 0))).collect();
                let text = format!("🎰 <b>{}</b> 参与名单（{} 人）\n{}",
                    esc(&jstr(&act, "title")), parts.len(), lines.join("\n"));
                if text.chars().count() > 3500 {
                    let plain = lines.join("\n");
                    let dir = ctx.root.join("temp/lottery");
                    let _ = std::fs::create_dir_all(&dir);
                    let path = dir.join(format!("participants_{aid}.txt"));
                    if std::fs::write(&path, &plain).is_ok() {
                        if let Some(pref) = peer_ref_of(cmd.msg).await {
                            let _ = send_file_html(ctx, pref, &path,
                                &format!("🎰 {} 参与名单（{} 人）", esc(&jstr(&act, "title")), parts.len())).await;
                        }
                        let _ = std::fs::remove_file(&path);
                        return Ok(());
                    }
                }
                send_long_html(cmd.msg, &text).await;
                Ok(())
            }
            "prize" => {
                if !is_private(cmd.msg) {
                    return edit_html(cmd.msg, "❌ 奖品管理只能在私聊/收藏夹进行").await;
                }
                let (psub, prest) = first_word(rest);
                let mut warehouses = data.get("warehouses").cloned().unwrap_or(json!({}));
                match psub {
                    "create" => {
                        let name = if prest.trim().is_empty() { "default".into() }
                            else { trunc_plain(prest.trim(), 50) };
                        if let Some(w) = warehouses.as_object_mut() {
                            w.entry(name.clone()).or_insert_with(|| json!([]));
                        }
                        obj_mut(&mut data).insert("warehouses".into(), warehouses);
                        lottery_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 奖品库「{}」已就绪", esc(&name))).await
                    }
                    "add" => {
                        let parts = split_args(prest);
                        if parts.len() < 3 {
                            return edit_html(cmd.msg,
                                "❌ 用法：<code>.lottery prize add &lt;库&gt; \"&lt;奖品&gt;\" &lt;库存&gt;</code>").await;
                        }
                        let wh = trunc_plain(&parts[0], 50);
                        let prize = trunc_plain(&parts[1..parts.len() - 1].join(" "), 500);
                        let stock: i64 = parts[parts.len() - 1].parse().unwrap_or(0);
                        if !(1..=100_000).contains(&stock) {
                            return edit_html(cmd.msg, "❌ 库存需在 1-100000 之间").await;
                        }
                        let mut list: Vec<Value> = warehouses.get(&wh)
                            .and_then(|w| w.as_array()).cloned().unwrap_or_default();
                        if let Some(existing) = list.iter_mut()
                            .find(|p| jstr(p, "name") == prize) {
                            let cur = ji64(existing, "stock", 0);
                            obj_mut(existing).insert("stock".into(), json!(cur + stock));
                        } else {
                            list.push(json!({"name": prize, "stock": stock}));
                        }
                        if let Some(w) = warehouses.as_object_mut() {
                            w.insert(wh.clone(), json!(list));
                        }
                        obj_mut(&mut data).insert("warehouses".into(), warehouses);
                        lottery_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 已向「{}」添加奖品", esc(&wh))).await
                    }
                    "list" => {
                        let name = prest.trim();
                        let mut out = String::from("🎁 <b>奖品库</b>\n");
                        if let Some(obj) = warehouses.as_object() {
                            if obj.is_empty() { out.push_str("\n（空）"); }
                            for (k, v) in obj {
                                if !name.is_empty() && k != name { continue; }
                                out.push_str(&format!("\n<b>{}</b>\n", esc(k)));
                                if let Some(arr) = v.as_array() {
                                    for p in arr {
                                        out.push_str(&format!("• {} ×{}\n",
                                            esc(&jstr(p, "name")), ji64(p, "stock", 0)));
                                    }
                                }
                            }
                        }
                        send_long_html(cmd.msg, &out).await;
                        Ok(())
                    }
                    "clear" => {
                        let name = prest.trim();
                        if name == "all confirm" || name.starts_with("all") && name.contains("confirm") {
                            obj_mut(&mut data).insert("warehouses".into(), json!({}));
                            lottery_save(ctx, data);
                            return edit_html(cmd.msg, "✅ 已清空全部奖品库").await;
                        }
                        if name.is_empty() || name == "all" {
                            return edit_html(cmd.msg,
                                "❌ 用法：<code>.lottery prize clear &lt;库&gt;</code> 或 <code>clear all confirm</code>").await;
                        }
                        if let Some(w) = warehouses.as_object_mut() { w.remove(name); }
                        obj_mut(&mut data).insert("warehouses".into(), warehouses);
                        lottery_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 已清空奖品库「{}」", esc(name))).await
                    }
                    _ => edit_html(cmd.msg, LOTTERY_HELP).await,
                }
            }
            "winners" => {
                expire_winners(&mut data);
                lottery_save(ctx, data.clone());
                let Some(act) = jarr(&data, "activities").into_iter().rev()
                    .find(|a| ji64(a, "chat_id", 0) == marked)
                    .or_else(|| jarr(&data, "activities").into_iter().last()) else {
                    return edit_html(cmd.msg, "🎰 暂无抽奖记录").await;
                };
                let aid = ji64(&act, "id", 0);
                let ws: Vec<Value> = jarr(&data, "winners").into_iter()
                    .filter(|w| ji64(w, "activity_id", 0) == aid).collect();
                if ws.is_empty() {
                    return edit_html(cmd.msg, "🎰 本期暂无中奖者").await;
                }
                let lines: Vec<String> = ws.iter().map(|w| {
                    let icon = match jstr(w, "status").as_str() {
                        "sent" => "✅", "expired" => "⌛", _ => "⏳",
                    };
                    format!("{icon} {} <code>{}</code> - {}",
                        esc(&jstr(w, "name")), ji64(w, "user_id", 0), esc(&jstr(w, "prize")))
                }).collect();
                send_long_html(cmd.msg, &format!("🏆 <b>{}</b> 中奖名单\n{}",
                    esc(&jstr(&act, "title")), lines.join("\n"))).await;
                Ok(())
            }
            "claim" => {
                let target = rest.trim();
                if target.is_empty() {
                    return edit_html(cmd.msg, "❌ 用法：<code>.lottery claim &lt;ID/@用户名&gt;</code>").await;
                }
                let uid = if let Ok(n) = target.parse::<i64>() { n } else {
                    match resolve_target(ctx, target).await {
                        Ok((pref, _)) => pref.id.bare_id_unchecked(),
                        Err(e) => return edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                    }
                };
                let mut done = false;
                let ws: Vec<Value> = jarr(&data, "winners").into_iter().map(|mut w| {
                    if ji64(&w, "user_id", 0) == uid && jstr(&w, "status") == "pending" {
                        obj_mut(&mut w).insert("status".into(), json!("sent"));
                        done = true;
                    }
                    w
                }).collect();
                obj_mut(&mut data).insert("winners".into(), json!(ws));
                lottery_save(ctx, data);
                edit_html(cmd.msg, if done { "✅ 已标记发放" } else { "❌ 未找到该用户的待发奖品" }).await
            }
            "expire" => {
                let n = expire_winners(&mut data);
                lottery_save(ctx, data);
                edit_html(cmd.msg, &format!("⌛ 已过期 {n} 份未领奖品")).await
            }
            _ => edit_html(cmd.msg, LOTTERY_HELP).await,
        }
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        if msg.outgoing() || is_private(msg) { return Ok(()); }
        let text = msg.text().trim().to_string();
        if text.is_empty() { return Ok(()); }
        let marked = chat_marked(msg);
        let mut data = lottery_data(ctx);
        // legacy chat_id 迁移：chat_id 为 0 且关键词命中时认领到本群
        let mut act = active_lottery(&data, marked);
        if act.is_none() {
            if let Some(legacy) = jarr(&data, "activities").into_iter().rev().find(|a| {
                ji64(a, "chat_id", -1) == 0 && jstr(a, "status") == "active"
                    && jstr(a, "keyword") == text
            }) {
                let aid = ji64(&legacy, "id", 0);
                let acts: Vec<Value> = jarr(&data, "activities").into_iter().map(|mut a| {
                    if ji64(&a, "id", 0) == aid {
                        obj_mut(&mut a).insert("chat_id".into(), json!(marked));
                    }
                    a
                }).collect();
                obj_mut(&mut data).insert("activities".into(), json!(acts));
                lottery_save(ctx, data.clone());
                act = active_lottery(&data, marked);
            }
        }
        let Some(act) = act else { return Ok(()) };
        if jstr(&act, "status") != "active" || jstr(&act, "keyword") != text {
            return Ok(());
        }
        let Some(sender) = sender_bare(msg) else { return Ok(()) };
        let raw = raw_user_of_sender(msg);
        if raw.as_ref().map(|u| u.bot).unwrap_or(false) { return Ok(()); }
        let aid = ji64(&act, "id", 0);
        let delay = ji64(&act, "delete_delay", 5).max(0) as u64;
        let chat_ref = peer_ref_of(msg).await;
        let mut parts = jarr(&data, "participants");
        let cleanup = |ctx: &Ctx, chat_ref: Option<PeerRef>, ids: Vec<i32>| {
            if let Some(p) = chat_ref {
                let c = ctx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    delete_msgs(&c, p, &ids).await;
                });
            }
        };
        if parts.iter().any(|p| ji64(p, "activity_id", 0) == aid
            && ji64(p, "user_id", 0) == sender) {
            if let Ok(w) = msg.reply("⚠️ 你已经参与过了").await {
                cleanup(ctx, chat_ref, vec![w.id(), msg.id()]);
            }
            return Ok(());
        }
        // 条件校验：不满足静默删除参与消息
        let mut ok = true;
        if jbool(&act, "need_avatar", false) {
            ok = raw.as_ref().map(|u| u.photo.is_some()).unwrap_or(false);
        }
        if ok && jbool(&act, "need_username", false) {
            ok = msg.sender().map(|p| !all_usernames(p).is_empty()).unwrap_or(false);
        }
        if ok {
            let channel = jstr(&act, "channel");
            if !channel.is_empty() {
                ok = match resolve_target(ctx, &channel).await {
                    Ok((cref, _)) => {
                        match sender_ref_of(msg).await {
                            Some(sref) => matches!(
                                ctx.client.invoke(&tl::functions::channels::GetParticipant {
                                    channel: cref.into(), participant: sref.into(),
                                }).await,
                                Ok(tl::enums::channels::ChannelParticipant::Participant(_))),
                            None => false,
                        }
                    }
                    Err(_) => false,
                };
            }
        }
        if !ok {
            if let Some(p) = chat_ref { delete_msgs(ctx, p, &[msg.id()]).await; }
            return Ok(());
        }
        let name = msg.sender().map(peer_display).unwrap_or_else(|| sender.to_string());
        let username = msg.sender().and_then(|p| p.username().map(|s| s.to_string()))
            .unwrap_or_default();
        parts.push(json!({
            "activity_id": aid, "user_id": sender, "name": name,
            "username": username, "time": now_s(),
        }));
        let count = parts.iter().filter(|p| ji64(p, "activity_id", 0) == aid).count();
        obj_mut(&mut data).insert("participants".into(), json!(parts));
        lottery_save(ctx, data);
        let max_p = ji64(&act, "max_participants", 0);
        if let Ok(w) = msg.reply(format!("✅ 参与成功（{count}/{max_p}）").as_str()).await {
            cleanup(ctx, chat_ref, vec![w.id(), msg.id()]);
        }
        if count as i64 >= max_p {
            if let Some(p) = chat_ref {
                let _ = self.draw(ctx, p, marked).await;
            }
        }
        Ok(())
    }
}
fn raw_user_of_sender(msg: &Message) -> Option<tl::types::User> {
    msg.sender().and_then(raw_user_of)
}

// ---------------------------------------------------------------- name
const NAME_PATH: &str = "assets/name/name.json";
#[derive(Default)]
struct NamePlugin { scheduler: Mutex<bool> }
const NAME_HELP: &str = "🕐 <b>name - 自动改名（时间/文字/天气）</b>\n\n\
• <code>.name save</code> - 保存当前名字为原始名（首次必须）\n\
• <code>.name on|off</code> - 开关\n\
• <code>.name mode</code> - 切换 time/text/both\n\
• <code>.name status</code> / <code>.name config</code> / <code>.name update</code> / <code>.name reset</code>\n\
• <code>.name tz [时区|list|on|off|format GMT|UTC|simp|offset|custom:文本]</code>\n\
• <code>.name emoji on|off</code> · <code>.name time on|off</code>\n\
• <code>.name text on|off|add &lt;文字&gt;|del &lt;序号&gt;|list|clear confirm</code>\n\
• <code>.name weather [set &lt;地点&gt;|on|off]</code>\n\
• <code>.name style normal|italic|double|sans|mono|outline</code>\n\
• <code>.name order name,text,time,weather,emoji,timezone</code>\n\
• <code>.name show [time|text|weather on|off|reset]</code>";

fn name_data(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(NAME_PATH);
    if !v.is_object() || v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        let legacy = ctx.store.get("assets/autochangename/autochangename.json");
        if legacy.is_object() && !legacy.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            v = legacy;
            let _ = ctx.store.set(NAME_PATH, v.clone());
        }
    }
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    o.entry("users").or_insert_with(|| json!({}));
    o.entry("random_texts").or_insert_with(|| json!([]));
    v
}
fn name_save(ctx: &Ctx, v: Value) { let _ = ctx.store.set(NAME_PATH, v); }
fn name_user(data: &Value, uid: i64) -> Option<Value> {
    data.get("users")?.get(uid.to_string()).cloned()
}
fn name_put_user(data: &mut Value, uid: i64, user: Value) {
    if let Some(users) = obj_mut(data).get_mut("users").and_then(|u| u.as_object_mut()) {
        users.insert(uid.to_string(), user);
    }
}
fn default_name_user(uid: i64) -> Value {
    json!({
        "user_id": uid, "timezone": "Asia/Shanghai",
        "original_first_name": "", "original_last_name": null,
        "is_enabled": false, "mode": "time", "last_update": null,
        "text_index": 0, "show_clock_emoji": false, "show_time": true,
        "show_timezone": false, "display_order": "name,time",
        "timezone_format": "GMT", "weather_enabled": false,
        "weather_location": "", "weather_compact": "", "weather_cache_ts": 0,
        "text_style": "normal", "displayComponents": [],
    })
}
fn strip_name_decor(name: &str) -> String {
    let mut s = name.to_string();
    // 去 HH:MM
    let re = regex::Regex::new(r"\s*\d{1,2}:\d{2}\s*").unwrap();
    s = re.replace_all(&s, " ").to_string();
    for e in ["🕛","🕐","🕑","🕒","🕓","🕔","🕕","🕖","🕗","🕘","🕙","🕚","🕜","🕝","🕞","🕟","🕠","🕡","🕢","🕣","🕤","🕥","🕦","🕧"] {
        s = s.replace(e, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
/// 用系统 date + TZ 取时区时间（无 chrono-tz 依赖时的最优解）
async fn tz_now(tz: &str) -> Option<(String, i32, String)> {
    // 返回 (HH:MM, hour, %z 如 +0800) 与缩写
    let out = tokio::process::Command::new("date")
        .env("TZ", tz).arg("+%H:%M|%H|%z|%Z")
        .output().await.ok()?;
    if !out.status.success() { return None; }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let parts: Vec<&str> = s.split('|').collect();
    if parts.len() != 4 { return None; }
    Some((parts[0].to_string(), parts[1].parse().unwrap_or(0),
        format!("{}|{}", parts[2], parts[3])))
}
fn tz_valid(tz: &str) -> bool {
    if tz.is_empty() || tz.contains("..") { return false; }
    std::path::Path::new(&format!("/usr/share/zoneinfo/{tz}")).exists()
        || matches!(tz, "UTC" | "GMT" | "Asia/Shanghai" | "Asia/Chongqing")
}
fn clock_emoji(hour: i32) -> &'static str {
    ["🕛","🕐","🕑","🕒","🕓","🕔","🕕","🕖","🕗","🕘","🕙","🕚"]
        .get((hour.rem_euclid(12)) as usize).copied().unwrap_or("🕛")
}
fn style_text(s: &str, style: &str) -> String {
    if style == "normal" || style.is_empty() { return s.to_string(); }
    s.chars().map(|c| {
        let (digit_base, upper_base, lower_base): (u32, u32, u32) = match style {
            "italic" => (0x1D7CE, 0x1D434, 0x1D44E), // 数字无斜体，用粗体数字近似
            "double" => (0x1D7D8, 0x1D538, 0x1D552),
            "sans" => (0x1D7E2, 0x1D5A0, 0x1D5BA),
            "mono" => (0x1D7F6, 0x1D670, 0x1D68A),
            "outline" => (0x1D7D8, 0x1D538, 0x1D552),
            _ => return c,
        };
        match c {
            '0'..='9' => char::from_u32(digit_base + (c as u32 - '0' as u32)).unwrap_or(c),
            'A'..='Z' => {
                // double-struck 例外字母
                if style == "double" || style == "outline" {
                    match c {
                        'C' => return 'ℂ', 'H' => return 'ℍ', 'N' => return 'ℕ',
                        'P' => return 'ℙ', 'Q' => return 'ℚ', 'R' => return 'ℝ',
                        'Z' => return 'ℤ', _ => {}
                    }
                }
                char::from_u32(upper_base + (c as u32 - 'A' as u32)).unwrap_or(c)
            }
            'a'..='z' => {
                if (style == "italic") && c == 'h' { return 'ℎ'; }
                char::from_u32(lower_base + (c as u32 - 'a' as u32)).unwrap_or(c)
            }
            _ => c,
        }
    }).collect()
}
async fn weather_compact(ctx: &Ctx, user: &mut Value) -> String {
    let loc = jstr(user, "weather_location");
    if loc.is_empty() { return String::new(); }
    let cache_ts = ji64(user, "weather_cache_ts", 0);
    let cached = jstr(user, "weather_compact");
    if !cached.is_empty() && now_s() - cache_ts < 1800 { return cached; }
    if cached.is_empty() && cache_ts > 0 && now_s() - cache_ts < 300 { return String::new(); }
    let result = fetch_weather(ctx, &loc).await;
    match result {
        Some(s) => {
            let o = obj_mut(user);
            o.insert("weather_compact".into(), json!(s));
            o.insert("weather_cache_ts".into(), json!(now_s()));
            s
        }
        None => {
            obj_mut(user).insert("weather_cache_ts".into(), json!(now_s()));
            cached
        }
    }
}
async fn fetch_weather(ctx: &Ctx, loc: &str) -> Option<String> {
    let geo_url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=zh&format=json",
        urlencoding::encode(loc));
    let geo: Value = ctx.http.get(&geo_url)
        .timeout(Duration::from_secs(10)).send().await.ok()?
        .json().await.ok()?;
    let first = geo.get("results")?.as_array()?.first()?;
    let lat = first.get("latitude")?.as_f64()?;
    let lon = first.get("longitude")?.as_f64()?;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code");
    let v: Value = ctx.http.get(&url)
        .timeout(Duration::from_secs(10)).send().await.ok()?
        .json().await.ok()?;
    let cur = v.get("current")?;
    let temp = cur.get("temperature_2m")?.as_f64()?;
    let code = cur.get("weather_code")?.as_i64().unwrap_or(0);
    let emoji = match code {
        0 => "☀️", 1 | 2 => "🌤", 3 => "☁️", 45 | 48 => "🌫",
        51 | 53 | 55 | 56 | 57 => "🌦",
        61 | 63 | 65 | 66 | 67 | 80 | 81 | 82 => "🌧",
        71 | 73 | 75 | 77 | 85 | 86 => "🌨",
        95 | 96 | 99 => "⛈",
        _ => "🌡",
    };
    Some(format!("{emoji} {}°C", temp.round() as i64))
}

impl NamePlugin {
    async fn apply(&self, ctx: &Ctx, force: bool) -> Result<String, String> {
        let mut data = name_data(ctx);
        let Some(mut user) = name_user(&data, ctx.me_id) else {
            return Err("尚未保存原始名字，请先 .name save".into());
        };
        if !jbool(&user, "is_enabled", false) && !force {
            return Err("自动改名未开启".into());
        }
        let last = user.get("last_update").and_then(|x| x.as_i64()).unwrap_or(0);
        if !force && last > 0 && last <= now_s() && now_s() - last < 30 {
            return Ok("距上次更新不足 30 秒，已跳过".into());
        }
        let mode = jstr(&user, "mode");
        let components: Vec<String> = user.get("displayComponents")
            .and_then(|c| c.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let gate = |name: &str| components.is_empty() || components.iter().any(|c| c == name);
        let tz = jstr(&user, "timezone");
        let (hhmm, hour, offset_abbr) = tz_now(if tz.is_empty() { "Asia/Shanghai" } else { &tz })
            .await.unwrap_or_else(|| ("--:--".into(), 0, "+0000|UTC".into()));
        let (offset, abbr) = offset_abbr.split_once('|')
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .unwrap_or(("+0000".into(), "UTC".into()));
        let style = jstr(&user, "text_style");
        let show_time = jbool(&user, "show_time", true) && gate("time")
            && matches!(mode.as_str(), "time" | "both" | "text");
        let texts = jarr_str(&data, "random_texts");
        let mut text_part = String::new();
        if (mode == "text" || mode == "both") && gate("text") && !texts.is_empty() {
            let idx = (ji64(&user, "text_index", 0) as usize) % texts.len();
            text_part = texts[idx].clone();
            obj_mut(&mut user).insert("text_index".into(),
                json!((idx + 1) % texts.len()));
        }
        let weather = if jbool(&user, "weather_enabled", false) {
            weather_compact(ctx, &mut user).await
        } else { String::new() };
        let tz_label = if jbool(&user, "show_timezone", false) {
            let fmt = jstr(&user, "timezone_format");
            if let Some(custom) = fmt.strip_prefix("custom:") {
                custom.to_string()
            } else {
                let sign = &offset[..1];
                let oh: i32 = offset[1..3].parse().unwrap_or(0);
                let om: i32 = offset[3..5].parse().unwrap_or(0);
                let off_str = if om == 0 { format!("{sign}{oh}") }
                    else { format!("{sign}{oh}:{om:02}") };
                match fmt.as_str() {
                    "UTC" => format!("UTC{off_str}"),
                    "simp" => if abbr.is_empty() { format!("GMT{off_str}") } else { abbr.clone() },
                    "offset" => off_str,
                    _ => format!("GMT{off_str}"),
                }
            }
        } else { String::new() };
        let mut parts: HashMap<&str, String> = HashMap::new();
        parts.insert("name", jstr(&user, "original_first_name"));
        if !text_part.is_empty() { parts.insert("text", style_text(&text_part, &style)); }
        if show_time { parts.insert("time", style_text(&hhmm, &style)); }
        if !weather.is_empty() { parts.insert("weather", style_text(&weather, &style)); }
        if jbool(&user, "show_clock_emoji", false) {
            parts.insert("emoji", clock_emoji(hour).to_string());
        }
        if !tz_label.is_empty() { parts.insert("timezone", style_text(&tz_label, &style)); }
        let order: Vec<String> = jstr(&user, "display_order")
            .split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        let mut ordered: Vec<String> = Vec::new();
        for key in &order {
            if let Some(v) = parts.remove(key.as_str()) { ordered.push(v); }
        }
        for key in ["name", "text", "time", "weather", "emoji", "timezone"] {
            if let Some(v) = parts.remove(key) { ordered.push(v); }
        }
        let first = trunc_plain(&ordered.join(" "), 64);
        let last_name = user.get("original_last_name")
            .and_then(|x| x.as_str()).map(|s| trunc_plain(s, 64));
        let res = ctx.client.invoke(&tl::functions::account::UpdateProfile {
            first_name: Some(first.clone()),
            last_name,
            about: None,
        }).await;
        match res {
            Ok(_) => {
                obj_mut(&mut user).insert("last_update".into(), json!(now_s()));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                Ok(format!("已更新名字：{first}"))
            }
            Err(e) => {
                let s = e.to_string();
                if s.contains("USERNAME_NOT_MODIFIED") || s.contains("not modified") {
                    obj_mut(&mut user).insert("last_update".into(), json!(now_s()));
                    name_put_user(&mut data, ctx.me_id, user);
                    name_save(ctx, data);
                    return Ok(format!("名字未变化：{first}"));
                }
                if let Some(wait) = flood_wait_secs(&s) {
                    obj_mut(&mut user).insert("last_update".into(),
                        json!(now_s() + wait.min(3600)));
                    name_put_user(&mut data, ctx.me_id, user);
                    name_save(ctx, data);
                    return Err(format!("触发限流，{wait} 秒后再试"));
                }
                Err(friendly_err(&s))
            }
        }
    }
    fn ensure_scheduler(&self, ctx: &Ctx) {
        {
            let mut g = self.scheduler.lock().unwrap();
            if *g { return; }
            *g = true;
        }
        let plugin = NamePlugin::default();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            loop {
                let now = chrono::Local::now();
                let wait = 60 - chrono::Timelike::second(&now) as u64;
                tokio::time::sleep(Duration::from_secs(wait.max(1))).await;
                let data = name_data(&ctx);
                let enabled = name_user(&data, ctx.me_id)
                    .map(|u| jbool(&u, "is_enabled", false)).unwrap_or(false);
                if enabled {
                    let _ = plugin.apply(&ctx, false).await;
                }
            }
        });
    }
}

#[async_trait]
impl Plugin for NamePlugin {
    fn name(&self) -> &'static str { "name" }
    fn desc(&self) -> &'static str { "自动改名（时间/文字/天气）" }
    fn commands(&self) -> &'static [&'static str] { &["name", "acn"] }
    fn help(&self) -> String { NAME_HELP.into() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let data = name_data(ctx);
        if name_user(&data, ctx.me_id)
            .map(|u| jbool(&u, "is_enabled", false)).unwrap_or(false) {
            self.ensure_scheduler(ctx);
        }
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if cmd.msg.peer_id().kind() == PeerKind::Channel && !is_private(cmd.msg)
            && sender_bare(cmd.msg) != Some(ctx.me_id) {
            return edit_html(cmd.msg, "❌ 频道身份不能使用自动改名").await;
        }
        let arg = cmd.args.trim();
        let (sub, rest) = first_word(arg);
        let sub_l = sub.to_lowercase();
        let mut data = name_data(ctx);
        let existing = name_user(&data, ctx.me_id);
        if existing.is_none() && !matches!(sub_l.as_str(), "save" | "help" | "h" | "status" | "") {
            return edit_html(cmd.msg,
                "🕐 首次使用请先 <code>.name save</code> 保存当前名字").await;
        }
        match sub_l.as_str() {
            "" | "help" | "h" => edit_html(cmd.msg, NAME_HELP).await,
            "save" => {
                let me = match ctx.client.get_me().await {
                    Ok(m) => m,
                    Err(e) => return edit_html(cmd.msg,
                        &format!("❌ {}", esc(&friendly_err(&e.to_string())))).await,
                };
                let mut user = existing.unwrap_or_else(|| default_name_user(ctx.me_id));
                let first = strip_name_decor(me.first_name().unwrap_or(""));
                let last = me.last_name().map(|s| s.to_string());
                let o = obj_mut(&mut user);
                o.insert("original_first_name".into(), json!(first));
                o.insert("original_last_name".into(),
                    last.map(Value::String).unwrap_or(Value::Null));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 已保存原始名字：{}", esc(&first))).await
            }
            "on" | "enable" => {
                let mut user = existing.unwrap();
                obj_mut(&mut user).insert("is_enabled".into(), json!(true));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                self.ensure_scheduler(ctx);
                match self.apply(ctx, true).await {
                    Ok(s) => edit_html(cmd.msg, &format!("✅ 自动改名已开启，{}", esc(&s))).await,
                    Err(e) => edit_html(cmd.msg, &format!("✅ 已开启，但更新失败：{}", esc(&e))).await,
                }
            }
            "off" | "disable" | "reset" => {
                let mut user = existing.unwrap();
                obj_mut(&mut user).insert("is_enabled".into(), json!(false));
                let first = jstr(&user, "original_first_name");
                let last = user.get("original_last_name")
                    .and_then(|x| x.as_str()).map(|s| s.to_string());
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                let _ = ctx.client.invoke(&tl::functions::account::UpdateProfile {
                    first_name: Some(first.clone()), last_name: last, about: None,
                }).await;
                edit_html(cmd.msg, &format!("✅ 已关闭并恢复原始名字：{}", esc(&first))).await
            }
            "mode" => {
                let mut user = existing.unwrap();
                let next = match jstr(&user, "mode").as_str() {
                    "time" => "text", "text" => "both", _ => "time",
                };
                obj_mut(&mut user).insert("mode".into(), json!(next));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 模式已切换为 <code>{next}</code>")).await
            }
            "status" | "config" => {
                let Some(user) = existing else {
                    return edit_html(cmd.msg, "🕐 尚未保存原始名字，请先 <code>.name save</code>").await;
                };
                let texts = jarr_str(&data, "random_texts");
                edit_html(cmd.msg, &format!(
                    "🕐 <b>自动改名状态</b>\n开关：{}\n原始名：{}\n模式：{}\n时区：{}（显示 {}，格式 {}）\n时间：{} 时钟表情：{}\n顺序：{}\n样式：{}\n天气：{} {}\n轮换文字：{} 条",
                    if jbool(&user, "is_enabled", false) { "开" } else { "关" },
                    esc(&jstr(&user, "original_first_name")),
                    jstr(&user, "mode"), jstr(&user, "timezone"),
                    if jbool(&user, "show_timezone", false) { "开" } else { "关" },
                    jstr(&user, "timezone_format"),
                    if jbool(&user, "show_time", true) { "开" } else { "关" },
                    if jbool(&user, "show_clock_emoji", false) { "开" } else { "关" },
                    jstr(&user, "display_order"), jstr(&user, "text_style"),
                    if jbool(&user, "weather_enabled", false) { "开" } else { "关" },
                    esc(&jstr(&user, "weather_location")), texts.len())).await
            }
            "update" | "now" => match self.apply(ctx, true).await {
                Ok(s) => edit_html(cmd.msg, &format!("✅ {}", esc(&s))).await,
                Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
            },
            "tz" | "timezone" => {
                let mut user = existing.unwrap();
                let r = rest.trim();
                if r.is_empty() {
                    return edit_html(cmd.msg, &format!("🕐 当前时区：<code>{}</code>",
                        jstr(&user, "timezone"))).await;
                }
                if r == "list" {
                    return edit_html(cmd.msg,
                        "🕐 常用时区：Asia/Shanghai, Asia/Tokyo, Asia/Singapore, Europe/London, Europe/Berlin, America/New_York, America/Los_Angeles, UTC").await;
                }
                if r == "on" || r == "off" {
                    obj_mut(&mut user).insert("show_timezone".into(), json!(r == "on"));
                    name_put_user(&mut data, ctx.me_id, user);
                    name_save(ctx, data);
                    return edit_html(cmd.msg, &format!("✅ 时区显示已{}", if r == "on" { "开启" } else { "关闭" })).await;
                }
                if let Some(fmt) = r.strip_prefix("format ") {
                    let fmt = fmt.trim();
                    let ok = matches!(fmt, "GMT" | "UTC" | "simp" | "offset")
                        || fmt.starts_with("custom:");
                    if !ok {
                        return edit_html(cmd.msg, "❌ 格式须为 GMT/UTC/simp/offset/custom:文本").await;
                    }
                    obj_mut(&mut user).insert("timezone_format".into(), json!(fmt));
                    name_put_user(&mut data, ctx.me_id, user);
                    name_save(ctx, data);
                    return edit_html(cmd.msg, &format!("✅ 时区格式已设为 <code>{}</code>", esc(fmt))).await;
                }
                if !tz_valid(r) {
                    return edit_html(cmd.msg, &format!("❌ 无效时区：{}", esc(r))).await;
                }
                obj_mut(&mut user).insert("timezone".into(), json!(r));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 时区已设为 <code>{}</code>", esc(r))).await
            }
            "emoji" | "time" => {
                let mut user = existing.unwrap();
                let on = match rest.trim() { "on" => true, "off" => false,
                    _ => return edit_html(cmd.msg, NAME_HELP).await };
                let key = if sub_l == "emoji" { "show_clock_emoji" } else { "show_time" };
                obj_mut(&mut user).insert(key.into(), json!(on));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ {sub_l} 已{}", if on { "开启" } else { "关闭" })).await
            }
            "text" => {
                let (tsub, trest) = first_word(rest);
                let mut texts = jarr_str(&data, "random_texts");
                match tsub {
                    "on" | "off" => {
                        let mut user = existing.unwrap();
                        let on = tsub == "on";
                        let mode = if on {
                            if jbool(&user, "show_time", true) { "both" } else { "text" }
                        } else { "time" };
                        obj_mut(&mut user).insert("mode".into(), json!(mode));
                        name_put_user(&mut data, ctx.me_id, user);
                        name_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 文字轮换已{}（模式 {mode}）",
                            if on { "开启" } else { "关闭" })).await
                    }
                    "add" => {
                        let t = trest.trim();
                        if t.is_empty() {
                            return edit_html(cmd.msg, "❌ 用法：<code>.name text add &lt;文字&gt;</code>").await;
                        }
                        if t.chars().count() > 50 {
                            return edit_html(cmd.msg, "❌ 每条文字不能超过 50 字").await;
                        }
                        if texts.len() >= 100 {
                            return edit_html(cmd.msg, "❌ 文字已达上限 100 条").await;
                        }
                        if texts.iter().any(|x| x == t) {
                            return edit_html(cmd.msg, "⚠️ 该文字已存在").await;
                        }
                        texts.push(t.to_string());
                        obj_mut(&mut data).insert("random_texts".into(), json!(texts));
                        name_save(ctx, data);
                        edit_html(cmd.msg, "✅ 已添加").await
                    }
                    "del" | "rm" => {
                        let n: usize = trest.trim().parse().unwrap_or(0);
                        if n < 1 || n > texts.len() {
                            return edit_html(cmd.msg, "❌ 序号无效，用 text list 查看").await;
                        }
                        let removed = texts.remove(n - 1);
                        obj_mut(&mut data).insert("random_texts".into(), json!(texts));
                        name_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 已删除：{}", esc(&removed))).await
                    }
                    "list" => {
                        if texts.is_empty() {
                            return edit_html(cmd.msg, "🕐 暂无轮换文字").await;
                        }
                        let lines: Vec<String> = texts.iter().enumerate()
                            .map(|(i, t)| format!("{}. {}", i + 1, esc(t))).collect();
                        send_long_html(cmd.msg, &format!("🕐 <b>轮换文字（{}）</b>\n{}",
                            texts.len(), lines.join("\n"))).await;
                        Ok(())
                    }
                    "clear" => {
                        if trest.trim() != "confirm" {
                            return edit_html(cmd.msg,
                                "⚠️ 确认清空请用 <code>.name text clear confirm</code>").await;
                        }
                        obj_mut(&mut data).insert("random_texts".into(), json!([]));
                        name_save(ctx, data);
                        edit_html(cmd.msg, "✅ 已清空轮换文字").await
                    }
                    _ => edit_html(cmd.msg, NAME_HELP).await,
                }
            }
            "weather" => {
                let mut user = existing.unwrap();
                let (wsub, wrest) = first_word(rest);
                match wsub {
                    "set" => {
                        let loc = wrest.trim();
                        if loc.is_empty() {
                            return edit_html(cmd.msg, "❌ 用法：<code>.name weather set &lt;地点&gt;</code>").await;
                        }
                        let o = obj_mut(&mut user);
                        o.insert("weather_location".into(), json!(loc));
                        o.insert("weather_enabled".into(), json!(true));
                        o.insert("weather_cache_ts".into(), json!(0));
                        o.insert("weather_compact".into(), json!(""));
                        name_put_user(&mut data, ctx.me_id, user);
                        name_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 天气地点已设为 {} 并开启", esc(loc))).await
                    }
                    "on" | "off" => {
                        obj_mut(&mut user).insert("weather_enabled".into(), json!(wsub == "on"));
                        name_put_user(&mut data, ctx.me_id, user);
                        name_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ 天气已{}", if wsub == "on" { "开启" } else { "关闭" })).await
                    }
                    "" => edit_html(cmd.msg, &format!("🌤 天气：{}，地点：{}",
                        if jbool(&user, "weather_enabled", false) { "开" } else { "关" },
                        esc(&jstr(&user, "weather_location")))).await,
                    _ => edit_html(cmd.msg, NAME_HELP).await,
                }
            }
            "style" => {
                let s = rest.trim().to_lowercase();
                if !matches!(s.as_str(), "normal" | "italic" | "double" | "sans" | "mono" | "outline") {
                    return edit_html(cmd.msg, "❌ 样式须为 normal/italic/double/sans/mono/outline").await;
                }
                let mut user = existing.unwrap();
                obj_mut(&mut user).insert("text_style".into(), json!(s));
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 样式已设为 <code>{s}</code> 示例 {}", style_text("12:34", &s))).await
            }
            "order" => {
                let r = rest.trim();
                if r.is_empty() {
                    let user = existing.unwrap();
                    return edit_html(cmd.msg, &format!("🕐 当前顺序：<code>{}</code>",
                        jstr(&user, "display_order"))).await;
                }
                let valid = ["name", "text", "time", "weather", "emoji", "timezone"];
                let mut seen: Vec<String> = Vec::new();
                for tok in r.split([',', ' ']) {
                    let tok = tok.trim().to_lowercase();
                    if tok.is_empty() { continue; }
                    if !valid.contains(&tok.as_str()) {
                        return edit_html(cmd.msg, &format!("❌ 无效组件：{}", esc(&tok))).await;
                    }
                    if !seen.contains(&tok) { seen.push(tok); }
                }
                let mut user = existing.unwrap();
                let o = obj_mut(&mut user);
                o.insert("display_order".into(), json!(seen.join(",")));
                o.insert("show_time".into(), json!(seen.iter().any(|x| x == "time")));
                o.insert("show_clock_emoji".into(), json!(seen.iter().any(|x| x == "emoji")));
                o.insert("show_timezone".into(), json!(seen.iter().any(|x| x == "timezone")));
                if seen.iter().any(|x| x == "weather") {
                    o.insert("weather_enabled".into(), json!(true));
                }
                name_put_user(&mut data, ctx.me_id, user);
                name_save(ctx, data);
                edit_html(cmd.msg, &format!("✅ 顺序已设为 <code>{}</code>", seen.join(","))).await
            }
            "show" => {
                let (ssub, srest) = first_word(rest);
                let mut user = existing.unwrap();
                match ssub {
                    "reset" => {
                        let comps = match jstr(&user, "mode").as_str() {
                            "time" => vec!["time"],
                            _ => vec!["text", "time"],
                        };
                        obj_mut(&mut user).insert("displayComponents".into(), json!(comps));
                        name_put_user(&mut data, ctx.me_id, user);
                        name_save(ctx, data);
                        edit_html(cmd.msg, "✅ 显示组件已重置").await
                    }
                    "time" | "text" | "weather" => {
                        let on = match srest.trim() { "on" => true, "off" => false,
                            _ => return edit_html(cmd.msg, NAME_HELP).await };
                        let mut comps: Vec<String> = user.get("displayComponents")
                            .and_then(|c| c.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();
                        if comps.is_empty() { comps = vec!["text".into(), "time".into()]; }
                        if on {
                            if !comps.iter().any(|c| c == ssub) { comps.push(ssub.to_string()); }
                        } else {
                            comps.retain(|c| c != ssub);
                        }
                        let o = obj_mut(&mut user);
                        o.insert("displayComponents".into(), json!(comps));
                        if ssub == "time" { o.insert("show_time".into(), json!(on)); }
                        if ssub == "weather" { o.insert("weather_enabled".into(), json!(on)); }
                        name_put_user(&mut data, ctx.me_id, user);
                        name_save(ctx, data);
                        edit_html(cmd.msg, &format!("✅ {ssub} 显示已{}", if on { "开启" } else { "关闭" })).await
                    }
                    "" => edit_html(cmd.msg, &format!("🕐 显示组件：{}",
                        user.get("displayComponents").map(|c| c.to_string()).unwrap_or_default())).await,
                    _ => edit_html(cmd.msg, NAME_HELP).await,
                }
            }
            _ => edit_html(cmd.msg, NAME_HELP).await,
        }
    }
}

// ---------------------------------------------------------------- music
const MUSIC_PATH: &str = "assets/music/music_config.json";
struct Music;
const MUSIC_HELP: &str = "🎵 <b>music - 搜索/下载音乐</b>\n\n\
• <code>.music &lt;歌手 - 歌名 [- 专辑]&gt;</code>\n\
• <code>.music &lt;YouTube 链接&gt;</code>\n\
• <code>.music config</code> - 查看配置（密钥仅显示是否设置）\n\
• <code>.music set cookie|proxy|api_key|base_url|model|quality &lt;值|none&gt;</code>\n\
• <code>.music clear</code> - 清理临时下载\n\
依赖系统 yt-dlp 与 ffmpeg（缺失时明确报错，不自动安装）";

fn music_config(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(MUSIC_PATH);
    if !v.is_object() { v = json!({}); }
    // legacy 分组兼容
    let legacy: Vec<(String, Value)> = {
        let mut out = Vec::new();
        if let Some(s) = v.get("settings") {
            if let Some(k) = s.get("apikey") { out.push(("music_gemini_api_key".into(), k.clone())); }
        }
        if let Some(c) = v.get("cookies") {
            if let Some(k) = c.get("ytdlp") { out.push(("music_ytdlp_cookie".into(), k.clone())); }
        }
        out
    };
    let o = obj_mut(&mut v);
    for (k, val) in legacy { o.entry(k).or_insert(val); }
    o.entry("music_gemini_api_key").or_insert_with(|| json!(""));
    o.entry("music_ytdlp_cookie").or_insert_with(|| json!(""));
    o.entry("music_ytdlp_proxy").or_insert_with(|| json!(""));
    o.entry("music_gemini_base_url")
        .or_insert_with(|| json!("https://generativelanguage.googleapis.com"));
    o.entry("music_gemini_model").or_insert_with(|| json!("gemini-2.0-flash"));
    o.entry("music_audio_quality").or_insert_with(|| json!(""));
    o.entry("music_gemini_temperature").or_insert_with(|| json!(0.0));
    o.entry("music_gemini_top_p").or_insert_with(|| json!(0.6));
    o.entry("music_gemini_top_k").or_insert_with(|| json!(20));
    o.entry("music_ytdlp_cookie_browser").or_insert_with(|| json!(""));
    v
}
fn music_save(ctx: &Ctx, v: Value) { let _ = ctx.store.set(MUSIC_PATH, v); }
fn ytdlp_cmd() -> Option<Vec<String>> {
    if which("yt-dlp") { return Some(vec!["yt-dlp".into()]); }
    if which("python3") { return Some(vec!["python3".into(), "-m".into(), "yt_dlp".into()]); }
    if which("python") { return Some(vec!["python".into(), "-m".into(), "yt_dlp".into()]); }
    None
}
fn cookie_to_netscape(raw: &str) -> String {
    let raw = raw.trim();
    if raw.contains("# Netscape") || raw.contains("\tTRUE\t") || raw.contains("\tFALSE\t") {
        return raw.to_string();
    }
    // JSON 数组（EditThisCookie 等）
    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) {
        let mut out = String::from("# Netscape HTTP Cookie File\n");
        for c in arr {
            let domain = jstr(&c, "domain");
            if domain.is_empty() { continue; }
            let path = { let p = jstr(&c, "path"); if p.is_empty() { "/".into() } else { p } };
            let secure = if jbool(&c, "secure", false) { "TRUE" } else { "FALSE" };
            let exp = c.get("expirationDate").and_then(|x| x.as_f64())
                .map(|x| x as i64).unwrap_or(0);
            out.push_str(&format!("{domain}\t{}\t{path}\t{secure}\t{exp}\t{}\t{}\n",
                if domain.starts_with('.') { "TRUE" } else { "FALSE" },
                jstr(&c, "name"), jstr(&c, "value")));
        }
        return out;
    }
    // key=value; key2=value2
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for pair in raw.split(';') {
        let pair = pair.trim();
        if let Some((k, v)) = pair.split_once('=') {
            if !k.trim().is_empty() {
                out.push_str(&format!(
                    ".youtube.com\tTRUE\t/\tTRUE\t0\t{}\t{}\n", k.trim(), v.trim()));
            }
        }
    }
    out
}
async fn gemini_parse(ctx: &Ctx, cfg: &Value, query: &str) -> Option<(String, String, String)> {
    let key = jstr(cfg, "music_gemini_api_key");
    if key.is_empty() { return None; }
    let base = jstr(cfg, "music_gemini_base_url");
    let model = jstr(cfg, "music_gemini_model");
    let url = format!("{}/v1beta/models/{}:generateContent?key={}",
        base.trim_end_matches('/'), model, urlencoding::encode(&key));
    let prompt = format!(
        "解析这个音乐搜索请求，只输出三行：\n歌曲名: <歌名>\n歌手: <歌手>\n专辑: <专辑或留空>\n请求：{query}");
    let body = json!({
        "contents": [{"parts": [{"text": prompt}]}],
        "tools": [{"google_search": {}}],
        "generationConfig": {
            "temperature": cfg.get("music_gemini_temperature").cloned().unwrap_or(json!(0.0)),
            "topP": cfg.get("music_gemini_top_p").cloned().unwrap_or(json!(0.6)),
            "topK": cfg.get("music_gemini_top_k").cloned().unwrap_or(json!(20)),
        },
    });
    let v: Value = ctx.http.post(&url).json(&body)
        .timeout(Duration::from_secs(30)).send().await.ok()?
        .json().await.ok()?;
    let text = v.pointer("/candidates/0/content/parts/0/text")?.as_str()?;
    let (mut title, mut artist, mut album) = (String::new(), String::new(), String::new());
    for line in text.lines() {
        let line = line.trim();
        if let Some(x) = line.strip_prefix("歌曲名:").or_else(|| line.strip_prefix("歌曲名：")) {
            title = x.trim().to_string();
        } else if let Some(x) = line.strip_prefix("歌手:").or_else(|| line.strip_prefix("歌手：")) {
            artist = x.trim().to_string();
        } else if let Some(x) = line.strip_prefix("专辑:").or_else(|| line.strip_prefix("专辑：")) {
            album = x.trim().to_string();
        }
    }
    if title.is_empty() && artist.is_empty() { None } else { Some((title, artist, album)) }
}

#[async_trait]
impl Plugin for Music {
    fn name(&self) -> &'static str { "music" }
    fn desc(&self) -> &'static str { "搜索下载音乐（yt-dlp）" }
    fn commands(&self) -> &'static [&'static str] { &["music"] }
    fn help(&self) -> String { MUSIC_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        if arg.is_empty() || arg == "help" || arg == "h" {
            return edit_html(cmd.msg, MUSIC_HELP).await;
        }
        let mut cfg = music_config(ctx);
        if arg == "config" {
            let set = |k: &str| if jstr(&cfg, k).is_empty() { "未设置" } else { "已设置" };
            return edit_html(cmd.msg, &format!(
                "🎵 <b>music 配置</b>\nCookie：{}\nAPI Key：{}\n代理：{}\nGemini 地址：{}\n模型：{}\n音质：{}",
                set("music_ytdlp_cookie"), set("music_gemini_api_key"),
                esc(&{ let p = jstr(&cfg, "music_ytdlp_proxy");
                    if p.is_empty() { "未设置".into() } else { p } }),
                esc(&jstr(&cfg, "music_gemini_base_url")),
                esc(&jstr(&cfg, "music_gemini_model")),
                esc(&{ let q = jstr(&cfg, "music_audio_quality");
                    if q.is_empty() { "best/auto".into() } else { q } }))).await;
        }
        if arg == "clear" {
            let dir = ctx.root.join("temp/music");
            let mut n = 0;
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    if std::fs::remove_file(e.path()).is_ok() { n += 1; }
                }
            }
            return edit_html(cmd.msg, &format!("🧹 已清理 {n} 个临时文件")).await;
        }
        if let Some(rest) = arg.strip_prefix("set ") {
            let (key, value) = first_word(rest);
            let value = value.trim().to_string();
            let clear = matches!(value.as_str(), "none" | "clear" | "空" | "取消" | "");
            let store_key = match key {
                "cookie" => "music_ytdlp_cookie",
                "proxy" => "music_ytdlp_proxy",
                "api_key" => "music_gemini_api_key",
                "base_url" | "baseurl" => "music_gemini_base_url",
                "model" => "music_gemini_model",
                "quality" => "music_audio_quality",
                _ => return edit_html(cmd.msg, MUSIC_HELP).await,
            };
            if !clear {
                match key {
                    "proxy" => {
                        if !["socks5://", "socks5h://", "http://", "https://"]
                            .iter().any(|p| value.starts_with(p)) {
                            return edit_html(cmd.msg,
                                "❌ 代理须以 socks5://、socks5h://、http:// 或 https:// 开头").await;
                        }
                    }
                    "base_url" | "baseurl" => {
                        let ok = value.starts_with("https://")
                            || value.starts_with("http://localhost")
                            || value.starts_with("http://127.0.0.1")
                            || value.starts_with("http://[::1]");
                        if !ok {
                            return edit_html(cmd.msg,
                                "❌ base_url 须为 HTTPS（本机地址可用 HTTP）").await;
                        }
                    }
                    "model" => {
                        let ok = !value.is_empty() && value.len() <= 100
                            && value.chars().all(|c| c.is_ascii_alphanumeric()
                                || matches!(c, '.' | '_' | '-'));
                        if !ok { return edit_html(cmd.msg, "❌ 模型名无效").await; }
                    }
                    "quality" => {
                        let ok = value == "auto" || value == "best"
                            || value.parse::<i64>().map(|n| (0..=10).contains(&n)).unwrap_or(false)
                            || matches!(value.as_str(),
                                "64k"|"96k"|"128k"|"160k"|"192k"|"256k"|"320k");
                        if !ok {
                            return edit_html(cmd.msg,
                                "❌ 音质须为 0-10 或 64k/96k/128k/160k/192k/256k/320k/auto").await;
                        }
                    }
                    _ => {}
                }
            }
            let stored = if clear || (key == "quality" && matches!(value.as_str(), "auto" | "best")) {
                String::new()
            } else { value };
            obj_mut(&mut cfg).insert(store_key.into(), json!(stored));
            music_save(ctx, cfg);
            return edit_html(cmd.msg, &format!("✅ {key} 已{}", if stored.is_empty() { "清除" } else { "设置" })).await;
        }
        // ---- 搜索/下载
        let Some(ytdlp) = ytdlp_cmd() else {
            return edit_html(cmd.msg,
                "❌ 未找到 yt-dlp（或 python3 -m yt_dlp），请先在服务器安装").await;
        };
        let is_yt_url = {
            let a = arg.to_lowercase();
            (a.starts_with("http://") || a.starts_with("https://"))
                && ["youtube.com/", "youtu.be/", "music.youtube.com/"]
                    .iter().any(|d| a.contains(d))
        };
        let (mut title, mut artist, mut album) = (String::new(), String::new(), String::new());
        let search_query;
        if is_yt_url {
            search_query = arg.to_string();
        } else if arg.contains(" - ") {
            let parts: Vec<&str> = arg.splitn(3, " - ").collect();
            artist = parts[0].trim().to_string();
            title = parts.get(1).map(|s| s.trim().to_string()).unwrap_or_default();
            album = parts.get(2).map(|s| s.trim().to_string()).unwrap_or_default();
            search_query = format!("{artist} {title} Lyrics");
        } else if let Some((t, a, al)) = gemini_parse(ctx, &cfg, arg).await {
            title = t; artist = a; album = al;
            search_query = format!("{artist} {title} Lyrics");
        } else {
            search_query = format!("{arg} lyrics");
        }
        let status = edit_html(cmd.msg, "🎵 搜索中…").await;
        let _ = status;
        let cookie = jstr(&cfg, "music_ytdlp_cookie");
        let proxy = jstr(&cfg, "music_ytdlp_proxy");
        let tmp = ctx.root.join("temp/music");
        let _ = std::fs::create_dir_all(&tmp);
        // 清理 24h 前临时文件
        if let Ok(entries) = std::fs::read_dir(&tmp) {
            for e in entries.flatten() {
                if let Ok(meta) = e.metadata() {
                    if let Ok(modified) = meta.modified() {
                        if modified.elapsed().map(|d| d.as_secs() > 86_400).unwrap_or(false) {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
            }
        }
        let cookie_path = tmp.join("cookies.txt");
        let has_cookie = !cookie.is_empty();
        if has_cookie {
            let _ = std::fs::write(&cookie_path, cookie_to_netscape(&cookie));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&cookie_path,
                    std::fs::Permissions::from_mode(0o600));
            }
        }
        // 尝试顺序：cookie+proxy, cookie, proxy, 直连
        let mut attempts: Vec<(bool, bool)> = Vec::new();
        if has_cookie && !proxy.is_empty() { attempts.push((true, true)); }
        if has_cookie { attempts.push((true, false)); }
        if !proxy.is_empty() { attempts.push((false, true)); }
        attempts.push((false, false));
        let common = |use_cookie: bool, use_proxy: bool| -> Vec<String> {
            let mut a: Vec<String> = vec![
                "--no-warnings".into(), "--no-check-certificates".into(),
                "--geo-bypass".into(), "--ignore-errors".into(), "--no-playlist".into(),
                "--extractor-args".into(), "youtube:player_client=android,ios".into(),
            ];
            if use_cookie {
                a.push("--cookies".into());
                a.push(cookie_path.to_string_lossy().into_owned());
            }
            if use_proxy {
                a.push("--proxy".into());
                a.push(proxy.clone());
            }
            a
        };
        // 先拿视频 ID / 元数据
        let target = if is_yt_url { arg.to_string() } else { format!("ytsearch1:{search_query}") };
        let mut meta: Option<Value> = None;
        for (uc, up) in &attempts {
            let mut args = ytdlp.clone();
            args.extend(common(*uc, *up));
            args.push("--dump-single-json".into());
            args.push("--skip-download".into());
            args.push(target.clone());
            if let Ok(out) = run_cmd_t(&args[0], &args[1..], 120).await {
                if let Ok(v) = serde_json::from_str::<Value>(&out) {
                    let v = v.get("entries")
                        .and_then(|e| e.as_array()).and_then(|a| a.first().cloned())
                        .unwrap_or(v);
                    if v.get("id").is_some() { meta = Some(v); break; }
                }
            }
        }
        let Some(meta) = meta else {
            return edit_html(cmd.msg, "❌ 未找到匹配的音乐（搜索失败或无结果）").await;
        };
        if title.is_empty() { title = jstr(&meta, "track"); }
        if title.is_empty() { title = jstr(&meta, "title"); }
        if artist.is_empty() { artist = jstr(&meta, "artist"); }
        if artist.is_empty() { artist = jstr(&meta, "uploader"); }
        if album.is_empty() { album = jstr(&meta, "album"); }
        let duration = meta.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0);
        let video_url = jstr(&meta, "webpage_url");
        let video_url = if video_url.is_empty() {
            format!("https://www.youtube.com/watch?v={}", jstr(&meta, "id"))
        } else { video_url };
        let _ = edit_html(cmd.msg, &format!("🎵 下载中：{} - {}", esc(&artist), esc(&title))).await;
        // 封面：yt-dlp 缩略图 -> ffmpeg 500x500 jpg（原版第三方封面 API 未转写）
        let stamp = now_ms();
        let base_name = if !artist.is_empty() || !title.is_empty() {
            sanitize_filename(&format!("{artist} - {title}"))
        } else { format!("download_{stamp}") };
        let cover_path = tmp.join(format!("{base_name}_{stamp}_cover.jpg"));
        if which("ffmpeg") {
            let mut args = ytdlp.clone();
            args.extend(common(has_cookie, !proxy.is_empty()));
            args.extend([
                "--write-thumbnail".into(), "--skip-download".into(),
                "-o".into(), tmp.join(format!("{base_name}_{stamp}_thumb")).to_string_lossy().into_owned(),
                video_url.clone(),
            ]);
            let _ = run_cmd_t(&args[0], &args[1..], 60).await;
            for ext in ["jpg", "jpeg", "png", "webp"] {
                let p = tmp.join(format!("{base_name}_{stamp}_thumb.{ext}"));
                if p.exists() {
                    let _ = run_cmd_t("ffmpeg", &[
                        "-y".into(), "-i".into(), p.to_string_lossy().into_owned(),
                        "-vf".into(), "crop=min(iw\\,ih):min(iw\\,ih),scale=500:500".into(),
                        cover_path.to_string_lossy().into_owned(),
                    ], 60).await;
                    let _ = std::fs::remove_file(&p);
                    break;
                }
            }
        }
        let quality = jstr(&cfg, "music_audio_quality");
        let fmt = if quality.is_empty() { "best" } else { "mp3" };
        let out_template = tmp.join(format!("{base_name}_{stamp}.%(ext)s"))
            .to_string_lossy().into_owned();
        let mut downloaded: Option<std::path::PathBuf> = None;
        for attempt in 0..3 {
            let mut args = if attempt == 2 {
                vec!["python3".into(), "-m".into(), "yt_dlp".into()]
            } else { ytdlp.clone() };
            let client = if attempt == 2 { "youtube:player_client=android" }
                else { "youtube:player_client=android,ios" };
            args.extend([
                "--extractor-args".into(), client.into(),
                "-x".into(), "--audio-format".into(), fmt.into(),
                "--extract-audio".into(), "--embed-metadata".into(),
                "--add-metadata".into(), "--max-filesize".into(), "200M".into(),
                "-o".into(), out_template.clone(),
                "--no-check-certificates".into(), "--ignore-errors".into(),
                "--no-playlist".into(),
            ]);
            if attempt == 1 { args.push("--geo-bypass".into()); }
            if !quality.is_empty() {
                args.push("--audio-quality".into());
                args.push(quality.clone());
            }
            if has_cookie {
                args.push("--cookies".into());
                args.push(cookie_path.to_string_lossy().into_owned());
            }
            if !proxy.is_empty() {
                args.push("--proxy".into());
                args.push(proxy.clone());
            }
            args.push(video_url.clone());
            let _ = run_cmd_t(&args[0], &args[1..], 180).await;
            for ext in ["flac", "wav", "m4a", "opus", "aac", "mp3", "ogg", "webm"] {
                let p = tmp.join(format!("{base_name}_{stamp}.{ext}"));
                if p.exists() { downloaded = Some(p); break; }
            }
            if downloaded.is_some() { break; }
        }
        let Some(mut audio_path) = downloaded else {
            return edit_html(cmd.msg, "❌ 下载失败（yt-dlp 无输出文件）").await;
        };
        // ffmpeg 嵌元数据/封面
        if which("ffmpeg") {
            let ext = audio_path.extension().and_then(|e| e.to_str()).unwrap_or("")
                .to_lowercase();
            let is_opus = ext == "opus";
            let out_path = tmp.join(format!("{base_name}_{stamp}_tagged.{}",
                if is_opus { "mp3" } else { &ext }));
            let mut args: Vec<String> = vec![
                "-y".into(), "-i".into(), audio_path.to_string_lossy().into_owned(),
            ];
            let has_cover = cover_path.exists() && ext != "wav";
            if has_cover {
                args.push("-i".into());
                args.push(cover_path.to_string_lossy().into_owned());
            }
            if is_opus {
                args.extend(["-codec:a".into(), "libmp3lame".into(),
                    "-b:a".into(), "320k".into()]);
            } else {
                args.extend(["-codec:a".into(), "copy".into()]);
            }
            if has_cover {
                args.extend(["-map".into(), "0:a".into(), "-map".into(), "1:v".into(),
                    "-codec:v".into(), "mjpeg".into(),
                    "-disposition:v".into(), "attached_pic".into()]);
                if ext == "mp3" {
                    args.extend(["-id3v2_version".into(), "3".into()]);
                }
            }
            for (k, v) in [("title", &title), ("artist", &artist), ("album", &album)] {
                if !v.is_empty() {
                    args.push("-metadata".into());
                    args.push(format!("{k}={v}"));
                }
            }
            args.push(out_path.to_string_lossy().into_owned());
            if run_cmd_t("ffmpeg", &args, 120).await.is_ok() && out_path.exists() {
                let _ = std::fs::remove_file(&audio_path);
                audio_path = out_path;
            }
        }
        let size = std::fs::metadata(&audio_path).map(|m| m.len()).unwrap_or(0);
        if size == 0 || size > 200 * 1024 * 1024 {
            let _ = std::fs::remove_file(&audio_path);
            return edit_html(cmd.msg, "❌ 文件为空或超过 200MB").await;
        }
        let Some(chat_ref) = peer_ref_of(cmd.msg).await else {
            return edit_html(cmd.msg, "❌ 无法解析当前对话").await;
        };
        let upload = match ctx.client.upload_file(&audio_path).await {
            Ok(u) => u,
            Err(e) => return edit_html(cmd.msg,
                &format!("❌ 上传失败：{}", esc(&friendly_err(&e.to_string())))).await,
        };
        let file_name = format!("{base_name}.{}",
            audio_path.extension().and_then(|e| e.to_str()).unwrap_or("mp3"));
        let mut input = InputMessage::new()
            .text(format!("🎵 {artist} - {title}"))
            .document(upload)
            .attribute(grammers_client::media::Attribute::Audio {
                duration: Duration::from_secs_f64(duration.max(0.0)),
                title: Some(title.clone()),
                performer: Some(artist.clone()),
            })
            .attribute(grammers_client::media::Attribute::FileName(file_name));
        if cover_path.exists() {
            if let Ok(thumb) = ctx.client.upload_file(&cover_path).await {
                input = input.thumbnail(thumb);
            }
        }
        match ctx.client.send_message(chat_ref, input).await {
            Ok(_) => {
                delete_msgs(ctx, chat_ref, &[cmd.msg.id()]).await;
                let cleanup = vec![audio_path.clone(), cover_path.clone()];
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    for p in cleanup { let _ = std::fs::remove_file(p); }
                });
                Ok(())
            }
            Err(e) => edit_html(cmd.msg,
                &format!("❌ 发送失败：{}", esc(&friendly_err(&e.to_string())))).await,
        }
    }
}

// ---------------------------------------------------------------- music_bot
#[derive(Default)]
struct MusicBot {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    started: Mutex<HashSet<String>>,
    prepared: Mutex<HashSet<String>>,
}
const MUSIC_BOT_HELP: &str = "🎧 <b>music_bot - 机器人搜歌</b>\n\n\
• <code>.mbs &lt;关键词&gt;</code> - 搜索（默认 bot）\n\
• <code>.mbkg</code> 酷狗 · <code>.mbkw</code> 酷我 · <code>.mbqq</code> QQ · <code>.mbne</code> 网易云\n\
• <code>.mbvk &lt;关键词&gt;</code> - VK\n\
• <code>.mbym &lt;关键词&gt;</code> - YouTube Music\n\
• <code>.netease &lt;关键词/歌曲ID/链接&gt;</code> - 网易云 bot\n\
• <code>.music_bot search|kugou|kuwo|qq|netease|vk|ym &lt;关键词&gt;</code>";

impl MusicBot {
    fn bot_lock(&self, bot: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap()
            .entry(bot.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
    async fn prepare(&self, ctx: &Ctx, bot: &str, bot_ref: PeerRef) {
        let first = {
            let mut p = self.prepared.lock().unwrap();
            p.insert(bot.to_string())
        };
        if first {
            tg_unblock(ctx, bot_ref).await;
            tg_mute(ctx, bot_ref, true).await;
        }
    }
    async fn latest_id(&self, ctx: &Ctx, bot_ref: PeerRef) -> i32 {
        let mut iter = ctx.client.iter_messages(bot_ref).limit(1);
        match iter.next().await {
            Ok(Some(m)) => m.id(),
            _ => 0,
        }
    }
    async fn poll_media(&self, ctx: &Ctx, bot_ref: PeerRef, after_id: i32,
        rounds: usize) -> Option<Message> {
        for _ in 0..rounds {
            tokio::time::sleep(Duration::from_millis(700)).await;
            let mut iter = ctx.client.iter_messages(bot_ref).limit(20);
            while let Ok(Some(m)) = iter.next().await {
                        if m.id() <= after_id { break; }
                        if !m.outgoing() && m.media().is_some() { return Some(m); }
            }
        }
        None
    }
    async fn click_first_button(&self, ctx: &Ctx, bot_ref: PeerRef, msg: &Message) -> bool {
        let tl::enums::Message::Message(raw) = &msg.raw else { return false };
        let Some(tl::enums::ReplyMarkup::ReplyInlineMarkup(markup)) = &raw.reply_markup
        else { return false };
        for row in &markup.rows {
            let tl::enums::KeyboardInlineButtonRow::Row(r) = row;
            for btn in &r.buttons {
                let tl::enums::KeyboardInlineButton::Button(b) = btn;
                if let tl::enums::InlineButtonType::Callback(cb) = &b.r#type {
                    let res = ctx.client.invoke(&tl::functions::messages::GetBotCallbackAnswer {
                        game: false,
                        peer: bot_ref.into(),
                        msg_id: msg.id(),
                        data: Some(cb.data.clone()),
                        password: None,
                    }).await;
                    return res.is_ok();
                }
            }
        }
        false
    }
    async fn relay(&self, ctx: &Ctx, cmd_msg: &Message, bot: &str,
        send_text: &str, keyword: &str, caption: bool) -> Result<(), String> {
        let lock = self.bot_lock(bot);
        let _guard = lock.lock().await;
        let (bot_ref, _) = resolve_target(ctx, bot).await?;
        self.prepare(ctx, bot, bot_ref).await;
        let baseline = self.latest_id(ctx, bot_ref).await;
        let start_ts = now_s();
        if ctx.client.send_message(bot_ref, send_text).await.is_err() {
            let first = { self.started.lock().unwrap().insert(bot.to_string()) };
            if first {
                let _ = ctx.client.send_message(bot_ref, "/start").await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if ctx.client.send_message(bot_ref, send_text).await.is_err() {
                let raw = send_text.split_once(' ').map(|x| x.1).unwrap_or(send_text);
                ctx.client.send_message(bot_ref, raw).await
                    .map_err(|e| friendly_err(&e.to_string()))?;
            }
        }
        // 等带按钮的回复
        let mut button_msg: Option<Message> = None;
        let mut media_msg: Option<Message> = None;
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(700)).await;
            let mut iter = ctx.client.iter_messages(bot_ref).limit(20);
            while let Ok(Some(m)) = iter.next().await {
                        if m.id() <= baseline { break; }
                        if m.outgoing() || m.date().as_second() < start_ts - 5 { continue; }
                        if m.media().is_some() && media_msg.is_none() {
                            media_msg = Some(m.clone());
                        }
                        if matches!(&m.raw, tl::enums::Message::Message(r) if r.reply_markup.is_some()) && button_msg.is_none() {
                            button_msg = Some(m);
                        }
            }
            if button_msg.is_some() || media_msg.is_some() { break; }
        }
        if media_msg.is_none() {
            if let Some(bm) = &button_msg {
                let after = bm.id();
                if !self.click_first_button(ctx, bot_ref, bm).await {
                    let _ = ctx.client.send_message(bot_ref, "1").await;
                }
                media_msg = self.poll_media(ctx, bot_ref, after, 20).await;
            }
        }
        let Some(media) = media_msg else {
            return Err(format!("{bot} 无响应，请先打开该 bot 点 Start 后重试"));
        };
        let Some(chat_ref) = peer_ref_of(cmd_msg).await else {
            return Err("无法解析当前对话".into());
        };
        let cap = if caption { format!("🎵 {keyword}") } else { String::new() };
        let mut input = InputMessage::new().text(cap);
        if let Some(m) = media.media() {
            input = input.copy_media(&m);
        }
        ctx.client.send_message(chat_ref, input).await
            .map_err(|e| friendly_err(&e.to_string()))?;
        delete_msgs(ctx, chat_ref, &[cmd_msg.id()]).await;
        Ok(())
    }
}

#[async_trait]
impl Plugin for MusicBot {
    fn name(&self) -> &'static str { "music_bot" }
    fn desc(&self) -> &'static str { "通过音乐 bot 搜歌" }
    fn commands(&self) -> &'static [&'static str] {
        &["music_bot", "mbs", "mbkg", "mbkw", "mbqq", "mbne", "mbvk", "mbym", "netease"]
    }
    fn help(&self) -> String { MUSIC_BOT_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        if arg.is_empty() || arg == "help" || arg == "h" {
            return edit_html(cmd.msg, MUSIC_BOT_HELP).await;
        }
        let (action, bot, keyword, caption): (&str, &str, String, bool) = match cmd.name {
            "mbs" => ("search", "@music_v1bot", arg.to_string(), true),
            "mbkg" => ("kugou", "@music_v1bot", arg.to_string(), true),
            "mbkw" => ("kuwo", "@music_v1bot", arg.to_string(), true),
            "mbqq" => ("qq", "@music_v1bot", arg.to_string(), true),
            "mbne" => ("netease", "@music_v1bot", arg.to_string(), true),
            "mbvk" => ("", "@vkmusic_bot", arg.to_string(), true),
            "mbym" => ("", "@ttaudiobot", arg.to_string(), false),
            "netease" => {
                // 数字 ID / 163 链接 -> /music <id>，否则 /search
                let id = if arg.chars().all(|c| c.is_ascii_digit()) && !arg.is_empty() {
                    Some(arg.to_string())
                } else if arg.contains("music.163.com") {
                    let re1 = regex::Regex::new(r"song\?id=(\d+)").unwrap();
                    let re2 = regex::Regex::new(r"/song/(\d+)").unwrap();
                    re1.captures(arg).or_else(|| re2.captures(arg))
                        .map(|c| c[1].to_string())
                } else { None };
                match id {
                    Some(id) => ("music", "@Music163bot", id, true),
                    None => ("search", "@Music163bot", arg.to_string(), true),
                }
            }
            _ => {
                let (sub, rest) = first_word(arg);
                match sub.to_lowercase().as_str() {
                    "search" => ("search", "@music_v1bot", rest.trim().to_string(), true),
                    "kugou" => ("kugou", "@music_v1bot", rest.trim().to_string(), true),
                    "kuwo" => ("kuwo", "@music_v1bot", rest.trim().to_string(), true),
                    "qq" => ("qq", "@music_v1bot", rest.trim().to_string(), true),
                    "netease" => ("netease", "@music_v1bot", rest.trim().to_string(), true),
                    "vk" => ("", "@vkmusic_bot", rest.trim().to_string(), true),
                    "ym" => ("", "@ttaudiobot", rest.trim().to_string(), false),
                    _ => return edit_html(cmd.msg, MUSIC_BOT_HELP).await,
                }
            }
        };
        if keyword.is_empty() {
            return edit_html(cmd.msg, MUSIC_BOT_HELP).await;
        }
        let keyword = trunc_plain(&keyword, 200);
        let clean = keyword.trim_start_matches('/').to_string();
        let send_text = if bot == "@vkmusic_bot" {
            clean.clone()
        } else if bot == "@ttaudiobot" {
            format!("{clean} lyric】")
        } else {
            format!("/{action} {clean}")
        };
        let _ = edit_html(cmd.msg, &format!("🎧 搜索中：{}", esc(&keyword))).await;
        match self.relay(ctx, cmd.msg, bot, &send_text, &keyword, caption).await {
            Ok(()) => Ok(()),
            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
        }
    }
}

// ---------------------------------------------------------------- openlist
const OPENLIST_PATH: &str = "assets/openlist/credentials.json";
struct OpenList;
const OPENLIST_HELP: &str = "🗂 <b>openlist - OpenList 服务管理</b>\n\n\
收藏夹内：\n\
• <code>.openlist install [目录]</code> / <code>update</code> / <code>uninstall [confirm]</code>\n\
• <code>.openlist status</code> / <code>setport &lt;端口&gt;</code>\n\
• <code>.openlist backup</code> / <code>restore [备份名]</code>\n\
• <code>.openlist admin setuser &lt;名&gt;|setpass &lt;密码&gt;|random</code>\n\
• <code>.openlist login &lt;用户名&gt; &lt;密码&gt;</code>\n\
任意聊天：\n\
• 回复媒体 + <code>.openlist save [目录]</code>\n\
• <code>.openlist setdefault [目录]</code>（无参清除）";

fn openlist_creds(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(OPENLIST_PATH);
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    o.entry("username").or_insert_with(|| json!(""));
    o.entry("password").or_insert_with(|| json!(""));
    o.entry("defaultPath").or_insert_with(|| json!(""));
    v
}
fn openlist_save_creds(ctx: &Ctx, v: Value) { let _ = ctx.store.set(OPENLIST_PATH, v); }
async fn openlist_install_dir() -> String {
    if let Ok(out) = run_cmd_t("systemctl", &["cat".into(), "openlist".into()], 10).await {
        for line in out.lines() {
            if let Some(dir) = line.trim().strip_prefix("WorkingDirectory=") {
                if !dir.trim().is_empty() { return dir.trim().to_string(); }
            }
        }
    }
    "/opt/openlist".into()
}
fn openlist_port(dir: &str) -> i64 {
    let path = format!("{dir}/data/config.json");
    if let Ok(s) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<Value>(&s) {
            if let Some(p) = v.pointer("/scheme/http_port").and_then(|x| x.as_i64()) {
                return p;
            }
        }
    }
    5244
}
async fn openlist_download(dir: &str) -> Result<(), String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "s390x" => "s390x",
        "loongarch64" => "loong64",
        other => return Err(format!("不支持的架构：{other}")),
    };
    let url = format!(
        "https://github.com/OpenListTeam/OpenList/releases/latest/download/openlist-linux-musl-{arch}.tar.gz");
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tarball = format!("{dir}/openlist.tar.gz");
    run_cmd_t("curl", &["-fsSL".into(), "-o".into(), tarball.clone(), url], 300).await?;
    run_cmd_t("tar", &["-xzf".into(), tarball.clone(), "-C".into(), dir.to_string()], 120).await?;
    let _ = std::fs::remove_file(&tarball);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(format!("{dir}/openlist"),
            std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}
fn parse_admin_output(out: &str) -> (String, String) {
    let (mut user, mut pass) = (String::new(), String::new());
    for line in out.lines() {
        let l = line.trim();
        if let Some((_, v)) = l.split_once("username:") { user = v.trim().to_string(); }
        if let Some((_, v)) = l.split_once("password:") { pass = v.trim().to_string(); }
        if let Some((_, v)) = l.split_once("Username:") { user = v.trim().to_string(); }
        if let Some((_, v)) = l.split_once("Password:") { pass = v.trim().to_string(); }
    }
    (user, pass)
}

#[async_trait]
impl Plugin for OpenList {
    fn name(&self) -> &'static str { "openlist" }
    fn desc(&self) -> &'static str { "OpenList 服务管理与媒体保存" }
    fn commands(&self) -> &'static [&'static str] { &["openlist", "op"] }
    fn help(&self) -> String { OPENLIST_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        let (sub, rest) = first_word(arg);
        let saved = is_saved(ctx, cmd.msg);
        let service_cmds = ["install", "update", "uninstall", "status", "setport",
            "backup", "restore", "admin", "login"];
        if service_cmds.contains(&sub) && !saved {
            return edit_html(cmd.msg, "❌ 服务管理命令只能在收藏夹使用").await;
        }
        match sub {
            "" | "help" | "h" => edit_html(cmd.msg, OPENLIST_HELP).await,
            "setdefault" => {
                let mut creds = openlist_creds(ctx);
                obj_mut(&mut creds).insert("defaultPath".into(), json!(rest.trim()));
                openlist_save_creds(ctx, creds);
                let text = if rest.trim().is_empty() {
                    "✅ 已清除默认保存目录".to_string()
                } else {
                    format!("✅ 默认保存目录：{}", esc(rest.trim()))
                };
                edit_html(cmd.msg, &text).await
            }
            "save" => {
                let Some(reply) = get_reply(cmd.msg).await else {
                    return edit_html(cmd.msg, "❌ 请回复要保存的媒体消息").await;
                };
                let Some(media) = reply.media() else {
                    return edit_html(cmd.msg, "❌ 被回复的消息没有媒体").await;
                };
                let stamp = now_ms();
                let filename = match &media {
                    Media::Photo(_) => format!("photo_{stamp}.jpg"),
                    Media::Document(d) => d.name()
                        .map(sanitize_filename)
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| {
                            let ext = match d.mime_type().unwrap_or("") {
                                "image/jpeg" => "jpg", "image/png" => "png",
                                "image/gif" => "gif", "image/webp" => "webp",
                                "video/mp4" => "mp4", "audio/mpeg" => "mp3",
                                "audio/ogg" => "ogg", "application/pdf" => "pdf",
                                _ => "bin",
                            };
                            format!("file_{stamp}.{ext}")
                        }),
                    Media::Sticker(s) => s.document.name()
                        .map(sanitize_filename)
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| format!("sticker_{stamp}.webp")),
                    _ => format!("media_{stamp}"),
                };
                let tmp = ctx.root.join("temp/openlist");
                let _ = std::fs::create_dir_all(&tmp);
                let local = tmp.join(&filename);
                if ctx.client.download_media(&media, &local).await.is_err() {
                    return edit_html(cmd.msg, "❌ 媒体下载失败").await;
                }
                let creds = openlist_creds(ctx);
                let target_dir = if !rest.trim().is_empty() {
                    rest.trim().to_string()
                } else { jstr(&creds, "defaultPath") };
                if target_dir.is_empty() {
                    let dest_dir = std::path::Path::new("/root/Openlist");
                    let _ = std::fs::create_dir_all(dest_dir);
                    let dest = dest_dir.join(&filename);
                    match std::fs::copy(&local, &dest) {
                        Ok(_) => {
                            let _ = std::fs::remove_file(&local);
                            edit_html(cmd.msg, &format!("✅ 已保存到 <code>{}</code>",
                                esc(&dest.to_string_lossy()))).await
                        }
                        Err(e) => edit_html(cmd.msg, &format!("❌ 保存失败：{}", esc(&e.to_string()))).await,
                    }
                } else {
                    let dir = openlist_install_dir().await;
                    let port = openlist_port(&dir);
                    let (mut user, mut pass) = (jstr(&creds, "username"), jstr(&creds, "password"));
                    if user.is_empty() || pass.is_empty() {
                        // 从 config users 兜底
                        if let Ok(s) = std::fs::read_to_string(format!("{dir}/data/config.json")) {
                            if let Ok(v) = serde_json::from_str::<Value>(&s) {
                                if let Some(u) = v.get("users").and_then(|x| x.as_array())
                                    .and_then(|a| a.first()) {
                                    if user.is_empty() { user = jstr(u, "username"); }
                                    if pass.is_empty() { pass = jstr(u, "password"); }
                                }
                            }
                        }
                    }
                    let login: Result<Value, String> = async {
                        let v: Value = ctx.http
                            .post(format!("http://127.0.0.1:{port}/api/auth/login"))
                            .json(&json!({"username": user, "password": pass}))
                            .timeout(Duration::from_secs(15))
                            .send().await.map_err(|e| e.to_string())?
                            .json().await.map_err(|e| e.to_string())?;
                        Ok(v)
                    }.await;
                    let token = match login {
                        Ok(v) => v.pointer("/data/token").and_then(|t| t.as_str())
                            .unwrap_or("").to_string(),
                        Err(e) => {
                            let _ = std::fs::remove_file(&local);
                            return edit_html(cmd.msg, &format!("❌ OpenList 登录失败：{}", esc(&e))).await;
                        }
                    };
                    if token.is_empty() {
                        let _ = std::fs::remove_file(&local);
                        return edit_html(cmd.msg, "❌ OpenList 登录失败（无 token，请检查凭据）").await;
                    }
                    let bytes = std::fs::read(&local).unwrap_or_default();
                    let file_path = format!("{}/{}", target_dir.trim_end_matches('/'), filename);
                    let res = ctx.http
                        .put(format!("http://127.0.0.1:{port}/api/fs/put"))
                        .header("Authorization", &token)
                        .header("File-Path", urlencoding::encode(&file_path).into_owned())
                        .header("path", urlencoding::encode(&target_dir).into_owned())
                        .header("Content-Type", "application/octet-stream")
                        .header("As-Task", "false")
                        .body(bytes)
                        .timeout(Duration::from_secs(120))
                        .send().await;
                    let _ = std::fs::remove_file(&local);
                    match res {
                        Ok(r) if r.status().is_success() => {
                            edit_html(cmd.msg, &format!("✅ 已上传到 OpenList：<code>{}</code>",
                                esc(&file_path))).await
                        }
                        Ok(r) => edit_html(cmd.msg,
                            &format!("❌ 上传失败：HTTP {}", r.status())).await,
                        Err(e) => edit_html(cmd.msg,
                            &format!("❌ 上传失败：{}", esc(&e.to_string()))).await,
                    }
                }
            }
            "login" => {
                let parts = split_args(rest);
                if parts.len() < 2 {
                    return edit_html(cmd.msg, "❌ 用法：<code>.openlist login &lt;用户名&gt; &lt;密码&gt;</code>").await;
                }
                let mut creds = openlist_creds(ctx);
                let o = obj_mut(&mut creds);
                o.insert("username".into(), json!(parts[0]));
                o.insert("password".into(), json!(parts[1]));
                openlist_save_creds(ctx, creds);
                edit_html(cmd.msg, "✅ OpenList 凭据已保存").await
            }
            "status" => {
                let dir = openlist_install_dir().await;
                let bin = format!("{dir}/openlist");
                let installed = std::path::Path::new(&bin).exists();
                let active = run_cmd_t("systemctl", &["is-active".into(), "openlist".into()], 10)
                    .await.unwrap_or_else(|_| "unknown".into());
                let version = if installed {
                    run_cmd_t(&bin, &["version".into()], 10).await
                        .unwrap_or_default().lines().next().unwrap_or("").to_string()
                } else { String::new() };
                let port = openlist_port(&dir);
                let listening = run_cmd_t("ss", &["-tln".into()], 10).await
                    .map(|o| o.contains(&format!(":{port} ")) || o.contains(&format!(":{port}\n")))
                    .unwrap_or(false);
                let creds = openlist_creds(ctx);
                edit_html(cmd.msg, &format!(
                    "🗂 <b>OpenList 状态</b>\n已安装：{}\n目录：<code>{}</code>\n服务：{}\n版本：{}\n端口：{}（监听 {}）\n账号：{}",
                    if installed { "是" } else { "否" }, esc(&dir), esc(active.trim()),
                    esc(&version), port, if listening { "是" } else { "否" },
                    esc(&{ let u = jstr(&creds, "username");
                        if u.is_empty() { "未保存".into() } else { u } }))).await
            }
            "install" => {
                if !which("systemctl") || !which("curl") || !which("tar") {
                    return edit_html(cmd.msg, "❌ 需要 Linux + systemd + curl + tar").await;
                }
                let base = rest.trim();
                let dir = if base.is_empty() {
                    "/opt/openlist".to_string()
                } else {
                    if !base.starts_with('/')
                        || base.contains("..")
                        || !base.chars().all(|c| c.is_ascii_alphanumeric()
                            || matches!(c, '.' | '_' | '/' | '-')) {
                        return edit_html(cmd.msg, "❌ 安装目录不合法").await;
                    }
                    if base.ends_with("/openlist") { base.to_string() }
                    else { format!("{}/openlist", base.trim_end_matches('/')) }
                };
                let _ = edit_html(cmd.msg, "🗂 安装中（下载最新版）…").await;
                if let Err(e) = openlist_download(&dir).await {
                    return edit_html(cmd.msg, &format!("❌ 下载失败：{}", esc(&e))).await;
                }
                let unit = format!(
                    "[Unit]\nDescription=OpenList\nAfter=network.target\n\n[Service]\nType=simple\nWorkingDirectory={dir}\nExecStart={dir}/openlist server\nRestart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n");
                if std::fs::write("/etc/systemd/system/openlist.service", unit).is_err() {
                    return edit_html(cmd.msg, "❌ 写入 systemd unit 失败（权限？）").await;
                }
                let _ = run_cmd_t("systemctl", &["daemon-reload".into()], 30).await;
                let _ = run_cmd_t("systemctl", &["enable".into(), "openlist".into()], 30).await;
                let _ = run_cmd_t("systemctl", &["restart".into(), "openlist".into()], 60).await;
                let bin = format!("{dir}/openlist");
                let out = run_cmd_t(&bin, &["admin".into(), "random".into()], 30)
                    .await.unwrap_or_default();
                let (user, pass) = parse_admin_output(&out);
                if !user.is_empty() {
                    let mut creds = openlist_creds(ctx);
                    let o = obj_mut(&mut creds);
                    o.insert("username".into(), json!(user));
                    o.insert("password".into(), json!(pass));
                    openlist_save_creds(ctx, creds);
                }
                let version = run_cmd_t(&bin, &["version".into()], 10).await
                    .unwrap_or_default().lines().next().unwrap_or("").to_string();
                edit_html(cmd.msg, &format!(
                    "✅ OpenList 已安装\n目录：<code>{}</code>\n版本：{}\n端口：{}\n账号：{}\n密码：{}",
                    esc(&dir), esc(&version), openlist_port(&dir),
                    esc(&user), esc(&pass))).await
            }
            "update" => {
                let dir = openlist_install_dir().await;
                let _ = edit_html(cmd.msg, "🗂 更新中…").await;
                let bin = format!("{dir}/openlist");
                let _ = std::fs::copy(&bin, "/tmp/openlist.bak");
                if let Err(e) = openlist_download(&dir).await {
                    return edit_html(cmd.msg, &format!("❌ 下载失败：{}", esc(&e))).await;
                }
                let _ = run_cmd_t("systemctl", &["restart".into(), "openlist".into()], 60).await;
                let version = run_cmd_t(&bin, &["version".into()], 10).await
                    .unwrap_or_default().lines().next().unwrap_or("").to_string();
                edit_html(cmd.msg, &format!("✅ 已更新：{}", esc(&version))).await
            }
            "uninstall" => {
                let dir = openlist_install_dir().await;
                if rest.trim() != "confirm" {
                    return edit_html(cmd.msg, &format!(
                        "⚠️ 将停止服务并删除 <code>{}</code>，确认请用 <code>.openlist uninstall confirm</code>",
                        esc(&dir))).await;
                }
                let _ = run_cmd_t("systemctl", &["stop".into(), "openlist".into()], 60).await;
                let _ = run_cmd_t("systemctl", &["disable".into(), "openlist".into()], 30).await;
                let _ = std::fs::remove_file("/etc/systemd/system/openlist.service");
                let _ = run_cmd_t("systemctl", &["daemon-reload".into()], 30).await;
                if std::path::Path::new(&format!("{dir}/openlist")).exists() {
                    let _ = std::fs::remove_dir_all(&dir);
                }
                edit_html(cmd.msg, "✅ OpenList 已卸载").await
            }
            "setport" => {
                let Ok(port) = rest.trim().parse::<i64>() else {
                    return edit_html(cmd.msg, "❌ 用法：<code>.openlist setport &lt;1-65535&gt;</code>").await;
                };
                if !(1..=65535).contains(&port) {
                    return edit_html(cmd.msg, "❌ 端口需在 1-65535 之间").await;
                }
                let dir = openlist_install_dir().await;
                let cfg_path = format!("{dir}/data/config.json");
                let Ok(s) = std::fs::read_to_string(&cfg_path) else {
                    return edit_html(cmd.msg, "❌ 未找到 OpenList 配置（未安装/未运行过？）").await;
                };
                let Ok(mut v) = serde_json::from_str::<Value>(&s) else {
                    return edit_html(cmd.msg, "❌ 配置文件解析失败").await;
                };
                let _ = run_cmd_t("systemctl", &["stop".into(), "openlist".into()], 60).await;
                if let Some(scheme) = obj_mut(&mut v).get_mut("scheme")
                    .and_then(|x| x.as_object_mut()) {
                    scheme.insert("http_port".into(), json!(port));
                }
                let write_ok = serde_json::to_string_pretty(&v)
                    .map(|s| std::fs::write(&cfg_path, s).is_ok()).unwrap_or(false);
                let _ = run_cmd_t("systemctl", &["start".into(), "openlist".into()], 60).await;
                if write_ok {
                    edit_html(cmd.msg, &format!("✅ 端口已设为 {port} 并重启服务")).await
                } else {
                    edit_html(cmd.msg, "❌ 写入配置失败").await
                }
            }
            "backup" => {
                let dir = openlist_install_dir().await;
                let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
                let dest = format!("/opt/openlist_backups/backup_{stamp}");
                let _ = std::fs::create_dir_all(&dest);
                match run_cmd_t("cp", &["-a".into(), format!("{dir}/data"),
                    format!("{dest}/data")], 300).await {
                    Ok(_) => edit_html(cmd.msg,
                        &format!("✅ 已备份到 <code>{dest}</code>")).await,
                    Err(e) => edit_html(cmd.msg, &format!("❌ 备份失败：{}", esc(&e))).await,
                }
            }
            "restore" => {
                let name = rest.trim();
                let backup_name = if name.is_empty() {
                    // 最新备份
                    let mut best: Option<(std::time::SystemTime, String)> = None;
                    if let Ok(entries) = std::fs::read_dir("/opt/openlist_backups") {
                        for e in entries.flatten() {
                            if let Ok(meta) = e.metadata() {
                                if let Ok(m) = meta.modified() {
                                    let n = e.file_name().to_string_lossy().into_owned();
                                    if best.as_ref().map(|(t, _)| m > *t).unwrap_or(true) {
                                        best = Some((m, n));
                                    }
                                }
                            }
                        }
                    }
                    match best {
                        Some((_, n)) => n,
                        None => return edit_html(cmd.msg, "❌ 没有可用备份").await,
                    }
                } else {
                    if name.contains('/') || name.contains("..")
                        || !name.chars().all(|c| c.is_ascii_alphanumeric()
                            || matches!(c, '.' | '_' | '-')) {
                        return edit_html(cmd.msg, "❌ 备份名不合法").await;
                    }
                    name.to_string()
                };
                let src = format!("/opt/openlist_backups/{backup_name}/data");
                if !std::path::Path::new(&src).exists() {
                    return edit_html(cmd.msg, "❌ 备份不存在").await;
                }
                let dir = openlist_install_dir().await;
                let _ = run_cmd_t("systemctl", &["stop".into(), "openlist".into()], 60).await;
                let res = run_cmd_t("cp", &["-a".into(), format!("{src}/."),
                    format!("{dir}/data/")], 300).await;
                let _ = run_cmd_t("systemctl", &["start".into(), "openlist".into()], 60).await;
                match res {
                    Ok(_) => edit_html(cmd.msg,
                        &format!("✅ 已从 <code>{}</code> 恢复", esc(&backup_name))).await,
                    Err(e) => edit_html(cmd.msg, &format!("❌ 恢复失败：{}", esc(&e))).await,
                }
            }
            "admin" => {
                let dir = openlist_install_dir().await;
                let bin = format!("{dir}/openlist");
                let (asub, arest) = first_word(rest);
                let mut creds = openlist_creds(ctx);
                match asub {
                    "setuser" => {
                        let user = arest.trim();
                        if user.is_empty() {
                            return edit_html(cmd.msg, "❌ 用法：<code>.openlist admin setuser &lt;用户名&gt;</code>").await;
                        }
                        match run_cmd_t(&bin, &["admin".into(), "setuser".into(), user.into()], 30).await {
                            Ok(_) => {
                                obj_mut(&mut creds).insert("username".into(), json!(user));
                                openlist_save_creds(ctx, creds);
                                edit_html(cmd.msg, "✅ 管理员用户名已更新").await
                            }
                            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                        }
                    }
                    "setpass" => {
                        let pass = arest.trim();
                        if pass.is_empty() {
                            return edit_html(cmd.msg, "❌ 用法：<code>.openlist admin setpass &lt;密码&gt;</code>").await;
                        }
                        match run_cmd_t(&bin, &["admin".into(), "set".into(), pass.into()], 30).await {
                            Ok(_) => {
                                obj_mut(&mut creds).insert("password".into(), json!(pass));
                                openlist_save_creds(ctx, creds);
                                edit_html(cmd.msg, "✅ 管理员密码已更新").await
                            }
                            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                        }
                    }
                    "random" => {
                        let out = run_cmd_t(&bin, &["admin".into(), "random".into()], 30)
                            .await.unwrap_or_default();
                        let (user, pass) = parse_admin_output(&out);
                        if user.is_empty() {
                            return edit_html(cmd.msg, "❌ 未能解析随机账号输出").await;
                        }
                        let o = obj_mut(&mut creds);
                        o.insert("username".into(), json!(user));
                        o.insert("password".into(), json!(pass));
                        openlist_save_creds(ctx, creds);
                        edit_html(cmd.msg, &format!("✅ 新账号：{}\n密码：{}",
                            esc(&user), esc(&pass))).await
                    }
                    _ => edit_html(cmd.msg, OPENLIST_HELP).await,
                }
            }
            _ => edit_html(cmd.msg, OPENLIST_HELP).await,
        }
    }
}

// ---------------------------------------------------------------- oxost
struct Oxost;
const OXOST_HELP: &str = "📤 <b>0x0 - 上传文件到 0x0.st</b>\n\n\
回复媒体消息 + <code>.0x0 [expires=&lt;小时&gt;] [secret]</code>\n\
• expires 1-8760 小时\n\
• secret 生成不易猜测的链接\n\
⚠️ 上传后为公开链接，任何人可访问；单文件上限 100MB";

#[async_trait]
impl Plugin for Oxost {
    fn name(&self) -> &'static str { "oxost" }
    fn desc(&self) -> &'static str { "上传媒体到 0x0.st" }
    fn commands(&self) -> &'static [&'static str] { &["0x0"] }
    fn help(&self) -> String { OXOST_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        if arg.split_whitespace().any(|t| t == "help" || t == "h") {
            return edit_html(cmd.msg, OXOST_HELP).await;
        }
        let mut expires: Option<i64> = None;
        let mut secret = false;
        for tok in arg.split_whitespace() {
            if tok == "secret" { secret = true; }
            else if let Some(v) = tok.strip_prefix("expires=") {
                let Ok(n) = v.parse::<i64>() else {
                    return edit_html(cmd.msg, "❌ expires 必须是整数小时").await;
                };
                if !(1..=8760).contains(&n) {
                    return edit_html(cmd.msg, "❌ expires 需在 1-8760 之间").await;
                }
                expires = Some(n);
            } else {
                return edit_html(cmd.msg, &format!("❌ 未知参数：{}", esc(tok))).await;
            }
        }
        let Some(reply) = get_reply(cmd.msg).await else {
            return edit_html(cmd.msg, "❌ 请回复要上传的媒体消息").await;
        };
        let Some(media) = reply.media() else {
            return edit_html(cmd.msg, "❌ 被回复的消息没有媒体").await;
        };
        if let Some(size) = doc_size(&reply) {
            if size > 100 * 1024 * 1024 {
                return edit_html(cmd.msg, "❌ 文件超过 100MB 上限").await;
            }
        }
        let tmp = ctx.root.join("temp/oxost");
        let _ = std::fs::create_dir_all(&tmp);
        let local = tmp.join(format!("upload_{}", now_ms()));
        if ctx.client.download_media(&media, &local).await.is_err() {
            return edit_html(cmd.msg, "❌ 媒体下载失败").await;
        }
        let bytes = std::fs::read(&local).unwrap_or_default();
        let _ = std::fs::remove_file(&local);
        if bytes.is_empty() || bytes.len() > 100 * 1024 * 1024 {
            return edit_html(cmd.msg, "❌ 文件为空或超过 100MB").await;
        }
        let filename = match &media {
            Media::Document(d) => d.name().map(sanitize_filename)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "file.bin".into()),
            Media::Sticker(s) => s.document.name().map(sanitize_filename)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "sticker.webp".into()),
            Media::Photo(_) => {
                let ext = if bytes.starts_with(&[0xFF, 0xD8]) { "jpg" }
                    else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { "png" }
                    else if bytes.starts_with(b"GIF") { "gif" }
                    else if bytes.len() > 12 && &bytes[8..12] == b"WEBP" { "webp" }
                    else { "bin" };
                format!("photo.{ext}")
            }
            _ => {
                let cap = sanitize_filename(&trunc_plain(reply.text(), 32));
                if cap.is_empty() { "file.bin".into() } else { cap }
            }
        };
        let filename = trunc_plain(&filename, 128);
        // 手工 multipart（reqwest 未启用 multipart feature）
        let boundary = format!("----musegram{}", uuid::Uuid::new_v4().simple());
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
            filename.replace('"', "")).as_bytes());
        body.extend_from_slice(&bytes);
        body.extend_from_slice(b"\r\n");
        if let Some(h) = expires {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"expires\"\r\n\r\n{h}\r\n").as_bytes());
        }
        if secret {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"secret\"\r\n\r\n1\r\n").as_bytes());
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let res = ctx.http.post("https://0x0.st")
            .header("User-Agent", "curl/8.0.1")
            .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
            .body(body)
            .timeout(Duration::from_secs(60))
            .send().await;
        match res {
            Ok(r) => {
                let text = r.text().await.unwrap_or_default();
                let url = text.trim();
                if url.starts_with("https://0x0.st/") {
                    edit_html(cmd.msg, &format!(
                        "✅ 上传成功（公开链接）\n{}", esc(url))).await
                } else {
                    edit_html(cmd.msg, &format!("❌ 上传失败：{}",
                        esc(&trunc_plain(url, 200)))).await
                }
            }
            Err(e) => edit_html(cmd.msg, &format!("❌ 上传失败：{}", esc(&e.to_string()))).await,
        }
    }
}

// ---------------------------------------------------------------- parsehub
const PARSEHUB_PATH: &str = "assets/parsehub/state.json";
#[derive(Default)]
struct ParseHub { busy_since: Mutex<Option<i64>> }
const PARSEHUB_HELP: &str = "🔗 <b>parsehub - 链接解析（经 @ParseHubot）</b>\n\n\
• <code>.parsehub &lt;链接&gt;</code>\n\
• 回复含链接的消息 + <code>.parsehub</code>\n\
只处理第一个链接；同一时间只跑一个任务";

fn extract_links(text: &str) -> Vec<String> {
    let re = regex::Regex::new(r"(https?://[^\s]+|www\.[^\s]+)").unwrap();
    let mut out: Vec<String> = Vec::new();
    for m in re.find_iter(text) {
        let mut link = m.as_str().to_string();
        while link.chars().last().map(|c| ")]}\u{3002}\u{ff1a}\u{ff01}\u{ff1f}\u{3001}\u{ff0c}>".contains(c)).unwrap_or(false) {
            link.pop();
        }
        if link.starts_with("www.") { link = format!("https://{link}"); }
        if link.len() > 2048 { continue; }
        if !(link.starts_with("http://") || link.starts_with("https://")) { continue; }
        if !out.contains(&link) { out.push(link); }
    }
    out
}
fn parsehub_is_progress(text: &str) -> bool {
    let cleaned: String = text.chars()
        .filter(|c| !matches!(c, '\u{200b}' | '\u{feff}'))
        .collect();
    ["解 析 中", "已有相同任务正在解析", "下 载 中", "上 传 中",
     "解析中", "下载中", "上传中"]
        .iter().any(|p| cleaned.contains(p))
}

#[async_trait]
impl Plugin for ParseHub {
    fn name(&self) -> &'static str { "parsehub" }
    fn desc(&self) -> &'static str { "经 ParseHubot 解析链接" }
    fn commands(&self) -> &'static [&'static str] { &["parsehub"] }
    fn help(&self) -> String { PARSEHUB_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let mut links = extract_links(cmd.args);
        if links.is_empty() {
            if let Some(reply) = get_reply(cmd.msg).await {
                links = extract_links(reply.text());
            }
        }
        let Some(link) = links.into_iter().next() else {
            return edit_html(cmd.msg, PARSEHUB_HELP).await;
        };
        let busy_since = {
            let mut busy = self.busy_since.lock().unwrap();
            match *busy {
                Some(since) => Some(since),
                None => { *busy = Some(now_s()); None }
            }
        };
        if let Some(since) = busy_since {
            return edit_html(cmd.msg, &format!(
                "⏳ 已有解析任务进行中（已 {} 秒），请稍后再试", now_s() - since)).await;
        }
        let result = self.run(ctx, cmd.msg, &link).await;
        *self.busy_since.lock().unwrap() = None;
        match result {
            Ok(()) => Ok(()),
            Err(e) => edit_html(cmd.msg, &format!("❌ 解析失败：{}", esc(&e))).await,
        }
    }
}
impl ParseHub {
    async fn run(&self, ctx: &Ctx, cmd_msg: &Message, link: &str) -> Result<(), String> {
        let (bot_ref, _) = resolve_target(ctx, "@ParseHubot").await?;
        tg_unblock(ctx, bot_ref).await;
        tg_mute(ctx, bot_ref, true).await;
        let mut state = ctx.store.get(PARSEHUB_PATH);
        if !state.is_object() { state = json!({}); }
        let initialized = jbool(&state, "initialized", false);
        let ignored_up_to = ji64(&state, "ignoredUpToId", 0) as i32;
        // 基线
        let mut baseline = 0i32;
        {
            let mut iter = ctx.client.iter_messages(bot_ref).limit(1);
            if let Ok(Some(m)) = iter.next().await { baseline = m.id(); }
        }
        if !initialized {
            if baseline == 0 {
                let _ = ctx.client.send_message(bot_ref, "/start").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                let mut iter = ctx.client.iter_messages(bot_ref).limit(1);
                if let Ok(Some(m)) = iter.next().await { baseline = m.id(); }
            }
            let o = obj_mut(&mut state);
            o.insert("initialized".into(), json!(true));
            o.insert("ignoredUpToId".into(), json!(baseline));
            let _ = ctx.store.set(PARSEHUB_PATH, state);
        }
        baseline = baseline.max(ignored_up_to);
        let _ = edit_html(cmd_msg, "🔗 解析中…").await;
        ctx.client.send_message(bot_ref, link).await
            .map_err(|e| format!("发送给 bot 失败：{}", friendly_err(&e.to_string())))?;
        let start = Instant::now();
        let mut deadline = Duration::from_secs(600);
        let hard_cap = Duration::from_secs(1800);
        let mut finals: Vec<Message> = Vec::new();
        let mut final_ids: HashSet<i32> = HashSet::new();
        let mut last_final_at: Option<Instant> = None;
        let mut last_progress_at: Option<Instant> = None;
        let mut saw_progress = false;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let elapsed = start.elapsed();
            if elapsed > deadline.min(hard_cap) { break; }
            let mut iter = ctx.client.iter_messages(bot_ref).limit(50);
            let mut batch: Vec<Message> = Vec::new();
            loop {
                match iter.next().await {
                    Ok(Some(m)) => {
                        if m.id() <= baseline { break; }
                        batch.push(m);
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            let mut progress_now = false;
            for m in batch.iter().rev() {
                if m.outgoing() { continue; }
                let is_final = m.media().is_some()
                    || (!m.text().trim().is_empty() && !parsehub_is_progress(m.text()));
                if parsehub_is_progress(m.text()) && m.media().is_none() {
                    progress_now = true;
                    saw_progress = true;
                } else if is_final && !final_ids.contains(&m.id()) {
                    final_ids.insert(m.id());
                    finals.push(m.clone());
                    last_final_at = Some(Instant::now());
                }
            }
            if progress_now {
                last_progress_at = Some(Instant::now());
                // 进度中延长 2 分钟
                let extended = start.elapsed() + Duration::from_secs(120);
                if extended > deadline { deadline = extended; }
            }
            if !finals.is_empty() {
                let final_idle = last_final_at.map(|t| t.elapsed() >= Duration::from_secs(5))
                    .unwrap_or(false);
                let progress_stale = !saw_progress
                    || last_progress_at.map(|t| t.elapsed() >= Duration::from_secs(15))
                        .unwrap_or(true);
                if final_idle && (!progress_now || progress_stale) { break; }
            }
        }
        if finals.is_empty() {
            return Err("超时未收到解析结果，请到 @ParseHubot 私聊查看".into());
        }
        let Some(chat_ref) = peer_ref_of(cmd_msg).await else {
            return Err("无法解析当前对话".into());
        };
        finals.sort_by_key(|m| m.id());
        let ids: Vec<i32> = finals.iter().map(|m| m.id()).collect();
        let mut forwarded = true;
        for chunk in ids.chunks(100) {
            if forward_drop_author(ctx, chat_ref, chunk, bot_ref).await.is_err() {
                forwarded = false;
                break;
            }
        }
        if !forwarded {
            let snippets: Vec<String> = finals.iter()
                .map(|m| trunc_plain(m.text(), 200))
                .filter(|s| !s.is_empty()).collect();
            if snippets.is_empty() {
                let _ = ctx.client.send_message(chat_ref,
                    "解析完成但转发失败，请到 @ParseHubot 私聊查看结果").await;
            } else {
                let _ = ctx.client.send_message(chat_ref, snippets.join("\n---\n").as_str()).await;
            }
        }
        delete_msgs(ctx, chat_ref, &[cmd_msg.id()]).await;
        Ok(())
    }
}

// ---------------------------------------------------------------- pic_to_sticker
const PTS_PATH: &str = "assets/pic_to_sticker/config.json";
struct PicToSticker;
const PTS_HELP: &str = "🖼 <b>pic_to_sticker - 图片转贴纸</b>\n\n\
• 回复图片 + <code>.pts [emoji]</code>\n\
• 回复相册图片 + <code>.pts batch</code> - 批量（≤10）\n\
• <code>.pts config</code> - 查看配置\n\
• <code>.pts config emoji &lt;emoji&gt;|size &lt;256-512&gt;|quality &lt;1-100&gt;</code>\n\
• <code>.pts config bg transparent|white|black</code>\n\
• <code>.pts config auto on|off</code> · <code>format webp|png</code> · <code>compression &lt;0-9&gt;</code>\n\
依赖系统 ffmpeg 转换";

fn pts_config(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(PTS_PATH);
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    o.entry("defaultEmoji").or_insert_with(|| json!("🙂"));
    o.entry("quality").or_insert_with(|| json!(90));
    o.entry("format").or_insert_with(|| json!("webp"));
    o.entry("size").or_insert_with(|| json!(512));
    o.entry("background").or_insert_with(|| json!("transparent"));
    o.entry("autoDelete").or_insert_with(|| json!(false));
    o.entry("compressionLevel").or_insert_with(|| json!(6));
    // 清洗钳制
    let size = ji64(&v, "size", 512).clamp(256, 512);
    let quality = ji64(&v, "quality", 90).clamp(1, 100);
    let compression = ji64(&v, "compressionLevel", 6).clamp(0, 9);
    let format = if jstr(&v, "format") == "png" { "png" } else { "webp" };
    let bg = match jstr(&v, "background").as_str() {
        "white" => "white", "black" => "black", _ => "transparent",
    };
    let o = obj_mut(&mut v);
    o.insert("size".into(), json!(size));
    o.insert("quality".into(), json!(quality));
    o.insert("compressionLevel".into(), json!(compression));
    o.insert("format".into(), json!(format));
    o.insert("background".into(), json!(bg));
    v
}
fn pts_save(ctx: &Ctx, v: Value) { let _ = ctx.store.set(PTS_PATH, v); }

impl PicToSticker {
    async fn convert_and_send(&self, ctx: &Ctx, chat_ref: PeerRef,
        source: &Message, emoji: &str, cfg: &Value, reply_to: Option<i32>) -> Result<(), String> {
        let Some(Media::Photo(photo)) = source.media() else {
            return Err("只支持 Telegram 图片（photo），不支持文件形式的图片".into());
        };
        if let Some(size) = photo.size() {
            if size > 20 * 1024 * 1024 { return Err("图片超过 20MB".into()); }
        }
        if !which("ffmpeg") {
            return Err("服务器未安装 ffmpeg，无法转换".into());
        }
        let tmp = ctx.root.join("temp/pic_to_sticker");
        let _ = std::fs::create_dir_all(&tmp);
        let stamp = now_ms();
        let input = tmp.join(format!("in_{stamp}_{}.jpg", source.id()));
        let format = jstr(cfg, "format");
        let output = tmp.join(format!("out_{stamp}_{}.{format}", source.id()));
        let result = async {
            ctx.client.download_media(&Media::Photo(photo), &input).await
                .map_err(|e| friendly_err(&e.to_string()))?;
            let size = ji64(cfg, "size", 512);
            let quality = ji64(cfg, "quality", 90);
            let bg = jstr(cfg, "background");
            let pad_color = match bg.as_str() {
                "white" => "white", "black" => "black", _ => "black@0",
            };
            let vf = format!(
                "scale={size}:{size}:force_original_aspect_ratio=decrease,pad={size}:{size}:(ow-iw)/2:(oh-ih)/2:color={pad_color}");
            let mut args: Vec<String> = vec![
                "-y".into(), "-i".into(), input.to_string_lossy().into_owned(),
                "-vf".into(), vf,
            ];
            if format == "webp" {
                args.extend(["-c:v".into(), "libwebp".into(),
                    "-quality".into(), quality.to_string(),
                    "-compression_level".into(), ji64(cfg, "compressionLevel", 6).to_string()]);
            } else {
                args.extend(["-c:v".into(), "png".into(),
                    "-compression_level".into(), ji64(cfg, "compressionLevel", 6).to_string()]);
            }
            args.push(output.to_string_lossy().into_owned());
            run_cmd_t("ffmpeg", &args, 60).await?;
            // WebP >512KB 降质重试
            if format == "webp"
                && std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0) > 512 * 1024 {
                let q2 = ((quality as f64) * 0.7).max(1.0) as i64;
                let vf2 = format!(
                    "scale={size}:{size}:force_original_aspect_ratio=decrease,pad={size}:{size}:(ow-iw)/2:(oh-ih)/2:color=black@0");
                let _ = run_cmd_t("ffmpeg", &[
                    "-y".into(), "-i".into(), input.to_string_lossy().into_owned(),
                    "-vf".into(), vf2,
                    "-c:v".into(), "libwebp".into(),
                    "-quality".into(), q2.to_string(),
                    "-compression_level".into(), "6".into(),
                    output.to_string_lossy().into_owned(),
                ], 60).await;
            }
            let upload = ctx.client.upload_file(&output).await
                .map_err(|e| friendly_err(&e.to_string()))?;
            let mime = if format == "png" { "image/png" } else { "image/webp" };
            let media: tl::enums::InputMedia = tl::types::InputMediaUploadedDocument {
                nosound_video: false,
                force_file: false,
                spoiler: false,
                file: upload.raw,
                thumb: None,
                mime_type: mime.into(),
                attributes: vec![
                    tl::types::DocumentAttributeSticker {
                        mask: false,
                        alt: emoji.to_string(),
                        stickerset: tl::enums::InputStickerSet::Empty,
                        mask_coords: None,
                    }.into(),
                    tl::types::DocumentAttributeFilename {
                        file_name: format!("sticker.{format}"),
                    }.into(),
                ],
                stickers: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
            }.into();
            let mut input_msg = InputMessage::new().media(media);
            if let Some(id) = reply_to {
                input_msg = input_msg.reply_to(Some(id));
            }
            ctx.client.send_message(chat_ref, input_msg).await
                .map_err(|e| friendly_err(&e.to_string()))?;
            Ok::<(), String>(())
        }.await;
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
        result
    }
}

#[async_trait]
impl Plugin for PicToSticker {
    fn name(&self) -> &'static str { "pic_to_sticker" }
    fn desc(&self) -> &'static str { "图片转贴纸" }
    fn commands(&self) -> &'static [&'static str] { &["pic_to_sticker", "pts"] }
    fn help(&self) -> String { PTS_HELP.into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let arg = cmd.args.trim();
        if arg == "help" || arg == "h" {
            return edit_html(cmd.msg, PTS_HELP).await;
        }
        let mut cfg = pts_config(ctx);
        if arg == "config" || arg.starts_with("config ") {
            let rest = arg.trim_start_matches("config").trim();
            if rest.is_empty() {
                return edit_html(cmd.msg, &format!(
                    "🖼 <b>pic_to_sticker 配置</b>\n默认 emoji：{}\n尺寸：{}\n质量：{}\n格式：{}\n背景：{}\n压缩等级：{}\n自动删除命令：{}",
                    jstr(&cfg, "defaultEmoji"), ji64(&cfg, "size", 512),
                    ji64(&cfg, "quality", 90), jstr(&cfg, "format"),
                    jstr(&cfg, "background"), ji64(&cfg, "compressionLevel", 6),
                    if jbool(&cfg, "autoDelete", false) { "开" } else { "关" })).await;
            }
            let (key, value) = first_word(rest);
            let value = value.trim();
            let o = obj_mut(&mut cfg);
            match key {
                "emoji" => {
                    if value.is_empty() { return edit_html(cmd.msg, "❌ 请给出 emoji").await; }
                    o.insert("defaultEmoji".into(), json!(value));
                }
                "size" => {
                    let Ok(n) = value.parse::<i64>() else {
                        return edit_html(cmd.msg, "❌ size 须为 256-512").await;
                    };
                    o.insert("size".into(), json!(n.clamp(256, 512)));
                }
                "quality" => {
                    let Ok(n) = value.parse::<i64>() else {
                        return edit_html(cmd.msg, "❌ quality 须为 1-100").await;
                    };
                    o.insert("quality".into(), json!(n.clamp(1, 100)));
                }
                "bg" | "background" => {
                    if !matches!(value, "transparent" | "white" | "black") {
                        return edit_html(cmd.msg, "❌ 背景须为 transparent/white/black").await;
                    }
                    o.insert("background".into(), json!(value));
                }
                "auto" => {
                    match value {
                        "on" => { o.insert("autoDelete".into(), json!(true)); }
                        "off" => { o.insert("autoDelete".into(), json!(false)); }
                        _ => return edit_html(cmd.msg, "❌ auto 须为 on/off").await,
                    }
                }
                "format" => {
                    if !matches!(value, "webp" | "png") {
                        return edit_html(cmd.msg, "❌ 格式须为 webp/png").await;
                    }
                    o.insert("format".into(), json!(value));
                }
                "compression" | "compressionlevel" => {
                    let Ok(n) = value.parse::<i64>() else {
                        return edit_html(cmd.msg, "❌ compression 须为 0-9").await;
                    };
                    o.insert("compressionLevel".into(), json!(n.clamp(0, 9)));
                }
                _ => return edit_html(cmd.msg, PTS_HELP).await,
            }
            pts_save(ctx, cfg);
            return edit_html(cmd.msg, "✅ 配置已更新").await;
        }
        let Some(reply) = get_reply(cmd.msg).await else {
            return edit_html(cmd.msg, "❌ 请回复要转换的图片").await;
        };
        let Some(chat_ref) = peer_ref_of(cmd.msg).await else {
            return edit_html(cmd.msg, "❌ 无法解析当前对话").await;
        };
        let auto_delete = jbool(&cfg, "autoDelete", false);
        if arg == "batch" {
            let mut sources = vec![reply.clone()];
            if let Some(gid) = reply.grouped_id() {
                let mut iter = ctx.client.iter_messages(chat_ref)
                    .offset_id(reply.id() + 20).limit(40);
                let mut found: Vec<Message> = Vec::new();
                while let Ok(Some(m)) = iter.next().await {
                            if m.grouped_id() == Some(gid)
                                && matches!(m.media(), Some(Media::Photo(_))) {
                                found.push(m);
                            }
                }
                if !found.is_empty() {
                    found.sort_by_key(|m| m.id());
                    found.truncate(10);
                    sources = found;
                }
            }
            let emoji = jstr(&cfg, "defaultEmoji");
            let (mut ok, mut fail) = (0, 0);
            for src in &sources {
                match self.convert_and_send(ctx, chat_ref, src, &emoji, &cfg, None).await {
                    Ok(()) => ok += 1,
                    Err(_) => fail += 1,
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if auto_delete && ok > 0 {
                let (c, id) = (ctx.clone(), cmd.msg.id());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    delete_msgs(&c, chat_ref, &[id]).await;
                });
                return Ok(());
            }
            return edit_html(cmd.msg, &format!("🖼 批量转换完成：成功 {ok}，失败 {fail}")).await;
        }
        let emoji = if arg.is_empty() { jstr(&cfg, "defaultEmoji") } else { arg.to_string() };
        match self.convert_and_send(ctx, chat_ref, &reply, &emoji, &cfg, Some(cmd.msg.id())).await {
            Ok(()) => {
                if auto_delete {
                    delete_msgs(ctx, chat_ref, &[cmd.msg.id()]).await;
                    Ok(())
                } else {
                    edit_html(cmd.msg, "✅ 已转换为贴纸").await
                }
            }
            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
        }
    }
}

// ---------------------------------------------------------------- pmcaptcha
// 四层：放行 / 拦截策略三档(normal,no_common_group,reject_all) /
// 验证(emoji,math) / 处置开关独立。只拦人类；主动启动 bot 24h 豁免。
// 数据文件对齐原版：assets/pmcaptcha/pmcaptcha_{config,data}.json
const PMC_CONFIG_PATH: &str = "assets/pmcaptcha/pmcaptcha_config.json";
const PMC_DATA_PATH: &str = "assets/pmcaptcha/pmcaptcha_data.json";
const PMC_HELP: &str = "🛡 <b>pmcaptcha - 私聊验证</b>\n\n\
• <code>.pmc on|off</code> - 插件开关\n\
• <code>.pmc status</code> - 状态总览\n\
• <code>.pmc policy normal|no_common_group|reject_all</code> - 拦截策略\n\
• <code>.pmc captcha on|off|math|emoji</code> - 验证开关/方式\n\
• <code>.pmc set time &lt;秒&gt;</code> · <code>set tries &lt;次数&gt;</code> · <code>set prompt &lt;文本&gt;</code>\n\
• <code>.pmc set fail block delete report mute archive|none</code>\n\
• <code>.pmc set pass unmute unarchive wl|none</code>\n\
• <code>.pmc set initiative|history-wl|reject-bot|zen on|off</code>\n\
• <code>.pmc set history &lt;n&gt;</code> · <code>set groups &lt;n&gt;</code> · <code>set nogroup on|off</code>\n\
• <code>.pmc set wl-words|bl-words &lt;词...|none&gt;</code>\n\
• <code>.pmc set premium allow|ban|only|none</code>\n\
• <code>.pmc set noavatar|nousername none|allow|verify|ban</code>\n\
• <code>.pmc burst on|off|&lt;阈值&gt;</code> - 防爆破\n\
• <code>.pmc add|del &lt;ID/@用户名&gt;</code>（或回复）- 白名单\n\
• <code>.pmc wl [add|del|pass &lt;目标&gt;]</code>\n\
• <code>.pmc record [verified|failed]</code> · <code>record del verified|failed &lt;ID|all&gt;</code>";

fn pmc_config(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(PMC_CONFIG_PATH);
    if !v.is_object() || v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        let legacy = ctx.store.get("assets/pmcaptcha_userdata/pmcaptcha_config.json");
        if legacy.is_object() && !legacy.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            v = legacy;
        }
    }
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    let defaults: &[(&str, Value)] = &[
        ("plugin_enabled", json!(true)),
        ("captcha_enabled", json!(false)),
        ("captcha_mode", json!("math")),
        ("captcha_timeout", json!(30)),
        ("captcha_max_tries", json!(3)),
        ("captcha_fail_actions", json!([])),
        ("captcha_prompt", json!("")),
        ("captcha_pass_actions", json!([])),
        ("auto_initiative", json!(true)),
        ("auto_history_count", json!(-1)),
        ("auto_groups_in_common", json!(-1)),
        ("auto_whitelist_words", json!([])),
        ("auto_blacklist_words", json!([])),
        ("auto_premium", json!("none")),
        ("auto_no_avatar", json!("none")),
        ("auto_no_username", json!("none")),
        ("reject_bot_users", json!(true)),
        ("auto_history_whitelist", json!(true)),
        ("zen_escalation", json!(true)),
        ("zen_warn_after", json!(10)),
        ("zen_block_after", json!(20)),
        ("zen_reset_hours", json!(24)),
        ("zen_antiburst", json!(true)),
        ("zen_antiburst_threshold", json!(100)),
    ];
    for (k, d) in defaults { o.entry(k.to_string()).or_insert_with(|| d.clone()); }
    // 策略迁移
    let policy = o.get("intercept_policy").and_then(|x| x.as_str()).unwrap_or("");
    if !matches!(policy, "normal" | "no_common_group" | "reject_all") {
        let migrated = if o.get("zen_mode").and_then(|x| x.as_bool()).unwrap_or(false) {
            "reject_all"
        } else if o.get("captcha_mode").and_then(|x| x.as_str()) == Some("direct_reject") {
            o.insert("captcha_mode".into(), json!("emoji"));
            "reject_all"
        } else if o.get("reject_no_common_group").and_then(|x| x.as_bool()).unwrap_or(false) {
            "no_common_group"
        } else { "normal" };
        o.insert("intercept_policy".into(), json!(migrated));
    }
    o.remove("zen_mode");
    o.remove("reject_no_common_group");
    if o.get("captcha_mode").and_then(|x| x.as_str()) == Some("sticker") {
        o.insert("captcha_mode".into(), json!("emoji"));
    }
    // 钳制
    let clamp = |o: &mut serde_json::Map<String, Value>, k: &str, lo: i64, hi: i64| {
        let cur = o.get(k).and_then(|x| x.as_i64()).unwrap_or(lo);
        o.insert(k.into(), json!(cur.clamp(lo, hi)));
    };
    clamp(o, "captcha_timeout", 0, 86_400);
    clamp(o, "captcha_max_tries", 0, 100);
    clamp(o, "auto_history_count", -1, 1000);
    clamp(o, "auto_groups_in_common", -1, 10_000);
    clamp(o, "zen_warn_after", 1, 1000);
    clamp(o, "zen_block_after", 2, 1000);
    clamp(o, "zen_reset_hours", 0, 8760);
    clamp(o, "zen_antiburst_threshold", 100, 10_000);
    let warn = o.get("zen_warn_after").and_then(|x| x.as_i64()).unwrap_or(10);
    let block = o.get("zen_block_after").and_then(|x| x.as_i64()).unwrap_or(20);
    if block <= warn {
        o.insert("zen_block_after".into(), json!((warn + 1).min(1000)));
    }
    v
}
fn pmc_save_config(ctx: &Ctx, v: Value) { let _ = ctx.store.set(PMC_CONFIG_PATH, v); }
fn pmc_data(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(PMC_DATA_PATH);
    if !v.is_object() || v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        let legacy = ctx.store.get("assets/pmcaptcha_userdata/pmcaptcha_data.json");
        if legacy.is_object() && !legacy.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            v = legacy;
        }
    }
    if !v.is_object() { v = json!({}); }
    let o = obj_mut(&mut v);
    for k in ["whitelist_user_ids", "verified_users", "failed_users", "reported_users",
        "zen_counts", "zen_burst_queue", "whitelist_added", "pm_log",
        "user_info_cache", "initiated_bot_ids"] {
        let entry = o.entry(k.to_string()).or_insert_with(|| json!([]));
        if entry.is_object() {
            // 容错：对象形态名单转数组
            let arr: Vec<Value> = entry.as_object().unwrap().values().cloned().collect();
            *entry = json!(arr);
        }
    }
    v
}
fn pmc_save_data(ctx: &Ctx, v: Value) { let _ = ctx.store.set(PMC_DATA_PATH, v); }

// ---- data 记录操作（在 &mut Value 上）----
fn d_ids(d: &Value, key: &str) -> Vec<i64> { jarr_i64(d, key) }
fn d_set_ids(d: &mut Value, key: &str, ids: Vec<i64>) {
    obj_mut(d).insert(key.into(), json!(ids));
}
fn d_is_whitelisted(d: &Value, id: i64) -> bool {
    d_ids(d, "whitelist_user_ids").contains(&id)
}
fn d_add_whitelist(d: &mut Value, id: i64) {
    let mut ids = d_ids(d, "whitelist_user_ids");
    if !ids.contains(&id) { ids.push(id); }
    d_set_ids(d, "whitelist_user_ids", ids);
    // 加白移除 verified
    let verified: Vec<Value> = jarr(d, "verified_users").into_iter()
        .filter(|u| ji64(u, "id", 0) != id).collect();
    obj_mut(d).insert("verified_users".into(), json!(verified));
    let mut added = jarr(d, "whitelist_added");
    if !added.iter().any(|u| ji64(u, "id", 0) == id) {
        added.push(json!({"id": id, "time": now_s()}));
        if added.len() > 10_000 { added.drain(..added.len() - 10_000); }
    }
    obj_mut(d).insert("whitelist_added".into(), json!(added));
}
fn d_remove_whitelist(d: &mut Value, id: i64) {
    let ids: Vec<i64> = d_ids(d, "whitelist_user_ids").into_iter()
        .filter(|x| *x != id).collect();
    d_set_ids(d, "whitelist_user_ids", ids);
    for key in ["verified_users", "whitelist_added"] {
        let arr: Vec<Value> = jarr(d, key).into_iter()
            .filter(|u| ji64(u, "id", 0) != id).collect();
        obj_mut(d).insert(key.into(), json!(arr));
    }
}
/// 防爆破豁免：白名单或已验证用户不计数、不处置。
fn d_antiburst_exempt(d: &Value, id: i64) -> bool {
    d_is_whitelisted(d, id) || d_is_verified(d, id)
}
fn d_is_verified(d: &Value, id: i64) -> bool {
    jarr(d, "verified_users").iter().any(|u| ji64(u, "id", 0) == id)
}
fn d_add_verified(d: &mut Value, id: i64, name: &str, username: &str) {
    let mut arr: Vec<Value> = jarr(d, "verified_users").into_iter()
        .filter(|u| ji64(u, "id", 0) != id).collect();
    arr.push(json!({"id": id, "name": name, "username": username, "time": now_s()}));
    if arr.len() > 5000 { arr.drain(..arr.len() - 5000); }
    obj_mut(d).insert("verified_users".into(), json!(arr));
    d_remove_failed(d, id);
}
fn d_add_failed(d: &mut Value, id: i64, name: &str, username: &str, reason: &str) {
    let mut arr: Vec<Value> = jarr(d, "failed_users").into_iter()
        .filter(|u| ji64(u, "id", 0) != id).collect();
    arr.push(json!({"id": id, "name": name, "username": username,
        "time": now_s(), "reason": reason}));
    if arr.len() > 5000 { arr.drain(..arr.len() - 5000); }
    obj_mut(d).insert("failed_users".into(), json!(arr));
}
fn d_remove_failed(d: &mut Value, id: i64) {
    let arr: Vec<Value> = jarr(d, "failed_users").into_iter()
        .filter(|u| ji64(u, "id", 0) != id).collect();
    obj_mut(d).insert("failed_users".into(), json!(arr));
    let reported: Vec<i64> = d_ids(d, "reported_users").into_iter()
        .filter(|x| *x != id).collect();
    d_set_ids(d, "reported_users", reported);
}
fn d_pm_log(d: &mut Value, id: i64, name: &str, username: &str, result: &str) {
    let mut arr = jarr(d, "pm_log");
    arr.push(json!({"id": id, "name": name, "username": username,
        "time": now_s(), "result": result}));
    if arr.len() > 200 { arr.drain(..arr.len() - 200); }
    obj_mut(d).insert("pm_log".into(), json!(arr));
}
fn d_cache_user(d: &mut Value, id: i64, name: &str, username: &str,
    has_photo: bool, bot: bool) {
    let mut arr: Vec<Value> = jarr(d, "user_info_cache").into_iter()
        .filter(|u| ji64(u, "id", 0) != id).collect();
    arr.push(json!({"id": id, "name": name, "username": username,
        "hasPhoto": has_photo, "bot": bot, "ts": now_s()}));
    if arr.len() > 5000 { arr.drain(..arr.len() - 5000); }
    obj_mut(d).insert("user_info_cache".into(), json!(arr));
}
fn d_cached_bot(d: &Value, id: i64) -> bool {
    jarr(d, "user_info_cache").iter()
        .any(|u| ji64(u, "id", 0) == id && jbool(u, "bot", false))
}
fn d_purge_bot(d: &mut Value, id: i64) {
    d_remove_whitelist(d, id);
}
fn d_initiated_expiry(d: &Value, id: i64) -> Option<i64> {
    for e in jarr(d, "initiated_bot_ids") {
        if let Some(n) = e.as_i64() {
            if n == id { return Some(now_s() + 86_400); } // legacy 纯 ID
        } else if ji64(&e, "id", 0) == id {
            return Some(ji64(&e, "expiresAt", 0));
        }
    }
    None
}
fn d_mark_initiated(d: &mut Value, id: i64) {
    let mut arr: Vec<Value> = jarr(d, "initiated_bot_ids").into_iter().filter(|e| {
        e.as_i64() != Some(id) && ji64(e, "id", 0) != id
    }).collect();
    arr.push(json!({"id": id, "expiresAt": now_s() + 86_400}));
    if arr.len() > 5000 { arr.drain(..arr.len() - 5000); }
    obj_mut(d).insert("initiated_bot_ids".into(), json!(arr));
}

#[allow(dead_code)]
struct CaptchaState {
    mode: String,
    answer: String,
    question: String,
    tries: i64,
    msg_ids: Vec<i32>,
    peer_ref: PeerRef,
    generation: u64,
    name: String,
    username: String,
}
#[derive(Default)]
struct AntiState {
    window: VecDeque<(i64, PeerRef, Instant)>,
    queue: VecDeque<(i64, PeerRef)>,
    active: bool,
}
#[derive(Default)]
struct PmcInner {
    captcha: Mutex<HashMap<i64, CaptchaState>>,
    initiated_mem: Mutex<HashMap<i64, i64>>,
    data_lock: Mutex<()>,
    zen_lock: tokio::sync::Mutex<()>,
    antiburst: Mutex<AntiState>,
    report_inflight: Mutex<HashSet<i64>>,
    generation: std::sync::atomic::AtomicU64,
}
struct PmCaptcha { inner: Arc<PmcInner> }
impl Default for PmCaptcha {
    fn default() -> Self { Self { inner: Arc::new(PmcInner::default()) } }
}

impl PmcInner {
    fn update_data<T>(&self, ctx: &Ctx, f: impl FnOnce(&mut Value) -> T) -> T {
        let _g = self.data_lock.lock().unwrap();
        let mut d = pmc_data(ctx);
        let r = f(&mut d);
        pmc_save_data(ctx, d);
        r
    }
    fn read_data<T>(&self, ctx: &Ctx, f: impl FnOnce(&Value) -> T) -> T {
        let _g = self.data_lock.lock().unwrap();
        f(&pmc_data(ctx))
    }
    fn update_config<T>(&self, ctx: &Ctx, f: impl FnOnce(&mut Value) -> T) -> T {
        let _g = self.data_lock.lock().unwrap();
        let mut c = pmc_config(ctx);
        let r = f(&mut c);
        pmc_save_config(ctx, c);
        r
    }
    async fn report_once(self: &Arc<Self>, ctx: &Ctx, pref: PeerRef, id: i64) {
        {
            let mut inflight = self.report_inflight.lock().unwrap();
            if !inflight.insert(id) { return; }
        }
        let already = self.read_data(ctx, |d| d_ids(d, "reported_users").contains(&id));
        if !already {
            tg_report_spam(ctx, pref).await;
            self.update_data(ctx, |d| {
                let mut ids = d_ids(d, "reported_users");
                if !ids.contains(&id) { ids.push(id); }
                d_set_ids(d, "reported_users", ids);
            });
        }
        self.report_inflight.lock().unwrap().remove(&id);
    }
    async fn run_fail_actions(self: &Arc<Self>, ctx: &Ctx, pref: PeerRef, id: i64, cfg: &Value) {
        // 基线：归档 + 静音始终执行；顺序 report -> block -> delete
        tg_archive(ctx, pref, true).await;
        tg_mute(ctx, pref, true).await;
        let actions = jarr_str(cfg, "captcha_fail_actions");
        if actions.iter().any(|a| a == "report") {
            self.report_once(ctx, pref, id).await;
        }
        if actions.iter().any(|a| a == "block") {
            let _ = tg_block(ctx, pref).await;
        }
        if actions.iter().any(|a| a == "delete") {
            tg_delete_history(ctx, pref).await;
        }
    }
    async fn run_pass_actions(self: &Arc<Self>, ctx: &Ctx, pref: PeerRef, id: i64,
        name: &str, username: &str, cfg: &Value) {
        let actions = jarr_str(cfg, "captcha_pass_actions");
        if actions.iter().any(|a| a == "unmute") { tg_mute(ctx, pref, false).await; }
        if actions.iter().any(|a| a == "unarchive") { tg_archive(ctx, pref, false).await; }
        if actions.iter().any(|a| a == "wl") {
            self.update_data(ctx, |d| d_add_whitelist(d, id));
        }
        let _ = (name, username);
    }
    fn fail_desc(cfg: &Value) -> String {
        let actions = jarr_str(cfg, "captcha_fail_actions");
        if actions.is_empty() { return "仅归档并静音".into(); }
        let names: Vec<&str> = actions.iter().map(|a| match a.as_str() {
            "block" => "屏蔽", "delete" => "删除对话", "report" => "举报",
            "mute" => "静音", "archive" => "归档", _ => "处置",
        }).collect();
        format!("归档并静音，且{}", names.join("、"))
    }
    fn captcha_prompt(cfg: &Value, mode: &str, question: &str) -> String {
        let custom = jstr(cfg, "captcha_prompt");
        let timeout = ji64(cfg, "captcha_timeout", 30);
        let tries = ji64(cfg, "captcha_max_tries", 3);
        let mut body = if !custom.is_empty() {
            custom.replace("{question}", question)
        } else if mode == "emoji" {
            format!("🔒 人机验证\n{question}")
        } else {
            format!("🔒 人机验证\n请回复以下算式的答案：\n{question}")
        };
        let mut footer: Vec<String> = Vec::new();
        if timeout > 0 { footer.push(format!("{timeout} 秒内回复")); }
        if tries > 0 { footer.push(format!("最多尝试 {tries} 次")); }
        footer.push(format!("验证失败将{}", Self::fail_desc(cfg)));
        body.push_str(&format!("\n（{}）", footer.join("，")));
        body
    }
    async fn start_captcha(self: &Arc<Self>, ctx: &Ctx, pref: PeerRef, id: i64,
        name: &str, username: &str, cfg: &Value) {
        let mode = jstr(cfg, "captcha_mode");
        let (question, answer) = if mode == "emoji" {
            ("请发送任意一个贴纸或表情符号".to_string(), String::new())
        } else {
            let mut rng = rand::thread_rng();
            let a: i64 = rand::Rng::gen_range(&mut rng, 0..=9);
            let b: i64 = rand::Rng::gen_range(&mut rng, 0..=9);
            match rand::Rng::gen_range(&mut rng, 0..3) {
                0 => (format!("{a} + {b} =?"), (a + b).to_string()),
                1 => {
                    let (x, y) = if a >= b { (a, b) } else { (b, a) };
                    (format!("{x} - {y} =?"), (x - y).to_string())
                }
                _ => (format!("{a} × {b} =?"), (a * b).to_string()),
            }
        };
        let prompt = Self::captcha_prompt(cfg, &mode, &question);
        let sent_id = ctx.client.send_message(pref, prompt.as_str()).await
            .map(|m| m.id()).unwrap_or(0);
        let generation = self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        self.captcha.lock().unwrap().insert(id, CaptchaState {
            mode: mode.clone(), answer, question, tries: 0,
            msg_ids: if sent_id > 0 { vec![sent_id] } else { vec![] },
            peer_ref: pref, generation,
            name: name.to_string(), username: username.to_string(),
        });
        let timeout = ji64(cfg, "captcha_timeout", 30);
        if timeout > 0 {
            let inner = self.clone();
            let ctx2 = ctx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(timeout as u64)).await;
                inner.captcha_timeout(&ctx2, id, generation).await;
            });
        }
    }
    async fn cleanup_captcha_msgs(&self, ctx: &Ctx, pref: PeerRef, ids: &[i32]) {
        if !ids.is_empty() {
            delete_msgs(ctx, pref, ids).await;
        }
    }
    async fn captcha_timeout(self: &Arc<Self>, ctx: &Ctx, id: i64, generation: u64) {
        let state = {
            let mut map = self.captcha.lock().unwrap();
            match map.get(&id) {
                Some(s) if s.generation == generation => map.remove(&id),
                _ => None,
            }
        };
        let Some(state) = state else { return };
        let cfg = pmc_config(ctx);
        self.update_data(ctx, |d| {
            d_add_failed(d, id, &state.name, &state.username, "timeout");
            let verified: Vec<Value> = jarr(d, "verified_users").into_iter()
                .filter(|u| ji64(u, "id", 0) != id).collect();
            obj_mut(d).insert("verified_users".into(), json!(verified));
            d_pm_log(d, id, &state.name, &state.username, "验证超时");
        });
        self.cleanup_captcha_msgs(ctx, state.peer_ref, &state.msg_ids).await;
        let _ = ctx.client.send_message(state.peer_ref, "⌛ 验证超时").await;
        self.run_fail_actions(ctx, state.peer_ref, id, &cfg).await;
    }
    async fn history_has_outgoing(&self, ctx: &Ctx, pref: PeerRef,
        exclude_id: i32, within_secs: Option<i64>) -> bool {
        let mut iter = ctx.client.iter_messages(pref).limit(50);
        while let Ok(Some(m)) = iter.next().await {
                    if m.id() == exclude_id { continue; }
                    if m.outgoing() && sender_bare(&m) == Some(ctx.me_id) {
                        if let Some(w) = within_secs {
                            if now_s() - m.date().as_second() <= w { return true; }
                        } else { return true; }
                    }
        }
        false
    }
    async fn history_count(&self, ctx: &Ctx, pref: PeerRef, exclude_id: i32) -> usize {
        let mut iter = ctx.client.iter_messages(pref).limit(1001);
        let mut n = 0;
        while let Ok(Some(m)) = iter.next().await { if m.id() != exclude_id { n += 1; } }
        n
    }
    /// 防爆破检查：返回 true 表示已被接管（调用方直接结束）
    fn antiburst_check(self: &Arc<Self>, ctx: &Ctx, id: i64, pref: PeerRef, cfg: &Value) -> bool {
        if !jbool(cfg, "zen_antiburst", true) { return false; }
        // 白名单/已验证豁免：先判豁免再计数，豁免用户不进窗口/队列，
        // 也不被防爆破批量处置（active 期间同样放行回正常流程）
        if self.read_data(ctx, |d| d_antiburst_exempt(d, id)) {
            return false;
        }
        let threshold = ji64(cfg, "zen_antiburst_threshold", 100).max(100) as usize;
        let mut trigger = false;
        {
            let mut st = self.antiburst.lock().unwrap();
            if st.active {
                if !st.queue.iter().any(|(q, _)| *q == id) {
                    st.queue.push_back((id, pref));
                }
                return true;
            }
            let now = Instant::now();
            st.window.retain(|(_, _, t)| now.duration_since(*t) < Duration::from_secs(30));
            if !st.window.iter().any(|(q, _, _)| *q == id) {
                st.window.push_back((id, pref, now));
            }
            if st.window.len() >= threshold {
                st.active = true;
                let drained: Vec<_> = st.window.drain(..).collect();
                for (uid, uref, _) in drained {
                    st.queue.push_back((uid, uref));
                }
                trigger = true;
            }
        }
        if trigger {
            let inner = self.clone();
            let ctx2 = ctx.clone();
            tokio::spawn(async move {
                let _ = ctx2.client.send_message(self_ref(),
                    "🚨 pmcaptcha 防爆破触发，开始批量处置").await;
                inner.antiburst_process(&ctx2).await;
            });
            return true;
        }
        false
    }
    async fn antiburst_process(self: &Arc<Self>, ctx: &Ctx) {
        loop {
            let next = {
                let mut st = self.antiburst.lock().unwrap();
                match st.queue.pop_front() {
                    Some(x) => Some(x),
                    None => { st.active = false; None }
                }
            };
            let Some((id, pref)) = next else { break };
            // 处置前复查豁免（旧队列迁移/排队期间加白者不处置）
            if self.read_data(ctx, |d| d_antiburst_exempt(d, id)) {
                continue;
            }
            if !jbool(&pmc_config(ctx), "zen_antiburst", true) {
                let mut st = self.antiburst.lock().unwrap();
                st.queue.clear();
                st.active = false;
                break;
            }
            // 归档 -> 举报 -> 屏蔽 -> 删除历史，逐步重试
            tg_archive(ctx, pref, true).await;
            self.report_once(ctx, pref, id).await;
            let _ = tg_block(ctx, pref).await;
            tg_delete_history(ctx, pref).await;
            self.update_data(ctx, |d| {
                d_add_failed(d, id, "", "", "auto_block");
                d_pm_log(d, id, "", "", "防爆破处置");
            });
        }
        let _ = ctx.client.send_message(self_ref(),
            "✅ pmcaptcha 防爆破处置完成").await;
    }
    async fn heal_initiated_bot(self: &Arc<Self>, ctx: &Ctx, pref: PeerRef, id: i64) {
        let was_failed = self.read_data(ctx, |d| {
            jarr(d, "failed_users").iter().any(|u| ji64(u, "id", 0) == id)
        });
        if was_failed {
            self.update_data(ctx, |d| d_remove_failed(d, id));
            tg_unblock(ctx, pref).await;
        }
    }
}

fn has_emoji(msg: &Message) -> bool {
    match msg.media() {
        Some(Media::Sticker(_)) | Some(Media::Dice(_)) => return true,
        _ => {}
    }
    if let Some(entities) = msg.fmt_entities() {
        if entities.iter().any(|e| matches!(e, tl::enums::MessageEntity::CustomEmoji(_))) {
            return true;
        }
    }
    msg.text().chars().any(|c| {
        let u = c as u32;
        (0x1F300..=0x1FAFF).contains(&u)
            || (0x2600..=0x27BF).contains(&u)
            || (0x1F1E6..=0x1F1FF).contains(&u)
            || u == 0x20E3
            || matches!(u, 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x231A | 0x231B
                | 0x2328 | 0x23CF | 0x24C2 | 0x25B6 | 0x25C0 | 0x2934 | 0x2935
                | 0x2B50 | 0x2B55 | 0x3030 | 0x303D | 0x3297 | 0x3299)
            || (0x2194..=0x2199).contains(&u)
            || (0x23E9..=0x23F3).contains(&u)
            || (0x23F8..=0x23FA).contains(&u)
    })
}

#[async_trait]
impl Plugin for PmCaptcha {
    fn name(&self) -> &'static str { "pmcaptcha" }
    fn desc(&self) -> &'static str { "私聊人机验证与拦截" }
    fn commands(&self) -> &'static [&'static str] { &["pmcaptcha", "pmc"] }
    fn help(&self) -> String { PMC_HELP.into() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        // legacy 防爆破队列迁移
        let legacy: Vec<i64> = self.inner.update_data(ctx, |d| {
            let q = d_ids(d, "zen_burst_queue");
            if !q.is_empty() {
                d_set_ids(d, "zen_burst_queue", vec![]);
            }
            q
        });
        if !legacy.is_empty() && jbool(&pmc_config(ctx), "zen_antiburst", true) {
            {
                let mut st = self.inner.antiburst.lock().unwrap();
                st.active = true;
                for id in legacy {
                    if let Some(r) = peer_ref_from_marked(id) { st.queue.push_back((id, r)); }
                }
            }
            let inner = self.inner.clone();
            let ctx2 = ctx.clone();
            tokio::spawn(async move { inner.antiburst_process(&ctx2).await; });
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        let inner = &self.inner;
        if !is_private(msg) { return Ok(()); }
        let cfg = pmc_config(ctx);
        if !jbool(&cfg, "plugin_enabled", true) { return Ok(()); }
        let peer_bare_id = msg.peer_id().bare_id_unchecked();
        if peer_bare_id == 777_000 { return Ok(()); }
        let Some(pref) = peer_ref_of(msg).await else { return Ok(()) };
        // ---- 自己发出的消息
        if msg.outgoing() {
            if sender_bare(msg) != Some(ctx.me_id) { return Ok(()); }
            if peer_bare_id == ctx.me_id { return Ok(()); }
            // 同步登记 initiated（排除插件自己的 bot 拒绝文案）
            if msg.text() != "该用户不接受机器人私聊。" {
                inner.initiated_mem.lock().unwrap()
                    .insert(peer_bare_id, now_s() + 86_400);
            }
            let raw = msg.peer().and_then(raw_user_of);
            let Some(raw) = raw else { return Ok(()) };
            let name = user_display(&raw);
            let username = msg.peer().and_then(|p| p.username().map(|s| s.to_string()))
                .unwrap_or_default();
            inner.update_data(ctx, |d| {
                d_cache_user(d, peer_bare_id, &name, &username, raw.photo.is_some(), raw.bot);
            });
            if raw.bot {
                inner.update_data(ctx, |d| {
                    d_purge_bot(d, peer_bare_id);
                    d_mark_initiated(d, peer_bare_id);
                });
                inner.heal_initiated_bot(ctx, pref, peer_bare_id).await;
                return Ok(());
            }
            // 人类：主动发起 -> 加白（reject_all 除外）
            if jstr(&cfg, "intercept_policy") == "reject_all" { return Ok(()); }
            if !jbool(&cfg, "auto_initiative", true) { return Ok(()); }
            let pending = inner.captcha.lock().unwrap().contains_key(&peer_bare_id);
            if pending { return Ok(()); }
            inner.update_data(ctx, |d| {
                if !d_is_whitelisted(d, peer_bare_id) && !d_is_verified(d, peer_bare_id) {
                    d_add_whitelist(d, peer_bare_id);
                    d_pm_log(d, peer_bare_id, &name, &username, "主动发起加白");
                }
            });
            return Ok(());
        }
        // ---- 收到私聊
        let Some(sender) = sender_bare(msg) else { return Ok(()) };
        if sender == ctx.me_id || sender == 777_000 { return Ok(()); }
        let raw = msg.sender().and_then(raw_user_of);
        let name = raw.as_ref().map(user_display)
            .unwrap_or_else(|| msg.sender().map(peer_display).unwrap_or_default());
        let username = msg.sender().and_then(|p| p.username().map(|s| s.to_string()))
            .unwrap_or_default();
        let is_bot = raw.as_ref().map(|u| u.bot).unwrap_or(false);
        if let Some(raw) = &raw {
            inner.update_data(ctx, |d| {
                d_cache_user(d, sender, &name, &username, raw.photo.is_some(), raw.bot);
            });
        }
        let policy = jstr(&cfg, "intercept_policy");
        // ---- bot 分支
        if is_bot {
            inner.update_data(ctx, |d| d_purge_bot(d, sender));
            if policy == "reject_all" || !jbool(&cfg, "reject_bot_users", true) {
                inner.update_data(ctx, |d| {
                    d_pm_log(d, sender, &name, &username, "bot 私聊（未拦截）");
                });
                return Ok(());
            }
            let mem_expiry = inner.initiated_mem.lock().unwrap()
                .get(&sender).copied().unwrap_or(0);
            let data_expiry = inner.read_data(ctx, |d| d_initiated_expiry(d, sender))
                .unwrap_or(0);
            if mem_expiry > now_s() || data_expiry > now_s() {
                inner.update_data(ctx, |d| d_mark_initiated(d, sender));
                inner.heal_initiated_bot(ctx, pref, sender).await;
                inner.update_data(ctx, |d| {
                    d_pm_log(d, sender, &name, &username, "bot 私聊（主动启动豁免）");
                });
                return Ok(());
            }
            if jbool(&cfg, "auto_history_whitelist", true)
                && inner.history_has_outgoing(ctx, pref, msg.id(), Some(86_400)).await {
                inner.initiated_mem.lock().unwrap()
                    .insert(sender, now_s() + 86_400);
                inner.update_data(ctx, |d| d_mark_initiated(d, sender));
                inner.heal_initiated_bot(ctx, pref, sender).await;
                inner.update_data(ctx, |d| {
                    d_pm_log(d, sender, &name, &username, "bot 私聊（历史豁免）");
                });
                return Ok(());
            }
            let _ = ctx.client.send_message(pref, "该用户不接受机器人私聊。").await;
            inner.report_once(ctx, pref, sender).await;
            let _ = tg_block(ctx, pref).await;
            inner.update_data(ctx, |d| {
                d_add_failed(d, sender, &name, &username, "auto_block");
                d_pm_log(d, sender, &name, &username, "bot 私聊已拦截");
            });
            return Ok(());
        }
        // ---- 人类：防爆破
        if inner.antiburst_check(ctx, sender, pref, &cfg) {
            return Ok(());
        }
        // ---- reject_all（禅模式）
        if policy == "reject_all" {
            let _guard = inner.zen_lock.lock().await;
            tg_mute(ctx, pref, true).await;
            tg_archive(ctx, pref, true).await;
            if !jbool(&cfg, "zen_escalation", true) {
                let _ = ctx.client.send_message(pref,
                    "该用户已静音归档您的消息，请在共同群中联系").await;
                inner.update_data(ctx, |d| {
                    d_pm_log(d, sender, &name, &username, "全部拒绝");
                });
                return Ok(());
            }
            let warn_after = ji64(&cfg, "zen_warn_after", 10);
            let block_after = ji64(&cfg, "zen_block_after", 20);
            let reset_hours = ji64(&cfg, "zen_reset_hours", 24);
            let (count, punished) = inner.update_data(ctx, |d| {
                let mut counts = jarr(d, "zen_counts");
                let mut entry = counts.iter()
                    .find(|c| ji64(c, "id", 0) == sender).cloned()
                    .unwrap_or_else(|| json!({"id": sender, "count": 0, "lastTime": 0}));
                let last = ji64(&entry, "lastTime", 0);
                let mut count = ji64(&entry, "count", 0);
                if reset_hours > 0 && last > 0 && now_s() - last > reset_hours * 3600 {
                    count = 0;
                    obj_mut(&mut entry).insert("punished".into(), json!(false));
                }
                count += 1;
                let o = obj_mut(&mut entry);
                o.insert("count".into(), json!(count));
                o.insert("lastTime".into(), json!(now_s()));
                let punished = jbool(&entry, "punished", false);
                counts.retain(|c| ji64(c, "id", 0) != sender);
                counts.push(entry);
                obj_mut(d).insert("zen_counts".into(), json!(counts));
                d_pm_log(d, sender, &name, &username, "全部拒绝");
                (count, punished)
            });
            if count > block_after && !punished {
                let _ = ctx.client.send_message(pref,
                    "您已被屏蔽，请勿再发送私聊消息。").await;
                inner.report_once(ctx, pref, sender).await;
                let _ = tg_block(ctx, pref).await;
                inner.update_data(ctx, |d| {
                    let counts: Vec<Value> = jarr(d, "zen_counts").into_iter().map(|mut c| {
                        if ji64(&c, "id", 0) == sender {
                            obj_mut(&mut c).insert("punished".into(), json!(true));
                        }
                        c
                    }).collect();
                    obj_mut(d).insert("zen_counts".into(), json!(counts));
                    d_add_failed(d, sender, &name, &username, "auto_block");
                });
            } else if count > warn_after {
                let _ = ctx.client.send_message(pref, format!(
                    "该用户已静音归档您的消息，请在共同群中联系（继续发送超过 {block_after} 条将被屏蔽）"
                ).as_str()).await;
            } else {
                let _ = ctx.client.send_message(pref,
                    "该用户已静音归档您的消息，请在共同群中联系").await;
            }
            return Ok(());
        }
        // ---- 放行层：白名单
        if inner.read_data(ctx, |d| d_is_whitelisted(d, sender)) {
            return Ok(());
        }
        // ---- 待验证回复
        let pending = inner.captcha.lock().unwrap().contains_key(&sender);
        if pending {
            return self.handle_captcha_reply(ctx, msg, pref, sender, &name, &username, &cfg).await;
        }
        // ---- 放行层：已验证
        if inner.read_data(ctx, |d| d_is_verified(d, sender)) {
            return Ok(());
        }
        // ---- 自动规则
        if jbool(&cfg, "auto_history_whitelist", true)
            && inner.history_has_outgoing(ctx, pref, msg.id(), None).await {
            inner.update_data(ctx, |d| {
                d_add_whitelist(d, sender);
                d_pm_log(d, sender, &name, &username, "历史对话加白");
            });
            return Ok(());
        }
        let history_threshold = ji64(&cfg, "auto_history_count", -1);
        if history_threshold > 0 {
            let count = inner.history_count(ctx, pref, msg.id()).await;
            if count as i64 >= history_threshold {
                inner.update_data(ctx, |d| {
                    d_add_whitelist(d, sender);
                    d_pm_log(d, sender, &name, &username, "历史条数加白");
                });
                return Ok(());
            }
        }
        // 共同群
        let groups_threshold = ji64(&cfg, "auto_groups_in_common", -1);
        let need_common = policy == "no_common_group" || groups_threshold > 0;
        let mut common: Option<i32> = None;
        if need_common {
            if let Some((full, _)) = full_user(ctx, pref).await {
                common = Some(full.common_chats_count);
            }
        }
        if policy == "no_common_group" {
            if let Some(c) = common {
                if c <= 0 {
                    let _ = ctx.client.send_message(pref,
                        "您与当前用户不存在共同群，该用户拒绝私聊。请您通过其他方式联系。").await;
                    inner.run_fail_actions(ctx, pref, sender, &cfg).await;
                    inner.update_data(ctx, |d| {
                        d_add_failed(d, sender, &name, &username, "auto_block");
                        d_pm_log(d, sender, &name, &username, "无共同群拒绝");
                    });
                    return Ok(());
                }
            }
        }
        if groups_threshold > 0 {
            if let Some(c) = common {
                if c as i64 >= groups_threshold {
                    inner.update_data(ctx, |d| {
                        d_add_whitelist(d, sender);
                        d_pm_log(d, sender, &name, &username, "共同群加白");
                    });
                    return Ok(());
                }
            }
        }
        // 词过滤（白名单词优先）
        let text = msg.text();
        for w in jarr_str(&cfg, "auto_whitelist_words") {
            if !w.is_empty() && text.contains(&w) {
                inner.update_data(ctx, |d| {
                    d_add_whitelist(d, sender);
                    d_pm_log(d, sender, &name, &username, "白名单词加白");
                });
                return Ok(());
            }
        }
        for w in jarr_str(&cfg, "auto_blacklist_words") {
            if !w.is_empty() && text.contains(&w) {
                inner.run_fail_actions(ctx, pref, sender, &cfg).await;
                inner.update_data(ctx, |d| {
                    d_add_failed(d, sender, &name, &username, "auto_block");
                    d_pm_log(d, sender, &name, &username, "黑名单词拦截");
                });
                return Ok(());
            }
        }
        // Premium 策略
        let premium_strategy = jstr(&cfg, "auto_premium");
        if premium_strategy != "none" {
            if let Some(raw) = &raw {
                let is_premium = raw.premium;
                match premium_strategy.as_str() {
                    "allow" if is_premium => {
                        inner.update_data(ctx, |d| {
                            d_add_whitelist(d, sender);
                            d_pm_log(d, sender, &name, &username, "Premium 加白");
                        });
                        return Ok(());
                    }
                    "ban" if is_premium => {
                        inner.run_fail_actions(ctx, pref, sender, &cfg).await;
                        inner.update_data(ctx, |d| {
                            d_add_failed(d, sender, &name, &username, "auto_block");
                            d_pm_log(d, sender, &name, &username, "Premium 拦截");
                        });
                        return Ok(());
                    }
                    "only" if !is_premium => {
                        inner.run_fail_actions(ctx, pref, sender, &cfg).await;
                        inner.update_data(ctx, |d| {
                            d_add_failed(d, sender, &name, &username, "auto_block");
                            d_pm_log(d, sender, &name, &username, "非 Premium 拦截");
                        });
                        return Ok(());
                    }
                    "only" if is_premium => {
                        inner.update_data(ctx, |d| {
                            d_add_whitelist(d, sender);
                            d_pm_log(d, sender, &name, &username, "Premium 加白");
                        });
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
        // 无头像 / 无用户名策略（需完整资料）
        let mut force_verify = false;
        if let Some(raw) = &raw {
            if !raw.min {
                let no_avatar = raw.photo.is_none();
                let no_username = msg.sender()
                    .map(|p| all_usernames(p).is_empty()).unwrap_or(false);
                let rank = |s: &str| match s { "ban" => 3, "verify" => 2, "allow" => 1, _ => 0 };
                let mut best = ("none", "");
                if no_avatar {
                    let s = jstr(&cfg, "auto_no_avatar");
                    if rank(&s) > rank(best.0) { best = (Box::leak(s.into_boxed_str()), "无头像"); }
                }
                if no_username {
                    let s = jstr(&cfg, "auto_no_username");
                    if rank(&s) > rank(best.0) { best = (Box::leak(s.into_boxed_str()), "无用户名"); }
                }
                match best.0 {
                    "allow" => {
                        inner.update_data(ctx, |d| {
                            d_add_whitelist(d, sender);
                            d_pm_log(d, sender, &name, &username, "无头像/用户名放行加白");
                        });
                        return Ok(());
                    }
                    "verify" => force_verify = true,
                    "ban" => {
                        let _ = ctx.client.send_message(pref,
                            format!("该用户不接受{}用户私聊。", best.1).as_str()).await;
                        inner.run_fail_actions(ctx, pref, sender, &cfg).await;
                        inner.update_data(ctx, |d| {
                            d_add_failed(d, sender, &name, &username, "auto_block");
                            d_pm_log(d, sender, &name, &username, "无头像/用户名拦截");
                        });
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
        // ---- 归档静音 + 验证
        tg_archive(ctx, pref, true).await;
        tg_mute(ctx, pref, true).await;
        if jbool(&cfg, "captcha_enabled", false) || force_verify {
            inner.start_captcha(ctx, pref, sender, &name, &username, &cfg).await;
            inner.update_data(ctx, |d| {
                d_pm_log(d, sender, &name, &username, "已发送验证");
            });
        } else {
            inner.update_data(ctx, |d| {
                d_pm_log(d, sender, &name, &username, "静默归档静音");
            });
        }
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        self.handle_command(ctx, cmd).await
    }
}

impl PmCaptcha {
    #[allow(clippy::too_many_arguments)]
    async fn handle_captcha_reply(&self, ctx: &Ctx, msg: &Message, pref: PeerRef,
        sender: i64, name: &str, username: &str, cfg: &Value) -> anyhow::Result<()> {
        let inner = &self.inner;
        let (mode, answer, tries) = {
            let mut map = inner.captcha.lock().unwrap();
            let Some(state) = map.get_mut(&sender) else { return Ok(()) };
            if state.msg_ids.len() < 200 { state.msg_ids.push(msg.id()); }
            (state.mode.clone(), state.answer.clone(), state.tries)
        };
        let passed = if mode == "emoji" {
            has_emoji(msg)
        } else {
            let text = msg.text().trim();
            if text.is_empty() || text.chars().count() > 64 {
                return Ok(()); // 非文本不消耗次数
            }
            text == answer
        };
        if passed {
            let state = inner.captcha.lock().unwrap().remove(&sender);
            if let Some(state) = state {
                inner.cleanup_captcha_msgs(ctx, pref, &state.msg_ids).await;
            }
            inner.update_data(ctx, |d| {
                d_add_verified(d, sender, name, username);
                d_pm_log(d, sender, name, username, "验证通过");
            });
            inner.run_pass_actions(ctx, pref, sender, name, username, cfg).await;
            let _ = ctx.client.send_message(pref, "✅ 验证通过").await;
            return Ok(());
        }
        let max_tries = ji64(cfg, "captcha_max_tries", 3);
        let new_tries = tries + 1;
        if max_tries > 0 && new_tries >= max_tries {
            let state = inner.captcha.lock().unwrap().remove(&sender);
            if let Some(state) = state {
                inner.cleanup_captcha_msgs(ctx, pref, &state.msg_ids).await;
            }
            inner.update_data(ctx, |d| {
                d_add_failed(d, sender, name, username, "max_tries");
                let verified: Vec<Value> = jarr(d, "verified_users").into_iter()
                    .filter(|u| ji64(u, "id", 0) != sender).collect();
                obj_mut(d).insert("verified_users".into(), json!(verified));
                d_pm_log(d, sender, name, username, "验证失败（次数用尽）");
            });
            let _ = ctx.client.send_message(pref, "❌ 验证失败").await;
            inner.run_fail_actions(ctx, pref, sender, cfg).await;
            return Ok(());
        }
        {
            let mut map = inner.captcha.lock().unwrap();
            if let Some(state) = map.get_mut(&sender) { state.tries = new_tries; }
        }
        let remaining = if max_tries > 0 {
            format!("，还可尝试 {} 次", max_tries - new_tries)
        } else { String::new() };
        let hint = if mode == "emoji" {
            format!("❌ 请发送任意一个贴纸或表情符号{remaining}")
        } else {
            format!("❌ 答案不正确{remaining}")
        };
        if let Ok(sent) = ctx.client.send_message(pref, hint.as_str()).await {
            let mut map = inner.captcha.lock().unwrap();
            if let Some(state) = map.get_mut(&sender) {
                if state.msg_ids.len() < 200 { state.msg_ids.push(sent.id()); }
            }
        }
        Ok(())
    }
    async fn resolve_cmd_target(&self, ctx: &Ctx, cmd: &Cmd<'_>, rest: &str)
        -> Result<(PeerRef, i64, String, String, bool), String> {
        if rest.trim().is_empty() {
            if let Some(reply) = get_reply(cmd.msg).await {
                let Some(sid) = reply.sender_id() else {
                    return Err("无法获取被回复消息的发送者".into());
                };
                let Some(sref) = sender_ref_of(&reply).await else {
                    return Err("无法解析目标用户".into());
                };
                let raw = reply.sender().and_then(raw_user_of);
                let name = raw.as_ref().map(user_display).unwrap_or_default();
                let username = reply.sender()
                    .and_then(|p| p.username().map(|s| s.to_string())).unwrap_or_default();
                let bot = raw.map(|u| u.bot).unwrap_or(false);
                return Ok((sref, sid.bare_id_unchecked(), name, username, bot));
            }
            return Err("请带上 ID/@用户名或回复目标消息".into());
        }
        let (pref, peer) = resolve_target(ctx, rest.trim()).await?;
        let raw = peer.as_ref().and_then(raw_user_of);
        let name = raw.as_ref().map(user_display)
            .unwrap_or_else(|| peer.as_ref().map(peer_display).unwrap_or_default());
        let username = peer.as_ref()
            .and_then(|p| p.username().map(|s| s.to_string())).unwrap_or_default();
        let bot = raw.map(|u| u.bot).unwrap_or(false);
        Ok((pref, pref.id.bare_id_unchecked(), name, username, bot))
    }
    async fn handle_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let inner = &self.inner;
        let arg = cmd.args.trim();
        let (sub, rest) = first_word(arg);
        let sub_l = sub.to_lowercase();
        match sub_l.as_str() {
            "" | "help" | "h" | "?" => edit_html(cmd.msg, PMC_HELP).await,
            "basic" | "captcha" | "set" | "wl" | "record" if rest.trim().is_empty()
                && sub_l != "wl" && sub_l != "record" => {
                edit_html(cmd.msg, PMC_HELP).await
            }
            "on" | "off" => {
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("plugin_enabled".into(), json!(sub_l == "on"));
                });
                edit_html(cmd.msg, &format!("🛡 pmcaptcha 已{}",
                    if sub_l == "on" { "开启" } else { "关闭" })).await
            }
            "status" => {
                let cfg = pmc_config(ctx);
                let (wl, verified, failed) = inner.read_data(ctx, |d| (
                    d_ids(d, "whitelist_user_ids").len(),
                    jarr(d, "verified_users").len(),
                    jarr(d, "failed_users").len(),
                ));
                let pending = inner.captcha.lock().unwrap().len();
                edit_html(cmd.msg, &format!(
                    "🛡 <b>pmcaptcha 状态</b>\n插件：{}\n拦截策略：{}\n禅升级：{}（警告 {} / 屏蔽 {} / 重置 {}h）\n防爆破：{}（阈值 {}）\n验证：{}（{}，超时 {}s，尝试 {} 次）\n失败处置：{}\n通过处置：{}\n主动发起加白：{} 历史加白：{}\n拒绝 bot：{}\n白名单 {} · 待验证 {} · 已验证 {} · 已失败 {}\n数据：<code>assets/pmcaptcha/</code>",
                    if jbool(&cfg, "plugin_enabled", true) { "开" } else { "关" },
                    jstr(&cfg, "intercept_policy"),
                    if jbool(&cfg, "zen_escalation", true) { "开" } else { "关" },
                    ji64(&cfg, "zen_warn_after", 10), ji64(&cfg, "zen_block_after", 20),
                    ji64(&cfg, "zen_reset_hours", 24),
                    if jbool(&cfg, "zen_antiburst", true) { "开" } else { "关" },
                    ji64(&cfg, "zen_antiburst_threshold", 100),
                    if jbool(&cfg, "captcha_enabled", false) { "开" } else { "关" },
                    jstr(&cfg, "captcha_mode"), ji64(&cfg, "captcha_timeout", 30),
                    ji64(&cfg, "captcha_max_tries", 3),
                    PmcInner::fail_desc(&cfg),
                    jarr_str(&cfg, "captcha_pass_actions").join(" "),
                    if jbool(&cfg, "auto_initiative", true) { "开" } else { "关" },
                    if jbool(&cfg, "auto_history_whitelist", true) { "开" } else { "关" },
                    if jbool(&cfg, "reject_bot_users", true) { "开" } else { "关" },
                    wl, pending, verified, failed)).await
            }
            "policy" => {
                let p = match rest.trim().to_lowercase().as_str() {
                    "" => {
                        return edit_html(cmd.msg, &format!("🛡 当前拦截策略：<code>{}</code>",
                            jstr(&pmc_config(ctx), "intercept_policy"))).await;
                    }
                    "normal" => "normal",
                    "no_common_group" | "nogroup" => "no_common_group",
                    "reject_all" | "all" | "zen" => "reject_all",
                    _ => return edit_html(cmd.msg,
                        "❌ 策略须为 normal/no_common_group/reject_all").await,
                };
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("intercept_policy".into(), json!(p));
                });
                if p != "reject_all" {
                    inner.update_data(ctx, |d| {
                        obj_mut(d).insert("zen_counts".into(), json!([]));
                    });
                }
                edit_html(cmd.msg, &format!("✅ 拦截策略已设为 <code>{p}</code>")).await
            }
            "zen" => {
                let r = rest.trim().to_lowercase();
                match r.as_str() {
                    "on" => {
                        inner.update_config(ctx, |c| {
                            obj_mut(c).insert("intercept_policy".into(), json!("reject_all"));
                        });
                        edit_html(cmd.msg, "✅ 已切换为全部拒绝（禅模式）").await
                    }
                    "off" => {
                        inner.update_config(ctx, |c| {
                            obj_mut(c).insert("intercept_policy".into(), json!("normal"));
                        });
                        inner.update_data(ctx, |d| {
                            obj_mut(d).insert("zen_counts".into(), json!([]));
                        });
                        edit_html(cmd.msg, "✅ 已退出全部拒绝").await
                    }
                    "reset" => {
                        inner.update_data(ctx, |d| {
                            obj_mut(d).insert("zen_counts".into(), json!([]));
                        });
                        edit_html(cmd.msg, "✅ 禅计数已清零").await
                    }
                    _ if r.starts_with("burst") => {
                        let v = r.trim_start_matches("burst").trim().to_string();
                        self.set_burst(ctx, cmd.msg, &v).await
                    }
                    _ => edit_html(cmd.msg, PMC_HELP).await,
                }
            }
            "burst" => self.set_burst(ctx, cmd.msg, rest.trim()).await,
            "captcha" => {
                let r = rest.trim().to_lowercase();
                let (rsub, rrest) = first_word(&r);
                match rsub {
                    "" => edit_html(cmd.msg, &format!("🛡 验证：{}（{}）",
                        if jbool(&pmc_config(ctx), "captcha_enabled", false) { "开" } else { "关" },
                        jstr(&pmc_config(ctx), "captcha_mode"))).await,
                    "on" | "off" => {
                        inner.update_config(ctx, |c| {
                            obj_mut(c).insert("captcha_enabled".into(), json!(rsub == "on"));
                        });
                        edit_html(cmd.msg, &format!("✅ 验证已{}", if rsub == "on" { "开启" } else { "关闭" })).await
                    }
                    "math" | "emoji" | "sticker" => {
                        let mode = if rsub == "sticker" { "emoji" } else { rsub };
                        inner.update_config(ctx, |c| {
                            let o = obj_mut(c);
                            o.insert("captcha_mode".into(), json!(mode));
                            o.insert("captcha_enabled".into(), json!(true));
                        });
                        edit_html(cmd.msg, &format!("✅ 验证方式：<code>{mode}</code>（已开启）")).await
                    }
                    "mode" => {
                        match rrest.trim() {
                            "math" | "emoji" | "sticker" => {
                                let mode = if rrest.trim() == "sticker" { "emoji" } else { rrest.trim() };
                                inner.update_config(ctx, |c| {
                                    obj_mut(c).insert("captcha_mode".into(), json!(mode));
                                });
                                edit_html(cmd.msg, &format!("✅ 验证方式：<code>{mode}</code>")).await
                            }
                            "direct_reject" => {
                                inner.update_config(ctx, |c| {
                                    obj_mut(c).insert("intercept_policy".into(), json!("reject_all"));
                                });
                                edit_html(cmd.msg, "✅ direct_reject 已映射为全部拒绝策略").await
                            }
                            _ => edit_html(cmd.msg, "❌ 验证方式须为 math/emoji").await,
                        }
                    }
                    "direct_reject" => {
                        inner.update_config(ctx, |c| {
                            obj_mut(c).insert("intercept_policy".into(), json!("reject_all"));
                        });
                        edit_html(cmd.msg, "✅ direct_reject 已映射为全部拒绝策略").await
                    }
                    _ => edit_html(cmd.msg, PMC_HELP).await,
                }
            }
            "set" => self.handle_set(ctx, cmd.msg, rest).await,
            "add" => {
                match self.resolve_cmd_target(ctx, &cmd, rest).await {
                    Ok((_, id, name, _, bot)) => {
                        if bot {
                            return edit_html(cmd.msg, "❌ bot 不能加入白名单").await;
                        }
                        inner.update_data(ctx, |d| d_add_whitelist(d, id));
                        edit_html(cmd.msg, &format!("✅ 已加白 {} <code>{id}</code>", esc(&name))).await
                    }
                    Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                }
            }
            "del" => {
                match self.resolve_cmd_target(ctx, &cmd, rest).await {
                    Ok((_, id, name, _, _)) => {
                        inner.update_data(ctx, |d| d_remove_whitelist(d, id));
                        edit_html(cmd.msg, &format!("✅ 已移出白名单 {} <code>{id}</code>", esc(&name))).await
                    }
                    Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                }
            }
            "wl" => {
                let (wsub, wrest) = first_word(rest);
                match wsub {
                    "" | "list" => {
                        let ids = inner.read_data(ctx, |d| d_ids(d, "whitelist_user_ids"));
                        if ids.is_empty() {
                            return edit_html(cmd.msg, "🛡 白名单为空").await;
                        }
                        let lines: Vec<String> = ids.iter().take(100)
                            .map(|id| format!("<code>{id}</code>")).collect();
                        send_long_html(cmd.msg, &format!("🛡 <b>白名单（{}）</b>\n{}",
                            ids.len(), lines.join("\n"))).await;
                        Ok(())
                    }
                    "add" => {
                        match self.resolve_cmd_target(ctx, &cmd, wrest).await {
                            Ok((_, id, name, _, bot)) => {
                                if bot {
                                    return edit_html(cmd.msg, "❌ bot 不能加入白名单").await;
                                }
                                inner.update_data(ctx, |d| d_add_whitelist(d, id));
                                edit_html(cmd.msg, &format!("✅ 已加白 {} <code>{id}</code>", esc(&name))).await
                            }
                            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                        }
                    }
                    "del" => {
                        if wrest.trim() == "all" {
                            inner.update_data(ctx, |d| {
                                d_set_ids(d, "whitelist_user_ids", vec![]);
                                obj_mut(d).insert("whitelist_added".into(), json!([]));
                            });
                            return edit_html(cmd.msg, "✅ 白名单已清空").await;
                        }
                        match self.resolve_cmd_target(ctx, &cmd, wrest).await {
                            Ok((_, id, name, _, _)) => {
                                inner.update_data(ctx, |d| d_remove_whitelist(d, id));
                                edit_html(cmd.msg, &format!("✅ 已移出白名单 {} <code>{id}</code>", esc(&name))).await
                            }
                            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                        }
                    }
                    "pass" => {
                        match self.resolve_cmd_target(ctx, &cmd, wrest).await {
                            Ok((_, id, name, username, bot)) => {
                                if bot {
                                    return edit_html(cmd.msg, "❌ bot 不能放行加白").await;
                                }
                                inner.captcha.lock().unwrap().remove(&id);
                                inner.update_data(ctx, |d| {
                                    d_add_whitelist(d, id);
                                    d_add_verified(d, id, &name, &username);
                                    d_remove_failed(d, id);
                                });
                                edit_html(cmd.msg, &format!("✅ 已放行 {} <code>{id}</code>", esc(&name))).await
                            }
                            Err(e) => edit_html(cmd.msg, &format!("❌ {}", esc(&e))).await,
                        }
                    }
                    _ => edit_html(cmd.msg, PMC_HELP).await,
                }
            }
            "record" => {
                let (rsub, rrest) = first_word(rest);
                match rsub {
                    "" => {
                        let (v, f) = inner.read_data(ctx, |d| (
                            jarr(d, "verified_users").len(),
                            jarr(d, "failed_users").len()));
                        edit_html(cmd.msg, &format!(
                            "🛡 记录：已验证 {v} · 已失败 {f}\n用 <code>.pmc record verified|failed</code> 查看")).await
                    }
                    "verified" | "failed" => {
                        let key = if rsub == "verified" { "verified_users" } else { "failed_users" };
                        let lines = inner.read_data(ctx, |d| {
                            let wl = d_ids(d, "whitelist_user_ids");
                            jarr(d, key).into_iter().rev()
                                .filter(|u| !wl.contains(&ji64(u, "id", 0)))
                                .filter(|u| !d_cached_bot(d, ji64(u, "id", 0)))
                                .take(100)
                                .map(|u| format!("{} <code>{}</code> {} {}",
                                    esc(&jstr(&u, "name")), ji64(&u, "id", 0),
                                    esc(&jstr(&u, "reason")),
                                    fmt_ts_min(ji64(&u, "time", 0))))
                                .collect::<Vec<_>>()
                        });
                        if lines.is_empty() {
                            return edit_html(cmd.msg, "🛡 暂无记录").await;
                        }
                        send_long_html(cmd.msg, &format!("🛡 <b>{rsub} 记录</b>\n{}",
                            lines.join("\n"))).await;
                        Ok(())
                    }
                    "del" => {
                        let (kind, target) = first_word(rrest);
                        let key = match kind {
                            "verified" => "verified_users",
                            "failed" => "failed_users",
                            _ => return edit_html(cmd.msg,
                                "❌ 用法：<code>.pmc record del verified|failed &lt;ID|all&gt;</code>").await,
                        };
                        if target.trim() == "all" {
                            inner.update_data(ctx, |d| {
                                if kind == "failed" {
                                    for u in jarr(d, "failed_users") {
                                        let id = ji64(&u, "id", 0);
                                        if d_cached_bot(d, id) {
                                            d_mark_initiated(d, id);
                                        }
                                    }
                                }
                                obj_mut(d).insert(key.into(), json!([]));
                            });
                            return edit_html(cmd.msg, &format!("✅ {kind} 记录已清空")).await;
                        }
                        let Ok(id) = target.trim().parse::<i64>() else {
                            return edit_html(cmd.msg, "❌ 目标须为数字 ID 或 all").await;
                        };
                        inner.update_data(ctx, |d| {
                            let arr: Vec<Value> = jarr(d, key).into_iter()
                                .filter(|u| ji64(u, "id", 0) != id).collect();
                            obj_mut(d).insert(key.into(), json!(arr));
                            if kind == "failed" && d_cached_bot(d, id) {
                                d_mark_initiated(d, id);
                            }
                        });
                        edit_html(cmd.msg, &format!("✅ 已删除 {kind} 记录 <code>{id}</code>")).await
                    }
                    _ => edit_html(cmd.msg, PMC_HELP).await,
                }
            }
            _ => edit_html(cmd.msg, PMC_HELP).await,
        }
    }
    async fn set_burst(&self, ctx: &Ctx, msg: &Message, v: &str) -> anyhow::Result<()> {
        let inner = &self.inner;
        match v {
            "" => edit_html(msg, &format!("🛡 防爆破：{}（阈值 {}）",
                if jbool(&pmc_config(ctx), "zen_antiburst", true) { "开" } else { "关" },
                ji64(&pmc_config(ctx), "zen_antiburst_threshold", 100))).await,
            "on" | "off" => {
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("zen_antiburst".into(), json!(v == "on"));
                });
                if v == "off" {
                    let mut st = inner.antiburst.lock().unwrap();
                    st.queue.clear();
                    st.window.clear();
                }
                edit_html(msg, &format!("✅ 防爆破已{}", if v == "on" { "开启" } else { "关闭" })).await
            }
            _ => {
                let Ok(n) = v.parse::<i64>() else {
                    return edit_html(msg, "❌ 用法：<code>.pmc burst on|off|&lt;阈值≥100&gt;</code>").await;
                };
                let n = n.clamp(100, 10_000);
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("zen_antiburst_threshold".into(), json!(n));
                });
                edit_html(msg, &format!("✅ 防爆破阈值已设为 {n}")).await
            }
        }
    }
    async fn handle_set(&self, ctx: &Ctx, msg: &Message, rest: &str) -> anyhow::Result<()> {
        let inner = &self.inner;
        let (key, value) = first_word(rest);
        let value = value.trim();
        let on_off = |v: &str| -> Option<bool> {
            match v { "on" => Some(true), "off" => Some(false), _ => None }
        };
        let set_bool = |ctx: &Ctx, k: &str, v: bool| {
            inner.update_config(ctx, |c| { obj_mut(c).insert(k.into(), json!(v)); });
        };
        match key {
            "time" | "timeout" => {
                let Ok(n) = value.parse::<i64>() else {
                    return edit_html(msg, "❌ 用法：<code>.pmc set time &lt;秒&gt;</code>").await;
                };
                let n = n.clamp(0, 86_400);
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("captcha_timeout".into(), json!(n));
                });
                edit_html(msg, &format!("✅ 验证超时已设为 {n} 秒")).await
            }
            "tries" => {
                let Ok(n) = value.parse::<i64>() else {
                    return edit_html(msg, "❌ 用法：<code>.pmc set tries &lt;次数&gt;</code>").await;
                };
                let n = n.clamp(0, 100);
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("captcha_max_tries".into(), json!(n));
                });
                edit_html(msg, &format!("✅ 最大尝试已设为 {n} 次")).await
            }
            "prompt" => {
                let text = trunc_plain(value, 1000);
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("captcha_prompt".into(), json!(text));
                });
                edit_html(msg, if text.is_empty() {
                    "✅ 自定义提示已清除"
                } else { "✅ 自定义提示已设置" }).await
            }
            "fail" => {
                let mut actions: Vec<String> = Vec::new();
                for tok in value.split_whitespace() {
                    let mapped = match tok {
                        "block" | "屏蔽" => "block",
                        "delete" | "删除" => "delete",
                        "report" | "举报" => "report",
                        "mute" | "静音" => "mute",
                        "archive" | "归档" => "archive",
                        "none" | "无" => continue,
                        "kick" | "ban" => {
                            return edit_html(msg, "❌ 私聊处置不支持 kick/ban").await;
                        }
                        other => return edit_html(msg,
                            &format!("❌ 未知处置：{}", esc(other))).await,
                    };
                    if !actions.iter().any(|a| a == mapped) {
                        actions.push(mapped.to_string());
                    }
                }
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("captcha_fail_actions".into(), json!(actions));
                });
                edit_html(msg, &format!("✅ 失败处置：{}",
                    if actions.is_empty() { "仅归档并静音".into() } else { actions.join(" ") })).await
            }
            "pass" => {
                let mut actions: Vec<String> = Vec::new();
                for tok in value.split_whitespace() {
                    let mapped = match tok {
                        "unmute" | "取消静音" => "unmute",
                        "unarchive" | "取消归档" => "unarchive",
                        "wl" | "白名单" => "wl",
                        "none" | "无" => continue,
                        other => return edit_html(msg,
                            &format!("❌ 未知通过处置：{}", esc(other))).await,
                    };
                    if !actions.iter().any(|a| a == mapped) {
                        actions.push(mapped.to_string());
                    }
                }
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("captcha_pass_actions".into(), json!(actions));
                });
                edit_html(msg, &format!("✅ 通过处置：{}",
                    if actions.is_empty() { "无".into() } else { actions.join(" ") })).await
            }
            "initiative" => match on_off(value) {
                Some(v) => { set_bool(ctx, "auto_initiative", v);
                    edit_html(msg, &format!("✅ 主动发起加白已{}", if v { "开启" } else { "关闭" })).await }
                None => edit_html(msg, PMC_HELP).await,
            },
            "history-wl" | "history_wl" => match on_off(value) {
                Some(v) => { set_bool(ctx, "auto_history_whitelist", v);
                    edit_html(msg, &format!("✅ 历史对话加白已{}", if v { "开启" } else { "关闭" })).await }
                None => edit_html(msg, PMC_HELP).await,
            },
            "reject-bot" | "reject_bot" | "bot" => match on_off(value) {
                Some(v) => { set_bool(ctx, "reject_bot_users", v);
                    edit_html(msg, &format!("✅ 拒绝陌生 bot 已{}", if v { "开启" } else { "关闭" })).await }
                None => edit_html(msg, PMC_HELP).await,
            },
            "zen" => match on_off(value) {
                Some(v) => { set_bool(ctx, "zen_escalation", v);
                    edit_html(msg, &format!("✅ 禅升级已{}", if v { "开启" } else { "关闭" })).await }
                None => edit_html(msg, PMC_HELP).await,
            },
            "history" => {
                let Ok(n) = value.parse::<i64>() else {
                    return edit_html(msg, "❌ 用法：<code>.pmc set history &lt;n&gt;</code>").await;
                };
                let n = n.clamp(-1, 1000);
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("auto_history_count".into(), json!(n));
                });
                edit_html(msg, &format!("✅ 历史条数加白阈值：{n}")).await
            }
            "groups" => {
                let Ok(n) = value.parse::<i64>() else {
                    return edit_html(msg, "❌ 用法：<code>.pmc set groups &lt;n&gt;</code>").await;
                };
                let n = n.clamp(-1, 10_000);
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("auto_groups_in_common".into(), json!(n));
                });
                edit_html(msg, &format!("✅ 共同群加白阈值：{n}")).await
            }
            "nogroup" => match on_off(value) {
                Some(true) => {
                    inner.update_config(ctx, |c| {
                        obj_mut(c).insert("intercept_policy".into(), json!("no_common_group"));
                    });
                    edit_html(msg, "✅ 已切换为无共同群拒绝策略").await
                }
                Some(false) => {
                    inner.update_config(ctx, |c| {
                        if jstr(c, "intercept_policy") == "no_common_group" {
                            obj_mut(c).insert("intercept_policy".into(), json!("normal"));
                        }
                    });
                    edit_html(msg, "✅ 无共同群拒绝已关闭").await
                }
                None => edit_html(msg, PMC_HELP).await,
            },
            "wl-words" | "wl_words" | "bl-words" | "bl_words" => {
                let store_key = if key.starts_with("wl") {
                    "auto_whitelist_words"
                } else { "auto_blacklist_words" };
                let words: Vec<String> = if value == "none" || value.is_empty() {
                    vec![]
                } else {
                    value.split_whitespace().take(100)
                        .map(|w| trunc_plain(w, 64)).collect()
                };
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert(store_key.into(), json!(words));
                });
                edit_html(msg, &format!("✅ {}已设置（{} 个）",
                    if key.starts_with("wl") { "白名单词" } else { "黑名单词" },
                    words.len())).await
            }
            "premium" => {
                if !matches!(value, "allow" | "ban" | "only" | "none") {
                    return edit_html(msg, "❌ premium 须为 allow/ban/only/none").await;
                }
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert("auto_premium".into(), json!(value));
                });
                edit_html(msg, &format!("✅ Premium 策略：<code>{value}</code>")).await
            }
            "noavatar" | "no-avatar" | "nophoto" | "nousername" | "no-username" => {
                if !matches!(value, "none" | "allow" | "verify" | "ban") {
                    return edit_html(msg, "❌ 策略须为 none/allow/verify/ban").await;
                }
                let store_key = if key.contains("username") {
                    "auto_no_username"
                } else { "auto_no_avatar" };
                inner.update_config(ctx, |c| {
                    obj_mut(c).insert(store_key.into(), json!(value));
                });
                edit_html(msg, &format!("✅ {key} 策略：<code>{value}</code>")).await
            }
            "" => edit_html(msg, PMC_HELP).await,
            other => edit_html(msg, &format!("❌ 未知或已移除的设置项：{}", esc(other))).await,
        }
    }
}

// ================= 面板 adapter schema（对齐原版 panelAdapter.getSchema） =================
/// (插件 id, 面板标题, schema JSON 数组)。panel.rs 通用透传目前返回空 schema，
/// 接入方式：provider_schema_values 默认分支先查本表（remote_a/b/c 依次），
/// values 以 panel_defaults 为底合并 assets/<id>/panel_config.json；
/// 写入仍走通用透传，真实配置文件映射见交付报告对账表。
#[allow(dead_code)] // panel.rs 接入前暂未引用，见交付报告
pub const PANEL_SCHEMAS: &[(&str, &str, &str)] = &[
    ("keyword", "keyword 关键词回复", r#"[{"key":"task_count","label":"关键词任务","type":"status"},{"key":"chat_count","label":"覆盖聊天","type":"status"},{"key":"alias_count","label":"继承关系","type":"status"},{"key":"enabled","label":"启用关键词回复","type":"boolean"},{"key":"cooldown_sec","label":"同一用户触发冷却（秒）","type":"number","description":"同一任务对同一用户在此间隔内只触发一次","min":0,"max":3600},{"key":"task_list","label":"任务列表（只读）","type":"textarea","description":"每行 ID · 聊天ID · 关键词 · 动作；增删任务请在聊天内用命令","maxLength":10000,"readonly":true}]"#),
    ("lottery", "lottery 群组抽奖", r#"[{"key":"active","label":"进行中活动","type":"status"},{"key":"warehouses","label":"奖品仓库","type":"status"},{"key":"pending","label":"待领取中奖","type":"status"}]"#),
    ("mode", "mode 消息模式", r#"[{"key":"chat_mode_count","label":"已单独设置模式的会话","type":"status"},{"key":"chat_modes","label":"各会话模式","type":"textarea","description":"会话 ID = 模式，只读展示","readonly":true},{"key":"chat_pick","label":"选择会话","type":"string","description":"先选会话，再在下方选模式并点应用","placeholder":"点选会话","pickManualLabel":"手动输入会话ID…"},{"key":"chat_mode","label":"该会话模式","type":"select","options":[{"value":"off","label":"关闭（回退全局）"},{"value":"del","label":"删除线"},{"value":"bold","label":"加粗"},{"value":"italic","label":"斜体"},{"value":"underline","label":"下划线"},{"value":"mask","label":"遮罩"},{"value":"all","label":"全格式"}]},{"key":"apply_chat_mode","label":"应用会话模式","type":"action","description":"把所选模式写入所选会话，与会话内 mode 命令等价","actionLabel":"应用"},{"key":"global_mode","label":"全局模式","type":"select","options":[{"value":"off","label":"关闭"},{"value":"del","label":"删除线"},{"value":"bold","label":"加粗"},{"value":"italic","label":"斜体"},{"value":"underline","label":"下划线"},{"value":"mask","label":"遮罩"},{"value":"all","label":"全格式"}]},{"key":"whitelist","label":"白名单会话","type":"tag-list","description":"只填数字会话 ID；非空时仅这些会话启用"},{"key":"blacklist","label":"黑名单会话","type":"tag-list","description":"只填数字会话 ID；这些会话禁用"}]"#),
    ("music", "music", r#"[{"key":"api_key","label":"Gemini API Key","type":"password","description":"留空或保持脱敏值表示不修改"},{"key":"cookie","label":"YouTube Cookie","type":"password","description":"留空或保持脱敏值表示不修改"},{"key":"proxy","label":"代理地址","type":"string","description":"如 socks5://127.0.0.1:1080，留空直连"},{"key":"base_url","label":"Gemini Base URL","type":"string","description":"须为 https（本机可用 http）","pickManualLabel":"手动输入中转地址…","pickOptions":[{"value":"https://generativelanguage.googleapis.com","label":"Google 官方"},{"value":"","label":"默认（留空）"}]},{"key":"model","label":"Gemini 模型","type":"string","placeholder":"点选模型","pickManualLabel":"手动输入模型名…","pickOptions":[{"value":"gemini-2.5-flash","label":"gemini-2.5-flash"},{"value":"gemini-2.5-pro","label":"gemini-2.5-pro"},{"value":"gemini-2.0-flash","label":"gemini-2.0-flash"},{"value":"","label":"默认（留空）"}]},{"key":"quality","label":"音频质量","type":"select","options":[{"value":"","label":"自动(最佳可用)"},{"value":"128k","label":"128k"},{"value":"192k","label":"192k"},{"value":"256k","label":"256k"},{"value":"320k","label":"320k"}]}]"#),
    ("name", "name 自动昵称", r#"[{"key":"status","label":"运行状态","type":"status"},{"key":"enabled_users","label":"启用用户","type":"status"},{"key":"is_enabled","label":"自动更新（每分钟）","type":"boolean","description":"开启立即按预览更新一次；关闭恢复原始昵称并停止"},{"key":"mode","label":"显示模式","type":"select","description":"文案在下方随机文案中维护并按顺序循环；只显示文案时请同时关掉下方显示时间","default":"time","options":[{"value":"time","label":"昵称 + 时间"},{"value":"text","label":"昵称 + 文案"},{"value":"both","label":"昵称 + 文案 + 时间"}]},{"key":"show_time","label":"显示时间","type":"boolean","description":"关掉后 time/both 模式也不显示时间"},{"key":"show_clock_emoji","label":"时钟表情","type":"boolean","description":"按当前小时显示对应钟面"},{"key":"show_timezone","label":"显示时区","type":"boolean"},{"key":"timezone","label":"时区","type":"string","description":"时间与时区显示按此时区计算","placeholder":"Asia/Shanghai","pickManualLabel":"手动输入 IANA 时区…"},{"key":"timezone_format","label":"时区格式","type":"select","default":"GMT","options":[{"value":"GMT","label":"GMT+8"},{"value":"UTC","label":"UTC+8"},{"value":"SIMP","label":"缩写（如 CST）"},{"value":"offset","label":"纯偏移 +08:00"},{"value":"custom","label":"自定义文字"}]},{"key":"timezone_custom","label":"时区自定义文字","type":"string","description":"时区格式选「自定义文字」时显示","placeholder":"北京时间","maxLength":32},{"key":"text_style","label":"文字样式","type":"select","description":"作用于时间/文案等动态内容，不改变昵称本身","default":"normal","options":[{"value":"normal","label":"普通 123abc"},{"value":"italic","label":"斜体 𝟏𝟐𝟑𝐚𝐛𝐜"},{"value":"double","label":"双线 𝟙𝟚𝟛𝕒𝕓𝕔"},{"value":"sans","label":"无衬线 𝟭𝟮𝟯𝗮𝗯𝗰"},{"value":"mono","label":"等宽 𝟷𝟸𝟹𝚊𝚋𝚌"},{"value":"outline","label":"空心 𝟣𝟤𝟥𝖺𝖻𝖼"}]},{"key":"display_order","label":"显示顺序","type":"string","description":"点选常用顺序；顺序只排先后，显示与否由上方模式与开关决定","placeholder":"name,time","pickManualLabel":"手动输入顺序…"},{"key":"weather_enabled","label":"显示天气","type":"boolean","description":"需先选择天气地点，天气每 30 分钟刷新"},{"key":"weather_location","label":"天气地点","type":"string","description":"选好地点自动开启天气显示；清空则关闭","placeholder":"点选城市","pickManualLabel":"手动输入城市…"},{"key":"original_first_name","label":"原始昵称（名）","type":"string","description":"动态内容的拼接基准，关闭自动更新时恢复为此名","placeholder":"当前账号名","maxLength":64},{"key":"original_last_name","label":"原始昵称（姓）","type":"string","description":"姓氏不参与动态拼接，保持不变","placeholder":"可留空","maxLength":64},{"key":"texts","label":"随机文案（每行一条）","type":"textarea","description":"点下方常用文案可快速添加；在 text/both 模式下按顺序循环，最多 100 条、每条 50 字","maxLength":5000},{"key":"save_current","label":"保存当前昵称为原始昵称","type":"action","actionLabel":"保存"},{"key":"update_now","label":"立即更新一次昵称","type":"action","actionLabel":"立即更新"},{"key":"reset_name","label":"恢复原始昵称并停止","type":"action","actionLabel":"恢复"}]"#),
    ("parsehub", "parsehub", r#"[{"key":"initialized","label":"已初始化","type":"status"},{"key":"ignoredUpToId","label":"忽略消息 ID","type":"status"},{"key":"busy","label":"解析任务","type":"status"},{"key":"resetState","label":"重置状态","type":"action","description":"一次性动作：清空状态文件，下次使用重新初始化","actionLabel":"重置"}]"#),
    ("pic_to_sticker", "pic_to_sticker", r#"[{"key":"defaultEmoji","label":"默认表情","type":"string","description":"贴纸默认使用的表情","default":"🙂"},{"key":"quality","label":"质量","type":"number","description":"图片质量，值越高画质越好","min":1,"max":100,"default":90},{"key":"format","label":"格式","type":"select","description":"贴纸输出格式","options":[{"value":"webp","label":"WebP"},{"value":"png","label":"PNG"}]},{"key":"size","label":"尺寸","type":"number","description":"贴纸边长（像素）","min":256,"max":512,"default":512},{"key":"background","label":"背景色","type":"select","description":"贴纸背景（与命令 config bg 一致）","default":"transparent","options":[{"value":"transparent","label":"透明"},{"value":"white","label":"白色"},{"value":"black","label":"黑色"}]},{"key":"autoDelete","label":"自动删除命令消息","type":"boolean","description":"转换后自动删除 pts 命令消息（不删除原图）；新装默认关闭","default":false},{"key":"compressionLevel","label":"压缩级别","type":"number","description":"压缩级别 0~9：PNG 为压缩等级，WebP 为压缩努力程度","min":0,"max":9,"default":6}]"#),
    ("pmcaptcha", "pmcaptcha 私聊验证", r#"[{"key":"plugin_enabled","label":"启用插件","type":"boolean","description":"关闭时验证设置保留，下次启用自动恢复"},{"key":"pm_log_users","label":"最近私聊日志","type":"user-list","description":"最近私聊记录：头像 / 昵称 / 用户名 / ID / 时间 / 处置结果；无头像显示 Musegram 图标；点刷新实时拉取并强制检测无头像成员头像（绕过失败缓存重试，回报检测/命中/仍缺失数）"},{"key":"section_pass","label":"放行层","type":"section","description":"白名单 / 已验证 / 主动启动 bot 24 小时豁免 / 历史对话自动加白，命中直接放行；全部拒绝档下本层失效（bot 豁免不变）"},{"key":"whitelist_users","label":"白名单列表","type":"user-list","description":"白名单与已验证用户合并显示（标注来源，仅人类账号，bot 记录自动清理）：头像 / 昵称 / 用户名 / ID / 时间 / 来源；无头像显示 Musegram 图标；点刷新实时探测账号状态（是否已被屏蔽/已注销/用户名变更）并强制检测无头像成员头像，回报检测/变化数，点 × 移除同时删白名单与已验证记录，一键清空同口径批量删除，下次私聊重新走验证"},{"key":"auto_initiative","label":"主动发出的消息加白","type":"boolean","description":"我方主动发出消息时，人类账号对方自动加入白名单放行（bot 不加白）"},{"key":"auto_history_whitelist","label":"有历史对话加白","type":"boolean","description":"历史对话中存在我方发出的消息（主动发过/聊过）时，人类账号自动加入白名单放行（bot 仅放行不加白）"},{"key":"auto_history_count","label":"聊天记录过白阈值","type":"number","description":"历史消息数达到该值自动通过；-1 = 禁用","min":-1,"max":1000,"default":-1},{"key":"auto_groups_in_common","label":"共同群过白阈值","type":"number","description":"共同群达到该值自动通过；-1 = 禁用","min":-1,"max":10000,"default":-1},{"key":"auto_whitelist_words","label":"白名单关键词","type":"tag-list","description":"首条消息包含任一关键词自动通过"},{"key":"section_policy","label":"拦截策略层","type":"section","description":"拦截强度三档：正常验证 / 无共同群拒绝 / 全部拒绝（原禅模式，含白名单）；防爆破独立开关，超阈值期间临时全部拒绝接管并经工作台队列限速批量处置"},{"key":"intercept_policy","label":"拦截强度","type":"select","description":"正常验证：陌生人走验证层；无共同群拒绝：无共同群陌生人回复拒绝后按失败动作处置，有共同群走验证；全部拒绝：原禅模式，覆盖白名单等全部放行规则（bot 豁免不变），静音归档并回复，离开该档清零计数","options":[{"value":"normal","label":"正常验证"},{"value":"no_common_group","label":"无共同群拒绝"},{"value":"reject_all","label":"全部拒绝（禅模式）"}]},{"key":"zen_escalation","label":"全部拒绝计数升级","type":"boolean","description":"仅全部拒绝档生效：按用户累计自动回复条数，超过警告阈值发警告，超过拉黑阈值举报骚扰并拉黑并提示"},{"key":"zen_warn_after","label":"全部拒绝警告阈值（条）","type":"number","description":"自动回复超过该条数发出警告","min":1,"max":1000,"default":10},{"key":"zen_block_after","label":"全部拒绝拉黑阈值（条）","type":"number","description":"自动回复超过该条数举报骚扰并拉黑；必须大于警告阈值","min":2,"max":1000,"default":20},{"key":"zen_reset_hours","label":"全部拒绝计数重置（小时）","type":"number","description":"无新消息超过该时长计数重置；0 = 不自动重置","min":0,"max":8760,"default":24},{"key":"zen_reset_counts","label":"立即清零全部拒绝计数","type":"boolean","description":"打开即清零全部用户计数并自动复位"},{"key":"zen_antiburst","label":"防爆破","type":"boolean","description":"独立开关：30 秒内私聊用户数达到触发起点时临时全部拒绝接管，逐一归档→举报→拉黑→双方删除，经工作台 long 道队列串行限速（面板工作台可见/可取消），遇 FLOOD_WAIT 全局闸门等待不丢任务"},{"key":"zen_antiburst_threshold","label":"防爆破触发起点（30 秒内用户数）","type":"number","description":"30 秒内同时私聊的不同用户数达到该值触发防爆破；最低 100","min":100,"max":10000,"default":100},{"key":"reject_bot_users","label":"不接受bot私聊","type":"boolean","description":"bot 类型用户私聊回复拒绝后举报并拉黑；验证只针对人类账号，bot 不进白名单/已验证；我方主动启动或解除黑名单的 bot 获 24 小时主动豁免（到期恢复判定，我方再发消息刷新），仅放行不加白"},{"key":"auto_blacklist_words","label":"黑名单关键词","type":"tag-list","description":"首条消息包含任一关键词自动拦截并执行失败动作"},{"key":"auto_premium","label":"Premium 用户策略","type":"select","description":"对 Telegram Premium 用户的判断方式","options":[{"value":"none","label":"无（不做特殊处理）"},{"value":"allow","label":"允许（Premium 自动通过）"},{"value":"ban","label":"封禁（拒绝 Premium）"},{"value":"only","label":"仅限（仅允许 Premium）"}]},{"key":"auto_no_avatar","label":"无头像用户策略","type":"select","description":"对无头像人类账号的处置（独立配置，紧随 Premium 策略判定、同级处置；拒绝拉黑等同验证失败走失败动作链含双方删除；与无用户名同命中取最严 ban > verify > allow；已凭白名单/已验证/历史对话等放行者不受影响）","options":[{"value":"none","label":"无（不做特殊处理）"},{"value":"allow","label":"放行（无头像自动通过）"},{"value":"verify","label":"验证（无头像强制验证）"},{"value":"ban","label":"拒绝拉黑（拒绝无头像）"}]},{"key":"auto_no_username","label":"无用户名用户策略","type":"select","description":"对无用户名人类账号的处置（独立配置，口径同无头像；拒绝拉黑等同验证失败走失败动作链含双方删除；主用户名或收藏用户名任一存在即算有用户名）","options":[{"value":"none","label":"无（不做特殊处理）"},{"value":"allow","label":"放行（无用户名自动通过）"},{"value":"verify","label":"验证（无用户名强制验证）"},{"value":"ban","label":"拒绝拉黑（拒绝无用户名）"}]},{"key":"section_captcha","label":"验证层","type":"section","description":"只留表情 / 算数题型与超时、次数；直接拒绝已并入拦截策略层"},{"key":"captcha_enabled","label":"启用验证","type":"boolean","description":"陌生人私聊时发送验证题"},{"key":"captcha_mode","label":"验证方式","type":"select","description":"表情、个位算数两种","options":[{"value":"emoji","label":"表情验证（任意贴纸或表情 emoji）"},{"value":"math","label":"个位算数（两个一位数加/减/乘）"}]},{"key":"captcha_timeout","label":"验证超时（秒）","type":"number","description":"0 = 不限时","min":0,"max":86400,"default":30},{"key":"captcha_max_tries","label":"最大尝试次数","type":"number","description":"0 = 不限次数","min":0,"max":100,"default":3},{"key":"captcha_prompt","label":"自定义验证提示","type":"textarea","description":"留空恢复默认；{question} 为题目/表情验证提示占位符"},{"key":"section_actions","label":"处置层","type":"section","description":"验证失败动作五开关独立配置；通过动作与黑名单列表"},{"key":"fail_block","label":"失败动作：屏蔽","type":"boolean","description":"验证失败/超时后屏蔽用户"},{"key":"fail_report","label":"失败动作：举报","type":"boolean","description":"举报陌生人骚扰诈骗（固定顺序：举报→拉黑→删对话）"},{"key":"fail_delete","label":"失败动作：删除对话","type":"boolean","description":"双方删除全部消息并完全删除对话框"},{"key":"fail_mute","label":"失败动作：永久静音","type":"boolean","description":"默认已静音，此开关为额外确认执行"},{"key":"fail_archive","label":"失败动作：归档","type":"boolean","description":"默认已归档，此开关为额外确认执行"},{"key":"pass_unmute","label":"通过动作：取消静音","type":"boolean","description":"验证通过后取消静音"},{"key":"pass_unarchive","label":"通过动作：取消归档","type":"boolean","description":"验证通过后取消归档"},{"key":"pass_wl","label":"通过动作：加入白名单","type":"boolean","description":"验证通过后加入白名单，下次免验证"},{"key":"blacklist_users","label":"黑名单列表","type":"user-list","description":"被拦截/拉黑用户（bot 账号标注 bot 并保留拉黑）：头像 / 昵称 / 用户名 / ID / 时间 / 原因；无头像显示 Musegram 图标；点刷新实时拉取 Telegram 被屏蔽用户列表与本地合并核对（标注已屏蔽/实际未屏蔽/已注销，Telegram 已屏蔽但本地无记录的合并显示）并强制检测头像，点 × 移除并解除拉黑，一键清空同口径批量执行；解除黑名单的 bot 自动获 24 小时主动豁免并静音归档（回复不被再次拦截形成循环），人类账号仍按原验证逻辑；刷新发现外部已解除屏蔽的 bot 同样豁免静音归档"}]"#),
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
    use std::collections::{HashMap, HashSet};
    #[test]
    fn group_registry_integrity() {
        let ps = plugins();
        assert_eq!(ps.len(), 15);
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
    /// 全量冒烟：86 插件、命令/别名全局不重复、find_command 命中属主、help 非空。
    /// 真机项（需 Telegram 登录态/网络/ffmpeg 等）不在此覆盖，见交付报告清单。
    #[test]
    fn full_registry_86_smoke() {
        let reg = crate::plugins::registry();
        assert_eq!(reg.plugins.len(), 86, "names: {:?}", reg.names());
        let mut names = HashSet::new();
        let mut owner: HashMap<&str, &str> = HashMap::new();
        for p in &reg.plugins {
            assert!(names.insert(p.name()), "dup plugin {}", p.name());
            assert!(!p.help().trim().is_empty(), "{} help empty", p.name());
            for c in p.commands() {
                assert!(owner.insert(c, p.name()).is_none(), "cmd {c} claimed by {} and {}", owner[c], p.name());
            }
            if let Some(a) = p.alias() {
                assert!(owner.insert(a, p.name()).is_none(), "alias {a} dup");
            }
        }
        assert!(owner.len() >= 100, "command count suspiciously low: {}", owner.len());
        for (cmd, who) in &owner {
            let found = reg.find_command(cmd).unwrap_or_else(|| panic!("find_command({cmd}) none"));
            assert_eq!(found.name(), *who, "cmd {cmd} routed to {} want {who}", found.name());
        }
        // 名字兜底已收紧：只有 commands 为空的插件以插件名为命令；
        // .reload 等设计外名字不得命中（只留 .restart）
        for p in &reg.plugins {
            if p.commands().is_empty() {
                assert!(reg.find_command(p.name()).is_some(), "plugin {} not findable by name", p.name());
            }
        }
        assert!(reg.find_command("reload").is_none());
        assert_eq!(reg.find_command("restart").unwrap().name(), "reload");
    }
    #[test]
    fn panel_schemas_valid() {
        let known = ["string", "textarea", "password", "number", "boolean", "select",
            "status", "section", "action", "tag-list", "user-list", "json", "provider-list", "prompt-map"];
        assert_eq!(PANEL_SCHEMAS.len(), 8);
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
        // pmcaptcha 39 字段含 K.* 常量键解析结果
        let (_, pm) = panel_schema("pmcaptcha").unwrap();
        assert!(pm.iter().any(|f| f["key"] == "plugin_enabled"));
        assert!(pm.iter().any(|f| f["key"] == "intercept_policy"));
    }

    #[test]
    fn pmcaptcha_antiburst_exempts_whitelist_and_verified() {
        let d = json!({
            "whitelist_user_ids": [111],
            "verified_users": [{"id": 222, "name": "v"}],
        });
        assert!(d_antiburst_exempt(&d, 111));
        assert!(d_antiburst_exempt(&d, 222));
        assert!(!d_antiburst_exempt(&d, 333));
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
        assert_eq!(trunc_plain("abcdef", 3), "abc");
    }
}
