//! Terrazzo Panel — host entry point: transparent panel shell + plugin runtime.
//!
//! The app owns three things: the [`Scheduler`] (when to run which plugin), the
//! [`Runtime`] (how to run it safely) and the settings state. Widget construction
//! lives exclusively in [`renderer`].

mod manifest;
mod panels;
mod renderer;
mod runtime;
mod scheduler;
mod settings;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::window::{self, Direction, Level, Mode, Position};
use iced::{exit, Color, Point, Size, Subscription, Task, Theme};
use tracing::{info, warn};

use crate::manifest::LoadedPlugin;
use crate::panels::{PanelSpec, PanelsConfig};
use crate::runtime::{DisplayBlock, PluginFault, Runtime};
use crate::scheduler::Scheduler;
use crate::settings::{CredentialProvider, CredentialStore};

const TICK: Duration = Duration::from_millis(100);

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "panel_host=info,warn".into()),
        )
        .init();

    iced::daemon(App::boot, App::update, view)
        .title("Terrazzo Panel")
        .theme(Theme::Dark)
        .style(|_: &App, _: &Theme| iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: Color::WHITE,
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
    outcome: Result<Vec<DisplayBlock>, PluginFault>,
}

pub struct App {
    pub scheduler: Scheduler,
    /// Plugin targeted by the settings popup.
    pub selected: usize,
    /// Editable copy of the selected plugin's config + credential fields.
    pub draft: BTreeMap<String, String>,
    /// The management window: plugins, panels, mounting. Closing it quits.
    pub main_window: Option<window::Id>,
    /// The per-plugin settings popup.
    pub settings: Option<window::Id>,
    /// Panel id -> its mounted desktop window.
    pub mounted: Vec<(String, window::Id)>,
    /// Desktop panels currently in edit mode (drag / resize / opacity).
    pub editing: Vec<window::Id>,
    /// Panels; each one is an independent desktop window.
    pub panels: PanelsConfig,
    /// Registered panel kinds. Extending the host with a new panel type means
    /// implementing `panels::PanelKind` and registering it here — nothing else.
    pub kinds: panels::Kinds,
    /// Whether the "new panel" kind picker is open.
    pub adding_panel: bool,
    /// Rotation cursor per panel.
    pub cursors: Vec<usize>,
    next_rotation: Instant,
    configs: BTreeMap<String, BTreeMap<String, String>>,
    runtime: Arc<Runtime>,
    credentials: Arc<dyn CredentialStore>,
    inbox: Arc<Mutex<Vec<JobResult>>>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    Refresh,
    ToggleEdit(window::Id),
    DragPanel(window::Id),
    ResizePanel(window::Id, Direction),
    OpacityChanged(window::Id, f32),
    ToggleMount(usize),
    TogglePanelPlugin(usize, String),
    StartAddPanel,
    CancelAddPanel,
    CreatePanel(String),
    SetPanelKind(usize, String),
    RemovePanel(usize),
    TogglePlugin(usize),
    OpenSettingsFor(usize),
    CloseSettings,
    FieldChanged(String, String),
    SaveSettings,
    WindowMoved(window::Id, Point),
    WindowResized(window::Id, Size),
    /// Minimize a window (panel or management).
    Minimize(window::Id),
    MinimizeAllPanels,
    /// Hide/show every mounted panel without unmounting it.
    SetPanelsHidden(bool),
    CloseAllPanels,
    Quit,
    CloseRequested(window::Id),
    Ignored,
}

impl App {
    /// Creates the state, discovers plugins and opens the panel window.
    ///
    /// `transparent` + `decorations: false` give the borderless, chrome-less
    /// panel surface; `Level::AlwaysOnTop` keeps it floating above other windows.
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

        let panel_config = panels::load();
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

        let mut app = App {
            scheduler,
            selected: 0,
            draft: BTreeMap::new(),
            main_window: None,
            settings: None,
            mounted: Vec::new(),
            editing: Vec::new(),
            panels: panel_config,
            kinds: panels::Kinds::builtin(),
            adding_panel: false,
            cursors,
            next_rotation,
            configs,
            runtime,
            credentials: Arc::from(settings::open_credential_store()),
            inbox: Arc::new(Mutex::new(Vec::new())),
        };
        app.pump(now);

        // The management window is the app's home.
        let manager = window::Settings {
            size: Size::new(960.0, 700.0),
            min_size: Some(Size::new(680.0, 440.0)),
            decorations: true,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            ..window::Settings::default()
        };
        let (main_id, open_main) = window::open(manager);
        app.main_window = Some(main_id);
        info!(?main_id, "management window opened");

        let mut tasks = vec![open_main.map(|_| Message::Tick)];

        // Re-mount the desktop panels that were open last time.
        for index in 0..app.panels.panels.len() {
            if app.panels.panels[index].mounted {
                tasks.push(app.mount_panel(index));
            }
        }

