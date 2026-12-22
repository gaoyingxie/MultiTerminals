# MultiTerminals

<p align="center">
  <img src="src-tauri/icons/icon.png" width="96" height="96" alt="MultiTerminals 图标">
</p>

<p align="center">
  <strong>轻量的原生 Windows 多项目终端工作台：终端常驻 daemon，内置 Pi / Claude Code / Codex 的一等公民聊天体验。</strong>
</p>

<p align="center">
  <a href="README.md">English</a> | <strong>简体中文</strong>
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/multi-terminals"><img alt="npm 版本" src="https://img.shields.io/npm/v/multi-terminals?label=npm&color=cb3837"></a>
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="平台：Windows 10/11" src="https://img.shields.io/badge/platform-Windows%2010%2F11-0078d4">
  <img alt="Rust + GPUI" src="https://img.shields.io/badge/Rust%20%2B%20GPUI-native-orange">
  <img alt="安装包小于 10 MB" src="https://img.shields.io/badge/installer-%3C10%20MB-informational">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-light.png">
    <img alt="MultiTerminals 主窗口：项目侧栏、编码 Agent 聊天、内联 HTML Visual 卡片、后台子 Agent 与任务清单 Dock" src="docs/gpui-e2e/chat-light.png">
  </picture>
</p>

## 为什么选择 MultiTerminals

MultiTerminals 是面向同时维护多个项目、多个 Shell 与多个编码 Agent 的桌面工作台。界面由 Rust + GPUI 原生绘制，终端由独立 daemon 持有，Agent 聊天直接内置，而不是套一层浏览器视图。

### 核心亮点

- **原生 Rust + GPUI，没有 Chromium 负担。** 整个窗口原生绘制，主界面不携带也不启动 Electron 或常驻 WebView2 渲染进程；NSIS 安装包小于 10 MB，按当前用户安装，无需管理员权限。只有在打开独立的 HTML Visual 预览窗时才会用到系统 WebView2，缺失时自动回退为原生卡片。
- **Daemon 常驻终端。** 独立的 `multiterminals-daemon` 持有所有 PTY，并内置 Microsoft 同源 ConPTY（MIT）。关闭窗口或覆盖升级应用时，终端里正在跑的构建和 Agent 不会断开；标签、分屏、可点击的文件链接以及带流控的重连重绘会把界面重新接回同一批会话。
- **一等公民的多 Agent 聊天（Pi · Claude Code · Codex）。** 每个标签独立在 Terminal 与 Chat 之间切换。消息发送有明确对账（`Sending` / `Sent` / `Not confirmed`），排队消息跨重启保留，Claude 回合支持运行中实时插队（steer）。聊天内置启动信息卡、`/resume` 历史会话、`/side` 侧聊、子 Agent 视图、实时 `/mcp` + Skills 面板、任务清单 Dock，以及可独立预览的内联交互式 HTML Visual 卡片。
- **本地优先的 Bots、Groups 与 Workflows。** 常驻本地的 Bot 维护工作项账本，以 `needs_you` 暴露待审批事项，执行定时自动化、维护记忆笔记并自动回收空闲 worker；多 Agent 群聊（Groups）与可视化流水线（Workflows）共用同一份本地工作区。
- **零配置污染。** 绝不写入用户的 `~/.claude*`、`~/.codex/config.toml` 或 `~/.pi/` 文件；会话参数全部通过 CLI 参数、环境变量与 RPC 隔离注入。本地状态保存在 `%APPDATA%\MultiTerminals`。

## 界面一览

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/terminal-empty.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/terminal-empty-light.png">
    <img alt="新终端空状态：一键启动 Claude、Codex、Pi 或打开 Shell" src="docs/gpui-e2e/terminal-empty-light.png">
  </picture>
</p>

<p align="center"><em>在终端空状态里直接打开 Shell，或一键启动 Claude、Codex、Pi。</em></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat-tabs.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-tabs-light.png">
    <img alt="Chat 标签：Pi 启动信息卡、侧栏项目标签与按标签独立的 Terminal/Chat 切换" src="docs/gpui-e2e/chat-tabs-light.png">
  </picture>
</p>

<p align="center"><em>每个标签都有自己的 Terminal / Chat 切换、启动信息卡与历史会话恢复。</em></p>

## 快速开始

需要 Windows 10 1809 或更高版本（x64）。只有运行 npm 安装命令需要 Node.js 18+；应用本体运行时不依赖 Node.js。

```powershell
npm i -g multi-terminals
multi-terminals
```

不想全局安装的话，可以直接运行：

```powershell
npx multi-terminals
```

