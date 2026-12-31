use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    pub api_id: Option<i32>,
    pub api_hash: Option<String>,
    pub session: Option<String>,
    #[serde(default, flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Config {
    pub fn load(dir: &Path) -> Self {
        let p = dir.join("config.json");
        std::fs::read_to_string(&p).ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("config.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(tmp, dir.join("config.json"))?;
        Ok(())
    }
}
pub fn data_dir() -> PathBuf {
    std::env::var("MUSEGRAM_HOME").map(PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}
/// 前缀列表：env MUSEGRAM_PREFIX 优先，其次 root/.env。
/// 分隔符兼容逗号与空白（.prefix 命令写入空格分隔的引号串，
/// 面板写入逗号分隔串，两边都必须能读）。
pub fn parse_prefixes(v: &str) -> Vec<String> {
    v.trim().trim_matches('"').trim_matches('\'')
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}
pub fn prefixes(dir: &Path) -> Vec<String> {
    if let Ok(v) = std::env::var("MUSEGRAM_PREFIX") {
        let p = parse_prefixes(&v);
        if !p.is_empty() { return p; }
    }
    if let Ok(env) = std::fs::read_to_string(dir.join(".env")) {
        for line in env.lines() {
            if let Some(v) = line.trim().strip_prefix("MUSEGRAM_PREFIX=") {
                let p = parse_prefixes(v);
                if !p.is_empty() { return p; }
            }
        }
    }
    vec![".".to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefixes_parse_space_and_comma() {
        assert_eq!(parse_prefixes("\". /\""), vec![".", "/"]);
        assert_eq!(parse_prefixes(".,/"), vec![".", "/"]);
        assert_eq!(parse_prefixes(" . "), vec!["."]);
    }
}
