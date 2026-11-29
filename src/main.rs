//! Terrazzo Panel — host entry point: transparent panel shell + plugin runtime.
//!
//! The app owns three things: the [`Scheduler`] (when to run which plugin), the
//! [`Runtime`] (how to run it safely) and the settings state. Widget construction
//! lives exclusively in [`renderer`].

mod manifest;
mod renderer;
mod runtime;
mod scheduler;
mod settings;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::window::{self, Level};
use iced::{exit, Color, Size, Subscription, Task, Theme};
use tracing::{info, warn};

use crate::manifest::LoadedPlugin;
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
fn view<'a>(app: &'a App, _window: window::Id) -> iced::Element<'a, Message> {
    renderer::view(app)
}

/// Result produced by a worker thread.
struct JobResult {
    index: usize,
    outcome: Result<Vec<DisplayBlock>, PluginFault>,
}

pub struct App {
    pub scheduler: Scheduler,
    pub selected: usize,
    pub settings_open: bool,
    /// Editable copy of the current plugin's config + credential fields.
    pub draft: BTreeMap<String, String>,
    configs: BTreeMap<String, BTreeMap<String, String>>,
    runtime: Arc<Runtime>,
    credentials: Arc<dyn CredentialStore>,
    inbox: Arc<Mutex<Vec<JobResult>>>,
    #[allow(dead_code)]
    panel: Option<window::Id>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    Refresh,
    SelectPlugin(usize),
    ToggleSettings,
    FieldChanged(String, String),
    SaveSettings,
    PanelCloseRequested,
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

        let now = Instant::now();
        let mut app = App {
            scheduler: Scheduler::new(plugins, now),
            selected: 0,
            settings_open: false,
            draft: BTreeMap::new(),
            configs,
            runtime,
            credentials: Arc::from(settings::open_credential_store()),
            inbox: Arc::new(Mutex::new(Vec::new())),
            panel: None,
        };
        app.pump(now);

        let settings = window::Settings {
            size: Size::new(380.0, 520.0),
            min_size: Some(Size::new(280.0, 220.0)),
            decorations: false,
            transparent: true,
            resizable: true,
            level: Level::AlwaysOnTop,
            ..window::Settings::default()
        };
        let (id, open) = window::open(settings);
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
            Message::Tick => {
                let now = Instant::now();
                self.drain(now);
                self.pump(now);
                Task::none()
            }
            Message::Refresh => {
                self.scheduler.force_all(Instant::now());
                Task::none()
            }
            Message::SelectPlugin(index) => {
                if index < self.scheduler.slots().len() {
                    self.selected = index;
                    self.settings_open = false;
                }
                Task::none()
            }
            Message::ToggleSettings => {
                if self.settings_open {
                    self.settings_open = false;
                } else {
                    self.open_settings();
                }
                Task::none()
            }
            Message::FieldChanged(key, value) => {
                self.draft.insert(key, value);
                Task::none()
            }
            Message::SaveSettings => {
                self.save_settings();
                Task::none()
            }
            Message::PanelCloseRequested => {
                info!("panel close requested, shutting down");
                exit()
            }
        }
    }

    fn open_settings(&mut self) {
        let Some(slot) = self.scheduler.get(self.selected) else {
            return;
        };
        let config = self.configs.get(slot.id()).cloned().unwrap_or_default();
        self.draft = config;
        self.settings_open = true;
    }

    fn save_settings(&mut self) {
        let Some(slot) = self.scheduler.get(self.selected) else {
            return;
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
            return;
        }

        self.configs.insert(plugin_id, load_config(&plugin));
        self.settings_open = false;
        self.scheduler.force_all(Instant::now());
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
            window::close_requests().map(|_| Message::PanelCloseRequested),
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
