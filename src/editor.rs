use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Pos2, Rect, RichText,
    Sense, Stroke, TextBuffer, TextFormat, TextStyle, vec2,
};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color as SyntectColor, FontStyle, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use crate::ui_style::{self, Icon, UiPalette};

/// Initial chunk size for reading remote files (256 KB). Prevents UI freeze on multi-MB logs.
pub const INITIAL_READ_LIMIT: u64 = 256 * 1024;
/// Syntax highlighting (regex based) is O(file) on every edit, so only enable it for small files.
const SYNTAX_HIGHLIGHT_LIMIT: usize = 64 * 1024;
/// Cap on the number of search matches we track/highlight.
const MAX_SEARCH_MATCHES: usize = 5000;

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

pub struct SyntaxCache {
    ps: SyntaxSet,
    ts: ThemeSet,
    last_len: usize,
    last_hash: u64,
    last_ext: String,
    last_light: bool,
    last_wrap_bits: u32,
    last_ranges_hash: u64,
    /// Syntax-highlighted layout WITHOUT search styling; reused while typing in the search box.
    base_job: Option<egui::text::LayoutJob>,
    cached_galley: Option<Arc<egui::Galley>>,
}

impl SyntaxCache {
    pub fn new() -> Self {
        Self {
            ps: SyntaxSet::load_defaults_newlines(),
            ts: ThemeSet::load_defaults(),
            last_len: usize::MAX,
            last_hash: 0,
            last_ext: String::new(),
            last_light: false,
            last_wrap_bits: 0,
            last_ranges_hash: u64::MAX,
            base_job: None,
            cached_galley: None,
        }
    }

    pub fn galley(
        &mut self,
        ui: &egui::Ui,
        text: &str,
        ext_hint: &str,
        is_light: bool,
        wrap_width: f32,
        match_byte_ranges: &[(usize, usize)],
    ) -> Arc<egui::Galley> {
        // Ranges can be one frame stale while the user edits the buffer (the layouter runs
        // inside TextEdit::show, before `output.changed()` lets us recompute matches).
        // Drop/adjust anything that is not a valid UTF-8 char boundary to avoid panics.
        let sanitized = sanitize_ranges(text, match_byte_ranges);
        let ranges: &[(usize, usize)] = sanitized.as_ref();

        let mut text_hash = FNV_OFFSET;
        for b in text.as_bytes() {
            text_hash ^= *b as u64;
            text_hash = text_hash.wrapping_mul(FNV_PRIME);
        }
        let mut ranges_hash = FNV_OFFSET;
        for &(s, e) in ranges {
            ranges_hash = ranges_hash.wrapping_mul(FNV_PRIME) ^ (s as u64);
            ranges_hash = ranges_hash.wrapping_mul(FNV_PRIME) ^ (e as u64);
        }
        ranges_hash = ranges_hash.wrapping_mul(FNV_PRIME) ^ (ranges.len() as u64);
        let wrap_bits = wrap_width.to_bits();

        let base_changed = self.base_job.is_none()
            || self.last_len != text.len()
            || self.last_hash != text_hash
            || self.last_ext != ext_hint
            || self.last_light != is_light
            || self.last_wrap_bits != wrap_bits;
        if base_changed {
            let job = self.build_base_job(text, ext_hint, is_light, wrap_width);
            self.last_len = text.len();
            self.last_hash = text_hash;
            self.last_ext = ext_hint.to_owned();
            self.last_light = is_light;
            self.last_wrap_bits = wrap_bits;
            self.base_job = Some(job);
            self.cached_galley = None;
            self.last_ranges_hash = u64::MAX;
        } else if self.last_ranges_hash == ranges_hash
            && let Some(galley) = &self.cached_galley
        {
            return Arc::clone(galley);
        }

        let mut job = self.base_job.as_ref().expect("base job built above").clone();
        apply_search_highlights(&mut job, ranges, is_light);
        let galley = ui.ctx().fonts_mut(|f| f.layout_job(job));
        self.last_ranges_hash = ranges_hash;
        self.cached_galley = Some(Arc::clone(&galley));
        galley
    }

    fn build_base_job(
        &self,
        text: &str,
        ext_hint: &str,
        is_light: bool,
        wrap_width: f32,
    ) -> egui::text::LayoutJob {
        let base_color = if is_light {
            Color32::from_rgb(40, 44, 52)
        } else {
            Color32::from_rgb(216, 220, 228)
        };
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = wrap_width;

        let syntax = self
            .ps
            .find_syntax_by_extension(ext_hint)
            .or_else(|| self.ps.find_syntax_by_token(ext_hint))
            .unwrap_or_else(|| self.ps.find_syntax_plain_text());

        if text.len() <= SYNTAX_HIGHLIGHT_LIMIT && syntax.name != "Plain Text" {
            let theme_name = if is_light { "InspiredGitHub" } else { "base16-ocean.dark" };
            let theme: &Theme = self
                .ts
                .themes
                .get(theme_name)
                .or_else(|| self.ts.themes.values().next())
                .expect("syntect theme set is non-empty");
            let mut h = HighlightLines::new(syntax, theme);
            for line in LinesWithEndings::from(text) {
                match h.highlight_line(line, &self.ps) {
                    Ok(ranges) => {
                        for (style, piece) in ranges {
                            job.append(
                                piece,
                                0.0,
                                TextFormat {
                                    font_id: FontId::monospace(13.0),
                                    color: syntect_to_egui(style.foreground, is_light),
                                    italics: style.font_style.contains(FontStyle::ITALIC),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    Err(_) => job.append(
                        line,
                        0.0,
                        TextFormat {
                            font_id: FontId::monospace(13.0),
                            color: base_color,
                            ..Default::default()
                        },
                    ),
                }
            }
            if text.ends_with('\n') {
                job.append(
                    "",
                    0.0,
                    TextFormat {
                        font_id: FontId::monospace(13.0),
                        color: base_color,
                        ..Default::default()
                    },
                );
            }
        } else {
            job.append(
                text,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(13.0),
                    color: base_color,
                    ..Default::default()
                },
            );
        }
        job
    }
}

/// Keep only ranges that are sorted, non-overlapping and aligned to UTF-8 char boundaries.
fn sanitize_ranges<'a>(text: &str, ranges: &'a [(usize, usize)]) -> Cow<'a, [(usize, usize)]> {
    if ranges.is_empty() {
        return Cow::Borrowed(ranges);
    }
    let len = text.len();
    let all_valid = ranges
        .iter()
        .all(|&(s, e)| s < e && e <= len && text.is_char_boundary(s) && text.is_char_boundary(e))
        && ranges.windows(2).all(|w| w[0].1 <= w[1].0);
    if all_valid {
        return Cow::Borrowed(ranges);
    }
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(s, e) in ranges {
        if s >= len || s >= e {
            continue;
        }
        let mut st = s;
        let mut en = e.min(len);
        while st < len && !text.is_char_boundary(st) {
            st += 1;
        }
        while en > st && !text.is_char_boundary(en) {
            en -= 1;
        }
        if en <= st {
            continue;
        }
        if let Some(last) = out.last()
            && st < last.1
        {
            continue;
        }
        out.push((st, en));
    }
    Cow::Owned(out)
}

fn apply_search_highlights(job: &mut egui::text::LayoutJob, ranges: &[(usize, usize)], is_light: bool) {
    if ranges.is_empty() {
        return;
    }
    let normal_bg = if is_light {
        Color32::from_rgb(255, 224, 130)
    } else {
        Color32::from_rgba_unmultiplied(180, 135, 30, 110)
    };
    let mut new_sections = Vec::with_capacity(job.sections.len() + ranges.len().min(512));
    for sec in &job.sections {
        let s0: usize = sec.byte_range.start.0;
        let e0: usize = sec.byte_range.end.0;
        if s0 == e0 {
            new_sections.push(sec.clone());
            continue;
        }
        // `ranges` is sorted & non-overlapping: binary-search the first range touching this section.
        let mut i = ranges.partition_point(|r| r.1 <= s0);
        let mut pos = s0;
        while i < ranges.len() && ranges[i].0 < e0 {
            let (ms, me) = ranges[i];
            let a = ms.max(s0);
            let b = me.min(e0);
            if a > pos {
                let mut plain = sec.clone();
                plain.byte_range = egui::text::ByteIndex(pos)..egui::text::ByteIndex(a);
                new_sections.push(plain);
            }
            if b > a {
                let mut hit = sec.clone();
                hit.byte_range = egui::text::ByteIndex(a)..egui::text::ByteIndex(b);
                hit.format.background = normal_bg;
                hit.format.color = if is_light {
                    Color32::from_rgb(20, 20, 20)
                } else {
                    Color32::from_rgb(255, 250, 235)
                };
                new_sections.push(hit);
            }
            pos = b.max(pos);
            if me > e0 {
                break;
            }
            i += 1;
        }
        if pos < e0 {
            let mut tail = sec.clone();
            tail.byte_range = egui::text::ByteIndex(pos)..egui::text::ByteIndex(e0);
            new_sections.push(tail);
        }
    }
    job.sections = new_sections;
}

fn syntect_to_egui(c: SyntectColor, is_light: bool) -> Color32 {
    if is_light && c.r > 235 && c.g > 235 && c.b > 235 {
        Color32::from_rgb(40, 44, 52)
    } else if !is_light && c.r < 20 && c.g < 20 && c.b < 20 {
        Color32::from_rgb(216, 220, 228)
    } else {
        Color32::from_rgb(c.r, c.g, c.b)
    }
}

pub fn ext_of(path: &str) -> &str {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.contains('/') => ext,
        _ => "",
    }
}

