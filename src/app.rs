use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{TermMode, point_to_viewport, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Event, FontId, ImeEvent, Key, Layout, Modifiers,
    PointerButton, Pos2, Rect, RichText, Sense, Stroke, TextEdit, vec2,
};

use crate::fonts;
use crate::highlight;
use crate::i18n::Lang;
use crate::keys::{self, KeySource, SavedKey};
use crate::layout::{self, PaneNode, SplitDir};
use crate::monitor::{self, MonitorMsg, TabMonitor};
use crate::profiles::{self, AuthKind, Profile, SessionKind};
use crate::search::SearchState;
use crate::session::{BoxError, HostKeyDecision, HostKeyPrompt, Session};
use crate::settings::{
    self, DEFAULT_FONT_SIZE, DEFAULT_LINE_HEIGHT, MAX_FONT_SIZE, MAX_LINE_HEIGHT, MIN_FONT_SIZE,
    MIN_LINE_HEIGHT, Settings,
};
use crate::editor::{self, EditorAction, EditorSession, SaveOutcome, SyntaxCache};
use crate::sftp::{self, SftpPanel};
use crate::snippets::{self, Snippet};
use crate::theme::{self, Theme};
use crate::transcript::{self, TranscriptEntry, TranscriptFormat};
use crate::ui_style::{self, Icon, UiPalette};

const MULTI_CLICK_WINDOW: Duration = Duration::from_millis(400);
const PREEDIT_COLOR: Color32 = Color32::from_rgb(255, 214, 120);
const SEARCH_MATCH_COLOR: Color32 = Color32::from_rgba_unmultiplied_const(220, 200, 70, 95);
const SEARCH_CURRENT_COLOR: Color32 = Color32::from_rgba_unmultiplied_const(235, 150, 35, 175);

struct SshConnectMsg {
    tab_id: u64,
    pane_id: u64,
    result: Result<Session, String>,
}

const MAX_AUTO_RECONNECT_ATTEMPTS: u32 = 5;

/// Clear the transient "Reconnecting to …" status once a connection attempt finishes.
/// The pane itself now reflects the live state (connected, or Failed with the error), so
/// leaving the status in the status bar would be stale.
fn clear_reconnect_status(status: &mut String, prefix: &str) {
    if !prefix.is_empty() && status.starts_with(prefix) {
        status.clear();
    }
}

fn auto_reconnect_delay(attempt: u32) -> Duration {
    // attempt is 0-based: 2s, 4s, 8s, 16s, 30s
    Duration::from_secs(match attempt {
        0 => 2,
        1 => 4,
        2 => 8,
        3 => 16,
        _ => 30,
    })
}

#[derive(Default)]
struct AutoReconnect {
    /// Only auto-reconnect if this pane had connected successfully at least once, so a typo in
    /// host/password does not trigger an endless retry loop.
    had_connection: bool,
    attempts: u32,
    next_at: Option<Instant>,
    cancelled: bool,
}

/// Apply a change of the global "SSH auto-reconnect" switch to a pane's state.
/// Turning it off pauses pending retries; turning it back on must clear the cancelled flag
/// (and restart the attempt budget), otherwise the pane would stay cancelled forever.
fn apply_auto_reconnect_switch(ar: &mut AutoReconnect, enabled: bool) {
    ar.next_at = None;
    ar.cancelled = !enabled;
    if enabled {
        ar.attempts = 0;
    }
}

struct Pane {
    id: u64,
    profile: Profile,
    state: PaneState,
    broadcast_enabled: bool,
    auto_reconnect: AutoReconnect,
}

enum PaneState {
    Connecting { detail: String },
    Failed { error: String },
    Terminal(Box<TerminalView>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PaneAction {
    None,
    Split(SplitDir),
    ClosePane,
    ExportTranscript,
    CopyAiDebug,
    ToggleAutoRecord,
    Reconnect,
    CancelAutoReconnect,
    OpenUrl(String),
}

struct Tab {
    id: u64,
    title: String,
    panes: Vec<Pane>,
    layout: PaneNode,
    active_pane: u64,
    broadcast_input: bool,
    sftp: Option<SftpPanel>,
    monitor: Option<TabMonitor>,
}

impl Tab {
    fn single(id: u64, title: String, pane_id: u64, profile: Profile, state: PaneState) -> Self {
        Self {
            id,
            title,
            panes: vec![Pane {
                id: pane_id,
                profile,
                state,
                broadcast_enabled: true,
                auto_reconnect: AutoReconnect::default(),
            }],
            layout: PaneNode::Leaf(pane_id),
            active_pane: pane_id,
            broadcast_input: false,
            sftp: None,
            monitor: None,
        }
    }

    fn active_pane_ref(&self) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == self.active_pane)
    }

    fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        let id = self.active_pane;
        self.panes.iter_mut().find(|p| p.id == id)
    }

    fn active_terminal_ref(&self) -> Option<&TerminalView> {
        match self.active_pane_ref().map(|p| &p.state) {
            Some(PaneState::Terminal(view)) => Some(view),
            _ => None,
        }
    }

    fn active_terminal_mut(&mut self) -> Option<&mut TerminalView> {
        match self.active_pane_mut().map(|p| &mut p.state) {
            Some(PaneState::Terminal(view)) => Some(view),
            _ => None,
        }
    }

    fn ssh_handle(&self) -> Option<sftp::SshHandle> {
        if let Some(PaneState::Terminal(view)) = self.active_pane_ref().map(|p| &p.state)
            && let Some(handle) = view.session.ssh_handle() {
                return Some(handle);
            }
        self.panes.iter().find_map(|p| match &p.state {
            PaneState::Terminal(view) => view.session.ssh_handle(),
            _ => None,
        })
    }

    fn focus_active(&mut self) {
        if let Some(view) = self.active_terminal_mut() {
            view.needs_focus = true;
        }
    }
}

struct TerminalView {
    egui_id: egui::Id,
    session: Session,
    font_size: f32,
    cols: usize,
    rows: usize,
    preedit: String,
    cursor_rect: Rect,
    scroll_acc: f32,
    selecting: bool,
    selection_moved: bool,
    selection_start: Option<(usize, usize)>,
    last_click_time: Option<Instant>,
    last_click_cell: Option<(usize, usize)>,
    click_count: u8,
    search: SearchState,
    needs_focus: bool,
    auto_record: bool,
    auto_record_path: Option<std::path::PathBuf>,
    auto_record_last_flush: Instant,
    auto_record_sig: (usize, u64),
    broadcast_buf: Vec<u8>,
    /// Auto-reconnect countdown shown in the disconnect banner (set by App::tick_auto_reconnect).
    reconnect_note: Option<String>,
    /// Scratch buffers reused by `paint_terminal` every frame so painting a full screen of
    /// glyphs does not allocate a fresh `String` per cell.
    glyph_buf: Vec<RenderGlyph>,
    glyph_text: String,
}

/// A single glyph queued for painting; `start..end` indexes into `glyph_text`.
struct RenderGlyph {
    pos: Pos2,
    start: usize,
    end: usize,
    color: Color32,
    width: f32,
    decor: u8,
}

impl TerminalView {
    fn new(session: Session, pane_id: u64, font_size: f32, auto_record: bool) -> Self {
        Self {
            egui_id: egui::Id::unique(("terminal", pane_id)),
            session,
            font_size,
            cols: 80,
            rows: 24,
            preedit: String::new(),
            cursor_rect: Rect::from_min_size(Pos2::ZERO, vec2(1.0, 1.0)),
            scroll_acc: 0.0,
            selecting: false,
            selection_moved: false,
            selection_start: None,
            last_click_time: None,
            last_click_cell: None,
            click_count: 0,
            search: SearchState::default(),
            needs_focus: true,
            auto_record,
            auto_record_path: None,
            auto_record_last_flush: Instant::now(),
            auto_record_sig: (0, 0),
            broadcast_buf: Vec::new(),
            reconnect_note: None,
            glyph_buf: Vec::new(),
            glyph_text: String::new(),
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.session.write(bytes);
        self.broadcast_buf.extend_from_slice(bytes);
    }

    fn maybe_flush_auto_record(
        &mut self,
        dir: &std::path::Path,
        title: &str,
        force: bool,
    ) -> Result<bool, String> {
        if !self.auto_record {
            return Ok(false);
        }
        if !force && self.auto_record_last_flush.elapsed() < Duration::from_secs(4) {
            return Ok(false);
        }
        self.auto_record_last_flush = Instant::now();
        let lines = match self.session.term.lock() {
            Ok(term) => transcript::extract_lines(&term),
            Err(_) => return Ok(false),
        };
        if lines.is_empty() {
            return Ok(false);
        }
        // Lightweight FNV-1a signature over line count + last 6 lines
        let mut hash: u64 = 0xcbf29ce484222325;
        let tail_start = lines.len().saturating_sub(6);
        for line in &lines[tail_start..] {
            for b in line.as_bytes() {
                hash ^= *b as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let sig = (lines.len(), hash);
        if !force && sig == self.auto_record_sig {
            return Ok(false);
        }
        self.auto_record_sig = sig;
        let path = self
            .auto_record_path
            .get_or_insert_with(|| transcript::make_auto_transcript_path(dir, title))
            .clone();
        let source = if self.session.ssh_handle().is_some() {
            "SSH"
        } else {
            "本地终端"
        };
        transcript::write_auto_transcript(&path, title, source, lines)?;
        Ok(true)
    }

    fn extract_viewport_row_chars(&self, target_row: usize) -> Vec<char> {
        let mut row_chars = vec![' '; self.cols];
        let Ok(term) = self.session.term.lock() else {
            return row_chars;
        };
        let content = term.renderable_content();
        let start = target_row * self.cols;
        let end = start + self.cols;
        for (idx, item) in content.display_iter.enumerate() {
            if idx < start {
                continue;
            }
            if idx >= end {
                break;
            }
            row_chars[idx - start] = item.cell.c;
        }
        row_chars
    }

    #[allow(clippy::too_many_arguments)]
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rect: Rect,
        theme: &Theme,
        default_font_size: f32,
        line_height: f32,
        log_highlight: bool,
        lang: Lang,
        clipboard: &mut Option<arboard::Clipboard>,
        allow_input: bool,
        is_active_pane: bool,
    ) -> (bool, PaneAction) {
        let response = ui.interact(rect, self.egui_id, Sense::click());
        let clicked = response.clicked() || response.secondary_clicked();
        if response.clicked() {
            ctx.memory_mut(|m| m.request_focus(self.egui_id));
        }
        if self.needs_focus {
            ctx.memory_mut(|m| m.request_focus(self.egui_id));
            self.needs_focus = false;
        }
        let has_focus = is_active_pane && ui.memory(|memory| memory.has_focus(self.egui_id));
        if has_focus && allow_input {
            // Lock Tab, Arrow keys, and Escape to the terminal so egui's keyboard focus
            // navigation never steals focus away from the terminal when pressing arrows/Tab/Esc.
            ctx.memory_mut(|m| {
                m.set_focus_lock_filter(
                    self.egui_id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
        }
        if !has_focus && !self.preedit.is_empty() {
            self.preedit.clear();
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, theme.bg);
        let content_rect = Rect::from_min_max(
            Pos2::new(rect.min.x + 6.0, rect.min.y + 4.0),
            Pos2::new((rect.max.x - 6.0).max(rect.min.x + 20.0), (rect.max.y - 4.0).max(rect.min.y + 20.0)),
        );
        let font_id = FontId::monospace(self.font_size);

        let sample = painter.layout_no_wrap(
            "MMMMMMMMMM".to_owned(),
            font_id.clone(),
            Color32::WHITE,
        );
        let cell_w = (sample.size().x / 10.0).max(1.0);
        let raw_cell_h = painter
            .layout_no_wrap("Mg".to_owned(), font_id.clone(), Color32::WHITE)
            .size()
            .y
            .max(1.0);
        let cell_h = (raw_cell_h * line_height).max(1.0);
        let text_y_offset = ((cell_h - raw_cell_h) * 0.5).max(0.0);

        let cols = ((content_rect.width() / cell_w).floor() as usize).max(2);
        let rows = ((content_rect.height() / cell_h).floor() as usize).max(1);
        if cols != self.cols || rows != self.rows {
            self.session
                .resize(cols, rows, cell_w, cell_h, ctx.pixels_per_point());
            self.cols = cols;
            self.rows = rows;
        }

        self.paint_terminal(
            &painter,
            content_rect,
            theme,
            &font_id,
            cell_w,
            cell_h,
            text_y_offset,
            log_highlight,
        );

        let mut menu_open = false;
        let mut pane_action = PaneAction::None;

        // Ctrl/Cmd + Hover URL highlight & Ctrl/Cmd + Click to open in browser
        let mut hovered_url: Option<(usize, usize, usize, String)> = None;
        let (pointer_pos, cmd_held_for_url) = ui.input(|i| {
            (
                i.pointer.hover_pos(),
                i.modifiers.command || i.modifiers.ctrl,
            )
        });
        if allow_input
            && cmd_held_for_url
            && let Some(pos) = pointer_pos
            && content_rect.contains(pos)
            && let Some((row, col)) = cell_at(pos, content_rect.min, cell_w, cell_h, self.cols, self.rows)
        {
            let row_chars = self.extract_viewport_row_chars(row);
            if let Some((start_col, end_col, url)) = highlight::find_url_at_col(&row_chars, col) {
                let palette = UiPalette::from_theme(theme);
                let y = content_rect.min.y + (row as f32 + 1.0) * cell_h - 1.5;
                let x1 = content_rect.min.x + start_col as f32 * cell_w;
                let x2 = content_rect.min.x + end_col as f32 * cell_w;
                painter.line_segment(
                    [Pos2::new(x1, y), Pos2::new(x2, y)],
                    Stroke::new(1.5, palette.accent),
                );
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                hovered_url = Some((row, start_col, end_col, url));
            }
        }
        if let Some((_, _, _, ref url)) = hovered_url
            && response.clicked()
        {
            pane_action = PaneAction::OpenUrl(url.clone());
        }

        let has_selection = self
            .session
            .term
            .lock()
            .ok()
            .and_then(|term| term.selection_to_string())
            .is_some_and(|s| !s.is_empty());
        response.context_menu(|ui| {
            menu_open = true;
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(lang.tr("复制 (Ctrl+Shift+C)", "Copy (Ctrl+Shift+C)")),
                )
                .clicked()
            {
                self.copy_selection(ctx);
                self.needs_focus = true;
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(lang.tr(
                        "复制为 AI 排障上下文",
                        "Copy as AI Debug Context",
                    )),
                )
                .clicked()
            {
                pane_action = PaneAction::CopyAiDebug;
                self.needs_focus = true;
                ui.close();
            }
            if ui
                .button(lang.tr("粘贴 (Ctrl+Shift+V)", "Paste (Ctrl+Shift+V)"))
                .clicked()
            {
                if let Some(text) = read_clipboard(clipboard) {
                    self.paste_text(&text);
                }
                self.needs_focus = true;
                ui.close();
            }
            if ui.button(lang.tr("全选", "Select All")).clicked() {
                self.select_all();
                self.needs_focus = true;
                ui.close();
            }
            ui.separator();
            if ui
                .button(lang.tr("搜索… (Ctrl+Shift+F)", "Find… (Ctrl+Shift+F)"))
                .clicked()
            {
                self.search.open_and_focus();
                if let Ok(term) = self.session.term.lock() {
                    self.search.update_matches(&term);
                }
                ui.close();
            }
            if ui.button(lang.tr("清屏 (Ctrl+L)", "Clear (Ctrl+L)")).clicked() {
                if let Ok(mut term) = self.session.term.lock() {
                    term.scroll_display(Scroll::Bottom);
                }
                self.write_bytes(b"\x0c");
                self.needs_focus = true;
                ui.close();
            }
            if ui
                .button(lang.tr(
                    "导出会话记录… (Ctrl+Shift+S)",
                    "Export Transcript… (Ctrl+Shift+S)",
                ))
                .clicked()
            {
                pane_action = PaneAction::ExportTranscript;
                ui.close();
            }
            let rec_label = if self.auto_record {
                lang.tr("● 关闭自动持续沉淀", "● Stop Auto-Recording")
            } else {
                lang.tr("○ 开启自动持续沉淀", "○ Start Auto-Recording")
            };
            if ui.button(rec_label).clicked() {
                pane_action = PaneAction::ToggleAutoRecord;
                ui.close();
            }
            ui.separator();
            if ui
                .button(lang.tr("向右分屏 (Ctrl+Shift+D)", "Split Right (Ctrl+Shift+D)"))
                .clicked()
            {
                pane_action = PaneAction::Split(SplitDir::Horizontal);
                ui.close();
            }
            if ui
                .button(lang.tr("向下分屏 (Ctrl+Shift+E)", "Split Down (Ctrl+Shift+E)"))
                .clicked()
            {
                pane_action = PaneAction::Split(SplitDir::Vertical);
                ui.close();
            }
            if ui
                .button(lang.tr("关闭当前窗格 (Ctrl+Shift+W)", "Close Pane (Ctrl+Shift+W)"))
                .clicked()
            {
                pane_action = PaneAction::ClosePane;
                ui.close();
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(format!("{} {:.0}px", lang.tr("字号", "Font"), self.font_size));
                if ui.small_button("−").clicked() {
                    adjust_font_size(&mut self.font_size, -1.0);
                }
                if ui.small_button("+").clicked() {
                    adjust_font_size(&mut self.font_size, 1.0);
                }
                if ui.small_button(lang.tr("重置", "Reset")).clicked() {
                    self.font_size = default_font_size;
                }
            });
        });

        // Use discrete raw wheel / zoom events so a single notch changes font size by exactly 1px
        // instead of firing on every frame of egui's smooth zoom animation.
        let (scroll_y, wheel_steps, zoom_steps, ctrl_held, shift_held, mod_bits) =
            ui.input(|input| {
                let mut wheel_steps = 0i32;
                let mut zoom_steps = 0i32;
                for ev in &input.events {
                    match ev {
                        Event::MouseWheel { delta, .. } if delta.y != 0.0 => {
                            wheel_steps += if delta.y > 0.0 { 1 } else { -1 };
                        }
                        Event::Zoom(factor) if (*factor - 1.0).abs() > 0.001 => {
                            zoom_steps += if *factor > 1.0 { 1 } else { -1 };
                        }
                        _ => {}
                    }
                }
                let mod_bits = (input.modifiers.shift as u8) * 4
                    + (input.modifiers.alt as u8) * 8
                    + (input.modifiers.ctrl as u8) * 16;
                (
                    input.smooth_scroll_delta.y,
                    wheel_steps,
                    zoom_steps,
                    input.modifiers.command || input.modifiers.ctrl,
                    input.modifiers.shift,
                    mod_bits,
                )
            });
        if response.hovered() && !menu_open {
            if ctrl_held {
                let steps = if wheel_steps != 0 {
                    wheel_steps
                } else {
                    zoom_steps
                };
                if steps != 0 {
                    adjust_font_size(&mut self.font_size, steps as f32);
                    ctx.request_repaint();
                }
            } else if scroll_y != 0.0 {
                let lines = take_scroll_lines(&mut self.scroll_acc, scroll_y, cell_h);
                // Keep egui repainting until its smoothed wheel delta has fully decayed.
                // Without this a single notch from an idle terminal delivers only the first
                // fraction of the delta (often less than one cell), so nothing moves.
                ctx.request_repaint();
                if lines != 0 {
                    let mode = self
                        .session
                        .term
                        .lock()
                        .map(|term| *term.mode())
                        .unwrap_or(TermMode::empty());
                    let mouse_tracking = !shift_held && mode.intersects(TermMode::MOUSE_MODE);
                    if mouse_tracking {
                        // The application asked for mouse events: forward the wheel as
                        // SGR/X10 mouse buttons 64/65 so TUIs can scroll their own content.
                        let (row, col) = pointer_pos
                            .map(|pos| {
                                clamp_cell(
                                    pos,
                                    content_rect.min,
                                    cell_w,
                                    cell_h,
                                    self.cols,
                                    self.rows,
                                )
                            })
                            .unwrap_or((0, 0));
                        let bytes = encode_mouse_wheel(mode, lines, row, col, mod_bits);
                        self.write_bytes(&bytes);
                    } else if mode.contains(TermMode::ALT_SCREEN) {
                        // Alternate screen has no scrollback; xterm alternate scroll (1007)
                        // turns the wheel into cursor up/down keys for pagers/full-screen TUIs.
                        if mode.contains(TermMode::ALTERNATE_SCROLL) {
                            let bytes = alternate_scroll_bytes(mode, lines);
                            self.write_bytes(&bytes);
                        }
                    } else if let Ok(mut term) = self.session.term.lock() {
                        term.scroll_display(Scroll::Delta(lines));
                    }
                }
            }
        }

        let search_bar_focused = self.show_search_bar(ctx, rect, &UiPalette::from_theme(theme));

        if has_focus && allow_input && !menu_open && !search_bar_focused && hovered_url.is_none() {
            let events = ui.input(|input| input.events.clone());
            for event in &events {
                self.handle_event(
                    event,
                    ctx,
                    content_rect.min,
                    cell_w,
                    cell_h,
                    default_font_size,
                    clipboard,
                );
            }
        }

        if !self.preedit.is_empty() {
            let pos = self.cursor_rect.min;
            let galley = painter.layout_no_wrap(
                self.preedit.clone(),
                font_id.clone(),
                PREEDIT_COLOR,
            );
            let preedit_rect = Rect::from_min_size(pos, galley.size());
            painter.rect_filled(
                preedit_rect.expand(2.0),
                CornerRadius::same(3),
                Color32::from_rgba_unmultiplied(0, 0, 0, 180),
            );
            let underline_y = pos.y + cell_h - 1.5;
            painter.line_segment(
                [
                    Pos2::new(pos.x, underline_y),
                    Pos2::new(
                        pos.x + self.preedit.chars().count() as f32 * cell_w,
                        underline_y,
                    ),
                ],
                Stroke::new(1.5, PREEDIT_COLOR),
            );
            painter.galley(pos, galley, PREEDIT_COLOR);
        }

        if has_focus && allow_input {
            let cursor_rect = self.cursor_rect;
            ui.output_mut(|output| {
                output.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect,
                    cursor_rect,
                    should_interrupt_composition: false,
                });
            });
        }

        if self.session.exited.load(Ordering::SeqCst) {
            let palette = UiPalette::from_theme(theme);
            let banner_pos = Pos2::new(rect.center().x, rect.min.y + 10.0);
            egui::Area::new(egui::Id::unique(("reconnect_banner", self.egui_id)))
                .order(egui::Order::Foreground)
                .pivot(Align2::CENTER_TOP)
                .fixed_pos(banner_pos)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .fill(palette.surface_bg)
                        .stroke(Stroke::new(1.0, palette.warning))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                ui.label(
                                    RichText::new(match &self.reconnect_note {
                                        Some(note) => format!(
                                            "{}：{note}",
                                            lang.tr("会话已断开", "Session disconnected")
                                        ),
                                        None => lang
                                            .tr(
                                                "会话已断开 / 已退出",
                                                "Session disconnected / exited",
                                            )
                                            .to_owned(),
                                    })
                                    .size(12.0)
                                    .color(palette.text_primary),
                                );
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(lang.tr("一键重连", "Reconnect"))
                                                .size(12.0)
                                                .color(Color32::WHITE),
                                        )
                                        .fill(palette.accent)
                                        .corner_radius(CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    pane_action = PaneAction::Reconnect;
                                }
                                if self.reconnect_note.is_some()
                                    && ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(
                                                    lang.tr("停止自动重连", "Stop auto-reconnect"),
                                                )
                                                .size(12.0)
                                                .color(palette.text_primary),
                                            )
                                            .fill(palette.surface_bg)
                                            .stroke(Stroke::new(1.0, palette.border)),
                                        )
                                        .clicked()
                                {
                                    pane_action = PaneAction::CancelAutoReconnect;
                                }
                            });
                        });
                });
        }

        (clicked, pane_action)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_terminal(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        theme: &Theme,
        font_id: &FontId,
        cw: f32,
        ch: f32,
        text_y_offset: f32,
        log_highlight: bool,
    ) {
        let origin = rect.min;
        let cols = self.cols;
        let rows = self.rows;

        let term = match self.session.term.lock() {
            Ok(term) => term,
            Err(_) => return,
        };
        // Pre-scan visible rows for log keyword highlights if enabled.
        let mut row_highlights: Vec<Vec<Option<Color32>>> = Vec::new();
        if log_highlight {
            let content = term.renderable_content();
            let mut row_chars = vec![vec![' '; cols]; rows];
            for (index, item) in content.display_iter.enumerate() {
                let r = index / cols;
                let c = index % cols;
                if r >= rows {
                    break;
                }
                row_chars[r][c] = item.cell.c;
            }
            row_highlights = row_chars
                .iter()
                .map(|r| highlight::scan_log_highlights(r))
                .collect();
        }
        let content = term.renderable_content();
        let colors = content.colors;

        self.glyph_buf.clear();
        self.glyph_text.clear();

        for (index, item) in content.display_iter.enumerate() {
            let row = index / cols;
            let col = index % cols;
            if row >= rows {
                break;
            }

            let cell = item.cell;
            let flags = cell.flags;

            let mut fg = theme.resolve(cell.fg, colors, flags.contains(Flags::BOLD));
            let mut bg = theme.resolve(cell.bg, colors, false);
            if log_highlight
                && matches!(cell.fg, AnsiColor::Named(NamedColor::Foreground))
                && !flags.contains(Flags::INVERSE)
                && let Some(hl) = row_highlights
                    .get(row)
                    .and_then(|r| r.get(col))
                    .copied()
                    .flatten()
            {
                fg = hl;
            }
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::DIM) {
                fg = theme::dim(fg);
            }

            let cell_pos = origin + vec2(col as f32 * cw, row as f32 * ch);
            let cell_rect = Rect::from_min_size(cell_pos, vec2(cw, ch));
            if bg != theme.bg {
                painter.rect_filled(cell_rect, CornerRadius::ZERO, bg);
            }

            if let Some(is_current) = self.search.match_kind_at(item.point) {
                let color = if is_current {
                    SEARCH_CURRENT_COLOR
                } else {
                    SEARCH_MATCH_COLOR
                };
                painter.rect_filled(cell_rect, CornerRadius::ZERO, color);
            }

            let selected = match &content.selection {
                Some(range) => {
                    range.contains(item.point)
                        || (flags.contains(Flags::WIDE_CHAR)
                            && range.contains(Point::new(item.point.line, item.point.column + 1)))
                }
                None => false,
            };
            if selected {
                painter.rect_filled(cell_rect, CornerRadius::ZERO, theme.selection);
            }

            if flags.intersects(
                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
            ) {
                continue;
            }

            if cell.c == ' ' && cell.zerowidth().is_none() {
                continue;
            }

            let start = self.glyph_text.len();
            self.glyph_text.push(cell.c);
            if let Some(zerowidth) = cell.zerowidth() {
                for ch in zerowidth {
                    self.glyph_text.push(*ch);
                }
            }
            let end = self.glyph_text.len();

            let width_cells = if flags.contains(Flags::WIDE_CHAR) {
                2.0
            } else {
                1.0
            };
            let underline = flags.intersects(Flags::ALL_UNDERLINES) as u8;
            let strikeout = (flags.contains(Flags::STRIKEOUT) as u8) << 1;
            self.glyph_buf.push(RenderGlyph {
                pos: cell_pos,
                start,
                end,
                color: fg,
                width: width_cells * cw,
                decor: underline | strikeout,
            });
        }

        for glyph in &self.glyph_buf {
            let pos = glyph.pos;
            let color = glyph.color;
            let width = glyph.width;
            let decor = glyph.decor;
            let text = &self.glyph_text[glyph.start..glyph.end];
            painter.text(
                Pos2::new(pos.x, pos.y + text_y_offset),
                Align2::LEFT_TOP,
                text,
                font_id.clone(),
                color,
            );
            if decor & 1 != 0 {
                let y = pos.y + ch - 1.5;
                painter.line_segment(
                    [Pos2::new(pos.x, y), Pos2::new(pos.x + width, y)],
                    Stroke::new(1.0, color),
                );
            }
            if decor & 2 != 0 {
                let y = pos.y + ch * 0.5;
                painter.line_segment(
                    [Pos2::new(pos.x, y), Pos2::new(pos.x + width, y)],
                    Stroke::new(1.0, color),
                );
            }
        }

        let block_cursor_fill = if theme.is_light {
            Color32::from_rgba_unmultiplied(60, 80, 100, 90)
        } else {
            Color32::from_rgba_unmultiplied(225, 235, 255, 95)
        };

        let mut cursor_rect = self.cursor_rect;
        if let Some(point) = point_to_viewport(content.display_offset, content.cursor.point)
            && point.line < rows && point.column.0 < cols {
                let pos =
                    origin + vec2(point.column.0 as f32 * cw, point.line as f32 * ch);
                let cell_rect = Rect::from_min_size(pos, vec2(cw, ch));
                cursor_rect = cell_rect;

                match content.cursor.shape {
                    CursorShape::Hidden => {}
                    CursorShape::Block | CursorShape::HollowBlock => {
                        painter.rect_filled(cell_rect, CornerRadius::ZERO, block_cursor_fill);
                    }
                    CursorShape::Underline => {
                        let y = pos.y + ch - 2.0;
                        painter.line_segment(
                            [Pos2::new(pos.x, y), Pos2::new(pos.x + cw, y)],
                            Stroke::new(2.0, theme.cursor),
                        );
                    }
                    CursorShape::Beam => {
                        painter.line_segment(
                            [
                                Pos2::new(pos.x + 1.0, pos.y),
                                Pos2::new(pos.x + 1.0, pos.y + ch),
                            ],
                            Stroke::new(2.0, theme.cursor),
                        );
                    }
                }
            }
        self.cursor_rect = cursor_rect;
    }

    fn show_search_bar(&mut self, ctx: &egui::Context, rect: Rect, palette: &UiPalette) -> bool {
        if !self.search.open {
            return false;
        }
        let mut input_focused = false;
        let mut query_changed = false;
        let mut toggle_case = false;
        let mut go_next = false;
        let mut go_prev = false;
        let mut close = false;

        let anchor_pos = Pos2::new(rect.max.x - 14.0, rect.min.y + 10.0);
        egui::Area::new(egui::Id::unique(("search_bar", self.egui_id)))
            .order(egui::Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(anchor_pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(palette.surface_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let edit = ui.add(
                                TextEdit::singleline(&mut self.search.query)
                                    .desired_width(180.0)
                                    .hint_text("搜索终端输出…"),
                            );
                            if self.search.focus_input {
                                edit.request_focus();
                                self.search.focus_input = false;
                            }
                            let focused_or_lost = edit.has_focus() || edit.lost_focus();
                            input_focused = edit.has_focus();
                            if edit.changed() {
                                query_changed = true;
                            }
                            if focused_or_lost {
                                let (enter, shift, esc) = ui.input(|i| {
                                    (
                                        i.key_pressed(Key::Enter),
                                        i.modifiers.shift,
                                        i.key_pressed(Key::Escape),
                                    )
                                });
                                if esc {
                                    close = true;
                                } else if enter {
                                    if shift {
                                        go_prev = true;
                                    } else {
                                        go_next = true;
                                    }
                                    edit.request_focus();
                                }
                            }

                            let count_text = if self.search.query.is_empty() {
                                String::new()
                            } else if self.search.matches.is_empty() {
                                "0/0".to_owned()
                            } else {
                                format!("{}/{}", self.search.current + 1, self.search.matches.len())
                            };
                            if !count_text.is_empty() {
                                ui.label(
                                    RichText::new(count_text)
                                        .small()
                                        .color(if self.search.matches.is_empty() {
                                            Color32::LIGHT_RED
                                        } else {
                                            Color32::from_rgb(190, 195, 205)
                                        }),
                                );
                            }

                            if ui
                                .selectable_label(self.search.case_sensitive, "Aa")
                                .on_hover_text("区分大小写")
                                .clicked()
                            {
                                toggle_case = true;
                            }
                            if ui
                                .small_button("↑")
                                .on_hover_text("上一个 (Shift+Enter)")
                                .clicked()
                            {
                                go_prev = true;
                            }
                            if ui
                                .small_button("↓")
                                .on_hover_text("下一个 (Enter)")
                                .clicked()
                            {
                                go_next = true;
                            }
                            if ui.small_button("×").on_hover_text("关闭 (Esc)").clicked() {
                                close = true;
                            }
                        });
                    });
            });

        if toggle_case {
            self.search.case_sensitive = !self.search.case_sensitive;
            query_changed = true;
        }
        if query_changed {
            if let Ok(mut term) = self.session.term.lock() {
                self.search.update_matches(&term);
                self.search.jump_nearest_to_bottom(&mut term);
            }
            ctx.request_repaint();
        }
        if go_next {
            if let Ok(mut term) = self.session.term.lock() {
                self.search.update_matches(&term);
                self.search.jump_next(&mut term);
            }
            ctx.request_repaint();
        }
        if go_prev {
            if let Ok(mut term) = self.session.term.lock() {
                self.search.update_matches(&term);
                self.search.jump_prev(&mut term);
            }
            ctx.request_repaint();
        }
        if close {
            self.search.close();
            self.needs_focus = true;
            ctx.request_repaint();
        }

        input_focused
    }

    fn select_all(&mut self) {
        if let Ok(mut term) = self.session.term.lock() {
            let top = term.grid().topmost_line();
            let bottom = term.grid().bottommost_line();
            let last_col = Column(term.grid().columns().saturating_sub(1));
            let mut selection = Selection::new(SelectionType::Lines, Point::new(top, Column(0)), Side::Left);
            selection.update(Point::new(bottom, last_col), Side::Right);
            term.selection = Some(selection);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_event(
        &mut self,
        event: &Event,
        ctx: &egui::Context,
        origin: Pos2,
        cw: f32,
        ch: f32,
        default_font_size: f32,
        clipboard: &mut Option<arboard::Clipboard>,
    ) {
        match event {
            Event::Text(text) => {
                self.write_bytes(text.as_bytes());
            }
            Event::Paste(text) => {
                self.paste_text(text);
            }
            Event::Copy => {
                if !self.copy_selection(ctx) {
                    self.write_bytes(b"\x03");
                }
            }
            Event::Cut => {
                self.write_bytes(b"\x18");
            }
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                self.preedit = text.clone();
                ctx.request_repaint();
            }
            Event::Ime(ImeEvent::Commit(text)) => {
                self.preedit.clear();
                self.write_bytes(text.as_bytes());
                ctx.request_repaint();
            }
            Event::Ime(_) => {}
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                self.handle_key(*key, *modifiers, ctx, default_font_size, clipboard);
            }
            Event::PointerButton {
                pos,
                button,
                pressed,
                ..
            } if *button == PointerButton::Primary => {
                if *pressed {
                    if let Some((row, col)) =
                        cell_at(*pos, origin, cw, ch, self.cols, self.rows)
                    {
                        let now = Instant::now();
                        let same_spot = self.last_click_cell.is_some_and(|(lr, lc)| {
                            lr == row && lc.abs_diff(col) <= 1
                        });
                        let within_window = self
                            .last_click_time
                            .is_some_and(|t| now.duration_since(t) <= MULTI_CLICK_WINDOW);

                        if same_spot && within_window {
                            self.click_count = (self.click_count % 3) + 1;
                        } else {
                            self.click_count = 1;
                        }
                        self.last_click_time = Some(now);
                        self.last_click_cell = Some((row, col));

                        let sel_type = match self.click_count {
                            2 => SelectionType::Semantic,
                            3 => SelectionType::Lines,
                            _ => SelectionType::Simple,
                        };
                        let side = if (pos.x - origin.x - col as f32 * cw) < cw * 0.5 {
                            Side::Left
                        } else {
                            Side::Right
                        };

                        self.selecting = true;
                        self.selection_moved = self.click_count >= 2;
                        self.selection_start = Some((row, col));
                        if let Ok(mut term) = self.session.term.lock() {
                            let offset = term.grid().display_offset();
                            let point = viewport_to_point(offset, Point::new(row, Column(col)));
                            term.selection = Some(Selection::new(sel_type, point, side));
                        }
                        ctx.request_repaint();
                    }
                } else if self.selecting {
                    self.selecting = false;
                    let (row, col) = clamp_cell(*pos, origin, cw, ch, self.cols, self.rows);
                    let side = if (pos.x - origin.x - col as f32 * cw) < cw * 0.5 {
                        Side::Left
                    } else {
                        Side::Right
                    };
                    if let Ok(mut term) = self.session.term.lock() {
                        let offset = term.grid().display_offset();
                        let point = viewport_to_point(offset, Point::new(row, Column(col)));
                        if let Some(selection) = term.selection.as_mut() {
                            selection.update(point, side);
                        }
                        if self.click_count == 1 && !self.selection_moved {
                            term.selection = None;
                        }
                    }
                    ctx.request_repaint();
                }
            }
            Event::PointerMoved(pos)
                if self.selecting => {
                    let (row, col) = clamp_cell(*pos, origin, cw, ch, self.cols, self.rows);
                    if let Some(start) = self.selection_start
                        && start != (row, col) {
                            self.selection_moved = true;
                        }
                    let side = if (pos.x - origin.x - col as f32 * cw) < cw * 0.5 {
                        Side::Left
                    } else {
                        Side::Right
                    };
                    if let Ok(mut term) = self.session.term.lock() {
                        let offset = term.grid().display_offset();
                        let point = viewport_to_point(offset, Point::new(row, Column(col)));
                        if let Some(selection) = term.selection.as_mut() {
                            selection.update(point, side);
                        }
                    }
                    ctx.request_repaint();
                }
            _ => {}
        }
    }

    fn copy_selection(&mut self, ctx: &egui::Context) -> bool {
        let text = match self.session.term.lock() {
            Ok(term) => term.selection_to_string(),
            Err(_) => None,
        };
        match text {
            Some(text) if !text.is_empty() => {
                ctx.output_mut(|output| {
                    output.commands.push(egui::OutputCommand::CopyText(text));
                });
                true
            }
            _ => false,
        }
    }

    fn paste_text(&mut self, text: &str) {
        let bracketed = self
            .session
            .term
            .lock()
            .map(|term| term.mode().contains(TermMode::BRACKETED_PASTE))
            .unwrap_or(false);
        if bracketed {
            self.write_bytes(b"\x1b[200~");
            self.write_bytes(text.as_bytes());
            self.write_bytes(b"\x1b[201~");
        } else {
            self.write_bytes(text.as_bytes());
        }
    }

    fn handle_key(
        &mut self,
        key: Key,
        modifiers: Modifiers,
        ctx: &egui::Context,
        default_font_size: f32,
        clipboard: &mut Option<arboard::Clipboard>,
    ) {
        if modifiers.ctrl && modifiers.shift {
            match key {
                Key::C => {
                    self.copy_selection(ctx);
                    return;
                }
                Key::V => {
                    if let Some(text) = read_clipboard(clipboard) {
                        self.paste_text(&text);
                    }
                    return;
                }
                Key::F => {
                    self.search.open_and_focus();
                    if let Ok(term) = self.session.term.lock() {
                        self.search.update_matches(&term);
                    }
                    return;
                }
                Key::Plus | Key::Equals => {
                    adjust_font_size(&mut self.font_size, 1.0);
                    return;
                }
                Key::D | Key::E | Key::W | Key::T | Key::S | Key::P | Key::Tab => {
                    return;
                }
                _ => {}
            }
        }
        if modifiers.command && !modifiers.shift && !modifiers.alt && key == Key::K {
            return;
        }
        if modifiers.ctrl && key == Key::Tab {
            return;
        }
        if modifiers.alt
            && matches!(
                key,
                Key::ArrowUp
                    | Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::Num1
                    | Key::Num2
                    | Key::Num3
                    | Key::Num4
                    | Key::Num5
                    | Key::Num6
                    | Key::Num7
                    | Key::Num8
                    | Key::Num9
            )
        {
            return;
        }
        if modifiers.command && !modifiers.alt {
            match key {
                Key::Equals | Key::Plus => {
                    adjust_font_size(&mut self.font_size, 1.0);
                    return;
                }
                Key::Minus => {
                    adjust_font_size(&mut self.font_size, -1.0);
                    return;
                }
                Key::Num0 if !modifiers.shift => {
                    self.font_size = default_font_size;
                    return;
                }
                _ => {}
            }
        }
        if modifiers.shift && key == Key::Insert {
            if let Some(text) = read_clipboard(clipboard) {
                self.paste_text(&text);
            }
            return;
        }

        if modifiers.ctrl && !modifiers.shift && !modifiers.alt
            && let Some(letter) = key_to_lower_letter(key) {
                let code = letter & 0x1f;
                self.write_bytes(&[code]);
                return;
            }

        let app_cursor = self
            .session
            .term
            .lock()
            .map(|term| term.mode().contains(TermMode::APP_CURSOR))
            .unwrap_or(false);

        let seq: Option<&'static [u8]> = match key {
            Key::Enter => Some(b"\r"),
            Key::Backspace => Some(b"\x7f"),
            Key::Tab => {
                if modifiers.shift {
                    Some(b"\x1b[Z")
                } else {
                    Some(b"\t")
                }
            }
            Key::Escape => Some(b"\x1b"),
            Key::ArrowUp => Some(if modifiers.ctrl {
                b"\x1b[1;5A"
            } else if app_cursor {
                b"\x1bOA"
            } else {
                b"\x1b[A"
            }),
            Key::ArrowDown => Some(if modifiers.ctrl {
                b"\x1b[1;5B"
            } else if app_cursor {
                b"\x1bOB"
            } else {
                b"\x1b[B"
            }),
            Key::ArrowRight => Some(if modifiers.ctrl {
                b"\x1b[1;5C"
            } else if app_cursor {
                b"\x1bOC"
            } else {
                b"\x1b[C"
            }),
            Key::ArrowLeft => Some(if modifiers.ctrl {
                b"\x1b[1;5D"
            } else if app_cursor {
                b"\x1bOD"
            } else {
                b"\x1b[D"
            }),
            Key::Home => Some(if app_cursor { b"\x1bOH" } else { b"\x1b[H" }),
            Key::End => Some(if app_cursor { b"\x1bOF" } else { b"\x1b[F" }),
            Key::Insert => Some(b"\x1b[2~"),
            Key::Delete => Some(b"\x1b[3~"),
            Key::PageUp => Some(b"\x1b[5~"),
            Key::PageDown => Some(b"\x1b[6~"),
            Key::F1 => Some(b"\x1bOP"),
            Key::F2 => Some(b"\x1bOQ"),
            Key::F3 => Some(b"\x1bOR"),
            Key::F4 => Some(b"\x1bOS"),
            Key::F5 => Some(b"\x1b[15~"),
            Key::F6 => Some(b"\x1b[17~"),
            Key::F7 => Some(b"\x1b[18~"),
            Key::F8 => Some(b"\x1b[19~"),
            Key::F9 => Some(b"\x1b[20~"),
            Key::F10 => Some(b"\x1b[21~"),
            Key::F11 => Some(b"\x1b[23~"),
            Key::F12 => Some(b"\x1b[24~"),
            _ => None,
        };

        if let Some(seq) = seq {
            self.write_bytes(seq);
        }
    }
}

