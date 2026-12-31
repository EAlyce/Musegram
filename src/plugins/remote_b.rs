// Musegram 远程插件第 4 组（16 个）Rust 转写：
// convert, copy_sticker_set, da, dc, diss, dme, eat, eatgif, encode, fbi,
// getstickers, gif, git, goodnight, google, gt
// 语义/命令/数据文件对齐 musegram-current/plugins-available/<名>.ts。
// 面板 UI（panelAdapter）核心 trait 无对应接口，未实现；面板写入的配置文件
// （assets/<插件>/config.json 等）照常读取。消息为纯文本（无 HTML 解析模式）。
use crate::plugin::{Cmd, Ctx, Plugin};
use async_trait::async_trait;
use grammers_client::media::Attribute;
use grammers_client::message::{InputMessage, Message};
use grammers_client::session::types::{PeerId, PeerKind, PeerRef};
use grammers_client::tl::{enums, functions, types};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(Convert::default()),
        Arc::new(CopyStickerSet::default()),
        Arc::new(Da::default()),
        Arc::new(Dc),
        Arc::new(Diss),
        Arc::new(Dme::default()),
        Arc::new(Eat::default()),
        Arc::new(EatGif::default()),
        Arc::new(Encode),
        Arc::new(Fbi::default()),
        Arc::new(GetStickers::default()),
        Arc::new(Gif::default()),
        Arc::new(Git),
        Arc::new(Goodnight),
        Arc::new(Google),
        Arc::new(Gt),
    ]
}

// ---------- 通用 helpers ----------
fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "..." }
}
fn args_vec(args: &str) -> Vec<String> {
    args.split_whitespace().map(|s| s.to_string()).collect()
}
async fn ed(msg: &Message, text: &str) {
    if msg.edit(text).await.is_err() {
        let _ = msg.reply(text).await;
    }
}
fn chat_key(msg: &Message) -> String {
    // teleproto chatId 格式：user 正数、chat 负数、channel -100 前缀
    msg.peer_id().bot_api_dialog_id().map(|i| i.to_string()).unwrap_or_default()
}
fn sender_bare(msg: &Message) -> Option<i64> {
    msg.sender_id().and_then(|p| p.bare_id())
}
async fn peer_ref(msg: &Message) -> PeerRef {
    match msg.peer_ref().await {
        Ok(Some(r)) => r,
        _ => msg.peer_id().to_ambient_ref(),
    }
}
fn saved_ref() -> PeerRef { PeerId::self_user().to_ambient_ref() }
fn ref_from_key(key: &str, auth: Option<i64>) -> Option<PeerRef> {
    let id: i64 = key.parse().ok()?;
    let pid = PeerId::from_bot_api_dialog_id(id)?;
    Some(match auth {
        Some(h) if h != 0 => PeerRef { id: pid, auth: grammers_client::session::types::PeerAuth::from_hash(h) },
        _ => pid.to_ambient_ref(),
    })
}
fn raw_msg(msg: &Message) -> Option<&types::Message> {
    match &msg.raw {
        enums::Message::Message(m) => Some(m),
        _ => None,
    }
}
fn msg_date(msg: &Message) -> i32 { raw_msg(msg).map(|m| m.date).unwrap_or(0) }
async fn replied(msg: &Message) -> Option<Message> {
    msg.get_reply().await.ok().flatten()
}
fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'!' | b'\'' | b'(' | b')' | b'*' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}
fn pct_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() { return Err("无效的 URL 编码字符串，请检查输入".into()); }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| "无效的 URL 编码字符串，请检查输入".to_string())?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| "无效的 URL 编码字符串，请检查输入".to_string())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "无效的 URL 编码字符串，请检查输入".to_string())
}
fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")
        .replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ")
        .split_whitespace().collect::<Vec<_>>().join(" ")
}
async fn run_cmd(prog: &str, args: &[&str], timeout_secs: u64) -> anyhow::Result<std::process::Output> {
    let out = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        tokio::process::Command::new(prog).args(args).output(),
    ).await.map_err(|_| anyhow::anyhow!("{prog} 执行超时"))??;
    Ok(out)
}
async fn has_bin(prog: &str) -> bool {
    run_cmd(prog, &["-version"], 10).await.map(|o| o.status.success()).unwrap_or(false)
}
async fn send_doc(ctx: &Ctx, msg: &Message, path: &Path, caption: &str, attrs: Vec<enums::DocumentAttribute>) -> anyhow::Result<()> {
    // InputMessage::attribute 只收 media::Attribute（无 Sticker/ImageSize/Animated），
    // 故手构 InputMediaUploadedDocument 直接带 tl DocumentAttribute 列表。
    let uploaded = ctx.client.upload_file(path).await?;
    let name_for_mime = attrs.iter().find_map(|a| match a {
        enums::DocumentAttribute::Filename(f) => Some(f.file_name.clone()),
        _ => None,
    }).unwrap_or_else(|| path.to_string_lossy().into_owned());
    let mime_type = match Path::new(&name_for_mime).extension().and_then(|e| e.to_str())
        .unwrap_or("").to_ascii_lowercase().as_str() {
        "webp" => "image/webp",
        "webm" => "video/webm",
        "gif" => "image/gif",
        "zip" => "application/zip",
        "txt" => "text/plain",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "application/octet-stream",
    }.to_string();
    let im = InputMessage::new().text(caption).media(types::InputMediaUploadedDocument {
        nosound_video: false,
        force_file: false,
        spoiler: false,
        file: uploaded.raw,
        thumb: None,
        mime_type,
        attributes: attrs,
        stickers: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    });
    msg.reply(im).await?;
    Ok(())
}
fn filename_attr(name: &str) -> enums::DocumentAttribute {
    types::DocumentAttributeFilename { file_name: name.to_string() }.into()
}
fn sticker_attr(alt: &str) -> enums::DocumentAttribute {
    types::DocumentAttributeSticker {
        mask: false,
        alt: alt.to_string(),
        stickerset: enums::InputStickerSet::Empty,
        mask_coords: None,
    }.into()
}
/// 从 enums::messages::Messages 提取 (messages, users, chats)
fn unpack_messages(r: enums::messages::Messages) -> (Vec<enums::Message>, Vec<enums::User>, Vec<enums::Chat>) {
    match r {
        enums::messages::Messages::Messages(t) => (t.messages, t.users, t.chats),
        enums::messages::Messages::Slice(t) => (t.messages, t.users, t.chats),
        enums::messages::Messages::ChannelMessages(t) => (t.messages, t.users, t.chats),
        enums::messages::Messages::NotModified(_) => (vec![], vec![], vec![]),
    }
}
fn user_photo_dc(u: &enums::User) -> Option<(i64, i32)> {
    if let enums::User::User(t) = u {
        if let Some(enums::UserProfilePhoto::Photo(p)) = &t.photo {
            return Some((p.photo_id, p.dc_id));
        }
    }
    None
}
fn chat_photo_dc(c: &enums::Chat) -> Option<(i64, i32)> {
    let photo = match c {
        enums::Chat::Chat(t) => Some(&t.photo),
        enums::Chat::Channel(t) => Some(&t.photo),
        _ => None,
    }?;
    if let enums::ChatPhoto::Photo(p) = photo { Some((p.photo_id, p.dc_id)) } else { None }
}
fn user_name(u: &enums::User) -> (String, Option<String>) {
    if let enums::User::User(t) = u {
        let name = [t.first_name.clone(), t.last_name.clone()].into_iter().flatten().collect::<Vec<_>>().join(" ");
        (if name.is_empty() { t.id.to_string() } else { name }, t.username.clone())
    } else { (String::new(), None) }
}
fn chat_name(c: &enums::Chat) -> (String, Option<String>) {
    match c {
        enums::Chat::Chat(t) => (t.title.clone(), None),
        enums::Chat::Channel(t) => (t.title.clone(), t.username.clone()),
        _ => (String::new(), None),
    }
}
#[allow(dead_code)]
struct FullPeer {
    name: String,
    username: Option<String>,
    photo: Option<(i64, i32)>, // (photo_id, dc_id)
    broadcast: bool,
}
/// 按 PeerRef 拉完整实体（users.GetFullUser / messages.GetFullChat / channels.GetFullChannel）
async fn full_peer(ctx: &Ctx, r: PeerRef) -> anyhow::Result<FullPeer> {
    let bare = r.id.bare_id().ok_or_else(|| anyhow::anyhow!("无法解析实体"))?;
    match r.id.kind() {
        PeerKind::User => {
            let enums::users::UserFull::Full(res) =
                ctx.client.invoke(&functions::users::GetFullUser { id: r.into() }).await?;
            let u = res.users.first().ok_or_else(|| anyhow::anyhow!("找不到用户"))?;
            let (name, username) = user_name(u);
            Ok(FullPeer { name, username, photo: user_photo_dc(u), broadcast: false })
        }
        PeerKind::Chat => {
            let enums::messages::ChatFull::Full(res) =
                ctx.client.invoke(&functions::messages::GetFullChat { chat_id: bare }).await?;
            let c = res.chats.iter().find(|c| !chat_name(c).0.is_empty()).or(res.chats.first())
                .ok_or_else(|| anyhow::anyhow!("找不到群组"))?;
            let (name, username) = chat_name(c);
            Ok(FullPeer { name, username, photo: chat_photo_dc(c), broadcast: false })
        }
        PeerKind::Channel => {
            let enums::messages::ChatFull::Full(res) =
                ctx.client.invoke(&functions::channels::GetFullChannel { channel: r.into() }).await?;
            let c = res.chats.iter().find(|c| matches!(c, enums::Chat::Channel(t) if t.id == bare))
                .or(res.chats.first()).ok_or_else(|| anyhow::anyhow!("找不到频道"))?;
            let (name, username) = chat_name(c);
            let broadcast = matches!(c, enums::Chat::Channel(t) if t.broadcast);
            Ok(FullPeer { name, username, photo: chat_photo_dc(c), broadcast })
        }
    }
}
/// contacts.ResolveUsername -> (PeerRef, FullPeer)
async fn resolve_username_full(ctx: &Ctx, username: &str) -> anyhow::Result<(PeerRef, FullPeer)> {
    let name = username.trim_start_matches('@');
    let res = ctx.client.invoke(&functions::contacts::ResolveUsername {
        username: name.to_string(), referer: None,
    }).await?;
    let enums::contacts::ResolvedPeer::Peer(res) = res;
    match &res.peer {
        enums::Peer::User(p) => {
            let u = res.users.iter().find(|u| matches!(u, enums::User::User(t) if t.id == p.user_id))
                .ok_or_else(|| anyhow::anyhow!("找不到用户"))?;
            let hash = if let enums::User::User(t) = u { t.access_hash.unwrap_or(0) } else { 0 };
            let r = PeerRef { id: PeerId::user_unchecked(p.user_id), auth: grammers_client::session::types::PeerAuth::from_hash(hash) };
            let (n, un) = user_name(u);
            Ok((r, FullPeer { name: n, username: un, photo: user_photo_dc(u), broadcast: false }))
        }
        enums::Peer::Channel(p) => {
            let c = res.chats.iter().find(|c| matches!(c, enums::Chat::Channel(t) if t.id == p.channel_id))
                .ok_or_else(|| anyhow::anyhow!("找不到频道"))?;
            let hash = if let enums::Chat::Channel(t) = c { t.access_hash.unwrap_or(0) } else { 0 };
            let r = PeerRef { id: PeerId::channel_unchecked(p.channel_id), auth: grammers_client::session::types::PeerAuth::from_hash(hash) };
            let (n, un) = chat_name(c);
            let broadcast = matches!(c, enums::Chat::Channel(t) if t.broadcast);
            Ok((r, FullPeer { name: n, username: un, photo: chat_photo_dc(c), broadcast }))
        }
        enums::Peer::Chat(p) => {
            let c = res.chats.first().ok_or_else(|| anyhow::anyhow!("找不到群组"))?;
            let r = PeerId::chat_unchecked(p.chat_id).to_ambient_ref();
            let (n, un) = chat_name(c);
            Ok((r, FullPeer { name: n, username: un, photo: chat_photo_dc(c), broadcast: false }))
        }
    }
}
/// 下载头像原图字节（upload.GetFile + InputPeerPhotoFileLocation，同 eatgif 原版直连方式）
async fn download_avatar(ctx: &Ctx, r: PeerRef) -> Option<Vec<u8>> {
    let full = full_peer(ctx, r).await.ok()?;
    let (photo_id, _dc) = full.photo?;
    let res = ctx.client.invoke(&functions::upload::GetFile {
        precise: true,
        cdn_supported: false,
        location: types::InputPeerPhotoFileLocation { peer: r.into(), photo_id, big: false }.into(),
        offset: 0,
        limit: 512 * 1024,
    }).await.ok()?;
    if let enums::upload::File::File(f) = res {
        if !f.bytes.is_empty() { return Some(f.bytes); }
    }
    None
}
/// 下载 document 字节（分片 upload.GetFile）
async fn download_document(ctx: &Ctx, doc: &types::Document, path: &Path) -> anyhow::Result<()> {
    let mut offset: i64 = 0;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let res = ctx.client.invoke(&functions::upload::GetFile {
            precise: true,
            cdn_supported: false,
            location: types::InputDocumentFileLocation {
                id: doc.id,
                access_hash: doc.access_hash,
                file_reference: doc.file_reference.clone(),
                thumb_size: String::new(),
            }.into(),
            offset,
            limit: 512 * 1024,
        }).await?;
        match res {
            enums::upload::File::File(f) => {
                let n = f.bytes.len();
                buf.extend_from_slice(&f.bytes);
                offset += n as i64;
                if n < 512 * 1024 { break; }
            }
            _ => anyhow::bail!("CDN 重定向下载未实现"),
        }
    }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    std::fs::write(path, buf)?;
    Ok(())
}
fn doc_of(msg: &Message) -> Option<types::Document> {
    let m = raw_msg(msg)?;
    if let Some(enums::MessageMedia::Document(d)) = &m.media {
        if let Some(enums::Document::Document(doc)) = &d.document {
            return Some(doc.clone());
        }
    }
    None
}
fn doc_attr_sticker(doc: &types::Document) -> Option<types::DocumentAttributeSticker> {
    doc.attributes.iter().find_map(|a| match a {
        enums::DocumentAttribute::Sticker(s) => Some(s.clone()),
        _ => None,
    })
}
fn chmod600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        if let Some(d) = path.parent() {
            let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
        }
    }
}

// ================= convert =================
#[derive(Default)]
struct Convert { busy: AtomicBool }
const CONVERT_HELP: &str = "🎬 视频转音频 AI 助手\n\n✅ 功能:\n • AI 智能识别: 使用 u 参数，AI 将自动查找最匹配的歌曲元数据和封面。\n • 自定义文件名: 不使用 u 参数时，可直接指定输出的 MP3 文件名。\n • 高质量转换: 将视频的音轨转换为高质量的 MP3 文件。\n • 元数据嵌入: AI 模式下，会自动将歌曲名、歌手、专辑和封面嵌入文件。\n\n📝 命令用法:（均需先回复一条视频消息；视频上限 500 MB）\n • AI 智能转换 (推荐): .convert u <歌曲名>  示例: .convert u 稻香\n • 标准转换 (自定义文件名): .convert [文件名]  示例: .convert 周杰伦-稻香-演唱会版（不提供文件名将使用视频原名）\n • AI 功能配置: .convert apikey <你的 Gemini API Key> / .convert apikey（查看）/ .convert apikey clear（清除）\n • 注意: AI 模式会把歌曲名发送到 Google Gemini、封面查询发送到 iTunes。\n • 其他命令: .convert clear（清理临时文件）";
/// Gemini 配置存原版 SQLite：assets/convert/gemini_config.db 表 config(key,value)，经 python3 sqlite3 读写
async fn gemini_cfg(ctx: &Ctx, op: &str, key: &str, value: &str) -> String {
    let dir = ctx.root.join("assets/convert");
    let _ = std::fs::create_dir_all(&dir);
    let db = dir.join("gemini_config.db");
    let script = "import sqlite3,sys\np,op,k,v=sys.argv[1:5]\nc=sqlite3.connect(p)\nc.execute('CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT NOT NULL)')\nif op=='get':\n r=c.execute('SELECT value FROM config WHERE key=?',(k,)).fetchone()\n print(r[0] if r else '',end='')\nelif op=='set':\n c.execute('INSERT OR REPLACE INTO config (key,value) VALUES (?,?)',(k,v));c.commit()\nelif op=='del':\n c.execute('DELETE FROM config WHERE key=?',(k,));c.commit()\n";
    match run_cmd("python3", &["-c", script, &db.to_string_lossy(), op, key, value], 15).await {
        Ok(o) => {
            chmod600(&db);
            String::from_utf8_lossy(&o.stdout).to_string()
        }
        Err(_) => String::new(),
    }
}
fn safe_filename(s: &str) -> String {
    let cleaned: String = s.chars().filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || *c == '.' || c.is_whitespace()).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join("_").chars().take(100).collect()
}
#[async_trait]
impl Plugin for Convert {
    fn name(&self) -> &'static str { "convert" }
    fn desc(&self) -> &'static str { "视频转 MP3（AI 识别元数据/封面）" }
    fn commands(&self) -> &'static [&'static str] { &["convert"] }
    fn help(&self) -> String { CONVERT_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let argv = args_vec(cmd.args);
        let sub = argv.first().map(|s| s.to_lowercase()).unwrap_or_default();
        if sub == "help" || (argv.is_empty() && replied(msg).await.is_none()) {
            ed(msg, CONVERT_HELP).await;
            return Ok(());
        }
        if sub == "clear" {
            if self.busy.load(Ordering::SeqCst) {
                ed(msg, "⏳ 正在转换中，clear 已跳过以免删在途文件，转换完再清理").await;
                return Ok(());
            }
            ed(msg, "🧹 正在清理临时文件...").await;
            let dir = ctx.root.join("temp/convert");
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let old = e.metadata().and_then(|m| m.modified()).ok()
                        .and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() > 3600).unwrap_or(false);
                    if old { let _ = std::fs::remove_file(e.path()); }
                }
            }
            ed(msg, "✅ 临时文件已清理").await;
            return Ok(());
        }
        if sub == "apikey" {
            let key = argv[1..].join(" ");
            if key.is_empty() {
                let cur = gemini_cfg(ctx, "get", "convert_gemini_api_key", "").await;
                if cur.is_empty() { ed(msg, "❌ 未设置 API Key。").await; }
                else { ed(msg, &format!("🔑 当前 API Key: ...{}", &cur[cur.len().saturating_sub(4)..])).await; }
            } else if key.to_lowercase() == "clear" {
                gemini_cfg(ctx, "del", "convert_gemini_api_key", "").await;
                ed(msg, "✅ API Key 已清除。").await;
            } else {
                gemini_cfg(ctx, "set", "convert_gemini_api_key", &key).await;
                ed(msg, "✅ API Key 已保存。").await;
            }
            return Ok(());
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            ed(msg, "⏳ 已有转换在进行中，等它完成再发下一条").await;
            return Ok(());
        }
        let r = self.do_convert(ctx, msg, &argv).await;
        self.busy.store(false, Ordering::SeqCst);
        if let Err(e) = r { ed(msg, &format!("❌ 转换失败\n\n错误: {e}")).await; }
        Ok(())
    }
}
impl Convert {
    async fn do_convert(&self, ctx: &Ctx, msg: &Message, argv: &[String]) -> anyhow::Result<()> {
        for bin in ["ffmpeg", "ffprobe"] {
            if !has_bin(bin).await {
                ed(msg, &format!("❌ 依赖缺失：服务器未安装 {bin}，无法转换")).await;
                return Ok(());
            }
        }
        let reply = replied(msg).await;
        let doc = reply.as_ref().and_then(doc_of);
        let (reply, doc) = match (reply, doc) {
            (Some(r), Some(d)) => (r, d),
            _ => {
                ed(msg, "❌ 使用错误\n\n请回复一个视频消息后再使用此命令。").await;
                return Ok(());
            }
        };
        if doc.size > 500 * 1024 * 1024 {
            ed(msg, "❌ 视频过大（上限 500 MB）").await;
            return Ok(());
        }
        let original = doc.attributes.iter().find_map(|a| match a {
            enums::DocumentAttribute::Filename(f) => Some(f.file_name.clone()),
            _ => None,
        }).unwrap_or_else(|| "video.mp4".to_string());
        let dir = ctx.root.join("temp/convert");
        std::fs::create_dir_all(&dir)?;
        let stamp = format!("{}_{:x}", now_ms(), rand::random::<u32>());
        let vpath = dir.join(format!("{stamp}_video"));
        let apath = dir.join(format!("{stamp}.mp3"));
        let mut final_path = apath.clone();
        let mut cover: Option<PathBuf> = None;
        let result = async {
            ed(msg, "📥 正在下载视频...").await;
            if !reply.download_media(&vpath).await? || !vpath.exists() {
                anyhow::bail!("视频下载失败");
            }
            ed(msg, "🔄 正在转换为 MP3...").await;
            let out = run_cmd("ffmpeg", &["-i", &vpath.to_string_lossy(), "-vn", "-acodec", "libmp3lame", "-q:a", "2", "-y", &apath.to_string_lossy()], 300).await?;
            if !out.status.success() || !apath.exists() { anyhow::bail!("视频转换失败，请检查 FFmpeg 是否已安装"); }
            let use_ai = argv.first().map(|s| s.to_lowercase() == "u").unwrap_or(false);
            let query = if use_ai { argv[1..].join(" ") } else { argv.join(" ") };
            let (mut title, mut artist, mut album) = (String::new(), String::new(), String::new());
            let audio_name: String;
            if use_ai && !query.is_empty() {
                let api_key = gemini_cfg(ctx, "get", "convert_gemini_api_key", "").await;
                if api_key.is_empty() { anyhow::bail!("Gemini API Key 未设置。\n请使用 .convert apikey <key> 命令设置。"); }
                ed(msg, "🤖 AI 正在识别歌曲信息...").await;
                let model = {
                    let m = gemini_cfg(ctx, "get", "GEMINI_MODEL", "").await;
                    if m.is_empty() { "gemini-1.5-flash-latest".to_string() } else { m }
                };
                let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
                let body = json!({
                    "contents": [{"role": "user", "parts": [{"text": format!("Find precise info for this song: '{query}'. Correct typos and find the most famous version. If not found, use user's query '{query}' as the song title.")}]}],
                    "systemInstruction": {"parts": [{"text": "You are a music information expert. Return information in the following format ONLY, without any other text:\n\n歌曲名: [Song Title]\n歌手: [Artist Name]\n专辑: [Album Name]\n\nIf info is unknown, use \"未知\"."}]},
                    "tools": [{"google_search": {}}]
                });
                let resp: Value = ctx.http.post(&url).header("x-goog-api-key", &api_key)
                    .timeout(Duration::from_secs(30)).json(&body).send().await?.json().await?;
                if let Some(err) = resp.pointer("/error/message").and_then(|v| v.as_str()) {
                    anyhow::bail!("Gemini API Error: {err}");
                }
                let text = resp.pointer("/candidates/0/content/parts/0/text").and_then(|v| v.as_str()).unwrap_or("");
                for line in text.lines() {
                    let val = line.split([':', '：']).nth(1).unwrap_or("").trim().to_string();
                    if line.contains("歌曲名") { title = val; }
                    else if line.contains("歌手") { artist = val; }
                    else if line.contains("专辑") { album = val; }
                }
                if title.is_empty() { title = query.clone(); }
                if artist.is_empty() { artist = "未知".into(); }
                if album.is_empty() { album = "未知".into(); }
                ed(msg, &format!("🎵 AI 识别结果:\n歌名: {title}\n歌手: {artist}\n\n正在查找封面...")).await;
                // iTunes 封面
                let cpath = dir.join(format!("{stamp}.jpg"));
                let search = format!("https://itunes.apple.com/search?term={}&entity=song&limit=1", pct_encode(&format!("{title} {artist}")));
                if let Ok(v) = async {
                    let v: Value = ctx.http.get(&search).timeout(Duration::from_secs(10)).send().await?.json().await?;
                    anyhow::Ok(v)
                }.await {
                    if let Some(img) = v.pointer("/results/0/artworkUrl100").and_then(|x| x.as_str()) {
                        let img = img.replace("100x100bb.jpg", "600x600bb.jpg");
                        if img.starts_with("https://") {
                            if let Ok(bytes) = async {
                                let b = ctx.http.get(&img).timeout(Duration::from_secs(15)).send().await?.bytes().await?;
                                anyhow::Ok(b)
                            }.await {
                                if bytes.len() <= 10 * 1024 * 1024 && std::fs::write(&cpath, &bytes).is_ok() {
                                    cover = Some(cpath);
                                }
                            }
                        }
                    }
                }
                ed(msg, "✍️ 正在写入元数据...").await;
                let fpath = dir.join(format!("{stamp}_final.mp3"));
                let mut ff: Vec<String> = vec!["-i".into(), apath.to_string_lossy().into(), "-c:a".into(), "copy".into(), "-id3v2_version".into(), "3".into()];
                if let Some(c) = &cover {
                    ff.extend(["-i".into(), c.to_string_lossy().into(), "-map".into(), "0:a".into(), "-map".into(), "1:v".into(), "-disposition:v:0".into(), "attached_pic".into()]);
                }
                ff.extend(["-metadata".into(), format!("title={title}"), "-metadata".into(), format!("artist={artist}"), "-metadata".into(), format!("album={album}"), "-y".into(), fpath.to_string_lossy().into()]);
                let refs: Vec<&str> = ff.iter().map(|s| s.as_str()).collect();
                if run_cmd("ffmpeg", &refs, 120).await.map(|o| o.status.success()).unwrap_or(false) && fpath.exists() {
                    final_path = fpath;
                }
                audio_name = format!("{} - {}.mp3", safe_filename(&title), safe_filename(&artist));
            } else if !query.is_empty() {
                title = query.clone();
                audio_name = format!("{}.mp3", safe_filename(&query));
            } else {
                let stem = original.rsplit_once('.').map(|(a, _)| a).unwrap_or(&original).to_string();
                title = stem.clone();
                audio_name = format!("{}.mp3", safe_filename(&stem));
            }
            ed(msg, "📤 正在发送文件...").await;
            let duration = run_cmd("ffprobe", &["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1", &vpath.to_string_lossy()], 30).await
                .ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok()).unwrap_or(0.0);
            let uploaded = ctx.client.upload_file(&final_path).await?;
            let mut im = InputMessage::new().text("").document(uploaded)
                .attribute(Attribute::Audio {
                    duration: Duration::from_secs(duration.round().max(0.0) as u64),
                    title: Some(if title.is_empty() { audio_name.trim_end_matches(".mp3").to_string() } else { title.clone() }),
                    performer: Some(if artist.is_empty() { "Video Converter".into() } else { artist.clone() }),
                })
                .attribute(Attribute::FileName(audio_name.clone()));
            if let Some(c) = &cover {
                if let Ok(thumb) = ctx.client.upload_file(c).await {
                    im = im.thumbnail(thumb);
                }
            }
            msg.reply(im).await?;
            let _ = msg.delete().await;
            anyhow::Ok(())
        }.await;
        for p in [&vpath, &apath, &final_path] { let _ = std::fs::remove_file(p); }
        if let Some(c) = &cover { let _ = std::fs::remove_file(c); }
        result
    }
}

