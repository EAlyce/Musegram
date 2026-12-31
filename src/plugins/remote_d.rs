//! 远程插件第 6 组（14 个）：qr/rate/sendat/shift/soutu/speedtest/ssh/
//! sticker/sticker_to_pic/sub/sunremove/trace/warp/weather。
//! 语义对齐 musegram-current/plugins-available/<名>.ts：命令名/别名/子命令/
//! 数据文件路径与原版一致。已知核心缺口（trait 无对应接口，代码内如实报错
//! 或降级）：panel adapter UI、编辑消息事件（核心只分发 NewMessage）、
//! shift 旧 SQLite 库迁移见 crate::migrate（启动自动迁移 + .shift migrate）。

use crate::plugin::{Cmd, Ctx, Plugin};
use async_trait::async_trait;
use base64::Engine;
use grammers_client::media::{Attribute, Media};
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::tl::{self, enums, functions, types};
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------- helpers

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
fn now_s() -> i64 { now_ms() / 1000 }
fn fmt_cn(ts_s: i64) -> String {
    chrono::DateTime::from_timestamp(ts_s, 0)
        .map(|d| d.with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .format("%Y/%m/%d %H:%M:%S").to_string())
        .unwrap_or_default()
}
fn esc(s: &str) -> String { s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }
fn unesc(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
        .replace("&#39;", "'").replace("&amp;", "&")
}
fn utf16_len(s: &str) -> i32 { s.encode_utf16().count() as i32 }

/// 极简 HTML -> (纯文本, entities)：b/i/u/s/code/pre/blockquote/a href/br。
/// grammers html feature 未开启，故自备（与 builtin_core 同款）。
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
    InputMessage::new().text(text).fmt_entities(entities)
}
/// 原版多为 edit 命令消息；编辑失败（转发命令等）降级回复。
async fn ed(msg: &Message, html: &str) {
    if msg.edit(html_msg(html)).await.is_err() {
        let _ = msg.reply(html_msg(html)).await;
    }
}
async fn ed_text(msg: &Message, text: &str) {
    if msg.edit(text.to_string()).await.is_err() {
        let _ = msg.reply(text.to_string()).await;
    }
}

async fn run_cmd(prog: &str, args: &[&str], timeout: Duration)
    -> anyhow::Result<(i32, String, String)>
{
    let out = tokio::time::timeout(timeout,
        tokio::process::Command::new(prog).args(args).output()).await
        .map_err(|_| anyhow::anyhow!("{prog} 执行超时"))??;
    Ok((out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string()))
}
async fn run_cmd_stdin(prog: &str, args: &[&str], stdin: &[u8], timeout: Duration)
    -> anyhow::Result<(i32, String, String)>
{
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(prog).args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(stdin).await;
        let _ = si.shutdown().await;
    }
    let out = tokio::time::timeout(timeout, child.wait_with_output()).await
        .map_err(|_| anyhow::anyhow!("{prog} 执行超时"))??;
    Ok((out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string()))
}
async fn bash(script: &str, timeout: Duration) -> anyhow::Result<(i32, String, String)> {
    run_cmd("bash", &["-c", script], timeout).await
}
fn which(prog: &str) -> bool {
    if prog.contains('/') { return Path::new(prog).exists(); }
    std::env::var_os("PATH").map(|p| std::env::split_paths(&p)
        .any(|d| d.join(prog).is_file())).unwrap_or(false)
}
fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status").map(|s| s.lines()
        .any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(1) == Some("0")))
        .unwrap_or(false)
}
fn tmp_dir(ctx: &Ctx, name: &str) -> PathBuf {
    let d = ctx.root.join("temp").join(name);
    let _ = std::fs::create_dir_all(&d);
    d
}
fn rand_hex(n: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..n).map(|_| format!("{:x}", rng.gen_range(0..16u8))).collect()
}

// ---- peer / chat id ----

/// teleproto chatId 格式：user 正数、chat 负数、channel -100 前缀（= Bot API dialog id）
fn chat_id(msg: &Message) -> i64 {
    msg.peer_id().bot_api_dialog_id().unwrap_or_else(|| msg.peer_id().bare_id_unchecked())
}
fn saved_ref() -> PeerRef { PeerId::self_user().to_ambient_ref() }
async fn msg_peer_ref(msg: &Message) -> PeerRef {
    match msg.peer_ref().await {
        Ok(Some(r)) => r,
        _ => msg.peer_id().to_ambient_ref(),
    }
}
fn ref_cache() -> &'static Mutex<HashMap<i64, PeerRef>> {
    static C: OnceLock<Mutex<HashMap<i64, PeerRef>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}
/// marked chatId -> PeerRef：先缓存，再 iter_dialogs 找 access_hash，最后 ambient。
async fn ref_from_marked(ctx: &Ctx, id: i64) -> Option<PeerRef> {
    if id == ctx.me_id { return Some(saved_ref()); }
    if let Some(r) = ref_cache().lock().unwrap().get(&id) { return Some(*r); }
    let pid = PeerId::from_bot_api_dialog_id(id)?;
    let mut iter = ctx.client.iter_dialogs();
    while let Ok(Some(d)) = iter.next().await {
        if d.peer_id() == pid {
            let r = d.peer_ref();
            ref_cache().lock().unwrap().insert(id, r);
            return Some(r);
        }
    }
    Some(pid.to_ambient_ref())
}
fn normalize_chat_id(n: i64) -> i64 {
    // 原版 normalizeChatId：裸 ID > 1e9 按频道处理
    if n > 1_000_000_000 { -1_000_000_000_000 - n } else { n }
}
struct Target { id: i64, peer: PeerRef, display: String }
/// 解析 me/here/@用户名/对话ID/邀请链接（已加入才可解析邀请链接）
async fn resolve_target(ctx: &Ctx, s: &str, msg: &Message) -> anyhow::Result<Target> {
    let t = s.trim();
    if t == "me" || t.eq_ignore_ascii_case("self") || t == "收藏夹" || t.eq_ignore_ascii_case("saved") {
        return Ok(Target { id: ctx.me_id, peer: saved_ref(), display: "收藏夹".into() });
    }
    if t.eq_ignore_ascii_case("here") {
        return Ok(Target { id: chat_id(msg), peer: msg_peer_ref(msg).await,
                           display: msg.peer().and_then(|p| p.name()).unwrap_or("当前对话").to_string() });
    }
    if let Some(hash) = invite_hash(t) {
        let res = ctx.client.invoke(&functions::messages::CheckChatInvite { hash }).await
            .map_err(|e| anyhow::anyhow!("邀请链接解析失败: {e}"))?;
        return match res {
            enums::ChatInvite::Already(a) => {
                let (id, peer, display) = chat_enum_target(&a.chat);
                Ok(Target { id, peer, display })
            }
            _ => Err(anyhow::anyhow!("该邀请链接对应的对话尚未加入，无法解析")),
        };
    }
    if let Ok(n) = t.parse::<i64>() {
        let id = normalize_chat_id(n);
        let peer = ref_from_marked(ctx, id).await
            .ok_or_else(|| anyhow::anyhow!("无效的对话 ID: {t}"))?;
        return Ok(Target { id, peer, display: id.to_string() });
    }
    let name = t.trim_start_matches('@');
    match ctx.client.resolve_username(name).await? {
        Some(peer) => {
            let id = peer.id().bot_api_dialog_id().unwrap_or_else(|| peer.id().bare_id_unchecked());
            let display = peer.name().map(|n| n.to_string()).unwrap_or_else(|| format!("@{name}"));
            let r = peer.to_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?.ok_or_else(|| anyhow::anyhow!("无法获取 @{name} 的 peer ref"))?;
            ref_cache().lock().unwrap().insert(id, r);
            Ok(Target { id, peer: r, display })
        }
        None => Err(anyhow::anyhow!("无法解析目标: {t}")),
    }
}
fn invite_hash(t: &str) -> Option<String> {
    for pat in ["t.me/+", "telegram.me/+", "t.me/joinchat/", "telegram.me/joinchat/"] {
        if let Some(i) = t.find(pat) {
            let h: String = t[i + pat.len()..].chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            if !h.is_empty() { return Some(h); }
        }
    }
    None
}
fn chat_enum_target(chat: &enums::Chat) -> (i64, PeerRef, String) {
    match chat {
        enums::Chat::Channel(c) => {
            let pid = PeerId::channel_unchecked(c.id);
            let auth = c.access_hash.map(PeerAuth::from_hash).unwrap_or_default();
            (pid.bot_api_dialog_id().unwrap_or(0), PeerRef { id: pid, auth }, c.title.clone())
        }
        enums::Chat::Chat(c) => {
            let pid = PeerId::chat_unchecked(c.id);
            (pid.bot_api_dialog_id().unwrap_or(0), pid.to_ambient_ref(), c.title.clone())
        }
        enums::Chat::ChannelForbidden(c) => {
            let pid = PeerId::channel_unchecked(c.id);
            let auth = PeerAuth::from_hash(c.access_hash);
            (pid.bot_api_dialog_id().unwrap_or(0), PeerRef { id: pid, auth }, c.title.clone())
        }
        enums::Chat::Forbidden(c) => {
            let pid = PeerId::chat_unchecked(c.id);
            (pid.bot_api_dialog_id().unwrap_or(0), pid.to_ambient_ref(), c.title.clone())
        }
        _ => (0, saved_ref(), String::new()),
    }
}

// ---- raw message / media ----

fn raw_msg(msg: &Message) -> Option<&types::Message> {
    match &msg.raw { enums::Message::Message(m) => Some(m), _ => None }
}
fn doc_of(msg: &Message) -> Option<&types::Document> {
    match raw_msg(msg).and_then(|m| m.media.as_ref()) {
        Some(enums::MessageMedia::Document(d)) => match &d.document {
            Some(enums::Document::Document(doc)) => Some(doc),
            _ => None,
        },
        _ => None,
    }
}
fn doc_filename(doc: &types::Document) -> Option<String> {
    doc.attributes.iter().find_map(|a| match a {
        enums::DocumentAttribute::Filename(f) => Some(f.file_name.clone()),
        _ => None,
    })
}
fn doc_sticker_alt(doc: &types::Document) -> Option<String> {
    doc.attributes.iter().find_map(|a| match a {
        enums::DocumentAttribute::Sticker(s) => Some(s.alt.clone()),
        _ => None,
    })
}
fn doc_has(doc: &types::Document, kind: &str) -> bool {
    doc.attributes.iter().any(|a| match (kind, a) {
        ("sticker", enums::DocumentAttribute::Sticker(_)) => true,
        ("animated", enums::DocumentAttribute::Animated) => true,
        ("video", enums::DocumentAttribute::Video(_)) => true,
        ("audio", enums::DocumentAttribute::Audio(x)) => !x.voice,
        ("voice", enums::DocumentAttribute::Audio(x)) => x.voice,
        _ => false,
    })
}
/// shift 实时转发分类（原版 getMediaType 顺序 photo→document→video→…，
/// document 泛化会吞掉 video/sticker 等，复刻原顺序）
fn media_kind_shift(msg: &Message) -> &'static str {
    match raw_msg(msg).and_then(|m| m.media.as_ref()) {
        None | Some(enums::MessageMedia::WebPage(_)) | Some(enums::MessageMedia::Empty) => "text",
        Some(enums::MessageMedia::Photo(_)) => "photo",
        Some(enums::MessageMedia::Document(_)) => {
            let Some(doc) = doc_of(msg) else { return "document" };
            if doc_has(doc, "video") { "video" }
            else if doc_has(doc, "sticker") { "sticker" }
            else if doc_has(doc, "animated") { "animation" }
            else if doc_has(doc, "voice") { "voice" }
            else if doc_has(doc, "audio") { "audio" }
            else { "document" }
        }
        _ => "text",
    }
}
/// 定向备份分类（原版优先级 sticker→animation→voice→audio→video→photo→document→text）
fn media_kind_backup(msg: &Message) -> &'static str {
    match raw_msg(msg).and_then(|m| m.media.as_ref()) {
        None | Some(enums::MessageMedia::WebPage(_)) | Some(enums::MessageMedia::Empty) => "text",
        Some(enums::MessageMedia::Photo(_)) => "photo",
        Some(enums::MessageMedia::Document(_)) => {
            let Some(doc) = doc_of(msg) else { return "document" };
            if doc_has(doc, "sticker") { "sticker" }
            else if doc_has(doc, "animated") { "animation" }
            else if doc_has(doc, "voice") { "voice" }
            else if doc_has(doc, "audio") { "audio" }
            else if doc_has(doc, "video") { "video" }
            else { "document" }
        }
        _ => "text",
    }
}
async fn replied(msg: &Message) -> Option<Message> {
    msg.get_reply().await.ok().flatten()
}
async fn send_doc_to(ctx: &Ctx, peer: PeerRef, path: &Path, caption_html: &str)
    -> anyhow::Result<Message>
{
    let uploaded = ctx.client.upload_file(path).await?;
    let (text, entities) = html_parse(caption_html);
    Ok(ctx.client.send_message(peer,
        InputMessage::new().text(text).fmt_entities(entities).document(uploaded)).await?)
}
async fn send_photo_to(ctx: &Ctx, peer: PeerRef, path: &Path, caption_html: &str)
    -> anyhow::Result<Message>
{
    let uploaded = ctx.client.upload_file(path).await?;
    let (text, entities) = html_parse(caption_html);
    Ok(ctx.client.send_message(peer,
        InputMessage::new().text(text).fmt_entities(entities).photo(uploaded)).await?)
}
fn flood_wait_secs(e: &str) -> Option<u64> {
    // InvocationError 文案含 FLOOD_WAIT_<n> 或 "Flood wait of <n>"
    for pat in ["FLOOD_WAIT_", "FLOOD_WAIT "] {
        if let Some(i) = e.find(pat) {
            let n: String = e[i + pat.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(v) = n.parse() { return Some(v); }
        }
    }
    None
}

macro_rules! plugin_struct {
    ($name:ident, $pname:literal, $desc:literal, $cmds:expr, $handler:ident) => {
        struct $name;
        #[async_trait]
        impl Plugin for $name {
            fn name(&self) -> &'static str { $pname }
            fn desc(&self) -> &'static str { $desc }
            fn commands(&self) -> &'static [&'static str] { $cmds }
            fn help(&self) -> String { format!(".{} {}", $pname, $desc) }
            async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
                $handler(ctx, cmd).await
            }
        }
    };
}

// ---------------------------------------------------------------- qr

const QR_HELP: &str = "<b>二维码工具</b>\n\n<code>.qr &lt;文本&gt;</code> 生成二维码\n回复文本消息 <code>.qr</code> 编码该文本\n回复图片/贴纸 <code>.qr</code> 解码二维码\n\n依赖系统命令 qrencode 与 zbarimg（zbar-tools），缺失时请自行安装：\n<code>apt install qrencode zbar-tools</code>";

async fn qr_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    let reply = replied(msg).await;
    // 优先编码文本（即使同时回复图片也不解码）；qr help 把 help 本身编码
    let encode_text: Option<String> = if !args.is_empty() {
        Some(args.to_string())
    } else if let Some(r) = &reply {
        let t = r.text().trim();
        if !t.is_empty() && doc_of(r).is_none()
            && !matches!(r.media(), Some(Media::Photo(_))) {
            Some(t.to_string())
        } else { None }
    } else { None };

    if let Some(text) = encode_text {
        if text.len() > 2000 {
            ed(msg, "❌ 文本过长（上限 2000 字节）").await;
            return Ok(());
        }
        if !which("qrencode") {
            ed(msg, "❌ 未安装 qrencode\n\n请安装后重试：<code>apt install qrencode</code>（macOS: <code>brew install qrencode</code>）").await;
            return Ok(());
        }
        ed(msg, "⏳ 正在生成二维码...").await;
        let dir = tmp_dir(ctx, "qr");
        let out = dir.join(format!("qr_{}.png", now_ms()));
        let out_s = out.to_string_lossy().to_string();
        // 文本走 stdin 防选项注入
        let res = run_cmd_stdin("qrencode", &["-o", &out_s, "-s", "6", "-m", "2"],
            text.as_bytes(), Duration::from_secs(15)).await;
        match res {
            Ok((0, _, _)) if out.exists() => {
                let peer = msg_peer_ref(msg).await;
                let sent = send_photo_to(ctx, peer, &out, "✅ 二维码生成完成").await;
                let _ = std::fs::remove_file(&out);
                match sent {
                    Ok(_) => { let _ = msg.delete().await; }
                    Err(e) => ed(msg, &format!("❌ 发送失败: {}", esc(&e.to_string()))).await,
                }
            }
            Ok((_, _, err)) => ed(msg, &format!("❌ 生成失败: {}", esc(err.trim()))).await,
            Err(e) => ed(msg, &format!("❌ 生成失败: {}", esc(&e.to_string()))).await,
        }
        return Ok(());
    }

    // 解码：回复图片/贴纸/图片文件，或命令消息本身带媒体
    let target: Option<Message> = match &reply {
        Some(r) if r.media().is_some() => Some(r.clone()),
        _ if msg.media().is_some() => Some(msg.clone()),
        _ => None,
    };
    let Some(target) = target else {
        ed(msg, QR_HELP).await;
        return Ok(());
    };
    if !which("zbarimg") {
        ed(msg, "❌ 未安装 zbarimg\n\n请安装后重试：<code>apt install zbar-tools</code>（macOS: <code>brew install zbar</code>）").await;
        return Ok(());
    }
    if let Some(doc) = doc_of(&target) {
        if doc.size > 20 * 1024 * 1024 {
            ed(msg, "❌ 图片过大（上限 20MB）").await;
            return Ok(());
        }
    }
    ed(msg, "⏳ 正在解码二维码...").await;
    let dir = tmp_dir(ctx, "qr");
    let file = dir.join(format!("decode_{}.img", now_ms()));
    let dl = target.download_media(&file).await;
    if !matches!(dl, Ok(true)) || !file.exists() {
        ed(msg, "❌ 下载图片失败").await;
        return Ok(());
    }
    let file_s = file.to_string_lossy().to_string();
    let res = tokio::time::timeout(Duration::from_secs(15),
        tokio::process::Command::new("zbarimg").arg("--").arg(&file_s)
            .env("LC_ALL", "C.UTF-8").env("LANG", "C.UTF-8").output()).await;
    let _ = std::fs::remove_file(&file);
    let out = match res {
        Ok(Ok(o)) => o,
        _ => { ed(msg, "❌ 解码失败（zbarimg 执行异常或超时）").await; return Ok(()); }
    };
    // exit 4 = no symbols
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let mut results: Vec<String> = stdout.lines()
        .filter_map(|l| l.strip_prefix("QR-Code:").map(|s| fix_mojibake(s.trim())))
        .filter(|s| !s.is_empty()).take(20).collect();
    results.dedup();
    if results.is_empty() {
        ed(msg, "❌ 未识别到二维码").await;
    } else {
        let body = results.iter().enumerate()
            .map(|(i, r)| format!("{}. <code>{}</code>", i + 1, esc(r)))
            .collect::<Vec<_>>().join("\n");
        ed(msg, &format!("✅ 解码结果（{} 条）\n\n{}", results.len(), body)).await;
    }
    Ok(())
}
fn fix_mojibake(s: &str) -> String {
    // zbarimg 偶发 latin1 双重编码：把码位 <=255 的字符按字节重组再按 UTF-8 解
    if s.chars().all(|c| (c as u32) <= 255) && s.chars().any(|c| (c as u32) >= 128) {
        let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
        if let Ok(fixed) = String::from_utf8(bytes) {
            if fixed.chars().any(|c| (c as u32) > 255) { return fixed; }
        }
    }
    s.to_string()
}
plugin_struct!(QrPlugin, "qr", "二维码生成与解码", &["qr"], qr_cmd);

// ---------------------------------------------------------------- weather

const WEATHER_HELP: &str = "<b>天气查询</b>\n\n<code>.weather &lt;地点&gt;</code> 查询天气\n可带国家消歧，如 <code>.weather Beijing China</code>\n数据来源：Open-Meteo";

fn weather_desc(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("☀️", "晴"), 1 => ("🌤️", "大部晴朗"), 2 => ("⛅", "多云"), 3 => ("☁️", "阴"),
        45 | 48 => ("🌫️", "雾"), 51 => ("🌦️", "毛毛雨（轻）"), 53 => ("🌦️", "毛毛雨（中）"),
        55 => ("🌦️", "毛毛雨（密）"), 56 | 57 => ("🌧️", "冻毛毛雨"),
        61 => ("🌧️", "小雨"), 63 => ("🌧️", "中雨"), 65 => ("🌧️", "大雨"),
        66 | 67 => ("🌧️", "冻雨"), 71 => ("🌨️", "小雪"), 73 => ("🌨️", "中雪"),
        75 => ("❄️", "大雪"), 77 => ("🌨️", "雪粒"),
        80 => ("🌦️", "阵雨（轻）"), 81 => ("🌦️", "阵雨（中）"), 82 => ("⛈️", "暴雨"),
        85 | 86 => ("🌨️", "阵雪"), 95 => ("⛈️", "雷暴"),
        96 | 99 => ("⛈️", "雷暴伴冰雹"),
        _ => ("🌡️", "未知"),
    }
}
fn wind_dir(deg: f64) -> &'static str {
    const DIRS: [&str; 16] = ["北", "北东北", "东北", "东东北", "东", "东东南", "东南", "南东南",
        "南", "南西南", "西南", "西西南", "西", "西西北", "西北", "北西北"];
    DIRS[(((deg % 360.0) + 360.0) / 22.5).round() as usize % 16]
}
fn city_map(s: &str) -> &str {
    match s {
        "北京" => "Beijing", "上海" => "Shanghai", "广州" => "Guangzhou", "深圳" => "Shenzhen",
        "天津" => "Tianjin", "重庆" => "Chongqing", "成都" => "Chengdu", "武汉" => "Wuhan",
        "西安" => "Xi'an", "南京" => "Nanjing", "杭州" => "Hangzhou", "长沙" => "Changsha",
        "郑州" => "Zhengzhou", "沈阳" => "Shenyang", "青岛" => "Qingdao", "大连" => "Dalian",
        "厦门" => "Xiamen", "昆明" => "Kunming", "哈尔滨" => "Harbin", "济南" => "Jinan",
        "福州" => "Fuzhou", "合肥" => "Hefei", "石家庄" => "Shijiazhuang", "南宁" => "Nanning",
        "柳州" => "Liuzhou", "桂林" => "Guilin", "香港" => "Hong Kong", "台北" => "Taipei",
        "澳门" => "Macau", "东京" => "Tokyo", "首尔" => "Seoul", "新加坡" => "Singapore",
        "曼谷" => "Bangkok", "伦敦" => "London", "巴黎" => "Paris", "柏林" => "Berlin",
        "莫斯科" => "Moscow", "纽约" => "New York", "洛杉矶" => "Los Angeles",
        "旧金山" => "San Francisco", "悉尼" => "Sydney", "多伦多" => "Toronto",
        _ => s,
    }
}
fn jf(v: &Value, k: &str) -> f64 { v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0) }
fn js<'a>(v: &'a Value, k: &str) -> &'a str { v.get(k).and_then(|x| x.as_str()).unwrap_or("") }

async fn weather_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    if args.is_empty() {
        ed(msg, &format!("❌ 请提供地点\n\n{WEATHER_HELP}")).await;
        return Ok(());
    }
    if args == "help" || args == "h" {
        ed(msg, WEATHER_HELP).await;
        return Ok(());
    }
    ed(msg, "⏳ 正在查询天气...").await;
    let query = city_map(args);
    let geo_url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=10&language=zh&format=json",
        urlencoding::encode(query));
    let geo: Value = match tokio::time::timeout(Duration::from_secs(10),
        ctx.http.get(&geo_url).send()).await {
        Ok(Ok(r)) => r.json().await.unwrap_or(Value::Null),
        Ok(Err(e)) => { ed(msg, &format!("❌ 查询失败: {}", esc(&e.to_string()))).await; return Ok(()); }
        Err(_) => { ed(msg, "❌ 查询超时，请稍后重试").await; return Ok(()); }
    };
    let results = geo.get("results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let Some(place) = results.first() else {
        ed(msg, &format!("❌ 未找到地点：{}", esc(args))).await;
        return Ok(());
    };
    let (lat, lon) = (jf(place, "latitude"), jf(place, "longitude"));
    let fc_url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}\
         &current=temperature_2m,relative_humidity_2m,apparent_temperature,is_day,precipitation,rain,showers,snowfall,weather_code,cloud_cover,pressure_msl,wind_speed_10m,wind_direction_10m,wind_gusts_10m\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset,precipitation_sum\
         &timezone=auto&forecast_days=1");
    let fc: Value = match tokio::time::timeout(Duration::from_secs(10),
        ctx.http.get(&fc_url).send()).await {
        Ok(Ok(r)) => r.json().await.unwrap_or(Value::Null),
        Ok(Err(e)) => { ed(msg, &format!("❌ 查询失败: {}", esc(&e.to_string()))).await; return Ok(()); }
        Err(_) => { ed(msg, "❌ 查询超时，请稍后重试").await; return Ok(()); }
    };
    let cur = fc.get("current").cloned().unwrap_or(Value::Null);
    let daily = fc.get("daily").cloned().unwrap_or(Value::Null);
    let d0 = |k: &str| daily.get(k).and_then(|v| v.as_array())
        .and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
    let code = jf(&cur, "weather_code") as i64;
    let (icon, desc) = weather_desc(code);
    let name = js(place, "name");
    let country = js(place, "country");
    let admin = js(place, "admin1");
    let temp = jf(&cur, "temperature_2m");
    let wind = jf(&cur, "wind_speed_10m");
    let precip = jf(&cur, "precipitation");
    let mut warns: Vec<String> = Vec::new();
    if temp > 35.0 { warns.push("🔥 高温预警".into()); }
    if temp < -10.0 { warns.push("🥶 低温预警".into()); }
    if wind > 40.0 { warns.push("💨 大风预警".into()); }
    if precip > 10.0 { warns.push("🌧️ 强降水预警".into()); }
    if matches!(code, 95 | 96 | 99) { warns.push("⛈️ 雷暴预警".into()); }
    if matches!(code, 71 | 73 | 75 | 77 | 85 | 86) { warns.push("❄️ 降雪提示".into()); }
    if matches!(code, 45 | 48) { warns.push("🌫️ 大雾提示".into()); }
    let sunrise = d0("sunrise").as_str().unwrap_or("").split('T').nth(1).unwrap_or("").to_string();
    let sunset = d0("sunset").as_str().unwrap_or("").split('T').nth(1).unwrap_or("").to_string();
    let mut out = format!(
        "{icon} <b>{} 天气</b>{}\n\n{}\n🌡️ 温度：{:.1}°C（体感 {:.1}°C）\n📈 今日：{:.1}°C ~ {:.1}°C\n💧 湿度：{:.0}%\n💨 风：{}风 {:.1} km/h（阵风 {:.1} km/h）\n☁️ 云量：{:.0}%\n🧭 气压：{:.0} hPa\n🌧️ 降水：{:.1} mm（降雨 {:.1} / 降雪 {:.1}）\n🌅 日出 {} · 🌇 日落 {}",
        esc(name),
        if country.is_empty() { String::new() } else { format!("（{}{}）", esc(admin), esc(country)) },
        desc, temp, jf(&cur, "apparent_temperature"),
        d0("temperature_2m_min").as_f64().unwrap_or(0.0),
        d0("temperature_2m_max").as_f64().unwrap_or(0.0),
        jf(&cur, "relative_humidity_2m"),
        wind_dir(jf(&cur, "wind_direction_10m")), wind, jf(&cur, "wind_gusts_10m"),
        jf(&cur, "cloud_cover"), jf(&cur, "pressure_msl"),
        precip, jf(&cur, "rain"), jf(&cur, "snowfall"), sunrise, sunset);
    if !warns.is_empty() {
        out += &format!("\n\n⚠️ {}", warns.join(" · "));
    }
    if results.len() > 1 {
        let others: Vec<String> = results.iter().skip(1).take(4)
            .map(|p| format!("{}（{}）", js(p, "name"), js(p, "country"))).collect();
        out += &format!("\n\n同名地点：{}；可用 <code>.weather {} {}</code> 消歧",
            esc(&others.join("、")), esc(name), esc(country));
    }
    out += "\n\n数据来源：Open-Meteo";
    ed(msg, &out).await;
    Ok(())
}
plugin_struct!(WeatherPlugin, "weather", "天气查询（Open-Meteo）", &["weather"], weather_cmd);

// ---------------------------------------------------------------- rate

const RATE_HELP: &str = "<b>汇率查询</b>\n\n<code>.rate [数量] &lt;源货币&gt; [目标货币] [数量]</code>\n例：<code>.rate USD CNY</code>、<code>.rate 100 rm rmb</code>、<code>.rate BTC</code>\n只给源货币时目标默认 USD；数量可在任意位置，默认 1。\n支持法币与主流加密货币，别名如 rm=MYR、rmb/yuan=CNY。";

const FIAT_CODES: &str = "USD EUR GBP JPY CNY HKD AUD CAD CHF NZD SGD SEK NOK DKK PLN CZK HUF ILS AED SAR QAR KWD BHD OMR INR PKR BDT LKR NPR THB VND IDR MYR PHP KRW TWD RUB UAH TRY ZAR EGP NGN KES GHS MAD TND DZD IQD IRR AFN MMK KHR LAK BND MOP XAF XOF XPF CUP DOP GTQ HNL NIO CRC PAB JMD TTD BBD BSD BZD AWG ANG SRD GYD FJD PGK SBD TOP VUV WST ISK HRK RSD BGN RON MDL MKD ALL BAM GEL AMD AZN BYN KZT KGS TJS TMT UZS MNT LBP JOD SYP YER LYD SDG SSP ERN ETB DJF SOS UGX TZS RWF BIF MGA MUR SCR KMF CVE STN AOA MZN ZMW BWP NAD SZL LSL MWK GMD GNF LRD SLL MRU CDF ZWL ARS BRL CLP COP MXN PEN UYU PYG BOB VES";
const CRYPTO_CODES: &str = "BTC ETH BNB SOL XRP ADA DOGE TRX TON DOT MATIC LTC SHIB AVAX LINK XLM BCH ATOM UNI ETC FIL APT ARB OP NEAR INJ SUI SEI TIA USDT USDC BUSD DAI WBTC PEPE WIF BONK FLOKI ORDI SATS";
fn currency_alias(s: &str) -> String {
    match s.to_lowercase().as_str() {
        "rm" => "MYR", "rmb" | "yuan" | "cnh" => "CNY", "nt" | "ntd" => "TWD",
        "hk" => "HKD", "bitcoin" => "BTC", "ethereum" => "ETH", "solana" => "SOL",
        "dogecoin" => "DOGE", "cardano" => "ADA", "ripple" => "XRP",
        "litecoin" => "LTC", "polkadot" => "DOT", "tron" => "TRX",
        "cub" => "CUP", "tmm" => "TMT", "cvs" => "CVE", "zwd" => "ZWL",
        "std" => "STN", "gqe" => "XAF",
        other => return other.to_uppercase(),
    }.to_string()
}
fn is_fiat(c: &str) -> bool { FIAT_CODES.split_whitespace().any(|x| x == c) }
fn is_crypto(c: &str) -> bool { CRYPTO_CODES.split_whitespace().any(|x| x == c) }

fn rate_cache() -> &'static Mutex<HashMap<String, (i64, HashMap<String, f64>)>> {
    static C: OnceLock<Mutex<HashMap<String, (i64, HashMap<String, f64>)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}
