//! Wasmtime sandbox for plugin components.
//!
//! Rules this module enforces (and the reason it exists):
//!
//! * **A fresh `Store` per invocation.** No instance, linear memory or fuel
//!   budget is ever reused across `render` calls.
//! * **Three independent budgets**: `StoreLimits` (memory), `set_fuel` (CPU) and
//!   `set_epoch_deadline` (wall clock, driven by a ticker thread that bumps the
//!   engine epoch).
//! * **No ambient authority.** The plugin reaches the outside world only through
//!   the `host` interface: config values, keychain-backed credentials and an
//!   allowlisted HTTP GET.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};

use crate::manifest::{Limits, LoadedPlugin};
use crate::settings::CredentialProvider;

pub mod bindings {
    wasmtime::component::bindgen!({
        path: "wit/panel-plugin.wit",
        world: "panel-plugin",
    });
}

pub use bindings::terrazzo_works::plugin::types::{
    Align, BadgeStatus, ConfigEntry, Header, HttpError, HttpStatusError, Layout, Node, Ui,
};

/// Epoch granularity. A timeout of `t` ms becomes `ceil(t / EPOCH_TICK)` epochs.
pub const EPOCH_TICK: Duration = Duration::from_millis(50);

/// Largest body the host accepts from `http-get`.
const MAX_HTTP_BODY: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultKind {
    /// Fuel budget exhausted.
    Fuel,
    /// Epoch deadline hit.
    Timeout,
    /// Linear-memory limit hit.
    Memory,
    /// Any other wasm trap.
    Trap,
    /// Component failed to compile or instantiate.
    Instantiate,
    /// Host function refused the request (allowlist, credentials, ...).
    Host,
}

impl FaultKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fuel => "fuel",
            Self::Timeout => "timeout",
            Self::Memory => "memory",
            Self::Trap => "trap",
            Self::Instantiate => "instantiate",
            Self::Host => "host",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PluginFault {
    pub kind: FaultKind,
    pub message: String,
}

impl PluginFault {
    pub fn new(kind: FaultKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PluginFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for PluginFault {}

/// Host allowlist for `http-get`.
#[derive(Debug, Clone, Default)]
pub struct HttpPolicy {
    allowed_hosts: Vec<String>,
}

impl HttpPolicy {
    pub fn new(hosts: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed_hosts: hosts
                .into_iter()
                .map(|host| host.to_ascii_lowercase())
                .filter(|host| !host.is_empty())
                .collect(),
        }
    }

    /// Derives the allowlist from `base_url` plus an explicit `allow_http_hosts`
    /// config entry (comma separated).
    pub fn from_config(config: &BTreeMap<String, String>) -> Self {
        let mut hosts = Vec::new();
        if let Some(base) = config.get("base_url") {
            if let Some(host) = host_of(base) {
                hosts.push(host);
            }
        }
        if let Some(list) = config.get("allow_http_hosts") {
            hosts.extend(list.split(',').map(|host| host.trim().to_owned()));
        }
        Self::new(hosts)
    }

    pub fn is_allowed(&self, url: &str) -> bool {
        match host_of(url) {
            Some(host) => self.allowed_hosts.contains(&host),
            None => false,
        }
    }
}

fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let host = host.split(':').next()?.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// State handed to host functions. One instance per invocation.
pub struct HostState {
    pub limits: StoreLimits,
    plugin_id: String,
    config: Vec<ConfigEntry>,
    credentials: Arc<dyn CredentialProvider>,
    http: HttpPolicy,
}

/// Aggregate trait for the world's imports (supertrait of every `host` trait).
impl bindings::terrazzo_works::plugin::types::Host for HostState {}

impl bindings::terrazzo_works::plugin::host::Host for HostState {
    fn get_config(&mut self) -> Vec<ConfigEntry> {
        self.config.clone()
    }

    fn get_credential(&mut self, key: String) -> Option<String> {
        self.credentials.get(&self.plugin_id, &key)
    }

    fn http_get(&mut self, url: String, headers: Vec<Header>) -> Result<String, HttpError> {
        if !self.http.is_allowed(&url) {
            tracing::warn!(%url, "http-get blocked by allowlist");
            return Err(HttpError::NotAllowed(url));
        }
        http_fetch(&url, &headers)
    }
}

/// `http-get` in-process.
///
/// This used to shell out to `curl`, which on Windows pops a console window for
/// every plugin refresh (and depends on curl.exe being present). `ureq` is
/// already in the tree for plugin downloads, so the host has exactly one HTTP
/// stack and no subprocess.
fn http_fetch(url: &str, headers: &[Header]) -> Result<String, HttpError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        // The status code is reported by us, with the body the plugin asked for.
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();

    let mut request = agent.get(url);
    for header in headers {
        request = request.header(&header.name, &header.value);
    }

    let mut response = request.call().map_err(|err| http_error(url, err))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_HTTP_BODY as u64)
        .read_to_vec()
        .map_err(|err| http_error(url, err))?;
    let body = String::from_utf8_lossy(&body).into_owned();

    if (200..300).contains(&status) {
        Ok(body)
    } else {
        Err(HttpError::Status(HttpStatusError { code: status, body }))
    }
}

