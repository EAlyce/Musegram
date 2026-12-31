// 转写保留面：死代码为旧版 API/解析面预留，复杂类型与多参数为插件 trait 形状，
// 其余为风格类 lint（改动收益低于回归风险），逐项在此集中豁免。
#![allow(dead_code, clippy::type_complexity, clippy::too_many_arguments,
    clippy::manual_split_once, clippy::manual_map, clippy::manual_strip,
    clippy::redundant_closure, clippy::while_let_loop, clippy::needless_range_loop,
    clippy::chunks_exact_to_as_chunks, clippy::useless_format, clippy::manual_repeat_n,
    clippy::manual_checked_ops, irrefutable_let_patterns,
    clippy::needless_lifetimes, clippy::ptr_arg, clippy::field_reassign_with_default,
    clippy::empty_line_after_doc_comments, clippy::uninlined_format_args, unused_variables)]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod config;
mod kitt_js;
mod migrate;
mod panel;
mod panel_bot;
mod workbench;
mod plugin;
mod plugins;
mod session_convert;
mod store;

use config::{data_dir, prefixes, Config};
use grammers_client::update::Update;
use grammers_client::Client;
use grammers_mtsender::{SenderPool, UpdatesConfiguration};
use grammers_session::storages::SqliteSession;
use plugin::{Cmd, Ctx};
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).map(|a| a == "--version" || a == "-V").unwrap_or(false) {
        println!("Musegram {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // grammers message_box 的 "gap on update" 为正常 gap 恢复过程，
    // warn 级刷屏：该模块降级到 ERROR，其余 INFO。
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        use tracing_subscriber::Layer;
        let layer = tracing_subscriber::fmt::layer().with_filter(
            tracing_subscriber::filter::filter_fn(|meta| {
                meta.level() <= &tracing::Level::INFO
                    && !(meta.target().starts_with("grammers_session::message_box")
                        && meta.level() > &tracing::Level::ERROR)
            }),
        );
        tracing_subscriber::registry().with(layer).init();
    }
    let root = data_dir();
    let cfg = Config::load(&root);
    // 迁移在子进程执行：rusqlite 内置 SQLite 与 grammers session 的 libsql
    // 线程配置冲突，同进程先开旧库会使 libsql 初始化 panic。
    if std::env::var_os("MUSEGRAM_MIGRATE_ONLY").is_some() {
        let report = migrate::migrate_all(&store::Store::new(root.clone()));
        tracing::info!("{}", report.summary());
        return Ok(());
    }
    match std::env::current_exe() {
        Ok(exe) => {
            match std::process::Command::new(exe).env("MUSEGRAM_MIGRATE_ONLY", "1").status() {
                Ok(st) if st.success() => {}
                Ok(st) => tracing::warn!("migrate subprocess exited {st}"),
                Err(e) => tracing::warn!("migrate subprocess spawn failed: {e}"),
            }
        }
        Err(e) => tracing::warn!("current_exe failed, skip migrate: {e}"),
    }
    let api_id = cfg.api_id.ok_or_else(|| anyhow::anyhow!("config.json missing api_id"))?;
    let session_path = root.join("musegram.session");
    let session = Arc::new(SqliteSession::open(&session_path).await?);
    if !session_path.with_extension("session-journal").exists() {
        if let Some(s) = &cfg.session {
            if !s.is_empty() {
                match session_convert::teleproto_to_grammers(s) {
                    Ok(data) => { data.import_to(&*session).await.ok(); tracing::info!("imported teleproto session"); }
                    Err(e) => tracing::warn!("session import failed: {e}"),
                }
            }
        }
    }
    let SenderPool { runner, updates, handle } = SenderPool::new(Arc::clone(&session), api_id);
    let client = Client::new(handle.clone());
    let pool_task = tokio::spawn(runner.run());
    if !client.is_authorized().await? {
        let api_hash = cfg.api_hash.clone().ok_or_else(|| anyhow::anyhow!("config.json missing api_hash"))?;
        fn prompt(q: &str) -> String {
            use std::io::Write;
            print!("{q}"); std::io::stdout().flush().ok();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).ok();
            line.trim().to_string()
        }
        let phone = prompt("请输入手机号（国际格式）: ");
        let token = client.request_login_code(&phone, &api_hash).await?;
        let code = prompt("请输入验证码: ");
        match client.sign_in(&token, &code).await {
            Ok(_) => {}
            Err(grammers_client::SignInError::PasswordRequired(t)) => {
                let pw = prompt("请输入两步验证密码: ");
                client.check_password(t, pw.trim()).await?;
            }
            Err(e) => return Err(e.into()),
        }
        tracing::info!("signed in");
    }
    let me = client.get_me().await?;
    let me_id = me.id().bare_id_unchecked();
    tracing::info!("logged in as {} ({})", me.first_name().unwrap_or_default(), me_id);
    let (sync_tx, mut sync_rx) =
        tokio::sync::mpsc::channel::<tokio::sync::oneshot::Sender<()>>(8);
    let ctx = Ctx {
        client: client.clone(),
        store: store::Store::new(root.clone()),
        me_id,
        root: root.clone(),
        http: reqwest::Client::new(),
        panel_sent: Arc::new(std::sync::Mutex::new(plugin::PanelSent::default())),
        sync_tx: Some(sync_tx),
    };
    let registry = Arc::new(plugins::registry());
    tracing::info!("{} plugins loaded", registry.plugins.len());
    for p in &registry.plugins {
        // 未启用插件不跑 on_start（core/框架插件按 builtin 开关语义）
        if !plugin::plugin_enabled(&ctx.store, &ctx.root, p.as_ref()) {
            tracing::info!("{} disabled, skip on_start", p.name());
            continue;
        }
        let (p, c) = (p.clone(), ctx.clone());
        tokio::spawn(async move { if let Err(e) = p.on_start(&c).await { tracing::warn!("{} on_start: {e}", p.name()); } });
    }
    {
        let (c, r) = (ctx.clone(), registry.clone());
        tokio::spawn(async move { if let Err(e) = panel::serve(c, r).await { tracing::warn!("panel: {e}"); } });
        let c = ctx.clone();
        tokio::spawn(async move { panel_bot::run(c).await; });
    }
    let mut updates = client.stream_updates(updates, UpdatesConfiguration { catch_up: true }).await.map_err(|e| anyhow::anyhow!(e.to_string()))?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            // .restart 等 exit 前请求同步 update state，防重放
            ack = sync_rx.recv() => {
                if let Some(ack) = ack {
                    if let Err(e) = updates.sync_update_state().await {
                        tracing::warn!("sync_update_state failed: {e}");
                    }
                    let _ = ack.send(());
                }
            }
            upd = updates.next() => {
                let upd = upd?;
                if let Update::NewMessage(msg) = upd {
                    let (reg, c) = (registry.clone(), ctx.clone());
                    tokio::spawn(async move { handle_message(reg, c, msg.into_inner()).await; });
                }
            }
        }
    }
    updates.sync_update_state().await.ok();
    handle.quit();
    let _ = pool_task.await;
    Ok(())
}

