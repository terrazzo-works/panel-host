//! Panel model.
//!
//! Every panel is an independent desktop window: it is *mounted* (window open)
//! or not, remembers its own geometry/opacity, and selects the plugins it shows
//! (empty selection = every enabled plugin). A panel may rotate through its
//! plugins instead of stacking them.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::manifest;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelSpec {
    /// Stable id: maps this panel to its desktop window.
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Plugin ids shown by this panel. Empty = every enabled plugin.
    #[serde(default)]
    pub plugins: Vec<String>,
    /// Rotate through `plugins` instead of showing them together.
    #[serde(default)]
    pub carousel: bool,
    /// Whether the desktop window should be open.
    #[serde(default = "default_true")]
    pub mounted: bool,
    #[serde(default = "default_width")]
    pub width: f32,
    #[serde(default = "default_height")]
    pub height: f32,
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
}

fn default_true() -> bool {
    true
}

fn default_width() -> f32 {
    380.0
}

fn default_height() -> f32 {
    520.0
}

fn default_opacity() -> f32 {
    0.88
}

impl PanelSpec {
    /// Below this the panel becomes unreadable; the slider stops here too.
    pub const MIN_OPACITY: f32 = 0.25;

    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            plugins: Vec::new(),
            carousel: true,
            mounted: true,
            width: default_width(),
            height: default_height(),
            x: None,
            y: None,
            opacity: default_opacity(),
        }
    }

    fn sanitised(mut self) -> Self {
        if self.name.trim().is_empty() {
            self.name = "面板".to_owned();
        }
        self.width = self.width.clamp(200.0, 4000.0);
        self.height = self.height.clamp(140.0, 4000.0);
        self.opacity = self.opacity.clamp(Self::MIN_OPACITY, 1.0);

        let mut seen = Vec::new();
        self.plugins.retain(|id| {
            if seen.contains(id) {
                false
            } else {
                seen.push(id.clone());
                true
            }
        });

        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelsConfig {
    /// Seconds between rotations, shared by every carousel.
    #[serde(default = "default_rotation_secs")]
    pub rotation_secs: u64,
    #[serde(default)]
    pub panels: Vec<PanelSpec>,
}

fn default_rotation_secs() -> u64 {
    15
}

impl Default for PanelsConfig {
    fn default() -> Self {
        Self {
            rotation_secs: default_rotation_secs(),
            panels: vec![PanelSpec::new("panel-1", "主面板")],
        }
    }
}

impl PanelsConfig {
    /// Keeps the config usable no matter what is on disk.
    pub fn sanitised(mut self) -> Self {
        self.rotation_secs = self.rotation_secs.clamp(3, 3600);

        if self.panels.is_empty() {
            self.panels.push(PanelSpec::new("panel-1", "主面板"));
        }

        // Ids must be unique: they are how a panel finds its desktop window.
        let mut used: Vec<String> = Vec::new();
        for (index, panel) in self.panels.iter_mut().enumerate() {
            if panel.id.trim().is_empty() || used.contains(&panel.id) {
                panel.id = format!("panel-{}", index + 1);
            }
            used.push(panel.id.clone());
        }

        self.panels = self.panels.into_iter().map(PanelSpec::sanitised).collect();
        self
    }

    /// Id for a panel that is about to be created.
    pub fn next_id(&self) -> String {
        let mut index = self.panels.len() + 1;
        loop {
            let candidate = format!("panel-{index}");
            if !self.panels.iter().any(|panel| panel.id == candidate) {
                return candidate;
            }
            index += 1;
        }
    }

    pub fn toggle_plugin(&mut self, panel: usize, plugin_id: &str) {
        let Some(panel) = self.panels.get_mut(panel) else {
            return;
        };
        if let Some(position) = panel.plugins.iter().position(|id| id == plugin_id) {
            panel.plugins.remove(position);
        } else {
            panel.plugins.push(plugin_id.to_owned());
        }
    }
}

pub fn path() -> PathBuf {
    manifest::config_dir().join("panels.json")
}

pub fn load() -> PanelsConfig {
    fs::read_to_string(path())
        .ok()
        .and_then(|raw| serde_json::from_str::<PanelsConfig>(&raw).ok())
        .map(PanelsConfig::sanitised)
        .unwrap_or_default()
}

pub fn save(config: &PanelsConfig) -> Result<()> {
    let path = path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, serde_json::to_string_pretty(config)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_one_mounted_carousel_panel() {
        let config = PanelsConfig::default();
        assert_eq!(config.panels.len(), 1);
        assert_eq!(config.panels[0].id, "panel-1");
        assert!(config.panels[0].mounted);
        assert!(config.panels[0].carousel);
        assert!(config.panels[0].plugins.is_empty(), "empty = all enabled");
    }

    #[test]
    fn sanitise_repairs_hostile_input() {
        let config = PanelsConfig {
            rotation_secs: 0,
            panels: vec![
                PanelSpec {
                    id: String::new(),
                    name: "  ".into(),
                    plugins: vec!["a".into(), "a".into(), "b".into()],
                    carousel: false,
                    mounted: true,
                    width: 1.0,
                    height: 99_999.0,
                    x: None,
                    y: None,
                    opacity: 0.0,
                },
                PanelSpec::new("panel-1", "second"),
            ],
        }
        .sanitised();

        assert_eq!(config.rotation_secs, 3);
        assert_eq!(config.panels[0].name, "面板");
        assert_eq!(config.panels[0].id, "panel-1");
        // Duplicate ids are re-issued, otherwise two panels would fight over one
        // window mapping.
        assert_eq!(config.panels[1].id, "panel-2");
        assert_eq!(config.panels[0].plugins, vec!["a", "b"]);
        assert_eq!(config.panels[0].width, 200.0);
        assert_eq!(config.panels[0].height, 4000.0);
        assert_eq!(config.panels[0].opacity, PanelSpec::MIN_OPACITY);
    }

    #[test]
    fn sanitise_never_leaves_zero_panels() {
        let config = PanelsConfig {
            rotation_secs: 30,
            panels: Vec::new(),
        }
        .sanitised();

        assert_eq!(config.panels.len(), 1);
    }

    #[test]
    fn plugin_selection_toggles_both_ways() {
        let mut config = PanelsConfig::default();
        config.toggle_plugin(0, "works.terrazzo.gotify-inbox");
        assert_eq!(
            config.panels[0].plugins,
            vec!["works.terrazzo.gotify-inbox"]
        );
        config.toggle_plugin(0, "works.terrazzo.gotify-inbox");
        assert!(config.panels[0].plugins.is_empty());
    }

    #[test]
    fn next_id_avoids_collisions() {
        let mut config = PanelsConfig::default();
        assert_eq!(config.next_id(), "panel-2");
        config.panels.push(PanelSpec::new("panel-2", "x"));
        assert_eq!(config.next_id(), "panel-3");
    }

    #[test]
    fn config_roundtrips_through_json() {
        let config = PanelsConfig {
            rotation_secs: 42,
            panels: vec![
                PanelSpec {
                    x: Some(10.0),
                    y: Some(20.0),
                    opacity: 0.5,
                    ..PanelSpec::new("panel-1", "left")
                },
                PanelSpec::new("panel-2", "right"),
            ],
        };

        let raw = serde_json::to_string(&config).unwrap();
        let parsed: PanelsConfig = serde_json::from_str(&raw).unwrap();

        assert_eq!(parsed.rotation_secs, 42);
        assert_eq!(parsed.panels.len(), 2);
        assert_eq!(parsed.panels[0].opacity, 0.5);
        assert_eq!(parsed.panels[1].id, "panel-2");
    }
}
