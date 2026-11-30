//! Terrazzo Panel — host entry point: transparent panel shell + plugin runtime.
//!
//! The app owns three things: the [`Scheduler`] (when to run which plugin), the
//! [`Runtime`] (how to run it safely) and the settings state. Widget construction
//! lives exclusively in [`renderer`].

// Windows: release 构建走 GUI 子系统，双击不会先弹一个黑色控制台窗口。
// 只在 release 生效 —— `cargo run` 时仍保留控制台，日志看得见。
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod desktop;
mod install;
mod logging;
mod manifest;
mod panels;
mod pointer;
mod prefs;
mod renderer;
mod runtime;
mod scheduler;
mod settings;
mod sources;
mod tray;
mod update;
mod version;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::window::{self, Direction, Level, Mode, Position};
use iced::{exit, mouse, Color, Point, Size, Subscription, Task, Theme};
use tracing::{info, warn};

use crate::manifest::LoadedPlugin;
use crate::panels::{PanelLayer, PanelSpec, PanelsConfig};
use crate::runtime::{PluginFault, Runtime, Ui};
use crate::scheduler::Scheduler;
use crate::settings::{CredentialProvider, CredentialStore};

const TICK: Duration = Duration::from_millis(100);

/// Pointer sampling cadence while a window is being moved or resized by hand.
const POINTER_SAMPLE: Duration = Duration::from_millis(8);

/// Minimum inner size of the main window; the manual resize clamps to it.
const MAIN_MIN_SIZE: Size = Size {
    width: 680.0,
    height: 440.0,
};

/// Inner size the main window opens with.
const MAIN_DEFAULT_SIZE: Size = Size {
    width: 960.0,
    height: 700.0,
};

/// Minimum inner size of a panel window.
const PANEL_MIN_SIZE: Size = Size {
    width: 200.0,
    height: 140.0,
};

/// Minimum inner size of every dialog window (添加插件 / 添加面板 / 添加源 /
/// 插件设置).
///
/// 四个弹窗以前各写各的下限，窗口缩到一半就露馅。既然它们现在共用同一个外壳，
/// 下限也只有一个。
const DIALOG_MIN_SIZE: Size = Size {
    width: 380.0,
    height: 280.0,
};

/// 面板窗口的 application_id（Wayland 的 app_id / X11 的 WM_CLASS）。
///
/// 和主界面分开，是为了让合成器的窗口规则能只针对面板 —— Wayland 下这是把面板
/// 从任务栏与 Alt+Tab 里摘掉的唯一办法（协议没有 skip-taskbar 请求）。
const PANEL_APPLICATION_ID: &str = "works.terrazzo.panel";

fn main() -> iced::Result {
    // 日志同时进 stderr、/ 文件（$XDG_STATE_HOME/terrazzo/logs）和主界面
    // 「日志」tab 的环形缓冲。Windows 的 release 构建没有控制台，文件是唯一的
    // 事后现场。
    logging::init();
    // 上一次自我更新留在旁边的旧二进制，现在可以删了（Windows 专用，其它平台是空操作）。
    update::cleanup_previous();

    // 必须在 event loop 创建之前：winit 是按环境变量选后端的，事后没法改。
    desktop::select_backend();

    iced::daemon(App::boot, App::update, view)
        .title("Terrazzo Panel")
        // `None` means "whatever the desktop prefers", which is how 跟随系统
        // works without us polling the OS ourselves.
        .theme(|app: &App, _window: window::Id| app.iced_theme())
        .style(|_app: &App, theme: &Theme| iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: renderer::ink(theme).text,
        })
        .subscription(App::subscription)
        .antialiasing(true)
        .run()
}

/// A named function (instead of a closure) so the `for<'a>` bound of
/// `iced::daemon::ViewFn` is satisfied.
fn view<'a>(app: &'a App, window: window::Id) -> iced::Element<'a, Message> {
    renderer::view(app, window)
}

/// Result produced by a worker thread.
struct JobResult {
    index: usize,
    outcome: Result<Ui, PluginFault>,
}

pub struct App {
    pub scheduler: Scheduler,
    /// Plugin targeted by the settings popup.
    pub selected: usize,
    /// Editable copy of the selected plugin's config + credential fields.
    pub draft: BTreeMap<String, String>,
    /// 主界面: the main window (plugins, panels, mounting). Closing it quits.
    pub main_window: Option<window::Id>,
    /// The per-plugin settings popup.
    pub settings: Option<window::Id>,
    /// Panel id -> its mounted desktop window.
    pub mounted: Vec<(String, window::Id)>,
    /// 面板: the plugins hung on the desktop, each with its own window.
    pub panels: PanelsConfig,
    /// Registered panel kinds. Extending the host with a new panel type means
    /// implementing `panels::PanelKind` and registering it here — nothing else.
    pub kinds: panels::Kinds,
    /// Which tab of the main window is active.
    pub tab: Tab,
    /// 添加插件 dialog: its own window, so the plugin list stays readable.
    pub install_dialog: Option<window::Id>,
    /// What the install dialog is pointed at, and the text behind it.
    pub install_kind: InstallKind,
    pub install_input: String,
    pub installing: bool,
    pub install_error: Option<String>,
    /// 添加面板 dialog: picking a kind is a decision, not a list entry.
    pub panel_dialog: Option<window::Id>,
    /// Panels in edit mode (movable and resizable). Toggled from the main window
    /// only: a panel on the desktop carries no controls of its own.
    pub editing: Vec<window::Id>,
    /// Plugin index awaiting a second click before it is deleted from disk.
    pub uninstalling: Option<usize>,
    /// Rotation cursor per panel.
    pub cursors: Vec<usize>,
    /// 日志 tab 的尾巴：只拷贝最近几百行，靠 `logs_seen` 避免每帧重拷。
    pub logs: Vec<String>,
    logs_seen: u64,
    /// 设置 tab 里「检查更新 / 更新」的状态。
    pub update: UpdateState,
    /// 插件源：订阅列表 + 上次拉到的索引。
    pub sources: sources::Sources,
    /// 添加源 dialog（和添加插件一样单独开窗，输入框需要空间）。
    pub source_dialog: Option<window::Id>,
    pub source_input: String,
    /// 刷新/安装的结果文字（成功和失败都写这里）。
    pub source_status: Option<String>,
    pub source_busy: bool,
    /// 安装对话框里「从源安装」当前选中的条目。
    pub source_pick: Option<SourcePick>,
    /// Inner size of the main window, so closing and reopening it (Wayland has
    /// no hide) does not reset it to the default.
    main_size: Size,
    next_rotation: Instant,
    configs: BTreeMap<String, BTreeMap<String, String>>,
    runtime: Arc<Runtime>,
    credentials: Arc<dyn CredentialStore>,
    inbox: Arc<Mutex<Vec<JobResult>>>,
    /// Host-level preferences: autostart, silent start and close behaviour.
    pub prefs: prefs::HostPrefs,
    /// 右下角的系统栏图标，只在于关闭行为需要它时存在。
    tray: Option<tray::Tray>,
    /// A window move in flight, tracked by hand on platforms whose native move
    /// loop ignores decoration-less windows.
    drag: Option<WindowDrag>,
    /// A window resize in flight, for the same reason.
    resize: Option<WindowResize>,
}

/// Where the install dialog gets a plugin from: the three things a user can
/// actually have in hand — a link, a folder, or an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Url,
    Directory,
    Archive,
    /// 从订阅的插件源里挑一个装。
    Source,
}

impl InstallKind {
    pub const ALL: [Self; 4] = [Self::Url, Self::Directory, Self::Archive, Self::Source];

    pub fn label(self) -> &'static str {
        match self {
            Self::Url => "链接",
            Self::Directory => "目录",
            Self::Archive => "压缩包",
            Self::Source => "源",
        }
    }

    /// Only the on-disk kinds can be filled in with a file picker.
    pub fn pickable(self) -> bool {
        matches!(self, Self::Directory | Self::Archive)
    }

    /// 需要手填输入框（「源」是从列表里选，不要输入框）。
    pub fn needs_input(self) -> bool {
        !matches!(self, Self::Source)
    }
}

/// 安装对话框里「从源安装」的一个候选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePick {
    pub source: usize,
    pub entry: usize,
    pub label: String,
}

impl std::fmt::Display for SourcePick {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.label)
    }
}

/// Incremental window resize.
///
/// Same reasoning as [`WindowDrag`]: a decoration-less window has no border for
/// the OS to grab on Windows, so the delta of each cursor sample is applied to
/// the size measured when the drag started.
struct WindowResize {
    window: window::Id,
    direction: Direction,
    cursor: Option<Point>,
    size: Option<Size>,
    /// Outer position, needed when the west or north edge is dragged.
    position: Option<Point>,
    scale: Option<f32>,
    min: Size,
}

