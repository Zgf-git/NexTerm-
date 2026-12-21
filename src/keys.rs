use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// Stored inside NexTerm's own managed keys vault directory.
    Managed,
    /// Auto-discovered from the user's `~/.ssh/` directory.
    SystemSsh,
}

#[derive(Clone, Debug)]
pub struct SavedKey {
    pub name: String,
    pub path: PathBuf,
    pub source: KeySource,
}

/// NexTerm's managed SSH private key vault directory.
pub fn keys_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term")
        .join("keys")
}

/// Expand leading `~/` or `~\` to the user's home directory and trim quotes.
pub fn expand_key_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

/// List all keys in NexTerm's managed vault plus auto-discovered private keys in `~/.ssh/`.
pub fn list_saved_keys() -> Vec<SavedKey> {
    let mut out = Vec::new();

    // 1. Managed keys vault
    let vault = keys_dir();
    if let Ok(entries) = fs::read_dir(&vault) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name.ends_with(".pub") {
                continue;
            }
            out.push(SavedKey {
                name: name.to_owned(),
                path,
                source: KeySource::Managed,
            });
        }
    }

    // 2. Auto-discovered private keys from ~/.ssh/
    if let Some(ssh_dir) = dirs::home_dir().map(|h| h.join(".ssh"))
        && let Ok(entries) = fs::read_dir(&ssh_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_non_private_ssh_file(name) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size == 0 || size > 64 * 1024 {
                continue;
            }
            if let Ok(head) = fs::read_to_string(&path)
                && looks_like_private_key(&head)
            {
                out.push(SavedKey {
                    name: format!("~/.ssh/{name}"),
                    path,
                    source: KeySource::SystemSsh,
                });
            }
        }
    }

    out.sort_by(|a, b| {
        let rank_a = match a.source {
            KeySource::Managed => 0,
            KeySource::SystemSsh => 1,
        };
        let rank_b = match b.source {
            KeySource::Managed => 0,
            KeySource::SystemSsh => 1,
        };
        rank_a.cmp(&rank_b).then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn is_non_private_ssh_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || lower.ends_with(".pub")
        || matches!(
            lower.as_str(),
            "config"
                | "known_hosts"
                | "known_hosts.old"
                | "authorized_keys"
                | "authorized_keys2"
                | "environment"
                | "rc"
        )
}

pub fn looks_like_private_key(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----")
}

/// Detect PuTTY's `.ppk` format, which russh cannot parse directly.
pub fn looks_like_ppk(content: &str) -> bool {
    content.trim_start().starts_with("PuTTY-User-Key-File-")
}

/// Validate and copy an existing private key file into NexTerm's managed vault.
pub fn import_key_file(src_path: &Path, custom_name: Option<&str>) -> Result<SavedKey, String> {
    import_key_file_to(&keys_dir(), src_path, custom_name)
}

fn import_key_file_to(
    vault_dir: &Path,
    src_path: &Path,
    custom_name: Option<&str>,
) -> Result<SavedKey, String> {
    if !src_path.is_file() {
        return Err(format!("找不到私钥文件: {}", src_path.display()));
    }
    if src_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pub"))
    {
        return Err("你选择的是公钥 (.pub)，请选择对应的私钥文件".to_owned());
    }
    let content =
        fs::read_to_string(src_path).map_err(|e| format!("读取私钥文件失败: {e}"))?;
    let default_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("imported_key.pem");
    let target_name = custom_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_name);
    save_key_content_to(vault_dir, target_name, &content)
}

/// Validate and save pasted private key content into NexTerm's managed vault.
pub fn save_key_content(name: &str, content: &str) -> Result<SavedKey, String> {
    save_key_content_to(&keys_dir(), name, content)
}