// ================= copy_sticker_set =================
#[derive(Default)]
struct CopyStickerSet { busy: AtomicBool }
const CSS_HELP: &str = "📦 复制贴纸包\n\n命令格式\n• .copy_sticker_set ＜贴纸包＞ [自定义名称] [limit=数字]\n• .css ＜贴纸包＞ [自定义名称] [limit=数字]\n\n参数说明\n• ＜贴纸包＞ - 贴纸包链接或短名称（必填）\n• [自定义名称] - 新贴纸包的标题（可选）\n• [limit=数字] - 限制复制数量（最大 120，默认 100）\n\n使用示例\n• .copy_sticker_set https://t.me/addstickers/example\n• .css example_stickers 我的专属贴纸包 limit=80\n\n注意事项\n• 复制的贴纸包将保存到你的账户中\n• 如不指定名称，将使用原贴纸包名称\n• 支持静态和动态贴纸包\n• 平台限制：最多允许 120 张（超过将报错）";
#[async_trait]
impl Plugin for CopyStickerSet {
    fn name(&self) -> &'static str { "copy_sticker_set" }
    fn desc(&self) -> &'static str { "复制贴纸包" }
    fn commands(&self) -> &'static [&'static str] { &["copy_sticker_set", "css"] }
    fn help(&self) -> String { CSS_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        if self.busy.swap(true, Ordering::SeqCst) {
            ed(msg, "⏳ 已有复制任务在进行中，等它完成再发下一条").await;
            return Ok(());
        }
        let r = self.do_copy(ctx, msg, cmd.args).await;
        self.busy.store(false, Ordering::SeqCst);
        if let Err(e) = r { ed(msg, &format!("❌ 插件错误\n\n复制贴纸包时出现错误：{e}\n\n使用 .copy_sticker_set 查看帮助")).await; }
        Ok(())
    }
}
impl CopyStickerSet {
    async fn do_copy(&self, ctx: &Ctx, msg: &Message, args: &str) -> anyhow::Result<()> {
        let argv = args_vec(args.lines().next().unwrap_or(""));
        if argv.is_empty() { ed(msg, CSS_HELP).await; return Ok(()); }
        let mut set_name = argv[0].clone();
        let mut limit_override: Option<usize> = None;
        let mut title_parts: Vec<String> = Vec::new();
        for token in &argv[1..] {
            if token.to_lowercase().starts_with("limit=") {
                let v = &token[6..];
                match v.parse::<usize>() {
                    Ok(n) if n > 0 && n <= 120 => limit_override = Some(n),
                    Ok(n) if n > 120 => {
                        ed(msg, "❌ 参数错误\n\n平台限制：最多 120 张贴纸。请调整 limit 小于等于 120\n\n使用 .copy_sticker_set 查看帮助").await;
                        return Ok(());
                    }
                    _ => {
                        ed(msg, &format!("❌ 参数错误\n\nlimit 写法无效：{token}，请使用 limit=正整数（最大120）")).await;
                        return Ok(());
                    }
                }
            } else {
                title_parts.push(token.clone());
            }
        }
        if set_name.contains("t.me/addstickers/") {
            match set_name.split("t.me/addstickers/").nth(1).and_then(|s| s.split(['/', '?']).next()).filter(|s| !s.is_empty()) {
                Some(s) => set_name = s.to_string(),
                None => {
                    ed(msg, "❌ 链接格式错误\n\n无效的贴纸包链接格式\n\n使用 .copy_sticker_set 查看帮助").await;
                    return Ok(());
                }
            }
        }
        ed(msg, "🔍 正在获取贴纸包信息...").await;
        let result = ctx.client.invoke(&functions::messages::GetStickerSet {
            stickerset: types::InputStickerSetShortName { short_name: set_name.clone() }.into(),
            hash: 0,
        }).await;
        let set = match result {
            Ok(enums::messages::StickerSet::Set(s)) => s,
            _ => {
                ed(msg, &format!("❌ 贴纸包不存在\n\n无法找到贴纸包：{set_name}\n请检查贴纸包名称是否正确\n\n使用 .copy_sticker_set 查看帮助")).await;
                return Ok(());
            }
        };
        let enums::StickerSet::Set(set_info) = &set.set;
        let docs: Vec<types::Document> = set.documents.iter().filter_map(|d| match d {
            enums::Document::Document(doc) => Some(doc.clone()),
            _ => None,
        }).collect();
        if docs.is_empty() {
            ed(msg, "❌ 贴纸包为空\n\n贴纸包中没有贴纸\n\n使用 .copy_sticker_set 查看帮助").await;
            return Ok(());
        }
        let desired = limit_override.unwrap_or(100);
        let take = docs.len().min(desired.min(120));
        if docs.len() > take {
            ed(msg, &format!("📦 贴纸包：{}\n🎯 原包含 {} 个贴纸\n⚠️ 为避免超时，将只复制前 {} 个贴纸（limit={}，最大允许 120）\n\n⏳ 开始处理贴纸...", set_info.title, docs.len(), take, desired)).await;
        } else {
            ed(msg, &format!("📦 找到贴纸包：{}\n🎯 包含 {} 个贴纸\n\n⏳ 开始复制贴纸包...", set_info.title, docs.len())).await;
        }
        let mut inputs: Vec<enums::InputStickerSetItem> = Vec::new();
        for (i, doc) in docs.iter().take(take).enumerate() {
            if (i + 1) % 10 == 0 || i + 1 == take {
                let _ = msg.edit(&format!("📦 贴纸包：{}\n🎯 处理贴纸 {}/{}...", set_info.title, i + 1, take)).await;
            }
            let emoji = doc_attr_sticker(doc).map(|s| s.alt).filter(|s| !s.is_empty()).unwrap_or_else(|| "🙂".into());
            inputs.push(types::InputStickerSetItem {
                document: types::InputDocument { id: doc.id, access_hash: doc.access_hash, file_reference: doc.file_reference.clone() }.into(),
                emoji,
                mask_coords: None,
                keywords: None,
            }.into());
        }
        if inputs.is_empty() {
            ed(msg, "❌ 处理失败\n\n无法处理任何贴纸\n\n使用 .copy_sticker_set 查看帮助").await;
            return Ok(());
        }
        let new_short = format!("copied_{set_name}_{}", now_ms());
        let final_title = if title_parts.is_empty() { format!("{} (复制)", set_info.title) } else { title_parts.join(" ") };
        ed(msg, &format!("📦 贴纸包：{}\n🎯 已处理 {} 个贴纸\n\n🚀 正在创建新贴纸包...", set_info.title, inputs.len())).await;
        let create_req = functions::stickers::CreateStickerSet {
            masks: false,
            emojis: false,
            text_color: false,
            user_id: enums::InputUser::UserSelf,
            title: final_title.clone(),
            short_name: new_short.clone(),
            thumb: None,
            stickers: inputs.clone(),
            software: None,
        };
        let create = ctx.client.invoke(&create_req);
        match tokio::time::timeout(Duration::from_secs(60), create).await {
            Ok(Ok(enums::messages::StickerSet::Set(_))) => {
                ed(msg, &format!("✅ 贴纸包复制成功！\n\n📦 原贴纸包：{}\n🆕 新贴纸包：{}\n🔗 链接：https://t.me/addstickers/{}\n📊 贴纸数量：{}（limit={}）\n\n点击链接添加到 Telegram！", set_info.title, final_title, new_short, inputs.len(), desired)).await;
            }
            Ok(Ok(_)) => ed(msg, "❌ 创建失败\n\n创建贴纸包失败，请稍后重试\n\n使用 .copy_sticker_set 查看帮助").await,
            Ok(Err(e)) => {
                let s = e.to_string();
                let m = if s.contains("STICKERSET_INVALID") { "❌ 数据无效\n\n贴纸包数据无效" }
                    else if s.contains("PEER_ID_INVALID") { "❌ 用户ID无效\n\n用户ID无效" }
                    else if s.contains("SHORTNAME_OCCUPY_FAILED") { "❌ 名称被占用\n\n贴纸包名称已被占用" }
                    else { "❌ 创建错误\n\n创建贴纸包时出现错误" };
                ed(msg, &format!("{m}\n\n使用 .copy_sticker_set 查看帮助")).await;
            }
            Err(_) => ed(msg, "❌ 创建超时\n\n创建贴纸包超时，请稍后重试或尝试较小的贴纸包\n\n使用 .copy_sticker_set 查看帮助").await,
        }
        Ok(())
    }
}

// ================= da =================
#[derive(Default)]
struct Da {
    stopped: Mutex<HashSet<String>>,
    active: Mutex<HashSet<String>>,
}
const DA_HELP: &str = "批量删除自己在当前群的全部历史消息（仅群组可用，不可恢复）\n\n.da true 开始删除（true 为确认位，必填）\n.da stop 停止任务\n.da status 查看进度（进度同步到收藏夹）\n.da 查看本帮助";
const DA_DB: &str = "assets/da/database.json";
fn da_tasks(ctx: &Ctx) -> Vec<Value> {
    ctx.store.get(DA_DB).get("tasks").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}
