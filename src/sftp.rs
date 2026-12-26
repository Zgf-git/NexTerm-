use std::collections::VecDeque;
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

use crate::editor::SaveOutcome;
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
        /// True only for messages emitted when a queued upload/download finishes.
        transfer_done: bool,
    },
    FileContent {
        path: String,
        result: Result<FileChunk, String>,
        append: bool,
    },
    FileSaved {
        path: String,
        outcome: SaveOutcome,
    },
}

pub struct FileChunk {
    pub text: String,
    pub next_offset: u64,
    pub truncated: bool,
    pub total_size: u64,
    pub mtime: Option<u32>,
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

#[derive(Clone, Debug)]
enum TransferJob {
    Upload {
        local: String,
        remote: String,
        size: u64,
    },
    Download {
        remote: String,
        local: String,
        size: u64,
    },
}

impl TransferJob {
    fn label(&self) -> String {
        match self {
            TransferJob::Upload { local, remote, .. } => format!(
                "上传 {}",
                local.rsplit(['/', '\\']).next().unwrap_or(remote)
            ),
            TransferJob::Download { remote, .. } => format!(
                "下载 {}",
                remote.rsplit('/').next().unwrap_or(remote)
            ),
        }
    }

    fn total(&self) -> u64 {
        match self {
            TransferJob::Upload { size, .. } | TransferJob::Download { size, .. } => *size,
        }
    }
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
    NewFile {
        name: String,
        focus: bool,
    },
    Rename {
        old_name: String,
        new_name: String,
        focus: bool,
    },
    Move {
        old_name: String,
        target: String,
        focus: bool,
    },
    Chmod {
        target_name: String,
        mode: String,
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
    queue: VecDeque<TransferJob>,
    current_job: Option<TransferJob>,
    last_failed: Option<(TransferJob, String)>,
    inline_input: Option<InlineInput>,
    pub refresh_pending: bool,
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
            queue: VecDeque::new(),
            current_job: None,
            last_failed: None,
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
                self.queue.clear();
                self.current_job = None;
                self.last_failed = None;
                self.status.clear();
            }
            SftpEvent::Connected(Err(error)) => {
                self.conn = SftpConnection::Failed(error.clone());
                self.busy = false;
                self.transfer = None;
                self.current_job = None;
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
            SftpEvent::Status {
                message,
                refresh,
                transfer_done,
            } => {
                self.busy = false;
                if transfer_done && self.transfer.is_some() {
                    // A transfer just finished: remember failures for one-click retry and then
                    // let the queue advance on the next UI frame.
                    self.transfer = None;
                    if let Some(job) = self.current_job.take()
                        && !message.starts_with("已")
                    {
                        self.last_failed = Some((job, message.clone()));
                    }
                }
                self.status = message;
                if refresh {
                    self.refresh_pending = true;
                }
            }
            SftpEvent::FileContent { .. } | SftpEvent::FileSaved { .. } => {
                // Handled by App's independent multi-tab remote editor.
            }
        }
    }

    pub fn sftp_session(&self) -> Option<Arc<SftpSession>> {
        match &self.conn {
            SftpConnection::Ready(s) => Some(Arc::clone(s)),
            _ => None,
        }
    }

    fn enqueue_job(&mut self, job: TransferJob) {
        let label = job.label();
        self.last_failed = None;
        if self.transfer.is_none() && self.queue.is_empty() {
            self.status = format!("准备传输：{label}");
        } else {
            self.status = format!("已加入队列：{label}（等待 {} 项）", self.queue.len() + 1);
        }
        self.queue.push_back(job);
    }

    /// Trigger uploading one or more local files into the current remote directory.
    /// Files are queued; the queue is pumped from `ready_ui`.
    pub fn start_upload_file(
        &mut self,
        local_path: &Path,
        _tab_id: u64,
        _tx: &Sender<SftpMsg>,
        _ctx: &egui::Context,
    ) {
        let sftp_ready = matches!(self.conn, SftpConnection::Ready(_));
        if !sftp_ready {
            self.status = "SFTP 尚未就绪".to_owned();
            return;
        }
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
        let size = std::fs::metadata(local_path).map(|m| m.len()).unwrap_or(0);
        self.enqueue_job(TransferJob::Upload {
            local: local_path.to_string_lossy().into_owned(),
            remote,
            size,
        });
    }

    fn enqueue_download(&mut self, entry: &RemoteEntry) {
        if !matches!(self.conn, SftpConnection::Ready(_)) {
            self.status = "SFTP 尚未就绪".to_owned();
            return;
        }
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
        self.enqueue_job(TransferJob::Download {
            remote,
            local: local.to_string_lossy().into_owned(),
            size: entry.size,
        });
    }

