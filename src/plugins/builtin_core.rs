//! 内置核心插件第 1 组（16 个）：alias/bf/debug/dig/exec/help/keep_online/
//! loglevel/ping/prefix/re/reload(.restart)/sendLog/update/watchdog/memory。
//! 语义对齐 musegram-current/src/plugin/*.ts 原版（命令/子命令/数据路径）。
//! 已知核心缺口（trait/Ctx 无对应接口，代码内如实报错或降级，见各处注释）：
//! 面板 adapter、插件重载/注册表查询、alias/prefix 的即时分发生效、
//! tracing 动态日志过滤、reloadRuntime 软重载、tpm 插件更新。

use crate::plugin::{Cmd, Ctx, Plugin};
use async_trait::async_trait;
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, InputReactions, Message};
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(AliasPlugin),
        Arc::new(BfPlugin),
        Arc::new(DebugPlugin),
        Arc::new(DigPlugin),
        Arc::new(ExecPlugin),
        Arc::new(HelpPlugin),
        Arc::new(KeepOnlinePlugin),
        Arc::new(LogLevelPlugin),
        Arc::new(PingPlugin),
        Arc::new(PrefixPlugin),
        Arc::new(RePlugin),
        Arc::new(ReloadPlugin),
        Arc::new(SendLogPlugin),
        Arc::new(UpdatePlugin),
        Arc::new(WatchdogPlugin),
        Arc::new(MemoryPlugin),
    ]
}

// ---------------------------------------------------------------- helpers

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

/// 极简 HTML -> (纯文本, entities)：支持 b/strong/i/em/u/s/strike/code/pre/
/// blockquote(expandable)/a href/br。grammers html feature 未开启，故自备。
fn html_parse(html: &str) -> (String, Vec<tl::enums::MessageEntity>) {
    let mut text = String::new();
    let mut entities: Vec<tl::enums::MessageEntity> = Vec::new();
    // (tag, utf16 offset, href)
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
                            let v = v.split(['"', '\'', ' ']).next().unwrap_or("");
                            unesc(v)
                        })
                    } else { None };
                    let expandable = name == "blockquote" && body.contains("expandable");
                    stack.push((if expandable { "blockquote-expandable".into() } else { name },
                                utf16_len(&text), href));
                } else {
                    let want = if name == "blockquote" { vec!["blockquote", "blockquote-expandable"] } else { vec![name.as_str()] };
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
        // 文本段：到下一个 '<'（按 char 边界，避免多字节首字切片 panic）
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
fn html_msg_no_preview(html: &str) -> InputMessage {
    let (text, entities) = html_parse(html);
    InputMessage::new().text(text).fmt_entities(entities).link_preview(false)
}

async fn edit_html(msg: &Message, html: &str) -> anyhow::Result<()> {
    // 命令消息为自己发出时可编辑；编辑失败降级回复（原版多为 edit，转发命令不可编辑）
    if msg.edit(html_msg(html)).await.is_err() {
        msg.reply(html_msg(html)).await?;
    }
    Ok(())
}
async fn edit_text(msg: &Message, text: &str) -> anyhow::Result<()> {
    if msg.edit(text.to_string()).await.is_err() {
        msg.reply(text.to_string()).await?;
    }
    Ok(())
}
async fn edit_html_no_preview(msg: &Message, html: &str) -> anyhow::Result<()> {
    if msg.edit(html_msg_no_preview(html)).await.is_err() {
        msg.reply(html_msg_no_preview(html)).await?;
    }
    Ok(())
}

/// 前缀列表：env MUSEGRAM_PREFIX 优先，其次 root/.env（空格或逗号分隔）
fn prefixes(root: &Path) -> Vec<String> {
    let parse = |v: &str| -> Vec<String> {
        v.trim().trim_matches('"').split(|c: char| c == ',' || c.is_whitespace())
            .map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    };
    if let Ok(v) = std::env::var("MUSEGRAM_PREFIX") {
        let p = parse(&v);
        if !p.is_empty() { return p; }
    }
    if let Ok(env) = std::fs::read_to_string(root.join(".env")) {
        for line in env.lines() {
            if let Some(v) = line.trim().strip_prefix("MUSEGRAM_PREFIX=") {
                let p = parse(v);
                if !p.is_empty() { return p; }
            }
        }
    }
    vec![".".to_string()]
}
fn main_prefix(root: &Path) -> String { prefixes(root).into_iter().next().unwrap_or_else(|| ".".into()) }

fn marked_id(id: PeerId) -> i64 { id.bot_api_dialog_id().unwrap_or_else(|| id.bare_id_unchecked()) }
fn kind_str(id: PeerId) -> &'static str {
    match id.kind() { PeerKind::User => "user", PeerKind::Chat => "chat", PeerKind::Channel => "channel" }
}

/// 数字目标（marked id / 100 开头频道裸 id）-> ambient PeerRef
fn peer_ref_from_marked(n: i64) -> Option<PeerRef> {
    if let Some(id) = PeerId::from_bot_api_dialog_id(n) {
        return Some(id.to_ambient_ref());
    }
    // 100xxxxxxxxx 形式（bf parseTargetIds 已补负号，这里兜底）
    let s = n.to_string();
    if n > 0 && s.starts_with("100") && s.len() > 3 {
        if let Ok(bare) = s[3..].parse::<i64>() {
            return PeerId::channel(bare).map(|id| id.to_ambient_ref());
        }
    }
    None
}
fn self_ref() -> PeerRef { PeerId::self_user().to_ambient_ref() }

/// 目标字符串 me/@用户名/数字 -> PeerRef（用户名走 resolve_username）
async fn resolve_target(ctx: &Ctx, target: &str) -> anyhow::Result<PeerRef> {
    let t = target.trim();
    if t == "me" || t.eq_ignore_ascii_case("self") { return Ok(self_ref()); }
    if let Ok(n) = t.parse::<i64>() {
        if n == ctx.me_id { return Ok(self_ref()); }
        return peer_ref_from_marked(n).ok_or_else(|| anyhow::anyhow!("无效的对话 ID: {t}"));
    }
    let name = t.trim_start_matches('@');
    match ctx.client.resolve_username(name).await? {
        Some(peer) => peer.to_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?.ok_or_else(|| anyhow::anyhow!("无法获取 @{name} 的 peer ref")),
        None => Err(anyhow::anyhow!("无法解析目标: {t}")),
    }
}

async fn send_file_to(ctx: &Ctx, peer: PeerRef, path: &Path, caption_html: &str) -> anyhow::Result<Message> {
    let uploaded = ctx.client.upload_file(path).await?;
    let (text, entities) = html_parse(caption_html);
    Ok(ctx.client.send_message(peer, InputMessage::new().text(text).fmt_entities(entities).document(uploaded)).await?)
}

fn fmt_cn_time(ts_s: i64) -> String {
    // Asia/Shanghai = UTC+8（无夏令时）
    chrono::DateTime::from_timestamp(ts_s + 8 * 3600, 0)
        .map(|d| d.format("%Y/%m/%d %H:%M:%S").to_string())
        .unwrap_or_default()
}
fn fmt_local_time(ts_s: i64) -> String { fmt_cn_time(ts_s) }

async fn run_cmd(prog: &str, args: &[&str], cwd: Option<&Path>, timeout: Duration)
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

macro_rules! plugin_struct {
    ($name:ident, $pname:literal, $desc:literal, $cmds:expr, $handler:ident) => {
        struct $name;
        #[async_trait]
        impl Plugin for $name {
            fn name(&self) -> &'static str { $pname }
            fn desc(&self) -> &'static str { $desc }
            fn commands(&self) -> &'static [&'static str] { $cmds }
            fn builtin(&self) -> bool { true }
            async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
                $handler(ctx, cmd).await
            }
        }
    };
    ($name:ident, $pname:literal, $desc:literal, $cmds:expr, $handler:ident, start = $start:ident) => {
        struct $name;
        #[async_trait]
        impl Plugin for $name {
            fn name(&self) -> &'static str { $pname }
            fn desc(&self) -> &'static str { $desc }
            fn commands(&self) -> &'static [&'static str] { $cmds }
            fn builtin(&self) -> bool { true }
            async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
                $handler(ctx, cmd).await
            }
            async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> { $start(ctx).await }
        }
    };
}

/// 本组命令 -> 说明（help 详情用；其余插件由各自组提供，核心无注册表接口）
const CORE_HELP: &[(&str, &str)] = &[
    ("alias", "插件命令重命名：alias set/del/ls"),
    ("bf", "备份：bf [all/set/to/del]，hf 回复备份文件恢复"),
    ("debug", "调试：id/entity/msg/echo"),
    ("id", "综合详情：用户/群组/频道信息"), ("entity", "原始 entity 信息"),
    ("msg", "被回复消息本身的信息"), ("echo", "原样重发被回复消息"),
    ("dig", "DNS 查询：dig <域名> [类型/@服务器/+选项]"),
    ("exec", "在服务器上执行命令（不经 shell）"),
    ("help", "查看帮助信息和可用命令列表"), ("h", "同 help（隐藏别名）"),
    ("keep_online", "保活心跳状态（temp/keep_online/keep_online.txt）"),
    ("loglevel", "日志等级：loglevel [debug/info/warning/error/silent]"),
    ("ping", "网络延迟测试：ping [all/dc1-dc5/IP/域名]"),
    ("prefix", "前缀管理：prefix [set/add/del/help]"),
    ("re", "复读被回复消息：re [消息数 N] [复读次数 M]"),
    ("restart", "重启进程（systemd 拉起，状态消息跨重启续编）"),
    ("sendlog", "发送日志：sendlog [set <目标>/clean]"), ("log", "同 sendlog（隐藏别名）"),
    ("update", "更新：update [-f/ver/auto/autofix]"),
    ("watchdog", "掉线看门狗：watchdog [on/off/email/ntfy/heartbeat/test]"),
    ("memory", "内存守护与系统状态：memory [health/protect/on/off/set/...]"),
    ("status", "系统运行状态"), ("sysinfo", "sysinfo 格式系统信息"),
    ("hf", "回复 .tar.gz 备份文件恢复"),
];

/// 已知命令全集（inventory 86 插件主命令 + 本组子命令），alias 校验/help 总览用。
/// 核心无注册表接口，无法动态枚举实际加载插件，此表为静态近似。
const KNOWN_COMMANDS: &[&str] = &[
    "alias","bf","hf","collectbot","collectscan","debug","id","entity","msg","echo","dig","exec",
    "help","h","keep_online","kitt","leech","loglevel","memory","status","sysinfo","panel","ping",
    "prefix","re","restart","sendlog","log","sudo","sure","switch","theme","tpm","update","watchdog",
    "aban","ban","sb","acron","admin_board","aff","annualreport","atadmins","atall","audio_to_voice",
    "autodel","autodelcmd","autorepeat","bin","checkin","clean","clean_member","clear_sticker","cs",
    "convert","copy_sticker_set","css","da","dc","diss","dme","eat","eatgif","encode","b64encode",
    "b64decode","urlencode","urldecode","fbi","getstickers","gif","git","gitlogin","gitrepos","gitrepo",
    "gitprs","gitpr","gitmerge","gitmergeall","gitissues","gitissue","gitreleases","gitcommits",
    "gitbranches","gittags","gitactions","gitstar","gitunstar","gitfork","gitcheck","gitsearch",
    "gitnotif","gitclose","gitreopen","gitgists","goodnight","gn","google","g","gt","his","ids",
    "keyword","listusernames","lottery","manage_admin","mode","music","music_bot","mbs","mbkg","mbkw",
    "mbqq","mbne","mbvk","mbym","netease","name","acn","openlist","oxost","parsehub","pic_to_sticker",
    "pts","pmcaptcha","qr","rate","sendat","shift","soutu","speedtest","st","ssh","sticker",
    "sticker_to_pic","sub","sunremove","trace","warp","weather",
];
fn is_known_command(c: &str) -> bool { KNOWN_COMMANDS.contains(&c) }

// ---------------------------------------------------------------- alias
// 原版 AliasDB 为 SQLite assets/alias/alias.db（表 aliases(original=别名, final=原命令)）。
// Rust 侧无 sqlite 依赖，改存 Store: assets/alias/alias.json
// {"aliases":[{"original":别名,"final":原命令}]}；旧 .db 不自动迁移。
// 核心分发未接 alias 表，设置后需核心接入才生效（本文件无法改 main.rs）。

fn alias_list(ctx: &Ctx) -> Vec<(String, String)> {
    let v = ctx.store.get("assets/alias/alias.json");
    v.get("aliases").and_then(|a| a.as_array()).map(|arr| {
        arr.iter().filter_map(|r| {
            Some((r.get("original")?.as_str()?.to_string(), r.get("final")?.as_str()?.to_string()))
        }).collect()
    }).unwrap_or_default()
}
fn alias_save(ctx: &Ctx, list: &[(String, String)]) -> anyhow::Result<()> {
    let arr: Vec<Value> = list.iter().map(|(o, f)| json!({"original": o, "final": f})).collect();
    ctx.store.set("assets/alias/alias.json", json!({"aliases": arr}))
}

plugin_struct!(AliasPlugin, "alias", "插件命令重命名", &["alias"], alias_cmd);
async fn alias_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let p = main_prefix(&ctx.root);
    let help = format!(
        "插件命令重命名\n<code>{p}alias set a b</code> - 使用别名 <code>a</code> 执行原命令 <code>b</code>（同一原命令只保留一个别名，新设置覆盖旧别名）\n<code>{p}alias del a</code> - 删除别名 <code>a</code>\n<code>{p}alias ls</code> - 查看所有别名\n<code>{p}alias</code> - 显示本帮助\n别名与原命令均可多词：切分优先匹配已注册原命令，未匹配时按首词别名、次词原命令切分，保存前回显切分结果。");
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    if args.is_empty() { return edit_html(cmd.msg, &help).await; }
    match args[0] {
        "set" => {
            let tokens = &args[1..];
            if tokens.len() < 2 {
                return edit_text(cmd.msg, &format!("参数不足，用法：{p}alias set [别名...] [原命令...]")).await;
            }
            let mut split = -1isize;
            for i in 1..tokens.len() {
                if is_known_command(tokens[i]) { split = i as isize; break; }
            }
            let (alias_tokens, original_tokens): (&[&str], &[&str]) = if split > 0 {
                (&tokens[..split as usize], &tokens[split as usize..])
            } else {
                (&tokens[..1], &tokens[1..2])
            };
            let final_name = alias_tokens.join(" ");
            let original = original_tokens.join(" ");
            if final_name.is_empty() || original.is_empty() {
                return edit_text(cmd.msg, &format!("参数不足，用法：{p}alias set [别名...] [原命令...]")).await;
            }
            let original_cmd = original.split_whitespace().next().unwrap_or("");
            let list = alias_list(ctx);
            if list.iter().any(|(o, _)| o == original_cmd) {
                return edit_text(cmd.msg, "不应该对重定向的命令再次重定向").await;
            }
            if !is_known_command(original_cmd) {
                return edit_text(cmd.msg, &format!(
                    "没找到原始命令 {original_cmd}，不保存该重定向（切分结果：别名「{final_name}」→ 原命令「{original}」）")).await;
            }
            // 同一原命令只保留一个别名；同名别名覆盖
            let mut list: Vec<(String, String)> = list.into_iter()
                .filter(|(o, f)| f != &original && o != &final_name).collect();
            list.push((final_name.clone(), original.clone()));
            alias_save(ctx, &list)?;
            edit_text(cmd.msg, &format!("插件命令重命名成功，{final_name} -> {original}")).await
        }
        "del" => {
            let alias = args[1..].join(" ");
            if alias.is_empty() {
                return edit_text(cmd.msg, &format!("参数不足，用法：{p}alias del [别名...]")).await;
            }
            let list = alias_list(ctx);
            let kept: Vec<_> = list.iter().filter(|(o, _)| o != &alias).cloned().collect();
            if kept.len() != list.len() {
                alias_save(ctx, &kept)?;
                edit_text(cmd.msg, &format!("删除 {alias} 重命名成功")).await
            } else {
                edit_text(cmd.msg, &format!("删除 {alias} 重命名失败，请检查命令是否存在")).await
            }
        }
        "ls" => {
            let list = alias_list(ctx);
            if list.is_empty() { return edit_text(cmd.msg, "当前没有任何别名配置").await; }
            let text = list.iter().map(|(o, f)| format!("{o} -> {f}")).collect::<Vec<_>>().join("\n");
            edit_text(cmd.msg, &format!("重命名列表：\n{text}")).await
        }
        sub => edit_html(cmd.msg, &format!("未知子命令: {}\n\n{}", esc(sub), help)).await,
    }
}