        (app, Task::batch(tasks))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Ignored => Task::none(),
            Message::Tick => {
                let now = Instant::now();
                self.drain(now);
                self.pump(now);
                self.rotate(now);
                Task::none()
            }
            Message::Refresh => {
                self.scheduler.force_all(Instant::now());
                Task::none()
            }
            Message::ToggleEdit(window) => {
                if let Some(position) = self.editing.iter().position(|id| *id == window) {
                    self.editing.remove(position);
                } else {
                    self.editing.push(window);
                }
                Task::none()
            }
            Message::DragPanel(window) => window::drag(window),
            Message::ResizePanel(window, direction) => window::drag_resize(window, direction),
            Message::OpacityChanged(window, opacity) => {
                if let Some(index) = self.panel_for_window(window) {
                    if let Some(panel) = self.panels.panels.get_mut(index) {
                        panel.opacity = opacity.clamp(PanelSpec::MIN_OPACITY, 1.0);
                    }
                    self.persist_panels();
                }
                Task::none()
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
            Message::StartAddPanel => {
                self.adding_panel = true;
                Task::none()
            }
            Message::CancelAddPanel => {
                self.adding_panel = false;
                Task::none()
            }
            Message::CreatePanel(kind) => {
                let name = format!("面板 {}", self.panels.panels.len() + 1);
                self.panels.create(&kind, name);
                self.cursors.push(0);
                self.adding_panel = false;
                self.persist_panels();

                // A panel you just created is meant to be seen.
                let index = self.panels.panels.len() - 1;
                self.mount_panel(index)
            }
            Message::SetPanelKind(index, kind) => {
                if let Some(panel) = self.panels.panels.get_mut(index) {
                    panel.kind = kind;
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
            Message::WindowMoved(window, point) => {
                if let Some(index) = self.panel_for_window(window) {
                    if let Some(panel) = self.panels.panels.get_mut(index) {
                        panel.x = Some(point.x);
                        panel.y = Some(point.y);
                    }
                    self.persist_panels();
                }
                Task::none()
            }
            Message::WindowResized(window, size) => {
                if let Some(index) = self.panel_for_window(window) {
                    if let Some(panel) = self.panels.panels.get_mut(index) {
                        panel.width = size.width;
                        panel.height = size.height;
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
            Message::MinimizeAllPanels => self.minimize_all_panels(),
            Message::SetPanelsHidden(hidden) => self.set_panels_hidden(hidden),
            Message::CloseAllPanels => self.close_all_panels(),
            Message::Quit => exit(),
            Message::CloseRequested(window) => {
                if Some(window) == self.main_window {
                    info!("management window closed, shutting down");
                    return exit();
                }

                if Some(window) == self.settings {
                    self.settings = None;
                    self.draft.clear();
                    return close_window(window);
                }

                if let Some(index) = self.panel_for_window(window) {
                    if let Some(panel) = self.panels.panels.get_mut(index) {
                        panel.mounted = false;
                    }
                    self.mounted.retain(|(_, id)| *id != window);
                    self.editing.retain(|id| *id != window);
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
            level: Level::AlwaysOnTop,
            ..window::Settings::default()
        };

        let (id, open) = window::open(settings);
        self.mounted.push((panel.id.clone(), id));
        if let Some(slot) = self.panels.panels.get_mut(index) {
            slot.mounted = true;
        }
        self.persist_panels();

        info!(?id, panel = panel.id, "panel mounted");
        open.map(|_| Message::Tick)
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
        if self.panels.panels.len() <= 1 || index >= self.panels.panels.len() {
            return Task::none();
        }

        let window = self.panel_window(&self.panels.panels[index].id);
        self.panels.panels.remove(index);
        if index < self.cursors.len() {
            self.cursors.remove(index);
        }
        if let Some(window) = window {
            self.mounted.retain(|(_, id)| *id != window);
            self.editing.retain(|id| *id != window);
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
            min_size: Some(Size::new(380.0, 320.0)),
            decorations: true,
            transparent: true,
            resizable: true,
            level: Level::Normal,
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

        if panel.plugins.is_empty() {
            slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.enabled)
                .map(|(index, _)| index)
                .collect()
        } else {
            panel
                .plugins
                .iter()
                .filter_map(|id| slots.iter().position(|slot| slot.id() == id))
                .collect()
        }
    }

    /// Minimizes every mounted panel window.
    fn minimize_all_panels(&mut self) -> Task<Message> {
        let windows: Vec<window::Id> = self.mounted.iter().map(|(_, window)| *window).collect();
        Task::batch(
            windows
                .into_iter()
                .map(|window| window::minimize(window, true)),
        )
    }

    /// Hides or re-shows every mounted panel without changing `mounted`.
    fn set_panels_hidden(&mut self, hidden: bool) -> Task<Message> {
        let mode = if hidden { Mode::Hidden } else { Mode::Windowed };
        let windows: Vec<window::Id> = self.mounted.iter().map(|(_, window)| *window).collect();
        Task::batch(
            windows
                .into_iter()
                .map(move |window| window::set_mode(window, mode)),
        )
    }

    /// Closes every panel window; the panels themselves stay configured.
    fn close_all_panels(&mut self) -> Task<Message> {
        let windows: Vec<window::Id> = self.mounted.drain(..).map(|(_, window)| window).collect();
        for panel in &mut self.panels.panels {
            panel.mounted = false;
        }
        self.editing.clear();
        self.persist_panels();
        info!(count = windows.len(), "all panels unmounted");
        Task::batch(windows.into_iter().map(close_window::<Message>))
    }

    fn persist_panels(&mut self) {
        self.cursors.resize(self.panels.panels.len(), 0);
        if let Err(err) = panels::save(&self.panels) {
            warn!(%err, "failed to persist panel layout");
        }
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
        Subscription::batch([
            iced::time::every(TICK).map(|_| Message::Tick),
            window::close_requests().map(Message::CloseRequested),
            window::events().map(|(id, event)| match event {
                window::Event::Moved(point) => Message::WindowMoved(id, point),
                window::Event::Resized(size) => Message::WindowResized(id, size),
                _ => Message::Ignored,
            }),
        ])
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
