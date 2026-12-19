# rust-term macOS (MacBook) 编译指南

本压缩包为 **MacBook 专用干净源码包**（已排除 Windows 编译产物 `target/`，并已内置 macOS 原生标题栏红绿灯留白、`Cmd` 快捷键适配以及 `/bin/zsh -l` login shell 支持）。

## 一、在 MacBook 上需要安装的工具

打开 macOS 自带的「终端（Terminal）」，依次确认并安装以下 3 项：

### 1. Xcode Command Line Tools（提供 Clang 编译器与 Apple SDK）
```bash
xcode-select --install
```
如果提示已安装则跳过。

### 2. Rust 工具链（`rustup`，需 Rust 1.85+ 以支持 Edition 2024）
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```
安装过程直接回车选默认即可，装完后让环境变量生效：
```bash
source "$HOME/.cargo/env"
rustc --version
```

### 3. CMake（用于编译 `russh` 依赖的 `aws-lc-sys`）
推荐用 Homebrew 安装：
```bash
brew install cmake
```
- **Apple Silicon（M1 / M2 / M3 / M4）MacBook**：不需要 NASM，装完 CMake 即可编译。
- **旧款 Intel MacBook**：额外执行一次 `brew install nasm`。

---

## 二、编译并运行

解压后进入源码目录：

```bash
cd rust-term
cargo run --release
```

或者先单独编译出可执行文件：

```bash
cargo build --release
./target/release/rust-term
```

> 首次编译会自动下载 crate 依赖并编译，耗时约 1~2 分钟；后续增量编译仅需几秒。

---

## 三、macOS 常用快捷键

- `Cmd + T`：新建本地终端标签页
- `Cmd + W`：关闭当前窗格 / 标签页
- `Cmd + D` / `Cmd + Shift + E`：左右分屏 / 上下分屏
- `Cmd + 1..9` / `Ctrl + Tab`：切换标签页
- `Cmd + F`：终端全历史搜索
- `Cmd + S`：导出当前窗格会话记录（支持 Markdown / TXT / JSON 沉淀给 AI Agent）
- `Cmd + ,`：打开设置面板（主题、字体、行高、默认 Shell、沉淀目录）
- `Cmd + =` / `Cmd + -` / `Cmd + 0` 或 `Cmd + 滚轮`：当前窗格独立缩放/重置字号
- `Cmd + C` / `Cmd + V`：复制 / 粘贴（不与终端中断 `Ctrl + C` 冲突）