#[derive(Clone)]
struct ProfileForm {
    original_name: Option<String>,
    name: String,
    group: String,
    is_ssh: bool,
    shell: String,
    host: String,
    port: String,
    username: String,
    use_key: bool,
    key_path: String,
    secret: String,
    keepalive_secs: String,
    local_forwards: String,
    jump_hosts: String,
    jump_secret: String,
    error: String,
}

impl ProfileForm {
    fn new(is_ssh: bool) -> Self {
        Self {
            original_name: None,
            name: String::new(),
            group: String::new(),
            is_ssh,
            shell: String::new(),
            host: String::new(),
            port: "22".to_owned(),
            username: String::new(),
            use_key: false,
            key_path: String::new(),
            secret: String::new(),
            keepalive_secs: profiles::default_keepalive().to_string(),
            local_forwards: String::new(),
            jump_hosts: String::new(),
            jump_secret: String::new(),
            error: String::new(),
        }
    }

    fn from_profile(profile: &Profile) -> Self {
        let mut form = Self::new(profile.is_ssh());
        form.original_name = Some(profile.name.clone());
        form.name = profile.name.clone();
        form.group = profile.group.clone().unwrap_or_default();
        match &profile.kind {
            SessionKind::Local { shell } => {
                form.shell = shell.clone().unwrap_or_default();
            }
            SessionKind::Ssh {
                host,
                port,
                username,
                auth,
                keepalive_secs,
                local_forwards,
                jump_hosts,
            } => {
                form.host = host.clone();
                form.port = port.to_string();
                form.username = username.clone();
                form.keepalive_secs = keepalive_secs.to_string();
                form.local_forwards = profiles::format_port_forwards(local_forwards);
                form.jump_hosts = profiles::format_jump_hosts(jump_hosts);
                match auth {
                    AuthKind::Password => {
                        form.use_key = false;
                    }
                    AuthKind::Key { path } => {
                        form.use_key = true;
                        form.key_path = path.clone();
                    }
                }
            }
        }
        form
    }

