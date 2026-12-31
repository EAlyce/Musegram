//! 旧版（TypeScript / better-sqlite3）SQLite 数据 -> Rust Store JSON 自动迁移。
//!
//! 覆盖旧库（路径相对数据根目录，与旧版 createDirectoryInAssets 一致）：
//!   assets/alias/alias.db       aliases(original, final)
//!   assets/sendlog/sendlog.db   config(key, value)
//!   assets/sudo/sudo.db         users(uid, username), chats(id, name)
//!   assets/sure/sure.db         users, chats, msgs(id, msg, redirect)
//!   assets/keyword/keyword.db   keyword_tasks, keyword_alias, keyword_meta
//!   assets/lottery/lottery.db   lottery_config, lottery_participants,
//!                               lottery_winners, prize_warehouse, lottery_state
//!   assets/leech/leech.db       leech_jobs, leech_messages, leech_actions
//!   assets/shift/shift.db       shift_rules, shift_stats,
//!                               shift_backups?, shift_config?（后两表按需建）
//!   assets/autodel/autodel.db   autodel_settings(chat_id, seconds)
//!
//! 不迁移（原文件原样保留，报告中标注）：
//!   assets/convert/gemini_config.db —— Rust 版 convert 仍经 python3 直读该库，
//!     迁走会丢 Gemini API Key；assets/speedlink/servers.db —— speedlink 未实现，
//!     且 credentials 为 AES 加密串、无 JSON 消费方，留待其实现时直读。
//!
//! 幂等设计：
//!   1. 合并而非覆盖：目标 JSON 已有记录（按主键）优先，旧库行只补缺失，
//!      因此重复运行、或把备份 .db 放回原位再跑，都不会产生重复行。
//!   2. 迁移成功（JSON 已落盘）后旧库改名为 `<db>.migrated-<毫秒>` 备份
//!      （含 -wal/-shm/-journal），下次启动无 .db 直接跳过；与旧版 shift
//!      migrateToLowdb 的改名备份行为一致。回滚旧版时把备份改回原名即可。
//!   3. 单库失败（损坏/非 SQLite）只记录该库失败、不改名、不阻断其他库与启动。
//!   4. 旧表缺失（更早版本未建表）按 0 行处理，不报错。
//!
//! 需要依赖（Cargo.toml）：rusqlite = { version = "0.32", features = ["bundled"] }
//! main.rs 调用点：mod migrate; 且在构造 Ctx / 启动插件之前
//!   let report = migrate::migrate_all(&store::Store::new(root.clone()));
//!   tracing::info!("{}", report.summary());

use crate::store::Store;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Migrated,
    /// 无旧库（全新安装或已迁移）或明确不迁移，附原因
    Skipped(String),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TableReport {
    pub table: String,
    pub read: usize,
    pub inserted: usize,
}

#[derive(Debug, Clone)]
pub struct DbReport {
    pub name: &'static str,
    pub db_rel: &'static str,
    pub target_rel: &'static str,
    pub status: Status,
    pub tables: Vec<TableReport>,
    pub backup: Option<PathBuf>,
    pub note: Option<String>,
}
impl DbReport {
    pub fn read_total(&self) -> usize { self.tables.iter().map(|t| t.read).sum() }
    pub fn inserted_total(&self) -> usize { self.tables.iter().map(|t| t.inserted).sum() }
    fn skipped(name: &'static str, db_rel: &'static str, target_rel: &'static str, why: String) -> Self {
        Self { name, db_rel, target_rel, status: Status::Skipped(why),
               tables: vec![], backup: None, note: None }
    }
}

#[derive(Debug, Default)]
pub struct MigrationReport {
    pub dbs: Vec<DbReport>,
}
impl MigrationReport {
    pub fn migrated(&self) -> impl Iterator<Item = &DbReport> {
        self.dbs.iter().filter(|d| d.status == Status::Migrated)
    }
    pub fn summary(&self) -> String {
        let mut lines = vec!["[migrate] 旧 SQLite 迁移报告".to_string()];
        for d in &self.dbs {
            match &d.status {
                Status::Migrated => {
                    let tables: Vec<String> = d.tables.iter()
                        .map(|t| format!("{} {}/{}", t.table, t.inserted, t.read)).collect();
                    lines.push(format!(
                        "  {} {} -> {}: 新增/读取 {}，备份 {}",
                        d.name, d.db_rel, d.target_rel, tables.join(", "),
                        d.backup.as_ref().map(|p| p.display().to_string())
                            .unwrap_or_else(|| "无（改名失败，见 note）".into())));
                }
                Status::Skipped(why) => lines.push(format!("  {} {}: 跳过（{}）", d.name, d.db_rel, why)),
                Status::Failed(e) => lines.push(format!("  {} {}: 失败（{}），原文件保留", d.name, d.db_rel, e)),
            }
            if let Some(n) = &d.note { lines.push(format!("    note: {n}")); }
        }
        lines.join("\n")
    }
}

// ---------------------------------------------------------------- helpers

type Row = Map<String, Value>;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64).unwrap_or(0)
}
fn obj(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() { *v = json!({}); }
    v.as_object_mut().unwrap()
}
fn arr<'a>(o: &'a mut Map<String, Value>, key: &str) -> &'a mut Vec<Value> {
    o.entry(key.to_string()).or_insert_with(|| json!([]));
    if !o[key].is_array() { o.insert(key.to_string(), json!([])); }
    o.get_mut(key).unwrap().as_array_mut().unwrap()
}
/// 合并数组：主键已存在则保留现有（Rust 期数据优先），只插入缺失行。返回插入数。
fn merge_arr(existing: &mut Vec<Value>, incoming: Vec<Value>, key: impl Fn(&Value) -> String) -> usize {
    let mut seen: std::collections::HashSet<String> = existing.iter().map(&key).collect();
    let mut n = 0;
    for row in incoming {
        if seen.insert(key(&row)) {
            existing.push(row);
            n += 1;
        }
    }
    n
}
fn s(row: &Row, k: &str) -> Option<String> {
    match row.get(k) {
        Some(Value::String(x)) => Some(x.clone()),
        Some(Value::Number(x)) => Some(x.to_string()),
        _ => None,
    }
}
fn i(row: &Row, k: &str) -> Option<i64> {
    match row.get(k) {
        Some(Value::Number(x)) => x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)),
        Some(Value::String(x)) => x.trim().parse().ok(),
        _ => None,
    }
}
fn b(row: &Row, k: &str, default: bool) -> bool {
    i(row, k).map(|n| n != 0).unwrap_or(default)
}
fn parse_json_maybe(v: Option<String>) -> Value {
    match v {
        Some(t) => serde_json::from_str(&t).unwrap_or(Value::String(t)),
        None => Value::Null,
    }
}

