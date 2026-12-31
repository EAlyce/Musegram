use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// JSON 文档存储，兼容 lowdb 8 的 .jsonl 快照行格式：
/// 读取时取首行快照并浅合并后续行；写回单行快照（旧版可直接读）。
///
/// 并发：缓存与 per-path 锁均为进程全局（多个 Store 实例指向同一文件
/// 时共享），get/set/update 都在 per-path 锁内完成，update 的
/// 读-改-写因此原子化；临时文件名带 pid+序号唯一化，避免并发写
/// 同一 .tmp 互相踩踏。注意 update 的闭包内不得再调用同一文件的
/// store 方法（会死等 per-path 锁）。
#[derive(Clone)]
pub struct Store { root: PathBuf }

fn cache() -> &'static Mutex<HashMap<PathBuf, Value>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Value>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}
fn path_locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn lock_for(p: &Path) -> Arc<Mutex<()>> {
    path_locks().lock().unwrap()
        .entry(p.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl Store {
    pub fn new(root: PathBuf) -> Self { Self { root } }
    fn path(&self, rel: &str) -> PathBuf {
        let mut p = self.root.join(rel);
        if p.extension().map(|e| e == "json").unwrap_or(false) { p.set_extension("jsonl"); }
        p
    }
    fn get_locked(&self, rel: &str, p: &Path) -> Value {
        if let Some(v) = cache().lock().unwrap().get(p) { return v.clone(); }
        let mut data = Value::Object(Default::default());
        if let Ok(text) = std::fs::read_to_string(p) {
            for line in text.lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    match (&mut data, v) {
                        (Value::Object(a), Value::Object(b)) => { for (k, val) in b { a.insert(k, val); } }
                        (d, v) => *d = v,
                    }
                }
            }
        } else if let Ok(text) = std::fs::read_to_string(self.root.join(rel)) {
            if let Ok(v) = serde_json::from_str(&text) { data = v; }
        }
        // 大文件（如 fbi 缓存）不进内存缓存，避免常驻数百 MB
        if serde_json::to_string(&data).map(|s| s.len()).unwrap_or(0) < 5_000_000 {
            cache().lock().unwrap().insert(p.to_path_buf(), data.clone());
        }
        data
    }
    pub fn get(&self, rel: &str) -> Value {
        let p = self.path(rel);
        let lock = lock_for(&p);
        let _guard = lock.lock().unwrap();
        self.get_locked(rel, &p)
    }
    fn set_locked(&self, p: &Path, value: Value) -> anyhow::Result<()> {
        if let Some(parent) = p.parent() { std::fs::create_dir_all(parent)?; }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = p.with_extension(format!("jsonl.tmp.{}.{}", std::process::id(), seq));
        let write = (|| -> anyhow::Result<()> {
            std::fs::write(&tmp, serde_json::to_string(&value)? + "\n")?;
            std::fs::rename(&tmp, p)?;
            Ok(())
        })();
        if write.is_err() { let _ = std::fs::remove_file(&tmp); }
        write?;
        if serde_json::to_string(&value).map(|s| s.len()).unwrap_or(0) < 5_000_000 {
            cache().lock().unwrap().insert(p.to_path_buf(), value);
        } else {
            cache().lock().unwrap().remove(p);
        }
        Ok(())
    }
    pub fn set(&self, rel: &str, value: Value) -> anyhow::Result<()> {
        let p = self.path(rel);
        let lock = lock_for(&p);
        let _guard = lock.lock().unwrap();
        self.set_locked(&p, value)
    }
    pub fn update<F: FnOnce(&mut Value)>(&self, rel: &str, f: F) -> anyhow::Result<Value> {
        let p = self.path(rel);
        let lock = lock_for(&p);
        let _guard = lock.lock().unwrap();
        let mut v = self.get_locked(rel, &p);
        f(&mut v);
        self.set_locked(&p, v.clone())?;
        Ok(v)
    }
    pub fn root(&self) -> &Path { &self.root }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_updates_do_not_lose_writes() {
        let dir = std::env::temp_dir().join(format!("mg-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(dir.clone());
        store.set("assets/x/counter.json", serde_json::json!({"n": 0})).unwrap();
        let mut handles = vec![];
        for _ in 0..8 {
            // 每个线程用独立 Store 实例（同 root），验证全局锁/缓存共享
            let s = Store::new(dir.clone());
            handles.push(std::thread::spawn(move || {
                for _ in 0..50 {
                    s.update("assets/x/counter.json", |v| {
                        let n = v["n"].as_i64().unwrap_or(0);
                        v["n"] = serde_json::json!(n + 1);
                    }).unwrap();
                }
            }));
        }
        for h in handles { h.join().unwrap(); }
        assert_eq!(store.get("assets/x/counter.json")["n"], 400);
        // 临时文件无残留
        let leftovers: Vec<_> = std::fs::read_dir(dir.join("assets/x")).unwrap()
            .flatten().filter(|e| e.file_name().to_string_lossy().contains(".tmp")).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
