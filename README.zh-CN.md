<h1 align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals"><img src="src-tauri/icons/icon.png" alt="MultiTerminals 图标" width="64" valign="middle" /></a> MultiTerminals
</h1>

<p align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals"><img src="https://img.shields.io/github/stars/gaoyingxie/MultiTerminals?style=flat&amp;label=%E2%98%85&amp;color=08C" alt="GitHub Star 数" /></a>
  <a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><img src="https://img.shields.io/github/v/release/gaoyingxie/MultiTerminals?style=flat&amp;label=release&amp;color=08C" alt="GitHub Release" /></a>
  <a href="https://www.npmjs.com/package/multi-terminals"><img src="https://img.shields.io/npm/v/multi-terminals?style=flat&amp;label=npm&amp;color=cb3837" alt="npm 版本" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-08C?style=flat" alt="许可证：MIT" /></a>
  <img src="https://img.shields.io/badge/Windows-Rust%20%2B%20GPUI%20%C2%B7%20%3C10%20MB-4493F8?style=flat" alt="Windows · Rust + GPUI · 小于 10 MB" />
</p>

<p align="center">
  <sub><a href="README.md">English</a> · <strong>简体中文</strong></sub>
</p>

<h2 align="center">面向 Windows 的原生 Agent 开发环境（ADE）。</h2>

<p align="center">
  开源、本地优先，从零用 Rust + GPUI 原生构建 —— 安装包不足 10 MB，没有 Electron 或常驻 WebView2 负担。
  直接接入你自己的 Claude Code、Codex 或 Pi：后台终端常驻不掉线，多 Agent 聊天在标签与隔离 worktree 间统一编排，自主 Bots、Groups 与 Workflows 接管日常任务，而且绝不写入你的全局 Agent 配置。
</p>

<h3 align="center"><a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><ins>下载 Windows 版</ins></a> &nbsp;·&nbsp; <a href="#install"><ins>npx multi-terminals@latest</ins></a></h3>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-light.png">
    <img alt="MultiTerminals 主窗口：项目侧栏、编码 Agent 聊天、内联 Visual 卡片、后台子 Agent 与任务清单 Dock" src="docs/gpui-e2e/chat-light.png" width="960">
  </picture>
</p>

## 特性

<table>
<tr>
<td width="50%" valign="middle">

### 多 Agent 聊天与编排

在同一个原生聊天界面里驾驭 **Claude Code**、**Codex** 或 **Pi**，每个标签都能随时切回原始终端。支持 `/side` 侧聊、`/resume` 历史会话与结构化引用卡片，还能把并行任务交给隔离在独立 git worktree 中的 worker。

</td>
<td width="50%">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat-tabs.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-tabs-light.png">
    <img alt="Chat 标签：启动信息卡、项目标签列表与按标签独立的 Terminal/Chat 切换" src="docs/gpui-e2e/chat-tabs-light.png" width="100%" />
  </picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 常驻原生终端

独立的 PTY daemon 与内置 ConPTY 持有所有 Shell，关窗、重启客户端或覆盖升级都不会打断正在运行的会话、构建和 Agent。标签、分屏、可点击链接与 GPU 渲染的原生终端始终连着同一批活跃会话。

</td>
<td width="50%">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/terminal-empty.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/terminal-empty-light.png">
    <img alt="新终端空状态：一键启动 Claude、Codex、Pi 或打开 Shell" src="docs/gpui-e2e/terminal-empty-light.png" width="100%" />
  </picture>
</td>
</tr>
<tr>
<td width="50%" valign="top">

### 自主 Bots、Groups 与 Workflows

常驻的 Repo Maintainer Bot 维护本地工作项账本，以 `needs_you` 提交待审批事项，执行定时 Automation，并自动回收空闲 worker。主线程负责协调、后台任务线程负责执行，也可在同一本地工作区中运行多 Bot 群聊与 DAG 工作流。

</td>
<td width="50%" valign="top">

### 原生速度、零臃肿、本地优先

Rust + GPUI 原生绘制每个像素，安装包不足 10 MB。工作区、聊天状态与 Bot 数据以本地文件保存在 `%APPDATA%\MultiTerminals`，绝不写入 `~/.claude*`、`~/.codex/config.toml` 或 `~/.pi/` 配置文件。

</td>
</tr>
</table>

## 安装

需要 Windows 10 1809+（x64）。按当前用户安装，无需管理员权限。

- **安装包：** [下载 .exe](https://github.com/gaoyingxie/MultiTerminals/releases/latest/download/MultiTerminals_1.0.1_x64-setup.exe) · 校验文件 `SHA256-1.0.1.txt`
- **npm：** `npx multi-terminals@latest`（首次运行打开安装向导，再次运行启动应用） · 或 `npm i -g multi-terminals`
- **升级：** 直接覆盖安装新版本并重新启动，正在运行的终端不会中断。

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