/// 法币汇率表（以 base 为 1），多源回退，5 分钟缓存。key 大写。
async fn fiat_rates(ctx: &Ctx, base: &str) -> Option<HashMap<String, f64>> {
    if let Some((at, m)) = rate_cache().lock().unwrap().get(base) {
        if now_ms() - at < 5 * 60 * 1000 { return Some(m.clone()); }
    }
    let urls = [
        format!("https://open.er-api.com/v6/latest/{base}"),
        format!("https://api.frankfurter.app/latest?from={base}"),
        format!("https://cdn.jsdelivr.net/npm/@fawazahmed0/currency-api@latest/v1/currencies/{}.json",
            base.to_lowercase()),
        format!("https://api.exchangerate.host/latest?base={base}"),
    ];
    for url in urls {
        let Ok(resp) = ctx.http.get(&url).send().await else { continue };
        let Ok(v) = resp.json::<Value>().await else { continue };
        let table = v.get("rates").cloned()
            .or_else(|| v.get(base.to_lowercase()).cloned());
        let Some(table) = table else { continue };
        let Some(obj) = table.as_object() else { continue };
        let mut m: HashMap<String, f64> = HashMap::new();
        for (k, val) in obj {
            if let Some(n) = val.as_f64() { m.insert(k.to_uppercase(), n); }
        }
        if m.len() > 10 {
            m.insert(base.to_string(), 1.0);
            rate_cache().lock().unwrap().insert(base.to_string(), (now_ms(), m.clone()));
            return Some(m);
        }
    }
    None
}
async fn binance_price(ctx: &Ctx, pair: &str) -> Option<f64> {
    let url = format!("https://api.binance.com/api/v3/ticker/price?symbol={pair}");
    let v: Value = ctx.http.get(&url).send().await.ok()?.json().await.ok()?;
    v.get("price").and_then(|p| p.as_str()).and_then(|s| s.parse().ok())
}
/// 1 单位 from = ? to
async fn convert_rate(ctx: &Ctx, from: &str, to: &str) -> Option<f64> {
    if from == to { return Some(1.0); }
    let (ff, tf) = (is_fiat(from), is_fiat(to));
    if ff && tf {
        let rates = fiat_rates(ctx, from).await?;
        return rates.get(to).copied();
    }
    if !ff && !tf {
        // crypto-crypto：直连/反向，再稳定币桥
        if let Some(p) = binance_price(ctx, &format!("{from}{to}")).await { return Some(p); }
        if let Some(p) = binance_price(ctx, &format!("{to}{from}")).await {
            if p != 0.0 { return Some(1.0 / p); }
        }
        for bridge in ["USDT", "BUSD", "USDC"] {
            if let (Some(a), Some(b)) = (
                binance_price(ctx, &format!("{from}{bridge}")).await,
                binance_price(ctx, &format!("{to}{bridge}")).await,
            ) {
                if b != 0.0 { return Some(a / b); }
            }
        }
        return None;
    }
    if !ff && tf {
        // crypto-fiat：稳定币桥 + USD 法币汇率
        let mut usd_price = None;
        for bridge in ["USDT", "BUSD", "USDC"] {
            if from == bridge { usd_price = Some(1.0); break; }
            if let Some(p) = binance_price(ctx, &format!("{from}{bridge}")).await {
                usd_price = Some(p);
                break;
            }
        }
        let usd_price = usd_price?;
        if to == "USD" { return Some(usd_price); }
        let rates = fiat_rates(ctx, "USD").await?;
        return rates.get(to).map(|r| usd_price * r);
    }
    // fiat-crypto 取倒数
    convert_rate_crypto_fiat(ctx, to, from).await.map(|p| if p != 0.0 { 1.0 / p } else { 0.0 })
        .filter(|p| *p != 0.0)
}
async fn convert_rate_crypto_fiat(ctx: &Ctx, crypto: &str, fiat: &str) -> Option<f64> {
    // 与 convert_rate 的 crypto-fiat 分支相同，避免递归 async fn 装箱问题
    let mut usd_price = None;
    for bridge in ["USDT", "BUSD", "USDC"] {
        if crypto == bridge { usd_price = Some(1.0); break; }
        if let Some(p) = binance_price(ctx, &format!("{crypto}{bridge}")).await {
            usd_price = Some(p);
            break;
        }
    }
    let usd_price = usd_price?;
    if fiat == "USD" { return Some(usd_price); }
    let rates = fiat_rates(ctx, "USD").await?;
    rates.get(fiat).map(|r| usd_price * r)
}
fn fmt_price(n: f64) -> String {
    if n >= 1.0 {
        let s = format!("{n:.2}");
        let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
        let mut out = String::new();
        for (i, c) in int.chars().enumerate() {
            if i > 0 && (int.len() - i) % 3 == 0 { out.push(','); }
            out.push(c);
        }
        format!("{out}.{frac}")
    } else if n >= 0.01 { format!("{n:.4}") }
    else if n >= 0.0001 { format!("{n:.6}") }
    else { format!("{n:.4e}") }
}
async fn rate_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, RATE_HELP).await;
        return Ok(());
    }
    let mut amount = 1.0f64;
    let mut codes: Vec<String> = Vec::new();
    for tok in args.split_whitespace() {
        if let Ok(n) = tok.replace(',', "").parse::<f64>() {
            amount = n;
        } else {
            codes.push(currency_alias(tok));
        }
    }
    if codes.is_empty() || codes.len() > 2 {
        ed(msg, &format!("❌ 参数错误\n\n{RATE_HELP}")).await;
        return Ok(());
    }
    let from = codes[0].clone();
    let to = codes.get(1).cloned().unwrap_or_else(|| "USD".into());
    ed(msg, "⏳ 正在查询汇率...").await;
    match convert_rate(ctx, &from, &to).await {
        Some(rate) => {
            ed(msg, &format!(
                "💱 <b>{} → {}</b>\n\n{} {} = <b>{} {}</b>\n汇率：1 {} = {} {}\n更新时间：{}（Asia/Shanghai）",
                from, to, fmt_price(amount), from, fmt_price(amount * rate), to,
                from, fmt_price(rate), to, fmt_cn(now_s()))).await;
        }
        None => {
            ed(msg, &format!(
                "❌ 查询失败：无法获取 {} → {} 汇率\n可手动查询：https://www.google.com/search?q={}+to+{}",
                from, to, from, to)).await;
        }
    }
    Ok(())
}
plugin_struct!(RatePlugin, "rate", "汇率查询（法币/加密货币）", &["rate"], rate_cmd);

// ---------------------------------------------------------------- sendat

const SENDAT_DB: &str = "assets/sendat/tasks.json";
const SENDAT_HELP: &str = "<b>定时发送</b>\n\n<code>.sendat 时间 | 消息内容</code> 添加任务\n时间写法：<code>10 seconds</code> / <code>5 minutes</code> / <code>2 hours</code> / <code>every 30 minutes</code> / <code>every date 08:00:00</code> / <code>date 08:00:00</code>，可加 <code>3 times</code> 限定次数\n<code>.sendat list</code> 当前对话任务；<code>.sendat list all</code> 全部\n<code>.sendat rm &lt;id&gt;</code> 删除；<code>.sendat pause/resume &lt;id&gt;</code> 暂停/恢复";

fn sendat_tasks(ctx: &Ctx) -> Vec<Value> {
    ctx.store.get(SENDAT_DB).get("tasks").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}
fn sendat_save(ctx: &Ctx, tasks: Vec<Value>) {
    let _ = ctx.store.set(SENDAT_DB, json!({ "tasks": tasks }));
}
fn sendat_desc(t: &Value) -> String {
    let interval = t.get("interval").and_then(|v| v.as_bool()).unwrap_or(false);
    let cron = t.get("cron").and_then(|v| v.as_bool()).unwrap_or(false);
    let (h, m, s) = (
        t.get("hour").and_then(|v| v.as_str()).unwrap_or("0"),
        t.get("minute").and_then(|v| v.as_str()).unwrap_or("0"),
        t.get("second").and_then(|v| v.as_str()).unwrap_or("0"));
    if interval && cron {
        format!("每天 {h}:{m}:{s}")
    } else if interval {
        format!("每隔 {h} 小时 {m} 分 {s} 秒")
    } else {
        format!("单次 {h}:{m}:{s}")
    }
}
async fn sendat_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    let cid = chat_id(msg).to_string();
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, SENDAT_HELP).await;
        return Ok(());
    }
    let mut parts = args.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_lowercase();
    let rest = parts.next().unwrap_or("").trim();
    match sub.as_str() {
        "list" => {
            let all = rest.eq_ignore_ascii_case("all");
            let tasks: Vec<Value> = sendat_tasks(ctx).into_iter()
                .filter(|t| all || t.get("cid").and_then(|v| v.as_str()) == Some(cid.as_str()))
                .collect();
            if tasks.is_empty() {
                ed(msg, "📭 暂无定时任务").await;
                return Ok(());
            }
            let lines: Vec<String> = tasks.iter().map(|t| {
                let pause = t.get("pause").and_then(|v| v.as_bool()).unwrap_or(false);
                format!("{} <code>{}</code> [{}] {} · 已发 {} 次{}\n　{}",
                    if pause { "⏸️" } else { "▶️" },
                    t.get("task_id").and_then(|v| v.as_str()).unwrap_or(""),
                    t.get("cid").and_then(|v| v.as_str()).unwrap_or(""),
                    sendat_desc(t),
                    t.get("current_count").and_then(|v| v.as_i64()).unwrap_or(0),
                    match t.get("time_limit").and_then(|v| v.as_i64()).unwrap_or(-1) {
                        -1 => String::new(),
                        n => format!(" · 剩余 {n} 次"),
                    },
                    esc(t.get("msg").and_then(|v| v.as_str()).unwrap_or("")))
            }).collect();
            ed(msg, &format!("⏰ <b>定时任务（{}）</b>\n\n{}", tasks.len(), lines.join("\n"))).await;
            return Ok(());
        }
        "rm" | "delete" | "pause" | "resume" => {
            let id = rest.trim();
            let mut tasks = sendat_tasks(ctx);
            let pos = tasks.iter().position(|t|
                t.get("task_id").and_then(|v| v.as_str()) == Some(id)
                && t.get("cid").and_then(|v| v.as_str()) == Some(cid.as_str()));
            let Some(pos) = pos else {
                ed(msg, "❌ 未找到该任务（只能操作当前对话的任务）").await;
                return Ok(());
            };
            match sub.as_str() {
                "rm" | "delete" => { tasks.remove(pos); }
                "pause" => { tasks[pos]["pause"] = json!(true); }
                _ => { tasks[pos]["pause"] = json!(false); }
            }
            sendat_save(ctx, tasks);
            ed(msg, &format!("✅ 任务 <code>{}</code> 已{}",
                esc(id), match sub.as_str() { "pause" => "暂停", "resume" => "恢复", _ => "删除" })).await;
            return Ok(());
        }
        _ => {}
    }
    // 添加：时间 | 消息
    let Some((time_part, text)) = args.split_once('|') else {
        ed(msg, &format!("❌ 格式错误\n\n{SENDAT_HELP}")).await;
        return Ok(());
    };
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 4000 {
        ed(msg, "❌ 消息内容为空或超过 4000 字").await;
        return Ok(());
    }
    let toks: Vec<&str> = time_part.split_whitespace().collect();
    let mut interval = false;
    let mut cron = false;
    let mut time_limit: i64 = -1;
    let (mut hh, mut mm, mut ss) = (0i64, 0i64, 0i64);
    let mut i = 0;
    let mut ok = true;
    while i < toks.len() {
        let tok = toks[i].to_lowercase();
        if tok == "every" {
            interval = true;
            i += 1;
            continue;
        }
        if i + 1 >= toks.len() { ok = false; break; }
        let (val, unit) = (toks[i], toks[i + 1].to_lowercase());
        match unit.as_str() {
            "seconds" | "second" | "sec" | "s" => {
                ss = val.parse().unwrap_or(-1);
                if !(0..=59).contains(&ss) { ok = false; }
            }
            "minutes" | "minute" | "min" | "m" => {
                mm = val.parse().unwrap_or(-1);
                if !(0..=59).contains(&mm) { ok = false; }
            }
            "hours" | "hour" | "h" => {
                hh = val.parse().unwrap_or(-1);
                if !(0..=23).contains(&hh) { ok = false; }
            }
            "times" | "time" => {
                time_limit = val.parse().unwrap_or(-1);
                if !(1..=1000).contains(&time_limit) { ok = false; }
            }
            _ if tok == "date" => {
                // date HH:MM:SS
                let p: Vec<i64> = toks[i + 1].split(':')
                    .map(|x| x.parse().unwrap_or(-1)).collect();
                if p.len() != 3 || !(0..=23).contains(&p[0])
                    || !(0..=59).contains(&p[1]) || !(0..=59).contains(&p[2]) {
                    ok = false;
                } else {
                    (hh, mm, ss) = (p[0], p[1], p[2]);
                    cron = interval;
                }
            }
            _ => { ok = false; }
        }
        if !ok { break; }
        i += 2;
    }
    if !ok {
        ed(msg, &format!("❌ 时间格式错误\n\n{SENDAT_HELP}")).await;
        return Ok(());
    }
    if interval && !cron && hh * 3600 + mm * 60 + ss < 10 {
        ed(msg, "❌ 间隔任务最小间隔 10 秒").await;
        return Ok(());
    }
    let mut tasks = sendat_tasks(ctx);
    if tasks.len() >= 200 {
        ed(msg, "❌ 任务总数已达上限 200").await;
        return Ok(());
    }
    let task_id = format!("{}_{}", now_ms(), rand_hex(6));
    tasks.push(json!({
        "task_id": task_id, "cid": cid, "msg": text,
        "interval": interval, "cron": cron, "pause": false,
        "time_limit": time_limit,
        "hour": hh.to_string(), "minute": mm.to_string(), "second": ss.to_string(),
        "current_count": 0,
    }));
    sendat_save(ctx, tasks);
    ed(msg, &format!("✅ 定时任务已添加\nID：<code>{task_id}</code>\n{}", sendat_desc(
        &json!({"interval": interval, "cron": cron,
                "hour": hh.to_string(), "minute": mm.to_string(), "second": ss.to_string()})))).await;
    Ok(())
}

static SENDAT_RUNNING: AtomicBool = AtomicBool::new(false);
async fn sendat_runner(ctx: Ctx) {
    if SENDAT_RUNNING.swap(true, Ordering::SeqCst) { return; }
    // 内存记上次触发（task_id -> epoch 秒），避免同一秒重复；间隔任务按上次+间隔
    let mut last_fired: HashMap<String, i64> = HashMap::new();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = chrono::Local::now();
        let now_ts = now.timestamp();
        let (nh, nm, ns) = {
            use chrono::Timelike;
            (now.hour() as i64, now.minute() as i64, now.second() as i64)
        };
        let mut tasks = sendat_tasks(&ctx);
        let mut changed = false;
        let mut remove_ids: HashSet<String> = HashSet::new();
        for t in tasks.iter_mut() {
            if t.get("pause").and_then(|v| v.as_bool()).unwrap_or(false) { continue; }
            let task_id = t.get("task_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let interval = t.get("interval").and_then(|v| v.as_bool()).unwrap_or(false);
            let cron = t.get("cron").and_then(|v| v.as_bool()).unwrap_or(false);
            let (h, m, s) = (
                t.get("hour").and_then(|v| v.as_str()).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0),
                t.get("minute").and_then(|v| v.as_str()).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0),
                t.get("second").and_then(|v| v.as_str()).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0));
            let due = if interval && !cron {
                let step = h * 3600 + m * 60 + s;
                if step < 10 { false } else {
                    match last_fired.get(&task_id) {
                        None => { last_fired.insert(task_id.clone(), now_ts); false }
                        Some(last) => now_ts - last >= step,
                    }
                }
            } else {
                // 每天固定 / 单次：到点触发（单次若今天已过则明天同刻，轮询天然满足）
                nh == h && nm == m && ns == s
                    && last_fired.get(&task_id).map(|l| now_ts - l > 2).unwrap_or(true)
            };
            if !due { continue; }
            last_fired.insert(task_id.clone(), now_ts);
            let cid: i64 = t.get("cid").and_then(|v| v.as_str())
                .and_then(|x| x.parse().ok()).unwrap_or(0);
            let text = t.get("msg").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Some(peer) = ref_from_marked(&ctx, cid).await {
                let _ = ctx.client.send_message(peer, html_msg(&text)).await;
            }
            let count = t.get("current_count").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
            t["current_count"] = json!(count);
            changed = true;
            let limit = t.get("time_limit").and_then(|v| v.as_i64()).unwrap_or(-1);
            if !interval {
                remove_ids.insert(task_id);
            } else if limit > 0 {
                if limit - 1 <= 0 {
                    remove_ids.insert(task_id);
                } else {
                    t["time_limit"] = json!(limit - 1);
                }
            }
        }
        if changed {
            tasks.retain(|t| !remove_ids.contains(
                t.get("task_id").and_then(|v| v.as_str()).unwrap_or("")));
            sendat_save(&ctx, tasks);
        }
    }
}
struct SendatPlugin;
#[async_trait]
impl Plugin for SendatPlugin {
    fn name(&self) -> &'static str { "sendat" }
    fn desc(&self) -> &'static str { "定时发送消息" }
    fn commands(&self) -> &'static [&'static str] { &["sendat"] }
    fn help(&self) -> String { SENDAT_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        sendat_cmd(ctx, cmd).await
    }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let c = ctx.clone();
        tokio::spawn(async move { sendat_runner(c).await });
        Ok(())
    }
}

// ---------------------------------------------------------------- shift

const SHIFT_DB: &str = "assets/shift/shift_v2.json";
const SHIFT_HELP: &str = "<b>消息转发（shift）</b>\n\n<code>.shift set &lt;源&gt; &lt;目标&gt; [选项]</code> 设置转发（省略源=当前对话）\n目标可带话题：<code>目标|TopicID</code>\n选项：all/text/photo/document/video/sticker/animation/voice/audio、silent、handle_edited\n细致筛选：link:only|exclude、ext:apk,zip、noext:exe、customext:zip、customext+:zip、sender:human|bot|channel|self、from:@user、nofrom:@user、minmb:N、maxmb:N、origin:original|forwarded\n<code>.shift list</code> 规则列表\n<code>.shift del/pause/resume &lt;序号[,序号]&gt;</code>\n<code>.shift filter &lt;序号&gt; add|del|list [关键词]</code> 黑名单\n<code>.shift whitelist &lt;序号&gt; enable|disable|add|del|list [正则]</code> 白名单\n<code>.shift stats</code> 统计；<code>.shift export</code> 导出；<code>.shift import</code>（第二行贴 Base64）\n<code>.shift clean</code> 清理损坏规则\n<code>.shiftbackup &lt;源&gt; &lt;目标&gt; [类型…] [数量|all]</code> 定向备份\n<code>.shiftbackup list</code> / <code>status|pause|resume|cancel|retry|del &lt;任务ID&gt;</code>";

fn shift_load(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(SHIFT_DB);
    if !v.is_object() { v = json!({}); }
    let obj = v.as_object_mut().unwrap();
    obj.entry("version").or_insert(json!("2.0.0"));
    obj.entry("rules").or_insert(json!({}));
    obj.entry("stats").or_insert(json!({}));
    obj.entry("backups").or_insert(json!({}));
    obj.entry("config").or_insert(json!({
        "autoCleanOldStats": true, "statsRetentionDays": 30,
        "enableChainForwarding": true, "useLowdb": true }));
    v
}
fn shift_save(ctx: &Ctx, v: &Value) { let _ = ctx.store.set(SHIFT_DB, v.clone()); }
fn shift_rules(v: &Value) -> Vec<(String, Value)> {
    v.get("rules").and_then(|r| r.as_object())
        .map(|o| o.iter().map(|(k, val)| (k.clone(), val.clone())).collect())
        .unwrap_or_default()
}
/// 新增/改边 source->target 是否成环（含自转、走进存量环）
fn shift_creates_cycle(rules: &[(String, Value)], source: i64, target: i64) -> bool {
    if source == target { return true; }
    let mut edges: HashMap<i64, i64> = HashMap::new();
    for (k, r) in rules {
        if let (Ok(s), Some(t)) = (k.parse::<i64>(),
            r.get("target_id").and_then(|x| x.as_i64())) {
            if s != source { edges.insert(s, t); }
        }
    }
    let mut cur = target;
    let mut seen: HashSet<i64> = HashSet::new();
    loop {
        if cur == source { return true; }
        if !seen.insert(cur) { return true; }
        match edges.get(&cur) {
            Some(next) => cur = *next,
            None => return false,
        }
    }
}
const SHIFT_OPTIONS: &[&str] = &["handle_edited", "silent", "text", "all", "photo",
    "document", "video", "sticker", "animation", "voice", "audio"];
fn is_shift_option_token(tok: &str) -> bool {
    SHIFT_OPTIONS.contains(&tok)
        || tok.starts_with("replyTo:")
        || ["link:", "ext:", "noext:", "customext:", "customext+:", "sender:",
            "from:", "nofrom:", "minmb:", "maxmb:", "origin:"]
            .iter().any(|p| tok.starts_with(p))
}
/// 解析选项 token -> (options, fine 字段 JSON)
fn parse_shift_options(toks: &[&str]) -> (Vec<String>, Value) {
    let mut options: Vec<String> = Vec::new();
    let mut fine = json!({});
    let mut from_list: Vec<String> = Vec::new();
    let mut nofrom_list: Vec<String> = Vec::new();
    for tok in toks {
        let t = *tok;
        if SHIFT_OPTIONS.contains(&t) || t.starts_with("replyTo:") {
            if !options.contains(&t.to_string()) { options.push(t.to_string()); }
        } else if let Some(v) = t.strip_prefix("link:") {
            fine["linkMode"] = json!(v);
        } else if let Some(v) = t.strip_prefix("ext:") {
            fine["onlyExts"] = json!(v.split(',').map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty()).collect::<Vec<_>>());
        } else if let Some(v) = t.strip_prefix("noext:") {
            fine["excludeExts"] = json!(v.split(',').map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty()).collect::<Vec<_>>());
        } else if let Some(v) = t.strip_prefix("customext+:") {
            fine["customExt"] = json!(v.trim_start_matches('.').to_lowercase());
            fine["customExtMode"] = json!("append");
        } else if let Some(v) = t.strip_prefix("customext:") {
            fine["customExt"] = json!(v.trim_start_matches('.').to_lowercase());
            fine["customExtMode"] = json!("replace");
        } else if let Some(v) = t.strip_prefix("sender:") {
            fine["senderKind"] = json!(v);
        } else if let Some(v) = t.strip_prefix("from:") {
            from_list.push(v.to_string());
        } else if let Some(v) = t.strip_prefix("nofrom:") {
            nofrom_list.push(v.to_string());
        } else if let Some(v) = t.strip_prefix("minmb:") {
            if let Ok(n) = v.parse::<f64>() { fine["minSizeMB"] = json!(n); }
        } else if let Some(v) = t.strip_prefix("maxmb:") {
            if let Ok(n) = v.parse::<f64>() { fine["maxSizeMB"] = json!(n); }
        } else if let Some(v) = t.strip_prefix("origin:") {
            fine["originMode"] = json!(v);
        }
    }
    if !from_list.is_empty() {
        fine["senderMode"] = json!("include");
        fine["senderList"] = json!(from_list);
    } else if !nofrom_list.is_empty() {
        fine["senderMode"] = json!("exclude");
        fine["senderList"] = json!(nofrom_list);
    }
    (options, fine)
}
fn rule_reply_to(rule: &Value) -> Option<i32> {
    rule.get("options").and_then(|v| v.as_array()).and_then(|a| a.iter()
        .find_map(|o| o.as_str().and_then(|s| s.strip_prefix("replyTo:"))
            .and_then(|n| n.parse::<i32>().ok())))
}
fn rule_has_option(rule: &Value, opt: &str) -> bool {
    rule.get("options").and_then(|v| v.as_array())
        .map(|a| a.iter().any(|o| o.as_str() == Some(opt))).unwrap_or(false)
}
fn parse_indices(s: &str, total: usize) -> Vec<usize> {
    s.split([',', '，', ' ']).filter_map(|p| p.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1 && *n <= total).map(|n| n - 1).collect()
}

async fn shift_set(ctx: &Ctx, msg: &Message, rest: &str) -> anyhow::Result<()> {
    let toks: Vec<&str> = rest.split_whitespace().collect();
    if toks.is_empty() {
        ed(msg, &format!("❌ 用法：<code>.shift set [源] &lt;目标&gt; [选项]</code>\n\n{SHIFT_HELP}")).await;
        return Ok(());
    }
    // 单目标形式：1 个参数，或其余全是选项 token
    let single = toks.len() == 1 || toks[1..].iter().all(|t| is_shift_option_token(t));
    let (source_s, target_s, opt_toks): (Option<&str>, &str, &[&str]) = if single {
        (None, toks[0], &toks[1..])
    } else {
        (Some(toks[0]), toks[1], &toks[2..])
    };
    let unknown: Vec<&&str> = opt_toks.iter().filter(|t| !is_shift_option_token(t)).collect();
    if !unknown.is_empty() {
        ed(msg, &format!("❌ 未知选项：{}", esc(&unknown.iter().map(|s| **s).collect::<Vec<_>>().join(" ")))).await;
        return Ok(());
    }
    // 目标可带 |TopicID（全角 ｜ 亦可）
    let (target_part, topic) = match target_s.split_once(['|', '｜']) {
        Some((a, b)) => (a, b.parse::<i32>().ok()),
        None => (target_s, None),
    };
    let source = match source_s {
        Some(s) => match resolve_target(ctx, s, msg).await {
            Ok(t) => t,
            Err(e) => { ed(msg, &format!("❌ 源解析失败: {}", esc(&e.to_string()))).await; return Ok(()); }
        },
        None => Target { id: chat_id(msg), peer: msg_peer_ref(msg).await,
            display: msg.peer().and_then(|p| p.name()).unwrap_or("当前对话").to_string() },
    };
    let target = match resolve_target(ctx, target_part, msg).await {
        Ok(t) => t,
        Err(e) => { ed(msg, &format!("❌ 目标解析失败: {}", esc(&e.to_string()))).await; return Ok(()); }
    };
    let mut db = shift_load(ctx);
    let rules = shift_rules(&db);
    if shift_creates_cycle(&rules, source.id, target.id) {
        ed(msg, "❌ 该转发会形成循环（或源与目标相同），已拒绝").await;
        return Ok(());
    }
    let (mut options, fine) = parse_shift_options(opt_toks);
    if let Some(tp) = topic {
        options.retain(|o| !o.starts_with("replyTo:"));
        options.push(format!("replyTo:{tp}"));
    }
    if options.iter().all(|o| !SHIFT_OPTIONS.contains(&o.as_str())
        || o == "silent" || o == "handle_edited") {
        options.push("all".into());
    }
    let mut rule = json!({
        "target_id": target.id,
        "options": options,
        "target_type": if target.id > 0 { "user" } else if target.id < -1_000_000_000_000 { "channel" } else { "chat" },
        "paused": false,
        "created_at": fmt_cn(now_s()),
        "filters": [],
        "source_display": source.display,
        "target_display": target.display,
    });
    if let (Some(r), Some(f)) = (rule.as_object_mut(), fine.as_object()) {
        for (k, v) in f { r.insert(k.clone(), v.clone()); }
    }
    db["rules"][source.id.to_string()] = rule;
    shift_save(ctx, &db);
    ed(msg, &format!("✅ 转发规则已设置\n源：{}（<code>{}</code>）\n目标：{}（<code>{}</code>）{}",
        esc(&source.display), source.id, esc(&target.display), target.id,
        topic.map(|t| format!("\n话题：{t}")).unwrap_or_default())).await;
    Ok(())
}

async fn shift_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    if cmd.name == "shiftbackup" {
        return shift_backup_cmd(ctx, msg, cmd.args.trim()).await;
    }
    let args = cmd.args.trim();
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, SHIFT_HELP).await;
        return Ok(());
    }
    let mut parts = args.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_lowercase();
    let rest = parts.next().unwrap_or("").trim();
    match sub.as_str() {
        "set" | "s" => shift_set(ctx, msg, rest).await,
        "list" | "ls" => {
            let db = shift_load(ctx);
            let rules = shift_rules(&db);
            if rules.is_empty() {
                ed(msg, "📭 暂无转发规则").await;
                return Ok(());
            }
            let lines: Vec<String> = rules.iter().enumerate().map(|(i, (src, r))| {
                let paused = r.get("paused").and_then(|v| v.as_bool()).unwrap_or(false);
                let opts: Vec<String> = r.get("options").and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|o| o.as_str().map(|s| s.to_string())).collect())
                    .unwrap_or_default();
                let filters = r.get("filters").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                let wl = r.get("whitelistMode").and_then(|v| v.as_bool()).unwrap_or(false);
                format!("{}. {} {}（<code>{}</code>）→ {}（<code>{}</code>）\n　选项：{}{} · 过滤词 {} 个{}",
                    i + 1, if paused { "⏸️ 已暂停" } else { "▶️ 运行中" },
                    esc(r.get("source_display").and_then(|v| v.as_str()).unwrap_or("")),
                    src,
                    esc(r.get("target_display").and_then(|v| v.as_str()).unwrap_or("")),
                    r.get("target_id").and_then(|v| v.as_i64()).unwrap_or(0),
                    esc(&opts.join(" ")),
                    rule_reply_to(r).map(|t| format!(" · 话题 {t}")).unwrap_or_default(),
                    filters,
                    if wl { " · 白名单模式" } else { "" })
            }).collect();
            ed(msg, &format!("🔀 <b>转发规则（{}）</b>\n\n{}", rules.len(), lines.join("\n"))).await;
            Ok(())
        }
        "del" | "delete" | "d" | "pause" | "resume" => {
            let mut db = shift_load(ctx);
            let rules = shift_rules(&db);
            let idxs = parse_indices(rest, rules.len());
            if idxs.is_empty() {
                ed(msg, "❌ 请提供有效序号（见 .shift list）").await;
                return Ok(());
            }
            let mut done = 0;
            for i in idxs {
                let key = &rules[i].0;
                match sub.as_str() {
                    "pause" => { db["rules"][key]["paused"] = json!(true); }
                    "resume" => { db["rules"][key]["paused"] = json!(false); }
                    _ => {
                        if let Some(o) = db["rules"].as_object_mut() { o.remove(key); }
                    }
                }
                done += 1;
            }
            shift_save(ctx, &db);
            ed(msg, &format!("✅ 已{} {} 条规则",
                match sub.as_str() { "pause" => "暂停", "resume" => "恢复", _ => "删除" }, done)).await;
            Ok(())
        }
        "stats" => {
            let db = shift_load(ctx);
            let rules = shift_rules(&db);
            let stats = db.get("stats").cloned().unwrap_or(json!({}));
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let mut lines = Vec::new();
            for (src, r) in &rules {
                let mut total = 0i64;
                let mut recent = 0i64;
                if let Some(days) = stats.as_object() {
                    for (day, per) in days {
                        if let Some(n) = per.get(src).and_then(|s| s.get("total")).and_then(|v| v.as_i64()) {
                            total += n;
                            // 最近 7 天（字符串日期近似：与今天同月且日差 <7，或直接取最近 7 个日期键）
                            if day.as_str() <= today.as_str() { recent += 0; }
                        }
                    }
                    let mut keys: Vec<&String> = days.keys().collect();
                    keys.sort();
                    for day in keys.iter().rev().take(7) {
                        if let Some(n) = days[day.as_str()].get(src)
                            .and_then(|s| s.get("total")).and_then(|v| v.as_i64()) {
                            recent += n;
                        }
                    }
                }
                lines.push(format!("{}（<code>{}</code>）→ <code>{}</code>：累计 {} 条 · 最近7天 {} 条",
                    esc(r.get("source_display").and_then(|v| v.as_str()).unwrap_or("")),
                    src, r.get("target_id").and_then(|v| v.as_i64()).unwrap_or(0), total, recent));
            }
            if lines.is_empty() { lines.push("暂无规则".into()); }
            ed(msg, &format!("📊 <b>转发统计</b>\n\n{}", lines.join("\n"))).await;
            Ok(())
        }
        "filter" | "f" | "whitelist" | "wl" => {
            let is_wl = sub == "whitelist" || sub == "wl";
            let toks: Vec<&str> = rest.split_whitespace().collect();
            if toks.len() < 2 {
                ed(msg, "❌ 用法：<code>.shift filter &lt;序号&gt; add|del|list [关键词]</code>").await;
                return Ok(());
            }
            let mut db = shift_load(ctx);
            let rules = shift_rules(&db);
            let Some(idx) = parse_indices(toks[0], rules.len()).first().copied() else {
                ed(msg, "❌ 序号无效").await;
                return Ok(());
            };
            let key = rules[idx].0.clone();
            let action = toks[1].to_lowercase();
            let words: Vec<String> = toks[2..].iter().map(|s| s.to_string()).collect();
            let field = if is_wl { "whitelistPatterns" } else { "filters" };
            let mut list: Vec<String> = db["rules"][key.as_str()].get(field)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            match action.as_str() {
                "list" => {
                    ed(msg, &format!("{}（规则 {}，{} 个）：\n{}",
                        if is_wl { "白名单正则" } else { "过滤关键词" }, idx + 1, list.len(),
                        if list.is_empty() { "（空）".into() } else { esc(&list.join("\n")) })).await;
                    return Ok(());
                }
                "add" => {
                    for w in &words { if !list.contains(w) { list.push(w.clone()); } }
                }
                "del" | "delete" | "rm" => {
                    list.retain(|x| !words.contains(x));
                }
                "enable" if is_wl => { db["rules"][key.as_str()]["whitelistMode"] = json!(true); }
                "disable" if is_wl => { db["rules"][key.as_str()]["whitelistMode"] = json!(false); }
                _ => {
                    ed(msg, "❌ 未知操作（add|del|list，whitelist 另有 enable|disable）").await;
                    return Ok(());
                }
            }
            db["rules"][key.as_str()][field] = json!(list);
            shift_save(ctx, &db);
            ed(msg, &format!("✅ 规则 {} 的{}已更新（{} 个）",
                idx + 1, if is_wl { "白名单" } else { "过滤词" }, list.len())).await;
            Ok(())
        }
        "export" => {
            let db = shift_load(ctx);
            let rules = db.get("rules").cloned().unwrap_or(json!({}));
            let b64 = base64::engine::general_purpose::STANDARD
                .encode(serde_json::to_string(&rules).unwrap_or_default());
            ed(msg, &format!("📤 <b>转发规则导出</b>（{} 条）\n\n<code>{}</code>",
                shift_rules(&db).len(), b64)).await;
            Ok(())
        }
        "import" => {
            // Base64 写在命令第二行；args 已 trim，取 import 之后全部内容
            let data = rest.trim();
            if data.is_empty() {
                ed(msg, "❌ 用法：<code>.shift import</code> 换行后贴 Base64 数据").await;
                return Ok(());
            }
            if data.len() > 1024 * 1024 {
                ed(msg, "❌ 数据过大（上限 1MB）").await;
                return Ok(());
            }
            let decoded = base64::engine::general_purpose::STANDARD.decode(
                data.chars().filter(|c| !c.is_whitespace()).collect::<String>())
                .ok().and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| data.to_string());
            let mut parsed: Value = match serde_json::from_str(&decoded) {
                Ok(v) => v,
                Err(_) => { ed(msg, "❌ 数据解析失败（需 Base64 或 JSON）").await; return Ok(()); }
            };
            if let Some(s) = parsed.as_str() {
                // 双重 stringify
                if let Ok(v) = serde_json::from_str::<Value>(s) { parsed = v; }
            }
            let Some(obj) = parsed.as_object() else {
                ed(msg, "❌ 数据格式错误（应为规则对象）").await;
                return Ok(());
            };
            if obj.len() > 500 {
                ed(msg, "❌ 规则超过 500 条上限").await;
                return Ok(());
            }
            let mut new_rules: Vec<(String, Value)> = Vec::new();
            for (k, r) in obj {
                let Some(target) = r.get("target_id").and_then(|v| v.as_i64()) else { continue };
                let mut rule = r.clone();
                if rule.get("options").is_none() { rule["options"] = json!(["all"]); }
                if rule.get("paused").is_none() { rule["paused"] = json!(false); }
                if rule.get("filters").is_none() { rule["filters"] = json!([]); }
                if rule.get("target_type").is_none() {
                    rule["target_type"] = json!(if target > 0 { "user" } else { "channel" });
                }
                new_rules.push((k.clone(), rule));
            }
            // 整图防环：任一成环整批拒绝、不改现有
            for (k, r) in &new_rules {
                let Ok(src) = k.parse::<i64>() else { continue };
                let target = r.get("target_id").and_then(|v| v.as_i64()).unwrap_or(0);
                if shift_creates_cycle(&new_rules, src, target) {
                    ed(msg, "❌ 导入数据存在转发循环，整批拒绝（现有规则未改动）").await;
                    return Ok(());
                }
            }
            let mut db = shift_load(ctx);
            let mut map = serde_json::Map::new();
            for (k, r) in &new_rules { map.insert(k.clone(), r.clone()); }
            db["rules"] = Value::Object(map);
            shift_save(ctx, &db);
            ed(msg, &format!("✅ 已导入 {} 条转发规则（覆盖模式）", new_rules.len())).await;
            Ok(())
        }
        "clean" => {
            let mut db = shift_load(ctx);
            let before = shift_rules(&db).len();
            if let Some(o) = db["rules"].as_object_mut() {
                o.retain(|_, r| r.get("target_id").and_then(|v| v.as_i64()).is_some());
            }
            let removed = before - shift_rules(&db).len();
            shift_save(ctx, &db);
            ed(msg, &format!("🧹 已清理 {removed} 条损坏规则")).await;
            Ok(())
        }
        "migrate" => {
            // 旧 SQLite shift.db -> shift_v2.jsonl（与启动自动迁移同一入口，幂等）
            let report = crate::migrate::migrate_shift(&ctx.store);
            match &report.status {
                crate::migrate::Status::Migrated => {
                    let rules = report.tables.iter()
                        .find(|t| t.table == "shift_rules")
                        .map(|t| t.inserted).unwrap_or(0);
                    ed(msg, &format!(
                        "✅ <b>成功迁移到 lowdb 数据库</b>\n\n迁移规则 {rules} 条，旧库已改名备份。\n性能提升，功能增强！")).await;
                }
                crate::migrate::Status::Skipped(_) => {
                    ed(msg, "❌ <b>迁移失败或无需迁移（已是 lowdb）</b>").await;
                }
                crate::migrate::Status::Failed(e) => {
                    ed(msg, &format!("❌ <b>迁移失败</b>\n\n{}", esc(e))).await;
                }
            }
            Ok(())
        }
        "backup" => shift_backup_cmd(ctx, msg, rest).await,
        _ => {
            ed(msg, &format!("❌ 未知子命令：{}\n\n{SHIFT_HELP}", esc(&sub))).await;
            Ok(())
        }
    }
}

