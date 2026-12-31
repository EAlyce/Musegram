use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// JSON 文档存储，兼容 lowdb 8 的 .jsonl 快照行格式：
/// 读取时取首行快照并浅合并后续行；写回单行快照（旧版可直接读）。
#[derive(Clone)]
pub struct Store { inner: Arc<Mutex<HashMap<PathBuf, Value>>>, root: PathBuf }
impl Store {
    pub fn new(root: PathBuf) -> Self { Self { inner: Arc::new(Mutex::new(HashMap::new())), root } }
    fn path(&self, rel: &str) -> PathBuf {
        let mut p = self.root.join(rel);
        if p.extension().map(|e| e == "json").unwrap_or(false) { p.set_extension("jsonl"); }
        p
    }
    pub fn get(&self, rel: &str) -> Value {
        let p = self.path(rel);
        if let Some(v) = self.inner.lock().unwrap().get(&p) { return v.clone(); }
        let mut data = Value::Object(Default::default());
        if let Ok(text) = std::fs::read_to_string(&p) {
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
            self.inner.lock().unwrap().insert(p, data.clone());
        }
        data
    }
    pub fn set(&self, rel: &str, value: Value) -> anyhow::Result<()> {
        let p = self.path(rel);
        if let Some(parent) = p.parent() { std::fs::create_dir_all(parent)?; }
        let tmp = p.with_extension("jsonl.tmp");
        std::fs::write(&tmp, serde_json::to_string(&value)? + "\n")?;
        std::fs::rename(&tmp, &p)?;
        if serde_json::to_string(&value).map(|s| s.len()).unwrap_or(0) < 5_000_000 {
            self.inner.lock().unwrap().insert(p, value);
        } else {
            self.inner.lock().unwrap().remove(&p);
        }
        Ok(())
    }
    pub fn update<F: FnOnce(&mut Value)>(&self, rel: &str, f: F) -> anyhow::Result<Value> {
        let mut v = self.get(rel); f(&mut v); self.set(rel, v.clone())?; Ok(v)
    }
    pub fn root(&self) -> &Path { &self.root }
}
