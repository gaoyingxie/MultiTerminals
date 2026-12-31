# 更新日志

这个文件随 npm 包一起发布，就是应用里 `Check for updates` 显示的那份内容。每发一版在**最上面**加一节，
标题只有版本号（`## 0.7.6`），下面一到五条人话，说用户能感觉到的事 —— 内部重构不用写。

它是**手写**的，不从 commit 里生成：`git log` 是给写代码的人看的，这里只回答「我用起来会差在哪」。
`cargo test` 里有一条测试盯着「`package.json` 的版本在这个文件里有对应的一节」，忘了写会红（它在 Rust 侧，`npm test` 查不到）。

写完这一节还要让 `files` 带上这个文件（`npm/package.json`）——否则它不在 tarball 里，CDN 也取不到。

0.7.3 及更早的版本没有条目 —— 从那些版本升上来时，对话框只列得出 0.7.4 之后的内容。
这一行故意放在第一个 `## ` 之前：应用按标题切节，写在文件末尾会被并进最后一节的正文。
## 1.0.14

Chat timeline anti-flash scrolling and wheel precision fixes.

- **No flash-jumps during scroll settling**: eliminated chat timeline scroll flash-jumps via a custom `SettlingTimelineList` wrapper that resolves unmeasured/async-parsing upward anchors inside a bounded same-frame `prepaint` loop before `paint()` executes, with safe parking for still-parsing `>4 KB` markdown rows.
- **Precise capture-phase wheel scrolling**: took over vertical mouse-wheel scrolling in the Capture phase inside the list hitbox to prevent `gpui::List`'s `98px` hint from overshooting or skipping tall unmeasured messages (covering Windows 120px ticks, rapid multi-tick bursts, measured short + unmeasured tall row crossings, and downward nudges during async parsing while preserving horizontal code-block/table scrolling and external controls).
- **Proactive prewarm & width-guard fix**: proactively prewarm `TextViewState` for the 1–2 rows directly above `scroll_top.item_ix` even deep inside tall messages (`offset_in_item >= 1600px`), and fixed the first-paint width-guard erroneously downgrading measured rows back to `Unmeasured`.
- **Hidden-window visual E2E coverage**: added hidden-window (`MT_HEADLESS=1`) real-`ChatView` frame-by-frame visual invariant E2E tests covering 8 scroll, rail, scrollbar, streaming, and resize scenarios with `0.00px` jump error.

## 1.0.13

Chat timeline scrolling, follow-state, and question rail reliability fixes.

- **Fix upward wheel scroll jump on long markdown**: fixed upward wheel scrolling jumping to the top of long (>4 KB) markdown messages by wiring `ListState::set_item_measurement_readiness`, observing async markdown parse completion with placeholder height preservation, and compensating upward entry into unmeasured tall rows.
- **Unified `FollowIntent` scroll state machine**: unified chat scroll follow state into a single view-owned `FollowIntent` state machine with split bottom thresholds (48px back-to-bottom button vs 4px rearm / last-dot band) and geometry-arrived jump settling with generation takeover.
- **Stable local row IDs**: assigned stable monotonic local row IDs to messages without server IDs to prevent streaming key churn.
- **Question rail precision & sampling**: upgraded the left question rail with 2px relative-viewport-offset click latching, narrow 4px bottom highlighting, and uniform sampling with protected keep-set eviction.

## 1.0.12

Chat timeline scrolling stability and question rail synchronization fixes.

- **No scroll-time page jumps from async path probes**: asynchronous path probing no longer triggers `Proportional` full-list remeasurement during scrolling, eliminating sudden page jumps.
- **In-place timeline updates**: active-session `ToolRun` updates and turn folding now update in place or via incremental `splice`, preserving measured row heights instead of resetting layout.
- **Live `question_rail` sync**: rebuilt the left `question_rail` to read real viewport snapshots directly, keeping the scrollbar thumb and mouse-wheel position synchronized in real time.
- **Near-bottom dot jump & residual wheel guard**: jumping from a near-bottom question dot switches to `FollowMode::Normal` so the view is not pulled back to the bottom, and leftover wheel events before the first jumped frame are intercepted.
- **Larger scroll overdraw**: increased list `overdraw` to `1600px` for smoother scrolling.

## 1.0.11

(2026-12-31) Chat timeline scrollbar & scroll-jump fixes, plus Bot continuation directory and tab-stability fixes.

