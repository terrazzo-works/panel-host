# panel-host

Terrazzo Panel 的桌面宿主：Rust + **Iced 0.14** 的透明无边框面板窗口，内嵌
**Wasmtime 48** 组件模型沙箱运行插件。

契约来自 [`panel-spec`](https://github.com/terrazzo-works/panel-spec)（`terrazzo-works:plugin@2.0.0`），
本仓库不重复定义 Node。

## 能力

| 能力 | 说明 |
| --- | --- |
| 主界面 | 插件启用/禁用与配置；面板创建（选类型）、挂载、类型切换、层级、插件分配；开机启动与静默启动 |
| 面板 | 面板 = 挂到桌面上的插件；每个面板一个无边框、透明窗口，可设为最上层或最下层 |
| 沙箱运行时 | Wasmtime 48 组件模型；每次 `render` 新建 Store + 三重预算 |
| 调度 | `Unloaded → Running → Idle → Faulted` + 指数退避 |
| 插件配置 | manifest `config` 表单（独立窗口）+ OS keychain 凭据 + HTTP allowlist |
| 发版 | tag 即发版；Linux + Windows 在 ubuntu 交叉编译，macOS 在 macos-latest 出 universal；notes 自动汇总 |

## 模块

| 文件 | 职责 |
| --- | --- |
| `src/main.rs` | 应用状态、消息循环、每 100ms tick 驱动调度与结果回收 |
| `src/renderer.rs` | **唯一**允许调用 Iced 控件 API 的模块：Node → 控件、设置表单、外壳 |
| `src/runtime.rs` | Wasmtime 沙箱：每次调用新建 Store、三重预算、host function 实现、trap 分类 |
| `src/scheduler.rs` | `Unloaded → Running → Idle → Faulted` 状态机与指数退避 |
| `src/panels.rs` | 面板模型 + **类型注册表**（`PanelKind`：轮播 / 堆叠；新增类型只需实现 trait 并注册） |
| `src/prefs.rs` | 宿主偏好：开机启动项（freedesktop autostart）、静默启动 |
| `src/manifest.rs` | `plugin.json` 解析/校验、插件发现 |
| `src/install.rs` | 插件安装：目录 / 本地压缩包 / http(s) 链接 → 解包 → 校验后落地 |
| `src/tray.rs` | 右下角系统栏图标（`tray-icon`：Windows/macOS 原生，Linux 走 KSNI）+ 自绘图标 |
| `src/settings.rs` | 非敏感配置落盘（0600）、凭据走 OS keychain、插件开关持久化 |

## 术语

| 词 | 含义 |
| --- | --- |
| **主界面** | 主线程的窗口：插件、面板、设置三个 tab 都在这里；默认关掉就退出，可在设置里改成「收进右下角的系统栏图标」 |
| **面板** | 挂到桌面上的插件（一个面板 = 一个桌面窗口，承载一个或多个插件） |
| **挂载 / 取下** | 面板窗口的打开 / 关闭（配置保留） |

## UI 契约（渲染树）

插件只导出 `render: func() -> ui`，一次返回**一棵只有一个根节点的 UI 树**：

```wit
record layout { children: list<u32>, gap: u16, align: align }
record grid-layout { children: list<u32>, gap: u16, columns: u16 }
variant node {
    text(string), %list(list<string>), badge(badge-view), divider,
    row(layout), column(layout), grid(grid-layout),
}
record ui { root: u32, nodes: list<node> }
```

WIT 不支持递归类型，所以嵌套用**扁平 arena + 索引**表达：`ui.root` 指向根节点，
容器节点的 `children` 指向子节点索引。好处是任意嵌套深度只传一次 `list<node>`，
宿主可以线性遍历并施加边界：

| 边界 | 值 | 越界行为 |
| --- | --- | --- |
| `MAX_DEPTH` | 16 | 停在该层（超出的子树不渲染） |
| `MAX_CHILDREN` | 128 | 只渲染前 128 个子节点 |
| 空 `nodes` / 非法 `root` | — | 整棵树降级成一行「插件返回了无法渲染的界面」 |

组件类型只是**结构声明**，视觉决策（颜色、圆角、间距标度、字号）全部由宿主
`renderer.rs` 决定，因此插件升级不会破坏宿主外观。宿主再把多棵这样的树放进面板
做二次组合（一个面板可承载一个或多个插件）。

## 交互

宿主是**单进程、单事件循环**（`iced::daemon`）：主界面属于主线程，面板是同一进程里由主界面打开的
附加窗口。**主界面退出 = 进程退出 = 所有面板一起退出**；关掉某个面板只是把它取下（`mounted=false`），
程序继续跑。

1. **主界面**（**所有平台都无边框**，标题栏由自绘 header 兼任；默认关掉即退出，可在设置里改成「✕ 收进右下角」）：**插件 / 面板 / 设置三个 tab**。

   | tab | 能做什么 |
   | --- | --- |
   | **插件** | 启用/禁用、打开单个插件设置、**添加插件**（弹窗：链接 / 压缩包 / 目录 / **源** → 装到 `<数据目录>/terrazzo/plugins/<plugin-id>` 并重新扫描）、**卸载**（两段式：先点「卸载」，再点「确认删除」）、全部刷新 |
   | **源** | 插件源（软件源）的订阅管理：添加/删除/启停源、刷新全部、看每个源里有什么。**不在这里装东西** |
   | **面板** | **添加面板**（弹窗选类型）；已有面板可切换类型、选层级、勾选插件、挂载/取下、删除，以及隐藏/显示/取下全部 |
   | **设置** | 每项都是「标签 + `?` + 控件」，说明文字只在鼠标移到 `?` 上时出现；包含主题、开机启动、静默启动、关闭行为，以及配置目录、插件目录、版本与契约版本 |

   添加插件是**独立弹窗**，四种来源任选：**http(s) 链接**（下载 `zip` / `tar.gz`）、
   **本地压缩包**、**目录**、**已订阅的源**；前两种用系统文件选择器（rfd + XDG portal），
   「源」是从下拉里挑一个（已安装的会标注，但仍可重装）。
   压缩包解到临时目录后会先认根：`plugin.json` 在根目录或单层子目录（`repo-main/`）都能装。
   manifest 与 component 都在**写入前**校验，失败不会留下半装状态；临时目录随安装结束销毁。
2. **面板**（每个面板一个无边框、透明窗口）：**只有一个标题和插件自己渲染的内容**，
   没有任何按钮——除非插件自己画。所有操作都在主界面「面板」tab：
   `挂载 / 取下`、`编辑`、`删除`，以及类型、层级、透明度、插件分配（每项都是「标签 + `?` + 控件」）。
   **编辑模式**由主界面的 `编辑` 按钮开关：进入后标题栏变成拖动区、四条边与四个角出现透明缩放条，
   边框也会高亮；退出编辑后它就是个纯展示的挂件，既不能拖也不能改大小。
   面板卡片里的控件按语义选：**类型 = 下拉（`pick_list`）、层级 = 单选（`radio`）、
   插件分配 = 复选框（`checkbox`）、透明度/轮换间隔 = 滑块（`slider`）**，只有「挂载/编辑/删除/退出」
   这类一次性动作用按钮。
   添加面板同样是**独立弹窗**：类型列表来自 `PanelKind` 注册表。

### 弹窗与按钮的一致性

四个弹窗（添加插件 / 添加面板 / 添加源 / 插件设置）以前各写各的：有的带系统标题栏、有的没有；
确认按钮有的在左、有的在右；同一个「取消」在弹窗里是 12 号字带内边距，在列表里是 11 号字；
插件设置弹窗底部更是直接写着英文 `Save` / `Cancel`。现在这些都只在一个地方定义
（`renderer.rs` 顶部的「控件词汇表」）：

| 规则 | 做法 |
| --- | --- |
| 弹窗外壳 | 全部 `decorations: false`，统一走 `dialog_shell()`：自绘标题栏（整条是拖动区，右侧只有 `✕`）、共用 12px 圆角卡片，外加和主界面同一套 `resize_borders()` 缩放手柄 |
| 按钮顺序 | `dialog_footer()`：**取消/关闭在左，主操作在右**，整条贴右边缘 |
| 主次权重 | 每个界面只有一个 `Primary`（添加 / 安装 / 添加源 / 保存）；其余是 `Plain`（`button::secondary`），不再是每个按钮都长得像主按钮 |
| 危险操作 | `Danger` 只把**文字**染红（卸载 / 删除 / 退出应用），不整块染红 —— 列表里每行都有删除按钮，满屏红块反而看不出危险 |
| 尺寸 | 动作按钮 12 号字 / 内边距 `[5, 14]`；卡片内小按钮 11 号字 / `[3, 10]`；窗口控制符号 13 号字 / 内边距 `4` |
| 语言 | 界面文案一律中文，不再混 `Save` / `Cancel` / `no plugin selected` |
| 位置 | 按钮条贴窗口底部（中间留弹性空白），不跟着表单内容上下浮 |

**面板不提供关闭/最小化**：它是主界面打开的附属窗口，挂载与取下都由主界面负责（“面板是挂上去的
插件”），面板上只保留与其内容相关的操作。面板窗口 `decorations: false`，本来就没有系统标题栏；
主界面则有自己的 `—` / `✕`，并提供批量操作：

| 按钮 | 效果 |
| --- | --- |
| 隐藏面板 / 显示面板 | `window::set_mode(id, Mode::Hidden / Windowed)`，不卸下、不丢状态（显示时顺带 `minimize(false)`）|
| 取下全部 | 关闭所有面板窗口，`mounted=false`，配置保留 |
| ✕（主界面内）/ `Alt+F4` | **都跟着设置走**：关闭偏好关 → `iced::exit()` 退出整个应用；偏好开 → `window::set_mode(main, Mode::Hidden)` 收进右下角托盘，点图标回到主界面 |
| 退出应用（设置 tab） | 永远 `iced::exit()`：偏好开着时，这是明确的退出入口 |

### 面板层级

| 层级 | 实现 |
| --- | --- |
| 最上层（默认） | `window::Settings.level = Level::AlwaysOnTop` |
| 最下层 | `Level::AlwaysOnBottom`，沉到普通窗口之下，适合当桌面级挂件 |

切换时若面板已挂载，直接 `window::set_level(id, level)` 即时生效，无需重新挂载。

### 设置（设置 tab）

| 选项 | 行为 |
| --- | --- |
| 外观 | **单选组**（白天 / 夜晚 / 跟随系统）。前两个直接给 iced 指定 `Theme::Light` / `Theme::Dark`；「跟随系统」返回 `None`，由 iced 按桌面深色模式自行解析。**主界面和所有面板同一个主题** |
| 开机启动 | **开关**（`toggler`）：打开写入 `~/.config/autostart/terrazzo-panel.desktop`（`Exec=<当前可执行文件绝对路径>`，含空格自动加引号），关掉删除该文件。文件是否存在就是开关状态 |
| 静默启动 | **开关**：主界面打开后立刻 `window::minimize(main, true)`，只弹出面板 |
| ✕ 收进右下角 | **开关**：打开后应用内的 ✕ 与 `Alt+F4` 都改为 `window::set_mode(main, Mode::Hidden)`：主界面从任务栏消失，右下角出现托盘图标（`tray-icon`，Linux 走 KSNI，不需要 GTK），点一下回到主界面；面板继续挂着，进程不退。托盘创建失败时退回最小化到任务栏，免得窗口找不回来。真正退出用同一行的「退出应用」。**Wayland 例外**：winit 在那里 `set_visible` 是空实现（源码注释就是 `Not possible on Wayland`），`Mode::Hidden` 会静默失败——日志说已收进托盘、窗口却还在。所以在 Wayland 下改成**关闭**主窗口（进程和面板都留着），从托盘回来时按上次的尺寸重新开一个 |
| 退出应用 | 无条件 `iced::exit()`：偏好开启时唯一的明确退出入口 |

#### 关于 / 更新

设置 tab 底部两张卡片：

- **关于**：版本（`version::current()`）、平台、发布产物名、仓库与协议、日志路径。
- **更新**：通道（稳定版 / 预览版）、检查更新 / 立即更新，以及一行状态（已是最新 / 有新版 / 下载中 / 结果）。

**两个通道**：本项目同时发 `vX.Y.Z`（稳定 / 补丁）和 `vX.Y.Z-preview.N`（预览）。

| 通道 | 取哪个 release | 说明 |
| --- | --- | --- |
| 稳定版 | 只认 `!is_prerelease()` | 预览版被当成不存在 |
| 预览版（默认） | 两者都算，按 SemVer 取最大 | 至今只发过预览版，稳定通道会一直显示「已是最新」 |

通道存在 `host.json` 的 `update_channel` 字段里，切换后旧的检查结论会作废（状态回到「还没检查过」）。

GitHub API 匿名只有 **60 次/小时**，超了返回 403。错误信息会直接说明是限流而不是"没网"；想提高
额度可以给进程设置 `TERRAZZO_UPDATE_TOKEN`（或 `GITHUB_TOKEN`），请求会带上 Bearer。

版本号是**编译期注入**的：发布流水线把 tag 名通过 `PANEL_HOST_VERSION` 传给
`cargo build`，`version::current()` 优先读它，本地构建才退回 `CARGO_PKG_VERSION`。
否则所有构建都是 `0.0.1`，连"自己是 preview.12"都说不清，检查更新就永远对不上。

检查读的是 GitHub Releases **列表**接口而不是 `/releases/latest`：后者只给最新正式
版，用它就永远拿不到预览版（而本项目主要靠预览版发版）。列表拉回来后按通道过滤，
再用 `Tag` 的 SemVer 规则取最大（与 `tag-tool` 共用 `src/version.rs`），预发布只在
同 core 版本内比较。

更新流程：按本平台 target 找产物（`panel-host-*-<target>.tar.gz|zip`）→ 连同
`.sha256` 一起下载 → 校验 → 解包 → 找到 `panel-host[.exe]` → 替换当前可执行文件。

替换策略（`update::swap_binary`）：

| 平台 | 做法 | 为什么 |
| --- | --- | --- |
| Unix | 先写 `<exe>.new`，再 `rename` 到原位 | `rename` 是原子的，正在运行的进程继续用旧 inode，下次启动就是新版 |
| Windows | 旧 exe 改名成 `<exe>.old` → 新的放到原名 | 运行中的 exe 不能覆盖，但可以改名；`.old` 在下一次启动时删掉 |

失败会回滚（Windows 上把 `.old` 改回去），不会留下半新半旧的可执行文件。
更新完成后状态栏提示「重启后生效」——本进程不会自己 `exec`。

#### 窗口 chrome 与关闭请求（踩过的坑）

「用系统标题栏、但把样式改成和应用一致」在各平台能做到的程度完全不同：

| 平台 | 标题栏由谁画 | 应用能改什么 |
| --- | --- | --- |
| Windows 10 | DWM | 只能切深/浅（`DWMWA_USE_IMMERSIVE_DARK_MODE`）；字体、按钮样式不能改 |
| Windows 11 | DWM | 深浅 + 标题栏色 / 文字色 / 边框色（`DWMWA_CAPTION_COLOR` 等）；按钮布局仍不能改 |
| macOS | AppKit | 颜色**不能改**；可以把标题栏设成透明、内容延伸到标题栏下，让红绿灯浮在自绘 header 上 |
| Linux X11 | 窗口管理器 | 完全由 WM 主题决定，应用无权修改 |
| Linux Wayland | 客户端自己画（winit 用 `sctk-adwaita`） | 样式写死在库里，只有「画」或「不画」两个选项 |

再加上 iced 0.14 不向应用暴露 `HWND` / `NSWindow`，调上面那些属性得先按标题找窗口句柄，
属于易碎的黑魔法。所以结论是：**三平台一致的标题栏只能自绘** —— 主界面
`decorations: false`，系统装饰全关，header 自己顶班。丢掉的和补回来的：

| 系统能力 | 现在的做法 |
| --- | --- |
| 标题栏拖动 | header 整体是拖动区（`window::drag`；Windows 走增量 `window::move_to`） |
| 双击标题栏最大化 | header 双击 / `▢` 按钮 → `window::is_maximized` + `window::maximize` |
| `— / ▢ / ✕` | header 自绘；✕ 永远 `iced::exit()` |
| 边框缩放 | `resize_borders()` 沿四边四角铺透明 `mouse_area` 条，主界面、弹窗与面板共用 |
| Aero Snap、`Alt+Space` 系统菜单 | **未实现**：要接 `WM_NCCALCSIZE` / `WM_SYSCOMMAND`，winit 没有钩子 |

实现细节：

- **Windows 上拖动是自己算的，而且读的是真实指针位置**：`window::drag` 走「把这次按下当成点在
  标题栏上」的系统移动循环（winit 在 Windows 上 post `WM_NCLBUTTONDOWN/HTCAPTION`），无边框窗口
  上并不可靠。按下时 `window::position` 取窗口位置，之后按 ~120Hz 采样 `GetCursorPos`，按增量
  `window::move_to`；拖边/角时同理用 `window::size` + `window::resize`。**不能用 iced 的
  `CursorMoved`**：那是窗口内坐标，窗口自己一动它就变，反馈回去会让窗口和鼠标互相追着抖（这就是
  Windows 上「抽搐」的原因）。`GetCursorPos` 是物理像素，除以 `window::scale_factor` 换成逻辑像素。
  Linux/macOS 仍交给合成器（`window::drag` / `window::drag_resize`），采样只在手势进行时挂上。
- **`exit_on_close_request` 必须显式关掉**：它默认是 `true`，此时 iced 收到 `WM_CLOSE` 就
  **自己把窗口关掉了**，应用再调 `window::minimize` 也来不及 —— 表现就是「窗口和任务栏图标都
  没了，但进程还在任务管理器里」。主界面、面板窗口、弹窗都设为 `false`，关闭动作完全由应用决定
  （收进托盘 / 退出 / 取下面板）。

#### 插件安装的依赖选择

| 依赖 | 用途 | 为什么不换 |
| --- | --- | --- |
| `rfd`（`xdg-portal` + `async-std`） | 系统文件 / 目录选择器 | 走 XDG portal 而不是 GTK3，交叉编译不用装 gtk 开发包；**不用 tokio** —— 那会经 ashpd 打开 `zbus/tokio`，而 ksni（托盘）在自己的线程里没有 reactor，会 panic |
| `ureq`（`rustls`，aarch64 Windows 用系统 TLS） | 插件下载 + 宿主 `http-get` | 纯阻塞 API，跑在 `spawn_blocking` 上，不碰 iced 的事件循环；**不再 shell 出去调 `curl`** —— 那是 Windows 上每次刷新都会闪一个命令行窗口的原因；aarch64 Windows 的 ring 汇编在 cargo-xwin 下编不过，该目标改用 SChannel |
| `tray-icon`（`ksni`） | 右下角的托盘图标 | `ksni` 是纯 Rust 的 StatusNotifierItem，Linux 上不需要 GTK；依赖 zbus 的 async-io 执行器 |
| `zip` + `tar` + `flate2` | 解包 `.zip` / `.tar.gz` / `.tar` | 纯 Rust，无系统库 |
| `walk` 目录 | 认根：根目录或单层子目录有 `plugin.json` | 覆盖 GitHub 打的 `repo-main/` 包 |

下载限 64 MiB，`zip` 条目用 `enclosed_name()` 过滤绝对路径与 `..`，`tar` 侧靠 `tar` crate 的默认防护。

#### 插件源（软件源）

「源」tab 订阅一份**索引**，像软件源一样列出可以安装的插件。索引是 YAML 或 JSON
（同一套结构体，先试 JSON 再按 YAML），宿主只读不改：

```yaml
schema: 1                    # 索引格式版本；比宿主新就拒绝，避免按老规则误读
name: Terrazzo 示例源         # 展示用
plugins:
  - id: works.terrazzo.github-status      # 必须，和 plugin.json 的 id 一致（判断"已安装"）
    name: GitHub Status                   # 可选，展示用
    version: 0.0.1
    api_version: "2.0"
    description: Shows the live GitHub status summary…
    download: https://…/github-status-v0.0.1-preview.2.tar.gz   # 必须，http(s) 压缩包
    sha256: 97cd8a9f…                     # 可选，有就先校验再安装
```

- 缺 `id`、或 `download` 不是 `http(s)` 的条目会被跳过并记一条 warn，**不会**让整
  份索引解析失败；`schema` 比宿主新则直接报错。
- 订阅列表 + **上次拉到的内容**一起写在 `sources.json`（config 目录），所以断网时
  列表照样在，只是刷不动。
- 订阅源只是**把清单拉下来**，不会安装任何东西 —— 装的时候去「插件 → 添加插件」，
  把来源切到「源」，从下拉里挑一个。这样"有哪些源"和"装什么"是两回事，和包管理器
  一样。
- 安装 = 下载压缩包 →（可选）校验 sha256 → 解包 → 走和手工安装完全相同的
  `manifest::install_dir` 校验。索引不是可信来源，所以这里没有任何"因为是源就跳过
  校验"的分支。
- 官方示例源（`panel-examples` 仓库）：
  `https://raw.githubusercontent.com/terrazzo-works/panel-examples/main/index.yaml`，
  由该仓库的 `scripts/index.sh <tag>` 从各 `plugin.json` + Release 资产生成。

#### 主题是怎么接的（自绘 chrome 的坑）

iced 只会给自己的控件（按钮、输入框、滑块）套主题样式，而本项目大量元素是自绘的：卡片背景、面板窗口底色、
次级文字、分隔线、状态徽章。所以 `renderer::ink(&Theme)` 提供一套调色板（`card / panel / border / text /
muted / danger`），**所有**颜色都从它取，浅色与深色各一套；窗口级默认文字色也由 `Theme` 推出。
这样一次设置就能同时影响主界面、设置弹窗和面板，且不会出现「浅色控件浮在深色卡上」的割裂感。
颜色语义统一走文字控件的 `style` 闭包（`muted_text` / `danger_text` / 徽章的 `status_color(theme, ..)`），
而不是在构建控件时写死 `Color`。

| 数据 | 位置 |
| --- | --- |
| 面板列表、每面板的插件分配、轮换、几何、透明度、层级、挂载状态 | `~/.config/terrazzo/panels.json` |
| 宿主偏好（外观 / 开机启动 / 静默启动 / 关闭行为） | `~/.config/terrazzo/host.json` |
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
- 面板**只显示自己选中的插件**：新建的面板是空的（不会把已有插件全塞进去），在主界面
  的卡片里勾选。`panels.json` 的 `version` 记录 schema：v0（没有该字段）里「空选择」
  等于「全部已启用插件」，宿主启动时按旧语义展开一次再写回 v1，所以升级不会让老面板
  突然变空；之后用户主动清空选择就真的什么都不显示。
- **标题可改、可隐藏**：卡片里的名字是输入框，直接改；「显示标题」关掉后，面板窗口上
  只剩插件渲染的内容（顶部标题行与底部状态行都属于宿主 chrome）。编辑模式例外 ——
  标题行是拖动抓手，隐藏了就没法移动面板。
- 透明度是渲染层的 alpha（面板背景 `Color::from_rgba(..., opacity)`），不是窗口属性 ——
  iced 没有 set-opacity，透明窗口靠这一层实现。
- **尺寸 / 位置 / 透明度 / 层级**都随面板持久化，取下再挂载时按保存值重建窗口
  （`window::Event::Opened { position, size }` 与 `Moved` / `Resized` 都会回写 `panels.json`）。
  **Wayland 限制**：客户端拿不到自己的窗口坐标（winit 文档明确 “Moved: Not available in Wayland”），
  所以在 Wayland 会话里能恢复尺寸、透明度、层级，位置由合成器决定；X11 / Windows / macOS 全部可恢复。
- **新建面板直接进编辑模式**：刚加出来的面板就是要摆的，所以创建后立刻可拖标题栏、
  拉边框；退出编辑还是走主界面的「完成编辑」。
- **不进任务栏、不进 Alt+Tab**（`desktop::off_taskbar`）：面板是桌面家具，不是应用窗口。
  - Windows：`WS_EX_TOOLWINDOW`（同时清掉 `WS_EX_APPWINDOW`）；
  - X11：`_NET_WM_WINDOW_TYPE_UTILITY` + `_NET_WM_STATE_SKIP_TASKBAR/SKIP_PAGER`
    （用 `x11rb` 直接发请求，不依赖 libX11）；
  - macOS：⌘Tab 列的是应用而不是窗口，无需处理；
  - **Wayland 做不到**：`xdg_toplevel` 没有 skip-taskbar 之类的请求，winit 的
    Wayland 后端里 `set_window_level` 干脆是个空函数（所以「最上层/最下层」在
    Wayland 上也不生效）。要让面板做成真正的桌面图层只能用 wlr-layer-shell，
    那是自带一套 surface 的实现，winit 不支持。

    Wayland 会话里有两条出路：
    1. **跑在 X11 上**（XWayland 一般都有）：`TERRAZZO_X11=1 panel-host`
       （等价 `TERRAZZO_BACKEND=x11`）。宿主会在创建 event loop 之前摘掉
       `WAYLAND_DISPLAY`，上面那套 X11 提示随即生效，「最上层/最下层」也跟着恢复。
    2. **给面板写一条合成器窗口规则**：面板窗口的 application_id 是
       `works.terrazzo.panel`（与主界面分开）。KWin 里加一条规则，匹配
       「Window class = works.terrazzo.panel」，勾上 *Skip taskbar* 与
       *Skip switcher* 即可；主界面不受影响。
- **收进右下角之后**：托盘图标右键有菜单 —— 显示主界面 / 显示所有面板 / 隐藏所有面板 /
  退出；左键仍然是“回到主界面”。

## 安全模型

- **每次 `render` 一个新 `Store`**：内存、fuel、epoch 全部重新授予，实例用完即弃。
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

**目录名不必等于插件 id**：宿主按 `plugin.json` 里的 `id` 认插件，所以手工安装
（把示例解压后直接拷进 `plugins/github-status/`）和宿主自己装的
（`plugins/<id>/`）都能被发现。卸载时也一样：先看 `plugins/<id>`，找不到就扫一遍
子目录里的 `plugin.json` 找 id 对得上的那个 —— 以前只按 id 拼路径，于是手工装的
插件点「卸载」会报 `plugin ... is not installed`（目录明明在）。

如果某个插件目录是**软链接**（开发时把 `plugins/foo` 指到源码目录），卸载只删链接
本身，不会顺着链接把目标目录清空。

## 发版

**tag 即发版**：推送 tag 后 `.github/workflows/release.yml` 校验 → 测试 → 构建 →
创建 Release。Release notes 由 GitHub `releases/generate-notes` 自动汇总
**上一基线到当前 tag 之间的 PR 与 commits**。

CI 产物 —— Linux / Windows 在 `ubuntu-latest` 交叉编译，macOS 在 `macos-latest` 真机构建：

| 平台 | x86_64 | arm64 (aarch64) | 怎么出来的 |
| --- | --- | --- | --- |
| Linux | `.tar.gz` | `.tar.gz` | x86_64 原生；aarch64 用 `gcc-aarch64-linux-gnu` 交叉链接（ubuntu） |
| Windows | `.zip` | `.zip` | `cargo xwin` 交叉（MSVC CRT/SDK + `clang-cl`，ubuntu） |
| macOS | `.tar.gz`（universal） | 同一个包 | `macos-latest` 真机构建 + `lipo` 合并 arm64/x86_64 |

每个包旁边都有 `.sha256`。macOS 的 universal 包同时支持 Apple Silicon 与 Intel。

### 构建拓扑

`release.yml`（tag 驱动）：

```
validate ──► test ──► build-linux   ──► release（Linux 包 + notes）
                   ├─► build-windows ─┐
                   └─► build-macos   ─┴─► attach（zip / universal 补传）
```

`build.yml`（手动 / push main）：同一个 checks，再编三个平台，产物只进 workflow artifact。

- `build-linux` 是 release 的唯一硬依赖：其余平台踩坑时 Release 照发，它们的包由
  `attach` 在成功后 `gh release upload --clobber` 补上，**互不阻塞**。
- 若 Windows 交叉编译不稳，退路是 `x86_64-pc-windows-gnu` + mingw-w64（同样在 Linux 上编）。

### 交叉编译工具怎么选

| 工具 | 机制 | 覆盖我们的目标？ |
| --- | --- | --- |
| **`cargo-xwin`**（当前用） | Linux 上拉 MSVC CRT/SDK，`clang-cl` 链接 | ✅ Windows `-msvc`，产物与 windows runner 一致 |
| `cargo-solo` | 宿主机 clang + `rust-lld` + 按 target 下载 libc/头文件（几 MB，SHA-256 固定），无 Zig 无 Docker | ✅ Linux gnu/musl、Windows **gnu**；macOS **只能编译不能链接**（见下） |
| `cross` | Docker 镜像，一 target 一镜像 | Windows `-gnu` 可以，`-msvc` 与 Apple target 都不支持；x86_64 之外靠模拟 |
| `cargo-zigbuild` | zig 当链接驱动，libc 用 zig 的 stub | Windows `-gnu` 可以，Apple target 缺 framework |
| 每 OS 一个 runner | 原生 | 什么都能出；本仓 macOS 用 `macos-latest`（可排到，见下） |

要点：**这些工具解决的都是"libc / CRT 这类链接期依赖"，没有一个是解决"framework"的。**

### macOS：真机构建，已恢复

先记录一个关键事实：**这个仓库能排到 `macos-latest`**（实测 Darwin 25.6 / `arm64` / Xcode 26.6）。
早先报的 `configuration 'macos-14-arm64-us-default' is not supported` 是那个具体 label 的问题，
不是"没有 macOS runner"。所以 macOS 产物现在是真构建出来的：

```
build-macos · macos-latest
  ├─ cargo build --target aarch64-apple-darwin
  ├─ cargo build --target x86_64-apple-darwin
  ├─ lipo -create  → universal（arm64 + x86_64）
  └─ panel-host-<tag>-universal-apple-darwin.tar.gz + .sha256
```

它**不在 `release` 的 `needs` 里**：macOS 排队久或偶发失败都不会卡住 Linux/Windows 的发布，
产物由 `attach` 在成功后 `gh release upload --clobber` 补进同一个 Release
（Windows 与 macOS 走同一个补传 job，谁先完成都行）。

为什么必须在 macOS 上编，而不能在 Linux 交叉：链接期要 AppKit / Metal / QuartzCore /
CoreGraphics / CoreVideo / IOSurface，这些 `.tbd` 只在 Xcode 的 SDK 里
（`cargo-solo` / `cross` / `zigbuild` 都只补 libc/CRT，文档里明说"其他 framework 一律失败"）。
早先用 `cargo solo check` 做的"ubuntu 上的 macOS 编译门禁"已删掉：既然 `macos-latest`
排得到，真机构建的信号比它更准，留着只是多一个 job。

产物未签名/未公证，首次运行需右键 → 打开，或 `xattr -dr com.apple.quarantine <dir>`。

本地构建：

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --bin panel-host --target aarch64-apple-darwin
cargo build --release --bin panel-host --target x86_64-apple-darwin
lipo -create -output panel-host \
  target/aarch64-apple-darwin/release/panel-host \
  target/x86_64-apple-darwin/release/panel-host
```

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

### 日志

日志同时写三处，三者是同一份内容（同一个 `tracing` layer 分发，不重复格式化）：

| 去处 | 说明 |
| --- | --- |
| stderr | 和以前一样；`RUST_LOG` 控制级别 |
| 文件 | `$XDG_STATE_HOME/terrazzo/logs/panel-host.log`（退到 `~/.local/state/...`），每行 flush，超过 4 MB 在启动时翻成 `.log.1` |
| 主界面「日志」tab | 最近 500 行，monospace，tab 打开时随 tick 自动刷新 |

为什么需要文件：Windows 的 release 构建是 GUI 子系统（没有控制台），面板收进托盘之后
也没有终端可看 —— 事后排查只剩文件这一条路。

`logging.rs` 没有用 `tracing-appender`：它要额外起一个后台线程和 channel，而这里一次
运行也就几百行。一个自己实现的 `Layer` 直接写文件、顺手把同一行放进环形缓冲，界面和
文件天然一致。

## 设计约束

- **窗口所有权**：`iced::daemon` 默认不开窗口，且所有窗口关闭后进程仍存活。
  因此 `App::boot` 自己用 `window::open` 开主界面，再按 `panels.json` 的 `mounted` 逐个挂载面板；
  `window::close_requests()` 里**只有关闭主界面**才 `iced::exit()`，关面板窗口只是 `mounted=false`。
  面板永远是主界面打开的子窗口，不存在脱离主界面的面板。
- **透明**：窗口 `transparent: true` + `decorations: false`，同时应用级 `theme::Style`
  的 `background_color` 必须是 `Color::TRANSPARENT`，否则会得到一块不透明底板。
- **面板没有投影**：`container::Style::shadow` 画的是与窗口同尺寸的矩形偏移阴影，
  圆角（14px）比模糊半径小，四个角会露出方形的阴影块 —— 面板背景不加 `shadow`，
  也不给面板加任何宿主控件（标题行只用来拖动）。
- **只有一套控件语言**：所有窗口（主界面 + 四个弹窗 + 面板）都是 `decorations: false`，
  按钮尺寸、权重、顺序、对齐只在 `renderer.rs` 的「控件词汇表」里定义一次
  （`action` / `small_action` / `dialog_footer` / `dialog_shell` / `window_control`）。
  不要在界面代码里再手写 `button(text(..).size(..)).padding(..)`，那正是以前
  「确认一会儿在左一会儿在右、弹窗一半带系统标题栏」的来源。
- **插件隔离**（已实现，见 `src/runtime.rs`）：每次调度新建 `Store`，用 `StoreLimits`、
  `set_fuel`、`set_epoch_deadline` 三重限制约束单次 `render`，绝不跨调用复用实例。

## 工具链

- `wasmtime` 的 `fuel` / `epoch` **不是 cargo feature**，而是 `Config::consume_fuel(true)`
  与 `Config::epoch_interruption(true)` 的运行时开关；`epoch-interruption` 这个 feature 名并不存在。
