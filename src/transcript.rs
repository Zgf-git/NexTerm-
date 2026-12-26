use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use serde::{Deserialize, Serialize};

use crate::session::EventProxy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptFormat {
    Markdown,
    Text,
    Json,
}

impl TranscriptFormat {
    pub fn extension(self) -> &'static str {
        match self {
            TranscriptFormat::Markdown => "md",
            TranscriptFormat::Text => "txt",
            TranscriptFormat::Json => "json",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TranscriptFormat::Markdown => "Markdown (.md) — 推荐给 AI Agent",
            TranscriptFormat::Text => "纯文本 (.txt)",
            TranscriptFormat::Json => "结构化 JSON (.json)",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptRecord {
    pub title: String,
    pub exported_at: String,
    pub source: String,
    pub line_count: usize,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct TranscriptEntry {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub modified_secs: u64,
    pub ext: String,
}

pub fn default_transcript_dir() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term-sessions")
}

pub fn resolve_transcript_dir(configured: Option<&str>) -> PathBuf {
    match configured.map(str::trim).filter(|s| !s.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => default_transcript_dir(),
    }
}

/// Extract clean lines from the terminal's full scrollback + viewport grid.
pub fn extract_lines(term: &Term<EventProxy>) -> Vec<String> {
    let grid = term.grid();
    let top = grid.topmost_line().0;
    let bottom = grid.bottommost_line().0;
    let cols = grid.columns();

    let mut lines = Vec::with_capacity((bottom - top + 1).max(0) as usize);
    for line_idx in top..=bottom {
        let row = &grid[Line(line_idx)];
        let mut s = String::new();
        for col in 0..cols {
            let cell = &row[Column(col)];
            if cell.flags.intersects(
                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
            ) {
                continue;
            }
            s.push(cell.c);
            if let Some(zw) = cell.zerowidth() {
                for ch in zw {
                    s.push(*ch);
                }
            }
        }
        let trimmed = s.trim_end().to_owned();
        lines.push(trimmed);
    }

    // Trim leading and trailing empty lines for a clean transcript.
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let first_non_empty = lines.iter().position(|l| !l.is_empty()).unwrap_or(lines.len());
    lines.drain(..first_non_empty);
    lines
}

/// Longest run of consecutive backticks in `text`. Used to pick a Markdown code fence that
/// content containing ``` (or longer runs) cannot close prematurely.
fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0usize;
    for line in text.lines() {
        let mut run = 0usize;
        for ch in line.chars() {
            if ch == '`' {
                run += 1;
                longest = longest.max(run);
            } else {
                run = 0;
            }
        }
    }
    longest
}

/// Backtick fence strictly longer than any backtick run in the enclosed content (min 3).
fn markdown_fence(longest_run: usize) -> String {
    "`".repeat(longest_run.max(2) + 1)
}

pub fn format_transcript(record: &TranscriptRecord, format: TranscriptFormat) -> Result<String, String> {
    match format {
        TranscriptFormat::Markdown => {
            let mut out = String::new();
            out.push_str(&format!("# 终端会话记录：{}\n\n", record.title));
            out.push_str(&format!("- **导出时间**：{}\n", record.exported_at));
            out.push_str(&format!("- **会话来源**：{}\n", record.source));
            out.push_str(&format!("- **记录行数**：{}\n\n", record.line_count));
            out.push_str("## 终端输出记录\n\n");
            // Choose a fence longer than any backtick run in the content so neither ``` nor
            // longer runs (nor tildes) can terminate the code block early.
            let longest = record
                .lines
                .iter()
                .map(|l| longest_backtick_run(l))
                .max()
                .unwrap_or(0);
            let fence = markdown_fence(longest);
            out.push_str(&fence);
            out.push_str("text\n");
            for line in &record.lines {
                out.push_str(line);
                out.push('\n');
            }
            out.push_str(&fence);
            out.push('\n');
            Ok(out)
        }
        TranscriptFormat::Text => {
            let mut out = String::new();
            out.push_str(&format!(
                "=== 终端会话记录: {} | {} | {} ({} 行) ===\n\n",
                record.title, record.exported_at, record.source, record.line_count
            ));
            for line in &record.lines {
                out.push_str(line);
                out.push('\n');
            }
            Ok(out)
        }
        TranscriptFormat::Json => {
            serde_json::to_string_pretty(record).map_err(|e| format!("序列化记录失败: {e}"))
        }
    }
}

pub fn save_transcript(
    dir: &Path,
    title: &str,
    source: &str,
    lines: Vec<String>,
    format: TranscriptFormat,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("创建沉淀目录失败: {e}"))?;

