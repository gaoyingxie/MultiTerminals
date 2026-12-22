# MultiTerminals

<p align="center">
  <img src="src-tauri/icons/icon.png" width="96" height="96" alt="MultiTerminals icon">
</p>

<p align="center">
  <strong>A lightweight, native Windows terminal workspace with persistent daemon terminals and first-class chat for Pi, Claude Code, and Codex.</strong>
</p>

<p align="center">
  <strong>English</strong> | <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/multi-terminals"><img alt="npm version" src="https://img.shields.io/npm/v/multi-terminals?label=npm&color=cb3837"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Platform: Windows 10/11" src="https://img.shields.io/badge/platform-Windows%2010%2F11-0078d4">
  <img alt="Rust + GPUI" src="https://img.shields.io/badge/Rust%20%2B%20GPUI-native-orange">
  <img alt="Installer under 10 MB" src="https://img.shields.io/badge/installer-%3C10%20MB-informational">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-light.png">
    <img alt="MultiTerminals main window: project sidebar, coding-agent chat, inline HTML visual card, background subagents, and task dock" src="docs/gpui-e2e/chat-light.png">
  </picture>
</p>

## Why MultiTerminals

MultiTerminals is a desktop workbench for people who keep several projects, shells, and coding agents running at once. The interface is drawn natively in Rust with GPUI, terminals are owned by a separate daemon, and agent chat is built in rather than bolted on as a browser view.

### Core highlights

- **Native Rust + GPUI, zero Chromium tax.** The entire window is rendered natively. No Electron runtime or persistent WebView2 renderer is shipped or started by the main UI, the NSIS installer stays under 10 MB, and installation is per-user with no administrator rights. WebView2 is optional and used only by the standalone HTML Visual preview window; without it, visuals fall back to a native card.
- **Persistent daemon terminals.** A separate `multiterminals-daemon` owns the PTYs and bundles Microsoft's ConPTY (MIT). Close the window or overwrite-upgrade the app and your terminals — including running builds and agents — keep going. Tabs, splits, clickable file links, and flow-controlled reconnect/repaint keep the UI attached to the same sessions.
- **First-class multi-agent chat (Pi · Claude Code · Codex).** Each tab switches independently between Terminal and Chat. Message delivery is accounted for explicitly (`Sending` / `Sent` / `Not confirmed`), queued messages survive restarts, and Claude turns support live steer. Chat includes startup info cards, `/resume` session history, `/side` side chat, sub-agent views, a live `/mcp` + Skills panel, a task checklist dock, and inline interactive HTML Visual cards with a standalone preview window.
- **Local-first Bots, Groups, and Workflows.** Long-lived local Bots maintain a work-item ledger, surface approvals as `needs_you`, run scheduled automations, keep memory notes, and reclaim idle workers automatically. Multi-agent group chats (Groups) and visual pipelines (Workflows) run on the same local workspace.
- **Zero config pollution.** MultiTerminals never writes to your `~/.claude*`, `~/.codex/config.toml`, or `~/.pi/` files. Per-session options are injected in isolation through CLI flags, environment variables, and RPC. Local state lives under `%APPDATA%\MultiTerminals`.

## A Closer Look

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/terminal-empty.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/terminal-empty-light.png">
    <img alt="New terminal view with quick-launch buttons for Claude, Codex, and Pi" src="docs/gpui-e2e/terminal-empty-light.png">
  </picture>
</p>

<p align="center"><em>Open a shell or start Claude, Codex, or Pi directly from the terminal empty state.</em></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/gpui-e2e/chat-tabs.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/gpui-e2e/chat-tabs-light.png">
    <img alt="Chat tab showing the Pi ready card, project tab list, and per-tab Terminal/Chat switch" src="docs/gpui-e2e/chat-tabs-light.png">
  </picture>
</p>

<p align="center"><em>Every tab has its own Terminal / Chat switch, ready card, and session history.</em></p>

## Quick Start

Requires Windows 10 1809 or later (x64). Node.js 18+ is needed only for the npm installer command; the app itself does not require Node.js at runtime.

```powershell
npm i -g multi-terminals
multi-terminals
```

Prefer not to install globally?

```powershell
npx multi-terminals
```

