#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod config;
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
    tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).init();
    let root = data_dir();
    let cfg = Config::load(&root);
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
    let ctx = Ctx {
        client: client.clone(),
        store: store::Store::new(root.clone()),
        me_id,
        root: root.clone(),
        http: reqwest::Client::new(),
    };
    let registry = Arc::new(plugins::registry());
    tracing::info!("{} plugins loaded", registry.plugins.len());
    for p in &registry.plugins {
        let (p, c) = (p.clone(), ctx.clone());
        tokio::spawn(async move { if let Err(e) = p.on_start(&c).await { tracing::warn!("{} on_start: {e}", p.name()); } });
    }
    {
        let (c, r) = (ctx.clone(), registry.clone());
        tokio::spawn(async move { if let Err(e) = panel::serve(c, r).await { tracing::warn!("panel: {e}"); } });
        let c = ctx.clone();
        tokio::spawn(async move { panel_bot::run(c).await; });
    }
    let prefs = prefixes(&root);
    let mut updates = client.stream_updates(updates, UpdatesConfiguration { catch_up: true }).await.map_err(|e| anyhow::anyhow!(e.to_string()))?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            upd = updates.next() => {
                let upd = upd?;
                if let Update::NewMessage(msg) = upd {
                    let (reg, c, prefs) = (registry.clone(), ctx.clone(), prefs.clone());
                    tokio::spawn(async move { handle_message(reg, c, prefs, msg.into_inner()).await; });
                }
            }
        }
    }
    updates.sync_update_state().await.ok();
    handle.quit();
    let _ = pool_task.await;
    Ok(())
}

async fn handle_message(reg: Arc<plugin::Registry>, ctx: Ctx, prefs: Vec<String>, msg: grammers_client::message::Message) {
    // 命令身份只认主人固定 ID：sender 必须是 me_id 本人（频道身份同理比对 sender_id）
    let sender = msg.sender_id().map(|p| p.bare_id_unchecked());
    let text = msg.text().to_string();
    if sender == Some(ctx.me_id) {
        for pref in &prefs {
            if let Some(rest) = text.strip_prefix(pref.as_str()) {
                let mut parts = rest.splitn(2, char::is_whitespace);
                let name = parts.next().unwrap_or("");
                let args = parts.next().unwrap_or("").trim();
                if let Some(p) = reg.find_command(name) {
                    if let Err(e) = p.on_command(&ctx, Cmd { name, args, msg: &msg }).await {
                        tracing::warn!("command {name} failed: {e}");
                        let _ = ctx.reply(&msg, &format!("❌ {e}")).await;
                    }
                    return;
                }
            }
        }
    }
    for p in &reg.plugins {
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
    fn store_roundtrip_jsonl() {
        let dir = std::env::temp_dir().join(format!("mg-test-{}", std::process::id()));
        let store = crate::store::Store::new(dir.clone());
        store.set("assets/x/panel_config.json", serde_json::json!({"a":1})).unwrap();
        assert_eq!(store.get("assets/x/panel_config.json")["a"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