fn table_exists(conn: &Connection, table: &str) -> anyhow::Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
        [table], |r| r.get(0))?;
    Ok(n > 0)
}
/// 整表读为 JSON 行（列名 -> 值）；表不存在返回空。Blob 转 base64 字符串。
fn read_table(conn: &Connection, table: &str) -> anyhow::Result<Vec<Row>> {
    if !table_exists(conn, table)? { return Ok(vec![]); }
    let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table}\""))?;
    let cols: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let mut row = Map::new();
        for (idx, col) in cols.iter().enumerate() {
            let v = match r.get_ref(idx)? {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(n) => json!(n),
                rusqlite::types::ValueRef::Real(f) => json!(f),
                rusqlite::types::ValueRef::Text(t) => {
                    Value::String(String::from_utf8_lossy(t).into_owned())
                }
                rusqlite::types::ValueRef::Blob(bytes) => {
                    use base64::Engine;
                    Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))
                }
            };
            row.insert(col.clone(), v);
        }
        out.push(row);
    }
    Ok(out)
}

// ---------------------------------------------------------------- runner

struct Spec {
    name: &'static str,
    db_rel: &'static str,
    target_rel: &'static str,
}

/// 通用流程：开库 -> transform 合并进现有 JSON -> Store 落盘 -> 旧库改名备份。
/// transform 收到 (conn, 现有目标 JSON, 目标文件此前是否存在)，返回各表对账。
fn run_one(
    store: &Store,
    spec: &Spec,
    transform: impl Fn(&Connection, &mut Map<String, Value>, bool) -> anyhow::Result<Vec<TableReport>>,
) -> DbReport {
    let db_path = store.root().join(spec.db_rel);
    if !db_path.exists() {
        return DbReport::skipped(spec.name, spec.db_rel, spec.target_rel,
                                 "无旧库（全新安装或已迁移）".into());
    }
    let target_existed = store.root().join(spec.target_rel).exists()
        || store.root().join(spec.target_rel.replace(".json", ".jsonl")).exists();
    let result = (|| -> anyhow::Result<(Vec<TableReport>, Option<PathBuf>, Option<String>)> {
        // 读写打开（不 CREATE）：WAL 库（如 leech）需能恢复 -wal；只做 SELECT。
        let conn = Connection::open_with_flags(
            &db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // 校验确为 SQLite（损坏文件在首次查询时报错）
        let _: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))?;
        let mut target = store.get(spec.target_rel);
        let tables = transform(&conn, obj(&mut target), target_existed)?;
        let marker_tables: Map<String, Value> = tables.iter().map(|t| {
            (t.table.clone(), json!({"read": t.read, "inserted": t.inserted}))
        }).collect();
        obj(&mut target).insert("_sqlite_migration".into(), json!({
            "db": spec.db_rel, "at_ms": now_ms(), "tables": marker_tables,
        }));
        store.set(spec.target_rel, target)?;
        drop(conn);
        // JSON 已落盘后再改名备份；改名失败不算迁移失败（合并幂等，下次重跑无重复）
        let backup = db_path.with_file_name(format!(
            "{}.migrated-{}",
            db_path.file_name().unwrap_or_default().to_string_lossy(), now_ms()));
        match std::fs::rename(&db_path, &backup) {
            Ok(()) => {
                for suffix in ["-wal", "-shm", "-journal"] {
                    let side = PathBuf::from(format!("{}{suffix}", db_path.display()));
                    if side.exists() {
                        let _ = std::fs::rename(
                            &side, PathBuf::from(format!("{}{suffix}", backup.display())));
                    }
                }
                Ok((tables, Some(backup), None))
            }
            Err(e) => Ok((tables, None,
                          Some(format!("旧库改名备份失败（{e}）；数据已合并，重跑幂等")))),
        }
    })();
    match result {
        Ok((tables, backup, note)) => DbReport {
            name: spec.name, db_rel: spec.db_rel, target_rel: spec.target_rel,
            status: Status::Migrated, tables, backup, note,
        },
        Err(e) => DbReport {
            name: spec.name, db_rel: spec.db_rel, target_rel: spec.target_rel,
            status: Status::Failed(e.to_string()), tables: vec![], backup: None, note: None,
        },
    }
}

fn tr(table: &str, read: usize, inserted: usize) -> TableReport {
    TableReport { table: table.into(), read, inserted }
}

// ---------------------------------------------------------------- per-db

fn migrate_alias(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "alias", db_rel: "assets/alias/alias.db",
                           target_rel: "assets/alias/alias.json" }, |conn, o, _| {
        let rows = read_table(conn, "aliases")?;
        let incoming: Vec<Value> = rows.iter().filter_map(|r| {
            Some(json!({"original": s(r, "original")?, "final": s(r, "final")?}))
        }).collect();
        let read = rows.len();
        let inserted = merge_arr(arr(o, "aliases"), incoming,
            |v| v.get("original").and_then(|x| x.as_str()).unwrap_or("").to_string());
        Ok(vec![tr("aliases", read, inserted)])
    })
}

fn migrate_sendlog(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "sendLog", db_rel: "assets/sendlog/sendlog.db",
                           target_rel: "assets/sendlog/sendlog.json" }, |conn, o, _| {
        let rows = read_table(conn, "config")?;
        let mut inserted = 0;
        for r in &rows {
            if let (Some(k), Some(v)) = (s(r, "key"), s(r, "value")) {
                if !o.contains_key(&k) {
                    o.insert(k, Value::String(v));
                    inserted += 1;
                }
            }
        }
        Ok(vec![tr("config", rows.len(), inserted)])
    })
}

fn whitelist_transform(with_msgs: bool)
    -> impl Fn(&Connection, &mut Map<String, Value>, bool) -> anyhow::Result<Vec<TableReport>>
{
    move |conn, o, _| {
        let mut reports = Vec::new();
        let users = read_table(conn, "users")?;
        let incoming: Vec<Value> = users.iter().filter_map(|r| {
            Some(json!({"uid": i(r, "uid")?, "username": s(r, "username").unwrap_or_default()}))
        }).collect();
        let n = merge_arr(arr(o, "users"), incoming,
            |v| v.get("uid").map(|x| x.to_string()).unwrap_or_default());
        arr(o, "users").sort_by_key(|u| u.get("uid").and_then(|x| x.as_i64()).unwrap_or(0));
        reports.push(tr("users", users.len(), n));

        let chats = read_table(conn, "chats")?;
        let incoming: Vec<Value> = chats.iter().filter_map(|r| {
            Some(json!({"id": i(r, "id")?, "name": s(r, "name").unwrap_or_default()}))
        }).collect();
        let n = merge_arr(arr(o, "chats"), incoming,
            |v| v.get("id").map(|x| x.to_string()).unwrap_or_default());
        arr(o, "chats").sort_by_key(|c| c.get("id").and_then(|x| x.as_i64()).unwrap_or(0));
        reports.push(tr("chats", chats.len(), n));

        if with_msgs {
            let msgs = read_table(conn, "msgs")?;
            let incoming: Vec<Value> = msgs.iter().filter_map(|r| {
                Some(json!({
                    "id": i(r, "id")?,
                    "msg": s(r, "msg")?,
                    "redirect": s(r, "redirect").map(Value::String).unwrap_or(Value::Null),
                }))
            }).collect();
            // id 与 msg 均为唯一键：任一已存在即跳过
            let existing = arr(o, "msgs");
            let mut ids: std::collections::HashSet<String> =
                existing.iter().map(|v| v.get("id").map(|x| x.to_string()).unwrap_or_default()).collect();
            let mut texts: std::collections::HashSet<String> =
                existing.iter().filter_map(|v| v.get("msg").and_then(|x| x.as_str()).map(|x| x.to_string())).collect();
            let mut n = 0;
            for row in incoming {
                let id = row.get("id").map(|x| x.to_string()).unwrap_or_default();
                let text = row.get("msg").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if ids.insert(id) && texts.insert(text) {
                    existing.push(row);
                    n += 1;
                }
            }
            existing.sort_by_key(|m| m.get("id").and_then(|x| x.as_i64()).unwrap_or(0));
            let max_id = existing.iter()
                .filter_map(|m| m.get("id").and_then(|x| x.as_i64())).max().unwrap_or(0);
            let cur = o.get("next_msg").and_then(|v| v.as_i64()).unwrap_or(1);
            o.insert("next_msg".into(), json!(cur.max(max_id + 1).max(1)));
            reports.push(tr("msgs", msgs.len(), n));
        } else {
            arr(o, "msgs");
            o.entry("next_msg").or_insert(json!(1));
        }
        Ok(reports)
    }
}