// ---------------------------------------------------------------- bf / hf
// 配置 assets/bf/bf_config.json {target_chat_ids:[...]}（Store .jsonl 兼容）。
// 面板 adapter 无 trait 接口，未实现。

fn bf_targets(ctx: &Ctx) -> Vec<String> {
    ctx.store.get("assets/bf/bf_config.json").get("target_chat_ids")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}
fn bf_set_targets(ctx: &Ctx, targets: &[String]) -> anyhow::Result<()> {
    ctx.store.update("assets/bf/bf_config.json", |v| {
        if !v.is_object() { *v = json!({}); }
        v["target_chat_ids"] = json!(targets);
    })?;
    Ok(())
}
fn parse_target_ids(raw: &[&str]) -> Vec<String> {
    raw.join(" ").replace(',', " ").split_whitespace()
        .filter(|id| {
            let s = id.strip_prefix('-').unwrap_or(id);
            !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
        })
        .map(|id| if id.starts_with("100") && id.len() > 3 { format!("-{id}") } else { id.to_string() })
        .collect()
}
fn backup_name() -> String {
    let ts = chrono::DateTime::from_timestamp(now_s(), 0)
        .map(|d| d.format("%Y%m%d_%H%M%S").to_string()).unwrap_or_default();
    format!("musegram_backup_{}_{:08x}.tar.gz", ts, rand::random::<u32>())
}
const CONFIG_EXTS: &[&str] = &["json","jsonl","db","sqlite","sqlite3","key","txt","pub","yaml","yml","toml","ini"];
fn copy_recursive(src: &Path, dest: &Path, config_only: bool) -> anyhow::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() { continue; }
        let (s, d) = (entry.path(), dest.join(entry.file_name()));
        if ft.is_dir() {
            copy_recursive(&s, &d, config_only)?;
        } else if !config_only {
            std::fs::copy(&s, &d)?;
        } else {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let ext = s.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if CONFIG_EXTS.contains(&ext.as_str()) && !name.contains(".bak") && !name.starts_with("cache.") {
                std::fs::copy(&s, &d)?;
            }
        }
    }
    Ok(())
}

plugin_struct!(BfPlugin, "bf", "备份与恢复", &["bf", "hf"], bf_cmd);
async fn bf_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let p = main_prefix(&ctx.root);
    let help = format!(
        "<code>{p}bf</code> - 标准备份（plugins + 插件配置）\n<code>{p}bf all</code> - 全量备份（整个程序目录，排除 node_modules/.git/session/temp/logs）\n<code>{p}bf set 对话ID</code> - 添加备份发送目标（持久）\n<code>{p}bf to 对话ID</code> - 仅本次备份发送到目标对话\n<code>{p}bf del 对话ID</code> - 删除一个备份发送目标\n<code>{p}bf del all</code> - 清空全部备份发送目标（注意与 <code>bf all</code> 全量备份不同）\n<code>{p}hf</code> - 回复 .tar.gz 备份文件消息后发送，恢复备份并自动重载插件\n<code>{p}hf help</code> - 查看恢复说明\n未知参数只显示本帮助，不执行备份。无发送目标时备份发到收藏夹。");
    if cmd.name == "hf" { return hf_cmd(ctx, cmd).await; }
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    let sub = args.first().copied().unwrap_or("");
    match sub {
        "set" => {
            if args.len() < 2 { return edit_html(cmd.msg, &help).await; }
            let valid = parse_target_ids(&args[1..]);
            if valid.is_empty() { return edit_html(cmd.msg, "❌ 无效的聊天ID").await; }
            let mut targets = bf_targets(ctx);
            for v in valid { if !targets.contains(&v) { targets.push(v); } }
            bf_set_targets(ctx, &targets)?;
            return edit_html(cmd.msg, &format!("✅ 目标已更新: {}",
                if targets.is_empty() { "无".into() } else { targets.join(", ") })).await;
        }
        "del" => {
            if args.len() < 2 { return edit_html(cmd.msg, &help).await; }
            let target = args[1];
            let remaining: Vec<String> = if target == "all" { vec![] }
                else { bf_targets(ctx).into_iter().filter(|t| t != target).collect() };
            bf_set_targets(ctx, &remaining)?;
            return edit_html(cmd.msg, &if target == "all" { "✅ 已清空所有目标".to_string() }
                else { format!("✅ 已删除 {target}\n当前目标: {}",
                    if remaining.is_empty() { "无".into() } else { remaining.join(", ") }) }).await;
        }
        _ => {}
    }
    let mut one_time: Option<Vec<String>> = None;
    if sub == "to" {
        if args.len() < 2 { return edit_html(cmd.msg, &help).await; }
        let ids = parse_target_ids(&args[1..]);
        if ids.is_empty() { return edit_html(cmd.msg, "❌ 无效的聊天ID").await; }
        one_time = Some(ids);
    }
    if !sub.is_empty() && sub != "all" && sub != "to" { return edit_html(cmd.msg, &help).await; }
    if sub == "all" && args.len() > 1 { return edit_html(cmd.msg, &help).await; }

    let all = sub == "all";
    let backup_path = std::env::temp_dir().join(backup_name());
    let result: anyhow::Result<String> = async {
        edit_html(cmd.msg, "🔄 正在创建备份...").await?;
        if all {
            let parent = ctx.root.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("/"));
            let dir_name = ctx.root.file_name().map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| ".".into());
            // 原版排除 node_modules/.git/my_session/temp/logs；Rust session 为 musegram.session*，等价排除
            let (code, _, err) = run_cmd("tar", &[
                "-czf", &backup_path.to_string_lossy(), "-C", &parent.to_string_lossy(),
                "--exclude=node_modules", "--exclude=.git", "--exclude=my_session",
                "--exclude=musegram.session", "--exclude=musegram.session-journal",
                "--exclude=temp", "--exclude=logs", &dir_name,
            ], None, Duration::from_secs(1800)).await?;
            if code != 0 { anyhow::bail!("tar exited with code {code}: {err}"); }
        } else {
            let dirs: Vec<PathBuf> = ["plugins", "assets"].iter()
                .map(|d| ctx.root.join(d)).filter(|d| d.exists()).collect();
            if dirs.is_empty() { anyhow::bail!("没有找到可备份的目录"); }
            let tmp = std::env::temp_dir().join(format!("backup_{:016x}", rand::random::<u64>()));
            let staging = tmp.join("musegram_backup");
            let r: anyhow::Result<()> = (|| {
                for dir in &dirs {
                    let base = dir.file_name().unwrap().to_string_lossy().to_string();
                    copy_recursive(dir, &staging.join(&base), base == "assets")?;
                }
                Ok(())
            })();
            if let Err(e) = r { let _ = std::fs::remove_dir_all(&tmp); return Err(e); }
            let tar_r = run_cmd("tar", &["-czf", &backup_path.to_string_lossy(),
                "-C", &tmp.to_string_lossy(), "musegram_backup"], None, Duration::from_secs(1800)).await;
            let _ = std::fs::remove_dir_all(&tmp);
            let (code, _, err) = tar_r?;
            if code != 0 { anyhow::bail!("tar exited with code {code}: {err}"); }
        }
        edit_html(cmd.msg, "📤 正在上传备份...").await?;
        let size = std::fs::metadata(&backup_path)?.len();
        let caption = format!("📦 <b>Musegram {}</b>\n\n🕐 <b>时间</b>: {}\n📊 <b>大小</b>: {:.2} MB\n📋 <b>内容</b>: {}",
            if all { "全量备份" } else { "标准备份" }, fmt_cn_time(now_s()),
            size as f64 / 1048576.0,
            if all { "程序目录（排除node_modules等）" } else { "plugins + 插件配置" });
        let saved = bf_targets(ctx);
        let destinations: Vec<String> = match &one_time {
            Some(t) if !t.is_empty() => t.clone(),
            _ if !saved.is_empty() => saved,
            _ => vec!["me".into()],
        };
        let mut displays = Vec::new();
        for dest in &destinations {
            displays.push(dest.clone());
            let peer = resolve_target(ctx, dest).await;
            let sent = match peer {
                Ok(peer) => send_file_to(ctx, peer, &backup_path, &caption).await,
                Err(e) => Err(e),
            };
            if let Err(e) = sent {
                tracing::warn!("bf 发送到 {dest} 失败: {e}");
                if dest != "me" {
                    let _ = send_file_to(ctx, self_ref(), &backup_path,
                        &format!("⚠️ 发送到 {} 失败\n\n{}", esc(dest), caption)).await;
                }
            }
        }
        Ok(format!("✅ <b>{}完成</b>\n\n🎯 <b>发送到</b>: {}\n📦 <b>内容</b>: {}\n💾 <b>大小</b>: {:.2} MB",
            if all { "全量备份" } else { "备份" }, displays.join(", "),
            if all { "程序目录（排除node_modules等）" } else { "plugins + 插件配置" },
            size as f64 / 1048576.0))
    }.await;
    let _ = std::fs::remove_file(&backup_path);
    match result {
        Ok(text) => edit_html(cmd.msg, &text).await,
        Err(e) => edit_html(cmd.msg, &format!("❌ 备份失败: {}", esc(&e.to_string()))).await,
    }
}

async fn hf_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    if args.first().copied() == Some("help") {
        return edit_html(cmd.msg,
            "🔄 <b>Musegram 恢复系统</b>\n\n📁 回复备份文件消息，发送 <code>hf</code> 恢复\n📦 支持格式: .tar.gz 备份文件\n🔄 恢复后会自动重载插件").await;
    }
    let Some(reply) = cmd.msg.get_reply().await? else {
        return edit_html(cmd.msg, "❌ 请回复一个备份文件消息后使用 <code>hf</code>").await;
    };
    let file_name = match reply.media() {
        Some(Media::Document(doc)) => doc.name().map(|s| s.to_string()),
        _ => None,
    };
    if !file_name.as_deref().map(|n| n.ends_with(".tar.gz")).unwrap_or(false) {
        return edit_html(cmd.msg, "❌ 回复的消息不是有效的备份文件").await;
    }
    let result: anyhow::Result<()> = async {
        edit_html(cmd.msg, "📥 正在下载备份...").await?;
        let temp_path = std::env::temp_dir().join(format!("restore_{}.tar.gz", now_ms()));
        if !reply.download_media(&temp_path).await? { anyhow::bail!("下载失败"); }
        edit_html(cmd.msg, "📦 正在解压备份...").await?;
        // 校验条目：只允许 musegram_backup/ 下普通文件/目录，拒绝链接/特殊文件/穿越
        let (_, listing, _) = run_cmd("tar", &["-tzf", &temp_path.to_string_lossy()], None, Duration::from_secs(300)).await?;
        let entries: Vec<&str> = listing.lines().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if entries.is_empty() || entries.len() > 20000 { anyhow::bail!("备份条目数异常"); }
        for e in &entries {
            let norm = e.trim_end_matches('/');
            if norm != "musegram_backup" && !norm.starts_with("musegram_backup/") {
                anyhow::bail!("备份含非法路径: {e}");
            }
            if e.starts_with('/') || e.split('/').any(|seg| seg == "..") {
                anyhow::bail!("备份含非法路径: {e}");
            }
        }
        let (_, verbose, _) = run_cmd("tar", &["-tvzf", &temp_path.to_string_lossy()], None, Duration::from_secs(300)).await?;
        for line in verbose.lines().filter(|l| !l.is_empty()) {
            let c = line.chars().next().unwrap_or(' ');
            if c != '-' && c != 'd' { anyhow::bail!("备份含链接/特殊文件，已拒绝"); }
        }
        let extract_dir = std::env::temp_dir().join(format!("extract_{}", now_ms()));
        std::fs::create_dir_all(&extract_dir)?;
        let (code, _, err) = run_cmd("tar", &["-xzf", &temp_path.to_string_lossy(),
            "-C", &extract_dir.to_string_lossy(), "--no-same-owner", "--no-same-permissions"],
            None, Duration::from_secs(1800)).await?;
        if code != 0 { anyhow::bail!("tar exited with code {code}: {err}"); }
        edit_html(cmd.msg, "🔄 正在恢复备份...").await?;
        let backup_root = extract_dir.join("musegram_backup");
        if !backup_root.exists() { anyhow::bail!("无效的备份文件格式"); }
        let ts = chrono::DateTime::from_timestamp(now_s(), 0)
            .map(|d| d.format("%Y-%m-%dT%H-%M-%S").to_string()).unwrap_or_default();
        let current_backup = ctx.root.join(format!("_restore_backup_{ts}"));
        std::fs::create_dir_all(&current_backup)?;
        for dir in ["plugins", "assets"] {
            let current = ctx.root.join(dir);
            if current.exists() {
                copy_recursive(&current, &current_backup.join(dir), false)?;
                if dir != "assets" { std::fs::remove_dir_all(&current)?; }
            }
            let src = backup_root.join(dir);
            if src.exists() { copy_recursive(&src, &current, false)?; }
        }
        let _ = std::fs::remove_file(&temp_path);
        let _ = std::fs::remove_dir_all(&extract_dir);
        Ok(())
    }.await;
    match result {
        // 核心无插件重载接口：原版重载失败时同样提示重启
        Ok(()) => edit_html(cmd.msg, "✅ 恢复完成，请重启程序（Rust 核心暂无插件热重载接口）").await,
        Err(e) => edit_html(cmd.msg, &format!("❌ 恢复失败: {}", esc(&e.to_string()))).await,
    }
}

// ---------------------------------------------------------------- debug
fn peer_info_text(title: &str, peer: &Peer) -> String {
    let id = peer.id();
    let mut s = format!("<b>{}</b>\n", esc(title));
    if let Some(name) = peer.name() { s += &format!("· Name: {}\n", esc(name)); }
    s += &format!("· Type: {}\n· ID: <code>{}</code>\n", kind_str(id), marked_id(id));
    s
}
fn peer_id_text(title: &str, id: PeerId, name: Option<&str>) -> String {
    let mut s = format!("<b>{}</b>\n", esc(title));
    if let Some(n) = name { s += &format!("· Name: {}\n", esc(n)); }
    s += &format!("· Type: {}\n· ID: <code>{}</code>\n", kind_str(id), marked_id(id));
    s
}
fn message_info_text(msg: &Message) -> String {
    let mut s = format!("<b>MESSAGE</b>\n");
    if let Some(r) = msg.reply_to_message_id() { s += &format!("· Reply to: <code>{r}</code>\n"); }
    s += &format!("· ID: <code>{}</code>\n", msg.id());
    s += &format!("· Sender: <code>{}</code>\n",
        msg.sender_id().map(|i| marked_id(i).to_string()).unwrap_or_else(|| "N/A".into()));
    s += &format!("· Chat: <code>{}</code>\n", marked_id(msg.peer_id()));
    s += &format!("· Time: {}\n", fmt_local_time(msg.date().as_second()));
    if let Some(fwd) = msg.forward_header() {
        s += &format!("\n<b>FORWARD INFO</b>\n<code>{}</code>\n", esc(&format!("{fwd:?}")));
    }
    s
}

plugin_struct!(DebugPlugin, "debug", "调试信息查询", &["id", "entity", "msg", "echo"], debug_cmd);
async fn debug_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    match cmd.name {
        "id" => debug_id(ctx, cmd).await,
        "entity" => debug_entity(ctx, cmd).await,
        "msg" => debug_msg(ctx, cmd).await,
        "echo" => debug_echo(ctx, cmd).await,
        _ => Ok(()),
    }
}