fn shift_text_pass(rule: &Value, text: &str) -> bool {
    let lower = text.to_lowercase();
    if let Some(filters) = rule.get("filters").and_then(|v| v.as_array()) {
        for f in filters {
            if let Some(kw) = f.as_str() {
                if !kw.is_empty() && lower.contains(&kw.to_lowercase()) { return false; }
            }
        }
    }
    if rule.get("whitelistMode").and_then(|v| v.as_bool()).unwrap_or(false) {
        let pats = rule.get("whitelistPatterns").and_then(|v| v.as_array());
        match pats {
            Some(p) if !p.is_empty() && !text.is_empty() => {
                let hit = p.iter().filter_map(|x| x.as_str()).any(|pat| {
                    regex::RegexBuilder::new(pat).case_insensitive(true).build()
                        .map(|re| re.is_match(text)).unwrap_or(false)
                });
                if !hit { return false; }
            }
            _ => return false,
        }
    }
    true
}
fn shift_fine_pass(ctx: &Ctx, rule: &Value, msg: &Message) -> bool {
    let raw = raw_msg(msg);
    // 链接
    let link_mode = rule.get("linkMode").and_then(|v| v.as_str()).unwrap_or("any");
    if link_mode != "any" {
        let text = msg.text();
        let mut has_link = regex::Regex::new(r"https?://|www\.|t\.me/|telegram\.me/|tg://")
            .map(|re| re.is_match(text)).unwrap_or(false);
        if let Some(entities) = raw.and_then(|m| m.entities.as_ref()) {
            if entities.iter().any(|e| matches!(e,
                enums::MessageEntity::Url(_) | enums::MessageEntity::TextUrl(_))) {
                has_link = true;
            }
        }
        if matches!(raw.and_then(|m| m.media.as_ref()),
            Some(enums::MessageMedia::WebPage(_))) {
            has_link = true;
        }
        if (link_mode == "only") != has_link { return false; }
    }
    // 原创/转发来源
    let origin = rule.get("originMode").and_then(|v| v.as_str()).unwrap_or("any");
    if origin != "any" {
        let forwarded = raw.map(|m| m.fwd_from.is_some()).unwrap_or(false)
            || msg.forward_header().is_some();
        if (origin == "forwarded") != forwarded { return false; }
    }
    // 文件后缀 / 大小
    let only_exts: Vec<String> = rule.get("onlyExts").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect())
        .unwrap_or_default();
    let exclude_exts: Vec<String> = rule.get("excludeExts").and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect())
        .unwrap_or_default();
    if !only_exts.is_empty() || !exclude_exts.is_empty()
        || rule.get("minSizeMB").is_some() || rule.get("maxSizeMB").is_some() {
        let Some(doc) = doc_of(msg) else {
            // 非文件消息：有 onlyExts/大小限制时不过
            return only_exts.is_empty()
                && rule.get("minSizeMB").is_none() && rule.get("maxSizeMB").is_none();
        };
        let ext = doc_filename(doc)
            .and_then(|n| n.rsplit('.').next().map(|s| s.to_lowercase()))
            .unwrap_or_else(|| doc.mime_type.rsplit('/').next().unwrap_or("").to_lowercase());
        if !only_exts.is_empty() && !only_exts.contains(&ext) { return false; }
        if exclude_exts.contains(&ext) { return false; }
        let mb = doc.size as f64 / 1024.0 / 1024.0;
        if let Some(min) = rule.get("minSizeMB").and_then(|v| v.as_f64()) {
            if mb < min { return false; }
        }
        if let Some(max) = rule.get("maxSizeMB").and_then(|v| v.as_f64()) {
            if mb > max { return false; }
        }
    }
    // 发送者类型
    let kind = rule.get("senderKind").and_then(|v| v.as_str()).unwrap_or("any");
    if kind != "any" {
        let sender_id = msg.sender_id();
        let actual = match sender_id.map(|p| p.kind()) {
            Some(PeerKind::Channel) => "channel",
            _ if sender_id.and_then(|p| p.bare_id()) == Some(ctx.me_id) => "self",
            _ => match msg.sender() {
                Some(Peer::User(u)) if u.is_bot() => "bot",
                _ => "human",
            },
        };
        if kind != actual { return false; }
    }
    // 发送者名单
    let mode = rule.get("senderMode").and_then(|v| v.as_str()).unwrap_or("any");
    if mode != "any" {
        let list: Vec<String> = rule.get("senderList").and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let sid = msg.sender_id().and_then(|p| p.bare_id())
            .map(|i| i.to_string()).unwrap_or_default();
        let username = match msg.sender() {
            Some(Peer::User(u)) => u.username().map(|s| format!("@{s}")).unwrap_or_default(),
            _ => String::new(),
        };
        let hit = list.iter().any(|x| x == &sid
            || x.trim_start_matches('@').eq_ignore_ascii_case(username.trim_start_matches('@')));
        if (mode == "include") != hit { return false; }
    }
    true
}
fn shift_type_pass(rule: &Value, msg: &Message) -> bool {
    if rule_has_option(rule, "all") { return true; }
    let kind = media_kind_shift(msg);
    rule_has_option(rule, kind)
}
fn shift_stats_add(ctx: &Ctx, source: i64, kind: &str, n: i64) {
    let mut db = shift_load(ctx);
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    let entry = &mut db["stats"][day.as_str()][source.to_string()];
    if !entry.is_object() { *entry = json!({ "total": 0 }); }
    let total = entry.get("total").and_then(|v| v.as_i64()).unwrap_or(0) + n;
    entry["total"] = json!(total);
    let k = entry.get(kind).and_then(|v| v.as_i64()).unwrap_or(0) + n;
    entry[kind] = json!(k);
    // 过期统计清理
    let auto_clean = db["config"].get("autoCleanOldStats")
        .and_then(|v| v.as_bool()).unwrap_or(true);
    let retention = db["config"].get("statsRetentionDays")
        .and_then(|v| v.as_i64()).unwrap_or(30).clamp(1, 365);
    if auto_clean {
        let cutoff = (chrono::Local::now() - chrono::Duration::days(retention))
            .format("%Y-%m-%d").to_string();
        if let Some(days) = db["stats"].as_object_mut() {
            days.retain(|d, _| d.as_str() >= cutoff.as_str());
        }
    }
    shift_save(ctx, &db);
}
/// 转发并返回新消息 ID 列表（silent/topic 走 raw，其余走高层 API）
async fn forward_ids(ctx: &Ctx, from: PeerRef, to: PeerRef, ids: &[i32],
                     silent: bool, topic: Option<i32>) -> anyhow::Result<Vec<i32>> {
    if !silent && topic.is_none() {
        let msgs = ctx.client.forward_messages(to, ids, from).await?;
        return Ok(msgs.into_iter().flatten().map(|m| m.id()).collect());
    }
    let res = ctx.client.invoke(&functions::messages::ForwardMessages {
        silent,
        background: false,
        with_my_score: false,
        drop_author: false,
        drop_media_captions: false,
        noforwards: false,
        allow_paid_floodskip: false,
        from_ephemeral: false,
        from_peer: from.into(),
        id: ids.to_vec(),
        random_id: ids.iter().map(|_| rand::random::<i64>()).collect(),
        to_peer: to.into(),
        top_msg_id: topic,
        reply_to: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        video_timestamp: None,
        allow_paid_stars: None,
        suggested_post: None,
    }).await?;
    let mut new_ids = Vec::new();
    if let enums::Updates::Updates(u) = res {
        for upd in &u.updates {
            let m = match upd {
                enums::Update::NewMessage(x) => Some(&x.message),
                enums::Update::NewChannelMessage(x) => Some(&x.message),
                _ => None,
            };
            if let Some(enums::Message::Message(mm)) = m {
                new_ids.push(mm.id);
            }
        }
    }
    Ok(new_ids)
}
/// customExt：下载后以新文件名重传（不转码），失败回退原生转发
async fn shift_custom_ext_forward(ctx: &Ctx, msg: &Message, to: PeerRef,
                                  ext: &str, append: bool, silent: bool,
                                  topic: Option<i32>) -> anyhow::Result<Vec<i32>> {
    let Some(doc) = doc_of(msg) else {
        anyhow::bail!("非文件消息");
    };
    let orig = doc_filename(doc).unwrap_or_else(|| "file".into());
    let stem = orig.rsplit_once('.').map(|(s, _)| s.to_string()).unwrap_or(orig.clone());
    let new_name = if append { format!("{orig}.{ext}") } else { format!("{stem}.{ext}") };
    let dir = tmp_dir(ctx, "shift");
    let path = dir.join(&new_name);
    if !matches!(msg.download_media(&path).await, Ok(true)) {
        anyhow::bail!("下载失败");
    }
    let uploaded = ctx.client.upload_file(&path).await?;
    let _ = std::fs::remove_file(&path);
    let mut im = InputMessage::new().text(msg.text().to_string()).silent(silent)
        .document(uploaded)
        .attribute(Attribute::FileName(new_name));
    if let Some(entities) = msg.fmt_entities() {
        im = im.fmt_entities(entities.clone());
    }
    if let Some(tp) = topic {
        im = im.reply_to(Some(tp));
    }
    let sent = ctx.client.send_message(to, im).await?;
    Ok(vec![sent.id()])
}
fn shift_forward<'a>(ctx: &'a Ctx, source_id: i64, from: PeerRef, rule: &'a Value,
                     msgs: &'a [Message], depth: usize)
    -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>
{
    Box::pin(async move {
        if depth > 5 { return; }
        let target_id = rule.get("target_id").and_then(|v| v.as_i64()).unwrap_or(0);
        let Some(to) = ref_from_marked(ctx, target_id).await else { return };
        let silent = rule_has_option(rule, "silent");
        let topic = if depth == 0 { rule_reply_to(rule) } else { None };
        let custom_ext = rule.get("customExt").and_then(|v| v.as_str())
            .filter(|s| !s.is_empty()).map(|s| s.to_string());
        let append = rule.get("customExtMode").and_then(|v| v.as_str()) == Some("append");
        let mut new_ids: Vec<i32> = Vec::new();
        if let Some(ext) = &custom_ext {
            for m in msgs {
                match shift_custom_ext_forward(ctx, m, to, ext, append, silent, topic).await {
                    Ok(ids) => new_ids.extend(ids),
                    Err(_) => {
                        if let Ok(ids) = forward_ids(ctx, from, to, &[m.id()], silent, topic).await {
                            new_ids.extend(ids);
                        }
                    }
                }
            }
        } else {
            let ids: Vec<i32> = msgs.iter().map(|m| m.id()).collect();
            match forward_ids(ctx, from, to, &ids, silent, topic).await {
                Ok(v) => new_ids = v,
                Err(e) => {
                    tracing::debug!("shift forward {source_id}->{target_id} failed: {e}");
                    return;
                }
            }
        }
        if new_ids.is_empty() { return; }
        let kind = msgs.first().map(|m| media_kind_shift(m)).unwrap_or("text");
        shift_stats_add(ctx, source_id, kind, new_ids.len() as i64);
        // 链式转发
        let db = shift_load(ctx);
        let chain = db["config"].get("enableChainForwarding")
            .and_then(|v| v.as_bool()).unwrap_or(true);
        if !chain || depth >= 5 { return; }
        let next_rule = db["rules"].get(target_id.to_string()).cloned();
        if let Some(next_rule) = next_rule {
            if next_rule.get("paused").and_then(|v| v.as_bool()).unwrap_or(false) {
                return;
            }
            // 用转发返回的新消息 ID 继续：构造占位消息列表走 forward_ids 路径
            // （无完整 Message 对象时直接按 ID 转发）
            let next_target = next_rule.get("target_id").and_then(|v| v.as_i64()).unwrap_or(0);
            if let Some(next_to) = ref_from_marked(ctx, next_target).await {
                let next_silent = rule_has_option(&next_rule, "silent");
                if let Ok(ids2) = forward_ids(ctx, to, next_to, &new_ids, next_silent, None).await {
                    if !ids2.is_empty() {
                        shift_stats_add(ctx, target_id, kind, ids2.len() as i64);
                        // 更深链条递归（深度上限 5）
                        let mut cur_from = next_to;
                        let mut cur_ids = ids2;
                        let mut cur_source = next_target;
                        for _ in depth + 2..=5 {
                            let db2 = shift_load(ctx);
                            let Some(r) = db2["rules"].get(cur_source.to_string()).cloned()
                            else { break };
                            if r.get("paused").and_then(|v| v.as_bool()).unwrap_or(false) {
                                break;
                            }
                            let t = r.get("target_id").and_then(|v| v.as_i64()).unwrap_or(0);
                            let Some(tref) = ref_from_marked(ctx, t).await else { break };
                            match forward_ids(ctx, cur_from, tref, &cur_ids,
                                              rule_has_option(&r, "silent"), None).await {
                                Ok(v) if !v.is_empty() => {
                                    shift_stats_add(ctx, cur_source, kind, v.len() as i64);
                                    cur_from = tref;
                                    cur_ids = v;
                                    cur_source = t;
                                }
                                _ => break,
                            }
                        }
                    }
                }
            }
        }
    })
}
fn album_buffer() -> &'static Mutex<HashMap<(i64, i64), Vec<Message>>> {
    static B: OnceLock<Mutex<HashMap<(i64, i64), Vec<Message>>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}
async fn shift_on_message(ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
    let source_id = chat_id(msg);
    let db = shift_load(ctx);
    let Some(rule) = db["rules"].get(source_id.to_string()).cloned() else {
        return Ok(());
    };
    // paused 状态保留并生效
    if rule.get("paused").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Ok(());
    }
    // 源开启内容保护时删除规则
    if raw_msg(msg).map(|m| m.noforwards).unwrap_or(false) {
        let mut db = shift_load(ctx);
        if let Some(o) = db["rules"].as_object_mut() {
            o.remove(&source_id.to_string());
        }
        shift_save(ctx, &db);
        return Ok(());
    }
    if !shift_text_pass(&rule, msg.text()) { return Ok(()); }
    if !shift_fine_pass(ctx, &rule, msg) { return Ok(()); }
    // 编辑消息：核心只分发 NewMessage，edit_date 存在且无 handle_edited 时跳过
    let edited = raw_msg(msg).map(|m| m.edit_date.is_some()).unwrap_or(false);
    if edited && !rule_has_option(&rule, "handle_edited") { return Ok(()); }

    let custom_ext = rule.get("customExt").and_then(|v| v.as_str())
        .map(|s| !s.is_empty()).unwrap_or(false);
    if let (Some(gid), false) = (msg.grouped_id(), custom_ext) {
        // 相册缓冲 1.2 秒、最多 20 条、去重排序
        let key = (source_id, gid);
        let first = {
            let mut buf = album_buffer().lock().unwrap();
            let entry = buf.entry(key).or_default();
            if !entry.iter().any(|m| m.id() == msg.id()) && entry.len() < 20 {
                entry.push(msg.clone());
            }
            entry.len() == 1
        };
        if first {
            let (c, r) = (ctx.clone(), rule.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                let mut msgs = album_buffer().lock().unwrap()
                    .remove(&key).unwrap_or_default();
                msgs.sort_by_key(|m| m.id());
                // 任一消息通过类型过滤才整组转发
                if msgs.iter().any(|m| shift_type_pass(&r, m)) {
                    if let Some(first_msg) = msgs.first() {
                        let from = msg_peer_ref(first_msg).await;
                        shift_forward(&c, source_id, from, &r, &msgs, 0).await;
                    }
                }
            });
        }
        return Ok(());
    }
    if !shift_type_pass(&rule, msg) { return Ok(()); }
    let from = msg_peer_ref(msg).await;
    shift_forward(ctx, source_id, from, &rule, std::slice::from_ref(msg), 0).await;
    Ok(())
}

// ---- 定向备份队列 ----

const BACKUP_TYPES: &[&str] = &["all", "text", "photo", "video", "document",
    "audio", "voice", "sticker", "animation"];
fn backup_task(ctx: &Ctx, id: &str) -> Option<Value> {
    shift_load(ctx)["backups"].get(id).cloned()
}
fn backup_update<F: FnOnce(&mut Value)>(ctx: &Ctx, id: &str, f: F) {
    let mut db = shift_load(ctx);
    if let Some(t) = db["backups"].get_mut(id) {
        f(t);
        t["updatedAt"] = json!(fmt_cn(now_s()));
    }
    shift_save(ctx, &db);
}
async fn shift_backup_cmd(ctx: &Ctx, msg: &Message, args: &str) -> anyhow::Result<()> {
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, SHIFT_HELP).await;
        return Ok(());
    }
    let toks: Vec<&str> = args.split_whitespace().collect();
    match toks[0].to_lowercase().as_str() {
        "list" | "ls" => {
            let db = shift_load(ctx);
            let tasks: Vec<Value> = db["backups"].as_object()
                .map(|o| o.values().cloned().collect()).unwrap_or_default();
            if tasks.is_empty() {
                ed(msg, "📭 暂无备份任务").await;
                return Ok(());
            }
            let lines: Vec<String> = tasks.iter().map(|t| format!(
                "<code>{}</code> [{}] {} → {} · {}/{} 条（失败 {}）",
                t.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                t.get("status").and_then(|v| v.as_str()).unwrap_or(""),
                esc(t.get("sourceLabel").and_then(|v| v.as_str()).unwrap_or("")),
                esc(t.get("targetLabel").and_then(|v| v.as_str()).unwrap_or("")),
                t.get("processedMessages").and_then(|v| v.as_i64()).unwrap_or(0),
                t.get("totalMessages").and_then(|v| v.as_i64()).unwrap_or(0),
                t.get("failedMessages").and_then(|v| v.as_i64()).unwrap_or(0),
            )).collect();
            ed(msg, &format!("💾 <b>定向备份任务（{}）</b>\n\n{}", tasks.len(), lines.join("\n"))).await;
            return Ok(());
        }
        "status" | "pause" | "resume" | "cancel" | "retry" | "del" | "delete" => {
            let action = toks[0].to_lowercase();
            let Some(id) = toks.get(1) else {
                ed(msg, "❌ 请提供任务 ID").await;
                return Ok(());
            };
            let Some(task) = backup_task(ctx, id) else {
                ed(msg, "❌ 未找到该备份任务").await;
                return Ok(());
            };
            let status = task.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
            match action.as_str() {
                "status" => {
                    ed(msg, &format!(
                        "💾 <b>备份任务</b> <code>{}</code>\n状态：{}（阶段 {}）\n{} → {}\n进度：{}/{} · 失败 {}\n创建时间：{}{}",
                        esc(id), status,
                        task.get("phase").and_then(|v| v.as_str()).unwrap_or(""),
                        esc(task.get("sourceLabel").and_then(|v| v.as_str()).unwrap_or("")),
                        esc(task.get("targetLabel").and_then(|v| v.as_str()).unwrap_or("")),
                        task.get("processedMessages").and_then(|v| v.as_i64()).unwrap_or(0),
                        task.get("totalMessages").and_then(|v| v.as_i64()).unwrap_or(0),
                        task.get("failedMessages").and_then(|v| v.as_i64()).unwrap_or(0),
                        task.get("createdAt").and_then(|v| v.as_str()).unwrap_or(""),
                        task.get("error").and_then(|v| v.as_str())
                            .map(|e| format!("\n错误：{}", esc(e))).unwrap_or_default())).await;
                }
                "pause" => {
                    backup_update(ctx, id, |t| { t["status"] = json!("paused"); });
                    ed(msg, "⏸️ 备份任务已暂停（游标保留，可 resume 续跑）").await;
                }
                "cancel" => {
                    backup_update(ctx, id, |t| { t["status"] = json!("cancelled"); });
                    ed(msg, "🛑 备份任务已取消").await;
                }
                "resume" => {
                    backup_update(ctx, id, |t| { t["status"] = json!("queued"); });
                    shift_backup_kick(ctx.clone());
                    ed(msg, "▶️ 备份任务已恢复排队").await;
                }
                "retry" => {
                    backup_update(ctx, id, |t| {
                        let failed: Vec<Value> = t.get("failedIds")
                            .and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        if let Some(pending) = t["pendingIds"].as_array_mut() {
                            pending.extend(failed);
                        }
                        t["failedIds"] = json!([]);
                        t["failedMessages"] = json!(0);
                        t["status"] = json!("queued");
                    });
                    shift_backup_kick(ctx.clone());
                    ed(msg, "🔁 失败消息已重新排队").await;
                }
                _ => {
                    if status == "running" {
                        ed(msg, "❌ 任务运行中，不能删除（先 pause 或 cancel）").await;
                        return Ok(());
                    }
                    let mut db = shift_load(ctx);
                    if let Some(o) = db["backups"].as_object_mut() { o.remove(*id); }
                    shift_save(ctx, &db);
                    ed(msg, "🗑️ 备份任务已删除").await;
                }
            }
            return Ok(());
        }
        _ => {}
    }
    // 创建：<源> <目标> [类型…] [数量|all]
    if toks.len() < 2 {
        ed(msg, "❌ 用法：<code>.shiftbackup &lt;源&gt; &lt;目标&gt; [类型…] [数量|all]</code>").await;
        return Ok(());
    }
    let source = match resolve_target(ctx, toks[0], msg).await {
        Ok(t) => t,
        Err(e) => { ed(msg, &format!("❌ 源解析失败: {}", esc(&e.to_string()))).await; return Ok(()); }
    };
    let target = match resolve_target(ctx, toks[1], msg).await {
        Ok(t) => t,
        Err(e) => { ed(msg, &format!("❌ 目标解析失败: {}", esc(&e.to_string()))).await; return Ok(()); }
    };
    let mut types: Vec<String> = Vec::new();
    let mut limit: i64 = -1;
    for tok in &toks[2..] {
        let t = tok.to_lowercase();
        if t == "--asc" { continue; }
        if BACKUP_TYPES.contains(&t.as_str()) {
            types.push(t);
        } else if t == "all" || t == "全部" {
            limit = -1;
        } else if let Ok(n) = t.parse::<i64>() {
            limit = n;
        } else {
            ed(msg, &format!("❌ 未知参数：{}", esc(tok))).await;
            return Ok(());
        }
    }
    if types.is_empty() || types.contains(&"all".to_string()) {
        types = vec!["all".into()];
    }
    let id = format!("backup_{}_{}", now_ms(), rand_hex(6));
    let task = json!({
        "id": id, "sourceId": source.id, "targetId": target.id,
        "sourceLabel": source.display, "targetLabel": target.display,
        "types": types, "limit": limit,
        "createdAt": fmt_cn(now_s()), "startedAt": Value::Null,
        "updatedAt": fmt_cn(now_s()), "completedAt": Value::Null,
        "status": "queued", "phase": "collecting",
        "totalMessages": 0, "processedMessages": 0, "failedMessages": 0,
        "failedIds": [], "failures": [], "pendingIds": [],
        "cursorIndex": 0, "lastMessageId": Value::Null,
        "floodWaitUntil": Value::Null, "floodWaitSeconds": 0,
        "error": Value::Null, "reverse": true,
    });
    let mut db = shift_load(ctx);
    db["backups"][id.as_str()] = task;
    shift_save(ctx, &db);
    shift_backup_kick(ctx.clone());
    ed(msg, &format!("💾 定向备份任务已排队\nID：<code>{id}</code>\n{} → {}",
        esc(&source.display), esc(&target.display))).await;
    Ok(())
}
static SHIFT_BACKUP_RUNNING: AtomicBool = AtomicBool::new(false);
fn shift_backup_kick(ctx: Ctx) {
    if SHIFT_BACKUP_RUNNING.swap(true, Ordering::SeqCst) { return; }
    tokio::spawn(async move {
        loop {
            // 按创建时间串行取下一个 queued/pending 任务
            let db = shift_load(&ctx);
            let mut tasks: Vec<Value> = db["backups"].as_object()
                .map(|o| o.values().cloned().collect()).unwrap_or_default();
            tasks.sort_by(|a, b| a.get("createdAt").and_then(|v| v.as_str()).unwrap_or("")
                .cmp(b.get("createdAt").and_then(|v| v.as_str()).unwrap_or("")));
            let next = tasks.iter().find(|t| matches!(
                t.get("status").and_then(|v| v.as_str()), Some("queued") | Some("pending")));
            let Some(task) = next.cloned() else { break };
            let id = task.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            shift_backup_run(&ctx, &id).await;
        }
        SHIFT_BACKUP_RUNNING.store(false, Ordering::SeqCst);
    });
}
async fn shift_backup_run(ctx: &Ctx, id: &str) {
    let Some(task) = backup_task(ctx, id) else { return };
    let source_id = task.get("sourceId").and_then(|v| v.as_i64()).unwrap_or(0);
    let target_id = task.get("targetId").and_then(|v| v.as_i64()).unwrap_or(0);
    let (Some(from), Some(to)) = (ref_from_marked(ctx, source_id).await,
                                  ref_from_marked(ctx, target_id).await) else {
        backup_update(ctx, id, |t| {
            t["status"] = json!("failed");
            t["error"] = json!("无法解析源/目标对话");
        });
        return;
    };
    backup_update(ctx, id, |t| {
        t["status"] = json!("running");
        if t.get("startedAt").map(|v| v.is_null()).unwrap_or(true) {
            t["startedAt"] = json!(fmt_cn(now_s()));
        }
    });
    // 收集阶段：新→旧扫描，取符合类型最近 N 条，反转为旧→新
    let phase = task.get("phase").and_then(|v| v.as_str()).unwrap_or("collecting").to_string();
    if phase == "collecting" {
        let types: Vec<String> = task.get("types").and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_else(|| vec!["all".into()]);
        let limit = task.get("limit").and_then(|v| v.as_i64()).unwrap_or(-1);
        let mut collected: Vec<i32> = Vec::new();
        let mut iter = ctx.client.iter_messages(from);
        loop {
            // pause/cancel 及时生效
            let st = backup_task(ctx, id)
                .and_then(|t| t.get("status").and_then(|v| v.as_str()).map(|s| s.to_string()));
            if matches!(st.as_deref(), Some("paused") | Some("cancelled")) { return; }
            match iter.next().await {
                Ok(Some(m)) => {
                    let kind = media_kind_backup(&m);
                    if types.contains(&"all".to_string()) || types.iter().any(|t| t == kind) {
                        collected.push(m.id());
                        if limit > 0 && collected.len() as i64 >= limit { break; }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    backup_update(ctx, id, |t| {
                        t["status"] = json!("failed");
                        t["error"] = json!(format!("收集失败: {e}"));
                    });
                    return;
                }
            }
        }
        collected.reverse();
        backup_update(ctx, id, |t| {
            t["pendingIds"] = json!(collected);
            t["totalMessages"] = json!(collected.len());
            t["cursorIndex"] = json!(0);
            t["phase"] = json!("forwarding");
        });
    }
    // 转发阶段：自适应限流 + 重试 + FloodWait 等待
    let mut delay_ms: u64 = 500;
    loop {
        let Some(task) = backup_task(ctx, id) else { return };
        let status = task.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if status == "paused" || status == "cancelled" { return; }
        let pending: Vec<i64> = task.get("pendingIds").and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
        let mut cursor = task.get("cursorIndex").and_then(|v| v.as_i64()).unwrap_or(0) as usize;
        // 游标以 lastMessageId 校准
        if let Some(last) = task.get("lastMessageId").and_then(|v| v.as_i64()) {
            if let Some(pos) = pending.iter().position(|x| *x == last) {
                cursor = cursor.max(pos + 1);
            }
        }
        if cursor >= pending.len() {
            backup_update(ctx, id, |t| {
                t["status"] = json!("completed");
                t["phase"] = json!("done");
                t["completedAt"] = json!(fmt_cn(now_s()));
            });
            return;
        }
        let mid = pending[cursor] as i32;
        let mut attempt = 0;
        let result = loop {
            attempt += 1;
            match forward_ids(ctx, from, to, &[mid], false, None).await {
                Ok(ids) if !ids.is_empty() => break Ok(()),
                Ok(_) => break Err("转发无结果".to_string()),
                Err(e) => {
                    let es = e.to_string();
                    if let Some(wait) = flood_wait_secs(&es) {
                        // FloodWait：同条等待重试，不计失败不推进游标
                        backup_update(ctx, id, |t| {
                            t["floodWaitSeconds"] = json!(wait);
                            t["floodWaitUntil"] = json!(fmt_cn(now_s() + wait as i64));
                        });
                        delay_ms = (wait * 1200).min(5000);
                        tokio::time::sleep(Duration::from_secs(wait + 1)).await;
                        let st = backup_task(ctx, id)
                            .and_then(|t| t.get("status").and_then(|v| v.as_str())
                                .map(|s| s.to_string()));
                        if matches!(st.as_deref(), Some("paused") | Some("cancelled")) {
                            return;
                        }
                        continue;
                    }
                    if attempt >= 3 { break Err(es); }
                    tokio::time::sleep(Duration::from_secs(attempt)).await;
                }
            }
        };
        match result {
            Ok(()) => {
                delay_ms = ((delay_ms as f64 * 0.95) as u64).max(100);
                backup_update(ctx, id, |t| {
                    let p = t.get("processedMessages").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
                    t["processedMessages"] = json!(p);
                    t["cursorIndex"] = json!(cursor + 1);
                    t["lastMessageId"] = json!(mid);
                    t["floodWaitUntil"] = Value::Null;
                });
            }
            Err(es) => {
                backup_update(ctx, id, |t| {
                    let f = t.get("failedMessages").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
                    t["failedMessages"] = json!(f);
                    if let Some(a) = t["failedIds"].as_array_mut() { a.push(json!(mid)); }
                    if let Some(a) = t["failures"].as_array_mut() {
                        a.push(json!({"id": mid, "error": es, "at": fmt_cn(now_s())}));
                        if a.len() > 200 {
                            let drain = a.len() - 200;
                            a.drain(..drain);
                        }
                    }
                    t["cursorIndex"] = json!(cursor + 1);
                    t["lastMessageId"] = json!(mid);
                });
            }
        }
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
}
struct ShiftPlugin;
#[async_trait]
impl Plugin for ShiftPlugin {
    fn name(&self) -> &'static str { "shift" }
    fn desc(&self) -> &'static str { "消息转发与定向备份" }
    fn commands(&self) -> &'static [&'static str] { &["shift", "shiftbackup"] }
    fn help(&self) -> String { SHIFT_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        shift_cmd(ctx, cmd).await
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        shift_on_message(ctx, msg).await
    }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        // recover：running/pending 改回 queued 并恢复排队，paused 保持暂停
        let mut db = shift_load(ctx);
        let mut recovered = false;
        if let Some(backups) = db["backups"].as_object_mut() {
            for (_, t) in backups.iter_mut() {
                if matches!(t.get("status").and_then(|v| v.as_str()),
                            Some("running") | Some("pending")) {
                    t["status"] = json!("queued");
                    recovered = true;
                }
            }
        }
        if recovered { shift_save(ctx, &db); }
        shift_backup_kick(ctx.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------- soutu

const SOUTU_HELP: &str = "<b>搜图</b>\n\n回复一张图片发送 <code>.soutu</code>，生成 Google Lens / Yandex 搜图链接\n图片上传到 0x0.st，有效期约 30 天";

async fn soutu_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    if args == "help" || args == "h" {
        ed(msg, SOUTU_HELP).await;
        return Ok(());
    }
    if !args.is_empty() {
        ed(msg, &format!("❌ 未知参数：{}\n\n{SOUTU_HELP}", esc(args))).await;
        return Ok(());
    }
    let Some(reply) = replied(msg).await else {
        ed(msg, &format!("❌ 请回复一张图片使用\n\n{SOUTU_HELP}")).await;
        return Ok(());
    };
    if !matches!(reply.media(), Some(Media::Photo(_))) {
        ed(msg, "❌ 回复的消息不是图片（文件形式图片不算）").await;
        return Ok(());
    }
    ed(msg, "⏳ 正在上传图片...").await;
    let dir = tmp_dir(ctx, "soutu");
    let file = dir.join(format!("soutu_{}.img", now_ms()));
    if !matches!(reply.download_media(&file).await, Ok(true)) || !file.exists() {
        ed(msg, "❌ 下载图片失败").await;
        return Ok(());
    }
    let bytes = std::fs::read(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    let ext = if bytes.starts_with(&[0xFF, 0xD8]) { "jpg" }
        else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { "png" }
        else if bytes.starts_with(b"GIF") { "gif" }
        else if bytes.len() > 12 && &bytes[8..12] == b"WEBP" { "webp" }
        else { "jpg" };
    // 手写 multipart（reqwest 未启用 multipart feature）
    let boundary = format!("----musegram{}", rand_hex(16));
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"image.{ext}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let resp = tokio::time::timeout(Duration::from_secs(60),
        ctx.http.post("https://0x0.st")
            .header(reqwest::header::USER_AGENT, "curl/8.0.1")
            .header(reqwest::header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"))
            .body(body).send()).await;
    let url = match resp {
        Ok(Ok(r)) => r.text().await.unwrap_or_default().trim().to_string(),
        Ok(Err(e)) => { ed(msg, &format!("❌ 上传失败: {}", esc(&e.to_string()))).await; return Ok(()); }
        Err(_) => { ed(msg, "❌ 上传超时").await; return Ok(()); }
    };
    if !url.starts_with("https://0x0.st/") {
        ed(msg, &format!("❌ 上传失败：{}", esc(&url))).await;
        return Ok(());
    }
    let enc = urlencoding::encode(&url);
    ed(msg, &format!(
        "🔍 <b>搜图链接</b>\n\n图片：{}\nGoogle Lens：https://lens.google.com/uploadbyurl?url={}\nYandex：https://yandex.com/images/search?rpt=imageview&url={}\n\n有效期约 30 天",
        esc(&url), enc, enc)).await;
    Ok(())
}
plugin_struct!(SoutuPlugin, "soutu", "以图搜图链接生成", &["soutu"], soutu_cmd);

// ---------------------------------------------------------------- sticker_to_pic

const STP_HELP: &str = "<b>贴纸转图片</b>\n\n回复贴纸发送 <code>.sticker_to_pic</code>（别名 <code>.stp</code>）\n参数可组合：<code>png</code>、<code>transparent</code>（PNG 透明）、<code>doc</code>（文档发送）\n<code>.stp check</code> 检查 ImageMagick\n依赖系统命令 convert（ImageMagick），不自动装包";

async fn stp_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim().to_lowercase();
    if args == "help" || args == "h" {
        ed(msg, STP_HELP).await;
        return Ok(());
    }
    if args == "check" {
        if which("convert") {
            let (_, out, _) = run_cmd("convert", &["-version"], Duration::from_secs(10))
                .await.unwrap_or_default();
            ed(msg, &format!("✅ ImageMagick 可用\n<code>{}</code>",
                esc(out.lines().next().unwrap_or("")))).await;
        } else {
            ed(msg, "❌ 未安装 ImageMagick（convert）\n请安装：<code>apt install imagemagick</code>").await;
        }
        return Ok(());
    }
    let (mut png, mut transparent, mut doc) = (false, false, false);
    for tok in args.split_whitespace() {
        match tok {
            "png" => png = true,
            "transparent" => { transparent = true; png = true; }
            "doc" => doc = true,
            _ => {
                ed(msg, &format!("❌ 未知参数：{}\n\n{STP_HELP}", esc(tok))).await;
                return Ok(());
            }
        }
    }
    let Some(reply) = replied(msg).await else {
        ed(msg, &format!("❌ 请回复一张贴纸使用\n\n{STP_HELP}")).await;
        return Ok(());
    };
    let Some(sdoc) = doc_of(&reply) else {
        ed(msg, "❌ 回复的消息不是贴纸").await;
        return Ok(());
    };
    if doc_sticker_alt(sdoc).is_none() {
        ed(msg, "❌ 回复的消息不是贴纸").await;
        return Ok(());
    }
    if sdoc.size > 10 * 1024 * 1024 {
        ed(msg, "❌ 贴纸过大（上限 10MB）").await;
        return Ok(());
    }
    if !which("convert") {
        ed(msg, "❌ 未安装 ImageMagick（convert）\n请安装：<code>apt install imagemagick</code>").await;
        return Ok(());
    }
    ed(msg, "⏳ 正在转换...").await;
    let dir = tmp_dir(ctx, "sticker");
    let ts = now_ms();
    let input = dir.join(format!("sticker_{ts}.webp"));
    let fmt = if png { "png" } else { "jpg" };
    let output = dir.join(format!("pic_{ts}.{fmt}"));
    if !matches!(reply.download_media(&input).await, Ok(true)) {
        ed(msg, "❌ 下载贴纸失败").await;
        return Ok(());
    }
    let mut cargs: Vec<String> = vec![
        "-limit".into(), "memory".into(), "256MiB".into(),
        "-limit".into(), "map".into(), "512MiB".into(),
        input.to_string_lossy().to_string(),
    ];
    if !(png && transparent) {
        cargs.push("-background".into());
        cargs.push("white".into());
        cargs.push("-alpha".into());
        cargs.push("remove".into());
        if !png {
            cargs.push("-alpha".into());
            cargs.push("off".into());
        }
    }
    cargs.push(output.to_string_lossy().to_string());
    let arg_refs: Vec<&str> = cargs.iter().map(|s| s.as_str()).collect();
    let res = run_cmd("convert", &arg_refs, Duration::from_secs(30)).await;
    let _ = std::fs::remove_file(&input);
    match res {
        Ok((0, _, _)) if output.exists() => {
            let peer = msg_peer_ref(msg).await;
            let sent = if doc {
                send_doc_to(ctx, peer, &output, "").await
            } else {
                send_photo_to(ctx, peer, &output, "").await
            };
            let _ = std::fs::remove_file(&output);
            match sent {
                Ok(_) => { let _ = msg.delete().await; }
                Err(e) => ed(msg, &format!("❌ 发送失败: {}", esc(&e.to_string()))).await,
            }
        }
        Ok((_, _, err)) => {
            let _ = std::fs::remove_file(&output);
            ed(msg, &format!("❌ 转换失败: {}", esc(err.trim()))).await;
        }
        Err(e) => ed(msg, &format!("❌ 转换失败: {}", esc(&e.to_string()))).await,
    }
    Ok(())
}
plugin_struct!(StpPlugin, "sticker_to_pic", "贴纸转图片", &["sticker_to_pic", "stp"], stp_cmd);

// ---------------------------------------------------------------- sunremove

async fn sunremove_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let peer = msg_peer_ref(msg).await;
    if peer.id.kind() != PeerKind::Channel {
        ed(msg, "❌ 只能在超级群/频道中使用").await;
        return Ok(());
    }
    ed(msg, "⏳ 正在收集被封禁用户...").await;
    // 先收集全部（每页 200、上限 10000），再逐个解除，防 offset 跳过
    let mut kicked: Vec<i64> = Vec::new();
    let mut offset = 0i32;
    loop {
        let res = ctx.client.invoke(&functions::channels::GetParticipants {
            channel: peer.into(),
            filter: types::ChannelParticipantsKicked { q: String::new() }.into(),
            offset,
            limit: 200,
            hash: 0,
        }).await;
        let participants = match res {
            Ok(enums::channels::ChannelParticipants::Participants(p)) => p.participants,
            Ok(_) => break,
            Err(e) => {
                ed(msg, &format!("❌ 获取封禁列表失败: {}", esc(&e.to_string()))).await;
                return Ok(());
            }
        };
        if participants.is_empty() { break; }
        let page_len = participants.len();
        for p in &participants {
            if let enums::ChannelParticipant::Banned(b) = p {
                // 只解除自己封的
                if b.kicked_by == ctx.me_id {
                    if let enums::Peer::User(u) = &b.peer {
                        kicked.push(u.user_id);
                    }
                }
            }
        }
        offset += page_len as i32;
        if page_len < 200 || kicked.len() >= 10000 { break; }
    }
    if kicked.is_empty() {
        ed(msg, "✅ 没有由你封禁的用户").await;
        return Ok(());
    }
    ed(msg, &format!("⏳ 正在解除 {} 个用户的封禁...", kicked.len())).await;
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
    let (mut ok_count, mut fail_ids) = (0usize, Vec::new());
    for uid in &kicked {
        let participant: enums::InputPeer = PeerId::user_unchecked(*uid)
            .to_ambient_ref().into();
        let mut attempt = 0;
        loop {
            attempt += 1;
            match ctx.client.invoke(&functions::channels::EditBanned {
                channel: peer.into(),
                participant: participant.clone(),
                banned_rights: empty_rights.clone().into(),
            }).await {
                Ok(_) => { ok_count += 1; break; }
                Err(e) => {
                    let es = e.to_string();
                    if let Some(wait) = flood_wait_secs(&es) {
                        if attempt <= 3 {
                            tokio::time::sleep(Duration::from_secs(wait + 1)).await;
                            continue;
                        }
                    }
                    fail_ids.push(*uid);
                    break;
                }
            }
        }
    }
    let mut out = format!("✅ 已解除 {} 个用户的封禁", ok_count);
    if !fail_ids.is_empty() {
        out += &format!("\n❌ 失败 {} 个：{}",
            fail_ids.len(),
            fail_ids.iter().take(10).map(|i| i.to_string()).collect::<Vec<_>>().join(", "));
    }
    ed(msg, &out).await;
    let m = msg.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = m.delete().await;
    });
    Ok(())
}
plugin_struct!(SunremovePlugin, "sunremove", "解除自己封禁的全部用户", &["sunremove"], sunremove_cmd);