fn da_save(ctx: &Ctx, task: &Value) {
    let mut tasks = da_tasks(ctx);
    let cid = task.get("chatId").and_then(|v| v.as_str()).unwrap_or("");
    if let Some(t) = tasks.iter_mut().find(|t| t.get("chatId").and_then(|v| v.as_str()) == Some(cid)) {
        *t = task.clone();
    } else {
        tasks.push(task.clone());
    }
    let _ = ctx.store.set(DA_DB, json!({"tasks": tasks}));
}
fn da_remove(ctx: &Ctx, chat_id: &str) {
    let tasks: Vec<Value> = da_tasks(ctx).into_iter().filter(|t| t.get("chatId").and_then(|v| v.as_str()) != Some(chat_id)).collect();
    let _ = ctx.store.set(DA_DB, json!({"tasks": tasks}));
}
fn da_get(ctx: &Ctx, chat_id: &str) -> Option<Value> {
    da_tasks(ctx).into_iter().find(|t| t.get("chatId").and_then(|v| v.as_str()) == Some(chat_id))
}
async fn da_progress(ctx: &Ctx, task: &mut Value, status: &str) {
    let start = task.get("startTime").and_then(|v| v.as_i64()).unwrap_or(now_ms());
    let elapsed = (now_ms() - start).max(0);
    let deleted = task.get("deletedMessages").and_then(|v| v.as_i64()).unwrap_or(0);
    let speed = if deleted > 0 && elapsed > 0 { format!("{:.2}", deleted as f64 / (elapsed as f64 / 1000.0)) } else { "0".into() };
    let running = task.get("isRunning").and_then(|v| v.as_bool()).unwrap_or(false);
    let paused = task.get("isPaused").and_then(|v| v.as_bool()).unwrap_or(false);
    let sleep_until = task.get("sleepUntil").and_then(|v| v.as_i64());
    let status_text = if running { "🟢 运行中".to_string() }
        else if sleep_until.map(|s| s > now_ms()).unwrap_or(false) {
            format!("😴 休眠中 ({}秒)", (sleep_until.unwrap() - now_ms() + 999) / 1000)
        } else if paused { "⏸️ 已暂停".into() } else { "⏹️ 已停止".into() };
    let errors: Vec<String> = task.get("errors").and_then(|v| v.as_array())
        .map(|a| a.iter().rev().take(3).rev().filter_map(|e| e.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
    let last = task.get("lastUpdate").and_then(|v| v.as_i64()).unwrap_or(now_ms());
    let last_str = chrono::DateTime::from_timestamp_millis(last)
        .map(|d| d.with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap()).format("%Y/%m/%d %H:%M:%S").to_string())
        .unwrap_or_default();
    let text = format!(
        "📊 删除任务{status}\n\n群聊: {}\n状态: {status_text}\n\n📈 统计信息:\n• 已删除: {deleted} 条\n• 删除速度: {speed} 条/秒\n• 运行时长: {}小时 {}分钟 {}秒\n\n最后更新: {last_str}{}",
        task.get("chatName").and_then(|v| v.as_str()).unwrap_or("未知群组"),
        elapsed / 3600000, (elapsed % 3600000) / 60000, (elapsed % 60000) / 1000,
        if errors.is_empty() { String::new() } else { format!("\n\n⚠️ 最近错误:\n{}", errors.join("\n")) }
    );
    if let Some(id) = task.get("savedMessageId").and_then(|v| v.as_i64()) {
        if ctx.client.edit_message(saved_ref(), id as i32, text.as_str()).await.is_ok() {
            return;
        }
    }
    if let Ok(sent) = ctx.client.send_message(saved_ref(), text.as_str()).await {
        task["savedMessageId"] = json!(sent.id());
        da_save(ctx, task);
    }
}
#[async_trait]
impl Plugin for Da {
    fn name(&self) -> &'static str { "da" }
    fn desc(&self) -> &'static str { "批量删除自己在当前群的全部历史消息" }
    fn commands(&self) -> &'static [&'static str] { &["da"] }
    fn help(&self) -> String { DA_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let sub = args_vec(cmd.args).first().map(|s| s.to_lowercase()).unwrap_or_default();
        if msg.peer_id().kind() == PeerKind::User {
            ed(msg, "❌ 仅群组可用").await;
            return Ok(());
        }
        let task_id = chat_key(msg);
        if sub.is_empty() || sub == "help" || sub == "h" {
            ed(msg, DA_HELP).await;
            return Ok(());
        }
        // 残留 isRunning 且本进程未在跑 -> 已中断
        let mark_stale = |ctx: &Ctx, task: &mut Value| {
            if task.get("isRunning").and_then(|v| v.as_bool()).unwrap_or(false)
                && !self.active.lock().unwrap().contains(&task_id) {
                task["isRunning"] = json!(false);
                task["isPaused"] = json!(true);
                task["sleepUntil"] = Value::Null;
                task["lastUpdate"] = json!(now_ms());
                if let Some(e) = task.get_mut("errors").and_then(|v| v.as_array_mut()) {
                    e.push(json!("进程重启或插件重载，任务已中断（未自动续跑，再发 da true 续删）"));
                }
                da_save(ctx, task);
            }
        };
        if sub == "stop" {
            self.stopped.lock().unwrap().insert(task_id.clone());
            if let Some(mut task) = da_get(ctx, &task_id) {
                task["isRunning"] = json!(false);
                task["isPaused"] = json!(true);
                da_save(ctx, &task);
                da_progress(ctx, &mut task, "已手动停止").await;
            }
            let _ = msg.delete().await;
            return Ok(());
        }
        if sub == "status" {
            if let Some(mut task) = da_get(ctx, &task_id) {
                mark_stale(ctx, &mut task);
                da_progress(ctx, &mut task, "状态查询").await;
            }
            let _ = msg.delete().await;
            return Ok(());
        }
        if sub != "true" {
            ed(msg, "❌ 未知命令").await;
            return Ok(());
        }
        let mut task = da_get(ctx, &task_id).unwrap_or_else(|| json!({
            "chatId": task_id, "chatName": "未知群组", "startTime": now_ms(),
            "deletedMessages": 0, "isRunning": true, "isPaused": false,
            "sleepUntil": null, "lastUpdate": now_ms(), "lastLogTime": now_ms(), "errors": []
        }));
        mark_stale(ctx, &mut task);
        if task.get("isRunning").and_then(|v| v.as_bool()).unwrap_or(false) {
            let _ = msg.delete().await;
            return Ok(());
        }
        let r = peer_ref(msg).await;
        if let Ok(full) = full_peer(ctx, r).await {
            if !full.name.is_empty() { task["chatName"] = json!(full.name); }
        }
        self.stopped.lock().unwrap().remove(&task_id);
        task["isRunning"] = json!(true);
        task["isPaused"] = json!(false);
        task["lastUpdate"] = json!(now_ms());
        da_save(ctx, &task);
        let _ = msg.delete().await;
        self.active.lock().unwrap().insert(task_id.clone());
        let result = self.run_delete(ctx, msg, r, &mut task).await;
        self.active.lock().unwrap().remove(&task_id);
        match result {
            Ok(true) => {
                task["isRunning"] = json!(false);
                task["lastUpdate"] = json!(now_ms());
                da_save(ctx, &task);
                da_progress(ctx, &mut task, "任务完成").await;
                self.stopped.lock().unwrap().remove(&task_id);
                da_remove(ctx, &task_id);
            }
            Ok(false) => {} // 已停止/暂停/未找到，状态已在 run_delete 内落盘
            Err(e) => {
                task["isRunning"] = json!(false);
                task["isPaused"] = json!(true);
                if let Some(errs) = task.get_mut("errors").and_then(|v| v.as_array_mut()) {
                    errs.push(json!(format!("删除失败: {e}")));
                }
                da_save(ctx, &task);
                da_progress(ctx, &mut task, "执行失败").await;
            }
        }
        Ok(())
    }
}
impl Da {
    /// Ok(true)=删完，Ok(false)=停止/暂停/未找到
    async fn run_delete(&self, ctx: &Ctx, msg: &Message, r: PeerRef, task: &mut Value) -> anyhow::Result<bool> {
        let task_id = chat_key(msg);
        da_progress(ctx, task, "任务已启动").await;
        let mut offset_id = 0;
        let mut found_any = false;
        loop {
            if self.stopped.lock().unwrap().contains(&task_id) {
                task["isRunning"] = json!(false);
                task["isPaused"] = json!(true);
                da_save(ctx, task);
                da_progress(ctx, task, "已停止").await;
                return Ok(false);
            }
            let res = ctx.client.invoke(&functions::messages::Search {
                peer: r.into(),
                q: String::new(),
                from_id: Some(PeerId::user_unchecked(ctx.me_id).to_ambient_ref().into()),
                saved_peer_id: None,
                saved_reaction: None,
                top_msg_id: None,
                filter: types::InputMessagesFilterEmpty {}.into(),
                min_date: 0,
                max_date: 0,
                offset_id,
                add_offset: 0,
                limit: 100,
                max_id: 0,
                min_id: 0,
                hash: 0,
            }).await?;
            let (messages, _, _) = unpack_messages(res);
            if messages.is_empty() { break; }
            offset_id = messages.last().map(|m| m.id()).unwrap_or(0);
            let ids: Vec<i32> = messages.iter().filter_map(|m| match m {
                enums::Message::Message(t) if t.from_id.as_ref().map(|p| PeerId::from(p).bare_id() == Some(ctx.me_id)).unwrap_or(t.out) => Some(t.id),
                _ => None,
            }).collect();
            if !ids.is_empty() {
                found_any = true;
                // 批量删除，FLOOD_WAIT 暂停重试（上限 5 次），失败逐个删
                let mut retries = 0;
                loop {
                    match ctx.client.delete_messages(r, &ids).await {
                        Ok(_) => {
                            let d = task.get("deletedMessages").and_then(|v| v.as_i64()).unwrap_or(0) + ids.len() as i64;
                            task["deletedMessages"] = json!(d);
                            task["lastUpdate"] = json!(now_ms());
                            da_save(ctx, task);
                            break;
                        }
                        Err(e) => {
                            let s = e.to_string();
                            if s.contains("FLOOD_WAIT") && retries < 5 {
                                let wait: u64 = s.chars().filter(|c| c.is_ascii_digit()).collect::<String>()
                                    .parse().unwrap_or(30).min(3600);
                                task["sleepUntil"] = json!(now_ms() + wait as i64 * 1000);
                                if let Some(errs) = task.get_mut("errors").and_then(|v| v.as_array_mut()) {
                                    errs.push(json!(format!("FLOOD_WAIT：暂停 {wait} 秒后重试")));
                                }
                                da_save(ctx, task);
                                da_progress(ctx, task, &format!("FLOOD_WAIT 暂停 {wait} 秒")).await;
                                tokio::time::sleep(Duration::from_secs(wait)).await;
                                task["sleepUntil"] = Value::Null;
                                retries += 1;
                                continue;
                            }
                            if s.contains("FLOOD_WAIT") {
                                task["isPaused"] = json!(true);
                                if let Some(errs) = task.get_mut("errors").and_then(|v| v.as_array_mut()) {
                                    errs.push(json!("FLOOD_WAIT 重试耗尽，任务暂停（再发 da true 续删）"));
                                }
                            }
                            for id in &ids {
                                if ctx.client.delete_messages(r, &[*id]).await.is_ok() {
                                    let d = task.get("deletedMessages").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
                                    task["deletedMessages"] = json!(d);
                                }
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                            da_save(ctx, task);
                            break;
                        }
                    }
                }
                if task.get("isPaused").and_then(|v| v.as_bool()).unwrap_or(false) {
                    task["isRunning"] = json!(false);
                    da_save(ctx, task);
                    da_progress(ctx, task, "已暂停").await;
                    return Ok(false);
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if !found_any {
            task["isRunning"] = json!(false);
            da_save(ctx, task);
            da_progress(ctx, task, "未找到消息").await;
            da_remove(ctx, &task_id);
            return Ok(false);
        }
        Ok(true)
    }
}

// ================= dc =================
struct Dc;
#[async_trait]
impl Plugin for Dc {
    fn name(&self) -> &'static str { "dc" }
    fn desc(&self) -> &'static str { "DC 查询（依据头像所在数据中心）" }
    fn commands(&self) -> &'static [&'static str] { &["dc"] }
    fn help(&self) -> String {
        "📍 DC 查询\n\n• .dc - 当前群组/频道的 DC（无参数）\n• .dc @用户名 / .dc 用户ID - 指定用户的 DC（最多一个）\n• 回复一条消息发 .dc - 被回复者的 DC\n\n依据头像所在数据中心判断，目标未设置头像时无法获取。".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let argv = args_vec(cmd.args);
        if argv.len() > 1 {
            ed(msg, "❌ 参数错误，最多只能指定一个用户").await;
            return Ok(());
        }
        ed(msg, "🔍 正在获取 DC 信息...").await;
        // 回复消息：被回复者
        if let Some(reply) = replied(msg).await {
            let Some(sid) = sender_bare(&reply) else {
                ed(msg, "❌ 无法获取回复消息的发送者").await;
                return Ok(());
            };
            // sender 可能是频道身份
            let r = match reply.sender_id() {
                Some(pid) => {
                    let base = match reply.sender_ref().await { Ok(Some(x)) => x, _ => pid.to_ambient_ref() };
                    base
                }
                None => PeerId::user_unchecked(sid).to_ambient_ref(),
            };
            match full_peer(ctx, r).await {
                Ok(full) => match full.photo {
                    Some((_, dc)) => ed(msg, &format!("📍 {} 所在数据中心为: DC{dc}", full.name)).await,
                    None => ed(msg, "❌ 目标用户没有头像，无法获取 DC 信息").await,
                },
                Err(_) => {
                    // 回退当前对话头像
                    match full_peer(ctx, peer_ref(msg).await).await {
                        Ok(full) => match full.photo {
                            Some((_, dc)) => ed(msg, &format!("📍 {} 所在数据中心为: DC{dc}", full.name)).await,
                            None => ed(msg, "❌ 回复的消息所在对话需要先设置头像").await,
                        },
                        Err(_) => ed(msg, "❌ 无法获取该对象的 DC 信息").await,
                    }
                }
            }
            return Ok(());
        }
        if argv.is_empty() {
            match full_peer(ctx, peer_ref(msg).await).await {
                Ok(full) => match full.photo {
                    Some((_, dc)) => ed(msg, &format!("📍 {} 所在数据中心为: DC{dc}", if full.name.is_empty() { "当前聊天".into() } else { full.name })).await,
                    None => ed(msg, "❌ 当前群组/频道没有头像，无法获取 DC 信息").await,
                },
                Err(e) => ed(msg, &format!("❌ DC 查询失败: {e}")).await,
            }
            return Ok(());
        }
        let param = &argv[0];
        // @提及实体优先
        let mut target: Option<PeerRef> = None;
        if let Some(m) = raw_msg(msg) {
            if let Some(entities) = &m.entities {
                for e in entities {
                    if let enums::MessageEntity::MentionName(mn) = e {
                        target = Some(PeerId::user_unchecked(mn.user_id).to_ambient_ref());
                        break;
                    }
                }
            }
        }
        let full = if let Some(r) = target {
            full_peer(ctx, r).await
        } else if param.chars().all(|c| c.is_ascii_digit()) {
            match param.parse::<i64>() {
                Ok(id) if id > 0 => full_peer(ctx, PeerId::user_unchecked(id).to_ambient_ref()).await,
                _ => Err(anyhow::anyhow!("用户ID过长，请检查输入")),
            }
        } else {
            resolve_username_full(ctx, param).await.map(|(_, f)| f)
        };
        match full {
            Ok(full) => match full.photo {
                Some((_, dc)) => ed(msg, &format!("📍 {} 所在数据中心为: DC{dc}", if full.name.is_empty() { "未知用户".into() } else { full.name })).await,
                None => ed(msg, "❌ 目标用户需要先设置头像才能获取 DC 信息").await,
            },
            Err(e) => {
                let s = e.to_string();
                if s.contains("USERNAME_NOT_OCCUPIED") || s.contains("USERNAME_INVALID") {
                    ed(msg, "❌ 没有找到指定的用户").await;
                } else {
                    ed(msg, &format!("❌ 获取用户信息失败: {}", trunc(&s, 100))).await;
                }
            }
        }
        Ok(())
    }
}

// ================= diss =================
struct Diss;
#[async_trait]
impl Plugin for Diss {
    fn name(&self) -> &'static str { "diss" }
    fn desc(&self) -> &'static str { "儒雅随和版祖安语录" }
    fn commands(&self) -> &'static [&'static str] { &["diss"] }
    fn help(&self) -> String { "🗣️ 儒雅随和版祖安语录\n\n• .diss - 随机获取一条语录（无参数，数据来自第三方接口）".into() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        if !cmd.args.trim().is_empty() {
            ed(msg, "❌ 本命令无参数，直接发送 .diss").await;
            return Ok(());
        }
        ed(msg, "🔄 正在获取儒雅随和语录...").await;
        for attempt in 1..=5u32 {
            let r = async {
                let resp = ctx.http.get("https://api.oddfar.com/yl/q.php?c=1009&encode=text")
                    .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
                    .timeout(Duration::from_secs(5)).send().await?;
                let status = resp.status();
                let text = resp.text().await?;
                anyhow::Ok((status, text))
            }.await;
            if let Ok((status, text)) = r {
                let t = text.trim();
                if status.is_success() && !t.is_empty() {
                    ed(msg, &trunc(t, 4000)).await;
                    return Ok(());
                }
            }
            if attempt < 5 {
                tokio::time::sleep(Duration::from_millis(500 * 2u64.pow(attempt - 1))).await;
            }
        }
        ed(msg, "❌ 出错了呜呜呜 ~ 试了好多好多次都无法访问到 API 服务器。").await;
        Ok(())
    }
}

// ================= dme =================
#[derive(Default)]
struct Dme { active: Mutex<HashSet<String>> }
const DME_HELP: &str = "🗑️ 智能防撤回删除插件\n\n命令格式：\n.dme [数量]\n.dme -f [数量]\n\n可用命令：\n• .dme [数量] - 快速删除指定数量的消息\n• .dme -f [数量] - 防撤回模式（替换媒体后删除）\n\n智能适配：\n• 自动检测禁止转发和复制的群组\n• 受限群组自动切换传统遍历模式\n• API搜索失败时自动回退处理\n\n示例：\n• .dme 10 - 快速删除最近10条消息\n• .dme -f 100 - 防撤回删除最近100条消息\n• .dme 999 - 删除自己在当前会话的全部消息（999 或 999999 为不限量约定值）";
fn dme_unlimited(n: i64) -> bool { n == 999 || n == 999999 }
struct RawInfo {
    id: i32,
    out: bool,
    sender: Option<i64>,
    sender_pid: Option<PeerId>,
    date: i32,
    text: String,
    has_media: bool,
    is_webpage: bool,
    is_sticker: bool,
    topic: Option<i32>,
}
fn raw_info(m: &enums::Message) -> Option<RawInfo> {
    let enums::Message::Message(t) = m else { return None };
    let (has_media, is_webpage, is_sticker) = match &t.media {
        None => (false, false, false),
        Some(enums::MessageMedia::WebPage(_)) => (true, true, false),
        Some(enums::MessageMedia::Document(d)) => {
            let st = matches!(&d.document, Some(enums::Document::Document(doc)) if doc_attr_sticker(doc).is_some());
            (true, false, st)
        }
        Some(_) => (true, false, false),
    };
    let topic = match &t.reply_to {
        Some(enums::MessageReplyHeader::Header(h)) => h.reply_to_top_id.or(h.reply_to_msg_id),
        _ => None,
    };
    Some(RawInfo {
        id: t.id,
        out: t.out,
        sender: t.from_id.as_ref().and_then(|p| PeerId::from(p).bare_id()),
        sender_pid: t.from_id.as_ref().map(PeerId::from),
        date: t.date,
        text: t.message.clone(),
        has_media,
        is_webpage,
        is_sticker,
        topic,
    })
}
async fn dme_troll_image(ctx: &Ctx) -> Option<PathBuf> {
    let path = ctx.root.join("assets/dme/dme_troll_image.png");
    if path.exists() { return Some(path); }
    let _ = std::fs::create_dir_all(path.parent()?);
    let bytes = ctx.http.get("https://raw.githubusercontent.com/EAlyce/Musegram/main/musegram.png")
        .timeout(Duration::from_secs(15)).send().await.ok()?.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 5 * 1024 * 1024 { return None; }
    std::fs::write(&path, &bytes).ok()?;
    Some(path)
}
async fn dme_delete(ctx: &Ctx, r: PeerRef, ids: &[i32]) -> anyhow::Result<()> {
    // 带重试（3 次，间隔递增），删后触发跨平台同步刷新
    let mut last = None;
    for i in 0..=3 {
        match ctx.client.delete_messages(r, ids).await {
            Ok(_) => {
                let _ = ctx.client.invoke(&functions::updates::GetState {}).await;
                return Ok(());
            }
            Err(e) => {
                last = Some(e);
                if i < 3 { tokio::time::sleep(Duration::from_millis(2000 * (i as u64 + 1))).await; }
            }
        }
    }
    Err(last.unwrap().into())
}
#[async_trait]
impl Plugin for Dme {
    fn name(&self) -> &'static str { "dme" }
    fn desc(&self) -> &'static str { "智能防撤回删除插件" }
    fn commands(&self) -> &'static [&'static str] { &["dme"] }
    fn help(&self) -> String { DME_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let argv = args_vec(cmd.args);
        let sub = argv.first().map(|s| s.to_lowercase()).unwrap_or_default();
        if sub.is_empty() || sub == "help" || sub == "h" {
            ed(msg, DME_HELP).await;
            return Ok(());
        }
        let anti = sub == "-f";
        let count_arg = if anti { argv.get(1) } else { argv.first() };
        let Some(count) = count_arg.and_then(|s| s.parse::<i64>().ok()).filter(|n| *n > 0) else {
            if anti && argv.len() < 2 {
                ed(msg, "❌ 参数错误: 请指定删除数量\n\n💡 使用 .dme -f [数量]").await;
            } else {
                ed(msg, "❌ 参数错误: 删除数量必须为正整数\n\n💡 使用 .dme [数量] 或 .dme -f [数量]").await;
            }
            return Ok(());
        };
        let effective = if dme_unlimited(count) { count } else { count.min(2000) };
        let key = chat_key(msg);
        if !self.active.lock().unwrap().insert(key.clone()) {
            ed(msg, "❌ 当前会话已有 DME 删除任务正在执行，请等待任务完成").await;
            return Ok(());
        }
        let r = peer_ref(msg).await;
        let topic = raw_msg(msg).and_then(|m| match &m.reply_to {
            Some(enums::MessageReplyHeader::Header(h)) => h.reply_to_top_id.or(h.reply_to_msg_id),
            _ => None,
        });
        let max_id = msg.id();
        let _ = msg.delete().await;
        let result = self.run(ctx, r, effective, anti, topic, max_id).await;
        self.active.lock().unwrap().remove(&key);
        if let Err(e) = result {
            // 原版失败时编辑命令消息；命令已删则发新消息
            let _ = msg.reply(format!("❌ 操作失败: {e}")).await;
        }
        Ok(())
    }
}
impl Dme {
    async fn run(&self, ctx: &Ctx, r: PeerRef, count: i64, anti: bool, topic: Option<i32>, max_id: i32) -> anyhow::Result<()> {
        let target: i64 = if dme_unlimited(count) { i64::MAX } else { count };
        let is_saved = r.id.kind() == PeerKind::User && r.id.bare_id() == Some(ctx.me_id);
        if is_saved {
            // 收藏夹直接按数量删（不做媒体编辑）
            let mut offset = 0;
            let mut done: i64 = 0;
            while done < target {
                let limit = if target == i64::MAX { 100 } else { (target - done).min(100) as i32 };
                let res = ctx.client.invoke(&functions::messages::GetHistory {
                    peer: r.into(), offset_id: offset, offset_date: 0, add_offset: 0,
                    limit, max_id: 0, min_id: 0, hash: 0,
                }).await?;
                let (messages, _, _) = unpack_messages(res);
                let infos: Vec<RawInfo> = messages.iter().filter_map(raw_info).collect();
                if infos.is_empty() { break; }
                offset = infos.last().unwrap().id;
                let ids: Vec<i32> = infos.iter().filter(|i| i.id <= max_id).map(|i| i.id).collect();
                if ids.is_empty() { continue; }
                dme_delete(ctx, r, &ids).await?;
                done += ids.len() as i64;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            return Ok(());
        }
        // 频道/超级群（含频道身份发言）走历史遍历；其余先 Search 流式，失败回退遍历
        if r.id.kind() == PeerKind::Channel {
            return self.traditional(ctx, r, target, anti, topic, max_id).await;
        }
        let troll = if anti { dme_troll_image(ctx).await } else { None };
        let mut processed: i64 = 0;
        let mut offset = 0;
        let mut fails = 0;
        while processed < target {
            let limit = if target == i64::MAX { 50 } else { (target - processed).min(if anti { 50 } else { 100 }) as i32 };
            let res = ctx.client.invoke(&functions::messages::Search {
                peer: r.into(),
                q: String::new(),
                from_id: Some(PeerId::user_unchecked(ctx.me_id).to_ambient_ref().into()),
                saved_peer_id: None,
                saved_reaction: None,
                top_msg_id: topic,
                filter: types::InputMessagesFilterEmpty {}.into(),
                min_date: 0, max_date: 0, offset_id: offset, add_offset: 0,
                limit, max_id: 0, min_id: 0, hash: 0,
            }).await;
            let messages = match res {
                Ok(m) => unpack_messages(m).0,
                Err(_) => {
                    fails += 1;
                    if fails >= 2 {
                        if processed > 0 { return Ok(()); }
                        return self.traditional(ctx, r, target, anti, topic, max_id).await;
                    }
                    tokio::time::sleep(Duration::from_millis(2000)).await;
                    continue;
                }
            };
            let infos: Vec<RawInfo> = messages.iter().filter_map(raw_info).collect();
            if infos.is_empty() { break; }
            offset = infos.last().unwrap().id;
            let mine: Vec<&RawInfo> = infos.iter().filter(|i| {
                i.id <= max_id
                    && topic.map(|t| i.topic == Some(t)).unwrap_or(true)
                    && (i.sender == Some(ctx.me_id) || i.out)
            }).collect();
            if mine.is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            if anti {
                self.anti_edit(ctx, r, &mine, troll.as_deref()).await;
            }
            let ids: Vec<i32> = mine.iter().map(|i| i.id).collect();
            // 自适应批次：失败拆半
            let mut batch = 50usize;
            let mut i = 0;
            while i < ids.len() {
                let end = (i + batch).min(ids.len());
                match dme_delete(ctx, r, &ids[i..end]).await {
                    Ok(()) => {
                        i = end;
                        batch = (batch + 5).min(100);
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    Err(_) => {
                        if end - i == 1 { i += 1; } else { batch = ((end - i) / 2).max(1); }
                        tokio::time::sleep(Duration::from_millis(2000)).await;
                    }
                }
            }
            processed += mine.len() as i64;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if processed == 0 {
            return self.traditional(ctx, r, target, anti, topic, max_id).await;
        }
        Ok(())
    }
    async fn anti_edit(&self, ctx: &Ctx, r: PeerRef, mine: &[&RawInfo], troll: Option<&Path>) {
        let now = (now_ms() / 1000) as i32;
        let mut edited = false;
        for i in mine {
            if now - i.date > 172800 { continue; } // 超 48h 不可编辑
            if i.has_media && !i.is_webpage && !i.is_sticker {
                if let Some(path) = troll {
                    if let Ok(up) = ctx.client.upload_file(path).await {
                        let im = InputMessage::new().text("").photo(up);
                        if ctx.client.edit_message(r, i.id, im).await.is_ok() { edited = true; }
                    }
                }
            } else if !i.has_media && i.text != "占位符"
                && ctx.client.edit_message(r, i.id, "占位符").await.is_ok() { edited = true; }
        }
        if edited { tokio::time::sleep(Duration::from_millis(1000)).await; }
    }
    async fn traditional(&self, ctx: &Ctx, r: PeerRef, target: i64, anti: bool, topic: Option<i32>, max_id: i32) -> anyhow::Result<()> {
        let troll = if anti { dme_troll_image(ctx).await } else { None };
        // 发送身份集合（频道身份发言）
        let mut send_as: HashSet<i64> = HashSet::new();
        if r.id.kind() == PeerKind::Channel {
            if let Ok(enums::channels::SendAsPeers::Peers(res)) = ctx.client.invoke(
                &functions::channels::GetSendAs {
                    for_paid_reactions: false, for_live_stories: false, peer: r.into(),
                }).await {
                for p in &res.peers {
                    let enums::SendAsPeer::Peer(sp) = p;
                    if let Some(id) = PeerId::from(&sp.peer).bot_api_dialog_id() {
                        send_as.insert(id);
                    }
                }
            }
        }
        let max_empty = if r.id.kind() == PeerKind::Channel { 300 } else { 3 };
        let mut processed: i64 = 0;
        let mut offset = 0;
        let mut empty = 0;
        while processed < target && empty < max_empty {
            let res = ctx.client.invoke(&functions::messages::GetHistory {
                peer: r.into(), offset_id: offset, offset_date: 0, add_offset: 0,
                limit: 100, max_id: 0, min_id: 0, hash: 0,
            }).await;
            let messages = match res {
                Ok(m) => unpack_messages(m).0,
                Err(_) => {
                    empty += 1;
                    tokio::time::sleep(Duration::from_millis(2000)).await;
                    continue;
                }
            };
            let infos: Vec<RawInfo> = messages.iter().filter_map(raw_info).collect();
            if infos.is_empty() { break; }
            offset = infos.last().unwrap().id;
            let mine: Vec<&RawInfo> = infos.iter().filter(|i| {
                i.id <= max_id
                    && topic.map(|t| i.topic == Some(t)).unwrap_or(true)
                    && (i.out || i.sender == Some(ctx.me_id)
                        || i.sender_pid.and_then(|p| p.bot_api_dialog_id()).map(|id| send_as.contains(&id)).unwrap_or(false))
            }).collect();
            if mine.is_empty() {
                empty += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            empty = 0;
            let take = if target == i64::MAX { mine.len() } else { mine.len().min((target - processed) as usize) };
            let mine = &mine[..take];
            if anti {
                self.anti_edit(ctx, r, mine, troll.as_deref()).await;
            }
            let ids: Vec<i32> = mine.iter().map(|i| i.id).collect();
            for chunk in ids.chunks(20) {
                let _ = dme_delete(ctx, r, chunk).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            processed += take as i64;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }
}

// ================= eat / eatgif 共用合成 =================
async fn ffprobe_size(path: &Path) -> Option<(i64, i64)> {
    let out = run_cmd("ffprobe", &["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0", &path.to_string_lossy()], 15).await.ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let mut it = s.trim().split(',');
    Some((it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?))
}
/// 把 avatar 按 role(mask/x/y/rotate/brightness) 合成到 base 上，输出 out（格式按扩展名）
async fn composite_roles(
    base: &Path,
    roles: &[(PathBuf, PathBuf, i64, i64, f64, f64)], // (avatar, mask, x, y, rotate_deg, brightness)
    out: &Path,
    extra_vf: Option<&str>,
) -> anyhow::Result<()> {
    let mut args: Vec<String> = vec!["-nostdin".into(), "-y".into(), "-i".into(), base.to_string_lossy().into()];
    let mut filters: Vec<String> = Vec::new();
    let mut cur = "[0:v]".to_string();
    for (idx, (avatar, mask, x, y, rotate, brightness)) in roles.iter().enumerate() {
        let (mw, mh) = ffprobe_size(mask).await.ok_or_else(|| anyhow::anyhow!("无法读取 mask 尺寸"))?;
        let ai = 1 + idx * 2;
        let mi = ai + 1;
        args.extend(["-i".into(), avatar.to_string_lossy().into(), "-i".into(), mask.to_string_lossy().into()]);
        let rad = rotate * std::f64::consts::PI / 180.0;
        let bright = if *brightness != 0.0 { format!(",eq=brightness={:.3}", brightness - 1.0) } else { String::new() };
        filters.push(format!(
            "[{ai}:v]scale={mw}:{mh},rotate={rad:.4}:ow=rotw(iw):oh=roth(ih):c=none,crop={mw}:{mh}{bright}[av{idx}];[av{idx}][{mi}:v]alphamerge,format=rgba[icon{idx}];{cur}[icon{idx}]overlay={x}:{y}:format=auto[ov{idx}]"
        ));
        cur = format!("[ov{idx}]");
    }
    if let Some(vf) = extra_vf {
        filters.push(format!("{cur}{vf}[final]"));
        cur = "[final]".into();
    }
    if filters.is_empty() {
        args.extend(["-vf".into(), extra_vf.unwrap_or("null").into()]);
    } else {
        args.extend(["-filter_complex".into(), filters.join(";"), "-map".into(), cur]);
    }
    args.push(out.to_string_lossy().into());
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let o = run_cmd("ffmpeg", &refs, 120).await?;
    if !o.status.success() || !out.exists() {
        anyhow::bail!("ffmpeg 合成失败: {}", trunc(&String::from_utf8_lossy(&o.stderr), 300));
    }
    Ok(())
}
fn role_of(entry: &Value, key: &str) -> Option<(String, i64, i64, f64, f64)> {
    let r = entry.get(key)?;
    Some((
        r.get("mask")?.as_str()?.to_string(),
        r.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
        r.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
        r.get("rotate").and_then(|v| v.as_f64()).unwrap_or(0.0),
        r.get("brightness").and_then(|v| v.as_f64()).unwrap_or(0.0),
    ))
}

// ================= eat =================
#[derive(Default)]
struct Eat {
    config: Mutex<Option<Value>>,       // resources
    base_url: Mutex<String>,
    cache: Mutex<HashMap<String, Vec<u8>>>,
}
const EAT_HELP: &str = "表情包插件，智能缓存机制，首次使用自动下载配置\n• .eat - 获取表情包列表（优先使用缓存）\n• .eat set [url] - 强制更新配置（覆盖缓存；url 仅限 GitHub/raw.githubusercontent.com）\n• 回复消息 + .eat <名称> - 用对方头像生成指定表情包\n• 回复消息 + .eat - 随机生成表情包\n• .eat2 同 eat，但用被回复消息中的图片代替对方头像（回复图片消息使用）";
const EAT_CONFIG_URL: &str = "https://raw.githubusercontent.com/MusegramOrg/Musegram-Plugins/refs/heads/main/eat/config.json";
impl Eat {
    async fn load_config(&self, ctx: &Ctx, url: &str, force: bool) -> anyhow::Result<()> {
        if !force && self.config.lock().unwrap().is_some() { return Ok(()); }
        // 仅允许 GitHub 资源域名
        let host = url.split("://").nth(1).and_then(|s| s.split('/').next()).unwrap_or("");
        if !url.starts_with("https://") || !["github.com", "raw.githubusercontent.com"].contains(&host) {
            anyhow::bail!("不允许的资源域名: {host}");
        }
        let text = ctx.http.get(url).timeout(Duration::from_secs(15)).send().await?.text().await?;
        let full: Value = serde_json::from_str(&text)?;
        let resources = full.get("resources").cloned().ok_or_else(|| anyhow::anyhow!("配置文件格式错误，缺少resources 字段"))?;
        // https://raw.githubusercontent.com/<owner>/<repo>/refs/heads/<branch>/...
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() < 8 || parts[5] != "refs" || parts[6] != "heads" {
            anyhow::bail!("URL格式不正确");
        }
        *self.base_url.lock().unwrap() = format!("https://github.com/{}/{}/raw/{}", parts[3], parts[4], parts[7]);
        *self.config.lock().unwrap() = Some(resources);
        Ok(())
    }
    fn list(&self) -> String {
        let cfg = self.config.lock().unwrap();
        let Some(cfg) = cfg.as_ref().and_then(|v| v.as_object()) else { return String::new() };
        let mut keys: Vec<&String> = cfg.keys().collect();
        keys.sort();
        keys.iter().map(|k| format!("{k} - {}", cfg[*k].get("name").and_then(|v| v.as_str()).unwrap_or(""))).collect::<Vec<_>>().join("\n")
    }
    async fn asset(&self, ctx: &Ctx, path: &str) -> anyhow::Result<Vec<u8>> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            let host = path.split("://").nth(1).and_then(|s| s.split('/').next()).unwrap_or("");
            if !path.starts_with("https://") || !["github.com", "raw.githubusercontent.com"].contains(&host) {
                anyhow::bail!("不允许的资源域名: {host}");
            }
            path.to_string()
        } else {
            format!("{}/{}", self.base_url.lock().unwrap(), path)
        };
        if let Some(b) = self.cache.lock().unwrap().get(&url) { return Ok(b.clone()); }
        let bytes = ctx.http.get(&url).timeout(Duration::from_secs(15)).send().await?.bytes().await?.to_vec();
        if bytes.len() > 20 * 1024 * 1024 { anyhow::bail!("资源文件过大"); }
        let mut cache = self.cache.lock().unwrap();
        cache.insert(url, bytes.clone());
        while cache.len() > 100 {
            let k = cache.keys().next().cloned().unwrap();
            cache.remove(&k);
        }
        Ok(bytes)
    }
    async fn handle(&self, ctx: &Ctx, msg: &Message, args: &str, is_eat2: bool) -> anyhow::Result<()> {
        let argv = args_vec(args);
        let reply = replied(msg).await;
        if reply.is_none() {
            if argv.first().map(|s| s.as_str()) == Some("set") {
                let url = argv.get(1).cloned().unwrap_or_else(|| EAT_CONFIG_URL.into());
                ed(msg, "强制更新表情包配置中，请稍等...").await;
                self.load_config(ctx, &url, true).await?;
                ed(msg, &format!("✅ 已强制更新表情包配置\n当前表情包：\n{}", self.list())).await;
                return Ok(());
            }
            let need_load = self.config.lock().unwrap().is_none();
            if need_load {
                ed(msg, "正在加载表情包配置...").await;
                self.load_config(ctx, EAT_CONFIG_URL, false).await?;
            }
            ed(msg, &format!("当前表情包：\n{}", self.list())).await;
            return Ok(());
        }
        let reply = reply.unwrap();
        let need_load = self.config.lock().unwrap().is_none();
        if need_load {
            ed(msg, "正在加载表情包配置...").await;
            self.load_config(ctx, EAT_CONFIG_URL, false).await?;
        }
        let entry: Option<Value> = {
            let cfg = self.config.lock().unwrap();
            let obj = cfg.as_ref().and_then(|v| v.as_object()).cloned().unwrap_or_default();
            if argv.is_empty() {
                let values: Vec<Value> = obj.values().cloned().collect();
                if values.is_empty() { anyhow::bail!("表情包配置为空"); }
                Some(values[rand::random::<usize>() % values.len()].clone())
            } else {
                obj.get(&argv[0]).cloned()
            }
        };
        let Some(entry) = entry else {
            ed(msg, &format!("找不到 {} 该表情包，目前可用表情包如下:\n{}", argv[0], self.list())).await;
            return Ok(());
        };
        let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        ed(msg, &format!("正在生成 {name} 表情包···")).await;
        // 对方头像 / 回复图片
        let dir = ctx.root.join("temp/eat");
        std::fs::create_dir_all(&dir)?;
        let stamp = format!("{}_{:x}", now_ms(), rand::random::<u32>());
        let you_path = dir.join(format!("{stamp}_you.png"));
        if is_eat2 {
            if raw_msg(&reply).map(|m| m.media.is_none()).unwrap_or(true) {
                ed(msg, "请回复一条图片消息").await;
                return Ok(());
            }
            if !reply.download_media(&you_path).await? {
                ed(msg, "请回复一条图片消息").await;
                return Ok(());
            }
            if std::fs::metadata(&you_path).map(|m| m.len() > 20 * 1024 * 1024).unwrap_or(false) {
                anyhow::bail!("图片过大");
            }
        } else {
            let Some(sid) = reply.sender_id() else {
                ed(msg, "无法获取对方头像").await;
                return Ok(());
            };
            let r = match reply.sender_ref().await { Ok(Some(x)) => x, _ => sid.to_ambient_ref() };
            let Some(bytes) = download_avatar(ctx, r).await else {
                ed(msg, "无法获取对方头像").await;
                return Ok(());
            };
            std::fs::write(&you_path, bytes)?;
        }
        let out_path = dir.join(format!("{stamp}_out.webp"));
        let result = async {
            let url = entry.get("url").and_then(|v| v.as_str()).ok_or_else(|| anyhow::anyhow!("配置缺少 url"))?;
            if let Some(stamp_cfg) = entry.get("stamp") {
                let size = stamp_cfg.get("size").and_then(|v| v.as_i64()).unwrap_or(512);
                let scale = stamp_cfg.get("scale").and_then(|v| v.as_f64()).unwrap_or(0.9);
                let rotate = stamp_cfg.get("rotate").and_then(|v| v.as_f64()).unwrap_or(-12.0);
                let opacity = stamp_cfg.get("opacity").and_then(|v| v.as_f64()).unwrap_or(0.6);
                let stamp_path = dir.join(format!("{stamp}_stamp.png"));
                std::fs::write(&stamp_path, self.asset(ctx, url).await?)?;
                let w = (size as f64 * scale).round() as i64;
                let rad = rotate * std::f64::consts::PI / 180.0;
                let filter = format!(
                    "[0:v]scale={size}:{size}:force_original_aspect_ratio=increase,crop={size}:{size}[base];[1:v]scale={w}:-1,rotate={rad:.4}:ow=rotw(iw):oh=roth(ih):c=none,format=rgba,colorchannelmixer=aa={opacity},scale={size}:{size}:force_original_aspect_ratio=decrease[st];[base][st]overlay=(W-w)/2:(H-h)/2,format=rgba[out]"
                );
                let o = run_cmd("ffmpeg", &["-nostdin", "-y", "-i", &you_path.to_string_lossy(), "-i", &stamp_path.to_string_lossy(), "-filter_complex", &filter, "-map", "[out]", "-lossless", "1", &out_path.to_string_lossy()], 120).await?;
                let _ = std::fs::remove_file(&stamp_path);
                if !o.status.success() { anyhow::bail!("ffmpeg 合成失败"); }
            } else {
                let base_path = dir.join(format!("{stamp}_base.png"));
                std::fs::write(&base_path, self.asset(ctx, url).await?)?;
                let mut roles = Vec::new();
                let mut temps = vec![base_path.clone()];
                if let Some((mask, x, y, rot, br)) = role_of(&entry, "you") {
                    let mp = dir.join(format!("{stamp}_mask_you.png"));
                    std::fs::write(&mp, self.asset(ctx, &mask).await?)?;
                    temps.push(mp.clone());
                    roles.push((you_path.clone(), mp, x, y, rot, br));
                }
                if let Some((mask, x, y, rot, br)) = role_of(&entry, "me") {
                    let me_path = dir.join(format!("{stamp}_me.png"));
                    let Some(bytes) = download_avatar(ctx, PeerId::user_unchecked(ctx.me_id).to_ambient_ref()).await else {
                        ed(msg, "无法获取自己的头像").await;
                        return Ok(());
                    };
                    std::fs::write(&me_path, bytes)?;
                    let mp = dir.join(format!("{stamp}_mask_me.png"));
                    std::fs::write(&mp, self.asset(ctx, &mask).await?)?;
                    temps.push(me_path.clone());
                    temps.push(mp.clone());
                    roles.push((me_path, mp, x, y, rot, br));
                }
                let r = composite_roles(&base_path, &roles, &out_path, None).await;
                for t in temps { let _ = std::fs::remove_file(t); }
                r?;
            }
            let (w, h) = ffprobe_size(&out_path).await.unwrap_or((512, 512));
            send_doc(ctx, msg, &out_path, "", vec![
                sticker_attr(&name),
                types::DocumentAttributeImageSize { w: w as i32, h: h as i32 }.into(),
                filename_attr("output.webp"),
            ]).await?;
            let _ = msg.delete().await;
            anyhow::Ok(())
        }.await;
        let _ = std::fs::remove_file(&you_path);
        let _ = std::fs::remove_file(&out_path);
        result
    }
}
#[async_trait]
impl Plugin for Eat {
    fn name(&self) -> &'static str { "eat" }
    fn desc(&self) -> &'static str { "头像合成表情图" }
    fn commands(&self) -> &'static [&'static str] { &["eat", "eat2"] }
    fn help(&self) -> String { EAT_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        if let Err(e) = self.handle(ctx, cmd.msg, cmd.args, cmd.name == "eat2").await {
            ed(cmd.msg, &format!("❌ {e}")).await;
        }
        Ok(())
    }
}

// ================= eatgif =================
#[derive(Default)]
struct EatGif {
    config: Mutex<Option<Value>>,
    busy: AtomicBool,
}
const EATGIF_BASE: &str = "https://github.com/MusegramOrg/Musegram-Plugins/raw/refs/heads/main/eatgif/";
const EATGIF_HELP: &str = "🧩 头像动图表情\n\n用法：\n.eatgif [list|clear|名称]\n• 空 / list：查看表情列表\n• clear：清理缓存并刷新配置\n• 生成：回复目标消息并输入名称（用自己与对方头像融合）";
impl EatGif {
    async fn load_list(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let v: Value = ctx.http.get(format!("{EATGIF_BASE}config.json"))
            .timeout(Duration::from_secs(15)).send().await?.json().await?;
        *self.config.lock().unwrap() = Some(v);
        Ok(())
    }
    fn list(&self) -> String {
        let cfg = self.config.lock().unwrap();
        let mut items = Vec::new();
        if let Some(obj) = cfg.as_ref().and_then(|v| v.as_object()) {
            let mut keys: Vec<&String> = obj.keys().collect();
            keys.sort();
            for k in keys {
                items.push(format!("• {k} - {}", obj[k].get("desc").and_then(|v| v.as_str()).unwrap_or("")));
            }
        }
        format!("🧩 可用表情列表\n使用：.eatgif <名称>（需回复Ta）\n\n{}", items.join("\n"))
    }
    async fn asset(&self, ctx: &Ctx, rel: &str) -> anyhow::Result<PathBuf> {
        if rel.starts_with("http://") || rel.starts_with("https://") || rel.contains("..") {
            anyhow::bail!("不允许的资源路径");
        }
        let local = ctx.root.join("assets/eatgif").join(rel);
        if local.exists() {
            if std::fs::metadata(&local).map(|m| m.len() > 20 * 1024 * 1024).unwrap_or(false) {
                anyhow::bail!("资源文件过大");
            }
            return Ok(local);
        }
        let bytes = ctx.http.get(format!("{EATGIF_BASE}{rel}"))
            .timeout(Duration::from_secs(30)).send().await?.bytes().await?;
        if bytes.len() > 20 * 1024 * 1024 { anyhow::bail!("资源文件过大"); }
        if let Some(p) = local.parent() { std::fs::create_dir_all(p)?; }
        std::fs::write(&local, &bytes)?;
        Ok(local)
    }
    async fn generate(&self, ctx: &Ctx, msg: &Message, reply: &Message, gif_name: &str) -> anyhow::Result<()> {
        let detail_url = {
            let cfg = self.config.lock().unwrap();
            cfg.as_ref().and_then(|v| v.get(gif_name)).and_then(|e| e.get("url")).and_then(|v| v.as_str()).unwrap_or("").to_string()
        };
        if detail_url.starts_with("http") || detail_url.contains("..") {
            anyhow::bail!("不允许的配置路径");
        }
        let detail: Value = ctx.http.get(format!("{EATGIF_BASE}{detail_url}"))
            .timeout(Duration::from_secs(15)).send().await?.json().await?;
        let frames_cfg = detail.get("res").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let width = detail.get("width").and_then(|v| v.as_i64()).unwrap_or(0);
        let height = detail.get("height").and_then(|v| v.as_i64()).unwrap_or(0);
        if frames_cfg.is_empty() || frames_cfg.len() > 200 { anyhow::bail!("动图帧数异常"); }
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) { anyhow::bail!("动图尺寸异常"); }
        let dir = ctx.root.join("temp/eatgif");
        std::fs::create_dir_all(&dir)?;
        let stamp = format!("{}-{:x}", now_ms(), rand::random::<u32>());
        let me_path = dir.join(format!("{stamp}_me.png"));
        let you_path = dir.join(format!("{stamp}_you.png"));
        let Some(me_bytes) = download_avatar(ctx, PeerId::user_unchecked(ctx.me_id).to_ambient_ref()).await else {
            ed(msg, "无法获取自己的头像").await;
            return Ok(());
        };
        std::fs::write(&me_path, me_bytes)?;
        let Some(sid) = reply.sender_id() else {
            ed(msg, "无法获取对方的头像").await;
            return Ok(());
        };
        let r = match reply.sender_ref().await { Ok(Some(x)) => x, _ => sid.to_ambient_ref() };
        let Some(you_bytes) = download_avatar(ctx, r).await else {
            ed(msg, "无法获取对方的头像").await;
            return Ok(());
        };
        std::fs::write(&you_path, you_bytes)?;
        // 逐帧合成 PNG
        let mut frame_files: Vec<(PathBuf, i64)> = Vec::new();
        let mut result: anyhow::Result<()> = Ok(());
        for (i, entry) in frames_cfg.iter().enumerate() {
            let frame = async {
                let url = entry.get("url").and_then(|v| v.as_str()).ok_or_else(|| anyhow::anyhow!("帧缺少 url"))?;
                let base = self.asset(ctx, url).await?;
                let mut roles = Vec::new();
                if let Some((mask, x, y, rot, br)) = role_of(entry, "you") {
                    roles.push((you_path.clone(), self.asset(ctx, &mask).await?, x, y, rot, br));
                }
                if let Some((mask, x, y, rot, br)) = role_of(entry, "me") {
                    roles.push((me_path.clone(), self.asset(ctx, &mask).await?, x, y, rot, br));
                }
                let out = dir.join(format!("{stamp}_f{i:03}.png"));
                composite_roles(&base, &roles, &out, None).await?;
                anyhow::Ok(out)
            }.await;
            match frame {
                Ok(out) => frame_files.push((out, entry.get("delay").and_then(|v| v.as_i64()).unwrap_or(100))),
                Err(e) => { result = Err(e); break; }
            }
        }
        if result.is_ok() && frame_files.is_empty() {
            ed(msg, "合成动图失败").await;
            result = Ok(());
        } else if result.is_ok() {
            // concat demuxer -> webm(vp9)；失败回退 gif
            let list_path = dir.join(format!("{stamp}_list.txt"));
            let mut list = String::new();
            for (f, delay) in &frame_files {
                list.push_str(&format!("file '{}'\nduration {:.3}\n", f.to_string_lossy().replace('\'', "'\\''"), *delay as f64 / 1000.0));
            }
            if let Some((last, _)) = frame_files.last() {
                list.push_str(&format!("file '{}'\n", last.to_string_lossy().replace('\'', "'\\''")));
            }
            let _ = std::fs::write(&list_path, list);
            let webm = dir.join(format!("{stamp}.webm"));
            let gif = dir.join(format!("{stamp}.gif"));
            ed(msg, "⏳ 正在转换为 webm 格式...").await;
            let ok = run_cmd("ffmpeg", &["-nostdin", "-y", "-f", "concat", "-safe", "0", "-i", &list_path.to_string_lossy(),
                "-c:v", "libvpx-vp9", "-b:v", "0", "-crf", "41", "-pix_fmt", "yuva420p", "-auto-alt-ref", "0", &webm.to_string_lossy()], 120).await
                .map(|o| o.status.success() && webm.exists()).unwrap_or(false);
            if ok {
                result = send_doc(ctx, msg, &webm, "", vec![sticker_attr("✨"), filename_attr("output.webm")]).await;
            } else {
                let gok = run_cmd("ffmpeg", &["-nostdin", "-y", "-f", "concat", "-safe", "0", "-i", &list_path.to_string_lossy(), &gif.to_string_lossy()], 120).await
                    .map(|o| o.status.success() && gif.exists()).unwrap_or(false);
                if gok {
                    ed(msg, "生成 webm 失败，已发送 gif").await;
                    result = send_doc(ctx, msg, &gif, "", vec![filename_attr("output.gif")]).await;
                } else {
                    result = Err(anyhow::anyhow!("生成 webm/gif 失败（检查 ffmpeg）"));
                }
            }
            if result.is_ok() { let _ = msg.delete().await; }
            let _ = std::fs::remove_file(&list_path);
            let _ = std::fs::remove_file(&webm);
            let _ = std::fs::remove_file(&gif);
        }
        for (f, _) in &frame_files { let _ = std::fs::remove_file(f); }
        let _ = std::fs::remove_file(&me_path);
        let _ = std::fs::remove_file(&you_path);
        result
    }
}
#[async_trait]
impl Plugin for EatGif {
    fn name(&self) -> &'static str { "eatgif" }
    fn desc(&self) -> &'static str { "生成头像融合动图" }
    fn commands(&self) -> &'static [&'static str] { &["eatgif"] }
    fn help(&self) -> String { EATGIF_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let sub = args_vec(cmd.args).first().map(|s| s.to_lowercase()).unwrap_or_default();
        let r = async {
            if self.config.lock().unwrap().is_none() { self.load_list(ctx).await?; }
            if sub.is_empty() || sub == "list" {
                ed(msg, &self.list()).await;
                return Ok(());
            }
            if sub == "help" {
                ed(msg, EATGIF_HELP).await;
                return Ok(());
            }
            if sub == "clear" {
                if self.busy.swap(true, Ordering::SeqCst) {
                    ed(msg, "⏳ 正在生成中，等它完成再清缓存").await;
                    return Ok(());
                }
                let _ = std::fs::remove_dir_all(ctx.root.join("assets/eatgif"));
                let lr = self.load_list(ctx).await;
                self.busy.store(false, Ordering::SeqCst);
                lr?;
                ed(msg, "🧹 已清理缓存并刷新配置").await;
                return Ok(());
            }
            let known = self.config.lock().unwrap().as_ref().and_then(|v| v.as_object()).map(|o| o.contains_key(&sub)).unwrap_or(false);
            if !known {
                ed(msg, &format!("❌ 未找到 {sub}\n\n{}", self.list())).await;
                return Ok(());
            }
            let Some(reply) = replied(msg).await else {
                ed(msg, "💡 请先回复一个用户的消息再执行\n\n使用：.eatgif list 查看表情列表").await;
                return Ok(());
            };
            if self.busy.swap(true, Ordering::SeqCst) {
                ed(msg, "⏳ 已有生成/清缓存任务在进行中，等它完成再发下一条").await;
                return Ok(());
            }
            let desc = {
                let cfg = self.config.lock().unwrap();
                cfg.as_ref().and_then(|v| v.get(&sub)).and_then(|e| e.get("desc")).and_then(|v| v.as_str()).unwrap_or("").to_string()
            };
            ed(msg, &format!("⏳ 正在生成 {desc}...")).await;
            let gr = self.generate(ctx, msg, &reply, &sub).await;
            self.busy.store(false, Ordering::SeqCst);
            gr
        }.await;
        if let Err(e) = r {
            ed(msg, &format!("❌ 失败：{e}")).await;
        }
        Ok(())
    }
}

// ================= encode =================
struct Encode;
const ENCODE_HELP: &str = "🔐 编码解码工具集\n\n可用命令：\n• b64encode - Base64 编码\n• b64decode - Base64 解码\n• urlencode - URL 编码\n• urldecode - URL 解码\n\n使用示例：\n• .b64encode Hello World\n• .b64decode SGVsbG8gV29ybGQ=\n• .urlencode 你好世界\n• .urldecode %E4%BD%A0%E5%A5%BD%E4%B8%96%E7%95%8C\n\n回复消息处理：\n支持回复消息后直接使用命令进行编码/解码；输入上限 10000 字符，结果超过 3000 字符时另发 txt 文件保存全文";
#[async_trait]
impl Plugin for Encode {
    fn name(&self) -> &'static str { "encode" }
    fn desc(&self) -> &'static str { "编码解码工具插件" }
    fn commands(&self) -> &'static [&'static str] { &["encode", "b64encode", "b64decode", "urlencode", "urldecode"] }
    fn help(&self) -> String { ENCODE_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let msg = cmd.msg;
        if cmd.name == "encode" {
            ed(msg, ENCODE_HELP).await;
            return Ok(());
        }
        let (type_name, icon, op) = match cmd.name {
            "b64encode" => ("Base64", "🔐", "encode"),
            "b64decode" => ("Base64", "🔐", "decode"),
            "urlencode" => ("URL", "🌐", "encode"),
            _ => ("URL", "🌐", "decode"),
        };
        let op_text = if op == "encode" { "编码" } else { "解码" };
        let mut text = cmd.args.to_string();
        if text.trim().is_empty() {
            match replied(msg).await {
                Some(r) if !r.text().trim().is_empty() => text = r.text().trim().to_string(),
                _ => {
                    ed(msg, &format!("❌ 缺少文本内容\n\n💡 请提供要{op_text}的文本或回复一条消息")).await;
                    return Ok(());
                }
            }
        }
        let result = (|| -> Result<String, String> {
            if text.chars().count() > 10000 { return Err("文本过长（上限 10000 字符）".into()); }
            match cmd.name {
                "b64encode" => Ok(STANDARD.encode(text.as_bytes())),
                "b64decode" => {
                    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                    let valid = !compact.is_empty()
                        && compact.trim_end_matches('=').chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
                        && compact.len() % 4 != 1;
                    if !valid { return Err("无效的 Base64 字符串，请检查输入".into()); }
                    let padded = format!("{compact}{}", "=".repeat((4 - compact.len() % 4) % 4));
                    let bytes = STANDARD.decode(&padded).map_err(|_| "无效的 Base64 字符串，请检查输入".to_string())?;
                    let s = String::from_utf8(bytes).map_err(|_| "无效的 Base64 字符串，请检查输入".to_string())?;
                    if s.is_empty() || s.contains('\u{FFFD}') { return Err("无效的 Base64 字符串，请检查输入".into()); }
                    Ok(s)
                }
                "urlencode" => Ok(pct_encode(&text)),
                _ => pct_decode(&text),
            }
        })();
        match result {
            Ok(result) => {
                let orig_preview = trunc(&text, 200);
                let result_preview = trunc(&result, 3000);
                ed(msg, &format!(
                    "{icon} {type_name} {op_text}完成\n\n原文:\n{orig_preview}\n\n结果:\n{result_preview}\n{}",
                    if result.chars().count() > 3000 { "\n⚠️ 结果过长，已截取前3000字符显示，全文见随后发送的 txt 文件" } else { "" }
                )).await;
                if result.chars().count() > 3000 {
                    let dir = ctx.root.join("temp/encode");
                    let _ = std::fs::create_dir_all(&dir);
                    let fname = format!("{}-{op}-result.txt", type_name.to_lowercase());
                    let path = dir.join(&fname);
                    if std::fs::write(&path, &result).is_ok() {
                        let _ = send_doc(ctx, msg, &path, &format!("{type_name} {op_text}结果全文（{} 字符）", result.chars().count()), vec![filename_attr(&fname)]).await;
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            Err(e) => ed(msg, &format!("❌ {type_name} {op_text}失败: {e}")).await,
        }
        Ok(())
    }
}

// ================= fbi =================
// RSS 优化：内存只保留紧凑索引 (id, sender, date)（24B/条，300 群×3000 条≈22MB），
// 消息正文分片落盘 assets/fbi/cache/<chat_key>.jsonl（首行 header，其后每行
// id\tsender\tdate\t<JSON 转义正文>，新到旧），det 命中时才惰性读该群分片取正文；
// 落盘只重写脏群分片（旧实现每 10 秒全量序列化所有群的 JSON Value 常驻+重写）。
// 旧单文件 assets/fbi/cache.jsonl 首次加载时一次性迁移成分片，旧文件保留不删。
#[derive(Clone, Copy)]
struct FbiMsg { id: i32, sender: i64, date: i64 }
struct FbiChat {
    username: Option<String>,
    title: String,
    msgs: Vec<FbiMsg>, // 新到旧，每群 ≤3000、保留 30 天（与原版一致）
}
const FBI_MAX_PER_CHAT: usize = 3000;
const FBI_KEEP_SECS: i64 = 30 * 24 * 3600;
fn fbi_line(id: i32, sender: i64, date: i64, text: &str) -> String {
    format!("{id}\t{sender}\t{date}\t{}", serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into()))
}
fn fbi_parse_index_line(line: &str) -> Option<FbiMsg> {
    let mut it = line.splitn(4, '\t');
    Some(FbiMsg {
        id: it.next()?.parse().ok()?,
        sender: it.next()?.parse().ok()?,
        date: it.next()?.parse().ok()?,
    })
}
fn fbi_line_text(line: &str) -> Option<String> {
    let raw = line.splitn(4, '\t').nth(3)?;
    serde_json::from_str(raw).ok()
}
/// det 扫描：每群取最新一条目标消息（msgs 新到旧，首个命中即该群最新），跨群取 date 最大。
fn fbi_scan_det(cache: &HashMap<String, FbiChat>, tid: &str) -> Option<(String, FbiMsg)> {
    let target: i64 = tid.parse().ok()?;
    let mut best: Option<(String, FbiMsg)> = None;
    for (peer, chat) in cache {
        if let Some(m) = chat.msgs.iter().find(|m| m.sender == target) {
            if best.as_ref().map(|(_, b)| m.date > b.date).unwrap_or(true) {
                best = Some((peer.clone(), *m));
            }
        }
    }
    best
}
/// loc 扫描：目标消息最多的群，返回 (peer, 条数, 最新一条 id)。
fn fbi_scan_loc(cache: &HashMap<String, FbiChat>, tid: &str) -> Option<(String, usize, i32)> {
    let target: i64 = tid.parse().ok()?;
    let mut best: Option<(String, usize, i32)> = None;
    for (peer, chat) in cache {
        let mut cnt = 0usize;
        let mut latest = 0i32;
        for m in &chat.msgs {
            if m.sender == target {
                cnt += 1;
                if latest == 0 { latest = m.id; }
            }
        }
        if cnt > 0 && best.as_ref().map(|(_, c, _)| cnt > *c).unwrap_or(true) {
            best = Some((peer.clone(), cnt, latest));
        }
    }
    best
}
#[derive(Default)]
struct Fbi {
    cache: Mutex<Option<HashMap<String, FbiChat>>>,
    // 尚未落盘的新消息行（按群），persist 后清空；量级为 10 秒节流窗口内的消息数
    pending: Mutex<HashMap<String, Vec<String>>>,
    non_public: Mutex<HashSet<String>>,
    building: AtomicBool,
    last_persist: Mutex<i64>,
}
const FBI_HELP: &str = "🕵️ FBI 跨群组追踪\n\n• .fbi det（detect） [目标] — 现场勘察（搜索目标最新消息）\n• .fbi sur（surveil） [目标] — 监视追踪（蹲守目标下一条消息）\n• .fbi obs（observation） [目标] — 定点监视（蹲守指定群组内目标下一条消息）\n• .fbi loc（locate） [目标] — 窝点锁定（分析目标最活跃群组）\n• .fbi ssv — 终止所有蹲守\n• .fbi cache — 查看缓存状态；cache limit [数量] 设置缓存群组上限，cache rebuild 重建缓存\n• .fbi help — 本帮助\n• 说明：启用即缓存公开群消息（每群最多 3000 条、保留 30 天、群数上限面板可调）；蹲守默认无，须手动登记\n\n目标可为 @用户名、用户ID，或回复消息自动取被回复者。";
const FBI_DB: &str = "assets/fbi/db.json";
const FBI_CACHE: &str = "assets/fbi/cache.json";
impl Fbi {
    fn shard_dir(ctx: &Ctx) -> PathBuf { ctx.root.join("assets/fbi/cache") }
    fn shard_path(ctx: &Ctx, key: &str) -> PathBuf { Self::shard_dir(ctx).join(format!("{key}.jsonl")) }
    fn ensure_cache(&self, ctx: &Ctx) {
        let mut c = self.cache.lock().unwrap();
        if c.is_some() { return; }
        let mut map: HashMap<String, FbiChat> = HashMap::new();
        let dir = Self::shard_dir(ctx);
        let mut loaded_shards = false;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().map(|e| e != "jsonl").unwrap_or(true) { continue; }
                let Some(key) = path.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string()) else { continue };
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                let mut lines = text.lines();
                let header: Value = lines.next().and_then(|l| serde_json::from_str(l).ok()).unwrap_or(Value::Null);
                let msgs: Vec<FbiMsg> = lines.filter_map(fbi_parse_index_line).take(FBI_MAX_PER_CHAT).collect();
                map.insert(key, FbiChat {
                    username: header.get("username").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    title: header.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    msgs,
                });
                loaded_shards = true;
            }
        }
        if !loaded_shards {
            // 一次性迁移旧单文件 cache.jsonl：建索引并写分片，旧文件保留不删
            let v = ctx.store.get(FBI_CACHE);
            if let Some(obj) = v.get("cache").and_then(|x| x.as_object()) {
                for (key, chat) in obj {
                    let username = chat.get("username").and_then(|x| x.as_str()).map(|s| s.to_string());
                    let title = chat.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let mut msgs = Vec::new();
                    let mut lines = Vec::new();
                    if let Some(arr) = chat.get("msgs").and_then(|x| x.as_array()) {
                        for m in arr.iter().take(FBI_MAX_PER_CHAT) {
                            let (id, sender, date) = (
                                m.get("id").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                                m.get("senderId").and_then(|x| x.as_i64()).unwrap_or(0),
                                m.get("date").and_then(|x| x.as_i64()).unwrap_or(0),
                            );
                            msgs.push(FbiMsg { id, sender, date });
                            lines.push(fbi_line(id, sender, date, m.get("text").and_then(|x| x.as_str()).unwrap_or("")));
                        }
                    }
                    Self::write_shard(ctx, key, &username, &title, &lines);
                    map.insert(key.clone(), FbiChat { username, title, msgs });
                }
            }
        }
        *c = Some(map);
    }
    fn write_shard(ctx: &Ctx, key: &str, username: &Option<String>, title: &str, lines: &[String]) {
        let path = Self::shard_path(ctx, key);
        if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
        let mut out = json!({"username": username, "title": title}).to_string();
        out.push('\n');
        for l in lines.iter().take(FBI_MAX_PER_CHAT) { out.push_str(l); out.push('\n'); }
        let tmp = path.with_extension("jsonl.tmp");
        if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            chmod600(&path);
        }
    }
    /// 只重写脏群分片：pending 新行 + 旧分片行，套 30 天/3000 条上限后落盘。
    fn persist_cache(&self, ctx: &Ctx, force: bool) {
        let now = now_ms();
        {
            let mut last = self.last_persist.lock().unwrap();
            if !force && now - *last < 10_000 { return; }
            *last = now;
        }
        let pending: HashMap<String, Vec<String>> = {
            let mut p = self.pending.lock().unwrap();
            std::mem::take(&mut *p)
        };
        if pending.is_empty() { return; }
        let cutoff = now / 1000 - FBI_KEEP_SECS;
        let cache = self.cache.lock().unwrap();
        for (key, new_lines) in pending {
            let Some(chat) = cache.as_ref().and_then(|c| c.get(&key)) else { continue };
            let mut lines: Vec<String> = new_lines;
            if let Ok(old) = std::fs::read_to_string(Self::shard_path(ctx, &key)) {
                lines.extend(old.lines().skip(1).map(|s| s.to_string()));
            }
            lines.retain(|l| fbi_parse_index_line(l).map(|m| m.date > cutoff).unwrap_or(false));
            lines.truncate(FBI_MAX_PER_CHAT);
            Self::write_shard(ctx, &key, &chat.username, &chat.title, &lines);
        }
    }
    /// 惰性取正文：先查未落盘 pending，再读该群分片。
    fn msg_text(&self, ctx: &Ctx, key: &str, id: i32) -> String {
        if let Some(lines) = self.pending.lock().unwrap().get(key) {
            for l in lines {
                if fbi_parse_index_line(l).map(|m| m.id) == Some(id) {
                    if let Some(t) = fbi_line_text(l) { return t; }
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(Self::shard_path(ctx, key)) {
            for l in text.lines().skip(1) {
                if fbi_parse_index_line(l).map(|m| m.id) == Some(id) {
                    if let Some(t) = fbi_line_text(l) { return t; }
                }
            }
        }
        String::new()
    }
    fn cache_limit(&self, ctx: &Ctx) -> i64 {
        ctx.store.get(FBI_DB).get("cacheLimit").and_then(|v| v.as_i64()).unwrap_or(300).clamp(10, 1000)
    }
    fn surveillance(&self, ctx: &Ctx) -> serde_json::Map<String, Value> {
        ctx.store.get(FBI_DB).get("surveillance").and_then(|v| v.as_object()).cloned().unwrap_or_default()
    }
    fn save_surveillance(&self, ctx: &Ctx, sv: serde_json::Map<String, Value>) {
        let mut db = ctx.store.get(FBI_DB);
        if !db.is_object() { db = json!({}); }
        db["surveillance"] = Value::Object(sv);
        if db.get("cacheLimit").is_none() { db["cacheLimit"] = json!(300); }
        let _ = ctx.store.set(FBI_DB, db);
        chmod600(&ctx.root.join("assets/fbi/db.jsonl"));
    }
    async fn resolve_target(&self, ctx: &Ctx, msg: &Message, argv: &[String]) -> Option<(String, String)> {
        if let Some(raw) = argv.first() {
            if let Ok(id) = raw.parse::<i64>() {
                if id > 0 {
                    if let Ok(full) = full_peer(ctx, PeerId::user_unchecked(id).to_ambient_ref()).await {
                        return Some((id.to_string(), full.name));
                    }
                    return Some((id.to_string(), raw.clone()));
                }
            }
            if let Ok((r, full)) = resolve_username_full(ctx, raw).await {
                if let Some(id) = r.id.bare_id() {
                    return Some((id.to_string(), full.name));
                }
            }
            return Some((raw.trim_start_matches('@').to_string(), raw.clone()));
        }
        let reply = replied(msg).await?;
        let sid = sender_bare(&reply)?;
        let name = reply.sender().and_then(|p| p.name().map(|s| s.to_string())).unwrap_or_else(|| sid.to_string());
        Some((sid.to_string(), name))
    }
    async fn build_cache(&self, ctx: &Ctx) -> anyhow::Result<usize> {
        if self.building.swap(true, Ordering::SeqCst) {
            return Ok(self.cache.lock().unwrap().as_ref().map(|c| c.len()).unwrap_or(0));
        }
        let result = async {
            let limit = self.cache_limit(ctx) as usize;
            // messages.GetDialogs 分页取公开群（有 username 的 channel）
            let mut groups: Vec<(String, PeerRef, String, String)> = Vec::new(); // key, ref, username, title
            let mut offset_id = 0;
            let mut offset_date = 0;
            let mut offset_peer: enums::InputPeer = types::InputPeerEmpty {}.into();
            loop {
                let res = ctx.client.invoke(&functions::messages::GetDialogs {
                    exclude_pinned: false,
                    folder_id: None,
                    offset_date,
                    offset_id,
                    offset_peer: offset_peer.clone(),
                    limit: 100,
                    hash: 0,
                }).await?;
                let (dialogs, chats, users, messages) = match res {
                    enums::messages::Dialogs::Dialogs(t) => (t.dialogs, t.chats, t.users, t.messages),
                    enums::messages::Dialogs::Slice(t) => (t.dialogs, t.chats, t.users, t.messages),
                    enums::messages::Dialogs::NotModified(_) => break,
                };
                if dialogs.is_empty() { break; }
                let page_len = dialogs.len();
                for c in &chats {
                    if let enums::Chat::Channel(t) = c {
                        if let Some(un) = &t.username {
                            let key = format!("-100{}", t.id);
                            if !groups.iter().any(|g| g.0 == key) {
                                let r = PeerRef { id: PeerId::channel_unchecked(t.id), auth: grammers_client::session::types::PeerAuth::from_hash(t.access_hash.unwrap_or(0)) };
                                groups.push((key, r, un.clone(), t.title.clone()));
                            }
                        }
                    }
                }
                if groups.len() >= limit || page_len < 100 { break; }
                // offset 取最后一个 dialog 的 top message
                if let Some(enums::Dialog::Dialog(d)) = dialogs.last() {
                    offset_id = d.top_message;
                    offset_peer = match &d.peer {
                        enums::Peer::User(p) => users.iter()
                            .find(|u| matches!(u, enums::User::User(t) if t.id == p.user_id))
                            .map(PeerRef::from)
                            .unwrap_or_else(|| PeerId::from(&d.peer).to_ambient_ref()),
                        enums::Peer::Chat(_) | enums::Peer::Channel(_) => chats.iter()
                            .find(|c| PeerRef::from(*c).id == PeerId::from(&d.peer))
                            .map(PeerRef::from)
                            .unwrap_or_else(|| PeerId::from(&d.peer).to_ambient_ref()),
                    }.into();
                    offset_date = messages.iter().find(|m| m.id() == d.top_message)
                        .and_then(|m| match m { enums::Message::Message(t) => Some(t.date), _ => None }).unwrap_or(0);
                } else { break; }
            }
            groups.truncate(limit);
            let mut count = 0;
            for (key, r, username, title) in groups {
                let mut msgs: Vec<FbiMsg> = Vec::new();
                let mut lines: Vec<String> = Vec::new();
                let mut offset = 0;
                while msgs.len() < FBI_MAX_PER_CHAT {
                    let res = ctx.client.invoke(&functions::messages::GetHistory {
                        peer: r.into(), offset_id: offset, offset_date: 0, add_offset: 0,
                        limit: 100, max_id: 0, min_id: 0, hash: 0,
                    }).await;
                    let Ok(res) = res else { break };
                    let (messages, _, _) = unpack_messages(res);
                    let infos: Vec<RawInfo> = messages.iter().filter_map(raw_info).collect();
                    if infos.is_empty() { break; }
                    offset = infos.last().unwrap().id;
                    for i in infos {
                        let sender = i.sender.unwrap_or(0);
                        msgs.push(FbiMsg { id: i.id, sender, date: i.date as i64 });
                        lines.push(fbi_line(i.id, sender, i.date as i64, &i.text));
                        if msgs.len() >= FBI_MAX_PER_CHAT { break; }
                    }
                }
                Self::write_shard(ctx, &key, &Some(username.clone()), &title, &lines);
                self.pending.lock().unwrap().remove(&key);
                self.cache.lock().unwrap().get_or_insert_with(HashMap::new)
                    .insert(key, FbiChat { username: Some(username), title, msgs });
                count += 1;
                // 原版每群随机延时 1-10 秒防限流
                tokio::time::sleep(Duration::from_millis(1000 + rand::random::<u64>() % 9000)).await;
            }
            anyhow::Ok(count)
        }.await;
        self.building.store(false, Ordering::SeqCst);
        result
    }
}
#[async_trait]
impl Plugin for Fbi {
    fn name(&self) -> &'static str { "fbi" }
    fn desc(&self) -> &'static str { "FBI 跨群组追踪" }
    fn commands(&self) -> &'static [&'static str] { &["fbi"] }
    fn help(&self) -> String { FBI_HELP.to_string() }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        self.ensure_cache(ctx);
        Ok(())
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        self.ensure_cache(ctx);
        let argv = args_vec(cmd.args);
        let sub = argv.first().map(|s| s.to_lowercase()).unwrap_or_default();
        let rest: Vec<String> = argv.iter().skip(1).cloned().collect();
        let r = async {
            match sub.as_str() {
                "det" | "detect" => {
                    let Some((tid, name)) = self.resolve_target(ctx, msg, &rest).await else {
                        ed(msg, "❌ 无法识别目标，请回复消息或提供用户名/ID").await;
                        return Ok(());
                    };
                    ed(msg, &format!("🔍 正在搜索嫌疑人 {name} 的蛛丝马迹...")).await;
                    let found = {
                        let cache = self.cache.lock().unwrap();
                        cache.as_ref().and_then(|map| fbi_scan_det(map, &tid))
                    };
                    let _ = msg.delete().await;
                    match found {
                        None => { let _ = msg.reply(format!("🤦‍♀ 暂时没发现 {name} 有作案嫌疑。")).await; }
                        Some((peer, m)) => {
                            let username = self.cache.lock().unwrap().as_ref()
                                .and_then(|c| c.get(&peer)).and_then(|chat| chat.username.clone());
                            let text = trunc(&self.msg_text(ctx, &peer, m.id), 50);
                            let text = if text.is_empty() { "[媒体消息]".into() } else { text };
                            let link = match username {
                                Some(un) => format!("https://t.me/{un}/{}", m.id),
                                None => format!("https://t.me/c/{}/{}", peer.trim_start_matches("-100"), m.id),
                            };
                            let _ = msg.reply(format!("👀 发现嫌疑人 {name} 的作案现场：\n\n{text}\n{link}\n\n要想人不知除非己莫为。")).await;
                        }
                    }
                }
                "sur" | "surveil" | "obs" | "observation" => {
                    let is_obs = sub == "obs" || sub == "observation";
                    let mut scope: Option<String> = None;
                    let mut target_args = rest.clone();
                    if is_obs {
                        if let Some(first) = rest.first() {
                            let lower = first.to_lowercase();
                            if lower.contains("t.me/") {
                                let gn = lower.split("t.me/").nth(1).unwrap_or("").split('/').next().unwrap_or("").to_string();
                                target_args = rest.iter().skip(1).cloned().collect();
                                let in_cache = {
                                    let cache = self.cache.lock().unwrap();
                                    cache.as_ref().and_then(|map| map.iter()
                                        .find(|(_, c)| c.username.as_deref().map(|u| u.to_lowercase()) == Some(gn.clone()))
                                        .map(|(k, _)| k.clone()))
                                };
                                match in_cache {
                                    Some(k) => scope = Some(k),
                                    None => match resolve_username_full(ctx, &gn).await {
                                        Ok((r, _)) => scope = r.id.bot_api_dialog_id().map(|i| i.to_string()),
                                        Err(_) => {
                                            ed(msg, &format!("❌ 无法解析群组 @{gn}")).await;
                                            return Ok(());
                                        }
                                    },
                                }
                            }
                        }
                        if scope.is_none() { scope = Some(chat_key(msg)); }
                        // 仅公开群
                        if let Some(s) = &scope {
                            if let Some(r) = ref_from_key(s, None) {
                                match full_peer(ctx, r).await {
                                    Ok(full) if full.username.is_none() => {
                                        ed(msg, "❌ 仅支持公开群组的定点监视").await;
                                        return Ok(());
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    let Some((tid, name)) = self.resolve_target(ctx, msg, &target_args).await else {
                        ed(msg, "❌ 无法识别目标").await;
                        return Ok(());
                    };
                    ed(msg, &format!("{} 正在对嫌疑人 {name} 进行{}...", if is_obs { "🎯" } else { "👁️" }, if is_obs { "定点监视" } else { "蹲守" })).await;
                    let mut sv = self.surveillance(ctx);
                    let mut entry = json!({
                        "targetId": tid, "targetName": name,
                        "triggerPeer": chat_key(msg), "triggerMsgId": msg.id(),
                        "triggerAuth": peer_ref(msg).await.auth.hash(),
                    });
                    if let Some(s) = scope { entry["scopePeer"] = json!(s); }
                    sv.insert(tid, entry);
                    self.save_surveillance(ctx, sv);
                }
                "loc" | "locate" => {
                    let Some((tid, name)) = self.resolve_target(ctx, msg, &rest).await else {
                        ed(msg, "❌ 无法识别目标").await;
                        return Ok(());
                    };
                    ed(msg, &format!("🧭 正在摸排嫌疑人 {name} 的窝点...")).await;
                    let best = {
                        let cache = self.cache.lock().unwrap();
                        cache.as_ref().and_then(|map| fbi_scan_loc(map, &tid))
                    };
                    let _ = msg.delete().await;
                    match best {
                        None => { let _ = msg.reply(format!("🤦‍♀ 摸排结果不尽人意，嫌疑人 {name} 藏的很深。")).await; }
                        Some((peer, _, mid)) => {
                            let (username, title) = {
                                let cache = self.cache.lock().unwrap();
                                match cache.as_ref().and_then(|c| c.get(&peer)) {
                                    Some(chat) => (chat.username.clone(), chat.title.clone()),
                                    None => (None, String::new()),
                                }
                            };
                            let link = match username {
                                Some(un) => format!("https://t.me/{un}/{mid}"),
                                None => format!("https://t.me/c/{}/{mid}", peer.trim_start_matches("-100")),
                            };
                            let _ = msg.reply(format!("🏚 发现嫌疑人 {name} 的窝点：\n\n{title}\n{link}\n\n跑得了和尚跑不了庙。")).await;
                        }
                    }
                }
                "ssv" => {
                    let sv = self.surveillance(ctx);
                    if sv.is_empty() {
                        ed(msg, "❌ 当前没有活跃的蹲守任务。").await;
                        return Ok(());
                    }
                    for entry in sv.values() {
                        let peer = entry.get("triggerPeer").and_then(|v| v.as_str()).unwrap_or("");
                        let mid = entry.get("triggerMsgId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                        let auth = entry.get("triggerAuth").and_then(|v| v.as_i64());
                        if let Some(r) = ref_from_key(peer, auth) {
                            let _ = ctx.client.edit_message(r, mid, format!("🤦‍♀ 蹲守过程中没有发现嫌疑人 {} 的行踪。", entry.get("targetName").and_then(|v| v.as_str()).unwrap_or(""))).await;
                        }
                    }
                    self.save_surveillance(ctx, serde_json::Map::new());
                    ed(msg, "✅ 已终止所有蹲守任务。").await;
                }
                "cache" => {
                    let csub = rest.first().map(|s| s.to_lowercase()).unwrap_or_default();
                    if csub == "limit" {
                        let n = rest.get(1).and_then(|s| s.parse::<i64>().ok());
                        match n {
                            Some(n) if (10..=1000).contains(&n) => {
                                let mut db = ctx.store.get(FBI_DB);
                                if !db.is_object() { db = json!({}); }
                                db["cacheLimit"] = json!(n);
                                let _ = ctx.store.set(FBI_DB, db);
                                ed(msg, &format!("✅ 缓存上限已设为 {n} 个群组。使用 .fbi cache rebuild 重新构建。")).await;
                            }
                            _ => ed(msg, &format!("❌ 缓存上限必须为 10~1000 之间的整数。当前：{}", self.cache_limit(ctx))).await,
                        }
                    } else if csub == "rebuild" {
                        ed(msg, "🔄 正在重建缓存，可能需要几分钟...").await;
                        if let Some(c) = self.cache.lock().unwrap().as_mut() { c.clear() }
                        self.pending.lock().unwrap().clear();
                        let _ = std::fs::remove_dir_all(Self::shard_dir(ctx));
                        let n = self.build_cache(ctx).await?;
                        ed(msg, &format!("✅ 缓存重建完成，共缓存 {n} 个群组。")).await;
                    } else {
                        let cached = self.cache.lock().unwrap().as_ref().map(|c| c.len()).unwrap_or(0);
                        ed(msg, &format!("📦 FBI 缓存状态\n\n• 已缓存群组：{cached}\n• 缓存上限：{}\n• 每群最大消息：3000\n• 状态：✅ 就绪\n\n子命令\n• .fbi cache limit [数量] — 设置缓存上限（10~1000）\n• .fbi cache rebuild — 重建缓存", self.cache_limit(ctx))).await;
                    }
                }
                _ => ed(msg, FBI_HELP).await,
            }
            anyhow::Ok(())
        }.await;
        if let Err(e) = r {
            ed(msg, &format!("❌ {e}")).await;
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        self.ensure_cache(ctx);
        let key = chat_key(msg);
        if key.is_empty() { return Ok(()); }
        // 1) 缓存公开群消息
        let known = self.cache.lock().unwrap().as_ref().map(|c| c.contains_key(&key)).unwrap_or(false);
        if !known && !self.non_public.lock().unwrap().contains(&key)
            && matches!(msg.peer_id().kind(), PeerKind::Channel | PeerKind::Chat) {
            let r = peer_ref(msg).await;
            match full_peer(ctx, r).await {
                Ok(full) if full.username.is_some() => {
                    let cap = self.cache_limit(ctx) as usize;
                    let mut evicted: Vec<String> = Vec::new();
                    {
                        let mut cache = self.cache.lock().unwrap();
                        let map = cache.get_or_insert_with(HashMap::new);
                        while map.len() >= cap {
                            let k = map.keys().next().cloned().unwrap();
                            map.remove(&k);
                            evicted.push(k);
                        }
                        map.insert(key.clone(), FbiChat { username: full.username, title: full.name, msgs: Vec::new() });
                    }
                    for k in evicted {
                        self.pending.lock().unwrap().remove(&k);
                        let _ = std::fs::remove_file(Self::shard_path(ctx, &k));
                    }
                }
                _ => {
                    let mut np = self.non_public.lock().unwrap();
                    if np.len() > 5000 { np.clear(); }
                    np.insert(key.clone());
                }
            }
        }
        {
            let mut cache = self.cache.lock().unwrap();
            if let Some(chat) = cache.as_mut().and_then(|c| c.get_mut(&key)) {
                let (id, sender, date) = (msg.id(), sender_bare(msg).unwrap_or(0), msg_date(msg) as i64);
                chat.msgs.insert(0, FbiMsg { id, sender, date });
                let cutoff = now_ms() / 1000 - FBI_KEEP_SECS;
                chat.msgs.retain(|m| m.date > cutoff);
                chat.msgs.truncate(FBI_MAX_PER_CHAT);
                drop(cache);
                self.pending.lock().unwrap().entry(key.clone()).or_default()
                    .insert(0, fbi_line(id, sender, date, msg.text()));
            }
        }
        // pending 过大时不等节流窗口，强制落盘防内存堆积
        let pending_total: usize = self.pending.lock().unwrap().values().map(|v| v.len()).sum();
        self.persist_cache(ctx, pending_total > 5000);
        // 2) 蹲守
        let Some(sid) = sender_bare(msg) else { return Ok(()) };
        let mut sv = self.surveillance(ctx);
        let Some(entry) = sv.get(&sid.to_string()).cloned() else { return Ok(()) };
        if entry.get("triggerPeer").and_then(|v| v.as_str()) == Some(&key)
            && entry.get("triggerMsgId").and_then(|v| v.as_i64()) == Some(msg.id() as i64) {
            return Ok(());
        }
        if let Some(scope) = entry.get("scopePeer").and_then(|v| v.as_str()) {
            if scope != key { return Ok(()); }
        }
        // 仅公开群触发
        let username = {
            let cache = self.cache.lock().unwrap();
            cache.as_ref().and_then(|c| c.get(&key)).and_then(|chat| chat.username.clone())
        };
        let username = match username {
            Some(u) => Some(u),
            None => full_peer(ctx, peer_ref(msg).await).await.ok().and_then(|f| f.username),
        };
        let Some(username) = username else { return Ok(()) };
        sv.remove(&sid.to_string());
        self.save_surveillance(ctx, sv);
        let preview = trunc(msg.text(), 50);
        let preview = if preview.is_empty() { "[媒体消息]".into() } else { preview };
        let result = format!("🚨 发现嫌疑人 {} 最新动向\n\n{preview}\nhttps://t.me/{username}/{}\n\n天网恢恢疏而不漏。",
            entry.get("targetName").and_then(|v| v.as_str()).unwrap_or(""), msg.id());
        let trigger_peer = entry.get("triggerPeer").and_then(|v| v.as_str()).unwrap_or("");
        let trigger_id = entry.get("triggerMsgId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let auth = entry.get("triggerAuth").and_then(|v| v.as_i64());
        if let Some(r) = ref_from_key(trigger_peer, auth) {
            let _ = ctx.client.delete_messages(r, &[trigger_id]).await;
            let _ = ctx.client.send_message(r, result.as_str()).await;
        }
        let _ = ctx.client.send_message(saved_ref(), result.as_str()).await;
        Ok(())
    }
}

// ================= getstickers =================
#[derive(Default)]
struct GetStickers { busy: AtomicBool }
#[async_trait]
impl Plugin for GetStickers {
    fn name(&self) -> &'static str { "getstickers" }
    fn desc(&self) -> &'static str { "贴纸包打包下载（转 gif + ZIP）" }
    fn commands(&self) -> &'static [&'static str] { &["getstickers"] }
    fn help(&self) -> String {
        "🧩 贴纸包打包下载\n\n命令\n• .getstickers（回复任意贴纸）\n\n功能\n• 从回复的贴纸中识别贴纸包并下载全部贴纸\n• 使用 FFmpeg 自动转换所有格式为 gif（方便微信使用）\n• 支持 webp、tgs、mp4 格式转换\n• 自动生成 pack.txt 与全部资源，并以 ZIP 发送\n\n注意\n• 若贴纸包很大，处理时间较长，请耐心等待；最多下载 250 张，单张超过 10MB 跳过；依赖只检测不自动安装（FFmpeg 必需，tgs 需 pip lottie）".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        if self.busy.swap(true, Ordering::SeqCst) {
            ed(msg, "⏳ 已有贴纸包正在处理，请等它完成").await;
            return Ok(());
        }
        let r = self.do_get(ctx, msg).await;
        self.busy.store(false, Ordering::SeqCst);
        if let Err(e) = r {
            ed(msg, &format!("❌ 处理贴纸时出现错误: {e}")).await;
        }
        Ok(())
    }
}
impl GetStickers {
    async fn do_get(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        ed(msg, "⚙️ 检查工具依赖...").await;
        if !has_bin("ffmpeg").await {
            ed(msg, "❌ 未检测到 FFmpeg，请先安装:\n• Windows: choco install ffmpeg\n• macOS: brew install ffmpeg\n• Linux: sudo apt install ffmpeg").await;
            return Ok(());
        }
        let reply = replied(msg).await;
        let sticker = reply.as_ref().and_then(doc_of).or_else(|| doc_of(msg));
        let Some(sticker) = sticker else {
            ed(msg, "请回复一张贴纸。").await;
            return Ok(());
        };
        let Some(attr) = doc_attr_sticker(&sticker) else {
            ed(msg, "请回复一张贴纸。").await;
            return Ok(());
        };
        let input_set: enums::InputStickerSet = match &attr.stickerset {
            enums::InputStickerSet::ShortName(s) => types::InputStickerSetShortName { short_name: s.short_name.clone() }.into(),
            enums::InputStickerSet::Id(i) => types::InputStickerSetId { id: i.id, access_hash: i.access_hash }.into(),
            _ => {
                ed(msg, "回复的贴纸不属于任何贴纸包。").await;
                return Ok(());
            }
        };
        let result = ctx.client.invoke(&functions::messages::GetStickerSet { stickerset: input_set, hash: 0 }).await;
        let set = match result {
            Ok(enums::messages::StickerSet::Set(s)) => s,
            Ok(_) => {
                ed(msg, "回复的贴纸不存在于任何贴纸包中。").await;
                return Ok(());
            }
            Err(e) => {
                let s = e.to_string();
                let m = if s.contains("STICKERSET_INVALID") { "❌ 贴纸包不存在或无效".to_string() }
                    else if s.contains("PEER_ID_INVALID") { "❌ 无效的用户或群组ID".into() }
                    else { format!("❌ 下载失败: {s}") };
                ed(msg, &m).await;
                return Ok(());
            }
        };
        let enums::StickerSet::Set(set_info) = &set.set;
        let safe_name: String = set_info.short_name.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .take(64).collect();
        if safe_name.is_empty() {
            ed(msg, "❌ 贴纸包名称无效").await;
            return Ok(());
        }
        let data_dir = ctx.root.join("assets/getstickers");
        let pack_dir = data_dir.join(&safe_name);
        let _ = std::fs::remove_dir_all(&pack_dir);
        std::fs::create_dir_all(&pack_dir)?;
        let docs: Vec<types::Document> = set.documents.iter().filter_map(|d| match d {
            enums::Document::Document(doc) => Some(doc.clone()),
            _ => None,
        }).take(250).collect();
        let total = docs.len();
        ed(msg, &format!("正在下载 {safe_name} 中的 {total} 张贴纸{}...\n进度：0/{total}",
            if set_info.count as usize > total { format!("（包内共 {} 张，上限 250）", set_info.count) } else { String::new() })).await;
        // emoji 映射
        let mut emojis: HashMap<i64, String> = HashMap::new();
        for pack in &set.packs {
            let enums::StickerPack::Pack(p) = pack;
            for id in &p.documents {
                emojis.insert(*id, p.emoticon.clone());
            }
        }
        let pack_file = pack_dir.join("pack.txt");
        let mut downloaded = 0usize;
        for (index, doc) in docs.iter().enumerate() {
            if doc.size > 10 * 1024 * 1024 { continue; }
            // DocumentAttributeSticker 无 video/animated 字段，按 mime_type 判格式
            let ext = if doc.mime_type.starts_with("video/") {
                "mp4"
            } else if doc.mime_type == "application/x-tgsticker" {
                "tgs"
            } else {
                "webp"
            };
            let file_name = format!("{index:03}.{ext}");
            let file_path = pack_dir.join(&file_name);
            if download_document(ctx, doc, &file_path).await.is_err() { continue; }
            // 转 gif，失败保留原格式
            let gif_name = format!("{index:03}.gif");
            let gif_path = pack_dir.join(&gif_name);
            let converted = match ext {
                "webp" => run_cmd("ffmpeg", &["-nostdin", "-y", "-i", &file_path.to_string_lossy(),
                    "-vf", "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=white@0",
                    "-loop", "0", &gif_path.to_string_lossy()], 60).await.map(|o| o.status.success()).unwrap_or(false),
                "mp4" => run_cmd("ffmpeg", &["-nostdin", "-y", "-i", &file_path.to_string_lossy(),
                    "-vf", "fps=15,scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=white@0",
                    &gif_path.to_string_lossy()], 120).await.map(|o| o.status.success()).unwrap_or(false),
                "tgs" => {
                    let script = pack_dir.join("convert_tgs.py");
                    let _ = std::fs::write(&script, "import sys, gzip, json\nfrom lottie.exporters.gif import export_gif\nfrom lottie.parsers.tgs import parse_tgs\nwith gzip.open(sys.argv[1], 'rb') as f:\n    data = json.loads(f.read())\nexport_gif(parse_tgs(data), sys.argv[2], 512, 512, 30)\n");
                    let ok = run_cmd("python3", &[&script.to_string_lossy(), &file_path.to_string_lossy(), &gif_path.to_string_lossy()], 60).await
                        .map(|o| o.status.success()).unwrap_or(false);
                    let _ = std::fs::remove_file(&script);
                    ok
                }
                _ => false,
            };
            let final_name = if converted && gif_path.exists() {
                let _ = std::fs::remove_file(&file_path);
                gif_name
            } else {
                let _ = std::fs::remove_file(&gif_path);
                file_name
            };
            let emoji = emojis.get(&doc.id).cloned().unwrap_or_default();
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&pack_file) {
                let _ = writeln!(f, "{{'image_file': '{final_name}','emojis':{emoji}}},");
            }
            downloaded += 1;
            if downloaded == 1 || downloaded % 10 == 0 || downloaded == total {
                let _ = msg.edit(&format!("正在下载 {safe_name} 中的 {total} 张贴纸...\n进度：{downloaded}/{total}")).await;
            }
        }
        // 打包 ZIP（系统 zip，最高压缩）
        ed(msg, "下载完毕，打包上传中。").await;
        let zip_path = data_dir.join(format!("{safe_name}.zip"));
        let _ = std::fs::remove_file(&zip_path);
        // zip 需在 pack_dir 内执行以保持相对路径
        let zip_ok = {
            let out = tokio::process::Command::new("zip")
                .args(["-r", "-9", "-q", &zip_path.to_string_lossy(), "."])
                .current_dir(&pack_dir).output().await;
            out.map(|o| o.status.success() && zip_path.exists()).unwrap_or(false)
        };
        if !zip_ok {
            let _ = std::fs::remove_dir_all(&pack_dir);
            anyhow::bail!("ZIP文件创建失败（检查系统 zip 是否安装）");
        }
        let send = send_doc(ctx, msg, &zip_path, &safe_name, vec![filename_attr(&format!("{safe_name}.zip"))]).await;
        let _ = std::fs::remove_file(&zip_path);
        let _ = std::fs::remove_dir_all(&pack_dir);
        send?;
        let _ = msg.delete().await;
        Ok(())
    }
}

// ================= gif =================
#[derive(Default)]
struct Gif { active: std::sync::atomic::AtomicUsize }
const GIF_EMOJIS: &[&str] = &["😀","😁","😂","😃","😄","😅","😆","😉","😊","😋","😎","😍","😘","😗","😙","😚","🙂","🤗","🤔","🤨","😐","😑","😶","🙄","😏","😣","😥","😮","🤐","😯","😠","😡","😤","😒","🙁","😖","😔","😕","😩","😢","😱","😨","😰","😬","😓","😭","😵","😲","🤯","😴","🥳","🥰","🤩","🥴","🥶","🥵","🥸","🤭","🤮","🥱","🐶","🐱","🐭","🐹","🐰","🦊","🦝","🐻","🐼","🐨","🐯","🦁","🐮","🐷","🐸","🐵","🙈","🙉","🙊","🐒","❤️","💛","💚","💙","💜","🦡","🖤","🤍","💔","❣️","🔥","✨","🌟","💫","💥","💢","💦","💨","👈","👉"];
fn gif_config(ctx: &Ctx) -> (i64, i64, i64, i64, i64) {
    let d = ctx.store.get("assets/gif/config.json");
    let num = |k: &str, lo: i64, hi: i64, cur: i64| {
        d.get(k).and_then(|v| v.as_f64()).map(|n| (n as i64).clamp(lo, hi)).unwrap_or(cur)
    };
    (num("maxFileSize", 1, 50, 50), num("maxDuration", 1, 60, 10),
     num("maxWidth", 100, 1920, 512), num("maxHeight", 100, 1920, 512), num("quality", 1, 31, 15))
}
#[async_trait]
impl Plugin for Gif {
    fn name(&self) -> &'static str { "gif" }
    fn desc(&self) -> &'static str { "GIF 和视频转贴纸插件" }
    fn commands(&self) -> &'static [&'static str] { &["gif"] }
    fn help(&self) -> String {
        "🎭 GIF 转贴纸插件帮助\n\n基本用法：\n回复包含 GIF 或视频的消息，然后发送 .gif\n\n支持格式：\n• GIF 动图\n• MP4, AVI, MOV, WEBM 等视频格式\n\n限制条件：（默认，可在面板调整）\n• 文件大小：≤ 50MB\n• 视频时长：≤ 10秒\n• 分辨率：自动调整至 512x512 以内\n\n其他命令：\n• .gif help - 显示此帮助\n• .gif clear - 清理临时文件（别名 c）\n\n注意事项：\n• 转换后的贴纸将以 WebM 格式发送\n• 需要系统安装 FFmpeg".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let arg = cmd.args.trim().to_lowercase();
        let (max_size, max_dur, max_w, max_h, quality) = gif_config(ctx);
        if arg == "help" || arg == "h" {
            ed(msg, &format!("🎭 GIF 转贴纸插件帮助\n\n基本用法：\n回复包含 GIF 或视频的消息，然后发送 .gif\n\n支持格式：\n• GIF 动图\n• MP4, AVI, MOV, WEBM 等视频格式\n\n限制条件：\n• 文件大小：≤ {max_size}MB\n• 视频时长：≤ {max_dur}秒\n• 分辨率：自动调整至 {max_w}x{max_h} 以内\n\n其他命令：\n• .gif help - 显示此帮助\n• .gif clear - 清理临时文件\n\n注意事项：\n• 转换后的贴纸将以 WebM 格式发送\n• 过长或过大的视频会被自动裁剪和压缩\n• 建议使用时长较短的 GIF 或视频以获得最佳效果")).await;
            return Ok(());
        }
        let dir = ctx.root.join("temp/gif");
        if arg == "clear" || arg == "c" {
            if self.active.load(Ordering::SeqCst) > 0 {
                ed(msg, "⏳ 有转换正在进行，完成后方可清理临时文件。").await;
                return Ok(());
            }
            let mut n = 0;
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if (name.starts_with("input_") || name.starts_with("sticker_"))
                        && std::fs::remove_file(e.path()).is_ok() { n += 1; }
                }
            }
            ed(msg, &format!("✅ 已清理 {n} 个临时文件。")).await;
            return Ok(());
        }
        let Some(reply) = replied(msg).await else {
            ed(msg, "❌ 请回复一个包含 GIF 或视频的消息后使用此命令。\n\n💡 请回复 GIF 或视频后再试。").await;
            return Ok(());
        };
        let Some(doc) = doc_of(&reply) else {
            ed(msg, "❌ 回复的消息不包含 GIF 或视频文件。\n\n支持的格式：GIF、MP4、AVI、MOV、WEBM 等视频格式。").await;
            return Ok(());
        };
        let fname = doc.attributes.iter().find_map(|a| match a {
            enums::DocumentAttribute::Filename(f) => Some(f.file_name.to_lowercase()),
            _ => None,
        }).unwrap_or_default();
        let valid = doc.mime_type == "image/gif"
            || ["video/mp4", "video/avi", "video/mov", "video/webm", "video/mkv", "video/flv", "video/wmv", "video/3gp"].contains(&doc.mime_type.as_str())
            || [".gif", ".mp4", ".webm", ".mov", ".avi"].iter().any(|e| fname.ends_with(e));
        if !valid {
            ed(msg, "❌ 回复的消息不包含 GIF 或视频文件。\n\n支持的格式：GIF、MP4、AVI、MOV、WEBM 等视频格式。").await;
            return Ok(());
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        let r = async {
            ed(msg, "🔄 正在分析媒体文件...").await;
            if doc.size > max_size * 1024 * 1024 {
                anyhow::bail!("文件过大 ({}MB)，最大支持 {max_size}MB", (doc.size as f64 / 1048576.0).round());
            }
            let duration = doc.attributes.iter().find_map(|a| match a {
                enums::DocumentAttribute::Video(v) => Some(v.duration),
                _ => None,
            }).unwrap_or(0.0);
            if duration > max_dur as f64 {
                anyhow::bail!("视频过长 ({duration}秒)，最大支持 {max_dur}秒");
            }
            std::fs::create_dir_all(&dir)?;
            let stamp = format!("{}_{:x}", now_ms(), rand::random::<u32>());
            let input = dir.join(format!("input_{stamp}"));
            let output = dir.join(format!("sticker_{stamp}.webm"));
            let inner = async {
                ed(msg, "📥 正在下载文件...").await;
                if !reply.download_media(&input).await? {
                    anyhow::bail!("下载失败");
                }
                if std::fs::metadata(&input).map(|m| m.len() as i64 > max_size * 1024 * 1024).unwrap_or(false) {
                    anyhow::bail!("文件过大");
                }
                ed(msg, "🎬 正在转换为贴纸格式...").await;
                let convert = |w: i64, h: i64, crf: i64| {
                    let input = input.clone();
                    let output = output.clone();
                    async move {
                        run_cmd("ffmpeg", &["-nostdin", "-i", &input.to_string_lossy(),
                            "-t", &max_dur.to_string(),
                            "-vf", &format!("scale={w}:{h}:force_original_aspect_ratio=decrease"),
                            "-c:v", "libvpx-vp9", "-crf", &crf.to_string(), "-b:v", "0", "-an",
                            "-f", "webm", "-y", &output.to_string_lossy()], 120).await
                    }
                };
                let o = convert(max_w, max_h, quality).await?;
                if !o.status.success() || !output.exists() {
                    anyhow::bail!("视频转换失败，请检查 FFmpeg 是否已安装");
                }
                if std::fs::metadata(&output).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
                    let _ = convert(320, 320, (quality + 10).min(31)).await;
                }
                ed(msg, "📤 正在发送贴纸...").await;
                let emoji = GIF_EMOJIS[rand::random::<usize>() % GIF_EMOJIS.len()];
                send_doc(ctx, msg, &output, "", vec![
                    types::DocumentAttributeVideo {
                        round_message: false, supports_streaming: false, nosound: false,
                        duration: max_dur as f64, w: max_w as i32, h: max_h as i32,
                        preload_prefix_size: None, video_start_ts: None, video_codec: None,
                    }.into(),
                    types::DocumentAttributeAnimated {}.into(),
                    sticker_attr(emoji),
                    filename_attr("sticker.webm"),
                ]).await?;
                ed(msg, "✅ 贴纸转换完成！").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                let _ = msg.delete().await;
                anyhow::Ok(())
            }.await;
            let _ = std::fs::remove_file(&input);
            let _ = std::fs::remove_file(&output);
            inner
        }.await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        if let Err(e) = r {
            ed(msg, &format!("❌ 转换失败：{e}\n\n💡 请检查支持的格式和限制。")).await;
        }
        Ok(())
    }
}

// ================= git =================
struct Git;
const GIT_HELP: &str = "⚙️ Git 插件（GitHub API）\n\n.git - 帮助与登录状态\n.gitlogin <邮箱> <用户名> <Token> - 保存登录信息（兼容入口；推荐在面板插件配置里填 Token，避免 Token 出现在聊天记录）\n.gitrepos [用户名] - 仓库列表（默认自己有编辑权限的）\n.gitrepo <owner/repo> - 仓库详情\n.gitprs <owner/repo> [open|closed|all] - PR 列表\n.gitpr <owner/repo> <编号> - PR 详情\n.gitmerge <owner/repo> <编号> - 合并 PR\n.gitmergeall <owner/repo> confirm - 批量合并可合并 PR\n.gitissues <owner/repo> [open|closed|all] - Issue 列表\n.gitissue <owner/repo> <编号> - Issue 详情\n.gitreleases <owner/repo> - Release 列表\n.gitcommits <owner/repo> [分支] - 最近提交\n.gitbranches <owner/repo> - 分支列表\n.gittags <owner/repo> - Tag 列表\n.gitactions <owner/repo> - Actions 运行状态\n.gitstar <owner/repo> - Star 仓库\n.gitunstar <owner/repo> - 取消 Star\n.gitfork <owner/repo> - Fork 仓库\n.gitcheck - 检测 Token/API 可用性（账号/权限/限额/延迟）\n.gitsearch <关键词> - 搜索仓库\n.gitnotif - 未读通知\n.gitclose <owner/repo> <编号> - 关闭 Issue/PR\n.gitreopen <owner/repo> <编号> - 重开 Issue/PR\n.gitgists - Gist 列表\n.gitgist <id> - 查看 Gist\n.gitgistcreate <public|private> <文件名> <内容> - 创建 Gist\n.gitgistedit <id> <文件名> <内容> - 编辑 Gist\n.gitgistdelete <id> <id> - 删除 Gist（重复 id 确认）\n.gitdeleterepo <owner/repo> <owner/repo> - 彻底删除仓库（第二参数须重复完整仓库名确认，需 delete_repo 权限）";
const GIT_DB: &str = "assets/git/config.json";
fn git_cfg(ctx: &Ctx, key: &str) -> String {
    ctx.store.get(GIT_DB).get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}
fn git_set(ctx: &Ctx, patch: &[(&str, &str)]) {
    let mut db = ctx.store.get(GIT_DB);
    if !db.is_object() { db = json!({}); }
    for (k, v) in patch { db[*k] = json!(v); }
    let _ = ctx.store.set(GIT_DB, db);
    chmod600(&ctx.root.join("assets/git/config.jsonl"));
}
#[allow(dead_code)]
struct GhResp { status: u16, data: Value, scopes: String }
async fn gh(ctx: &Ctx, method: &str, path: &str, query: &[(&str, String)], body: Option<Value>) -> anyhow::Result<GhResp> {
    let base = {
        let b = git_cfg(ctx, "git_api_base_url");
        if b.is_empty() { "https://api.github.com".to_string() } else { b }
    };
    // API 地址须 https 且无凭据/查询串，否则拒绝发送 Token
    let valid = base.starts_with("https://") && !base.contains('@') && !base.contains('?');
    if !valid { anyhow::bail!("API 地址无效（须为 https 且无凭据/查询串），已拒绝发送 Token"); }
    let token = git_cfg(ctx, "git_token");
    if token.is_empty() { anyhow::bail!("请先使用 .gitlogin 登录，或在面板插件配置里填 Token"); }
    let url = format!("{}{path}", base.trim_end_matches('/'));
    let mut req = match method {
        "GET" => ctx.http.get(&url),
        "POST" => ctx.http.post(&url),
        "PUT" => ctx.http.put(&url),
        "PATCH" => ctx.http.patch(&url),
        "DELETE" => ctx.http.delete(&url),
        _ => anyhow::bail!("不支持的方法 {method}"),
    };
    req = req.header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "musegram-git-plugin")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(30));
    if !query.is_empty() { req = req.query(query); }
    if let Some(b) = body { req = req.json(&b); }
    let resp = req.send().await.map_err(|e| {
        if e.is_timeout() { anyhow::anyhow!("请求超时，检查网络或 API 地址") }
        else { anyhow::anyhow!("网络错误：{e}") }
    })?;
    let status = resp.status().as_u16();
    let scopes = resp.headers().get("x-oauth-scopes").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let text = resp.text().await.unwrap_or_default();
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status >= 400 {
        let m = data.get("message").and_then(|v| v.as_str()).unwrap_or(&text).to_string();
        let msg = match status {
            401 => "Token 无效或已过期，请重新生成后在面板更新".to_string(),
            403 if m.to_lowercase().contains("rate limit") => "API 限额已用完，等重置后再试".into(),
            403 => format!("权限不足（403）：{m}，检查 Token 权限范围"),
            404 => "未找到（404）：仓库/编号不存在，或 Token 无权访问私有仓库".into(),
            422 => format!("参数不被接受（422）：{m}"),
            _ => m,
        };
        // 保留状态码供 delete_repo 等分支判断
        anyhow::bail!("[{status}] {msg}");
    }
    Ok(GhResp { status, data, scopes })
}
fn parse_repo(s: &str) -> anyhow::Result<String> {
    let parts: Vec<&str> = s.split('/').collect();
    let ok = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-');
    if parts.len() != 2 || !ok(parts[0]) || !ok(parts[1]) {
        anyhow::bail!("仓库名格式应为 owner/repo，例如 octocat/Hello-World");
    }
    Ok(format!("/repos/{}/{}", pct_encode(parts[0]), pct_encode(parts[1])))
}
fn state_arg(s: Option<&String>) -> String {
    match s.map(|x| x.to_lowercase()).as_deref() {
        Some("closed") => "closed".into(),
        Some("all") => "all".into(),
        _ => "open".into(),
    }
}
fn num_arg(s: Option<&String>, what: &str) -> anyhow::Result<i64> {
    s.and_then(|x| x.parse::<i64>().ok()).filter(|n| *n > 0)
        .ok_or_else(|| anyhow::anyhow!("{what}编号必须是数字"))
}
async fn git_reply(msg: &Message, text: &str) {
    const MAX: usize = 4096;
    if text.chars().count() <= MAX {
        ed(msg, text).await;
        return;
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        if cur.chars().count() + line.chars().count() + 1 > MAX && !cur.is_empty() {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() { cur.push('\n'); }
        cur.push_str(line);
    }
    if !cur.is_empty() { chunks.push(cur); }
    let total = chunks.len();
    for (i, chunk) in chunks.iter().enumerate() {
        let t = format!("{chunk}\n\n📄 ({}/{total})", i + 1);
        if i == 0 { ed(msg, &t).await; } else { let _ = msg.reply(t).await; }
    }
}
fn js(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn ji(v: &Value, key: &str) -> i64 { v.get(key).and_then(|x| x.as_i64()).unwrap_or(0) }
fn jb(v: &Value, key: &str) -> bool { v.get(key).and_then(|x| x.as_bool()).unwrap_or(false) }
fn jarr(v: &Value) -> Vec<Value> { v.as_array().cloned().unwrap_or_default() }
async fn git_check(ctx: &Ctx) -> anyhow::Result<String> {
    let t0 = now_ms();
    let me = gh(ctx, "GET", "/user", &[], None).await?;
    let latency = now_ms() - t0;
    let scopes = if me.scopes.trim().is_empty() { "细粒度 Token（无 scope 头）".to_string() } else { me.scopes.trim().to_string() };
    let mut rate = "—".to_string();
    if let Ok(r) = gh(ctx, "GET", "/rate_limit", &[], None).await {
        if let Some(rate_v) = r.data.get("rate") {
            let reset = chrono::DateTime::from_timestamp(ji(rate_v, "reset"), 0)
                .map(|d| d.with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap()).format("%H:%M:%S").to_string())
                .unwrap_or_default();
            rate = format!("剩余 {}/{},重置 {reset}", ji(rate_v, "remaining"), ji(rate_v, "limit"));
        }
    }
    let repos = match gh(ctx, "GET", "/user/repos", &[("per_page", "100".into()), ("sort", "updated".into())], None).await {
        Ok(r) => {
            let n = jarr(&r.data).iter().filter(|x| {
                let p = x.get("permissions").cloned().unwrap_or(Value::Null);
                jb(&p, "push") || jb(&p, "admin") || jb(&p, "maintain")
            }).count();
            format!("{n} 个可写仓库")
        }
        Err(e) => format!("读取失败：{e}"),
    };
    let account = {
        let login = js(&me.data, "login");
        let name = js(&me.data, "name");
        if name.is_empty() { login } else { format!("{login}（{name}）") }
    };
    Ok(format!("✅ GitHub 可用\n账号：{account}\n权限：{scopes}\n限额：{rate}\n延迟：{latency}ms\n仓库：{repos}"))
}
async fn git_delete_repo(ctx: &Ctx, repo: &str, confirm: &str) -> anyhow::Result<String> {
    let base = parse_repo(repo)?;
    let full = repo.to_string();
    if confirm != full {
        anyhow::bail!("确认不一致：须输入完整仓库名 {full} 才能删除");
    }
    let me = gh(ctx, "GET", "/user", &[], None).await?;
    if !me.scopes.trim().is_empty() {
        let scopes: Vec<&str> = me.scopes.split(',').map(|s| s.trim()).collect();
        if !scopes.contains(&"delete_repo") {
            anyhow::bail!("Token 缺少 delete_repo 权限，无法删除仓库。请重新生成带 delete_repo 的 Token 后在面板更新");
        }
    }
    let info = gh(ctx, "GET", &base, &[], None).await?;
    let admin = info.data.get("permissions").map(|p| jb(p, "admin")).unwrap_or(false);
    if !admin {
        anyhow::bail!("{full} 不是当前 Token 账号的管理员仓库，无法删除");
    }
    match gh(ctx, "DELETE", &base, &[], None).await {
        Ok(_) => {}
        Err(e) if e.to_string().contains("[403]") => {
            anyhow::bail!("删除被拒（403）：Token 缺少删除仓库权限（经典 Token 需 delete_repo，细粒度 Token 需 Administration 写权限）");
        }
        Err(e) => return Err(e),
    }
    if git_cfg(ctx, "git_default_repo") == full {
        git_set(ctx, &[("git_default_repo", "")]);
    }
    Ok(full)
}
fn gist_summary(g: &Value) -> String {
    let mut out = format!("{} · {}\n{}\n",
        if jb(g, "public") { "公开" } else { "私有" },
        { let d = js(g, "description"); if d.is_empty() { "无描述".into() } else { d } },
        js(g, "html_url"));
    if let Some(files) = g.get("files").and_then(|v| v.as_object()) {
        for f in files.values() {
            out.push_str(&format!("— {}（{}B）\n{}\n", js(f, "filename"), ji(f, "size"), trunc(&js(f, "content"), 3000)));
        }
    }
    out
}
#[async_trait]
impl Plugin for Git {
    fn name(&self) -> &'static str { "git" }
    fn desc(&self) -> &'static str { "GitHub API 管理：仓库/PR/Issue/Release/Commit/分支/Actions" }
    fn commands(&self) -> &'static [&'static str] {
        &["git", "gitlogin", "gitrepos", "gitrepo", "gitprs", "gitpr", "gitmerge", "gitmergeall",
          "gitissues", "gitissue", "gitreleases", "gitcommits", "gitbranches", "gittags", "gitactions",
          "gitstar", "gitunstar", "gitfork", "gitcheck", "gitsearch", "gitnotif", "gitclose",
          "gitreopen", "gitdeleterepo", "gitgists", "gitgist", "gitgistcreate", "gitgistedit", "gitgistdelete"]
    }
    fn help(&self) -> String { GIT_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        // 注：原版 ownerOnly（sudo 代触发拒绝）核心 trait 无 trigger 信息，命令身份已由核心保证为主人 ID
        let msg = cmd.msg;
        let argv = args_vec(cmd.args);
        let a = |i: usize| argv.get(i);
        let r: anyhow::Result<()> = async {
            match cmd.name {
                "git" => {
                    let user = git_cfg(ctx, "git_username");
                    let has = !git_cfg(ctx, "git_token").is_empty();
                    git_reply(msg, &format!("{GIT_HELP}\n\n登录状态：{}",
                        if has { format!("✅ 已保存 Token{}", if user.is_empty() { String::new() } else { format!("（{user}）") }) }
                        else { "❌ 未登录".into() })).await;
                }
                "gitlogin" => {
                    if argv.len() < 3 {
                        git_reply(msg, "❌ 参数不足\n\n格式: .gitlogin <邮箱> <用户名> <Token>").await;
                        return Ok(());
                    }
                    let (email, username, token) = (&argv[0], &argv[1], &argv[2]);
                    let email_ok = email.split('@').collect::<Vec<_>>().len() == 2
                        && email.split('@').nth(1).map(|d| d.contains('.')).unwrap_or(false)
                        && !email.contains(char::is_whitespace);
                    let user_ok = !username.is_empty() && username.len() <= 39
                        && username.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
                    if !email_ok || !user_ok || token.len() < 10 || token.len() > 512 {
                        git_reply(msg, "❌ 邮箱/用户名/Token 格式无效").await;
                        return Ok(());
                    }
                    git_set(ctx, &[("git_email", email), ("git_username", username), ("git_token", token)]);
                    git_reply(msg, "✅ 登录信息已保存（配置文件已设 600；Token 曾出现在聊天中，建议用细粒度、最小权限 Token）").await;
                }
                "gitrepos" => {
                    let repos = if let Some(user) = a(0) {
                        if user.is_empty() || user.len() > 39 || !user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                            anyhow::bail!("用户名格式无效");
                        }
                        jarr(&gh(ctx, "GET", &format!("/users/{}/repos", pct_encode(user)),
                            &[("per_page", "100".into()), ("sort", "updated".into())], None).await?.data)
                    } else {
                        jarr(&gh(ctx, "GET", "/user/repos",
                            &[("per_page", "100".into()), ("sort", "updated".into())], None).await?.data)
                            .into_iter().filter(|x| {
                                let p = x.get("permissions").cloned().unwrap_or(Value::Null);
                                jb(&p, "push") || jb(&p, "admin") || jb(&p, "maintain")
                            }).collect()
                    };
                    if repos.is_empty() {
                        git_reply(msg, "ℹ️ 未找到仓库。").await;
                    } else {
                        let lines: Vec<String> = repos.iter().map(|r| format!("• {}{} ⭐{}",
                            js(r, "full_name"), if jb(r, "private") { " 🔒" } else { "" }, ji(r, "stargazers_count"))).collect();
                        git_reply(msg, &format!("🗂️ 仓库（{}）:\n\n{}", repos.len(), lines.join("\n"))).await;
                    }
                }
                "gitrepo" => {
                    let r = gh(ctx, "GET", &parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?, &[], None).await?.data;
                    git_reply(msg, &format!("🗂️ {}{}\n{}\n\n⭐ {} · 🍴 {} · 👀 {} · Issue {}\n默认分支 {} · 语言 {} · 大小 {}MB\n更新 {}\n{}",
                        js(&r, "full_name"), if jb(&r, "private") { " 🔒" } else { "" }, js(&r, "description"),
                        ji(&r, "stargazers_count"), ji(&r, "forks_count"), ji(&r, "watchers_count"), ji(&r, "open_issues_count"),
                        js(&r, "default_branch"), { let l = js(&r, "language"); if l.is_empty() { "-".into() } else { l } },
                        (ji(&r, "size") as f64 / 1024.0).round(), js(&r, "updated_at"), js(&r, "html_url"))).await;
                }
                "gitprs" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let state = state_arg(a(1));
                    let list = jarr(&gh(ctx, "GET", &format!("{base}/pulls"),
                        &[("state", state.clone()), ("per_page", "30".into())], None).await?.data);
                    if list.is_empty() {
                        git_reply(msg, &format!("ℹ️ {} 没有 {state} PR。", a(0).cloned().unwrap_or_default())).await;
                        return Ok(());
                    }
                    let mut lines = Vec::new();
                    for item in &list {
                        let mut flag = String::new();
                        if js(item, "state") == "open" {
                            if let Ok(pr) = gh(ctx, "GET", &format!("{base}/pulls/{}", ji(item, "number")), &[], None).await {
                                flag = match pr.data.get("mergeable") {
                                    Some(Value::Bool(true)) => " ✅ 可合并".into(),
                                    Some(Value::Bool(false)) => format!(" ⛔ 不可合并({})", js(&pr.data, "mergeable_state")),
                                    _ => " ❓ 未知".into(),
                                };
                            }
                        }
                        lines.push(format!("• #{} {}\n  {} · {}{}{flag}",
                            ji(item, "number"), js(item, "title"),
                            item.get("user").map(|u| js(u, "login")).unwrap_or_default(),
                            js(item, "state"), if jb(item, "draft") { " · draft" } else { "" }));
                    }
                    git_reply(msg, &format!("📬 {} PR:\n\n{}", a(0).cloned().unwrap_or_default(), lines.join("\n\n"))).await;
                }
                "gitpr" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let n = num_arg(a(1), "PR ")?;
                    let pr = gh(ctx, "GET", &format!("{base}/pulls/{n}"), &[], None).await?.data;
                    git_reply(msg, &format!("📬 #{} {}\n{} · {}{}{}\n{} → {}\n+{} -{} · {} 文件 · 评论 {}\n可合并：{}\n{}",
                        ji(&pr, "number"), js(&pr, "title"),
                        pr.get("user").map(|u| js(u, "login")).unwrap_or_default(), js(&pr, "state"),
                        if jb(&pr, "merged") { " · 已合并" } else { "" },
                        if jb(&pr, "draft") { " · draft" } else { "" },
                        pr.get("head").map(|h| js(h, "label")).unwrap_or_default(),
                        pr.get("base").map(|h| js(h, "label")).unwrap_or_default(),
                        ji(&pr, "additions"), ji(&pr, "deletions"), ji(&pr, "changed_files"), ji(&pr, "comments"),
                        match pr.get("mergeable") {
                            Some(Value::Bool(true)) => "✅".to_string(),
                            Some(Value::Bool(false)) => format!("⛔ {}", js(&pr, "mergeable_state")),
                            _ => "❓".into(),
                        },
                        js(&pr, "html_url"))).await;
                }
                "gitmerge" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let n = num_arg(a(1), "PR ")?;
                    gh(ctx, "PUT", &format!("{base}/pulls/{n}/merge"), &[], None).await?;
                    git_reply(msg, &format!("✅ 成功合并 PR #{n}")).await;
                }
                "gitmergeall" => {
                    if a(1).map(|s| s.as_str()) != Some("confirm") {
                        git_reply(msg, &format!("⚠️ 批量合并不可撤销。确认请发送 .gitmergeall {} confirm", a(0).cloned().unwrap_or_default())).await;
                        return Ok(());
                    }
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let list = jarr(&gh(ctx, "GET", &format!("{base}/pulls"),
                        &[("state", "open".into()), ("per_page", "50".into())], None).await?.data);
                    let mut mergeable = Vec::new();
                    for item in &list {
                        if let Ok(pr) = gh(ctx, "GET", &format!("{base}/pulls/{}", ji(item, "number")), &[], None).await {
                            if pr.data.get("mergeable") == Some(&Value::Bool(true)) {
                                mergeable.push(item.clone());
                            }
                        }
                    }
                    if mergeable.is_empty() {
                        git_reply(msg, "ℹ️ 没有可自动合并的 PR。").await;
                        return Ok(());
                    }
                    mergeable.sort_by_key(|x| ji(x, "number"));
                    let mut report = format!("🔀 批量合并 {}:\n\n", a(0).cloned().unwrap_or_default());
                    let (mut ok, mut fail) = (0, 0);
                    for pr in &mergeable {
                        match gh(ctx, "PUT", &format!("{base}/pulls/{}/merge", ji(pr, "number")), &[], None).await {
                            Ok(_) => { report.push_str(&format!("✅ #{} {}\n", ji(pr, "number"), js(pr, "title"))); ok += 1; }
                            Err(e) => { report.push_str(&format!("❌ #{} {e}\n", ji(pr, "number"))); fail += 1; }
                        }
                        git_reply(msg, &format!("{report}\n🔄 {}/{}...", ok + fail, mergeable.len())).await;
                    }
                    git_reply(msg, &format!("{report}\n🎉 完成：{ok} 成功，{fail} 失败。")).await;
                }
                "gitissues" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let state = state_arg(a(1));
                    let list: Vec<Value> = jarr(&gh(ctx, "GET", &format!("{base}/issues"),
                        &[("state", state.clone()), ("per_page", "30".into())], None).await?.data)
                        .into_iter().filter(|x| x.get("pull_request").is_none()).collect();
                    if list.is_empty() {
                        git_reply(msg, &format!("ℹ️ {} 没有 {state} Issue。", a(0).cloned().unwrap_or_default())).await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|x| format!("• #{} {}\n  {} · {} · 💬{}",
                            ji(x, "number"), js(x, "title"),
                            x.get("user").map(|u| js(u, "login")).unwrap_or_default(),
                            js(x, "state"), ji(x, "comments"))).collect();
                        git_reply(msg, &format!("🐛 {} Issue:\n\n{}", a(0).cloned().unwrap_or_default(), lines.join("\n\n"))).await;
                    }
                }
                "gitissue" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let n = num_arg(a(1), "Issue ")?;
                    let x = gh(ctx, "GET", &format!("{base}/issues/{n}"), &[], None).await?.data;
                    git_reply(msg, &format!("🐛 #{} {}\n{} · {} · 💬{}\n{}\n{}",
                        ji(&x, "number"), js(&x, "title"),
                        x.get("user").map(|u| js(u, "login")).unwrap_or_default(),
                        js(&x, "state"), ji(&x, "comments"),
                        trunc(&js(&x, "body"), 1000), js(&x, "html_url"))).await;
                }
                "gitreleases" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let list = jarr(&gh(ctx, "GET", &format!("{base}/releases"), &[("per_page", "15".into())], None).await?.data);
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没有 Release。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|r| format!("• {} {}{}{}\n  {} · 附件 {}",
                            js(r, "tag_name"), js(r, "name"),
                            if jb(r, "prerelease") { " (pre)" } else { "" },
                            if jb(r, "draft") { " (draft)" } else { "" },
                            js(r, "published_at"),
                            r.get("assets").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0))).collect();
                        git_reply(msg, &format!("🏷️ {} Release:\n\n{}", a(0).cloned().unwrap_or_default(), lines.join("\n\n"))).await;
                    }
                }
                "gitcommits" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let mut q = vec![("per_page", "15".to_string())];
                    if let Some(branch) = a(1) { q.push(("sha", branch.clone())); }
                    let list = jarr(&gh(ctx, "GET", &format!("{base}/commits"), &q, None).await?.data);
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没有提交。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|c| {
                            let commit = c.get("commit").cloned().unwrap_or(Value::Null);
                            let author = commit.get("author").cloned().unwrap_or(Value::Null);
                            format!("• {} {}\n  {} · {}",
                                trunc(&js(c, "sha"), 7),
                                js(&commit, "message").lines().next().unwrap_or(""),
                                js(&author, "name"), js(&author, "date"))
                        }).collect();
                        git_reply(msg, &format!("📝 {} 最近提交:\n\n{}", a(0).cloned().unwrap_or_default(), lines.join("\n\n"))).await;
                    }
                }
                "gitbranches" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let list = jarr(&gh(ctx, "GET", &format!("{base}/branches"), &[("per_page", "100".into())], None).await?.data);
                    let lines: Vec<String> = list.iter().map(|b| format!("• {}{}", js(b, "name"), if jb(b, "protected") { " 🔒" } else { "" })).collect();
                    git_reply(msg, &format!("🌿 {} 分支（{}）:\n\n{}", a(0).cloned().unwrap_or_default(), list.len(), lines.join("\n"))).await;
                }
                "gittags" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let list = jarr(&gh(ctx, "GET", &format!("{base}/tags"), &[("per_page", "50".into())], None).await?.data);
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没有 Tag。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|t| format!("• {}", js(t, "name"))).collect();
                        git_reply(msg, &format!("🏷️ {} Tag（{}）:\n\n{}", a(0).cloned().unwrap_or_default(), list.len(), lines.join("\n"))).await;
                    }
                }
                "gitactions" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let data = gh(ctx, "GET", &format!("{base}/actions/runs"), &[("per_page", "15".into())], None).await?.data;
                    let list = data.get("workflow_runs").map(jarr).unwrap_or_default();
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没有 Actions 运行记录。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|r| {
                            let icon = if js(r, "status") != "completed" { "🔄" }
                                else if js(r, "conclusion") == "success" { "✅" }
                                else if js(r, "conclusion") == "failure" { "❌" } else { "⚪" };
                            format!("{icon} {} #{}\n  {} · {}{} · {}", js(r, "name"), ji(r, "run_number"),
                                js(r, "head_branch"), js(r, "status"),
                                { let c = js(r, "conclusion"); if c.is_empty() { String::new() } else { format!("/{c}") } },
                                js(r, "created_at"))
                        }).collect();
                        git_reply(msg, &format!("⚙️ {} Actions:\n\n{}", a(0).cloned().unwrap_or_default(), lines.join("\n\n"))).await;
                    }
                }
                "gitstar" | "gitunstar" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let path = format!("/user/starred{}", base.trim_start_matches("/repos"));
                    if cmd.name == "gitstar" {
                        gh(ctx, "PUT", &path, &[], None).await?;
                        git_reply(msg, &format!("⭐ 已 Star {}", a(0).cloned().unwrap_or_default())).await;
                    } else {
                        gh(ctx, "DELETE", &path, &[], None).await?;
                        git_reply(msg, &format!("☆ 已取消 Star {}", a(0).cloned().unwrap_or_default())).await;
                    }
                }
                "gitfork" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let r = gh(ctx, "POST", &format!("{base}/forks"), &[], None).await?.data;
                    git_reply(msg, &format!("🍴 已 Fork 到 {}\n{}", js(&r, "full_name"), js(&r, "html_url"))).await;
                }
                "gitcheck" => {
                    git_reply(msg, &git_check(ctx).await?).await;
                }
                "gitsearch" => {
                    if argv.is_empty() { anyhow::bail!("用法：gitsearch <关键词>"); }
                    let data = gh(ctx, "GET", "/search/repositories",
                        &[("q", argv.join(" ")), ("per_page", "15".into()), ("sort", "stars".into())], None).await?.data;
                    let list = data.get("items").map(jarr).unwrap_or_default();
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没搜到仓库。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|r| format!("• {} ⭐{}\n  {}",
                            js(r, "full_name"), ji(r, "stargazers_count"), trunc(&js(r, "description"), 80))).collect();
                        git_reply(msg, &format!("🔍 搜索结果:\n\n{}", lines.join("\n\n"))).await;
                    }
                }
                "gitnotif" => {
                    let list = jarr(&gh(ctx, "GET", "/notifications", &[("per_page", "20".into())], None).await?.data);
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没有未读通知。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|n| format!("• {} · {}\n  {}",
                            n.get("repository").map(|r| js(r, "full_name")).unwrap_or_default(),
                            n.get("subject").map(|s| js(s, "type")).unwrap_or_default(),
                            n.get("subject").map(|s| js(s, "title")).unwrap_or_default())).collect();
                        git_reply(msg, &format!("🔔 未读通知（{}）:\n\n{}", list.len(), lines.join("\n\n"))).await;
                    }
                }
                "gitclose" | "gitreopen" => {
                    let base = parse_repo(a(0).map(|s| s.as_str()).unwrap_or(""))?;
                    let n = num_arg(a(1), "")?;
                    let state = if cmd.name == "gitclose" { "closed" } else { "open" };
                    gh(ctx, "PATCH", &format!("{base}/issues/{n}"), &[], Some(json!({"state": state}))).await?;
                    git_reply(msg, &format!("✅ 已{} #{n}", if state == "closed" { "关闭" } else { "重开" })).await;
                }
                "gitdeleterepo" => {
                    if argv.len() < 2 {
                        git_reply(msg, "⚠️ 彻底删除仓库不可恢复。确认请发送 .gitdeleterepo <owner/repo> <owner/repo>（重复完整仓库名）").await;
                        return Ok(());
                    }
                    let full = git_delete_repo(ctx, &argv[0], &argv[1]).await?;
                    git_reply(msg, &format!("🗑️ 已彻底删除仓库 {full}")).await;
                }
                "gitgists" => {
                    let list = jarr(&gh(ctx, "GET", "/gists", &[("per_page", "100".into())], None).await?.data);
                    if list.is_empty() {
                        git_reply(msg, "ℹ️ 没有 Gist。").await;
                    } else {
                        let lines: Vec<String> = list.iter().map(|g| format!("• {} {} {}\n  {}",
                            js(g, "id"), if jb(g, "public") { "公开" } else { "私有" },
                            g.get("files").and_then(|v| v.as_object()).and_then(|o| o.keys().next()).cloned().unwrap_or_default(),
                            js(g, "description"))).collect();
                        git_reply(msg, &format!("📄 Gist（{}）:\n\n{}", list.len(), lines.join("\n\n"))).await;
                    }
                }
                "gitgist" => {
                    let Some(id) = a(0) else { anyhow::bail!("用法：gitgist <id>") };
                    let g = gh(ctx, "GET", &format!("/gists/{}", pct_encode(id)), &[], None).await?.data;
                    git_reply(msg, &format!("📄 Gist {}\n{}", js(&g, "id"), gist_summary(&g))).await;
                }
                "gitgistcreate" => {
                    let pub_ = a(0).map(|s| s.to_lowercase()).unwrap_or_default();
                    if !["public", "private"].contains(&pub_.as_str()) || argv.len() < 3 {
                        anyhow::bail!("用法：gitgistcreate <public|private> <文件名> <内容>");
                    }
                    let g = gh(ctx, "POST", "/gists", &[], Some(json!({
                        "public": pub_ == "public",
                        "files": { argv[1].clone(): {"content": argv[2..].join(" ")} }
                    }))).await?.data;
                    git_reply(msg, &format!("✅ 已创建 Gist {}\n{}", js(&g, "id"), js(&g, "html_url"))).await;
                }
                "gitgistedit" => {
                    if argv.len() < 3 { anyhow::bail!("用法：gitgistedit <id> <文件名> <内容>"); }
                    let g = gh(ctx, "PATCH", &format!("/gists/{}", pct_encode(&argv[0])), &[], Some(json!({
                        "files": { argv[1].clone(): {"content": argv[2..].join(" ")} }
                    }))).await?.data;
                    git_reply(msg, &format!("✅ 已编辑 Gist {}\n{}", js(&g, "id"), js(&g, "html_url"))).await;
                }
                "gitgistdelete" => {
                    if argv.len() < 2 || argv[1] != argv[0] {
                        git_reply(msg, "⚠️ 删除 Gist 不可恢复。确认请发送 .gitgistdelete <id> <id>（重复 id）").await;
                        return Ok(());
                    }
                    gh(ctx, "DELETE", &format!("/gists/{}", pct_encode(&argv[0])), &[], None).await?;
                    git_reply(msg, &format!("🗑️ 已删除 Gist {}", argv[0])).await;
                }
                _ => git_reply(msg, GIT_HELP).await,
            }
            Ok(())
        }.await;
        if let Err(e) = r {
            let s = e.to_string();
            // 去掉内部状态码前缀
            let s = if s.starts_with('[') { s.split_once("] ").map(|x| x.1).unwrap_or(&s).to_string() } else { s };
            ed(msg, &format!("❌ 操作失败: {s}")).await;
        }
        Ok(())
    }
}