async fn debug_id(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let arg = cmd.args.trim();
    let mut info = String::new();
    if !arg.is_empty() {
        if arg.contains("t.me/") {
            // 消息链接 t.me/<user>/<id>、t.me/c/<id>/<msg>；实体链接 t.me/<user>
            let path = arg.split("t.me/").nth(1).unwrap_or("").trim_end_matches('/');
            let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            let parsed: Option<(PeerRef, Option<i32>, String)> = if segs.len() >= 3 && segs[0] == "c" {
                segs[1].parse::<i64>().ok().and_then(|cid| PeerId::channel(cid))
                    .map(|id| (id.to_ambient_ref(), segs[2].parse().ok(), format!("-100{}", segs[1])))
            } else if segs.len() >= 2 && segs[1].chars().all(|c| c.is_ascii_digit()) {
                match ctx.client.resolve_username(segs[0]).await? {
                    Some(peer) => match peer.to_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))? {
                        Some(r) => Some((r, segs[1].parse().ok(), format!("@{}", segs[0]))),
                        None => None,
                    },
                    None => None,
                }
            } else if segs.len() == 1 {
                if segs[0].starts_with("joinchat") {
                    return edit_text(cmd.msg, "❌ 暂不支持 joinchat 链接解析").await;
                }
                match ctx.client.resolve_username(segs[0].trim_start_matches('@')).await? {
                    Some(peer) => {
                        info = format!("🔗 解析实体链接成功 - @{}\n\n{}", segs[0], peer_info_text("ENTITY", &peer));
                        return edit_html(cmd.msg, &info).await;
                    }
                    None => None,
                }
            } else { None };
            match parsed {
                Some((peer, Some(mid), chat)) => {
                    let msgs = ctx.client.get_messages_by_id(peer, &[mid]).await?;
                    match msgs.into_iter().next().flatten() {
                        Some(m) => {
                            info += &format!("🔗 解析消息链接成功 - Chat: {}, Message: {}\n\n", esc(&chat), mid);
                            if let Some(sid) = m.sender_id() {
                                info += &peer_id_text("LINK MESSAGE SENDER", sid,
                                    m.sender().and_then(|p| p.name()));
                                info += "\n";
                            }
                            info += &message_info_text(&m);
                            info += "\n";
                            info += &peer_id_text("CHAT", m.peer_id(), m.peer().and_then(|p| p.name()));
                        }
                        None => info = "❌ 无法解析链接或用户名".into(),
                    }
                }
                _ => info = "❌ 无法解析链接或用户名".into(),
            }
        } else if arg.parse::<i64>().is_ok() {
            // 群组/频道/用户 ID 解析（原版 parseGroupId）
            let n: i64 = arg.parse().unwrap();
            info += &format!("🆔 <b>群组ID解析结果</b>\n\n· 输入ID: <code>{n}</code>\n");
            let resolved = match peer_ref_from_marked(n) {
                Some(r) => ctx.client.resolve_peer(r).await.ok(),
                None => None,
            };
            match resolved {
                Some(peer) => {
                    info += "· 状态: ✅ 群组信息获取成功\n\n<b>📋 群组信息</b>\n";
                    info += &peer_info_text("ENTITY", &peer);
                    let bare = peer.id().bare_id_unchecked();
                    if peer.id().kind() == PeerKind::Channel {
                        info += &format!("· 私有链接: https://t.me/c/{bare}/1\n");
                    }
                }
                None => {
                    info += "· 状态: ❌ 无法访问此群组\n\n<b>📋 ID格式分析</b>\n";
                    if arg.starts_with("-100") {
                        let numeric = &arg[4..];
                        info += &format!("· 类型: 超级群组/频道ID\n· 数字ID: {numeric}\n· 私有链接: https://t.me/c/{numeric}/1\n");
                    } else if arg.starts_with('-') {
                        info += "· 类型: 普通群组ID\n";
                    } else {
                        info += "· 类型: 用户ID或其他\n";
                    }
                }
            }
            info += "\n<b>🔗 可用链接格式</b>\n";
            if arg.starts_with("-100") {
                info += &format!("· 私有链接: https://t.me/c/{}/1\n· 邀请链接: 需要管理员权限生成\n", &arg[4..]);
            }
        } else {
            let name = arg.trim_start_matches('@');
            match ctx.client.resolve_username(name).await {
                Ok(Some(peer)) => {
                    info = format!("🔗 解析用户名成功 - @{}\n\n{}", esc(name), peer_info_text("ENTITY", &peer));
                }
                Ok(None) => info = format!("❌ 解析用户名失败: @{name} 不存在"),
                Err(e) => info = format!("❌ 解析用户名失败: {e}"),
            }
        }
        return edit_html(cmd.msg, &info).await;
    }
    // 无参数：回复消息查发送者；否则自己 + 当前对话
    let reply = cmd.msg.get_reply().await?;
    if let Some(r) = &reply {
        if let Some(sid) = r.sender_id() {
            info += &peer_id_text("REPLIED USER", sid, r.sender().and_then(|p| p.name()));
            info += "\n";
        }
    }
    info += &message_info_text(cmd.msg);
    info += "\n";
    if reply.is_none() {
        match ctx.client.get_me().await {
            Ok(me) => {
                info += &format!("<b>SELF</b>\n· Name: {}\n· ID: <code>{}</code>\n",
                    esc(me.first_name().unwrap_or_default()), me.id().bare_id_unchecked());
                info += "\n";
            }
            Err(e) => info += &format!("<b>SELF</b>\nError: {e}\n\n"),
        }
    }
    info += &peer_id_text("CHAT", cmd.msg.peer_id(), cmd.msg.peer().and_then(|p| p.name()));
    edit_html(cmd.msg, &info).await
}

async fn send_long_json(ctx: &Ctx, cmd: &Cmd<'_>, txt: &str, filename: &str) -> anyhow::Result<()> {
    if utf16_len(txt) <= 3900 {
        return edit_html(cmd.msg, &format!("<blockquote expandable>{}</blockquote>", esc(txt))).await;
    }
    let dir = ctx.root.join("temp/exit");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(filename);
    std::fs::write(&path, txt)?;
    let peer = cmd.msg.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?.ok_or_else(|| anyhow::anyhow!("无法获取当前对话 peer ref"))?;
    let r = send_file_to(ctx, peer, &path, "").await;
    let _ = std::fs::remove_file(&path);
    r?;
    Ok(())
}

async fn debug_entity(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let input: String = cmd.args.split_whitespace().collect();
    let peer: Option<Peer> = if !input.is_empty() {
        if let Ok(n) = input.parse::<i64>() {
            match peer_ref_from_marked(n) {
                Some(r) => ctx.client.resolve_peer(r).await.ok(),
                None => None,
            }
        } else {
            ctx.client.resolve_username(input.trim_start_matches('@')).await?
        }
    } else if let Some(reply) = cmd.msg.get_reply().await? {
        match reply.sender() {
            Some(p) => Some(p.clone()),
            None => match reply.sender_id() {
                Some(sid) => ctx.client.resolve_peer(sid.to_ambient_ref()).await.ok(),
                None => None,
            },
        }
    } else {
        match cmd.msg.peer() {
            Some(p) => Some(p.clone()),
            None => ctx.client.resolve_peer(cmd.msg.peer_id().to_ambient_ref()).await.ok(),
        }
    };
    // grammers Peer 无 serde 导出：输出结构化字段（原版为 teleproto entity JSON）
    let (txt, id) = match &peer {
        Some(p) => (serde_json::to_string_pretty(&json!({
            "type": kind_str(p.id()), "id": marked_id(p.id()),
            "bare_id": p.id().bare_id_unchecked(), "name": p.name(),
        }))?, marked_id(p.id())),
        None => ("null".to_string(), 0),
    };
    tracing::info!("entity: {txt}");
    send_long_json(ctx, &cmd, &txt, &format!("entity_{id}.json")).await
}

async fn debug_msg(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let Some(reply) = cmd.msg.get_reply().await? else {
        return edit_text(cmd.msg, "请回复一条消息以获取详细信息。").await;
    };
    // raw TL Debug 输出（原版 teleproto Message JSON 的等价物）
    let txt = format!("{:#?}", reply.raw);
    tracing::info!("msg: {txt}");
    send_long_json(ctx, &cmd, &txt, &format!("msg_{}.json", reply.id())).await
}

async fn debug_echo(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let Some(reply) = cmd.msg.get_reply().await? else {
        return edit_text(cmd.msg, "请回复一条消息以尝试原样发出").await;
    };
    let peer = reply.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?
        .or(cmd.msg.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?)
        .ok_or_else(|| anyhow::anyhow!("无法获取对话 peer ref"))?;
    let mut input = InputMessage::new().text(reply.text().to_string());
    if let Some(entities) = reply.fmt_entities() {
        input = input.fmt_entities(entities.clone());
    }
    if let Some(media) = reply.media() {
        input = input.copy_media(&media);
    }
    if let Some(top) = reply.reply_to_message_id() {
        input = input.reply_to(Some(top));
    }
    ctx.client.send_message(peer, input).await?;
    // 原版 delete revoke:false；grammers delete 为双向删除
    let _ = cmd.msg.delete().await;
    Ok(())
}

// ---------------------------------------------------------------- dig
fn sanitize_dig_args(args: &[&str]) -> Option<Vec<String>> {
    for arg in args {
        if arg.chars().any(|c| ";&|`$(){}!#<>'\"\\".contains(c)) { return None; }
        if arg.contains("..") || arg.contains('/') { return None; }
        let lower = arg.to_lowercase();
        if (lower.starts_with("-f") || lower.starts_with("-k") || lower.starts_with("-y")
            || lower.starts_with("-b")) || *arg == "-t"
            || arg.eq_ignore_ascii_case("AXFR") || arg.eq_ignore_ascii_case("IXFR") {
            return None;
        }
    }
    Some(args.iter().map(|s| s.to_string()).collect())
}
const RECORD_TYPES: &[&str] = &["A","AAAA","MX","CNAME","TXT","NS","SOA","PTR","SRV","CAA"];
fn extract_domain(args: &[String]) -> Option<String> {
    args.iter().find(|a| !a.starts_with('+') && !a.starts_with('-') && !a.starts_with('@')
        && !a.contains('/') && !RECORD_TYPES.contains(&a.to_uppercase().as_str())).cloned()
}
fn is_ipv4(s: &str) -> bool { s.parse::<std::net::Ipv4Addr>().is_ok() }

async fn ip_location(ctx: &Ctx, ip: &str) -> String {
    let ua = "Musegram-DNS-Plugin";
    if let Ok(resp) = ctx.http.get(format!("https://api.ip.sb/geoip/{ip}"))
        .header("User-Agent", ua).timeout(Duration::from_secs(3)).send().await {
        if resp.status().is_success() {
            if let Ok(data) = resp.json::<Value>().await {
                let g = |k: &str| data.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let (country, region, city) = (g("country"), g("region"), g("city"));
                let asn = data.get("asn").map(|v| match v {
                    Value::String(s) => s.clone(), Value::Number(n) => n.to_string(), _ => String::new(),
                }).unwrap_or_default();
                let mut loc = String::new();
                for part in [&country, &region, &city] {
                    if !part.is_empty() && !loc.split('-').any(|x| x == part) {
                        if !loc.is_empty() { loc.push('-'); }
                        loc.push_str(part);
                    }
                }
                if !loc.is_empty() && !asn.is_empty() { return format!("{loc}-{asn}"); }
                if !loc.is_empty() { return loc; }
                if !asn.is_empty() { return asn; }
                return "未知".into();
            }
        }
    }
    if let Ok(resp) = ctx.http.get(format!("https://ipinfo.io/{ip}/json"))
        .header("User-Agent", ua).timeout(Duration::from_secs(3)).send().await {
        if resp.status().is_success() {
            if let Ok(data) = resp.json::<Value>().await {
                if data.get("bogon").and_then(|v| v.as_bool()).unwrap_or(false) { return String::new(); }
                let g = |k: &str| data.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let (city, region, country, org) = (g("city"), g("region"), g("country"), g("org"));
                let mut loc = String::new();
                for part in [&city, &region, &country] {
                    if !part.is_empty() && !loc.split(',').any(|x| x == part) {
                        if !loc.is_empty() { loc.push(','); }
                        loc.push_str(part);
                    }
                }
                let asn = org.split_whitespace().find(|w| w.starts_with("AS")
                    && w[2..].chars().all(|c| c.is_ascii_digit())).unwrap_or("").to_string();
                if !loc.is_empty() && !asn.is_empty() { return format!("{loc}-{asn}"); }
                if !loc.is_empty() { return loc; }
                if !asn.is_empty() { return asn; }
                if !org.is_empty() { return org; }
                return "未知".into();
            }
        }
    }
    String::new()
}

plugin_struct!(DigPlugin, "dig", "DNS 查询", &["dig"], dig_cmd);
async fn dig_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    if args.is_empty() {
        return edit_html(cmd.msg, "❌ 未提供任何参数").await;
    }
    edit_html(cmd.msg, "🔍 正在执行 DNS 查询...").await?;
    let result: anyhow::Result<String> = async {
        let mut dig_args = sanitize_dig_args(&args)
            .ok_or_else(|| anyhow::anyhow!("查询参数包含非法字符，只允许域名、记录类型和 dig 标志"))?;
        let simple = !dig_args.iter().any(|a| a.starts_with('+') || a.starts_with('-'));
        if simple { dig_args.push("+short".into()); }
        let refs: Vec<&str> = dig_args.iter().map(|s| s.as_str()).collect();
        let (code, stdout, stderr) = run_cmd("dig", &refs, None, Duration::from_secs(20)).await
            .map_err(|e| {
                if e.to_string().contains("No such file") || e.to_string().contains("not found") {
                    anyhow::anyhow!("系统未安装 dig 工具。请安装 bind-utils (Linux) 或 dnsutils (Ubuntu/Debian) 包。")
                } else { anyhow::anyhow!("DNS 查询失败: {e}") }
            })?;
        if code != 0 && stdout.trim().is_empty() && !stderr.trim().is_empty() {
            anyhow::bail!("dig 命令执行失败: {}", stderr.trim());
        }
        let output = stdout.trim().to_string();
        let short = dig_args.iter().any(|a| a == "+short");
        let domain = extract_domain(&dig_args);
        let mut text = "🔍 <b>DNS 解析</b>".to_string();
        if let Some(d) = &domain { text += &format!(" - <code>{}</code>", esc(d)); }
        if output.is_empty() {
            return Ok("❌ <b>解析失败</b>\n\n无记录或查询失败".to_string());
        }
        if short {
            let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
            if lines.is_empty() { text += "\n\n❌ 无记录"; return Ok(text); }
            text += "\n";
            for line in lines.iter().take(3) {
                let line = line.trim();
                if is_ipv4(line) {
                    let loc = ip_location(ctx, line).await;
                    text += &format!("\n\n📍 <code>{}</code>", esc(line));
                    if !loc.is_empty() { text += &format!("\n   <i>{}</i>", esc(&loc)); }
                } else {
                    text += &format!("\n\n🔗 <code>{}</code>", esc(line));
                }
            }
            if lines.len() > 3 {
                text += &format!("\n\n<i>... 还有 {} 个结果未显示</i>", lines.len() - 3);
            }
            return Ok(text);
        }
        // 详细输出：ANSWER SECTION 前 3 条
        let mut answer: Vec<String> = Vec::new();
        let mut in_answer = false;
        for line in output.lines() {
            if line.contains(";; ANSWER SECTION:") { in_answer = true; continue; }
            if in_answer {
                if line.starts_with(";;") || line.trim().is_empty() { break; }
                if !line.trim().is_empty() && !line.starts_with(';') { answer.push(line.trim().to_string()); }
            }
        }
        if answer.is_empty() {
            answer = output.lines().map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && !l.starts_with(";;") && !l.starts_with(';')
                    && (l.contains('\t') || l.split_whitespace().count() >= 4)).collect();
        }
        text += "\n";
        if answer.is_empty() { text += "\n\n❌ 无记录"; return Ok(text); }
        for line in answer.iter().take(3) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let in_idx = parts.iter().position(|p| *p == "IN");
            let (domain_r, ttl, rtype, value) = if let Some(i) = in_idx {
                if i + 2 < parts.len() {
                    (parts[0].trim_end_matches('.').to_string(),
                     if i > 1 { parts[i - 1].to_string() } else { String::new() },
                     parts[i + 1].to_string(), parts[i + 2..].join(" "))
                } else { (String::new(), String::new(), String::new(), line.clone()) }
            } else if parts.len() >= 4 {
                (parts[0].trim_end_matches('.').to_string(), String::new(),
                 parts[parts.len() - 2].to_string(), parts[parts.len() - 1].to_string())
            } else { (String::new(), String::new(), String::new(), line.clone()) };
            if rtype.is_empty() {
                let last = parts.last().copied().unwrap_or("");
                if is_ipv4(last) {
                    let loc = ip_location(ctx, last).await;
                    text += &format!("\n\n📍 <code>{}</code>", esc(last));
                    if !loc.is_empty() { text += &format!("\n   <i>{}</i>", esc(&loc)); }
                } else {
                    text += &format!("\n\n🔗 <code>{}</code>", esc(last));
                }
                continue;
            }
            let icon = match rtype.as_str() {
                "A" | "AAAA" => "📍", "CNAME" => "🔗", "MX" => "📧",
                "NS" => "🌐", "TXT" => "📝", _ => "📋",
            };
            if !domain_r.is_empty() && !domain_r.contains('$') {
                text += &format!("\n\n{icon} <b>{}</b> → <b>{}</b>: <code>{}</code>",
                    esc(&domain_r), esc(&rtype), esc(&value));
            } else {
                text += &format!("\n\n{icon} <b>{}</b>: <code>{}</code>", esc(&rtype), esc(&value));
            }
            if !ttl.is_empty() { text += &format!("\n   <i>TTL: {}s</i>", esc(&ttl)); }
            if is_ipv4(&value) {
                let loc = ip_location(ctx, &value).await;
                if !loc.is_empty() { text += &format!("\n   <i>{}</i>", esc(&loc)); }
            }
        }
        if answer.len() > 3 {
            text += &format!("\n\n<i>... 还有 {} 个结果未显示</i>", answer.len() - 3);
        }
        Ok(text)
    }.await;
    match result {
        Ok(text) => edit_html_no_preview(cmd.msg, &text).await,
        Err(e) => {
            let mut text = format!("❌ <b>DNS 查询失败</b>\n\n<b>错误详情:</b>\n<code>{}</code>", esc(&e.to_string()));
            if e.to_string().contains("未安装 dig 工具") {
                text += "\n\n<b>解决方案:</b>\n• Ubuntu/Debian: <code>sudo apt-get install dnsutils</code>\n• RHEL/CentOS: <code>sudo yum install bind-utils</code>\n• Fedora: <code>sudo dnf install bind-utils</code>";
            }
            edit_html_no_preview(cmd.msg, &text).await
        }
    }
}