// ---------------------------------------------------------------- trace

const TRACE_DB: &str = "assets/trace/db.json";
const TRACE_HELP: &str = "<b>消息追踪（自动 Reaction）</b>\n\n回复某人消息 <code>.trace &lt;表情...&gt;</code> 追踪该用户\n回复已追踪用户 <code>.trace</code> 取消追踪\n<code>.trace kw add &lt;词&gt; &lt;表情&gt;</code> / <code>kw del &lt;词&gt;</code> 关键字追踪\n<code>.trace status</code> 状态\n<code>.trace log true|false</code> 回执保留；<code>.trace big true|false</code> 大动画\n<code>.trace clean confirm</code> 清名单；<code>.trace reset confirm</code> 全重置";
const TRACE_EMOJIS: &[&str] = &["👍", "👎", "❤️", "🔥", "🥰", "👏", "😁", "🤔", "🤯", "😱",
    "🤬", "😢", "🎉", "🤩", "🤮", "💩", "🙏", "👌", "🕊", "🤡", "🥱", "🥴", "😍", "🐳",
    "❤️‍🔥", "🌚", "🌭", "💯", "🤣", "⚡️", "🍌", "🏆", "💔", "🤨", "😐", "🍓", "🍾",
    "💋", "🖕", "😈", "😎", "😇", "😤", "🏻‍💻"];

fn trace_load(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(TRACE_DB);
    if !v.is_object() { v = json!({}); }
    let o = v.as_object_mut().unwrap();
    o.entry("users").or_insert(json!({}));
    o.entry("keywords").or_insert(json!({}));
    o.entry("config").or_insert(json!({ "keepLog": true, "big": true }));
    v
}
fn trace_save(ctx: &Ctx, v: &Value) { let _ = ctx.store.set(TRACE_DB, v.clone()); }
/// 从参数文本 + 消息 entities 解析反应列表（标准表情字符串 / 自定义表情 documentId 数字）
fn parse_reactions(text: &str, msg: &Message) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    // 自定义表情优先从 entities 取
    if let Some(entities) = raw_msg(msg).and_then(|m| m.entities.as_ref()) {
        for e in entities {
            if let enums::MessageEntity::CustomEmoji(c) = e {
                out.push(json!(c.document_id));
            }
        }
    }
    let mut rest = text.to_string();
    // 长表情优先匹配（含 ZWJ/变体选择符）
    let mut sorted: Vec<&&str> = TRACE_EMOJIS.iter().collect();
    sorted.sort_by_key(|e| std::cmp::Reverse(e.len()));
    for e in sorted {
        while let Some(pos) = rest.find(e) {
            out.push(json!(e));
            rest.replace_range(pos..pos + e.len(), " ");
        }
    }
    out.truncate(10);
    out
}
async fn trace_receipt(ctx: &Ctx, msg: &Message, text: &str, delay_secs: u64) {
    ed(msg, text).await;
    let keep = trace_load(ctx)["config"].get("keepLog")
        .and_then(|v| v.as_bool()).unwrap_or(true);
    if !keep {
        let m = msg.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
            let _ = m.delete().await;
        });
    }
}
async fn trace_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    let mut db = trace_load(ctx);
    let reply = replied(msg).await;
    if args == "help" || args == "h" {
        ed(msg, TRACE_HELP).await;
        return Ok(());
    }
    let toks: Vec<&str> = args.split_whitespace().collect();
    match toks.first().map(|s| s.to_lowercase()).as_deref() {
        Some("status") => {
            let users = db["users"].as_object().cloned().unwrap_or_default();
            let kws = db["keywords"].as_object().cloned().unwrap_or_default();
            let mut out = format!("👁️ <b>追踪状态</b>\n\n追踪用户（{}）：\n", users.len());
            for (uid, reactions) in &users {
                out += &format!("· <code>{}</code> {}\n", uid,
                    reactions.as_array().map(|a| a.iter()
                        .map(|r| r.as_str().map(|s| s.to_string())
                            .unwrap_or_else(|| format!("[{}]", r)))
                        .collect::<Vec<_>>().join(" ")).unwrap_or_default());
            }
            out += &format!("\n关键字（{}）：\n", kws.len());
            for (kw, reactions) in &kws {
                out += &format!("· {} {}\n", esc(kw),
                    reactions.as_array().map(|a| a.iter()
                        .map(|r| r.as_str().map(|s| s.to_string())
                            .unwrap_or_else(|| format!("[{}]", r)))
                        .collect::<Vec<_>>().join(" ")).unwrap_or_default());
            }
            out += &format!("\n配置：keepLog={} big={}",
                db["config"].get("keepLog").and_then(|v| v.as_bool()).unwrap_or(true),
                db["config"].get("big").and_then(|v| v.as_bool()).unwrap_or(true));
            if out.chars().count() > 3900 {
                out = out.chars().take(3900).collect::<String>() + "\n…（已截断）";
            }
            trace_receipt(ctx, msg, &out, 5).await;
            return Ok(());
        }
        Some("kw") => {
            match toks.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("add") if toks.len() >= 4 => {
                    let kw = toks[2].to_string();
                    if kw.chars().count() > 64 {
                        ed(msg, "❌ 关键字过长（上限 64 字）").await;
                        return Ok(());
                    }
                    if db["keywords"].as_object().map(|o| o.len()).unwrap_or(0) >= 100
                        && db["keywords"].get(&kw).is_none() {
                        ed(msg, "❌ 关键字已达上限 100").await;
                        return Ok(());
                    }
                    let reactions = parse_reactions(&toks[3..].join(" "), msg);
                    if reactions.is_empty() {
                        ed(msg, "❌ 未识别到有效表情").await;
                        return Ok(());
                    }
                    db["keywords"][kw.as_str()] = json!(reactions);
                    trace_save(ctx, &db);
                    trace_receipt(ctx, msg, &format!("✅ 已添加关键字追踪：{}", esc(&kw)), 5).await;
                }
                Some("del") if toks.len() >= 3 => {
                    if let Some(o) = db["keywords"].as_object_mut() { o.remove(toks[2]); }
                    trace_save(ctx, &db);
                    trace_receipt(ctx, msg, &format!("✅ 已删除关键字：{}", esc(toks[2])), 5).await;
                }
                _ => ed(msg, "❌ 用法：<code>.trace kw add &lt;词&gt; &lt;表情&gt;</code> / <code>kw del &lt;词&gt;</code>").await,
            }
            return Ok(());
        }
        Some("clean") if toks.get(1) == Some(&"confirm") => {
            db["users"] = json!({});
            db["keywords"] = json!({});
            trace_save(ctx, &db);
            trace_receipt(ctx, msg, "🧹 已清空追踪名单与关键字（配置保留）", 5).await;
            return Ok(());
        }
        Some("reset") if toks.get(1) == Some(&"confirm") => {
            trace_save(ctx, &json!({
                "users": {}, "keywords": {},
                "config": { "keepLog": true, "big": true } }));
            trace_receipt(ctx, msg, "🧹 已全重置", 5).await;
            return Ok(());
        }
        Some("log") | Some("big") => {
            let key = if toks[0].eq_ignore_ascii_case("log") { "keepLog" } else { "big" };
            match toks.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("true") => db["config"][key] = json!(true),
                Some("false") => db["config"][key] = json!(false),
                _ => {
                    ed(msg, &format!("❌ 用法：<code>.trace {} true|false</code>", toks[0])).await;
                    return Ok(());
                }
            }
            trace_save(ctx, &db);
            trace_receipt(ctx, msg, &format!("✅ {} 已设为 {}", key, toks[1]), 5).await;
            return Ok(());
        }
        _ => {}
    }
    // 回复追踪/取消
    let Some(reply) = reply else {
        ed(msg, TRACE_HELP).await;
        return Ok(());
    };
    let Some(sender) = reply.sender_id().and_then(|p| p.bare_id()) else {
        ed(msg, "❌ 无法识别被回复消息的发送者").await;
        return Ok(());
    };
    if args.is_empty() {
        if let Some(o) = db["users"].as_object_mut() { o.remove(&sender.to_string()); }
        trace_save(ctx, &db);
        trace_receipt(ctx, msg, &format!("✅ 已取消追踪用户 <code>{sender}</code>"), 10).await;
        return Ok(());
    }
    if db["users"].as_object().map(|o| o.len()).unwrap_or(0) >= 200
        && db["users"].get(sender.to_string()).is_none() {
        ed(msg, "❌ 追踪用户已达上限 200").await;
        return Ok(());
    }
    let reactions = parse_reactions(args, msg);
    if reactions.is_empty() {
        ed(msg, "❌ 未识别到有效表情").await;
        return Ok(());
    }
    db["users"][sender.to_string()] = json!(reactions);
    trace_save(ctx, &db);
    let name = reply.sender().and_then(|p| p.name()).unwrap_or("").to_string();
    trace_receipt(ctx, msg, &format!("👁️ 已追踪 {}（<code>{}</code>）",
        esc(&name), sender), 10).await;
    Ok(())
}
async fn trace_on_message(ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
    let sender = msg.sender_id().and_then(|p| p.bare_id());
    if sender == Some(ctx.me_id) { return Ok(()); }
    let db = trace_load(ctx);
    let mut reactions: Option<Vec<Value>> = None;
    if let Some(sid) = sender {
        reactions = db["users"].get(sid.to_string())
            .and_then(|v| v.as_array()).cloned();
    }
    if reactions.is_none() {
        let text = msg.text();
        if !text.is_empty() {
            if let Some(kws) = db["keywords"].as_object() {
                for (kw, r) in kws {
                    if text.contains(kw.as_str()) {
                        reactions = r.as_array().cloned();
                        break;
                    }
                }
            }
        }
    }
    let Some(reactions) = reactions.filter(|r| !r.is_empty()) else { return Ok(()) };
    let big = db["config"].get("big").and_then(|v| v.as_bool()).unwrap_or(true);
    let tl_reactions: Vec<enums::Reaction> = reactions.iter().take(10).filter_map(|r| {
        if let Some(e) = r.as_str() {
            Some(types::ReactionEmoji { emoticon: e.to_string() }.into())
        } else if let Some(id) = r.as_i64()
            .or_else(|| r.as_str().and_then(|s| s.parse().ok())) {
            Some(types::ReactionCustomEmoji { document_id: id }.into())
        } else { None }
    }).collect();
    if tl_reactions.is_empty() { return Ok(()); }
    let peer = msg_peer_ref(msg).await;
    let _ = ctx.client.invoke(&functions::messages::SendReaction {
        big,
        add_to_recent: false,
        peer: peer.into(),
        msg_id: msg.id(),
        reaction: Some(tl_reactions),
    }).await;
    Ok(())
}
struct TracePlugin;
#[async_trait]
impl Plugin for TracePlugin {
    fn name(&self) -> &'static str { "trace" }
    fn desc(&self) -> &'static str { "追踪用户/关键字自动 Reaction" }
    fn commands(&self) -> &'static [&'static str] { &["trace"] }
    fn help(&self) -> String { TRACE_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        trace_cmd(ctx, cmd).await
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        trace_on_message(ctx, msg).await
    }
}

// ---------------------------------------------------------------- sticker

const STICKER_DB: &str = "assets/sticker/config.json";
const STICKER_HELP: &str = "<b>贴纸收藏</b>\n\n回复贴纸 <code>.sticker</code> 保存到默认/自动包\n回复贴纸 <code>.sticker to &lt;包名&gt;</code> 保存到指定包\n<code>.sticker &lt;包名&gt;</code> 设置默认包（不回复时）\n<code>.sticker</code> 查看配置；<code>.sticker cancel</code> 取消默认包";
const STICKER_EMOJI_POOL: &[&str] = &["🙂", "😀", "😄", "😁", "😆", "😅", "🤣", "😂",
    "🙃", "😉", "😊", "😇", "🥰", "😍", "🤩", "😘", "😋", "😛", "😜", "🤪"];

fn sticker_pack_valid(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
async fn sticker_set_info(ctx: &Ctx, name: &str) -> Option<(usize, String)> {
    // 返回 (贴纸数, 标题)
    match ctx.client.invoke(&functions::messages::GetStickerSet {
        stickerset: types::InputStickerSetShortName { short_name: name.to_string() }.into(),
        hash: 0,
    }).await {
        Ok(enums::messages::StickerSet::Set(s)) => {
            let enums::StickerSet::Set(info) = &s.set;
            Some((s.documents.len(), info.title.clone()))
        }
        _ => None,
    }
}
static STICKER_BOT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
/// 通过 @Stickers bot 添加到已有包（串行对话状态机，全局锁防串话）
async fn sticker_add_via_bot(ctx: &Ctx, msg: &Message, reply: &Message,
                             pack: &str, emoji: &str) -> anyhow::Result<()> {
    let lock = STICKER_BOT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    let bot = resolve_target(ctx, "@Stickers", msg).await?;
    let send = |text: String| {
        let c = ctx.clone();
        async move { c.client.send_message(bot.peer, text.as_str()).await }
    };
    let latest_bot_text = |c: Ctx| async move {
        let mut iter = c.client.iter_messages(bot.peer).limit(5);
        while let Ok(Some(m)) = iter.next().await {
            if !m.outgoing() { return m.text().to_string(); }
        }
        String::new()
    };
    send("/addsticker".into()).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    send(pack.to_string()).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let check = latest_bot_text(ctx.clone()).await.to_lowercase();
    if check.contains("invalid") || check.contains("doesn't exist")
        || check.contains("not exist") {
        let _ = send("/cancel".into()).await;
        anyhow::bail!("贴纸包无效或不存在");
    }
    // 转发贴纸消息给 bot
    let from = msg_peer_ref(reply).await;
    ctx.client.forward_messages(bot.peer, &[reply.id()], from).await?;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let check = latest_bot_text(ctx.clone()).await.to_lowercase();
    if check.contains("too long") {
        let _ = send("/cancel".into()).await;
        anyhow::bail!("视频贴纸过长（STICKER_VIDEO_LONG）");
    }
    if check.contains("dimensions") || check.contains("size") && check.contains("invalid") {
        let _ = send("/cancel".into()).await;
        anyhow::bail!("贴纸尺寸不符合要求（PNG_DIMENSIONS）");
    }
    send(emoji.to_string()).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    send("/done".into()).await?;
    Ok(())
}
async fn sticker_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    if args == "help" || args == "h" {
        ed(msg, STICKER_HELP).await;
        return Ok(());
    }
    let mut config = ctx.store.get(STICKER_DB);
    if !config.is_object() { config = json!({}); }
    let reply = replied(msg).await;
    let reply_doc = reply.as_ref().and_then(|r| doc_of(r).cloned());
    let is_sticker_reply = reply_doc.as_ref()
        .map(|d| doc_sticker_alt(d).is_some()).unwrap_or(false);

    if !is_sticker_reply {
        if args.is_empty() {
            let cur = config.get("sticker_default_pack").and_then(|v| v.as_str());
            ed(msg, &format!("🎨 <b>贴纸收藏配置</b>\n默认包：{}\n\n{STICKER_HELP}",
                cur.map(|c| format!("<code>{}</code>", esc(c)))
                    .unwrap_or_else(|| "（未设置，自动生成）".into()))).await;
            return Ok(());
        }
        if args == "cancel" {
            if let Some(o) = config.as_object_mut() { o.remove("sticker_default_pack"); }
            let _ = ctx.store.set(STICKER_DB, config);
            ed(msg, "✅ 已取消默认贴纸包").await;
            return Ok(());
        }
        let pack = args.split_whitespace().next().unwrap_or("");
        if !sticker_pack_valid(pack) {
            ed(msg, "❌ 包名格式错误（字母开头，字母/数字/下划线，≤64）").await;
            return Ok(());
        }
        ed(msg, "⏳ 正在验证贴纸包...").await;
        if sticker_set_info(ctx, pack).await.is_none() {
            ed(msg, &format!("❌ 贴纸包不存在：<code>{}</code>", esc(pack))).await;
            return Ok(());
        }
        config["sticker_default_pack"] = json!(pack);
        let _ = ctx.store.set(STICKER_DB, config);
        ed(msg, &format!("✅ 默认贴纸包已设为 <code>{}</code>", esc(pack))).await;
        return Ok(());
    }

    // 保存贴纸
    let reply = reply.unwrap();
    let doc = reply_doc.unwrap();
    let kind = match doc.mime_type.as_str() {
        "application/x-tgsticker" => "animated",
        "video/webm" => "video",
        _ => "static",
    };
    let emoji = doc_sticker_alt(&doc)
        .filter(|e| !e.is_empty() && e.chars().count() <= 16)
        .unwrap_or_else(|| {
            use rand::Rng;
            STICKER_EMOJI_POOL[rand::thread_rng()
                .gen_range(0..STICKER_EMOJI_POOL.len())].to_string()
        });
    // 目标包：to <包名> > 默认包 > 自动生成
    let toks: Vec<&str> = args.split_whitespace().collect();
    let mut target_pack: Option<String> = None;
    let mut specified = false;
    if toks.len() >= 2 && toks[0].eq_ignore_ascii_case("to") {
        target_pack = Some(toks[1].to_string());
        specified = true;
    } else if let Some(p) = config.get("sticker_default_pack").and_then(|v| v.as_str()) {
        target_pack = Some(p.to_string());
        specified = true;
    }
    ed(msg, "⏳ 正在保存贴纸...").await;
    let pack = match target_pack {
        Some(p) => {
            if !sticker_pack_valid(&p) {
                ed(msg, "❌ 包名格式错误").await;
                return Ok(());
            }
            p
        }
        None => {
            // 按用户名自动生成 <username>_<kind>_<1..50>，找未满 120 的已有包或可创建新包
            let me = ctx.client.get_me().await.ok();
            let username = me.as_ref().and_then(|u| u.username()).map(|s| s.to_string());
            let Some(username) = username else {
                ed(msg, "❌ 无用户名且未设置默认包，请先 <code>.sticker &lt;包名&gt;</code> 设置默认包").await;
                return Ok(());
            };
            let mut found = None;
            for i in 1..=50 {
                let candidate = format!("{username}_{kind}_{i}");
                match sticker_set_info(ctx, &candidate).await {
                    Some((count, _)) if count < 120 => { found = Some(candidate); break; }
                    Some(_) => continue,
                    None => { found = Some(candidate); break; }
                }
            }
            match found {
                Some(p) => p,
                None => {
                    ed(msg, "❌ 自动贴纸包已全部装满（50 个）").await;
                    return Ok(());
                }
            }
        }
    };
    let existing = sticker_set_info(ctx, &pack).await;
    let result: anyhow::Result<String> = async {
        match existing {
            Some((count, _)) => {
                if count >= 120 {
                    anyhow::bail!("贴纸包已满（120 张）");
                }
                sticker_add_via_bot(ctx, msg, &reply, &pack, &emoji).await?;
                Ok(format!("✅ 贴纸已保存到 <code>{}</code>\nhttps://t.me/addstickers/{}",
                    esc(&pack), pack))
            }
            None => {
                let title_suffix = match kind {
                    "animated" => " Animated",
                    "video" => " Video",
                    _ => "",
                };
                let create = ctx.client.invoke(&functions::stickers::CreateStickerSet {
                    masks: false,
                    emojis: false,
                    text_color: false,
                    user_id: enums::InputUser::UserSelf,
                    title: format!("{pack}{title_suffix}"),
                    short_name: pack.clone(),
                    thumb: None,
                    stickers: vec![types::InputStickerSetItem {
                        document: types::InputDocument {
                            id: doc.id,
                            access_hash: doc.access_hash,
                            file_reference: doc.file_reference.clone(),
                        }.into(),
                        emoji: emoji.clone(),
                        mask_coords: None,
                        keywords: None,
                    }.into()],
                    software: None,
                }).await;
                match create {
                    Ok(_) => Ok(format!(
                        "✅ 已创建贴纸包并保存\n<code>{}</code>\nhttps://t.me/addstickers/{}",
                        esc(&pack), pack)),
                    Err(e) => {
                        let s = e.to_string();
                        let m = if s.contains("STICKER_VIDEO_LONG") { "视频贴纸过长" }
                            else if s.contains("PNG_DIMENSIONS") { "贴纸尺寸不符合要求" }
                            else if s.contains("STICKERSET_INVALID") { "贴纸包数据无效" }
                            else if s.contains("PEER_ID_INVALID") { "用户 ID 无效" }
                            else if s.contains("FLOOD_WAIT") { "操作太频繁，请稍后再试" }
                            else { "创建失败" };
                        anyhow::bail!("{m}（{s}）")
                    }
                }
            }
        }
    }.await;
    let _ = specified;
    match result {
        Ok(text) => {
            ed(msg, &text).await;
            let m = msg.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let _ = m.delete().await;
            });
        }
        Err(e) => ed(msg, &format!("❌ 保存失败: {}", esc(&e.to_string()))).await,
    }
    Ok(())
}
plugin_struct!(StickerPlugin, "sticker", "贴纸收藏到贴纸包", &["sticker"], sticker_cmd);

// ---------------------------------------------------------------- speedtest

const SPEEDTEST_HELP: &str = "<b>Speedtest 测速</b>（别名 <code>.st</code>）\n\n<code>.speedtest</code> 自动多候选实测取最优\n<code>.speedtest &lt;服务器ID&gt;</code> 指定服务器测速\n<code>.speedtest list</code> 服务器列表（前 20）\n<code>.speedtest test &lt;ID&gt;</code> TCP ping 可用性\n<code>.speedtest best</code> 按延迟排序前 5\n<code>.speedtest set &lt;ID&gt;</code> / <code>clear</code> 默认服务器\n<code>.speedtest config</code> 查看配置\n<code>.speedtest type photo|sticker|file|txt</code> 结果形式\n<code>.speedtest check</code> 网络检查；<code>diagnose</code> CLI 诊断；<code>fix</code> 修复 CLI；<code>update</code> 更新 CLI\n任意位置加 <code>--system</code>/<code>-s</code> 使用系统 speedtest";

