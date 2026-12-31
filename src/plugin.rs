use crate::store::Store;
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::Client;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

/// 面板自发指令消息抑制表：面板 run 先登记内容标记、发送后登记
/// 消息 ID，主分发命中任一即消费一条并跳过（防双执行）。
/// 内容标记解决 update 先于 send_message 返回到达的竞态；
/// 只对收藏夹（peer=主人）自发消息生效，条目 180 秒过期。
#[derive(Default)]
pub struct PanelSent {
    entries: VecDeque<PanelSentEntry>,
}
struct PanelSentEntry {
    text: String,
    msg_id: Option<i32>,
    at_ms: i64,
}
impl PanelSent {
    pub fn register_text(&mut self, text: &str, now_ms: i64) {
        self.prune(now_ms);
        self.entries.push_back(PanelSentEntry { text: text.to_string(), msg_id: None, at_ms: now_ms });
    }
    pub fn register_id(&mut self, text: &str, msg_id: i32, now_ms: i64) {
        self.prune(now_ms);
        if let Some(e) = self.entries.iter_mut().rev()
            .find(|e| e.text == text && e.msg_id.is_none()) {
            e.msg_id = Some(msg_id);
            e.at_ms = now_ms;
        } else {
            self.entries.push_back(PanelSentEntry { text: text.to_string(), msg_id: Some(msg_id), at_ms: now_ms });
        }
    }
    /// 命中则消费一条并返回 true。msg_id 已登记时按 ID 精确匹配，
    /// 尚未登记 ID 的条目按内容匹配（竞态窗口）。
    pub fn consume(&mut self, text: &str, msg_id: i32, now_ms: i64) -> bool {
        self.prune(now_ms);
        if let Some(pos) = self.entries.iter().position(|e| e.msg_id == Some(msg_id)) {
            self.entries.remove(pos);
            return true;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.msg_id.is_none() && e.text == text) {
            self.entries.remove(pos);
            return true;
        }
        false
    }
    fn prune(&mut self, now_ms: i64) {
        self.entries.retain(|e| now_ms - e.at_ms < 180_000);
        while self.entries.len() > 64 { self.entries.pop_front(); }
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Clone)]
pub struct Ctx {
    pub client: Client,
    pub store: Store,
    pub me_id: i64,
    pub root: std::path::PathBuf,
    pub http: reqwest::Client,
    /// 面板自发消息抑制表（panel run 与主分发共享）
    pub panel_sent: Arc<Mutex<PanelSent>>,
    /// 请求主循环 sync_update_state 的通道（.restart exit 前用）；
    /// 主循环回 ack 后才返回。无主循环时（测试）为 None。
    pub sync_tx: Option<tokio::sync::mpsc::Sender<tokio::sync::oneshot::Sender<()>>>,
}
impl Ctx {
    pub async fn reply(&self, msg: &Message, text: &str) -> anyhow::Result<Message> {
        Ok(msg.reply(text).await?)
    }
    pub async fn edit_or_reply(&self, msg: &Message, text: &str) -> anyhow::Result<()> {
        if msg.outgoing() && msg.edit(text).await.is_ok() { return Ok(()); }
        msg.reply(text).await?;
        Ok(())
    }
    /// exit 前把 update state 同步落盘，防止重启后 catch_up 重放
    /// 已处理命令（如 .restart 无限重启）。超时/无通道时不阻塞退出，
    /// 另有 restart 消息去重记录兜底。
    pub async fn sync_updates(&self) {
        let Some(tx) = &self.sync_tx else { return };
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        if tx.send(ack_tx).await.is_ok() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ack_rx).await;
        }
    }
}

pub struct Cmd<'a> {
    pub name: &'a str,
    pub args: &'a str,
    pub msg: &'a Message,
}

