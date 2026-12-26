<div align="center">

# NexTerm

**A fast, modern, 100% pure-Rust cross-platform terminal emulator**

Local Terminal · SSH · SFTP · Remote File Editor · Live Server Monitor · AI Agent Session Transcript & Resume

[![Version](https://img.shields.io/badge/Version-1.0.2-brightgreen.svg)](#build-from-source)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey.svg)](#build-from-source)
[![CI](https://github.com/Zgf-git/NexTerm-/actions/workflows/ci.yml/badge.svg)](https://github.com/Zgf-git/NexTerm-/actions/workflows/ci.yml)

[简体中文](README.md) | **English**

</div>

---

## Screenshots

<table>
  <tr>
    <td align="center"><b>Dark Mode (Nord)</b></td>
    <td align="center"><b>Light Mode (Solarized Light)</b></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/nexterm-dark.png" alt="NexTerm Dark Mode" /></td>
    <td><img src="docs/screenshots/nexterm-light.jpg" alt="NexTerm Light Mode" /></td>
  </tr>
</table>

---

## Highlights

- **Pure Rust, Zero Electron Overhead**: Powered by `alacritty_terminal` + GPU-accelerated `egui`/`glow` (OpenGL). Instant startup, tiny memory footprint, single native binary.
- **Modern Frameless Desktop UI**: Integrated titlebar tabs, crisp hand-drawn vector icons, left activity bar, compact hover-action lists, bottom status bar, and 6 coordinated built-in themes (`VS Code Dark+`, `One Dark`, `Tokyo Night`, `Dracula`, `Nord`, `Solarized Light`).
- **Built for SSH & AI Agent Workflows**:
  - **Configurable scrollback** (default 10,000 lines, up to 50,000, tunable in Settings to control memory) and one-click **Session Transcript Export** (`Markdown` / `TXT` / `JSON`) to a dedicated folder;
  - Resume context effortlessly by injecting a clean transcript reference prompt into any CLI AI Agent (Claude Code, Codex, Gemini CLI, Kimi Code, etc.).
  - **Remote File Editor**: multi-tab editor for SFTP text files (click "Edit online" or double-click) with syntax highlighting, undo/redo, auto-indent, bracket/quote auto-pairing, CRLF/LF preservation, `Ctrl/Cmd + F` find and `Ctrl/Cmd + H` find & replace (Unicode-safe, case-sensitive toggle), `Ctrl/Cmd + S` save with conflict detection (overwrite / reload / cancel) and truncated-file save protection.
- **Zero-Agent Live Linux Server Monitor**: Reuses your existing SSH connection to display real-time **CPU, Memory, Root Disk, Network RX/TX, and 1m Load** in the status bar, complete with CPU/Memory sparklines and `⚠` warnings at ≥ 90% — toggleable anytime.
- **Integrated SFTP**: Editable path bar, color-coded file-type badges with name/size column headers and a guided empty state, drag-and-drop multi-file upload, hover/double-click download with path-traversal protection, card-style live transfer progress with cancellation, **transfer queue** (queued jobs, retry/discard failed ones, clear queue), mkdir, new file, rename, move-to, octal `chmod`, delete, and copy remote path.
- **Memory-Conscious Rendering**: the terminal reuses per-frame glyph buffers instead of allocating a string per cell, the editor caps egui's full-text undo snapshots to a 4 MB budget per tab, and the SFTP list avoids per-frame path allocations.
- **Resilient SSH**: keepalive, multi-hop **ProxyJump (`-J`)** with saved jump-host password in the OS keyring, automatic reconnect with 2/4/8/16/30s backoff (max 5 attempts, countdown banner with a stop button), and interactive SHA-256 host-key confirmation.
- **Security First**: **0 `unsafe` blocks**, zero telemetry, credentials stored exclusively in OS native keyring (Windows Credential Manager / macOS Keychain), and localhost-only (`127.0.0.1`) port forwarding (`-L`).

---

## Build from Source

Prerequisites (`aws-lc-sys` used by `russh` requires CMake):
- **Windows**: Rust stable (MSVC) + Visual Studio C++ Build Tools + `CMake` + `NASM`
- **macOS**: Xcode Command Line Tools (`xcode-select --install`) + Rust stable + `brew install cmake` (Intel Macs also need `brew install nasm`; see [MACOS_BUILD.md](MACOS_BUILD.md))
- **Linux**: Rust stable + `gcc` / `cmake` / `make`

```bash
git clone https://github.com/Zgf-git/NexTerm-.git
cd NexTerm-
cargo run --release
```

---

## License

Licensed under the [GNU General Public License v3.0 (GPL-3.0)](LICENSE).