// ---------------------------------------------------------------- exec
fn parse_command(command: &str) -> (String, Vec<String>) {
    let mut args: Vec<String> = Vec::new();
    let mut current = String::new();
    let (mut in_s, mut in_d) = (false, false);
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' && !in_d { in_s = !in_s; }
        else if ch == '"' && !in_s { in_d = !in_d; }
        else if ch.is_whitespace() && !in_s && !in_d {
            if !current.is_empty() { args.push(std::mem::take(&mut current)); }
        } else if ch == '\\' && (in_s || in_d) {
            if let Some(n) = chars.next() { current.push(n); }
        } else { current.push(ch); }
    }
    if !current.is_empty() { args.push(current); }
    if args.is_empty() { return (String::new(), vec![]); }
    (args.remove(0), args)
}

plugin_struct!(ExecPlugin, "exec", "在服务器上执行命令", &["exec"], exec_cmd);
async fn exec_cmd(_ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;
    let command = cmd.args.trim();
    if command.is_empty() {
        return edit_html(cmd.msg, "❌ 请提供要执行的命令\n\n用法: <code>exec 命令</code>").await;
    }
    edit_html(cmd.msg, &format!("🔄 正在执行命令: <code>{}</code>", esc(command))).await?;
    let (prog, args) = parse_command(command);
    if prog.is_empty() {
        return edit_html(cmd.msg, "❌ 请提供要执行的命令\n\n用法: <code>exec 命令</code>").await;
    }
    let start = Instant::now();
    let spawned = tokio::process::Command::new(&prog).args(&args)
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null()).kill_on_drop(true).spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let error = if e.kind() == std::io::ErrorKind::NotFound {
                format!("命令 '{prog}' 不存在")
            } else { e.to_string() };
            return edit_html(cmd.msg, &format!(
                "❌ 命令执行失败\n\n<b>命令:</b> <code>{}</code>\n<b>错误:</b>\n<code>{}</code>",
                esc(command), esc(&error))).await;
        }
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(p) = &mut out_pipe { let _ = p.read_to_end(&mut buf).await; }
        buf
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(p) = &mut err_pipe { let _ = p.read_to_end(&mut buf).await; }
        buf
    });
    // 原版每 2s 更新运行状态；总超时 10 分钟；输出上限 10MiB（超限判定失败）
    let deadline = Duration::from_secs(600);
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    let status = loop {
        tokio::select! {
            s = child.wait() => break s.ok(),
            _ = ticker.tick() => {
                if start.elapsed() > deadline {
                    // 无 libc 依赖，无法 kill 进程组，仅杀子进程
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    break None;
                }
                let _ = edit_html(cmd.msg, &format!(
                    "🔄 命令执行中... ({}s)\n\n<b>命令:</b> <code>{}</code>",
                    start.elapsed().as_secs(), esc(command))).await;
            }
        }
    };
    let stdout_b = out_task.await.unwrap_or_default();
    let stderr_b = err_task.await.unwrap_or_default();
    let elapsed_ms = start.elapsed().as_millis();
    let timed_out = status.is_none();
    let code = status.and_then(|s| s.code());
    let over = stdout_b.len() > 10 * 1024 * 1024 || stderr_b.len() > 10 * 1024 * 1024;
    let mut output = String::from_utf8_lossy(&stdout_b).to_string();
    let stderr_s = String::from_utf8_lossy(&stderr_b).to_string();
    if !stderr_s.trim().is_empty() {
        if !output.trim().is_empty() { output.push('\n'); }
        output += &format!("STDERR:\n{stderr_s}");
    }
    if output.trim().is_empty() { output = "(无输出)".into(); }
    if output.chars().count() > 3500 {
        output = output.chars().take(3500).collect::<String>() + "\n... (输出过长，已截断)";
    }
    let success = !timed_out && !over && code == Some(0);
    let mut message = format!("{} <b>命令执行{}</b>\n\n<b>命令:</b> <code>{}</code>\n",
        if success { "✅" } else { "❌" }, if success { "完成" } else { "失败" }, esc(command));
    if timed_out { message += "<b>错误:</b> 命令执行超时 (10分钟)\n"; }
    if over { message += "<b>错误:</b> 输出超过 10MiB 上限\n"; }
    if let Some(c) = code { if c != 0 { message += &format!("<b>退出码:</b> {c}\n"); } }
    message += &format!("<b>耗时:</b> {elapsed_ms}ms\n\n<b>输出:</b>\n<pre>{}</pre>", esc(&output));
    edit_html(cmd.msg, &message).await
}

// ---------------------------------------------------------------- help
// 核心无注册表访问：总览/详情用静态命令表 + 本组说明（其余组详情待核心暴露注册表）。
fn core_desc(c: &str) -> Option<&'static str> {
    CORE_HELP.iter().find(|(n, _)| *n == c).map(|(_, d)| *d)
}
fn alias_of(ctx: &Ctx, c: &str) -> Option<String> {
    alias_list(ctx).into_iter().find(|(_, f)| f == c).map(|(o, _)| o)
}
fn musegram_version(root: &Path) -> String {
    std::fs::read_to_string(root.join("package.json")).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("version").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

plugin_struct!(HelpPlugin, "help", "查看帮助信息和可用命令列表", &["help", "h"], help_cmd);
async fn help_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let p = main_prefix(&ctx.root);
    let arg = cmd.args.trim();
    if !arg.is_empty() {
        let name = arg.split_whitespace().next().unwrap_or("");
        if is_known_command(name) {
            let alias_note = alias_of(ctx, name).map(|a| format!("（别名: {a}）")).unwrap_or_default();
            let desc = core_desc(name).unwrap_or("（该插件说明由对应插件组提供，核心未暴露注册表）");
            return edit_html(cmd.msg, &format!(
                "📖 <b>{}</b>{}\n\n<code>{p}{}</code>\n{}",
                esc(name), alias_note, esc(name), esc(desc))).await;
        }
        return edit_html(cmd.msg, &format!("未找到命令: <code>{}</code>", esc(name))).await;
    }
    // 基础命令（本组单命令插件）+ 其余已知命令；entity 上限规划：code 最多约 90 个
    let basic: &[&str] = &["help","ping","prefix","dig","exec","alias","bf","restart","sendlog",
        "update","watchdog","memory","status","sysinfo","keep_online","loglevel","re","id"];
    let mut code_budget = 90usize;
    let mut basic_text = String::new();
    for c in basic {
        let alias_note = alias_of(ctx, c).map(|a| format!("（{a}）")).unwrap_or_default();
        if code_budget > 0 { code_budget -= 1; basic_text += &format!("<code>{c}</code>{alias_note} "); }
        else { basic_text += &format!("{c}{alias_note} "); }
    }
    let others: Vec<&str> = KNOWN_COMMANDS.iter().copied()
        .filter(|c| !basic.contains(c)).collect();
    let mut other_text = String::new();
    for c in &others {
        let alias_note = alias_of(ctx, c).map(|a| format!("（{a}）")).unwrap_or_default();
        if code_budget > 0 { code_budget -= 1; other_text += &format!("<code>{c}</code>{alias_note} "); }
        else { other_text += &format!("{c}{alias_note} "); }
    }
    let prefixes = prefixes(&ctx.root);
    let head = format!(
        "<b>Musegram v{} ({} 个命令)</b>\n使用 <code>{p}help 命令</code> 查看详情\n\n<b>基础命令</b>\n{}\n\n<b>命令前缀</b>: {}\n\n<b>GitHub</b>: <a href=\"https://github.com/EAlyce/Musegram\">EAlyce/Musegram</a>",
        musegram_version(&ctx.root), KNOWN_COMMANDS.len(), basic_text.trim(),
        prefixes.iter().map(|x| format!("<code>{}</code>", esc(x))).collect::<Vec<_>>().join(" "));
    edit_html(cmd.msg, &head).await?;
    let modules = format!(
        "<b>功能模块</b>\n<blockquote expandable>{}</blockquote>", other_text.trim());
    let peer = cmd.msg.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?.ok_or_else(|| anyhow::anyhow!("无法获取当前对话 peer ref"))?;
    ctx.client.send_message(peer, html_msg(&modules)).await?;
    Ok(())
}

// ---------------------------------------------------------------- keep_online
// 每分钟第 55 秒 getMe + 原子写 temp/keep_online/keep_online.txt（秒时间戳）。
plugin_struct!(KeepOnlinePlugin, "keep_online", "保活心跳状态", &["keep_online"], keep_online_cmd,
    start = keep_online_start);
async fn keep_online_start(ctx: &Ctx) -> anyhow::Result<()> {
    let client = ctx.client.clone();
    let dir = ctx.root.join("temp/keep_online");
    tokio::spawn(async move {
        loop {
            let now = chrono::DateTime::from_timestamp(now_s(), 0)
                .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).unwrap());
            let sec = now.format("%S").to_string().parse::<u64>().unwrap_or(0);
            let wait = if sec < 55 { 55 - sec } else { 115 - sec };
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let _ = client.get_me().await;
            let _ = std::fs::create_dir_all(&dir);
            let tmp = dir.join(".keep_online.txt.tmp");
            if std::fs::write(&tmp, now_s().to_string()).is_ok() {
                let _ = std::fs::rename(&tmp, dir.join("keep_online.txt"));
            }
        }
    });
    Ok(())
}
async fn keep_online_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let path = ctx.root.join("temp/keep_online/keep_online.txt");
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => {
            let ts: i64 = s.trim().parse().unwrap_or(0);
            if ts > 0 {
                format!("keep_online 最近心跳: {}（{} 秒前）\n文件: temp/keep_online/keep_online.txt\n每分钟第 55 秒 getMe 后原子更新，供外部看门狗探活。",
                    fmt_cn_time(ts), (now_s() - ts).max(0))
            } else { "keep_online 心跳文件内容异常".into() }
        }
        Err(_) => "keep_online 尚未写入心跳（启动后每分钟第 55 秒写入 temp/keep_online/keep_online.txt）".into(),
    };
    edit_text(cmd.msg, &text).await
}

// ---------------------------------------------------------------- loglevel
// 核心 tracing 无动态过滤接口：等级记录于进程内静态变量（原版改 logger + GramJS）。
static LOG_LEVEL: AtomicU8 = AtomicU8::new(1); // 0 debug 1 info 2 warning 3 error 4 silent
plugin_struct!(LogLevelPlugin, "loglevel", "日志等级管理", &["loglevel"], loglevel_cmd);
async fn loglevel_cmd(_ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    const LEVELS: [&str; 5] = ["debug", "info", "warning", "error", "silent"];
    let arg = cmd.args.trim().to_lowercase();
    let cur = LEVELS[LOG_LEVEL.load(Ordering::Relaxed) as usize];
    let help = format!(
        "日志等级管理\n当前等级: {cur}\n用法: loglevel [debug/info/warning/error/silent]\nloglevel - 查看当前等级\nloglevel help - 显示说明\n注：Rust 核心 tracing 暂无动态过滤接口，设置仅记录在本插件状态中，实际过滤以启动环境为准。");
    match arg.as_str() {
        "" => edit_text(cmd.msg, &format!("当前日志等级: {cur}（debug/info/warning/error/silent）")).await,
        "help" => edit_text(cmd.msg, &help).await,
        "debug" | "info" | "warning" | "error" | "silent" => {
            let idx = LEVELS.iter().position(|l| *l == arg).unwrap();
            LOG_LEVEL.store(idx as u8, Ordering::Relaxed);
            edit_text(cmd.msg, &format!(
                "日志等级已设置为 {arg}（核心 tracing 动态过滤未接入，实际过滤以启动环境为准）")).await
        }
        _ => edit_text(cmd.msg, &format!("无效的日志等级: {}\n\n{}", cmd.args.trim(), help)).await,
    }
}

// ---------------------------------------------------------------- prefix
plugin_struct!(PrefixPlugin, "prefix", "命令前缀管理", &["prefix"], prefix_cmd);
async fn prefix_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let cur = prefixes(&ctx.root);
    let p = cur.first().cloned().unwrap_or_else(|| ".".into());
    let help = format!(
        "命令前缀管理\n当前前缀: {}\n主前缀: {p}\n\n<code>{p}prefix</code> - 查看当前前缀\n<code>{p}prefix set 前缀1 前缀2 ...</code> - 整体替换前缀列表\n<code>{p}prefix add 前缀</code> - 追加一个前缀\n<code>{p}prefix del 前缀</code> - 删除一个前缀（至少保留一个）\n<code>{p}prefix help</code> - 显示说明\n前缀持久化到 .env 的 MUSEGRAM_PREFIX，重启后生效。",
        cur.join(" "));
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    if args.is_empty() {
        return edit_html(cmd.msg, &format!("当前前缀: {}\n主前缀: {p}", cur.join(" "))).await;
    }
    let invalid = |list: &[String]| list.iter().any(|x|
        x.contains('"') || x.contains('\'') || x.contains('=') || x.chars().any(|c| c.is_whitespace()));
    let save = |ctx: &Ctx, list: &[String]| -> anyhow::Result<()> {
        let env_path = ctx.root.join(".env");
        let mut lines: Vec<String> = std::fs::read_to_string(&env_path)
            .map(|s| s.lines().map(|l| l.to_string()).collect()).unwrap_or_default();
        lines.retain(|l| !l.trim_start().starts_with("MUSEGRAM_PREFIX="));
        lines.push(format!("MUSEGRAM_PREFIX=\"{}\"", list.join(" ")));
        std::fs::write(&env_path, lines.join("\n") + "\n")?;
        Ok(())
    };
    let new_list: Vec<String> = match args[0] {
        "help" => return edit_html(cmd.msg, &help).await,
        "set" => {
            if args.len() < 2 { return edit_html(cmd.msg, &help).await; }
            let mut seen = HashSet::new();
            args[1..].iter().map(|s| s.to_string()).filter(|s| seen.insert(s.clone())).collect()
        }
        "add" => {
            if args.len() < 2 { return edit_html(cmd.msg, &help).await; }
            let mut list = cur.clone();
            for a in &args[1..] { if !list.contains(&a.to_string()) { list.push(a.to_string()); } }
            list
        }
        "del" => {
            if args.len() < 2 { return edit_html(cmd.msg, &help).await; }
            let list: Vec<String> = cur.iter().filter(|x| !args[1..].contains(&x.as_str())).cloned().collect();
            if list.is_empty() { return edit_text(cmd.msg, "至少保留一个前缀，删除已取消").await; }
            list
        }
        sub => return edit_html(cmd.msg, &format!("未知子命令: {}\n\n{}", esc(sub), help)).await,
    };
    if invalid(&new_list) {
        return edit_text(cmd.msg, "前缀不能包含引号、空白或等号").await;
    }
    save(ctx, &new_list)?;
    edit_text(cmd.msg, &format!("前缀已更新: {}（重启后生效）", new_list.join(" "))).await
}

