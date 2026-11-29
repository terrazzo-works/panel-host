# panel-host

Terrazzo Panel 的桌面宿主：Rust + **Iced 0.14** 的透明无边框面板窗口，内嵌
**Wasmtime 48** 组件模型沙箱运行插件。

契约来自 [`panel-spec`](https://github.com/terrazzo-works/panel-spec)（`terrazzo-works:plugin@1.0.0`），
本仓库不重复定义 `DisplayBlock`。

## 能力

| 能力 | 说明 |
| --- | --- |
| 主界面 | 插件启用/禁用与配置；面板创建（选类型）、挂载、类型切换、层级、插件分配；开机启动与静默启动 |
| 面板 | 面板 = 挂到桌面上的插件；每个面板一个无边框、透明窗口，可设为最上层或最下层 |
| 沙箱运行时 | Wasmtime 48 组件模型；每次 `fetch` 新建 Store + 三重预算 |
| 调度 | `Unloaded → Running → Idle → Faulted` + 指数退避 |
| 插件配置 | manifest `config` 表单（独立窗口）+ OS keychain 凭据 + HTTP allowlist |
| 发版 | tag 即发版；Linux + Windows 均在 `ubuntu-latest` 交叉编译，macOS 本地构建；notes 自动汇总 |

## 模块

| 文件 | 职责 |
| --- | --- |
| `src/main.rs` | 应用状态、消息循环、每 100ms tick 驱动调度与结果回收 |
| `src/renderer.rs` | **唯一**允许调用 Iced 控件 API 的模块：`DisplayBlock` → 控件、设置表单、外壳 |
| `src/runtime.rs` | Wasmtime 沙箱：每次调用新建 Store、三重预算、host function 实现、trap 分类 |
| `src/scheduler.rs` | `Unloaded → Running → Idle → Faulted` 状态机与指数退避 |
| `src/panels.rs` | 面板模型 + **类型注册表**（`PanelKind`：轮播 / 堆叠；新增类型只需实现 trait 并注册） |
| `src/prefs.rs` | 宿主偏好：开机启动项（freedesktop autostart）、静默启动 |
| `src/manifest.rs` | `plugin.json` 解析/校验、插件发现 |
| `src/settings.rs` | 非敏感配置落盘（0600）、凭据走 OS keychain、插件开关持久化 |

## 术语

| 词 | 含义 |
| --- | --- |
| **主界面** | 主线程的窗口：插件、面板、启动选项都在这里管理，关掉就退出整个程序 |
| **面板** | 挂到桌面上的插件（一个面板 = 一个桌面窗口，承载一个或多个插件） |
| **挂载 / 取下** | 面板窗口的打开 / 关闭（配置保留） |

## 交互

宿主是**单进程、单事件循环**（`iced::daemon`）：主界面属于主线程，面板是同一进程里由主界面打开的
附加窗口。**主界面退出 = 进程退出 = 所有面板一起退出**；关掉某个面板只是把它取下（`mounted=false`），
程序继续跑。

1. **主界面**（普通带标题栏窗口，关掉即退出）：上半是插件列表（启用/禁用、打开单个插件设置），
   下半是面板列表，底部是启动选项与批量操作。**创建面板是两步**：先点「添加面板」，再在类型选择器里
   挑类型；已有面板可以切换类型、选层级、勾选插件、挂载/取下、删除。
2. **面板**（每个面板一个无边框、透明窗口）：只显示分配到的插件；标题栏只有 `↻` 刷新与
   `✥` 编辑模式。编辑模式下出现拖拽条（`window::drag`）、三个缩放手柄
   （`window::drag_resize`：`↔` `↕` `◢`）和透明度滑杆。

**面板不提供关闭/最小化**：它是主界面打开的附属窗口，挂载与取下都由主界面负责（“面板是挂上去的
插件”），面板上只保留与其内容相关的操作。面板窗口 `decorations: false`，本来就没有系统标题栏；
主界面则有自己的 `—` / `✕`，并提供批量操作：

| 按钮 | 效果 |
| --- | --- |
| 隐藏面板 / 显示面板 | `window::set_mode(id, Mode::Hidden / Windowed)`，不卸下、不丢状态（显示时顺带 `minimize(false)`）|
| 取下全部 | 关闭所有面板窗口，`mounted=false`，配置保留 |
| ✕（主界面） | `iced::exit()` 退出整个应用，所有面板一起关闭 |

### 面板层级

| 层级 | 实现 |
| --- | --- |
| 最上层（默认） | `window::Settings.level = Level::AlwaysOnTop` |
| 最下层 | `Level::AlwaysOnBottom`，沉到普通窗口之下，适合当桌面级挂件 |

切换时若面板已挂载，直接 `window::set_level(id, level)` 即时生效，无需重新挂载。

### 启动选项（主界面底部）

| 选项 | 行为 |
| --- | --- |
| 开机启动 | 写入 `~/.config/autostart/terrazzo-panel.desktop`（`Exec=<当前可执行文件绝对路径>`，含空格自动加引号）；再点一次删除该文件。文件是否存在就是开关状态 |
| 启动时最小化（静默） | 主界面打开后立刻 `window::minimize(main, true)`：只弹出面板，主界面留在任务栏 |

| 数据 | 位置 |
| --- | --- |
| 面板列表、每面板的插件分配、轮换、几何、透明度、层级、挂载状态 | `~/.config/terrazzo/panels.json` |
| 宿主偏好（开机启动 / 静默启动） | `~/.config/terrazzo/host.json` |
| 开机启动项 | `~/.config/autostart/terrazzo-panel.desktop` |
| 插件启用/禁用 | `~/.config/terrazzo/plugins.json` |
| 插件非敏感配置 | `~/.config/terrazzo/plugins/<plugin-id>.json`（0600） |
| 凭据 | OS keychain |

### 面板形态

- **没有默认面板**：首次启动只开主界面，所有面板都是用户添加的（面板 = 挂上去的插件）。
- **一个面板 = 一个桌面窗口**，可以同时挂载多个，随意平铺在桌面上。
- **类型决定呈现方式**（`panels::PanelKind`）：
  - `carousel`（轮播）：按 `rotation_secs` 在自己选中的插件之间轮换；
  - `stack`（堆叠）：把选中的插件纵向依次排列。
- **开闭原则**：新增一种面板类型 = 实现 `PanelKind` + 在 `Kinds::builtin()` 注册一行。
  渲染层、调度器、持久化都只跟 `dyn PanelKind` 打交道，不需要改动。
- 面板不勾选任何插件 = 展示**全部已启用**插件；被禁用的插件不会出现在任何面板里。
- 透明度是渲染层的 alpha（面板背景 `Color::from_rgba(..., opacity)`），不是窗口属性 ——
  iced 没有 set-opacity，透明窗口靠这一层实现。
- **尺寸 / 位置 / 透明度 / 层级**都随面板持久化，取下再挂载时按保存值重建窗口
  （`window::Event::Opened { position, size }` 与 `Moved` / `Resized` 都会回写 `panels.json`）。
  **Wayland 限制**：客户端拿不到自己的窗口坐标（winit 文档明确 “Moved: Not available in Wayland”），
  所以在 Wayland 会话里能恢复尺寸、透明度、层级，位置由合成器决定；X11 / Windows / macOS 全部可恢复。

## 安全模型

- **每次 `fetch` 一个新 `Store`**：内存、fuel、epoch 全部重新授予，实例用完即弃。
- **三重预算**：`StoreLimits`（`memory_mib`）、`set_fuel(fuel)`（指令数）、`set_epoch_deadline(timeout_ms/50ms)`；
  后台 `terrazzo-epoch` 线程每 50ms `increment_epoch()`。
- **trap 分类**：`Trap::OutOfFuel → fuel`、`Trap::Interrupt → timeout`、内存上限 → `memory`，
  其余归为 `trap`；失败进入 `Faulted` 并按 1s×2^n（上限 60s）退避重试。
- **凭据**：`secret-tool`（Linux）/ `security`（macOS）读写；没有 keychain 时退回**内存**存储并告警，
  绝不把密钥落盘。清单与设置 JSON 里只有"需要什么"，没有"是什么"。
- **HTTP**：`http-get` 只允许 `base_url` 的主机与 `allow_http_hosts` 列表，其余返回 `not-allowed`。

## 插件目录

```bash
TERRAZZO_PLUGIN_DIR=./plugins cargo run   # 否则读 $XDG_DATA_HOME/terrazzo/plugins
```

## 发版

**tag 即发版**：推送 tag 后 `.github/workflows/release.yml` 校验 → 测试 → 构建 →
创建 Release。Release notes 由 GitHub `releases/generate-notes` 自动汇总
**上一基线到当前 tag 之间的 PR 与 commits**。

CI 产物 —— **全部在 `ubuntu-latest` 上产出，没有 windows / macos runner**：

| 平台 | 怎么出来的 | target | 包 |
| --- | --- | --- | --- |
| Linux x86_64 | 原生编译 | `x86_64-unknown-linux-gnu` | `.tar.gz` |
| Windows x86_64 | `cargo xwin`（下载 MSVC CRT/SDK，`clang-cl` 链接） | `x86_64-pc-windows-msvc` | `.zip` |
| macOS | **不在 CI 产出**，见下节；本地 `cargo build` | `aarch64-apple-darwin` / `x86_64-apple-darwin` | 自己打 |

每个包旁边都有 `.sha256`。

### 构建拓扑

只有一个 `release.yml`，所有 job 都跑 `ubuntu-latest`：

```
validate ──► test ──► build-linux   ──► release（Linux 包 + notes）
                   ├─► build-windows ──► attach-windows（zip 补传）
                   └─► check-macos   （编译门禁，不出产物）
```

- `build-linux` 是唯一硬依赖：交叉编译踩坑时 Release 照发（Linux 包先到），
  Windows 包由 `attach-windows` 在成功后 `gh release upload --clobber` 补上，**互不阻塞**。
- 若 Windows 交叉编译不稳，退路是 `x86_64-pc-windows-gnu` + mingw-w64（同样在 Linux 上编）。

### 交叉编译工具怎么选

| 工具 | 机制 | 覆盖我们的目标？ |
| --- | --- | --- |
| **`cargo-xwin`**（当前用） | Linux 上拉 MSVC CRT/SDK，`clang-cl` 链接 | ✅ Windows `-msvc`，产物与 windows runner 一致 |
| `cargo-solo` | 宿主机 clang + `rust-lld` + 按 target 下载 libc/头文件（几 MB，SHA-256 固定），无 Zig 无 Docker | ✅ Linux gnu/musl、Windows **gnu**；macOS **只能编译不能链接**（见下） |
| `cross` | Docker 镜像，一 target 一镜像 | Windows `-gnu` 可以，`-msvc` 与 Apple target 都不支持；x86_64 之外靠模拟 |
| `cargo-zigbuild` | zig 当链接驱动，libc 用 zig 的 stub | Windows `-gnu` 可以，Apple target 缺 framework |
| 每 OS 一个 runner | 原生 | 什么都能出，但 macOS runner 配额紧张 |

要点：**这些工具解决的都是"libc / CRT 这类链接期依赖"，没有一个是解决"framework"的。**

### macOS 产物：两条开关，开哪条都行

macOS 与 Windows 的差别不在编译器，而在**链接期的 framework**。这是从本仓库真实依赖里抓出来的清单：

| 依赖 | 需要链接的 framework |
| --- | --- |
| `winit` | AppKit（经 `objc2-app-kit`）、CoreGraphics、CoreVideo、ApplicationServices |
| `wgpu-hal` | Metal、QuartzCore、Foundation、IOSurface |
| `objc2-metal` / `objc2-quartz-core` | Metal、QuartzCore、CoreGraphics |

这些 framework 的 `.tbd` 只存在于 Xcode 的 `MacOSX*.sdk`。`cargo-solo` 自述只带
Foundation / CoreFoundation / Security / SystemConfiguration / IOKit / OpenDirectory / CoreServices，
*"any other framework fail: set `SDKROOT` to Xcode's SDK, or build on a Mac"* —— 也就是
**AppKit / Metal / QuartzCore / CoreGraphics / CoreVideo 全在它的盲区**，所以 Linux 上只能
`cargo solo check`（编译门禁），产不出可执行文件。

因此 `release.yml` 里预置了两条 macOS 产包路径，**默认都 skip，开一条就出包**：

| 路径 | 开关 | 需要什么 | 产物 |
| --- | --- | --- | --- |
| **A. 自托管 Mac runner**（推荐） | 仓库变量 `MACOS_HOSTED=1` | 任意一台 Mac 注册成 self-hosted runner（`[self-hosted, macOS]`）。**不占 GitHub 的 macOS 配额** | `panel-host-<tag>-universal-apple-darwin.tar.gz`（`lipo` 合并 arm64 + x86_64） |
| **B. Linux + Apple SDK** | 仓库变量 `MACOS_CROSS=1` + secret `MACOS_SDK_URL` | 一个 `MacOSX*.sdk.tar.xz` 的可下载地址（osxcross 在 `ubuntu-latest` 上跑） | `…-aarch64-apple-darwin.tar.gz` 与 `…-x86_64-apple-darwin.tar.gz` |

两条都在 `attach-macos` 里汇合：任意一条成功 → `gh release upload --clobber` 补进同一个 Release；
都没开 → 两个 job `skipped`，Release 只发 Linux/Windows，**不会卡住、也不会报错**。

`check-macos`（`cargo solo check --target aarch64-apple-darwin`）始终在 ubuntu 上跑，
保证"macOS 上编译不过"的回归在 Linux CI 就被拦下，不依赖上面任何一个开关。

两条都没准备时，本地构建：

```bash
rustup target add aarch64-apple-darwin      # Apple Silicon
cargo build --release --bin panel-host --target aarch64-apple-darwin
# Intel 机器用 --target x86_64-apple-darwin
```

产物未签名/未公证，首次运行需右键 → 打开，或 `xattr -dr com.apple.quarantine <dir>`。

> 哪天拿到 macOS SDK（自己从 Xcode 里打 `MacOSX*.sdk.tar.xz`），用 `osxcross` 的 job 就能在
> `ubuntu-latest` 上出 per-arch 包 —— 缺的一直是那份 SDK，不是 runner，也不是工具。

本地复现 Windows 交叉编译：

```bash
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin          # 需要 clang / lld
cargo xwin build --release --bin panel-host --target x86_64-pc-windows-msvc
```

> `x11` / `wayland` 由 iced 的 `default` feature 启用，而 winit 把 `x11-dl` / `wayland-sys`
> 限定在 Linux-only 的 target 依赖表里 —— 所以同一套 feature 在 Windows/macOS 上也不会拉进 Linux 后端。
> （之前只有 Linux 产物，纯粹是因为 `build` job 只跑 `ubuntu-latest` 且硬编码了 triple。）

| 类型 | tag | 基线 |
| --- | --- | --- |
| 预览版 | `vX.Y.Z-preview.N` | 最近的任意 tag；打在 `main`；prerelease（`vX.Y.0-preview.N` 是最常见形态） |
| 正式版 | `vX.Y.0` | 上一个正式/补丁版（等于汇总整个预览期）；打在 `main` |
| 补丁版 | `vX.Y.Z`（Z≥1） | 上一个正式/补丁版；打在 `main` 或 `release/X.Y`；要求 `vX.Y.0` 已存在 |

```bash
./scripts/release-info.sh --tag v0.2.0-preview.3   # 本地预演：kind / baseline / range
git tag v0.2.0-preview.3 && git push origin v0.2.0-preview.3
```

### 预览版排序错觉（重要）

GitHub 的 Releases 列表按 **tag 名字典序**排，不按发布时间，所以 `v0.2.0-preview.10`
会排在 `v0.2.0-preview.9` 甚至 `preview.1` 下面 —— 看着像"没排对"。

**不要**用零填充（`preview.010`）去凑字典序：SemVer 规定数字标识符不得有前导零。
这种 tag 会被 `scripts/release-info.sh` 直接拒绝（CI 发版失败），也会被
`src/bin/tag-tool.rs`（`--update` / `upgrade` 的选版逻辑）解析跳过，反而让这个版本
对升级完全不可见。

列表顺序只是展示问题：**选版一律按语义化版本比较，与列表顺序无关**。
`tag-tool` 的 `latest_ignores_release_list_order` 测试按 GitHub 真实返回顺序钉住了这一点。

### 预览版清理

`.github/workflows/prune-previews.yml` 每天定时（也可手动）删除「对应正式版已发布」
且该正式版发布满 14 天的预览版 Release 与 tag：

- 手动触发默认 `dry_run=true`，只打印不删；
- `--retention-days` 可调，`0` 表示正式版一发就清理；
- 只处理 `vX.Y.Z-preview.N`，绝不碰正式版 `vX.Y.0` / 补丁版 `vX.Y.Z`。

```bash
./scripts/prune-previews.sh --dry-run --retention-days 14
./scripts/prune-previews.sh --apply   --retention-days 0
```

## 运行

```bash
cargo run            # Linux 需要 X11 或 Wayland 会话
RUST_LOG=panel_host=debug cargo run
```

## 设计约束

- **窗口所有权**：`iced::daemon` 默认不开窗口，且所有窗口关闭后进程仍存活。
  因此 `App::boot` 自己用 `window::open` 开主界面，再按 `panels.json` 的 `mounted` 逐个挂载面板；
  `window::close_requests()` 里**只有关闭主界面**才 `iced::exit()`，关面板窗口只是 `mounted=false`。
  面板永远是主界面打开的子窗口，不存在脱离主界面的面板。
- **透明**：窗口 `transparent: true` + `decorations: false`，同时应用级 `theme::Style`
  的 `background_color` 必须是 `Color::TRANSPARENT`，否则会得到一块不透明底板。
- **插件隔离**（已实现，见 `src/runtime.rs`）：每次调度新建 `Store`，用 `StoreLimits`、
  `set_fuel`、`set_epoch_deadline` 三重限制约束单次 `fetch`，绝不跨调用复用实例。

## 工具链

- `wasmtime` 的 `fuel` / `epoch` **不是 cargo feature**，而是 `Config::consume_fuel(true)`
  与 `Config::epoch_interruption(true)` 的运行时开关；`epoch-interruption` 这个 feature 名并不存在。
