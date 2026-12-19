use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Key, Layout, Pos2, Rect, RichText, ScrollArea, Sense,
    Stroke, TextEdit, vec2,
};
use russh::client;
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::session::{SshHandler, runtime};
use crate::ui_style::{self, Icon, UiPalette};

pub type SshHandle = Arc<client::Handle<SshHandler>>;

#[derive(Clone, Debug)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

pub struct SftpConnected {
    pub sftp: Arc<SftpSession>,
    pub path: String,
    pub entries: Vec<RemoteEntry>,
}

pub enum SftpEvent {
    Connected(Result<SftpConnected, String>),
    Listed {
        path: String,
        result: Result<Vec<RemoteEntry>, String>,
    },
    Progress {
        done: u64,
        total: u64,
    },
    Status {
        message: String,
        refresh: bool,
    },
}

pub struct SftpMsg {
    pub tab_id: u64,
    pub event: SftpEvent,
}

pub enum SftpConnection {
    Connecting,
    Ready(Arc<SftpSession>),
    Failed(String),
}

struct TransferState {
    label: String,
    done: u64,
    total: u64,
    cancel: Arc<AtomicBool>,
}

enum InlineInput {
    Mkdir {
        name: String,
        focus: bool,
    },
    Rename {
        old_name: String,
        new_name: String,
        focus: bool,
    },
}

pub struct SftpPanel {
    pub open: bool,
    pub conn: SftpConnection,
    pub path: String,
    path_input: String,
    pub entries: Vec<RemoteEntry>,
    pub selected: Option<usize>,
    pub status: String,
    pub busy: bool,
    pub download_dir: String,
    pub upload_path: String,
    transfer: Option<TransferState>,
    inline_input: Option<InlineInput>,
    refresh_pending: bool,
}