    fn build_profile(&self) -> Result<(Profile, Option<String>), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("名称不能为空".to_owned());
        }
        let kind = if self.is_ssh {
            let host = self.host.trim();
            if host.is_empty() {
                return Err("主机不能为空".to_owned());
            }
            let username = self.username.trim();
            if username.is_empty() {
                return Err("用户名不能为空".to_owned());
            }
            let port: u16 = self
                .port
                .trim()
                .parse()
                .ok()
                .filter(|port: &u16| *port > 0)
                .ok_or_else(|| "端口必须是 1-65535 的数字".to_owned())?;
            let auth = if self.use_key {
                let path = self.key_path.trim().trim_matches('"');
                if path.is_empty() {
                    return Err("私钥路径不能为空，请选择或上传私钥".to_owned());
                }
                AuthKind::Key {
                    path: path.to_owned(),
                }
            } else {
                AuthKind::Password
            };
            let keepalive_secs: u64 = if self.keepalive_secs.trim().is_empty() {
                profiles::default_keepalive()
            } else {
                self.keepalive_secs
                    .trim()
                    .parse()
                    .map_err(|_| "心跳保活间隔必须是非负整数（秒）".to_owned())?
            };
            let local_forwards = profiles::parse_port_forwards(&self.local_forwards)?;
            let jump_hosts = profiles::parse_jump_hosts(&self.jump_hosts)?;
            SessionKind::Ssh {
                host: host.to_owned(),
                port,
                username: username.to_owned(),
                auth,
                keepalive_secs,
                local_forwards,
                jump_hosts,
            }
        } else {
            let shell = self.shell.trim();
            SessionKind::Local {
                shell: if shell.is_empty() {
                    None
                } else {
                    Some(shell.to_owned())
                },
            }
        };
        let secret = if self.secret.is_empty() {
            None
        } else {
            Some(self.secret.clone())
        };
        let group_trimmed = self.group.trim();
        let group = if group_trimmed.is_empty() {
            None
        } else {
            Some(group_trimmed.to_owned())
        };
        Ok((
            Profile {
                name: name.to_owned(),
                group,
                kind,
            },
            secret,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Sessions,
    Snippets,
    Transcripts,
}

struct TranscriptExportForm {
    title: String,
    source: String,
    dir: String,
    format: TranscriptFormat,
    lines: Vec<String>,
    error: String,
}

struct TranscriptPreview {
    title: String,
    path: std::path::PathBuf,
    content: String,
}

#[derive(Clone)]
struct SnippetForm {
    editing_index: Option<usize>,
    name: String,
    command: String,
    auto_enter: bool,
    error: String,
}

impl SnippetForm {
    fn new() -> Self {
        Self {
            editing_index: None,
            name: String::new(),
            command: String::new(),
            auto_enter: true,
            error: String::new(),
        }
    }

    fn from_snippet(index: usize, snippet: &Snippet) -> Self {
        Self {
            editing_index: Some(index),
            name: snippet.name.clone(),
            command: snippet.command.clone(),
            auto_enter: snippet.auto_enter,
            error: String::new(),
        }
    }
}

#[derive(Default)]
struct KeyVaultState {
    open: bool,
    keys: Vec<SavedKey>,
    loaded: bool,
    paste_name: String,
    paste_content: String,
    message: String,
    is_error: bool,
}

#[derive(Default)]
struct CommandPaletteState {
    open: bool,
    query: String,
    selected: usize,
    focus_input: bool,
}

#[derive(Clone)]
enum PaletteAction {
    OpenProfile(usize),
    RunSnippet(usize),
    NewLocal,
    Split(SplitDir),
    ToggleBroadcast,
    ToggleAutoRecord,
    ToggleLogHighlight,
    ExportTranscript,
    ToggleSftp,
    SwitchTheme(&'static str),
    ToggleLanguage,
    OpenKeyVault,
    OpenSettings,
}

struct PaletteItem {
    title: String,
    subtitle: String,
    keywords: String,
    action: PaletteAction,
}

struct OpenEditorTab {
    owner_tab_id: u64,
    session: EditorSession,
}

pub struct App {
    profiles: Vec<Profile>,
    snippets: Vec<Snippet>,
    transcripts: Vec<TranscriptEntry>,
    transcripts_loaded: bool,
    tabs: Vec<Tab>,
    active: usize,
    sidebar_tab: SidebarTab,
    profile_filter: String,
    snippet_filter: String,
    transcript_filter: String,
    io_dialog_open: bool,
    io_path: String,
    export_form: Option<TranscriptExportForm>,
    preview_transcript: Option<TranscriptPreview>,
    pending_host_key: Option<HostKeyPrompt>,
    key_vault: KeyVaultState,
    open_editors: Vec<OpenEditorTab>,
    active_editor: usize,
    editor_window_open: bool,
    /// `(tab_id, remote_path)` of editors that should be closed once their pending save
    /// succeeds. Keyed by path rather than positional index so removing other tabs never
    /// invalidates the marker; scoped by tab because two SSH tabs can show the same path
    /// on different hosts.
    close_after_save: std::collections::HashSet<(u64, String)>,
    syntax_cache: SyntaxCache,
    command_palette: CommandPaletteState,
    settings: Settings,
    settings_open: bool,
    available_fonts: Vec<String>,
    fonts_loaded: bool,
    font_filter: String,
    shell_draft: String,
    transcript_dir_draft: String,
    renaming_tab: Option<(u64, String, bool)>,
    editing: Option<ProfileForm>,
    editing_snippet: Option<SnippetForm>,
    status: String,
    clipboard: Option<arboard::Clipboard>,
    ssh_tx: Sender<SshConnectMsg>,
    ssh_rx: Receiver<SshConnectMsg>,
    host_key_tx: Sender<HostKeyPrompt>,
    host_key_rx: Receiver<HostKeyPrompt>,
    sftp_tx: Sender<sftp::SftpMsg>,
    sftp_rx: Receiver<sftp::SftpMsg>,
    monitor_enabled: bool,
    monitor_tx: Sender<MonitorMsg>,
    monitor_rx: Receiver<MonitorMsg>,
    next_tab_id: u64,
    next_pane_id: u64,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, BoxError> {
        let settings = settings::load_settings();
        fonts::install(
            &cc.egui_ctx,
            settings.mono_font.as_deref(),
            settings.cjk_font.as_deref(),
        );
        let active_theme = theme::by_id(&settings.theme_id);
        UiPalette::from_theme(active_theme).apply(&cc.egui_ctx);
        cc.egui_ctx
            .options_mut(|options| options.zoom_with_keyboard = false);

        let (ssh_tx, ssh_rx) = mpsc::channel();
        let (host_key_tx, host_key_rx) = mpsc::channel();
        let (sftp_tx, sftp_rx) = mpsc::channel();
        let (monitor_tx, monitor_rx) = mpsc::channel();
        let profiles = profiles::load_profiles();
        let snippets = snippets::load_snippets();
        let shell_draft = settings.default_shell.clone().unwrap_or_default();
        let transcript_dir_draft = settings.transcript_dir.clone().unwrap_or_default();
        let io_path = profiles::default_export_path()
            .to_string_lossy()
            .into_owned();

        let mut app = Self {
            profiles,
            snippets,
            transcripts: Vec::new(),
            transcripts_loaded: false,
            tabs: Vec::new(),
            active: 0,
            sidebar_tab: SidebarTab::Sessions,
            profile_filter: String::new(),
            snippet_filter: String::new(),
            transcript_filter: String::new(),
            io_dialog_open: false,
            io_path,
            export_form: None,
            preview_transcript: None,
            pending_host_key: None,
            key_vault: KeyVaultState::default(),
            open_editors: Vec::new(),
            active_editor: 0,
            editor_window_open: false,
            close_after_save: std::collections::HashSet::new(),
            syntax_cache: SyntaxCache::new(),
            command_palette: CommandPaletteState::default(),
            settings,
            settings_open: false,
            available_fonts: Vec::new(),
            fonts_loaded: false,
            font_filter: String::new(),
            shell_draft,
            transcript_dir_draft,
            renaming_tab: None,
            editing: None,
            editing_snippet: None,
            status: String::new(),
            clipboard: None,
            ssh_tx,
            ssh_rx,
            host_key_tx,
            host_key_rx,
            sftp_tx,
            sftp_rx,
            monitor_enabled: true,
            monitor_tx,
            monitor_rx,
            next_tab_id: 1,
            next_pane_id: 1,
        };

        let first = app
            .profiles
            .first()
            .cloned()
            .unwrap_or_else(|| profiles::default_profiles().into_iter().next().unwrap());
        app.open_profile(&cc.egui_ctx, &first);
        Ok(app)
    }

    fn current_theme(&self) -> &'static Theme {
        theme::by_id(&self.settings.theme_id)
    }

    fn current_palette(&self) -> UiPalette {
        UiPalette::from_theme(self.current_theme())
    }

    fn apply_visuals(&self, ctx: &egui::Context) {
        self.current_palette().apply(ctx);
    }

    fn persist_settings(&mut self) {
        self.settings.sanitize();
        if let Err(err) = settings::save_settings(&self.settings) {
            self.status = err;
        }
    }

    fn open_settings(&mut self) {
        self.settings_open = true;
        self.shell_draft = self.settings.default_shell.clone().unwrap_or_default();
        self.transcript_dir_draft = self.settings.transcript_dir.clone().unwrap_or_default();
        if !self.fonts_loaded {
            self.available_fonts = fonts::available_families();
            self.fonts_loaded = true;
        }
    }

    fn refresh_transcripts(&mut self) {
        let dir = transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());
        self.transcripts = transcript::list_transcripts(&dir);
        self.transcripts_loaded = true;
    }

    fn open_export_transcript(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            self.status = "当前没有可导出的终端窗格".to_owned();
            return;
        };
        let Some(view) = tab.active_terminal_ref() else {
            self.status = "当前窗格尚未连接到终端".to_owned();
            return;
        };
        let lines = match view.session.term.lock() {
            Ok(term) => transcript::extract_lines(&term),
            Err(_) => {
                self.status = "无法读取终端缓冲区".to_owned();
                return;
            }
        };
        let dir = transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());
        let source = if view.session.ssh_handle().is_some() {
            format!("SSH · {}", tab.title)
        } else {
            format!("本地 · {}", tab.title)
        };
        self.export_form = Some(TranscriptExportForm {
            title: tab.title.clone(),
            source,
            dir: dir.to_string_lossy().into_owned(),
            format: TranscriptFormat::Markdown,
            lines,
            error: String::new(),
        });
    }

    fn open_default_local(&mut self, ctx: &egui::Context) {
        let profile = Profile {
            name: "本地终端".to_owned(),
            group: None,
            kind: SessionKind::Local {
                shell: self.settings.default_shell.clone(),
            },
        };
        self.open_profile(ctx, &profile);
    }

    fn apply_default_font_size_to_all_panes(&mut self) {
        let size = self.settings.font_size;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                if let PaneState::Terminal(view) = &mut pane.state {
                    view.font_size = size;
                }
            }
        }
    }

    fn alloc_pane_id(&mut self) -> u64 {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        id
    }

    fn open_profile(&mut self, ctx: &egui::Context, profile: &Profile) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let pane_id = self.alloc_pane_id();
        let default_font_size = self.settings.font_size;
        let auto_record = self.settings.auto_record;

        match &profile.kind {
            SessionKind::Local { shell } => {
                let state = match Session::spawn_local(ctx, 80, 24, self.settings.scrollback_lines, shell.as_deref()) {
                    Ok(session) => PaneState::Terminal(Box::new(TerminalView::new(
                        session,
                        pane_id,
                        default_font_size,
                        auto_record,
                    ))),
                    Err(error) => PaneState::Failed {
                        error: format!("启动本地终端失败: {error}"),
                    },
                };
                self.tabs.push(Tab::single(
                    id,
                    profile.name.clone(),
                    pane_id,
                    profile.clone(),
                    state,
                ));
                self.active = self.tabs.len() - 1;
            }
            SessionKind::Ssh {
                host,
                port,
                username,
                auth,
                keepalive_secs,
                local_forwards,
                jump_hosts,
            } => {
                let secret = profiles::load_secret(&profile.name);
                if matches!(auth, AuthKind::Password) && secret.is_none() {
                    let state = PaneState::Failed {
                        error: "这个会话还没有保存密码，请先在左侧“会话”中编辑它并填写密码。".to_owned(),
                    };
                    self.tabs.push(Tab::single(
                        id,
                        profile.name.clone(),
                        pane_id,
                        profile.clone(),
                        state,
                    ));
                    self.active = self.tabs.len() - 1;
                    return;
                }
                let state = PaneState::Connecting {
                    detail: format!("{username}@{host}:{port}"),
                };
                self.tabs.push(Tab::single(
                    id,
                    profile.name.clone(),
                    pane_id,
                    profile.clone(),
                    state,
                ));
                self.active = self.tabs.len() - 1;

                let ctx2 = ctx.clone();
                let tx = self.ssh_tx.clone();
                let hk_tx = self.host_key_tx.clone();
                let host = host.clone();
                let port = *port;
                let username = username.clone();
                let auth = auth.clone();
                let keepalive_secs = *keepalive_secs;
                let local_forwards = local_forwards.clone();
                let jump_hosts = jump_hosts.clone();
                let scrollback_lines = self.settings.scrollback_lines;
                crate::session::runtime().spawn(async move {
                    let result = Session::spawn_ssh(
                        ctx2.clone(),
                        80,
                        24,
                        scrollback_lines,
                        &host,
                        port,
                        &username,
                        auth,
                        secret,
                        keepalive_secs,
                        local_forwards,
                        jump_hosts,
                        hk_tx,
                    )
                    .await;
                    let _ = tx.send(SshConnectMsg {
                        tab_id: id,
                        pane_id,
                        result,
                    });
                    ctx2.request_repaint();
                });
            }
        }
    }

    fn reconnect_pane(&mut self, ctx: &egui::Context, tab_idx: usize, pane_id: u64) {
        let Some((tab_id, profile)) = self.tabs.get(tab_idx).and_then(|tab| {
            tab.panes
                .iter()
                .find(|p| p.id == pane_id)
                .map(|p| (tab.id, p.profile.clone()))
        }) else {
            return;
        };
        let default_font_size = self.settings.font_size;
        let auto_record = self.settings.auto_record;
        let transcript_dir =
            transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());

        // Flush existing auto-record before replacing the session.
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            let title = tab.title.clone();
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id)
                && let PaneState::Terminal(view) = &mut pane.state
            {
                let _ = view.maybe_flush_auto_record(&transcript_dir, &title, true);
            }
        }

        match &profile.kind {
            SessionKind::Local { shell } => {
                let state = match Session::spawn_local(ctx, 80, 24, self.settings.scrollback_lines, shell.as_deref()) {
                    Ok(session) => PaneState::Terminal(Box::new(TerminalView::new(
                        session,
                        pane_id,
                        default_font_size,
                        auto_record,
                    ))),
                    Err(error) => PaneState::Failed {
                        error: format!("启动本地终端失败: {error}"),
                    },
                };
                if let Some(tab) = self.tabs.get_mut(tab_idx)
                    && let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id)
                {
                    pane.state = state;
                    tab.focus_active();
                }
                self.status = self.lang().tr("已重启本地终端", "Local terminal restarted").to_owned();
            }
            SessionKind::Ssh {
                host,
                port,
                username,
                auth,
                keepalive_secs,
                local_forwards,
                jump_hosts,
            } => {
                let secret = profiles::load_secret(&profile.name);
                if matches!(auth, AuthKind::Password) && secret.is_none() {
                    if let Some(tab) = self.tabs.get_mut(tab_idx)
                        && let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id)
                    {
                        pane.state = PaneState::Failed {
                            error: "这个会话还没有保存密码，请先在左侧“会话”中编辑它并填写密码。".to_owned(),
                        };
                    }
                    return;
                }
                if let Some(tab) = self.tabs.get_mut(tab_idx) {
                    tab.sftp = None;
                    tab.monitor = None;
                    if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id) {
                        pane.state = PaneState::Connecting {
                            detail: format!("{username}@{host}:{port}"),
                        };
                    }
                }
                self.status = format!(
                    "{} {username}@{host}:{port}…",
                    self.lang().tr("正在重连", "Reconnecting to")
                );

                let ctx2 = ctx.clone();
                let tx = self.ssh_tx.clone();
                let hk_tx = self.host_key_tx.clone();
                let host = host.clone();
                let port = *port;
                let username = username.clone();
                let auth = auth.clone();
                let keepalive_secs = *keepalive_secs;
                let local_forwards = local_forwards.clone();
                let jump_hosts = jump_hosts.clone();
                let scrollback_lines = self.settings.scrollback_lines;
                crate::session::runtime().spawn(async move {
                    let result = Session::spawn_ssh(
                        ctx2.clone(),
                        80,
                        24,
                        scrollback_lines,
                        &host,
                        port,
                        &username,
                        auth,
                        secret,
                        keepalive_secs,
                        local_forwards,
                        jump_hosts,
                        hk_tx,
                    )
                    .await;
                    let _ = tx.send(SshConnectMsg {
                        tab_id,
                        pane_id,
                        result,
                    });
                    ctx2.request_repaint();
                });
            }
        }
    }

    fn split_pane(&mut self, ctx: &egui::Context, tab_idx: usize, target_pane: u64, dir: SplitDir) {
        let new_pane_id = self.alloc_pane_id();
        let split_id = self.alloc_pane_id();
        let shell = self.settings.default_shell.clone();
        let default_font_size = self.settings.font_size;
        let auto_record = self.settings.auto_record;
        let local_profile = Profile {
            name: "本地终端".to_owned(),
            group: None,
            kind: SessionKind::Local {
                shell: shell.clone(),
            },
        };
        let state = match Session::spawn_local(ctx, 80, 24, self.settings.scrollback_lines, shell.as_deref()) {
            Ok(session) => PaneState::Terminal(Box::new(TerminalView::new(
                session,
                new_pane_id,
                default_font_size,
                auto_record,
            ))),
            Err(error) => PaneState::Failed {
                error: format!("启动本地终端失败: {error}"),
            },
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx)
            && tab.layout.split_leaf(target_pane, new_pane_id, split_id, dir) {
                tab.panes.push(Pane {
                    id: new_pane_id,
                    profile: local_profile,
                    state,
                    broadcast_enabled: true,
                    auto_reconnect: AutoReconnect::default(),
                });
                tab.active_pane = new_pane_id;
                tab.focus_active();
            }
    }

    fn split_active_pane(&mut self, ctx: &egui::Context, dir: SplitDir) {
        let active = self.active;
        let Some(target_pane) = self.tabs.get(active).map(|tab| tab.active_pane) else {
            return;
        };
        self.split_pane(ctx, active, target_pane, dir);
    }

    fn close_pane(&mut self, tab_idx: usize, pane_id: u64) {
        let transcript_dir =
            transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());
        let remove_whole_tab = if let Some(tab) = self.tabs.get_mut(tab_idx) {
            let title = tab.title.clone();
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id)
                && let PaneState::Terminal(view) = &mut pane.state
            {
                let _ = view.maybe_flush_auto_record(&transcript_dir, &title, true);
            }
            tab.panes.retain(|p| p.id != pane_id);
            if tab.panes.len() <= 1 {
                tab.broadcast_input = false;
            }
            let old_layout = std::mem::replace(&mut tab.layout, PaneNode::Leaf(0));
            match old_layout.remove_leaf(pane_id) {
                Some(new_layout) => {
                    tab.layout = new_layout;
                    if tab.active_pane == pane_id {
                        tab.active_pane = tab.layout.first_leaf();
                    }
                    tab.focus_active();
                    false
                }
                None => true,
            }
        } else {
            false
        };
        if remove_whole_tab {
            self.close_tab(tab_idx);
        }
    }

    fn switch_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.focus_active();
            }
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        if self.tabs.len() <= 1 {
            return;
        }
        let len = self.tabs.len() as isize;
        let next = (self.active as isize + delta).rem_euclid(len) as usize;
        self.switch_tab(next);
    }

    /// Drive automatic reconnection for dropped SSH sessions: short exponential backoff, capped
    /// attempts, and never for clean shell exits (`exit`) or during the first failed connect.
    fn tick_auto_reconnect(&mut self, ctx: &egui::Context) {
        let global_on = self.settings.ssh_auto_reconnect;
        let now = Instant::now();
        let mut to_reconnect: Vec<(usize, u64)> = Vec::new();
        for (tab_idx, tab) in self.tabs.iter_mut().enumerate() {
            for pane in tab.panes.iter_mut() {
                let ar = &mut pane.auto_reconnect;
                if !pane.profile.is_ssh() || !global_on || ar.cancelled {
                    ar.next_at = None;
                    if let PaneState::Terminal(view) = &mut pane.state {
                        view.reconnect_note = None;
                    }
                    continue;
                }
                match &mut pane.state {
                    PaneState::Terminal(view) => {
                        let exited = view.session.exited.load(Ordering::SeqCst);
                        if !exited {
                            ar.next_at = None;
                            view.reconnect_note = None;
                            continue;
                        }
                        let clean_exit = view.session.exited_cleanly.load(Ordering::SeqCst);
                        if clean_exit || !ar.had_connection {
                            ar.next_at = None;
                            view.reconnect_note = None;
                            continue;
                        }
                        if ar.attempts >= MAX_AUTO_RECONNECT_ATTEMPTS {
                            ar.next_at = None;
                            view.reconnect_note = Some(format!(
                                "自动重连已达上限（{MAX_AUTO_RECONNECT_ATTEMPTS} 次），请手动重连"
                            ));
                            continue;
                        }
                        let at = match ar.next_at {
                            Some(at) => at,
                            None => {
                                ar.attempts += 1;
                                let at = now + auto_reconnect_delay(ar.attempts - 1);
                                ar.next_at = Some(at);
                                at
                            }
                        };
                        if now >= at {
                            ar.next_at = None;
                            view.reconnect_note = Some("正在自动重连…".to_owned());
                            to_reconnect.push((tab_idx, pane.id));
                        } else {
                            let remain = at.saturating_duration_since(now).as_secs().max(1);
                            view.reconnect_note = Some(format!(
                                "{remain} 秒后自动重连（第 {}/{} 次）",
                                ar.attempts, MAX_AUTO_RECONNECT_ATTEMPTS
                            ));
                            ctx.request_repaint_after(Duration::from_millis(500));
                        }
                    }
                    PaneState::Failed { .. } => {
                        if !ar.had_connection {
                            ar.next_at = None;
                            continue;
                        }
                        if ar.attempts >= MAX_AUTO_RECONNECT_ATTEMPTS {
                            ar.next_at = None;
                            continue;
                        }
                        match ar.next_at {
                            Some(at) if now >= at => {
                                ar.next_at = None;
                                to_reconnect.push((tab_idx, pane.id));
                            }
                            Some(_) => {
                                ctx.request_repaint_after(Duration::from_millis(500));
                            }
                            None => {
                                ar.attempts += 1;
                                ar.next_at = Some(now + auto_reconnect_delay(ar.attempts - 1));
                                ctx.request_repaint_after(Duration::from_millis(500));
                            }
                        }
                    }
                    PaneState::Connecting { .. } => {}
                }
            }
        }
        for (tab_idx, pane_id) in to_reconnect {
            self.reconnect_pane(ctx, tab_idx, pane_id);
        }
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        let default_font_size = self.settings.font_size;
        let auto_record = self.settings.auto_record;
        let reconnect_prefix = self.lang().tr("正在重连", "Reconnecting to");
        while let Ok(message) = self.ssh_rx.try_recv() {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == message.tab_id)
                && let Some(pane) = tab.panes.iter_mut().find(|p| p.id == message.pane_id) {
                    match message.result {
                        Ok(session) => {
                            clear_reconnect_status(&mut self.status, reconnect_prefix);
                            if !session.forward_notes.is_empty() {
                                self.status = session.forward_notes.join(" | ");
                            }
                            if self.monitor_enabled && tab.monitor.is_none()
                                && let Some(handle) = session.ssh_handle() {
                                    tab.monitor = Some(TabMonitor::start(
                                        handle,
                                        tab.id,
                                        self.monitor_tx.clone(),
                                        ctx.clone(),
                                    ));
                                }
                            pane.auto_reconnect.attempts = 0;
                            pane.auto_reconnect.next_at = None;
                            pane.auto_reconnect.cancelled = false;
                            if session.ssh_handle().is_some() {
                                pane.auto_reconnect.had_connection = true;
                            }
                            let view = TerminalView::new(
                                session,
                                pane.id,
                                default_font_size,
                                auto_record,
                            );
                            pane.state = PaneState::Terminal(Box::new(view));
                        }
                        Err(error) => {
                            clear_reconnect_status(&mut self.status, reconnect_prefix);
                            pane.state = PaneState::Failed { error };
                        }
                    }
                }
        }
        if self.pending_host_key.is_none()
            && let Ok(prompt) = self.host_key_rx.try_recv() {
                self.pending_host_key = Some(prompt);
            }
        while let Ok(message) = self.sftp_rx.try_recv() {
            match &message.event {
                sftp::SftpEvent::FileContent { path, result, append } => {
                    if let Some(open) = self
                        .open_editors
                        .iter_mut()
                        .find(|o| o.owner_tab_id == message.tab_id && o.session.remote_path == *path)
                    {
                        match result {
                            Ok(chunk) => {
                                if *append {
                                    open.session.apply_loaded_more(
                                        chunk.text.clone(),
                                        chunk.next_offset,
                                        chunk.truncated,
                                        chunk.total_size,
                                    );
                                } else {
                                    open.session.apply_loaded(
                                        chunk.text.clone(),
                                        chunk.next_offset,
                                        chunk.truncated,
                                        chunk.total_size,
                                        chunk.mtime,
                                    );
                                }
                                if let Some(panel) = self.tabs.iter_mut()
                                    .find(|t| t.id == message.tab_id)
                                    .and_then(|t| t.sftp.as_mut()) {
                                    panel.status = format!("已打开 {}", open.session.file_name());
                                }
                            }
                            Err(err) => {
                                open.session.loading = false;
                                open.session.loading_more = false;
                                open.session.error = err.clone();
                            }
                        }
                    }
                }
                sftp::SftpEvent::FileSaved { path, outcome } => {
                    let mut saved_idx: Option<usize> = None;
                    let saved_ok = matches!(outcome, SaveOutcome::Saved { .. });
                    let conflicted = matches!(outcome, SaveOutcome::Conflict { .. });
                    let key = (message.tab_id, path.clone());
                    for (i, open) in self.open_editors.iter_mut().enumerate() {
                        if open.owner_tab_id == message.tab_id && open.session.remote_path == *path {
                            open.session.apply_saved(outcome.clone());
                            saved_idx = Some(i);
                        }
                    }
                    if let Some(idx) = saved_idx {
                        if conflicted {
                            self.close_after_save.remove(&key);
                        }
                        let close_after = self.close_after_save.remove(&key);
                        if close_after && saved_ok {
                            self.open_editors.remove(idx);
                            if self.open_editors.is_empty() {
                                self.editor_window_open = false;
                                self.active_editor = 0;
                            } else if self.active_editor >= self.open_editors.len() {
                                self.active_editor = self.open_editors.len() - 1;
                            }
                        }
                        // Keep the SFTP panel listing in sync (size/mtime changed after save).
                        if saved_ok
                            && let Some(panel) = self
                                .tabs
                                .iter_mut()
                                .find(|t| t.id == message.tab_id)
                                .and_then(|t| t.sftp.as_mut())
                        {
                            panel.refresh_pending = true;
                        }
                    }
                }
                _ => {}
            }
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == message.tab_id)
                && let Some(panel) = tab.sftp.as_mut() {
                    panel.handle_event(message.event);
                }
        }
        while let Ok(message) = self.monitor_rx.try_recv() {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == message.tab_id)
                && let Some(mon) = tab.monitor.as_mut() {
                    mon.history.push(&message.stats);
                    mon.stats = Some(message.stats);
                }
        }
    }

    fn show_tabs_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &UiPalette) {
        let mut switch_to: Option<usize> = None;
        let mut close: Option<usize> = None;
        let mut close_others: Option<usize> = None;
        let mut start_rename: Option<(u64, String)> = None;
        let mut commit_rename: Option<(u64, String)> = None;
        let mut cancel_rename = false;
        let mut split_tab: Option<(usize, SplitDir)> = None;
        let mut new_local = false;
        let mut toggle_sftp = false;
        let active = self.active;
        let has_active_tab = self.tabs.get(active).is_some();
        let can_sftp = self
            .tabs
            .get(active)
            .is_some_and(|tab| tab.ssh_handle().is_some());
        let sftp_open = self
            .tabs
            .get(active)
            .and_then(|tab| tab.sftp.as_ref())
            .map(|panel| panel.open)
            .unwrap_or(false);
        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

        // Partition the titlebar into 3 non-overlapping explicit zones so adding many tabs
        // can NEVER push window controls off-screen or break drag hit-testing.
        let full = ui.max_rect();
        let is_macos = cfg!(target_os = "macos");
        let traffic_lights_pad = if is_macos { 74.0 } else { 0.0 };
        let left_w = 40.0;
        let right_w = if is_macos { 96.0 } else { 204.0 };
        let left_rect = Rect::from_min_max(
            Pos2::new(full.min.x + traffic_lights_pad, full.min.y),
            Pos2::new((full.min.x + traffic_lights_pad + left_w).min(full.max.x), full.max.y),
        );
        let right_rect = Rect::from_min_max(
            Pos2::new((full.max.x - right_w).max(left_rect.max.x), full.min.y),
            full.max,
        );
        let mid_rect = Rect::from_min_max(
            Pos2::new(left_rect.max.x + 2.0, full.min.y),
            Pos2::new((right_rect.min.x - 4.0).max(left_rect.max.x + 2.0), full.max.y),
        );

        // 1) Left brand icon (toggle sidebar)
        let brand_resp = ui.interact(
            left_rect,
            egui::Id::unique("titlebar_brand_btn"),
            Sense::click(),
        );
        if brand_resp.hovered() {
            ui.painter().rect_filled(
                left_rect.shrink2(vec2(4.0, 4.0)),
                CornerRadius::same(6),
                palette.hover_bg,
            );
        }
        ui_style::paint_icon(
            ui.painter(),
            Rect::from_center_size(left_rect.center(), vec2(16.0, 16.0)),
            Icon::Terminal,
            palette.accent,
        );
        if brand_resp
            .on_hover_text("展开 / 收起侧边栏")
            .clicked()
        {
            self.settings.sidebar_open = !self.settings.sidebar_open;
            self.persist_settings();
        }

        // 2) Middle zone: horizontally scrollable tabs + '+' button + blank drag area
        let mut mid_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(mid_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        mid_ui.set_clip_rect(mid_rect);
        mid_ui.spacing_mut().item_spacing.x = 3.0;

        let plus_reserve = 34.0;
        let tabs_max_w = (mid_rect.width() - plus_reserve).max(40.0);

        let mut tabs_end_x = mid_rect.min.x;
        egui::ScrollArea::horizontal()
            .id_salt("tabs_scroll_area")
            .max_width(tabs_max_w)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(&mut mid_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (index, tab) in self.tabs.iter().enumerate() {
                        let is_active = index == active;
                        let is_renaming = self
                            .renaming_tab
                            .as_ref()
                            .is_some_and(|(id, _, _)| *id == tab.id);

                        let (tab_icon, icon_color) = match tab.active_pane_ref().map(|p| &p.state) {
                            Some(PaneState::Connecting { .. }) => (Icon::Server, palette.warning),
                            Some(PaneState::Failed { .. }) => (Icon::Server, palette.danger),
                            Some(PaneState::Terminal(view)) if view.session.ssh_handle().is_some() => (
                                Icon::Server,
                                if is_active {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                },
                            ),
                            _ => (
                                Icon::Terminal,
                                if is_active {
                                    palette.success
                                } else {
                                    palette.text_muted
                                },
                            ),
                        };

                        if is_renaming {
                            if let Some((ren_id, draft, focus_needed)) = self.renaming_tab.as_mut()
                            {
                                let edit = ui.add(
                                    TextEdit::singleline(draft)
                                        .desired_width(120.0)
                                        .margin(egui::Margin::symmetric(6, 3)),
                                );
                                if *focus_needed {
                                    edit.request_focus();
                                    *focus_needed = false;
                                }
                                let focused_or_lost = edit.has_focus() || edit.lost_focus();
                                let enter =
                                    focused_or_lost && ui.input(|i| i.key_pressed(Key::Enter));
                                let esc =
                                    focused_or_lost && ui.input(|i| i.key_pressed(Key::Escape));
                                if esc {
                                    cancel_rename = true;
                                } else if enter || edit.lost_focus() {
                                    commit_rename = Some((*ren_id, draft.clone()));
                                }
                            }
                            continue;
                        }

                        let pane_count = tab.layout.leaf_count();
                        let title_display = if pane_count > 1 {
                            format!("{} ({pane_count})", tab.title)
                        } else {
                            tab.title.clone()
                        };

                        let galley = ui.painter().layout_no_wrap(
                            title_display,
                            FontId::proportional(12.0),
                            if is_active {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            },
                        );
                        let tab_w = (galley.size().x + 54.0).clamp(96.0, 210.0);
                        let tab_h = 30.0;
                        let (tab_rect, _) =
                            ui.allocate_exact_size(vec2(tab_w, tab_h), Sense::hover());

                        let close_rect = Rect::from_center_size(
                            Pos2::new(tab_rect.max.x - 14.0, tab_rect.center().y),
                            vec2(16.0, 16.0),
                        );
                        let click_rect = Rect::from_min_max(
                            tab_rect.min,
                            Pos2::new(close_rect.min.x - 2.0, tab_rect.max.y),
                        );

                        let tab_resp = ui
                            .interact(
                                click_rect,
                                egui::Id::unique(("tab_item", tab.id)),
                                Sense::click(),
                            )
                            .on_hover_text("双击重命名 · 右键更多 · 中键关闭");
                        let close_resp = ui.interact(
                            close_rect,
                            egui::Id::unique(("tab_close", tab.id)),
                            Sense::click(),
                        );

                        let tab_hovered = tab_resp.hovered() || close_resp.hovered();
                        let tab_fill = if is_active {
                            palette.canvas_bg
                        } else if tab_hovered {
                            palette.hover_bg
                        } else {
                            Color32::TRANSPARENT
                        };
                        let corner = CornerRadius {
                            nw: 7,
                            ne: 7,
                            sw: if is_active { 0 } else { 7 },
                            se: if is_active { 0 } else { 7 },
                        };
                        if tab_fill != Color32::TRANSPARENT {
                            ui.painter().rect_filled(tab_rect, corner, tab_fill);
                        }
                        if is_active {
                            ui.painter().rect_stroke(
                                tab_rect,
                                corner,
                                Stroke::new(1.0, palette.border_subtle),
                                egui::StrokeKind::Inside,
                            );
                            let top_bar = Rect::from_min_max(
                                Pos2::new(tab_rect.min.x + 8.0, tab_rect.min.y),
                                Pos2::new(tab_rect.max.x - 8.0, tab_rect.min.y + 2.0),
                            );
                            ui.painter().rect_filled(
                                top_bar,
                                CornerRadius::same(1),
                                palette.accent,
                            );
                        }

                        // Icon
                        let icon_rect = Rect::from_center_size(
                            Pos2::new(tab_rect.min.x + 15.0, tab_rect.center().y),
                            vec2(13.0, 13.0),
                        );
                        ui_style::paint_icon(ui.painter(), icon_rect, tab_icon, icon_color);

                        // Clipped title text
                        let text_clip = Rect::from_min_max(
                            Pos2::new(tab_rect.min.x + 26.0, tab_rect.min.y),
                            Pos2::new(close_rect.min.x - 4.0, tab_rect.max.y),
                        );
                        let text_pos = Pos2::new(
                            text_clip.min.x,
                            tab_rect.center().y - galley.size().y * 0.5,
                        );
                        ui.painter().with_clip_rect(text_clip).galley(
                            text_pos,
                            galley,
                            palette.text_primary,
                        );

                        // Close '×' button (always visible on active tab or when hovered)
                        if is_active || tab_hovered {
                            if close_resp.hovered() {
                                ui.painter().rect_filled(
                                    close_rect,
                                    CornerRadius::same(4),
                                    palette.active_bg,
                                );
                            }
                            let close_color = if close_resp.hovered() {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            };
                            ui_style::paint_icon(
                                ui.painter(),
                                Rect::from_center_size(close_rect.center(), vec2(8.5, 8.5)),
                                Icon::Close,
                                close_color,
                            );
                        }

                        if close_resp.clicked() || tab_resp.middle_clicked() {
                            close = Some(index);
                        } else if tab_resp.double_clicked() {
                            start_rename = Some((tab.id, tab.title.clone()));
                        } else if tab_resp.clicked() && !is_active {
                            switch_to = Some(index);
                        }

                        tab_resp.context_menu(|ui| {
                            if ui.button("重命名").clicked() {
                                start_rename = Some((tab.id, tab.title.clone()));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("向右分屏 (Ctrl+Shift+D)").clicked() {
                                split_tab = Some((index, SplitDir::Horizontal));
                                ui.close();
                            }
                            if ui.button("向下分屏 (Ctrl+Shift+E)").clicked() {
                                split_tab = Some((index, SplitDir::Vertical));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("关闭标签页").clicked() {
                                close = Some(index);
                                ui.close();
                            }
                            if ui
                                .add_enabled(
                                    self.tabs.len() > 1,
                                    egui::Button::new("关闭其他标签页"),
                                )
                                .clicked()
                            {
                                close_others = Some(index);
                                ui.close();
                            }
                        });
                    }
                    tabs_end_x = ui.min_rect().max.x;
                });
            });

        // '+' new local terminal button right after tabs
        let plus_resp = ui_style::icon_button(
            &mut mid_ui,
            palette,
            Icon::Plus,
            26.0,
            false,
            false,
            "新建本地终端 (Ctrl+Shift+T)",
        );
        if plus_resp.clicked() {
            new_local = true;
        }
        let drag_start_x = plus_resp.rect.max.x.max(tabs_end_x) + 6.0;
        let drag_rect = Rect::from_min_max(
            Pos2::new(drag_start_x, full.min.y + 4.0),
            Pos2::new(mid_rect.max.x, full.max.y),
        );
        if drag_rect.width() > 10.0 {
            let drag_resp = mid_ui.interact(
                drag_rect,
                egui::Id::unique("titlebar_drag_area"),
                Sense::click_and_drag(),
            );
            if drag_resp.double_clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
            } else if drag_resp.drag_started_by(PointerButton::Primary) {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }

        // 3) Right fixed zone: split icons + SFTP + (non-macOS window controls)
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(Layout::right_to_left(Align::Center)),
        );
        right_ui.spacing_mut().item_spacing.x = 2.0;

        if !is_macos {
            if ui_style::icon_button(&mut right_ui, palette, Icon::Close, 30.0, false, true, "关闭")
                .clicked()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if ui_style::icon_button(
                &mut right_ui,
                palette,
                if is_maximized {
                    Icon::Restore
                } else {
                    Icon::Maximize
                },
                30.0,
                false,
                false,
                if is_maximized { "还原" } else { "最大化" },
            )
            .clicked()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
            }
            if ui_style::icon_button(
                &mut right_ui,
                palette,
                Icon::Minimize,
                30.0,
                false,
                false,
                "最小化",
            )
            .clicked()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }

            right_ui.add_space(4.0);
            ui_style::toolbar_divider(&mut right_ui, palette);
            right_ui.add_space(4.0);
        }

        right_ui.add_enabled_ui(can_sftp, |ui| {
            if ui_style::icon_button(
                ui,
                palette,
                Icon::Folder,
                26.0,
                sftp_open,
                false,
                "SFTP 文件面板（仅 SSH 会话可用）",
            )
            .clicked()
            {
                toggle_sftp = true;
            }
        });
        right_ui.add_enabled_ui(has_active_tab, |ui| {
            if ui_style::icon_button(
                ui,
                palette,
                Icon::SplitV,
                26.0,
                false,
                false,
                "向下分屏 (Ctrl+Shift+E)",
            )
            .clicked()
            {
                split_tab = Some((active, SplitDir::Vertical));
            }
            if ui_style::icon_button(
                ui,
                palette,
                Icon::SplitH,
                26.0,
                false,
                false,
                "向右分屏 (Ctrl+Shift+D)",
            )
            .clicked()
            {
                split_tab = Some((active, SplitDir::Horizontal));
            }
        });

        if new_local {
            self.open_default_local(ctx);
        }
        if cancel_rename {
            self.renaming_tab = None;
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_active();
            }
        }
        if let Some((tab_id, new_title)) = commit_rename {
            let trimmed = new_title.trim();
            if !trimmed.is_empty()
                && let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.title = trimmed.to_owned();
                }
            self.renaming_tab = None;
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_active();
            }
        }
        if let Some((tab_id, current_title)) = start_rename {
            self.renaming_tab = Some((tab_id, current_title, true));
        }
        if let Some(index) = switch_to {
            self.switch_tab(index);
        }
        if let Some((tab_idx, dir)) = split_tab {
            self.switch_tab(tab_idx);
            self.split_active_pane(ctx, dir);
        }
        if let Some(keep_idx) = close_others
            && keep_idx < self.tabs.len() {
                let keep_id = self.tabs[keep_idx].id;
                self.tabs.retain(|t| t.id == keep_id);
                self.active = 0;
                if let Some(tab) = self.tabs.get_mut(0) {
                    tab.focus_active();
                }
            }
        if let Some(index) = close {
            self.close_tab(index);
        }
        if toggle_sftp {
            self.toggle_sftp(ctx);
        }
    }

    fn lang(&self) -> Lang {
        Lang::from_code(&self.settings.language)
    }

    fn show_activity_bar(&mut self, ui: &mut egui::Ui, palette: &UiPalette) {
        let lang = self.lang();
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.add_space(4.0);

            let items = [
                (
                    SidebarTab::Sessions,
                    Icon::Server,
                    lang.tr("会话管理", "Sessions"),
                ),
                (
                    SidebarTab::Snippets,
                    Icon::Bolt,
                    lang.tr("命令片段", "Snippets"),
                ),
                (
                    SidebarTab::Transcripts,
                    Icon::History,
                    lang.tr("历史沉淀记录", "Session Transcripts"),
                ),
            ];
            for (kind, icon, tip) in items {
                let active = self.settings.sidebar_open && self.sidebar_tab == kind;
                if ui_style::activity_button(ui, palette, icon, active, tip).clicked() {
                    if active {
                        self.settings.sidebar_open = false;
                        self.persist_settings();
                    } else {
                        self.sidebar_tab = kind;
                        if !self.settings.sidebar_open {
                            self.settings.sidebar_open = true;
                            self.persist_settings();
                        }
                        if kind == SidebarTab::Transcripts && !self.transcripts_loaded {
                            self.refresh_transcripts();
                        }
                    }
                }
            }

            ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                ui.add_space(6.0);
                if ui_style::activity_button(
                    ui,
                    palette,
                    Icon::Settings,
                    self.settings_open,
                    lang.tr("设置 (Ctrl+,)", "Settings (Ctrl+,)"),
                )
                .clicked()
                {
                    if self.settings_open {
                        self.settings_open = false;
                    } else {
                        self.open_settings();
                    }
                }
            });
        });
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let transcript_dir =
            transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());
        let title = self.tabs[index].title.clone();
        for pane in &mut self.tabs[index].panes {
            if let PaneState::Terminal(view) = &mut pane.state {
                let _ = view.maybe_flush_auto_record(&transcript_dir, &title, true);
            }
        }
        let removed_id = self.tabs[index].id;
        if self
            .renaming_tab
            .as_ref()
            .is_some_and(|(id, _, _)| *id == removed_id)
        {
            self.renaming_tab = None;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active = 0;
            return;
        }
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.focus_active();
        }
    }

    fn toggle_sftp(&mut self, ctx: &egui::Context) {
        let tx = self.sftp_tx.clone();
        let active = self.active;
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        let Some(handle) = tab.ssh_handle() else {
            return;
        };
        match &mut tab.sftp {
            Some(panel) => {
                panel.open = !panel.open;
            }
            None => {
                tab.sftp = Some(SftpPanel::new());
                sftp::spawn_connect(handle, tab.id, tx, ctx.clone());
            }
        }
    }

    fn show_sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &UiPalette) {
        match self.sidebar_tab {
            SidebarTab::Sessions => self.show_sessions_sidebar(ui, ctx, palette),
            SidebarTab::Snippets => self.show_snippets_sidebar(ui, palette),
            SidebarTab::Transcripts => self.show_transcripts_sidebar(ui, ctx, palette),
        }
    }

    fn show_sessions_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        palette: &UiPalette,
    ) {
        enum Action {
            Connect(usize),
            Edit(usize),
            Delete(usize),
            NewLocal,
            NewSsh,
            OpenIo,
        }
        let mut action: Option<Action> = None;

        // Clean header with icon actions
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("会话")
                    .size(12.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui_style::icon_button(
                    ui,
                    palette,
                    Icon::ImportExport,
                    24.0,
                    false,
                    false,
                    "导入 / 导出连接配置 (~/.ssh/config)",
                )
                .clicked()
                {
                    action = Some(Action::OpenIo);
                }
                if ui_style::icon_button(
                    ui,
                    palette,
                    Icon::Terminal,
                    24.0,
                    false,
                    false,
                    "新建本地终端会话",
                )
                .clicked()
                {
                    action = Some(Action::NewLocal);
                }
                if ui_style::icon_button(
                    ui,
                    palette,
                    Icon::Plus,
                    24.0,
                    false,
                    false,
                    "新建 SSH 会话",
                )
                .clicked()
                {
                    action = Some(Action::NewSsh);
                }
            });
        });
        ui.add_space(4.0);

        // Search box with crisp search icon
        egui::Frame::NONE
            .fill(palette.input_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(7, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let (ic_r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui_style::paint_icon(ui.painter(), ic_r, Icon::Search, palette.text_muted);
                    let clear_w = if self.profile_filter.is_empty() {
                        0.0
                    } else {
                        18.0
                    };
                    ui.add(
                        TextEdit::singleline(&mut self.profile_filter)
                            .frame(egui::Frame::NONE)
                            .desired_width((ui.available_width() - clear_w).max(60.0))
                            .hint_text(
                                RichText::new("搜索主机或分组…")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            ),
                    );
                    if !self.profile_filter.is_empty()
                        && ui_style::icon_button(ui, palette, Icon::Close, 16.0, false, false, "清除")
                            .clicked()
                    {
                        self.profile_filter.clear();
                    }
                });
            });
        ui.add_space(6.0);

        let filter_lower = self.profile_filter.trim().to_lowercase();
        let mut groups: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (index, profile) in self.profiles.iter().enumerate() {
            if profile.matches_filter(&filter_lower) {
                groups
                    .entry(profile.group_label().to_owned())
                    .or_default()
                    .push(index);
            }
        }

        let show_group_headers = groups.len() > 1 || groups.keys().any(|k| k != "未分组");
        egui::ScrollArea::vertical()
            .id_salt("sessions_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if groups.is_empty() {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("没有匹配的会话")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    });
                    return;
                }
                for (group_name, indices) in &groups {
                    let render_items = |ui: &mut egui::Ui, action: &mut Option<Action>| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for &index in indices {
                            let profile = &self.profiles[index];
                            let row_id = ui.make_persistent_id(("session_row", index));
                            let row_width = ui.available_width();
                            let (row_rect, _) =
                                ui.allocate_exact_size(vec2(row_width, 40.0), Sense::hover());
                            let pointer_in_row = ui.rect_contains_pointer(row_rect);
                            if pointer_in_row {
                                ui.painter().rect_filled(
                                    row_rect,
                                    CornerRadius::same(6),
                                    palette.hover_bg,
                                );
                            }

                            // Click area (exclude right action icons when hovered)
                            let click_rect = if pointer_in_row {
                                Rect::from_min_max(
                                    row_rect.min,
                                    Pos2::new((row_rect.max.x - 72.0).max(row_rect.min.x), row_rect.max.y),
                                )
                            } else {
                                row_rect
                            };
                            let row_resp = ui.interact(click_rect, row_id, Sense::click());
                            if row_resp.double_clicked() {
                                *action = Some(Action::Connect(index));
                            }
                            row_resp.context_menu(|ui| {
                                if ui.button("连接").clicked() {
                                    *action = Some(Action::Connect(index));
                                    ui.close();
                                }
                                if ui.button("编辑").clicked() {
                                    *action = Some(Action::Edit(index));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("删除").clicked() {
                                    *action = Some(Action::Delete(index));
                                    ui.close();
                                }
                            });

                            // Leading icon
                            let icon_rect = Rect::from_center_size(
                                Pos2::new(row_rect.min.x + 16.0, row_rect.center().y),
                                vec2(14.0, 14.0),
                            );
                            let (ic, ic_col) = if profile.is_ssh() {
                                (Icon::Server, palette.accent)
                            } else {
                                (Icon::Terminal, palette.success)
                            };
                            ui_style::paint_icon(ui.painter(), icon_rect, ic, ic_col);

                            // Two-line crisp text
                            let text_right = if pointer_in_row {
                                row_rect.max.x - 74.0
                            } else {
                                row_rect.max.x - 8.0
                            };
                            let text_rect = Rect::from_min_max(
                                Pos2::new(row_rect.min.x + 30.0, row_rect.min.y + 4.0),
                                Pos2::new(text_right.max(row_rect.min.x + 40.0), row_rect.max.y - 4.0),
                            );
                            let mut text_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(text_rect)
                                    .layout(Layout::top_down(Align::LEFT)),
                            );
                            text_ui.spacing_mut().item_spacing.y = 0.0;
                            text_ui.add(
                                egui::Label::new(
                                    RichText::new(&profile.name)
                                        .size(12.5)
                                        .color(palette.text_primary),
                                )
                                .truncate(),
                            );
                            text_ui.add(
                                egui::Label::new(
                                    RichText::new(profile.summary())
                                        .size(10.5)
                                        .color(palette.text_muted),
                                )
                                .truncate(),
                            );

                            // Hover-only compact icon actions
                            if pointer_in_row {
                                let act_rect = Rect::from_min_max(
                                    Pos2::new(row_rect.max.x - 72.0, row_rect.min.y),
                                    Pos2::new(row_rect.max.x - 4.0, row_rect.max.y),
                                );
                                let mut act_ui = ui.new_child(
                                    egui::UiBuilder::new()
                                        .max_rect(act_rect)
                                        .layout(Layout::right_to_left(Align::Center)),
                                );
                                act_ui.spacing_mut().item_spacing.x = 1.0;
                                if ui_style::icon_button(
                                    &mut act_ui,
                                    palette,
                                    Icon::Trash,
                                    21.0,
                                    false,
                                    true,
                                    "删除",
                                )
                                .clicked()
                                {
                                    *action = Some(Action::Delete(index));
                                }
                                if ui_style::icon_button(
                                    &mut act_ui,
                                    palette,
                                    Icon::Edit,
                                    21.0,
                                    false,
                                    false,
                                    "编辑",
                                )
                                .clicked()
                                {
                                    *action = Some(Action::Edit(index));
                                }
                                if ui_style::icon_button(
                                    &mut act_ui,
                                    palette,
                                    Icon::Play,
                                    21.0,
                                    false,
                                    false,
                                    "连接",
                                )
                                .clicked()
                                {
                                    *action = Some(Action::Connect(index));
                                }
                            }
                        }
                    };

                    if show_group_headers {
                        egui::CollapsingHeader::new(
                            RichText::new(format!("{group_name} ({})", indices.len()))
                                .size(11.0)
                                .color(palette.text_muted),
                        )
                        .id_salt(("session_group", group_name))
                        .default_open(true)
                        .show(ui, |ui| render_items(ui, &mut action));
                    } else {
                        render_items(ui, &mut action);
                    }
                }
            });

        match action {
            Some(Action::Connect(index)) => {
                if let Some(profile) = self.profiles.get(index).cloned() {
                    self.open_profile(ctx, &profile);
                }
            }
            Some(Action::Edit(index)) => {
                if let Some(profile) = self.profiles.get(index) {
                    self.editing = Some(ProfileForm::from_profile(profile));
                }
            }
            Some(Action::Delete(index)) => {
                if index < self.profiles.len() {
                    let name = self.profiles.remove(index).name;
                    profiles::delete_secret(&name);
                    self.status = match profiles::save_profiles(&self.profiles) {
                        Ok(()) => format!("已删除会话 {name}"),
                        Err(error) => error,
                    };
                }
            }
            Some(Action::NewLocal) => {
                self.editing = Some(ProfileForm::new(false));
            }
            Some(Action::NewSsh) => {
                self.editing = Some(ProfileForm::new(true));
            }
            Some(Action::OpenIo) => {
                self.io_dialog_open = true;
            }
            None => {}
        }
    }

    fn show_snippets_sidebar(&mut self, ui: &mut egui::Ui, palette: &UiPalette) {
        enum Action {
            Run(usize),
            Edit(usize),
            Delete(usize),
            New,
        }
        let mut action: Option<Action> = None;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("命令片段")
                    .size(12.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui_style::icon_button(ui, palette, Icon::Plus, 24.0, false, false, "新建命令片段")
                    .clicked()
                {
                    action = Some(Action::New);
                }
            });
        });
        ui.add_space(4.0);

        egui::Frame::NONE
            .fill(palette.input_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(7, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let (ic_r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui_style::paint_icon(ui.painter(), ic_r, Icon::Search, palette.text_muted);
                    let clear_w = if self.snippet_filter.is_empty() {
                        0.0
                    } else {
                        18.0
                    };
                    ui.add(
                        TextEdit::singleline(&mut self.snippet_filter)
                            .frame(egui::Frame::NONE)
                            .desired_width((ui.available_width() - clear_w).max(60.0))
                            .hint_text(
                                RichText::new("搜索命令片段…")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            ),
                    );
                    if !self.snippet_filter.is_empty()
                        && ui_style::icon_button(ui, palette, Icon::Close, 16.0, false, false, "清除")
                            .clicked()
                    {
                        self.snippet_filter.clear();
                    }
                });
            });
        ui.add_space(6.0);

        let filter_lower = self.snippet_filter.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("snippets_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut any = false;
                for (index, snippet) in self.snippets.iter().enumerate() {
                    if !filter_lower.is_empty()
                        && !snippet.name.to_lowercase().contains(&filter_lower)
                        && !snippet.command.to_lowercase().contains(&filter_lower)
                    {
                        continue;
                    }
                    any = true;
                    let row_id = ui.make_persistent_id(("snippet_row", index));
                    let (row_rect, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                    let hovered = ui.rect_contains_pointer(row_rect);
                    if hovered {
                        ui.painter()
                            .rect_filled(row_rect, CornerRadius::same(6), palette.hover_bg);
                    }
                    let click_rect = if hovered {
                        Rect::from_min_max(
                            row_rect.min,
                            Pos2::new((row_rect.max.x - 72.0).max(row_rect.min.x), row_rect.max.y),
                        )
                    } else {
                        row_rect
                    };
                    let row_resp = ui.interact(click_rect, row_id, Sense::click());
                    if row_resp.double_clicked() {
                        action = Some(Action::Run(index));
                    }

                    let icon_rect = Rect::from_center_size(
                        Pos2::new(row_rect.min.x + 16.0, row_rect.center().y),
                        vec2(13.0, 13.0),
                    );
                    ui_style::paint_icon(
                        ui.painter(),
                        icon_rect,
                        Icon::Bolt,
                        if snippet.auto_enter {
                            palette.success
                        } else {
                            palette.warning
                        },
                    );

                    let text_right = if hovered {
                        row_rect.max.x - 74.0
                    } else {
                        row_rect.max.x - 8.0
                    };
                    let text_rect = Rect::from_min_max(
                        Pos2::new(row_rect.min.x + 30.0, row_rect.min.y + 4.0),
                        Pos2::new(text_right.max(row_rect.min.x + 40.0), row_rect.max.y - 4.0),
                    );
                    let mut text_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(text_rect)
                            .layout(Layout::top_down(Align::LEFT)),
                    );
                    text_ui.spacing_mut().item_spacing.y = 0.0;
                    text_ui.add(
                        egui::Label::new(
                            RichText::new(&snippet.name)
                                .size(12.5)
                                .color(palette.text_primary),
                        )
                        .truncate(),
                    );
                    text_ui.add(
                        egui::Label::new(
                            RichText::new(&snippet.command)
                                .monospace()
                                .size(10.5)
                                .color(palette.text_muted),
                        )
                        .truncate(),
                    );

                    if hovered {
                        let act_rect = Rect::from_min_max(
                            Pos2::new(row_rect.max.x - 72.0, row_rect.min.y),
                            Pos2::new(row_rect.max.x - 4.0, row_rect.max.y),
                        );
                        let mut act_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(act_rect)
                                .layout(Layout::right_to_left(Align::Center)),
                        );
                        act_ui.spacing_mut().item_spacing.x = 1.0;
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Trash,
                            21.0,
                            false,
                            true,
                            "删除",
                        )
                        .clicked()
                        {
                            action = Some(Action::Delete(index));
                        }
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Edit,
                            21.0,
                            false,
                            false,
                            "编辑",
                        )
                        .clicked()
                        {
                            action = Some(Action::Edit(index));
                        }
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Play,
                            21.0,
                            false,
                            false,
                            if snippet.auto_enter {
                                "发送到当前窗格并回车执行"
                            } else {
                                "填入当前窗格命令行"
                            },
                        )
                        .clicked()
                        {
                            action = Some(Action::Run(index));
                        }
                    }
                }
                if !any {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("没有匹配的命令片段")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    });
                }
            });

        match action {
            Some(Action::Run(index)) => {
                if let Some(snippet) = self.snippets.get(index).cloned() {
                    if let Some(view) = self
                        .tabs
                        .get_mut(self.active)
                        .and_then(|tab| tab.active_terminal_mut())
                    {
                        view.session.write(snippet.command.as_bytes());
                        if snippet.auto_enter {
                            view.session.write(b"\r");
                        }
                        view.needs_focus = true;
                        self.status = format!("已发送：{}", snippet.name);
                    } else {
                        self.status = "当前没有活动终端窗格".to_owned();
                    }
                }
            }
            Some(Action::Edit(index)) => {
                if let Some(snippet) = self.snippets.get(index) {
                    self.editing_snippet = Some(SnippetForm::from_snippet(index, snippet));
                }
            }
            Some(Action::Delete(index)) => {
                if index < self.snippets.len() {
                    let name = self.snippets.remove(index).name;
                    self.status = match snippets::save_snippets(&self.snippets) {
                        Ok(()) => format!("已删除命令片段 {name}"),
                        Err(err) => err,
                    };
                }
            }
            Some(Action::New) => {
                self.editing_snippet = Some(SnippetForm::new());
            }
            None => {}
        }
    }

    fn show_snippet_editor(&mut self, ctx: &egui::Context) {
        let (save, cancel) = {
            let Some(form) = self.editing_snippet.as_mut() else {
                return;
            };
            let title = if form.editing_index.is_some() {
                "编辑命令片段"
            } else {
                "新建命令片段"
            };
            let mut save = false;
            let mut cancel = false;

            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("snippet_form_grid")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("名称");
                            ui.add(TextEdit::singleline(&mut form.name).desired_width(260.0));
                            ui.end_row();

                            ui.label("命令");
                            ui.add(
                                TextEdit::multiline(&mut form.command)
                                    .desired_width(260.0)
                                    .desired_rows(3)
                                    .code_editor(),
                            );
                            ui.end_row();

                            ui.label("发送方式");
                            ui.checkbox(&mut form.auto_enter, "发送后自动回车执行");
                            ui.end_row();
                        });

                    if !form.error.is_empty() {
                        ui.colored_label(Color32::LIGHT_RED, &form.error);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("保存").clicked() {
                            save = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });

            (save, cancel)
        };

        if cancel {
            self.editing_snippet = None;
            return;
        }
        if !save {
            return;
        }

        let Some(form) = self.editing_snippet.clone() else {
            return;
        };
        let name = form.name.trim();
        let command = form.command.trim_end_matches(['\r', '\n']);
        if name.is_empty() {
            if let Some(f) = self.editing_snippet.as_mut() {
                f.error = "名称不能为空".to_owned();
            }
            return;
        }
        if command.is_empty() {
            if let Some(f) = self.editing_snippet.as_mut() {
                f.error = "命令不能为空".to_owned();
            }
            return;
        }

        let snippet = Snippet {
            name: name.to_owned(),
            command: command.to_owned(),
            auto_enter: form.auto_enter,
        };
        if let Some(idx) = form.editing_index {
            if idx < self.snippets.len() {
                self.snippets[idx] = snippet;
            }
        } else {
            self.snippets.push(snippet);
        }
        self.status = match snippets::save_snippets(&self.snippets) {
            Ok(()) => "命令片段已保存".to_owned(),
            Err(err) => err,
        };
        self.editing_snippet = None;
    }

    fn show_transcripts_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        palette: &UiPalette,
    ) {
        enum Action {
            ResumeAgent(usize),
            CopyAll(usize),
            Preview(usize),
            Delete(usize),
            ExportNow,
            Refresh,
        }
        let mut action: Option<Action> = None;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("历史沉淀")
                    .size(12.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui_style::icon_button(ui, palette, Icon::Refresh, 24.0, false, false, "刷新列表")
                    .clicked()
                {
                    action = Some(Action::Refresh);
                }
                if ui_style::icon_button(
                    ui,
                    palette,
                    Icon::Download,
                    24.0,
                    false,
                    false,
                    "导出当前窗格输出 (Ctrl+Shift+S)",
                )
                .clicked()
                {
                    action = Some(Action::ExportNow);
                }
            });
        });
        ui.add_space(4.0);

        egui::Frame::NONE
            .fill(palette.input_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(7, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let (ic_r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui_style::paint_icon(ui.painter(), ic_r, Icon::Search, palette.text_muted);
                    let clear_w = if self.transcript_filter.is_empty() {
                        0.0
                    } else {
                        18.0
                    };
                    ui.add(
                        TextEdit::singleline(&mut self.transcript_filter)
                            .frame(egui::Frame::NONE)
                            .desired_width((ui.available_width() - clear_w).max(60.0))
                            .hint_text(
                                RichText::new("搜索历史记录…")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            ),
                    );
                    if !self.transcript_filter.is_empty()
                        && ui_style::icon_button(ui, palette, Icon::Close, 16.0, false, false, "清除")
                            .clicked()
                    {
                        self.transcript_filter.clear();
                    }
                });
            });
        ui.add_space(6.0);

        let filter_lower = self.transcript_filter.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("transcripts_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut any = false;
                for (index, entry) in self.transcripts.iter().enumerate() {
                    if !filter_lower.is_empty()
                        && !entry.name.to_lowercase().contains(&filter_lower)
                    {
                        continue;
                    }
                    any = true;
                    let row_id = ui.make_persistent_id(("transcript_row", index));
                    let (row_rect, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                    let hovered = ui.rect_contains_pointer(row_rect);
                    if hovered {
                        ui.painter()
                            .rect_filled(row_rect, CornerRadius::same(6), palette.hover_bg);
                    }
                    let click_rect = if hovered {
                        Rect::from_min_max(
                            row_rect.min,
                            Pos2::new((row_rect.max.x - 92.0).max(row_rect.min.x), row_rect.max.y),
                        )
                    } else {
                        row_rect
                    };
                    let row_resp = ui.interact(click_rect, row_id, Sense::click());
                    if row_resp.double_clicked() {
                        action = Some(Action::Preview(index));
                    }

                    let icon_rect = Rect::from_center_size(
                        Pos2::new(row_rect.min.x + 16.0, row_rect.center().y),
                        vec2(13.0, 13.0),
                    );
                    let icon_col = match entry.ext.as_str() {
                        "md" => palette.accent,
                        "json" => palette.warning,
                        _ => palette.text_muted,
                    };
                    ui_style::paint_icon(ui.painter(), icon_rect, Icon::History, icon_col);

                    let text_right = if hovered {
                        row_rect.max.x - 94.0
                    } else {
                        row_rect.max.x - 8.0
                    };
                    let text_rect = Rect::from_min_max(
                        Pos2::new(row_rect.min.x + 30.0, row_rect.min.y + 4.0),
                        Pos2::new(text_right.max(row_rect.min.x + 40.0), row_rect.max.y - 4.0),
                    );
                    let mut text_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(text_rect)
                            .layout(Layout::top_down(Align::LEFT)),
                    );
                    text_ui.spacing_mut().item_spacing.y = 0.0;
                    text_ui.add(
                        egui::Label::new(
                            RichText::new(&entry.name)
                                .size(12.0)
                                .color(palette.text_primary),
                        )
                        .truncate(),
                    );
                    text_ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} · {}",
                                entry.ext.to_uppercase(),
                                format_bytes(entry.size)
                            ))
                            .size(10.5)
                            .color(palette.text_muted),
                        )
                        .truncate(),
                    );

                    if hovered {
                        let act_rect = Rect::from_min_max(
                            Pos2::new(row_rect.max.x - 92.0, row_rect.min.y),
                            Pos2::new(row_rect.max.x - 4.0, row_rect.max.y),
                        );
                        let mut act_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(act_rect)
                                .layout(Layout::right_to_left(Align::Center)),
                        );
                        act_ui.spacing_mut().item_spacing.x = 1.0;
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Trash,
                            21.0,
                            false,
                            true,
                            "删除",
                        )
                        .clicked()
                        {
                            action = Some(Action::Delete(index));
                        }
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Eye,
                            21.0,
                            false,
                            false,
                            "预览",
                        )
                        .clicked()
                        {
                            action = Some(Action::Preview(index));
                        }
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Copy,
                            21.0,
                            false,
                            false,
                            "复制全文",
                        )
                        .clicked()
                        {
                            action = Some(Action::CopyAll(index));
                        }
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Play,
                            21.0,
                            false,
                            false,
                            "续接给当前终端 Agent（不自动回车）",
                        )
                        .clicked()
                        {
                            action = Some(Action::ResumeAgent(index));
                        }
                    }
                }
                if !any {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("暂无沉淀记录\n按 Ctrl+Shift+S 导出当前窗格")
                                .size(11.5)
                                .color(palette.text_muted),
                        );
                    });
                }
            });

        match action {
            Some(Action::ResumeAgent(index)) => {
                if let Some(entry) = self.transcripts.get(index) {
                    let prompt = transcript::build_agent_resume_prompt(&entry.path);
                    if let Some(view) = self
                        .tabs
                        .get_mut(self.active)
                        .and_then(|tab| tab.active_terminal_mut())
                    {
                        view.paste_text(&prompt);
                        view.needs_focus = true;
                        self.status = format!("已填入 Agent 续接指令：{}", entry.name);
                    } else {
                        self.status = "当前没有活动终端窗格".to_owned();
                    }
                }
            }
            Some(Action::CopyAll(index)) => {
                if let Some(entry) = self.transcripts.get(index) {
                    match std::fs::read_to_string(&entry.path) {
                        Ok(text) => {
                            ctx.output_mut(|o| {
                                o.commands.push(egui::OutputCommand::CopyText(text));
                            });
                            self.status = format!("已复制全文：{}", entry.name);
                        }
                        Err(err) => {
                            self.status = format!("读取失败: {err}");
                        }
                    }
                }
            }
            Some(Action::Preview(index)) => {
                if let Some(entry) = self.transcripts.get(index) {
                    match transcript::read_preview(&entry.path, 24_000) {
                        Ok(content) => {
                            self.preview_transcript = Some(TranscriptPreview {
                                title: entry.name.clone(),
                                path: entry.path.clone(),
                                content,
                            });
                        }
                        Err(err) => {
                            self.status = err;
                        }
                    }
                }
            }
            Some(Action::Delete(index)) => {
                if let Some(entry) = self.transcripts.get(index).cloned() {
                    match std::fs::remove_file(&entry.path) {
                        Ok(()) => {
                            self.refresh_transcripts();
                            self.status = format!("已删除记录 {}", entry.name);
                        }
                        Err(err) => {
                            self.status = format!("删除失败: {err}");
                        }
                    }
                }
            }
            Some(Action::ExportNow) => {
                self.open_export_transcript();
            }
            Some(Action::Refresh) => {
                self.refresh_transcripts();
            }
            None => {}
        }
    }

    fn show_export_transcript_window(&mut self, ctx: &egui::Context) {
        let (save, save_and_copy, cancel) = {
            let Some(form) = self.export_form.as_mut() else {
                return;
            };
            let mut save = false;
            let mut save_and_copy = false;
            let mut cancel = false;

            egui::Window::new("导出会话记录（Agent 上下文沉淀）")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "已捕获当前窗格 {} 行干净输出（来源：{}）",
                            form.lines.len(),
                            form.source
                        ))
                        .small(),
                    );
                    ui.add_space(4.0);
                    egui::Grid::new("export_transcript_grid")
                        .num_columns(2)
                        .spacing([10.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("记录标题");
                            ui.add(TextEdit::singleline(&mut form.title).desired_width(280.0));
                            ui.end_row();

                            ui.label("导出格式");
                            egui::ComboBox::from_id_salt("export_format_combo")
                                .selected_text(form.format.label())
                                .width(280.0)
                                .show_ui(ui, |ui| {
                                    for fmt in [
                                        TranscriptFormat::Markdown,
                                        TranscriptFormat::Text,
                                        TranscriptFormat::Json,
                                    ] {
                                        ui.selectable_value(&mut form.format, fmt, fmt.label());
                                    }
                                });
                            ui.end_row();

                            ui.label("沉淀目录");
                            ui.add(TextEdit::singleline(&mut form.dir).desired_width(280.0));
                            ui.end_row();
                        });

                    if !form.error.is_empty() {
                        ui.colored_label(Color32::LIGHT_RED, &form.error);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("保存记录").clicked() {
                            save = true;
                        }
                        if ui
                            .button("保存并复制 Agent 续接指令")
                            .on_hover_text("保存后自动复制提示词，可直接粘贴给下一次 AI Agent 会话")
                            .clicked()
                        {
                            save_and_copy = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });
            (save, save_and_copy, cancel)
        };

        if cancel {
            self.export_form = None;
            return;
        }
        if !save && !save_and_copy {
            return;
        }

        let Some(form) = self.export_form.take() else {
            return;
        };
        let title = if form.title.trim().is_empty() {
            "session"
        } else {
            form.title.trim()
        };
        let dir = std::path::PathBuf::from(form.dir.trim());
        match transcript::save_transcript(&dir, title, &form.source, form.lines, form.format) {
            Ok(saved_path) => {
                if save_and_copy {
                    let prompt = transcript::build_agent_resume_prompt(&saved_path);
                    ctx.output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(prompt)));
                    self.status = format!("已沉淀并复制续接指令：{}", saved_path.display());
                } else {
                    self.status = format!("已沉淀记录：{}", saved_path.display());
                }
                self.refresh_transcripts();
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.focus_active();
                }
            }
            Err(err) => {
                self.status = err;
            }
        }
    }

    fn show_transcript_preview_window(&mut self, ctx: &egui::Context) {
        let Some(preview) = self.preview_transcript.as_ref() else {
            return;
        };
        let mut open = true;
        let mut send_to_agent = false;
        let mut copy_all = false;
        let title = preview.title.clone();
        let path = preview.path.clone();
        let content = preview.content.clone();

        egui::Window::new(format!("记录预览：{title}"))
            .open(&mut open)
            .collapsible(false)
            .default_size([640.0, 440.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(path.display().to_string()).small().weak());
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(340.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&content).monospace().small())
                                .selectable(true),
                        );
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("续接给当前终端 Agent").clicked() {
                        send_to_agent = true;
                    }
                    if ui.button("复制全文").clicked() {
                        copy_all = true;
                    }
                });
            });

        if send_to_agent {
            let prompt = transcript::build_agent_resume_prompt(&path);
            if let Some(view) = self
                .tabs
                .get_mut(self.active)
                .and_then(|tab| tab.active_terminal_mut())
            {
                view.paste_text(&prompt);
                view.needs_focus = true;
                self.status = format!("已填入 Agent 续接指令：{title}");
            }
            open = false;
        }
        if copy_all
            && let Ok(full) = std::fs::read_to_string(&path) {
                ctx.output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(full)));
                self.status = format!("已复制全文：{title}");
            }
        if !open {
            self.preview_transcript = None;
        }
    }

    fn show_host_key_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.pending_host_key.as_ref() else {
            return;
        };
        let mut decision: Option<HostKeyDecision> = None;

        egui::Window::new("信任未知 SSH 主机？")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "首次连接到主机 {}:{}，该主机的公钥尚未记录在 known_hosts 中。",
                    prompt.host, prompt.port
                ));
                ui.add_space(6.0);
                ui.group(|ui| {
                    ui.label(format!("密钥算法：{}", prompt.algorithm));
                    ui.label(
                        RichText::new(format!("SHA-256 指纹：{}", prompt.fingerprint))
                            .monospace()
                            .small(),
                    );
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("信任并写入 known_hosts").clicked() {
                        decision = Some(HostKeyDecision::TrustAndSave);
                    }
                    if ui.button("仅本次信任").clicked() {
                        decision = Some(HostKeyDecision::TrustOnce);
                    }
                    if ui.button("拒绝连接").clicked() {
                        decision = Some(HostKeyDecision::Reject);
                    }
                });
            });

        if let Some(choice) = decision
            && let Some(prompt) = self.pending_host_key.take() {
                let _ = prompt.responder.send(choice);
            }
    }

    fn show_import_export_window(&mut self, ctx: &egui::Context) {
        if !self.io_dialog_open {
            return;
        }
        let mut open = self.io_dialog_open;
        let mut do_export = false;
        let mut do_import = false;
        let mut do_import_ssh_config = false;
        let mut close_clicked = false;

        egui::Window::new("导入 / 导出连接配置")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label("JSON 连接配置文件路径（不包含明文密码）：");
                ui.add(TextEdit::singleline(&mut self.io_path).desired_width(360.0));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("导出全部配置").clicked() {
                        do_export = true;
                    }
                    if ui.button("从 JSON 导入").clicked() {
                        do_import = true;
                    }
                    if ui
                        .button("从 ~/.ssh/config 导入")
                        .on_hover_text(format!(
                            "解析 {} 中的 SSH 主机配置并导入到 ssh_config 分组",
                            profiles::ssh_config_path().display()
                        ))
                        .clicked()
                    {
                        do_import_ssh_config = true;
                    }
                });
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        close_clicked = true;
                    }
                });
            });

        if close_clicked {
            open = false;
        }
        if do_export {
            let path = std::path::PathBuf::from(self.io_path.trim());
            self.status = match profiles::export_profiles_to(&path, &self.profiles) {
                Ok(()) => format!("已导出 {} 个连接配置到 {}", self.profiles.len(), path.display()),
                Err(err) => err,
            };
        }
        if do_import {
            let path = std::path::PathBuf::from(self.io_path.trim());
            match profiles::import_profiles_from(&path, &mut self.profiles) {
                Ok((added, skipped)) => {
                    let save_res = profiles::save_profiles(&self.profiles);
                    self.status = match save_res {
                        Ok(()) => format!("导入完成：新增 {added} 个，跳过重名 {skipped} 个"),
                        Err(err) => err,
                    };
                }
                Err(err) => {
                    self.status = err;
                }
            }
        }
        if do_import_ssh_config {
            match profiles::import_from_ssh_config(&mut self.profiles) {
                Ok((added, skipped)) => {
                    let save_res = profiles::save_profiles(&self.profiles);
                    self.status = match save_res {
                        Ok(()) => format!(
                            "已从 ~/.ssh/config 导入：新增 {added} 个，跳过重名 {skipped} 个"
                        ),
                        Err(err) => err,
                    };
                }
                Err(err) => {
                    self.status = err;
                }
            }
        }
        self.io_dialog_open = open;
    }

    fn show_profile_editor(&mut self, ctx: &egui::Context) {
        if self.editing.is_some() && !self.key_vault.loaded {
            self.key_vault.keys = keys::list_saved_keys();
            self.key_vault.loaded = true;
        }
        let saved_keys = self.key_vault.keys.clone();
        let mut open_vault = false;
        let mut import_path_to_vault: Option<String> = None;
        let mut import_cancelled = false;

        let (save, cancel) = {
            let Some(form) = self.editing.as_mut() else {
                return;
            };
            let title = if form.original_name.is_some() {
                "编辑会话"
            } else {
                "新建会话"
            };
            let mut save = false;
            let mut cancel = false;

            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("profile_form_grid")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("名称");
                            ui.add(TextEdit::singleline(&mut form.name).desired_width(240.0));
                            ui.end_row();

                            ui.label("分组");
                            ui.add(
                                TextEdit::singleline(&mut form.group)
                                    .desired_width(240.0)
                                    .hint_text("可选，如：生产环境 / 测试机"),
                            );
                            ui.end_row();

                            ui.label("类型");
                            ui.horizontal(|ui| {
                                if ui.selectable_label(!form.is_ssh, "本地").clicked() {
                                    form.is_ssh = false;
                                }
                                if ui.selectable_label(form.is_ssh, "SSH").clicked() {
                                    form.is_ssh = true;
                                }
                            });
                            ui.end_row();

                            if form.is_ssh {
                                ui.label("主机");
                                ui.add(TextEdit::singleline(&mut form.host).desired_width(240.0));
                                ui.end_row();

                                ui.label("端口");
                                ui.add(TextEdit::singleline(&mut form.port).desired_width(80.0));
                                ui.end_row();

                                ui.label("用户名");
                                ui.add(
                                    TextEdit::singleline(&mut form.username).desired_width(240.0),
                                );
                                ui.end_row();

                                ui.label("认证方式");
                                ui.horizontal(|ui| {
                                    if ui.selectable_label(!form.use_key, "密码").clicked() {
                                        form.use_key = false;
                                    }
                                    if ui.selectable_label(form.use_key, "私钥").clicked() {
                                        form.use_key = true;
                                    }
                                });
                                ui.end_row();

                                if form.use_key {
                                    ui.label("已保存密钥");
                                    ui.horizontal(|ui| {
                                        let current_match = saved_keys
                                            .iter()
                                            .find(|k| k.path.to_string_lossy() == form.key_path.trim())
                                            .map(|k| k.name.as_str())
                                            .unwrap_or("从密钥库快速选择…");
                                        egui::ComboBox::from_id_salt("profile_saved_key_combo")
                                            .selected_text(current_match)
                                            .width(172.0)
                                            .show_ui(ui, |ui| {
                                                if saved_keys.is_empty() {
                                                    ui.label(
                                                        RichText::new("暂无已保存私钥，点右侧「密钥库」上传")
                                                            .small()
                                                            .weak(),
                                                    );
                                                } else {
                                                    for k in &saved_keys {
                                                        let p_str = k.path.to_string_lossy().into_owned();
                                                        let tag = match k.source {
                                                            KeySource::Managed => format!("[库] {}", k.name),
                                                            KeySource::SystemSsh => k.name.clone(),
                                                        };
                                                        let selected = form.key_path.trim() == p_str;
                                                        if ui.selectable_label(selected, tag).clicked() {
                                                            form.key_path = p_str;
                                                            form.error.clear();
                                                        }
                                                    }
                                                }
                                            });
                                        if ui
                                            .button("密钥库…")
                                            .on_hover_text("上传、粘贴或管理已保存的 SSH 私钥")
                                            .clicked()
                                        {
                                            open_vault = true;
                                        }
                                    });
                                    ui.end_row();

                                    ui.label("私钥路径");
                                    ui.vertical(|ui| {
                                        ui.add(
                                            TextEdit::singleline(&mut form.key_path)
                                                .desired_width(240.0)
                                                .hint_text("选择本地私钥文件，或直接上传到密钥库"),
                                        );
                                        ui.horizontal(|ui| {
                                            if ui
                                                .small_button("选择文件…")
                                                .on_hover_text("从电脑选择 .pem / id_ed25519 / id_rsa 等私钥文件")
                                                .clicked()
                                                && let Some(picked) = keys::pick_key_file_dialog()
                                            {
                                                form.key_path = picked.to_string_lossy().into_owned();
                                                form.error.clear();
                                            }
                                            if ui
                                                .small_button("上传并保存到密钥库")
                                                .on_hover_text("将选中的私钥复制到 NexTerm 密钥库永久保存，后续可直接下拉复用")
                                                .clicked()
                                            {
                                                if form.key_path.trim().is_empty() {
                                                    if let Some(picked) = keys::pick_key_file_dialog() {
                                                        import_path_to_vault = Some(
                                                            picked.to_string_lossy().into_owned(),
                                                        );
                                                    } else {
                                                        import_cancelled = true;
                                                    }
                                                } else {
                                                    import_path_to_vault =
                                                        Some(form.key_path.trim().to_owned());
                                                }
                                            }
                                        });
                                    });
                                    ui.end_row();
                                }

                                ui.label(if form.use_key { "私钥口令" } else { "密码" });
                                ui.add(
                                    TextEdit::singleline(&mut form.secret)
                                        .password(true)
                                        .desired_width(240.0)
                                        .hint_text("留空则使用系统凭据管理中已保存的内容"),
                                );
                                ui.end_row();

                                ui.label("心跳保活 (秒)");
                                ui.add(
                                    TextEdit::singleline(&mut form.keepalive_secs)
                                        .desired_width(80.0)
                                        .hint_text("30（0 关闭）"),
                                );
                                ui.end_row();

                                ui.label("本地端口转发 (-L)");
                                ui.add(
                                    TextEdit::multiline(&mut form.local_forwards)
                                        .desired_width(240.0)
                                        .desired_rows(2)
                                        .code_editor()
                                        .hint_text("每行一条：3307:127.0.0.1:3306"),
                                );
                                ui.end_row();

                                ui.label("跳板机链 (-J)");
                                ui.add(
                                    TextEdit::singleline(&mut form.jump_hosts)
                                        .desired_width(240.0)
                                        .hint_text("可选：user@jump1,jump2:2222（多级用逗号分隔）"),
                                );
                                ui.end_row();

                                ui.label("跳板机密码");
                                ui.add(
                                    TextEdit::singleline(&mut form.jump_secret)
                                        .desired_width(240.0)
                                        .password(true)
                                        .hint_text("可选；所有跳板机共用，存入系统凭据库"),
                                );
                                ui.end_row();
                            } else {
                                ui.label("Shell 路径");
                                ui.add(
                                    TextEdit::singleline(&mut form.shell)
                                        .desired_width(240.0)
                                        .hint_text("留空使用系统默认 Shell"),
                                );
                                ui.end_row();
                            }
                        });

                    if !form.error.is_empty() {
                        ui.colored_label(Color32::LIGHT_RED, &form.error);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("保存").clicked() {
                            save = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });

            (save, cancel)
        };

        if open_vault {
            self.open_key_vault();
        }
        if import_cancelled && let Some(form) = self.editing.as_mut() {
            form.error = "已取消选择文件".to_owned();
        }
        if let Some(raw_path) = import_path_to_vault {
            let src = keys::expand_key_path(&raw_path);
            match keys::import_key_file(&src, None) {
                Ok(saved) => {
                    self.key_vault.keys = keys::list_saved_keys();
                    self.key_vault.loaded = true;
                    if let Some(form) = self.editing.as_mut() {
                        form.key_path = saved.path.to_string_lossy().into_owned();
                        form.error.clear();
                    }
                    self.status = format!("私钥已上传并保存到密钥库：{}", saved.name);
                }
                Err(err) => {
                    if let Some(form) = self.editing.as_mut() {
                        form.error = err;
                    }
                }
            }
        }

        if cancel {
            self.editing = None;
            return;
        }
        if !save {
            return;
        }

        let Some(form) = self.editing.clone() else {
            return;
        };
        match form.build_profile() {
            Ok((profile, secret)) => {
                let old_name = form.original_name.clone();
                if let Some(old) = &old_name {
                    if let Some(position) = self.profiles.iter().position(|p| &p.name == old) {
                        self.profiles[position] = profile.clone();
                    } else {
                        self.profiles.push(profile.clone());
                    }
                } else {
                    if self.profiles.iter().any(|p| p.name == profile.name) {
                        if let Some(form) = self.editing.as_mut() {
                            form.error = "会话名称已存在".to_owned();
                        }
                        return;
                    }
                    self.profiles.push(profile.clone());
                }

                if let Some(secret) = &secret {
                    match profiles::save_secret(&profile.name, secret) {
                        Ok(()) => self.status = "会话已保存".to_owned(),
                        Err(error) => {
                            self.status = format!("会话已保存，但凭据保存失败: {error}");
                        }
                    }
                    if let Some(old) = &old_name
                        && old != &profile.name {
                            profiles::delete_secret(old);
                        }
                } else {
                    self.status = "会话已保存".to_owned();
                    if let Some(old) = &old_name
                        && old != &profile.name {
                            if let Some(secret) = profiles::load_secret(old) {
                                let _ = profiles::save_secret(&profile.name, &secret);
                            }
                            profiles::delete_secret(old);
                        }
                }
                if !form.jump_secret.is_empty()
                    && let SessionKind::Ssh {
                        username,
                        jump_hosts,
                        ..
                    } = &profile.kind
                {
                    for jump in jump_hosts {
                        let jump_user = if jump.username.trim().is_empty() {
                            username.as_str()
                        } else {
                            jump.username.as_str()
                        };
                        let key = profiles::jump_secret_key(&jump.host, jump_user);
                        if let Err(error) = profiles::save_secret(&key, &form.jump_secret) {
                            self.status = format!("跳板机密码保存失败: {error}");
                        }
                    }
                }
                if let Err(error) = profiles::save_profiles(&self.profiles) {
                    self.status = error;
                }
                self.editing = None;
            }
            Err(error) => {
                if let Some(form) = self.editing.as_mut() {
                    form.error = error;
                }
            }
        }
    }

    fn show_sftp_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &UiPalette) {
        let active = self.active;
        let visible = self
            .tabs
            .get(active)
            .and_then(|tab| tab.sftp.as_ref())
            .is_some_and(|panel| panel.open);
        if !visible {
            return;
        }
        let tx = self.sftp_tx.clone();
        let ctx2 = ctx.clone();
        let max_w = (ctx.content_rect().width() * 0.45).clamp(280.0, 520.0);
        let mut edit_request: Option<(u64, String)> = None;
        egui::Panel::right("sftp_panel")
            .resizable(true)
            .default_size(340.0)
            .min_size(240.0)
            .max_size(max_w)
            .frame(
                egui::Frame::NONE
                    .fill(palette.sidebar_bg)
                    .stroke(Stroke::new(1.0, palette.border_subtle))
                    .inner_margin(egui::Margin::symmetric(10, 10)),
            )
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width());
                if let Some(tab) = self.tabs.get_mut(active) {
                    let tab_id = tab.id;
                    let handle = tab.ssh_handle();
                    if let Some(panel) = tab.sftp.as_mut()
                        && let Some(remote_path) = panel.ui(ui, &ctx2, tab_id, &tx, handle, palette) {
                            edit_request = Some((tab_id, remote_path));
                        }
                }
            });
        if let Some((tab_id, remote_path)) = edit_request {
            self.open_remote_editor(ctx, tab_id, remote_path);
        }
    }

    fn find_sftp_session(&self, tab_id: u64) -> Option<std::sync::Arc<russh_sftp::client::SftpSession>> {
        self.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.sftp.as_ref())
            .and_then(|p| p.sftp_session())
    }

    fn open_remote_editor(&mut self, ctx: &egui::Context, tab_id: u64, remote_path: String) {
        self.editor_window_open = true;
        if let Some(idx) = self.open_editors.iter().position(|o| {
            o.owner_tab_id == tab_id && o.session.remote_path == remote_path
        }) {
            self.active_editor = idx;
            self.open_editors[idx].session.focus_code_once = true;
            return;
        }
        let Some(sftp) = self.find_sftp_session(tab_id) else {
            self.status = "该标签页的 SFTP 连接尚未就绪".to_owned();
            return;
        };
        self.open_editors.push(OpenEditorTab {
            owner_tab_id: tab_id,
            session: EditorSession::new_loading(remote_path.clone()),
        });
        self.active_editor = self.open_editors.len() - 1;
        sftp::spawn_read_file_chunk(
            sftp,
            tab_id,
            remote_path,
            0,
            editor::INITIAL_READ_LIMIT,
            false,
            self.sftp_tx.clone(),
            ctx.clone(),
        );
    }

    /// Spawns a remote save. Returns `true` only when a write request was actually issued
    /// (so callers such as "save then close" don't arm a close on a rejected save).
    fn save_remote_editor(&mut self, ctx: &egui::Context, idx: usize, force: bool) -> bool {
        let Some(owner_tab_id) = self.open_editors.get(idx).map(|o| o.owner_tab_id) else {
            return false;
        };
        if self.open_editors[idx].session.saving
            || self.open_editors[idx].session.loading
            || self.open_editors[idx].session.loading_more
        {
            return false;
        }
        // Never write back a partially loaded file: it would silently truncate the remote tail.
        if self.open_editors[idx].session.truncated {
            self.open_editors[idx].session.error =
                "当前只加载了文件的一部分，直接保存会覆盖丢失后面的内容。请先点击「加载剩余内容」加载完整文件后再保存。"
                    .to_owned();
            return false;
        }
        let Some(sftp) = self.find_sftp_session(owner_tab_id) else {
            self.open_editors[idx].session.error = "SFTP 连接已断开，请重新连接后再保存（本地草稿已保留）".to_owned();
            return false;
        };
        let open = &mut self.open_editors[idx];
        open.session.saving = true;
        open.session.error.clear();
        let base_mtime = open.session.base_mtime;
        let base_size = open.session.base_size;
        let content_to_save = open.session.content_for_save();
        sftp::spawn_write_remote_file(
            sftp,
            owner_tab_id,
            open.session.remote_path.clone(),
            content_to_save,
            base_mtime,
            base_size,
            force,
            self.sftp_tx.clone(),
            ctx.clone(),
        );
        true
    }

    fn reload_remote_editor(&mut self, ctx: &egui::Context, idx: usize) {
        let Some(owner_tab_id) = self.open_editors.get(idx).map(|o| o.owner_tab_id) else { return };
        let Some(sftp) = self.find_sftp_session(owner_tab_id) else {
            self.open_editors[idx].session.error = "SFTP 连接已断开".to_owned();
            return;
        };
        let open = &mut self.open_editors[idx];
        open.session.loading = true;
        open.session.error.clear();
        open.session.loaded_bytes = 0;
        sftp::spawn_read_file_chunk(
            sftp,
            owner_tab_id,
            open.session.remote_path.clone(),
            0,
            editor::INITIAL_READ_LIMIT,
            false,
            self.sftp_tx.clone(),
            ctx.clone(),
        );
    }

    fn load_more_remote_editor(&mut self, ctx: &egui::Context, idx: usize) {
        let Some(owner_tab_id) = self.open_editors.get(idx).map(|o| o.owner_tab_id) else { return };
        if self.open_editors[idx].session.loading_more || !self.open_editors[idx].session.truncated {
            return;
        }
        let Some(sftp) = self.find_sftp_session(owner_tab_id) else {
            self.open_editors[idx].session.error = "SFTP 连接已断开".to_owned();
            return;
        };
        let open = &mut self.open_editors[idx];
        open.session.loading_more = true;
        sftp::spawn_read_file_chunk(
            sftp,
            owner_tab_id,
            open.session.remote_path.clone(),
            open.session.loaded_bytes,
            editor::INITIAL_READ_LIMIT,
            true,
            self.sftp_tx.clone(),
            ctx.clone(),
        );
    }

    fn request_close_editor_tab(&mut self, idx: usize) {
        if idx >= self.open_editors.len() {
            return;
        }
        if self.open_editors[idx].session.is_dirty() {
            self.open_editors[idx].session.close_confirm = true;
            self.editor_window_open = true;
        } else {
            let removed = self.open_editors.remove(idx);
            self.close_after_save
                .remove(&(removed.owner_tab_id, removed.session.remote_path));
            if self.open_editors.is_empty() {
                self.editor_window_open = false;
                self.active_editor = 0;
            } else if self.active_editor >= self.open_editors.len() {
                self.active_editor = self.open_editors.len() - 1;
            }
        }
    }

    fn show_remote_editor_window(&mut self, ctx: &egui::Context) {
        if !self.editor_window_open || self.open_editors.is_empty() {
            if self.open_editors.is_empty() {
                self.editor_window_open = false;
            }
            return;
        }
        if self.active_editor >= self.open_editors.len() {
            self.active_editor = 0;
        }

        for open in &mut self.open_editors {
            open.session.maybe_autosave_draft();
        }

        let palette = self.current_palette();
        let other_modal_open = self.editing.is_some()
            || self.editing_snippet.is_some()
            || self.export_form.is_some()
            || self.preview_transcript.is_some()
            || self.pending_host_key.is_some()
            || self.key_vault.open
            || self.command_palette.open
            || self.settings_open
            || self.io_dialog_open
            || self.renaming_tab.is_some()
            || self
                .open_editors
                .iter()
                .any(|o| o.session.has_blocking_dialog());
        let mut open_flag = self.editor_window_open;
        let mut tab_to_close: Option<usize> = None;
        let mut tab_to_select: Option<usize> = None;
        let mut pending_action: Option<(usize, EditorAction)> = None;
        let mut minimize_to_terminal = false;

        egui::Window::new("远程文件编辑器")
            .id(egui::Id::unique("remote_file_editor_window"))
            .open(&mut open_flag)
            .collapsible(false)
            .resizable(true)
            .default_size([880.0, 600.0])
            .default_pos([90.0, 68.0])
            .min_width(560.0)
            .min_height(360.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for (idx, open) in self.open_editors.iter().enumerate() {
                        let is_active = idx == self.active_editor;
                        let dirty = open.session.is_dirty();
                        let title = format!(
                            "{}{}",
                            open.session.file_name(),
                            if dirty { " ●" } else { "" },
                        );
                        let text_color = if is_active {
                            palette.accent
                        } else if dirty {
                            palette.warning
                        } else {
                            palette.text_secondary
                        };
                        let btn = egui::Button::new(
                            RichText::new(title)
                                .size(11.5)
                                .color(text_color)
                                .strong(),
                        )
                        .fill(if is_active {
                            palette.accent_soft
                        } else {
                            palette.surface_bg
                        })
                        .stroke(Stroke::new(
                            1.0,
                            if is_active {
                                palette.accent
                            } else {
                                palette.border_subtle
                            },
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(0.0, 22.0));
                        if ui.add(btn).on_hover_text(&open.session.remote_path).clicked() {
                            tab_to_select = Some(idx);
                        }
                        let close_btn = egui::Button::new(
                            RichText::new("×").size(12.0).color(if is_active {
                                palette.accent
                            } else {
                                palette.text_muted
                            }),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(5))
                        .min_size(vec2(18.0, 20.0));
                        if ui.add(close_btn).on_hover_text("关闭此文件").clicked() {
                            tab_to_close = Some(idx);
                        }
                        ui.add_space(2.0);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui_style::ghost_button(ui, &palette, "返回终端")
                            .on_hover_text("最小化编辑器到状态栏去执行命令（保留打开的文件，点状态栏按钮恢复）")
                            .clicked()
                        {
                            minimize_to_terminal = true;
                        }
                    });
                });
                ui.add_space(4.0);
                let (header_line, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), 1.0),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(header_line, CornerRadius::ZERO, palette.border_subtle);
                ui.add_space(6.0);

                if let Some(open) = self.open_editors.get_mut(self.active_editor) {
                    let idx = self.active_editor;
                    // Keep keyboard focus inside the editor unless another modal owns it.
                    // This overrides stale focus on the terminal, which stays input-locked.
                    if !other_modal_open {
                        let te_id = open.session.text_edit_id();
                        let search_id = open.session.search_input_id();
                        let goto_id = open.session.goto_input_id();
                        let replace_id = open.session.replace_input_id();
                        let editor_has_focus = ui.ctx().memory(|m| {
                            m.focused().is_some_and(|id| {
                                id == te_id
                                    || id == search_id
                                    || id == goto_id
                                    || id == replace_id
                            })
                        });
                        if !editor_has_focus {
                            let target = open.session.preferred_focus_id();
                            ui.ctx().memory_mut(|m| m.request_focus(target));
                        }
                    }
                    let action = open.session.ui(ui, &mut self.syntax_cache, &palette);
                    if action != EditorAction::None {
                        pending_action = Some((idx, action));
                    }
                }
            });

        if minimize_to_terminal {
            self.editor_window_open = false;
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_active();
            }
        }
        if let Some(idx) = tab_to_select {
            self.active_editor = idx;
        }
        if let Some(idx) = tab_to_close {
            self.request_close_editor_tab(idx);
        }
        if let Some((idx, action)) = pending_action {
            match action {
                EditorAction::Save => {
                    self.save_remote_editor(ctx, idx, false);
                }
                EditorAction::ForceSave => {
                    self.save_remote_editor(ctx, idx, true);
                }
                EditorAction::Reload => self.reload_remote_editor(ctx, idx),
                EditorAction::LoadMore => self.load_more_remote_editor(ctx, idx),
                EditorAction::SaveThenClose => {
                    let key = self.open_editors.get(idx).map(|o| {
                        (o.owner_tab_id, o.session.remote_path.clone())
                    });
                    if self.save_remote_editor(ctx, idx, false)
                        && let Some(key) = key
                    {
                        self.close_after_save.insert(key);
                    }
                }
                EditorAction::CloseDiscard => {
                    let removed = self.open_editors.remove(idx);
                    self.close_after_save
                        .remove(&(removed.owner_tab_id, removed.session.remote_path));
                    if self.open_editors.is_empty() {
                        self.editor_window_open = false;
                        self.active_editor = 0;
                    } else if self.active_editor >= self.open_editors.len() {
                        self.active_editor = self.open_editors.len() - 1;
                    }
                }
                EditorAction::None => {}
            }
        }

        if !open_flag && self.editor_window_open {
            self.editor_window_open = false;
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_active();
            }
        }
    }

    fn show_active_terminal(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.tabs.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label("没有打开的终端，点击左上角 + 新建");
            });
            return;
        }
        let active = self.active.min(self.tabs.len() - 1);
        let full_rect = ui.max_rect();
        let allow_input = self.editing.is_none()
            && self.editing_snippet.is_none()
            && self.export_form.is_none()
            && self.preview_transcript.is_none()
            && self.pending_host_key.is_none()
            && !self.key_vault.open
            && !self.command_palette.open
            && !self.editor_window_open
            && !self.settings_open
            && !self.io_dialog_open
            && self.renaming_tab.is_none();
        let active_theme = theme::by_id(&self.settings.theme_id);
        let default_font_size = self.settings.font_size;
        let line_height = self.settings.line_height;
        let log_highlight = self.settings.log_highlight;
        let lang = self.lang();

        let mut leaves = Vec::new();
        let mut dividers = Vec::new();
        let active_pane_id;
        {
            let Some(tab) = self.tabs.get(active) else {
                return;
            };
            tab.layout
                .compute_rects(full_rect, 4.0, &mut leaves, &mut dividers);
            active_pane_id = tab.active_pane;
        }

        // Alt+Arrow pane navigation when multiple panes exist.
        if allow_input && leaves.len() > 1 {
            let nav = ui.input(|input| {
                if !input.modifiers.alt || input.modifiers.ctrl {
                    return None;
                }
                if input.key_pressed(Key::ArrowLeft) {
                    Some((-1i8, 0i8))
                } else if input.key_pressed(Key::ArrowRight) {
                    Some((1, 0))
                } else if input.key_pressed(Key::ArrowUp) {
                    Some((0, -1))
                } else if input.key_pressed(Key::ArrowDown) {
                    Some((0, 1))
                } else {
                    None
                }
            });
            if let Some((dx, dy)) = nav
                && let Some(neighbor) = layout::find_neighbor(&leaves, active_pane_id, dx, dy)
                    && let Some(tab) = self.tabs.get_mut(active) {
                        tab.active_pane = neighbor;
                        tab.focus_active();
                    }
        }

        let multi_pane = leaves.len() > 1;
        let mut newly_focused_pane: Option<u64> = None;
        let mut pending_action: Option<(u64, PaneAction)> = None;
        let mut broadcast_payload: Option<(u64, Vec<u8>)> = None;

        if let Some(tab) = self.tabs.get_mut(active) {
            let broadcast_on = multi_pane && tab.broadcast_input;
            for &(pane_id, pane_rect) in &leaves {
                let is_active = pane_id == tab.active_pane;
                let inner_rect = if multi_pane {
                    pane_rect.shrink(1.5)
                } else {
                    pane_rect
                };
                if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id) {
                    match &mut pane.state {
                        PaneState::Connecting { detail } => {
                            let detail = detail.clone();
                            let resp = ui.interact(
                                inner_rect,
                                egui::Id::unique(("pane_connecting", pane_id)),
                                Sense::click(),
                            );
                            if resp.clicked() {
                                newly_focused_pane = Some(pane_id);
                            }
                            ui.painter().rect_filled(inner_rect, CornerRadius::ZERO, active_theme.bg);
                            ui.painter().text(
                                inner_rect.center(),
                                Align2::CENTER_CENTER,
                                format!("{} {detail}…", lang.tr("正在连接", "Connecting to")),
                                FontId::proportional(14.0),
                                active_theme.fg,
                            );
                        }
                        PaneState::Failed { error } => {
                            let error = error.clone();
                            let resp = ui.interact(
                                inner_rect,
                                egui::Id::unique(("pane_failed", pane_id)),
                                Sense::click(),
                            );
                            if resp.clicked() {
                                newly_focused_pane = Some(pane_id);
                            }
                            ui.painter().rect_filled(inner_rect, CornerRadius::ZERO, active_theme.bg);
                            let palette = UiPalette::from_theme(active_theme);
                            let mut child = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(inner_rect)
                                    .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
                            );
                            child.vertical_centered(|ui| {
                                ui.add_space((inner_rect.height() * 0.35).max(12.0));
                                ui.label(
                                    RichText::new(lang.tr("连接失败", "Connection Failed"))
                                        .size(16.0)
                                        .strong()
                                        .color(palette.danger),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(&error)
                                        .size(13.0)
                                        .color(palette.text_secondary),
                                );
                                ui.add_space(12.0);
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(lang.tr("重新连接", "Reconnect"))
                                                .size(13.0)
                                                .color(Color32::WHITE),
                                        )
                                        .fill(palette.accent)
                                        .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                {
                                    pending_action = Some((pane_id, PaneAction::Reconnect));
                                }
                            });
                        }
                        PaneState::Terminal(view) => {
                            view.broadcast_buf.clear();
                            let (clicked, action) = view.show(
                                ui,
                                ctx,
                                inner_rect,
                                active_theme,
                                default_font_size,
                                line_height,
                                log_highlight,
                                lang,
                                &mut self.clipboard,
                                allow_input,
                                is_active,
                            );
                            if broadcast_on && is_active && !view.broadcast_buf.is_empty() {
                                broadcast_payload =
                                    Some((pane_id, std::mem::take(&mut view.broadcast_buf)));
                            }
                            if clicked && !is_active {
                                newly_focused_pane = Some(pane_id);
                            }
                            if action != PaneAction::None {
                                pending_action = Some((pane_id, action));
                            }
                            // Per-pane broadcast opt-out toggle (small icon in corner)
                            if broadcast_on && multi_pane {
                                let palette = UiPalette::from_theme(active_theme);
                                let btn_rect = Rect::from_min_size(
                                    Pos2::new(inner_rect.max.x - 26.0, inner_rect.max.y - 24.0),
                                    vec2(22.0, 20.0),
                                );
                                let btn_resp = ui.interact(
                                    btn_rect,
                                    egui::Id::unique(("broadcast_toggle", pane_id)),
                                    Sense::click(),
                                );
                                let is_enabled = pane.broadcast_enabled;
                                let bg = if btn_resp.hovered() {
                                    palette.hover_bg
                                } else if is_enabled {
                                    palette.accent_soft
                                } else {
                                    Color32::from_rgba_unmultiplied(0, 0, 0, 120)
                                };
                                ui.painter().rect_filled(
                                    btn_rect.shrink(2.0),
                                    CornerRadius::same(4),
                                    bg,
                                );
                                let icon_color = if is_enabled {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                };
                                ui.painter().text(
                                    btn_rect.center(),
                                    Align2::CENTER_CENTER,
                                    if is_enabled { "📢" } else { "🔇" },
                                    FontId::proportional(12.0),
                                    icon_color,
                                );
                                if btn_resp.clicked() {
                                    pane.broadcast_enabled = !pane.broadcast_enabled;
                                }
                                if btn_resp.hovered() {
                                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                            }
                        }
                    }
                }

                if multi_pane {
                    let palette = UiPalette::from_theme(active_theme);
                    let border_color = if broadcast_on {
                        palette.warning
                    } else if is_active {
                        palette.accent
                    } else {
                        palette.border_subtle
                    };
                    let width = if is_active || broadcast_on { 1.5 } else { 1.0 };
                    ui.painter().rect_stroke(
                        pane_rect,
                        CornerRadius::ZERO,
                        Stroke::new(width, border_color),
                        egui::StrokeKind::Inside,
                    );
                }
            }

            if let Some((src_pane, bytes)) = broadcast_payload {
                for pane in &mut tab.panes {
                    if pane.id != src_pane && pane.broadcast_enabled
                        && let PaneState::Terminal(view) = &mut pane.state
                    {
                        view.session.write(&bytes);
                    }
                }
            }

            // Interactive draggable split dividers
            let div_palette = UiPalette::from_theme(active_theme);
            for div in &dividers {
                let div_id = egui::Id::unique(("split_divider", tab.id, div.split_id));
                let resp = ui.interact(div.rect.expand(2.0), div_id, Sense::drag());
                let hovered_or_dragged = resp.hovered() || resp.dragged();
                if hovered_or_dragged {
                    ctx.set_cursor_icon(match div.dir {
                        SplitDir::Horizontal => egui::CursorIcon::ResizeHorizontal,
                        SplitDir::Vertical => egui::CursorIcon::ResizeVertical,
                    });
                }
                let fill = if hovered_or_dragged {
                    div_palette.accent
                } else {
                    div_palette.border
                };
                ui.painter().rect_filled(div.rect, CornerRadius::ZERO, fill);

                if resp.dragged()
                    && let Some(pointer) = resp.interact_pointer_pos() {
                        let new_ratio = match div.dir {
                            SplitDir::Horizontal => {
                                (pointer.x - div.container.min.x) / div.container.width().max(1.0)
                            }
                            SplitDir::Vertical => {
                                (pointer.y - div.container.min.y) / div.container.height().max(1.0)
                            }
                        };
                        tab.layout.set_ratio(div.split_id, new_ratio);
                        ctx.request_repaint();
                    }
            }

            if let Some(pane_id) = newly_focused_pane {
                tab.active_pane = pane_id;
                tab.focus_active();
            }
        }

        if let Some((pane_id, action)) = pending_action {
            match action {
                PaneAction::Split(dir) => self.split_pane(ctx, active, pane_id, dir),
                PaneAction::ClosePane => self.close_pane(active, pane_id),
                PaneAction::ExportTranscript => self.open_export_transcript(),
                PaneAction::CopyAiDebug => self.copy_ai_debug_context(ctx, active, pane_id),
                PaneAction::ToggleAutoRecord => self.toggle_pane_auto_record(active, pane_id),
                PaneAction::Reconnect => {
                    if let Some(pane) = self
                        .tabs
                        .get_mut(active)
                        .and_then(|tab| tab.panes.iter_mut().find(|p| p.id == pane_id))
                    {
                        pane.auto_reconnect.attempts = 0;
                        pane.auto_reconnect.next_at = None;
                        pane.auto_reconnect.cancelled = false;
                        if let PaneState::Terminal(view) = &mut pane.state {
                            view.reconnect_note = None;
                        }
                    }
                    self.reconnect_pane(ctx, active, pane_id);
                }
                PaneAction::CancelAutoReconnect => {
                    if let Some(pane) = self
                        .tabs
                        .get_mut(active)
                        .and_then(|tab| tab.panes.iter_mut().find(|p| p.id == pane_id))
                    {
                        pane.auto_reconnect.cancelled = true;
                        pane.auto_reconnect.next_at = None;
                        if let PaneState::Terminal(view) = &mut pane.state {
                            view.reconnect_note = None;
                        }
                    }
                }
                PaneAction::OpenUrl(url) => match highlight::open_url_in_browser(&url) {
                    Ok(()) => {
                        self.status = format!("{} {url}", lang.tr("已打开链接:", "Opened URL:"));
                    }
                    Err(e) => {
                        self.status = e;
                    }
                },
                PaneAction::None => {}
            }
        }
    }

    fn copy_ai_debug_context(&mut self, ctx: &egui::Context, tab_idx: usize, pane_id: u64) {
        let lang = self.lang();
        let Some(tab) = self.tabs.get(tab_idx) else {
            return;
        };
        let Some(pane) = tab.panes.iter().find(|p| p.id == pane_id) else {
            return;
        };
        let PaneState::Terminal(view) = &pane.state else {
            return;
        };
        let Ok(term) = view.session.term.lock() else {
            return;
        };
        let Some(selected) = term.selection_to_string().filter(|s| !s.trim().is_empty()) else {
            self.status = lang
                .tr("请先选中一段报错或终端输出", "Select some terminal output first")
                .to_owned();
            return;
        };
        let recent_lines = transcript::extract_lines(&term);
        let source = if view.session.ssh_handle().is_some() {
            "SSH"
        } else {
            "本地终端"
        };
        let prompt = transcript::build_debug_prompt(&tab.title, source, &selected, &recent_lines);
        ctx.output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(prompt)));
        self.status = lang
            .tr(
                "已复制 AI 排障上下文，可直接粘贴给 AI Agent",
                "Copied AI debug context to clipboard",
            )
            .to_owned();
    }

    fn toggle_pane_auto_record(&mut self, tab_idx: usize, pane_id: u64) {
        let lang = self.lang();
        let dir = transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            let title = tab.title.clone();
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id)
                && let PaneState::Terminal(view) = &mut pane.state
            {
                view.auto_record = !view.auto_record;
                if view.auto_record {
                    let _ = view.maybe_flush_auto_record(&dir, &title, true);
                    self.transcripts_loaded = false;
                    let name = view
                        .auto_record_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("auto_session.md");
                    self.status = format!(
                        "{} {name}",
                        lang.tr("已开启自动持续沉淀：", "Auto-recording to:")
                    );
                } else {
                    self.status = lang
                        .tr("已关闭当前窗格自动持续沉淀", "Auto-recording paused")
                        .to_owned();
                }
            }
        }
    }

    fn toggle_active_broadcast(&mut self) {
        let lang = self.lang();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if tab.panes.len() <= 1 {
                self.status = lang
                    .tr(
                        "请先分屏（至少 2 个窗格）再开启同步输入",
                        "Split into 2+ panes to use Broadcast Input",
                    )
                    .to_owned();
                return;
            }
            tab.broadcast_input = !tab.broadcast_input;
            self.status = if tab.broadcast_input {
                lang.tr(
                    "已开启多窗格同步输入（按键将同步发送到当前标签页所有窗格）",
                    "Broadcast Input ON (keystrokes sent to all panes)",
                )
                .to_owned()
            } else {
                lang.tr("已关闭多窗格同步输入", "Broadcast Input OFF").to_owned()
            };
        }
    }

    fn flush_auto_records(&mut self) {
        let dir = transcript::resolve_transcript_dir(self.settings.transcript_dir.as_deref());
        let mut any_written = false;
        for tab in &mut self.tabs {
            let title = tab.title.clone();
            for pane in &mut tab.panes {
                if let PaneState::Terminal(view) = &mut pane.state
                    && let Ok(true) = view.maybe_flush_auto_record(&dir, &title, false)
                {
                    any_written = true;
                }
            }
        }
        if any_written {
            self.transcripts_loaded = false;
        }
    }

    fn show_settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }

        let mut open = self.settings_open;
        let mut close_clicked = false;
        let mut theme_changed = false;
        let mut fonts_changed = false;
        let mut font_size_changed = false;
        let mut settings_changed = false;
        let mut reset_defaults = false;

        let lang = self.lang();
        let palette = self.current_palette();
        egui::Window::new(lang.tr("设置", "Settings"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        // Interface language
                        ui.label(lang.tr("界面语言", "Language"));
                        egui::ComboBox::from_id_salt("settings_lang_combo")
                            .selected_text(lang.display_name())
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for candidate in [Lang::Zh, Lang::En] {
                                    if ui
                                        .selectable_label(lang == candidate, candidate.display_name())
                                        .clicked()
                                    {
                                        self.settings.language = candidate.code().to_owned();
                                        settings_changed = true;
                                    }
                                }
                            });
                        ui.end_row();

                        // Theme picker
                        ui.label(lang.tr("配色主题", "Theme"));
                        ui.vertical(|ui| {
                            let current = theme::by_id(&self.settings.theme_id);
                            egui::ComboBox::from_id_salt("settings_theme_combo")
                                .selected_text(current.name)
                                .width(220.0)
                                .show_ui(ui, |ui| {
                                    for t in theme::all() {
                                        if ui
                                            .selectable_label(
                                                self.settings.theme_id == t.id,
                                                t.name,
                                            )
                                            .clicked()
                                        {
                                            self.settings.theme_id = t.id.to_owned();
                                            theme_changed = true;
                                            settings_changed = true;
                                        }
                                    }
                                });

                            // Color swatch preview
                            let preview = theme::by_id(&self.settings.theme_id);
                            ui.horizontal(|ui| {
                                let swatches = [
                                    preview.bg,
                                    preview.fg,
                                    preview.ansi[1],
                                    preview.ansi[2],
                                    preview.ansi[3],
                                    preview.ansi[4],
                                    preview.ansi[5],
                                    preview.ansi[6],
                                ];
                                for color in swatches {
                                    let (swatch_rect, _) = ui.allocate_exact_size(
                                        vec2(18.0, 12.0),
                                        Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        swatch_rect,
                                        CornerRadius::same(2),
                                        color,
                                    );
                                    ui.painter().rect_stroke(
                                        swatch_rect,
                                        CornerRadius::same(2),
                                        Stroke::new(0.5, Color32::from_gray(110)),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                            });
                        });
                        ui.end_row();

                        // Font size
                        ui.label(lang.tr("默认字号", "Default Font Size"));
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Slider::new(
                                        &mut self.settings.font_size,
                                        MIN_FONT_SIZE..=MAX_FONT_SIZE,
                                    )
                                    .step_by(1.0)
                                    .suffix(" px"),
                                )
                                .changed()
                            {
                                font_size_changed = true;
                                settings_changed = true;
                            }
                            if ui.small_button(lang.tr("默认", "Reset")).clicked() {
                                self.settings.font_size = DEFAULT_FONT_SIZE;
                                font_size_changed = true;
                                settings_changed = true;
                            }
                        });
                        ui.end_row();

                        // Line height
                        ui.label(lang.tr("行高倍率", "Line Height"));
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Slider::new(
                                        &mut self.settings.line_height,
                                        MIN_LINE_HEIGHT..=MAX_LINE_HEIGHT,
                                    )
                                    .step_by(0.05)
                                    .fixed_decimals(2),
                                )
                                .changed()
                            {
                                settings_changed = true;
                            }
                            if ui.small_button(lang.tr("默认", "Reset")).clicked() {
                                self.settings.line_height = DEFAULT_LINE_HEIGHT;
                                settings_changed = true;
                            }
                        });
                        ui.end_row();

                        // Font filter
                        ui.label(lang.tr("筛选字体", "Filter Fonts"));
                        ui.add(
                            TextEdit::singleline(&mut self.font_filter)
                                .desired_width(220.0)
                                .hint_text(lang.tr(
                                    "输入关键字筛选下方系统字体…",
                                    "Type keyword to filter system fonts…",
                                )),
                        );
                        ui.end_row();

                        let filter_lower = self.font_filter.trim().to_lowercase();
                        let auto_text = lang.tr("自动（推荐）", "Auto (Recommended)");

                        // Monospace font
                        ui.label(lang.tr("等宽字体", "Monospace Font"));
                        let mono_label = self
                            .settings
                            .mono_font
                            .as_deref()
                            .unwrap_or(auto_text);
                        egui::ComboBox::from_id_salt("settings_mono_font_combo")
                            .selected_text(mono_label)
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        self.settings.mono_font.is_none(),
                                        auto_text,
                                    )
                                    .clicked()
                                {
                                    self.settings.mono_font = None;
                                    fonts_changed = true;
                                    settings_changed = true;
                                }
                                for name in &self.available_fonts {
                                    if !filter_lower.is_empty()
                                        && !name.to_lowercase().contains(&filter_lower)
                                    {
                                        continue;
                                    }
                                    let selected =
                                        self.settings.mono_font.as_deref() == Some(name.as_str());
                                    if ui.selectable_label(selected, name).clicked() {
                                        self.settings.mono_font = Some(name.clone());
                                        fonts_changed = true;
                                        settings_changed = true;
                                    }
                                }
                            });
                        ui.end_row();

                        // CJK fallback font
                        ui.label(lang.tr("中文回退字体", "CJK Fallback Font"));
                        let cjk_label = self
                            .settings
                            .cjk_font
                            .as_deref()
                            .unwrap_or(auto_text);
                        egui::ComboBox::from_id_salt("settings_cjk_font_combo")
                            .selected_text(cjk_label)
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        self.settings.cjk_font.is_none(),
                                        auto_text,
                                    )
                                    .clicked()
                                {
                                    self.settings.cjk_font = None;
                                    fonts_changed = true;
                                    settings_changed = true;
                                }
                                for name in &self.available_fonts {
                                    if !filter_lower.is_empty()
                                        && !name.to_lowercase().contains(&filter_lower)
                                    {
                                        continue;
                                    }
                                    let selected =
                                        self.settings.cjk_font.as_deref() == Some(name.as_str());
                                    if ui.selectable_label(selected, name).clicked() {
                                        self.settings.cjk_font = Some(name.clone());
                                        fonts_changed = true;
                                        settings_changed = true;
                                    }
                                }
                            });
                        ui.end_row();

                        // Default shell
                        ui.label(lang.tr("默认本地 Shell", "Default Local Shell"));
                        let shell_edit = ui.add(
                            TextEdit::singleline(&mut self.shell_draft)
                                .desired_width(220.0)
                                .hint_text(lang.tr(
                                    "留空使用系统默认 Shell",
                                    "Leave empty for system default shell",
                                )),
                        );
                        if shell_edit.changed() {
                            let trimmed = self.shell_draft.trim();
                            self.settings.default_shell = if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed.to_owned())
                            };
                            settings_changed = true;
                        }
                        ui.end_row();

                        // Transcript directory
                        ui.label(lang.tr("记录沉淀目录", "Transcript Directory"));
                        let tdir_edit = ui.add(
                            TextEdit::singleline(&mut self.transcript_dir_draft)
                                .desired_width(220.0)
                                .hint_text(lang.tr(
                                    "留空默认 Documents/rust-term-sessions",
                                    "Default: Documents/rust-term-sessions",
                                )),
                        );
                        if tdir_edit.changed() {
                            let trimmed = self.transcript_dir_draft.trim();
                            self.settings.transcript_dir = if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed.to_owned())
                            };
                            self.transcripts_loaded = false;
                            settings_changed = true;
                        }
                        ui.end_row();

                        // Auto-record default
                        ui.label(lang.tr("自动持续沉淀", "Auto-Record Sessions"));
                        if ui
                            .checkbox(
                                &mut self.settings.auto_record,
                                lang.tr(
                                    "新会话默认实时落盘记录（防断线丢上下文）",
                                    "Continuously save transcripts for new sessions",
                                ),
                            )
                            .changed()
                        {
                            settings_changed = true;
                        }
                        ui.end_row();

                        // Log keyword highlight
                        ui.label(lang.tr("日志关键词高亮", "Log Keyword Highlight"));
                        if ui
                            .checkbox(
                                &mut self.settings.log_highlight,
                                lang.tr(
                                    "自动着色 ERROR / WARN / OK 等日志关键字",
                                    "Colorize ERROR / WARN / OK keywords automatically",
                                ),
                            )
                            .changed()
                        {
                            settings_changed = true;
                        }
                        ui.end_row();

                        // SSH auto reconnect
                        ui.label(lang.tr("SSH 断线自动重连", "SSH Auto-Reconnect"));
                        if ui
                            .checkbox(
                                &mut self.settings.ssh_auto_reconnect,
                                lang.tr(
                                    "SSH 连接意外断开后按退避间隔自动重连（最多 5 次）",
                                    "Reconnect dropped SSH sessions with backoff (up to 5 tries)",
                                ),
                            )
                            .changed()
                        {
                            settings_changed = true;
                            let enabled = self.settings.ssh_auto_reconnect;
                            for tab in &mut self.tabs {
                                for pane in &mut tab.panes {
                                    apply_auto_reconnect_switch(&mut pane.auto_reconnect, enabled);
                                }
                            }
                        }
                        ui.end_row();

                        // Scrollback buffer size (memory vs history trade-off)
                        ui.label(lang.tr("终端回滚缓冲", "Terminal Scrollback"));
                        ui.vertical(|ui| {
                            let current = self.settings.scrollback_lines;
                            egui::ComboBox::from_id_salt("scrollback_lines_combo")
                                .selected_text(format!("{current} 行"))
                                .show_ui(ui, |ui| {
                                    for &lines in &[2_000usize, 5_000, 10_000, 25_000, 50_000] {
                                        if ui
                                            .selectable_value(
                                                &mut self.settings.scrollback_lines,
                                                lines,
                                                format!("{lines} 行"),
                                            )
                                            .changed()
                                        {
                                            settings_changed = true;
                                        }
                                    }
                                });
                            ui.label(
                                RichText::new(lang.tr(
                                    "每窗格保留的历史行数；越大越占内存，仅对之后新开的会话生效",
                                    "History rows kept per pane; larger uses more memory, applies to new sessions",
                                ))
                                .size(10.5)
                                .color(palette.text_muted),
                            );
                        });
                        ui.end_row();
                    });

                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{}{}",
                        lang.tr("配置文件：", "Config: "),
                        settings::settings_path().display()
                    ))
                    .small()
                    .weak(),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button(lang.tr("恢复默认设置", "Reset Defaults")).clicked() {
                        reset_defaults = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(lang.tr("关闭", "Close")).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        if close_clicked {
            open = false;
        }
        if reset_defaults {
            self.settings = Settings::default();
            self.shell_draft.clear();
            self.transcript_dir_draft.clear();
            self.transcripts_loaded = false;
            self.font_filter.clear();
            theme_changed = true;
            fonts_changed = true;
            font_size_changed = true;
            settings_changed = true;
        }
        if theme_changed {
            self.apply_visuals(ctx);
        }
        if fonts_changed {
            fonts::install(
                ctx,
                self.settings.mono_font.as_deref(),
                self.settings.cjk_font.as_deref(),
            );
        }
        if font_size_changed {
            self.apply_default_font_size_to_all_panes();
        }
        if settings_changed {
            self.persist_settings();
            ctx.request_repaint();
        }
        if self.settings_open && !open
            && let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_active();
            }
        self.settings_open = open;
    }
    fn show_status_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &UiPalette) {
        let lang = self.lang();
        let active_tab = self.tabs.get(self.active);
        let is_ssh_tab = active_tab.is_some_and(|t| t.ssh_handle().is_some());
        let is_multi_pane = active_tab.is_some_and(|t| t.panes.len() > 1);
        let broadcast_on = active_tab.is_some_and(|t| t.broadcast_input && t.panes.len() > 1);
        let active_pane_id = active_tab.map(|t| t.active_pane);
        let active_auto_rec = active_tab
            .and_then(|t| t.active_terminal_ref())
            .is_some_and(|v| v.auto_record);
        let server_stats = active_tab
            .and_then(|t| t.monitor.as_ref())
            .and_then(|m| m.stats.clone());
        let server_history = if self.monitor_enabled && is_ssh_tab {
            active_tab
                .and_then(|t| t.monitor.as_ref())
                .map(|m| m.history.clone())
        } else {
            None
        };
        let (dot_color, session_info, dims_info) = match active_tab {
            Some(tab) => match tab.active_pane_ref().map(|p| &p.state) {
                Some(PaneState::Terminal(view)) => {
                    let exited = view.session.exited.load(Ordering::SeqCst);
                    let kind = if view.session.ssh_handle().is_some() {
                        "SSH"
                    } else {
                        "本地"
                    };
                    let dot = if exited {
                        palette.text_muted
                    } else {
                        palette.success
                    };
                    let status_suffix = if exited { " · 已退出" } else { "" };
                    (
                        dot,
                        format!("{} ({kind}{status_suffix})", tab.title),
                        format!("{}×{}  ·  {:.0}px", view.cols, view.rows, view.font_size),
                    )
                }
                Some(PaneState::Connecting { detail }) => {
                    (palette.warning, format!("连接中: {detail}"), String::new())
                }
                Some(PaneState::Failed { .. }) => {
                    (palette.danger, format!("{} · 连接失败", tab.title), String::new())
                }
                None => (palette.text_muted, "空闲".to_owned(), String::new()),
            },
            None => (palette.text_muted, "无活动终端".to_owned(), String::new()),
        };

        let mut toggle_monitor = false;
        let mut reopen_editor_flag = false;
        let mut toggle_rec = false;
        let mut toggle_broadcast = false;
        let mut open_palette = false;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (dot_rect, _) = ui.allocate_exact_size(vec2(7.0, 7.0), Sense::hover());
            ui.painter()
                .circle_filled(dot_rect.center(), 3.0, dot_color);
            ui.label(
                RichText::new(session_info)
                    .size(11.5)
                    .color(palette.text_secondary),
            );
            if !dims_info.is_empty() {
                ui.label(
                    RichText::new(dims_info)
                        .size(11.0)
                        .color(palette.text_muted),
                );
            }
            if !self.open_editors.is_empty() {
                let dirty_cnt = self.open_editors.iter().filter(|o| o.session.is_dirty()).count();
                let label = if dirty_cnt > 0 {
                    format!("● 编辑器 {} · {} 未存", self.open_editors.len(), dirty_cnt)
                } else {
                    format!("编辑器 {}", self.open_editors.len())
                };
                let col = if dirty_cnt > 0 { palette.warning } else { palette.accent };
                if ui
                    .add(
                        egui::Button::new(RichText::new(label).size(10.5).color(col).strong())
                            .fill(ui_style::with_alpha(col, if palette.is_light { 22 } else { 30 }))
                            .stroke(Stroke::new(1.0, ui_style::with_alpha(col, 70)))
                            .corner_radius(CornerRadius::same(9))
                            .min_size(vec2(0.0, 18.0)),
                    )
                    .on_hover_text("恢复打开远程文件编辑器窗口（远程文件在线编辑）")
                    .clicked()
                {
                    reopen_editor_flag = true;
                }
                ui_style::toolbar_divider(ui, palette);
            }
            if active_pane_id.is_some() {
                let rec_text = if active_auto_rec { "● REC" } else { "○ REC" };
                let rec_color = if active_auto_rec {
                    palette.danger
                } else {
                    palette.text_muted
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(rec_text).size(10.5).color(rec_color))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .min_size(vec2(0.0, 18.0)),
                    )
                    .on_hover_text(lang.tr(
                        "点击开关当前窗格自动持续沉淀（实时保存 Markdown 记录）",
                        "Toggle continuous auto-recording for active pane",
                    ))
                    .clicked()
                {
                    toggle_rec = true;
                }
            }
            if is_multi_pane {
                let bc_label = if broadcast_on {
                    lang.tr("● 同步输入", "● Broadcast")
                } else {
                    lang.tr("○ 同步输入", "○ Broadcast")
                };
                let bc_color = if broadcast_on {
                    palette.warning
                } else {
                    palette.text_muted
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(bc_label).size(10.5).color(bc_color))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .min_size(vec2(0.0, 18.0)),
                    )
                    .on_hover_text(lang.tr(
                        "多窗格同步输入：按键同时发送到当前标签页所有窗格",
                        "Broadcast keystrokes to all panes in current tab",
                    ))
                    .clicked()
                {
                    toggle_broadcast = true;
                }
            }
            if !self.status.is_empty() {
                ui_style::toolbar_divider(ui, palette);
                ui.label(
                    RichText::new(&self.status)
                        .size(11.5)
                        .color(palette.accent),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(if cfg!(target_os = "macos") {
                                lang.tr("⌘K 命令面板", "⌘K Palette")
                            } else {
                                lang.tr("Ctrl+K 命令面板", "Ctrl+K Palette")
                            })
                            .size(10.5)
                            .color(palette.text_muted),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .min_size(vec2(0.0, 18.0)),
                    )
                    .on_hover_text(lang.tr(
                        "打开全局命令面板 (Ctrl+K / Ctrl+Shift+P)",
                        "Open Command Palette (Ctrl+K / Ctrl+Shift+P)",
                    ))
                    .clicked()
                {
                    open_palette = true;
                }
                if is_ssh_tab {
                    let mon_label = if self.monitor_enabled {
                        "监控 开"
                    } else {
                        "监控 关"
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(mon_label)
                                    .size(10.5)
                                    .color(if self.monitor_enabled {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    }),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .min_size(vec2(0.0, 18.0)),
                        )
                        .on_hover_text("开关远程 Linux 服务器实时状态监控")
                        .clicked()
                    {
                        toggle_monitor = true;
                    }

                    if self.monitor_enabled
                        && let Some(stats) = &server_stats {
                            let level_color = |pct: f32| {
                                if pct >= 85.0 {
                                    palette.danger
                                } else if pct >= 60.0 {
                                    palette.warning
                                } else {
                                    palette.success
                                }
                            };
                            if let Some(load) = stats.load_1m {
                                ui.label(
                                    RichText::new(format!("LOAD {load:.2}"))
                                        .size(10.5)
                                        .color(palette.text_muted),
                                );
                            }
                            if let (Some(rx), Some(tx)) = (stats.net_rx_bps, stats.net_tx_bps) {
                                ui.label(
                                    RichText::new(format!(
                                        "↓{} ↑{}",
                                        monitor::format_rate(rx),
                                        monitor::format_rate(tx)
                                    ))
                                    .size(10.5)
                                    .color(palette.text_secondary),
                                );
                            }
                            if let Some(disk) = stats.disk_pct {
                                ui.label(
                                    RichText::new(format!("DISK {disk}%"))
                                        .size(10.5)
                                        .color(level_color(disk as f32)),
                                );
                            }
                            if let Some(mem_pct) = stats.mem_pct() {
                                ui.label(
                                    RichText::new(format!(
                                        "MEM {mem_pct:.0}% ({}/{})",
                                        monitor::format_kb_as_gb(stats.mem_used_kb),
                                        monitor::format_kb_as_gb(stats.mem_total_kb)
                                    ))
                                    .size(10.5)
                                    .color(level_color(mem_pct)),
                                );
                            }
                            if let Some(cpu) = stats.cpu_pct {
                                ui.label(
                                    RichText::new(format!("CPU {cpu:.0}%"))
                                        .size(10.5)
                                        .strong()
                                        .color(level_color(cpu)),
                                );
                            }
                            if let Some(warn) = monitor::MonitorHistory::warning(stats) {
                                ui.label(
                                    RichText::new(format!("⚠ {warn}"))
                                        .size(10.5)
                                        .strong()
                                        .color(palette.danger),
                                )
                                .on_hover_text("CPU / 内存 / 磁盘使用率超过 90% 阈值");
                            }
                            if let Some(hist) = &server_history {
                                if hist.cpu.len() >= 2 {
                                    ui.label(RichText::new("CPU").size(9.5).color(palette.text_muted));
                                    paint_sparkline(ui, &hist.cpu, 100.0, palette.accent, palette);
                                }
                                if hist.mem.len() >= 2 {
                                    ui.label(RichText::new("MEM").size(9.5).color(palette.text_muted));
                                    paint_sparkline(ui, &hist.mem, 100.0, palette.warning, palette);
                                }
                            }
                        }
                } else {
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  Ctrl+Shift+F 搜索  ·  Ctrl+Shift+S 沉淀",
                            self.current_theme().name
                        ))
                        .size(11.0)
                        .color(palette.text_muted),
                    );
                }
            });
        });

        if reopen_editor_flag && !self.open_editors.is_empty() {
            self.editor_window_open = true;
            let idx = self.active_editor.min(self.open_editors.len() - 1);
            let session = &mut self.open_editors[idx].session;
            session.focus_code_once = true;
            session.last_focus_target = 0;
            session.search_focus = false;
            session.goto_focus = false;
        }
        if toggle_rec && let Some(pid) = active_pane_id {
            self.toggle_pane_auto_record(self.active, pid);
        }
        if toggle_broadcast {
            self.toggle_active_broadcast();
        }
        if open_palette {
            self.open_command_palette();
        }
        if toggle_monitor {
            self.monitor_enabled = !self.monitor_enabled;
            if !self.monitor_enabled {
                for tab in &mut self.tabs {
                    tab.monitor = None;
                }
            } else {
                let tx = self.monitor_tx.clone();
                for tab in &mut self.tabs {
                    if tab.monitor.is_none()
                        && let Some(handle) = tab.ssh_handle() {
                            tab.monitor = Some(TabMonitor::start(
                                handle,
                                tab.id,
                                tx.clone(),
                                ctx.clone(),
                            ));
                        }
                }
            }
        }
    }

    fn open_command_palette(&mut self) {
        self.command_palette.open = true;
        self.command_palette.query.clear();
        self.command_palette.selected = 0;
        self.command_palette.focus_input = true;
    }

    fn build_palette_items(&self) -> Vec<PaletteItem> {
        let lang = self.lang();
        let mut items = Vec::new();

        for (idx, p) in self.profiles.iter().enumerate() {
            let sub = match &p.kind {
                SessionKind::Local { .. } => lang.tr("本地会话", "Local Session").to_owned(),
                SessionKind::Ssh {
                    host,
                    port,
                    username,
                    ..
                } => format!("SSH · {username}@{host}:{port}"),
            };
            items.push(PaletteItem {
                title: format!("{} {}", lang.tr("连接会话:", "Connect:"), p.name),
                subtitle: sub.clone(),
                keywords: format!("{} {} session ssh connect", p.name, sub).to_lowercase(),
                action: PaletteAction::OpenProfile(idx),
            });
        }

        for (idx, s) in self.snippets.iter().enumerate() {
            items.push(PaletteItem {
                title: format!("{} {}", lang.tr("执行片段:", "Run Snippet:"), s.name),
                subtitle: s.command.clone(),
                keywords: format!("{} {} snippet run", s.name, s.command).to_lowercase(),
                action: PaletteAction::RunSnippet(idx),
            });
        }

        items.push(PaletteItem {
            title: lang.tr("新建本地终端", "New Local Terminal").to_owned(),
            subtitle: "Ctrl+Shift+T".to_owned(),
            keywords: "new local terminal tab shell".to_owned(),
            action: PaletteAction::NewLocal,
        });
        items.push(PaletteItem {
            title: lang.tr("向右分屏", "Split Pane Right").to_owned(),
            subtitle: "Ctrl+Shift+D".to_owned(),
            keywords: "split horizontal right pane".to_owned(),
            action: PaletteAction::Split(SplitDir::Horizontal),
        });
        items.push(PaletteItem {
            title: lang.tr("向下分屏", "Split Pane Down").to_owned(),
            subtitle: "Ctrl+Shift+E".to_owned(),
            keywords: "split vertical down pane".to_owned(),
            action: PaletteAction::Split(SplitDir::Vertical),
        });
        items.push(PaletteItem {
            title: lang
                .tr("开关多窗格同步输入", "Toggle Broadcast Input")
                .to_owned(),
            subtitle: lang
                .tr("向当前标签页所有窗格同步发送按键", "Send input to all panes")
                .to_owned(),
            keywords: "broadcast sync input multi pane 同步".to_owned(),
            action: PaletteAction::ToggleBroadcast,
        });
        items.push(PaletteItem {
            title: lang
                .tr("开关自动持续沉淀 (REC)", "Toggle Auto-Recording (REC)")
                .to_owned(),
            subtitle: lang
                .tr("实时落盘保存当前窗格 Markdown 记录", "Save transcript continuously")
                .to_owned(),
            keywords: "auto record transcript rec ai 沉淀".to_owned(),
            action: PaletteAction::ToggleAutoRecord,
        });
        items.push(PaletteItem {
            title: lang
                .tr("开关日志关键词高亮", "Toggle Log Keyword Highlight")
                .to_owned(),
            subtitle: "ERROR / WARN / OK".to_owned(),
            keywords: "log highlight error warn ok color 日志 高亮".to_owned(),
            action: PaletteAction::ToggleLogHighlight,
        });
        items.push(PaletteItem {
            title: lang
                .tr("导出会话记录（AI 续接）", "Export Session Transcript")
                .to_owned(),
            subtitle: "Ctrl+Shift+S".to_owned(),
            keywords: "export transcript markdown ai agent 导出 沉淀".to_owned(),
            action: PaletteAction::ExportTranscript,
        });
        items.push(PaletteItem {
            title: lang.tr("打开 / 关闭 SFTP 面板", "Toggle SFTP Panel").to_owned(),
            subtitle: lang.tr("仅限 SSH 会话", "SSH sessions only").to_owned(),
            keywords: "sftp file transfer upload download 文件".to_owned(),
            action: PaletteAction::ToggleSftp,
        });
        items.push(PaletteItem {
            title: lang
                .tr("切换界面语言 (中文 / English)", "Switch Language (中文 / English)")
                .to_owned(),
            subtitle: lang.display_name().to_owned(),
            keywords: "language i18n english chinese 语言 中英文".to_owned(),
            action: PaletteAction::ToggleLanguage,
        });
        items.push(PaletteItem {
            title: lang
                .tr("管理 SSH 私钥库（上传 / 保存密钥）", "Manage SSH Key Vault")
                .to_owned(),
            subtitle: lang.tr("导入 .pem / id_ed25519 或粘贴私钥", "Upload or paste SSH keys").to_owned(),
            keywords: "ssh key pem vault upload import private 密钥 私钥 上传 保存".to_owned(),
            action: PaletteAction::OpenKeyVault,
        });
        items.push(PaletteItem {
            title: lang.tr("打开设置", "Open Settings").to_owned(),
            subtitle: "Ctrl+,".to_owned(),
            keywords: "settings preferences font theme 设置".to_owned(),
            action: PaletteAction::OpenSettings,
        });

        for t in theme::all() {
            items.push(PaletteItem {
                title: format!("{} {}", lang.tr("切换主题:", "Theme:"), t.name),
                subtitle: t.id.to_owned(),
                keywords: format!("theme color {} {} 主题", t.name, t.id).to_lowercase(),
                action: PaletteAction::SwitchTheme(t.id),
            });
        }

        items
    }

    fn show_command_palette(&mut self, ctx: &egui::Context) {
        if !self.command_palette.open {
            return;
        }
        let palette = self.current_palette();
        let lang = self.lang();
        let all_items = self.build_palette_items();
        let query_lower = self.command_palette.query.trim().to_lowercase();
        let filtered: Vec<&PaletteItem> = all_items
            .iter()
            .filter(|item| {
                if query_lower.is_empty() {
                    return true;
                }
                query_lower.split_whitespace().all(|tok| {
                    item.title.to_lowercase().contains(tok)
                        || item.subtitle.to_lowercase().contains(tok)
                        || item.keywords.contains(tok)
                })
            })
            .collect();

        if !filtered.is_empty() && self.command_palette.selected >= filtered.len() {
            self.command_palette.selected = filtered.len() - 1;
        } else if filtered.is_empty() {
            self.command_palette.selected = 0;
        }

        let mut close = false;
        let mut chosen_action: Option<PaletteAction> = None;

        let (key_up, key_down, key_enter, key_esc) = ctx.input(|i| {
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Escape),
            )
        });
        if key_esc {
            close = true;
        } else if key_up && !filtered.is_empty() {
            self.command_palette.selected = if self.command_palette.selected == 0 {
                filtered.len() - 1
            } else {
                self.command_palette.selected - 1
            };
        } else if key_down && !filtered.is_empty() {
            self.command_palette.selected = (self.command_palette.selected + 1) % filtered.len();
        } else if key_enter && let Some(item) = filtered.get(self.command_palette.selected) {
            chosen_action = Some(item.action.clone());
            close = true;
        }

        egui::Window::new("command_palette")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_TOP, [0.0, 64.0])
            .min_width(480.0)
            .max_width(480.0)
            .frame(
                egui::Frame::popup(&ctx.global_style())
                    .fill(palette.surface_bg)
                    .stroke(Stroke::new(1.0, palette.accent))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                let edit = ui.add(
                    TextEdit::singleline(&mut self.command_palette.query)
                        .desired_width(ui.available_width())
                        .hint_text(lang.tr(
                            "输入关键字搜索会话、片段、主题或命令… (Esc 关闭)",
                            "Search sessions, snippets, themes, or commands… (Esc to close)",
                        )),
                );
                if self.command_palette.focus_input {
                    edit.request_focus();
                    self.command_palette.focus_input = false;
                }
                if edit.changed() {
                    self.command_palette.selected = 0;
                }
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        if filtered.is_empty() {
                            ui.label(
                                RichText::new(lang.tr("没有匹配的命令", "No matching commands"))
                                    .color(palette.text_muted),
                            );
                        } else {
                            for (idx, item) in filtered.iter().enumerate() {
                                let is_sel = idx == self.command_palette.selected;
                                let bg = if is_sel {
                                    palette.accent_soft
                                } else {
                                    Color32::TRANSPARENT
                                };
                                let resp = egui::Frame::NONE
                                    .fill(bg)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(egui::Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&item.title)
                                                    .size(13.0)
                                                    .color(palette.text_primary),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(&item.subtitle)
                                                            .size(11.0)
                                                            .color(palette.text_muted),
                                                    );
                                                },
                                            );
                                        });
                                    })
                                    .response
                                    .interact(Sense::click());
                                if resp.hovered() {
                                    self.command_palette.selected = idx;
                                }
                                if resp.clicked() {
                                    chosen_action = Some(item.action.clone());
                                    close = true;
                                }
                            }
                        }
                    });
            });

        if close {
            self.command_palette.open = false;
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_active();
            }
        }
        if let Some(action) = chosen_action {
            match action {
                PaletteAction::OpenProfile(idx) => {
                    if let Some(p) = self.profiles.get(idx).cloned() {
                        self.open_profile(ctx, &p);
                    }
                }
                PaletteAction::RunSnippet(idx) => {
                    if let Some(s) = self.snippets.get(idx).cloned() {
                        let mut payload = s.command.clone();
                        if s.auto_enter {
                            payload.push('\r');
                        }
                        if let Some(tab) = self.tabs.get_mut(self.active) {
                            if tab.broadcast_input && tab.panes.len() > 1 {
                                for pane in &mut tab.panes {
                                    if let PaneState::Terminal(view) = &mut pane.state {
                                        view.session.write(payload.as_bytes());
                                    }
                                }
                            } else if let Some(view) = tab.active_terminal_mut() {
                                view.session.write(payload.as_bytes());
                            }
                            tab.focus_active();
                        }
                        self.status = format!("{} {}", lang.tr("已发送片段:", "Sent snippet:"), s.name);
                    }
                }
                PaletteAction::NewLocal => self.open_default_local(ctx),
                PaletteAction::Split(dir) => self.split_active_pane(ctx, dir),
                PaletteAction::ToggleBroadcast => self.toggle_active_broadcast(),
                PaletteAction::ToggleAutoRecord => {
                    if let Some(pid) = self.tabs.get(self.active).map(|t| t.active_pane) {
                        self.toggle_pane_auto_record(self.active, pid);
                    }
                }
                PaletteAction::ToggleLogHighlight => {
                    self.settings.log_highlight = !self.settings.log_highlight;
                    self.persist_settings();
                    self.status = if self.settings.log_highlight {
                        lang.tr("已开启日志关键词高亮", "Log highlight ON").to_owned()
                    } else {
                        lang.tr("已关闭日志关键词高亮", "Log highlight OFF").to_owned()
                    };
                }
                PaletteAction::ExportTranscript => self.open_export_transcript(),
                PaletteAction::ToggleSftp => self.toggle_sftp(ctx),
                PaletteAction::SwitchTheme(id) => {
                    self.settings.theme_id = id.to_owned();
                    self.apply_visuals(ctx);
                    self.persist_settings();
                }
                PaletteAction::ToggleLanguage => {
                    self.settings.language = match self.lang() {
                        Lang::Zh => "en".to_owned(),
                        Lang::En => "zh".to_owned(),
                    };
                    self.persist_settings();
                }
                PaletteAction::OpenKeyVault => self.open_key_vault(),
                PaletteAction::OpenSettings => self.open_settings(),
            }
            ctx.request_repaint();
        }
    }

    fn open_key_vault(&mut self) {
        self.key_vault.open = true;
        self.key_vault.keys = keys::list_saved_keys();
        self.key_vault.loaded = true;
        self.key_vault.message.clear();
        self.key_vault.is_error = false;
    }

    fn show_key_vault_window(&mut self, ctx: &egui::Context) {
        if !self.key_vault.open {
            return;
        }
        let lang = self.lang();
        let palette = self.current_palette();
        let mut open = self.key_vault.open;
        let mut close_clicked = false;
        let mut pick_and_upload = false;
        let mut save_pasted = false;
        let mut use_key_path: Option<String> = None;
        let mut delete_path: Option<std::path::PathBuf> = None;
        let editing_profile = self.editing.is_some();

        egui::Window::new(lang.tr("SSH 私钥库", "SSH Key Vault"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .min_width(460.0)
            .max_width(500.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(lang.tr(
                                    "从电脑上传私钥文件…",
                                    "Upload Key File…",
                                ))
                                .color(Color32::WHITE),
                            )
                            .fill(palette.accent)
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        pick_and_upload = true;
                    }
                    ui.label(
                        RichText::new(lang.tr(
                            "支持 .pem / id_ed25519 / id_rsa 等 OpenSSH 私钥",
                            "Supports .pem, id_ed25519, id_rsa, etc.",
                        ))
                        .small()
                        .color(palette.text_muted),
                    );
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    RichText::new(lang.tr("或直接粘贴私钥内容保存", "Or paste private key content"))
                        .strong(),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(lang.tr("密钥名称", "Name"));
                    ui.add(
                        TextEdit::singleline(&mut self.key_vault.paste_name)
                            .desired_width(220.0)
                            .hint_text("如：prod-aws.pem"),
                    );
                    if ui.button(lang.tr("保存到密钥库", "Save Key")).clicked() {
                        save_pasted = true;
                    }
                });
                ui.add_space(4.0);
                ui.add(
                    TextEdit::multiline(&mut self.key_vault.paste_content)
                        .desired_width(ui.available_width())
                        .desired_rows(4)
                        .code_editor()
                        .hint_text("-----BEGIN OPENSSH PRIVATE KEY-----\n...\n-----END OPENSSH PRIVATE KEY-----"),
                );

                if !self.key_vault.message.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(
                        if self.key_vault.is_error {
                            palette.danger
                        } else {
                            palette.success
                        },
                        &self.key_vault.message,
                    );
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    RichText::new(format!(
                        "{} ({})",
                        lang.tr("已保存与自动发现的私钥", "Saved & Discovered Keys"),
                        self.key_vault.keys.len()
                    ))
                    .strong(),
                );
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .max_height(170.0)
                    .show(ui, |ui| {
                        if self.key_vault.keys.is_empty() {
                            ui.label(
                                RichText::new(lang.tr(
                                    "暂无已保存私钥，可点击上方按钮上传或粘贴保存",
                                    "No saved keys yet. Upload a file or paste key text above.",
                                ))
                                .small()
                                .color(palette.text_muted),
                            );
                        } else {
                            for k in &self.key_vault.keys {
                                ui.horizontal(|ui| {
                                    let badge = match k.source {
                                        KeySource::Managed => "[密钥库]",
                                        KeySource::SystemSsh => "[~/.ssh]",
                                    };
                                    ui.label(
                                        RichText::new(badge)
                                            .small()
                                            .color(if k.source == KeySource::Managed {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            }),
                                    );
                                    ui.label(RichText::new(&k.name).size(12.5))
                                        .on_hover_text(k.path.to_string_lossy());
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if k.source == KeySource::Managed
                                                && ui
                                                    .small_button(lang.tr("删除", "Delete"))
                                                    .clicked()
                                            {
                                                delete_path = Some(k.path.clone());
                                            }
                                            if editing_profile
                                                && ui
                                                    .small_button(lang.tr("选用", "Use"))
                                                    .clicked()
                                            {
                                                use_key_path = Some(
                                                    k.path.to_string_lossy().into_owned(),
                                                );
                                            }
                                        },
                                    );
                                });
                            }
                        }
                    });

                ui.add_space(4.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}{}",
                            lang.tr("密钥库目录：", "Vault dir: "),
                            keys::keys_dir().display()
                        ))
                        .small()
                        .weak(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(lang.tr("关闭", "Close")).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        if pick_and_upload {
            if let Some(picked) = keys::pick_key_file_dialog() {
                match keys::import_key_file(&picked, None) {
                    Ok(saved) => {
                        self.key_vault.keys = keys::list_saved_keys();
                        self.key_vault.message = format!("已上传并保存私钥：{}", saved.name);
                        self.key_vault.is_error = false;
                        if let Some(form) = self.editing.as_mut() {
                            form.use_key = true;
                            form.key_path = saved.path.to_string_lossy().into_owned();
                            form.error.clear();
                        }
                        self.status = format!("私钥已保存到密钥库：{}", saved.name);
                    }
                    Err(err) => {
                        self.key_vault.message = err;
                        self.key_vault.is_error = true;
                    }
                }
            } else {
                self.key_vault.message = "已取消选择文件".to_owned();
                self.key_vault.is_error = false;
            }
        }
        if save_pasted {
            match keys::save_key_content(
                &self.key_vault.paste_name,
                &self.key_vault.paste_content,
            ) {
                Ok(saved) => {
                    self.key_vault.keys = keys::list_saved_keys();
                    self.key_vault.paste_name.clear();
                    self.key_vault.paste_content.clear();
                    self.key_vault.message = format!("已保存私钥：{}", saved.name);
                    self.key_vault.is_error = false;
                    if let Some(form) = self.editing.as_mut() {
                        form.use_key = true;
                        form.key_path = saved.path.to_string_lossy().into_owned();
                        form.error.clear();
                    }
                    self.status = format!("私钥已保存到密钥库：{}", saved.name);
                }
                Err(err) => {
                    self.key_vault.message = err;
                    self.key_vault.is_error = true;
                }
            }
        }
        if let Some(path) = delete_path {
            match keys::delete_managed_key(&path) {
                Ok(()) => {
                    self.key_vault.keys = keys::list_saved_keys();
                    self.key_vault.message = "已从密钥库删除该私钥".to_owned();
                    self.key_vault.is_error = false;
                }
                Err(err) => {
                    self.key_vault.message = err;
                    self.key_vault.is_error = true;
                }
            }
        }
        if let Some(path_str) = use_key_path {
            if let Some(form) = self.editing.as_mut() {
                form.use_key = true;
                form.key_path = path_str;
                form.error.clear();
            }
            close_clicked = true;
        }
        if close_clicked {
            open = false;
        }
        self.key_vault.open = open;
    }
}