- 首次执行 `multi-terminals` 会打开安装向导；安装完成后再执行一次即可启动应用。
- 安装程序按当前用户安装（无需管理员权限），目录为 `%LOCALAPPDATA%\MultiTerminals`，会创建开始菜单快捷方式并登记到「应用和功能」。
- **无损覆盖升级：** 装上新版本后再次运行 `multi-terminals` 即可，不需要先卸载；覆盖安装会原地替换应用、daemon 与卸载器，并保持快捷方式不变。
- **应用内更新：** 齿轮菜单 → `Check for updates`，仅在点击时访问 npm，校验发布包完整性后覆盖安装并重新打开窗口。
- **终端不中断：** 升级只会关闭并替换界面进程；终端 daemon 从安装目录之外的私有副本运行，正在跑的任务与会话继续存活。工作区、标签与布局保存在 `%APPDATA%\MultiTerminals`，安装、升级、卸载都不会删除。

当前版本 **1.0.1**，安装包与校验文件名：

```text
MultiTerminals_1.0.1_x64-setup.exe
SHA256-1.0.1.txt
```

完整 CLI 命令、升级细节与卸载说明见 [npm/README.md](npm/README.md)，版本更新记录见 [npm/CHANGELOG.md](npm/CHANGELOG.md)。

## 架构一览

```mermaid
flowchart TB
    UI["MultiTerminals.exe<br/>Rust + GPUI 原生壳体<br/>mt-gpui-app · mt-gpui-shell · mt-gpui-chat · mt-gpui-terminal<br/>mt-gpui-bots · mt-gpui-groups · mt-gpui-workflows · mt-gpui-visual"]
    CORE["mt-core · mt-host · mt-workspace-model"]
    PLUGINS["mt-plugin-bots · mt-plugin-groups · mt-plugin-workflows"]
    PIPE["带认证的 Windows 命名管道<br/>换行分隔 JSON · 协议 v6"]
    DAEMON["multiterminals-daemon<br/>PTY 持有者 · 私有运行时副本"]
    CONPTY["内置 Microsoft ConPTY（MIT）<br/>conpty.dll + OpenConsole.exe"]
    SHELLS["Shell · 构建 · 终端里的 Agent"]
    AGENTS["Agent RPC / stdio<br/>Pi RPC · Claude Code stream-json · Codex app-server"]
    DATA["%APPDATA%\\MultiTerminals<br/>工作区 · 标签 · 布局 · Bot 状态"]

    UI --> CORE
    CORE --> PLUGINS
    CORE --> PIPE
    PIPE --> DAEMON
    DAEMON --> CONPTY
    CONPTY --> SHELLS
    CORE --> AGENTS
    CORE --> DATA
```