    let (stamp_file, stamp_human) = current_timestamp_strings();
    let safe_title = sanitize_filename(title);
    let base_name = if safe_title.is_empty() {
        format!("{stamp_file}_session")
    } else {
        format!("{stamp_file}_{safe_title}")
    };
    let path = dir.join(format!("{base_name}.{}", format.extension()));

    let record = TranscriptRecord {
        title: title.to_owned(),
        exported_at: stamp_human,
        source: source.to_owned(),
        line_count: lines.len(),
        lines,
    };
    let content = format_transcript(&record, format)?;
    fs::write(&path, content).map_err(|e| format!("写入记录文件失败: {e}"))?;
    Ok(path)
}

pub fn list_transcripts(dir: &Path) -> Vec<TranscriptEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let path = item.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "md" | "txt" | "json") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let meta = item.metadata().ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified_secs = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(TranscriptEntry {
            name,
            path,
            size,
            modified_secs,
            ext,
        });
    }
    entries.sort_by(|a, b| b.modified_secs.cmp(&a.modified_secs).then_with(|| b.name.cmp(&a.name)));
    entries
}

pub fn build_agent_resume_prompt(path: &Path) -> String {
    format!(
        "请先阅读这份历史终端会话记录文件 \"{}\"，了解之前执行过的操作、输出和当前上下文，然后在此基础上继续往下推进：",
        path.display()
    )
}

pub fn read_preview(path: &Path, max_chars: usize) -> Result<String, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("读取记录失败: {e}"))?;
    let mut out = String::new();
    for (count, ch) in text.chars().enumerate() {
        if count >= max_chars {
            out.push_str("\n\n…（预览已截断，完整内容请打开原文件查看）");
            break;
        }
        out.push(ch);
    }
    Ok(out)
}

/// Create a deterministic file path for continuous auto-recording of a session.
pub fn make_auto_transcript_path(dir: &Path, title: &str) -> PathBuf {
    let (stamp_file, _) = current_timestamp_strings();
    let slug = sanitize_filename(title);
    let slug = if slug.is_empty() {
        "session".to_owned()
    } else {
        slug
    };
    dir.join(format!("auto_{stamp_file}_{slug}.md"))
}

/// Continuously flush a session's clean Markdown transcript to `path`.
pub fn write_auto_transcript(
    path: &Path,
    title: &str,
    source: &str,
    lines: Vec<String>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建沉淀目录失败: {e}"))?;
    }
    let (_, stamp_human) = current_timestamp_strings();
    let record = TranscriptRecord {
        title: title.to_owned(),
        exported_at: format!("{stamp_human} (Auto-Record)"),
        source: source.to_owned(),
        line_count: lines.len(),
        lines,
    };
    let content = format_transcript(&record, TranscriptFormat::Markdown)?;
    fs::write(path, content).map_err(|e| format!("写入自动沉淀记录失败: {e}"))?;
    Ok(())
}

/// Build a structured AI troubleshooting prompt from selected error text + recent terminal context.
pub fn build_debug_prompt(
    title: &str,
    source: &str,
    selected_text: &str,
    recent_lines: &[String],
) -> String {
    let (_, stamp_human) = current_timestamp_strings();
    let selected = selected_text.trim();

    let sel_fence = markdown_fence(longest_backtick_run(selected));

    // Keep up to the last 40 lines of context so the prompt stays high-signal.
    let context_slice = if recent_lines.len() > 40 {
        &recent_lines[recent_lines.len() - 40..]
    } else {
        recent_lines
    };
    let ctx_fence = markdown_fence(
        context_slice
            .iter()
            .map(|l| longest_backtick_run(l))
            .max()
            .unwrap_or(0),
    );

    let mut out = String::new();
    out.push_str("请帮我分析以下终端报错/输出，定位根本原因，并给出最小、可直接执行的修复步骤。\n\n");
    out.push_str(&format!("- **会话**：{title}\n"));
    out.push_str(&format!("- **来源**：{source}\n"));
    out.push_str(&format!("- **时间**：{stamp_human}\n\n"));
    out.push_str("### 选中的关键输出 / 报错\n");
    out.push_str(&sel_fence);
    out.push_str("text\n");
    out.push_str(selected);
    out.push('\n');
    out.push_str(&sel_fence);
    out.push_str("\n\n");

    if !context_slice.is_empty() {
        out.push_str("### 最近终端上下文\n");
        out.push_str(&ctx_fence);
        out.push_str("text\n");
        for line in context_slice {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&ctx_fence);
        out.push('\n');
    }

    out
}

