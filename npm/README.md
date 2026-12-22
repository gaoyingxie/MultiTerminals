# MultiTerminals（多端）

轻量的 Windows 多项目终端工作台：左侧组织工作区和项目，右侧运行终端，支持标签、分屏、文件链接、agent 会话恢复，以及 Pi / Claude Code / Codex 的聊天视图与本地常驻 Bots / Groups / Workflows。

**关窗口不会结束终端；关终端标签会结束对应进程。** 终端由独立进程 daemon 持有，所以关掉窗口、升级应用，里面正在跑的构建和 agent 会话都还在。

自 v1.0.0 起，主界面是 Rust + GPUI 原生窗口（不再常驻 WebView2 / Chromium 渲染进程），NSIS 安装包小于 10 MB。

## 安装

```powershell
npm i -g multi-terminals
multi-terminals
```

第二条命令如果发现还没装，会打开安装向导；装完之后再执行一次就是启动。

不想全局安装的话，可以直接跑：

```powershell
npx multi-terminals
```

## 系统要求

- Windows 10 1809 或更高版本，x64
- Node.js 18 或更高（只用来跑安装命令；应用本身不依赖 Node）
- 可选：WebView2 运行时（仅在打开 HTML Visual 独立预览窗时使用；缺失时回退原生摘要卡片，安装程序不会下载它）

安装程序以当前用户身份安装到 `%LOCALAPPDATA%\MultiTerminals`，**不需要管理员权限**，并在开始菜单建立快捷方式、在「应用和功能」里登记卸载项。

## 命令

```powershell
multi-terminals                  # 启动；还没装就先装再启动，装了旧版就先覆盖升级
multi-terminals install          # 安装；已安装则直接覆盖升级（不需要先卸载）
multi-terminals install --silent # 无人值守安装，装完直接启动
multi-terminals uninstall        # 卸载
multi-terminals --version
multi-terminals --help
```

`--dry-run` 只打印将要执行的命令行，不真的执行任何东西。
`-y` / `--yes` 跳过升级前的确认；非交互环境（管道、CI）本来就不问。

## 升级

装上新版本就行，**不需要先卸载**：

```powershell
npm i -g multi-terminals        # 装上新版本
multi-terminals                 # 检测到旧版本会问一句，然后覆盖安装并启动
```

`multi-terminals install` 也一样：检测到已安装就直接覆盖（`-y` 不问，`--silent` 不弹向导）。
覆盖安装用的是安装包自带的 `/S /UPDATE`——跳过安装向导、不调用旧卸载器，程序、daemon、
卸载器都由新包按名字替换，旧版本不会残留，快捷方式保持原样。

直接双击 `MultiTerminals_<版本>_x64-setup.exe` 也一样：「已安装」那一页默认选中
「覆盖安装（推荐，无需卸载）」，点下一步即可。

装好之后也可以在应用里升级：齿轮菜单 → `Check for updates`。它去 npm 查最新版、下载同一个 setup 包、
校验 SHA-512 后覆盖安装，然后自己重开。只有点了才检查，启动时不会联网。对话框里还列着这次改了什么（跨过的每个版本各几条，取自本包的
[CHANGELOG.md](CHANGELOG.md)）。

**安装和升级会关闭正在运行的 MultiTerminals 窗口**（交互模式会先问一句，`--silent` 下不问）。
**终端不会因此中断**：安装程序只会结束界面进程，而终端由另一个进程 daemon 持有，
且 daemon 并不从安装目录运行，安装程序碰不到它。重新打开应用时，之前的终端会原样回来。

工作区、标签和布局保存在 `%APPDATA%\MultiTerminals`，安装、升级、卸载**都不会删除**。
卸载只移除程序本身；要清掉数据得手动删这个目录。

## 卸载

```powershell
multi-terminals uninstall
```

也可以从「设置 → 应用和功能」里卸载，或直接运行
`%LOCALAPPDATA%\MultiTerminals\uninstall.exe`。

`npm uninstall -g multi-terminals` 移除的只是安装命令，不会卸载应用本身。