- The first `multi-terminals` run opens the installer wizard. Run it again after installation to launch the app.
- The installer is per-user (no administrator rights), installs to `%LOCALAPPDATA%\MultiTerminals`, adds a Start Menu shortcut, and registers under **Apps & features**.
- **Upgrade in place:** install the new version and run `multi-terminals` again. No uninstall step is needed; the overwrite install replaces the app, daemon, and uninstaller in place and leaves shortcuts untouched.
- **In-app updates:** gear menu → `Check for updates` queries npm only when clicked, verifies the published package integrity, installs the update, and reopens the window.
- **Terminals survive upgrades:** only the UI process is closed and replaced; the terminal daemon runs from a private copy outside the install directory and keeps every session alive. Workspaces, tabs, and layout are stored under `%APPDATA%\MultiTerminals` and are never removed by install, upgrade, or uninstall.

Current release: **1.0.1**. Installer and checksum filenames:

```text
MultiTerminals_1.0.1_x64-setup.exe
SHA256-1.0.1.txt
```

For the full CLI reference, upgrade details, and uninstall notes, see [npm/README.md](npm/README.md). Release notes live in [npm/CHANGELOG.md](npm/CHANGELOG.md).

## Architecture at a Glance

```mermaid
flowchart TB
    UI["MultiTerminals.exe<br/>Rust + GPUI native shell<br/>mt-gpui-app · mt-gpui-shell · mt-gpui-chat · mt-gpui-terminal<br/>mt-gpui-bots · mt-gpui-groups · mt-gpui-workflows · mt-gpui-visual"]
    CORE["mt-core · mt-host · mt-workspace-model"]
    PLUGINS["mt-plugin-bots · mt-plugin-groups · mt-plugin-workflows"]
    PIPE["Authenticated Windows named pipe<br/>newline-delimited JSON · protocol v6"]
    DAEMON["multiterminals-daemon<br/>PTY owner · private runtime copy"]
    CONPTY["Bundled Microsoft ConPTY (MIT)<br/>conpty.dll + OpenConsole.exe"]
    SHELLS["Shells · builds · terminal agents"]
    AGENTS["Agent RPC / stdio<br/>Pi RPC · Claude Code stream-json · Codex app-server"]
    DATA["%APPDATA%\\MultiTerminals<br/>workspaces · tabs · layout · bot state"]

    UI --> CORE
    CORE --> PLUGINS
    CORE --> PIPE
    PIPE --> DAEMON
    DAEMON --> CONPTY
    CONPTY --> SHELLS
    CORE --> AGENTS
    CORE --> DATA
```