impl SftpPanel {
    pub fn new() -> Self {
        let download_dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            open: true,
            conn: SftpConnection::Connecting,
            path: String::new(),
            path_input: String::new(),
            entries: Vec::new(),
            selected: None,
            status: "连接中…".to_owned(),
            busy: true,
            download_dir: download_dir.to_string_lossy().into_owned(),
            upload_path: String::new(),
            transfer: None,
            inline_input: None,
            refresh_pending: false,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.conn, SftpConnection::Ready(_))
    }

    pub fn handle_event(&mut self, event: SftpEvent) {
        match event {
            SftpEvent::Connected(Ok(connected)) => {
                self.conn = SftpConnection::Ready(connected.sftp);
                self.path = connected.path.clone();
                self.path_input = connected.path;
                self.entries = connected.entries;
                self.selected = None;
                self.busy = false;
                self.transfer = None;
                self.status.clear();
            }
            SftpEvent::Connected(Err(error)) => {
                self.conn = SftpConnection::Failed(error.clone());
                self.busy = false;
                self.transfer = None;
                self.status = error;
            }
            SftpEvent::Listed { path, result } => {
                self.busy = false;
                match result {
                    Ok(entries) => {
                        self.path = path.clone();
                        self.path_input = path;
                        self.entries = entries;
                        self.selected = None;
                        self.status.clear();
                    }
                    Err(error) => {
                        self.status = error;
                    }
                }
            }
            SftpEvent::Progress { done, total } => {
                if let Some(t) = self.transfer.as_mut() {
                    t.done = done;
                    t.total = total;
                }
            }
            SftpEvent::Status { message, refresh } => {
                self.busy = false;
                self.transfer = None;
                self.status = message;
                if refresh {
                    self.refresh_pending = true;
                }
            }
        }
    }

    /// Trigger uploading a local file into the current remote directory (used by drag-and-drop or upload button).
    pub fn start_upload_file(
        &mut self,
        local_path: &Path,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        ctx: &egui::Context,
    ) {
        if self.busy {
            self.status = "当前有传输任务正在进行，请稍候".to_owned();
            return;
        }
        let sftp = match &self.conn {
            SftpConnection::Ready(sftp) => Arc::clone(sftp),
            _ => {
                self.status = "SFTP 尚未就绪".to_owned();
                return;
            }
        };
        if !local_path.exists() {
            self.status = format!("本地文件不存在：{}", local_path.display());
            return;
        }
        if local_path.is_dir() {
            self.status = "暂不支持直接上传文件夹，请选择单个文件".to_owned();
            return;
        }
        let Some(name) = local_path.file_name().and_then(|n| n.to_str()) else {
            self.status = "无效的本地文件路径".to_owned();
            return;
        };
        let remote = join_remote(&self.path, name);
        let cancel = Arc::new(AtomicBool::new(false));
        self.busy = true;
        self.status = format!("上传中：{name}");
        self.transfer = Some(TransferState {
            label: format!("上传 {name}"),
            done: 0,
            total: std::fs::metadata(local_path).map(|m| m.len()).unwrap_or(0),
            cancel: Arc::clone(&cancel),
        });
        spawn_upload(
            sftp,
            tab_id,
            local_path.to_string_lossy().into_owned(),
            remote,
            cancel,
            tx.clone(),
            ctx.clone(),
        );
    }

    fn start_download_entry(
        &mut self,
        sftp: Arc<SftpSession>,
        entry: &RemoteEntry,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        ctx: &egui::Context,
    ) {
        let local_dir = self.download_dir.trim().trim_matches('"');
        if local_dir.is_empty() {
            self.status = "请先填写本地下载目录".to_owned();
            return;
        }
        let Some(safe_name) = safe_local_filename(&entry.name) else {
            self.status = format!("拒绝下载非法文件名（疑似路径穿越）：{}", entry.name);
            return;
        };
        let local = PathBuf::from(local_dir).join(safe_name);
        let remote = join_remote(&self.path, &entry.name);
        let cancel = Arc::new(AtomicBool::new(false));
        self.busy = true;
        self.status = format!("下载中：{}", entry.name);
        self.transfer = Some(TransferState {
            label: format!("下载 {}", entry.name),
            done: 0,
            total: entry.size,
            cancel: Arc::clone(&cancel),
        });
        spawn_download(
            sftp,
            tab_id,
            remote,
            local.to_string_lossy().into_owned(),
            entry.size,
            cancel,
            tx.clone(),
            ctx.clone(),
        );
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        handle: Option<SshHandle>,
        palette: &UiPalette,
    ) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SFTP 文件")
                    .size(12.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui_style::icon_button(ui, palette, Icon::Close, 22.0, false, false, "关闭 SFTP")
                    .clicked()
                {
                    self.open = false;
                }
                if self.is_ready() {
                    if ui_style::icon_button(
                        ui,
                        palette,
                        Icon::FolderPlus,
                        22.0,
                        false,
                        false,
                        "新建远程文件夹",
                    )
                    .clicked()
                    {
                        self.inline_input = Some(InlineInput::Mkdir {
                            name: String::new(),
                            focus: true,
                        });
                    }
                    if ui_style::icon_button(ui, palette, Icon::Refresh, 22.0, false, false, "刷新目录")
                        .clicked()
                        && !self.busy
                    {
                        self.refresh_pending = true;
                    }
                    if ui_style::icon_button(ui, palette, Icon::ArrowUp, 22.0, false, false, "上级目录")
                        .clicked()
                        && !self.busy
                        && let SftpConnection::Ready(sftp) = &self.conn {
                            let parent = parent_remote(&self.path);
                            self.busy = true;
                            self.status = "加载中…".to_owned();
                            spawn_list(
                                Arc::clone(sftp),
                                tab_id,
                                parent,
                                tx.clone(),
                                ctx.clone(),
                            );
                        }
                }
            });
        });
        ui.add_space(4.0);

        let sftp = match &self.conn {
            SftpConnection::Ready(sftp) => Arc::clone(sftp),
            SftpConnection::Connecting => {
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("正在连接 SFTP…").color(palette.text_secondary));
                });
                return;
            }
            SftpConnection::Failed(error) => {
                let message = error.clone();
                ui.add(
                    egui::Label::new(RichText::new(message).color(palette.danger)).wrap(),
                );
                ui.add_space(6.0);
                if ui.button("重试连接").clicked() {
                    match &handle {
                        Some(handle) => {
                            self.conn = SftpConnection::Connecting;
                            self.status = "连接中…".to_owned();
                            self.busy = true;
                            spawn_connect(handle.clone(), tab_id, tx.clone(), ctx.clone());
                        }
                        None => {
                            self.status = "SSH 连接已断开".to_owned();
                        }
                    }
                }
                if !self.status.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&self.status)
                                .size(11.0)
                                .color(palette.text_muted),
                        )
                        .wrap(),
                    );
                }
                return;
            }
        };

        self.ready_ui(ui, ctx, tab_id, tx, sftp, palette);
    }

    fn ready_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        sftp: Arc<SftpSession>,
        palette: &UiPalette,
    ) {
        if self.refresh_pending {
            self.refresh_pending = false;
            self.busy = true;
            spawn_list(
                Arc::clone(&sftp),
                tab_id,
                self.path.clone(),
                tx.clone(),
                ctx.clone(),
            );
        }

        let panel_w = ui.available_width();

        // Editable remote path bar (press Enter to navigate)
        egui::Frame::NONE
            .fill(palette.input_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(7, 4))
            .show(ui, |ui| {
                let edit = ui.add(
                    TextEdit::singleline(&mut self.path_input)
                        .frame(egui::Frame::NONE)
                        .font(egui::FontId::monospace(11.5))
                        .desired_width((panel_w - 16.0).max(80.0)),
                );
                let submitted = (edit.has_focus() || edit.lost_focus())
                    && ui.input(|i| i.key_pressed(Key::Enter));
                if submitted && !self.busy {
                    let target = self.path_input.trim().to_owned();
                    if !target.is_empty() {
                        self.busy = true;
                        self.status = "加载中…".to_owned();
                        spawn_list(Arc::clone(&sftp), tab_id, target, tx.clone(), ctx.clone());
                    }
                }
            });
        ui.add_space(4.0);

        // Drag-over visual banner
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering_files {
            egui::Frame::NONE
                .fill(palette.accent_soft)
                .stroke(Stroke::new(1.0, palette.accent))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_max_width((panel_w - 18.0).max(80.0));
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("松开鼠标即可上传到 {}", self.path))
                                .size(11.5)
                                .color(palette.accent),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(4.0);
        }

        // Inline mkdir / rename input bar
        let mut commit_mkdir: Option<String> = None;
        let mut commit_rename: Option<(String, String)> = None;
        let mut cancel_inline = false;
        if let Some(inline) = self.inline_input.as_mut() {
            egui::Frame::NONE
                .fill(palette.surface_bg)
                .stroke(Stroke::new(1.0, palette.accent))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    match inline {
                        InlineInput::Mkdir { name, focus } => {
                            ui.label(
                                RichText::new("新建远程文件夹")
                                    .size(11.0)
                                    .color(palette.text_secondary),
                            );
                            ui.horizontal(|ui| {
                                let edit = ui.add(
                                    TextEdit::singleline(name)
                                        .desired_width((panel_w - 110.0).max(80.0))
                                        .hint_text("文件夹名称"),
                                );
                                if *focus {
                                    edit.request_focus();
                                    *focus = false;
                                }
                                let focused_or_lost = edit.has_focus() || edit.lost_focus();
                                let enter =
                                    focused_or_lost && ui.input(|i| i.key_pressed(Key::Enter));
                                let esc =
                                    focused_or_lost && ui.input(|i| i.key_pressed(Key::Escape));
                                if esc {
                                    cancel_inline = true;
                                } else if enter || ui.small_button("创建").clicked() {
                                    commit_mkdir = Some(name.clone());
                                }
                                if ui.small_button("取消").clicked() {
                                    cancel_inline = true;
                                }
                            });
                        }
                        InlineInput::Rename {
                            old_name,
                            new_name,
                            focus,
                        } => {
                            ui.label(
                                RichText::new(format!("重命名：{old_name}"))
                                    .size(11.0)
                                    .color(palette.text_secondary),
                            );
                            ui.horizontal(|ui| {
                                let edit = ui.add(
                                    TextEdit::singleline(new_name)
                                        .desired_width((panel_w - 110.0).max(80.0)),
                                );
                                if *focus {
                                    edit.request_focus();
                                    *focus = false;
                                }
                                let focused_or_lost = edit.has_focus() || edit.lost_focus();
                                let enter =
                                    focused_or_lost && ui.input(|i| i.key_pressed(Key::Enter));
                                let esc =
                                    focused_or_lost && ui.input(|i| i.key_pressed(Key::Escape));
                                if esc {
                                    cancel_inline = true;
                                } else if enter || ui.small_button("确定").clicked() {
                                    commit_rename = Some((old_name.clone(), new_name.clone()));
                                }
                                if ui.small_button("取消").clicked() {
                                    cancel_inline = true;
                                }
                            });
                        }
                    }
                });
            ui.add_space(4.0);
        }
        if cancel_inline {
            self.inline_input = None;
        }
        if let Some(name) = commit_mkdir {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !self.busy {
                let target = join_remote(&self.path, trimmed);
                self.busy = true;
                self.status = format!("创建目录：{trimmed}");
                spawn_mkdir(Arc::clone(&sftp), tab_id, target, tx.clone(), ctx.clone());
            }
            self.inline_input = None;
        }
        if let Some((old_name, new_name)) = commit_rename {
            let trimmed = new_name.trim();
            if !trimmed.is_empty() && trimmed != old_name && !self.busy {
                let old_path = join_remote(&self.path, &old_name);
                let new_path = join_remote(&self.path, trimmed);
                self.busy = true;
                self.status = format!("重命名：{old_name} → {trimmed}");
                spawn_rename(
                    Arc::clone(&sftp),
                    tab_id,
                    old_path,
                    new_path,
                    tx.clone(),
                    ctx.clone(),
                );
            }
            self.inline_input = None;
        }

        // File list with hover-visible download / rename / delete actions + context menu
        enum RowAction {
            Navigate(String),
            Select(usize),
            Download(usize),
            StartRename(String),
            Delete(usize),
            CopyPath(String),
        }
        let mut row_action: Option<RowAction> = None;

        let bottom_reserve = if self.transfer.is_some() { 155.0 } else { 112.0 };
        let list_height = (ui.available_height() - bottom_reserve).max(90.0);
        ScrollArea::vertical()
            .id_salt(("sftp_list", tab_id))
            .auto_shrink([false, false])
            .max_height(list_height)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if self.entries.is_empty() {
                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("目录为空")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    });
                    return;
                }
                let row_w = (panel_w - 4.0).max(160.0);
                let any_popup = egui::Popup::is_any_open(ctx);
                let clip_rect = ui.clip_rect();
                for (idx, entry) in self.entries.iter().enumerate() {
                    let is_selected = self.selected == Some(idx);
                    let (row_rect, _) =
                        ui.allocate_exact_size(vec2(row_w, 28.0), Sense::hover());
                    let hovered = !any_popup
                        && ctx
                            .input(|i| i.pointer.hover_pos())
                            .is_some_and(|p| clip_rect.contains(p) && row_rect.contains(p));

                    let fill = if is_selected {
                        palette.accent_soft
                    } else if hovered {
                        palette.hover_bg
                    } else {
                        Color32::TRANSPARENT
                    };
                    if fill != Color32::TRANSPARENT {
                        ui.painter()
                            .rect_filled(row_rect, CornerRadius::same(5), fill);
                    }

                    let actions_w = if entry.is_dir { 48.0 } else { 70.0 };
                    let click_rect = if hovered {
                        Rect::from_min_max(
                            row_rect.min,
                            Pos2::new((row_rect.max.x - actions_w).max(row_rect.min.x), row_rect.max.y),
                        )
                    } else {
                        row_rect
                    };
                    let row_resp = ui.interact(
                        click_rect,
                        egui::Id::unique(("sftp_row", tab_id, idx)),
                        Sense::click(),
                    );
                    if row_resp.clicked() {
                        if entry.is_dir {
                            row_action = Some(RowAction::Navigate(join_remote(
                                &self.path,
                                &entry.name,
                            )));
                        } else {
                            row_action = Some(RowAction::Select(idx));
                        }
                    }
                    if row_resp.double_clicked() && !entry.is_dir {
                        row_action = Some(RowAction::Download(idx));
                    }

                    let remote_full = join_remote(&self.path, &entry.name);
                    row_resp.context_menu(|ui| {
                        if entry.is_dir {
                            if ui.button("打开目录").clicked() {
                                row_action = Some(RowAction::Navigate(remote_full.clone()));
                                ui.close();
                            }
                        } else if ui.button("下载到本地").clicked() {
                            row_action = Some(RowAction::Download(idx));
                            ui.close();
                        }
                        if ui.button("复制远程路径").clicked() {
                            row_action = Some(RowAction::CopyPath(remote_full.clone()));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("重命名").clicked() {
                            row_action = Some(RowAction::StartRename(entry.name.clone()));
                            ui.close();
                        }
                        if ui.button("删除").clicked() {
                            row_action = Some(RowAction::Delete(idx));
                            ui.close();
                        }
                    });

                    // Icon
                    let icon_rect = Rect::from_center_size(
                        Pos2::new(row_rect.min.x + 13.0, row_rect.center().y),
                        vec2(13.0, 13.0),
                    );
                    if entry.is_dir {
                        ui_style::paint_icon(ui.painter(), icon_rect, Icon::Folder, palette.accent);
                    } else {
                        ui_style::paint_icon(
                            ui.painter(),
                            icon_rect,
                            Icon::History,
                            palette.text_muted,
                        );
                    }

                    // Name + size (when not hovered)
                    let text_right = if hovered {
                        row_rect.max.x - actions_w - 4.0
                    } else if entry.is_dir {
                        row_rect.max.x - 6.0
                    } else {
                        row_rect.max.x - 54.0
                    };
                    let text_rect = Rect::from_min_max(
                        Pos2::new(row_rect.min.x + 26.0, row_rect.min.y),
                        Pos2::new(text_right.max(row_rect.min.x + 40.0), row_rect.max.y),
                    );
                    let mut text_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(text_rect)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    text_ui.add(
                        egui::Label::new(
                            RichText::new(&entry.name)
                                .size(12.0)
                                .color(if entry.is_dir {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                }),
                        )
                        .truncate(),
                    );

                    if hovered {
                        let act_rect = Rect::from_min_max(
                            Pos2::new(row_rect.max.x - actions_w, row_rect.min.y),
                            Pos2::new(row_rect.max.x - 2.0, row_rect.max.y),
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
                            20.0,
                            false,
                            true,
                            "删除",
                        )
                        .clicked()
                        {
                            row_action = Some(RowAction::Delete(idx));
                        }
                        if ui_style::icon_button(
                            &mut act_ui,
                            palette,
                            Icon::Edit,
                            20.0,
                            false,
                            false,
                            "重命名",
                        )
                        .clicked()
                        {
                            row_action = Some(RowAction::StartRename(entry.name.clone()));
                        }
                        if !entry.is_dir
                            && ui_style::icon_button(
                                &mut act_ui,
                                palette,
                                Icon::Download,
                                20.0,
                                false,
                                false,
                                "下载到本地目录（也可双击下载）",
                            )
                            .clicked()
                        {
                            row_action = Some(RowAction::Download(idx));
                        }
                    } else if !entry.is_dir {
                        let size_rect = Rect::from_min_max(
                            Pos2::new(row_rect.max.x - 52.0, row_rect.min.y),
                            Pos2::new(row_rect.max.x - 6.0, row_rect.max.y),
                        );
                        let mut size_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(size_rect)
                                .layout(Layout::right_to_left(Align::Center)),
                        );
                        size_ui.label(
                            RichText::new(human_size(entry.size))
                                .size(10.5)
                                .color(palette.text_muted),
                        );
                    }
                }
            });

        match row_action {
            Some(RowAction::Navigate(path)) if !self.busy => {
                self.busy = true;
                self.status = "加载中…".to_owned();
                spawn_list(Arc::clone(&sftp), tab_id, path, tx.clone(), ctx.clone());
            }
            Some(RowAction::Select(idx)) => {
                self.selected = Some(idx);
            }
            Some(RowAction::Download(idx)) if !self.busy => {
                if let Some(entry) = self.entries.get(idx).cloned()
                    && !entry.is_dir {
                        self.start_download_entry(Arc::clone(&sftp), &entry, tab_id, tx, ctx);
                    }
            }
            Some(RowAction::StartRename(old_name)) => {
                self.inline_input = Some(InlineInput::Rename {
                    new_name: old_name.clone(),
                    old_name,
                    focus: true,
                });
            }
            Some(RowAction::Delete(idx)) if !self.busy => {
                if let Some(entry) = self.entries.get(idx).cloned() {
                    let target = join_remote(&self.path, &entry.name);
                    self.busy = true;
                    self.status = format!("删除中：{}", entry.name);
                    spawn_delete(
                        Arc::clone(&sftp),
                        tab_id,
                        target,
                        entry.is_dir,
                        tx.clone(),
                        ctx.clone(),
                    );
                }
            }
            Some(RowAction::CopyPath(path)) => {
                ctx.output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(path.clone())));
                self.status = format!("已复制路径：{path}");
            }
            _ => {}
        }

        ui.separator();

        // Active transfer progress bar + cancel button
        let mut cancel_transfer = false;
        if let Some(t) = &self.transfer {
            let frac = if t.total > 0 {
                (t.done as f32 / t.total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(&t.label).size(11.0).color(palette.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("取消").clicked() {
                        cancel_transfer = true;
                    }
                    let text = if t.total > 0 {
                        format!(
                            "{:.0}% ({}/{})",
                            frac * 100.0,
                            human_size(t.done),
                            human_size(t.total)
                        )
                    } else {
                        human_size(t.done)
                    };
                    ui.label(RichText::new(text).size(10.5).color(palette.text_muted));
                });
            });
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_height(6.0)
                    .fill(palette.accent),
            );
            ui.add_space(4.0);
        }
        if cancel_transfer {
            if let Some(t) = &self.transfer {
                t.cancel.store(true, Ordering::SeqCst);
            }
            self.status = "正在取消传输…".to_owned();
        }

        // Always-visible Download dir + Upload path controls
        let input_w = (panel_w - 104.0).max(80.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("下载到").size(11.5).color(palette.text_secondary));
            ui.add(TextEdit::singleline(&mut self.download_dir).desired_width(input_w));
            if ui
                .add_enabled(!self.busy, egui::Button::new("下载").small())
                .on_hover_text("下载当前选中的远程文件（也可直接双击或悬停文件行下载）")
                .clicked()
            {
                match self.selected.and_then(|i| self.entries.get(i)).cloned() {
                    Some(entry) if !entry.is_dir => {
                        self.start_download_entry(Arc::clone(&sftp), &entry, tab_id, tx, ctx);
                    }
                    Some(_) => {
                        self.status = "暂不支持直接下载文件夹，请选择单个文件".to_owned();
                    }
                    None => {
                        self.status = "请先在列表中点击选择一个远程文件，或直接双击文件下载".to_owned();
                    }
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label(RichText::new("上传").size(11.5).color(palette.text_secondary));
            ui.add(
                TextEdit::singleline(&mut self.upload_path)
                    .desired_width(input_w)
                    .hint_text("本地文件路径，或直接拖入窗口"),
            );
            if ui
                .add_enabled(!self.busy, egui::Button::new("上传").small())
                .clicked()
            {
                let local = self.upload_path.trim().trim_matches('"').to_owned();
                if local.is_empty() {
                    self.status = "请填写本地文件路径，或直接拖拽文件到窗口".to_owned();
                } else {
                    let path = PathBuf::from(&local);
                    self.start_upload_file(&path, tab_id, tx, ctx);
                }
            }
        });

        if !self.status.is_empty() {
            ui.add(
                egui::Label::new(
                    RichText::new(&self.status)
                        .size(11.0)
                        .color(palette.text_muted),
                )
                .wrap(),
            );
        }
    }
}