async fn handle_message(reg: Arc<plugin::Registry>, ctx: Ctx, msg: grammers_client::message::Message) {
    // 命令身份只认主人固定 ID：sender 必须是 me_id 本人（频道身份同理比对 sender_id）
    let sender = msg.sender_id().map(|p| p.bare_id_unchecked());
    let text = msg.text().to_string();
    // 面板 run 自发指令抑制：面板已直接执行一次，主分发跳过防双执行。
    // 仅收藏夹（peer 为主人本人）自发消息参与匹配。
    if sender == Some(ctx.me_id)
        && msg.peer_id().bare_id_unchecked() == ctx.me_id
        && ctx.panel_sent.lock().unwrap().consume(&text, msg.id(), plugin::now_ms())
    {
        return;
    }
    if sender == Some(ctx.me_id) {
        // prefix 热生效：每条消息现读 .env/env（.prefix/面板改动立即生效）
        let prefs = prefixes(&ctx.root);
        // 最长前缀优先，避免 "." 抢在 ".." 前
        let mut prefs = prefs;
        prefs.sort_by_key(|p| std::cmp::Reverse(p.len()));
        for pref in &prefs {
            if let Some(rest) = text.strip_prefix(pref.as_str()) {
                // alias 分发生效：别名 -> 原命令（可多词、链式）
                let aliases = plugin::alias_list(&ctx.store);
                let (name, args) = plugin::resolve_alias(rest, &aliases);
                if let Some(p) = reg.find_command(&name) {
                    // 未启用插件命令不运行
                    if !plugin::plugin_enabled(&ctx.store, &ctx.root, p.as_ref()) {
                        tracing::info!("command {name} ignored: plugin {} disabled", p.name());
                        return;
                    }
                    // .restart 重放去重：已处理过的同一条命令消息不再执行
                    if name == "restart" {
                        let chat_id = msg.peer_id().bot_api_dialog_id()
                            .unwrap_or_else(|| msg.peer_id().bare_id_unchecked());
                        if plugin::restart_already_processed(&ctx.root, chat_id, msg.id()) {
                            tracing::warn!("restart replay ignored chat={chat_id} msg={}", msg.id());
                            return;
                        }
                    }
                    if let Err(e) = p.on_command(&ctx, Cmd { name: &name, args: &args, msg: &msg }).await {
                        tracing::warn!("command {name} failed: {e}");
                        let _ = ctx.reply(&msg, &format!("❌ {e}")).await;
                    }
                    return;
                }
            }
        }
    }
    for p in &reg.plugins {
        // 未启用插件 on_message 不运行
        if !plugin::plugin_enabled(&ctx.store, &ctx.root, p.as_ref()) { continue; }
        let (p, c, m) = (p.clone(), ctx.clone(), msg.clone());
        tokio::spawn(async move {
            if let Err(e) = p.on_message(&c, &m).await { tracing::debug!("{} on_message: {e}", p.name()); }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn registry_has_all_86_plugins() {
        let reg = crate::plugins::registry();
        assert_eq!(reg.plugins.len(), 86, "names: {:?}", reg.names());
        let mut names = reg.names();
        names.sort(); names.dedup();
        assert_eq!(names.len(), 86);
    }
    #[test]
    fn teleproto_session_converts() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let mut raw = vec![2u8, 149, 154, 167, 51, 0x05, 0xba];
        raw.extend_from_slice(&[7u8; 256]);
        let s = format!("1{}", STANDARD.encode(&raw));
        let data = crate::session_convert::teleproto_to_grammers(&s).unwrap();
        assert_eq!(data.home_dc, 2);
        assert_eq!(data.dc_options[&2].auth_key, Some([7u8; 256]));
    }
    #[test]
    fn find_command_no_name_fallback_for_declared_commands() {
        let reg = crate::plugins::registry();
        // .reload 入口已删除，只留 .restart
        assert!(reg.find_command("reload").is_none());
        assert_eq!(reg.find_command("restart").unwrap().name(), "reload");
        // 声明了 commands 的插件不再名字兜底
        assert!(reg.find_command("debug").is_none());
        assert!(reg.find_command("collectbot").is_none());
        assert!(reg.find_command("oxost").is_none());
        assert!(reg.find_command("sendLog").is_none());
        assert!(reg.find_command("sendlog").is_some());
        assert!(reg.find_command("0x0").is_some());
        // commands 为空的远程插件以插件名为命令
        assert!(reg.find_command("shift").is_some());
        assert!(reg.find_command("pmcaptcha").is_some());
    }
    #[test]
    fn store_roundtrip_jsonl() {
        let dir = std::env::temp_dir().join(format!("mg-test-{}", std::process::id()));
        let store = crate::store::Store::new(dir.clone());
        store.set("assets/x/panel_config.json", serde_json::json!({"a":1})).unwrap();
        assert_eq!(store.get("assets/x/panel_config.json")["a"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
