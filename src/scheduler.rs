//! Plugin scheduling: `Unloaded -> Running -> Idle -> Faulted` with backoff.
//!
//! The scheduler is pure state — it never touches wasm or the UI. `due()` hands
//! out work items, `complete()` records the outcome; the caller (the app) drives
//! both from a tick.

use std::time::{Duration, Instant};

use crate::manifest::{LoadedPlugin, Trigger};
use crate::runtime::{PluginFault, Ui};

/// Base delay used by the exponential backoff after a fault.
const BACKOFF_BASE: Duration = Duration::from_secs(1);
/// Upper bound for the backoff delay.
const BACKOFF_CAP: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginState {
    /// Manifest known, component not yet run in this session.
    Unloaded,
    /// A `render` call is in flight.
    Running,
    /// Last call succeeded; waiting for the next trigger.
    Idle,
    /// Last call failed; waiting for the backoff timer.
    Faulted,
}

impl PluginState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unloaded => "unloaded",
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Faulted => "faulted",
        }
    }
}

#[derive(Debug)]
pub struct PluginSlot {
    pub plugin: LoadedPlugin,
    /// Disabled plugins keep their manifest, config and credentials but are
    /// never scheduled and hold no rendered output.
    pub enabled: bool,
    pub state: PluginState,
    /// Latest rendered UI tree; `None` until the first successful call.
    pub ui: Option<Ui>,
    pub error: Option<String>,
    pub failures: u32,
    pub last_run: Option<Instant>,
    /// `None` means the plugin is not armed: it only runs when explicitly
    /// re-armed (`on_visible` triggers, or a manual refresh).
    next_due: Option<Instant>,
}

impl PluginSlot {
    pub fn new(plugin: LoadedPlugin, now: Instant) -> Self {
        Self {
            plugin,
            enabled: true,
            state: PluginState::Unloaded,
            ui: None,
            error: None,
            failures: 0,
            last_run: None,
            next_due: Some(now),
        }
    }

    pub fn id(&self) -> &str {
        &self.plugin.manifest.id
    }

    pub fn display_name(&self) -> &str {
        &self.plugin.manifest.name
    }

    fn backoff(&self) -> Duration {
        let exponent = self.failures.saturating_sub(1).min(16);
        BACKOFF_BASE
            .saturating_mul(1u32 << exponent)
            .min(BACKOFF_CAP)
    }
}

#[derive(Debug, Default)]
pub struct Scheduler {
    slots: Vec<PluginSlot>,
}

impl Scheduler {
    pub fn new(plugins: Vec<LoadedPlugin>, now: Instant) -> Self {
        Self {
            slots: plugins
                .into_iter()
                .map(|plugin| PluginSlot::new(plugin, now))
                .collect(),
        }
    }

    pub fn slots(&self) -> &[PluginSlot] {
        &self.slots
    }

    pub fn get(&self, index: usize) -> Option<&PluginSlot> {
        self.slots.get(index)
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Indices whose trigger has come due. They are marked `Running`.
    pub fn due(&mut self, now: Instant) -> Vec<usize> {
        let mut due = Vec::new();
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if !slot.enabled || matches!(slot.state, PluginState::Running) {
                continue;
            }
            if slot.state == PluginState::Unloaded || slot.next_due.is_some_and(|due| now >= due) {
                slot.state = PluginState::Running;
                due.push(index);
            }
        }
        due
    }

    /// Enables or disables a plugin.
    ///
    /// Disabling drops the rendered blocks and disarms the trigger but keeps the
    /// manifest, the config values and the keychain credentials untouched, so
    /// re-enabling is instant.
    pub fn set_enabled(&mut self, index: usize, enabled: bool, now: Instant) {
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };

        slot.enabled = enabled;
        slot.failures = 0;
        slot.error = None;