// ---------------------------------------------------------------- re
plugin_struct!(RePlugin, "re", "复读消息", &["re"], re_cmd);
async fn re_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let Some(reply) = cmd.msg.get_reply().await? else {
        return edit_text(cmd.msg, "请回复一条消息使用 re").await;
    };
    let mut nums: Vec<usize> = vec![];
    for tok in cmd.args.split_whitespace() {
        match tok.parse::<usize>() {
            Ok(n) if n > 0 => nums.push(n),
            _ => return edit_text(cmd.msg, "参数须为正整数：re [消息数 N] [复读次数 M]").await,
        }
    }
    if nums.len() > 2 { return edit_text(cmd.msg, "参数须为正整数：re [消息数 N] [复读次数 M]").await; }
    let count = nums.first().copied().unwrap_or(1);
    let times = nums.get(1).copied().unwrap_or(1);
    let peer = reply.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?
        .or(cmd.msg.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?)
        .ok_or_else(|| anyhow::anyhow!("无法获取对话 peer ref"))?;
    // 从被回复消息起取 N 条（含其本身）
    let mut msgs: Vec<Message> = Vec::new();
    let mut iter = ctx.client.iter_messages(peer).offset_id(reply.id() + 1).reverse(false).limit(count);
    while msgs.len() < count {
        match iter.next().await? {
            Some(m) => msgs.push(m),
            None => break,
        }
    }
    if msgs.is_empty() { msgs.push(reply.clone()); }
    msgs.reverse(); // 时间正序
    let ids: Vec<i32> = msgs.iter().map(|m| m.id()).collect();
    let mut skipped = 0usize;
    for _ in 0..times {
        // 优先转发（论坛话题 topMsgId grammers forward 不支持，不保留）
        match ctx.client.forward_messages(peer, &ids, peer).await {
            Ok(_) => continue,
            Err(e) if e.to_string().contains("CHAT_FORWARDS_RESTRICTED") => {}
            Err(e) => return edit_text(cmd.msg, &format!("复读失败: {e}")).await,
        }
        // 禁止转发：复制发送
        for m in &msgs {
            if m.media().is_none() && m.text().is_empty() { skipped += 1; continue; }
            let mut input = InputMessage::new().text(m.text().to_string());
            if let Some(entities) = m.fmt_entities() { input = input.fmt_entities(entities.clone()); }
            if let Some(media) = m.media() { input = input.copy_media(&media); }
            ctx.client.send_message(peer, input).await?;
        }
    }
    let _ = cmd.msg.delete().await;
    if skipped > 0 {
        let _ = ctx.client.send_message(peer, format!("跳过 {skipped} 条无内容消息")).await;
    }
    Ok(())
}

// ---------------------------------------------------------------- ping
#[derive(Clone)]
struct ProxyConf { kind: String, host: String, port: u16, user: Option<String>, pass: Option<String> }
fn read_proxy(root: &Path) -> Option<ProxyConf> {
    if let Ok(s) = std::fs::read_to_string(root.join("config.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&s) {
            if let Some(p) = v.get("proxy") {
                let kind_raw = p.get("socksType").and_then(|x| x.as_i64())
                    .map(|n| if n == 4 { "socks4" } else { "socks5" }.to_string())
                    .or_else(|| p.get("type").and_then(|x| x.as_str()).map(|s| s.to_lowercase()));
                let kind = kind_raw.unwrap_or_else(|| "socks5".into());
                if kind != "mtproxy" {
                    let host = p.get("ip").and_then(|x| x.as_str())
                        .or_else(|| p.get("host").and_then(|x| x.as_str())).unwrap_or("").to_string();
                    let port = p.get("port").and_then(|x| x.as_u64()).unwrap_or(0) as u16;
                    if !host.is_empty() && port > 0 {
                        return Some(ProxyConf { kind, host, port,
                            user: p.get("username").and_then(|x| x.as_str()).map(|s| s.to_string()),
                            pass: p.get("password").and_then(|x| x.as_str()).map(|s| s.to_string()) });
                    }
                }
            }
        }
    }
    for key in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(url) = std::env::var(key) {
            if let Some(p) = parse_proxy_url(&url) { return Some(p); }
        }
    }
    None
}
fn parse_proxy_url(url: &str) -> Option<ProxyConf> {
    let (scheme, rest) = url.split_once("://")?;
    let kind = match scheme.to_lowercase().as_str() {
        "socks5" | "socks5h" => "socks5", "socks4" | "socks4a" => "socks4",
        "http" | "https" => "http", _ => return None,
    };
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a), h), None => (None, rest),
    };
    let (host, port) = hostport.rsplit_once(':')?;
    let (user, pass) = match auth {
        Some(a) => match a.split_once(':') {
            Some((u, p)) => (Some(u.to_string()), Some(p.to_string())),
            None => (Some(a.to_string()), None),
        },
        None => (None, None),
    };
    Some(ProxyConf { kind: kind.into(), host: host.to_string(), port: port.parse().ok()?, user, pass })
}

async fn tcp_connect(target: &str, port: u16, timeout: Duration) -> anyhow::Result<()> {
    let addr = format!("{target}:{port}");
    let fut = tokio::net::TcpStream::connect(&addr);
    tokio::time::timeout(timeout, fut).await
        .map_err(|_| anyhow::anyhow!("timeout"))??;
    Ok(())
}
async fn proxy_tcp(proxy: &ProxyConf, target: &str, port: u16, timeout: Duration) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fut = async {
        let mut s = tokio::net::TcpStream::connect((proxy.host.as_str(), proxy.port)).await?;
        match proxy.kind.as_str() {
            "socks5" => {
                let methods: &[u8] = if proxy.user.is_some() { &[0x00, 0x02] } else { &[0x00] };
                let mut greet = vec![0x05, methods.len() as u8];
                greet.extend_from_slice(methods);
                s.write_all(&greet).await?;
                let mut r = [0u8; 2]; s.read_exact(&mut r).await?;
                if r[1] == 0x02 {
                    let u = proxy.user.clone().unwrap_or_default();
                    let p = proxy.pass.clone().unwrap_or_default();
                    let mut auth = vec![0x01, u.len() as u8];
                    auth.extend_from_slice(u.as_bytes());
                    auth.push(p.len() as u8);
                    auth.extend_from_slice(p.as_bytes());
                    s.write_all(&auth).await?;
                    let mut r2 = [0u8; 2]; s.read_exact(&mut r2).await?;
                    if r2[1] != 0 { anyhow::bail!("socks5 auth failed"); }
                } else if r[1] != 0x00 { anyhow::bail!("socks5 no acceptable method"); }
                let mut req = vec![0x05, 0x01, 0x00];
                if let Ok(ip) = target.parse::<std::net::Ipv4Addr>() {
                    req.push(0x01); req.extend_from_slice(&ip.octets());
                } else if let Ok(ip) = target.parse::<std::net::Ipv6Addr>() {
                    req.push(0x04); req.extend_from_slice(&ip.octets());
                } else {
                    req.push(0x03); req.push(target.len() as u8);
                    req.extend_from_slice(target.as_bytes());
                }
                req.extend_from_slice(&port.to_be_bytes());
                s.write_all(&req).await?;
                let mut head = [0u8; 4]; s.read_exact(&mut head).await?;
                if head[1] != 0 { anyhow::bail!("socks5 connect failed: {}", head[1]); }
                let skip = match head[3] {
                    0x01 => 6, 0x04 => 18,
                    0x03 => { let mut l = [0u8; 1]; s.read_exact(&mut l).await?; l[0] as usize + 2 }
                    _ => anyhow::bail!("socks5 bad addr type"),
                };
                let mut buf = vec![0u8; skip]; s.read_exact(&mut buf).await?;
            }
            "socks4" => {
                let ip: std::net::Ipv4Addr = target.parse()
                    .map_err(|_| anyhow::anyhow!("socks4 only ipv4"))?;
                let mut req = vec![0x04, 0x01];
                req.extend_from_slice(&port.to_be_bytes());
                req.extend_from_slice(&ip.octets());
                req.push(0x00);
                s.write_all(&req).await?;
                let mut r = [0u8; 8]; s.read_exact(&mut r).await?;
                if r[1] != 0x5a { anyhow::bail!("socks4 connect failed"); }
            }
            _ => { // http CONNECT
                let mut req = format!("CONNECT {target}:{port} HTTP/1.1\r\nHost: {target}:{port}\r\n");
                if let Some(u) = &proxy.user {
                    use base64::Engine;
                    let cred = base64::engine::general_purpose::STANDARD
                        .encode(format!("{}:{}", u, proxy.pass.clone().unwrap_or_default()));
                    req += &format!("Proxy-Authorization: Basic {cred}\r\n");
                }
                req += "\r\n";
                s.write_all(req.as_bytes()).await?;
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).await?;
                let resp = String::from_utf8_lossy(&buf[..n]);
                if !resp.contains(" 200") { anyhow::bail!("http connect failed"); }
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| anyhow::anyhow!("timeout"))?
}
async fn probe_once(proxy: Option<&ProxyConf>, target: &str, port: u16, timeout: Duration) -> Option<f64> {
    let start = Instant::now();
    let r = match proxy {
        Some(p) => proxy_tcp(p, target, port, timeout).await,
        None => tcp_connect(target, port, timeout).await,
    };
    r.ok().map(|_| start.elapsed().as_secs_f64() * 1000.0)
}