pub fn language_label_for_path(path: &str) -> String {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    if file_name.eq_ignore_ascii_case("dockerfile") {
        return "Dockerfile".to_owned();
    }
    let ext = ext_of(path);
    if ext.is_empty() {
        return "Plain Text".to_owned();
    }
    ext.to_ascii_uppercase()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorAction {
    None,
    Save,
    /// Overwrite the remote file even though it changed on the server.
    ForceSave,
    Reload,
    LoadMore,
    SaveThenClose,
    CloseDiscard,
}

/// Outcome of a remote file save attempt, including optimistic-concurrency detection.
#[derive(Clone, Debug)]
pub enum SaveOutcome {
    Saved { mtime: Option<u32>, size: u64 },
    /// The file changed on the server since it was loaded (mtime/size mismatch).
    Conflict { mtime: Option<u32>, size: u64 },
    Failed(String),
}

/// Convert file text to the editor's internal LF-only representation.
/// Returns `(normalized_text, uses_crlf)`.
pub fn normalize_line_endings(text: &str) -> (String, bool) {
    if text.contains("\r\n") {
        (text.replace("\r\n", "\n"), true)
    } else {
        (text.to_owned(), false)
    }
}

/// Convert editor text back to the remote file's original line-ending style.
pub fn denormalize_line_endings(text: &str, crlf: bool) -> String {
    if crlf {
        // Internal text never contains CRLF, so a plain replace cannot double-convert.
        text.replace('\n', "\r\n")
    } else {
        text.to_owned()
    }
}

/// Insert text into `content` at a char index (returns false if index is out of range).
pub fn insert_at_char(content: &mut String, char_idx: usize, insert: &str) -> bool {
    match char_to_byte(content, char_idx) {
        Some(byte_idx) => {
            content.insert_str(byte_idx, insert);
            true
        }
        None => false,
    }
}

pub fn char_to_byte(text: &str, char_idx: usize) -> Option<usize> {
    if char_idx == text.chars().count() {
        return Some(text.len());
    }
    text.char_indices().nth(char_idx).map(|(b, _)| b)
}

/// egui's TextEdit keeps up to 100 full-text undo snapshots. For large remote files that can
/// cost hundreds of MB, so cap the number of undo points to a fixed per-tab byte budget.
pub fn undo_point_budget(content_bytes: usize) -> usize {
    const UNDO_BUDGET_BYTES: usize = 4 * 1024 * 1024;
    (UNDO_BUDGET_BYTES / content_bytes.max(1)).clamp(4, 100)
}

/// Indentation to insert after pressing Enter at `cursor_char` in `text`.
/// Returns `(cursor_char_after_newline, indent)` or None when the cursor is not right
/// after a freshly inserted newline.
pub fn auto_indent_after_enter(text: &str, cursor_char: usize) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if cursor_char == 0 || cursor_char > chars.len() || chars[cursor_char - 1] != '\n' {
        return None;
    }
    // Line start of the new (empty) line. Callers only invoke this right after Enter
    // inserted a newline, so the content after the caret is the untouched following line.
    // Find previous line start.
    let prev_end = cursor_char - 1; // index of '\n'
    if prev_end == 0 {
        return Some(String::new());
    }
    let mut prev_start = prev_end;
    while prev_start > 0 && chars[prev_start - 1] != '\n' {
        prev_start -= 1;
    }
    let prev_line: String = chars[prev_start..prev_end].iter().collect();
    let indent: String = prev_line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let trimmed = prev_line.trim_end();
    let extra = if trimmed.ends_with('{') || trimmed.ends_with(':') {
        "    "
    } else {
        ""
    };
    if indent.is_empty() && extra.is_empty() {
        None
    } else {
        Some(format!("{indent}{extra}"))
    }
}