/// Incremental window move.
///
/// `window::drag` hands the move to the OS, which is smooth but not honoured
/// everywhere for a window without a title bar. Windows gets this instead: every
/// cursor event shifts the window by the delta since the previous one, so a
/// dropped event only costs one frame of accuracy instead of desynchronising the
/// window from the pointer.
struct WindowDrag {
    window: window::Id,
    /// Pointer position (logical screen) at the previous sample.
    cursor: Option<Point>,
    /// Current outer position of the window; `None` until the compositor says.
    origin: Option<Point>,
    /// Logical pixels per physical pixel, needed to read the pointer.
    scale: Option<f32>,
}

/// 设置 tab「更新」卡片的状态机。
#[derive(Debug)]
pub enum UpdateState {
    Idle,
    Checking,
    /// 已是最新。`latest` 是远端能查到的最新 tag（查不到就是 `None`）。
    UpToDate(Option<version::Tag>),
    Available(update::Release),
    Installing,
    /// 已经替换完，重启后生效；值是新的可执行文件路径。
    Installed(String),
    Failed(String),
}

/// Tabs of the main window: one place per kind of thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Plugins,
    Sources,
    Panels,
    Settings,
    Logs,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Plugins => "插件",
            Self::Sources => "源",
            Self::Panels => "面板",
            Self::Settings => "设置",
            Self::Logs => "日志",
        }
    }
}

/// 一个源的刷新结果：源下标 + (索引里的名字, 插件列表) 或错误文字。
pub type RefreshOutcome = (usize, Result<(Option<String>, Vec<sources::Entry>), String>);

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    Refresh,
    DragPanel(window::Id),
    ResizePanel(window::Id, Direction),
    /// Panel opacity, adjusted from the main window.
    SetPanelOpacity(usize, f32),
    /// Panel rotation interval, in seconds.
    SetRotation(u64),
    ToggleMount(usize),
    TogglePanelPlugin(usize, String),
    /// Enter / leave edit mode for a mounted panel (main window only).
    TogglePanelEdit(window::Id),
    /// Quit for real, even when ✕ is set to hide into the tray.
    QuitNow,
    /// Open / close the 添加面板 dialog window.
    OpenPanelDialog,
    ClosePanelDialog,
    CreatePanel(String),
    SetPanelKind(usize, String),
    /// 面板窗口标题（主界面里直接改）。
    RenamePanel(usize, String),
    /// 显隐面板窗口的标题行。
    TogglePanelTitle(usize),
    /// Stacking order of a panel: 最上层 / 最下层.
    SetPanelLayer(usize, PanelLayer),
    RemovePanel(usize),
    TogglePlugin(usize),
    /// Switch the main window between the plugin and panel tabs.
    SetTab(Tab),
    /// Re-read the log tail (the 日志 tab also refreshes itself on every tick).
    RefreshLogs,
    /// 设置 tab：问一下 GitHub 有没有新版本。
    CheckUpdate,
    UpdateChecked(Result<update::Checked, String>),
    /// 下载并替换当前可执行文件。
    InstallUpdate,
    UpdateInstalled(Result<String, String>),
    /// 切换更新通道（稳定版 / 预览版）。
    SetUpdateChannel(prefs::UpdateChannel),
    /// 插件源：添加 / 删除 / 启停 / 刷新，以及从源里安装。
    OpenSourceDialog,
    CloseSourceDialog,
    SourceInputChanged(String),
    AddSource,
    RemoveSource(usize),
    ToggleSource(usize),
    RefreshSources,
    SourcesRefreshed(Vec<RefreshOutcome>),
    /// 安装对话框里选了一个源条目。
    PickSourcePlugin(SourcePick),
    /// Open / close the 添加插件 dialog window.
    OpenInstallDialog,
    CloseInstallDialog,
    /// Which source the dialog is filling in.
    InstallKindPicked(InstallKind),
    InstallInputChanged(String),
    /// Ask the desktop for a folder / archive (runs off the UI thread).
    PickInstallPath,
    PickedInstallPath(Option<PathBuf>),
    StartInstall,
    InstallFinished(Result<String, String>),
    /// First click arms, second click deletes the plugin directory.
    UninstallPlugin(usize),
    CancelUninstall,
    OpenSettingsFor(usize),
    CloseSettings,
    FieldChanged(String, String),
    SaveSettings,
    /// A window reported new geometry: position (unknown on Wayland) and/or
    /// inner size. Used to persist a panel's placement across unmounts.
    Geometry(window::Id, Option<Point>, Option<Size>),
    /// Minimize a window (the main window; panels do not minimize themselves).
    Minimize(window::Id),
    /// Maximize / restore the main window (own header button, double-click).
    ToggleMaximize(window::Id),
    /// Hide/show every mounted panel without unmounting it.
    SetPanelsHidden(bool),
    CloseAllPanels,
    /// Toggle the desktop autostart entry.
    ToggleAutostart,
    /// Toggle starting with the main window minimized.
    ToggleStartMinimized,
    /// Toggle whether the window manager's ✕ minimizes instead of quitting.
    ToggleCloseMinimizes,
    /// Pick the palette: light, dark or follow the desktop.
    SetTheme(prefs::ThemeMode),
    /// Move the (decoration-less on Windows) main window.
    DragMain(window::Id),
    /// Resize the main window from its bottom-right handle.
    ResizeMain(window::Id, Direction),
    /// Move a dialog window by its own title bar (dialogs are decoration-less too).
    DragDialog(window::Id),
    /// Resize a dialog window from one of its edge handles.
    ResizeDialog(window::Id, Direction),
    /// One pointer sample while a manual move or resize is in flight.
    PointerTick,
    /// The compositor reported a window position (start of a manual move).
    DragOrigin(Option<Point>),
    /// The compositor reported a window size (start of a manual resize).
    ResizeOrigin(Size),
    /// The compositor reported a window position (start of a manual resize).
    MoveOrigin(Option<Point>),
    /// The window's scale factor, needed to read the pointer in logical units.
    PointerScale(f32),
    /// The left button came up: the manual move / resize is over.
    DragEnded,
    Quit,
    CloseRequested(window::Id),
}