struct ProbeStat { avg: f64, loss: f64, port: u16, method: &'static str }
async fn tcp_probe(proxy: Option<&ProxyConf>, target: &str, ports: &[u16], samples: usize) -> Option<ProbeStat> {
    let mut lat: Vec<f64> = Vec::new();
    let mut ok_ports: Vec<u16> = Vec::new();
    let mut tried = 0usize;
    for _ in 0..samples {
        let mut got = None;
        for &port in ports {
            tried += 1;
            if let Some(ms) = probe_once(proxy, target, port, Duration::from_secs(3)).await {
                got = Some((ms, port));
                break;
            }
        }
        if let Some((ms, port)) = got { lat.push(ms); ok_ports.push(port); }
    }
    if lat.is_empty() { return None; }
    let avg = lat.iter().sum::<f64>() / lat.len() as f64;
    let loss = (samples - lat.len()) as f64 / samples as f64 * 100.0;
    let _ = tried;
    // 成功端口众数
    let port = ok_ports.iter().copied().max_by_key(|p| ok_ports.iter().filter(|x| x == &p).count()).unwrap_or(443);
    Some(ProbeStat { avg, loss, port, method: "TCP" })
}
async fn system_ping(target: &str, count: u32) -> Option<ProbeStat> {
    let (code, out, _) = run_cmd("ping", &["-c", &count.to_string(), "-W", "2", target],
        None, Duration::from_secs(15)).await.ok()?;
    if code != 0 && !out.contains("packet loss") { return None; }
    let loss = out.split("% packet loss").next()
        .and_then(|s| s.rsplit(' ').next()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(100.0);
    let avg = out.lines().find(|l| l.contains("avg"))
        .and_then(|l| l.split('=').nth(1))
        .and_then(|s| s.split('/').nth(1))
        .and_then(|s| s.trim().parse::<f64>().ok())?;
    Some(ProbeStat { avg, loss, port: 0, method: "ICMP" })
}
async fn http_head_ms(ctx: &Ctx, url: &str) -> Option<f64> {
    let start = Instant::now();
    ctx.http.head(url).timeout(Duration::from_secs(5)).send().await.ok()
        .map(|_| start.elapsed().as_secs_f64() * 1000.0)
}
fn fmt_ms(v: f64) -> String {
    if v >= 100.0 { format!("{v:.0}ms") } else { format!("{v:.1}ms") }
}

plugin_struct!(PingPlugin, "ping", "网络延迟测试", &["ping"], ping_cmd);
async fn ping_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    if args.len() > 1 {
        return edit_text(cmd.msg, "参数过多：ping [all/dc1-dc5/IP/域名]").await;
    }
    let proxy = read_proxy(&ctx.root);
    let proxy_note = proxy.as_ref().map(|p| format!("\n代理: {} {}:{}", p.kind, p.host, p.port)).unwrap_or_default();
    const DCS: [(&str, &str, &str); 5] = [
        ("DC1", "149.154.175.53", "Miami"), ("DC2", "149.154.167.51", "Amsterdam"),
        ("DC3", "149.154.175.100", "Miami"), ("DC4", "149.154.167.91", "Amsterdam"),
        ("DC5", "91.108.56.130", "Singapore"),
    ];
    if args.is_empty() {
        let t0 = Instant::now();
        let me_ok = ctx.client.get_me().await.is_ok();
        let api_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        let text = if me_ok {
            format!("🏓 Pong!\nAPI 延迟: {}\n消息编辑延迟: 计算中...", fmt_ms(api_ms))
        } else { "🏓 Pong!\nAPI 请求失败".to_string() };
        edit_text(cmd.msg, &text).await?;
        if me_ok {
            let edit_ms = t1.elapsed().as_secs_f64() * 1000.0;
            edit_text(cmd.msg, &format!("🏓 Pong!\nAPI 延迟: {}\n消息编辑延迟: {}",
                fmt_ms(api_ms), fmt_ms(edit_ms))).await?;
        }
        return Ok(());
    }
    let target = args[0];
    if target.eq_ignore_ascii_case("all") {
        edit_text(cmd.msg, "正在测试 DC1-DC5 延迟...").await?;
        let mut lines = vec!["Telegram DC 延迟".to_string()];
        for (name, ip, loc) in DCS {
            let stat = match tcp_probe(proxy.as_ref(), ip, &[443, 80], 2).await {
                Some(s) => Some(s),
                None => system_ping(ip, 1).await,
            };
            lines.push(match stat {
                Some(s) => format!("{name} ({loc} {ip}): {} 丢包 {:.0}% [{}]", fmt_ms(s.avg), s.loss, s.method),
                None => format!("{name} ({loc} {ip}): 失败"),
            });
        }
        return edit_text(cmd.msg, &format!("{}{}", lines.join("\n"), proxy_note)).await;
    }
    // dc1-dc5 / IP / 域名
    let (display, host) = if target.len() == 3 && target.to_lowercase().starts_with("dc") {
        match target[2..].parse::<usize>() {
            Ok(n) if (1..=5).contains(&n) => {
                let (name, ip, loc) = DCS[n - 1];
                (format!("{name} ({loc})"), ip.to_string())
            }
            _ => return edit_text(cmd.msg, "无效的 DC 编号：dc1-dc5").await,
        }
    } else { (target.to_string(), target.to_string()) };
    edit_text(cmd.msg, &format!("正在测试 {display} ({host})...")).await?;
    let mut lines = vec![format!("目标: {display} ({host})")];
    // DNS 解析（域名）
    if host.parse::<std::net::IpAddr>().is_err() {
        match tokio::net::lookup_host((host.as_str(), 443)).await {
            Ok(addrs) => {
                let ips: Vec<String> = addrs.map(|a| a.ip().to_string()).collect();
                lines.push(format!("DNS: {}", if ips.is_empty() { "无记录".into() } else { ips.join(", ") }));
            }
            Err(e) => lines.push(format!("DNS 解析失败: {e}")),
        }
    }
    let stat = match tcp_probe(proxy.as_ref(), &host, &[443, 80, 22, 53], 3).await {
        Some(s) => Some(s),
        None => match system_ping(&host, 3).await {
            Some(s) => Some(s),
            None => http_head_ms(ctx, &format!("http://{host}/")).await
                .map(|ms| ProbeStat { avg: ms, loss: 0.0, port: 80, method: "HTTP" }),
        },
    };
    match stat {
        Some(s) => lines.push(format!("延迟: {} 丢包 {:.0}% 端口 {} [{}]",
            fmt_ms(s.avg), s.loss, s.port, s.method)),
        None => lines.push("连接失败（TCP/ICMP/HTTP 均无响应）".into()),
    }
    // HTTPS 测速（ctx.http 直连，不走代理）
    if let Some(ms) = http_head_ms(ctx, &format!("https://{host}/")).await {
        lines.push(format!("HTTPS: {}", fmt_ms(ms)));
    }
    edit_text(cmd.msg, &format!("{}{}", lines.join("\n"), proxy_note)).await
}

// ---------------------------------------------------------------- reload / exit 续编
// temp/exit/msg.json: {messageId, chatId(marked), inputPeer:{kind,id,accessHash},
// time, successText?, parseMode?}。启动续编先原子 rename 抢占（防重放），
// 延迟重试 0/1.5/3/6/12s，成功/最终失败后删除。
fn exit_msg_path(root: &Path) -> PathBuf { root.join("temp/exit/msg.json") }

async fn write_exit_msg(ctx: &Ctx, msg: &Message, success_text: Option<&str>) -> anyhow::Result<()> {
    let peer_id = msg.peer_id();
    let access_hash = match msg.peer_ref().await {
        Ok(Some(r)) => r.auth.hash(),
        _ => 0,
    };
    let mut v = json!({
        "messageId": msg.id(),
        "chatId": marked_id(peer_id).to_string(),
        "inputPeer": {"kind": kind_str(peer_id), "id": peer_id.bare_id_unchecked(),
                      "accessHash": access_hash.to_string()},
        "time": now_ms(),
    });
    if let Some(t) = success_text { v["successText"] = json!(t); }
    let path = exit_msg_path(&ctx.root);
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&v)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

async fn resume_exit_msg(ctx: &Ctx) {
    let path = exit_msg_path(&ctx.root);
    // 防重放：原子 rename 抢占，只有抢到者续编
    let claimed = path.with_file_name(format!("msg.claimed.{}.json", std::process::id()));
    if std::fs::rename(&path, &claimed).is_err() { return; }
    let finish = |claimed: &PathBuf| { let _ = std::fs::remove_file(claimed); };
    let data: Value = match std::fs::read_to_string(&claimed)
        .ok().and_then(|s| serde_json::from_str(&s).ok()) {
        Some(v) => v,
        None => { finish(&claimed); return; }
    };
    let message_id = data.get("messageId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let chat_id = data.get("chatId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let start_time = data.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
    let template = data.get("successText").and_then(|v| v.as_str())
        .unwrap_or("✅ 进程重启完成，耗时 {elapsedMs}ms").to_string();
    if message_id <= 0 || chat_id.is_empty() { finish(&claimed); return; }
    let peer_ref: Option<PeerRef> = data.get("inputPeer").and_then(|ip| {
        let kind = ip.get("kind")?.as_str()?;
        let id = ip.get("id")?.as_i64()?;
        let hash: i64 = ip.get("accessHash").and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .or_else(|| ip.get("accessHash").and_then(|v| v.as_i64())).unwrap_or(0);
        let pid = match kind {
            "user" => PeerId::user(id)?, "chat" => PeerId::chat(id)?,
            "channel" => PeerId::channel(id)?, "self" => PeerId::self_user(),
            _ => return None,
        };
        Some(PeerRef { id: pid, auth: PeerAuth::from_hash(hash) })
    });
    for delay_ms in [0u64, 1500, 3000, 6000, 12000] {
        if delay_ms > 0 { tokio::time::sleep(Duration::from_millis(delay_ms)).await; }
        let elapsed = if start_time > 0 { (now_ms() - start_time).max(0) } else { 0 };
        let text = template.replace("{elapsedMs}", &elapsed.to_string());
        let mut done = false;
        if let Some(peer) = peer_ref {
            done = ctx.client.edit_message(peer, message_id, text.clone()).await.is_ok();
        }
        if !done {
            if let Ok(n) = chat_id.parse::<i64>() {
                let peer = if n == ctx.me_id { Some(self_ref()) } else { peer_ref_from_marked(n) };
                if let Some(peer) = peer {
                    done = ctx.client.edit_message(peer, message_id, text.clone()).await.is_ok();
                    if !done && delay_ms == 12000 {
                        done = ctx.client.send_message(peer, text.clone()).await.is_ok();
                    }
                }
            }
        }
        if done { break; }
    }
    finish(&claimed);
}

plugin_struct!(ReloadPlugin, "reload", "重启进程", &["restart"], restart_cmd, start = reload_start);
async fn reload_start(ctx: &Ctx) -> anyhow::Result<()> {
    let ctx2 = ctx.clone();
    tokio::spawn(async move { resume_exit_msg(&ctx2).await; });
    Ok(())
}
async fn restart_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let status = "🔄 正在重启进程（systemd 自动拉起，完成后本消息自动更新）...";
    // 编辑失败则新发状态消息，用其 id 落盘（MESSAGE_NOT_MODIFIED 视为成功）
    let mut target: Message = cmd.msg.clone();
    match cmd.msg.edit(status.to_string()).await {
        Ok(_) => {}
        Err(e) if e.to_string().contains("MESSAGE_NOT_MODIFIED") => {}
        Err(_) => {
            if let Ok(Some(peer)) = cmd.msg.peer_ref().await {
                if let Ok(sent) = ctx.client.send_message(peer, status.to_string()).await {
                    target = sent;
                }
            }
        }
    }
    write_exit_msg(ctx, &target, None).await?;
    std::process::exit(0);
}

// ---------------------------------------------------------------- sendLog
// 目标存 Store assets/sendlog/sendlog.json（原版 sqlite sendlog.db config 表），默认 me。
fn sendlog_target(ctx: &Ctx) -> String {
    ctx.store.get("assets/sendlog/sendlog.json").get("target")
        .and_then(|v| v.as_str()).unwrap_or("me").to_string()
}
fn log_file_candidates(root: &Path) -> Vec<PathBuf> {
    let mut v = vec![root.join("logs/musegram.log")];
    if let Ok(dir) = std::env::var("PM2_LOG_DIR") {
        v.push(PathBuf::from(&dir).join("musegram-out.log"));
        v.push(PathBuf::from(&dir).join("musegram-error.log"));
    }
    if let Ok(home) = std::env::var("HOME") {
        v.push(PathBuf::from(&home).join(".pm2/logs/musegram-out.log"));
        v.push(PathBuf::from(&home).join(".pm2/logs/musegram-error.log"));
        v.push(PathBuf::from(&home).join(".pm2/logs/musegram-err.log"));
    }
    v.push(PathBuf::from("/var/log/musegram/out.log"));
    v.push(PathBuf::from("/var/log/musegram/error.log"));
    v
}

plugin_struct!(SendLogPlugin, "sendLog", "发送日志", &["sendlog", "log"], sendlog_cmd);
async fn sendlog_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    match args.first().copied() {
        Some("set") => {
            let Some(target) = args.get(1) else {
                return edit_text(cmd.msg, "用法: sendlog set <对话ID|@用户名|me>").await;
            };
            // 校验可解析才保存；不回显目标
            if resolve_target(ctx, target).await.is_err() {
                return edit_text(cmd.msg, "❌ 无法解析该目标，未保存").await;
            }
            ctx.store.set("assets/sendlog/sendlog.json", json!({"target": target}))?;
            return edit_text(cmd.msg, "✅ 日志发送目标已更新").await;
        }
        Some("clean") => {
            let mut removed = Vec::new();
            for path in log_file_candidates(&ctx.root) {
                if path.exists() && std::fs::remove_file(&path).is_ok() {
                    removed.push(path.to_string_lossy().to_string());
                }
            }
            return edit_text(cmd.msg, &if removed.is_empty() {
                "没有找到可清理的日志文件".to_string()
            } else { format!("✅ 已清理 {} 个日志文件", removed.len()) }).await;
        }
        Some(sub) => {
            return edit_text(cmd.msg, &format!(
                "未知子命令: {sub}\n用法: sendlog / sendlog set <目标> / sendlog clean")).await;
        }
        None => {}
    }
    let target = sendlog_target(ctx);
    let peer = resolve_target(ctx, &target).await.unwrap_or_else(|_| self_ref());
    let mut sent_any = false;
    let mut combined_sent = false;
    for path in log_file_candidates(&ctx.root) {
        if combined_sent && path.file_name().map(|n| n.to_string_lossy().contains("error")).unwrap_or(false) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() == 0 { continue; }
        if meta.len() > 50 * 1024 * 1024 {
            edit_text(cmd.msg, &format!("⚠️ 日志文件超过 50MB 已跳过: {}",
                path.file_name().unwrap_or_default().to_string_lossy())).await?;
            continue;
        }
        let caption = format!("📋 日志 {}（{}）",
            path.file_name().unwrap_or_default().to_string_lossy(), fmt_cn_time(now_s()));
        match send_file_to(ctx, peer, &path, &caption).await {
            Ok(_) => {
                sent_any = true;
                if path.ends_with("logs/musegram.log") { combined_sent = true; }
            }
            Err(e) => edit_text(cmd.msg, &format!("❌ 发送日志失败: {e}")).await?,
        }
    }
    if sent_any {
        edit_text(cmd.msg, "✅ 日志已发送").await
    } else {
        edit_text(cmd.msg, "没有找到日志文件（logs/musegram.log 等）").await
    }
}

// ---------------------------------------------------------------- update
// git pull/reset + pnpm install + exit 续编（原版流程）。
// 插件仓自动更新 / autofix 续跑依赖 tpm 组接口，未接入时明确报错。
fn home_dir() -> PathBuf {
    std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/root"))
}
fn auto_update_enabled() -> bool {
    std::fs::read_to_string(home_dir().join(".musegram/auto_update.json")).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("enabled").and_then(|x| x.as_bool())).unwrap_or(false)
}
fn set_auto_update(enabled: bool) -> anyhow::Result<()> {
    let dir = home_dir().join(".musegram");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("auto_update.json"), json!({"enabled": enabled}).to_string())?;
    Ok(())
}
async fn git(ctx: &Ctx, args: &[&str]) -> anyhow::Result<(i32, String, String)> {
    let mut full = vec!["-c", "user.name=Musegram Auto-Update",
        "-c", "user.email=musegram@users.noreply.github.com"];
    full.extend_from_slice(args);
    run_cmd("git", &full, Some(&ctx.root), Duration::from_secs(600)).await
}
async fn git_remotes(ctx: &Ctx) -> Vec<String> {
    let (_, out, _) = git(ctx, &["remote"]).await.unwrap_or((-1, String::new(), String::new()));
    let mut remotes: Vec<String> = out.lines().map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()).collect();
    remotes.sort_by_key(|r| if r == "origin" { 0 } else { 1 });
    remotes
}
async fn fetch_all(ctx: &Ctx) -> anyhow::Result<String> {
    // 逐个 remote fetch，单个失败不中断；返回首个成功 remote
    let remotes = git_remotes(ctx).await;
    if remotes.is_empty() { anyhow::bail!("没有 git remote"); }
    let mut first_ok: Option<String> = None;
    let mut errors = Vec::new();
    for r in &remotes {
        match git(ctx, &["fetch", r]).await {
            Ok((0, _, _)) => { if first_ok.is_none() { first_ok = Some(r.clone()); } }
            Ok((c, _, e)) => errors.push(format!("{r}: exit {c} {e}")),
            Err(e) => errors.push(format!("{r}: {e}")),
        }
    }
    first_ok.ok_or_else(|| anyhow::anyhow!("全部 remote fetch 失败: {}", errors.join("; ")))
}
async fn remote_branch(ctx: &Ctx, remote: &str) -> String {
    for b in ["main", "master"] {
        if let Ok((0, _, _)) = git(ctx, &["rev-parse", "--verify", &format!("{remote}/{b}")]).await {
            return b.to_string();
        }
    }
    "main".into()
}
async fn do_update_flow(ctx: &Ctx, status_msg: &Message, force: bool) -> anyhow::Result<()> {
    edit_html(status_msg, "🔄 正在拉取更新...").await?;
    let remote = fetch_all(ctx).await?;
    let branch = remote_branch(ctx, &remote).await;
    // package.json 有变更自动强制
    let (_, diff, _) = git(ctx, &["diff", "--name-only", &format!("HEAD..{remote}/{branch}")])
        .await.unwrap_or((-1, String::new(), String::new()));
    let force = force || diff.lines().any(|l| l.trim() == "package.json");
    if force {
        let (code, _, err) = git(ctx, &["reset", "--hard", &format!("{remote}/{branch}")]).await?;
        if code != 0 { anyhow::bail!("git reset 失败: {err}"); }
    } else {
        let (code, _, err) = git(ctx, &["pull", "--no-rebase", &remote, &branch]).await?;
        if code != 0 { anyhow::bail!("git pull 失败: {err}"); }
    }
    edit_html(status_msg, "📦 正在安装依赖 (pnpm install)...").await?;
    let (code, _, err) = run_cmd("pnpm", &["install"], Some(&ctx.root), Duration::from_secs(1800)).await
        .map_err(|e| anyhow::anyhow!("pnpm install 执行失败（Rust 部署形态可能不适用）: {e}"))?;
    if code != 0 { anyhow::bail!("pnpm install 失败: {err}"); }
    edit_html(status_msg, "🔄 更新完成，正在重启进程...").await?;
    write_exit_msg(ctx, status_msg, Some("✅ 更新完成，耗时 {elapsedMs}ms")).await?;
    std::process::exit(0);
}

struct UpdatePlugin;
#[async_trait]
impl Plugin for UpdatePlugin {
    fn name(&self) -> &'static str { "update" }
    fn desc(&self) -> &'static str { "更新 Musegram" }
    fn commands(&self) -> &'static [&'static str] { &["update"] }
    fn builtin(&self) -> bool { true }
    async fn on_command(&self, ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
        update_cmd(ctx, cmd).await
    }
    async fn on_message(&self, ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
        update_on_message(ctx, msg).await
    }
    async fn on_start(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let ctx2 = ctx.clone();
        tokio::spawn(async move {
            flush_pending_reactions(&ctx2).await;
            resume_autofix(&ctx2).await;
        });
        Ok(())
    }
}

async fn update_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    match args.first().copied() {
        None | Some("-f") | Some("--force") => {
            let force = matches!(args.first().copied(), Some("-f") | Some("--force"));
            if let Err(e) = do_update_flow(ctx, cmd.msg, force).await {
                edit_html(cmd.msg, &format!("❌ 更新失败: {}", esc(&e.to_string()))).await?;
            }
            Ok(())
        }
        Some("ver") => update_ver(ctx, cmd).await,
        Some("auto") => {
            match args.get(1).copied() {
                None => edit_text(cmd.msg, &format!("自动更新: {}",
                    if auto_update_enabled() { "开启" } else { "关闭" })).await,
                Some("on") => { set_auto_update(true)?;
                    edit_text(cmd.msg, "✅ 自动更新已开启（监听 GitHubBot commit 通知）").await }
                Some("off") => { set_auto_update(false)?;
                    edit_text(cmd.msg, "自动更新已关闭").await }
                Some(other) => edit_text(cmd.msg, &format!("未知参数: {other}，用法: update auto [on|off]")).await,
            }
        }
        Some("autofix") => update_autofix(ctx, cmd).await,
        Some(sub) => edit_text(cmd.msg, &format!(
            "未知子命令: {sub}\n用法: update [-f] / update ver / update auto [on|off] / update autofix")).await,
    }
}