fn speedtest_config(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get("assets/speedtest/speedtest.json");
    if !v.is_object() { v = json!({}); }
    v
}
fn speedtest_cli_path(ctx: &Ctx) -> PathBuf {
    let name = if cfg!(windows) { "speedtest.exe" } else { "speedtest" };
    ctx.root.join("assets/speedtest").join(name)
}
async fn speedtest_download_cli(ctx: &Ctx) -> anyhow::Result<PathBuf> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let file = match (os, arch) {
        ("linux", "x86_64") => "ookla-speedtest-1.3.0-linux-x86_64.tgz",
        ("linux", "aarch64") => "ookla-speedtest-1.3.0-linux-aarch64.tgz",
        ("linux", "arm") => "ookla-speedtest-1.3.0-linux-armhf.tgz",
        ("macos", _) => "ookla-speedtest-1.3.0-macosx-universal.tgz",
        ("windows", _) => "ookla-speedtest-1.3.0-win64.zip",
        _ => anyhow::bail!("不支持的平台 {os}/{arch}，请用 --system 使用系统 speedtest"),
    };
    let url = format!("https://install.speedtest.net/app/cli/{file}");
    let bytes = ctx.http.get(&url).send().await?.bytes().await?;
    // magic 校验
    let is_zip = bytes.starts_with(b"PK");
    let is_gz = bytes.starts_with(&[0x1f, 0x8b]);
    if !is_zip && !is_gz {
        anyhow::bail!("下载内容不是有效的压缩包");
    }
    if let Ok(expected) = std::env::var("SPEEDTEST_SHA256") {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            anyhow::bail!("SHA256 校验失败");
        }
    }
    let dest = speedtest_cli_path(ctx);
    if let Some(parent) = dest.parent() { std::fs::create_dir_all(parent)?; }
    let exe_name = if cfg!(windows) { "speedtest.exe" } else { "speedtest" };
    let mut found: Option<Vec<u8>> = None;
    if is_zip {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec()))?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let name = entry.name().to_string();
            // 防路径穿越：只取 basename 匹配的条目
            if Path::new(&name).file_name().map(|n| n == exe_name).unwrap_or(false) {
                use std::io::Read;
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf)?;
                found = Some(buf);
                break;
            }
        }
    } else {
        let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes.to_vec()));
        let mut archive = tar::Archive::new(decoder);
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_path_buf();
            if path.file_name().map(|n| n == exe_name).unwrap_or(false) {
                use std::io::Read;
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf)?;
                found = Some(buf);
                break;
            }
        }
    }
    let data = found.ok_or_else(|| anyhow::anyhow!("压缩包内未找到 speedtest 可执行文件"))?;
    std::fs::write(&dest, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
    }
    // --version 校验
    let (code, out, _) = run_cmd(&dest.to_string_lossy(), &["--version"],
        Duration::from_secs(15)).await?;
    if code != 0 || !out.to_lowercase().contains("speedtest") {
        anyhow::bail!("下载的 CLI 校验失败");
    }
    Ok(dest)
}
async fn speedtest_ensure_cli(ctx: &Ctx, system: bool) -> anyhow::Result<String> {
    if system {
        if which("speedtest") { return Ok("speedtest".into()); }
        if which("speedtest-cli") { return Ok("speedtest-cli".into()); }
        anyhow::bail!("系统未安装 speedtest / speedtest-cli");
    }
    let path = speedtest_cli_path(ctx);
    if path.exists() {
        return Ok(path.to_string_lossy().to_string());
    }
    Ok(speedtest_download_cli(ctx).await?.to_string_lossy().to_string())
}
async fn speedtest_servers(ctx: &Ctx, cli: &str) -> anyhow::Result<Vec<Value>> {
    let (code, out, err) = run_cmd(cli,
        &["--accept-license", "--accept-gdpr", "-f", "json", "-L"],
        Duration::from_secs(60)).await?;
    if code != 0 {
        anyhow::bail!("获取服务器列表失败: {}", err.trim());
    }
    let v: Value = serde_json::from_str(out.trim())?;
    Ok(v.get("servers").and_then(|s| s.as_array()).cloned().unwrap_or_default())
}
async fn tcp_ping_ms(host: &str, port: u16) -> Option<f64> {
    let start = std::time::Instant::now();
    let addr = format!("{host}:{port}");
    match tokio::time::timeout(Duration::from_secs(3),
        tokio::net::TcpStream::connect(&addr)).await {
        Ok(Ok(_)) => Some(start.elapsed().as_secs_f64() * 1000.0),
        _ => None,
    }
}
async fn speedtest_run_once(cli: &str, server_id: Option<i64>) -> anyhow::Result<Value> {
    let mut args: Vec<String> = vec!["--accept-license".into(), "--accept-gdpr".into(),
        "-f".into(), "json".into()];
    if let Some(id) = server_id {
        args.push("-s".into());
        args.push(id.to_string());
    }
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let (code, out, err) = run_cmd(cli, &arg_refs, Duration::from_secs(120)).await?;
    // 输出可能含多行 JSON，取 type=result 的一行
    for line in out.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if v.get("type").and_then(|t| t.as_str()) == Some("result") {
                return Ok(v);
            }
            if v.get("type").and_then(|t| t.as_str()) == Some("error") {
                anyhow::bail!("{}", v.get("message").and_then(|m| m.as_str())
                    .unwrap_or("测速错误"));
            }
        }
    }
    anyhow::bail!("测速失败（exit {code}）: {}", err.trim())
}
fn speed_mbps(v: &Value, key: &str) -> f64 {
    // bandwidth 单位 bytes/s
    v.get(key).and_then(|d| d.get("bandwidth")).and_then(|b| b.as_f64())
        .unwrap_or(0.0) * 8.0 / 1_000_000.0
}
async fn speedtest_format(ctx: &Ctx, r: &Value, candidates: usize) -> String {
    let server = r.get("server").cloned().unwrap_or(Value::Null);
    let iface = r.get("interface").cloned().unwrap_or(Value::Null);
    let ping = r.get("ping").cloned().unwrap_or(Value::Null);
    let ext_ip = js(&iface, "externalIp");
    let mut ip_info = String::new();
    if !ext_ip.is_empty() {
        if let Ok(resp) = ctx.http.get(format!(
            "http://ip-api.com/json/{ext_ip}?fields=status,country,countryCode,as,isp")).send().await {
            if let Ok(v) = resp.json::<Value>().await {
                if js(&v, "status") == "success" {
                    ip_info = format!("\n🌍 IP 归属：{} {} · {}",
                        js(&v, "countryCode"), js(&v, "country"), js(&v, "as"));
                }
            }
        }
    }
    let iface_name = js(&iface, "name");
    let mtu = std::fs::read_to_string(format!("/sys/class/net/{iface_name}/mtu"))
        .map(|s| s.trim().to_string()).unwrap_or_else(|_| "-".into());
    let (rx, tx) = net_counters();
    let down_bytes = r.get("download").and_then(|d| d.get("bytes"))
        .and_then(|b| b.as_f64()).unwrap_or(0.0);
    let up_bytes = r.get("upload").and_then(|d| d.get("bytes"))
        .and_then(|b| b.as_f64()).unwrap_or(0.0);
    let upload_note = if up_bytes == 0.0 { "\n⚠️ 上传测速无数据" } else { "" };
    format!(
        "🚀 <b>Speedtest 结果</b>\n\n📡 ISP：{}\n🖥️ 节点：{}（{}，{}）\n🔌 连接：{} · 网卡 {} · MTU {}\n🏓 Ping：{:.1} ms（jitter {:.1} ms）\n⬇️ 下载：<b>{:.2} Mbps</b>（{:.1} MB）\n⬆️ 上传：<b>{:.2} Mbps</b>（{:.1} MB）{}\n📊 网卡累计 RX {:.1} GB / TX {:.1} GB{}\n🕐 时间：{}{}",
        esc(js(r, "isp")),
        esc(js(&server, "name")), esc(js(&server, "location")), esc(js(&server, "country")),
        esc(ext_ip), esc(iface_name), mtu,
        jf(&ping, "latency"), jf(&ping, "jitter"),
        speed_mbps(r, "download"), down_bytes / 1_000_000.0,
        speed_mbps(r, "upload"), up_bytes / 1_000_000.0, upload_note,
        rx as f64 / 1e9, tx as f64 / 1e9, ip_info,
        fmt_cn(now_s()),
        if candidates > 1 { format!("\n🎯 候选实测 {candidates} 个节点取最优") } else { String::new() })
}
fn net_counters() -> (u64, u64) {
    let Ok(text) = std::fs::read_to_string("/proc/net/dev") else { return (0, 0) };
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else { continue };
        if name.trim() == "lo" { continue; }
        let cols: Vec<u64> = rest.split_whitespace()
            .map(|s| s.parse().unwrap_or(0)).collect();
        if cols.len() >= 9 {
            rx += cols[0];
            tx += cols[8];
        }
    }
    (rx, tx)
}
async fn speedtest_send_result(ctx: &Ctx, msg: &Message, r: &Value,
                               text: &str, preferred: &str) {
    let order: Vec<&str> = match preferred {
        "sticker" => vec!["sticker", "photo", "file", "txt"],
        "file" => vec!["file", "photo", "sticker", "txt"],
        "txt" => vec!["txt"],
        _ => vec!["photo", "sticker", "file", "txt"],
    };
    let result_url = r.get("result").and_then(|x| x.get("url"))
        .and_then(|u| u.as_str()).unwrap_or("").to_string();
    let peer = msg_peer_ref(msg).await;
    for kind in order {
        if kind == "txt" {
            ed(msg, text).await;
            return;
        }
        if result_url.is_empty() { continue; }
        // 下载结果图（原版 sharp 圆角边框，Rust 无 sharp，降级原图）
        let img_url = format!("{result_url}.png");
        let Ok(resp) = ctx.http.get(&img_url).send().await else { continue };
        let Ok(bytes) = resp.bytes().await else { continue };
        let dir = tmp_dir(ctx, "speedtest");
        let img = dir.join(format!("result_{}.png", now_ms()));
        if std::fs::write(&img, &bytes).is_err() { continue; }
        let sent: anyhow::Result<()> = match kind {
            "photo" => send_photo_to(ctx, peer, &img, text).await.map(|_| ()),
            "file" => send_doc_to(ctx, peer, &img, text).await.map(|_| ()),
            "sticker" => {
                // convert 转 512x512 webp + sticker 属性；无 convert 则降级
                if which("convert") {
                    let webp = dir.join(format!("result_{}.webp", now_ms()));
                    let ok = run_cmd("convert", &[
                        img.to_string_lossy().as_ref(), "-resize", "512x512",
                        webp.to_string_lossy().as_ref()],
                        Duration::from_secs(30)).await
                        .map(|(c, _, _)| c == 0 && webp.exists()).unwrap_or(false);
                    if ok {
                        let uploaded = ctx.client.upload_file(&webp).await;
                        let _ = std::fs::remove_file(&webp);
                        match uploaded {
                            Ok(up) => ctx.client.send_message(peer,
                                InputMessage::new().text("")
                                    .media(types::InputMediaUploadedDocument {
                                        nosound_video: false,
                                        force_file: false,
                                        spoiler: false,
                                        file: up.raw,
                                        thumb: None,
                                        mime_type: "image/webp".into(),
                                        attributes: vec![
                                            types::DocumentAttributeSticker {
                                                mask: false, alt: "🚀".into(),
                                                stickerset: enums::InputStickerSet::Empty,
                                                mask_coords: None,
                                            }.into(),
                                            types::DocumentAttributeFilename {
                                                file_name: "sticker.webp".into(),
                                            }.into(),
                                        ],
                                        stickers: None,
                                        video_cover: None,
                                        video_timestamp: None,
                                        ttl_seconds: None,
                                    })).await.map(|_| ()).map_err(|e| anyhow::anyhow!(e.to_string())),
                            Err(e) => Err(anyhow::anyhow!(e.to_string())),
                        }
                    } else {
                        Err(anyhow::anyhow!("webp 转换失败"))
                    }
                } else {
                    Err(anyhow::anyhow!("无 ImageMagick，无法转 sticker"))
                }
            }
            _ => unreachable!(),
        };
        let _ = std::fs::remove_file(&img);
        if sent.is_ok() {
            if kind == "sticker" {
                ed(msg, text).await;
            } else {
                let _ = msg.delete().await;
            }
            return;
        }
    }
    ed(msg, text).await;
}
// ---------------------------------------------------------------- speedlink
// 多服务器测速（.speedlink/.sl），语义对齐 src/utils/speedlinkCore.ts：
// 服务器列表存 assets/speedlink/servers.db（原 better-sqlite3 表 servers，
// Rust 无 rusqlite，经 python3 sqlite3 读写同一文件，与 remote_a/b 先例
// 同法；切回 TS 版数据互通）；密码 AES-256-CBC 加密存 credentials
// （key=assets/speedlink/secret.key 的 32 字符 hex 串字节，iv:cipher hex，
// 与 Node crypto.createCipheriv 完全兼容，AES 自实现无新依赖）；
// 测速方法：远程 ssh/sshpass -e（SSHPASS 环境变量）到目标机跑其
// `speedtest --accept-license --accept-gdpr -f json`，本机跑
// assets/speedlink/speedtest（Ookla CLI 1.2.0，缺失自动下载校验）；
// 输出 caption 与原版逐行一致，结果图 result.url+".png"（原版 sharp 圆角
// 填充无对应库，降级原图，与本文件 speedtest 同处理）。

const SPEEDLINK_HELP: &str = r#"
本插件可以对本机或多台远程服务器进行网络速度测试，并支持保存和管理服务器配置。

<b>⚠️ 远程服务器要求</b>
为了测试远程服务器，您必须首先在该服务器上安装 <b>Ookla Speedtest CLI</b>。
- <b>Debian/Ubuntu 系统:</b>
<pre><code>curl -sL https://packagecloud.io/install/repositories/ookla/speedtest-cli/script.deb.sh | sudo bash
sudo apt-get install speedtest</code></pre>
- <b>CentOS/RHEL 系统:</b>
<pre><code>curl -sL https://packagecloud.io/install/repositories/ookla/speedtest-cli/script.rpm.sh | sudo bash
sudo yum install speedtest</code></pre>
---
<b>服务器管理指令:</b>

- <b>添加服务器 (密码认证):</b>
  <code>sl add &lt;别名&gt; &lt;user@host:port&gt; password &lt;密码&gt;</code>
  <i>示例:</i> <code>sl add 东京-甲骨文 root@1.2.3.4:22 password MyPassword123</code>

- <b>添加服务器 (密钥认证):</b>
  <code>sl add &lt;别名&gt; &lt;user@host:port&gt; key &lt;私钥路径&gt;</code>
  <i>注意: 私钥路径是指在<b>运行Musegram的服务器上</b>的绝对路径。</i>
  <i>示例:</i> <code>sl add 法兰克福-谷歌 ubuntu@5.6.7.8:22 key /root/.ssh/id_rsa</code>

- <b>查看服务器列表:</b> <code>sl list</code>
- <b>删除服务器:</b> <code>sl del &lt;显示序号&gt;</code>
- <b>🆕 修改别名:</b> <code>sl rename &lt;显示序号&gt; &lt;新别名&gt;</code>
---
<b>执行测速指令:</b>

- <b>远程测速:</b> <code>sl &lt;显示序号&gt;</code>
- <b>本机测速:</b> <code>sl</code>
- <b>多服务器测速:</b> <code>sl 1 3 5</code>
- <b>全部测速:</b> <code>sl all</code>
- <b>🆕 排除测速:</b> <code>sl all no &lt;序号1&gt; &lt;序号2&gt;</code>
---
<b>配置指令:</b>

- <b>设置超时时间:</b> <code>sl timeout &lt;秒数&gt;</code>
  <i>示例:</i> <code>sl timeout 60</code> (设置60秒超时)
  <i>默认值: 300秒 (5分钟)</i>
- <b>查看当前超时:</b> <code>sl timeout</code>
---
<b>备份与恢复:</b>

- <b>备份:</b> <code>sl backup</code>
  (将数据备份到您的收藏夹)

- <b>恢复:</b> 回复备份文件, 发送 <code>sl restore confirm</code>
  (此操作将覆盖现有数据, 请谨慎使用)
"#;

#[derive(Clone)]
struct SlServer {
    id: i64, name: String, host: String, port: i64,
    username: String, auth_method: String, credentials: String,
}
fn sl_assets(ctx: &Ctx) -> PathBuf {
    let d = ctx.root.join("assets/speedlink");
    let _ = std::fs::create_dir_all(&d);
    d
}
fn sl_chmod600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}
fn sl_timeout_ms(ctx: &Ctx) -> u64 {
    std::fs::read_to_string(sl_assets(ctx).join("config.json")).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("timeout").and_then(|t| t.as_u64()))
        .filter(|t| *t > 0).unwrap_or(300_000)
}
fn sl_save_timeout(ctx: &Ctx, ms: u64) {
    let path = sl_assets(ctx).join("config.json");
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    v["timeout"] = json!(ms);
    if std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default()).is_ok() {
        sl_chmod600(&path);
    }
}
fn sl_key(ctx: &Ctx) -> String {
    let path = sl_assets(ctx).join("secret.key");
    if let Ok(k) = std::fs::read_to_string(&path) {
        sl_chmod600(&path);
        return k;
    }
    use rand::RngCore;
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    let key: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    let _ = std::fs::write(&path, &key);
    sl_chmod600(&path);
    key
}
// --- AES-256（FIPS-197 自实现，S-box 由 GF(2^8) 求逆+仿射变换生成）---
fn sl_gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    while b != 0 {
        if b & 1 != 0 { r ^= a; }
        a = if a & 0x80 != 0 { (a << 1) ^ 0x1b } else { a << 1 };
        b >>= 1;
    }
    r
}
fn sl_sbox() -> ([u8; 256], [u8; 256]) {
    let mut s = [0u8; 256];
    let mut inv = [0u8; 256];
    for i in 0..256usize {
        let x = i as u8;
        let mut y = 0u8;
        if x != 0 {
            // x^254 = x^-1
            let (mut base, mut exp, mut acc) = (x, 254u32, 1u8);
            while exp > 0 {
                if exp & 1 == 1 { acc = sl_gf_mul(acc, base); }
                base = sl_gf_mul(base, base);
                exp >>= 1;
            }
            y = acc;
        }
        let v = y ^ y.rotate_left(1) ^ y.rotate_left(2) ^ y.rotate_left(3)
            ^ y.rotate_left(4) ^ 0x63;
        s[i] = v;
        inv[v as usize] = x;
    }
    (s, inv)
}
fn sl_aes256_round_keys(key: &[u8]) -> [[u8; 16]; 15] {
    let (sbox, _) = sl_sbox();
    let mut w = [[0u8; 4]; 60];
    for i in 0..8 { w[i].copy_from_slice(&key[i * 4..i * 4 + 4]); }
    let mut rcon = 1u8;
    for i in 8..60 {
        let mut t = w[i - 1];
        if i % 8 == 0 {
            t = [sbox[t[1] as usize] ^ rcon, sbox[t[2] as usize],
                 sbox[t[3] as usize], sbox[t[0] as usize]];
            rcon = sl_gf_mul(rcon, 2);
        } else if i % 8 == 4 {
            t = [sbox[t[0] as usize], sbox[t[1] as usize],
                 sbox[t[2] as usize], sbox[t[3] as usize]];
        }
        for j in 0..4 { w[i][j] = w[i - 8][j] ^ t[j]; }
    }
    let mut rk = [[0u8; 16]; 15];
    for (r, round) in rk.iter_mut().enumerate() {
        for c in 0..4 { round[c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]); }
    }
    rk
}
fn sl_aes_block(input: &[u8; 16], rk: &[[u8; 16]; 15], encrypt: bool) -> [u8; 16] {
    let (sbox, inv_sbox) = sl_sbox();
    let mut st = *input;
    let add_rk = |st: &mut [u8; 16], r: usize| {
        for i in 0..16 { st[i] ^= rk[r][i]; }
    };
    let shift = |st: &mut [u8; 16], inv: bool| {
        let old = *st;
        for row in 0..4 {
            for col in 0..4 {
                let src = if inv { (col + 4 - row) % 4 } else { (col + row) % 4 };
                st[col * 4 + row] = old[src * 4 + row];
            }
        }
    };
    let mix = |st: &mut [u8; 16], inv: bool| {
        for c in 0..4 {
            let a = [st[c * 4], st[c * 4 + 1], st[c * 4 + 2], st[c * 4 + 3]];
            let m = |x: u8, y: u8| sl_gf_mul(x, y);
            let out = if inv {
                [m(a[0], 14) ^ m(a[1], 11) ^ m(a[2], 13) ^ m(a[3], 9),
                 m(a[0], 9) ^ m(a[1], 14) ^ m(a[2], 11) ^ m(a[3], 13),
                 m(a[0], 13) ^ m(a[1], 9) ^ m(a[2], 14) ^ m(a[3], 11),
                 m(a[0], 11) ^ m(a[1], 13) ^ m(a[2], 9) ^ m(a[3], 14)]
            } else {
                [m(a[0], 2) ^ m(a[1], 3) ^ a[2] ^ a[3],
                 a[0] ^ m(a[1], 2) ^ m(a[2], 3) ^ a[3],
                 a[0] ^ a[1] ^ m(a[2], 2) ^ m(a[3], 3),
                 m(a[0], 3) ^ a[1] ^ a[2] ^ m(a[3], 2)]
            };
            st[c * 4..c * 4 + 4].copy_from_slice(&out);
        }
    };
    if encrypt {
        add_rk(&mut st, 0);
        for r in 1..14 {
            for b in st.iter_mut() { *b = sbox[*b as usize]; }
            shift(&mut st, false);
            mix(&mut st, false);
            add_rk(&mut st, r);
        }
        for b in st.iter_mut() { *b = sbox[*b as usize]; }
        shift(&mut st, false);
        add_rk(&mut st, 14);
    } else {
        add_rk(&mut st, 14);
        for r in (1..14).rev() {
            shift(&mut st, true);
            for b in st.iter_mut() { *b = inv_sbox[*b as usize]; }
            add_rk(&mut st, r);
            mix(&mut st, true);
        }
        shift(&mut st, true);
        for b in st.iter_mut() { *b = inv_sbox[*b as usize]; }
        add_rk(&mut st, 0);
    }
    st
}
fn sl_hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
fn sl_unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 { return None; }
    (0..s.len()).step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}