pub fn spawn_connect(handle: SshHandle, tab_id: u64, tx: Sender<SftpMsg>, ctx: egui::Context) {
    runtime().spawn(async move {
        let result = async {
            let channel = handle
                .channel_open_session()
                .await
                .map_err(|e| format!("打开 SFTP 通道失败: {e}"))?;
            channel
                .request_subsystem(true, "sftp")
                .await
                .map_err(|e| format!("启动 SFTP 子系统失败: {e}"))?;
            let sftp = SftpSession::new(channel.into_stream())
                .await
                .map_err(|e| format!("初始化 SFTP 失败: {e}"))?;
            let sftp = Arc::new(sftp);
            let path = sftp
                .canonicalize(".".to_owned())
                .await
                .map_err(|e| format!("读取当前目录失败: {e}"))?;
            let entries = list_dir(&sftp, &path).await?;
            Ok(SftpConnected {
                sftp,
                path,
                entries,
            })
        }
        .await;
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Connected(result),
        });
        ctx.request_repaint();
    });
}

fn spawn_list(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    path: String,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let result = list_dir(&sftp, &path).await;
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Listed { path, result },
        });
        ctx.request_repaint();
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_download(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    local_path: String,
    total_size: u64,
    cancel: Arc<AtomicBool>,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let result: Result<String, String> = async {
            let mut remote = sftp
                .open(remote_path.clone())
                .await
                .map_err(|e| format!("打开远程文件失败: {e}"))?;
            let effective_total = remote
                .metadata()
                .await
                .map(|m| m.len())
                .ok()
                .filter(|&n| n > 0)
                .unwrap_or(total_size);
            if let Some(parent) = Path::new(&local_path).parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let mut local = tokio::fs::File::create(&local_path)
                .await
                .map_err(|e| format!("创建本地文件失败: {e}"))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut done = 0u64;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    drop(local);
                    let _ = tokio::fs::remove_file(&local_path).await;
                    return Ok("已取消下载".to_owned());
                }
                let n = remote
                    .read(&mut buf)
                    .await
                    .map_err(|e| format!("读取远程文件失败: {e}"))?;
                if n == 0 {
                    break;
                }
                local
                    .write_all(&buf[..n])
                    .await
                    .map_err(|e| format!("写入本地文件失败: {e}"))?;
                done += n as u64;
                let _ = tx.send(SftpMsg {
                    tab_id,
                    event: SftpEvent::Progress {
                        done,
                        total: effective_total,
                    },
                });
                ctx.request_repaint();
            }
            local
                .flush()
                .await
                .map_err(|e| format!("刷新本地文件失败: {e}"))?;
            Ok(format!("已下载到 {local_path}"))
        }
        .await;
        let message = match result {
            Ok(msg) | Err(msg) => msg,
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: false,
            },
        });
        ctx.request_repaint();
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_upload(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    local_path: String,
    remote_path: String,
    cancel: Arc<AtomicBool>,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let result: Result<String, String> = async {
            let total_size = tokio::fs::metadata(&local_path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            let mut local = tokio::fs::File::open(&local_path)
                .await
                .map_err(|e| format!("打开本地文件失败: {e}"))?;
            let mut remote = sftp
                .create(remote_path.clone())
                .await
                .map_err(|e| format!("创建远程文件失败: {e}"))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut done = 0u64;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    let _ = remote.shutdown().await;
                    return Ok("已取消上传".to_owned());
                }
                let n = local
                    .read(&mut buf)
                    .await
                    .map_err(|e| format!("读取本地文件失败: {e}"))?;
                if n == 0 {
                    break;
                }
                remote
                    .write_all(&buf[..n])
                    .await
                    .map_err(|e| format!("写入远程文件失败: {e}"))?;
                done += n as u64;
                let _ = tx.send(SftpMsg {
                    tab_id,
                    event: SftpEvent::Progress {
                        done,
                        total: total_size,
                    },
                });
                ctx.request_repaint();
            }
            remote
                .shutdown()
                .await
                .map_err(|e| format!("关闭远程文件失败: {e}"))?;
            Ok(format!("已上传到 {remote_path}"))
        }
        .await;
        let message = match result {
            Ok(msg) | Err(msg) => msg,
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: true,
            },
        });
        ctx.request_repaint();
    });
}