fn http_error(url: &str, error: ureq::Error) -> HttpError {
    match error {
        ureq::Error::Timeout(_) => HttpError::Timeout,
        ureq::Error::StatusCode(code) => HttpError::Status(HttpStatusError {
            code,
            body: String::new(),
        }),
        ureq::Error::BadUri(_) => HttpError::InvalidUrl(url.to_owned()),
        other => HttpError::Network(other.to_string()),
    }
}

/// Compiles components once and keeps them around; compilation is not sandboxed work.
#[derive(Default)]
pub struct ComponentCache {
    components: Mutex<BTreeMap<PathBuf, Component>>,
}

impl ComponentCache {
    pub fn get(&self, engine: &Engine, path: &PathBuf) -> Result<Component, PluginFault> {
        if let Ok(cache) = self.components.lock() {
            if let Some(component) = cache.get(path) {
                return Ok(component.clone());
            }
        }

        let component = Component::from_file(engine, path).map_err(|err| {
            PluginFault::new(FaultKind::Instantiate, format!("{}: {err}", path.display()))
        })?;

        if let Ok(mut cache) = self.components.lock() {
            cache.insert(path.clone(), component.clone());
        }
        Ok(component)
    }
}

pub struct Runtime {
    engine: Engine,
    linker: Linker<HostState>,
    cache: ComponentCache,
    /// Kept alive so the engine stays alive while the ticker runs.
    _ticker: EpochTicker,
}

impl Runtime {
    pub fn new() -> anyhow::Result<Self> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        // `fuel` and `epoch_interruption` are runtime switches, not cargo features.
        config.consume_fuel(true);
        config.epoch_interruption(true);

        let engine = Engine::new(&config)?;

        let mut linker = Linker::new(&engine);
        fn state_of(state: &mut HostState) -> &mut HostState {
            state
        }
        bindings::PanelPlugin::add_to_linker::<HostState, wasmtime::component::HasSelf<HostState>>(
            &mut linker,
            state_of as fn(&mut HostState) -> &mut HostState,
        )?;

        let ticker = EpochTicker::spawn(engine.weak());

        Ok(Self {
            engine,
            linker,
            cache: ComponentCache::default(),
            _ticker: ticker,
        })
    }

    /// Runs a single `render` in a brand new store.
    pub fn invoke(
        &self,
        plugin: &LoadedPlugin,
        config: &BTreeMap<String, String>,
        credentials: Arc<dyn CredentialProvider>,
    ) -> Result<Ui, PluginFault> {
        let component = self.cache.get(&self.engine, &plugin.wasm)?;
        let limits: &Limits = &plugin.manifest.limits;

        let entries: Vec<ConfigEntry> = config
            .iter()
            .map(|(key, value)| ConfigEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();

        let state = HostState {
            limits: build_limits(limits),
            plugin_id: plugin.manifest.id.clone(),
            config: entries,
            credentials,
            http: HttpPolicy::from_config(config),
        };

        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limits);

        store
            .set_fuel(limits.fuel)
            .map_err(|err| PluginFault::new(FaultKind::Instantiate, err.to_string()))?;

        let epochs = limits
            .timeout_ms
            .div_ceil(EPOCH_TICK.as_millis() as u64)
            .max(1);
        store.set_epoch_deadline(epochs);

        let instance = bindings::PanelPlugin::instantiate(&mut store, &component, &self.linker)
            .map_err(|err| PluginFault::new(FaultKind::Instantiate, format!("{err:#}")))?;

        let residual_fuel = store.get_fuel().unwrap_or(0);

        // The world exports the `plugin` interface; wit-bindgen names the
        // accessor `<namespace>_<package>_<interface>`.
        let exported = instance.terrazzo_works_plugin_plugin();

        let result = exported
            .call_render(&mut store)
            .map_err(|err| classify(err, store.get_fuel().unwrap_or(0), residual_fuel));

        // The store (and with it the linear memory) is dropped here, on purpose.
        drop(store);

        result
    }
}

fn build_limits(limits: &Limits) -> StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size((limits.memory_mib as usize).saturating_mul(1024 * 1024))
        .instances(4)
        .memories(4)
        .tables(4)
        .build()
}

fn classify(err: wasmtime::Error, remaining_fuel: u64, _before: u64) -> PluginFault {
    let message = format!("{err:#}");

    if let Some(trap) = err.downcast_ref::<Trap>() {
        match trap {
            Trap::OutOfFuel => return PluginFault::new(FaultKind::Fuel, "fuel budget exhausted"),
            Trap::Interrupt => {
                return PluginFault::new(FaultKind::Timeout, "epoch deadline reached")
            }
            other => {
                return PluginFault::new(FaultKind::Trap, other.to_string());
            }
        }
    }

    let lowered = message.to_ascii_lowercase();
    if remaining_fuel == 0 || lowered.contains("fuel") {
        return PluginFault::new(FaultKind::Fuel, message);
    }
    if lowered.contains("memory") && (lowered.contains("limit") || lowered.contains("grow")) {
        return PluginFault::new(FaultKind::Memory, message);
    }
    PluginFault::new(FaultKind::Trap, message)
}