impl App {
    /// Creates the state, discovers plugins and opens the main window.
    ///
    /// No panel is opened here unless the saved configuration says it was
    /// mounted: panels are always things the user added (面板 = 挂上去的插件).
    fn boot() -> (Self, Task<Message>) {
        let runtime = match Runtime::new() {
            Ok(runtime) => Arc::new(runtime),
            Err(err) => panic!("failed to initialise the wasm runtime: {err:#}"),
        };

        let root = manifest::default_plugin_root();
        info!(path = %root.display(), "discovering plugins");

        let plugins = match manifest::discover(&root) {
            Ok(plugins) => plugins,
            Err(err) => {
                warn!(%err, "plugin discovery failed");
                Vec::new()
            }
        };

        for plugin in &plugins {
            info!(
                id = plugin.manifest.id,
                name = plugin.manifest.name,
                version = plugin.manifest.version,
                "loaded plugin manifest"
            );
        }

        let configs = plugins
            .iter()
            .map(|plugin| (plugin.manifest.id.clone(), load_config(plugin)))
            .collect();

        let mut panel_config = panels::load();
        let cursors = vec![0; panel_config.panels.len()];
        let now = Instant::now();
        let next_rotation = now + Duration::from_secs(panel_config.rotation_secs);
        let mut scheduler = Scheduler::new(plugins, now);

        // Restore the user's enable/disable choices before the first dispatch.
        let toggles = settings::load_toggles();
        for index in 0..scheduler.slots().len() {
            let disabled = scheduler
                .get(index)
                .is_some_and(|slot| toggles.disabled.contains(&slot.id().to_owned()));
            if disabled {
                scheduler.set_enabled(index, false, now);
            }
        }

        // v0 → v1：旧语义里「不选插件」等于「显示全部已启用插件」，现在等于「一个
        // 都不选」。老配置在这里按旧语义展开一次再写回，否则升级后用户的面板会突
        // 然变成空的。
        if panel_config.version < panels::CURRENT_VERSION {
            let all: Vec<String> = scheduler
                .slots()
                .iter()
                .filter(|slot| slot.enabled)
                .map(|slot| slot.id().to_owned())
                .collect();

            let expanded = panel_config.migrate_empty_selection(&all);
            if let Err(err) = panels::save(&panel_config) {
                warn!(%err, "failed to migrate panels.json");
            }
            info!(
                expanded,
                "panels.json migrated: an empty selection no longer means \"all\""
            );
        }

        let mut app = App {
            scheduler,
            selected: 0,
            draft: BTreeMap::new(),
            main_window: None,
            settings: None,
            mounted: Vec::new(),
            panels: panel_config,
            kinds: panels::Kinds::builtin(),
            tab: Tab::Panels,
            uninstalling: None,
            cursors,
            next_rotation,
            configs,
            runtime,
            credentials: Arc::from(settings::open_credential_store()),
            inbox: Arc::new(Mutex::new(Vec::new())),
            prefs: prefs::load(),
            drag: None,
            resize: None,
            tray: None,
            install_dialog: None,
            install_kind: InstallKind::Url,
            install_input: String::new(),
            installing: false,
            install_error: None,
            panel_dialog: None,
            editing: Vec::new(),
            logs: Vec::new(),
            logs_seen: 0,
            update: UpdateState::Idle,
            sources: sources::load(),
            source_dialog: None,
            source_input: String::new(),
            source_status: None,
            source_busy: false,
            source_pick: None,
            main_size: MAIN_DEFAULT_SIZE,
        };
        app.pump(now);

        // The management window is the app's home.
        // 主界面: the app's home window. Closing it quits the app.
        //
        // Windows draws its own title bar in a completely different style, so
        // the window is decoration-less there and the in-app header does the
        // dragging. `exit_on_close_request: false` is essential: with the
        // default, iced closes the window itself as soon as the close request
        // arrives, which would leave a running process with no window at all
        // and no taskbar button to come back to.
        let manager = app.main_settings();
        let (main_id, open_main) = window::open(manager);
        app.main_window = Some(main_id);
        info!(
            ?main_id,
            silent = app.prefs.start_minimized,
            "main window opened"
        );

        // Silently starting means: the main window exists but stays minimized in
        // the taskbar, so only the mounted panels are visible.
        let silent = app.prefs.start_minimized;
        let mut tasks = vec![open_main.map(move |id| {
            if silent {
                Message::Minimize(id)
            } else {
                Message::Tick
            }
        })];

        // Re-hang the panels that were mounted last time; nothing else opens.
        for index in 0..app.panels.panels.len() {
            if app.panels.panels[index].mounted {
                tasks.push(app.mount_panel(index));
            }
        }

        (app, Task::batch(tasks))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                let now = Instant::now();
                self.drain(now);
                self.pump(now);
                self.rotate(now);
                self.sync_logs();
                self.sync_tray()
            }
            Message::RefreshLogs => {
                self.logs = logging::snapshot();
                self.logs_seen = logging::version();
                Task::none()
            }
            Message::CheckUpdate => {
                self.update = UpdateState::Checking;
                let channel = self.prefs.update_channel;
                info!(
                    api = update::api_base(),
                    channel = channel.label(),
                    "checking for updates"
                );
                Task::perform(
                    async move {
                        // ureq 是阻塞的：挪到阻塞线程池，别把 tick 一起憋住。
                        tokio::task::spawn_blocking(move || update::check(channel))
                            .await
                            .unwrap_or_else(|err| Err(format!("更新检查线程失败：{err}")))
                    },
                    Message::UpdateChecked,
                )
            }
            Message::SetUpdateChannel(channel) => {
                self.prefs.update_channel = channel;
                self.save_prefs();
                // 通道变了，旧的结论就不成立了。
                self.update = UpdateState::Idle;
                info!(channel = channel.label(), "update channel changed");
                Task::none()
            }
            Message::OpenSourceDialog => self.open_source_dialog(),
            Message::CloseSourceDialog => {
                let dialog = self.source_dialog.take();
                dialog.map_or_else(Task::none, close_window)
            }
            Message::SourceInputChanged(text) => {
                self.source_input = text;
                Task::none()
            }
            Message::AddSource => self.add_source(),
            Message::RemoveSource(index) => {
                self.sources.remove(index);
                self.persist_sources();
                Task::none()
            }
            Message::ToggleSource(index) => {
                if let Some(source) = self.sources.sources.get_mut(index) {
                    source.enabled = !source.enabled;
                }
                self.persist_sources();
                Task::none()
            }
            Message::RefreshSources => self.refresh_sources(),
            Message::SourcesRefreshed(results) => self.apply_refreshed_sources(results),
            Message::PickSourcePlugin(pick) => {
                self.source_pick = Some(pick);
                Task::none()
            }
            Message::UpdateChecked(Ok(checked)) => {
                self.update = match checked.newer() {
                    Some(release) => {
                        info!(current = %checked.current, latest = %release.tag, "update available");
                        UpdateState::Available(release.clone())
                    }
                    None => {
                        info!(current = %checked.current, "already up to date");
                        UpdateState::UpToDate(checked.latest.as_ref().map(|item| item.tag))
                    }
                };
                Task::none()
            }
            Message::UpdateChecked(Err(err)) => {
                warn!(%err, "update check failed");
                self.update = UpdateState::Failed(err);
                Task::none()
            }
            Message::InstallUpdate => {
                let UpdateState::Available(release) = &self.update else {
                    return Task::none();
                };

                let release = release.clone();
                info!(tag = %release.tag, "installing update");
                self.update = UpdateState::Installing;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || update::install(&release))
                            .await
                            .unwrap_or_else(|err| Err(format!("更新线程失败：{err}")))
                    },
                    Message::UpdateInstalled,
                )
            }
            Message::UpdateInstalled(Ok(path)) => {
                info!(%path, "update installed, restart to run it");
                self.update = UpdateState::Installed(path);
                Task::none()
            }
            Message::UpdateInstalled(Err(err)) => {
                warn!(%err, "update failed");
                self.update = UpdateState::Failed(err);
                Task::none()
            }
            Message::Refresh => {
                self.scheduler.force_all(Instant::now());
                Task::none()
            }
            Message::SetPanelOpacity(index, opacity) => self.set_panel_opacity(index, opacity),
            Message::SetRotation(seconds) => {
                self.panels.rotation_secs = seconds.clamp(3, 3600);
                self.persist_panels();
                Task::none()
            }
            Message::DragPanel(window) => self.begin_drag(window),
            Message::ResizePanel(window, direction) => {
                self.begin_resize(window, direction, PANEL_MIN_SIZE)
            }
            Message::ToggleMount(index) => {
                let mounted = self
                    .panels
                    .panels
                    .get(index)
                    .and_then(|panel| self.panel_window(&panel.id))
                    .is_some();

                if mounted {
                    self.unmount_panel(index)
                } else {
                    self.mount_panel(index)
                }
            }
            Message::TogglePanelPlugin(index, plugin_id) => {
                self.panels.toggle_plugin(index, &plugin_id);
                self.persist_panels();
                Task::none()
            }
            Message::SetTab(tab) => {
                self.tab = tab;
                // 切到日志 tab 时立刻拉一次，不用等下一个 tick。
                if tab == Tab::Logs {
                    return Task::done(Message::RefreshLogs);
                }
                Task::none()
            }
            Message::OpenInstallDialog => self.open_install_dialog(),
            Message::CloseInstallDialog => {
                let dialog = self.install_dialog.take();
                self.installing = false;
                match dialog {
                    Some(window) => close_window(window),
                    None => Task::none(),
                }
            }
            Message::InstallKindPicked(kind) => {
                self.install_kind = kind;
                self.install_input.clear();
                self.install_error = None;
                Task::none()
            }
            Message::InstallInputChanged(value) => {
                self.install_input = value;
                Task::none()
            }
            Message::PickInstallPath => self.pick_install_path(),
            Message::PickedInstallPath(path) => {
                if let Some(path) = path {
                    self.install_input = path.display().to_string();
                    self.install_error = None;
                }
                Task::none()
            }
            Message::StartInstall => self.start_install(),
            Message::InstallFinished(outcome) => {
                self.installing = false;
                match outcome {
                    Ok(id) => {
                        info!(plugin = id, "plugin installed");
                        self.install_input.clear();
                        self.install_error = None;
                        let dialog = self.install_dialog.take();
                        self.rescan_plugins();
                        dialog.map_or_else(Task::none, close_window)
                    }
                    Err(err) => {
                        warn!(%err, "plugin install failed");
                        self.install_error = Some(err);
                        Task::none()
                    }
                }
            }
            Message::UninstallPlugin(index) => self.uninstall_plugin(index),
            Message::CancelUninstall => {
                self.uninstalling = None;
                Task::none()
            }
            Message::OpenPanelDialog => self.open_panel_dialog(),
            Message::ClosePanelDialog => {
                let dialog = self.panel_dialog.take();
                match dialog {
                    Some(window) => close_window(window),
                    None => Task::none(),
                }
            }
            Message::CreatePanel(kind) => {
                let name = format!("面板 {}", self.panels.panels.len() + 1);
                self.panels.create(&kind, name);
                self.cursors.push(0);
                self.persist_panels();

                // The dialog was only there to pick a kind.
                let dialog = self.panel_dialog.take();

                // A panel you just created is meant to be placed, so it opens in
                // edit mode: drag its title row to move it, pull a border to
                // resize it. Leaving edit mode is the main window's job.
                let index = self.panels.panels.len() - 1;
                let panel_id = self.panels.panels[index].id.clone();
                let tasks = [
                    dialog.map_or_else(Task::none, close_window),
                    self.mount_panel(index),
                ];
                if let Some(window) = self.panel_window(&panel_id) {
                    self.editing.push(window);
                }
                Task::batch(tasks)
            }
            Message::SetPanelKind(index, kind) => {
                if let Some(panel) = self.panels.panels.get_mut(index) {
                    panel.kind = kind;
                }
                self.persist_panels();
                Task::none()
            }
            Message::SetPanelLayer(index, layer) => self.set_panel_layer(index, layer),
            Message::RenamePanel(index, name) => {
                if let Some(panel) = self.panels.panels.get_mut(index) {
                    // 空名字留给渲染层处理（sanitised 会在下次加载时补一个），这里
                    // 只把用户的输入原样存下。
                    panel.name = name;
                }
                self.persist_panels();
                Task::none()
            }
            Message::TogglePanelTitle(index) => {
                if let Some(panel) = self.panels.panels.get_mut(index) {
                    panel.title_hidden = !panel.title_hidden;
                }
                self.persist_panels();
                Task::none()
            }
            Message::RemovePanel(index) => self.remove_panel(index),
            Message::CloseSettings => self.close_settings(),
            Message::TogglePlugin(index) => {
                let enabled = match self.scheduler.get(index) {
                    Some(slot) => !slot.enabled,
                    None => return Task::none(),
                };
                self.scheduler.set_enabled(index, enabled, Instant::now());
                self.persist_toggles();
                info!(index, enabled, "plugin toggled");
                Task::none()
            }
            Message::OpenSettingsFor(index) => {
                if index < self.scheduler.slots().len() {
                    self.selected = index;
                    return self.open_settings();
                }
                Task::none()
            }
            Message::Geometry(window, position, size) => {
                if Some(window) == self.main_window {
                    if let Some(size) = size {
                        self.main_size = size;
                    }
                    return Task::none();
                }

                if let Some(index) = self.panel_for_window(window) {
                    if let Some(panel) = self.panels.panels.get_mut(index) {
                        if let Some(size) = size {
                            panel.width = size.width;
                            panel.height = size.height;
                        }
                        if let Some(point) = position {
                            panel.x = Some(point.x);
                            panel.y = Some(point.y);
                        }
                    }
                    self.persist_panels();
                }
                Task::none()
            }
            Message::FieldChanged(key, value) => {
                self.draft.insert(key, value);
                Task::none()
            }
            Message::SaveSettings => self.save_settings(),
            Message::Minimize(window) => window::minimize(window, true),
            Message::ToggleMaximize(window) => window::is_maximized(window)
                .then(move |maximized| window::maximize(window, !maximized)),
            Message::SetPanelsHidden(hidden) => self.set_panels_hidden(hidden),
            Message::CloseAllPanels => self.close_all_panels(),
            Message::ToggleAutostart => self.toggle_autostart(),
            Message::ToggleStartMinimized => {
                self.prefs.start_minimized = !self.prefs.start_minimized;
                self.save_prefs();
                info!(
                    start_minimized = self.prefs.start_minimized,
                    "prefs changed"
                );
                Task::none()
            }
            Message::ToggleCloseMinimizes => {
                self.prefs.close_minimizes = !self.prefs.close_minimizes;
                self.save_prefs();
                info!(
                    close_minimizes = self.prefs.close_minimizes,
                    "prefs changed"
                );
                Task::none()
            }
            Message::SetTheme(theme) => {
                self.prefs.theme = theme;
                self.save_prefs();
                info!(?theme, "theme changed");
                Task::none()
            }
            // ✕ follows the preference now that the window has no system close
            // button: with 「收进右下角」 on it hides, otherwise it quits.
            Message::Quit => match (self.prefs.close_minimizes, self.main_window) {
                (true, Some(window)) => self.hide_to_tray(window),
                _ => exit(),
            },
            Message::QuitNow => exit(),
            Message::TogglePanelEdit(window) => {
                if self.editing.contains(&window) {
                    self.editing.retain(|id| *id != window);
                } else if self.panel_for_window(window).is_some() {
                    self.editing.push(window);
                }
                Task::none()
            }
            Message::DragMain(window) => self.begin_drag(window),
            Message::ResizeMain(window, direction) => {
                self.begin_resize(window, direction, MAIN_MIN_SIZE)
            }
            Message::DragDialog(window) => self.begin_drag(window),
            Message::ResizeDialog(window, direction) => {
                self.begin_resize(window, direction, DIALOG_MIN_SIZE)
            }
            Message::ResizeOrigin(size) => {
                if let Some(resize) = self.resize.as_mut() {
                    resize.size = Some(size);
                    resize.cursor = None;
                }
                Task::none()
            }
            Message::MoveOrigin(position) => {
                if let Some(resize) = self.resize.as_mut() {
                    resize.position = position;
                    resize.cursor = None;
                }
                Task::none()
            }
            Message::DragOrigin(position) => {
                if let Some(drag) = self.drag.as_mut() {
                    drag.origin = position;
                    // The pointer may have moved while the compositor was
                    // answering: take a fresh baseline so the window does not
                    // jump on the next event.
                    drag.cursor = None;
                }
                Task::none()
            }
            Message::PointerTick => self.pointer_sample(),
            Message::PointerScale(scale) => {
                // The baseline taken before the scale was known is in the wrong
                // unit: drop it so the next sample starts clean.
                if let Some(drag) = self.drag.as_mut() {
                    if drag.scale != Some(scale) {
                        drag.scale = Some(scale);
                        drag.cursor = None;
                    }
                }
                if let Some(resize) = self.resize.as_mut() {
                    if resize.scale != Some(scale) {
                        resize.scale = Some(scale);
                        resize.cursor = None;
                    }
                }
                Task::none()
            }
            Message::DragEnded => {
                self.drag = None;
                self.resize = None;
                Task::none()
            }
            Message::CloseRequested(window) => {
                if Some(window) == self.main_window {
                    // The title bar's ✕ is the only way a user closes the
                    // window without meaning to quit, so the preference is
                    // honoured here (the in-app ✕ always quits).
                    if self.prefs.close_minimizes {
                        return self.hide_to_tray(window);
                    }
                    info!("main window closed, shutting down");
                    return exit();
                }

                if Some(window) == self.settings {
                    self.settings = None;
                    self.draft.clear();
                    return close_window(window);
                }

                if Some(window) == self.install_dialog {
                    self.install_dialog = None;
                    self.installing = false;
                    return close_window(window);
                }

                if Some(window) == self.panel_dialog {
                    self.panel_dialog = None;
                    return close_window(window);
                }

                if let Some(index) = self.panel_for_window(window) {
                    if let Some(panel) = self.panels.panels.get_mut(index) {
                        panel.mounted = false;
                    }
                    self.mounted.retain(|(_, id)| *id != window);
                    self.persist_panels();
                    info!(?window, "panel window closed");
                }

                close_window(window)
            }
        }
    }

    /// The window showing `panel_id`, if that panel is mounted.
    pub fn panel_window(&self, panel_id: &str) -> Option<window::Id> {
        self.mounted
            .iter()
            .find(|(id, _)| id == panel_id)
            .map(|(_, window)| *window)
    }

    /// The panel index rendered by `window`, if it is a desktop panel.
    pub fn panel_for_window(&self, window: window::Id) -> Option<usize> {
        let panel_id = self
            .mounted
            .iter()
            .find(|(_, id)| *id == window)
            .map(|(panel, _)| panel.clone())?;

        self.panels
            .panels
            .iter()
            .position(|panel| panel.id == panel_id)
    }

    /// Opens the desktop window for `index` (idempotent).
    fn mount_panel(&mut self, index: usize) -> Task<Message> {
        let Some(panel) = self.panels.panels.get(index).cloned() else {
            return Task::none();
        };
        if self.panel_window(&panel.id).is_some() {
            return Task::none();
        }

        let settings = window::Settings {
            size: Size::new(panel.width, panel.height),
            min_size: Some(Size::new(200.0, 140.0)),
            position: match (panel.x, panel.y) {
                (Some(x), Some(y)) => Position::Specific(Point::new(x, y)),
                _ => Position::Default,
            },
            decorations: false,
            transparent: true,
            resizable: true,
            // 最上层 / 最下层: the panel decides where it sits in the z-order.
            level: level_of(panel.layer),
            // Closing a panel is bookkeeping (unmount + persist), not a window
            // destruction raced with the runtime.
            exit_on_close_request: false,
            // Linux：面板单独一个 application_id（= X11 的 WM_CLASS / Wayland 的
            // app_id）。这样合成器的窗口规则（例如 KWin 的「跳过任务栏」「跳过
            // 切换器」）可以只命中面板，不会连主界面一起藏掉 —— 在 Wayland 上这是
            // 让面板离开任务栏/Alt+Tab 的唯一途径，协议本身没有对应请求。
            #[cfg(target_os = "linux")]
            platform_specific: iced::window::settings::PlatformSpecific {
                application_id: PANEL_APPLICATION_ID.to_owned(),
                ..Default::default()
            },
            ..window::Settings::default()
        };

        let (id, open) = window::open(settings);
        self.mounted.push((panel.id.clone(), id));
        if let Some(slot) = self.panels.panels.get_mut(index) {
            slot.mounted = true;
        }
        self.persist_panels();

        info!(?id, panel = panel.id, "panel mounted");

        // A panel is not an application window: it has no business in the
        // taskbar or in Alt+Tab. The hints need the native handle, so they are
        // queued right after the window exists.
        open.then(move |_| Task::batch([Task::done(Message::Tick), desktop::off_taskbar(id)]))
    }

    /// Closes the desktop window for `index`; the panel keeps its settings.
    fn unmount_panel(&mut self, index: usize) -> Task<Message> {
        let Some(panel) = self.panels.panels.get(index).cloned() else {
            return Task::none();
        };
        let Some(window) = self.panel_window(&panel.id) else {
            return Task::none();
        };

        self.mounted.retain(|(id, _)| *id != panel.id);
        self.editing.retain(|id| *id != window);
        if let Some(slot) = self.panels.panels.get_mut(index) {
            slot.mounted = false;
        }
        self.persist_panels();

        info!(?window, panel = panel.id, "panel unmounted");
        close_window(window)
    }

    fn remove_panel(&mut self, index: usize) -> Task<Message> {
        if index >= self.panels.panels.len() {
            return Task::none();
        }

        let window = self.panel_window(&self.panels.panels[index].id);
        self.panels.panels.remove(index);
        if index < self.cursors.len() {
            self.cursors.remove(index);
        }
        if let Some(window) = window {
            self.mounted.retain(|(_, id)| *id != window);
            self.persist_panels();
            return close_window(window);
        }

        self.persist_panels();
        Task::none()
    }

    /// Opens the settings popup. Settings never live on the panel surface.
    fn open_settings(&mut self) -> Task<Message> {
        if self.settings.is_some() {
            return Task::none();
        }
        let Some(slot) = self.scheduler.get(self.selected) else {
            return Task::none();
        };
        self.draft = self.configs.get(slot.id()).cloned().unwrap_or_default();

        let popup = window::Settings {
            size: Size::new(460.0, 540.0),
            min_size: Some(DIALOG_MIN_SIZE),
            // 弹窗也自绘标题栏：主界面已经是无边框的，弹窗再套一层系统栏，
            // 标题字号、✕ 的位置、能不能拖动就都有两套说法。
            decorations: false,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            // The app clears its own settings state when the popup closes.
            exit_on_close_request: false,
            ..window::Settings::default()
        };

        let (id, open) = window::open(popup);
        self.settings = Some(id);
        info!(?id, plugin = slot.id(), "settings window opened");

        open.map(|_| Message::Tick)
    }

    fn close_settings(&mut self) -> Task<Message> {
        self.draft.clear();
        match self.settings.take() {
            Some(id) => window::close(id),
            None => Task::none(),
        }
    }

    /// Persists which plugins are switched off (ids only, no settings).
    fn persist_toggles(&self) {
        let disabled: Vec<String> = self
            .scheduler
            .slots()
            .iter()
            .filter(|slot| !slot.enabled)
            .map(|slot| slot.id().to_owned())
            .collect();

        if let Err(err) = settings::save_toggles(&settings::PluginToggles { disabled }) {
            warn!(%err, "failed to persist plugin toggles");
        }
    }

    /// Advances every carousel that has more than one plugin.
    fn rotate(&mut self, now: Instant) {
        if now < self.next_rotation {
            return;
        }
        self.next_rotation = now + Duration::from_secs(self.panels.rotation_secs);

        let counts: Vec<usize> = self
            .panels
            .panels
            .iter()
            .map(|panel| {
                if self.kinds.get(&panel.kind).rotates() {
                    self.panel_plugins(panel).len()
                } else {
                    0
                }
            })
            .collect();

        for (index, count) in counts.into_iter().enumerate() {
            if count > 1 {
                if let Some(cursor) = self.cursors.get_mut(index) {
                    *cursor = (*cursor + 1) % count;
                }
            }
        }
    }

    /// Slot indices shown by `panel`; an empty selection means every enabled plugin.
    pub fn panel_plugins(&self, panel: &panels::PanelSpec) -> Vec<usize> {
        let slots = self.scheduler.slots();

        // 空选择就是「什么都没选」。面板刚建出来时是空的，由用户自己勾。
        panel
            .plugins
            .iter()
            .filter_map(|id| slots.iter().position(|slot| slot.id() == id))
            .collect()
    }

    /// Changes a panel's stacking order, live if it is mounted.
    fn set_panel_layer(&mut self, index: usize, layer: PanelLayer) -> Task<Message> {
        let Some(panel) = self.panels.panels.get_mut(index) else {
            return Task::none();
        };
        panel.layer = layer;
        let panel_id = panel.id.clone();
        self.persist_panels();

        match self.panel_window(&panel_id) {
            Some(window) => window::set_level(window, level_of(layer)),
            None => Task::none(),
        }
    }

    /// Installs or removes the autostart Desktop Entry, keeping the persisted
    /// preference in step with what is actually on disk.
    fn toggle_autostart(&mut self) -> Task<Message> {
        let enabled = !self.prefs.autostart;
        match prefs::set_autostart(enabled) {
            Ok(()) => {
                self.prefs.autostart = enabled;
                self.save_prefs();
                info!(enabled, "autostart changed");
            }
            Err(err) => warn!(%err, "failed to change autostart"),
        }
        Task::none()
    }

    fn save_prefs(&mut self) {
        if let Err(err) = prefs::save(&self.prefs) {
            warn!(%err, "failed to persist host preferences");
        }
    }

    /// Keeps the tray icon in step with the preference, and turns tray clicks
    /// into "show the main window".
    ///
    /// The icon is created lazily from the tick rather than at boot: Windows
    /// needs a message loop on the creating thread and macOS wants the main
    /// thread's run loop already spinning, and by the first tick both are true.
    fn sync_tray(&mut self) -> Task<Message> {
        if self.prefs.close_minimizes {
            if self.tray.is_none() {
                match tray::install("Terrazzo Panel · 左键回到主界面，右键菜单") {
                    Ok(tray) => {
                        self.tray = Some(tray);
                        info!("tray icon installed");
                    }
                    Err(err) => warn!(%err, "tray icon unavailable, falling back to the taskbar"),
                }
            }
        } else if self.tray.take().is_some() {
            info!("tray icon removed");
        }

        // Consume the queue once: `drain` empties both receivers, and reading it
        // twice would drop whatever the second call was supposed to see.
        let actions = tray::drain();
        let mut tasks = Vec::new();
        for action in actions {
            match action {
                tray::Action::Show => tasks.push(self.show_main()),
                tray::Action::ShowPanels => tasks.push(self.set_panels_hidden(false)),
                tray::Action::HidePanels => tasks.push(self.set_panels_hidden(true)),
                tray::Action::Quit => return exit(),
            }
        }

        Task::batch(tasks)
    }

    /// Refreshes the 日志 tab's tail when new lines arrived.
    ///
    /// Guarded by `logging::version()`: the tab is redrawn on every tick, but
    /// cloning 500 lines ten times a second for nothing is silly.
    fn sync_logs(&mut self) {
        if self.tab != Tab::Logs {
            return;
        }

        let version = logging::version();
        if version == self.logs_seen {
            return;
        }

        self.logs = logging::snapshot();
        self.logs_seen = version;
    }

    /// Brings the main window back from the tray (or from a minimized state).
    ///
    /// On Wayland the window was destroyed rather than hidden, so "coming back"
    /// means opening a fresh one — the daemon keeps running with just the
    /// panels, which is exactly the point of hiding.
    fn show_main(&mut self) -> Task<Message> {
        let Some(window) = self.main_window else {
            let (id, open) = window::open(self.main_settings());
            self.main_window = Some(id);
            info!(?id, "main window reopened");
            return open.map(|_| Message::Tick);
        };

        Task::batch([
            window::set_mode(window, Mode::Windowed),
            window::minimize(window, false),
            window::gain_focus(window),
        ])
    }

    /// The main window's settings, shared by boot and by "reopen from the tray".
    ///
    /// No system title bar on any platform: the in-app header is the title bar
    /// (and, on Linux/Wayland, the only one — a decorated window would show a
    /// second one next to it). `exit_on_close_request: false` is essential: with
    /// the default, iced closes the window itself as soon as the close request
    /// arrives, which would leave a running process with no window at all and no
    /// taskbar button to come back to.
    fn main_settings(&self) -> window::Settings {
        window::Settings {
            size: self.main_size,
            min_size: Some(MAIN_MIN_SIZE),
            decorations: false,
            transparent: true,
            resizable: true,
            minimizable: true,
            closeable: true,
            level: Level::Normal,
            exit_on_close_request: false,
            ..window::Settings::default()
        }
    }

    /// ✕ 收进右下角：没有托盘时退回到任务栏，否则用户就找不到窗口了。
    fn hide_to_tray(&mut self, window: window::Id) -> Task<Message> {
        if self.tray.is_some() {
            // Wayland 没有“隐藏一个 toplevel”的请求：winit 的 `set_visible` 在那里
            // 是空实现（`Not possible on Wayland`），`Mode::Hidden` 会静默失败——
            // 日志说已经收进托盘，窗口却还在屏幕上，这正是之前看到的现象。
            // 唯一能真正从任务栏消失的办法是销毁窗口，回来时再开一个。
            if wayland_session() {
                self.main_window = None;
                info!("main window closed to the tray (Wayland cannot hide), panels stay mounted");
                return window::close(window);
            }

            info!("main window hidden to the tray, panels stay mounted");
            return window::set_mode(window, Mode::Hidden);
        }

        info!("main window minimized to the taskbar (no tray icon), panels stay mounted");
        window::minimize(window, true)
    }

    /// The palette every window uses. `None` lets iced resolve the desktop's own
    /// light/dark preference, which is what 跟随系统 means.
    fn iced_theme(&self) -> Option<Theme> {
        match self.prefs.theme {
            prefs::ThemeMode::Light => Some(Theme::Light),
            prefs::ThemeMode::Dark => Some(Theme::Dark),
            prefs::ThemeMode::System => None,
        }
    }

    /// Starts moving `window` from a press on its header / edit bar.
    ///
    /// Linux and macOS let the compositor drag the window (`window::drag`), which
    /// is smooth and handles snapping. Windows gets a manual move: its native
    /// move loop is started on behalf of a *caption*, and a decoration-less
    /// window has none, so the request is silently dropped there.
    fn begin_drag(&mut self, window: window::Id) -> Task<Message> {
        if !cfg!(windows) {
            return window::drag(window);
        }

        self.drag = Some(WindowDrag {
            window,
            cursor: pointer::screen_position().map(|at| logical(at, self.scale_of(window))),
            origin: None,
            scale: None,
        });
        Task::batch([
            window::position(window).map(Message::DragOrigin),
            window::scale_factor(window).map(Message::PointerScale),
        ])
    }

    /// One cursor sample of a manual move: shift the window by the delta since
    /// the previous sample.
    fn drag_cursor(&mut self, position: Point) -> Task<Message> {
        let Some(drag) = self.drag.as_mut() else {
            return Task::none();
        };

        // First sample (or the first one after a late origin) is the baseline.
        let Some(previous) = drag.cursor.replace(position) else {
            return Task::none();
        };
        let Some(origin) = drag.origin else {
            return Task::none();
        };

        let target = shift(origin, previous, position);
        drag.origin = Some(target);
        window::move_to(drag.window, target)
    }

    /// Starts resizing `window` from one of its handles.
    fn begin_resize(
        &mut self,
        window: window::Id,
        direction: Direction,
        min: Size,
    ) -> Task<Message> {
        if !cfg!(windows) {
            return window::drag_resize(window, direction);
        }

        self.drag = None;
        self.resize = Some(WindowResize {
            window,
            direction,
            cursor: pointer::screen_position().map(|at| logical(at, self.scale_of(window))),
            size: None,
            position: None,
            scale: None,
            min,
        });
        Task::batch([
            window::size(window).map(Message::ResizeOrigin),
            window::position(window).map(Message::MoveOrigin),
            window::scale_factor(window).map(Message::PointerScale),
        ])
    }

    /// One pointer sample: a move, a resize, or nothing.
    ///
    /// The position comes from the OS, not from iced's `CursorMoved`: that one is
    /// window-relative, so moving the window changes it under a stationary
    /// pointer and the next sample then looks like yet another move. On Windows
    /// that feedback loop made both the main window and the panels jitter while
    /// being dragged.
    fn pointer_sample(&mut self) -> Task<Message> {
        let Some(physical) = pointer::screen_position() else {
            return Task::none();
        };
        let scale = self
            .drag
            .as_ref()
            .and_then(|drag| drag.scale)
            .or_else(|| self.resize.as_ref().and_then(|resize| resize.scale))
            .unwrap_or(1.0);

        let position = logical(physical, scale);

        if self.drag.is_some() {
            return self.drag_cursor(position);
        }
        self.resize_cursor(position)
    }

    /// Logical pixels per physical pixel for `window`; 1.0 until iced answers.
    fn scale_of(&self, window: window::Id) -> f32 {
        self.drag
            .as_ref()
            .filter(|drag| drag.window == window)
            .and_then(|drag| drag.scale)
            .or_else(|| {
                self.resize
                    .as_ref()
                    .filter(|resize| resize.window == window)
                    .and_then(|resize| resize.scale)
            })
            .unwrap_or(1.0)
    }

    /// One cursor sample of a manual resize: apply the delta to the size measured
    /// when the drag started, clamped to the window's minimum.
    fn resize_cursor(&mut self, position: Point) -> Task<Message> {
        let Some(resize) = self.resize.as_mut() else {
            return Task::none();
        };
        let Some(previous) = resize.cursor.replace(position) else {
            return Task::none();
        };
        let Some(size) = resize.size else {
            return Task::none();
        };

        let Some(origin) = resize.position else {
            return Task::none();
        };

        let delta = position - previous;
        let west = matches!(
            resize.direction,
            Direction::West | Direction::NorthWest | Direction::SouthWest
        );
        let east = matches!(
            resize.direction,
            Direction::East | Direction::NorthEast | Direction::SouthEast
        );
        let north = matches!(
            resize.direction,
            Direction::North | Direction::NorthEast | Direction::NorthWest
        );
        let south = matches!(
            resize.direction,
            Direction::South | Direction::SouthEast | Direction::SouthWest
        );

        let mut width = size.width;
        let mut height = size.height;
        let mut x = origin.x;
        let mut y = origin.y;

        if west {
            width -= delta.x;
            x += delta.x;
        } else if east {
            width += delta.x;
        }
        if north {
            height -= delta.y;
            y += delta.y;
        } else if south {
            height += delta.y;
        }

        // Dragging past the minimum stops at the minimum instead of letting the
        // far edge slide inwards.
        if width < resize.min.width {
            if west {
                x += resize.min.width - width;
            }
            width = resize.min.width;
        }
        if height < resize.min.height {
            if north {
                y += resize.min.height - height;
            }
            height = resize.min.height;
        }

        let next_size = Size::new(width, height);
        let next_position = Point::new(x, y);
        resize.size = Some(next_size);
        resize.position = Some(next_position);
        Task::batch([
            window::resize(resize.window, next_size),
            window::move_to(resize.window, next_position),
        ])
    }

    /// Panel opacity lives in the main window now: the panel itself only shows
    /// content, so nothing on the desktop surface needs an edit mode.
    fn set_panel_opacity(&mut self, index: usize, opacity: f32) -> Task<Message> {
        if let Some(panel) = self.panels.panels.get_mut(index) {
            panel.opacity = opacity.clamp(PanelSpec::MIN_OPACITY, 1.0);
        }
        self.persist_panels();
        Task::none()
    }

    /// Hides or re-shows every mounted panel without changing `mounted`.
    ///
    /// Re-showing also clears the minimized flag: a window that was minimized by
    /// the session (or by an earlier build) would otherwise stay in the taskbar.
    ///
    /// Wayland cannot hide a toplevel at all (`set_visible` is a no-op there), so
    /// hiding means closing the panel windows and showing means mounting them
    /// again — `mounted` stays true throughout, so the state is the same.
    fn set_panels_hidden(&mut self, hidden: bool) -> Task<Message> {
        if wayland_session() {
            if hidden {
                let windows: Vec<window::Id> = self.mounted.drain(..).map(|(_, w)| w).collect();
                self.editing.clear();
                info!(count = windows.len(), "panels hidden (closed)");
                return Task::batch(windows.into_iter().map(close_window::<Message>));
            }

            let indexes: Vec<usize> = self
                .panels
                .panels
                .iter()
                .enumerate()
                .filter(|(_, panel)| panel.mounted)
                .map(|(index, _)| index)
                .collect();
            info!(count = indexes.len(), "panels shown (remounted)");
            return Task::batch(
                indexes
                    .into_iter()
                    .map(|index| self.mount_panel(index))
                    .collect::<Vec<_>>(),
            );
        }

        let windows: Vec<window::Id> = self.mounted.iter().map(|(_, window)| *window).collect();
        let mut tasks = Vec::with_capacity(windows.len());
        for window in windows {
            tasks.push(window::set_mode(
                window,
                if hidden { Mode::Hidden } else { Mode::Windowed },
            ));
            if !hidden {
                tasks.push(window::minimize(window, false));
            }
        }
        Task::batch(tasks)
    }

    /// Closes every panel window; the panels themselves stay configured.
    fn close_all_panels(&mut self) -> Task<Message> {
        let windows: Vec<window::Id> = self.mounted.drain(..).map(|(_, window)| window).collect();
        self.editing.clear();
        for panel in &mut self.panels.panels {
            panel.mounted = false;
        }
        self.persist_panels();
        info!(count = windows.len(), "all panels unmounted");
        Task::batch(windows.into_iter().map(close_window::<Message>))
    }

    /// Installs the plugin directory typed into the "添加插件" form, then rescans.
    /// Opens the 添加插件 dialog as its own window.
    fn open_install_dialog(&mut self) -> Task<Message> {
        if let Some(window) = self.install_dialog {
            return window::gain_focus(window);
        }

        let settings = window::Settings {
            size: Size::new(600.0, 460.0),
            min_size: Some(DIALOG_MIN_SIZE),
            decorations: false,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            exit_on_close_request: false,
            ..window::Settings::default()
        };
        let (id, open) = window::open(settings);
        self.install_dialog = Some(id);
        self.install_error = None;
        info!(?id, "install dialog opened");

        open.map(|_| Message::Tick)
    }

    /// Opens the 添加面板 dialog: picking a kind is a small decision, so it gets
    /// a small window instead of a block of buttons in the panel list.
    fn open_panel_dialog(&mut self) -> Task<Message> {
        if let Some(window) = self.panel_dialog {
            return window::gain_focus(window);
        }

        let settings = window::Settings {
            size: Size::new(440.0, 340.0),
            min_size: Some(DIALOG_MIN_SIZE),
            decorations: false,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            exit_on_close_request: false,
            ..window::Settings::default()
        };
        let (id, open) = window::open(settings);
        self.panel_dialog = Some(id);
        info!(?id, "panel dialog opened");

        open.map(|_| Message::Tick)
    }

    /// Asks the desktop for a folder or an archive. The dialog is a blocking
    /// native call, so it runs on a worker thread.
    fn pick_install_path(&mut self) -> Task<Message> {
        let kind = self.install_kind;

        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || match kind {
                    InstallKind::Directory => rfd::FileDialog::new()
                        .set_title("选择插件目录（含 plugin.json）")
                        .pick_folder(),
                    _ => rfd::FileDialog::new()
                        .set_title("选择插件压缩包")
                        .add_filter("压缩包", &["zip", "tar.gz", "tgz", "tar"])
                        .pick_file(),
                })
                .await
                .unwrap_or(None)
            },
            Message::PickedInstallPath,
        )
    }

    /// Kicks off the install off the UI thread: downloading and unpacking are
    /// both slow and both can fail, and neither may freeze the window.
    fn start_install(&mut self) -> Task<Message> {
        if self.install_kind == InstallKind::Source {
            return self.install_picked_source();
        }

        let input = self.install_input.trim().to_owned();
        if input.is_empty() {
            self.install_error = Some(match self.install_kind {
                InstallKind::Url => "先粘贴一个 http(s) 下载地址".to_owned(),
                InstallKind::Directory => "先选择插件目录".to_owned(),
                InstallKind::Archive => "先选择插件压缩包".to_owned(),
                // 「源」在这一步之前已经分流到 install_picked_source。
                InstallKind::Source => "先在上面选一个插件".to_owned(),
            });
            return Task::none();
        }

        let source = match self.install_kind {
            InstallKind::Url => install::Source::Url(input),
            InstallKind::Directory => install::Source::Directory(PathBuf::from(input)),
            InstallKind::Archive => install::Source::Archive(PathBuf::from(input)),
            // 上面已经把 Source 分流到 install_picked_source。
            InstallKind::Source => unreachable!("from-source installs take the other path"),
        };
        let root = manifest::default_plugin_root();
        self.installing = true;
        self.install_error = None;
        info!(source = %source.describe(), "installing plugin");

        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || install::install(&source, &root))
                    .await
                    .map_err(|err| format!("安装线程异常：{err}"))?
                    .map_err(|err| format!("{err:#}"))
            },
            Message::InstallFinished,
        )
    }

    /// 「从源安装」：和手工安装走同一个安装函数，只是来源是索引里的下载地址。
    fn install_picked_source(&mut self) -> Task<Message> {
        let Some(pick) = self.source_pick.clone() else {
            self.install_error = Some("先在上面选一个插件".to_owned());
            return Task::none();
        };

        let Some(item) = self
            .sources
            .sources
            .get(pick.source)
            .and_then(|source| source.plugins.get(pick.entry))
            .cloned()
        else {
            self.install_error = Some("这个源里已经没有这个插件了，刷新一下源再试".to_owned());
            return Task::none();
        };

        let root = manifest::default_plugin_root();
        self.installing = true;
        self.install_error = None;
        info!(
            plugin = item.id,
            url = item.download,
            "installing plugin from a source"
        );

        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || sources::install_entry(&item, &root))
                    .await
                    .map_err(|err| format!("安装线程异常：{err}"))?
                    .map_err(|err| format!("{err:#}"))
            },
            Message::InstallFinished,
        )
    }

    /// Two-step uninstall: the first message arms, the second deletes.
    fn uninstall_plugin(&mut self, index: usize) -> Task<Message> {
        if self.uninstalling != Some(index) {
            self.uninstalling = Some(index);
            return Task::none();
        }
        self.uninstalling = None;

        let Some(slot) = self.scheduler.get(index) else {
            return Task::none();
        };
        let id = slot.id().to_owned();

        match manifest::uninstall(&manifest::default_plugin_root(), &id) {
            Ok(()) => {
                info!(plugin = id, "plugin uninstalled");
                self.install_error = None;
                self.rescan_plugins();
            }
            Err(err) => {
                warn!(%err, plugin = id, "plugin uninstall failed");
                self.install_error = Some(format!("{err:#}"));
            }
        }
        Task::none()
    }

    /// Re-reads the plugin root, keeping enable state and reloading configs.
    pub fn rescan_plugins(&mut self) {
        let root = manifest::default_plugin_root();
        let plugins = match manifest::discover(&root) {
            Ok(plugins) => plugins,
            Err(err) => {
                warn!(%err, "plugin discovery failed");
                Vec::new()
            }
        };

        let was_enabled: Vec<(String, bool)> = self
            .scheduler
            .slots()
            .iter()
            .map(|slot| (slot.id().to_owned(), slot.enabled))
            .collect();

        let now = Instant::now();
        let mut scheduler = Scheduler::new(plugins, now);
        for index in 0..scheduler.slots().len() {
            let disabled = scheduler
                .get(index)
                .is_some_and(|slot| was_enabled.iter().any(|(id, on)| id == slot.id() && !*on));
            if disabled {
                scheduler.set_enabled(index, false, now);
            }
        }

        self.scheduler = scheduler;
        self.reload_configs();
        self.persist_toggles();

        // `selected` points into the old slot list.
        let last = self.scheduler.slots().len().saturating_sub(1);
        self.selected = self.selected.min(last);
        self.uninstalling = None;
        info!(
            plugins = self.scheduler.slots().len(),
            "plugin list rescanned"
        );
    }

    fn reload_configs(&mut self) {
        let mut configs = BTreeMap::new();
        for slot in self.scheduler.slots() {
            configs.insert(slot.id().to_owned(), load_config(&slot.plugin));
        }
        self.configs = configs;
    }

    fn persist_panels(&mut self) {
        self.cursors.resize(self.panels.panels.len(), 0);
        if let Err(err) = panels::save(&self.panels) {
            warn!(%err, "failed to persist panel layout");
        }
    }

    fn persist_sources(&mut self) {
        if let Err(err) = sources::save(&self.sources) {
            warn!(%err, "failed to persist plugin sources");
        }
    }

    /// 打开「添加源」dialog（和添加插件一样，输入框单独开窗）。
    fn open_source_dialog(&mut self) -> Task<Message> {
        if let Some(window) = self.source_dialog {
            return window::gain_focus(window);
        }

        let settings = window::Settings {
            size: Size::new(600.0, 320.0),
            min_size: Some(DIALOG_MIN_SIZE),
            decorations: false,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            exit_on_close_request: false,
            ..window::Settings::default()
        };

        let (id, open) = window::open(settings);
        self.source_dialog = Some(id);
        self.source_input.clear();
        info!(?id, "plugin source dialog opened");

        open.map(|_| Message::Tick)
    }

    /// 把输入框里的 URL 加进订阅列表，并立刻拉一次。
    fn add_source(&mut self) -> Task<Message> {
        let url = self.source_input.trim().to_owned();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            self.source_status = Some("源的地址要以 http:// 或 https:// 开头".to_owned());
            return Task::none();
        }
        if self.sources.contains(&url) {
            self.source_status = Some("这个源已经订阅过了".to_owned());
            return Task::none();
        }

        self.sources.add(url);
        self.persist_sources();
        info!(count = self.sources.sources.len(), "plugin source added");

        let dialog = self.source_dialog.take();
        let close = dialog.map_or_else(Task::none, close_window);

        Task::batch([close, self.refresh_sources()])
    }

    /// 源里可以安装的插件，给安装对话框的「源」下拉框用。
    ///
    /// 已安装的也列出来并标注：装过的东西仍然要看得到，否则"我明明订阅了却看不见"
    /// 比"重复安装"更让人困惑。
    pub fn source_options(&self) -> Vec<SourcePick> {
        let installed = self.installed_ids();

        self.sources
            .entries()
            .map(|(source, entry, item)| {
                let mut label = format!("{} {}", item.label(), item.version());
                if let Some(name) = &self.sources.sources[source].name {
                    label.push_str(&format!(" · {name}"));
                }
                if installed.contains(&item.id) {
                    label.push_str(" · 已安装");
                }

                SourcePick {
                    source,
                    entry,
                    label,
                }
            })
            .collect()
    }

    /// 已安装插件的 id 集合。
    pub fn installed_ids(&self) -> Vec<String> {
        self.scheduler
            .slots()
            .iter()
            .map(|slot| slot.id().to_owned())
            .collect()
    }

    /// 并发刷新所有启用的源（每个源一次 HTTP，一起丢给阻塞线程池）。
    fn refresh_sources(&mut self) -> Task<Message> {
        if self.source_busy {
            return Task::none();
        }

        let targets: Vec<(usize, String)> = self
            .sources
            .sources
            .iter()
            .enumerate()
            .filter(|(_, source)| source.enabled)
            .map(|(index, source)| (index, source.url.clone()))
            .collect();

        if targets.is_empty() {
            self.source_status = Some("还没有启用的插件源".to_owned());
            return Task::none();
        }

        self.source_busy = true;
        self.source_status = Some(format!("正在刷新 {} 个源…", targets.len()));

        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    targets
                        .into_iter()
                        .map(|(index, url)| {
                            let result = sources::fetch(&url).map_err(|err| format!("{err:#}"));
                            (index, result)
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default()
            },
            Message::SourcesRefreshed,
        )
    }

    fn apply_refreshed_sources(&mut self, results: Vec<RefreshOutcome>) -> Task<Message> {
        self.source_busy = false;

        let mut failed = Vec::new();
        let mut total = 0;

        for (index, result) in results {
            match result {
                Ok((name, plugins)) => {
                    total += plugins.len();
                    if let Some(source) = self.sources.sources.get_mut(index) {
                        if name.is_some() {
                            source.name = name;
                        }
                        source.plugins = plugins;
                        source.fetched = Some(logging::now_stamp());
                    }
                }
                Err(err) => failed.push(err),
            }
        }

        self.persist_sources();

        self.source_status = Some(if failed.is_empty() {
            format!("已刷新，共 {total} 个可安装插件")
        } else {
            format!(
                "{total} 个可安装插件；失败 {} 个：{}",
                failed.len(),
                failed.join("；")
            )
        });

        Task::none()
    }

    fn save_settings(&mut self) -> Task<Message> {
        let Some(slot) = self.scheduler.get(self.selected) else {
            return Task::none();
        };
        let plugin = slot.plugin.clone();
        let plugin_id = plugin.manifest.id.clone();

        let mut file =
            settings::read_settings(&settings::settings_path(&plugin_id)).unwrap_or_default();

        let credential_keys: Vec<String> = plugin
            .manifest
            .credentials
            .iter()
            .map(|spec| spec.key.clone())
            .collect();

        for (key, value) in self.draft.clone() {
            if credential_keys.contains(&key) {
                if value.is_empty() {
                    // Blank means "leave whatever is in the keychain alone".
                    continue;
                }
                if let Err(err) = self.credentials.set(&plugin_id, &key, &value) {
                    warn!(%err, plugin = plugin_id, key, "failed to store credential");
                }
            } else {
                file.config.insert(key, value);
            }
        }

        if let Err(err) = settings::write_settings(&settings::settings_path(&plugin_id), &file) {
            warn!(%err, plugin = plugin_id, "failed to persist settings");
            return Task::none();
        }

        self.configs.insert(plugin_id, load_config(&plugin));
        self.scheduler.force_all(Instant::now());

        // Settings live in their own window: close it after a successful save.
        self.close_settings()
    }

    /// Applies finished jobs to the scheduler.
    fn drain(&mut self, now: Instant) {
        let finished: Vec<JobResult> = {
            let Ok(mut inbox) = self.inbox.lock() else {
                return;
            };
            std::mem::take(&mut *inbox)
        };

        for job in finished {
            self.scheduler.complete(job.index, job.outcome, now);
        }
    }

    /// Starts a worker thread for every plugin whose trigger is due.
    fn pump(&mut self, now: Instant) {
        for index in self.scheduler.due(now) {
            self.dispatch(index);
        }
    }

    fn dispatch(&mut self, index: usize) {
        let Some(slot) = self.scheduler.get(index) else {
            return;
        };

        let plugin: LoadedPlugin = slot.plugin.clone();
        let config = self.configs.get(slot.id()).cloned().unwrap_or_default();
        let runtime = Arc::clone(&self.runtime);
        let credentials: Arc<dyn CredentialProvider> = settings::provider_of(&self.credentials);
        let inbox = Arc::clone(&self.inbox);

        // A dedicated thread per invocation: wasm calls are synchronous and a
        // store must never cross an await point.
        std::thread::Builder::new()
            .name(format!("plugin-{index}"))
            .spawn(move || {
                let outcome = runtime.invoke(&plugin, &config, credentials);
                if let Ok(mut inbox) = inbox.lock() {
                    inbox.push(JobResult { index, outcome });
                }
            })
            .ok();
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            iced::time::every(TICK).map(|_| Message::Tick),
            window::close_requests().map(Message::CloseRequested),
            // 只要几何变化。`window::events()` 会把每一帧的 `RedrawRequested`
            // 也塞进订阅通道，通道一满就刷 "TrySendError { kind: Full }"（日志
            // 里那一大片警告就是它），而且每个事件还要白白走一次 update。
            iced::event::listen_with(|event, _status, id| match event {
                // `position` is `None` on Wayland, where clients cannot know
                // where their window is; size is always reported.
                iced::event::Event::Window(window::Event::Opened { position, size }) => {
                    Some(Message::Geometry(id, position, Some(size)))
                }
                iced::event::Event::Window(window::Event::Moved(point)) => {
                    Some(Message::Geometry(id, Some(point), None))
                }
                iced::event::Event::Window(window::Event::Resized(size)) => {
                    Some(Message::Geometry(id, None, Some(size)))
                }
                _ => None,
            }),
        ];

        // While a manual move or resize is in flight, sample the pointer on a
        // timer: the position is read from the OS anyway, and a fixed ~120 Hz
        // cadence is smoother than whatever rate mouse events happen to arrive
        // at. Both subscriptions disappear as soon as the button comes up.
        if self.drag.is_some() || self.resize.is_some() {
            subscriptions.push(iced::time::every(POINTER_SAMPLE).map(|_| Message::PointerTick));
            subscriptions.push(iced::event::listen_with(
                |event, _status, _window| match event {
                    iced::event::Event::Mouse(mouse::Event::ButtonReleased(
                        mouse::Button::Left,
                    )) => Some(Message::DragEnded),
                    _ => None,
                },
            ));
        }

        Subscription::batch(subscriptions)
    }
}

