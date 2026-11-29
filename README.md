# panel-host

Terrazzo Panel 的桌面宿主：Rust + **Iced 0.14** 的透明无边框面板窗口，内嵌
**Wasmtime 48** 组件模型沙箱运行插件。

契约来自 [`panel-spec`](https://github.com/terrazzo-works/panel-spec)（`terrazzo-works:plugin@1.0.0`），
本仓库不重复定义 `DisplayBlock`。

## 里程碑

| 里程碑 | 内容 | 状态 |
| --- | --- | --- |
| 2 | `iced::daemon` 启动透明 / 无边框 / 置顶空窗口 | ✅ |
| 3 | `renderer`（DisplayBlock → Iced 控件）、`runtime`（Wasmtime 沙箱）、`scheduler`（状态机） | ✅ |
| 4 | 插件配置：manifest `config` 表单 + OS keychain 凭据 + HTTP allowlist | ✅ |

## 模块

| 文件 | 职责 |
| --- | --- |
| `src/main.rs` | 应用状态、消息循环、每 100ms tick 驱动调度与结果回收 |
| `src/renderer.rs` | **唯一**允许调用 Iced 控件 API 的模块：`DisplayBlock` → 控件、设置表单、外壳 |
| `src/runtime.rs` | Wasmtime 沙箱：每次调用新建 Store、三重预算、host function 实现、trap 分类 |
| `src/scheduler.rs` | `Unloaded → Running → Idle → Faulted` 状态机与指数退避 |
| `src/manifest.rs` | `plugin.json` 解析/校验、插件发现 |
| `src/settings.rs` | 非敏感配置落盘（0600）、凭据走 OS keychain |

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

## 运行

```bash
cargo run            # Linux 需要 X11 或 Wayland 会话
RUST_LOG=panel_host=debug cargo run
```

## 设计约束

- **窗口所有权**：`iced::daemon` 默认不开窗口，且所有窗口关闭后进程仍存活。
  因此 `App::boot` 自己用 `window::open` 开窗，并把 `window::close_requests()` 映射到 `iced::exit()`。
- **透明**：窗口 `transparent: true` + `decorations: false`，同时应用级 `theme::Style`
  的 `background_color` 必须是 `Color::TRANSPARENT`，否则会得到一块不透明底板。
- **插件隔离**（下一里程碑）：每次调度新建 `Store`，用 `StoreLimits`、`set_fuel`、
  `set_epoch_deadline` 三重限制约束单次 `fetch`，绝不跨调用复用实例。

## 工具链

- `wasmtime` 的 `fuel` / `epoch` **不是 cargo feature**，而是 `Config::consume_fuel(true)`
  与 `Config::epoch_interruption(true)` 的运行时开关；`epoch-interruption` 这个 feature 名并不存在。