    /// Start the next queued transfer if none is currently running.
    fn pump_queue(
        &mut self,
        sftp: &Arc<SftpSession>,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        ctx: &egui::Context,
    ) {
        if self.transfer.is_some() {
            return;
        }
        while let Some(job) = self.queue.pop_front() {
            let cancel = Arc::new(AtomicBool::new(false));
            let label = job.label();
            let total = job.total();
            if let TransferJob::Upload { local, .. } = &job
                && !Path::new(local).is_file()
            {
                let msg = format!("本地文件不存在：{local}");
                self.last_failed = Some((job, msg));
                continue;
            }
            self.current_job = Some(job.clone());
            self.transfer = Some(TransferState {
                label,
                done: 0,
                total,
                cancel: Arc::clone(&cancel),
            });
            match job {
                TransferJob::Upload { local, remote, .. } => spawn_upload(
                    Arc::clone(sftp),
                    tab_id,
                    local,
                    remote,
                    cancel,
                    tx.clone(),
                    ctx.clone(),
                ),
                TransferJob::Download { remote, local, .. } => spawn_download(
                    Arc::clone(sftp),
                    tab_id,
                    remote,
                    local,
                    total,
                    cancel,
                    tx.clone(),
                    ctx.clone(),
                ),
            }
            break;
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        handle: Option<SshHandle>,
        palette: &UiPalette,
    ) -> Option<String> {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (icon_rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            ui_style::paint_icon(ui.painter(), icon_rect, Icon::Folder, palette.accent);
            ui.label(
                RichText::new("SFTP 文件")
                    .size(12.5)
                    .strong()
                    .color(palette.text_primary),
            );
            if self.is_ready() {
                ui_style::pill(
                    ui,
                    "● 在线",
                    palette.success,
                    ui_style::with_alpha(palette.success, 26),
                );
            }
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
                    if ui_style::icon_button(ui, palette, Icon::FilePlus, 22.0, false, false, "新建远程文件")
                        .clicked()
                    {
                        self.inline_input = Some(InlineInput::NewFile {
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
                return None;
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
                return None;
            }
        };

        self.ready_ui(ui, ctx, tab_id, tx, sftp, palette)
    }

    fn ready_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab_id: u64,
        tx: &Sender<SftpMsg>,
        sftp: Arc<SftpSession>,
        palette: &UiPalette,
    ) -> Option<String> {
        if self.transfer.is_none() && !self.queue.is_empty() {
            self.pump_queue(&sftp, tab_id, tx, ctx);
        }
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
            .corner_radius(CornerRadius::same(7))
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (ic_rect, _) = ui.allocate_exact_size(vec2(13.0, 13.0), Sense::hover());
                    ui_style::paint_icon(ui.painter(), ic_rect, Icon::Folder, palette.accent);
                    let edit = ui
                        .add(
                            TextEdit::singleline(&mut self.path_input)
                                .frame(egui::Frame::NONE)
                                .font(egui::FontId::monospace(11.5))
                                .desired_width((panel_w - 48.0).max(80.0)),
                        )
                        .on_hover_text("输入远程路径后按回车跳转");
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
            });
        ui.add_space(6.0);

        // Column header row
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(32.0);
            ui.label(RichText::new("名称").size(10.0).color(palette.text_muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("大小").size(10.0).color(palette.text_muted));
            });
        });
        ui.add_space(2.0);
        let (sep_rect, _) = ui.allocate_exact_size(vec2(panel_w, 1.0), Sense::hover());
        ui.painter().rect_filled(sep_rect, CornerRadius::ZERO, palette.border_subtle);
        ui.add_space(2.0);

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

        // Inline mkdir / new file / rename / move / chmod input bar
        let mut commit_mkdir: Option<String> = None;
        let mut commit_new_file: Option<String> = None;
        let mut commit_rename: Option<(String, String)> = None;
        let mut commit_move: Option<(String, String)> = None;
        let mut commit_chmod: Option<(String, String)> = None;
        if let Some(mut inline) = self.inline_input.take() {
            let (title, hint, confirm) = match &inline {
                InlineInput::Mkdir { .. } => ("新建远程文件夹", "文件夹名称", "创建"),
                InlineInput::NewFile { .. } => ("新建远程文件", "文件名，如 app.conf", "创建"),
                InlineInput::Rename { .. } => ("重命名（新名称）", "新名称", "确定"),
                InlineInput::Move { .. } => ("移动到（远程完整路径）", "/path/to/file", "移动"),
                InlineInput::Chmod { .. } => ("修改权限（八进制，如 644 / 755）", "644", "应用"),
            };
            let mut focus = match &inline {
                InlineInput::Mkdir { focus, .. }
                | InlineInput::NewFile { focus, .. }
                | InlineInput::Rename { focus, .. }
                | InlineInput::Move { focus, .. }
                | InlineInput::Chmod { focus, .. } => *focus,
            };
            let target_line = match &inline {
                InlineInput::Move {
                    old_name, target, ..
                } => Some(format!("当前：{old_name}  →  {target}")),
                InlineInput::Rename { old_name, .. } => Some(format!("目标：{old_name}")),
                InlineInput::Chmod { target_name, .. } => Some(format!("目标：{target_name}")),
                _ => None,
            };
            let field: &mut String = match &mut inline {
                InlineInput::Mkdir { name, .. } | InlineInput::NewFile { name, .. } => name,
                InlineInput::Rename { new_name, .. } => new_name,
                InlineInput::Move { target, .. } => target,
                InlineInput::Chmod { mode, .. } => mode,
            };
            let mut commit_tag: Option<u8> = None;
            let mut cancel_inline = false;
            egui::Frame::NONE
                .fill(palette.surface_bg)
                .stroke(Stroke::new(1.0, palette.accent))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(title)
                            .size(11.0)
                            .color(palette.text_secondary),
                    );
                    ui.horizontal(|ui| {
                        let edit = ui.add(
                            TextEdit::singleline(field)
                                .desired_width((panel_w - 130.0).max(80.0))
                                .hint_text(hint),
                        );
                        if focus {
                            edit.request_focus();
                            focus = false;
                        }
                        let focused_or_lost = edit.has_focus() || edit.lost_focus();
                        let enter = focused_or_lost && ui.input(|i| i.key_pressed(Key::Enter));
                        let esc = focused_or_lost && ui.input(|i| i.key_pressed(Key::Escape));
                        if esc {
                            cancel_inline = true;
                        } else if enter || ui.small_button(confirm).clicked() {
                            commit_tag = Some(1);
                        }
                        if ui.small_button("取消").clicked() {
                            cancel_inline = true;
                        }
                    });
                    if let Some(line) = &target_line {
                        ui.label(
                            RichText::new(line)
                                .size(10.5)
                                .color(palette.text_muted),
                        );
                    }
                });
            let mut handled = false;
            if commit_tag.is_some() {
                match &inline {
                    InlineInput::Mkdir { name, .. } => commit_mkdir = Some(name.clone()),
                    InlineInput::NewFile { name, .. } => commit_new_file = Some(name.clone()),
                    InlineInput::Rename {
                        old_name, new_name, ..
                    } => commit_rename = Some((old_name.clone(), new_name.clone())),
                    InlineInput::Move {
                        old_name, target, ..
                    } => commit_move = Some((old_name.clone(), target.clone())),
                    InlineInput::Chmod { target_name, mode, .. } => {
                        commit_chmod = Some((target_name.clone(), mode.clone()))
                    }
                }
                handled = true;
            }
            if !cancel_inline && !handled {
                self.inline_input = Some(inline);
            }
            ui.add_space(4.0);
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
        if let Some(name) = commit_new_file {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !trimmed.contains('/') && !self.busy {
                let target = join_remote(&self.path, trimmed);
                self.busy = true;
                self.status = format!("创建文件：{trimmed}");
                spawn_create_file(
                    Arc::clone(&sftp),
                    tab_id,
                    target,
                    tx.clone(),
                    ctx.clone(),
                );
            }
            self.inline_input = None;
        }
        if let Some((old_name, new_name)) = commit_rename {
            let trimmed = new_name.trim();
            if !trimmed.is_empty() && trimmed != old_name && !trimmed.contains('/') && !self.busy {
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
        if let Some((old_name, target)) = commit_move {
            let target = target.trim();
            let old_path = join_remote(&self.path, &old_name);
            if !target.is_empty() && target != old_path && !self.busy {
                self.busy = true;
                self.status = format!("移动：{old_name} → {target}");
                spawn_rename(
                    Arc::clone(&sftp),
                    tab_id,
                    old_path,
                    target.to_owned(),
                    tx.clone(),
                    ctx.clone(),
                );
            }
            self.inline_input = None;
        }
        if let Some((target_name, mode_text)) = commit_chmod {
            let path = join_remote(&self.path, &target_name);
            match parse_mode(&mode_text) {
                Some(mode) if !self.busy => {
                    self.busy = true;
                    self.status = format!("修改权限：{target_name} → {mode:o}");
                    spawn_chmod(Arc::clone(&sftp), tab_id, path, mode, tx.clone(), ctx.clone());
                }
                Some(_) => {}
                None => {
                    self.status = "权限格式无效：请输入 3-4 位八进制，如 644 或 755".to_owned();
                }
            }
            self.inline_input = None;
        }

        // File list with hover-visible download / rename / delete actions + context menu
        enum RowAction {
            Navigate(String),
            Select(usize),
            Download(usize),
            Edit(usize),
            StartRename(String),
            Move(usize),
            Chmod(usize),
            Delete(usize),
            CopyPath(String),
        }
        let mut row_action: Option<RowAction> = None;
        let mut edit_request: Option<String> = None;

        let bottom_reserve = if self.transfer.is_some() {
            206.0
        } else if self.last_failed.is_some() || !self.queue.is_empty() {
            164.0
        } else {
            128.0
        };
        let list_height = (ui.available_height() - bottom_reserve).max(90.0);
        ScrollArea::vertical()
            .id_salt(("sftp_list", tab_id))
            .auto_shrink([false, false])
            .max_height(list_height)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if self.entries.is_empty() {
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| {
                        if self.busy {
                            ui.spinner();
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(&self.status)
                                    .size(11.5)
                                    .color(palette.text_secondary),
                            );
                        } else {
                            let (ir, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                            ui_style::paint_icon(
                                ui.painter(),
                                Rect::from_center_size(ir.center(), vec2(24.0, 24.0)),
                                Icon::Folder,
                                palette.text_muted,
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("目录为空")
                                    .size(12.0)
                                    .color(palette.text_secondary),
                            );
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new("拖入文件即可上传，或点击右上角新建文件")
                                    .size(10.5)
                                    .color(palette.text_muted),
                            );
                        }
                    });
                    return;
                }
                let row_w = (panel_w - 4.0).max(160.0);
                let any_popup = egui::Popup::is_any_open(ctx);
                let clip_rect = ui.clip_rect();
                let dir_path = self.path.as_str();
                let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
                for (idx, entry) in self.entries.iter().enumerate() {
                    let is_selected = self.selected == Some(idx);
                    let (row_rect, _) =
                        ui.allocate_exact_size(vec2(row_w, 30.0), Sense::hover());
                    let hovered = !any_popup
                        && pointer_pos.is_some_and(|p| clip_rect.contains(p) && row_rect.contains(p));

                    let fill = if is_selected {
                        palette.accent_soft
                    } else if hovered {
                        palette.hover_bg
                    } else {
                        Color32::TRANSPARENT
                    };
                    if fill != Color32::TRANSPARENT {
                        ui.painter()
                            .rect_filled(row_rect, CornerRadius::same(6), fill);
                    }
                    if is_selected {
                        let bar = Rect::from_min_max(
                            Pos2::new(row_rect.min.x, row_rect.min.y + 6.0),
                            Pos2::new(row_rect.min.x + 2.5, row_rect.max.y - 6.0),
                        );
                        ui.painter()
                            .rect_filled(bar, CornerRadius::same(1), palette.accent);
                    }

                    let actions_w = if entry.is_dir { 50.0 } else { 74.0 };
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

                    row_resp.context_menu(|ui| {
                        if entry.is_dir {
                            if ui.button("打开目录").clicked() {
                                row_action =
                                    Some(RowAction::Navigate(join_remote(dir_path, &entry.name)));
                                ui.close();
                            }
                        } else if ui.button("下载到本地").clicked() {
                            row_action = Some(RowAction::Download(idx));
                            ui.close();
                        }
                        if !entry.is_dir && is_text_file(&entry.name) && ui.button("在线编辑").clicked() {
                            row_action = Some(RowAction::Edit(idx));
                            ui.close();
                        }
                        if ui.button("复制远程路径").clicked() {
                            row_action =
                                Some(RowAction::CopyPath(join_remote(dir_path, &entry.name)));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("重命名").clicked() {
                            row_action = Some(RowAction::StartRename(entry.name.clone()));
                            ui.close();
                        }
                        if ui.button("移动到…").clicked() {
                            row_action = Some(RowAction::Move(idx));
                            ui.close();
                        }
                        if ui.button("修改权限…").clicked() {
                            row_action = Some(RowAction::Chmod(idx));
                            ui.close();
                        }
                        if ui.button("删除").clicked() {
                            row_action = Some(RowAction::Delete(idx));
                            ui.close();
                        }
                    });

                    // Tinted file-type badge: folders use the accent tint, text/code files are
                    // tinted by category, unknown binaries stay muted.
                    let (icon_kind, icon_color) = if entry.is_dir {
                        (Icon::Folder, palette.accent)
                    } else {
                        file_badge(&entry.name, palette)
                    };
                    let chip_rect = Rect::from_center_size(
                        Pos2::new(row_rect.min.x + 17.0, row_rect.center().y),
                        vec2(22.0, 22.0),
                    );
                    let chip_bg = if entry.is_dir {
                        palette.accent_soft
                    } else {
                        ui_style::with_alpha(icon_color, if palette.is_light { 24 } else { 32 })
                    };
                    ui.painter()
                        .rect_filled(chip_rect, CornerRadius::same(6), chip_bg);
                    let icon_rect = Rect::from_center_size(chip_rect.center(), vec2(13.0, 13.0));
                    ui_style::paint_icon(ui.painter(), icon_rect, icon_kind, icon_color);

                    // Name (left, truncated) + size (right, hidden while row actions show)
                    let text_right = if hovered {
                        row_rect.max.x - actions_w - 4.0
                    } else if entry.is_dir {
                        row_rect.max.x - 6.0
                    } else {
                        row_rect.max.x - 54.0
                    };
                    let text_rect = Rect::from_min_max(
                        Pos2::new(row_rect.min.x + 32.0, row_rect.min.y),
                        Pos2::new(text_right.max(row_rect.min.x + 44.0), row_rect.max.y),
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
                                .strong()
                                .color(if is_selected || hovered || entry.is_dir {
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
                            && is_text_file(&entry.name)
                            && ui_style::icon_button(
                                &mut act_ui,
                                palette,
                                Icon::FileText,
                                20.0,
                                false,
                                false,
                                "在线编辑（双击也可打开）",
                            )
                            .clicked()
                        {
                            row_action = Some(RowAction::Edit(idx));
                        }
                        if !entry.is_dir
                            && ui_style::icon_button(
                                &mut act_ui,
                                palette,
                                Icon::Download,
                                20.0,
                                false,
                                false,
                                "下载到本地目录",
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
            Some(RowAction::Download(idx)) => {
                if let Some(entry) = self.entries.get(idx).cloned()
                    && !entry.is_dir {
                        self.enqueue_download(&entry);
                    }
            }
            Some(RowAction::Edit(idx)) => {
                if let Some(entry) = self.entries.get(idx).cloned()
                    && !entry.is_dir {
                    edit_request = Some(join_remote(&self.path, &entry.name));
                }
            }
            Some(RowAction::StartRename(old_name)) => {
                self.inline_input = Some(InlineInput::Rename {
                    new_name: old_name.clone(),
                    old_name,
                    focus: true,
                });
            }
            Some(RowAction::Move(idx)) => {
                if let Some(entry) = self.entries.get(idx).cloned() {
                    let full = join_remote(&self.path, &entry.name);
                    self.inline_input = Some(InlineInput::Move {
                        old_name: entry.name,
                        target: full,
                        focus: true,
                    });
                }
            }
            Some(RowAction::Chmod(idx)) => {
                if let Some(entry) = self.entries.get(idx).cloned() {
                    self.inline_input = Some(InlineInput::Chmod {
                        target_name: entry.name,
                        mode: if entry.is_dir { "755" } else { "644" }.to_owned(),
                        focus: true,
                    });
                }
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

        ui.add_space(4.0);

        // Active transfer card
        let mut cancel_transfer = false;
        if let Some(t) = &self.transfer {
            let frac = if t.total > 0 {
                (t.done as f32 / t.total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            egui::Frame::NONE
                .fill(palette.surface_bg)
                .stroke(Stroke::new(1.0, palette.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui_style::pill(
                            ui,
                            "传输中",
                            palette.accent,
                            palette.accent_soft,
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(&t.label)
                                    .size(11.0)
                                    .color(palette.text_primary),
                            )
                            .truncate(),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui_style::icon_button(ui, palette, Icon::Close, 20.0, false, true, "取消传输")
                                .clicked()
                            {
                                cancel_transfer = true;
                            }
                            let text = if t.total > 0 {
                                format!(
                                    "{:.0}% · {}/{}",
                                    frac * 100.0,
                                    human_size(t.done),
                                    human_size(t.total)
                                )
                            } else {
                                human_size(t.done)
                            };
                            ui.label(RichText::new(text).size(10.5).color(palette.text_secondary));
                        });
                    });
                    ui.add_space(2.0);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_height(5.0)
                            .fill(palette.accent),
                    );
                });
        }
        if cancel_transfer {
            if let Some(t) = &self.transfer {
                t.cancel.store(true, Ordering::SeqCst);
            }
            self.status = "正在取消传输…".to_owned();
        }
        let mut retry_failed = false;
        let mut drop_failed = false;
        let mut clear_queue = false;
        if self.last_failed.is_some() || !self.queue.is_empty() {
            let failed_msg = self.last_failed.as_ref().map(|(_, e)| e.clone());
            let queued = self.queue.len();
            egui::Frame::NONE
                .fill(palette.surface_bg)
                .stroke(Stroke::new(1.0, palette.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    if let Some(msg) = &failed_msg {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (ic, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                            ui_style::paint_icon(ui.painter(), ic, Icon::Close, palette.danger);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("传输失败：{msg}"))
                                        .size(10.5)
                                        .color(palette.danger),
                                )
                                .truncate(),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui_style::ghost_button(ui, palette, "丢弃").clicked() {
                                    drop_failed = true;
                                }
                                if ui_style::ghost_button(ui, palette, "重试").clicked() {
                                    retry_failed = true;
                                }
                            });
                        });
                    }
                    if queued > 0 {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("等待队列 · {queued} 项"))
                                    .size(10.5)
                                    .color(palette.text_secondary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui_style::ghost_button(ui, palette, "清空队列").clicked() {
                                    clear_queue = true;
                                }
                            });
                        });
                    }
                });
        }
        if retry_failed && let Some((job, _)) = self.last_failed.take() {
            self.queue.push_front(job);
            self.status = "已重新加入队列".to_owned();
        }
        if drop_failed {
            self.last_failed = None;
        }
        if clear_queue {
            self.queue.clear();
            self.status = "已清空等待队列".to_owned();
        }

        // Always-visible Download dir + Upload path controls, grouped in one compact card
        ui.add_space(4.0);
        let dl_input_w = (panel_w - 104.0).max(80.0);
        let up_input_w = (panel_w - 116.0).max(80.0);
        egui::Frame::NONE
            .fill(palette.surface_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new("下载到").size(11.0).color(palette.text_secondary));
                    ui.add(
                        TextEdit::singleline(&mut self.download_dir)
                            .desired_width(dl_input_w)
                            .font(egui::FontId::proportional(11.5)),
                    );
                    if ui_style::icon_button(ui, palette, Icon::Download, 24.0, false, false, "下载当前选中的远程文件（可连续加入队列；也可双击或悬停文件行下载）")
                        .clicked()
                    {
                        match self.selected.and_then(|i| self.entries.get(i)).cloned() {
                            Some(entry) if !entry.is_dir => {
                                self.enqueue_download(&entry);
                            }
                            Some(_) => {
                                self.status = "暂不支持直接下载文件夹，请选择单个文件".to_owned();
                            }
                            None => {
                                self.status =
                                    "请先在列表中点击选择一个远程文件，或直接双击文件下载".to_owned();
                            }
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new("上传到").size(11.0).color(palette.text_secondary));
                    ui.add(
                        TextEdit::singleline(&mut self.upload_path)
                            .desired_width(up_input_w)
                            .font(egui::FontId::proportional(11.5))
                            .hint_text("本地路径，多文件用 ; 分隔，或直接拖入窗口"),
                    );
                    if ui_style::accent_button(ui, palette, "上传")
                        .on_hover_text("支持多个文件用分号分隔；将按顺序加入传输队列")
                        .clicked()
                    {
                        let raw = self.upload_path.trim().to_owned();
                        if raw.is_empty() {
                            self.status = "请填写本地文件路径，或直接拖拽文件到窗口".to_owned();
                        } else {
                            let parts: Vec<String> = raw
                                .split(';')
                                .map(|s| s.trim().trim_matches('"').to_owned())
                                .filter(|s| !s.is_empty())
                                .collect();
                            for part in &parts {
                                self.start_upload_file(&PathBuf::from(part), tab_id, tx, ctx);
                            }
                        }
                    }
                });
            });

        if !self.status.is_empty() {
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(&self.status)
                        .size(10.5)
                        .color(palette.text_muted),
                )
                .truncate(),
            );
        }

        edit_request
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
                transfer_done: true,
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
                transfer_done: true,
            },
        });
        ctx.request_repaint();
    });
}