fn sl_encrypt(ctx: &Ctx, plain: &str) -> String {
    use rand::RngCore;
    let key = sl_key(ctx);
    let rk = sl_aes256_round_keys(key.as_bytes());
    let mut iv = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut iv);
    let mut data = plain.as_bytes().to_vec();
    let pad = 16 - data.len() % 16;
    data.extend(std::iter::repeat(pad as u8).take(pad));
    let mut prev = iv;
    let mut out = Vec::new();
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        for i in 0..16 { block[i] = chunk[i] ^ prev[i]; }
        prev = sl_aes_block(&block, &rk, true);
        out.extend_from_slice(&prev);
    }
    format!("{}:{}", sl_hex(&iv), sl_hex(&out))
}
fn sl_decrypt(ctx: &Ctx, text: &str) -> Result<String, String> {
    let err = || "Failed to decrypt credentials. The key file may have been changed/deleted.".to_string();
    let (iv_hex, cipher_hex) = text.split_once(':').ok_or_else(err)?;
    let iv = sl_unhex(iv_hex).filter(|v| v.len() == 16).ok_or_else(err)?;
    let cipher = sl_unhex(cipher_hex)
        .filter(|v| !v.is_empty() && v.len() % 16 == 0).ok_or_else(err)?;
    let key = sl_key(ctx);
    if key.len() != 32 { return Err(err()); }
    let rk = sl_aes256_round_keys(key.as_bytes());
    let mut prev: [u8; 16] = iv.try_into().map_err(|_| err())?;
    let mut out = Vec::new();
    for chunk in cipher.chunks_exact(16) {
        let block: [u8; 16] = chunk.try_into().map_err(|_| err())?;
        let dec = sl_aes_block(&block, &rk, false);
        for i in 0..16 { out.push(dec[i] ^ prev[i]); }
        prev = block;
    }
    let pad = *out.last().ok_or_else(err)? as usize;
    if pad == 0 || pad > 16 || pad > out.len()
        || out[out.len() - pad..].iter().any(|b| *b as usize != pad) {
        return Err(err());
    }
    out.truncate(out.len() - pad);
    String::from_utf8(out).map_err(|_| err())
}
// --- servers.db（python3 sqlite3，payload 经 stdin）---
async fn sl_db(db_path: &Path, payload: Value) -> Result<Value, String> {
    if !which("python3") {
        return Err("需要 python3（sqlite3 模块）读写 servers.db，系统未找到 python3".into());
    }
    let script = r#"
import sqlite3,sys,json
db=sys.argv[1]
req=json.load(sys.stdin)
op=req.get('op')
try:
    con=sqlite3.connect(db)
    con.row_factory=sqlite3.Row
    if op=='check':
        ok=con.execute('PRAGMA integrity_check').fetchone()[0]
        tbl=con.execute("SELECT name FROM sqlite_master WHERE type='table' AND name='servers'").fetchone()
        cnt=con.execute('SELECT COUNT(*) FROM servers').fetchone()[0] if tbl else -1
        print(json.dumps({'ok':ok=='ok' and tbl is not None,'count':cnt})); sys.exit(0)
    con.execute('CREATE TABLE IF NOT EXISTS servers (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, host TEXT NOT NULL, port INTEGER NOT NULL, username TEXT NOT NULL, auth_method TEXT NOT NULL, credentials TEXT NOT NULL)')
    if op=='list':
        rows=[dict(r) for r in con.execute('SELECT * FROM servers ORDER BY id')]
        print(json.dumps({'servers':rows}))
    elif op=='insert':
        con.execute('INSERT INTO servers (name, host, port, username, auth_method, credentials) VALUES (?,?,?,?,?,?)',
            (req['name'],req['host'],req['port'],req['username'],req['auth_method'],req['credentials']))
        con.commit(); print(json.dumps({'ok':True}))
    elif op=='delete':
        cur=con.execute('DELETE FROM servers WHERE id=?',(req['id'],)); con.commit()
        print(json.dumps({'changes':cur.rowcount}))
    elif op=='rename':
        con.execute('UPDATE servers SET name=? WHERE id=?',(req['name'],req['id'])); con.commit()
        print(json.dumps({'ok':True}))
    else:
        print(json.dumps({'error':'unknown op'}))
except Exception as e:
    print(json.dumps({'error':str(e)}))
"#;
    let (code, out, err) = run_cmd_stdin("python3",
        &["-c", script, &db_path.to_string_lossy()],
        payload.to_string().as_bytes(), Duration::from_secs(30)).await
        .map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(out.trim())
        .map_err(|_| format!("servers.db 操作失败（exit {code}）: {}", err.trim()))?;
    if let Some(e) = v.get("error").and_then(|x| x.as_str()) {
        return Err(e.to_string());
    }
    Ok(v)
}
async fn sl_servers(ctx: &Ctx) -> Result<Vec<SlServer>, String> {
    let v = sl_db(&sl_assets(ctx).join("servers.db"), json!({"op": "list"})).await?;
    Ok(v.get("servers").and_then(|s| s.as_array()).map(|arr| arr.iter().map(|r| SlServer {
        id: r.get("id").and_then(|x| x.as_i64()).unwrap_or(0),
        name: js(r, "name").into(), host: js(r, "host").into(),
        port: r.get("port").and_then(|x| x.as_i64()).unwrap_or(0),
        username: js(r, "username").into(),
        auth_method: js(r, "auth_method").into(),
        credentials: js(r, "credentials").into(),
    }).collect()).unwrap_or_default())
}
fn sl_sanitize(ctx: &Ctx, error: &str, server: Option<&SlServer>) -> String {
    // 对齐 sanitizeErrorMessage：密码/IP/IPv6/密钥路径/用户名打码
    let mut s = error.to_string();
    let reps: [(&str, &str); 5] = [
        (r"(?i)sshpass -p '[^']*'", "sshpass -p '***'"),
        (r"(?i)password[:\s]+\S+", "password: ***"),
        (r"\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}", "***.***.***.***"),
        (r"([0-9a-fA-F]{1,4}:){2,}[0-9a-fA-F:.]+", "***:***:***:***"),
        (r"(?i)ssh -i [^\s]+", "ssh -i ***"),
    ];
    for (pat, rep) in reps {
        if let Ok(re) = regex::Regex::new(pat) {
            s = re.replace_all(&s, rep).to_string();
        }
    }
    if let Ok(re) = regex::Regex::new(r"\b[a-zA-Z0-9_-]+@") {
        s = re.replace_all(&s, "***@").to_string();
    }
    if let Some(sv) = server {
        if !sv.host.is_empty() { s = s.replace(&sv.host, "***"); }
        if !sv.username.is_empty() { s = s.replace(&sv.username, "***"); }
        if sv.auth_method == "password" {
            if let Ok(pw) = sl_decrypt(ctx, &sv.credentials) {
                if !pw.is_empty() { s = s.replace(&pw, "***"); }
            }
        }
    }
    s
}
fn sl_unit_convert(bytes: f64, is_bytes: bool) -> String {
    let units: [&str; 5] = if is_bytes {
        ["B", "KB", "MB", "GB", "TB"]
    } else {
        ["bps", "Kbps", "Mbps", "Gbps", "Tbps"]
    };
    let mut value = if is_bytes { bytes } else { bytes * 8.0 };
    let mut idx = 0usize;
    while value >= 1000.0 && idx < units.len() - 1 {
        value /= 1000.0;
        idx += 1;
    }
    let rounded = (value * 100.0).round() / 100.0;
    let num = if rounded.fract() == 0.0 {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded:.2}").trim_end_matches('0').trim_end_matches('.').to_string()
    };
    format!("{num}{}", units[idx])
}
async fn sl_ip_api(ctx: &Ctx, ip: &str) -> (String, String) {
    let Ok(resp) = ctx.http.get(format!(
        "http://ip-api.com/json/{ip}?fields=as,countryCode")).send().await else {
        return (String::new(), String::new());
    };
    let Ok(v) = resp.json::<Value>().await else {
        return (String::new(), String::new());
    };
    let as_info = js(&v, "as").split_whitespace().next().unwrap_or("").to_string();
    let cc = js(&v, "countryCode").to_uppercase();
    let flag: String = cc.chars()
        .filter_map(|c| char::from_u32(127397 + c as u32)).collect();
    (as_info, flag)
}
async fn sl_run(prog: &str, args: &[String], env: Option<(&str, &str)>,
                timeout: Duration) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some((k, v)) = env { cmd.env(k, v); }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    let out = tokio::time::timeout(timeout, child.wait_with_output()).await
        .map_err(|_| format!("{prog} timed out after {}ms", timeout.as_millis()))?
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if out.status.success() {
        Ok(stdout)
    } else if !stderr.trim().is_empty() {
        Err(stderr)
    } else {
        Err(format!("{prog} exited with code {}: {stdout}",
                    out.status.code().unwrap_or(-1)))
    }
}
async fn sl_download_cli(ctx: &Ctx) -> Result<PathBuf, String> {
    // 对齐 downloadCli：Ookla 1.2.0、gzip 魔数、SHA256 环境钉版、包内路径安全
    let dest = sl_assets(ctx).join("speedtest");
    if dest.exists() { return Ok(dest); }
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64", "aarch64" => "aarch64", "arm" => "armhf",
        other => return Err(format!("Unsupported platform for auto-download: linux/{other}")),
    };
    if std::env::consts::OS != "linux" {
        return Err(format!("Unsupported platform for auto-download: {}", std::env::consts::OS));
    }
    let file = format!("ookla-speedtest-1.2.0-linux-{arch}.tgz");
    let url = format!("https://install.speedtest.net/app/cli/{file}");
    let resp = tokio::time::timeout(Duration::from_secs(120), ctx.http.get(&url).send())
        .await.map_err(|_| "Speedtest CLI 下载超时".to_string())?
        .map_err(|e| e.to_string())?;
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > 100 * 1024 * 1024 {
        return Err("Speedtest CLI 下载文件超过 100MB，已中止".into());
    }
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Err("Speedtest CLI 下载文件格式校验失败，已中止".into());
    }
    if let Ok(pinned) = std::env::var("SPEEDLINK_SPEEDTEST_SHA256") {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(pinned.trim()) {
            return Err("Speedtest CLI SHA256 与 SPEEDLINK_SPEEDTEST_SHA256 不一致，已中止".into());
        }
    }
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes.to_vec()));
    let mut archive = tar::Archive::new(decoder);
    let mut found: Option<Vec<u8>> = None;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
        if path.is_absolute()
            || path.components().any(|c| c == std::path::Component::ParentDir) {
            return Err("Speedtest CLI 压缩包包含不安全路径，已中止".into());
        }
        if path.file_name().map(|n| n == "speedtest").unwrap_or(false) {
            use std::io::Read;
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            found = Some(buf);
            break;
        }
    }
    let data = found.ok_or("Speedtest CLI 解压后未找到可执行文件")?;
    std::fs::write(&dest, data).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
    }
    match run_cmd(&dest.to_string_lossy(), &["--version"], Duration::from_secs(10)).await {
        Ok((0, out, _)) if out.to_lowercase().contains("speedtest") => Ok(dest),
        _ => {
            let _ = std::fs::remove_file(&dest);
            Err("Speedtest CLI 版本校验失败，已删除".into())
        }
    }
}
/// 单次测速：server=None 本机；Some 远程 ssh。返回 (result json, 耗时秒)。
async fn sl_one(ctx: &Ctx, server: Option<&SlServer>, timeout: Duration,
                status: Option<&Message>) -> Result<(Value, f64), String> {
    let speedtest_args: Vec<String> = ["--accept-license", "--accept-gdpr", "-f", "json"]
        .iter().map(|s| s.to_string()).collect();
    let (prog, args, env): (String, Vec<String>, Option<(String, String)>) =
        if let Some(sv) = server {
            let known_hosts = sl_assets(ctx).join("known_hosts");
            let mut ssh_args: Vec<String> = vec![
                "-p".into(), sv.port.to_string(),
                "-o".into(), "StrictHostKeyChecking=accept-new".into(),
                "-o".into(), format!("UserKnownHostsFile={}", known_hosts.display()),
                "-o".into(), "ConnectTimeout=10".into(),
                format!("{}@{}", sv.username, sv.host),
                "speedtest".into(),
            ];
            ssh_args.extend(speedtest_args.iter().cloned());
            if sv.auth_method == "password" {
                if !which("sshpass") {
                    return Err("未找到 sshpass，密码认证测速需要它（apt install sshpass）".into());
                }
                let password = sl_decrypt(ctx, &sv.credentials)?;
                let mut a = vec!["-e".to_string(), "ssh".to_string()];
                a.extend(ssh_args);
                ("sshpass".into(), a, Some(("SSHPASS".into(), password)))
            } else {
                let mut a = vec!["-i".to_string(), sv.credentials.clone()];
                a.extend(ssh_args);
                ("ssh".into(), a, None)
            }
        } else {
            let cli = sl_assets(ctx).join("speedtest");
            if !cli.exists() {
                if let Some(m) = status {
                    ed(m, "本地 Speedtest CLI 不存在，正在为您下载...").await;
                }
                sl_download_cli(ctx).await?;
            }
            (cli.to_string_lossy().to_string(), speedtest_args, None)
        };
    let start = std::time::Instant::now();
    let stdout = sl_run(&prog, &args,
        env.as_ref().map(|(k, v)| (k.as_str(), v.as_str())), timeout).await?;
    let duration = start.elapsed().as_secs_f64();
    let json_start = stdout.find('{')
        .ok_or("Speedtest did not return valid JSON.")?;
    let result: Value = serde_json::from_str(&stdout[json_start..])
        .map_err(|e| e.to_string())?;
    Ok((result, duration))
}
fn sl_caption(header: &str, r: &Value, duration: f64, as_info: &str, flag: &str) -> String {
    let server = r.get("server").cloned().unwrap_or(Value::Null);
    let iface = r.get("interface").cloned().unwrap_or(Value::Null);
    let ping = r.get("ping").cloned().unwrap_or(Value::Null);
    let ext_ip = js(&iface, "externalIp");
    let beijing = chrono::DateTime::parse_from_rfc3339(js(r, "timestamp"))
        .map(|d| (d + chrono::Duration::hours(8)).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default();
    let dl_bw = r.get("download").and_then(|d| d.get("bandwidth"))
        .and_then(|b| b.as_f64()).unwrap_or(0.0);
    let ul_bw = r.get("upload").and_then(|d| d.get("bandwidth"))
        .and_then(|b| b.as_f64()).unwrap_or(0.0);
    let dl_bytes = r.get("download").and_then(|d| d.get("bytes"))
        .and_then(|b| b.as_f64()).unwrap_or(0.0);
    let ul_bytes = r.get("upload").and_then(|d| d.get("bytes"))
        .and_then(|b| b.as_f64()).unwrap_or(0.0);
    let url = r.get("result").and_then(|x| x.get("url"))
        .and_then(|u| u.as_str()).unwrap_or("");
    [
        format!("{header} {flag}"),
        format!("<code>Name</code>  <code>{} {}</code>", esc(js(r, "isp")), as_info),
        format!("<code>Node</code>  <code>{} - {} - {}</code>",
            server.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
            esc(js(&server, "name")), esc(js(&server, "location"))),
        format!("<code>Conn</code>  <code>Multi - IPv{} - {}</code>",
            if ext_ip.contains(':') { "6" } else { "4" }, esc(js(&iface, "name"))),
        format!("<code>Ping</code>  <code>⇔{:.3}ms ±{:.3}ms</code>",
            jf(&ping, "latency"), jf(&ping, "jitter")),
        format!("<code>Rate</code>  <code>↓{} ↑{}</code>",
            sl_unit_convert(dl_bw, false), sl_unit_convert(ul_bw, false)),
        format!("<code>Data</code>  <code>↓{} ↑{}</code>",
            sl_unit_convert(dl_bytes, true), sl_unit_convert(ul_bytes, true)),
        format!("<code>Time</code>  <code>{beijing} (UTC+8)</code>"),
        format!("<code>Used</code>  <code>{duration:.2}s</code>"),
        format!("<code>Link</code>  {}", esc(url)),
    ].join("\n")
}
async fn sl_send_caption(ctx: &Ctx, peer: PeerRef, status: Option<&Message>,
                         caption: &str, result_url: &str, multi: bool) {
    // 结果图优先（原图，无 sharp 圆角）；无图时多服务器编辑状态消息、
    // 单测新发消息（原版多服务器无图分支编辑后又删状态消息丢结果，此处修正）
    let mut sent_photo = false;
    if !result_url.is_empty() {
        if let Ok(resp) = ctx.http.get(format!("{result_url}.png")).send().await {
            if let Ok(bytes) = resp.bytes().await {
                let img = tmp_dir(ctx, "speedtest")
                    .join(format!("speedlink_{}.png", now_ms()));
                if std::fs::write(&img, &bytes).is_ok() {
                    sent_photo = send_photo_to(ctx, peer, &img, caption).await.is_ok();
                    let _ = std::fs::remove_file(&img);
                }
            }
        }
    }
    if sent_photo {
        if let Some(m) = status { let _ = m.delete().await; }
    } else if multi {
        if let Some(m) = status { ed(m, caption).await; }
    } else {
        let _ = ctx.client.send_message(peer, html_msg(caption)).await;
        if let Some(m) = status { let _ = m.delete().await; }
    }
}
fn sl_js_parse_int(s: &str) -> Option<i64> {
    // JS parseInt：可选符号 + 前导数字
    let t = s.trim_start();
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1i64, r),
        None => (1, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { digits.parse::<i64>().ok().map(|n| n * sign) }
}
async fn speedlink_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args: Vec<String> = cmd.args.split_whitespace().map(|s| s.to_string()).collect();
    let command = args.first().cloned().unwrap_or_default();
    // timeout 配置（不依赖 servers.db）
    if command == "timeout" {
        if let Some(v) = args.get(1) {
            match sl_js_parse_int(v) {
                Some(n) if (10..=600).contains(&n) => {
                    sl_save_timeout(ctx, (n * 1000) as u64);
                    ed(msg, &format!(
                        "✅ <b>超时时间已设置</b>\n\n新的超时时间: <code>{n}</code> 秒")).await;
                }
                _ => ed(msg, "❌ <b>无效的超时时间</b>\n\n请输入10到600之间的秒数。").await,
            }
        } else {
            ed(msg, &format!(
                "ℹ️ <b>当前超时设置</b>\n\n超时时间: <code>{}</code> 秒\n\n使用 <code>sl timeout &lt;秒数&gt;</code> 来修改",
                sl_timeout_ms(ctx) / 1000)).await;
        }
        return Ok(());
    }
    let timeout = Duration::from_millis(sl_timeout_ms(ctx));
    let all_servers = match sl_servers(ctx).await {
        Ok(s) => s,
        Err(e) => {
            ed(msg, &format!("❌ <b>插件发生严重错误</b>\n\n<code>{}</code>",
                esc(&sl_sanitize(ctx, &e, None)))).await;
            return Ok(());
        }
    };
    let db_path = sl_assets(ctx).join("servers.db");
    // 服务器管理
    match command.as_str() {
        "add" => {
            let name = args.get(1).cloned().unwrap_or_default();
            let connection = args.get(2).cloned().unwrap_or_default();
            let auth = args.get(3).cloned().unwrap_or_default();
            let credential = args[4.min(args.len())..].join(" ");
            if name.is_empty() || connection.is_empty() || credential.is_empty()
                || !["password", "key"].contains(&auth.as_str()) {
                ed(msg, &format!("❌ <b>参数错误</b>\n\n{SPEEDLINK_HELP}")).await;
                return Ok(());
            }
            let Some((username, host_with_port)) = connection.split_once('@') else {
                ed(msg, "❌ <b>连接格式错误</b>").await;
                return Ok(());
            };
            let Some(colon) = host_with_port.rfind(':') else {
                ed(msg, "❌ <b>连接格式错误: 缺少端口号</b>").await;
                return Ok(());
            };
            let host = &host_with_port[..colon];
            let port: i64 = host_with_port[colon + 1..].parse().unwrap_or(0);
            if username.is_empty() || host.is_empty() || !(1..=65535).contains(&port)
                || host.chars().any(|c| c.is_whitespace() || c == '@')
                || username.chars().any(|c| c.is_whitespace() || c == '@')
                || name.encode_utf16().count() > 64 {
                ed(msg, "❌ <b>连接格式错误或端口号无效</b>").await;
                return Ok(());
            }
            let stored = if auth == "password" {
                sl_encrypt(ctx, &credential)
            } else {
                credential
            };
            match sl_db(&db_path, json!({"op": "insert", "name": name, "host": host,
                "port": port, "username": username, "auth_method": auth,
                "credentials": stored})).await {
                Ok(_) => ed(msg, &format!(
                    "✅ 服务器 <b>{}</b> 添加成功！", esc(&name))).await,
                Err(e) => ed(msg, &format!(
                    "❌ 添加失败: <code>{}</code>", esc(&e))).await,
            }
            return Ok(());
        }
        "list" => {
            if all_servers.is_empty() {
                ed(msg, "ℹ️ 未配置任何远程服务器。").await;
            } else {
                let list: Vec<String> = all_servers.iter().enumerate()
                    .map(|(i, s)| format!("<code>{}</code> - <b>{}</b>", i + 1, esc(&s.name)))
                    .collect();
                ed(msg, &format!("<b>已配置的服务器列表:</b>\n{}", list.join("\n"))).await;
            }
            return Ok(());
        }
        "del" => {
            let Some(display_id) = args.get(1).and_then(|s| sl_js_parse_int(s))
                .filter(|n| *n >= 1) else {
                ed(msg, "❌ 请提供有效的显示序号。").await;
                return Ok(());
            };
            let Some(sv) = all_servers.get((display_id - 1) as usize) else {
                ed(msg, &format!("❌ 未找到显示序号为 {display_id} 的服务器。")).await;
                return Ok(());
            };
            match sl_db(&db_path, json!({"op": "delete", "id": sv.id})).await {
                Ok(v) if v.get("changes").and_then(|c| c.as_i64()).unwrap_or(0) > 0 => {
                    ed(msg, &format!(
                        "✅ 服务器 <b>{}</b> (显示序号 {display_id}) 已删除。",
                        esc(&sv.name))).await;
                }
                _ => ed(msg, "❌ 删除失败。").await,
            }
            return Ok(());
        }
        "rename" => {
            let display_id = args.get(1).and_then(|s| sl_js_parse_int(s));
            let new_name = args[2.min(args.len())..].join(" ");
            let Some(display_id) = display_id.filter(|n| *n >= 1) else {
                ed(msg, "❌ <b>参数错误</b>\n\n请使用: <code>sl rename &lt;显示序号&gt; &lt;新别名&gt;</code>").await;
                return Ok(());
            };
            if new_name.is_empty() {
                ed(msg, "❌ <b>参数错误</b>\n\n请使用: <code>sl rename &lt;显示序号&gt; &lt;新别名&gt;</code>").await;
                return Ok(());
            }
            let Some(sv) = all_servers.get((display_id - 1) as usize) else {
                ed(msg, &format!("❌ 未找到显示序号为 {display_id} 的服务器。")).await;
                return Ok(());
            };
            match sl_db(&db_path, json!({"op": "rename", "id": sv.id,
                "name": new_name})).await {
                Ok(_) => ed(msg, &format!(
                    "✅ <b>重命名成功</b>\n\n原别名 <b>{}</b> 已修改为 <b>{}</b>",
                    esc(&sv.name), esc(&new_name))).await,
                Err(e) => ed(msg, &format!(
                    "❌ 重命名失败: <code>{}</code>", esc(&e))).await,
            }
            return Ok(());
        }
        "backup" => {
            if !db_path.exists() {
                ed(msg, "❌ 数据库文件不存在，无法备份。").await;
                return Ok(());
            }
            ed(msg, "⚙️ 正在准备备份文件...").await;
            let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
            let filename = format!("speedlink_backup_{date}.db");
            let sent = async {
                let uploaded = ctx.client.upload_file(&db_path).await?;
                ctx.client.send_message(saved_ref(),
                    InputMessage::new()
                        .text(format!("SpeedLink 插件服务器数据备份\n日期: {date}"))
                        .media(types::InputMediaUploadedDocument {
                            nosound_video: false, force_file: false, spoiler: false,
                            file: uploaded.raw, thumb: None,
                            mime_type: "application/octet-stream".into(),
                            attributes: vec![types::DocumentAttributeFilename {
                                file_name: filename,
                            }.into()],
                            stickers: None, video_cover: None,
                            video_timestamp: None, ttl_seconds: None,
                        })).await
            }.await;
            match sent {
                Ok(_) => ed(msg,
                    "✅ 备份成功！\n\n文件已发送至您的<b>收藏夹 (Saved Messages)</b>。").await,
                Err(e) => ed(msg, &format!("❌ 备份失败: <code>{}</code>",
                    esc(&e.to_string()))).await,
            }
            return Ok(());
        }
        "restore" => {
            let reply = replied(msg).await;
            if reply.is_none() {
                ed(msg, "❌ <b>恢复失败</b>\n\n请回复一个备份文件来执行此命令。").await;
                return Ok(());
            }
            if args.get(1).map(|s| s.as_str()) != Some("confirm") {
                ed(msg, "⚠️ <b>请确认操作！</b>\n\n此操作将用备份文件覆盖当前的服务器列表，现有数据将丢失。\n\n请回复备份文件并使用 <code>sl restore confirm</code> 来确认。").await;
                return Ok(());
            }
            let reply = reply.unwrap();
            if doc_of(&reply).is_none() {
                ed(msg, "❌ <b>恢复失败</b>\n\n您回复的消息不包含文件。").await;
                return Ok(());
            }
            ed(msg, "⚙️ 正在从备份文件恢复数据...").await;
            let tmp_dl = tmp_dir(ctx, "speedtest")
                .join(format!("speedlink_restore_{}.db", now_ms()));
            if !matches!(reply.download_media(&tmp_dl).await, Ok(true)) {
                ed(msg, "❌ <b>恢复失败</b>\n\n无法下载备份文件。").await;
                return Ok(());
            }
            let buf = std::fs::read(&tmp_dl).unwrap_or_default();
            let _ = std::fs::remove_file(&tmp_dl);
            if buf.len() <= 16 || !buf.starts_with(b"SQLite format 3\0")
                || buf.len() > 50 * 1024 * 1024 {
                ed(msg, "❌ <b>恢复失败</b>\n\n备份文件不是有效的 SQLite 数据库或超过 50MB，现有数据未改动。").await;
                return Ok(());
            }
            let tmp_path = db_path.with_extension(format!("db.restore-{}", now_ms()));
            if std::fs::write(&tmp_path, &buf).is_err() {
                ed(msg, "❌ <b>恢复失败</b>\n\n无法写入临时文件，现有数据未改动。").await;
                return Ok(());
            }
            sl_chmod600(&tmp_path);
            let check_ok = sl_db(&tmp_path, json!({"op": "check"})).await
                .map(|v| v.get("ok").and_then(|o| o.as_bool()).unwrap_or(false))
                .unwrap_or(false);
            if !check_ok {
                let _ = std::fs::remove_file(&tmp_path);
                ed(msg, "❌ <b>恢复失败</b>\n\n备份完整性校验未通过，现有数据未改动。").await;
                return Ok(());
            }
            let mut bak_name = String::new();
            if db_path.exists() {
                let stamp = chrono::Utc::now().to_rfc3339()
                    .replace([':', '.'], "-");
                let bak = db_path.with_extension(format!("db.bak-{stamp}"));
                if std::fs::copy(&db_path, &bak).is_ok() {
                    sl_chmod600(&bak);
                    bak_name = bak.file_name().map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                }
            }
            match std::fs::rename(&tmp_path, &db_path) {
                Ok(()) => {
                    sl_chmod600(&db_path);
                    ed(msg, &format!(
                        "✅ <b>恢复成功！</b>\n\n数据已从备份文件导入{}。请**重启Musegram**以应用更改。",
                        if bak_name.is_empty() { String::new() }
                        else { format!("，原数据库已备份为 <code>{}</code>", esc(&bak_name)) }
                    )).await;
                }
                Err(e) => ed(msg, &format!(
                    "❌ <b>恢复失败</b>\n\n<code>{}</code>", esc(&e.to_string()))).await,
            }
            return Ok(());
        }
        _ => {}
    }
    // 多服务器测速：all / all no <序号…> / <序号> <序号>…
    let is_all = command == "all" && args.get(1).map(|s| s.as_str()) != Some("no");
    let is_exclude = command == "all"
        && args.get(1).map(|s| s.as_str()) == Some("no") && args.len() > 2;
    let is_multi = !is_all && !is_exclude && !args.is_empty()
        && args.iter().all(|a| sl_js_parse_int(a).is_some());
    if is_all || is_multi || is_exclude {
        let targets: Vec<SlServer> = if is_all {
            all_servers.clone()
        } else if is_exclude {
            let exclude: Vec<i64> = args[2..].iter()
                .filter_map(|a| sl_js_parse_int(a)).collect();
            all_servers.iter().enumerate()
                .filter(|(i, _)| !exclude.contains(&(*i as i64 + 1)))
                .map(|(_, s)| s.clone()).collect()
        } else {
            args.iter().filter_map(|a| {
                let id = sl_js_parse_int(a)?;
                if id >= 1 { all_servers.get((id - 1) as usize).cloned() } else { None }
            }).collect()
        };
        if targets.is_empty() {
            ed(msg, "❌ 未找到任何有效的服务器进行测速。").await;
            return Ok(());
        }
        let peer = msg_peer_ref(msg).await;
        let _ = msg.delete().await;
        let total = targets.len();
        for (i, sv) in targets.iter().enumerate() {
            let status = ctx.client.send_message(peer, html_msg(&format!(
                "⚡️ [{}/{}] 正在为 <b>{}</b> 进行远程测速...",
                i + 1, total, esc(&sv.name)))).await.ok();
            match sl_one(ctx, Some(sv), timeout, status.as_ref()).await {
                Ok((result, duration)) => {
                    let ext_ip = result.get("interface")
                        .and_then(|x| x.get("externalIp"))
                        .and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let (as_info, flag) = sl_ip_api(ctx, &ext_ip).await;
                    let caption = sl_caption(
                        &format!("<b>{}</b>", esc(&sv.name)),
                        &result, duration, &as_info, &flag);
                    let url = result.get("result").and_then(|x| x.get("url"))
                        .and_then(|u| u.as_str()).unwrap_or("").to_string();
                    sl_send_caption(ctx, peer, status.as_ref(), &caption, &url, true).await;
                }
                Err(e) => {
                    if let Some(m) = &status {
                        ed(m, &format!("❌ <b>{}</b> 测速失败\n\n<code>{}</code>",
                            esc(&sv.name),
                            esc(&sl_sanitize(ctx, &e, Some(sv))))).await;
                    }
                }
            }
        }
        return Ok(());
    }
    // 单测：本机（无参）或单台远程（序号）
    let (server, initial): (Option<SlServer>, String) = if command.is_empty() {
        (None, "⚡️ 正在进行<b>本机</b>速度测试...".into())
    } else if let Some(display_id) = sl_js_parse_int(&command) {
        match if display_id >= 1 {
            all_servers.get((display_id - 1) as usize).cloned()
        } else { None } {
            Some(sv) => {
                let text = format!(
                    "⚡️ 正在为服务器 <b>{}</b> 进行远程测速...", esc(&sv.name));
                (Some(sv), text)
            }
            None => {
                ed(msg, &format!("❌ 未找到显示序号为 {display_id} 的服务器。")).await;
                return Ok(());
            }
        }
    } else {
        ed(msg, &format!("<b>指令无效</b>\n\n{SPEEDLINK_HELP}")).await;
        return Ok(());
    };
    let peer = msg_peer_ref(msg).await;
    let status: Option<Message> = match ctx.client
        .send_message(peer, html_msg(&initial)).await {
        Ok(sent) => {
            let _ = msg.delete().await;
            Some(sent)
        }
        Err(_) => {
            ed(msg, &initial).await;
            Some(msg.clone())
        }
    };
    match sl_one(ctx, server.as_ref(), timeout, status.as_ref()).await {
        Ok((result, duration)) => {
            let ext_ip = result.get("interface")
                .and_then(|x| x.get("externalIp"))
                .and_then(|x| x.as_str()).unwrap_or("").to_string();
            let (as_info, flag) = sl_ip_api(ctx, &ext_ip).await;
            let caption = sl_caption("<b>⚡️SPEEDTEST by OOKLA</b>",
                &result, duration, &as_info, &flag);
            let url = result.get("result").and_then(|x| x.get("url"))
                .and_then(|u| u.as_str()).unwrap_or("").to_string();
            sl_send_caption(ctx, peer, status.as_ref(), &caption, &url, false).await;
        }
        Err(e) => {
            if let Some(m) = &status {
                ed(m, &format!("❌ <b>速度测试失败</b>\n\n<code>{}</code>",
                    esc(&sl_sanitize(ctx, &e, server.as_ref())))).await;
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod speedlink_tests {
    use super::*;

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
    fn aes256_fips197_vector() {
        // FIPS-197 Appendix C.3
        let key: Vec<u8> = (0..32u8).collect();
        let rk = sl_aes256_round_keys(&key);
        let pt: [u8; 16] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
                            0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        let ct = sl_aes_block(&pt, &rk, true);
        assert_eq!(sl_hex(&ct), "8ea2b7ca516745bfeafc49904b496089");
        assert_eq!(sl_aes_block(&ct, &rk, false), pt);
    }
    #[test]
    fn unit_convert_matches_js() {
        assert_eq!(sl_unit_convert(125_000_000.0, false), "1Gbps");
        assert_eq!(sl_unit_convert(12_500_000.0, false), "100Mbps");
        assert_eq!(sl_unit_convert(1_500_000.0, true), "1.5MB");
        assert_eq!(sl_unit_convert(999.0, true), "999B");
    }
    #[test]
    fn js_parse_int_semantics() {
        assert_eq!(sl_js_parse_int("3"), Some(3));
        assert_eq!(sl_js_parse_int("3x"), Some(3));
        assert_eq!(sl_js_parse_int("x3"), None);
        assert_eq!(sl_js_parse_int("-2"), Some(-2));
    }
}

async fn speedtest_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    if cmd.name == "speedlink" || cmd.name == "sl" {
        return speedlink_cmd(ctx, cmd).await;
    }
    let raw_args = cmd.args.trim();
    let system = raw_args.split_whitespace().any(|t| t == "--system" || t == "-s");
    let args: Vec<&str> = raw_args.split_whitespace()
        .filter(|t| *t != "--system" && *t != "-s").collect();
    let mut config = speedtest_config(ctx);
    let sub = args.first().map(|s| s.to_lowercase()).unwrap_or_default();
    match sub.as_str() {
        "help" | "h" => { ed(msg, SPEEDTEST_HELP).await; return Ok(()); }
        "config" => {
            ed(msg, &format!(
                "⚙️ <b>Speedtest 配置</b>\n默认服务器：{}\n结果形式：{}\n自动实测候选数 attempts：{}\n缓存最优节点：{}",
                config.get("default_server_id").and_then(|v| v.as_i64())
                    .map(|i| i.to_string()).unwrap_or_else(|| "（无）".into()),
                config.get("preferred_type").and_then(|v| v.as_str()).unwrap_or("photo"),
                config.get("attempts").and_then(|v| v.as_i64()).unwrap_or(3),
                config.get("best_server").and_then(|b| b.get("name"))
                    .and_then(|n| n.as_str()).unwrap_or("（无）"))).await;
            return Ok(());
        }
        "set" => {
            let Some(id) = args.get(1).and_then(|s| s.parse::<i64>().ok()) else {
                ed(msg, "❌ 用法：<code>.speedtest set &lt;服务器ID&gt;</code>").await;
                return Ok(());
            };
            config["default_server_id"] = json!(id);
            let _ = ctx.store.set("assets/speedtest/speedtest.json", config);
            ed(msg, &format!("✅ 默认服务器已设为 {id}")).await;
            return Ok(());
        }
        "clear" => {
            if let Some(o) = config.as_object_mut() { o.remove("default_server_id"); }
            let _ = ctx.store.set("assets/speedtest/speedtest.json", config);
            ed(msg, "✅ 已清除默认服务器").await;
            return Ok(());
        }
        "type" => {
            let t = args.get(1).map(|s| s.to_lowercase()).unwrap_or_default();
            if !["photo", "sticker", "file", "txt"].contains(&t.as_str()) {
                ed(msg, "❌ 用法：<code>.speedtest type photo|sticker|file|txt</code>").await;
                return Ok(());
            }
            config["preferred_type"] = json!(t);
            let _ = ctx.store.set("assets/speedtest/speedtest.json", config);
            ed(msg, &format!("✅ 结果形式已设为 {t}")).await;
            return Ok(());
        }
        "check" => {
            ed(msg, "⏳ 正在检查网络...").await;
            match tokio::time::timeout(Duration::from_secs(10),
                ctx.http.get("https://www.speedtest.net").send()).await {
                Ok(Ok(r)) => ed(msg, &format!("✅ 网络正常（speedtest.net 返回 {}）",
                    r.status().as_u16())).await,
                Ok(Err(e)) => ed(msg, &format!("❌ 网络异常: {}", esc(&e.to_string()))).await,
                Err(_) => ed(msg, "❌ 网络检查超时").await,
            }
            return Ok(());
        }
        "diagnose" => {
            let path = speedtest_cli_path(ctx);
            let mut out = format!("🩺 <b>Speedtest CLI 诊断</b>\n路径：<code>{}</code>\n存在：{}",
                path.display(), path.exists());
            if path.exists() {
                match run_cmd(&path.to_string_lossy(), &["--version"],
                    Duration::from_secs(15)).await {
                    Ok((code, o, e)) => out += &format!("\n版本输出（exit {code}）：<code>{}</code>",
                        esc(o.lines().next().unwrap_or(e.trim()))),
                    Err(e) => out += &format!("\n执行失败：{}", esc(&e.to_string())),
                }
            }
            out += &format!("\n系统 speedtest：{}；speedtest-cli：{}",
                which("speedtest"), which("speedtest-cli"));
            ed(msg, &out).await;
            return Ok(());
        }
        "fix" | "update" => {
            ed(msg, "⏳ 正在重新下载 Speedtest CLI...").await;
            let path = speedtest_cli_path(ctx);
            let _ = std::fs::remove_file(&path);
            match speedtest_download_cli(ctx).await {
                Ok(p) => ed(msg, &format!("✅ CLI 已{}：<code>{}</code>",
                    if sub == "fix" { "修复" } else { "更新" }, p.display())).await,
                Err(e) => ed(msg, &format!("❌ 下载失败: {}", esc(&e.to_string()))).await,
            }
            return Ok(());
        }
        _ => {}
    }
    // 需要 CLI 的路径
    ed(msg, "⏳ 正在准备 Speedtest CLI...").await;
    let cli = match speedtest_ensure_cli(ctx, system).await {
        Ok(c) => c,
        Err(e) => {
            ed(msg, &format!("❌ {}", esc(&e.to_string()))).await;
            return Ok(());
        }
    };
    match sub.as_str() {
        "list" => {
            match speedtest_servers(ctx, &cli).await {
                Ok(servers) => {
                    let lines: Vec<String> = servers.iter().take(20).map(|s| format!(
                        "<code>{}</code> {}（{}，{}）",
                        s.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                        esc(js(s, "name")), esc(js(s, "location")), esc(js(s, "country"))))
                        .collect();
                    ed(msg, &format!("🖥️ <b>Speedtest 服务器（前 {}）</b>\n\n{}",
                        lines.len(), lines.join("\n"))).await;
                }
                Err(e) => ed(msg, &format!("❌ {}", esc(&e.to_string()))).await,
            }
            return Ok(());
        }
        "test" => {
            let Some(id) = args.get(1).and_then(|s| s.parse::<i64>().ok()) else {
                ed(msg, "❌ 用法：<code>.speedtest test &lt;服务器ID&gt;</code>").await;
                return Ok(());
            };
            let servers = speedtest_servers(ctx, &cli).await.unwrap_or_default();
            let Some(server) = servers.iter()
                .find(|s| s.get("id").and_then(|v| v.as_i64()) == Some(id)) else {
                ed(msg, &format!("❌ 未找到服务器 {id}（不在推荐列表中）")).await;
                return Ok(());
            };
            let host = js(server, "host").to_string();
            let port = server.get("port").and_then(|v| v.as_u64()).unwrap_or(8080) as u16;
            let mut samples = Vec::new();
            for _ in 0..3 {
                if let Some(ms) = tcp_ping_ms(&host, port).await { samples.push(ms); }
            }
            if samples.is_empty() {
                ed(msg, &format!("❌ 服务器 {id}（{}）TCP 连接失败", esc(js(server, "name")))).await;
            } else {
                samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
                ed(msg, &format!("✅ 服务器 {}（{}）可用\nTCP ping 中位数：{:.1} ms",
                    id, esc(js(server, "name")), samples[samples.len() / 2])).await;
            }
            return Ok(());
        }
        "best" => {
            ed(msg, "⏳ 正在按延迟排序候选服务器...").await;
            let servers = speedtest_servers(ctx, &cli).await.unwrap_or_default();
            let mut scored: Vec<(f64, Value)> = Vec::new();
            for s in servers.iter().take(12) {
                let host = js(s, "host").to_string();
                let port = s.get("port").and_then(|v| v.as_u64()).unwrap_or(8080) as u16;
                let mut samples = Vec::new();
                for _ in 0..3 {
                    if let Some(ms) = tcp_ping_ms(&host, port).await { samples.push(ms); }
                }
                if !samples.is_empty() {
                    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    scored.push((samples[samples.len() / 2], s.clone()));
                }
            }
            scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            let lines: Vec<String> = scored.iter().take(5).map(|(ms, s)| format!(
                "<code>{}</code> {}（{}）· {:.1} ms",
                s.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                esc(js(s, "name")), esc(js(s, "location")), ms)).collect();
            if lines.is_empty() {
                ed(msg, "❌ 候选服务器均不可达").await;
            } else {
                ed(msg, &format!("🏆 <b>延迟最低的服务器</b>\n\n{}", lines.join("\n"))).await;
            }
            return Ok(());
        }
        _ => {}
    }
    // 测速：指定 ID / 默认服务器 / 自动多候选
    let specified: Option<i64> = if sub.is_empty() {
        config.get("default_server_id").and_then(|v| v.as_i64())
    } else if let Ok(id) = sub.parse::<i64>() {
        Some(id)
    } else {
        ed(msg, &format!("❌ 未知参数：{}\n\n{SPEEDTEST_HELP}", esc(&sub))).await;
        return Ok(());
    };
    let preferred = config.get("preferred_type").and_then(|v| v.as_str())
        .unwrap_or("photo").to_string();
    if let Some(id) = specified {
        ed(msg, &format!("⏳ 正在测速（服务器 {id}）...")).await;
        match speedtest_run_once(&cli, Some(id)).await {
            Ok(r) => {
                let text = speedtest_format(ctx, &r, 1).await;
                speedtest_send_result(ctx, msg, &r, &text, &preferred).await;
            }
            Err(e) => {
                // NoServers 等失败回退自动选服
                ed(msg, &format!("⚠️ 指定服务器测速失败（{}），回退自动选服...",
                    esc(&e.to_string()))).await;
                match speedtest_run_once(&cli, None).await {
                    Ok(r) => {
                        let text = speedtest_format(ctx, &r, 1).await;
                        speedtest_send_result(ctx, msg, &r, &text, &preferred).await;
                    }
                    Err(e2) => ed(msg, &format!("❌ 测速失败: {}", esc(&e2.to_string()))).await,
                }
            }
        }
        return Ok(());
    }
    // 自动：候选池前 12，TCP ping 中位数排序、运营商去重优先，实测至多 attempts 个
    ed(msg, "⏳ 正在筛选候选服务器...").await;
    let servers = speedtest_servers(ctx, &cli).await.unwrap_or_default();
    let attempts = config.get("attempts").and_then(|v| v.as_i64())
        .unwrap_or(3).clamp(1, 5) as usize;
    let mut scored: Vec<(f64, Value)> = Vec::new();
    for s in servers.iter().take(12) {
        let host = js(s, "host").to_string();
        let port = s.get("port").and_then(|v| v.as_u64()).unwrap_or(8080) as u16;
        let mut samples = Vec::new();
        for _ in 0..3 {
            if let Some(ms) = tcp_ping_ms(&host, port).await { samples.push(ms); }
        }
        if !samples.is_empty() {
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
            scored.push((samples[samples.len() / 2], s.clone()));
        }
    }
    scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    // 缓存 best_server 7 天内且仍在候选池、延迟不劣于最优 3 倍+50ms 时优先
    let mut order: Vec<Value> = Vec::new();
    let cached = config.get("best_server").cloned().unwrap_or(Value::Null);
    let cached_id = cached.get("id").and_then(|v| v.as_i64());
    let cached_at = cached.get("at").and_then(|v| v.as_i64()).unwrap_or(0);
    let cached_score = cached.get("down").and_then(|v| v.as_f64()).unwrap_or(0.0)
        + cached.get("up").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if let (Some(cid), Some(best_lat)) = (cached_id, scored.first().map(|s| s.0)) {
        if now_s() - cached_at < 7 * 86400 {
            if let Some((lat, s)) = scored.iter()
                .find(|(_, s)| s.get("id").and_then(|v| v.as_i64()) == Some(cid)) {
                if *lat <= best_lat * 3.0 + 50.0 {
                    order.push(s.clone());
                }
            }
        }
    }
    let mut seen_names: HashSet<String> = HashSet::new();
    for (_, s) in &scored {
        let name = js(s, "name").to_string();
        if order.iter().any(|o| o.get("id") == s.get("id")) { continue; }
        if seen_names.contains(&name) && order.len() < attempts { continue; }
        seen_names.insert(name);
        order.push(s.clone());
    }
    if order.is_empty() {
        // 候选筛选失败时直接自动选服测一次
        ed(msg, "⏳ 正在测速...").await;
        match speedtest_run_once(&cli, None).await {
            Ok(r) => {
                let text = speedtest_format(ctx, &r, 1).await;
                speedtest_send_result(ctx, msg, &r, &text, &preferred).await;
            }
            Err(e) => ed(msg, &format!("❌ 测速失败: {}", esc(&e.to_string()))).await,
        }
        return Ok(());
    }
    let mut best: Option<(f64, Value)> = None;
    let mut worst_score = f64::MAX;
    let mut tested = 0usize;
    let mut prev_score: Option<f64> = None;
    for s in order.iter().take(attempts) {
        let id = s.get("id").and_then(|v| v.as_i64());
        ed(msg, &format!("⏳ 正在实测候选 {}/{}：{}...",
            tested + 1, attempts.min(order.len()), esc(js(s, "name")))).await;
        let r = match speedtest_run_once(&cli, id).await {
            Ok(r) => r,
            Err(_) => continue,
        };
        tested += 1;
        let score = speed_mbps(&r, "download") + speed_mbps(&r, "upload");
        worst_score = worst_score.min(score);
        let is_cached = id == cached_id;
        if best.as_ref().map(|(b, _)| score > *b).unwrap_or(true) {
            best = Some((score, r));
        }
        // 缓存节点达缓存成绩 90% 即停
        if is_cached && cached_score > 0.0 && score >= cached_score * 0.9 {
            break;
        }
        // 平台期提前停：最优≥最差 1.5 倍且相邻差 <3%
        if let (Some(prev), Some((b, _))) = (prev_score, &best) {
            if tested >= 2 && *b >= worst_score * 1.5
                && (score - prev).abs() / prev.max(1.0) < 0.03 {
                break;
            }
        }
        prev_score = Some(score);
    }
    match best {
        Some((_, r)) => {
            // 写回 best_server 缓存
            let server = r.get("server").cloned().unwrap_or(Value::Null);
            config["best_server"] = json!({
                "id": server.get("id").and_then(|v| v.as_i64()),
                "name": js(&server, "name"),
                "location": js(&server, "location"),
                "down": speed_mbps(&r, "download"),
                "up": speed_mbps(&r, "upload"),
                "at": now_s(),
            });
            let _ = ctx.store.set("assets/speedtest/speedtest.json", config);
            let text = speedtest_format(ctx, &r, tested).await;
            speedtest_send_result(ctx, msg, &r, &text, &preferred).await;
        }
        None => ed(msg, "❌ 全部候选服务器测速失败").await,
    }
    Ok(())
}
struct SpeedtestPlugin;
#[async_trait]
impl Plugin for SpeedtestPlugin {
    fn name(&self) -> &'static str { "speedtest" }
    fn desc(&self) -> &'static str { "Speedtest 网络测速" }
    fn commands(&self) -> &'static [&'static str] { &["speedtest", "st", "speedlink", "sl"] }
    fn help(&self) -> String {
        format!("{SPEEDTEST_HELP}\n\n⚡️ 多服务器测速（原 speedlink 插件，已合并，命令 .speedlink / .sl）：\n{SPEEDLINK_HELP}")
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        speedtest_cmd(ctx, cmd).await
    }
}

// ---------------------------------------------------------------- ssh

const SSH_DB: &str = "assets/ssh/ssh_config.json";
const SSH_HELP: &str = "<b>SSH 管理</b>（只能在收藏夹执行）\n\n<code>.ssh gen</code> 生成并追加新密钥；<code>gen replace confirm</code> 替换全部\n<code>.ssh keys</code> 密钥列表；<code>keys clear confirm</code> 清空；<code>keys export</code> 导出\n<code>.ssh passwd &lt;新密码&gt;</code> 修改 root 密码（≥8 位）\n<code>.ssh port &lt;端口&gt;</code> 修改 SSH 端口\n<code>.ssh pwauth on|off</code> 密码登录；<code>keyauth on|off</code> 密钥登录\n<code>.ssh rootlogin on|off|keyonly</code>\n<code>.ssh open|close &lt;端口&gt;</code> 防火墙放行/关闭\n<code>.ssh info</code> 状态；<code>.ssh restart</code> 重启 sshd";

fn ssh_config(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get(SSH_DB);
    if !v.is_object() { v = json!({}); }
    let o = v.as_object_mut().unwrap();
    o.entry("ssh_target_chat").or_insert(json!("me"));
    o.entry("ssh_ssh_port").or_insert(json!(22));
    o.entry("ssh_password_auth").or_insert(json!("no"));
    o.entry("ssh_pubkey_auth").or_insert(json!("yes"));
    v
}
fn chmod(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}
fn make_zip(files: &[(String, Vec<u8>)]) -> anyhow::Result<Vec<u8>> {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        writer.start_file(name, options)?;
        writer.write_all(data)?;
    }
    Ok(writer.finish()?.into_inner())
}
async fn sshd_restart() -> bool {
    for (prog, args) in [
        ("systemctl", vec!["restart", "sshd"]),
        ("systemctl", vec!["restart", "ssh"]),
        ("service", vec!["sshd", "restart"]),
        ("service", vec!["ssh", "restart"]),
        ("/etc/init.d/sshd", vec!["restart"]),
        ("/etc/init.d/ssh", vec!["restart"]),
    ] {
        if let Ok((0, _, _)) = run_cmd(prog, &args, Duration::from_secs(30)).await {
            return true;
        }
    }
    false
}
/// 修改 sshd_config 受管条目：写文件顶部（Include 之前）、删主文件同键旧行、
/// sshd -t 校验失败回滚。返回 Err(说明)。
fn sshd_set(entries: &[(&str, &str)]) -> anyhow::Result<()> {
    let path = Path::new("/etc/ssh/sshd_config");
    let original = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("读取 sshd_config 失败: {e}"))?;
    // Include 目录已有 Port 时改端口拒绝
    if entries.iter().any(|(k, _)| *k == "Port") {
        for line in original.lines() {
            let l = line.trim();
            if l.to_lowercase().starts_with("include ") {
                let pattern = l[8..].trim();
                let dir = Path::new(pattern).parent().map(|p| p.to_path_buf());
                if let Some(dir) = dir {
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for entry in rd.flatten() {
                            if let Ok(content) = std::fs::read_to_string(entry.path()) {
                                if content.lines().any(|x| x.trim()
                                    .to_lowercase().starts_with("port ")) {
                                    anyhow::bail!(
                                        "Include 目录 {} 中已配置 Port，请先手动处理",
                                        dir.display());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let backup = format!("/etc/ssh/sshd_config.backup.{}", now_s());
    std::fs::write(&backup, &original)?;
    let keys: HashSet<String> = entries.iter().map(|(k, _)| k.to_lowercase()).collect();
    let mut kept: Vec<&str> = Vec::new();
    for line in original.lines() {
        let l = line.trim();
        let key = l.split_whitespace().next().unwrap_or("").to_lowercase();
        if !l.starts_with('#') && keys.contains(&key) {
            continue;
        }
        kept.push(line);
    }
    let mut managed: Vec<String> = entries.iter()
        .map(|(k, v)| format!("{k} {v}")).collect();
    managed.push(String::new());
    let new_content = managed.join("\n") + &kept.join("\n") + "\n";
    std::fs::write(path, &new_content)?;
    // sshd -t 校验，失败回滚（同步执行，配置修改非热路径）
    let check = std::process::Command::new("sshd").arg("-t").output();
    match check {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let _ = std::fs::write(path, &original);
            anyhow::bail!("sshd -t 校验失败，已回滚: {}",
                String::from_utf8_lossy(&o.stderr).trim())
        }
        Err(_) => Ok(()), // 无 sshd 二进制时跳过校验（容器等环境）
    }
}
fn authorized_keys_path() -> PathBuf { PathBuf::from("/root/.ssh/authorized_keys") }
fn read_authorized_keys() -> Vec<String> {
    std::fs::read_to_string(authorized_keys_path())
        .map(|s| s.lines().map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#')).collect())
        .unwrap_or_default()
}
fn write_authorized_keys(keys: &[String]) -> anyhow::Result<()> {
    let dir = PathBuf::from("/root/.ssh");
    std::fs::create_dir_all(&dir)?;
    chmod(&dir, 0o700);
    let path = authorized_keys_path();
    std::fs::write(&path, keys.join("\n") + "\n")?;
    chmod(&path, 0o600);
    Ok(())
}
async fn ssh_send_key_package(ctx: &Ctx, msg: &Message, label: &str,
                              priv_key: &[u8], pub_key: &str) -> anyhow::Result<()> {
    // 甲骨文命名 ssh-key-<日期>.key/.key.pub/.ppk + key_info.txt 打 zip 发收藏夹
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let base = format!("ssh-key-{date}");
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (format!("{base}.key"), priv_key.to_vec()),
        (format!("{base}.key.pub"), pub_key.as_bytes().to_vec()),
    ];
    // ppk 用 puttygen，缺失时尝试 apt 安装 putty-tools
    if !which("puttygen") && which("apt-get") {
        let _ = run_cmd("apt-get", &["install", "-y", "putty-tools"],
            Duration::from_secs(300)).await;
    }
    if which("puttygen") {
        let dir = tmp_dir(ctx, "ssh");
        let key_file = dir.join(format!("{label}.key"));
        let ppk_file = dir.join(format!("{label}.ppk"));
        if std::fs::write(&key_file, priv_key).is_ok() {
            chmod(&key_file, 0o600);
            let ok = run_cmd("puttygen", &[
                key_file.to_string_lossy().as_ref(), "-o",
                ppk_file.to_string_lossy().as_ref()],
                Duration::from_secs(30)).await
                .map(|(c, _, _)| c == 0).unwrap_or(false);
            if ok {
                if let Ok(ppk) = std::fs::read(&ppk_file) {
                    files.push((format!("{base}.ppk"), ppk));
                }
            }
            let _ = std::fs::remove_file(&key_file);
            let _ = std::fs::remove_file(&ppk_file);
        }
    }
    files.push(("key_info.txt".into(), format!(
        "label: {label}\ncreated: {}\npublic key:\n{pub_key}\n", fmt_cn(now_s()))
        .into_bytes()));
    let zip_data = make_zip(&files)?;
    let dir = tmp_dir(ctx, "ssh");
    let zip_path = dir.join(format!("{base}.zip"));
    std::fs::write(&zip_path, zip_data)?;
    // 私钥包只发收藏夹
    let sent = send_doc_to(ctx, saved_ref(), &zip_path,
        &format!("🔑 SSH 密钥包（{}）\n请妥善保管私钥", esc(label))).await;
    let _ = std::fs::remove_file(&zip_path);
    sent?;
    let _ = msg;
    Ok(())
}
async fn ssh_gen(ctx: &Ctx, msg: &Message, replace: bool) -> anyhow::Result<()> {
    if !which("ssh-keygen") {
        ed(msg, "❌ 未找到 ssh-keygen").await;
        return Ok(());
    }
    ed(msg, "⏳ 正在生成 RSA 4096 密钥...").await;
    let label = format!("generated_{}", now_s());
    let keys_dir = ctx.root.join("assets/ssh/keys");
    std::fs::create_dir_all(&keys_dir)?;
    chmod(&keys_dir, 0o700);
    let key_path = keys_dir.join(format!("{label}.key"));
    let (code, _, err) = run_cmd("ssh-keygen", &[
        "-t", "rsa", "-b", "4096", "-N", "", "-C", &label,
        "-f", key_path.to_string_lossy().as_ref()],
        Duration::from_secs(60)).await?;
    if code != 0 {
        ed(msg, &format!("❌ 生成失败: {}", esc(err.trim()))).await;
        return Ok(());
    }
    chmod(&key_path, 0o600);
    let priv_key = std::fs::read(&key_path)?;
    let pub_key = std::fs::read_to_string(keys_dir.join(format!("{label}.key.pub")))?
        .trim().to_string();
    // 先成功发收藏夹再动 authorized_keys（防锁死）
    if let Err(e) = ssh_send_key_package(ctx, msg, &label, &priv_key, &pub_key).await {
        ed(msg, &format!("❌ 密钥包发送失败，未修改 authorized_keys: {}",
            esc(&e.to_string()))).await;
        return Ok(());
    }
    let mut keys = read_authorized_keys();
    if replace {
        // replace 先备份
        let backup = format!("/root/.ssh/authorized_keys.backup.{}", now_s());
        let _ = std::fs::write(&backup, keys.join("\n"));
        keys = vec![pub_key.clone()];
    } else if !keys.contains(&pub_key) {
        keys.push(pub_key.clone());
    }
    write_authorized_keys(&keys)?;
    // 首次设置写 PubkeyAuthentication/AuthorizedKeysFile
    let _ = sshd_set(&[("PubkeyAuthentication", "yes"),
                       ("AuthorizedKeysFile", ".ssh/authorized_keys")]);
    ed(msg, &format!("✅ 新密钥已{}（备注 <code>{label}</code>）\n密钥包已发送到收藏夹，当前授权密钥 {} 个",
        if replace { "替换全部" } else { "追加" }, keys.len())).await;
    Ok(())
}
async fn ssh_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    // 只能在收藏夹执行（私聊且 chatId==senderId）
    if chat_id(msg) != ctx.me_id {
        ed(msg, "❌ SSH 管理只能在收藏夹中执行").await;
        return Ok(());
    }
    let args = cmd.args.trim();
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, SSH_HELP).await;
        return Ok(());
    }
    let toks: Vec<&str> = args.split_whitespace().collect();
    let sub = toks[0].to_lowercase();
    let mut config = ssh_config(ctx);
    match sub.as_str() {
        "gen" => {
            if toks.get(1).map(|s| s.to_lowercase()).as_deref() == Some("replace") {
                if toks.get(2).map(|s| s.to_lowercase()).as_deref() != Some("confirm") {
                    ed(msg, "⚠️ 替换全部密钥将使旧密钥失效，确认请发送 <code>.ssh gen replace confirm</code>").await;
                    return Ok(());
                }
                ssh_gen(ctx, msg, true).await
            } else {
                ssh_gen(ctx, msg, false).await
            }
        }
        "keys" => {
            match toks.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("clear") => {
                    if toks.get(2).map(|s| s.to_lowercase()).as_deref() != Some("confirm") {
                        ed(msg, "⚠️ 清空全部授权密钥后将无法密钥登录，确认请发送 <code>.ssh keys clear confirm</code>").await;
                        return Ok(());
                    }
                    let keys = read_authorized_keys();
                    let backup = format!("/root/.ssh/authorized_keys.backup.{}", now_s());
                    let _ = std::fs::write(&backup, keys.join("\n"));
                    write_authorized_keys(&[])?;
                    ed(msg, &format!("✅ 已清空 {} 个授权密钥（备份 <code>{backup}</code>）",
                        keys.len())).await;
                    Ok(())
                }
                Some("export") => {
                    ed(msg, "⏳ 正在导出密钥...").await;
                    let keys = read_authorized_keys();
                    let keys_dir = ctx.root.join("assets/ssh/keys");
                    let mut exported = 0;
                    let mut missing = 0;
                    for (i, pub_key) in keys.iter().enumerate() {
                        // 按公钥数据匹配存档私钥
                        let pub_data = pub_key.split_whitespace().nth(1).unwrap_or("");
                        let mut matched: Option<(String, Vec<u8>)> = None;
                        if let Ok(rd) = std::fs::read_dir(&keys_dir) {
                            for entry in rd.flatten() {
                                let p = entry.path();
                                if p.extension().map(|e| e == "pub").unwrap_or(false) {
                                    if let Ok(content) = std::fs::read_to_string(&p) {
                                        if content.split_whitespace().nth(1) == Some(pub_data) {
                                            let label = p.file_stem()
                                                .map(|s| s.to_string_lossy().to_string())
                                                .unwrap_or_default()
                                                .trim_end_matches(".key").to_string();
                                            let priv_path = keys_dir.join(format!("{label}.key"));
                                            if let Ok(priv_key) = std::fs::read(&priv_path) {
                                                matched = Some((label, priv_key));
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        match matched {
                            Some((label, priv_key)) => {
                                let label = if keys.len() > 1 {
                                    format!("{label}_{}", i + 1)
                                } else { label };
                                if ssh_send_key_package(ctx, msg, &label, &priv_key, pub_key)
                                    .await.is_ok() {
                                    exported += 1;
                                } else {
                                    missing += 1;
                                }
                            }
                            None => missing += 1,
                        }
                    }
                    ed(msg, &format!("✅ 已导出 {exported} 对密钥到收藏夹{}",
                        if missing > 0 {
                            format!("；{missing} 个无存档私钥未导出")
                        } else { String::new() })).await;
                    Ok(())
                }
                _ => {
                    let keys = read_authorized_keys();
                    if keys.is_empty() {
                        ed(msg, "📭 暂无授权密钥").await;
                        return Ok(());
                    }
                    let lines: Vec<String> = keys.iter().enumerate().map(|(i, k)| {
                        let parts: Vec<&str> = k.split_whitespace().collect();
                        format!("{}. {} …{} {}",
                            i + 1,
                            parts.first().unwrap_or(&""),
                            parts.get(1).map(|s| &s[s.len().saturating_sub(12)..]).unwrap_or(""),
                            esc(parts.get(2).unwrap_or(&"")))
                    }).collect();
                    ed(msg, &format!("🔑 <b>授权密钥（{}）</b>\n\n{}", keys.len(), lines.join("\n"))).await;
                    Ok(())
                }
            }
        }
        "passwd" | "password" => {
            let password = args.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim();
            if password.chars().count() < 8 {
                ed(msg, "❌ 密码至少 8 位：<code>.ssh passwd &lt;新密码&gt;</code>").await;
                return Ok(());
            }
            // chpasswd stdin 改 root，不显示明文
            let input = format!("root:{password}\n");
            match run_cmd_stdin("chpasswd", &[], input.as_bytes(),
                Duration::from_secs(30)).await {
                Ok((0, _, _)) => ed(msg, "✅ root 密码已修改").await,
                Ok((_, _, err)) => ed(msg, &format!("❌ 修改失败: {}", esc(err.trim()))).await,
                Err(e) => ed(msg, &format!("❌ 修改失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "port" => {
            let Some(port) = toks.get(1).and_then(|s| s.parse::<u32>().ok())
                .filter(|p| (1..=65535).contains(p)) else {
                ed(msg, "❌ 端口无效（1-65535）").await;
                return Ok(());
            };
            // 查占用
            let occupied = bash(&format!(
                "ss -tln 2>/dev/null | grep -q ':{port} ' || netstat -tln 2>/dev/null | grep -q ':{port} '"),
                Duration::from_secs(10)).await.map(|(c, _, _)| c == 0).unwrap_or(false);
            let old_port = config.get("ssh_ssh_port").and_then(|v| v.as_i64()).unwrap_or(22);
            if occupied && port as i64 != old_port {
                ed(msg, &format!("❌ 端口 {port} 已被占用")).await;
                return Ok(());
            }
            if let Err(e) = sshd_set(&[("Port", &port.to_string())]) {
                ed(msg, &format!("❌ {}", esc(&e.to_string()))).await;
                return Ok(());
            }
            // 开放防火墙
            let _ = bash(&format!(
                "iptables -C INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null || iptables -I INPUT -p tcp --dport {port} -j ACCEPT; \
                 iptables -C INPUT -p udp --dport {port} -j ACCEPT 2>/dev/null || iptables -I INPUT -p udp --dport {port} -j ACCEPT; \
                 mkdir -p /etc/iptables && iptables-save > /etc/iptables/rules.v4"),
                Duration::from_secs(30)).await;
            let restarted = sshd_restart().await;
            config["ssh_ssh_port"] = json!(port);
            let _ = ctx.store.set(SSH_DB, config);
            ed(msg, &format!("✅ SSH 端口已改为 {port}（旧端口 {old_port}）\nsshd 重启：{}",
                if restarted { "成功" } else { "失败，请手动重启" })).await;
            Ok(())
        }
        "pwauth" | "keyauth" => {
            let on = match toks.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("on") | Some("enable") | Some("yes") => true,
                Some("off") | Some("disable") | Some("no") => false,
                _ => {
                    ed(msg, &format!("❌ 用法：<code>.ssh {sub} on|off</code>")).await;
                    return Ok(());
                }
            };
            let entries: Vec<(&str, &str)> = if sub == "pwauth" {
                vec![("PasswordAuthentication", if on { "yes" } else { "no" }),
                     ("ChallengeResponseAuthentication", "no"),
                     ("UsePAM", if on { "yes" } else { "no" })]
            } else if on {
                vec![("PubkeyAuthentication", "yes"),
                     ("AuthorizedKeysFile", ".ssh/authorized_keys")]
            } else {
                vec![("PubkeyAuthentication", "no")]
            };
            if let Err(e) = sshd_set(&entries) {
                ed(msg, &format!("❌ {}", esc(&e.to_string()))).await;
                return Ok(());
            }
            if sub == "pwauth" {
                config["ssh_password_auth"] = json!(if on { "yes" } else { "no" });
            } else {
                config["ssh_pubkey_auth"] = json!(if on { "yes" } else { "no" });
            }
            let _ = ctx.store.set(SSH_DB, config);
            let restarted = sshd_restart().await;
            ed(msg, &format!("✅ {}已{}，sshd 重启{}",
                if sub == "pwauth" { "密码登录" } else { "密钥登录" },
                if on { "开启" } else { "关闭" },
                if restarted { "成功" } else { "失败，请手动重启" })).await;
            Ok(())
        }
        "rootlogin" => {
            let value = match toks.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("on") => "yes",
                Some("off") => {
                    // off 前检查有无普通用户
                    let has_user = std::fs::read_to_string("/etc/passwd")
                        .map(|s| s.lines().any(|l| {
                            let f: Vec<&str> = l.split(':').collect();
                            f.len() > 2 && f[2].parse::<u32>()
                                .map(|uid| (1000..60000).contains(&uid)).unwrap_or(false)
                        })).unwrap_or(false);
                    if !has_user {
                        ed(msg, "❌ 系统无普通用户，禁止 root 登录会锁死，已拒绝").await;
                        return Ok(());
                    }
                    "no"
                }
                Some("keyonly") => "prohibit-password",
                _ => {
                    ed(msg, "❌ 用法：<code>.ssh rootlogin on|off|keyonly</code>").await;
                    return Ok(());
                }
            };
            if let Err(e) = sshd_set(&[("PermitRootLogin", value)]) {
                ed(msg, &format!("❌ {}", esc(&e.to_string()))).await;
                return Ok(());
            }
            let restarted = sshd_restart().await;
            ed(msg, &format!("✅ PermitRootLogin 已设为 {value}，sshd 重启{}",
                if restarted { "成功" } else { "失败，请手动重启" })).await;
            Ok(())
        }
        "open" | "close" => {
            let Some(port) = toks.get(1).and_then(|s| s.parse::<u32>().ok())
                .filter(|p| (1..=65535).contains(p)) else {
                ed(msg, "❌ 端口无效（1-65535）").await;
                return Ok(());
            };
            let script = if sub == "open" {
                format!("iptables -C INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null || iptables -I INPUT -p tcp --dport {port} -j ACCEPT; \
                         iptables -C INPUT -p udp --dport {port} -j ACCEPT 2>/dev/null || iptables -I INPUT -p udp --dport {port} -j ACCEPT; \
                         mkdir -p /etc/iptables && iptables-save > /etc/iptables/rules.v4")
            } else {
                format!("iptables -D INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null; \
                         iptables -D INPUT -p udp --dport {port} -j ACCEPT 2>/dev/null; \
                         mkdir -p /etc/iptables && iptables-save > /etc/iptables/rules.v4; true")
            };
            match bash(&script, Duration::from_secs(30)).await {
                Ok((0, _, _)) => ed(msg, &format!("✅ 端口 {port} 已{}（TCP+UDP，已持久化）",
                    if sub == "open" { "放行" } else { "关闭" })).await,
                Ok((_, _, err)) => ed(msg, &format!("❌ 操作失败: {}", esc(err.trim()))).await,
                Err(e) => ed(msg, &format!("❌ 操作失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "set" => {
            if toks.get(1).map(|s| s.to_lowercase()).as_deref() == Some("me") {
                config["ssh_target_chat"] = json!("me");
                let _ = ctx.store.set(SSH_DB, config);
                ed(msg, "✅ 目标已设为收藏夹").await;
            } else {
                ed(msg, "❌ 出于安全，密钥包只能发送到收藏夹（set me）").await;
            }
            Ok(())
        }
        "info" => {
            let sshd_config = std::fs::read_to_string("/etc/ssh/sshd_config")
                .unwrap_or_default();
            let get_key = |key: &str| -> String {
                sshd_config.lines().find_map(|l| {
                    let l = l.trim();
                    if l.starts_with('#') { return None; }
                    let mut p = l.splitn(2, char::is_whitespace);
                    if p.next().map(|k| k.eq_ignore_ascii_case(key)).unwrap_or(false) {
                        p.next().map(|v| v.trim().to_string())
                    } else { None }
                }).unwrap_or_else(|| "（默认）".into())
            };
            let (_, svc, _) = bash(
                "systemctl is-active sshd 2>/dev/null || systemctl is-active ssh 2>/dev/null || echo unknown",
                Duration::from_secs(10)).await.unwrap_or_default();
            let (_, ipt, _) = bash("iptables -S INPUT 2>/dev/null | wc -l",
                Duration::from_secs(10)).await.unwrap_or_default();
            let hostname = std::fs::read_to_string("/etc/hostname")
                .map(|s| s.trim().to_string()).unwrap_or_default();
            let uptime = std::fs::read_to_string("/proc/uptime")
                .ok().and_then(|s| s.split_whitespace().next()
                    .and_then(|x| x.parse::<f64>().ok())).unwrap_or(0.0);
            ed(msg, &format!(
                "🖥️ <b>SSH 状态</b>\n服务：{}\nPort：{}\nPasswordAuthentication：{}\nPermitRootLogin：{}\nPubkeyAuthentication：{}\n授权密钥：{} 个\niptables INPUT 规则：{} 条\n主机名：{}\n运行时间：{:.1} 小时",
                esc(svc.trim()), get_key("Port"), get_key("PasswordAuthentication"),
                get_key("PermitRootLogin"), get_key("PubkeyAuthentication"),
                read_authorized_keys().len(), ipt.trim(), esc(&hostname),
                uptime / 3600.0)).await;
            Ok(())
        }
        "restart" => {
            let ok = sshd_restart().await;
            ed(msg, if ok { "✅ sshd 已重启" } else { "❌ sshd 重启失败" }).await;
            Ok(())
        }
        _ => {
            ed(msg, &format!("❌ 未知子命令：{}\n\n{SSH_HELP}", esc(&sub))).await;
            Ok(())
        }
    }
}
plugin_struct!(SshPlugin, "ssh", "SSH 密钥与服务管理（收藏夹）", &["ssh"], ssh_cmd);

// ---------------------------------------------------------------- sub

const SUB_HELP: &str = "<b>Sub-Store 管理</b>（仅私聊、需 Linux root）\n\n<code>.sub up</code> Docker 安装；<code>.sub update</code> 更新容器\n<code>.sub node-up</code> Node 直跑安装；<code>node-update</code> 更新；<code>node-clean</code> 卸载（保留数据）\n<code>.sub info</code> 综合信息\n<code>.sub logs</code> 今日日志发收藏夹\n<code>.sub backup</code> 备份数据发收藏夹；回复备份文件 <code>.sub restore</code> 恢复\n<code>.sub autoupdate on|off</code> 每天约 04:00 自动更新（仅 Node 版）；无参看状态\n<code>.sub fix-docker confirm</code> 重装 Docker；<code>.sub clean confirm</code> 卸载删数据";

fn sub_secret() -> String {
    // 复用已有 .secret 或从 compose 解析，无则生成 16 字节 hex
    if let Ok(s) = std::fs::read_to_string("/root/sub-store/.secret") {
        let s = s.trim().to_string();
        if !s.is_empty() { return s; }
    }
    if let Ok(compose) = std::fs::read_to_string("/root/sub-store/docker-compose.yml") {
        if let Some(i) = compose.find("SUB_STORE_FRONTEND_BACKEND_PATH=/") {
            let rest = &compose[i + "SUB_STORE_FRONTEND_BACKEND_PATH=/".len()..];
            let secret: String = rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric()).collect();
            if !secret.is_empty() { return secret; }
        }
    }
    rand_hex(32)
}
fn sub_write_secret(secret: &str) {
    let _ = std::fs::create_dir_all("/root/sub-store");
    let path = Path::new("/root/sub-store/.secret");
    let _ = std::fs::write(path, secret);
    chmod(path, 0o600);
}
async fn sub_public_ip(ctx: &Ctx) -> Option<String> {
    let text = ctx.http.get("https://ifconfig.me/ip").send().await.ok()?
        .text().await.ok()?;
    let ip = text.trim().to_string();
    if ip.parse::<std::net::Ipv4Addr>().is_ok() { Some(ip) } else { None }
}
async fn sub_version(ctx: &Ctx) -> (String, String) {
    // (当前版本, 远程最新)
    let (_, logs, _) = bash(
        "docker logs sub-store 2>&1 | grep -o 'Sub-Store -- v[0-9.]*' | tail -1; \
         journalctl -u sub-store-node --no-pager -n 200 2>/dev/null | grep -o 'Sub-Store -- v[0-9.]*' | tail -1",
        Duration::from_secs(30)).await.unwrap_or_default();
    let current = logs.lines().find(|l| !l.trim().is_empty())
        .map(|l| l.trim().trim_start_matches("Sub-Store -- ").to_string())
        .unwrap_or_else(|| "未知".into());
    let latest = match ctx.http
        .get("https://api.github.com/repos/sub-store-org/Sub-Store/releases/latest")
        .header(reqwest::header::USER_AGENT, "musegram").send().await {
        Ok(r) => r.json::<Value>().await.ok()
            .and_then(|v| v.get("tag_name").and_then(|t| t.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| "未知".into()),
        Err(_) => "未知".into(),
    };
    (current, latest)
}
fn sub_mode() -> &'static str {
    if Path::new("/etc/systemd/system/sub-store-node.service").exists() {
        "node"
    } else if Path::new("/root/sub-store/docker-compose.yml").exists() {
        "docker"
    } else {
        "none"
    }
}
async fn sub_panel_text(ctx: &Ctx, msg: &Message, secret: &str) -> String {
    let ip = sub_public_ip(ctx).await.unwrap_or_else(|| "<公网IP>".into());
    if chat_id(msg) == ctx.me_id {
        format!("面板：http://{ip}:3001\n后端：http://{ip}:3001/{secret}")
    } else {
        let masked = if secret.len() > 6 {
            format!("{}…{}", &secret[..4], &secret[secret.len() - 2..])
        } else { "…".into() };
        format!("面板：http://{ip}:3001\n后端密钥：{masked}（完整链接只在收藏夹显示）")
    }
}
async fn sub_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    if msg.peer_id().kind() != PeerKind::User {
        ed(msg, "❌ 只能在私聊中使用").await;
        return Ok(());
    }
    if !is_root() {
        ed(msg, "❌ 需要 Linux root 权限").await;
        return Ok(());
    }
    let args = cmd.args.trim();
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, SUB_HELP).await;
        return Ok(());
    }
    let toks: Vec<&str> = args.split_whitespace().collect();
    let sub = toks[0].to_lowercase();
    let long = Duration::from_secs(600);
    match sub.as_str() {
        "up" => {
            ed(msg, "⏳ 正在 Docker 安装 Sub-Store...").await;
            let secret = sub_secret();
            sub_write_secret(&secret);
            let compose = format!(
"services:\n  sub-store:\n    image: xream/sub-store\n    container_name: sub-store\n    restart: unless-stopped\n    ports:\n      - \"3001:3001\"\n    volumes:\n      - /root/sub-store-data:/opt/app/data\n    environment:\n      - SUB_STORE_FRONTEND_BACKEND_PATH=/{secret}\n");
            let script = format!(
"set -e; command -v docker >/dev/null || {{ echo 'docker 未安装'; exit 1; }}; \
 docker info >/dev/null 2>&1 || {{ echo 'docker 未运行'; exit 1; }}; \
 mkdir -p /root/sub-store /root/sub-store-data; \
 systemctl stop sub-store-node 2>/dev/null || true; \
 docker rm -f sub-store 2>/dev/null || true; \
 cat > /root/sub-store/docker-compose.yml <<'EOF'\n{compose}EOF\n \
 cd /root/sub-store && (docker compose pull || docker-compose pull) && \
 (docker compose up -d || docker-compose up -d)");
            match bash(&script, long).await {
                Ok((0, _, _)) => {
                    let panel = sub_panel_text(ctx, msg, &secret).await;
                    ed(msg, &format!("✅ Sub-Store（Docker）已启动\n{panel}")).await;
                }
                Ok((_, out, err)) => ed(msg, &format!("❌ 安装失败\n<code>{}</code>",
                    esc(&format!("{out}{err}").chars().rev().take(800)
                        .collect::<String>().chars().rev().collect::<String>()))).await,
                Err(e) => ed(msg, &format!("❌ 安装失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "update" => {
            if sub_mode() == "node" {
                ed(msg, "ℹ️ 当前为 Node 版，请用 <code>.sub node-update</code>").await;
                return Ok(());
            }
            ed(msg, "⏳ 正在更新 Sub-Store 容器...").await;
            let script = "set -e; cd /root/sub-store && \
                (docker compose pull || docker-compose pull) && \
                (docker compose up -d --force-recreate || docker-compose up -d --force-recreate) && \
                docker image prune -f";
            match bash(script, long).await {
                Ok((0, _, _)) => {
                    let (cur, latest) = sub_version(ctx).await;
                    ed(msg, &format!("✅ 已更新\n当前版本：{cur} · 远程最新：{latest}")).await;
                }
                Ok((_, out, err)) => ed(msg, &format!("❌ 更新失败\n<code>{}</code>",
                    esc(&format!("{out}{err}")))).await,
                Err(e) => ed(msg, &format!("❌ 更新失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "info" => {
            let mode = sub_mode();
            let (cur, latest) = sub_version(ctx).await;
            let secret = sub_secret();
            let panel = sub_panel_text(ctx, msg, &secret).await;
            let (_, status, _) = bash(
                "docker ps --filter name=sub-store --format '{{.Status}}' 2>/dev/null; \
                 systemctl is-active sub-store-node 2>/dev/null",
                Duration::from_secs(15)).await.unwrap_or_default();
            ed(msg, &format!(
                "📦 <b>Sub-Store 信息</b>\n模式：{mode}\n状态：{}\n当前版本：{cur} · 远程最新：{latest}\n{panel}",
                esc(status.trim()))).await;
            Ok(())
        }
        "fix-docker" => {
            if toks.get(1) != Some(&"confirm") {
                ed(msg, "⚠️ 将 purge 重装 Docker，确认请发送 <code>.sub fix-docker confirm</code>").await;
                return Ok(());
            }
            ed(msg, "⏳ 正在重装 Docker...").await;
            let script = "apt-get purge -y docker-ce docker-ce-cli containerd.io docker.io 2>/dev/null; \
                apt-get autoremove -y; apt-get update && apt-get install -y docker.io && \
                systemctl enable --now docker";
            match bash(script, long).await {
                Ok((0, _, _)) => ed(msg, "✅ Docker 已重装，可用 <code>.sub up</code> 重新安装").await,
                Ok((_, out, err)) => ed(msg, &format!("❌ 重装失败\n<code>{}</code>",
                    esc(&format!("{out}{err}")))).await,
                Err(e) => ed(msg, &format!("❌ 重装失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "logs" => {
            ed(msg, "⏳ 正在收集今日日志...").await;
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let script = if sub_mode() == "node" {
                format!("journalctl -u sub-store-node --since '{today}' --no-pager")
            } else {
                format!("docker logs sub-store --since '{today}' 2>&1")
            };
            let (_, out, err) = bash(&script, Duration::from_secs(60)).await
                .unwrap_or_default();
            let dir = tmp_dir(ctx, "sub");
            let file = dir.join(format!("sub-store-logs-{today}.txt"));
            let _ = std::fs::write(&file, format!("{out}{err}"));
            match send_doc_to(ctx, saved_ref(), &file, "📋 Sub-Store 今日日志").await {
                Ok(_) => ed(msg, "✅ 日志已发送到收藏夹").await,
                Err(e) => ed(msg, &format!("❌ 发送失败: {}", esc(&e.to_string()))).await,
            }
            let _ = std::fs::remove_file(&file);
            Ok(())
        }
        "clean" => {
            if toks.get(1) != Some(&"confirm") {
                ed(msg, "⚠️ 将卸载并删除全部数据，确认请发送 <code>.sub clean confirm</code>").await;
                return Ok(());
            }
            ed(msg, "⏳ 正在卸载...").await;
            let script = "docker rm -f sub-store 2>/dev/null; \
                systemctl disable --now sub-store-node 2>/dev/null; \
                rm -rf /root/sub-store /root/sub-store-data /root/sub-store-node \
                       /etc/systemd/system/sub-store-node.service; \
                systemctl daemon-reload; true";
            let _ = bash(script, long).await;
            ed(msg, "✅ Sub-Store 已卸载，数据已删除").await;
            Ok(())
        }
        "backup" => {
            ed(msg, "⏳ 正在打包备份...").await;
            let dir = tmp_dir(ctx, "sub");
            let file = dir.join(format!("sub-store-backup-{}.tar.gz",
                chrono::Local::now().format("%Y%m%d%H%M%S")));
            let (code, _, err) = run_cmd("tar", &[
                "czf", file.to_string_lossy().as_ref(),
                "-C", "/root", "sub-store-data"], long).await?;
            if code != 0 || !file.exists() {
                ed(msg, &format!("❌ 备份失败: {}", esc(err.trim()))).await;
                return Ok(());
            }
            let sent = send_doc_to(ctx, saved_ref(), &file, "💾 Sub-Store 数据备份").await;
            let _ = std::fs::remove_file(&file);
            match sent {
                Ok(_) => ed(msg, "✅ 备份已发送到收藏夹").await,
                Err(e) => ed(msg, &format!("❌ 发送失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "restore" => {
            let Some(reply) = replied(msg).await else {
                ed(msg, "❌ 请回复备份文件使用 <code>.sub restore</code>").await;
                return Ok(());
            };
            if let Some(doc) = doc_of(&reply) {
                if doc.size > 2 * 1024 * 1024 * 1024 {
                    ed(msg, "❌ 备份文件过大（上限 2GB）").await;
                    return Ok(());
                }
            } else {
                ed(msg, "❌ 回复的消息不是文件").await;
                return Ok(());
            }
            ed(msg, "⏳ 正在下载并校验备份...").await;
            let dir = tmp_dir(ctx, "sub");
            let file = dir.join(format!("restore_{}.tar.gz", now_ms()));
            if !matches!(reply.download_media(&file).await, Ok(true)) {
                ed(msg, "❌ 下载备份失败").await;
                return Ok(());
            }
            // 校验 tar 条目：只允许 sub-store-data/ 下普通文件/目录
            let staging = dir.join(format!("staging_{}", now_ms()));
            let validate = (|| -> anyhow::Result<()> {
                let f = std::fs::File::open(&file)?;
                let decoder = flate2::read::GzDecoder::new(f);
                let mut archive = tar::Archive::new(decoder);
                std::fs::create_dir_all(&staging)?;
                for entry in archive.entries()? {
                    let mut entry = entry?;
                    let path = entry.path()?.to_path_buf();
                    let path_str = path.to_string_lossy().to_string();
                    if path_str.contains("..") || path.is_absolute()
                        || !(path_str == "sub-store-data"
                             || path_str.starts_with("sub-store-data/")) {
                        anyhow::bail!("非法条目: {path_str}");
                    }
                    let kind = entry.header().entry_type();
                    if !kind.is_file() && !kind.is_dir() {
                        anyhow::bail!("非法条目类型: {path_str}");
                    }
                    entry.unpack_in(&staging)?;
                }
                Ok(())
            })();
            if let Err(e) = validate {
                let _ = std::fs::remove_file(&file);
                let _ = std::fs::remove_dir_all(&staging);
                ed(msg, &format!("❌ 备份校验失败: {}", esc(&e.to_string()))).await;
                return Ok(());
            }
            // 停服务、旧数据改名备份、替换、启动，失败回滚
            let _ = bash("docker stop sub-store 2>/dev/null; \
                          systemctl stop sub-store-node 2>/dev/null; true",
                Duration::from_secs(60)).await;
            let old_backup = format!("/root/sub-store-data.bak.{}", now_s());
            let had_old = Path::new("/root/sub-store-data").exists();
            if had_old {
                let _ = std::fs::rename("/root/sub-store-data", &old_backup);
            }
            let moved = std::fs::rename(staging.join("sub-store-data"),
                "/root/sub-store-data");
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_dir_all(&staging);
            if moved.is_err() {
                if had_old {
                    let _ = std::fs::rename(&old_backup, "/root/sub-store-data");
                }
                ed(msg, "❌ 恢复失败，已回滚旧数据").await;
                return Ok(());
            }
            let _ = bash("docker start sub-store 2>/dev/null; \
                          systemctl start sub-store-node 2>/dev/null; true",
                Duration::from_secs(60)).await;
            ed(msg, &format!("✅ 数据已恢复并启动服务（旧数据备份 <code>{old_backup}</code>）")).await;
            Ok(())
        }
        "node-up" | "node-update" => {
            ed(msg, "⏳ 正在下载 Sub-Store Node 版...").await;
            let secret = sub_secret();
            sub_write_secret(&secret);
            let dir = PathBuf::from("/root/sub-store-node");
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::create_dir_all("/root/sub-store-data");
            // 下载官方 bundle + 前端 dist.zip
            let bundle_url = "https://github.com/sub-store-org/Sub-Store/releases/latest/download/sub-store.bundle.js";
            let dist_url = "https://github.com/sub-store-org/Sub-Store-Front-End/releases/latest/download/dist.zip";
            let bundle = match ctx.http.get(bundle_url).send().await {
                Ok(r) => r.bytes().await.unwrap_or_default(),
                Err(e) => {
                    ed(msg, &format!("❌ 下载 bundle 失败: {}", esc(&e.to_string()))).await;
                    return Ok(());
                }
            };
            if bundle.len() < 100_000 {
                ed(msg, "❌ bundle 下载异常（文件过小）").await;
                return Ok(());
            }
            std::fs::write(dir.join("sub-store.bundle.js"), &bundle)?;
            let dist = match ctx.http.get(dist_url).send().await {
                Ok(r) => r.bytes().await.unwrap_or_default(),
                Err(e) => {
                    ed(msg, &format!("❌ 下载前端失败: {}", esc(&e.to_string()))).await;
                    return Ok(());
                }
            };
            // 校验 zip 条目防穿越/数量/大小后解压
            let extract = (|| -> anyhow::Result<()> {
                let mut archive = zip::ZipArchive::new(
                    std::io::Cursor::new(dist.to_vec()))?;
                if archive.len() > 10000 {
                    anyhow::bail!("前端包条目过多");
                }
                let mut total: u64 = 0;
                for i in 0..archive.len() {
                    let entry = archive.by_index(i)?;
                    let name = entry.name().to_string();
                    if name.contains("..") || name.starts_with('/') {
                        anyhow::bail!("非法条目: {name}");
                    }
                    total += entry.size();
                    if total > 500 * 1024 * 1024 {
                        anyhow::bail!("前端包过大");
                    }
                }
                archive.extract(&dir)?;
                Ok(())
            })();
            if let Err(e) = extract {
                ed(msg, &format!("❌ 前端解压失败: {}", esc(&e.to_string()))).await;
                return Ok(());
            }
            let service = format!(
"[Unit]\nDescription=Sub-Store Node\nAfter=network.target\n\n\
 [Service]\nType=simple\nWorkingDirectory=/root/sub-store-node\n\
 ExecStart=/usr/bin/env node /root/sub-store-node/sub-store.bundle.js\n\
 Environment=SUB_STORE_BACKEND_API_HOST=127.0.0.1\n\
 Environment=SUB_STORE_BACKEND_API_PORT=3000\n\
 Environment=SUB_STORE_FRONTEND_HOST=0.0.0.0\n\
 Environment=SUB_STORE_FRONTEND_PORT=3001\n\
 Environment=SUB_STORE_DATA_BASE_PATH=/root/sub-store-data\n\
 Environment=SUB_STORE_FRONTEND_BACKEND_PATH=/{secret}\n\
 Restart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n");
            std::fs::write("/etc/systemd/system/sub-store-node.service", service)?;
            // 停 Docker 容器防端口冲突，enable --now 并验 active
            let script = "docker stop sub-store 2>/dev/null; systemctl daemon-reload; \
                systemctl enable --now sub-store-node; sleep 2; \
                systemctl is-active sub-store-node";
            match bash(script, long).await {
                Ok((0, out, _)) if out.contains("active") => {
                    let panel = sub_panel_text(ctx, msg, &secret).await;
                    ed(msg, &format!("✅ Sub-Store（Node）已{}并运行\n{panel}",
                        if sub == "node-up" { "安装" } else { "更新" })).await;
                }
                Ok((_, out, err)) => ed(msg, &format!(
                    "⚠️ 文件已就绪但服务未确认 active\n<code>{}{}</code>",
                    esc(&out), esc(&err))).await,
                Err(e) => ed(msg, &format!("❌ 启动失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "node-clean" => {
            let script = "systemctl disable --now sub-store-node 2>/dev/null; \
                rm -rf /root/sub-store-node /etc/systemd/system/sub-store-node.service; \
                systemctl daemon-reload; true";
            let _ = bash(script, long).await;
            ed(msg, "✅ Node 版已卸载（数据保留在 /root/sub-store-data）").await;
            Ok(())
        }
        "autoupdate" => {
            match toks.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("on") => {
                    if sub_mode() != "node" {
                        ed(msg, "❌ 自动更新仅 Node 版可用").await;
                        return Ok(());
                    }
                    let script = sub_autoupdate_script();
                    std::fs::write("/usr/local/bin/sub-store-autoupdate.sh", script)?;
                    chmod(Path::new("/usr/local/bin/sub-store-autoupdate.sh"), 0o755);
                    std::fs::write("/etc/systemd/system/sub-store-autoupdate.service",
"[Unit]\nDescription=Sub-Store Auto Update\nAfter=network.target\n\n\
 [Service]\nType=oneshot\nExecStart=/usr/local/bin/sub-store-autoupdate.sh\n")?;
                    std::fs::write("/etc/systemd/system/sub-store-autoupdate.timer",
"[Unit]\nDescription=Sub-Store Auto Update Timer\n\n\
 [Timer]\nOnCalendar=*-*-* 04:00:00\nRandomizedDelaySec=1800\nPersistent=true\n\n\
 [Install]\nWantedBy=timers.target\n")?;
                    let _ = bash("systemctl daemon-reload; \
                        systemctl enable --now sub-store-autoupdate.timer",
                        Duration::from_secs(60)).await;
                    ed(msg, "✅ 自动更新已开启（每天约 04:00）").await;
                }
                Some("off") => {
                    let _ = bash("systemctl disable --now sub-store-autoupdate.timer 2>/dev/null; true",
                        Duration::from_secs(60)).await;
                    ed(msg, "✅ 自动更新已关闭").await;
                }
                _ => {
                    let (_, out, _) = bash(
                        "systemctl is-enabled sub-store-autoupdate.timer 2>/dev/null || echo disabled",
                        Duration::from_secs(15)).await.unwrap_or_default();
                    let state = ctx.store.get("assets/sub/autoupdate.json");
                    ed(msg, &format!(
                        "🔄 <b>自动更新状态</b>\nTimer：{}\n上次检查：{}\n结果：{}\n版本：{} → {}",
                        esc(out.trim()),
                        state.get("lastCheck").and_then(|v| v.as_str()).unwrap_or("从未"),
                        state.get("lastResult").and_then(|v| v.as_str()).unwrap_or("-"),
                        state.get("fromVersion").and_then(|v| v.as_str()).unwrap_or("-"),
                        state.get("toVersion").and_then(|v| v.as_str()).unwrap_or("-"))).await;
                }
            }
            Ok(())
        }
        _ => {
            ed(msg, &format!("❌ 未知子命令：{}\n\n{SUB_HELP}", esc(&sub))).await;
            Ok(())
        }
    }
}
fn sub_autoupdate_script() -> &'static str {
    // 等价脚本：比版本、已最新跳过、下载校验后替换、重启探活 3001、失败回滚、状态 JSON
    r#"#!/bin/bash
set -u
STATE_DIR="$(dirname "$0")"
BUNDLE=/root/sub-store-node/sub-store.bundle.js
LATEST=$(curl -fsSL https://api.github.com/repos/sub-store-org/Sub-Store/releases/latest | grep -o '"tag_name": *"[^"]*"' | head -1 | cut -d'"' -f4)
CURRENT=$(grep -o 'Sub-Store -- v[0-9.]*' "$BUNDLE" 2>/dev/null | head -1 | sed 's/Sub-Store -- //')
write_state() {
  mkdir -p /root/sub-store-data
  cat > /tmp/sub-autoupdate-state.json <<EOF
{"lastCheck":"$(date '+%Y-%m-%d %H:%M:%S')","lastResult":"$1","lastUpdate":"${2:-}","fromVersion":"$CURRENT","toVersion":"$LATEST"}
EOF
}
if [ -n "$LATEST" ] && [ "$LATEST" = "$CURRENT" ]; then
  write_state "already-latest"
  exit 0
fi
TMP=$(mktemp)
if ! curl -fsSL -o "$TMP" https://github.com/sub-store-org/Sub-Store/releases/latest/download/sub-store.bundle.js; then
  write_state "download-failed"
  rm -f "$TMP"
  exit 1
fi
if [ "$(stat -c%s "$TMP")" -lt 100000 ]; then
  write_state "download-invalid"
  rm -f "$TMP"
  exit 1
fi
cp "$BUNDLE" "$BUNDLE.bak" 2>/dev/null || true
cp "$TMP" "$BUNDLE"
rm -f "$TMP"
systemctl restart sub-store-node
sleep 5
if curl -fsS -o /dev/null http://127.0.0.1:3001/; then
  write_state "updated" "$(date '+%Y-%m-%d %H:%M:%S')"
else
  cp "$BUNDLE.bak" "$BUNDLE" 2>/dev/null || true
  systemctl restart sub-store-node
  write_state "rollback"
  exit 1
fi
"#
}
plugin_struct!(SubPlugin, "sub", "Sub-Store 安装与管理", &["sub"], sub_cmd);

// ---------------------------------------------------------------- warp

const WARP_HELP: &str = "<b>WARP 代理（WireProxy）</b>\n\n<code>.warp status</code> 状态\n<code>.warp w [端口]</code> 安装并启动\n<code>.warp stop</code> 停止；<code>.warp ip</code> 重启换 IP；<code>.warp port &lt;端口&gt;</code> 改端口\n<code>.warp y</code> 开关切换\n<code>.warp proxy</code>/<code>unproxy</code> Telegram 代理配置\n<code>.warp music</code>/<code>unmusic</code> Music 插件代理\n<code>.warp e 确认安装</code> 安装 iptables/dnsmasq/ipset\n<code>.warp uninstall</code> 仅卸 WireProxy\n<code>.warp uninstall_all 确认彻底卸载</code> 彻底卸载";

fn warp_port() -> Option<u16> {
    let conf = std::fs::read_to_string("/etc/wireguard/proxy.conf").ok()?;
    conf.lines().find_map(|l| {
        let l = l.trim();
        if l.starts_with("BindAddress") {
            l.rsplit(':').next().and_then(|p| p.trim().parse().ok())
        } else { None }
    })
}
async fn warp_service_active() -> bool {
    bash("systemctl is-active wireproxy 2>/dev/null",
        Duration::from_secs(10)).await
        .map(|(_, out, _)| out.trim() == "active").unwrap_or(false)
}
fn warp_free_port() -> u16 {
    for port in 40000..40100u16 {
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    40000
}
/// 本地生成 X25519 密钥对（wg 优先，openssl 兜底），私钥不出本机
async fn warp_gen_keys() -> anyhow::Result<(String, String)> {
    if which("wg") {
        let (_, priv_key, _) = run_cmd("wg", &["genkey"], Duration::from_secs(10)).await?;
        let priv_key = priv_key.trim().to_string();
        let (_, pub_key, _) = run_cmd_stdin("wg", &["pubkey"],
            priv_key.as_bytes(), Duration::from_secs(10)).await?;
        if !priv_key.is_empty() && !pub_key.trim().is_empty() {
            return Ok((priv_key, pub_key.trim().to_string()));
        }
    }
    if which("openssl") {
        // openssl genpkey -algorithm X25519，提取 raw 32 字节后 base64（WireGuard clamp 由 wg 兼容格式处理）
        let dir = std::env::temp_dir();
        let key_file = dir.join(format!("warp_key_{}.pem", now_ms()));
        let (code, _, _) = run_cmd("openssl", &[
            "genpkey", "-algorithm", "X25519", "-out",
            key_file.to_string_lossy().as_ref()], Duration::from_secs(15)).await?;
        if code == 0 {
            let der = run_cmd("openssl", &[
                "pkey", "-in", key_file.to_string_lossy().as_ref(),
                "-outform", "DER"], Duration::from_secs(15)).await;
            let pub_der = run_cmd("openssl", &[
                "pkey", "-in", key_file.to_string_lossy().as_ref(),
                "-pubout", "-outform", "DER"], Duration::from_secs(15)).await;
            let _ = std::fs::remove_file(&key_file);
            // DER 尾部 32 字节为 raw key；stdout 为二进制，run_cmd 已 lossy 转码不可用，
            // 故此路径仅在 wg 缺失时提示安装 wireguard-tools
            let _ = (der, pub_der);
        }
    }
    anyhow::bail!("未找到 wg 命令，请先安装 wireguard-tools（.warp e 确认安装）")
}
async fn warp_account(ctx: &Ctx) -> anyhow::Result<Value> {
    let path = Path::new("/etc/wireguard/warp-account.conf");
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if v.get("private_key").is_some() {
                return Ok(v);
            }
        }
    }
    // 本地生成密钥对，只把公钥发 Cloudflare 官方注册
    let (priv_key, pub_key) = warp_gen_keys().await?;
    let body = json!({
        "key": pub_key,
        "install_id": "",
        "fcm_token": "",
        "tos": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S.000Z").to_string(),
        "model": "PC",
        "serial_number": "",
        "locale": "en_US",
    });
    let resp: Value = ctx.http
        .post("https://api.cloudflareclient.com/v0a2223/reg")
        .header(reqwest::header::USER_AGENT, "okhttp/3.12.1")
        .json(&body).send().await?.json().await?;
    let id = resp.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let token = resp.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if id.is_empty() || token.is_empty() {
        anyhow::bail!("Cloudflare WARP 注册失败: {}", resp);
    }
    // PATCH warp_enabled=true
    let patched: Value = ctx.http
        .patch(format!("https://api.cloudflareclient.com/v0a2223/reg/{id}"))
        .header(reqwest::header::USER_AGENT, "okhttp/3.12.1")
        .bearer_auth(&token)
        .json(&json!({ "warp_enabled": true }))
        .send().await?.json().await?;
    let config = patched.get("config").cloned()
        .or_else(|| resp.get("config").cloned()).unwrap_or(Value::Null);
    let interface = config.get("interface").cloned().unwrap_or(Value::Null);
    let addresses = interface.get("addresses").cloned().unwrap_or(Value::Null);
    let v4 = js(&addresses, "v4").to_string();
    let v6 = js(&addresses, "v6").to_string();
    let peer = config.get("peers").and_then(|p| p.as_array())
        .and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
    let peer_pub = js(&peer, "public_key").to_string();
    let endpoint = peer.get("endpoint").and_then(|e| e.get("host"))
        .and_then(|h| h.as_str()).unwrap_or("engage.cloudflareclient.com:2408").to_string();
    // 校验格式防配置注入
    let valid_ip = |s: &str| s.parse::<std::net::IpAddr>().is_ok();
    let valid_key = |s: &str| s.len() == 44
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=');
    let valid_endpoint = endpoint.rsplit_once(':')
        .map(|(h, p)| !h.is_empty()
            && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
            && p.parse::<u16>().is_ok())
        .unwrap_or(false);
    if !valid_ip(&v4) || !valid_ip(&v6) || !valid_key(&peer_pub) || !valid_endpoint {
        anyhow::bail!("WARP 注册返回数据格式异常，已拒绝写入配置");
    }
    let account = json!({
        "id": id, "token": token,
        "private_key": priv_key, "public_key": pub_key,
        "v4": v4, "v6": v6,
        "peer_public_key": peer_pub, "endpoint": endpoint,
    });
    std::fs::create_dir_all("/etc/wireguard")?;
    // 写文件走 sudo tee stdin 防私钥进 argv/ps，再 chmod（已是 root 时 sudo 可缺省）
    let text = serde_json::to_string_pretty(&account)?;
    let tee = if which("sudo") { "sudo" } else { "tee" };
    let tee_args: Vec<&str> = if tee == "sudo" {
        vec!["tee", "/etc/wireguard/warp-account.conf"]
    } else {
        vec!["/etc/wireguard/warp-account.conf"]
    };
    let _ = run_cmd_stdin(tee, &tee_args, text.as_bytes(),
        Duration::from_secs(15)).await;
    chmod(path, 0o600);
    Ok(account)
}
async fn warp_install_binary(ctx: &Ctx) -> anyhow::Result<()> {
    if Path::new("/usr/bin/wireproxy").exists() {
        return Ok(());
    }
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "armv7",
        other => anyhow::bail!("不支持的架构 {other}"),
    };
    let url = format!(
        "https://github.com/pufferffish/wireproxy/releases/download/v1.0.9/wireproxy_linux_{arch}.tar.gz");
    let bytes = ctx.http.get(&url).send().await?.bytes().await?;
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        anyhow::bail!("wireproxy 下载内容无效");
    }
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes.to_vec()));
    let mut archive = tar::Archive::new(decoder);
    let mut found: Option<Vec<u8>> = None;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        // 防穿越：只取 basename 为 wireproxy 的条目
        if path.file_name().map(|n| n == "wireproxy").unwrap_or(false) {
            use std::io::Read;
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            found = Some(buf);
            break;
        }
    }
    let data = found.ok_or_else(|| anyhow::anyhow!("压缩包内未找到 wireproxy"))?;
    std::fs::write("/usr/bin/wireproxy", data)?;
    chmod(Path::new("/usr/bin/wireproxy"), 0o755);
    Ok(())
}
async fn warp_start(ctx: &Ctx, port: u16) -> anyhow::Result<()> {
    // 与 dnsmasq 方案互斥检查
    let dnsmasq_conf = std::fs::read_to_string("/etc/dnsmasq.conf").unwrap_or_default();
    if dnsmasq_conf.contains("wireproxy") || dnsmasq_conf.contains("warp") {
        anyhow::bail!("检测到 dnsmasq WARP 方案配置，与 WireProxy 互斥，请先清理");
    }
    let account = warp_account(ctx).await?;
    warp_install_binary(ctx).await?;
    let conf = format!(
"[Interface]\nPrivateKey = {}\nAddress = {}/32\nAddress = {}/128\n\
 DNS = 1.1.1.1, 8.8.8.8, 2606:4700:4700::1111\nMTU = 1280\n\n\
 [Peer]\nPublicKey = {}\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = {}\n\
 PersistentKeepalive = 25\n\n\
 [Socks5]\nBindAddress = 127.0.0.1:{port}\n",
        js(&account, "private_key"), js(&account, "v4"), js(&account, "v6"),
        {
            let p = js(&account, "peer_public_key");
            if p.is_empty() { "bmXOC+F1FxEMF9dyiK2H5/1SUtzH0JuVo51h2wPfgyo=" } else { p }
        },
        {
            let e = js(&account, "endpoint");
            if e.is_empty() { "engage.cloudflareclient.com:2408" } else { e }
        });
    std::fs::create_dir_all("/etc/wireguard")?;
    let tee = if which("sudo") { "sudo" } else { "tee" };
    let tee_args: Vec<&str> = if tee == "sudo" {
        vec!["tee", "/etc/wireguard/proxy.conf"]
    } else {
        vec!["/etc/wireguard/proxy.conf"]
    };
    run_cmd_stdin(tee, &tee_args, conf.as_bytes(), Duration::from_secs(15)).await?;
    chmod(Path::new("/etc/wireguard/proxy.conf"), 0o600);
    std::fs::write("/lib/systemd/system/wireproxy.service",
"[Unit]\nDescription=WireProxy WARP\nAfter=network.target\n\n\
 [Service]\nType=simple\nExecStart=/usr/bin/wireproxy -c /etc/wireguard/proxy.conf\n\
 Restart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n")?;
    let (code, _, err) = bash(
        "systemctl daemon-reload; systemctl enable --now wireproxy; \
         sleep 2; systemctl is-active wireproxy",
        Duration::from_secs(60)).await?;
    if code != 0 {
        anyhow::bail!("wireproxy 启动失败: {}", err.trim());
    }
    Ok(())
}
async fn warp_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let msg = cmd.msg;
    let args = cmd.args.trim();
    if args.is_empty() || args == "help" || args == "h" {
        ed(msg, WARP_HELP).await;
        return Ok(());
    }
    let toks: Vec<&str> = args.split_whitespace().collect();
    let sub = toks[0].to_lowercase();
    if sub == "help" && toks.len() > 1 {
        ed(msg, WARP_HELP).await;
        return Ok(());
    }
    match sub.as_str() {
        "status" => {
            let active = warp_service_active().await;
            let port = warp_port();
            let (_, ss_out, _) = bash("ss -tlnp 2>/dev/null | grep wireproxy || true",
                Duration::from_secs(10)).await.unwrap_or_default();
            let tg_proxy = std::fs::read_to_string(ctx.root.join("config.json"))
                .ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.get("proxy").cloned());
            let music_proxy = ctx.store.get("assets/music/music_config.json")
                .get("music_ytdlp_proxy").and_then(|v| v.as_str()).map(|s| s.to_string());
            let (_, deps, _) = bash(
                "for p in dnsmasq iptables ipset; do command -v $p >/dev/null && echo \"$p:yes\" || echo \"$p:no\"; done; \
                 lsmod 2>/dev/null | grep -q wireguard && echo 'wg-module:yes' || echo 'wg-module:no'",
                Duration::from_secs(10)).await.unwrap_or_default();
            ed(msg, &format!(
                "🌀 <b>WARP 状态</b>\nwireproxy 服务：{}\nSocks5 端口：{}\n监听：{}\n配置文件：{}\n二进制：{}\n账户文件：{}\nTelegram 代理：{}\nMusic 代理：{}\n依赖：\n<code>{}</code>",
                if active { "运行中" } else { "未运行" },
                port.map(|p| p.to_string()).unwrap_or_else(|| "（未配置）".into()),
                if ss_out.trim().is_empty() { "无" } else { ss_out.trim() },
                Path::new("/etc/wireguard/proxy.conf").exists(),
                Path::new("/usr/bin/wireproxy").exists(),
                Path::new("/etc/wireguard/warp-account.conf").exists(),
                tg_proxy.map(|p| p.to_string()).unwrap_or_else(|| "（未设置）".into()),
                music_proxy.unwrap_or_else(|| "（未设置）".into()),
                esc(deps.trim()))).await;
            Ok(())
        }
        "w" => {
            let port = toks.get(1).and_then(|s| s.parse::<u16>().ok())
                .unwrap_or_else(warp_free_port);
            ed(msg, "⏳ 正在安装并启动 WireProxy WARP...").await;
            match warp_start(ctx, port).await {
                Ok(()) => ed(msg, &format!(
                    "✅ WARP 已启动\nSocks5：127.0.0.1:{port}\n可用 <code>.warp proxy</code> 设置 Telegram 代理")).await,
                Err(e) => ed(msg, &format!("❌ 启动失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "stop" => {
            let _ = bash("systemctl stop wireproxy", Duration::from_secs(30)).await;
            ed(msg, "🛑 WireProxy 已停止").await;
            Ok(())
        }
        "ip" => {
            ed(msg, "⏳ 正在重启 WireProxy 换 IP...").await;
            let _ = bash("systemctl restart wireproxy", Duration::from_secs(60)).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            if warp_service_active().await {
                ed(msg, "✅ 已重启，出口 IP 可能已更换").await;
            } else {
                ed(msg, "❌ 重启后服务未运行").await;
            }
            Ok(())
        }
        "port" => {
            let Some(port) = toks.get(1).and_then(|s| s.parse::<u16>().ok()) else {
                ed(msg, "❌ 用法：<code>.warp port &lt;端口&gt;</code>").await;
                return Ok(());
            };
            ed(msg, "⏳ 正在修改端口并重启...").await;
            match warp_start(ctx, port).await {
                Ok(()) => ed(msg, &format!("✅ Socks5 端口已改为 {port}")).await,
                Err(e) => ed(msg, &format!("❌ {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "y" => {
            if warp_service_active().await {
                let _ = bash("systemctl stop wireproxy", Duration::from_secs(30)).await;
                ed(msg, "🛑 WARP 已关闭").await;
            } else {
                let port = warp_port().unwrap_or_else(warp_free_port);
                ed(msg, "⏳ 正在开启 WARP...").await;
                match warp_start(ctx, port).await {
                    Ok(()) => ed(msg, &format!("✅ WARP 已开启（127.0.0.1:{port}）")).await,
                    Err(e) => ed(msg, &format!("❌ {}", esc(&e.to_string()))).await,
                }
            }
            Ok(())
        }
        "e" => {
            if toks.get(1) != Some(&"确认安装") {
                ed(msg, "⚠️ 将安装 iptables/dnsmasq/ipset/wireguard-tools，确认请发送 <code>.warp e 确认安装</code>").await;
                return Ok(());
            }
            ed(msg, "⏳ 正在安装依赖...").await;
            match bash("apt-get update && apt-get install -y iptables dnsmasq ipset wireguard-tools",
                Duration::from_secs(600)).await {
                Ok((0, _, _)) => ed(msg, "✅ 依赖安装完成").await,
                Ok((_, out, err)) => ed(msg, &format!("❌ 安装失败\n<code>{}</code>",
                    esc(&format!("{out}{err}")))).await,
                Err(e) => ed(msg, &format!("❌ 安装失败: {}", esc(&e.to_string()))).await,
            }
            Ok(())
        }
        "proxy" | "unproxy" => {
            let path = ctx.root.join("config.json");
            let mut config: Value = std::fs::read_to_string(&path).ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            if sub == "proxy" {
                let Some(port) = warp_port() else {
                    ed(msg, "❌ WARP 未配置，请先 <code>.warp w</code>").await;
                    return Ok(());
                };
                config["proxy"] = json!({ "ip": "127.0.0.1", "port": port, "socksType": 5 });
                std::fs::write(&path, serde_json::to_string_pretty(&config)?)?;
                chmod(&path, 0o600);
                ed(msg, &format!("✅ Telegram 代理已设为 127.0.0.1:{port}（socks5），重启后生效")).await;
            } else {
                if let Some(o) = config.as_object_mut() { o.remove("proxy"); }
                std::fs::write(&path, serde_json::to_string_pretty(&config)?)?;
                chmod(&path, 0o600);
                ed(msg, "✅ Telegram 代理已移除，重启后生效").await;
            }
            Ok(())
        }
        "music" | "unmusic" => {
            let mut config = ctx.store.get("assets/music/music_config.json");
            if !config.is_object() { config = json!({}); }
            if sub == "music" {
                let Some(port) = warp_port() else {
                    ed(msg, "❌ WARP 未配置，请先 <code>.warp w</code>").await;
                    return Ok(());
                };
                config["music_ytdlp_proxy"] = json!(format!("socks5://127.0.0.1:{port}"));
                let _ = ctx.store.set("assets/music/music_config.json", config);
                ed(msg, &format!("✅ Music 代理已设为 socks5://127.0.0.1:{port}")).await;
            } else {
                if let Some(o) = config.as_object_mut() { o.remove("music_ytdlp_proxy"); }
                let _ = ctx.store.set("assets/music/music_config.json", config);
                ed(msg, "✅ Music 代理已移除").await;
            }
            Ok(())
        }
        "uninstall" => {
            let _ = bash(
                "systemctl disable --now wireproxy 2>/dev/null; \
                 rm -f /lib/systemd/system/wireproxy.service /usr/bin/wireproxy; \
                 systemctl daemon-reload; true",
                Duration::from_secs(60)).await;
            ed(msg, "✅ WireProxy 已卸载（账户与配置保留）").await;
            Ok(())
        }
        "uninstall_all" => {
            if toks.get(1) != Some(&"确认彻底卸载") {
                ed(msg, "⚠️ 将彻底卸载 WARP 相关组件，确认请发送 <code>.warp uninstall_all 确认彻底卸载</code>").await;
                return Ok(());
            }
            ed(msg, "⏳ 正在彻底卸载...").await;
            let script = "systemctl disable --now wireproxy 2>/dev/null; \
                pkill -f wireproxy 2>/dev/null; \
                systemctl stop dnsmasq 2>/dev/null; \
                [ -f /etc/resolv.conf.bak ] && cp /etc/resolv.conf.bak /etc/resolv.conf; \
                iptables -t nat -F 2>/dev/null; ipset destroy 2>/dev/null; \
                rm -f /lib/systemd/system/wireproxy.service /usr/bin/wireproxy; \
                rm -rf /etc/wireguard; \
                apt-get purge -y dnsmasq ipset wireguard-tools 2>/dev/null; \
                systemctl daemon-reload; true";
            let _ = bash(script, Duration::from_secs(600)).await;
            let residual = [
                "/usr/bin/wireproxy",
                "/lib/systemd/system/wireproxy.service",
                "/etc/wireguard",
            ].iter().filter(|p| Path::new(p).exists()).count();
            ed(msg, &format!("✅ 彻底卸载完成（残留 {residual} 项）")).await;
            Ok(())
        }
        _ => {
            if toks.get(1).map(|s| s.to_lowercase()).as_deref() == Some("help") {
                ed(msg, WARP_HELP).await;
            } else {
                ed(msg, &format!("❌ 未知子命令：{}\n\n{WARP_HELP}", esc(&sub))).await;
            }
            Ok(())
        }
    }
}
plugin_struct!(WarpPlugin, "warp", "WARP WireProxy 代理管理", &["warp"], warp_cmd);

// ---------------------------------------------------------------- registry

pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(QrPlugin),
        Arc::new(RatePlugin),
        Arc::new(SendatPlugin),
        Arc::new(ShiftPlugin),
        Arc::new(SoutuPlugin),
        Arc::new(SpeedtestPlugin),
        Arc::new(SshPlugin),
        Arc::new(StpPlugin),
        Arc::new(StickerPlugin),
        Arc::new(SubPlugin),
        Arc::new(SunremovePlugin),
        Arc::new(TracePlugin),
        Arc::new(WarpPlugin),
        Arc::new(WeatherPlugin),
    ]
}
