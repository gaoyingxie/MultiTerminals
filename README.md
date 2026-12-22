<h1 align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals"><img src="src-tauri/icons/icon.png" alt="MultiTerminals" width="64" valign="middle" /></a> MultiTerminals
</h1>

<p align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals"><img src="https://img.shields.io/github/stars/gaoyingxie/MultiTerminals?style=flat&amp;label=%E2%98%85&amp;color=08C" alt="GitHub stars" /></a>
  <a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><img src="https://img.shields.io/github/v/release/gaoyingxie/MultiTerminals?style=flat&amp;label=release&amp;color=08C" alt="GitHub release" /></a>
  <a href="https://www.npmjs.com/package/multi-terminals"><img src="https://img.shields.io/npm/v/multi-terminals?style=flat&amp;label=npm&amp;color=cb3837" alt="npm version" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-08C?style=flat" alt="License: MIT" /></a>
  <img src="https://img.shields.io/badge/Windows-Rust%20%2B%20GPUI%20%C2%B7%20%3C10%20MB-4493F8?style=flat" alt="Windows · Rust + GPUI · under 10 MB" />
</p>

<p align="center">
  <sub><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></sub>
</p>

<h2 align="center">The native Agent Development Environment for Windows.</h2>

<p align="center">
  Open source, local-first, and built from scratch in Rust + GPUI — under 10 MB, with no Electron runtime or persistent WebView2 renderer.
  Bring your own Claude Code, Codex, or Pi.
  Keep terminals and builds alive in a background daemon, orchestrate agents across chat tabs and isolated worktrees, and let local Bots, Groups, and Workflows run the routine — without ever touching your global agent configs.
</p>

<h3 align="center"><a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><ins>Download for Windows</ins></a> &nbsp;·&nbsp; <a href="#install"><ins>npx multi-terminals@latest</ins></a></h3>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-light.png">
    <img alt="MultiTerminals main window: project sidebar, coding-agent chat, inline visual card, background subagents, and task dock" src="docs/gpui-e2e/chat-light.png" width="960">
  </picture>
</p>

## Features

<table>
<tr>
<td width="50%" valign="middle">

### Multi-Agent Chat &amp; Orchestration

Drive **Claude Code**, **Codex**, or **Pi** from one native chat UI, or flip any tab back to its raw terminal. Use `/side` chats, `/resume` history, and structured reply-reference cards, then hand parallel work to isolated git-worktree workers.

</td>
<td width="50%">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat-tabs.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-tabs-light.png">
    <img alt="Chat tab with ready card, project tab list, and per-tab Terminal/Chat switch" src="docs/gpui-e2e/chat-tabs-light.png" width="100%" />
  </picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Persistent Native Terminals

A separate PTY daemon with bundled ConPTY owns every shell, so closing the window, restarting the client, or upgrading leaves sessions, builds, and agents running. Tabs, splits, clickable links, and GPU-rendered terminals stay attached to the same live sessions.

</td>
<td width="50%">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/terminal-empty.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/terminal-empty-light.png">
    <img alt="New terminal view with quick-launch buttons for Claude, Codex, and Pi" src="docs/gpui-e2e/terminal-empty-light.png" width="100%" />
  </picture>
</td>
</tr>
<tr>
<td width="50%" valign="top">

### Autonomous Bots, Groups &amp; Workflows

A resident Repo Maintainer Bot keeps a local work-item ledger, surfaces approvals as `needs_you`, runs scheduled Automations, and reclaims idle workers. Coordinate from a main thread while background task threads execute, or run multi-bot group chats and DAG workflows in the same local workspace.

</td>
<td width="50%" valign="top">

### Native Speed, Zero Bloat &amp; Local-First

Rust + GPUI draws every pixel natively, and the installer stays under 10 MB. Workspaces, chat state, and bot data persist as local files under `%APPDATA%\MultiTerminals` — MultiTerminals never writes to `~/.claude*`, `~/.codex/config.toml`, or `~/.pi/`.

</td>
</tr>
</table>

## Install

Windows 10 1809+ (x64). Per-user install, no administrator rights.

- **Installer:** [Download .exe](https://github.com/gaoyingxie/MultiTerminals/releases/latest/download/MultiTerminals_1.0.1_x64-setup.exe) · checksum `SHA256-1.0.1.txt`
- **npm:** `npx multi-terminals@latest` (first run opens the installer, run again to launch) · or `npm i -g multi-terminals`
- **Upgrades:** install over the old version and relaunch — running terminals stay alive.

CLI reference, uninstall notes, and release history live in [npm/README.md](npm/README.md) and [npm/CHANGELOG.md](npm/CHANGELOG.md).

<details>
<summary>Build from source</summary>

Requires Windows 10 1809+, Node.js 22.12+ (see `package.json`), the Rust toolchain pinned in `rust-toolchain.toml`, and NSIS `makensis`.

```powershell
npm install
npm run build   # release\MultiTerminals_<version>_x64-setup.exe + SHA256-<version>.txt
npm run verify  # pure-Node tests + typecheck
```

Dev window: `cargo run -p multiterminals --manifest-path src-tauri/Cargo.toml`. Packaging and release scripts are documented in [AGENTS.md](AGENTS.md).

</details>

## License

MultiTerminals is released under the [MIT License](LICENSE). Bundled ConPTY binaries are redistributed unmodified from Microsoft's MIT-licensed package; see [src-tauri/conpty/NOTICE.txt](src-tauri/conpty/NOTICE.txt).