/// Pick a tint + icon for a file row so different kinds of files are easy to scan.
fn file_badge(name: &str, palette: &UiPalette) -> (Icon, Color32) {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let is_code = matches!(
        ext,
        "rs" | "go" | "c" | "cpp" | "h" | "hpp" | "java" | "kt" | "swift" | "ts" | "tsx"
            | "js" | "jsx" | "py" | "rb" | "php" | "lua" | "sh" | "bash" | "zsh" | "fish"
            | "sql" | "vue" | "svelte" | "dart" | "scala" | "hs" | "ex" | "exs" | "clj"
            | "proto" | "tf" | "hcl" | "css" | "scss" | "html" | "xml"
    );
    let is_config = matches!(
        ext,
        "json" | "toml" | "yaml" | "yml" | "ini" | "conf" | "config" | "cfg" | "env"
            | "properties" | "lock" | "gradle" | "mk" | "mod" | "sum"
    );
    let is_doc = matches!(ext, "md" | "txt" | "log" | "csv");
    if is_code {
        (Icon::FileText, palette.accent)
    } else if is_config {
        (Icon::FileText, palette.warning)
    } else if is_doc {
        (Icon::FileText, palette.success)
    } else {
        (Icon::FileText, palette.text_muted)
    }
}

pub fn is_text_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    matches!(
        ext,
        "txt" | "md" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "json" | "toml" | "yaml"
            | "yml" | "xml" | "html" | "css" | "scss" | "less" | "sh" | "bash" | "zsh" | "fish"
            | "conf" | "config" | "cfg" | "ini" | "env" | "gitignore" | "dockerfile" | "log"
            | "csv" | "sql" | "c" | "cpp" | "h" | "hpp" | "java" | "go" | "rb" | "php" | "lua"
            | "vim" | "pl" | "pm" | "r" | "swift" | "kt" | "scala" | "hs" | "ex" | "exs"
            | "erl" | "clj" | "cljs" | "edn" | "dart" | "vue" | "svelte" | "astro" | "proto"
            | "graphql" | "gql" | "prisma" | "tf" | "hcl" | "nomad" | "rego" | "cue"
            | "properties" | "gradle" | "lock" | "sum" | "mod" | "mk" | "makefile"
    ) || matches!(lower.as_str(), "dockerfile" | "makefile" | "cmakelists.txt" | "cargo.toml" | "cargo.lock")
}