/// Physical pixels -> iced's logical points.
fn logical(physical: Point, scale: f32) -> Point {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    Point::new(physical.x / scale, physical.y / scale)
}

/// 当前会话走 Wayland 吗？
///
/// 用环境变量判断而不是"试着做一下再看有没有生效"：winit 自己就是按
/// `WAYLAND_DISPLAY` 在这些后端之间选的，而 Wayland 与 X11 在"隐藏窗口"这件事上
/// 的能力差别是硬性的（Wayland 根本没有这个请求），提前知道才能选对做法。
fn wayland_session() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Window position after one cursor sample of a manual move.
///
/// `origin` is the window's current outer position, `from`/`to` are two
/// consecutive cursor samples; only their delta matters, so they may be in any
/// coordinate space as long as both come from the same one.
fn shift(origin: Point, from: Point, to: Point) -> Point {
    origin + (to - from)
}

/// Maps a panel layer onto the window level iced understands.
fn level_of(layer: PanelLayer) -> Level {
    match layer {
        PanelLayer::Top => Level::AlwaysOnTop,
        PanelLayer::Bottom => Level::AlwaysOnBottom,
    }
}

fn close_window<T>(window: window::Id) -> Task<T> {
    window::close(window)
}

/// Manifest defaults, overlaid with persisted (non-secret) values.
fn load_config(plugin: &LoadedPlugin) -> BTreeMap<String, String> {
    let mut values = plugin.manifest.config_defaults();
    if let Ok(file) = settings::read_settings(&settings::settings_path(&plugin.manifest.id)) {
        values.extend(file.config);
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_drag_accumulates_cursor_deltas() {
        let mut origin = Point::new(100.0, 200.0);
        let mut previous = Point::new(10.0, 10.0);

        for step in [Point::new(12.0, 15.0), Point::new(20.0, 30.0)] {
            origin = shift(origin, previous, step);
            previous = step;
        }

        // (2, 5) then (8, 15) → the window followed the pointer by (10, 20).
        assert_eq!(origin, Point::new(110.0, 220.0));
    }

    #[test]
    fn a_still_pointer_does_not_move_the_window() {
        let origin = Point::new(-40.0, 12.5);
        assert_eq!(
            shift(origin, Point::new(3.0, 4.0), Point::new(3.0, 4.0)),
            origin
        );
    }
}