/// Closing bracket inserted automatically after typing the matching opener.
pub fn auto_pair_close(typed: char) -> Option<char> {
    match typed {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

/// Whether auto-pairing is appropriate right AFTER `typed` was inserted and the caret
/// currently sits at `cursor_char` (i.e. right after the typed character).
pub fn should_auto_pair_after_insert(text: &str, cursor_char: usize, typed: char) -> bool {
    let Some(close) = auto_pair_close(typed) else {
        return false;
    };
    if cursor_char == 0 {
        return false;
    }
    let chars: Vec<char> = text.chars().collect();
    if cursor_char > chars.len() {
        return false;
    }
    let next = chars.get(cursor_char).copied();
    // Never pair right before an existing closing character, a word character or a closer.
    if let Some(n) = next
        && (n == close || n.is_alphanumeric() || n == '_' || n == ')' || n == ']' || n == '}') {
        return false;
    }
    if matches!(typed, '"' | '\'' | '`') {
        // Avoid transforming apostrophes/quotes inside words, and skip escaped quotes.
        let prev_before = if cursor_char >= 2 {
            chars.get(cursor_char - 2).copied()
        } else {
            None
        };
        if prev_before.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == '\\' || p == typed) {
            return false;
        }
    }
    true
}

pub struct EditorSession {
    pub remote_path: String,
    pub content: String,
    pub saved_content: String,
    pub loaded_bytes: u64,
    pub loading_more: bool,
    pub loading: bool,
    pub saving: bool,
    pub truncated: bool,
    pub file_total_size: u64,
    pub error: String,
    pub notice: String,
    pub draft_path: PathBuf,
    pub pending_draft: Option<String>,
    pub draft_age_label: String,
    pub close_confirm: bool,
    pub search_open: bool,
    pub search_query: String,
    pub search_focus: bool,
    pub case_sensitive: bool,
    pub replace_visible: bool,
    pub replace_query: String,
    pub replace_focus: bool,
    pub current_match: usize,
    /// Original file used CRLF line endings (normalized to LF while editing).
    pub crlf: bool,
    /// Remote file metadata captured at load/save time for conflict detection.
    pub base_mtime: Option<u32>,
    pub base_size: u64,
    /// Remote file changed since load: (remote_mtime, remote_size).
    pub conflict: Option<(Option<u32>, u64)>,
    pub match_byte_ranges: Vec<(usize, usize)>,
    /// Char-index ranges matching `match_byte_ranges` (used for scrolling / active overlay).
    pub match_char_ranges: Vec<(usize, usize)>,
    /// Search preview scroll target: scroll only, never touches cursor or selection.
    pub scroll_to_view_char: Option<usize>,
    /// Go-to-line target: moves the caret and scrolls to it.
    pub scroll_to_char: Option<usize>,
    pub goto_open: bool,
    pub goto_focus: bool,
    pub goto_line_input: String,
    /// Request keyboard focus for the code editor once (window opened/restored/tab switched).
    pub focus_code_once: bool,
    /// Which editor input had focus most recently: 0 = code, 1 = find box, 2 = goto box.
    /// Used to restore focus to the right place after clicking a toolbar button (egui drops
    /// focus on any outside press).
    pub last_focus_target: u8,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub last_cursor_char: usize,
    pub last_draft_save: Instant,
    pub dirty_since: Instant,
    /// Set after loading content so the next frame caps egui's undo history for this buffer.
    pub undo_budget_dirty: bool,
}

impl EditorSession {
    pub fn new_loading(remote_path: String) -> Self {
        let draft_path = draft_file_path(&remote_path);
        Self {
            remote_path,
            content: String::new(),
            saved_content: String::new(),
            loaded_bytes: 0,
            loading_more: false,
            loading: true,
            saving: false,
            truncated: false,
            file_total_size: 0,
            error: String::new(),
            notice: String::new(),
            draft_path,
            pending_draft: None,
            draft_age_label: String::new(),
            close_confirm: false,
            search_open: false,
            search_query: String::new(),
            search_focus: false,
            case_sensitive: false,
            replace_visible: false,
            replace_query: String::new(),
            replace_focus: false,
            current_match: 0,
            crlf: false,
            base_mtime: None,
            base_size: 0,
            conflict: None,
            match_byte_ranges: Vec::new(),
            match_char_ranges: Vec::new(),
            scroll_to_view_char: None,
            scroll_to_char: None,
            goto_open: false,
            goto_focus: false,
            goto_line_input: String::new(),
            focus_code_once: true,
            last_focus_target: 0,
            cursor_line: 1,
            cursor_col: 1,
            last_cursor_char: usize::MAX,
            last_draft_save: Instant::now(),
            dirty_since: Instant::now(),
            undo_budget_dirty: true,
        }
    }

    pub fn is_dirty(&self) -> bool {
        !self.loading && self.content != self.saved_content
    }

    pub fn file_name(&self) -> &str {
        self.remote_path.rsplit('/').next().unwrap_or(&self.remote_path)
    }

    pub fn apply_loaded(
        &mut self,
        raw_text: String,
        next_offset: u64,
        truncated: bool,
        total_size: u64,
        mtime: Option<u32>,
    ) {
        self.pending_draft = None;
        let (text, crlf) = normalize_line_endings(&raw_text);
        if !self.is_dirty()
            && let Some(draft_raw) = load_draft(&self.draft_path)
            && draft_raw != text
            && let Ok(meta) = std::fs::metadata(&self.draft_path)
            && meta.len() > 0
        {
            let age_secs = meta
                .modified()
                .ok()
                .and_then(|m| m.elapsed().ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(999_999_999);
            if age_secs < 7 * 86_400 {
                self.draft_age_label = if age_secs < 60 {
                    "刚刚".to_owned()
                } else if age_secs < 3600 {
                    format!("{} 分钟前", age_secs / 60)
                } else if age_secs < 86_400 {
                    format!("{} 小时前", age_secs / 3600)
                } else {
                    format!("{} 天前", age_secs / 86_400)
                };
                // Drafts are stored in normalized (LF) form.
                let (draft_norm, _) = normalize_line_endings(&draft_raw);
                self.pending_draft = Some(draft_norm);
            }
        }

        self.content = text.clone();
        self.saved_content = text;
        self.crlf = crlf;
        self.base_mtime = mtime;
        self.base_size = if total_size > 0 {
            total_size
        } else {
            raw_text.len() as u64
        };
        self.loaded_bytes = next_offset;
        self.file_total_size = total_size;
        self.truncated = truncated;
        self.loading = false;
        self.loading_more = false;
        self.error.clear();
        self.notice.clear();
        self.conflict = None;
        self.undo_budget_dirty = true;
        if self.search_open && !self.search_query.is_empty() {
            self.update_search();
        }
    }

    /// Text to write back to the server, restoring the original line endings.
    pub fn content_for_save(&self) -> String {
        denormalize_line_endings(&self.content, self.crlf)
    }

    pub fn apply_loaded_more(&mut self, extra: String, next_offset: u64, still_truncated: bool, total_size: u64) {
        let (extra, _) = normalize_line_endings(&extra);
        self.content.push_str(&extra);
        self.saved_content.push_str(&extra);
        self.loaded_bytes = next_offset;
        self.file_total_size = total_size;
        self.truncated = still_truncated;
        self.loading_more = false;
        self.error.clear();
        self.undo_budget_dirty = true;
        if self.search_open && !self.search_query.is_empty() {
            self.update_search();
        }
    }

    pub fn apply_saved(&mut self, outcome: SaveOutcome) {
        self.saving = false;
        match outcome {
            SaveOutcome::Saved { mtime, size } => {
                self.saved_content = self.content.clone();
                self.base_mtime = mtime;
                self.base_size = size;
                self.conflict = None;
                self.error.clear();
                self.notice = format!("已保存到服务器 {}", current_hms());
                let _ = std::fs::remove_file(&self.draft_path);
                self.pending_draft = None;
            }
            SaveOutcome::Conflict { mtime, size } => {
                self.conflict = Some((mtime, size));
                self.error = "远程文件在你编辑期间已被修改，请选择覆盖、重新加载或取消。".to_owned();
            }
            SaveOutcome::Failed(e) => {
                self.error = e;
            }
        }
    }

    /// A conflict dialog blocks keyboard input to the editor behind it just like close_confirm.
    pub fn has_blocking_dialog(&self) -> bool {
        self.close_confirm || self.conflict.is_some()
    }

    /// Recompute search match byte ranges + char positions (case-insensitive, UTF-8 safe).
    pub fn update_search(&mut self) {
        self.recompute_search(false);
    }

    fn refresh_search_after_edit(&mut self) {
        self.recompute_search(true);
    }

    /// Recompute search match byte + char ranges (UTF-8 safe, respects `case_sensitive`).
    fn recompute_search(&mut self, keep_current: bool) {
        let prev_current = self.current_match;
        self.match_byte_ranges.clear();
        self.match_char_ranges.clear();
        self.current_match = 0;
        let query = self.search_query.as_str();
        if query.is_empty() {
            return;
        }

        let char_byte_offsets: Vec<usize> = self.content.char_indices().map(|(b, _)| b).collect();
        let total_chars = char_byte_offsets.len();
        if total_chars == 0 {
            return;
        }

        // `lower_chars[i] == 0` marks a normal char; folded chars use their lowercase value.
        // For case-sensitive search we compare original chars directly instead.
        let case_sensitive = self.case_sensitive;
        let q_chars: Vec<char> = query.chars().collect();
        let ql = q_chars.len();
        if ql > total_chars {
            return;
        }

        let chars: Vec<char> = self.content.chars().collect();
        let lower_chars: Vec<char> = if case_sensitive {
            Vec::new()
        } else {
            let mut out = Vec::with_capacity(total_chars);
            for &ch in &chars {
                // Each char may expand to multiple lowercase chars (e.g. İ); map back via the
                // original char sequence by comparing the folded query chunk per char below.
                let mut lowered = ch.to_lowercase();
                if let Some(first) = lowered.next() {
                    out.push(first);
                    if lowered.next().is_some() {
                        // Rare multi-char lowercase expansion: fall back to the original char.
                        *out.last_mut().expect("just pushed") = ch;
                    }
                } else {
                    out.push(ch);
                }
            }
            out
        };
        let q_lower: Vec<char> = if case_sensitive {
            q_chars
        } else {
            q_chars
                .iter()
                .map(|c| c.to_lowercase().next().unwrap_or(*c))
                .collect()
        };

        let hay: &[char] = if case_sensitive { &chars } else { &lower_chars };
        let pat: &[char] = &q_lower;
        // KMP prefix table: keeps the scan linear even for adversarial inputs such as a long
        // run of one character with a near-matching query (naive slicing is O(n*m) there).
        let mut prefix = vec![0usize; ql];
        let mut k = 0usize;
        for i in 1..ql {
            while k > 0 && pat[i] != pat[k] {
                k = prefix[k - 1];
            }
            if pat[i] == pat[k] {
                k += 1;
            }
            prefix[i] = k;
        }
        let mut i = 0usize;
        let mut j = 0usize;
        while i < total_chars {
            if hay[i] == pat[j] {
                i += 1;
                j += 1;
                if j == ql {
                    if self.match_char_ranges.len() >= MAX_SEARCH_MATCHES {
                        break;
                    }
                    let start = i - ql;
                    let byte_start = char_byte_offsets[start];
                    let byte_end = if i < total_chars {
                        char_byte_offsets[i]
                    } else {
                        self.content.len()
                    };
                    self.match_byte_ranges.push((byte_start, byte_end));
                    self.match_char_ranges.push((start, i));
                    // Non-overlapping matches: continue right after this match.
                    j = 0;
                }
            } else if j > 0 {
                j = prefix[j - 1];
            } else {
                i += 1;
            }
        }
        if keep_current && !self.match_char_ranges.is_empty() {
            self.current_match = prev_current.min(self.match_char_ranges.len() - 1);
        } else {
            self.current_match = 0;
        }
    }

    /// Replace the active search match with `replace_query`. Returns true when replaced.
    pub fn replace_current(&mut self) -> bool {
        let Some(&(bs, be)) = self.match_byte_ranges.get(self.current_match) else {
            return false;
        };
        if bs > be || be > self.content.len() {
            return false;
        }
        let prev_idx = self.current_match;
        let replacement = self.replace_query.clone();
        self.content.replace_range(bs..be, &replacement);
        self.recompute_search(false);
        if !self.match_char_ranges.is_empty() {
            self.current_match = prev_idx.min(self.match_char_ranges.len() - 1);
            self.scroll_to_view_char = Some(self.match_char_ranges[self.current_match].0);
        }
        self.dirty_since = Instant::now();
        true
    }

    /// Replace every match. Returns the number of replacements made.
    pub fn replace_all(&mut self) -> usize {
        if self.match_byte_ranges.is_empty() || self.search_query.is_empty() {
            return 0;
        }
        let ranges = self.match_byte_ranges.clone();
        let mut new_content = String::with_capacity(self.content.len());
        let mut last = 0usize;
        let mut count = 0usize;
        for (s, e) in ranges {
            if s < last || e > self.content.len() || s > e {
                continue;
            }
            new_content.push_str(&self.content[last..s]);
            new_content.push_str(&self.replace_query);
            last = e;
            count += 1;
        }
        new_content.push_str(&self.content[last..]);
        if count > 0 {
            self.content = new_content;
            self.dirty_since = Instant::now();
            self.recompute_search(false);
            if !self.match_char_ranges.is_empty() {
                self.scroll_to_view_char = Some(self.match_char_ranges[0].0);
            }
        }
        count
    }

    /// Open (or refocus) the find bar. Recomputes matches for a persisted query on reopen.
    pub fn open_search(&mut self) {
        if !self.search_open {
            self.search_open = true;
            if !self.search_query.is_empty() {
                self.update_search();
                if !self.match_char_ranges.is_empty() {
                    self.select_match_for_scroll(0);
                }
            }
        }
        self.search_focus = true;
    }

    /// Close the find bar and drop all search highlighting.
    pub fn close_search(&mut self) {
        self.search_open = false;
        self.search_focus = false;
        self.replace_focus = false;
        self.match_byte_ranges.clear();
        self.match_char_ranges.clear();
        self.scroll_to_view_char = None;
        self.current_match = 0;
        if self.last_focus_target >= 1 {
            self.last_focus_target = 0;
        }
    }

    /// Move to the given match index WITHOUT changing cursor, selection, or keyboard focus.
    pub fn select_match_for_scroll(&mut self, index: usize) {
        if self.match_char_ranges.is_empty() {
            return;
        }
        let idx = index % self.match_char_ranges.len();
        self.current_match = idx;
        self.scroll_to_view_char = Some(self.match_char_ranges[idx].0);
    }

    /// Jump to line number: positions cursor at start of that line.
    pub fn jump_to_line(&mut self, target_line: usize) {
        if target_line == 0 {
            return;
        }
        let mut line = 1usize;
        let mut char_idx = 0usize;
        for ch in self.content.chars() {
            if line == target_line {
                break;
            }
            char_idx += 1;
            if ch == '\n' {
                line += 1;
            }
        }
        self.scroll_to_char = Some(char_idx);
    }

    pub fn text_edit_id(&self) -> egui::Id {
        egui::Id::unique(("remote_editor_text", &self.remote_path))
    }

    pub fn search_input_id(&self) -> egui::Id {
        egui::Id::unique(("editor_search_input", &self.remote_path))
    }

    pub fn goto_input_id(&self) -> egui::Id {
        egui::Id::unique(("editor_goto_input", &self.remote_path))
    }

    pub fn replace_input_id(&self) -> egui::Id {
        egui::Id::unique(("editor_replace_input", &self.remote_path))
    }

    /// The editor input that should regain focus when egui drops focus (e.g. after clicking
    /// a toolbar button). Never silently falls back to the code editor while typing was
    /// happening in the find / replace / goto box.
    pub fn preferred_focus_id(&self) -> egui::Id {
        match self.last_focus_target {
            1 if self.search_open => self.search_input_id(),
            2 if self.goto_open => self.goto_input_id(),
            3 if self.search_open && self.replace_visible => self.replace_input_id(),
            _ => self.text_edit_id(),
        }
    }

    pub fn maybe_autosave_draft(&mut self) {
        // Never persist a partially loaded file as a draft: restoring it later could silently
        // drop the tail of the remote file.
        if self.truncated || !self.is_dirty() {
            return;
        }
        if self.last_draft_save.elapsed() >= std::time::Duration::from_secs(4)
            && self.dirty_since.elapsed() >= std::time::Duration::from_secs(1)
            && write_draft(&self.draft_path, &self.content).is_ok()
        {
            self.last_draft_save = Instant::now();
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        cache: &mut SyntaxCache,
        palette: &UiPalette,
    ) -> EditorAction {
        let mut action = EditorAction::None;
        let text_edit_id = self.text_edit_id();
        // Cap egui's full-text undo snapshots for large remote files (see undo_point_budget).
        if self.undo_budget_dirty && !self.loading {
            self.undo_budget_dirty = false;
            let mut state = egui::widgets::text_edit::TextEditState::load(ui.ctx(), text_edit_id)
                .unwrap_or_default();
            state.set_undoer(egui::util::undoer::Undoer::with_settings(
                egui::util::undoer::Settings {
                    max_undos: undo_point_budget(self.content.len()),
                    ..Default::default()
                },
            ));
            state.store(ui.ctx(), text_edit_id);
        }
        // While a blocking dialog (unsaved changes / remote conflict) is showing, the editor
        // behind it must not receive keyboard input.
        if self.has_blocking_dialog() {
            let search_id = self.search_input_id();
            let goto_id = self.goto_input_id();
            let replace_id = self.replace_input_id();
            ui.ctx().memory_mut(|m| {
                m.surrender_focus(text_edit_id);
                m.surrender_focus(search_id);
                m.surrender_focus(goto_id);
                m.surrender_focus(replace_id);
            });
        }
        let code_has_focus = ui.memory(|m| m.has_focus(text_edit_id));
        if code_has_focus {
            self.last_focus_target = 0;
        }
        // Captured BEFORE TextEdit::show handles the key: used for auto-indent after Enter and
        // auto-closing brackets/quotes.
        let enter_plain_pressed = code_has_focus
            && !self.has_blocking_dialog()
            && ui.input(|i| i.key_pressed(Key::Enter) && i.modifiers == egui::Modifiers::NONE);
        let typed_pair = if code_has_focus && !self.has_blocking_dialog() {
            ui.input(|i| {
                if i.modifiers.command || i.modifiers.alt || i.modifiers.ctrl {
                    return None;
                }
                i.events.iter().rev().find_map(|e| match e {
                    egui::Event::Text(t) => {
                        let mut it = t.chars();
                        match (it.next(), it.next()) {
                            (Some(c), None) if auto_pair_close(c).is_some() => Some(c),
                            _ => None,
                        }
                    }
                    _ => None,
                })
            })
        } else {
            None
        };
        if ui.input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(Key::S))
            && !self.loading && !self.saving && !self.has_blocking_dialog()
        {
            action = EditorAction::Save;
        }
        if ui.input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(Key::F)) {
            self.open_search();
        }
        if ui.input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(Key::H)) {
            self.open_search();
            self.replace_visible = true;
            self.replace_focus = true;
            self.search_focus = false;
        }

        let dirty = self.is_dirty();
        let lang_label = language_label_for_path(&self.remote_path);
        let mut want_open_search = false;
        let mut want_close_search = false;

        // Styled toolbar card: breadcrumb path + language/line-ending badges + actions
        egui::Frame::NONE
            .fill(palette.surface_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (ic_rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                    ui_style::paint_icon(ui.painter(), ic_rect, Icon::FileText, palette.accent);
                    let (dir_part, file_part) = match self.remote_path.rsplit_once('/') {
                        Some((dir, name)) => (format!("{dir}/"), name.to_owned()),
                        None => (String::new(), self.remote_path.clone()),
                    };
                    if !dir_part.is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&dir_part).size(11.5).color(palette.text_muted),
                            )
                            .truncate(),
                        );
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new(&file_part)
                                .size(12.5)
                                .strong()
                                .color(palette.text_primary),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&self.remote_path);
                    ui_style::pill(ui, lang_label, palette.accent, palette.accent_soft);
                    if self.crlf {
                        ui_style::pill(ui, "CRLF", palette.text_secondary, palette.hover_bg);
                    } else {
                        ui_style::pill(ui, "LF", palette.text_secondary, palette.hover_bg);
                    }
                    if dirty {
                        ui_style::pill(
                            ui,
                            "● 未保存",
                            palette.warning,
                            ui_style::with_alpha(palette.warning, 26),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let save_text = RichText::new(if dirty { "保存 ●" } else { "保存" })
                            .size(11.5)
                            .color(if dirty {
                                palette.accent_text
                            } else {
                                palette.text_secondary
                            })
                            .strong();
                        let save_btn = egui::Button::new(save_text)
                            .fill(if dirty { palette.accent } else { palette.input_bg })
                            .stroke(if dirty {
                                Stroke::NONE
                            } else {
                                Stroke::new(1.0, palette.border)
                            })
                            .corner_radius(CornerRadius::same(6))
                            .min_size(vec2(0.0, 22.0));
                        if ui
                            .add_enabled(!self.loading && !self.saving, save_btn)
                            .on_hover_text("保存到服务器 (Ctrl+S)")
                            .clicked()
                        {
                            action = EditorAction::Save;
                        }
                        if ui_style::ghost_button(ui, palette, "重新加载")
                            .on_hover_text(if dirty {
                                "当前有未保存修改，重新加载会覆盖本地改动"
                            } else {
                                "重新从服务器读取最新版本"
                            })
                            .clicked()
                            && !self.loading
                            && !self.saving
                        {
                            action = EditorAction::Reload;
                        }
                        let find_active = self.search_open;
                        let find_btn = egui::Button::new(
                            RichText::new("查找").size(11.5).color(if find_active {
                                palette.accent
                            } else {
                                palette.text_secondary
                            }),
                        )
                        .fill(if find_active {
                            palette.accent_soft
                        } else {
                            palette.surface_bg
                        })
                        .stroke(Stroke::new(1.0, if find_active {
                            palette.accent
                        } else {
                            palette.border
                        }))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(0.0, 22.0));
                        if ui.add(find_btn).on_hover_text("查找 / 替换 (Ctrl+F / Ctrl+H)").clicked() {
                            if self.search_open {
                                want_close_search = true;
                            } else {
                                want_open_search = true;
                            }
                        }
                        let goto_btn = egui::Button::new(
                            RichText::new("跳转行").size(11.5).color(if self.goto_open {
                                palette.accent
                            } else {
                                palette.text_secondary
                            }),
                        )
                        .fill(if self.goto_open {
                            palette.accent_soft
                        } else {
                            palette.surface_bg
                        })
                        .stroke(Stroke::new(1.0, if self.goto_open {
                            palette.accent
                        } else {
                            palette.border
                        }))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(0.0, 22.0));
                        if ui.add(goto_btn).on_hover_text("跳转到指定行").clicked() {
                            if self.goto_open {
                                self.goto_open = false;
                                self.goto_focus = false;
                                self.focus_code_once = true;
                            } else {
                                self.goto_open = true;
                                self.goto_focus = true;
                            }
                        }
                    });
                });
            });
        if want_open_search {
            self.open_search();
        }
        if want_close_search {
            self.close_search();
            self.focus_code_once = true;
        }
        ui.add_space(4.0);

        if let Some(draft) = self.pending_draft.clone() {
            egui::Frame::NONE
                .fill(palette.accent_soft)
                .stroke(Stroke::new(1.0, palette.accent))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "发现 {} 的本地草稿（{} 字符）",
                                self.draft_age_label,
                                draft.chars().count()
                            ))
                            .size(11.5)
                            .color(palette.text_primary),
                        );
                        if ui.small_button("恢复草稿").clicked() {
                            self.content = draft;
                            self.pending_draft = None;
                            self.dirty_since = Instant::now();
                            if self.search_open {
                                self.update_search();
                            }
                        }
                        if ui.small_button("丢弃").clicked() {
                            let _ = std::fs::remove_file(&self.draft_path);
                            self.pending_draft = None;
                        }
                    });
                });
            ui.add_space(4.0);
        }

        if self.search_open {
            egui::Frame::NONE
                .fill(palette.surface_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("查找:").size(11.5).color(palette.text_secondary));
                        let search_id = self.search_input_id();
                        if ui.memory(|m| m.has_focus(search_id)) {
                            self.last_focus_target = 1;
                        }
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .id(search_id)
                                .desired_width(200.0)
                                .hint_text("输入关键词…"),
                        );
                        if self.search_focus {
                            resp.request_focus();
                            self.search_focus = false;
                        }

                        // Consume Enter / Shift+Enter / Escape BEFORE the code TextEdit runs so
                        // Enter can NEVER insert a newline into the file while searching.
                        let search_has_focus = resp.has_focus();
                        let focus_for_enter = search_has_focus || resp.lost_focus();
                        let (enter_plain, enter_shift, esc_pressed) = ui.input_mut(|i| {
                            let ep = if focus_for_enter {
                                i.consume_key(egui::Modifiers::NONE, Key::Enter)
                            } else {
                                false
                            };
                            let es = if focus_for_enter {
                                i.consume_key(egui::Modifiers::SHIFT, Key::Enter)
                            } else {
                                false
                            };
                            let esc = if focus_for_enter || code_has_focus {
                                i.consume_key(egui::Modifiers::NONE, Key::Escape)
                            } else {
                                false
                            };
                            (ep, es, esc)
                        });

                        if resp.changed() {
                            self.update_search();
                            if !self.match_char_ranges.is_empty() {
                                self.select_match_for_scroll(0);
                            }
                        }

                        let mut nav: Option<usize> = None;
                        if enter_plain || enter_shift {
                            if !self.match_char_ranges.is_empty() {
                                let len = self.match_char_ranges.len();
                                let next = if enter_shift {
                                    if self.current_match == 0 { len - 1 } else { self.current_match - 1 }
                                } else {
                                    (self.current_match + 1) % len
                                };
                                nav = Some(next);
                            }
                            // Enter ends singleline editing in egui. ALWAYS take focus back into
                            // the find box, even when there are 0 matches, otherwise subsequent
                            // keystrokes would be typed straight into the remote file.
                            resp.request_focus();
                        }
                        if let Some(next) = nav {
                            self.select_match_for_scroll(next);
                            resp.request_focus();
                        }

                        ui.label(
                            RichText::new(if self.search_query.is_empty() {
                                "输入关键词".to_owned()
                            } else if self.match_char_ranges.is_empty() {
                                "0 / 0".to_owned()
                            } else {
                                format!(
                                    "{} / {}",
                                    self.current_match + 1,
                                    self.match_char_ranges.len()
                                )
                            })
                            .size(11.5)
                            .color(if self.match_char_ranges.is_empty() && !self.search_query.is_empty() {
                                palette.danger
                            } else {
                                palette.text_secondary
                            }),
                        );

                        let mut nav_click: Option<usize> = None;
                        if !self.match_char_ranges.is_empty() {
                            let len = self.match_char_ranges.len();
                            if ui.small_button("↑").on_hover_text("上一个 (Shift+Enter)").clicked() {
                                nav_click = Some(if self.current_match == 0 {
                                    len - 1
                                } else {
                                    self.current_match - 1
                                });
                            }
                            if ui.small_button("↓").on_hover_text("下一个 (Enter)").clicked() {
                                nav_click = Some((self.current_match + 1) % len);
                            }
                        }
                        if let Some(next) = nav_click {
                            self.select_match_for_scroll(next);
                            resp.request_focus();
                        }
                        let aa_resp = ui
                            .selectable_label(self.case_sensitive, "Aa")
                            .on_hover_text("区分大小写（点击切换）");
                        if aa_resp.clicked() {
                            self.case_sensitive = !self.case_sensitive;
                            self.update_search();
                            if !self.match_char_ranges.is_empty() {
                                self.select_match_for_scroll(0);
                            }
                            resp.request_focus();
                        }
                        if ui
                            .selectable_label(self.replace_visible, "替换")
                            .on_hover_text("显示替换栏 (Ctrl+H)")
                            .clicked()
                        {
                            self.replace_visible = !self.replace_visible;
                            if self.replace_visible {
                                self.replace_focus = true;
                            } else {
                                resp.request_focus();
                            }
                        }
                        if esc_pressed || ui.small_button("×").on_hover_text("关闭搜索 (Esc)").clicked() {
                            want_close_search = true;
                        }
                    });
                });
            if want_close_search {
                self.close_search();
                self.focus_code_once = true;
            } else if self.replace_visible {
                // Replace row: Enter replaces the current match and advances; keys are consumed
                // before the code TextEdit so nothing leaks into the remote file.
                let mut want_close_after_replace = false;
                egui::Frame::NONE
                    .fill(palette.surface_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("替换:")
                                    .size(11.5)
                                    .color(palette.text_secondary),
                            );
                            let replace_id = self.replace_input_id();
                            if ui.memory(|m| m.has_focus(replace_id)) {
                                self.last_focus_target = 3;
                            }
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.replace_query)
                                    .id(replace_id)
                                    .desired_width(200.0)
                                    .hint_text("替换为…"),
                            );
                            if self.replace_focus {
                                resp.request_focus();
                                self.replace_focus = false;
                            }
                            let replace_has_focus = resp.has_focus();
                            let replace_focus_lost = resp.lost_focus();
                            let (enter_plain, esc_pressed) = ui.input_mut(|i| {
                                let en = if replace_has_focus || replace_focus_lost {
                                    i.consume_key(egui::Modifiers::NONE, Key::Enter)
                                } else {
                                    false
                                };
                                let es = if replace_has_focus || replace_focus_lost {
                                    i.consume_key(egui::Modifiers::NONE, Key::Escape)
                                } else {
                                    false
                                };
                                (en, es)
                            });
                            let mut do_replace_one = enter_plain || ui.small_button("替换").clicked();
                            let do_replace_all = ui
                                .small_button("全部替换")
                                .on_hover_text("替换所有匹配项")
                                .clicked();
                            if do_replace_one {
                                if self.match_byte_ranges.is_empty()
                                    && !self.search_query.is_empty()
                                {
                                    self.update_search();
                                }
                                if self.match_byte_ranges.is_empty() {
                                    do_replace_one = false;
                                }
                            }
                            if do_replace_one && self.replace_current() {
                                resp.request_focus();
                            }
                            if do_replace_all {
                                let n = self.replace_all();
                                self.notice = format!("已替换 {n} 处");
                                resp.request_focus();
                            }
                            if esc_pressed || ui.small_button("×").on_hover_text("关闭搜索").clicked() {
                                want_close_after_replace = true;
                            }
                            let replaced = do_replace_one || do_replace_all;
                            if replaced && !self.search_query.is_empty() {
                                // Keep preview matches in sync after replacements.
                                resp.request_focus();
                            }
                        });
                    });
                if want_close_after_replace {
                    self.close_search();
                    self.focus_code_once = true;
                }
            }
            ui.add_space(4.0);
        }

        if self.goto_open {
            let mut close_goto = false;
            egui::Frame::NONE
                .fill(palette.surface_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("跳转到行号:").size(11.5));
                        let goto_id = self.goto_input_id();
                        if ui.memory(|m| m.has_focus(goto_id)) {
                            self.last_focus_target = 2;
                        }
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.goto_line_input)
                                .id(goto_id)
                                .desired_width(120.0)
                                .hint_text("例如 42"),
                        );
                        if self.goto_focus {
                            resp.request_focus();
                            self.goto_focus = false;
                        }
                        let goto_has_focus = resp.has_focus();
                        let focus_for_enter = goto_has_focus || resp.lost_focus();
                        let (enter_pressed, esc_pressed) = ui.input_mut(|i| {
                            let en = if focus_for_enter {
                                i.consume_key(egui::Modifiers::NONE, Key::Enter)
                            } else {
                                false
                            };
                            let es = if focus_for_enter || code_has_focus {
                                i.consume_key(egui::Modifiers::NONE, Key::Escape)
                            } else {
                                false
                            };
                            (en, es)
                        });
                        let go_clicked = ui.small_button("跳转").clicked();
                        let close_clicked = ui.small_button("关闭").clicked();
                        if enter_pressed || go_clicked {
                            match self.goto_line_input.trim().parse::<usize>() {
                                Ok(n) if n > 0 => {
                                    self.jump_to_line(n);
                                    close_goto = true;
                                }
                                _ => {
                                    // Invalid line number: keep the bar open and keep focus.
                                    if enter_pressed {
                                        resp.request_focus();
                                    }
                                }
                            }
                        } else if esc_pressed || close_clicked {
                            close_goto = true;
                        }
                    });
                });
            if close_goto {
                self.goto_open = false;
                self.goto_focus = false;
                self.focus_code_once = true;
            }
            ui.add_space(4.0);
        }

        if self.loading {
            ui.vertical_centered(|ui| {
                ui.add_space(80.0);
                ui.spinner();
                ui.add_space(8.0);
                ui.label(RichText::new("正在通过 SFTP 读取远程文件…").color(palette.text_secondary));
            });
            ui.ctx().request_repaint();
            return action;
        }

        if self.content.is_empty() && !self.error.is_empty() {
            ui.add_space(20.0);
            ui.label(RichText::new(&self.error).color(palette.danger));
            if ui.button("重新加载").clicked() {
                action = EditorAction::Reload;
            }
            return action;
        }

        let avail_h = (ui.available_height() - 30.0).max(120.0);
        let gutter_w = 52.0;
        let bg = if palette.is_light {
            Color32::from_rgb(250, 250, 252)
        } else {
            Color32::from_rgb(25, 28, 35)
        };
        let border_col = palette.border_subtle;
        let ext_hint = {
            let ext = ext_of(&self.remote_path);
            if ext.is_empty() && self.file_name().eq_ignore_ascii_case("dockerfile") {
                "dockerfile".to_owned()
            } else {
                ext.to_owned()
            }
        };
        let is_light = palette.is_light;
        let accent = palette.accent;
        let text_muted = palette.text_muted;
        let is_light_bg = palette.is_light;

        let pending_scroll_view = self.scroll_to_view_char.take();
        let pending_scroll_cursor = self.scroll_to_char.take();

        // Focus the code editor on open / tab switch / after closing find or goto bars.
        // This overrides stale focus on the terminal (which is input-locked while we are open).
        if self.focus_code_once && !self.search_focus && !self.goto_focus {
            self.focus_code_once = false;
            ui.ctx().memory_mut(|m| m.request_focus(text_edit_id));
        }

        // Move caret for "go to line" ONLY (search preview never touches cursor or selection).
        if let Some(char_idx) = pending_scroll_cursor {
            let total_chars = self.content.chars().count();
            let ci = char_idx.min(total_chars);
            let crange = egui::text::CCursorRange::one(egui::text::CCursor::new(ci));
            let mut state = egui::widgets::text_edit::TextEditState::load(ui.ctx(), text_edit_id)
                .unwrap_or_default();
            state.cursor.set_char_range(Some(crange));
            state.store(ui.ctx(), text_edit_id);
        }

        egui::Frame::NONE
            .fill(bg)
            .stroke(Stroke::new(1.0, border_col))
            .corner_radius(CornerRadius::same(6))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(avail_h - 8.0)
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;

                            let (gutter_rect, _) = ui.allocate_exact_size(
                                vec2(gutter_w, 18.0),
                                egui::Sense::hover(),
                            );

                            let ext_owned = ext_hint.clone();
                            let match_ranges = if self.search_open {
                                std::mem::take(&mut self.match_byte_ranges)
                            } else {
                                Vec::new()
                            };
                            let search_was_open = self.search_open;
                            let mut layouter = |u: &egui::Ui, buf: &dyn TextBuffer, wrap_w: f32| {
                                cache.galley(u, buf.as_str(), &ext_owned, is_light, wrap_w, &match_ranges)
                            };

                            let rows = ((avail_h - 16.0) / 19.0).max(6.0) as usize;
                            let output = egui::TextEdit::multiline(&mut self.content)
                                .id(text_edit_id)
                                .code_editor()
                                .font(TextStyle::Monospace)
                                .frame(egui::Frame::NONE)
                                .desired_width(ui.available_width())
                                .desired_rows(rows)
                                .lock_focus(true)
                                .layouter(&mut layouter)
                                .show(ui);

                            if search_was_open {
                                self.match_byte_ranges = match_ranges;
                            }

                            // Auto-indent after Enter / auto-close brackets & quotes. These are
                            // applied AFTER TextEdit's own edit so IME and normal input paths
                            // stay untouched; a corrected caret is stored for the next frame.
                            let mut post_cursor: Option<usize> = None;
                            if output.response.changed()
                                && let Some(range) = &output.cursor_range
                            {
                                let cur = range.primary.index.0;
                                if enter_plain_pressed {
                                    if let Some(indent) = auto_indent_after_enter(&self.content, cur)
                                        && !indent.is_empty()
                                        && insert_at_char(&mut self.content, cur, &indent)
                                    {
                                        post_cursor = Some(cur + indent.chars().count());
                                    }
                                } else if let Some(typed) = typed_pair {
                                    let inserted = cur > 0
                                        && self.content.chars().nth(cur - 1) == Some(typed);
                                    if inserted
                                        && should_auto_pair_after_insert(&self.content, cur, typed)
                                        && let Some(close) = auto_pair_close(typed)
                                        && insert_at_char(&mut self.content, cur, &close.to_string())
                                    {
                                        post_cursor = Some(cur);
                                    }
                                }
                            }
                            if let Some(pos) = post_cursor {
                                let crange = egui::text::CCursorRange::one(
                                    egui::text::CCursor::new(pos),
                                );
                                let mut state = egui::widgets::text_edit::TextEditState::load(
                                    ui.ctx(),
                                    text_edit_id,
                                )
                                .unwrap_or_default();
                                state.cursor.set_char_range(Some(crange));
                                state.store(ui.ctx(), text_edit_id);
                                self.last_cursor_char = usize::MAX;
                                ui.ctx().request_repaint();
                            }

                            if output.response.changed() {
                                self.dirty_since = Instant::now();
                                if self.search_open && !self.search_query.is_empty() {
                                    // Keep the current match index if it still exists.
                                    self.refresh_search_after_edit();
                                }
                            }

                            // Search preview scroll: viewport only, never cursor or selection.
                            if let Some(char_idx) = pending_scroll_view {
                                let total_chars = self.content.chars().count();
                                let ci = char_idx.min(total_chars);
                                let r = galley_cursor_rect(&output, ci);
                                let target = Rect::from_min_size(
                                    Pos2::new(r.min.x, r.min.y),
                                    vec2(80.0, r.height().max(18.0)),
                                );
                                ui.scroll_to_rect(target.expand2(vec2(0.0, 24.0)), Some(Align::Center));
                                ui.ctx().request_repaint();
                            }

                            // Go-to-line scroll (cursor has already been moved above).
                            if let Some(char_idx) = pending_scroll_cursor {
                                let total_chars = self.content.chars().count();
                                let ci = char_idx.min(total_chars);
                                let r = galley_cursor_rect(&output, ci);
                                ui.scroll_to_rect(r.expand2(vec2(0.0, 40.0)), Some(Align::Center));
                                ui.ctx().request_repaint();
                            }

                            // Current search match: translucent overlay on top of the normal
                            // highlight, so navigating matches never forces a text re-layout.
                            if self.search_open
                                && let Some(&(cs, ce)) = self.match_char_ranges.get(self.current_match)
                            {
                                paint_active_search_match(ui, &output, cs, ce, is_light);
                            }

                            if let Some(range) = &output.cursor_range {
                                let char_pos = range.primary.index.0;
                                // Only rescan when the caret actually moved or the text changed.
                                if char_pos != self.last_cursor_char || output.response.changed() {
                                    self.last_cursor_char = char_pos;
                                    let mut line = 1usize;
                                    let mut col = 1usize;
                                    for ch in self.content.chars().take(char_pos) {
                                        if ch == '\n' {
                                            line += 1;
                                            col = 1;
                                        } else {
                                            col += 1;
                                        }
                                    }
                                    self.cursor_line = line;
                                    self.cursor_col = col;
                                }
                            }

                            // Line numbers aligned to each logical line's cursor Y
                            let clip = Rect::from_min_max(
                                Pos2::new(gutter_rect.left(), output.response.rect.top()),
                                Pos2::new(gutter_rect.right(), output.response.rect.bottom()),
                            );
                            let painter = ui.painter().clone().with_clip_rect(clip);
                            painter.rect_filled(
                                clip,
                                CornerRadius::ZERO,
                                if is_light_bg {
                                    Color32::from_rgb(238, 240, 245)
                                } else {
                                    Color32::from_rgb(32, 36, 45)
                                },
                            );
                            painter.line_segment(
                                [Pos2::new(clip.max.x, clip.min.y), Pos2::new(clip.max.x, clip.max.y)],
                                Stroke::new(1.0, border_col),
                            );

                            let visible = ui.clip_rect();
                            let mut logical_line = 1usize;
                            let mut prev_ended_newline = true;
                            let mut cursor_row_line = 0usize;
                            for placed in output.galley.rows.iter() {
                                let top = output.galley_pos.y + placed.pos.y;
                                let starts_logical_line = prev_ended_newline;
                                if starts_logical_line {
                                    if top + 20.0 >= visible.min.y && top <= visible.max.y {
                                        painter.text(
                                            Pos2::new(clip.max.x - 8.0, top + 1.5),
                                            Align2::RIGHT_TOP,
                                            format!("{logical_line}"),
                                            FontId::monospace(12.0),
                                            if logical_line == self.cursor_line { accent } else { text_muted },
                                        );
                                    }
                                    cursor_row_line = logical_line;
                                    logical_line += 1;
                                }
                                prev_ended_newline = placed.ends_with_newline;
                                if top > visible.max.y + 40.0 {
                                    // Rows below viewport: no need to walk further for painting.
                                    // Total line count stays approximate beyond this point (only used for display).
                                    break;
                                }
                            }
                            let _ = cursor_row_line;
                        });
                    });
            });

        ui.add_space(4.0);
        egui::Frame::NONE
            .fill(palette.surface_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        RichText::new(format!("行 {}，列 {}", self.cursor_line, self.cursor_col))
                            .size(11.0)
                            .color(palette.text_secondary),
                    );
                    ui_style::toolbar_divider(ui, palette);
                    ui.label(
                        RichText::new(format_bytes(self.content.len() as u64))
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                    ui.label(
                        RichText::new(language_label_for_path(&self.remote_path))
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                    ui.label(
                        RichText::new(if self.truncated {
                            "已加载部分"
                        } else {
                            "全文已加载"
                        })
                        .size(11.0)
                        .color(if self.truncated {
                            palette.warning
                        } else {
                            palette.text_muted
                        }),
                    );
                    if dirty {
                        ui_style::pill(
                            ui,
                            "● 未保存",
                            palette.warning,
                            ui_style::with_alpha(palette.warning, 26),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if self.saving {
                            ui.spinner();
                            ui.label(RichText::new("正在保存…").size(11.0).color(palette.accent));
                        }
                        if self.truncated {
                            if self.loading_more || self.saving {
                                ui.spinner();
                            } else if ui
                                .small_button("加载剩余内容")
                                .on_hover_text(format!(
                                    "继续从 {} 读取后续内容",
                                    format_bytes(self.loaded_bytes)
                                ))
                                .clicked()
                            {
                                action = EditorAction::LoadMore;
                            }
                        }
                        if !self.error.is_empty() {
                            ui.label(RichText::new(&self.error).size(11.0).color(palette.danger));
                        } else if !self.notice.is_empty() {
                            ui.label(RichText::new(&self.notice).size(11.0).color(palette.success));
                        }
                    });
                });
            });

        if let Some((remote_mtime, remote_size)) = self.conflict {
            let local_len = self.content_for_save().len() as u64;
            let mut decision: Option<u8> = None;
            egui::Window::new("远程文件已被修改")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .min_width(400.0)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "「{}」在你编辑期间已被其他程序修改",
                            self.file_name()
                        ))
                        .size(13.0)
                        .strong(),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "加载时：{} 字节 / 修改时间 {}；当前远端：{} 字节 / 修改时间 {}。",
                                self.base_size,
                                self.base_mtime
                                    .map(format_unix_ts)
                                    .unwrap_or_else(|| "未知".to_owned()),
                                remote_size,
                                remote_mtime
                                    .map(format_unix_ts)
                                    .unwrap_or_else(|| "未知".to_owned()),
                            ))
                            .size(11.5)
                            .color(palette.text_secondary),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("你的版本：{local_len} 字节（本地草稿已自动备份）"))
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("覆盖保存").color(Color32::WHITE),
                                )
                                .fill(palette.danger),
                            )
                            .on_hover_text("用当前编辑器内容覆盖服务器上的新版本")
                            .clicked()
                        {
                            decision = Some(0);
                        }
                        if ui.button("重新加载远端版本").clicked() {
                            decision = Some(1);
                        }
                        if ui.button("取消").clicked() {
                            decision = Some(2);
                        }
                    });
                });
            match decision {
                Some(0) => {
                    self.conflict = None;
                    action = EditorAction::ForceSave;
                }
                Some(1) => {
                    self.conflict = None;
                    self.error.clear();
                    action = EditorAction::Reload;
                }
                Some(2) => {
                    self.conflict = None;
                    self.error.clear();
                }
                Some(_) => {}
                None => {}
            }
        }

        if self.close_confirm {
            egui::Window::new("未保存的更改")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .min_width(360.0)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        RichText::new(format!("「{}」有未保存的更改", self.file_name()))
                            .size(13.0)
                            .strong(),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("是否保存到服务器？未保存内容已自动备份为本地草稿。")
                            .size(12.0)
                            .color(palette.text_secondary),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("保存并关闭").color(Color32::WHITE),
                                )
                                .fill(palette.accent),
                            )
                            .clicked()
                        {
                            self.close_confirm = false;
                            action = EditorAction::SaveThenClose;
                        }
                        if ui.button("直接丢弃").clicked() {
                            let _ = std::fs::remove_file(&self.draft_path);
                            self.close_confirm = false;
                            action = EditorAction::CloseDiscard;
                        }
                        if ui.button("取消").clicked() {
                            self.close_confirm = false;
                        }
                    });
                });
        }

        action
    }
}