fn migrate_sudo(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "sudo", db_rel: "assets/sudo/sudo.db",
                           target_rel: "assets/sudo/sudo.json" },
            whitelist_transform(false))
}
fn migrate_sure(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "sure", db_rel: "assets/sure/sure.db",
                           target_rel: "assets/sure/sure.json" },
            whitelist_transform(true))
}

fn migrate_keyword(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "keyword", db_rel: "assets/keyword/keyword.db",
                           target_rel: "assets/keyword/keyword.json" }, |conn, o, existed| {
        let tasks = read_table(conn, "keyword_tasks")?;
        let incoming: Vec<Value> = tasks.iter().filter_map(|r| {
            Some(json!({
                "task_id": i(r, "task_id")?,
                "cid": i(r, "cid").unwrap_or(0),
                "key": s(r, "key").unwrap_or_default(),
                "msg": s(r, "msg").unwrap_or_default(),
                "include": b(r, "include", true),
                "regexp": b(r, "regexp", false),
                "exact": b(r, "exact", false),
                "case_sensitive": b(r, "case_sensitive", false),
                "ignore_forward": b(r, "ignore_forward", false),
                "reply": b(r, "reply", true),
                "delete_msg": b(r, "delete_msg", false),
                "ban": i(r, "ban").unwrap_or(0),
                "restrict": i(r, "restrict").unwrap_or(0),
                "delay_delete": i(r, "delay_delete").unwrap_or(0),
                "source_delay_delete": i(r, "source_delay_delete").unwrap_or(0),
            }))
        }).collect();
        let n = merge_arr(arr(o, "tasks"), incoming,
            |v| v.get("task_id").map(|x| x.to_string()).unwrap_or_default());
        arr(o, "tasks").sort_by_key(|t| t.get("task_id").and_then(|x| x.as_i64()).unwrap_or(0));
        let max_id = arr(o, "tasks").iter()
            .filter_map(|t| t.get("task_id").and_then(|x| x.as_i64())).max().unwrap_or(0);
        let cur = o.get("next_id").and_then(|v| v.as_i64()).unwrap_or(1);
        o.insert("next_id".into(), json!(cur.max(max_id + 1).max(1)));
        let mut reports = vec![tr("keyword_tasks", tasks.len(), n)];

        let alias = read_table(conn, "keyword_alias")?;
        o.entry("alias").or_insert_with(|| json!({}));
        if !o["alias"].is_object() { o.insert("alias".into(), json!({})); }
        let mut n = 0;
        for r in &alias {
            if let (Some(from), Some(to)) = (i(r, "from_cid"), i(r, "to_cid")) {
                let map = o.get_mut("alias").unwrap().as_object_mut().unwrap();
                if !map.contains_key(&from.to_string()) {
                    map.insert(from.to_string(), json!(to));
                    n += 1;
                }
            }
        }
        reports.push(tr("keyword_alias", alias.len(), n));

        // meta: enabled/cooldown_sec。目标文件此前不存在时以旧 meta 为准
        // （复刻旧 loadPanelConfig：无 enabled 记录且有任务 => 启用）；
        // 已存在时保留 Rust 期设置，只补缺失键。
        let meta = read_table(conn, "keyword_meta")?;
        let get_meta = |k: &str| meta.iter()
            .find(|r| s(r, "key").as_deref() == Some(k)).and_then(|r| s(r, "value"));
        let mut n = 0;
        let enabled = match get_meta("enabled") {
            Some(v) => v != "0",
            None => !tasks.is_empty(),
        };
        if !existed || !o.contains_key("enabled") {
            o.insert("enabled".into(), json!(enabled));
            n += 1;
        }
        if let Some(v) = get_meta("cooldown_sec").and_then(|v| v.parse::<i64>().ok()) {
            if !existed || !o.contains_key("cooldown_sec") {
                o.insert("cooldown_sec".into(), json!(v.clamp(0, 3600)));
                n += 1;
            }
        }
        o.entry("cooldown_sec").or_insert(json!(5));
        reports.push(tr("keyword_meta", meta.len(), n));
        Ok(reports)
    })
}

