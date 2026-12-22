use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub group: Option<String>,
    pub kind: SessionKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortForward {
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JumpHost {
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub username: String,
    pub auth: AuthKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionKind {
    Local {
        #[serde(default)]
        shell: Option<String>,
    },
    Ssh {
        host: String,
        #[serde(default = "default_port")]
        port: u16,
        username: String,
        auth: AuthKind,
        #[serde(default = "default_keepalive")]
        keepalive_secs: u64,
        #[serde(default)]
        local_forwards: Vec<PortForward>,
        #[serde(default)]
        jump_hosts: Vec<JumpHost>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthKind {
    Password,
    Key { path: String },
}

fn default_port() -> u16 {
    22
}

pub fn default_keepalive() -> u64 {
    30
}

pub fn format_port_forwards(forwards: &[PortForward]) -> String {
    forwards
        .iter()
        .map(|f| format!("{}:{}:{}", f.local_port, f.remote_host, f.remote_port))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keyring account name used to store a jump host's password.
pub fn jump_secret_key(host: &str, username: &str) -> String {
    format!("jump_{}_{}", host.trim(), username.trim())
}

pub fn format_jump_hosts(jumps: &[JumpHost]) -> String {
    jumps
        .iter()
        .map(|j| {
            if j.port == 22 {
                format!("{}@{}", j.username, j.host)
            } else {
                format!("{}@{}:{}", j.username, j.host, j.port)
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Parse a comma-separated jump-host chain like `user@host1,user@host2:2222`.
pub fn parse_jump_hosts(text: &str) -> Result<Vec<JumpHost>, String> {
    let mut out = Vec::new();
    let trimmed_all = text.trim();
    if trimmed_all.is_empty() {
        return Ok(out);
    }
    for (idx, raw) in trimmed_all.split(',').enumerate() {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        // Format: [user@]host[:port]  (user optional; defaults to same as target login user at connect time)
        let (user_part, host_port) = match item.rsplit_once('@') {
            Some((u, hp)) => (Some(u.trim()), hp.trim()),
            None => (None, item),
        };
        if host_port.is_empty() {
            return Err(format!("跳板机第 {} 项格式错误（应为 [user@]host[:port]）", idx + 1));
        }
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => {
                let port: u16 = p
                    .trim()
                    .parse()
                    .ok()
                    .filter(|v: &u16| *v > 0)
                    .ok_or_else(|| format!("跳板机第 {} 项端口无效", idx + 1))?;
                (h.trim().to_owned(), port)
            }
            None => (host_port.to_owned(), 22),
        };
        if host.is_empty() {
            return Err(format!("跳板机第 {} 项主机不能为空", idx + 1));
        }
        let username = user_part
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_default();
        out.push(JumpHost {
            host,
            port,
            username,
            auth: AuthKind::Password,
        });
    }
    Ok(out)
}

pub fn parse_port_forwards(text: &str) -> Result<Vec<PortForward>, String> {
    let mut out = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() != 3 {
            return Err(format!(
                "端口转发第 {} 行格式错误（应为 本地端口:远程主机:远程端口）",
                idx + 1
            ));
        }
        let local_port: u16 = parts[0]
            .trim()
            .parse()
            .ok()
            .filter(|p: &u16| *p > 0)
            .ok_or_else(|| format!("端口转发第 {} 行本地端口无效", idx + 1))?;
        let remote_host = parts[1].trim();
        if remote_host.is_empty() {
            return Err(format!("端口转发第 {} 行远程主机不能为空", idx + 1));
        }
        let remote_port: u16 = parts[2]
            .trim()
            .parse()
            .ok()
            .filter(|p: &u16| *p > 0)
            .ok_or_else(|| format!("端口转发第 {} 行远程端口无效", idx + 1))?;
        out.push(PortForward {
            local_port,
            remote_host: remote_host.to_owned(),
            remote_port,
        });
    }
    Ok(out)
}

impl Profile {
    pub fn summary(&self) -> String {
        match &self.kind {
            SessionKind::Local { shell } => match shell.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(shell) => format!("本地 · {shell}"),
                None => "本地".to_owned(),
            },
            SessionKind::Ssh {
                username,
                host,
                port,
                ..
            } => format!("SSH · {username}@{host}:{port}"),
        }
    }

    pub fn is_ssh(&self) -> bool {
        matches!(self.kind, SessionKind::Ssh { .. })
    }

    pub fn group_label(&self) -> &str {
        self.group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("未分组")
    }

    pub fn matches_filter(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        if self.name.to_lowercase().contains(query_lower)
            || self.group_label().to_lowercase().contains(query_lower)
        {
            return true;
        }
        match &self.kind {
            SessionKind::Local { shell } => shell
                .as_deref()
                .is_some_and(|s| s.to_lowercase().contains(query_lower)),
            SessionKind::Ssh {
                host, username, ..
            } => {
                host.to_lowercase().contains(query_lower)
                    || username.to_lowercase().contains(query_lower)
            }
        }
    }
}

pub fn default_profiles() -> Vec<Profile> {
    vec![Profile {
        name: "本地终端".to_owned(),
        group: None,
        kind: SessionKind::Local { shell: None },
    }]
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term")
        .join("sessions.json")
}

pub fn load_profiles() -> Vec<Profile> {
    let path = config_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return default_profiles();
    };
    match serde_json::from_str::<Vec<Profile>>(&text) {
        Ok(mut profiles) => {
            if profiles.is_empty() {
                profiles = default_profiles();
            }
            profiles
        }
        Err(err) => {
            eprintln!("failed to parse {}: {err}", path.display());
            default_profiles()
        }
    }
}

pub fn save_profiles(profiles: &[Profile]) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    }
    let text = serde_json::to_string_pretty(profiles).map_err(|e| format!("序列化会话失败: {e}"))?;
    fs::write(&path, text).map_err(|e| format!("写入 {} 失败: {e}", path.display()))
}

pub fn default_export_path() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term-sessions.json")
}

pub fn export_profiles_to(path: &Path, profiles: &[Profile]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
    let text = serde_json::to_string_pretty(profiles).map_err(|e| format!("序列化会话失败: {e}"))?;
    fs::write(path, text).map_err(|e| format!("导出到 {} 失败: {e}", path.display()))
}

pub fn import_profiles_from(
    path: &Path,
    existing: &mut Vec<Profile>,
) -> Result<(usize, usize), String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let imported: Vec<Profile> =
        serde_json::from_str(&text).map_err(|e| format!("解析 JSON 失败: {e}"))?;
    let mut added = 0usize;
    let mut skipped = 0usize;
    for profile in imported {
        if existing.iter().any(|p| p.name == profile.name) {
            skipped += 1;
        } else {
            existing.push(profile);
            added += 1;
        }
    }
    Ok((added, skipped))
}

pub fn ssh_config_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh")
        .join("config")
}