`MultiTerminals.exe` is a thin GPUI shell over `mt-core`, `mt-host`, and the `mt-plugin-*` crates. Terminal sessions are owned by `multiterminals-daemon`, which is copied from the install directory into `%APPDATA%\MultiTerminals\runtime\<version>\` and authenticated over a Windows named pipe using newline-delimited JSON (protocol v6). Chat processes use each agent's native protocol through `mt-core` — Pi RPC mode, Claude Code `stream-json`, and Codex `app-server` — and never write global agent configuration files.

The layering is enforced by tests: `src-tauri/protocol/` and `src-tauri/daemon/` stay UI-free, `src-tauri/plugins/` build only on `mt-host`, and only `mt-gpui-visual` links WebView for the optional HTML preview window.

## Development, Packaging & Maintainer Notes

<details>
<summary>Build from source, verification commands, packaging and release scripts</summary>

### Build from source

Requirements: Windows 10 1809+, Node.js 22.12+ (per `package.json` `engines`), the Rust toolchain pinned in `rust-toolchain.toml`, and NSIS `makensis` for packaging (looked up via `MAKENSIS`, `PATH`, or `%LOCALAPPDATA%\tauri\NSIS\Bin\makensis.exe`). The app does not require WebView2 at runtime; only the optional standalone HTML Visual preview uses the system WebView2 and falls back to a native card when it is missing.

```powershell
npm install
cargo run -p multiterminals --manifest-path src-tauri/Cargo.toml   # run the GPUI window in dev
# or run start-dev.bat (uses .cache/dev-profile as its own data directory)
npm run build                                                      # package the GPUI NSIS installer into release/
.\package-release.bat                                              # check tools, then run the same build
.\publish-npm.bat                                                  # verify, pack and publish to npm (explicit release step)
```

`npm run build` runs `scripts/package-gpui.mjs`: it builds `cargo build --release -p multiterminals` and `-p multiterminals-daemon`, stages `MultiTerminals.exe`, `daemon.exe`, and `conpty/` from `src-tauri/conpty/`, then compiles `src-tauri/nsis/installer.nsi` with `makensis`. Output lands in `release/` as `MultiTerminals_<version>_x64-setup.exe` and `SHA256-<version>.txt`; reuse existing binaries with `node scripts/package-gpui.mjs --skip-build`. A failed build never publishes stale artifacts, and `npm run release:collect` re-collects the current version's existing installer.

### Verification

```powershell
npm run verify                                                       # pure-Node suites + typecheck
cargo check --workspace --all-targets --locked --manifest-path src-tauri/Cargo.toml
cargo test --workspace --locked --manifest-path src-tauri/Cargo.toml
npm run test:install                                                 # install layout, checksum and npm CLI checks (needs a built installer)
npm run test:daemon-grid                                             # daemon grid/flow-control acceptance (build the daemon first)
npm run release:npm                                                  # pack + throwaway-prefix install check; does not publish
```

Headless smoke checks require `MT_HEADLESS=1` and a private `MT_USER_DATA_DIR`:

```powershell
cd src-tauri; $env:MT_HEADLESS='1'; cargo run -q -p mt-gpui-app -- --smoke
cd src-tauri; $env:MT_HEADLESS='1'; cargo run -q -p mt-gpui-bots --bin mt-gpui-bots-smoke
```

Automated verification must stay headless: use `cargo test`, `npm test`, or the headless smoke commands above. Never run `scripts/gpui-e2e-screenshots.ps1`, `scripts/gpui-e2e-interaction.ps1`, or `scripts/gpui-perf.ps1` from automation — they open visible windows or send input and require the explicit manual `-AllowVisibleWindow` switch. Do not kill a running dev instance. Logs live in `.cache/logs/`. `npm run daemon:stop` terminates every background terminal (`--list` only lists them), so confirm nothing needs to be preserved before running it.

### Maintainer scripts

| Script | What it does | Options |
| --- | --- | --- |
| `package-release.bat` | Check Node/Rust tooling, run `npm run build`, and export the installer plus `SHA256-<version>.txt` to `release/` | `--no-pause` |
| `publish-npm.bat` | Verify the installer and checksum, npm login, and version availability, then run `npm run release:npm:publish` | `--yes` skip confirmation, `--build` build if missing, `--no-pause` |
| `bump-version.bat` | Write the new version into the manifests and README installer lines; does not build, commit, or publish | explicit version such as `1.0.0`, `--dry-run` |

`npm run release:npm` packs and verifies the tarball in a throwaway prefix without publishing. `npm run release:npm:publish` runs the same checks and then `npm publish`; npm releases are irreversible, so run it only when you explicitly intend to release. The package manifest and installer are synced at pack time by `scripts/sync-npm-package.mjs`, and `bump-version.bat` is the version-bump entry point.

### Repository layout

```text
src-tauri/
  entry point         src-tauri/src/main.rs -> mt-gpui-app
  crates/             GPUI shells and UI-free core
  plugins/            mt-plugin-bots, mt-plugin-groups, mt-plugin-workflows
  daemon/             multiterminals-daemon (PTY owner)
  protocol/           shared wire protocol
  conpty/             bundled ConPTY (conpty.dll + OpenConsole.exe + NOTICE.txt)
  nsis/               NSIS installer template and language strings
  icons/              app icon source and packaging icon
  pi-*.ts / mt-*.mjs  embedded scripts injected into Pi / orchestration
npm/                  npm package manifest, CLI, CHANGELOG and README
scripts/              build, packaging, verification and release scripts
tests/                pure Node tests and install/packaging acceptance
docs/gpui-e2e/        GPUI UI screenshots
```

</details>

## License & Credits

MultiTerminals is released under the [MIT License](LICENSE).

The bundled ConPTY binaries in `src-tauri/conpty/` (`conpty.dll` and `OpenConsole.exe`) are redistributed unmodified from Microsoft's `Microsoft.Windows.Console.ConPTY` package (MIT). See [src-tauri/conpty/NOTICE.txt](src-tauri/conpty/NOTICE.txt) for the upstream notice.
