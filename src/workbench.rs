use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub kind: String,
    pub payload: serde_json::Value,
    pub status: String, // pending|running|done|failed
    pub attempts: u32,
    pub max_attempts: u32,
    pub created_at: i64,
}

/// 持久队列：JSONL 快照落盘。启动恢复时 running 且 attempts>=max 的标记 failed 不重放
/// （.restart 防重放语义），其余 running 回到 pending。
pub struct Workbench { path: PathBuf, tasks: Mutex<Vec<Task>> }
impl Workbench {
    pub fn open(root: &std::path::Path) -> Self {
        let dir = root.join("assets/workbench");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("queue.jsonl");
        let mut tasks: Vec<Task> = std::fs::read_to_string(&path).ok()
            .and_then(|s| s.lines().last().and_then(|l| serde_json::from_str(l).ok()))
            .unwrap_or_default();
        for t in tasks.iter_mut() {
            if t.status == "running" {
                t.status = if t.attempts >= t.max_attempts { "failed".into() } else { "pending".into() };
            }
        }
        let wb = Self { path, tasks: Mutex::new(tasks) };
        wb.persist();
        wb
    }
    fn persist(&self) {
        let tasks = self.tasks.lock().unwrap();
        if let Ok(s) = serde_json::to_string(&*tasks) {
            let tmp = self.path.with_extension("jsonl.tmp");
            if std::fs::write(&tmp, s + "\n").is_ok() { let _ = std::fs::rename(tmp, &self.path); }
        }
    }
    pub fn enqueue(&self, kind: &str, payload: serde_json::Value, max_attempts: u32) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.tasks.lock().unwrap().push(Task {
            id: id.clone(), kind: kind.into(), payload, status: "pending".into(),
            attempts: 0, max_attempts, created_at: chrono::Utc::now().timestamp(),
        });
        self.persist();
        id
    }
    pub fn claim(&self, kind: &str) -> Option<Task> {
        let mut tasks = self.tasks.lock().unwrap();
        let t = tasks.iter_mut().find(|t| t.kind == kind && t.status == "pending")?;
        t.status = "running".into();
        t.attempts += 1;
        let out = t.clone();
        drop(tasks);
        self.persist();
        Some(out)
    }
    pub fn finish(&self, id: &str, ok: bool) {
        let mut tasks = self.tasks.lock().unwrap();
        if let Some(t) = tasks.iter_mut().find(|t| t.id == id) {
            t.status = if ok { "done".into() } else if t.attempts >= t.max_attempts { "failed".into() } else { "pending".into() };
        }
        drop(tasks);
        self.persist();
    }
    pub fn pending_count(&self) -> usize {
        self.tasks.lock().unwrap().iter().filter(|t| t.status == "pending" || t.status == "running").count()
    }
}
