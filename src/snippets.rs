use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub name: String,
    pub command: String,
    #[serde(default = "default_auto_enter")]
    pub auto_enter: bool,
}

fn default_auto_enter() -> bool {
    true
}

pub fn default_snippets() -> Vec<Snippet> {
    vec![
        Snippet {
            name: "查看目录详情".to_owned(),
            command: "ls -la".to_owned(),
            auto_enter: true,
        },
        Snippet {
            name: "磁盘占用 (Linux)".to_owned(),
            command: "df -h".to_owned(),
            auto_enter: true,
        },
        Snippet {
            name: "监听端口 (Linux)".to_owned(),
            command: "ss -tulpn".to_owned(),
            auto_enter: true,
        },
        Snippet {
            name: "系统信息 (Windows)".to_owned(),
            command: "Get-ComputerInfo | Select-Object CsName, OsName, OsVersion".to_owned(),
            auto_enter: false,
        },
    ]
}

pub fn snippets_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term")
        .join("snippets.json")
}

pub fn load_snippets() -> Vec<Snippet> {
    let path = snippets_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return default_snippets();
    };
    serde_json::from_str::<Vec<Snippet>>(&text).unwrap_or_else(|_| default_snippets())
}

pub fn save_snippets(snippets: &[Snippet]) -> Result<(), String> {
    let path = snippets_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    }
    let json =
        serde_json::to_string_pretty(snippets).map_err(|e| format!("序列化命令片段失败: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("写入命令片段失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_json_roundtrip() {
        let list = default_snippets();
        let json = serde_json::to_string(&list).unwrap();
        let decoded: Vec<Snippet> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, list);
    }
}