        if enabled {
            slot.state = PluginState::Unloaded;
            slot.next_due = Some(now);
        } else {
            slot.state = PluginState::Idle;
            slot.next_due = None;
            slot.ui = None;
        }
    }

    /// Marks every plugin as due now (manual refresh).
    pub fn force_all(&mut self, now: Instant) {
        for slot in &mut self.slots {
            if slot.enabled && slot.state != PluginState::Running {
                slot.next_due = Some(now);
                slot.failures = 0;
            }
        }
    }

    /// Marks plugins with `on_visible` triggers as due (panel shown again).
    pub fn on_visible(&mut self, now: Instant) {
        for slot in &mut self.slots {
            if matches!(slot.plugin.manifest.trigger, Trigger::OnVisible)
                && slot.enabled
                && slot.state != PluginState::Running
            {
                slot.next_due = Some(now);
            }
        }
    }

    pub fn complete(&mut self, index: usize, outcome: Result<Ui, PluginFault>, now: Instant) {
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };

        slot.last_run = Some(now);

        match outcome {
            Ok(ui) => {
                slot.ui = Some(ui);
                slot.error = None;
                slot.failures = 0;
                slot.state = PluginState::Idle;
                slot.next_due = match slot.plugin.manifest.trigger {
                    Trigger::Interval { seconds } => Some(now + Duration::from_secs(seconds)),
                    // `on_visible` only re-arms when the panel becomes visible again.
                    Trigger::OnVisible => None,
                };
            }
            Err(fault) => {
                slot.failures = slot.failures.saturating_add(1);
                slot.error = Some(fault.to_string());
                slot.state = PluginState::Faulted;
                slot.next_due = Some(now + slot.backoff());
                tracing::warn!(
                    plugin = slot.id(),
                    kind = fault.kind.as_str(),
                    failures = slot.failures,
                    retry_in_ms = slot.backoff().as_millis() as u64,
                    "plugin faulted"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::PluginManifest;
    use std::path::PathBuf;

    fn slot(index: usize, trigger: Trigger) -> PluginSlot {
        let manifest = PluginManifest {
            id: format!("works.terrazzo.test{index}"),
            name: format!("Test {index}"),
            version: "0.1.0".into(),
            api_version: "1.0".into(),
            description: None,
            entry: "plugin.wasm".into(),
            trigger,
            limits: Default::default(),
            credentials: Vec::new(),
            config: None,
        };
        PluginSlot::new(
            LoadedPlugin {
                manifest,
                dir: PathBuf::from("."),
                wasm: PathBuf::from("plugin.wasm"),
            },
            Instant::now(),
        )
    }

    /// A one-node tree: `text(value)` as the root.
    fn text_ui(value: &str) -> Ui {
        Ui {
            root: 0,
            nodes: vec![crate::runtime::Node::Text(value.to_owned())],
        }
    }

    /// A tree with nothing to show (root points at the only node: an empty column).
    fn empty_ui() -> Ui {
        Ui {
            root: 0,
            nodes: vec![crate::runtime::Node::Column(crate::runtime::Layout {
                children: Vec::new(),
                gap: 0,
                align: crate::runtime::Align::Start,
            })],
        }
    }

    fn scheduler(slots: Vec<PluginSlot>) -> Scheduler {
        Scheduler { slots }
    }

    #[test]
    fn interval_plugin_runs_then_waits() {
        let now = Instant::now();
        let mut s = scheduler(vec![slot(0, Trigger::Interval { seconds: 10 })]);

        assert_eq!(s.due(now), vec![0]);
        assert_eq!(s.get(0).unwrap().state, PluginState::Running);
        assert!(
            s.due(now).is_empty(),
            "running plugins are not scheduled again"
        );

        s.complete(0, Ok(text_ui("hi")), now);
        assert_eq!(s.get(0).unwrap().state, PluginState::Idle);
        assert!(s.due(now + Duration::from_secs(5)).is_empty());
        assert_eq!(s.due(now + Duration::from_secs(11)), vec![0]);
    }

    #[test]
    fn faults_back_off_exponentially() {
        let now = Instant::now();
        let mut s = scheduler(vec![slot(0, Trigger::Interval { seconds: 1 })]);
        s.due(now);

        let fault = || PluginFault::new(crate::runtime::FaultKind::Timeout, "deadline hit");
        s.complete(0, Err(fault()), now);
        let slot = s.get(0).unwrap();
        assert_eq!(slot.state, PluginState::Faulted);
        assert_eq!(slot.failures, 1);

        assert!(s.due(now + Duration::from_millis(500)).is_empty());
        assert_eq!(s.due(now + BACKOFF_BASE), vec![0]);
    }

    #[test]
    fn success_resets_backoff() {
        let now = Instant::now();
        let mut s = scheduler(vec![slot(0, Trigger::Interval { seconds: 1 })]);
        s.due(now);
        s.complete(
            0,
            Err(PluginFault::new(
                crate::runtime::FaultKind::Fuel,
                "out of fuel",
            )),
            now,
        );
        s.complete(
            0,
            Err(PluginFault::new(
                crate::runtime::FaultKind::Fuel,
                "out of fuel",
            )),
            now,
        );
        assert_eq!(s.get(0).unwrap().failures, 2);

        s.complete(0, Ok(empty_ui()), now);
        assert_eq!(s.get(0).unwrap().failures, 0);
        assert_eq!(s.get(0).unwrap().state, PluginState::Idle);
    }

    #[test]
    fn on_visible_plugin_ignores_interval() {
        let now = Instant::now();
        let mut s = scheduler(vec![slot(0, Trigger::OnVisible)]);
        s.due(now);
        s.complete(0, Ok(empty_ui()), now);

        assert!(s.due(now + Duration::from_secs(3600)).is_empty());
        s.on_visible(now + Duration::from_secs(3601));
        assert_eq!(s.due(now + Duration::from_secs(3601)), vec![0]);
    }

    #[test]
    fn disabled_plugins_are_never_scheduled() {
        let now = Instant::now();
        let mut s = scheduler(vec![slot(0, Trigger::Interval { seconds: 1 })]);
        s.due(now);
        s.complete(0, Ok(text_ui("first")), now);

        s.set_enabled(0, false, now);
        let disabled = s.get(0).unwrap();
        assert!(!disabled.enabled);
        assert!(disabled.ui.is_none(), "disabling clears rendered output");
        assert!(s.due(now + Duration::from_secs(600)).is_empty());
        s.force_all(now + Duration::from_secs(601));
        assert!(
            s.due(now + Duration::from_secs(601)).is_empty(),
            "manual refresh must not revive a disabled plugin"
        );

        s.set_enabled(0, true, now);
        assert_eq!(s.due(now), vec![0], "re-enabling re-arms immediately");
    }
}
