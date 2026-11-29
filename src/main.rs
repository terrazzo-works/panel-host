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

use iced::window::{self, Direction, Level, Position};
use iced::{exit, Color, Point, Size, Subscription, Task, Theme};
use tracing::{info, warn};

use crate::manifest::LoadedPlugin;
use crate::panels::{Layout, PanelsConfig};
use crate::runtime::{DisplayBlock, PluginFault, Runtime};
use crate::scheduler::Scheduler;
use crate::settings::{CredentialProvider, CredentialStore, PanelPrefs};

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
    pub selected: usize,
    /// Layout + appearance preferences, persisted to `~/.config/terrazzo/panel.json`.
    pub prefs: PanelPrefs,
    /// Edit mode exposes the drag / resize / opacity affordances.
    pub editing: bool,
    /// Editable copy of the current plugin's config + credential fields.
    pub draft: BTreeMap<String, String>,
    pub panel: Option<window::Id>,
    /// The settings popup, when open. Settings never share the panel surface.
    pub settings: Option<window::Id>,
    /// The plugin manager popup, when open.
    pub manager: Option<window::Id>,
    /// The panel manager popup, when open.
    pub panels_window: Option<window::Id>,
    /// Panel layout and per-panel plugin selection.
    pub panels: PanelsConfig,
    /// Rotation cursor per panel (index into that panel's plugin list).
    pub cursors: Vec<usize>,
    /// Rotation cursor for the carousel layout (index into the flattened slides).
    pub surface_cursor: usize,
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
    ToggleEditMode,
    DragPanel,
    ResizePanel(Direction),
    OpacityChanged(f32),
    OpenSettings,
    CloseSettings,
    OpenManager,
    CloseManager,
    OpenPanels,
    ClosePanels,
    SetLayout(Layout),
    TogglePanelCarousel(usize),
    TogglePanelPlugin(usize, String),
    AddPanel,
    RemovePanel(usize),
    TogglePlugin(usize),
    OpenSettingsFor(usize),
    FieldChanged(String, String),
    SaveSettings,
    WindowMoved(window::Id, Point),
    WindowResized(window::Id, Size),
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

        let prefs = settings::load_panel_prefs();
        let panel_layout = panels::load();
        let cursors = vec![0; panel_layout.panels.len()];

        let now = Instant::now();
        let next_rotation = now + Duration::from_secs(panel_layout.rotation_secs);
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
            prefs: prefs.clone(),
            editing: false,
            draft: BTreeMap::new(),
            panel: None,
            settings: None,
            manager: None,
            panels_window: None,
            panels: panel_layout,
            cursors,
            surface_cursor: 0,
            next_rotation,
            configs,
            runtime,
            credentials: Arc::from(settings::open_credential_store()),
            inbox: Arc::new(Mutex::new(Vec::new())),
        };
        app.pump(now);

        let panel_settings = window::Settings {
            size: Size::new(prefs.width, prefs.height),
            min_size: Some(Size::new(240.0, 180.0)),
            position: match (prefs.x, prefs.y) {
                (Some(x), Some(y)) => Position::Specific(Point::new(x, y)),
                _ => Position::Default,
            },
            decorations: false,
            transparent: true,
            resizable: true,
            level: Level::AlwaysOnTop,
            ..window::Settings::default()
        };
        let (id, open) = window::open(panel_settings);
        app.panel = Some(id);

        (
            app,
            open.map(|id| {
                info!(?id, "panel window opened");
                Message::Tick
            }),
        )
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
            Message::ToggleEditMode => {
                self.editing = !self.editing;
                info!(editing = self.editing, "edit mode toggled");
                Task::none()
            }
            Message::DragPanel => match self.panel {
                Some(id) => window::drag(id),
                None => Task::none(),
            },
            Message::ResizePanel(direction) => match self.panel {
                Some(id) => window::drag_resize(id, direction),
                None => Task::none(),
            },
            Message::OpacityChanged(opacity) => {
                self.prefs.opacity = opacity.clamp(PanelPrefs::MIN_OPACITY, 1.0);
                self.persist_prefs();
                Task::none()
            }
            Message::OpenSettings => self.open_settings(),
            Message::CloseSettings => self.close_settings(),
            Message::OpenManager => self.open_manager(),
            Message::CloseManager => self.close_manager(),
            Message::OpenPanels => self.open_panels_window(),
            Message::ClosePanels => self.close_panels_window(),
            Message::SetLayout(layout) => {
                self.panels.layout = layout;
                self.persist_panels();
                Task::none()
            }
            Message::TogglePanelCarousel(index) => {
                if let Some(panel) = self.panels.panels.get_mut(index) {
                    panel.carousel = !panel.carousel;
                }
                self.persist_panels();
                Task::none()
            }
            Message::TogglePanelPlugin(index, plugin_id) => {
                self.panels.toggle_plugin(index, &plugin_id);
                self.persist_panels();
                Task::none()
            }
            Message::AddPanel => {
                let name = format!("面板 {}", self.panels.panels.len() + 1);
                self.panels.panels.push(panels::PanelSpec::new(name));
                self.cursors.push(0);
                self.persist_panels();
                Task::none()
            }
            Message::RemovePanel(index) => {
                if self.panels.panels.len() > 1 && index < self.panels.panels.len() {
                    self.panels.panels.remove(index);
                    if index < self.cursors.len() {
                        self.cursors.remove(index);
                    }
                    self.persist_panels();
                }
                Task::none()
            }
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
            Message::WindowMoved(id, point) => {
                if Some(id) == self.panel {
                    self.prefs.x = Some(point.x);
                    self.prefs.y = Some(point.y);
                    self.persist_prefs();
                }
                Task::none()
            }
            Message::WindowResized(id, size) => {
                if Some(id) == self.panel {
                    self.prefs.width = size.width;
                    self.prefs.height = size.height;
                    self.persist_prefs();
                }
                Task::none()
            }
            Message::FieldChanged(key, value) => {
                self.draft.insert(key, value);
                Task::none()
            }
            Message::SaveSettings => self.save_settings(),
            Message::CloseRequested(id) => {
                if Some(id) == self.panel {
                    info!("panel closed, shutting down");
                    exit()
                } else {
                    if Some(id) == self.settings {
                        self.settings = None;
                        self.draft.clear();
                    }
                    if Some(id) == self.manager {
                        self.manager = None;
                    }
                    if Some(id) == self.panels_window {
                        self.panels_window = None;
                    }
                    window::close(id)
                }
            }
        }
    }

    fn persist_prefs(&self) {
        if let Err(err) = settings::save_panel_prefs(&self.prefs) {
            warn!(%err, "failed to persist panel preferences");
        }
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

    /// Opens the plugin manager popup: enable/disable, per-plugin settings.
    fn open_manager(&mut self) -> Task<Message> {
        if self.manager.is_some() {
            return Task::none();
        }

        let popup = window::Settings {
            size: Size::new(560.0, 520.0),
            min_size: Some(Size::new(460.0, 320.0)),
            decorations: true,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            ..window::Settings::default()
        };

        let (id, open) = window::open(popup);
        self.manager = Some(id);
        info!(?id, "plugin manager opened");

        open.map(|_| Message::Tick)
    }

    fn close_manager(&mut self) -> Task<Message> {
        match self.manager.take() {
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

    /// Advances every carousel on its own cadence.
    fn rotate(&mut self, now: Instant) {
        if now < self.next_rotation {
            return;
        }
        self.next_rotation = now + Duration::from_secs(self.panels.rotation_secs);
        self.surface_cursor = self.surface_cursor.wrapping_add(1);

        if self.panels.layout != Layout::Tiled {
            return;
        }

        let counts: Vec<usize> = self
            .panels
            .panels
            .iter()
            .map(|panel| {
                if panel.carousel {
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

    /// Flattened `(panel, plugin)` list used by the carousel layout.
    pub fn slides(&self) -> Vec<(usize, usize)> {
        self.panels
            .panels
            .iter()
            .enumerate()
            .flat_map(|(index, panel)| {
                self.panel_plugins(panel)
                    .into_iter()
                    .map(move |plugin| (index, plugin))
            })
            .collect()
    }

    fn open_panels_window(&mut self) -> Task<Message> {
        if self.panels_window.is_some() {
            return Task::none();
        }

        let popup = window::Settings {
            size: Size::new(620.0, 560.0),
            min_size: Some(Size::new(480.0, 340.0)),
            decorations: true,
            transparent: true,
            resizable: true,
            level: Level::Normal,
            ..window::Settings::default()
        };

        let (id, open) = window::open(popup);
        self.panels_window = Some(id);
        info!(?id, "panel manager opened");

        open.map(|_| Message::Tick)
    }

    fn close_panels_window(&mut self) -> Task<Message> {
        match self.panels_window.take() {
            Some(id) => window::close(id),
            None => Task::none(),
        }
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

/// Manifest defaults, overlaid with persisted (non-secret) values.
fn load_config(plugin: &LoadedPlugin) -> BTreeMap<String, String> {
    let mut values = plugin.manifest.config_defaults();
    if let Ok(file) = settings::read_settings(&settings::settings_path(&plugin.manifest.id)) {
        values.extend(file.config);
    }
    values
}