pub fn parse_ssh_config_str(text: &str) -> Vec<Profile> {
    struct Entry {
        aliases: Vec<String>,
        hostname: Option<String>,
        port: u16,
        user: Option<String>,
        identity: Option<String>,
        forwards: Vec<PortForward>,
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut current: Option<Entry> = None;

    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_whitespace() || c == '=');
        let key = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let val = parts.next().unwrap_or("").trim().trim_start_matches('=').trim();
        if val.is_empty() {
            continue;
        }

        if key == "host" {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            let aliases: Vec<String> = val
                .split_whitespace()
                .filter(|a| !a.contains('*') && !a.contains('?') && !a.starts_with('!'))
                .map(|s| s.to_owned())
                .collect();
            if !aliases.is_empty() {
                current = Some(Entry {
                    aliases,
                    hostname: None,
                    port: 22,
                    user: None,
                    identity: None,
                    forwards: Vec::new(),
                });
            }
            continue;
        }

        let Some(entry) = current.as_mut() else {
            continue;
        };
        match key.as_str() {
            "hostname" => entry.hostname = Some(val.to_owned()),
            "port" => {
                if let Ok(p) = val.parse::<u16>()
                    && p > 0 {
                        entry.port = p;
                    }
            }
            "user" => entry.user = Some(val.to_owned()),
            "identityfile" => {
                if entry.identity.is_none() {
                    let expanded = if let Some(rest) = val.strip_prefix("~/").or_else(|| val.strip_prefix("~\\")) {
                        dirs::home_dir()
                            .map(|h| h.join(rest).to_string_lossy().into_owned())
                            .unwrap_or_else(|| val.to_owned())
                    } else {
                        val.to_owned()
                    };
                    entry.identity = Some(expanded);
                }
            }
            "localforward" => {
                let mut fparts = val.split_whitespace();
                if let (Some(local_part), Some(remote_part)) = (fparts.next(), fparts.next()) {
                    let local_port = local_part
                        .rsplit(':')
                        .next()
                        .and_then(|p| p.parse::<u16>().ok())
                        .filter(|p| *p > 0);
                    let mut rsplit = remote_part.rsplitn(2, ':');
                    let remote_port = rsplit
                        .next()
                        .and_then(|p| p.parse::<u16>().ok())
                        .filter(|p| *p > 0);
                    let remote_host = rsplit.next().map(|h| h.trim_matches(['[', ']']));
                    if let (Some(lp), Some(rh), Some(rp)) = (local_port, remote_host, remote_port) {
                        entry.forwards.push(PortForward {
                            local_port: lp,
                            remote_host: rh.to_owned(),
                            remote_port: rp,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }

    let default_user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "root".to_owned());

    let mut profiles = Vec::new();
    for entry in entries {
        for alias in entry.aliases {
            let host = entry.hostname.clone().unwrap_or_else(|| alias.clone());
            let username = entry.user.clone().unwrap_or_else(|| default_user.clone());
            let auth = match &entry.identity {
                Some(path) => AuthKind::Key { path: path.clone() },
                None => AuthKind::Password,
            };
            profiles.push(Profile {
                name: alias,
                group: Some("ssh_config".to_owned()),
                kind: SessionKind::Ssh {
                    host,
                    port: entry.port,
                    username,
                    auth,
                    keepalive_secs: default_keepalive(),
                    local_forwards: entry.forwards.clone(),
                    jump_hosts: Vec::new(),
                },
            });
        }
    }
    profiles
}

pub fn import_from_ssh_config(existing: &mut Vec<Profile>) -> Result<(usize, usize), String> {
    let path = ssh_config_path();
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let imported = parse_ssh_config_str(&text);
    let mut added = 0usize;
    let mut skipped = 0usize;
    for profile in imported {
        if existing.iter().any(|p| p.name == profile.name) {
            skipped += 1;
        } else {
            existing.push(profile);
            added += 1;
        }
    }
    Ok((added, skipped))
}

const KEYRING_SERVICE: &str = "rust-term";

pub fn save_secret(profile_name: &str, secret: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, profile_name)
        .map_err(|e| format!("打开系统凭据存储失败: {e}"))?;
    entry
        .set_password(secret)
        .map_err(|e| format!("保存密码失败: {e}"))
}

pub fn load_secret(profile_name: &str) -> Option<String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, profile_name).ok()?;
    entry.get_password().ok()
}

pub fn delete_secret(profile_name: &str) {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, profile_name) {
        let _ = entry.delete_credential();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_json_roundtrip() {
        let profiles = vec![
            Profile {
                name: "本地终端".to_owned(),
                group: None,
                kind: SessionKind::Local { shell: None },
            },
            Profile {
                name: "prod".to_owned(),
                group: Some("生产环境".to_owned()),
                kind: SessionKind::Ssh {
                    host: "example.com".to_owned(),
                    port: 2222,
                    username: "root".to_owned(),
                    auth: AuthKind::Key {
                        path: "/home/user/.ssh/id_ed25519".to_owned(),
                    },
                    keepalive_secs: 30,
                    local_forwards: vec![PortForward {
                        local_port: 3307,
                        remote_host: "127.0.0.1".to_owned(),
                        remote_port: 3306,
                    }],
                    jump_hosts: Vec::new(),
                },
            },
        ];
        let text = serde_json::to_string(&profiles).expect("serialize");
        let parsed: Vec<Profile> = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "本地终端");
        assert!(!parsed[0].is_ssh());
        assert!(parsed[1].is_ssh());
        assert_eq!(parsed[1].summary(), "SSH · root@example.com:2222");
    }

    #[test]
    fn parse_port_forwards_and_ssh_config() {
        let fwds = parse_port_forwards("3307:127.0.0.1:3306\n# comment\n8080:localhost:80").unwrap();
        assert_eq!(fwds.len(), 2);
        assert_eq!(fwds[0].local_port, 3307);
        assert_eq!(fwds[1].remote_port, 80);

        let cfg = r#"
Host *
    ServerAliveInterval 60

Host prod-web
    HostName 10.0.0.5
    Port 2200
    User deploy
    IdentityFile ~/.ssh/id_ed25519
    LocalForward 5433 127.0.0.1:5432
"#;
        let parsed = parse_ssh_config_str(cfg);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "prod-web");
        assert_eq!(parsed[0].group.as_deref(), Some("ssh_config"));
        match &parsed[0].kind {
            SessionKind::Ssh {
                host,
                port,
                username,
                local_forwards,
                ..
            } => {
                assert_eq!(host, "10.0.0.5");
                assert_eq!(*port, 2200);
                assert_eq!(username, "deploy");
                assert_eq!(local_forwards.len(), 1);
                assert_eq!(local_forwards[0].local_port, 5433);
            }
            _ => panic!("expected ssh"),
        }
    }
}
