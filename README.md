<div align="center">

# NexTerm

**极速、现代、100% 纯 Rust 编写的跨平台桌面终端**

本地终端 · SSH · SFTP · 服务器实时监控 · AI Agent 会话上下文沉淀与续接

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey.svg)](#安装与编译)
[![CI](https://github.com/Zgf-git/NexTerm-/actions/workflows/ci.yml/badge.svg)](https://github.com/Zgf-git/NexTerm-/actions/workflows/ci.yml)

**简体中文** | [English](README_EN.md)

</div>

---

## 界面预览

<table>
  <tr>
    <td align="center"><b>暗色模式（Nord 主题）</b></td>
    <td align="center"><b>亮色模式（Solarized Light 主题）</b></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/nexterm-dark.png" alt="NexTerm Dark Mode" /></td>
    <td><img src="docs/screenshots/nexterm-light.jpg" alt="NexTerm Light Mode" /></td>
  </tr>
</table>

---

## 为什么选择 NexTerm？

- **纯 Rust 原生性能，拒绝 Electron 臃肿**：基于 `alacritty_terminal` + `egui`/`wgpu` GPU 加速渲染，启动秒开、内存占用极低、单可执行文件绿色运行。
- **现代无边框桌面美学**：融合式标题栏与标签页、全套自绘矢量图标、左侧 Activity Bar、扁平悬停列表与底部状态栏，内置 6 套经典主题全界面联动。
- **专为 AI 编程与高频 SSH 运维打造**：内置 **50,000 行回滚缓冲**与 **一键会话记录沉淀（Markdown / TXT / JSON）**，下次一键把上下文路径续接给终端里的 CLI AI Agent（Claude Code、Codex、Gemini CLI、Kimi Code 等），告别上下文丢失。
- **安全可审计**：全项目 **0 处 `unsafe`**，零遥测、零云端上传；SSH 密码与私钥口令仅存入系统原生凭据管理器（Windows 凭据管理器 / macOS 钥匙串），绝不明文落盘。

---

## 核心功能

### 终端体验
- **跨平台本地终端**：Windows（PowerShell / cmd / WSL）、macOS（`/bin/zsh -l` Login Shell）、Linux（`$SHELL`）。
- **多标签与递归分屏**：支持任意左右/上下递归分屏、拖拽分隔条调整比例、`Alt + 方向键` 切窗格、双击标签原位重命名、中键关闭。
- **精细交互手感**：双击选词、三击选行、右键上下文菜单、**单窗格独立字号缩放**（`Ctrl/Cmd + 滚轮` 或 `Ctrl/Cmd + =/-`）、`Ctrl/Cmd + Shift + F` 全历史回滚高亮搜索、中文 IME 候选窗精准跟随。
- **外观定制与热生效**：内置 `VS Code Dark+`、`One Dark`、`Tokyo Night`、`Dracula`、`Nord`、`Solarized Light` 6 套配色主题，支持系统等宽字体与 CJK 回退字体热切换、行高倍率调节，配置自动持久化。

### SSH、SFTP 与服务器实时监控
- **SSH 进阶能力**：支持密码与带口令私钥认证、自定义 **心跳保活（Keepalive）**、首次连接弹出 **SHA-256 主机密钥指纹确认窗**（防中间人攻击）、**本地端口转发（`-L`）**（仅绑定 `127.0.0.1`，关闭自动释放）。
- **SFTP 深度融合**：可编辑路径回车直达、文件行悬停/双击一键下载、**Windows/macOS 拖拽文件直接上传**、大文件传输实时进度条与随时取消、新建远程文件夹、重命名、删除、复制远程路径，内置下载路径穿越防护。
- **零侵入服务器实时监控条**：连上 Linux SSH 后，底部状态栏自动每 3 秒展示 **CPU、内存、根分区磁盘、网络上下行速率（↓/↑）、1 分钟负载（LOAD）**，无需在服务器安装任何 Agent，可一键开关。

### 会话管理、命令片段与 AI Agent 上下文沉淀
- **会话管理**：支持会话分组折叠、实时搜索过滤、双击连接、JSON 连接配置导入/导出（不含明文密码）、**一键导入 `~/.ssh/config`**。
- **命令片段（Snippets）**：常用命令分组收藏与搜索，支持“发送后自动回车执行”或“仅填入命令行待确认”。
- **AI Agent 会话沉淀与续接**：按 `Ctrl/Cmd + Shift + S` 一键清洗 ANSI 控制码并导出当前窗格完整记录（支持 **Markdown / 纯文本 / JSON**）到指定沉淀目录；在侧边栏“历史沉淀”中支持预览、复制全文，以及点击 **「续接给 Agent」** 一键填入上下文续接指令。

---

## 常用快捷键

| 功能 | Windows / Linux | macOS |
| --- | --- | --- |
| 新建本地终端 | `Ctrl + Shift + T` | `Cmd + T` |
| 关闭当前窗格 / 标签 | `Ctrl + Shift + W` | `Cmd + W` |
| 向右分屏 / 向下分屏 | `Ctrl + Shift + D` / `Ctrl + Shift + E` | `Cmd + D` / `Cmd + Shift + E` |
| 切换标签页 | `Ctrl + Tab` / `Alt + 1..9` | `Ctrl + Tab` / `Cmd + 1..9` |
| 分屏窗格焦点切换 | `Alt + 方向键` | `Alt + 方向键` |
| 终端全历史搜索 | `Ctrl + Shift + F` | `Cmd + F` |
| 导出会话记录（沉淀上下文） | `Ctrl + Shift + S` | `Cmd + S` |
| 当前窗格缩放 / 重置字号 | `Ctrl + 滚轮` / `Ctrl + =/-/0` | `Cmd + 滚轮` / `Cmd + =/-/0` |
| 复制 / 粘贴 | `Ctrl + Shift + C` / `Ctrl + Shift + V` | `Cmd + C` / `Cmd + V` |
| 打开设置面板 | `Ctrl + ,` | `Cmd + ,` |

---

## 安装与编译

### 方式一：直接下载预编译版本
前往 [GitHub Releases](https://github.com/Zgf-git/NexTerm-/releases) 下载对应平台的压缩包，解压后即可运行。

### 方式二：从源码编译

**前置依赖**（因 `russh` 底层加密库 `aws-lc-sys` 需要 CMake 编译）：
- **Windows**：Rust stable (MSVC) + Visual Studio C++ 生成工具 + `CMake` + `NASM`
- **macOS**：Xcode Command Line Tools (`xcode-select --install`) + Rust stable + `brew install cmake`（Intel Mac 另需 `brew install nasm`，详见 [MACOS_BUILD.md](MACOS_BUILD.md)）
- **Linux**：Rust stable + `gcc` / `cmake` / `make` + 系统图形开发库

```bash
git clone https://github.com/Zgf-git/NexTerm-.git
cd NexTerm-
cargo run --release
```

编译产物位于 `target/release/nexterm`（Windows 为 `target\release\nexterm.exe`）。

---

## 技术栈与目录结构

- **终端内核**：`alacritty_terminal 0.26`
- **PTY**：`portable-pty 0.9`（ConPTY / Unix PTY）
- **UI & GPU 渲染**：`eframe` / `egui 0.38` + `wgpu`
- **SSH / SFTP**：`russh 0.66` + `russh-sftp 4.0` + `tokio`
- **凭据 / 字体 / 剪贴板**：`keyring 4`、`fontdb`、`arboard`

```text
src/
├── main.rs        程序入口与无边框/macOS 窗口配置
├── app.rs         主界面、融合标题栏、侧边栏、终端视图与快捷键
├── ui_style.rs    主题派生色板、手绘矢量图标与现代 UI 组件
├── layout.rs      递归分屏布局树与窗格导航
├── session.rs     本地 PTY 与 SSH 会话、心跳保活、主机密钥确认、端口转发
├── sftp.rs        SFTP 面板、拖拽上传、进度取消与远程文件管理
├── monitor.rs     SSH 远端 Linux 实时状态采集与解析
├── transcript.rs  终端回滚记录提取、多格式导出与 Agent 续接指令
├── search.rs      全历史回滚搜索与宽字符列对齐高亮
├── profiles.rs    会话配置、分组、JSON 导入导出与 ~/.ssh/config 解析
├── snippets.rs    常用命令片段管理与持久化
├── settings.rs    外观与终端设置持久化
├── theme.rs       6 套内置终端配色主题与 ANSI 调色板解析
└── fonts.rs       系统等宽与 CJK 回退字体加载与热切换
```

---

## 开源协议

本项目基于 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 协议开源。