/// Decode the UTF-8 prefix of a chunk read with `max_bytes + 1` bytes.
///
/// Returns `(text, truncated)`. A multi-byte character cut by the chunk boundary is held back
/// for the next chunk; genuinely invalid UTF-8 (binary files) is reported as an error instead
/// of silently showing an empty editable buffer.
fn decode_text_chunk(buf: &[u8], max_bytes: usize) -> Result<(String, bool), String> {
    let cap = buf.len().min(max_bytes);
    // Only an extra byte beyond `max_bytes` proves the file continues.
    let more_data = buf.len() > max_bytes;
    let mut valid_len = cap;
    if let Err(err) = std::str::from_utf8(&buf[..valid_len]) {
        let valid_up_to = err.valid_up_to();
        let incomplete_tail = err.error_len().is_none();
        if more_data && incomplete_tail && valid_up_to > 0 && valid_len - valid_up_to <= 3 {
            valid_len = valid_up_to;
        } else {
            return Err("文件不是有效的 UTF-8 文本（可能含二进制数据），无法在线编辑".to_owned());
        }
    }
    let text = String::from_utf8(buf[..valid_len].to_vec())
        .map_err(|_| "文件不是有效的 UTF-8 文本（可能含二进制数据），无法在线编辑".to_owned())?;
    Ok((text, more_data))
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_read_file_chunk(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    offset: u64,
    max_bytes: u64,
    append: bool,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let result: Result<FileChunk, String> = async {
            use tokio::io::AsyncSeekExt;
            let mut remote = sftp
                .open(remote_path.clone())
                .await
                .map_err(|e| format!("打开远程文件失败: {e}"))?;
            let meta = remote.metadata().await.ok();
            let total_size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(system_time_to_unix);
            if offset > 0 {
                remote
                    .seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(|e| format!("定位文件偏移失败: {e}"))?;
            }
            let read_limit = max_bytes.saturating_add(1);
            let mut buf = Vec::with_capacity(max_bytes.min(1024 * 1024) as usize);
            let mut limited = remote.take(read_limit);
            limited
                .read_to_end(&mut buf)
                .await
                .map_err(|e| format!("读取远程文件失败: {e}"))?;
            drop(limited);

            let (text, truncated) = decode_text_chunk(&buf, max_bytes as usize)?;
            let consumed = text.len() as u64;
            Ok(FileChunk {
                text,
                next_offset: offset + consumed,
                truncated,
                total_size,
                mtime,
            })
        }
        .await;
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::FileContent {
                path: remote_path,
                result,
                append,
            },
        });
        ctx.request_repaint();
    });
}