fn galley_cursor_rect(
    output: &egui::widgets::text_edit::TextEditOutput,
    char_idx: usize,
) -> Rect {
    output
        .galley
        .pos_from_cursor(egui::text::CCursor::new(char_idx))
        .translate(output.galley_pos.to_vec2() - vec2(output.galley.rect.left(), 0.0))
}

/// Translucent overlay marking the active search match (regular matches are styled in the
/// galley via `TextFormat::background`). Keeping the active index out of the galley means
/// pressing Enter / ↑ / ↓ never re-runs syntax highlighting or text layout.
fn paint_active_search_match(
    ui: &egui::Ui,
    output: &egui::widgets::text_edit::TextEditOutput,
    start_char: usize,
    end_char: usize,
    is_light: bool,
) {
    if end_char <= start_char {
        return;
    }
    let r0 = galley_cursor_rect(output, start_char);
    let r1 = galley_cursor_rect(output, end_char);
    let rect = if (r0.min.y - r1.min.y).abs() < 1.0 {
        Rect::from_min_max(
            Pos2::new(r0.min.x, r0.min.y),
            Pos2::new(r1.min.x.max(r0.min.x + 2.0), r0.max.y),
        )
    } else {
        r0.union(r1)
    };
    let clip = output.text_clip_rect.intersect(ui.clip_rect());
    if !rect.intersects(clip) {
        return;
    }
    let fill = if is_light {
        Color32::from_rgba_unmultiplied(255, 140, 0, 105)
    } else {
        Color32::from_rgba_unmultiplied(255, 150, 40, 95)
    };
    let painter = ui.painter().with_clip_rect(clip);
    painter.rect_filled(rect, CornerRadius::same(2), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(2),
        Stroke::new(1.0, Color32::from_rgb(255, 140, 0)),
        egui::StrokeKind::Inside,
    );
}

