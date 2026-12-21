use std::process::Command;

use eframe::egui::Color32;

const COLOR_ERROR: Color32 = Color32::from_rgb(248, 113, 113);
const COLOR_WARN: Color32 = Color32::from_rgb(251, 191, 36);
const COLOR_OK: Color32 = Color32::from_rgb(74, 222, 128);

/// Scan a rendered terminal row string and return per-char highlight colors for
/// common log keywords (`ERROR`, `FATAL`, `PANIC`, `WARN`, `SUCCESS`, `OK`, etc.).
///
/// The caller should only apply these colors to cells that use the terminal's
/// default foreground color so explicit ANSI colors are never clobbered.
pub fn scan_log_highlights(chars: &[char]) -> Vec<Option<Color32>> {
    let n = chars.len();
    let mut out = vec![None; n];
    let mut i = 0;

    while i < n {
        if !is_word_char(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && is_word_char(chars[i]) {
            i += 1;
        }
        let end = i;
        let len = end - start;
        if !(2..=12).contains(&len) {
            continue;
        }

        // Fast ASCII word match without allocating.
        let mut buf = [0u8; 12];
        let mut ascii_only = true;
        for (idx, &ch) in chars[start..end].iter().enumerate() {
            if ch.is_ascii() {
                buf[idx] = ch as u8;
            } else {
                ascii_only = false;
                break;
            }
        }
        if !ascii_only {
            continue;
        }
        let word = &buf[..len];
        let color = classify_log_word(word);
        if let Some(c) = color {
            for slot in &mut out[start..end] {
                *slot = Some(c);
            }
        }
    }

    out
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn classify_log_word(word: &[u8]) -> Option<Color32> {
    // Uppercase-only exact match for short tokens like "OK" / "ERR" to avoid false positives.
    if word == b"OK" || word == b"PASS" || word == b"PASSED" {
        return Some(COLOR_OK);
    }
    if word == b"ERR" {
        return Some(COLOR_ERROR);
    }

    let mut upper = [0u8; 12];
    for (i, &b) in word.iter().enumerate() {
        upper[i] = b.to_ascii_uppercase();
    }
    match &upper[..word.len()] {
        b"ERROR" | b"FATAL" | b"PANIC" | b"CRITICAL" | b"EXCEPTION" | b"FAILED" => {
            Some(COLOR_ERROR)
        }
        b"WARN" | b"WARNING" | b"DEPRECATED" => Some(COLOR_WARN),
        b"SUCCESS" | b"SUCCEEDED" => Some(COLOR_OK),
        _ => None,
    }
}

/// Find an `http://` or `https://` URL spanning `target_col` in a row of cell characters.
/// Returns `(start_col, end_col_exclusive, url_string)`.
pub fn find_url_at_col(chars: &[char], target_col: usize) -> Option<(usize, usize, String)> {
    let n = chars.len();
    if target_col >= n {
        return None;
    }

    let mut i = 0;
    while i < n {
        let is_https = starts_with_ascii(chars, i, "https://");
        let is_http = !is_https && starts_with_ascii(chars, i, "http://");
        if is_https || is_http {
            let start = i;
            let mut end = i + if is_https { 8 } else { 7 };
            while end < n && is_url_char(chars[end]) {
                end += 1;
            }
            // Trim trailing sentence punctuation commonly adjacent to URLs in logs/markdown.
            while end > start + 8
                && matches!(
                    chars[end - 1],
                    '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\'' | '"' | '>'
                )
            {
                end -= 1;
            }
            if target_col >= start && target_col < end {
                let url: String = chars[start..end].iter().collect();
                if url.len() > 8 {
                    return Some((start, end, url));
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

fn starts_with_ascii(chars: &[char], pos: usize, needle: &str) -> bool {
    let nb = needle.as_bytes();
    if pos + nb.len() > chars.len() {
        return false;
    }
    for (offset, &b) in nb.iter().enumerate() {
        let ch = chars[pos + offset];
        if !ch.is_ascii() || (ch as u8).to_ascii_lowercase() != b {
            return false;
        }
    }
    true
}

fn is_url_char(c: char) -> bool {
    c.is_ascii()
        && !c.is_ascii_whitespace()
        && !c.is_ascii_control()
        && !matches!(c, '<' | '>' | '"' | '\'' | '`' | '{' | '}' | '|')
}

/// Safely open an `http://` or `https://` URL in the OS default browser without shell parsing.
pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("仅支持打开 http:// 或 https:// 链接".to_owned());
    }

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", trimmed]);
        c
    };

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(trimmed);
        c
    };

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(trimmed);
        c
    };

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开浏览器: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_error_warn_ok_keywords() {
        let line: Vec<char> = "[INFO] build FAILED, WARN: retry OK".chars().collect();
        let colors = scan_log_highlights(&line);
        let fail_idx = "[INFO] build ".len();
        assert_eq!(colors[fail_idx], Some(COLOR_ERROR));
        let warn_idx = "[INFO] build FAILED, ".len();
        assert_eq!(colors[warn_idx], Some(COLOR_WARN));
        let ok_idx = line.len() - 2;
        assert_eq!(colors[ok_idx], Some(COLOR_OK));
        // Normal word shouldn't be highlighted
        assert_eq!(colors[7], None);
    }

    #[test]
    fn finds_url_and_trims_trailing_punctuation() {
        let line: Vec<char> = "Visit https://github.com/Zgf-git/NexTerm-.git), ok"
            .chars()
            .collect();
        let found = find_url_at_col(&line, 12).unwrap();
        assert_eq!(found.2, "https://github.com/Zgf-git/NexTerm-.git");
        assert!(find_url_at_col(&line, 0).is_none());
    }
}