fn migrate_lottery(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "lottery", db_rel: "assets/lottery/lottery.db",
                           target_rel: "assets/lottery/lottery.json" }, |conn, o, _| {
        let mut reports = Vec::new();
        // lottery_config -> activities（chat_id/creator_id/message_id 旧为 TEXT；
        // 旧 bug 键 "[object Object]" 转 0，Rust 侧 legacy 认领逻辑按 0 处理）
        let configs = read_table(conn, "lottery_config")?;
        let incoming: Vec<Value> = configs.iter().filter_map(|r| {
            Some(json!({
                "id": i(r, "id")?,
                "chat_id": i(r, "chat_id").unwrap_or(0),
                "title": s(r, "title").unwrap_or_default(),
                "keyword": s(r, "keyword").unwrap_or_default(),
                "max_participants": i(r, "max_participants").unwrap_or(0),
                "winner_count": i(r, "winner_count").unwrap_or(0),
                "warehouse": s(r, "prize_warehouse").unwrap_or_else(|| "default".into()),
                "creator": i(r, "creator_id").unwrap_or(0),
                "status": s(r, "status").unwrap_or_else(|| "active".into()),
                "announce_msg_id": i(r, "message_id").unwrap_or(0),
                "mode": s(r, "mode").unwrap_or_else(|| "manual".into()),
                "distribution_mode": s(r, "distribution_mode").unwrap_or_else(|| "claim".into()),
                "claim_timeout": i(r, "claim_timeout").unwrap_or(86400),
                "delete_delay": i(r, "delete_delay").unwrap_or(5),
                "require_avatar": b(r, "require_avatar", false),
                "require_username": b(r, "require_username", false),
                "required_channel": s(r, "required_channel"),
                "allow_bots": b(r, "allow_bots", false),
                "member_filter": s(r, "member_filter"),
                "auto_draw_time": i(r, "auto_draw_time"),
                "created_at": i(r, "created_at").unwrap_or(0),
                "unique_id": s(r, "unique_id"),
            }))
        }).collect();
        let n = merge_arr(arr(o, "activities"), incoming,
            |v| v.get("id").map(|x| x.to_string()).unwrap_or_default());
        let max_id = arr(o, "activities").iter()
            .filter_map(|a| a.get("id").and_then(|x| x.as_i64())).max().unwrap_or(0);
        let cur = o.get("next_id").and_then(|v| v.as_i64()).unwrap_or(1);
        o.insert("next_id".into(), json!(cur.max(max_id + 1).max(1)));
        reports.push(tr("lottery_config", configs.len(), n));

        let name_of = |r: &Row| {
            [s(r, "first_name").unwrap_or_default(), s(r, "last_name").unwrap_or_default()]
                .into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
        };
        let parts = read_table(conn, "lottery_participants")?;
        let incoming: Vec<Value> = parts.iter().filter_map(|r| {
            Some(json!({
                "id": i(r, "id"),
                "activity_id": i(r, "lottery_id")?,
                "user_id": i(r, "user_id").unwrap_or(0),
                "name": name_of(r),
                "username": s(r, "username").unwrap_or_default(),
                "first_name": s(r, "first_name"),
                "last_name": s(r, "last_name"),
                "time": i(r, "joined_at").unwrap_or(0),
                "joined_at": i(r, "joined_at").unwrap_or(0),
            }))
        }).collect();
        let n = merge_arr(arr(o, "participants"), incoming, |v| format!(
            "{}:{}", v.get("activity_id").map(|x| x.to_string()).unwrap_or_default(),
            v.get("user_id").map(|x| x.to_string()).unwrap_or_default()));
        reports.push(tr("lottery_participants", parts.len(), n));

        let winners = read_table(conn, "lottery_winners")?;
        let incoming: Vec<Value> = winners.iter().filter_map(|r| {
            Some(json!({
                "id": i(r, "id"),
                "activity_id": i(r, "lottery_id")?,
                "user_id": i(r, "user_id").unwrap_or(0),
                "name": name_of(r),
                "username": s(r, "username").unwrap_or_default(),
                "first_name": s(r, "first_name"),
                "last_name": s(r, "last_name"),
                "prize": s(r, "prize_text").unwrap_or_default(),
                "prize_id": i(r, "prize_id"),
                "status": s(r, "status").unwrap_or_else(|| "pending".into()),
                "time": i(r, "assigned_at").unwrap_or(0),
                "assigned_at": i(r, "assigned_at").unwrap_or(0),
                "claimed_at": i(r, "claimed_at"),
                "expire_at": i(r, "expires_at").unwrap_or(0),
                "expires_at": i(r, "expires_at"),
            }))
        }).collect();
        let n = merge_arr(arr(o, "winners"), incoming, |v| format!(
            "{}:{}", v.get("activity_id").map(|x| x.to_string()).unwrap_or_default(),
            v.get("user_id").map(|x| x.to_string()).unwrap_or_default()));
        reports.push(tr("lottery_winners", winners.len(), n));

        // prize_warehouse -> warehouses{name: [{name, stock}]}；
        // 旧版建空库插入 prize_text='' 占位行，只确保库键存在、不生成奖品。
        let prizes = read_table(conn, "prize_warehouse")?;
        o.entry("warehouses").or_insert_with(|| json!({}));
        if !o["warehouses"].is_object() { o.insert("warehouses".into(), json!({})); }
        let mut sorted = prizes.clone();
        sorted.sort_by_key(|r| (i(r, "order_index").unwrap_or(0), i(r, "id").unwrap_or(0)));
        let mut n = 0;
        for r in &sorted {
            let Some(wh) = s(r, "warehouse_name") else { continue };
            let warehouses = o.get_mut("warehouses").unwrap().as_object_mut().unwrap();
            let list = warehouses.entry(wh).or_insert_with(|| json!([]));
            if !list.is_array() { *list = json!([]); }
            let prize = s(r, "prize_text").unwrap_or_default();
            if prize.is_empty() { continue; }
            let list = list.as_array_mut().unwrap();
            if !list.iter().any(|p| p.get("name").and_then(|x| x.as_str()) == Some(prize.as_str())) {
                list.push(json!({
                    "name": prize,
                    "stock": i(r, "stock_count").unwrap_or(0),
                    "id": i(r, "id"),
                    "order_index": i(r, "order_index").unwrap_or(0),
                    "created_at": i(r, "created_at").unwrap_or(0),
                }));
                n += 1;
            }
        }
        reports.push(tr("prize_warehouse", prizes.len(), n));

        let state = read_table(conn, "lottery_state")?;
        o.entry("state").or_insert_with(|| json!({}));
        if !o["state"].is_object() { o.insert("state".into(), json!({})); }
        let mut n = 0;
        for r in &state {
            if let (Some(k), Some(v)) = (s(r, "key"), s(r, "value")) {
                let map = o.get_mut("state").unwrap().as_object_mut().unwrap();
                if !map.contains_key(&k) {
                    map.insert(k, Value::String(v));
                    n += 1;
                }
            }
        }
        reports.push(tr("lottery_state", state.len(), n));
        Ok(reports)
    })
}

fn migrate_leech(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "leech", db_rel: "assets/leech/leech.db",
                           target_rel: "assets/leech/leech.json" }, |conn, o, _| {
        let mut reports = Vec::new();
        // jobs/messages 整行保留旧列名（Rust 侧读 id/status/chat_title/target/
        // saved_count/from_ts/to_ts 与 chat_id/message_id/date_ts，均同名）；
        // options_json/details_json 另解析为 options/details 供 Rust 侧使用，原串保留。
        let jobs = read_table(conn, "leech_jobs")?;
        let incoming: Vec<Value> = jobs.iter().map(|r| {
            let mut row = r.clone();
            row.insert("options".into(), parse_json_maybe(s(r, "options_json")));
            Value::Object(row)
        }).collect();
        let n = merge_arr(arr(o, "jobs"), incoming,
            |v| v.get("id").map(|x| x.to_string()).unwrap_or_default());
        let max_id = arr(o, "jobs").iter()
            .filter_map(|j| j.get("id").and_then(|x| x.as_i64())).max().unwrap_or(0);
        let cur = o.get("next_job").and_then(|v| v.as_i64()).unwrap_or(1);
        o.insert("next_job".into(), json!(cur.max(max_id + 1).max(1)));
        reports.push(tr("leech_jobs", jobs.len(), n));

        let msgs = read_table(conn, "leech_messages")?;
        let incoming: Vec<Value> = msgs.iter().map(|r| Value::Object(r.clone())).collect();
        let n = merge_arr(arr(o, "messages"), incoming, |v| format!(
            "{}:{}", v.get("chat_id").and_then(|x| x.as_str()).unwrap_or(""),
            v.get("message_id").map(|x| x.to_string()).unwrap_or_default()));
        reports.push(tr("leech_messages", msgs.len(), n));

        let actions = read_table(conn, "leech_actions")?;
        let incoming: Vec<Value> = actions.iter().map(|r| {
            let mut row = r.clone();
            row.insert("details".into(), parse_json_maybe(s(r, "details_json")));
            Value::Object(row)
        }).collect();
        // Rust 期 actions 无 id（action_id+timestamp）；旧行按 id 去重
        let n = merge_arr(arr(o, "actions"), incoming, |v| {
            match v.get("id").and_then(|x| x.as_i64()) {
                Some(id) => format!("id:{id}"),
                None => format!("{}:{}",
                    v.get("action_id").and_then(|x| x.as_str()).unwrap_or(""),
                    v.get("timestamp").and_then(|x| x.as_str()).unwrap_or("")),
            }
        });
        reports.push(tr("leech_actions", actions.len(), n));
        Ok(reports)
    })
}