// ================= goodnight =================
struct Goodnight;
const GN_DB: &str = "assets/goodnight/data.json";
const GN_SLEEP: &[&str] = &["晚安", "晚", "睡觉", "睡了", "去睡了", "晚安喵"];
const GN_WAKE: &[&str] = &["早", "早上好", "早安", "起床", "早安喵"];
fn gn_now(tz: i64) -> chrono::DateTime<chrono::FixedOffset> {
    let offset = chrono::FixedOffset::east_opt((tz * 3600) as i32).unwrap_or_else(|| chrono::FixedOffset::east_opt(8 * 3600).unwrap());
    chrono::Utc::now().with_timezone(&offset)
}
#[async_trait]
impl Plugin for Goodnight {
    fn name(&self) -> &'static str { "goodnight" }
    fn desc(&self) -> &'static str { "早晚安统计插件" }
    fn commands(&self) -> &'static [&'static str] { &["goodnight", "gn"] }
    fn help(&self) -> String {
        "🌙 早晚安统计插件\n\n自动回复早晚安并统计排名。默认关闭，需在群内手动开启。\n\n指令:\n• .goodnight on/off - 开启或关闭本群统计（默认关闭）\n• .goodnight utc+8 - 设置本群时区 (支持 utc+8, utc-5 格式)\n• .goodnight - 查看本群状态（别名 .gn，参数同上）\n\n开启后，群成员发送「晚安/睡觉/睡了」等或「早/早上好/早安/起床」等（整条消息完全匹配）会自动回复并统计当日排名，每人每天各计一次。".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let key = chat_key(msg);
        if key.is_empty() { return Ok(()); }
        let mut db = ctx.store.get(GN_DB);
        if !db.is_object() { db = json!({"groups": {}}); }
        if db.get("groups").is_none() { db["groups"] = json!({}); }
        let mut group = db.pointer(&format!("/groups/{key}")).cloned().unwrap_or_else(|| json!({
            "enabled": false, "timezone": 8,
            "date": gn_now(8).format("%Y-%m-%d").to_string(),
            "sleepUsers": [], "wakeUsers": []
        }));
        if group.get("timezone").is_none() { group["timezone"] = json!(8); }
        let sub = args_vec(cmd.args).first().map(|s| s.to_lowercase()).unwrap_or_default();
        let tz_input: Option<i64> = if sub != "on" && sub != "off" && !sub.is_empty() {
            let cleaned = sub.strip_prefix("utc").or_else(|| sub.strip_prefix("gmt")).unwrap_or(&sub);
            cleaned.parse::<i64>().ok().filter(|_| {
                let c = cleaned.trim_start_matches(['+', '-']);
                !c.is_empty() && c.len() <= 2 && c.chars().all(|x| x.is_ascii_digit())
            })
        } else { None };
        let save = |ctx: &Ctx, db: &mut Value, group: &Value| {
            db["groups"][&key] = group.clone();
            let _ = ctx.store.set(GN_DB, db.clone());
        };
        if sub == "on" {
            if group.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
                ed(msg, "✅ 本群早晚安统计已经是开启状态").await;
            } else {
                group["enabled"] = json!(true);
                save(ctx, &mut db, &group);
                ed(msg, "✅ 本群早晚安统计已开启").await;
            }
        } else if sub == "off" {
            if !group.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
                ed(msg, "🚫 本群早晚安统计已经是关闭状态").await;
            } else {
                group["enabled"] = json!(false);
                save(ctx, &mut db, &group);
                ed(msg, "🚫 本群早晚安统计已关闭").await;
            }
        } else if let Some(tz) = tz_input {
            if !(-12..=14).contains(&tz) {
                ed(msg, "❌ 时区必须在 UTC-12 到 UTC+14 之间").await;
                return Ok(());
            }
            group["timezone"] = json!(tz);
            save(ctx, &mut db, &group);
            ed(msg, &format!("✅ 已将本群时区设置为 UTC{}{tz}\n当前时间: {}",
                if tz >= 0 { "+" } else { "" }, gn_now(tz).format("%H:%M:%S"))).await;
        } else {
            save(ctx, &mut db, &group);
            let tz = group.get("timezone").and_then(|v| v.as_i64()).unwrap_or(8);
            ed(msg, &format!("🌙 早晚安统计插件\n\n当前状态: {}\n当前时区: UTC{}{tz}\n当前时间: {}\n\n指令:\n• .goodnight on/off - 开启或关闭本群统计（默认关闭）\n• .goodnight utc+8 - 设置本群时区 (支持 utc+8, utc-5 格式)\n• .goodnight - 查看本群状态（别名 .gn，参数同上）",
                if group.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) { "✅ 开启" } else { "🚫 关闭" },
                if tz >= 0 { "+" } else { "" },
                gn_now(tz).format("%Y-%m-%d %H:%M:%S"))).await;
        }
        Ok(())
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        let text = msg.text().trim();
        if text.is_empty() || text.chars().count() > 10 { return Ok(()); }
        let is_sleep = GN_SLEEP.contains(&text);
        let is_wake = GN_WAKE.contains(&text);
        if !is_sleep && !is_wake { return Ok(()); }
        let key = chat_key(msg);
        let Some(uid) = sender_bare(msg) else { return Ok(()) };
        let mut db = ctx.store.get(GN_DB);
        let Some(mut group) = db.pointer(&format!("/groups/{key}")).cloned() else { return Ok(()) };
        if !group.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) { return Ok(()); }
        let tz = group.get("timezone").and_then(|v| v.as_i64()).unwrap_or(8);
        let now = gn_now(tz);
        let today = now.format("%Y-%m-%d").to_string();
        if group.get("date").and_then(|v| v.as_str()) != Some(&today) {
            group["date"] = json!(today);
            group["sleepUsers"] = json!([]);
            group["wakeUsers"] = json!([]);
            group["timezone"] = json!(tz);
        }
        let list_key = if is_sleep { "sleepUsers" } else { "wakeUsers" };
        let mut list: Vec<String> = group.get(list_key).and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
        if list.contains(&uid.to_string()) || list.len() >= 5000 { return Ok(()); }
        list.push(uid.to_string());
        let rank = list.len();
        group[list_key] = json!(list);
        db["groups"][&key] = group;
        let _ = ctx.store.set(GN_DB, db);
        let name = msg.sender().and_then(|p| p.name().map(|s| s.to_string()))
            .unwrap_or_else(|| "神秘人".into());
        let (action, reply_action) = if is_sleep { ("睡觉", "快睡觉喵") } else { ("起床", "起床喵") };
        let _ = msg.reply(format!("{reply_action}！ {name}!\n现在是 {}, 你是本群今天第 {rank} 个{action}的。",
            now.format("%Y-%m-%d %H:%M:%S"))).await;
        Ok(())
    }
}

