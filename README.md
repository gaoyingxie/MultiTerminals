<h1 align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals"><img src="src-tauri/icons/icon.png" alt="MultiTerminals" width="64" valign="middle" /></a> MultiTerminals
</h1>

<p align="center">
  <a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><img src="https://img.shields.io/github/v/release/gaoyingxie/MultiTerminals?style=flat-square&amp;label=release&amp;color=555" alt="GitHub release" /></a>
  <a href="https://www.npmjs.com/package/multi-terminals"><img src="https://img.shields.io/npm/v/multi-terminals?style=flat-square&amp;label=npm&amp;color=555" alt="npm version" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-555?style=flat-square" alt="License: MIT" /></a>
  <img src="https://img.shields.io/badge/Windows-Rust%20%2B%20GPUI%20%C2%B7%20%3C10%20MB-555?style=flat-square" alt="Windows · Rust + GPUI · under 10 MB" />
</p>

<p align="center">
  <sub><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></sub>
</p>

<h2 align="center">Lightweight · 100% Local · Native Windows ADE</h2>

<p align="center">
  A native Windows desktop environment for Claude Code, Codex, and Pi. It combines multi-agent chat, visual DAG workflows, persistent terminals, and isolated worktree workers in one sub-10 MB Rust + GPUI binary.
</p>

| **`<10 MB` Native binary** | **`100% Local`** | **Zero config pollution** | **Persistent daemon** |
| :-- | :-- | :-- | :-- |
| Rust + GPUI, no Electron or persistent WebView2 | No account, no cloud relay, no telemetry; state is plain JSON and Markdown on disk | Reuses your Claude Code, Codex, and Pi installs; never writes `~/.claude*`, `~/.codex/config.toml`, or `~/.pi/` | Close the window or restart the client; terminals and builds keep running |

<h3 align="center"><a href="https://github.com/gaoyingxie/MultiTerminals/releases/latest"><ins>Download for Windows</ins></a> &nbsp;·&nbsp; <a href="#install"><ins>npx multi-terminals@latest</ins></a></h3>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.png">
    <img alt="MultiTerminals desktop window: project and Bots sidebar, Claude Code chat with a code diff and read-only reference card, background worktree workers, and a status bar with sub-10 MB, Rust + GPUI, and Local Daemon" src="docs/assets/hero-light.png" width="100%">
  </picture>
</p>

## Features

### Multi-agent chat and orchestration

Run Claude Code, Codex, or Pi in one native chat surface, or switch any tab back to its terminal. `/side` opens a parallel chat, `/resume` restores history, replies attach structured read-only reference cards, and parallel workers run in isolated git worktrees.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/feature-agents-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/feature-agents-light.png">
    <img alt="Multi-agent chat with Claude Code, Codex, and Pi tabs, read-only code reference card, /side chat panel, and four parallel worktree workers" src="docs/assets/feature-agents-light.png" width="100%">
  </picture>
</p>

### Persistent native terminals

A separate PTY daemon with bundled ConPTY owns every shell. Closing the window, restarting the client, or upgrading keeps sessions, builds, and agents alive; tabs, splits, clickable links, and GPU-rendered terminals stay attached to the same live sessions.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/feature-terminal-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/feature-terminal-light.png">
    <img alt="Native terminal split with colored cargo test output and green pass summary, git status, git log, git worktree list, and a daemon attached indicator" src="docs/assets/feature-terminal-light.png" width="100%">
  </picture>
</p>

### Visual multi-agent workflows

Compose Claude Code, Codex, and Pi steps into a local DAG, fan out parallel branches, and pause at human gates before changes land. Runs persist under `%APPDATA%\MultiTerminals\workflows` as plain JSON with step transcripts, artifacts, and worktree diffs.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/feature-workflows-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/feature-workflows-light.png">
    <img alt="Workflows DAG canvas: a plan node fanning out to parallel Claude Code architecture, Codex implementation, and Pi test nodes, converging into an approval gate, with a step inspector showing model, worktree, run output, token use, and duration" src="docs/assets/feature-workflows-light.png" width="100%">
  </picture>
</p>

- **Visual DAG canvas:** pan, zoom, and fit a left-to-right pipeline with dashed parallel stage groups and smooth Bézier connectors.
- **Cross-agent branches:** pick Claude Code, Codex, or Pi per step, with isolated git worktrees plus diff and merge controls for implementation steps.
- **Gates and review loops:** approve or request revisions at gates and sign-off, skip optional branches, and bounce reviewer findings back to the step that needs another pass.
- **Step-level runs:** inspect step transcripts, editable artifacts, worktree diffs, per-run model and effort overrides, token usage, and durations.

### Bots and groups

A resident Repo Maintainer Bot keeps a local work-item ledger, surfaces approvals as `needs_you`, runs scheduled automations, and reclaims idle workers. Coordinate from a main thread while background task threads execute, or run multi-bot group chats in the same local workspace.

### Local files, zero config pollution

Workspaces, chat state, bot data, and workflow runs persist as local JSON and Markdown under `%APPDATA%\MultiTerminals`. MultiTerminals never writes to `~/.claude*`, `~/.codex/config.toml`, or `~/.pi/`.

### Native rendering without a web runtime

No Chromium, no Node runtime, and no persistent WebView2 renderer. GPUI draws terminals and chat directly, and the bundled ConPTY binaries ship unmodified from Microsoft's MIT-licensed package.

## Install

Windows 10 1809+ (x64). Per-user install, no administrator rights.

- **Installer:** [Download .exe](https://github.com/gaoyingxie/MultiTerminals/releases/latest/download/MultiTerminals_1.0.3_x64-setup.exe) · checksum `SHA256-1.0.3.txt`
- **npm:** `npx multi-terminals@latest` (first run opens the installer, run again to launch) · or `npm i -g multi-terminals`
- **Upgrades:** install over the old version and relaunch; running terminals stay alive

CLI reference, uninstall notes, and release history live in [npm/README.md](npm/README.md) and [npm/CHANGELOG.md](npm/CHANGELOG.md)

<details>
<summary>Build from source</summary>

Requires Windows 10 1809+, Node.js 22.12+ (see `package.json`), the Rust toolchain pinned in `rust-toolchain.toml`, and NSIS `makensis`

```powershell
npm install
npm run build   # release\MultiTerminals_<version>_x64-setup.exe + SHA256-<version>.txt
npm run verify  # pure-Node tests + typecheck
```

Dev window: `cargo run -p multiterminals --manifest-path src-tauri/Cargo.toml`. Packaging and release scripts are documented in [AGENTS.md](AGENTS.md).

</details>

## License

MultiTerminals is released under the [MIT License](LICENSE). Bundled ConPTY binaries are redistributed unmodified from Microsoft's MIT-licensed package; see [src-tauri/conpty/NOTICE.txt](src-tauri/conpty/NOTICE.txt).