/// Write the editor buffer back to the remote file with optimistic concurrency checking:
/// if the remote file's size/mtime differs from what the editor loaded (and `force` is false),
/// report `SaveOutcome::Conflict` instead of silently overwriting someone else's changes.
#[allow(clippy::too_many_arguments)]
pub fn spawn_write_remote_file(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    content: String,
    expected_mtime: Option<u32>,
    expected_size: u64,
    force: bool,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let outcome: SaveOutcome = async {
            let current_meta = sftp.metadata(remote_path.clone()).await.ok();
            let cur_mtime = current_meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(system_time_to_unix);
            let cur_size = current_meta.as_ref().map(|m| m.len());
            if !force {
                let mtime_changed = match (expected_mtime, cur_mtime) {
                    (Some(exp), Some(cur)) => exp != cur,
                    _ => false,
                };
                let size_changed = cur_size.is_some_and(|cs| cs != expected_size);
                // Only treat as conflict when the server actually reports the metadata we rely on.
                let metadata_available = cur_size.is_some() || cur_mtime.is_some();
                if metadata_available && (mtime_changed || size_changed) {
                    return SaveOutcome::Conflict {
                        mtime: cur_mtime,
                        size: cur_size.unwrap_or(expected_size),
                    };
                }
            }
            let written_len = content.len() as u64;
            let mut remote = match sftp.create(remote_path.clone()).await {
                Ok(file) => file,
                Err(e) => return SaveOutcome::Failed(format!("创建远程文件失败: {e}")),
            };
            if let Err(e) = remote.write_all(content.as_bytes()).await {
                return SaveOutcome::Failed(format!("写入远程文件失败: {e}"));
            }
            if let Err(e) = remote.shutdown().await {
                return SaveOutcome::Failed(format!("关闭远程文件失败: {e}"));
            }
            let new_meta = sftp.metadata(remote_path.clone()).await.ok();
            let new_mtime = new_meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(system_time_to_unix)
                // Keep the previous baseline if the server doesn't expose mtime.
                .or(expected_mtime);
            let new_size = new_meta
                .as_ref()
                .map(|m| m.len())
                .unwrap_or(written_len)
                .max(written_len);
            SaveOutcome::Saved {
                mtime: new_mtime,
                size: new_size,
            }
        }
        .await;
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::FileSaved {
                path: remote_path,
                outcome,
            },
        });
        ctx.request_repaint();
    });
}