fn spawn_mkdir(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let message = match sftp.create_dir(remote_path.clone()).await {
            Ok(()) => format!("已创建目录 {remote_path}"),
            Err(e) => format!("创建目录失败: {e}"),
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: true,
            },
        });
        ctx.request_repaint();
    });
}

fn spawn_rename(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    old_path: String,
    new_path: String,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let message = match sftp.rename(old_path, new_path.clone()).await {
            Ok(()) => format!("已重命名为 {new_path}"),
            Err(e) => format!("重命名失败: {e}"),
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: true,
            },
        });
        ctx.request_repaint();
    });
}

fn spawn_delete(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    is_dir: bool,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let res = if is_dir {
            sftp.remove_dir(remote_path.clone()).await
        } else {
            sftp.remove_file(remote_path.clone()).await
        };
        let message = match res {
            Ok(()) => format!("已删除 {remote_path}"),
            Err(e) => format!("删除失败: {e}"),
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: true,
            },
        });
        ctx.request_repaint();
    });
}

async fn list_dir(sftp: &SftpSession, path: &str) -> Result<Vec<RemoteEntry>, String> {
    let mut entries = Vec::new();
    let read_dir = sftp
        .read_dir(path.to_owned())
        .await
        .map_err(|e| format!("列出目录失败: {e}"))?;
    for entry in read_dir {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let metadata = entry.metadata();
        entries.push(RemoteEntry {
            name,
            is_dir: entry.file_type().is_dir(),
            size: metadata.len(),
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

fn safe_local_filename(name: &str) -> Option<&str> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return None;
    }
    Some(name)
}

fn join_remote(base: &str, name: &str) -> String {
    if base.is_empty() || base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

fn parent_remote(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => trimmed[..index].to_owned(),
    }
}

fn human_size(size: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if size >= GB {
        format!("{:.1}G", size as f64 / GB as f64)
    } else if size >= MB {
        format!("{:.1}M", size as f64 / MB as f64)
    } else if size >= KB {
        format!("{:.1}K", size as f64 / KB as f64)
    } else {
        format!("{size}B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_path_helpers() {
        assert_eq!(join_remote("/home/user", "a.txt"), "/home/user/a.txt");
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(parent_remote("/home/user"), "/home");
        assert_eq!(parent_remote("/home"), "/");
        assert_eq!(parent_remote("/"), "/");
    }

    #[test]
    fn human_size_formats() {
        assert_eq!(human_size(512), "512B");
        assert_eq!(human_size(2048), "2.0K");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0M");
    }

    #[test]
    fn safe_local_filename_blocks_path_traversal() {
        assert_eq!(safe_local_filename("report.txt"), Some("report.txt"));
        assert_eq!(safe_local_filename(".."), None);
        assert_eq!(safe_local_filename("../evil.bat"), None);
        assert_eq!(safe_local_filename("..\\evil.bat"), None);
        assert_eq!(safe_local_filename("/etc/passwd"), None);
    }
}