#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn desc(&self) -> &'static str { "" }
    fn commands(&self) -> &'static [&'static str] { &[] }
    fn alias(&self) -> Option<&'static str> { None }
    fn builtin(&self) -> bool { false }
    fn help(&self) -> String { format!(".{} {}", self.name(), self.desc()) }
    async fn on_command(&self, _ctx: &Ctx, _cmd: Cmd<'_>) -> anyhow::Result<()> { Ok(()) }
    async fn on_message(&self, _ctx: &Ctx, _msg: &Message) -> anyhow::Result<()> { Ok(()) }
    async fn on_start(&self, _ctx: &Ctx) -> anyhow::Result<()> { Ok(()) }
}

pub struct Registry { pub plugins: Vec<Arc<dyn Plugin>> }
impl Registry {
    /// 命令分发只认设计内命令：commands() + alias()；
    /// commands 为空的插件以插件名为其唯一命令（远程插件惯例）。
    /// 不再对声明了 commands 的插件做名字兜底（如 .reload、
    /// .debug、.collectbot、.oxost、.sendLog 不再误触发）。
    pub fn find_command(&self, name: &str) -> Option<Arc<dyn Plugin>> {
        self.plugins.iter().find(|p| {
            p.commands().contains(&name)
                || p.alias() == Some(name)
                || (p.commands().is_empty() && p.name() == name)
        }).cloned()
    }
    pub fn names(&self) -> Vec<&'static str> { self.plugins.iter().map(|p| p.name()).collect() }
}

// ───────────────────────── 插件启停状态（统一格式） ─────────────────────────
//
// 远程插件三态统一存 assets/tpm/state.json（Store 映射 .jsonl），
// 面板与 .tpm 命令共用同一规范格式，互不覆盖：
//   {"plugins": {"<name>": {"state": "enabled|disabled|uninstalled", ...}},
//    "sources": [...],
//    "installed": ["<enabled|disabled 的名字>"],
//    "enabled": ["<enabled 的名字>"]}
// plugins 是权威记录（保留 version/pendingState 等附加字段），
// installed/enabled 数组由 plugins 派生同步（兼容旧 .tpm 读法）。
// 读取时合并两种旧格式：面板旧 {plugins:{...}} 与 .tpm 旧
// {installed:[],enabled:[]}，任一来源的记录都保留。
// 未记录的远程插件默认启用（编译内置、面板旧默认 installed，
// 避免升级后现行插件被误关）；显式 disabled/uninstalled 才停用。
//
// 内置插件开关存 assets/builtin/config.json {enabled:[],disabled:[]}
// （旧语义）：core 始终启用；auto/self_use 类默认关、须在 enabled
// 名单；其余默认开、disabled 名单关。

pub const TPM_STATE: &str = "assets/tpm/state.json";
pub const BUILTIN_CFG: &str = "assets/builtin/config.json";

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
pub fn builtin_info(name: &str) -> Option<&'static (&'static str, &'static str, bool, bool, bool)> {
    BUILTINS.iter().find(|b| b.0 == name)
}

fn arr_strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}