fn save_key_content_to(
    vault_dir: &Path,
    name: &str,
    content: &str,
) -> Result<SavedKey, String> {
    let clean_name = sanitize_key_name(name)?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("私钥内容不能为空".to_owned());
    }
    if looks_like_ppk(trimmed) {
        return Err(
            "检测到 PuTTY .ppk 格式，暂不支持。请用 PuTTYgen 打开后选择 Conversions > Export OpenSSH key 导出，再重新上传".to_owned(),
        );
    }
    if !looks_like_private_key(trimmed) {
        return Err(
            "内容看起来不像有效的 OpenSSH / PEM 私钥（需以 -----BEGIN xxx PRIVATE KEY----- 开头）".to_owned(),
        );
    }

    fs::create_dir_all(vault_dir).map_err(|e| format!("创建密钥库目录失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(vault_dir, fs::Permissions::from_mode(0o700));
    }

    let dest = vault_dir.join(&clean_name);
    let mut normalized = trimmed.replace("\r\n", "\n");
    normalized.push('\n');
    fs::write(&dest, normalized.as_bytes()).map_err(|e| format!("保存私钥失败: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    }

    Ok(SavedKey {
        name: clean_name,
        path: dest,
        source: KeySource::Managed,
    })
}

/// Delete a key from NexTerm's managed vault (never touches `~/.ssh/`).
pub fn delete_managed_key(path: &Path) -> Result<(), String> {
    delete_managed_key_in(&keys_dir(), path)
}

fn delete_managed_key_in(vault_dir: &Path, path: &Path) -> Result<(), String> {
    let canonical_vault = fs::canonicalize(vault_dir)
        .map_err(|e| format!("无法访问密钥库目录: {e}"))?;
    let canonical_target =
        fs::canonicalize(path).map_err(|e| format!("找不到要删除的私钥: {e}"))?;
    if !canonical_target.starts_with(&canonical_vault) || canonical_target == canonical_vault {
        return Err("只能删除 NexTerm 密钥库中托管的私钥，系统 ~/.ssh/ 文件不会被删除".to_owned());
    }
    fs::remove_file(&canonical_target).map_err(|e| format!("删除私钥失败: {e}"))
}

fn sanitize_key_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("私钥名称不能为空".to_owned());
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err("私钥名称不能包含路径分隔符或 '..'".to_owned());
    }
    let mut out = String::new();
    for ch in trimmed.chars() {
        if matches!(ch, ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control() {
            out.push('_');
        } else if ch.is_whitespace() {
            out.push('-');
        } else {
            out.push(ch);
        }
        if out.chars().count() >= 64 {
            break;
        }
    }
    let out = out.trim_matches(['.', ' ']).to_owned();
    if out.is_empty() {
        return Err("私钥名称无效".to_owned());
    }
    Ok(out)
}

/// Open a native OS file picker dialog to choose an SSH private key file.
pub fn pick_key_file_dialog() -> Option<PathBuf> {
    // Put "all files" first so extensionless keys such as `id_rsa` / `id_ed25519`
    // are visible by default on Windows (extension filters hide them).
    let mut dialog = rfd::FileDialog::new()
        .set_title("选择 SSH 私钥文件（OpenSSH / PEM，不支持 .ppk）")
        .add_filter("所有文件 (*)", &["*"])
        .add_filter("SSH 私钥 (*.pem, *.key)", &["pem", "key", "rsa", "ed25519", "ecdsa"]);
    if let Some(ssh_dir) = dirs::home_dir().map(|h| h.join(".ssh"))
        && ssh_dir.is_dir()
    {
        dialog = dialog.set_directory(ssh_dir);
    }
    dialog.pick_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMMY_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjE=\n-----END OPENSSH PRIVATE KEY-----\n";

    #[test]
    fn save_import_and_delete_managed_key() {
        let dir = std::env::temp_dir().join(format!("nexterm-key-vault-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // Save pasted key
        let saved = save_key_content_to(&dir, "prod-bastion.pem", DUMMY_KEY).unwrap();
        assert_eq!(saved.name, "prod-bastion.pem");
        assert!(saved.path.is_file());

        // Reject invalid key content
        assert!(save_key_content_to(&dir, "bad.pem", "not a key").is_err());

        // Reject path traversal
        assert!(save_key_content_to(&dir, "../escape.pem", DUMMY_KEY).is_err());

        // Reject .pub files on import
        let pub_file = dir.join("id_ed25519.pub");
        fs::write(&pub_file, "ssh-ed25519 AAAA...").unwrap();
        assert!(import_key_file_to(&dir, &pub_file, None).is_err());

        // Import valid key file
        let imported = import_key_file_to(&dir, &saved.path, Some("copied.pem")).unwrap();
        assert!(imported.path.is_file());

        // Delete managed key
        delete_managed_key_in(&dir, &imported.path).unwrap();
        assert!(!imported.path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expand_key_path_trims_quotes() {
        let p = expand_key_path("  \"C:\\keys\\my.pem\"  ");
        assert_eq!(p, PathBuf::from("C:\\keys\\my.pem"));
    }
}