// ================= google =================
struct Google;
const GOOGLE_HELP: &str = "🔍 Google 搜索\n\n用法：\n• .google <关键词>\n• .g <关键词>\n• .google <关键词> -n 5 — 条数 1–15（默认 8，-n 也可写 --num）\n• 回复一条消息发 .google — 用被回复消息的文本搜索（带词则优先用带的词）\n\n链路（自动）：\n1. 直抓 Google 结果页（机房 IP 可能被拦截）\n2. Firecrawl 免 Key 搜索回退（默认开；⚠️ 查询词会发送到第三方 Firecrawl，可在面板关闭回退或设环境变量 GOOGLE_FIRECRAWL=off 禁用，环境变量优先）";
#[async_trait]
impl Plugin for Google {
    fn name(&self) -> &'static str { "google" }
    fn desc(&self) -> &'static str { "Google 搜索（直抓 + Firecrawl 回退）" }
    fn commands(&self) -> &'static [&'static str] { &["google", "g"] }
    fn help(&self) -> String { GOOGLE_HELP.to_string() }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let argv = args_vec(cmd.args);
        let sub = argv.first().map(|s| s.to_lowercase()).unwrap_or_default();
        if sub == "help" || sub == "h" {
            ed(msg, GOOGLE_HELP).await;
            return Ok(());
        }
        let cfg = ctx.store.get("assets/google/config.json");
        let firecrawl_on = cfg.get("firecrawl").and_then(|v| v.as_bool()).unwrap_or(true);
        let default_limit = cfg.get("defaultLimit").and_then(|v| v.as_i64()).unwrap_or(8).clamp(1, 15) as usize;
        let mut limit = default_limit;
        let mut parts: Vec<String> = Vec::new();
        let mut i = 0;
        while i < argv.len() {
            if (argv[i] == "-n" || argv[i] == "--num") && i + 1 < argv.len() {
                if let Ok(n) = argv[i + 1].parse::<i64>() {
                    limit = n.clamp(1, 15) as usize;
                }
                i += 2;
                continue;
            }
            parts.push(argv[i].clone());
            i += 1;
        }
        let mut query = parts.join(" ").trim().to_string();
        if query.is_empty() {
            match replied(msg).await {
                None => {
                    ed(msg, GOOGLE_HELP).await;
                    return Ok(());
                }
                Some(r) if r.text().trim().is_empty() => {
                    ed(msg, "❌ 被回复的消息没有文本，无法搜索").await;
                    return Ok(());
                }
                Some(r) => {
                    query = r.text().split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
                }
            }
        }
        if query.chars().count() > 200 {
            ed(msg, "❌ 关键词过长（最多 200 字符）").await;
            return Ok(());
        }
        ed(msg, &format!("⏳ 正在搜索 {query}…")).await;
        let started = now_ms();
        let mut notes: Vec<String> = Vec::new();
        let mut source = "Google";
        // 1) 直抓
        let mut results: Vec<(String, String, String)> = Vec::new(); // title,url,snippet
        let direct = async {
            let resp = ctx.http.get("https://www.google.com/search")
                .query(&[("q", query.as_str()), ("num", &limit.to_string()), ("hl", "zh-CN")])
                .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36")
                .header("Accept-Language", "zh-CN,zh;q=0.9")
                .timeout(Duration::from_secs(20)).send().await?;
            let status = resp.status();
            let html = resp.text().await?;
            anyhow::Ok((status, html))
        }.await;
        match direct {
            Ok((status, html)) => {
                let lower = html.to_lowercase();
                if !status.is_success() || lower.contains("enablejs") || lower.contains("captcha") || lower.contains("unusual traffic") {
                    notes.push("Google 直抓被拦截（JS 挑战/验证码）".into());
                } else {
                    // 解析 <a href="/url?q=...">...<h3>title</h3>
                    let mut rest = html.as_str();
                    while results.len() < limit {
                        let Some(pos) = rest.find("/url?q=") else { break };
                        rest = &rest[pos + 7..];
                        let Some(end) = rest.find(['&', '"']) else { break };
                        let url = pct_decode(&rest[..end]).unwrap_or_else(|_| rest[..end].to_string());
                        let Some(h3) = rest.find("<h3") else { break };
                        let after = &rest[h3..];
                        let Some(gt) = after.find('>') else { break };
                        let Some(close) = after.find("</h3>") else { break };
                        let title = strip_tags(&after[gt + 1..close]);
                        if !title.is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
                            results.push((title, url, String::new()));
                        }
                        rest = &after[close + 5..];
                    }
                    if results.is_empty() {
                        notes.push("Google 页面无可解析结果".into());
                    }
                }
            }
            Err(e) => notes.push(format!("Google 直抓失败: {}", trunc(&e.to_string(), 100))),
        }
        // 2) Firecrawl 回退
        if results.is_empty() && std::env::var("GOOGLE_FIRECRAWL").as_deref() != Ok("off") && firecrawl_on {
            let fc = async {
                let resp = ctx.http.post("https://api.firecrawl.dev/v2/search")
                    .timeout(Duration::from_secs(30))
                    .json(&json!({"query": query, "limit": limit})).send().await?;
                let status = resp.status();
                let v: Value = resp.json().await.unwrap_or(Value::Null);
                anyhow::Ok((status, v))
            }.await;
            if let Ok((status, v)) = fc {
                if status.is_success() {
                    if let Some(items) = v.pointer("/data/web").and_then(|x| x.as_array()) {
                        for it in items.iter().take(limit) {
                            let (t, u) = (js(it, "title"), js(it, "url"));
                            if !t.is_empty() && !u.is_empty() {
                                results.push((t, u, trunc(&strip_tags(&js(it, "description")), 280)));
                            }
                        }
                    }
                }
            }
            if !results.is_empty() {
                source = "Firecrawl 回退";
                notes.push("⚠️ 查询词已发送到第三方 Firecrawl（面板可关闭回退，GOOGLE_FIRECRAWL=off 亦可禁用）".into());
            }
        }
        let elapsed = now_ms() - started;
        let footer = format!("🌐 在 Google 打开: https://www.google.com/search?q={}", pct_encode(&query));
        if results.is_empty() {
            ed(msg, &format!("🔍 Google · {query}\n⏱ {elapsed}ms · 0 条\n\n⚠️ 没有找到结果。{}{}\n\n{footer}",
                if notes.is_empty() { String::new() } else { format!("\n{}", notes.join("\n")) }, "")).await;
            return Ok(());
        }
        let blocks: Vec<String> = results.iter().enumerate().map(|(i, (title, url, snippet))| {
            let host = url.split("://").nth(1).and_then(|s| s.split('/').next()).unwrap_or("").trim_start_matches("www.");
            let mut body = format!("🔗 {url}");
            if !host.is_empty() { body.push_str(&format!("\n🏷 {host}")); }
            if !snippet.is_empty() { body.push_str(&format!("\n\n{snippet}")); }
            format!("{}. {}\n{}", i + 1, trunc(title, 120), body)
        }).collect();
        let header = format!("🔍 Google · {query}\n⏱ {elapsed}ms · {} 条 · {source}\n\n", results.len());
        let tail = format!("{}\n\n{footer}",
            if notes.is_empty() { String::new() } else { format!("\nℹ️ {}", notes.join("；")) });
        let mut text = header;
        let mut shown = 0;
        for block in &blocks {
            let sep = if shown > 0 { "\n\n" } else { "" };
            if text.chars().count() + sep.len() + block.chars().count() + tail.chars().count() > 4000 { break; }
            text.push_str(sep);
            text.push_str(block);
            shown += 1;
        }
        if shown < blocks.len() {
            text.push_str(&format!("\n…另有 {} 条因长度省略", blocks.len() - shown));
        }
        text.push_str(&tail);
        ed(msg, &text).await;
        Ok(())
    }
}