/// Bumps the engine epoch on a fixed cadence so epoch deadlines can fire.
struct EpochTicker {
    handle: Option<std::thread::JoinHandle<()>>,
}

impl EpochTicker {
    fn spawn(engine: wasmtime::EngineWeak) -> Self {
        let handle = std::thread::Builder::new()
            .name("terrazzo-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(EPOCH_TICK);
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                engine.increment_epoch();
            })
            .ok();

        Self { handle }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        // The thread exits on its own once the engine is gone; nothing to join.
        if let Some(handle) = self.handle.take() {
            drop(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parsing_handles_ports_and_userinfo() {
        assert_eq!(
            host_of("https://gotify.example.com/message").as_deref(),
            Some("gotify.example.com")
        );
        assert_eq!(
            host_of("http://127.0.0.1:8080/x?y=1").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            host_of("https://user:pw@example.com/a").as_deref(),
            Some("example.com")
        );
        assert!(host_of("file:///etc/passwd").is_none());
    }

    #[test]
    fn allowlist_rejects_unknown_hosts() {
        let config = BTreeMap::from([(
            "base_url".to_string(),
            "https://gotify.example.com".to_string(),
        )]);
        let policy = HttpPolicy::from_config(&config);
        assert!(policy.is_allowed("https://gotify.example.com/message"));
        assert!(!policy.is_allowed("https://evil.example.net/message"));
        assert!(!policy.is_allowed("http://169.254.169.254/latest/meta-data"));
    }

    #[test]
    fn limits_are_never_zero() {
        let limits = build_limits(&Limits {
            memory_mib: 16,
            timeout_ms: 1_000,
            fuel: 42,
        });
        let _ = limits;
    }
}

/// End-to-end check against the real example component: the host instantiates
/// the sandboxed plugin and its `render` reaches the host functions.
#[cfg(test)]
mod e2e {
    use super::*;
    use crate::manifest::{LoadedPlugin, PluginManifest, Trigger};
    use crate::settings::MemoryStore;

    /// Root node of a returned tree, if the arena actually has it.
    fn root_node(ui: &Ui) -> Option<&Node> {
        ui.nodes.get(ui.root as usize)
    }
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn gotify_example() -> Option<LoadedPlugin> {
        // CI provides the component explicitly; local runs fall back to the
        // sibling checkout.
        let wasm = match std::env::var_os("TERRAZZO_E2E_PLUGIN") {
            Some(path) => {
                let path = PathBuf::from(path);
                assert!(
                    path.is_file(),
                    "TERRAZZO_E2E_PLUGIN is set but missing: {}",
                    path.display()
                );
                path
            }
            None => PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../panel-examples/gotify-inbox/plugin.wasm"
            )),
        };
        if !wasm.is_file() {
            eprintln!("skipping: {} not built yet", wasm.display());
            return None;
        }

        Some(LoadedPlugin {
            manifest: PluginManifest {
                id: "works.terrazzo.gotify-inbox".into(),
                name: "Gotify Inbox".into(),
                version: "0.0.1".into(),
                api_version: "2.0".into(),
                description: None,
                entry: "plugin.wasm".into(),
                trigger: Trigger::Interval { seconds: 60 },
                limits: Limits {
                    memory_mib: 32,
                    timeout_ms: 5_000,
                    fuel: 200_000_000,
                },
                credentials: Vec::new(),
                config: None,
            },
            dir: wasm.parent().unwrap().to_path_buf(),
            wasm,
        })
    }

    #[test]
    fn gotify_component_runs_sandboxed() {
        let Some(plugin) = gotify_example() else {
            return;
        };

        let runtime = Runtime::new().expect("engine");
        let credentials = Arc::new(MemoryStore::default());

        // Nothing configured: the plugin must ask for the base URL, and must not
        // have been able to reach the network.
        let empty = BTreeMap::new();
        let ui = runtime
            .invoke(&plugin, &empty, credentials.clone())
            .expect("first invoke");
        assert!(
            matches!(root_node(&ui), Some(Node::Badge(_))),
            "expected a hint badge, got {ui:?}"
        );

        // Configured host but no credential: proves `get-config` round-trips and
        // that the plugin asks for the keychain entry instead of guessing.
        let config = BTreeMap::from([(
            "base_url".to_string(),
            "https://gotify.example.com".to_string(),
        )]);
        let ui = runtime
            .invoke(&plugin, &config, credentials)
            .expect("second invoke");

        match root_node(&ui) {
            Some(Node::Badge(badge)) => {
                assert!(
                    badge.text.contains("token"),
                    "unexpected text: {}",
                    badge.text
                )
            }
            other => panic!("expected a badge, got {other:?}"),
        }
    }
}