- **Chat Scrollbar & Anti-Jump Timeline**: added a vertical scrollbar to the Chat timeline and eliminated three sources of scroll jumps: moved `Back to bottom` / `Jump to this question` into an absolute-positioned bottom overlay so showing or hiding them no longer resizes the timeline; applied uniform height hints on `ListState` across width changes and appended splices; and triggered accurate row/list remeasurement after layout-changing actions (thinking fold, code wrap, HTML source toggle, chat width/zoom, find highlight changes, and async path-link probes).
- **Bot Continuation Directory & Tab Stability** (thanks `@yujunyan`, commit `e34de89`): `Continue in a new session` now preserves the source session's working directory and, when started from a Bot thread, opens a new thread on the same Bot pinned to that directory with the handoff prompt delivered automatically; opened completed/failed Bot task tabs now stay visible in the sidebar and tab strip until closed instead of vanishing on tab switch; closing an active thread no longer falls back to a hidden completed task, and closing a background Chat tab no longer steals focus.

## 1.0.10

（2026-12-25）Pi auto-title generation & sync fixes, and full-viewport image preview lightbox.

- **Pi Auto-Title Generation & Sync**：修复 `extensions/pi-title.ts` 传递 `temperature: 0`（thinking/kimi 模型 HTTP 400）与 `maxTokens: 256`（thinking 耗尽预算返回空标题），改为 `streamSimple` 优先、省略 `temperature` 并提升预算至 `1024`；修复新建默认标签会话误置 `title_auto: Some(true)` 锁死自动命名，并兼容自愈存量未命名 `Pi` 会话（不覆盖手动改名与 Bot Main）；补齐 `sync_session` 标题变更广播与 Pi `get_state` 采纳 `sessionName`，顶部 Tab / 顶栏 / 左侧栏三处同步更新。
- **Full-Viewport Image Preview Lightbox**：将聊天图片点击预览升级为全窗口顶层 `floating_overlay` Lightbox（覆盖左右侧栏，不再被中间窄聊天列裁切）；按窗口视口扣除边距与顶部关闭按钮预留区并读取图片头尺寸（含 EXIF 方向）做等比 `Contain` 适配（超宽/超高图 0 裁切、小图不放大失真）；预览打开期间拦截按键仅响应 `Esc`，并修复非 active session 下 `Esc` 优先关闭预览。

## 1.0.9

（2026-12-25）Chat UX & telemetry polish, typing hot-path performance, harness context diet & prompt-cache protection, and Bots/automation reliability fixes.

- **Chat UX & Telemetry**：悬停操作条改为无框固定留白槽位（0 遮挡、0 页面跳动）；`Worked for` 耗时置顶显示；独立已完成工具卡默认折叠为单行摘要；路径操作菜单加宽至 310px 并防右缘溢出；Context 用量悬停卡重绘为遥测卡片（264px 进度条 + 已用/Max + Output Speed + 三端 Cache Hit 命中率）。
- **Typing & Main-Thread Performance**：落地打字卡顿 5 大热路径优化——解耦普通击键与整页 `ChatView`/`GroupsView` 重绘、消除每键 `file_index`/`commands` 深拷贝、跳过聚焦输入框的 `key_up` 选区扫描、去重流式 `persist_ledger` 同步写盘、普通终端输出不再无条件重绘顶层 `AppView`。
- **Harness Context Diet & Prompt Cache**：消除 Bot Automation/Group/PPT 单轮双份 preamble 注入；`pi-bot.ts` 改为会话级快照冻结以保护 Prefix Cache；精简普通 Chat 常驻 prompt 并将 Browser 提示改为按需注入；压缩 Rust Bot preamble 并统一 `MEMORY.md` 8,000 字符行截断护栏；补齐文本附件（256 KiB）、worker summary（2,400 字符）与 PPTX 批注（32,000 字符）总预算护栏。
- **Bots & Automation Reliability**：修复 Main reset 后残留旧 Main 会话与侧栏重复显示归档 Main；修复 Automation socket 克隆 `reader` 遗留 5s 读超时导致的 `WSAETIMEDOUT (10060)`；修复 host 模式未通过 UI bridge 转发 `/v1/bots/*` 导致的 `mt-bot` 404。

## 1.0.8

（2026-12-24）Turn status clock, chat path links, Presentation Reviewer entry, Bots/tabs/sidebar polish, and UI performance fixes.

- **Chat turn status clock**：each turn now shows `Working for …`, `Worked for …`, `Interrupted after …`, or `Failed after …`; agent-reported durations across Claude, Pi, and Codex win over transcript timestamps and survive history replay.
- **Chat & Terminal path linkification**：relative paths resolve against the session `cwd`, `~/` resolves against the home directory, absolute Windows paths linkify even with an empty `cwd`, and quoted or inline-code paths (including Chinese filenames) are clickable; `.pptx` links gain `Open in Presentation Reviewer` when the plugin is enabled.
- **Presentation Reviewer entry and toolbar ordering**：the titlebar button moved into the Chat toolbar as a compact icon action (shortcut `Ctrl+Shift+O` unchanged), while `.pptx` links still offer the reviewer in their context menu.
- **Sidebar, tabs, and Bots polish**：tightened Projects header spacing and count-badge alignment, removed the redundant agent text tag on tabs that already carry the agent icon, and added a dismiss button to the Bots status banner.
- **Chat input and UI performance**：accepting a completion with `Tab`/`Enter` now restores the caret position; replaced the 60fps sidebar spinner with a lightweight accent status dot and cached hot render paths so idle windows stop redrawing.