/// shift 旧库迁移（启动自动迁移与 `.shift migrate` 命令共用）。
/// 映射复刻旧版 migrateToLowdb，并补其遗漏的 shift_backups / shift_config。
pub fn migrate_shift(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "shift", db_rel: "assets/shift/shift.db",
                           target_rel: "assets/shift/shift_v2.json" }, |conn, o, existed| {
        let mut reports = Vec::new();
        o.entry("version").or_insert(json!("2.0.0"));

        let rules = read_table(conn, "shift_rules")?;
        o.entry("rules").or_insert_with(|| json!({}));
        if !o["rules"].is_object() { o.insert("rules".into(), json!({})); }
        let mut n = 0;
        for r in &rules {
            let Some(source) = i(r, "source_id") else { continue };
            let mut rule = json!({
                "target_id": i(r, "target_id").unwrap_or(0),
                "options": parse_json_maybe(s(r, "options")),
                "target_type": s(r, "target_type").unwrap_or_default(),
                "paused": b(r, "paused", false),
                "created_at": s(r, "created_at").unwrap_or_default(),
                "filters": parse_json_maybe(s(r, "filters")),
            });
            if !rule["options"].is_array() { rule["options"] = json!([]); }
            if !rule["filters"].is_array() { rule["filters"] = json!([]); }
            // extras 为细致筛选字段的 JSON 对象，展开合并（同旧版 {...JSON.parse(extras)}）
            if let Value::Object(extras) = parse_json_maybe(s(r, "extras")) {
                for (k, v) in extras { rule[k] = v; }
            }
            let map = o.get_mut("rules").unwrap().as_object_mut().unwrap();
            if !map.contains_key(&source.to_string()) {
                map.insert(source.to_string(), rule);
                n += 1;
            }
        }
        reports.push(tr("shift_rules", rules.len(), n));

        // stats_key = shift.stats.<sourceId>.<date> -> stats[date][sourceId]
        let stats = read_table(conn, "shift_stats")?;
        o.entry("stats").or_insert_with(|| json!({}));
        if !o["stats"].is_object() { o.insert("stats".into(), json!({})); }
        let mut n = 0;
        for r in &stats {
            let Some(key) = s(r, "stats_key") else { continue };
            let parts: Vec<&str> = key.split('.').collect();
            if parts.len() < 4 { continue; }
            let (source, date) = (parts[2], parts[3]);
            let all = o.get_mut("stats").unwrap().as_object_mut().unwrap();
            let day = all.entry(date.to_string()).or_insert_with(|| json!({}));
            if !day.is_object() { *day = json!({}); }
            let day = day.as_object_mut().unwrap();
            if !day.contains_key(source) {
                day.insert(source.to_string(), parse_json_maybe(s(r, "stats_data")));
                n += 1;
            }
        }
        reports.push(tr("shift_stats", stats.len(), n));

        let backups = read_table(conn, "shift_backups")?;
        o.entry("backups").or_insert_with(|| json!({}));
        if !o["backups"].is_object() { o.insert("backups".into(), json!({})); }
        let mut n = 0;
        for r in &backups {
            if let Some(task_id) = s(r, "task_id") {
                let map = o.get_mut("backups").unwrap().as_object_mut().unwrap();
                if !map.contains_key(&task_id) {
                    map.insert(task_id, parse_json_maybe(s(r, "data")));
                    n += 1;
                }
            }
        }
        reports.push(tr("shift_backups", backups.len(), n));

        // shift_config(key='global', value=JSON) -> config（旧 migrateToLowdb
        // 遗漏此表、直接写默认值；此处保留旧全局配置）
        let config_rows = read_table(conn, "shift_config")?;
        let old_global = config_rows.iter()
            .find(|r| s(r, "key").as_deref() == Some("global"))
            .map(|r| parse_json_maybe(s(r, "value")));
        let defaults = json!({
            "autoCleanOldStats": true, "statsRetentionDays": 30,
            "enableChainForwarding": true, "useLowdb": true,
        });
        let mut config = if existed {
            o.get("config").cloned().unwrap_or_else(|| defaults.clone())
        } else {
            defaults.clone()
        };
        if !config.is_object() { config = defaults.clone(); }
        let mut n = 0;
        if let Some(Value::Object(old)) = old_global {
            for (k, v) in old {
                if !existed || !config.as_object().unwrap().contains_key(&k) {
                    config[k] = v;
                    n += 1;
                }
            }
        }
        for (k, v) in defaults.as_object().unwrap() {
            config.as_object_mut().unwrap().entry(k.clone()).or_insert(v.clone());
        }
        config["useLowdb"] = json!(true);
        o.insert("config".into(), config);
        reports.push(tr("shift_config", config_rows.len(), n));
        Ok(reports)
    })
}

fn migrate_autodel(store: &Store) -> DbReport {
    run_one(store, &Spec { name: "autodel", db_rel: "assets/autodel/autodel.db",
                           target_rel: "assets/autodel/autodel.json" }, |conn, o, _| {
        let rows = read_table(conn, "autodel_settings")?;
        // 旧 bug 键 "[object Object]" 当年对所有聊天生效且优先于全局，
        // 等价迁移为全局键 "0" 并覆盖旧全局值（同旧版 loadExistingSettings）
        let mut incoming: Map<String, Value> = Map::new();
        for r in &rows {
            if let (Some(k), Some(v)) = (s(r, "chat_id"), i(r, "seconds")) {
                incoming.insert(k, json!(v));
            }
        }
        if let Some(legacy) = incoming.remove("[object Object]") {
            incoming.insert("0".into(), legacy);
        }
        o.entry("settings").or_insert_with(|| json!({}));
        if !o["settings"].is_object() { o.insert("settings".into(), json!({})); }
        let mut n = 0;
        for (k, v) in incoming {
            let map = o.get_mut("settings").unwrap().as_object_mut().unwrap();
            if !map.contains_key(&k) {
                map.insert(k, v);
                n += 1;
            }
        }
        Ok(vec![tr("autodel_settings", rows.len(), n)])
    })
}