/// Draw a tiny rolling trend line (status bar monitor history) inside the current layout.
fn paint_sparkline(
    ui: &mut egui::Ui,
    values: &std::collections::VecDeque<f32>,
    max_value: f32,
    color: Color32,
    palette: &UiPalette,
) {
    if values.len() < 2 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(vec2(52.0, 16.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(3), palette.input_bg);
    let n = values.len();
    let mut points = Vec::with_capacity(n);
    for (i, v) in values.iter().enumerate() {
        let x = rect.left() + 2.0 + (rect.width() - 4.0) * (i as f32 / (n - 1) as f32);
        let frac = (*v / max_value).clamp(0.0, 1.0);
        let y = rect.bottom() - 2.0 - (rect.height() - 4.0) * frac;
        points.push(Pos2::new(x, y));
    }
    painter.add(egui::Shape::line(points, Stroke::new(1.2, color)));
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_messages(&ctx);
        self.tick_auto_reconnect(&ctx);
        self.flush_auto_records();
        let palette = self.current_palette();

        // Handle OS drag-and-drop files onto the window for SFTP upload (multiple files queue up)
        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped_files.is_empty() {
            let active = self.active;
            let tx = self.sftp_tx.clone();
            let paths: Vec<std::path::PathBuf> = dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            if !paths.is_empty() {
                let mut drop_status: Option<String> = None;
                if let Some(tab) = self.tabs.get_mut(active) {
                    let tab_id = tab.id;
                    if let Some(panel) = tab.sftp.as_mut() {
                        if panel.open && panel.is_ready() {
                            for path in &paths {
                                panel.start_upload_file(path, tab_id, &tx, &ctx);
                            }
                        } else {
                            drop_status =
                                Some("请先打开 SFTP 面板并等待连接就绪后再拖入上传".to_owned());
                        }
                    } else if tab.ssh_handle().is_some() {
                        self.toggle_sftp(&ctx);
                        drop_status =
                            Some("已打开 SFTP 面板，连接就绪后再次拖入文件即可上传".to_owned());
                    }
                }
                if let Some(msg) = drop_status {
                    self.status = msg;
                }
            }
        }

        let (
            new_tab_shortcut,
            find_shortcut,
            export_shortcut,
            settings_shortcut,
            palette_shortcut,
            split_h_shortcut,
            split_v_shortcut,
            close_pane_shortcut,
            tab_cycle,
            alt_tab_index,
        ) = ui.input(|input| {
            let is_macos = cfg!(target_os = "macos");
            let cmd = input.modifiers.command;
            let cs = cmd && input.modifiers.shift;
            let cycle = if input.modifiers.ctrl && input.key_pressed(Key::Tab) {
                Some(if input.modifiers.shift { -1isize } else { 1isize })
            } else {
                None
            };
            let alt_idx = if (is_macos && cmd && !input.modifiers.shift)
                || (!is_macos && input.modifiers.alt && !input.modifiers.ctrl)
            {
                [
                    Key::Num1,
                    Key::Num2,
                    Key::Num3,
                    Key::Num4,
                    Key::Num5,
                    Key::Num6,
                    Key::Num7,
                    Key::Num8,
                    Key::Num9,
                ]
                .iter()
                .position(|&k| input.key_pressed(k))
            } else {
                None
            };
            (
                (cs || (is_macos && cmd)) && input.key_pressed(Key::T),
                (cs || (is_macos && cmd)) && input.key_pressed(Key::F),
                (cs || (is_macos && cmd)) && input.key_pressed(Key::S),
                cmd && !input.modifiers.shift && input.key_pressed(Key::Comma),
                (cmd && !input.modifiers.shift && input.key_pressed(Key::K))
                    || (cs && input.key_pressed(Key::P)),
                (cs || (is_macos && cmd && !input.modifiers.shift)) && input.key_pressed(Key::D),
                cs && input.key_pressed(Key::E),
                (cs || (is_macos && cmd)) && input.key_pressed(Key::W),
                cycle,
                alt_idx,
            )
        });

        let modal_open = self.editing.is_some()
            || self.editing_snippet.is_some()
            || self.export_form.is_some()
            || self.preview_transcript.is_some()
            || self.pending_host_key.is_some()
            || self.key_vault.open
            || self.editor_window_open
            || self.command_palette.open
            || self.settings_open
            || self.io_dialog_open
            || self.renaming_tab.is_some();

        // While the remote editor is open, all global shortcuts (Ctrl+K/T/, etc.) must stay
        // disabled so they don't hijack keystrokes meant for the code / find / goto inputs.
        if palette_shortcut
            && self.editing.is_none()
            && self.editing_snippet.is_none()
            && (!modal_open || self.command_palette.open)
        {
            if self.command_palette.open {
                self.command_palette.open = false;
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.focus_active();
                }
            } else {
                self.open_command_palette();
            }
        }

        if new_tab_shortcut && !modal_open {
            self.open_default_local(&ctx);
        }
        if settings_shortcut
            && self.editing.is_none()
            && self.editing_snippet.is_none()
            && (!modal_open || self.settings_open)
        {
            if self.settings_open {
                self.settings_open = false;
            } else {
                self.open_settings();
            }
        }
        if !modal_open {
            if export_shortcut {
                self.open_export_transcript();
            }
            if let Some(delta) = tab_cycle {
                self.cycle_tab(delta);
            }
            if let Some(idx) = alt_tab_index {
                self.switch_tab(idx);
            }
            if split_h_shortcut {
                self.split_active_pane(&ctx, SplitDir::Horizontal);
            }
            if split_v_shortcut {
                self.split_active_pane(&ctx, SplitDir::Vertical);
            }
            if close_pane_shortcut {
                let active = self.active;
                if let Some(pane_id) = self.tabs.get(active).map(|t| t.active_pane) {
                    self.close_pane(active, pane_id);
                }
            }
            if find_shortcut
                && let Some(view) = self
                    .tabs
                    .get_mut(self.active)
                    .and_then(|tab| tab.active_terminal_mut())
                {
                    view.search.open_and_focus();
                    if let Ok(term) = view.session.term.lock() {
                        view.search.update_matches(&term);
                    }
                }
        }

        egui::Panel::top("tabs_bar")
            .exact_size(38.0)
            .frame(
                egui::Frame::NONE
                    .fill(palette.titlebar_bg)
                    .stroke(Stroke::new(1.0, palette.border_subtle))
                    .inner_margin(egui::Margin {
                        left: 4,
                        right: 4,
                        top: 4,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| self.show_tabs_bar(ui, &ctx, &palette));

        egui::Panel::bottom("status_bar")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(palette.titlebar_bg)
                    .stroke(Stroke::new(1.0, palette.border_subtle))
                    .inner_margin(egui::Margin::symmetric(10, 2)),
            )
            .show(ui, |ui| self.show_status_bar(ui, &ctx, &palette));

        egui::Panel::left("activity_bar")
            .exact_size(44.0)
            .frame(
                egui::Frame::NONE
                    .fill(palette.activity_bg)
                    .stroke(Stroke::new(1.0, palette.border_subtle))
                    .inner_margin(egui::Margin::symmetric(3, 4)),
            )
            .show(ui, |ui| self.show_activity_bar(ui, &palette));

        if self.settings.sidebar_open {
            egui::Panel::left("sessions_panel")
                .resizable(true)
                .default_size(236.0)
                .min_size(190.0)
                .max_size(360.0)
                .frame(
                    egui::Frame::NONE
                        .fill(palette.sidebar_bg)
                        .stroke(Stroke::new(1.0, palette.border_subtle))
                        .inner_margin(egui::Margin::symmetric(10, 10)),
                )
                .show(ui, |ui| self.show_sidebar(ui, &ctx, &palette));
        }
        self.show_sftp_panel(ui, &ctx, &palette);
        egui::CentralPanel::no_frame().show(ui, |ui| self.show_active_terminal(ui, &ctx));
        self.show_profile_editor(&ctx);
        self.show_snippet_editor(&ctx);
        self.show_export_transcript_window(&ctx);
        self.show_transcript_preview_window(&ctx);
        self.show_host_key_prompt(&ctx);
        self.show_import_export_window(&ctx);
        self.show_key_vault_window(&ctx);
        self.show_remote_editor_window(&ctx);
        self.show_command_palette(&ctx);
        self.show_settings_window(&ctx);

        handle_frameless_resize_and_border(&ctx, &palette);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.current_theme().bg.to_normalized_gamma_f32()
    }
}