async fn update_ver(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    edit_html(cmd.msg, "🔍 正在检查版本...").await?;
    let version = musegram_version(&ctx.root);
    let mut text = format!("Musegram v{version}\n");
    match fetch_all(ctx).await {
        Ok(remote) => {
            let branch = remote_branch(ctx, &remote).await;
            let (_, out, _) = git(ctx, &["rev-list", "--count", &format!("HEAD..{remote}/{branch}")])
                .await.unwrap_or((-1, "0".into(), String::new()));
            let behind: i64 = out.trim().parse().unwrap_or(0);
            text += &if behind > 0 { format!("本体: 有 {behind} 个新提交可更新\n") }
                else { "本体: 已是最新\n".into() };
        }
        Err(e) => text += &format!("本体: 检查失败 ({e})\n"),
    }
    // 插件更新检查：assets/tpm/plugins.json 记录 url，github blob 转 raw 比对
    let records = ctx.store.get("assets/tpm/plugins.json");
    let mut checked = 0usize;
    let mut outdated: Vec<String> = Vec::new();
    if let Some(obj) = records.as_object() {
        for (name, rec) in obj {
            let Some(url) = rec.get("url").and_then(|v| v.as_str()) else { continue };
            let raw_url = url.replace("github.com", "raw.githubusercontent.com").replace("/blob/", "/");
            let local = ctx.root.join(format!("plugins/{name}.ts"));
            let Ok(local_text) = std::fs::read_to_string(&local) else { continue };
            checked += 1;
            if let Ok(resp) = ctx.http.get(&raw_url).timeout(Duration::from_secs(10)).send().await {
                if resp.status().is_success() {
                    if let Ok(remote_text) = resp.text().await {
                        if remote_text != local_text { outdated.push(name.clone()); }
                    }
                }
            }
        }
    }
    text += &if checked == 0 { "插件: 无可检查记录".to_string() }
        else if outdated.is_empty() { format!("插件: {checked} 个已是最新") }
        else { format!("插件: {} 个有更新: {}", outdated.len(), outdated.join(", ")) };
    edit_text(cmd.msg, &text).await
}

async fn update_autofix(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    edit_html(cmd.msg, "🔧 正在执行 autofix...").await?;
    let result: anyhow::Result<()> = async {
        // 删除 plugins/ 中与 src/plugin/ 重名的 .ts
        let mut removed = Vec::new();
        let builtin_dir = ctx.root.join("src/plugin");
        let plugins_dir = ctx.root.join("plugins");
        if builtin_dir.exists() && plugins_dir.exists() {
            for entry in std::fs::read_dir(&builtin_dir)? {
                let name = entry?.file_name().to_string_lossy().to_string();
                if name.ends_with(".ts") {
                    let dup = plugins_dir.join(&name);
                    if dup.exists() { std::fs::remove_file(&dup)?; removed.push(name); }
                }
            }
        }
        let remote = fetch_all(ctx).await?;
        let (code, _, err) = git(ctx, &["reset", "--hard", &format!("{remote}/main")]).await?;
        if code != 0 { anyhow::bail!("git reset 失败: {err}"); }
        let dir = home_dir().join(".musegram");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("autofix.json"), json!({
            "chatId": marked_id(cmd.msg.peer_id()).to_string(),
            "msgId": cmd.msg.id(), "startTime": now_ms(), "removed": removed,
        }).to_string())?;
        edit_html(cmd.msg, "🔄 autofix 完成，正在重启进程...").await?;
        write_exit_msg(ctx, cmd.msg, Some("✅ 修复成功，用时 {elapsedMs}ms")).await?;
        std::process::exit(0);
    }.await;
    if let Err(e) = result {
        edit_html(cmd.msg, &format!("❌ autofix 失败: {}", esc(&e.to_string()))).await?;
    }
    Ok(())
}
async fn resume_autofix(ctx: &Ctx) {
    let path = home_dir().join(".musegram/autofix.json");
    let Ok(s) = std::fs::read_to_string(&path) else { return };
    let _ = std::fs::remove_file(&path);
    let Ok(data) = serde_json::from_str::<Value>(&s) else { return };
    // 原版续跑 tpm 插件更新；tpm 组未接入，通知主人手动 update ver
    if let (Some(chat), Some(msg_id)) = (
        data.get("chatId").and_then(|v| v.as_str()).and_then(|x| x.parse::<i64>().ok()),
        data.get("msgId").and_then(|v| v.as_i64())) {
        let peer = if chat == ctx.me_id { Some(self_ref()) } else { peer_ref_from_marked(chat) };
        if let Some(peer) = peer {
            let _ = ctx.client.edit_message(peer, msg_id as i32,
                "✅ autofix 本体修复完成（插件自动更新依赖 tpm 组未接入，请手动检查插件更新）").await;
        }
    }
}

// GitHubBot commit 通知监听（user id 107550100 或 username githubbot）
static AUTO_UPDATING: AtomicBool = AtomicBool::new(false);
async fn update_on_message(ctx: &Ctx, msg: &Message) -> anyhow::Result<()> {
    if !auto_update_enabled() { return Ok(()); }
    let sender_id = msg.sender_id().map(|i| i.bare_id_unchecked()).unwrap_or(0);
    let sender_name = msg.sender().and_then(|p| p.name()).unwrap_or("").to_lowercase();
    if sender_id != 107550100 && sender_name != "githubbot" { return Ok(()); }
    let text = msg.text();
    let is_main = text.contains("EAlyce/Musegram") && !text.contains("Musegram-Plugins");
    let is_plugins = text.contains("Musegram-Plugins");
    if !is_main && !is_plugins { return Ok(()); }
    if AUTO_UPDATING.swap(true, Ordering::SeqCst) { return Ok(()); }
    let result: anyhow::Result<()> = async {
        if is_main {
            // reaction 意图先落盘，重启后 flush
            save_pending_reaction(msg);
            let peer = msg.peer_ref().await.map_err(|e| anyhow::anyhow!(e.to_string()))?.ok_or_else(|| anyhow::anyhow!("no peer"))?;
            let status = ctx.client.send_message(peer, "🔄 检测到 Musegram 新提交，自动更新中...").await?;
            do_update_flow(ctx, &status, false).await
        } else {
            // tpm updateAllPlugins 未接入
            anyhow::bail!("插件仓自动更新依赖 tpm 组，未接入")
        }
    }.await;
    AUTO_UPDATING.store(false, Ordering::SeqCst);
    if let Err(e) = result {
        tracing::warn!("auto update failed: {e}");
    }
    Ok(())
}
fn save_pending_reaction(msg: &Message) {
    let path = home_dir().join(".musegram/pending_reactions.json");
    let mut list: Vec<Value> = std::fs::read_to_string(&path).ok()
        .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    list.push(json!({"chatId": marked_id(msg.peer_id()).to_string(),
        "msgId": msg.id(), "time": now_ms()}));
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(&path, json!(list).to_string());
}
async fn flush_pending_reactions(ctx: &Ctx) {
    let path = home_dir().join(".musegram/pending_reactions.json");
    let Ok(s) = std::fs::read_to_string(&path) else { return };
    let _ = std::fs::remove_file(&path);
    let Ok(list) = serde_json::from_str::<Vec<Value>>(&s) else { return };
    for item in list {
        let time = item.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
        if now_ms() - time > 24 * 3600 * 1000 { continue; }
        let (Some(chat), Some(msg_id)) = (
            item.get("chatId").and_then(|v| v.as_str()).and_then(|x| x.parse::<i64>().ok()),
            item.get("msgId").and_then(|v| v.as_i64())) else { continue };
        let peer = if chat == ctx.me_id { Some(self_ref()) } else { peer_ref_from_marked(chat) };
        if let Some(peer) = peer {
            // ❤ 回退 👍
            if ctx.client.send_reactions(peer, msg_id as i32,
                InputReactions::emoticon("❤")).await.is_err() {
                let _ = ctx.client.send_reactions(peer, msg_id as i32,
                    InputReactions::emoticon("👍")).await;
            }
        }
    }
}

// ---------------------------------------------------------------- watchdog
// 配置 assets/watchdog/watchdog_config.json
// {enabled,email,ntfyTopic,heartbeatUrl,heartbeatIntervalMin}
fn watchdog_config(ctx: &Ctx) -> Value {
    let mut v = ctx.store.get("assets/watchdog/watchdog_config.json");
    if !v.is_object() { v = json!({}); }
    let defaults = json!({"enabled": false, "email": "", "ntfyTopic": "",
        "heartbeatUrl": "", "heartbeatIntervalMin": 5});
    for (k, d) in defaults.as_object().unwrap() {
        if v.get(k).is_none() { v[k] = d.clone(); }
    }
    v
}
fn watchdog_save(ctx: &Ctx, v: Value) -> anyhow::Result<()> {
    ctx.store.set("assets/watchdog/watchdog_config.json", v)
}
fn mask(s: &str) -> String {
    if s.is_empty() { return "未设置".into(); }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 4 { return "***".into(); }
    format!("{}***{}", chars[..2].iter().collect::<String>(),
        chars[chars.len() - 2..].iter().collect::<String>())
}
async fn watchdog_alert(ctx: &Ctx, title: &str, body: &str) {
    let cfg = watchdog_config(ctx);
    let email = cfg.get("email").and_then(|v| v.as_str()).unwrap_or("");
    if !email.is_empty() {
        // formsubmit.co ajax（零注册，首次需激活确认）
        let _ = ctx.http.post(format!("https://formsubmit.co/ajax/{email}"))
            .json(&json!({"subject": title, "message": body}))
            .timeout(Duration::from_secs(15)).send().await;
    }
    let topic = cfg.get("ntfyTopic").and_then(|v| v.as_str()).unwrap_or("");
    if !topic.is_empty() {
        let _ = ctx.http.post(format!("https://ntfy.sh/{topic}"))
            .header("Title", title).header("Priority", "4")
            .body(body.to_string()).timeout(Duration::from_secs(15)).send().await;
    }
    let _ = ctx.client.send_message(self_ref(), format!("🐶 {title}\n{body}")).await;
}
static WD_FAIL_STREAK: AtomicI64 = AtomicI64::new(0);
static WD_ALERTED: AtomicBool = AtomicBool::new(false);

plugin_struct!(WatchdogPlugin, "watchdog", "掉线看门狗", &["watchdog"], watchdog_cmd,
    start = watchdog_start);
async fn watchdog_start(ctx: &Ctx) -> anyhow::Result<()> {
    let ctx2 = ctx.clone();
    tokio::spawn(async move {
        let mut last_heartbeat = Instant::now() - Duration::from_secs(3600);
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let cfg = watchdog_config(&ctx2);
            // 外部心跳（独立于探活开关）
            let hb_url = cfg.get("heartbeatUrl").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let hb_min = cfg.get("heartbeatIntervalMin").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 60);
            if !hb_url.is_empty() && last_heartbeat.elapsed() >= Duration::from_secs(hb_min * 60) {
                last_heartbeat = Instant::now();
                let _ = ctx2.http.get(&hb_url).timeout(Duration::from_secs(15)).send().await;
            }
            // 每 5 分钟探活（以分钟计数近似：sleep 60s，5 轮一次）
            static TICK: AtomicI64 = AtomicI64::new(0);
            if TICK.fetch_add(1, Ordering::Relaxed) % 5 != 4 { continue; }
            if !cfg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) { continue; }
            match ctx2.client.get_me().await {
                Ok(_) => {
                    WD_FAIL_STREAK.store(0, Ordering::Relaxed);
                    if WD_ALERTED.swap(false, Ordering::SeqCst) {
                        watchdog_alert(&ctx2, "Musegram 已恢复在线",
                            &format!("时间: {}", fmt_cn_time(now_s()))).await;
                    }
                }
                Err(e) => {
                    let streak = WD_FAIL_STREAK.fetch_add(1, Ordering::Relaxed) + 1;
                    if streak >= 3 && !WD_ALERTED.swap(true, Ordering::SeqCst) {
                        watchdog_alert(&ctx2, "Musegram 掉线告警",
                            &format!("连续 {streak} 次探活失败: {e}\n时间: {}", fmt_cn_time(now_s()))).await;
                    }
                }
            }
        }
    });
    Ok(())
}
async fn watchdog_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    let mut cfg = watchdog_config(ctx);
    let in_saved = cmd.msg.peer_id().kind() == PeerKind::User
        && cmd.msg.peer_id().bare_id_unchecked() == ctx.me_id;
    let status = |cfg: &Value| format!(
        "🐶 看门狗状态\n开关: {}\n邮箱: {}\nntfy topic: {}\n心跳 URL: {}（每 {} 分钟）\n连续失败: {}",
        if cfg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) { "开启" } else { "关闭" },
        mask(cfg.get("email").and_then(|v| v.as_str()).unwrap_or("")),
        mask(cfg.get("ntfyTopic").and_then(|v| v.as_str()).unwrap_or("")),
        mask(cfg.get("heartbeatUrl").and_then(|v| v.as_str()).unwrap_or("")),
        cfg.get("heartbeatIntervalMin").and_then(|v| v.as_u64()).unwrap_or(5),
        WD_FAIL_STREAK.load(Ordering::Relaxed));
    let help = "用法: watchdog [on|off|email <邮箱>|ntfy gen|ntfy <topic>|heartbeat <URL> [分钟]|heartbeat off|test]\n设置类命令只能在收藏夹执行。";
    if args.is_empty() { return edit_text(cmd.msg, &format!("{}\n\n{}", status(&cfg), help)).await; }
    let setting = matches!(args[0], "on" | "off" | "email" | "ntfy" | "heartbeat");
    if setting && !in_saved {
        return edit_text(cmd.msg, "设置类命令只能在收藏夹执行").await;
    }
    match args[0] {
        "on" => { cfg["enabled"] = json!(true); watchdog_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("✅ 看门狗已开启\n{}", status(&cfg))).await }
        "off" => { cfg["enabled"] = json!(false); watchdog_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("看门狗已关闭\n{}", status(&cfg))).await }
        "email" => {
            let Some(email) = args.get(1) else { return edit_text(cmd.msg, help).await };
            if !email.contains('@') { return edit_text(cmd.msg, "邮箱格式无效").await; }
            cfg["email"] = json!(email); cfg["enabled"] = json!(true);
            watchdog_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!(
                "✅ 告警邮箱已设置并开启看门狗（formsubmit 首次需在邮箱确认激活）\n{}", status(&cfg))).await
        }
        "ntfy" => {
            if args.get(1).copied() == Some("gen") {
                let topic = format!("musegram-{}", uuid::Uuid::new_v4().simple());
                cfg["ntfyTopic"] = json!(topic); cfg["enabled"] = json!(true);
                watchdog_save(ctx, cfg.clone())?;
                let _ = ctx.client.send_message(self_ref(),
                    format!("ntfy topic: {topic}\n订阅: https://ntfy.sh/{topic}")).await;
                edit_text(cmd.msg, &format!("✅ ntfy topic 已生成并开启看门狗，完整 topic 已单独发到收藏夹\n{}",
                    status(&cfg))).await
            } else if let Some(topic) = args.get(1) {
                cfg["ntfyTopic"] = json!(topic); cfg["enabled"] = json!(true);
                watchdog_save(ctx, cfg.clone())?;
                edit_text(cmd.msg, &format!("✅ ntfy topic 已设置并开启看门狗\n{}", status(&cfg))).await
            } else { edit_text(cmd.msg, help).await }
        }
        "heartbeat" => {
            if args.get(1).copied() == Some("off") {
                cfg["heartbeatUrl"] = json!("");
                watchdog_save(ctx, cfg.clone())?;
                edit_text(cmd.msg, &format!("外部心跳已关闭\n{}", status(&cfg))).await
            } else if let Some(url) = args.get(1) {
                if !url.starts_with("http") { return edit_text(cmd.msg, "心跳 URL 无效").await; }
                cfg["heartbeatUrl"] = json!(url);
                if let Some(min) = args.get(2).and_then(|s| s.parse::<u64>().ok()) {
                    cfg["heartbeatIntervalMin"] = json!(min.clamp(1, 60));
                }
                watchdog_save(ctx, cfg.clone())?;
                edit_text(cmd.msg, &format!("✅ 外部心跳已设置\n{}", status(&cfg))).await
            } else { edit_text(cmd.msg, help).await }
        }
        "test" => {
            watchdog_alert(ctx, "Musegram 看门狗测试",
                &format!("时间: {}", fmt_cn_time(now_s()))).await;
            edit_text(cmd.msg, "✅ 测试告警已发送（邮箱/ntfy/收藏夹）").await
        }
        _ => edit_text(cmd.msg, &format!("{}\n\n{}", status(&cfg), help)).await,
    }
}