/// 启动自动迁移全部旧库。单库失败不阻断；返回对账报告供日志/命令回显。
pub fn migrate_all(store: &Store) -> MigrationReport {
    let mut dbs = vec![
        migrate_alias(store),
        migrate_sendlog(store),
        migrate_sudo(store),
        migrate_sure(store),
        migrate_keyword(store),
        migrate_lottery(store),
        migrate_leech(store),
        migrate_shift(store),
        migrate_autodel(store),
    ];
    // 明确不迁移的旧库：存在时在报告中标注，避免误以为遗漏
    for (name, db_rel, why) in [
        ("convert", "assets/convert/gemini_config.db",
         "Rust 版 convert 仍直读该 SQLite（Gemini 配置），不迁移、原文件保留"),
        ("speedlink", "assets/speedlink/servers.db",
         "speedlink 未实现且凭据为加密串、无 JSON 消费方，不迁移、原文件保留"),
    ] {
        if store.root().join(db_rel).exists() {
            dbs.push(DbReport::skipped(name, db_rel, "", why.into()));
        }
    }
    let report = MigrationReport { dbs };
    for d in &report.dbs {
        match &d.status {
            Status::Migrated => tracing::info!(
                "[migrate] {} {} -> {} 新增 {} 行（读取 {}），备份 {:?}",
                d.name, d.db_rel, d.target_rel, d.inserted_total(), d.read_total(), d.backup),
            Status::Failed(e) => tracing::warn!("[migrate] {} {} 失败: {e}", d.name, d.db_rel),
            Status::Skipped(_) => {}
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_root(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mg-migrate-test-{}-{}-{}", std::process::id(), tag,
            N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn make_db(root: &PathBuf, rel: &str, ddl_and_rows: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(ddl_and_rows).unwrap();
    }
    /// 按旧版各文件原样 DDL 构造样本库
    fn build_all(root: &PathBuf) {
        make_db(root, "assets/alias/alias.db", "
            CREATE TABLE aliases (original TEXT PRIMARY KEY, final TEXT NOT NULL);
            INSERT INTO aliases VALUES ('sb','ban'), ('st','speedtest');");
        make_db(root, "assets/sendlog/sendlog.db", "
            CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO config VALUES ('target','-100123'), ('other','x');");
        make_db(root, "assets/sudo/sudo.db", "
            CREATE TABLE users (uid INTEGER PRIMARY KEY, username TEXT NOT NULL);
            CREATE TABLE chats (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
            INSERT INTO users VALUES (111,'@a'), (222,'@b');
            INSERT INTO chats VALUES (-1001,'群一');");
        make_db(root, "assets/sure/sure.db", "
            CREATE TABLE users (uid INTEGER PRIMARY KEY, username TEXT NOT NULL);
            CREATE TABLE chats (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
            CREATE TABLE msgs (id INTEGER PRIMARY KEY AUTOINCREMENT, msg TEXT NOT NULL UNIQUE, redirect TEXT);
            INSERT INTO users VALUES (333,'@c');
            INSERT INTO chats VALUES (-1002,'群二');
            INSERT INTO msgs (msg, redirect) VALUES ('/sb', NULL), ('hi', 'hello');");
        make_db(root, "assets/keyword/keyword.db", "
            CREATE TABLE keyword_tasks (task_id INTEGER PRIMARY KEY, cid INTEGER NOT NULL,
              key TEXT NOT NULL, msg TEXT NOT NULL, include INTEGER DEFAULT 1,
              regexp INTEGER DEFAULT 0, exact INTEGER DEFAULT 0, case_sensitive INTEGER DEFAULT 0,
              ignore_forward INTEGER DEFAULT 0, reply INTEGER DEFAULT 1, delete_msg INTEGER DEFAULT 0,
              ban INTEGER DEFAULT 0, restrict INTEGER DEFAULT 0, delay_delete INTEGER DEFAULT 0,
              source_delay_delete INTEGER DEFAULT 0);
            CREATE TABLE keyword_alias (from_cid INTEGER PRIMARY KEY, to_cid INTEGER NOT NULL);
            CREATE TABLE keyword_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO keyword_tasks VALUES (5,-1001,'广告','别发',1,0,0,0,1,1,1,3600,0,10,5);
            INSERT INTO keyword_tasks VALUES (9,-1002,'^hi$','hello',0,1,0,1,0,1,0,0,0,0,0);
            INSERT INTO keyword_alias VALUES (-1003,-1001);
            INSERT INTO keyword_meta VALUES ('enabled','1'), ('cooldown_sec','30');");
        make_db(root, "assets/lottery/lottery.db", "
            CREATE TABLE lottery_config (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id TEXT NOT NULL,
              title TEXT NOT NULL, keyword TEXT NOT NULL, max_participants INTEGER NOT NULL,
              winner_count INTEGER NOT NULL, mode TEXT NOT NULL DEFAULT 'manual',
              distribution_mode TEXT NOT NULL DEFAULT 'claim', claim_timeout INTEGER DEFAULT 86400,
              delete_delay INTEGER DEFAULT 5, require_avatar BOOLEAN DEFAULT 0,
              require_username BOOLEAN DEFAULT 0, required_channel TEXT,
              prize_warehouse TEXT DEFAULT 'default', allow_bots BOOLEAN DEFAULT 0,
              member_filter TEXT, auto_draw_time INTEGER, created_at INTEGER NOT NULL,
              status TEXT NOT NULL DEFAULT 'active', creator_id TEXT NOT NULL,
              unique_id TEXT NOT NULL UNIQUE, message_id TEXT);
            CREATE TABLE lottery_participants (id INTEGER PRIMARY KEY AUTOINCREMENT,
              lottery_id INTEGER NOT NULL, user_id TEXT NOT NULL, username TEXT,
              first_name TEXT, last_name TEXT, joined_at INTEGER NOT NULL,
              UNIQUE(lottery_id, user_id));
            CREATE TABLE lottery_winners (id INTEGER PRIMARY KEY AUTOINCREMENT,
              lottery_id INTEGER NOT NULL, user_id TEXT NOT NULL, username TEXT,
              first_name TEXT, last_name TEXT, prize_id INTEGER, prize_text TEXT,
              status TEXT NOT NULL DEFAULT 'pending', assigned_at INTEGER NOT NULL,
              claimed_at INTEGER, expires_at INTEGER);
            CREATE TABLE prize_warehouse (id INTEGER PRIMARY KEY AUTOINCREMENT,
              warehouse_name TEXT NOT NULL, prize_text TEXT NOT NULL,
              stock_count INTEGER NOT NULL DEFAULT 1, order_index INTEGER NOT NULL DEFAULT 0,
              created_at INTEGER NOT NULL);
            CREATE TABLE lottery_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO lottery_config (id,chat_id,title,keyword,max_participants,winner_count,
              prize_warehouse,created_at,status,creator_id,unique_id,message_id)
              VALUES (3,'-1001','抽奖一','参与',100,2,'default',1700000000,'active','999','u1','42');
            INSERT INTO lottery_config (id,chat_id,title,keyword,max_participants,winner_count,
              prize_warehouse,created_at,status,creator_id,unique_id,message_id)
              VALUES (7,'[object Object]','旧抽奖','go',50,1,'vip',1700000100,'completed','999','u2',NULL);
            INSERT INTO lottery_participants (lottery_id,user_id,username,first_name,last_name,joined_at)
              VALUES (3,'501','@p1','张','三',1700000200),(3,'502',NULL,'李',NULL,1700000300),
                     (7,'503','@p3','王','五',1700000400);
            INSERT INTO lottery_winners (lottery_id,user_id,username,first_name,prize_text,status,
              assigned_at,expires_at) VALUES (3,'501','@p1','张','红包','pending',1700000500,1700086900),
              (7,'503','@p3','王','会员','sent',1700000600,NULL);
            INSERT INTO prize_warehouse (warehouse_name,prize_text,stock_count,order_index,created_at)
              VALUES ('vip','',0,0,1700000000),('default','红包',5,1,1700000000),
                     ('default','会员',2,0,1700000000);
            INSERT INTO lottery_state VALUES ('last_draw','1700000500');");
        make_db(root, "assets/leech/leech.db", "
            PRAGMA journal_mode=WAL;
            CREATE TABLE leech_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, action_id TEXT NOT NULL,
              target TEXT NOT NULL, chat_id TEXT, chat_title TEXT, chat_type TEXT,
              from_ts INTEGER NOT NULL, to_ts INTEGER NOT NULL, status TEXT NOT NULL,
              requested_limit INTEGER, batch_size INTEGER NOT NULL,
              saved_count INTEGER NOT NULL DEFAULT 0, scanned_count INTEGER NOT NULL DEFAULT 0,
              started_at TEXT NOT NULL, finished_at TEXT, error TEXT, options_json TEXT);
            CREATE TABLE leech_messages (chat_id TEXT NOT NULL, message_id INTEGER NOT NULL,
              first_job_id INTEGER NOT NULL, last_job_id INTEGER NOT NULL, date_ts INTEGER NOT NULL,
              date_iso TEXT NOT NULL, edit_date_ts INTEGER, sender_id TEXT, sender_username TEXT,
              sender_name TEXT, message_text TEXT, raw_json TEXT NOT NULL, media_type TEXT,
              reply_to_msg_id INTEGER, grouped_id TEXT, views INTEGER, forwards INTEGER,
              is_out INTEGER NOT NULL DEFAULT 0, saved_at TEXT NOT NULL,
              PRIMARY KEY (chat_id, message_id));
            CREATE TABLE leech_actions (id INTEGER PRIMARY KEY AUTOINCREMENT, action_id TEXT NOT NULL,
              job_id INTEGER, action TEXT NOT NULL, status TEXT NOT NULL, timestamp TEXT NOT NULL,
              actor TEXT, target TEXT, details_json TEXT);
            INSERT INTO leech_jobs VALUES (4,'a1','here','-1001','群一','channel',100,200,
              'completed',NULL,100,2,3,'2024-01-01T00:00:00Z','2024-01-01T00:01:00Z',NULL,'{\"x\":1}');
            INSERT INTO leech_jobs VALUES (6,'a2','@chan','-1009','频道','channel',300,400,
              'failed',50,50,0,0,'2024-01-02T00:00:00Z',NULL,'boom','{}');
            INSERT INTO leech_messages VALUES ('-1001',10,4,4,150,'2024-01-01T00:00:00Z',NULL,
              '501','@p1','张三','你好','{\"id\":10}','text',NULL,NULL,5,0,0,'2024-01-01T00:02:00Z');
            INSERT INTO leech_messages VALUES ('-1001',11,4,4,160,'2024-01-01T00:00:10Z',NULL,
              '502',NULL,'李四',NULL,'{\"id\":11}','photo',10,NULL,NULL,NULL,1,'2024-01-01T00:02:00Z');
            INSERT INTO leech_messages VALUES ('-1009',20,6,6,350,'2024-01-02T00:00:00Z',NULL,
              NULL,NULL,NULL,'公告','{\"id\":20}','text',NULL,NULL,99,3,0,'2024-01-02T00:02:00Z');
            INSERT INTO leech_actions VALUES (1,'a1',4,'command.db','start','2024-01-01T00:00:00Z',
              'owner','here','{\"raw\":\".leech db\"}');
            INSERT INTO leech_actions VALUES (2,'a1',4,'command.db','success','2024-01-01T00:01:00Z',
              'owner',NULL,'{}');");
        make_db(root, "assets/shift/shift.db", "
            CREATE TABLE shift_rules (source_id INTEGER PRIMARY KEY, target_id INTEGER NOT NULL,
              options TEXT NOT NULL, target_type TEXT NOT NULL, paused INTEGER DEFAULT 0,
              created_at TEXT NOT NULL, filters TEXT NOT NULL, extras TEXT);
            CREATE TABLE shift_stats (stats_key TEXT PRIMARY KEY, stats_data TEXT NOT NULL);
            CREATE TABLE shift_backups (task_id TEXT PRIMARY KEY, data TEXT NOT NULL);
            CREATE TABLE shift_config (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO shift_rules VALUES (-1001,-1002,'[\"all\",\"silent\"]','channel',0,
              '2024-01-01T00:00:00Z','[\"广告\"]','{\"linkMode\":\"exclude\",\"senderKind\":\"human\"}');
            INSERT INTO shift_rules VALUES (-1003,999,'[\"text\"]','user',1,
              '2024-01-02T00:00:00Z','[]',NULL);
            INSERT INTO shift_stats VALUES ('shift.stats.-1001.2024-01-01','{\"total\":7,\"text\":7}');
            INSERT INTO shift_stats VALUES ('shift.stats.-1003.2024-01-02','{\"total\":3}');
            INSERT INTO shift_backups VALUES ('task1','{\"sourceId\":-1001,\"status\":\"paused\"}');
            INSERT INTO shift_config VALUES ('global',
              '{\"autoCleanOldStats\":false,\"statsRetentionDays\":7,\"enableChainForwarding\":true}');");
        make_db(root, "assets/autodel/autodel.db", "
            CREATE TABLE autodel_settings (chat_id TEXT PRIMARY KEY, seconds INTEGER NOT NULL);
            INSERT INTO autodel_settings VALUES ('-1001',60), ('0',30), ('[object Object]',45);");
    }
    fn table<'a>(report: &'a MigrationReport, db: &str, table: &str) -> &'a TableReport {
        report.dbs.iter().find(|d| d.name == db).unwrap()
            .tables.iter().find(|t| t.table == table).unwrap()
    }

    #[test]
    fn full_migration_counts_and_fields() {
        let root = temp_root("full");
        build_all(&root);
        let store = Store::new(root.clone());
        let report = migrate_all(&store);
        for d in &report.dbs {
            assert_eq!(d.status, Status::Migrated, "{}: {:?}", d.name, d.status);
            assert!(d.backup.as_ref().unwrap().exists(), "{} backup", d.name);
            assert!(!root.join(d.db_rel).exists(), "{} old db renamed", d.name);
        }
        // 行数对账（读取/新增）
        for (db, t, read, inserted) in [
            ("alias", "aliases", 2, 2), ("sendLog", "config", 2, 2),
            ("sudo", "users", 2, 2), ("sudo", "chats", 1, 1),
            ("sure", "users", 1, 1), ("sure", "chats", 1, 1), ("sure", "msgs", 2, 2),
            ("keyword", "keyword_tasks", 2, 2), ("keyword", "keyword_alias", 1, 1),
            ("keyword", "keyword_meta", 2, 2),
            ("lottery", "lottery_config", 2, 2), ("lottery", "lottery_participants", 3, 3),
            ("lottery", "lottery_winners", 2, 2), ("lottery", "prize_warehouse", 3, 2),
            ("lottery", "lottery_state", 1, 1),
            ("leech", "leech_jobs", 2, 2), ("leech", "leech_messages", 3, 3),
            ("leech", "leech_actions", 2, 2),
            ("shift", "shift_rules", 2, 2), ("shift", "shift_stats", 2, 2),
            ("shift", "shift_backups", 1, 1), ("shift", "shift_config", 1, 3),
            ("autodel", "autodel_settings", 3, 2),
        ] {
            let tr = table(&report, db, t);
            assert_eq!((tr.read, tr.inserted), (read, inserted), "{db}.{t}");
        }
        // 字段映射抽查（与各 Rust 插件现读格式对齐）
        let alias = store.get("assets/alias/alias.json");
        assert_eq!(alias["aliases"][0], json!({"original": "sb", "final": "ban"}));
        assert_eq!(store.get("assets/sendlog/sendlog.json")["target"], "-100123");
        let sure = store.get("assets/sure/sure.json");
        assert_eq!(sure["msgs"][1]["redirect"], "hello");
        assert_eq!(sure["next_msg"], 3);
        let kw = store.get("assets/keyword/keyword.json");
        assert_eq!(kw["tasks"][0]["delete_msg"], true);
        assert_eq!(kw["tasks"][0]["ban"], 3600);
        assert_eq!(kw["tasks"][1]["regexp"], true);
        assert_eq!(kw["alias"]["-1003"], -1001);
        assert_eq!(kw["enabled"], true);
        assert_eq!(kw["cooldown_sec"], 30);
        assert_eq!(kw["next_id"], 10);
        let lot = store.get("assets/lottery/lottery.json");
        assert_eq!(lot["activities"][0]["chat_id"], -1001);
        assert_eq!(lot["activities"][0]["announce_msg_id"], 42);
        assert_eq!(lot["activities"][1]["chat_id"], 0); // legacy [object Object]
        assert_eq!(lot["participants"][0]["name"], "张 三");
        assert_eq!(lot["winners"][0]["prize"], "红包");
        assert_eq!(lot["winners"][0]["expire_at"], 1700086900);
        assert_eq!(lot["warehouses"]["vip"], json!([])); // 占位行只建空库
        assert_eq!(lot["warehouses"]["default"][0]["name"], "会员"); // order_index 序
        assert_eq!(lot["next_id"], 8);
        let leech = store.get("assets/leech/leech.json");
        assert_eq!(leech["jobs"][0]["options"], json!({"x": 1}));
        assert_eq!(leech["messages"][0]["raw_json"], "{\"id\":10}");
        assert_eq!(leech["actions"][0]["details"], json!({"raw": ".leech db"}));
        assert_eq!(leech["next_job"], 7);
        let shift = store.get("assets/shift/shift_v2.json");
        assert_eq!(shift["rules"]["-1001"]["options"], json!(["all", "silent"]));
        assert_eq!(shift["rules"]["-1001"]["linkMode"], "exclude"); // extras 展开
        assert_eq!(shift["rules"]["-1003"]["paused"], true);
        assert_eq!(shift["stats"]["2024-01-01"]["-1001"]["total"], 7);
        assert_eq!(shift["backups"]["task1"]["status"], "paused");
        assert_eq!(shift["config"]["statsRetentionDays"], 7);
        assert_eq!(shift["config"]["useLowdb"], true);
        let autodel = store.get("assets/autodel/autodel.json");
        assert_eq!(autodel["settings"]["0"], 45); // legacy 覆盖旧全局 30
        assert_eq!(autodel["settings"]["-1001"], 60);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn idempotent_second_run_and_restored_db() {
        let root = temp_root("idem");
        build_all(&root);
        let store = Store::new(root.clone());
        let first = migrate_all(&store);
        assert!(first.migrated().count() == 9);
        let snapshot: Vec<Value> = [
            "assets/alias/alias.json", "assets/keyword/keyword.json",
            "assets/lottery/lottery.json", "assets/leech/leech.json",
            "assets/shift/shift_v2.json", "assets/sure/sure.json",
        ].iter().map(|p| store.get(p)).collect();
        // 第二次：无 .db，全部跳过
        let second = migrate_all(&store);
        assert!(second.dbs.iter().all(|d| matches!(d.status, Status::Skipped(_))));
        // 把备份放回原位再跑：合并去重，新增全为 0，数据不变（marker 除外）
        for d in first.migrated() {
            std::fs::copy(d.backup.as_ref().unwrap(), root.join(d.db_rel)).unwrap();
        }
        let third = migrate_all(&store);
        for d in third.migrated() {
            assert_eq!(d.inserted_total(), 0, "{} re-inserted", d.name);
        }
        for (path, before) in [
            "assets/alias/alias.json", "assets/keyword/keyword.json",
            "assets/lottery/lottery.json", "assets/leech/leech.json",
            "assets/shift/shift_v2.json", "assets/sure/sure.json",
        ].iter().zip(snapshot) {
            let mut after = store.get(path);
            let mut before = before;
            obj(&mut after).remove("_sqlite_migration");
            obj(&mut before).remove("_sqlite_migration");
            assert_eq!(after, before, "{path} changed on re-migrate");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn existing_json_wins_on_conflict() {
        let root = temp_root("wins");
        build_all(&root);
        let store = Store::new(root.clone());
        store.set("assets/alias/alias.json",
                  json!({"aliases": [{"original": "sb", "final": "mute"}]})).unwrap();
        store.set("assets/sudo/sudo.json", json!({
            "users": [{"uid": 111, "username": "@new"}], "chats": [], "msgs": [], "next_msg": 1,
        })).unwrap();
        let report = migrate_all(&store);
        assert_eq!(table(&report, "alias", "aliases").inserted, 1); // 只补 st
        assert_eq!(table(&report, "sudo", "users").inserted, 1); // 只补 222
        let alias = store.get("assets/alias/alias.json");
        assert_eq!(alias["aliases"][0]["final"], "mute");
        assert_eq!(alias["aliases"].as_array().unwrap().len(), 2);
        let sudo = store.get("assets/sudo/sudo.json");
        assert_eq!(sudo["users"][0]["username"], "@new");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_db_fails_alone_and_shift_command_path() {
        let root = temp_root("corrupt");
        build_all(&root);
        std::fs::write(root.join("assets/alias/alias.db"), b"not a sqlite file").unwrap();
        let store = Store::new(root.clone());
        let report = migrate_all(&store);
        let alias = report.dbs.iter().find(|d| d.name == "alias").unwrap();
        assert!(matches!(alias.status, Status::Failed(_)), "{:?}", alias.status);
        assert!(root.join("assets/alias/alias.db").exists()); // 失败不改名
        assert!(report.dbs.iter().filter(|d| d.name != "alias")
            .all(|d| d.status == Status::Migrated));
        // .shift migrate 路径：已迁移后再次调用应跳过（已是 lowdb）
        let again = migrate_shift(&store);
        assert!(matches!(again.status, Status::Skipped(_)));
        let _ = std::fs::remove_dir_all(root);
    }
}