fn sanitize_filename(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control() {
            out.push('_');
        } else if ch.is_whitespace() {
            out.push('-');
        } else {
            out.push(ch);
        }
        if out.chars().count() >= 40 {
            break;
        }
    }
    out.trim_matches(['_', '-', '.']).to_owned()
}

fn current_timestamp_strings() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date conversion (UTC) using Howard Hinnant's algorithm.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    let file_stamp = format!("{year:04}{m:02}{d:02}-{hour:02}{minute:02}{second:02}");
    let human_stamp = format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC");
    (file_stamp, human_stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_handles_invalid_chars() {
        assert_eq!(sanitize_filename("prod: web/01 *"), "prod_-web_01");
        assert_eq!(sanitize_filename("本地终端"), "本地终端");
    }

    #[test]
    fn markdown_format_handles_embedded_backticks() {
        let rec = TranscriptRecord {
            title: "agent-debug".to_owned(),
            exported_at: "2026-12-19 10:00:00 UTC".to_owned(),
            source: "本地终端".to_owned(),
            line_count: 2,
            lines: vec!["```rust".to_owned(), "fn main() {}".to_owned()],
        };
        let md = format_transcript(&rec, TranscriptFormat::Markdown).unwrap();
        assert!(md.contains("````text\n"));
        assert!(md.contains("fn main() {}"));
        // Content with both ``` and ~~~~ must still be fenced by the longer backtick run.
        let tricky = TranscriptRecord {
            lines: vec!["```rust".to_owned(), "~~~~".to_owned(), "`````".to_owned()],
            line_count: 3,
            ..rec
        };
        let md = format_transcript(&tricky, TranscriptFormat::Markdown).unwrap();
        assert!(md.contains("``````text\n"));
        assert!(md.ends_with("``````\n"));
    }

    #[test]
    fn json_format_roundtrips() {
        let rec = TranscriptRecord {
            title: "test".to_owned(),
            exported_at: "2026-12-19 10:00:00 UTC".to_owned(),
            source: "SSH".to_owned(),
            line_count: 1,
            lines: vec!["hello".to_owned()],
        };
        let json = format_transcript(&rec, TranscriptFormat::Json).unwrap();
        let parsed: TranscriptRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.title, "test");
        assert_eq!(parsed.lines, vec!["hello"]);
    }

    #[test]
    fn build_debug_prompt_includes_selection_and_caps_context() {
        let recent: Vec<String> = (1..=60).map(|i| format!("line-{i}")).collect();
        let prompt = build_debug_prompt("prod-api", "SSH", "error: connection refused", &recent);
        assert!(prompt.contains("error: connection refused"));
        assert!(prompt.contains("prod-api"));
        assert!(prompt.contains("line-60"));
        assert!(prompt.contains("line-21"));
        assert!(!prompt.contains("line-20\n"));
    }

    #[test]
    fn auto_transcript_writes_markdown_file() {
        let dir = std::env::temp_dir().join(format!(
            "nexterm-auto-rec-test-{}",
            std::process::id()
        ));
        let path = make_auto_transcript_path(&dir, "agent: session");
        assert!(
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("auto_") && n.ends_with(".md"))
        );
        write_auto_transcript(&path, "agent: session", "本地终端", vec!["$ ls".to_owned()])
            .unwrap();
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("Auto-Record"));
        assert!(body.contains("$ ls"));
        let _ = fs::remove_dir_all(&dir);
    }
}