## 1.0.7

（2026-12-24）Built-in Presentation Reviewer, background agent-host chat keepalive, unified Settings gear menu, and chat/browser fixes.

- **Built-in Presentation Reviewer**：added a `.pptx` review workflow (`Ctrl+Shift+O` or the gear menu's `Plugins → Presentation Reviewer` toggle) with an offline editor in a docked split panel or standalone window, in-place element comments saved per file, and one-click review prompts sent to Chat or Terminal; `.pptx` links opened from Chat or Terminal route straight into the reviewer.
- **Background agent host & chat keepalive**：Chat sessions and background orchestration can now stay hosted by `mt-agent-host` after the window closes and hot-reattach on the next launch with sequence replay, approval persistence, and checkpoints; enabled by default with a `Terminal → Background chat keepalive` toggle.
- **Unified Settings gear menu & quit prompt**：settings now live in the single titlebar gear menu, including the migrated `Terminal` submenu and a new scrollback-lines slider, removing the duplicate Settings drawer; closing the window now offers `Keep running in background`, `Quit completely`, or `Cancel` when the agent host is active.
- **Fixed chat restore and session state**：restored chats no longer lose message history or keep a leaked placeholder, live Bot/worker/workflow sessions survive project chat restore, resuming a session updates tab and sidebar titles, sidebar session order is preserved, and Pi model catalogs are requested during the host handshake.
- **Menu, browser, and Bot fixes**：arrow keys now navigate the Chat `/` command menu, the redundant titlebar browser button is gone, the local browser defers WebView2 creation out of the GPUI app borrow, `mt-bot` loopback session headers are aligned, and Presentation Reviewer toolbar buttons no longer lose clicks to titlebar dragging.

## 1.0.6

（2026-12-23）Native Diff Review loop, standalone WebView2 Local Browser with Design Mode and CDP agent bridge, `/compact` & Steer fixes, and Bot recovery hardening.

- **Native Diff Review view & safe worktree merge**：added a virtual-scrolled GPUI Review view (`mt-core` bounded diff engine + worker overlay & project Chat toolbar entry) with inline line comments sent straight back to the worker/Chat, guarded Merge / Squash / Cherry-pick actions, keyboard flow polish, and removal of the legacy diff drawer.
- **Standalone WebView2 Local Browser & Design Mode**：added a single-instance WebView2 browser window (`Ctrl+Shift+B` / titlebar Globe) with an isolated profile, Console drawer, and Design Mode element picker that injects selected DOM context directly into Chat.
- **In-process `/v1/browser/*` CDP bridge & `mt-browser` CLI**：exposed bounded local CDP browser control endpoints and the `mt-browser` CLI so agents can navigate, inspect, capture screenshots, and drive the local browser directly.
- **Fixed `/compact` and active-turn Steer across Claude, Pi, and Codex**：unified `/compact` execution, compaction feedback, and post-compaction usage updates across all three agents; fixed in-flight Steer user message bubbles and image attachments in the Chat timeline.
- **Hardened Bot orphan recovery watchdog**：excluded Bot items that still have active Task workers attached from orphan recovery so running work is never prematurely reset.

## 1.0.5

（2026-12-23）Bot reliability, Owner Answer delivery tracking, tidy-up memory snapshots, and sidebar and profile polish.

- **Excluded Bot-owned orchestration workers from Projects sidebar worker groups**：workers spawned by Bots no longer appear under project session worker groups in the sidebar.
- **Polished Bot Profile UX**：the `Model` field is now a dropdown reusing the agent model catalogs, the header avatar opens a clickable picker popover, and the duplicate `Danger zone` card was removed.
- **Added persistent Owner Answer delivery tracking**：answers show `Queued` / `Delivered` / `Failed` states with idempotent `request_id` flush reconciliation and compact `Retry` / `Discard` actions.
- **Added Memory Tidy-up sidecar snapshots**：tidy-up runs store before/after snapshots outside the bot home with an expandable diff preview, one-click `Undo`, and scheduled no-op skip when memory is unchanged.
- **Improved Bots waiting and look-around scheduling**：manual `Waiting` items get a one-time 72-hour check-back, and `Look around` runs are staggered deterministically per bot by minute.

## 1.0.4

（2026-12-23）Navigation lock-in fix, sidebar worker organization, native spinner, cleaner agent rows, and standard root workspace layout.

- **Fixed a critical navigation lock-in bug**：clicking a completed orchestration worker from a regular session left the worker overlay stuck above all tabs, projects, bots, and workflows until restart.
- **Reordered sidebar project sessions above their spawned `Workers (N)` group**：workers are nested under the parent session, and the `Workers (N)` header now has a one-click `×` close-all action that stops active workers and persistently clears the group.
- **Restored the 0.9.9 native GPU spinning indicator (`Spinner`)**：busy Chat and Terminal Agent rows in the sidebar animate again with zero redraw overhead when idle.
- **Removed redundant right-side agent text labels (`Claude`/`Codex`/`Pi`)**：sidebar session and worker rows now give titles more horizontal room, with official agent brand icons added on worker rows.
- **Adopted a standard pure-Rust root workspace layout**（`Cargo.toml`, `src/`, `crates/`, `plugins/`, `daemon/`, `protocol/`, `extensions/`, `packaging/{conpty,icons,nsis}`），removing the legacy `src-tauri/` folder.

## 1.0.3

（2026-12-23）Update reliability, duplicate delivery, model labels, terminal polish, and Workflow showcase.

- **Fixed silent in-app update failures**：`NSIS /S /UPDATE` returned exit code 2 when Windows Error Reporting held the exiting process; the update helper now waits on the exiting app PID (`Wait-Process -Timeout 30`), preserves staging and logs diagnostics on non-zero exit, and the NSIS installer retries process/file release cleanly before overwriting.
- **Fixed duplicate message delivery**：sending a prompt while a background orchestration wake-up turn starts no longer duplicates the message; removed Pi `queue_update` mirroring back into the local UI queue so each message is delivered and rendered exactly once.
- **Restored per-reply model name labels**：assistant message footers show the model name again across live streaming and transcript/history replay for Pi, Claude, and Codex.
- **Removed redundant lowercase command subtitles**：`Claude claude`, `Codex codex`, and `Pi pi` subtitles are gone from Terminal empty-state agent rows, while informative Shell subtitles remain.
- **Added a Visual Multi-Agent Workflows showcase**：new section with 2x dark/light visuals in `README.md` and `README.zh-CN.md`.

## 1.0.2

（2026-12-22）Unslop UI refresh, official agent brand icons, chat and orchestration fixes, and Workflow zoom polish.

- **Unslop UI refresh**：Sidebar、Titlebar、Chat Composer、Settings、Terminal Empty State 与 Bots `Needs you` 面板换用安静的发丝边框、4px 间距网格、统一 `SectionHead` 和 off-white 主操作按钮，并修复 Settings 面板宽度（`304 → 420`）。
- **Official agent brand icons and colors**：Claude（`#D97757`）、OpenAI Codex（云形 `>_` 标识，`#7A9DFF` / `#4F5BFF`）与 Pi（`π`，`#4D9ABF`）的官方品牌图标和配色覆盖侧栏、标签胶囊、Chat 顶栏、终端空状态与 `/resume`。
- **Chat input and TPS fixes**：去重 Send/Cancel 操作并修正 `Input required` / `Question` 标题；Pi `get_session_stats` 刷新时保留 TPS 读数，流式输出期间实时更新 TPS。
- **Orchestration reliability**：向忙碌的 Pi worker 发送后续消息时传入 `streamingBehavior: "followUp"`（并正确处理运行中的 Codex turn），不再误判活跃 worker 失败；已解决的 `failed` 任务线程移入 History。
- **Workflow zoom fix**：修正 Windows 上 Workflow 画布滚轮缩放方向（滚轮向上放大、向下缩小）。
- **Docs and visuals**：更新双语 ADE README，并刷新 2x 深色/浅色展示图。

## 1.0.1

（2026-12-22）Fixes and polish across agents, chat, and the workspace.

- **Fixed agent launches on long Windows PATHs**：child processes now enforce a PATH length budget before spawning agents, so a bloated PATH no longer makes new Claude, Codex, or pi sessions fail.
- **Structured quote cards**：quoting a message in the Composer or reading it in a user message bubble now renders a clean read-only card instead of raw quoted lines.
- **Project Chat tabs stay in the titlebar**：active project Chat tabs no longer go missing from the titlebar.
- **Sharper sidebar hierarchy**：the Workspace → Project → Session levels are easier to scan at a glance.
- **One `+` menu on titlebar and Bot topbar**：the separate `+` and `▾` controls are merged into a single `+` menu button.
## 1.0.0

（2026-12-20）原生 GPUI 版本：从 Tauri + WebView2 + TypeScript 渲染层整体迁至 Rust + GPUI，安装与更新方式保持不变。

- **原生 GPUI 界面，启动更快、内存更省**：从 Tauri + WebView2 + TS 整体迁至 Rust + GPUI 原生绘制，不再常驻 Chromium/WebView2 进程，安装包精简至 10 MB 内。
- **完整功能保留与体验升级**：保留 Terminal / Chat（Pi / Claude / Codex）/ Bots / Groups / Workflows 全套能力，恢复新对话启动信息卡、`/resume` 历史会话选择器、任务清单 Dock，Chat 顶栏合并 MCP 与 Skills 入口，右侧栏与面板交互更清爽。
- **终端重连与后台资源优化**：修复 Windows 11 bundled ConPTY 重连重绘问题，关窗口与升级覆盖安装继续保持 daemon 终端不中断；Bot 后台完成的任务子进程空闲自动回收内存并支持后续自动续聊，单会话活跃 worker 上限提升至 8。
- **安装与更新方式不变**：仍使用 `MultiTerminals_1.0.0_x64-setup.exe`（NSIS 默认覆盖安装）与 npm 包 `multi-terminals`，应用内 `Check for updates` 继续正常检查与更新。

## 0.9.91

- **修复 Claude Bot 自动化/定时任务无法运行**：之前传给 Claude Code 的内部会话 ID 不是合法 UUID，进程启动就报 `Invalid session ID` 并退出（Memory Tidy-up 等自动化因此全部失败）；现在单轮执行改用合法 UUID，Claude Bot 的定时与手动任务可以正常调用模型。

## 0.9.9

- **发消息有了对账，排队消息跨重启还在**：Claude、pi、Codex 三家统一 —— 发出去先标 `Sending…`，拿到 agent 自己的回执才算 Sent，拿不到就标 `Not confirmed` 并给 `Send again`，绝不静默重发；排队消息重启后保留，turn 失败后队列自动暂停（可 Resume / 只发一条 / 发新消息）；Claude 的排队消息能编辑、删除、拖动排序。
- **Claude 运行中能插队，pi 也补齐了启动前菜单和失败提示**：Claude 运行中的 turn 可点 Send now 把排队消息直接注入（真 steer，不是先打断再发）；pi 未登录时在发送前提示但不禁用发送，`/` 命令菜单在进程还没起来时就能看到，发送失败会明确说原因。
- **`/mcp` 变成实时面板**：Claude 会话能看每个 MCP 服务器的真实连接状态，并就地重连、开关、登录；pi / Codex 只读显示，不画假按钮；每轮对话结束自动刷新。
- **可以回复某条消息、开侧聊、看子 agent**：任意消息都能带着原话回复给 agent；`/btw` 或 `/side` 开一个独立的小窗口问一句、不打断主线；子 agent 能打开成自己的视图，Esc 回到主对话。
- **侧聊窗口重做了**：更宽的阅读栏、代码块单独成卡片并只在块内横向滚动、顶部显示 agent 图标和名字、底部是带状态点的状态行；主对话正文不再被裁掉。
## 0.9.8

- **Bot 的 Items 列表变紧凑了**：每条默认只占一行（状态图标、标题、优先级、时间），要你回答的条目才自动展开；同一句话不再重复三遍，删除这类操作收进右侧的 `•••` 菜单。
- **Bot 顶栏的标签写上了字**：Items / Automations / Profile 不再只有图标，待办数也不再压在图标上；Automations 的删除同样收进 `•••`，提示词不再长得像输入框。
- **侧栏的项目名不再被分支挤掉**：分支徽章优先让路并自带省略号，项目名完整显示。
- **空项目多了一排快速开始**：除了 `New terminal`，本机装好的 Claude / Codex / pi 各有一个按钮，不用先找到角落的 `+`。
- **菜单、弹窗和空界面有了入场动效**：统一一条曲线、三档时长；系统开启「减少动态效果」时全部关闭。
## 0.9.7

- **Bot「等你回答」选项改成整行编号排布**：右侧面板和 Items 页的审批选项不再挤成容易折行碰撞的小标签，改为带编号键帽的全宽整行（超长单行截断、悬停看全文），下方独立留出自定义回复行，问题正文收窄到 3 行并去掉多余缩进。
- **Workflows 流程图默认 100% 打开、侧栏更清爽**：模板预览、运行画布、启动弹窗与全屏看图统一默认按 `100%` 显示（模板预览区顺手加高到 360px，想总览仍可点右上角 `Fit`）；还没有运行记录时，左侧 `WORKFLOWS` 区块只留紧凑标题行和右上角图标，不再堆重复按钮和空态框。
## 0.9.6

- **新增 Workflows 多 Agent 编排流水线**：可预设或自定义「规划 → 确认门禁 → 并行实现 → 审查 → 人工拍板」流水线，每个角色单独选 Agent、模型和思考强度；并行步骤自动隔离在独立 git worktree 里互不踩文件，内置交互式流程图支持滚轮缩放、拖拽平移和全屏查看。
- **审查打回与 Sign-off 闭环**：Review 步骤给出结构化 `reject` 结论后会醒目提示并默认自动打回对应角色重跑（也可在拍板页一键执行打回）；Sign-off 批准时提供 **Merge All & Complete Run** 一键把所有未合并的 worktree 合并回主分支，有冲突或主仓脏时会明确拦下而不误标完成，清理时一并清掉临时 worktree 和分支。
- **对话时能直接看到当前生效的 MCP 和 Skills**：Chat 顶栏新增能力胶囊，汇总当前会话已连接的 MCP 服务器（含状态圆点、工具数与失败原因）和已启用的 Skills，支持搜索过滤，点一下 Skill 直接把对应斜杠命令填进输入框；Claude、Codex、pi 三家一致，空会话和带历史记录的会话都能看到。
## 0.9.5

- **仓库用途跟 `Save settings` 一起保存**：上一版要离开输入框才写盘，而且点了 `Save settings` 也不会带上它，填完看着像没生效。现在打字就标 `Unsaved`，点一次按钮连同其它设置一起存好。
- **那个描述输入框长回卡片的样子了**：跟 Name、Role 同一套边框和圆角，提示文字也不再被截断成半句。
- **右侧面板顶栏少了一个多余的 ⚙**：它开的 Profile 页和 Bot 自己的标签重复，现在只留收起面板的那一个按钮。
## 0.9.4

- **要你拿主意的事现在弹出选项卡**：以前 Agent 会把 `a) … b) …` 的选择题写成一大段正文，现在一次一格，点一下就选了，想自己打字也行；推荐的那项排在前面。Bot 和普通项目对话都改过来了，Claude、Codex、pi 三家一致。
- **Bot 会记住每个仓库是干什么用的**：在对话里说一句「这个仓库是做发布的」，它就记下来，以后每次开工前先读一遍；没说明过的项目它会先问你而不是自己猜。Bot 的 Profile 卡里也能直接改，谁最后改就算谁的。
- **Bot 的 ⚙ 菜单只留 Bot 自己的事**：`Open project: …`、`Return to terminals` 这类入口拿掉了，只剩暂停/恢复、Bot Insights、删除。创建 Bot 时只列这台机器上真的装好的 Agent，一个都没装就直接提示。
## 0.9.3

- **跑完和等你回答时会真的叫你一声**：任务结束、或者停下来等你批准/回答时，响一声、弹一个 Windows 通知、同时闪任务栏；正看着那个标签时不打扰。点通知直接回到它说的那个标签（Bot 的通知回到对应 Bot 或条目）。
- **齿轮菜单多了 Notifications**：跑完、等你回答两个时刻可以分别关掉，也能单独关掉弹窗或闪烁；声音有 Windows 默认声和三款提示音，音量可调，底下还有一条 `Send a test notification` 试一下。
- **Bot 也走同一套**：Bot 的线程跑完、或者某个条目开始等你回答，用的是同样的声音和通知，不再只能靠侧栏自己看。
## 0.9.2

- **重启应用不再吞掉 Bot 的工作**：被重启打断的那一轮会记成失败并留一句说明，不再永远停在「进行中」；排队中的唤醒和等你回答的消息也不会随着重启或删掉线程一起消失。已经关掉的条目不会被重新叫醒再跑一遍。
- **等你回复之后 Bot 一定收得到**：回复以前可能落进一个已经没有标签页认领的会话里，静默卡住；现在派发时会挑 Bot 还开着的线程。
- **侧栏的 Bot 列表不再自带滚动条**：以前 3 个 Bot 就要在 232px 的小窗里滚，现在列表随内容长高，空间从下面的项目列表让出；Create a Bot 弹窗里的 **Blank Bot** 挪到最前。
- **文件变更触发器不再被构建产物吵醒**：`.cache`、`.pi`、`release` 这些产物目录不进快照，跑一次 build 不再算作项目变更。
## 0.9.1

- **窗口边缘也能拖**：插件页面盖住工作区后，剩下的抓手只有右上角那条 138px 标题带；现在按住终端 pane 的标签条，或 Bot 页顶部那条同样位置的横条，就能拖动整个窗口。
- **侧栏列出每个 Bot 的全部线程**：以前只展开最后一个打开过的 Bot，其余 Bot 的会话从侧栏够不到；高亮也跟着改成「只点亮当前显示的那个 Bot」。
- **等你回复的条目永远能自己写**：选项只是快捷键，不再有「只能从选项里挑」的情况，回复框对每个 needs_you 条目都在。
- **完成了的清单不再留在输入框上方**：发下一条消息后，上一轮的任务清单回到历史里。

## 0.9.0

- **Bots 自己维护 Items 状态**：Bot 在处理条目时直接回报「进行中 / 等你回复」，Items 面板加了 **Run now** 立即运行，线程可以改名，Bot 主页新增文件抽屉，Workspace 页不再单独占一栏。
- **Pi 会话一步分叉**：聊天里分叉会基于当前会话直接新建分支，标题、运行中、需关注三个状态实时回传到侧栏。
- **定时任务按本地时间触发**：跨夏令时也按你所在时区解析，不再整体偏移。

## 0.8.7

- **插件化架构拆分（Bots 与 Groups 独立成插件）**：将核心工作台基础设施（`mt-host`）与 Bots、Groups 能力解耦为两级可独立启停的插件包（后端 Cargo `plugin-bots` / `plugin-groups` feature 与前端 `src/plugins/bots` / `src/plugins/groups`），通过统一插件通道通信并保持现有桌面功能体验不变。

## 0.8.6

- **Chat 与 Bots 新增 ACP 引擎**：新建 Chat 标签或 Bot 时可选择 **ACP**，直接在应用内驱动已安装的 Gemini / Goose / Qwen / opencode 等 ACP CLI，与 Pi / Claude / Codex 共用时间线、审批卡片与模型选择。
- **Bots 本地事件触发器**：Bot 可以由本地事件自动唤起，不必等定时任务；触发条件与范围在 Bot 配置里一目了然。
- **Items 稍后提醒与分组资料抽屉**：Items 新增 snooze 延后处理；Bot 分组内新增 Files / Charter 抽屉，关联文件与人设职责在同一处查看。
- **Bot 可观测性、转录检索与附件回收**：Bot 详情给出运行摘要，历史转录可按关键词搜索，过期附件会自动清理。
- **内联 HTML 可视化成为默认行为**：齿轮菜单不再有 `Inline HTML visuals` 开关，聊天回复里的交互式可视化始终直接渲染。

## 0.8.5

- **Bot Skills & MCP Studio 与跨引擎优化**：Profile 页拆分为 `Overview | Skills | MCP Tools` 子视图，支持 Bot / 项目 / 全局技能统一浏览与编辑、MCP 预设与 JSON 导入及按 Key DPAPI 密钥管理；整合 Pi 扩展加载入口并优化 Workspace / 侧栏与弹窗层级体验。

## 0.8.4

- **Bots 支持 Codex 引擎**：创建和配置 Bot 时现可选择 **Codex**（与 Pi / Claude 并列），涵盖实时聊天对话、唤醒投递以及后台定时 Automations 无头执行。
- **项目技能发现、侧边栏嵌套 Workers 与关联项目快捷跳转**：Bot 会自动读取关联项目的 `AGENTS.md` / `CLAUDE.md` 与 `.agents/skills` / `.claude/skills`；Bot 派生的多 Agent Workers 直接嵌套展示在侧边栏对应 Bot 下方并支持一键打开详情；工作台顶部 `N projects` 徽标可点击直达项目终端。
- **10 套内置模板与 Nightly Memory Tidy-up**：内置模板从 4 套扩充到 10 套（新增 Bug Investigator、Docs Curator、Dependency Auditor、Test Guardian、Daily Brief、Architecture Advisor），并新增每日自动整理长期记忆的 `Nightly Memory Tidy-up`（默认 `03:30`，仅整理 Bot 自身记忆文件）。
- **Automation 瞬态错误自动重试与实时进度流**：后台定时任务遇到 `429` / 限流 / `5xx` / 超时等瞬态网络错误会自动退避重试（最多 3 次，永久认证错误不重试），并在 Automations 列表实时展示流式进度预览与重试状态。
- **本地跨 Bot Roster & Handoff 协作**：Bot 之间可直接互相发现并交接任务（通过 `mt-bot roster / handoff / handoffs` 或 Items 面板内联 Handoff 表单），目标 Bot 自动生成带发送者来源徽标的待办 Item 并被唤醒继续处理。

## 0.8.3

- **新增本地 Bots 工作台**：在左侧边栏顶部新增可折叠 **BOTS** 区域，支持基于内置模板（Code Reviewer / Release & Ops / Research Analyst / General Assistant）或自定义空白创建拥有独立人设（`SOUL.md`）与长期记忆（`MEMORY.md`）的本地 Bot，所有数据纯本地存储。
- **多会话聊天与多项目关联**：每个 Bot 拥有独立工作台（`Chat` / `Items` / `Automations` / `Profile & Memory`），支持关联多个本地项目、多会话切换、选择 Pi / Claude 与模型 / 推理强度 / 权限模式，并可在 Bot 聊天中直接调用多 Agent 编排。
- **Items 任务账本与 `Needs you` 提醒**：Bot 在后台或会话中可将工作记录为 `planned / working / waiting / needs_you / done / canceled`；需要确认决策时会生成带结构化选项的 `Needs you` 卡片并在侧边栏显示徽标，回答后自动唤醒对应 Bot 会话继续推进。
- **本地定时 Automations**：支持按 Cron、固定间隔或单次计划自动触发 Bot 执行检查，静默结果自动折叠（`NO_REPLY`），支持手动 `Run now`、开关启停、启动 15 分钟窗口内补跑，以及在创建 Bot 弹窗里直接预览每个模板的推荐自动化内容并逐条勾选。
## 0.8.2

- **Codex 正式加入 Chat 模式**：支持直接以聊天界面启动 Codex（基于 `codex app-server`）或从运行中的 Codex 终端无缝切入跟随视图，并支持切回终端时自动 `codex resume <id>` 接续对话。
- 全量对标 Pi / Claude 聊天能力：流式文本与思考摘要、命令输出与内联代码 Diff、Subagent 与计划任务停靠栏、上下文环形图 Token 用量、交互审批与提问卡片、原生运行中插话与队列、内联 HTML 可视化，以及 `/clear`、`/new`、`/compact`、`/resume`、`/review`、`/fork` 和消息回溯（Rewind）。
- Codex 的模型、推理强度（Reasoning effort）和权限模式（Manual / Accept edits / Auto / Plan / Full access）均支持免重启原位切换，自定义配置模型也会保留在选择器中。
- 多 Agent 编排现已同时支持 Pi、Claude 与 Codex（既可作为父会话派发，也可作为后台 Worker 运行）。
- 修复实时流式回复结束后未立即显示 `Fork` 按钮的问题（Pi / Claude / Codex 均受益）。

## 0.8.1

- 聊天回复现已支持内联交互式 HTML 可视化：Pi 与 Claude 可在回复中直接渲染可交互的数据看板、图表、对比页和架构图，内容自动适配高度并随暗色 / 亮色主题实时同步。
- 每个可视化卡片在独立隔离沙盒中运行，右上角提供全屏预览（支持 `Esc` 关闭）、用系统浏览器打开、在资源管理器中定位三项操作；任意 HTML 代码块也新增一键 `Preview` 切换按钮。
- 齿轮菜单新增 **Inline HTML visuals** 开关（默认开启），关闭后不再向新会话注入可视化引导，已展示卡片会就地降级为文件引用。
- 修复启动卡片偶尔仍提示已经安装过的 Pi / 扩展更新的问题。
- 调整多 Agent Worker 汇总浮层：隐藏不稳定的费用统计、改用耗时指标，并修复侧边栏收起时的顶栏边距与弹窗层级。

## 0.8.0

- 新增轻量多 Agent 编排：任意 Pi / Claude Chat 会话可直接拆分派发最多 8 个后台 Worker，支持异构模型/Provider 与 `--effort`、按需 `--worktree` 独立分支隔离（含 Diff / 安全 Merge / 一键 Clean）、显式 Task DAG 与 Decision Gate 审批、失败熔断与超时提醒，以及重启后按原会话一键 Resume。
- 侧边栏按父子层级挂靠 Worker（带审批 / 提问 / Worktree 标记与 `Stop All`），点单条 Worker 可随时切入实时聊天浮层审批或追问，点 `Workers (N)` 打开全宽汇总浮层查看总耗时、Token 用量、任务进度与改动 Diff。
- 聊天回复里出现的本地图片路径现在会直接内联展示缩略图，不用手动点开资源管理器。
- 启动卡片会直接提示 Pi 与 MultiTerminals 的新版本更新，等待态圆点改为更清晰的 `?` 标记。

## 0.7.8

- 修 0.7.7 的一个回归：光标停在引用卡片最后一行的右侧再打字时，那句话会被粘到 `— Assistant reply · 14:56` 后面，跟着引用一起变成块里的灰字 —— 看起来像「正文被包进气泡里」。现在来源行只写到时刻为止，你自己的话回到引用外面的正常段落。
- 已经发出去的这种引用也按新画法重画；在引用卡片后面继续输入也不会再粘到来源行上。

## 0.7.7

- 引用一条消息发出去以后，`— 助手回复 · 18:59` 这行来源留在引用块里（和草稿里的卡片一致），
  不再掉到引用块下面变成一句普通正文
- 已经发出去的引用也按新画法重画：来源行回到引用的竖线内，紧跟其后的问句另起一段

## 0.7.6

- 齿轮菜单里新增 **Check for updates**：去 npm 查最新版，问过你之后下载、校验、覆盖安装，然后自己重开
- 升级时**终端不会中断** —— 里面正在跑的构建和 agent 会话，窗口重开后会原样回来
- 「有新版」的对话框里会列出这次改了什么；跨了几个版本没更新，就一次列全
- 对话框的按钮改成 Windows 的顺序：答案（`OK` / `Rename` / …）在左，`Cancel` 在右 —— 之前是反的
- 下载的安装包装在临时目录里，装完就删；中途放弃的那些会在下次下载时清掉，磁盘上不会一版堆一个
- 修掉一直挂在输入框上方的「待办 14/14」：一轮做完的清单在新提问之后就该退场

## 0.7.4

- 字号滑块现在也缩放整个聊天视图（之前只对终端生效）：正文、工具行、时间戳、输入框一起等比放大，默认值外观不变
- 不在本机的路径也画成链接并标 `not on this machine`，菜单里只剩复制路径
- 每条回复标出写它的模型
- `/resume` 恢复的会话按模型自己的窗口画上下文环，不再一律按 200k 算
- 恢复 Claude 会话后，用量读转录里的数字，不再显示成空