/// 把任意旧格式 tpm state 规范化为统一格式（纯函数，可测）。
pub fn normalize_tpm_state(mut v: Value) -> Value {
    if !v.is_object() { v = json!({}); }
    let mut plugins = v.get("plugins").and_then(|p| p.as_object()).cloned().unwrap_or_default();
    let pre_existing: HashSet<String> = plugins.keys().cloned().collect();
    // 合并旧 .tpm 数组格式：enabled 优先于 installed。
    // 历史不一致文件（plugins 记录与数组冲突）以 plugins 记录为准
    // （面板与新 .tpm 都写 plugins），避免面板刚 disable 又被
    // 旧数组翻回 enabled；规范格式下两者恒一致。
    for name in arr_strs(v.get("installed")) {
        plugins.entry(name).or_insert_with(|| json!({"state": "disabled"}));
    }
    for name in arr_strs(v.get("enabled")) {
        let was_recorded = pre_existing.contains(&name);
        let e = plugins.entry(name).or_insert_with(|| json!({}));
        if !e.is_object() { *e = json!({}); }
        if !was_recorded || e.get("state").and_then(|s| s.as_str()).is_none() {
            e["state"] = json!("enabled");
        }
    }
    // 清理非法 state
    for (_, rec) in plugins.iter_mut() {
        if !rec.is_object() { *rec = json!({"state": "disabled"}); }
        match rec.get("state").and_then(|s| s.as_str()) {
            Some("enabled") | Some("disabled") | Some("uninstalled") => {}
            _ => { rec["state"] = json!("disabled"); }
        }
    }
    let mut installed: Vec<String> = plugins.iter()
        .filter(|(_, r)| r["state"] != "uninstalled")
        .map(|(n, _)| n.clone()).collect();
    let mut enabled: Vec<String> = plugins.iter()
        .filter(|(_, r)| r["state"] == "enabled")
        .map(|(n, _)| n.clone()).collect();
    installed.sort(); enabled.sort();
    let sources = if v.get("sources").map(|s| s.is_array()).unwrap_or(false) {
        v["sources"].clone()
    } else { json!([]) };
    // 保留未知顶层字段，避免覆盖其他写入方的数据
    let mut out = v.as_object().cloned().unwrap_or_default();
    out.insert("plugins".into(), Value::Object(plugins));
    out.insert("sources".into(), sources);
    out.insert("installed".into(), json!(installed));
    out.insert("enabled".into(), json!(enabled));
    Value::Object(out)
}

pub fn tpm_state(store: &Store) -> Value {
    normalize_tpm_state(store.get(TPM_STATE))
}
/// 记录中的三态；未记录返回 None（远程插件默认启用）。
pub fn tpm_recorded_state(state: &Value, name: &str) -> Option<&'static str> {
    match state.get("plugins").and_then(|p| p.get(name))
        .and_then(|r| r.get("state")).and_then(|s| s.as_str()) {
        Some("enabled") => Some("enabled"),
        Some("disabled") => Some("disabled"),
        Some("uninstalled") => Some("uninstalled"),
        _ => None,
    }
}
/// 在规范 state 上设置某插件三态（保留附加字段），返回规范化结果。
pub fn tpm_set_state(mut state: Value, name: &str, st: &str) -> Value {
    state = normalize_tpm_state(state);
    if let Some(plugins) = state["plugins"].as_object_mut() {
        let e = plugins.entry(name.to_string()).or_insert_with(|| json!({}));
        if !e.is_object() { *e = json!({}); }
        e["state"] = json!(st);
        e["updatedAt"] = json!(now_ms());
    }
    normalize_tpm_state(state)
}
/// 原子地改 tpm state：Store::update 内读-改-写，面板与 .tpm 共用。
pub fn tpm_update<F: FnOnce(&mut Value)>(store: &Store, f: F) -> anyhow::Result<Value> {
    store.update(TPM_STATE, |v| {
        let mut state = normalize_tpm_state(v.clone());
        f(&mut state);
        *v = normalize_tpm_state(state);
    })
}