`MultiTerminals.exe` 是薄 GPUI 壳体，向下连接 `mt-core`、`mt-host` 与 `mt-plugin-*` 插件。终端会话由 `multiterminals-daemon` 持有：daemon 会从安装目录复制到 `%APPDATA%\MultiTerminals\runtime\<version>\` 运行，并与界面通过带认证的 Windows 命名管道交换换行分隔 JSON（协议 v6）。聊天进程通过 `mt-core` 直接使用各 Agent 的原生协议——Pi RPC 模式、Claude Code `stream-json` 与 Codex `app-server`——绝不写入全局 Agent 配置文件。

这些分层由测试强制保证：`src-tauri/protocol/` 与 `src-tauri/daemon/` 保持无 UI 依赖，`src-tauri/plugins/` 只基于 `mt-host` 构建，且只有 `mt-gpui-visual` 为可选的 HTML 预览窗链接 WebView。

## 开发、打包与维护者说明

<details>
<summary>从源码构建、验证命令、打包与发布脚本</summary>

### 从源码构建

需要 Windows 10 1809+、Node.js 22.12+（见 `package.json` 的 `engines`）、由 `rust-toolchain.toml` 固定的 Rust 工具链，以及打包用的 NSIS `makensis`（依次从 `MAKENSIS`、`PATH`、`%LOCALAPPDATA%\tauri\NSIS\Bin\makensis.exe` 查找）。应用运行时不依赖 WebView2；只有可选的独立 HTML Visual 预览会使用系统 WebView2，缺失时回退原生卡片。

```powershell
npm install
cargo run -p multiterminals --manifest-path src-tauri/Cargo.toml   # 开发运行 GPUI 窗口
# 或运行 start-dev.bat（使用 .cache/dev-profile 作为独立数据目录）
npm run build                                                      # 生成 GPUI NSIS 安装包并导出到 release/
.\package-release.bat                                              # 检查环境后执行同样的构建
.\publish-npm.bat                                                  # 校验、打包并发布到 npm（明确的发布步骤）
```

`npm run build` 会执行 `scripts/package-gpui.mjs`：先构建 `cargo build --release -p multiterminals` 与 `-p multiterminals-daemon`，把 `multiterminals.exe` 暂存为 `MultiTerminals.exe`，连同 `daemon.exe` 和 `src-tauri/conpty/` 的 `conpty/` 资源一起交给 `src-tauri/nsis/installer.nsi` 用 `makensis` 编译。产物输出到 `release/`，文件名为 `MultiTerminals_<version>_x64-setup.exe` 与 `SHA256-<version>.txt`；复用已有二进制可运行 `node scripts/package-gpui.mjs --skip-build`。构建失败不会发布旧文件，`npm run release:collect` 可重新收集当前版本的已有安装包。

### 验证

```powershell
npm run verify                                                       # 纯 Node 套件 + typecheck
cargo check --workspace --all-targets --locked --manifest-path src-tauri/Cargo.toml
cargo test --workspace --locked --manifest-path src-tauri/Cargo.toml
npm run test:install                                                 # 安装布局、校验和与 npm CLI 验收（需先构建安装包）
npm run test:daemon-grid                                             # daemon 网格/流控验收（先构建 daemon）
npm run release:npm                                                  # pack + 临时前缀安装验证，不发布
```

Headless smoke 必须设置 `MT_HEADLESS=1` 和私有的 `MT_USER_DATA_DIR`：

```powershell
cd src-tauri; $env:MT_HEADLESS='1'; cargo run -q -p mt-gpui-app -- --smoke
cd src-tauri; $env:MT_HEADLESS='1'; cargo run -q -p mt-gpui-bots --bin mt-gpui-bots-smoke
```

自动化验证必须保持 headless：只用 `cargo test`、`npm test` 或上面的 headless smoke 命令。自动化严禁运行 `scripts/gpui-e2e-screenshots.ps1`、`scripts/gpui-e2e-interaction.ps1` 或 `scripts/gpui-perf.ps1`——它们会打开可见窗口或发送输入，仅限 owner 手动使用且必须显式传入 `-AllowVisibleWindow`。不要结束正在运行的开发实例。临时日志位于 `.cache/logs/`。`npm run daemon:stop` 会终止全部后台终端（`--list` 只列出），运行前先确认没有需要保留的任务。

### 维护脚本

| 脚本 | 做什么 | 参数 |
| --- | --- | --- |
| `package-release.bat` | 检查 Node/Rust 环境，执行 `npm run build`，将安装包与 `SHA256-<version>.txt` 导出到 `release/` | `--no-pause` |
| `publish-npm.bat` | 校验安装包与校验和、npm 登录状态与版本是否已存在，确认后执行 `npm run release:npm:publish` | `--yes` 跳过确认，`--build` 缺包时先打包，`--no-pause` |
| `bump-version.bat` | 把新版本号写进各清单文件与 README 安装包文件名；不构建、不提交、不发布 | 显式版本如 `1.0.0`，`--dry-run` 只打印不改 |

`npm run release:npm` 只打包并在临时前缀安装验证，不发布；`npm run release:npm:publish` 在同样检查后追加 `npm publish`。npm 发布不可逆，只有明确要发布时才执行。`scripts/sync-npm-package.mjs` 会在打包时同步包清单与安装包，版本号变更统一走 `bump-version.bat`。

### 仓库目录

```text
src-tauri/
  入口                src-tauri/src/main.rs -> mt-gpui-app
  crates/             GPUI 壳体与无 UI 后端核心
  plugins/            mt-plugin-bots、mt-plugin-groups、mt-plugin-workflows
  daemon/             multiterminals-daemon（PTY 持有者）
  protocol/           共享线协议
  conpty/             内置 ConPTY（conpty.dll + OpenConsole.exe + NOTICE.txt）
  nsis/               NSIS 安装器模板与语言文案
  icons/              应用图标源文件与打包图标
  pi-*.ts / mt-*.mjs  注入 Pi / orchestration 的嵌入式脚本
npm/                  npm 包清单、CLI、CHANGELOG 与 README
scripts/              构建、打包、验证与发布脚本
tests/                纯 Node 单测与安装/打包验收
docs/gpui-e2e/        GPUI 界面截图
```

</details>

## 许可证与致谢

MultiTerminals 以 [MIT License](LICENSE) 发布。

`src-tauri/conpty/` 内置的 ConPTY 二进制（`conpty.dll` 与 `OpenConsole.exe`）来自 Microsoft 的 `Microsoft.Windows.Console.ConPTY` 包（MIT），未做修改直接随安装包分发；上游声明见 [src-tauri/conpty/NOTICE.txt](src-tauri/conpty/NOTICE.txt)。