fn write_draft(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, content).map_err(|e| e.to_string())
}

fn load_draft(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().filter(|s| !s.is_empty())
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_unix_ts(secs: u32) -> String {
    let local = (secs as u64 + 8 * 3600) % 86_400;
    format!("{:02}:{:02}:{:02}", local / 3600, (local % 3600) / 60, local % 60)
}

fn current_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = (secs + 8 * 3600) % 86_400;
    format!("{:02}:{:02}:{:02}", local / 3600, (local % 3600) / 60, local % 60)
}

fn draft_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term")
        .join("drafts")
}

pub fn draft_file_path(remote_path: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    remote_path.hash(&mut h);
    draft_dir().join(format!("{:016x}.draft", h.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_cache_produces_galley() {
        let ctx = egui::Context::default();
        let ui = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("test_ui"),
            egui::UiBuilder::new().max_rect(Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
        );
        let mut cache = SyntaxCache::new();
        let g1 = cache.galley(ui_ref(&ui), "fn main() {}\n", "rs", false, f32::INFINITY, &[]);
        assert!(!g1.rows.is_empty());
        // Stale/out-of-bounds/mid-UTF-8 match ranges must never panic the layouter.
        let text = "fn main() { 你好 let x = 1; }\n";
        let g2 = cache.galley(
            ui_ref(&ui),
            text,
            "rs",
            false,
            f32::INFINITY,
            &[(1, 4), (2, 9), (3, 5), (text.len(), text.len() + 5), (9999, 10000)],
        );
        assert!(!g2.rows.is_empty());
    }

    fn ui_ref(ui: &egui::Ui) -> &egui::Ui {
        ui
    }

    #[test]
    fn editor_session_search_jump_dirty() {
        let mut s = EditorSession::new_loading("/tmp/test-editor-unit.py".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        s.apply_loaded("apple\nbanana\nApple\n".to_owned(), 20, false, 20, None);
        assert!(!s.is_dirty());
        s.content.push_str("# x\n");
        assert!(s.is_dirty());
        s.search_query = "apple".to_owned();
        s.update_search();
        assert_eq!(s.match_byte_ranges.len(), 2);
        assert_eq!(s.match_byte_ranges[0], (0, 5));
        assert_eq!(s.match_byte_ranges[1], (13, 18));
        // Search match selection scrolls the viewport but NEVER moves cursor or selection!
        assert!(s.scroll_to_char.is_none());
        s.select_match_for_scroll(1);
        assert_eq!(s.scroll_to_view_char, Some(13));
        assert!(s.scroll_to_char.is_none());
        s.jump_to_line(2);
        assert_eq!(s.scroll_to_char, Some(6));
        s.search_open = true;
        s.last_focus_target = 1;
        assert_eq!(s.preferred_focus_id(), s.search_input_id());
        s.search_open = false;
        assert_eq!(s.preferred_focus_id(), s.text_edit_id());
        assert_eq!(language_label_for_path("/a/b.yaml"), "YAML");
    }

    #[test]
    fn search_handles_utf8_and_case_insensitively() {
        let mut s = EditorSession::new_loading("/tmp/cjk.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let text = "你好 世界\nERROR: 服务器错误\nerror again\n".to_owned();
        s.apply_loaded(text.clone(), text.len() as u64, false, text.len() as u64, None);
        s.search_query = "Error".to_owned();
        s.update_search();
        assert_eq!(s.match_byte_ranges.len(), 2);
        assert_eq!(s.match_char_ranges.len(), s.match_byte_ranges.len());
        for (st, en) in &s.match_byte_ranges {
            let sub = &s.content[*st..*en];
            assert!(sub.eq_ignore_ascii_case("error"));
        }
        // Char ranges must index chars (not bytes) so overlay/scroll work with CJK text.
        s.search_query = "世界".to_owned();
        s.update_search();
        assert_eq!(s.match_char_ranges, vec![(3, 5)]);
        for (cs, ce) in &s.match_char_ranges {
            let sub: String = s.content.chars().skip(*cs).take(ce - cs).collect();
            assert_eq!(sub, "世界");
        }
    }

    #[test]
    fn search_reopen_recomputes_matches_and_close_clears_them() {
        let mut s = EditorSession::new_loading("/tmp/reopen.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let text = "alpha beta\nalpha gamma\n".to_owned();
        s.apply_loaded(text.clone(), text.len() as u64, false, text.len() as u64, None);
        s.search_query = "alpha".to_owned();
        s.open_search();
        assert_eq!(s.match_byte_ranges.len(), 2);
        assert!(s.search_focus);
        s.close_search();
        assert!(s.match_byte_ranges.is_empty());
        assert!(s.match_char_ranges.is_empty());
        assert!(s.search_query == "alpha"); // query is kept for the next Ctrl+F
        s.open_search();
        assert_eq!(s.match_byte_ranges.len(), 2);
        assert!(s.scroll_to_view_char.is_some());
    }

    fn run_editor_frame(
        ctx: &egui::Context,
        s: &mut EditorSession,
        cache: &mut SyntaxCache,
        palette: &UiPalette,
        events: Vec<egui::Event>,
    ) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            s.ui(ui, cache, palette);
        });
        out.textures_delta.clear();
    }

    fn key_event(key: Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn find_box_keeps_focus_after_enter_and_never_edits_file() {
        let ctx = egui::Context::default();
        let palette = UiPalette::from_theme(crate::theme::by_id(""));
        let mut cache = SyntaxCache::new();
        let mut s = EditorSession::new_loading("/tmp/focus-test.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let original = "hello world\nsecond line\n".to_owned();
        s.apply_loaded(original.clone(), original.len() as u64, false, original.len() as u64, None);

        // First frame after load must focus the code editor so typing works immediately.
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![]);
        assert!(ctx.memory(|m| m.has_focus(s.text_edit_id())));

        // Open find with a query that matches NOTHING.
        s.search_query = "zzz".to_owned();
        s.open_search();
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![]);
        assert!(ctx.memory(|m| m.has_focus(s.search_input_id())));
        assert!(s.match_char_ranges.is_empty());

        // Enter with zero matches must NOT drop focus to the code editor.
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![key_event(Key::Enter, egui::Modifiers::NONE)]);
        assert!(ctx.memory(|m| m.has_focus(s.search_input_id())));
        assert!(!ctx.memory(|m| m.has_focus(s.text_edit_id())));

        // Typing now goes into the find box, never into the remote file buffer.
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![egui::Event::Text("a".to_owned())]);
        assert_eq!(s.content, original);
        assert_eq!(s.search_query, "zzza");

        // A query with matches highlights + scrolls without changing content or cursor state.
        s.search_query = "line".to_owned();
        s.update_search();
        s.select_match_for_scroll(0);
        let before = s.content.clone();
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![]);
        assert_eq!(s.content, before);
        assert_eq!(s.match_char_ranges.len(), 1);
        assert!(s.scroll_to_char.is_none());
        assert!(ctx.memory(|m| m.has_focus(s.search_input_id())));
    }

    #[test]
    fn search_refresh_keeps_current_match_in_range() {
        let mut s = EditorSession::new_loading("/tmp/refresh.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let text = "x x x x".to_owned();
        s.apply_loaded(text.clone(), text.len() as u64, false, text.len() as u64, None);
        s.search_query = "x".to_owned();
        s.update_search();
        s.select_match_for_scroll(3);
        assert_eq!(s.current_match, 3);
        s.content = "x".to_owned();
        s.refresh_search_after_edit();
        assert_eq!(s.match_byte_ranges.len(), 1);
        assert_eq!(s.current_match, 0);
        assert_eq!(s.match_char_ranges, vec![(0, 1)]);
    }

    #[test]
    fn crlf_is_preserved_across_load_and_save() {
        let mut s = EditorSession::new_loading("/tmp/crlf.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let raw = "one\r\ntwo\r\nthree".to_owned();
        s.apply_loaded(raw.clone(), raw.len() as u64, false, raw.len() as u64, Some(1234));
        assert!(s.crlf);
        assert_eq!(s.content, "one\ntwo\nthree");
        assert_eq!(s.content_for_save(), "one\r\ntwo\r\nthree");
        assert_eq!(s.base_mtime, Some(1234));
        assert_eq!(s.base_size, raw.len() as u64);
        // Offsets for truncation/mtime use original remote bytes; normalization must not
        // change the remote size baseline.
        assert_eq!(denormalize_line_endings("a\nb", false), "a\nb");
        let (norm, was_crlf) = normalize_line_endings("plain\nlines");
        assert!(!was_crlf);
        assert_eq!(norm, "plain\nlines");
    }

    #[test]
    fn replace_current_and_all_work_with_unicode_and_case_toggle() {
        let mut s = EditorSession::new_loading("/tmp/replace.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let text = "你好 world\nWORLD world\n".to_owned();
        s.apply_loaded(
            text.clone(),
            text.len() as u64,
            false,
            text.len() as u64,
            None,
        );
        s.search_query = "world".to_owned();
        s.replace_query = "世界".to_owned();
        s.update_search();
        assert_eq!(s.match_byte_ranges.len(), 3);

        // Case-sensitive: only lowercase "world" matches.
        s.case_sensitive = true;
        s.update_search();
        assert_eq!(s.match_byte_ranges.len(), 2);
        assert!(s.replace_current());
        assert_eq!(s.content, "你好 世界\nWORLD world\n");
        // Now the second "world" is the only remaining lowercase match.
        assert_eq!(s.match_byte_ranges.len(), 1);
        let n = s.replace_all();
        assert_eq!(n, 1);
        assert_eq!(s.content, "你好 世界\nWORLD 世界\n");
        assert!(s.is_dirty());

        // Case-insensitive replace-all also replaces the uppercase occurrence.
        s.case_sensitive = false;
        s.search_query = "world".to_owned();
        s.replace_query = "x".to_owned();
        s.update_search();
        assert_eq!(s.replace_all(), 1);
        assert_eq!(s.content, "你好 世界\nx 世界\n");
    }

    #[test]
    fn conflict_detection_updates_remote_baseline() {
        let mut s = EditorSession::new_loading("/tmp/conflict.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        s.apply_loaded("abc".to_owned(), 3, false, 3, Some(100));
        s.content.push('d');
        s.apply_saved(SaveOutcome::Conflict {
            mtime: Some(200),
            size: 10,
        });
        assert!(!s.saving);
        assert_eq!(s.conflict, Some((Some(200), 10)));
        assert!(s.is_dirty());
        assert!(s.has_blocking_dialog());
        s.conflict = None;
        s.saving = true;
        s.apply_saved(SaveOutcome::Saved {
            mtime: Some(200),
            size: 4,
        });
        assert_eq!(s.conflict, None);
        assert_eq!(s.base_mtime, Some(200));
        assert_eq!(s.base_size, 4);
        assert!(!s.is_dirty());
        assert_eq!(s.saved_content, "abcd");
    }

    #[test]
    fn auto_indent_and_auto_pair_helpers() {
        // Enter after "fn f() {" should inherit nothing at top level and add 4 spaces.
        let text = "fn f() {\n";
        assert_eq!(
            auto_indent_after_enter(text, text.chars().count()),
            Some("    ".to_owned())
        );
        // Nested indentation is inherited.
        let text = "    if x:\n";
        assert_eq!(
            auto_indent_after_enter(text, text.chars().count()),
            Some("        ".to_owned())
        );
        // No indentation to inherit on a plain line.
        let text = "abc\n";
        assert_eq!(auto_indent_after_enter(text, text.chars().count()), None);
        // Cursor not after a newline -> no auto indent.
        assert_eq!(auto_indent_after_enter("ab", 2), None);

        assert_eq!(auto_pair_close('('), Some(')'));
        assert_eq!(auto_pair_close('{'), Some('}'));
        assert_eq!(auto_pair_close('x'), None);
        // Typing '(' at end of "call" inserts ')'.
        assert!(should_auto_pair_after_insert("call(", 5, '('));
        // Don't double-close when the next char is already ')'.
        assert!(!should_auto_pair_after_insert("f()", 2, '('));
        // Don't pair quotes inside words (apostrophe in "don't").
        assert!(!should_auto_pair_after_insert("don'", 4, '\''));
        // Pair an opening quote at a word boundary.
        assert!(should_auto_pair_after_insert("say \"", 5, '"'));
        // Handle CJK text boundaries safely.
        assert!(should_auto_pair_after_insert("你好(", 3, '('));
    }

    #[test]
    fn tab_indent_and_enter_auto_indent_in_headless_editor() {
        let ctx = egui::Context::default();
        let palette = UiPalette::from_theme(crate::theme::by_id(""));
        let mut cache = SyntaxCache::new();
        let mut s = EditorSession::new_loading("/tmp/indent.txt".to_owned());
        let _ = std::fs::remove_file(&s.draft_path);
        let original = "fn main() {\n}\n".to_owned();
        s.apply_loaded(original.clone(), original.len() as u64, false, original.len() as u64, None);
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![]);
        assert!(ctx.memory(|m| m.has_focus(s.text_edit_id())));

        // Put the caret at the end of the first line (after '{'), then press Enter.
        let first_line_end = s.content.find('\n').unwrap();
        let crange = egui::text::CCursorRange::one(egui::text::CCursor::new(first_line_end));
        let mut state = egui::widgets::text_edit::TextEditState::load(&ctx, s.text_edit_id())
            .unwrap_or_default();
        state.cursor.set_char_range(Some(crange));
        state.store(&ctx, s.text_edit_id());
        run_editor_frame(
            &ctx,
            &mut s,
            &mut cache,
            &palette,
            vec![key_event(Key::Enter, egui::Modifiers::NONE)],
        );
        // Auto-indent adds 4 spaces on the new line.
        assert!(
            s.content.starts_with("fn main() {\n    \n"),
            "content was: {:?}",
            s.content
        );

        // Typing an opening bracket auto-inserts the closing one.
        s.content = "call".to_owned();
        let crange = egui::text::CCursorRange::one(egui::text::CCursor::new(4));
        let mut state = egui::widgets::text_edit::TextEditState::load(&ctx, s.text_edit_id())
            .unwrap_or_default();
        state.cursor.set_char_range(Some(crange));
        state.store(&ctx, s.text_edit_id());
        run_editor_frame(&ctx, &mut s, &mut cache, &palette, vec![]);
        run_editor_frame(
            &ctx,
            &mut s,
            &mut cache,
            &palette,
            vec![egui::Event::Text("(".to_owned())],
        );
        assert_eq!(s.content, "call()");
        let cur = egui::widgets::text_edit::TextEditState::load(&ctx, s.text_edit_id())
            .and_then(|st| st.cursor.char_range())
            .map(|r| r.primary.index.0);
        assert_eq!(cur, Some(5), "caret should sit between the brackets");
    }

    #[test]
    fn undo_point_budget_scales_down_for_large_files() {
        assert_eq!(undo_point_budget(0), 100);
        assert_eq!(undo_point_budget(1024), 100);
        assert_eq!(undo_point_budget(256 * 1024), 16);
        assert_eq!(undo_point_budget(1024 * 1024), 4);
        assert_eq!(undo_point_budget(16 * 1024 * 1024), 4);
    }
}