// ================= gt =================
struct Gt;
const GT_HELP: &str = "📘 使用说明：\n\n基本用法：\n• .gt [文本] - 翻译为中文（默认）\n• .gt en [文本] - 翻译为英文\n\n回复消息翻译：\n• .gt 或 .gt en\n\n示例：\n1. .gt Hello world\n2. .gt en 你好，世界\n3. 回复英文消息后 .gt";
#[async_trait]
impl Plugin for Gt {
    fn name(&self) -> &'static str { "gt" }
    fn desc(&self) -> &'static str { "谷歌翻译" }
    fn commands(&self) -> &'static [&'static str] { &["gt"] }
    fn help(&self) -> String {
        "🌐 谷歌翻译\n\n• .gt [文本] - 翻译为中文（默认）\n• .gt en [文本] - 翻译为英文\n• 回复一条消息发 .gt / .gt en - 翻译被回复消息\n• .gt help - 查看帮助\n\n文本上限 5000 字符。\n\n示例：.gt Hello world、.gt en 你好，世界".into()
    }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        let msg = cmd.msg;
        let rest = cmd.args;
        let first = rest.split_whitespace().next().unwrap_or("");
        if ["h", "help"].contains(&first.to_lowercase().as_str()) && rest.trim() == first {
            ed(msg, GT_HELP).await;
            return Ok(());
        }
        let (target, mut text) = if first.to_lowercase() == "en" {
            ("en", rest[first.len()..].trim_start().to_string())
        } else {
            ("zh-CN", rest.to_string())
        };
        if text.trim().is_empty() {
            match replied(msg).await {
                Some(r) if !r.text().trim().is_empty() => text = r.text().trim().to_string(),
                _ => {
                    ed(msg, "❌ 请提供要翻译的文本或回复一条消息").await;
                    return Ok(());
                }
            }
        }
        if text.chars().count() > 5000 {
            ed(msg, "❌ 文本过长，请保持在5000字符以内").await;
            return Ok(());
        }
        ed(msg, "🔄 翻译中...").await;
        // Google Translate 非官方接口（原版 @vitalets/google-translate-api 同源）
        let url = format!("https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={target}&dt=t&q={}", pct_encode(&text));
        let r = async {
            let resp = ctx.http.get(&url)
                .header("User-Agent", "Mozilla/5.0")
                .timeout(Duration::from_secs(10)).send().await?;
            let status = resp.status();
            let v: Value = resp.json().await?;
            anyhow::Ok((status, v))
        }.await;
        match r {
            Ok((status, v)) if status.is_success() => {
                let translated: String = v.get(0).and_then(|x| x.as_array())
                    .map(|segs| segs.iter().filter_map(|s| s.get(0).and_then(|t| t.as_str())).collect::<Vec<_>>().join(""))
                    .unwrap_or_default();
                if translated.trim().is_empty() {
                    ed(msg, "❌ 翻译失败: 翻译结果为空或格式错误").await;
                    return Ok(());
                }
                let target_lang = if target == "zh-CN" { "中文" } else { "英文" };
                let preview = trunc(&text, 50);
                let shown = if translated.chars().count() > 3500 {
                    format!("{}\n…（译文过长，已截取前 3500 字符，共 {} 字符）",
                        translated.chars().take(3500).collect::<String>(), translated.chars().count())
                } else { translated };
                ed(msg, &format!("🌐 翻译结果 (→ {target_lang})\n\n原文:\n{preview}\n\n译文:\n{shown}")).await;
            }
            Ok((status, _)) => {
                let m = if status.as_u16() == 429 { "请求过于频繁，请稍后重试" } else { "翻译服务暂时不可用" };
                ed(msg, &format!("❌ 翻译失败: {m}")).await;
            }
            Err(e) => {
                let s = e.to_string();
                let m = if s.to_lowercase().contains("timeout") || s.contains("timed out") {
                    "翻译请求超时，请稍后重试".to_string()
                } else {
                    trunc(&s, 100)
                };
                ed(msg, &format!("❌ 翻译失败: {m}")).await;
            }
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
    ("convert", "convert 视频转 MP3", r#"[{"key":"key_status","label":"Gemini API Key","type":"status"},{"key":"api_key","label":"设置 API Key","type":"password","description":"留空不改；清空用下方清除按钮或命令 apikey clear"},{"key":"model","label":"Gemini 模型","type":"string","placeholder":"点选模型","pickManualLabel":"手动输入模型名…","pickOptions":[{"value":"gemini-1.5-flash-latest","label":"gemini-1.5-flash-latest（默认）"}]},{"key":"clear_key","label":"清除 API Key","type":"action","actionLabel":"清除"}]"#),
    ("eat", "eat 头像表情包", r#"[{"key":"status","label":"表情配置","type":"status"},{"key":"source","label":"配置来源","type":"status"},{"key":"refresh","label":"刷新配置","type":"action","description":"重新拉取默认配置（与 eat set 同一内存配置）","actionLabel":"刷新"}]"#),
    ("eatgif", "eatgif 头像动图表情", r#"[{"key":"status","label":"表情配置","type":"status"},{"key":"cache","label":"本地缓存","type":"status"},{"key":"clear","label":"清缓存并刷新配置","type":"action","description":"删除 assets/eatgif 缓存并重新拉取配置；生成中不可用","actionLabel":"清理"}]"#),
    ("fbi", "fbi", r#"[{"key":"cacheLimit","label":"缓存限制 (条)","type":"number","description":"缓存的公开群组数量上限（每群最多3000条、保留30天；启用即缓存公开群）","min":10,"max":1000,"default":300},{"key":"cache_status","label":"缓存/蹲守状态","type":"status"}]"#),
    ("gif", "gif", r#"[{"key":"maxFileSize","label":"最大文件大小 (MB)","type":"number","description":"允许转换的最大文件大小","min":1,"max":50,"default":50},{"key":"maxDuration","label":"最大时长 (秒)","type":"number","description":"视频/动图的最大时长","min":1,"max":60,"default":10},{"key":"maxWidth","label":"最大宽度","type":"number","description":"输出贴纸的最大宽度","min":100,"max":1920,"default":512},{"key":"maxHeight","label":"最大高度","type":"number","description":"输出贴纸的最大高度","min":100,"max":1920,"default":512},{"key":"quality","label":"质量 (1-31)","type":"number","description":"值越小质量越好，1=最佳","min":1,"max":31,"default":15}]"#),
    ("git", "git GitHub 管理", r#"[{"key":"status","label":"配置状态","type":"status"},{"key":"check","label":"检测可用性","type":"action","description":"实测 Token/API：账号、权限、限额、延迟","actionLabel":"检测"},{"key":"account","label":"账号","type":"status"},{"key":"scopes","label":"权限范围","type":"status"},{"key":"rate","label":"API 限额","type":"status"},{"key":"latency","label":"延迟","type":"status"},{"key":"repos","label":"仓库","type":"status"},{"key":"repoList","label":"可写仓库列表","type":"textarea","description":"检测后刷新，最近更新在前","readonly":true},{"key":"defaultRepo","label":"默认仓库","type":"string","description":"快捷操作的目标仓库，点选可写仓库；列表为空先点上方检测","placeholder":"点选仓库（先点检测刷新）","pickManualLabel":"手动输入 owner/repo…"},{"key":"quickPrs","label":"PR 列表","type":"action","actionLabel":"查看"},{"key":"quickIssues","label":"Issue 列表","type":"action","actionLabel":"查看"},{"key":"quickReleases","label":"Release 列表","type":"action","actionLabel":"查看"},{"key":"quickActions","label":"Actions 状态","type":"action","actionLabel":"查看"},{"key":"quickResult","label":"快捷结果","type":"textarea","readonly":true},{"key":"deleteRepo","label":"删除仓库","type":"action","description":"彻底删除自己管理员的仓库，需 Token 有 delete_repo 权限；列表为空先点检测","actionLabel":"删除"},{"key":"gistList","label":"Gist 列表","type":"action","description":"刷新 Gist 列表，结果在快捷结果","actionLabel":"查看"},{"key":"gistPick","label":"选择 Gist","type":"string","description":"查看/编辑的目标 Gist","placeholder":"点选 Gist（先点 Gist 列表刷新）","pickManualLabel":"手动输入 Gist id…"},{"key":"gistView","label":"查看 Gist","type":"action","description":"内容载入下方编辑区，结果在快捷结果","actionLabel":"查看"},{"key":"gistFilename","label":"Gist 文件名","type":"string","placeholder":"note.md"},{"key":"gistDesc","label":"Gist 描述","type":"string"},{"key":"gistContent","label":"Gist 内容","type":"textarea","maxLength":100000},{"key":"gistPublic","label":"Gist 公开","type":"boolean","description":"创建时生效；关闭为私有"},{"key":"gistCreate","label":"创建 Gist","type":"action","actionLabel":"创建"},{"key":"gistEdit","label":"保存编辑","type":"action","description":"把上方文件名/描述/内容写入所选 Gist","actionLabel":"保存"},{"key":"gistDelete","label":"删除 Gist","type":"action","description":"列表为空先点 Gist 列表刷新","actionLabel":"删除"},{"key":"username","label":"用户名","type":"string","description":"GitHub 用户名"},{"key":"token","label":"Access Token","type":"password","description":"GitHub 个人访问令牌"},{"key":"baseUrl","label":"Git API 地址","type":"string","description":"GitHub 用 https://api.github.com","placeholder":"https://api.github.com","pickManualLabel":"手动输入企业版地址…","default":"https://api.github.com","pickOptions":[{"value":"https://api.github.com","label":"GitHub 官方"}]}]"#),
    ("goodnight", "goodnight 早晚安统计", r#"[{"key":"enabled_groups","label":"已开启的群","type":"status"},{"key":"known_groups","label":"已记录的群","type":"status"}]"#),
    ("google", "google 搜索", r#"[{"key":"firecrawl","label":"Firecrawl 回退","type":"boolean","description":"直抓被拦时回退第三方 Firecrawl（查询词会发送给它）；关闭后被拦只报错","default":true},{"key":"defaultLimit","label":"默认条数","type":"select","description":"命令带 -n 时以命令为准","options":[{"value":"3","label":"3 条"},{"value":"5","label":"5 条"},{"value":"8","label":"8 条"},{"value":"10","label":"10 条"},{"value":"15","label":"15 条"}]}]"#),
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
        // fbi cacheLimit 默认 300 与命令侧 clamp(10,1000) 对齐
        assert_eq!(panel_defaults("fbi")["cacheLimit"], json!(300));
    }
    #[test]
    fn fbi_shard_line_roundtrip() {
        let line = fbi_line(42, 777, 1_700_000_000, "hi\tthere\n\"quoted\" 中文");
        let m = fbi_parse_index_line(&line).unwrap();
        assert_eq!((m.id, m.sender, m.date), (42, 777, 1_700_000_000));
        assert_eq!(fbi_line_text(&line).unwrap(), "hi\tthere\n\"quoted\" 中文");
        assert!(fbi_parse_index_line("garbage").is_none());
        assert_eq!(std::mem::size_of::<FbiMsg>(), 24);
    }
    #[test]
    fn fbi_det_loc_scan() {
        let mut cache: HashMap<String, FbiChat> = HashMap::new();
        let chat = |msgs: Vec<(i32, i64, i64)>| FbiChat {
            username: Some("g".into()), title: "G".into(),
            msgs: msgs.into_iter().map(|(id, sender, date)| FbiMsg { id, sender, date }).collect(),
        };
        // 新到旧：群1 目标最新 date=300，群2 目标最新 date=200 但条数多
        cache.insert("-1001".into(), chat(vec![(9, 5, 300), (8, 6, 290), (7, 5, 100)]));
        cache.insert("-1002".into(), chat(vec![(9, 5, 200), (8, 5, 190), (7, 5, 180)]));
        let (peer, m) = fbi_scan_det(&cache, "5").unwrap();
        assert_eq!((peer.as_str(), m.id, m.date), ("-1001", 9, 300));
        let (peer, cnt, latest) = fbi_scan_loc(&cache, "5").unwrap();
        assert_eq!((peer.as_str(), cnt, latest), ("-1002", 3, 9));
        assert!(fbi_scan_det(&cache, "999").is_none());
        assert!(fbi_scan_loc(&cache, "notanid").is_none());
    }
    #[test]
    fn pure_helpers() {
        assert_eq!(args_vec("a  b\tc"), vec!["a", "b", "c"]);
        assert_eq!(trunc("abcdef", 3), "abc...");
        assert_eq!(trunc("ab", 3), "ab");
    }
}
