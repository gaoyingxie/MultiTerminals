# AGENTS.md

Repo-specific architecture, dependency boundaries, persistence pairing, lock/quality rules, and manifest/script/path consistency are enforced by Rust tests and `npm run verify`. Do not copy those rules into prose; run the checks.

## Workflow

- Before finishing, run `npm run verify` (pure-Node tests + typecheck). For Rust changes also run `cargo check --workspace --all-targets --locked --manifest-path src-tauri/Cargo.toml` and the relevant `cargo test`.
- To repackage while reusing existing release binaries, run `node scripts/package-gpui.mjs --skip-build`; installer verification is `npm run test:install`.
- Any test or temporary probe that starts the real app must set `MT_HEADLESS=1` and a private `MT_USER_DATA_DIR`. Never kill a running dev instance.
- Automation/worker verification is headless-only: use `cargo test`, `npm test`, or `MT_HEADLESS=1` smoke (`mt-gpui-app --smoke`, `mt-gpui-bots-smoke`). Never run visible-window scripts (`scripts/gpui-e2e-screenshots.ps1`, `scripts/gpui-e2e-interaction.ps1`, `scripts/gpui-perf.ps1`) from automation; they require the explicit manual `-AllowVisibleWindow` opt-in.

## Safety

- npm publishing is irreversible: run `publish-npm.bat --yes` or `npm run release:npm:publish` only when the user explicitly asks to publish. For version/tarball verification without publishing, run `npm run release:npm`.
- `npm run daemon:stop` ends every background terminal. Confirm nothing needs to be preserved first; `--list` only lists.
- `src-tauri/daemon/` and `src-tauri/protocol/` are the PTY hot path and wire protocol; do not modify them unless the task explicitly requires it.

## Product boundaries (small is a feature)

These are intentionally not done:

- in-app terminal search (Ctrl+F; intentionally removed)
- pane right-click menu
- tab-strip drag reordering
- persisted output history
- session recovery after a daemon crash
- multi-window, cloud sync, mobile, plugin marketplace
- generated tab titles, downgrade protection for old app versions

When asked for one of these, explain the trade-off and ask the user to explicitly change product scope; do not implement it opportunistically.