pub fn builtin_cfg(store: &Store, root: &std::path::Path) -> Value {
    let mut v = store.get(BUILTIN_CFG);
    if !v.is_object() { v = json!({}); }
    // 一次性迁移（对齐原版）：已有安装且未迁移时，auto 非自用内置保持开启。
    if v.get("autoDefaultsMigrated").and_then(|x| x.as_bool()) != Some(true) {
        let existing = root.join("config.json").exists()
            || std::fs::read_dir(root.join("assets"))
                .map(|mut d| d.any(|e| e.map(|e| e.file_name() != "builtin").unwrap_or(false)))
                .unwrap_or(false);
        if existing {
            let mut disabled: Vec<String> = arr_strs(v.get("disabled"));
            let mut enabled = arr_strs(v.get("enabled"));
            // 旧面板把内置开关误写进 tpm state：迁移时导入，保留用户
            // 在面板上的实际启停（collectbot 等自用内置不被误关）。
            let tpm = tpm_state(store);
            for b in BUILTINS {
                match tpm_recorded_state(&tpm, b.0) {
                    Some("enabled") if !b.2 => {
                        disabled.retain(|x| x != b.0);
                        if (b.3 || b.4) && !enabled.iter().any(|x| x == b.0) {
                            enabled.push(b.0.to_string());
                        }
                    }
                    Some("disabled") | Some("uninstalled") if !b.2 => {
                        enabled.retain(|x| x != b.0);
                        if !(b.3 || b.4) && !disabled.iter().any(|x| x == b.0) {
                            disabled.push(b.0.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let disabled_set: HashSet<String> = disabled.iter().cloned().collect();
            for b in BUILTINS {
                if b.3 && !b.2 && !b.4 && !disabled_set.contains(b.0)
                    && tpm_recorded_state(&tpm, b.0).is_none()
                    && !enabled.iter().any(|x| x == b.0) {
                    enabled.push(b.0.to_string());
                }
            }
            if let Some(o) = v.as_object_mut() {
                o.insert("enabled".into(), json!(enabled));
                o.insert("disabled".into(), json!(disabled));
                o.insert("autoDefaultsMigrated".into(), json!(true));
            }
            let _ = store.set(BUILTIN_CFG, v.clone());
        }
    }
    v
}
pub fn builtin_enabled_cfg(cfg: &Value, name: &str) -> bool {
    let Some(info) = builtin_info(name) else { return false };
    if info.2 { return true; }
    let disabled = arr_strs(cfg.get("disabled"));
    let enabled = arr_strs(cfg.get("enabled"));
    if disabled.iter().any(|x| x == name) { return false; }
    if info.3 || info.4 { return enabled.iter().any(|x| x == name); }
    true
}
pub fn builtin_enabled(store: &Store, root: &std::path::Path, name: &str) -> bool {
    builtin_enabled_cfg(&builtin_cfg(store, root), name)
}
pub fn set_builtin_enabled(store: &Store, root: &std::path::Path, name: &str, enable: bool) -> anyhow::Result<()> {
    let info = builtin_info(name).ok_or_else(|| anyhow::anyhow!("不是内置插件: {name}"))?;
    if info.2 { anyhow::bail!("插件 {name} 为核心内置，始终启用"); }
    // 先触发迁移（可能写文件），再原子更新
    let _ = builtin_cfg(store, root);
    store.update(BUILTIN_CFG, |cfg| {
        if !cfg.is_object() { *cfg = json!({}); }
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
    })?;
    Ok(())
}

/// 插件当前是否启用（主分发门禁）：内置查 builtin 开关，
/// 远程查 tpm 三态（未记录默认启用，显式 disabled/uninstalled 停用）。
pub fn plugin_enabled(store: &Store, root: &std::path::Path, p: &dyn Plugin) -> bool {
    if p.builtin() || builtin_info(p.name()).is_some() {
        return builtin_enabled(store, root, p.name());
    }
    let state = tpm_state(store);
    tpm_recorded_state(&state, p.name()) != Some("disabled")
        && tpm_recorded_state(&state, p.name()) != Some("uninstalled")
}

// ───────────────────────── alias 解析 ─────────────────────────

/// alias 表：assets/alias/alias.json
/// {"aliases":[{"original":别名,"final":原命令}]}（.alias 命令写入格式）。
/// 兼容旧 map 形状 {"aliases":{别名:原命令}} 与平铺 map。
pub fn alias_list(store: &Store) -> Vec<(String, String)> {
    let v = store.get("assets/alias/alias.json");
    parse_alias_value(&v)
}
pub fn parse_alias_value(v: &Value) -> Vec<(String, String)> {
    if let Some(arr) = v.get("aliases").and_then(|a| a.as_array()) {
        return arr.iter().filter_map(|r| {
            Some((r.get("original")?.as_str()?.to_string(),
                  r.get("final")?.as_str()?.to_string()))
        }).collect();
    }
    let map = v.get("aliases").and_then(|a| a.as_object())
        .or_else(|| v.as_object());
    match map {
        Some(m) => m.iter()
            .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
            .collect(),
        None => vec![],
    }
}
/// 把命令文本（前缀之后）按 alias 表解析：最长别名优先匹配，
/// 别名与原命令均可多词；原命令的后续词并入 args。
/// 返回 (命令名, args)；无别名命中时按首词切分。链式别名最多 5 跳防环。
pub fn resolve_alias(rest: &str, aliases: &[(String, String)]) -> (String, String) {
    let mut text = rest.trim().to_string();
    for _ in 0..5 {
        let mut best: Option<&(String, String)> = None;
        for a in aliases {
            if a.0.is_empty() { continue; }
            let hit = text == a.0
                || text.strip_prefix(a.0.as_str())
                    .map(|r| r.starts_with(char::is_whitespace)).unwrap_or(false);
            if hit && best.map(|b| a.0.len() > b.0.len()).unwrap_or(true) {
                best = Some(a);
            }
        }
        let Some((alias, target)) = best else { break };
        let suffix = text[alias.len()..].trim();
        text = if suffix.is_empty() { target.clone() } else { format!("{target} {suffix}") };
    }
    let mut parts = text.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").to_string();
    let args = parts.next().unwrap_or("").trim().to_string();
    (name, args)
}

// ───────────────────────── restart 去重 ─────────────────────────

const RESTART_PROCESSED: &str = "temp/exit/restart-processed.json";
/// 已处理的 .restart 命令消息（chat marked id + message id）记录，
/// 防 catch_up 重放导致无限重启。保留最近 50 条。
pub fn restart_already_processed(root: &std::path::Path, chat_id: i64, msg_id: i32) -> bool {
    let Ok(text) = std::fs::read_to_string(root.join(RESTART_PROCESSED)) else { return false };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return false };
    v.as_array().map(|arr| arr.iter().any(|r|
        r.get("chatId").and_then(|x| x.as_i64()) == Some(chat_id)
            && r.get("messageId").and_then(|x| x.as_i64()) == Some(msg_id as i64)
    )).unwrap_or(false)
}
pub fn record_restart_processed(root: &std::path::Path, chat_id: i64, msg_id: i32) {
    let path = root.join(RESTART_PROCESSED);
    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
    let mut arr: Vec<Value> = std::fs::read_to_string(&path).ok()
        .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    arr.retain(|r| !(r.get("chatId").and_then(|x| x.as_i64()) == Some(chat_id)
        && r.get("messageId").and_then(|x| x.as_i64()) == Some(msg_id as i64)));
    arr.push(json!({"chatId": chat_id, "messageId": msg_id, "time": now_ms()}));
    if arr.len() > 50 { arr.drain(..arr.len() - 50); }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, json!(arr).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_sent_suppresses_once_by_id_or_text() {
        let mut s = PanelSent::default();
        // 竞态：update 先于 ID 登记到达，按内容消费
        s.register_text(".ping", 1000);
        assert!(s.consume(".ping", 42, 1100));
        assert!(!s.consume(".ping", 42, 1200));
        // 正常：ID 登记后按 ID 消费，内容相同但 ID 不同不误杀
        s.register_text(".ping", 2000);
        s.register_id(".ping", 43, 2100);
        assert!(!s.consume(".ping", 44, 2200));
        assert!(s.consume(".ping", 43, 2300));
        assert!(!s.consume(".ping", 43, 2400));
        // 过期不消费
        s.register_text(".help", 3000);
        assert!(!s.consume(".help", 50, 3000 + 181_000));
    }

    #[test]
    fn tpm_state_unifies_panel_and_command_formats() {
        // 旧 .tpm 数组格式 -> 规范格式
        let v = normalize_tpm_state(json!({"installed": ["shift", "pmcaptcha"], "enabled": ["shift"]}));
        assert_eq!(tpm_recorded_state(&v, "shift"), Some("enabled"));
        assert_eq!(tpm_recorded_state(&v, "pmcaptcha"), Some("disabled"));
        assert_eq!(v["installed"], json!(["pmcaptcha", "shift"]));
        assert_eq!(v["enabled"], json!(["shift"]));
        // 面板格式 -> 数组同步，附加字段保留
        let v = normalize_tpm_state(json!({
            "plugins": {"git": {"state": "enabled", "version": "1.2"}},
            "sources": [{"id": "custom-1"}],
        }));
        assert_eq!(v["enabled"], json!(["git"]));
        assert_eq!(v["plugins"]["git"]["version"], "1.2");
        assert_eq!(v["sources"][0]["id"], "custom-1");
        // 两边同时存在且冲突：plugins 记录为准，不被旧数组翻回
        let v = normalize_tpm_state(json!({
            "plugins": {"shift": {"state": "disabled", "updatedAt": 9}},
            "installed": ["shift"], "enabled": ["shift"],
        }));
        assert_eq!(tpm_recorded_state(&v, "shift"), Some("disabled"));
        assert_eq!(v["enabled"], json!([]));
        // set_state 保留 sources 与附加字段
        let v = tpm_set_state(v, "shift", "uninstalled");
        assert_eq!(tpm_recorded_state(&v, "shift"), Some("uninstalled"));
        assert_eq!(v["installed"], json!([]));
        // 未记录 = None（默认启用）
        assert_eq!(tpm_recorded_state(&v, "weather"), None);
    }

    #[test]
    fn builtin_enabled_semantics() {
        let cfg = json!({"enabled": ["collectbot", "kitt"], "disabled": ["exec"]});
        assert!(builtin_enabled_cfg(&cfg, "help"));       // core
        assert!(builtin_enabled_cfg(&cfg, "reload"));     // core
        assert!(builtin_enabled_cfg(&cfg, "collectbot")); // auto/self 已启用
        assert!(builtin_enabled_cfg(&cfg, "kitt"));       // auto 已启用
        assert!(!builtin_enabled_cfg(&cfg, "sudo"));     // auto 未启用
        assert!(!builtin_enabled_cfg(&cfg, "dig"));      // self_use 未启用
        assert!(!builtin_enabled_cfg(&cfg, "exec"));     // disabled 名单
        assert!(builtin_enabled_cfg(&cfg, "ping"));      // 普通默认开
        assert!(builtin_enabled_cfg(&cfg, "leech"));
    }

    #[test]
    fn alias_resolve_multiword_and_chain() {
        let aliases = vec![
            ("a".to_string(), "aban ban".to_string()),
            ("my cmd".to_string(), "ping".to_string()),
            ("x".to_string(), "a".to_string()),
        ];
        assert_eq!(resolve_alias("a 123", &aliases), ("aban".into(), "ban 123".into()));
        assert_eq!(resolve_alias("my cmd now", &aliases), ("ping".into(), "now".into()));
        assert_eq!(resolve_alias("x 9", &aliases), ("aban".into(), "ban 9".into()));
        assert_eq!(resolve_alias("ping", &aliases), ("ping".into(), "".into()));
        // 别名是另一命令名的前缀时不误匹配
        assert_eq!(resolve_alias("abc", &aliases), ("abc".into(), "".into()));
    }

    #[test]
    fn alias_parse_array_and_map() {
        let v = json!({"aliases": [{"original": "a", "final": "ping"}]});
        assert_eq!(parse_alias_value(&v), vec![("a".to_string(), "ping".to_string())]);
        let v = json!({"aliases": {"a": "ping"}});
        assert_eq!(parse_alias_value(&v), vec![("a".to_string(), "ping".to_string())]);
    }

    #[test]
    fn restart_dedup_record() {
        let dir = std::env::temp_dir().join(format!("mg-restart-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!restart_already_processed(&dir, 100, 7));
        record_restart_processed(&dir, 100, 7);
        assert!(restart_already_processed(&dir, 100, 7));
        assert!(!restart_already_processed(&dir, 100, 8));
        assert!(!restart_already_processed(&dir, 200, 7));
        let _ = std::fs::remove_dir_all(dir);
    }
}