// ---------------------------------------------------------------- memory / status / sysinfo
fn health_config(ctx: &Ctx) -> Value {
    // assets/health/config.json（兼容旧 reload 目录）
    let mut v = ctx.store.get("assets/health/config.json");
    if !v.is_object() || v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        let old = ctx.store.get("assets/reload/config.json");
        if old.is_object() { v = old; }
    }
    if !v.is_object() { v = json!({}); }
    let defaults = json!({"leakfixEnabled": false, "memoryThreshold": 150, "rssThreshold": 512,
        "runtimeGrowthThreshold": 120, "baselineHeapUsed": null, "baselineRss": null,
        "baselineMode": "on-enable", "silentEnabled": false, "softStreak": 2, "hardStreak": 3,
        "actionCooldownMs": 900000, "busyDeferMaxMs": 300000, "lastActionAt": null, "configVersion": 2});
    for (k, d) in defaults.as_object().unwrap() {
        if v.get(k).is_none() { v[k] = d.clone(); }
    }
    v
}
fn health_save(ctx: &Ctx, v: Value) -> anyhow::Result<()> {
    ctx.store.set("assets/health/config.json", v)
}
fn rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|n| n.parse::<f64>().ok()))
        .map(|kb| kb / 1024.0).unwrap_or(0.0)
}
fn mem_total_mb() -> (f64, f64) {
    let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |k: &str| info.lines().find(|l| l.starts_with(k))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse::<f64>().ok()).map(|kb| kb / 1024.0).unwrap_or(0.0);
    (get("MemTotal:"), get("MemAvailable:"))
}
fn uptime_s() -> f64 {
    std::fs::read_to_string("/proc/uptime").ok()
        .and_then(|s| s.split_whitespace().next().and_then(|n| n.parse().ok())).unwrap_or(0.0)
}
fn process_uptime_s() -> f64 {
    // /proc/self/stat starttime（字段22，clock ticks）与系统 uptime 差
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let start_ticks: f64 = stat.rsplit(')').next()
        .and_then(|rest| rest.split_whitespace().nth(19))
        .and_then(|n| n.parse().ok()).unwrap_or(0.0);
    (uptime_s() - start_ticks / 100.0).max(0.0)
}
fn fmt_duration(sec: f64) -> String {
    let s = sec as u64;
    format!("{}天 {}时 {}分", s / 86400, (s % 86400) / 3600, (s % 3600) / 60)
}
fn bar(pct: f64) -> String {
    let filled = ((pct.clamp(0.0, 100.0) / 10.0).round() as usize).min(10);
    format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled))
}
fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}
fn os_release() -> String {
    std::fs::read_to_string("/etc/os-release").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("PRETTY_NAME="))
            .map(|l| l.trim_start_matches("PRETTY_NAME=").trim_matches('"').to_string()))
        .unwrap_or_else(|| "Linux".into())
}
fn kernel() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string()).unwrap_or_default()
}
fn load_avg() -> String {
    std::fs::read_to_string("/proc/loadavg").ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}
fn disk_info() -> (f64, f64) {
    // df -k / 解析（used,total GB）
    let out = std::process::Command::new("df").args(["-k", "/"]).output();
    if let Ok(o) = out {
        let s = String::from_utf8_lossy(&o.stdout);
        if let Some(line) = s.lines().nth(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 3 {
                let total = cols[1].parse::<f64>().unwrap_or(0.0) / 1048576.0;
                let used = cols[2].parse::<f64>().unwrap_or(0.0) / 1048576.0;
                return (used, total);
            }
        }
    }
    (0.0, 0.0)
}

const DEFAULT_TEMPLATE: &str = "{hostname} 系统状态\n系统: {os} ({arch})\n内核: {kernel}\nCPU: {cpu}\n负载: {loadaverage}\n内存: {mem}\n进程内存: {processmem}\n磁盘: {disk}\n运行: {uptime}\nMusegram: {musegram}";
fn status_template(ctx: &Ctx) -> String {
    let t = ctx.store.get("assets/status/config.json").get("template")
        .and_then(|v| v.as_str()).map(|s| s.to_string())
        .unwrap_or_else(|| DEFAULT_TEMPLATE.to_string());
    t.replace("{telebox}", "{musegram}")
}
fn render_status(ctx: &Ctx) -> String {
    let (total, avail) = mem_total_mb();
    let used = (total - avail).max(0.0);
    let rss = rss_mb();
    let (disk_used, disk_total) = disk_info();
    let cpu_model = std::fs::read_to_string("/proc/cpuinfo").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("model name"))
            .and_then(|l| l.split(':').nth(1)).map(|m| m.trim().to_string()))
        .unwrap_or_else(|| "unknown".into());
    let cores = std::fs::read_to_string("/proc/cpuinfo")
        .map(|s| s.matches("processor").count()).unwrap_or(0);
    let swap = {
        let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let get = |k: &str| info.lines().find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|n| n.parse::<f64>().ok()).map(|kb| kb / 1048576.0).unwrap_or(0.0);
        format!("{:.1}/{:.1} GB", get("SwapTotal:") - get("SwapFree:"), get("SwapTotal:"))
    };
    let mut t = status_template(ctx);
    let vars: Vec<(&str, String)> = vec![
        ("{hostname}", hostname()), ("{platform}", "linux".into()),
        ("{arch}", std::env::consts::ARCH.into()), ("{kernel}", kernel()),
        ("{locale}", std::env::var("LANG").unwrap_or_default()),
        ("{nodejs}", "N/A (Rust)".into()), ("{teleproto}", "grammers 0.12".into()),
        ("{musegram}", format!("v{}", musegram_version(&ctx.root))),
        ("{cpu}", format!("{cpu_model} x{cores}")),
        ("{processcpu}", format!("PID {}", std::process::id())),
        ("{mem}", format!("{:.0}/{:.0} MB {} {:.0}%", used, total,
            bar(if total > 0.0 { used / total * 100.0 } else { 0.0 }),
            if total > 0.0 { used / total * 100.0 } else { 0.0 })),
        ("{processmem}", format!("RSS {:.0} MB", rss)),
        ("{swap}", swap),
        ("{disk}", format!("{disk_used:.1}/{disk_total:.1} GB {}",
            bar(if disk_total > 0.0 { disk_used / disk_total * 100.0 } else { 0.0 }))),
        ("{network}", String::new()), ("{os}", os_release()),
        ("{loadaverage}", load_avg()),
        ("{packages}", String::new()), ("{init}", String::new()),
        ("{process}", format!("PID {}", std::process::id())),
        ("{uptime}", fmt_duration(uptime_s())),
        ("{scantime}", fmt_cn_time(now_s())),
    ];
    for (k, v) in vars { t = t.replace(k, &v); }
    t
}

static MEM_STREAK: AtomicI64 = AtomicI64::new(0);
plugin_struct!(MemoryPlugin, "memory", "内存守护与系统状态",
    &["memory", "status", "sysinfo"], memory_cmd, start = memory_start);
async fn memory_start(ctx: &Ctx) -> anyhow::Result<()> {
    let ctx2 = ctx.clone();
    tokio::spawn(async move {
        // 每 10 分钟采样；Rust 无 GC heap，heapUsed 近似 RSS；
        // GC/软重载/忙碌推迟无核心接口，简化为 streak+cooldown+通知+hard exit
        loop {
            tokio::time::sleep(Duration::from_secs(600)).await;
            let cfg = health_config(&ctx2);
            if !cfg.get("leakfixEnabled").and_then(|v| v.as_bool()).unwrap_or(false) { continue; }
            let rss = rss_mb();
            let heap_thr = cfg.get("memoryThreshold").and_then(|v| v.as_f64()).unwrap_or(150.0);
            let rss_thr = cfg.get("rssThreshold").and_then(|v| v.as_f64()).unwrap_or(512.0);
            let growth_thr = cfg.get("runtimeGrowthThreshold").and_then(|v| v.as_f64()).unwrap_or(120.0);
            let baseline = cfg.get("baselineRss").and_then(|v| v.as_f64());
            let over = rss > heap_thr || rss > rss_thr
                || baseline.map(|b| rss - b > growth_thr).unwrap_or(false);
            if !over { MEM_STREAK.store(0, Ordering::Relaxed); continue; }
            let streak = MEM_STREAK.fetch_add(1, Ordering::Relaxed) + 1;
            let soft = cfg.get("softStreak").and_then(|v| v.as_i64()).unwrap_or(2);
            let hard = cfg.get("hardStreak").and_then(|v| v.as_i64()).unwrap_or(3);
            let cooldown = cfg.get("actionCooldownMs").and_then(|v| v.as_i64()).unwrap_or(900000);
            let last = cfg.get("lastActionAt").and_then(|v| v.as_i64()).unwrap_or(0);
            if streak >= soft && now_ms() - last >= cooldown {
                let silent = cfg.get("silentEnabled").and_then(|v| v.as_bool()).unwrap_or(false);
                if !silent {
                    let _ = ctx2.client.send_message(self_ref(), format!(
                        "⚠️ 内存超阈值: RSS {:.0} MB（阈值 heap {:.0}/rss {:.0}），连续 {streak} 次",
                        rss, heap_thr, rss_thr)).await;
                }
                let mut cfg2 = cfg.clone();
                cfg2["lastActionAt"] = json!(now_ms());
                let _ = health_save(&ctx2, cfg2);
            }
            if streak >= hard {
                let _ = ctx2.client.send_message(self_ref(),
                    format!("🔄 内存持续超阈值（RSS {rss:.0} MB），重启进程")).await;
                std::process::exit(0);
            }
        }
    });
    Ok(())
}

async fn memory_cmd(ctx: &Ctx, cmd: Cmd<'_>) -> anyhow::Result<()> {
    if cmd.name == "status" {
        return edit_text(cmd.msg, &render_status(ctx)).await;
    }
    if cmd.name == "sysinfo" {
        let (total, avail) = mem_total_mb();
        let text = format!(
            "{}@{}\nOS: {}\nKernel: {}\nArch: {}\nUptime: {}\nLoad: {}\nMemory: {:.0}/{:.0} MB\nProcess RSS: {:.0} MB\nMusegram: v{} (Rust, grammers 0.12)",
            std::env::var("USER").unwrap_or_else(|_| "root".into()), hostname(),
            os_release(), kernel(), std::env::consts::ARCH, fmt_duration(uptime_s()),
            load_avg(), (total - avail).max(0.0), total, rss_mb(), musegram_version(&ctx.root));
        return edit_text(cmd.msg, &text).await;
    }
    let args: Vec<&str> = cmd.args.split_whitespace().collect();
    let mut cfg = health_config(ctx);
    let sub = args.first().copied().unwrap_or("");
    let health_text = |cfg: &Value| format!(
        "内存守护: {}\n阈值 heap/rss/growth: {}/{}/{} MB\n基线 RSS: {}（模式 {}）\n当前 RSS: {:.0} MB（heap 近似 RSS）\n静默: {}，soft/hard streak: {}/{}\n进程运行: {}",
        if cfg.get("leakfixEnabled").and_then(|v| v.as_bool()).unwrap_or(false) { "开启" } else { "关闭" },
        cfg.get("memoryThreshold").and_then(|v| v.as_f64()).unwrap_or(150.0),
        cfg.get("rssThreshold").and_then(|v| v.as_f64()).unwrap_or(512.0),
        cfg.get("runtimeGrowthThreshold").and_then(|v| v.as_f64()).unwrap_or(120.0),
        cfg.get("baselineRss").and_then(|v| v.as_f64())
            .map(|b| format!("{b:.0} MB")).unwrap_or_else(|| "未设置".into()),
        cfg.get("baselineMode").and_then(|v| v.as_str()).unwrap_or("on-enable"),
        rss_mb(),
        cfg.get("silentEnabled").and_then(|v| v.as_bool()).unwrap_or(false),
        cfg.get("softStreak").and_then(|v| v.as_i64()).unwrap_or(2),
        cfg.get("hardStreak").and_then(|v| v.as_i64()).unwrap_or(3),
        fmt_duration(process_uptime_s()));
    match sub {
        "" | "health" | "protect" => edit_text(cmd.msg, &format!(
            "{}\n\n子命令: on/off/set <heap|rss|growth> <MB>/reset/mode <safe|normal|aggressive>/silent on|off/baseline/template show|set|reset",
            health_text(&cfg))).await,
        "on" => {
            cfg["leakfixEnabled"] = json!(true);
            if cfg.get("baselineMode").and_then(|v| v.as_str()) == Some("on-enable") {
                cfg["baselineRss"] = json!(rss_mb());
                cfg["baselineHeapUsed"] = json!(rss_mb());
            }
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("✅ 内存守护已开启\n{}", health_text(&cfg))).await
        }
        "off" => {
            cfg["leakfixEnabled"] = json!(false);
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("内存守护已关闭\n{}", health_text(&cfg))).await
        }
        "set" => {
            let (Some(field), Some(val)) = (args.get(1), args.get(2).and_then(|s| s.parse::<f64>().ok())) else {
                return edit_text(cmd.msg, "用法: memory set <heap|rss|growth> <MB>").await;
            };
            let key = match *field {
                "heap" => "memoryThreshold", "rss" => "rssThreshold",
                "growth" => "runtimeGrowthThreshold",
                _ => return edit_text(cmd.msg, "用法: memory set <heap|rss|growth> <MB>").await,
            };
            cfg[key] = json!(val);
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("✅ {field} 阈值已设为 {val} MB\n{}", health_text(&cfg))).await
        }
        "reset" => {
            let defaults = json!({"memoryThreshold": 150, "rssThreshold": 512,
                "runtimeGrowthThreshold": 120, "softStreak": 2, "hardStreak": 3});
            for (k, v) in defaults.as_object().unwrap() { cfg[k] = v.clone(); }
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("✅ 已重置为 normal 预设\n{}", health_text(&cfg))).await
        }
        "mode" => {
            let preset = match args.get(1).copied() {
                Some("safe") => (120, 420, 80, 2, 3),
                Some("normal") => (150, 512, 120, 2, 3),
                Some("aggressive") => (220, 768, 180, 3, 4),
                _ => return edit_text(cmd.msg, "用法: memory mode <safe|normal|aggressive>").await,
            };
            cfg["memoryThreshold"] = json!(preset.0); cfg["rssThreshold"] = json!(preset.1);
            cfg["runtimeGrowthThreshold"] = json!(preset.2);
            cfg["softStreak"] = json!(preset.3); cfg["hardStreak"] = json!(preset.4);
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("✅ 已切换预设\n{}", health_text(&cfg))).await
        }
        "silent" => {
            match args.get(1).copied() {
                Some("on") => cfg["silentEnabled"] = json!(true),
                Some("off") => cfg["silentEnabled"] = json!(false),
                _ => return edit_text(cmd.msg, "用法: memory silent <on|off>").await,
            }
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &health_text(&cfg)).await
        }
        "baseline" => {
            cfg["baselineRss"] = json!(rss_mb());
            cfg["baselineHeapUsed"] = json!(rss_mb());
            cfg["baselineMode"] = json!("manual");
            health_save(ctx, cfg.clone())?;
            edit_text(cmd.msg, &format!("✅ 基线已记录\n{}", health_text(&cfg))).await
        }
        "template" => {
            match args.get(1).copied() {
                Some("show") | None => edit_text(cmd.msg, &format!(
                    "当前 status 模板:\n{}", status_template(ctx))).await,
                Some("reset") => {
                    ctx.store.set("assets/status/config.json", json!({"template": DEFAULT_TEMPLATE}))?;
                    edit_text(cmd.msg, "✅ status 模板已重置").await
                }
                Some("set") => {
                    match cmd.msg.get_reply().await? {
                        Some(reply) if !reply.text().is_empty() => {
                            ctx.store.set("assets/status/config.json",
                                json!({"template": reply.text()}))?;
                            edit_text(cmd.msg, "✅ status 模板已设置").await
                        }
                        _ => edit_text(cmd.msg, "请回复一条包含模板文本的消息后使用 memory template set").await,
                    }
                }
                _ => edit_text(cmd.msg, "用法: memory template [show|set|reset]").await,
            }
        }
        "lifecycle" | "stress" => edit_text(cmd.msg,
            "Rust 版无 Node runtime generation 概念，lifecycle/stress 不适用；内存守护见 memory health。").await,
        other => edit_text(cmd.msg, &format!("未知子命令: {other}\n{}", health_text(&cfg))).await,
    }
}
