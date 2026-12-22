<h1 align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals"><img src="src-tauri/icons/icon.png" alt="MultiTerminals 图标" width="64" valign="middle" /></a> MultiTerminals
</h1>

<p align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><img src="https://img.shields.io/github/v/release/gaoyingxie/MultiTerminals?style=flat-square&amp;label=release&amp;color=555" alt="GitHub Release" /></a>
  <a href="https://www.npmjs.com/package/multi-terminals"><img src="https://img.shields.io/npm/v/multi-terminals?style=flat-square&amp;label=npm&amp;color=555" alt="npm 版本" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-555?style=flat-square" alt="许可证：MIT" /></a>
  <img src="https://img.shields.io/badge/Windows-Rust%20%2B%20GPUI%20%C2%B7%20%3C10%20MB-555?style=flat-square" alt="Windows · Rust + GPUI · 小于 10 MB" />
</p>

<p align="center">
  <sub><a href="README.md">English</a> · <strong>简体中文</strong></sub>
</p>

<h2 align="center">轻量 · 100% 本地 · Windows 原生 ADE</h2>

<p align="center">
  面向 Windows 的原生 Agent 开发环境，用 Rust + GPUI 构建。在不足 10 MB 的单个二进制里接入 Claude Code、Codex 与 Pi，统一承载多 Agent 聊天、常驻终端与隔离 worktree worker。
</p>

| **`<10 MB` 原生二进制** | **`100%` 纯本地** | **零配置污染** | **后台 Daemon 常驻** |
| :-- | :-- | :-- | :-- |
| Rust + GPUI，无 Electron，无常驻 WebView2 | 零账号、零云端中转、零遥测；状态只以本地 JSON 与 Markdown 保存 | 复用你现有的 Claude Code、Codex 与 Pi；不会写入 `~/.claude*`、`~/.codex/config.toml` 或 `~/.pi/` | 关闭窗口或重启客户端；终端与构建进程继续运行 |

<h3 align="center"><a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><ins>下载 Windows 版</ins></a> &nbsp;·&nbsp; <a href="#install"><ins>npx multi-terminals@latest</ins></a></h3>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.png">
    <img alt="MultiTerminals 主窗口：项目与 Bots 侧栏、Claude Code 聊天中的代码 diff 与只读引用卡、后台 worktree worker，以及标有不足 10 MB、Rust + GPUI 与 Local Daemon 的底部状态条" src="docs/assets/hero-light.png" width="100%">
  </picture>
</p>

## 特性

### 多 Agent 聊天与编排

在同一个原生聊天界面中运行 Claude Code、Codex 或 Pi，也能把任意标签切回原始终端。`/side` 开启并行侧聊，`/resume` 恢复历史会话，回复附带结构化只读引用卡片，并行任务运行在相互隔离的 git worktree 中。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/feature-agents-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/feature-agents-light.png">
    <img alt="多 Agent 聊天特写：Claude Code、Codex 与 Pi 标签，只读代码引用卡片，/side 侧聊面板，以及四个并行 worktree worker" src="docs/assets/feature-agents-light.png" width="100%">
  </picture>
</p>

### 常驻原生终端

独立的 PTY daemon 与内置 ConPTY 持有每个 Shell。关闭窗口、重启客户端或覆盖升级后，会话、构建与 Agent 仍在运行；标签、分屏、可点击链接与 GPU 渲染终端始终连接同一批活跃会话。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/feature-terminal-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/feature-terminal-light.png">
    <img alt="原生终端分屏特写：彩色 cargo test 输出与绿色通过条、git status、git log、git worktree list，以及 Daemon attached 状态指示" src="docs/assets/feature-terminal-light.png" width="100%">
  </picture>
</p>

### Bots、群聊与工作流

常驻的 Repo Maintainer Bot 维护本地工作项账本，以 `needs_you` 提交待审批事项，按计划执行自动化任务，并回收空闲 worker。主线程负责协调、后台任务线程负责执行，同一本地工作区也能运行多 Bot 群聊与 DAG 工作流。

### 本地文件，零配置污染

工作区、聊天状态与 Bot 数据都以本地 JSON 和 Markdown 保存在 `%APPDATA%\MultiTerminals`。MultiTerminals 不会写入 `~/.claude*`、`~/.codex/config.toml` 或 `~/.pi/`。

### 原生绘制，无常驻 Web 运行时

没有 Chromium、Node 运行时或常驻 WebView2 渲染器。GPUI 直接绘制终端与聊天界面，内置 ConPTY 二进制原样来自 Microsoft 的 MIT 许可包。

## 安装

需要 Windows 10 1809+（x64）。按当前用户安装，无需管理员权限。

- **安装包：** [下载 .exe](https://github.com/gaoyingxie/MultiTerminals/releases/latest/download/MultiTerminals_1.0.2_x64-setup.exe) · 校验文件 `SHA256-1.0.2.txt`
- **npm：** `npx multi-terminals@latest`（首次运行打开安装向导，再次运行启动应用） · 或 `npm i -g multi-terminals`
- **升级：** 直接覆盖安装新版本并重新启动，正在运行的终端不会中断

完整 CLI 命令、卸载说明与版本记录见 [npm/README.md](npm/README.md) 与 [npm/CHANGELOG.md](npm/CHANGELOG.md)。

<details>
<summary>从源码构建</summary>

需要 Windows 10 1809+、Node.js 22.12+（见 `package.json`）、由 `rust-toolchain.toml` 固定的 Rust 工具链，以及 NSIS `makensis`。

```powershell
npm install
npm run build   # 输出 release\MultiTerminals_<version>_x64-setup.exe 与 SHA256-<version>.txt
npm run verify  # 纯 Node 测试 + typecheck
```

开发运行窗口：`cargo run -p multiterminals --manifest-path src-tauri/Cargo.toml`。打包与发布脚本见 [AGENTS.md](AGENTS.md)。

</details>

## 许可证

MultiTerminals 以 [MIT License](LICENSE) 开源。内置的 ConPTY 二进制来自 Microsoft 的 MIT 许可包，未做修改直接分发；上游声明见 [src-tauri/conpty/NOTICE.txt](src-tauri/conpty/NOTICE.txt)。