fn system_time_to_unix(t: std::time::SystemTime) -> Option<u32> {
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
}

/// Parse an octal permission string like `644`, `0755` (up to 4 digits).
pub fn parse_mode(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 4 || !trimmed.chars().all(|c| ('0'..='7').contains(&c)) {
        return None;
    }
    u32::from_str_radix(trimmed, 8).ok().filter(|m| *m <= 0o7777)
}

fn spawn_create_file(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let message = match async {
            // Refuse to silently truncate an existing file: `create` would overwrite it.
            if sftp.metadata(remote_path.clone()).await.is_ok() {
                return Err(format!("文件已存在，未覆盖：{remote_path}"));
            }
            let mut remote = sftp
                .create(remote_path.clone())
                .await
                .map_err(|e| format!("创建文件失败: {e}"))?;
            remote
                .shutdown()
                .await
                .map_err(|e| format!("关闭文件失败: {e}"))?;
            Ok(())
        }
        .await
        {
            Ok(()) => format!("已创建文件 {remote_path}"),
            Err(e) => e,
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: true,
                transfer_done: false,
            },
        });
        ctx.request_repaint();
    });
}

fn spawn_chmod(
    sftp: Arc<SftpSession>,
    tab_id: u64,
    remote_path: String,
    mode: u32,
    tx: Sender<SftpMsg>,
    ctx: egui::Context,
) {
    runtime().spawn(async move {
        let attrs = russh_sftp::protocol::FileAttributes {
            permissions: Some(mode),
            ..Default::default()
        };
        let message = match sftp.set_metadata(remote_path.clone(), attrs).await {
            Ok(()) => format!("已修改权限：{remote_path} → {mode:o}"),
            Err(e) => format!("修改权限失败: {e}"),
        };
        let _ = tx.send(SftpMsg {
            tab_id,
            event: SftpEvent::Status {
                message,
                refresh: true,
                transfer_done: false,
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
                transfer_done: false,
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
                transfer_done: false,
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
                transfer_done: false,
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
    fn decode_text_chunk_handles_utf8_boundaries_and_binary() {
        // Complete ASCII file.
        assert_eq!(decode_text_chunk(b"hello", 10).unwrap(), ("hello".to_owned(), false));
        // Chunk boundary lands inside the 3rd CJK character: hold back the 2 incomplete bytes.
        let cjk = "你好世界".as_bytes();
        let mut buf = cjk[..8].to_vec(); // 6 bytes ("你好") + 2 bytes of "世"
        assert_eq!(buf.len(), 8);
        let (text, truncated) = decode_text_chunk(&buf, 7).unwrap();
        assert_eq!(text, "你好");
        assert!(truncated);
        // Retry from the held-back offset returns the rest without truncation.
        buf = cjk[6..].to_vec();
        let (text, truncated) = decode_text_chunk(&buf, 7).unwrap();
        assert_eq!(text, "世界");
        assert!(!truncated);
        // Exact multiple of max_bytes is not truncated.
        let (text, truncated) = decode_text_chunk(&cjk[..6], 6).unwrap();
        assert_eq!(text, "你好");
        assert!(!truncated);
        // Binary/invalid UTF-8 must error, never decode as an empty file.
        assert!(decode_text_chunk(&[0xff, 0xfe, 0x00], 10).is_err());
        // Invalid byte even when the file continues past the chunk.
        assert!(decode_text_chunk(&[b'a', 0xff, b'b', 0x00], 3).is_err());
        // Truncated sequence at actual EOF is invalid.
        assert!(decode_text_chunk(&[b'a', 0xE4, 0xB8], 10).is_err());
    }

    #[test]
    fn safe_local_filename_blocks_path_traversal() {
        assert_eq!(safe_local_filename("report.txt"), Some("report.txt"));
        assert_eq!(safe_local_filename(".."), None);
        assert_eq!(safe_local_filename("../evil.bat"), None);
        assert_eq!(safe_local_filename("..\\evil.bat"), None);
        assert_eq!(safe_local_filename("/etc/passwd"), None);
    }

    #[test]
    fn parse_mode_accepts_valid_octal_and_rejects_junk() {
        assert_eq!(parse_mode("644"), Some(0o644));
        assert_eq!(parse_mode(" 755 "), Some(0o755));
        assert_eq!(parse_mode("4755"), Some(0o4755));
        assert_eq!(parse_mode("0"), Some(0));
        assert_eq!(parse_mode(""), None);
        assert_eq!(parse_mode("888"), None);
        assert_eq!(parse_mode("rwxr-xr-x"), None);
        assert_eq!(parse_mode("10000"), None);
        assert_eq!(parse_mode("-644"), None);
    }

    #[test]
    fn chunked_read_reassembles_utf8_across_every_boundary() {
        let repeated = "混合 ascii 与 émoji 🌍 e\u{301} ".repeat(40);
        let samples = [
            "hello 世界 🚀 café e\u{301} — fin\n",
            "🚀🚀🚀",
            "a中b🚀c\u{301}d",
            repeated.as_str(),
        ];
        for sample in samples {
            let bytes = sample.as_bytes();
            for max_bytes in [4usize, 5, 7, 8, 13, 16, 31, 64, 4096] {
                let mut offset = 0usize;
                let mut assembled = String::new();
                let mut rounds = 0usize;
                loop {
                    assert!(offset <= bytes.len());
                    let remaining = &bytes[offset..];
                    let read_len = remaining.len().min(max_bytes + 1);
                    let (text, truncated) = decode_text_chunk(&remaining[..read_len], max_bytes)
                        .unwrap_or_else(|e| {
                            panic!("decode failed at offset {offset}, max_bytes {max_bytes}: {e}")
                        });
                    assert!(!text.is_empty(), "no progress at offset {offset}");
                    assembled.push_str(&text);
                    offset += text.len();
                    rounds += 1;
                    assert!(rounds < 10_000, "chunk loop did not converge");
                    if !truncated {
                        break;
                    }
                }
                assert_eq!(
                    assembled, sample,
                    "reassembly mismatch for max_bytes={max_bytes}"
                );
            }
        }
    }
}