fn handle_frameless_resize_and_border(ctx: &egui::Context, palette: &UiPalette) {
    if cfg!(target_os = "macos") {
        return;
    }
    let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if is_maximized {
        return;
    }
    let rect = ctx.content_rect();
    // Crisp 1px outer border for the frameless window
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("window_outer_border"),
    ))
    .rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, palette.border),
        egui::StrokeKind::Inside,
    );

    let edge = 4.0;
    let top_edge = 3.0;
    let pointer = ctx.input(|i| i.pointer.hover_pos());
    let Some(pos) = pointer else {
        return;
    };
    let left = pos.x <= rect.min.x + edge;
    let right = pos.x >= rect.max.x - edge;
    let top = pos.y <= rect.min.y + top_edge;
    let bottom = pos.y >= rect.max.y - edge;

    let dir = match (left, right, top, bottom) {
        (true, false, true, false) => Some((egui::ResizeDirection::NorthWest, egui::CursorIcon::ResizeNwSe)),
        (false, true, true, false) => Some((egui::ResizeDirection::NorthEast, egui::CursorIcon::ResizeNeSw)),
        (true, false, false, true) => Some((egui::ResizeDirection::SouthWest, egui::CursorIcon::ResizeNeSw)),
        (false, true, false, true) => Some((egui::ResizeDirection::SouthEast, egui::CursorIcon::ResizeNwSe)),
        (true, false, false, false) => Some((egui::ResizeDirection::West, egui::CursorIcon::ResizeHorizontal)),
        (false, true, false, false) => Some((egui::ResizeDirection::East, egui::CursorIcon::ResizeHorizontal)),
        (false, false, true, false) => Some((egui::ResizeDirection::North, egui::CursorIcon::ResizeVertical)),
        (false, false, false, true) => Some((egui::ResizeDirection::South, egui::CursorIcon::ResizeVertical)),
        _ => None,
    };

    if let Some((resize_dir, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(resize_dir));
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn adjust_font_size(font_size: &mut f32, delta: f32) {
    *font_size = (*font_size + delta).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
}

/// Convert a smoothed wheel delta (in points) into whole terminal lines, carrying the
/// fractional remainder to the next frame. Positive lines scroll toward older output (up).
fn take_scroll_lines(acc: &mut f32, delta: f32, cell_h: f32) -> i32 {
    let cell_h = cell_h.max(1.0);
    *acc += delta;
    let lines = (*acc / cell_h).trunc() as i32;
    if lines != 0 {
        *acc -= lines as f32 * cell_h;
    }
    lines
}

/// Encode wheel steps as mouse input for applications that enabled mouse tracking.
/// Modern apps expect SGR 1006 (`ESC [ < Cb ; Cx ; Cy M`), older ones X10 (`ESC [ M` + bytes).
fn encode_mouse_wheel(mode: TermMode, lines: i32, row: usize, col: usize, mod_bits: u8) -> Vec<u8> {
    if lines == 0 {
        return Vec::new();
    }
    let button = if lines > 0 { 64u8 } else { 65u8 };
    let cb = button.saturating_add(mod_bits);
    let col1 = col + 1;
    let row1 = row + 1;
    let steps = lines.unsigned_abs().min(16) as usize;
    let mut out = Vec::with_capacity(steps * 12);
    for _ in 0..steps {
        if mode.contains(TermMode::SGR_MOUSE) {
            out.extend_from_slice(format!("\x1b[<{cb};{col1};{row1}M").as_bytes());
        } else {
            out.extend_from_slice(b"\x1b[M");
            if mode.contains(TermMode::UTF8_MOUSE) {
                for value in [32 + cb as usize, 32 + col1, 32 + row1] {
                    if let Some(ch) = char::from_u32(value as u32) {
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                }
            } else {
                out.push(32 + cb);
                out.push((32 + col1.min(223)) as u8);
                out.push((32 + row1.min(223)) as u8);
            }
        }
    }
    out
}

/// xterm alternate scroll (DECSET 1007): on the alternate screen without mouse tracking,
/// a wheel notch is sent as cursor up/down so pagers and full-screen TUIs can scroll.
fn alternate_scroll_bytes(mode: TermMode, lines: i32) -> Vec<u8> {
    let seq: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
        (true, true) => b"\x1bOA",
        (true, false) => b"\x1b[A",
        (false, true) => b"\x1bOB",
        (false, false) => b"\x1b[B",
    };
    let steps = lines.unsigned_abs().min(32) as usize;
    let mut out = Vec::with_capacity(steps * seq.len());
    for _ in 0..steps {
        out.extend_from_slice(seq);
    }
    out
}

fn cell_at(
    pos: Pos2,
    origin: Pos2,
    cw: f32,
    ch: f32,
    cols: usize,
    rows: usize,
) -> Option<(usize, usize)> {
    if pos.x < origin.x || pos.y < origin.y {
        return None;
    }
    let col = ((pos.x - origin.x) / cw).floor();
    let row = ((pos.y - origin.y) / ch).floor();
    if col < 0.0 || row < 0.0 {
        return None;
    }
    let col = col as usize;
    let row = row as usize;
    if col >= cols || row >= rows {
        return None;
    }
    Some((row, col))
}

fn clamp_cell(
    pos: Pos2,
    origin: Pos2,
    cw: f32,
    ch: f32,
    cols: usize,
    rows: usize,
) -> (usize, usize) {
    let col = ((pos.x - origin.x) / cw).floor();
    let row = ((pos.y - origin.y) / ch).floor();
    let col = if col < 0.0 {
        0
    } else {
        (col as usize).min(cols - 1)
    };
    let row = if row < 0.0 {
        0
    } else {
        (row as usize).min(rows - 1)
    };
    (row, col)
}

fn read_clipboard(clipboard: &mut Option<arboard::Clipboard>) -> Option<String> {
    if clipboard.is_none() {
        *clipboard = arboard::Clipboard::new().ok();
    }
    clipboard
        .as_mut()?
        .get_text()
        .ok()
        .map(|text| text.replace("\r\n", "\n"))
}

fn key_to_lower_letter(key: Key) -> Option<u8> {
    match key {
        Key::A => Some(b'a'),
        Key::B => Some(b'b'),
        Key::C => Some(b'c'),
        Key::D => Some(b'd'),
        Key::E => Some(b'e'),
        Key::F => Some(b'f'),
        Key::G => Some(b'g'),
        Key::H => Some(b'h'),
        Key::I => Some(b'i'),
        Key::J => Some(b'j'),
        Key::K => Some(b'k'),
        Key::L => Some(b'l'),
        Key::M => Some(b'm'),
        Key::N => Some(b'n'),
        Key::O => Some(b'o'),
        Key::P => Some(b'p'),
        Key::Q => Some(b'q'),
        Key::R => Some(b'r'),
        Key::S => Some(b's'),
        Key::T => Some(b't'),
        Key::U => Some(b'u'),
        Key::V => Some(b'v'),
        Key::W => Some(b'w'),
        Key::X => Some(b'x'),
        Key::Y => Some(b'y'),
        Key::Z => Some(b'z'),
        Key::Space => Some(b' '),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_status_clears_when_connection_finishes() {
        let mut zh = "正在重连 ubuntu@example.com:22…".to_owned();
        clear_reconnect_status(&mut zh, "正在重连");
        assert!(zh.is_empty());

        let mut en = "Reconnecting to ubuntu@example.com:22…".to_owned();
        clear_reconnect_status(&mut en, "Reconnecting to");
        assert!(en.is_empty());

        let mut other = "已发送：ls".to_owned();
        clear_reconnect_status(&mut other, "正在重连");
        assert_eq!(other, "已发送：ls");
    }

    #[test]
    fn scroll_lines_accumulate_fractional_smooth_delta() {
        let mut acc = 0.0;
        assert_eq!(take_scroll_lines(&mut acc, 12.5, 20.0), 0);
        assert_eq!(take_scroll_lines(&mut acc, 12.5, 20.0), 1);
        assert_eq!(take_scroll_lines(&mut acc, -25.0, 20.0), -1);
        assert!(acc.abs() < 1e-4);
    }

    #[test]
    fn mouse_wheel_encoding_uses_sgr_and_legacy_protocols() {
        let sgr = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            encode_mouse_wheel(sgr, 1, 1, 0, 0).as_slice(),
            b"\x1b[<64;1;2M"
        );
        assert_eq!(
            encode_mouse_wheel(sgr, -2, 2, 4, 0).as_slice(),
            b"\x1b[<65;5;3M\x1b[<65;5;3M"
        );
        let legacy = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            encode_mouse_wheel(legacy, 1, 0, 0, 0),
            vec![0x1b, b'[', b'M', 96, 33, 33]
        );
        assert!(encode_mouse_wheel(sgr, 0, 0, 0, 0).is_empty());
    }

    #[test]
    fn alternate_scroll_emits_arrow_keys() {
        let normal = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        assert_eq!(alternate_scroll_bytes(normal, 2).as_slice(), b"\x1b[A\x1b[A");
        assert_eq!(alternate_scroll_bytes(normal, -1).as_slice(), b"\x1b[B");
        let app = normal | TermMode::APP_CURSOR;
        assert_eq!(alternate_scroll_bytes(app, 1).as_slice(), b"\x1bOA");
        assert_eq!(alternate_scroll_bytes(app, -1).as_slice(), b"\x1bOB");
    }

    #[test]
    fn auto_reconnect_delay_backs_off_and_caps() {
        assert_eq!(auto_reconnect_delay(0), std::time::Duration::from_secs(2));
        assert_eq!(auto_reconnect_delay(1), std::time::Duration::from_secs(4));
        assert_eq!(auto_reconnect_delay(2), std::time::Duration::from_secs(8));
        assert_eq!(auto_reconnect_delay(3), std::time::Duration::from_secs(16));
        assert_eq!(auto_reconnect_delay(4), std::time::Duration::from_secs(30));
        assert_eq!(auto_reconnect_delay(99), std::time::Duration::from_secs(30));
    }

    #[test]
    fn auto_reconnect_switch_off_then_on_revives_pane() {
        let mut ar = AutoReconnect {
            had_connection: true,
            attempts: 3,
            next_at: Some(Instant::now()),
            cancelled: false,
        };
        apply_auto_reconnect_switch(&mut ar, false);
        assert!(ar.cancelled, "disabling the global switch must pause auto-reconnect");
        assert!(ar.next_at.is_none(), "pending retry timer must be cleared when paused");

        apply_auto_reconnect_switch(&mut ar, true);
        assert!(!ar.cancelled, "re-enabling the switch must revive paused panes");
        assert_eq!(ar.attempts, 0, "re-enabling restarts the retry budget");
        assert!(ar.next_at.is_none());

        // A pane cancelled explicitly (e.g. from the banner) is also revived by an
        // explicit off -> on cycle of the global switch.
        ar.cancelled = true;
        ar.attempts = MAX_AUTO_RECONNECT_ATTEMPTS;
        apply_auto_reconnect_switch(&mut ar, true);
        assert!(!ar.cancelled);
        assert!(ar.attempts < MAX_AUTO_RECONNECT_ATTEMPTS);
    }

    #[test]
    fn terminal_view_headless_scroll_pointer_and_resize_flood() {
        use alacritty_terminal::vte::ansi::Processor;

        let ctx = egui::Context::default();
        let theme_ref = theme::by_id("vscode-dark");
        let shell = if cfg!(windows) { Some("cmd.exe") } else { Some("/bin/sh") };
        let session = Session::spawn_local(&ctx, 80, 24, 2_000, shell).expect("spawn pty");
        // Fill scrollback directly so wheel scrolling has history to move into.
        {
            let mut term = session.term.lock().expect("term lock");
            let mut processor: Processor = Processor::new();
            for i in 0..200 {
                let line = format!("row-{i} ERROR 中文 🚀 {}\r\n", "x".repeat(40));
                processor.advance(&mut *term, line.as_bytes());
            }
        }
        let mut view = TerminalView::new(session, 42, DEFAULT_FONT_SIZE, false);
        let mut clipboard: Option<arboard::Clipboard> = None;
        let mut rect = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0));
        let mut time = 0.0f64;

        let wheel = |delta_y: f32, modifiers: Modifiers| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, delta_y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers,
        };
        let run = |view: &mut TerminalView,
                   clipboard: &mut Option<arboard::Clipboard>,
                   rect: Rect,
                   events: Vec<Event>,
                   time: &mut f64| {
            *time += 0.016;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(*time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let c = ui.ctx().clone();
                let _ = view.show(
                    ui,
                    &c,
                    rect,
                    theme_ref,
                    DEFAULT_FONT_SIZE,
                    DEFAULT_LINE_HEIGHT,
                    true,
                    Lang::Zh,
                    clipboard,
                    true,
                    true,
                );
            });
            out.textures_delta.clear();
        };

        // Focus acquisition (needs_focus) and pointer placement inside the view.
        run(&mut view, &mut clipboard, rect, vec![], &mut time);
        let pointer = Pos2::new(480.0, 320.0);
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![Event::PointerMoved(pointer)],
            &mut time,
        );

        // One wheel notch while otherwise idle must both request a repaint (drains egui's
        // smoothed scroll delta across frames) and eventually move the display offset.
        let before = view.session.term.lock().expect("term lock").grid().display_offset();
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![wheel(1.0, Modifiers::NONE)],
            &mut time,
        );
        assert!(
            ctx.requested_repaint_last_pass(),
            "wheel scrolling must request a repaint even when no full line accumulated yet"
        );
        for _ in 0..12 {
            run(
                &mut view,
                &mut clipboard,
                rect,
                vec![wheel(1.0, Modifiers::NONE)],
                &mut time,
            );
        }
        for _ in 0..40 {
            run(&mut view, &mut clipboard, rect, vec![], &mut time);
        }
        let after = view.session.term.lock().expect("term lock").grid().display_offset();
        assert!(
            after > before,
            "wheel up over the terminal should scroll into scrollback (before={before}, after={after})"
        );

        // Ctrl + wheel adjusts font size instead of scrolling. Modifier state arrives via
        // ModifiersChanged events (as a real backend sends it).
        let font_before = view.font_size;
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![
                Event::ModifiersChanged(Modifiers::CTRL),
                wheel(1.0, Modifiers::CTRL),
            ],
            &mut time,
        );
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![Event::ModifiersChanged(Modifiers::NONE)],
            &mut time,
        );
        assert!(
            view.font_size > font_before,
            "ctrl+wheel up should zoom in (before={font_before}, after={})",
            view.font_size
        );

        // Drag selection across cells, release, then click inside again.
        let start = Pos2::new(60.0, 60.0);
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![
                Event::PointerMoved(start),
                Event::PointerButton {
                    pos: start,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            &mut time,
        );
        for step in 1..=8 {
            let p = Pos2::new(60.0 + step as f32 * 12.0, 60.0 + step as f32 * 4.0);
            run(
                &mut view,
                &mut clipboard,
                rect,
                vec![Event::PointerMoved(p)],
                &mut time,
            );
        }
        let end = Pos2::new(156.0, 92.0);
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![Event::PointerButton {
                pos: end,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
            &mut time,
        );

        // Random safe input flood: pointer moves, non-executing keys (no Enter), Unicode text,
        // IME preedit/commit, and wheel events in both directions.
        let mut rng = 0x5EED_1234_ABCD_0001u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for frame in 0..120 {
            let mut events = Vec::new();
            match frame % 6 {
                0 => events.push(Event::PointerMoved(Pos2::new(
                    (next() % 950) as f32,
                    (next() % 630) as f32,
                ))),
                1 => {
                    let k = [
                        Key::ArrowLeft,
                        Key::ArrowRight,
                        Key::ArrowUp,
                        Key::ArrowDown,
                        Key::Backspace,
                        Key::Tab,
                        Key::Escape,
                    ][(next() % 7) as usize];
                    events.push(Event::Key {
                        key: k,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                }
                2 => events.push(Event::Text(
                    ["a", "中", "🚀", " "][(next() % 4) as usize].to_owned(),
                )),
                3 => events.push(Event::Ime(egui::ImeEvent::Preedit {
                    text: "候选".to_owned(),
                    active_range_chars: None,
                })),
                4 => events.push(Event::Ime(egui::ImeEvent::Commit("中文".to_owned()))),
                _ => events.push(wheel(
                    if next() & 1 == 0 { 1.0 } else { -1.0 },
                    if next() & 1 == 0 {
                        Modifiers::SHIFT
                    } else {
                        Modifiers::NONE
                    },
                )),
            }
            run(&mut view, &mut clipboard, rect, events, &mut time);
        }

        // Resize across extreme and normal sizes: grid and view dimensions stay in sync.
        for (w, h) in [(300.0f32, 180.0f32), (1400.0, 900.0), (2.0, 2.0), (960.0, 640.0)] {
            rect = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
            run(&mut view, &mut clipboard, rect, vec![], &mut time);
            assert!(view.cols >= 2 && view.rows >= 1);
            let term = view.session.term.lock().expect("term lock");
            assert_eq!(term.grid().columns(), view.cols);
            assert_eq!(term.grid().screen_lines(), view.rows);
        }

        // Ctrl+Shift+F opens the terminal search bar; typing and jumping stays panic-free.
        run(
            &mut view,
            &mut clipboard,
            rect,
            vec![
                Event::PointerMoved(pointer),
                Event::PointerButton {
                    pos: pointer,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
                Event::PointerButton {
                    pos: pointer,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            &mut time,
        );
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        };
        for _ in 0..2 {
            run(
                &mut view,
                &mut clipboard,
                rect,
                vec![Event::Key {
                    key: Key::F,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: ctrl_shift,
                }],
                &mut time,
            );
        }
        assert!(view.search.open, "Ctrl+Shift+F should open terminal search");
        {
            let term = view.session.term.lock().expect("term lock");
            view.search.query = "row-199".to_owned();
            view.search.update_matches(&term);
        }
        for _ in 0..10 {
            run(&mut view, &mut clipboard, rect, vec![], &mut time);
        }
        assert!(
            view.search.matches.is_empty() || view.search.current < view.search.matches.len()
        );
    }
}
