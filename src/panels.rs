//! Panel layout model.
//!
//! The main surface is configurable: either a **carousel** that rotates through
//! plugin cards, or a **tiled** stack of independent panels — and a tiled panel
//! may itself be a carousel over the plugins it was given. A panel selects its
//! plugins by id; an empty selection means "every enabled plugin".

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::manifest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// One card at a time, rotating through every (panel, plugin) pair.
    #[default]
    Carousel,
    /// Every panel visible at once, stacked; carousel panels rotate internally.
    Tiled,
}

impl Layout {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Carousel => "轮播",
            Self::Tiled => "平铺",
        }
    }

    pub fn next(&self) -> Self {
        match self {
            Self::Carousel => Self::Tiled,
            Self::Tiled => Self::Carousel,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelSpec {
    pub name: String,
    /// Plugin ids shown by this panel. Empty = every enabled plugin.
    #[serde(default)]
    pub plugins: Vec<String>,
    /// Rotate through `plugins` instead of showing them together.
    #[serde(default)]
    pub carousel: bool,
}

impl PanelSpec {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            plugins: Vec::new(),
            carousel: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelsConfig {
    #[serde(default)]
    pub layout: Layout,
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
            layout: Layout::Carousel,
            rotation_secs: default_rotation_secs(),
            panels: vec![PanelSpec::new("主面板")],
        }
    }
}

impl PanelsConfig {
    /// Keeps the config usable no matter what is on disk.
    pub fn sanitised(mut self) -> Self {
        self.rotation_secs = self.rotation_secs.clamp(3, 3600);

        if self.panels.is_empty() {
            self.panels.push(PanelSpec::new("主面板"));
        }

        for panel in &mut self.panels {
            if panel.name.trim().is_empty() {
                panel.name = "面板".to_owned();
            }
            let mut seen = Vec::new();
            panel.plugins.retain(|id| {
                if seen.contains(id) {
                    false
                } else {
                    seen.push(id.clone());
                    true
                }
            });
        }

        self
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
    fn default_is_a_single_carousel_panel() {
        let config = PanelsConfig::default();
        assert_eq!(config.layout, Layout::Carousel);
        assert_eq!(config.panels.len(), 1);
        assert!(config.panels[0].carousel);
        assert!(config.panels[0].plugins.is_empty(), "empty = all enabled");
    }

    #[test]
    fn sanitise_repairs_hostile_input() {
        let config = PanelsConfig {
            layout: Layout::Tiled,
            rotation_secs: 0,
            panels: vec![
                PanelSpec {
                    name: "  ".into(),
                    plugins: vec!["a".into(), "a".into(), "b".into()],
                    carousel: false,
                },
                PanelSpec {
                    name: "second".into(),
                    plugins: Vec::new(),
                    carousel: true,
                },
            ],
        }
        .sanitised();

        assert_eq!(config.rotation_secs, 3);
        assert_eq!(config.panels[0].name, "面板");
        assert_eq!(config.panels[0].plugins, vec!["a", "b"]);
        assert_eq!(config.panels.len(), 2);
    }

    #[test]
    fn sanitise_never_leaves_zero_panels() {
        let config = PanelsConfig {
            layout: Layout::Tiled,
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
    fn layout_roundtrips_through_json() {
        let config = PanelsConfig {
            layout: Layout::Tiled,
            rotation_secs: 42,
            panels: vec![PanelSpec::new("left"), PanelSpec::new("right")],
        };
        let raw = serde_json::to_string(&config).unwrap();
        let parsed: PanelsConfig = serde_json::from_str(&raw).unwrap();

        assert_eq!(parsed.layout, Layout::Tiled);
        assert_eq!(parsed.rotation_secs, 42);
        assert_eq!(parsed.panels.len(), 2);
        assert_eq!(parsed.layout.next(), Layout::Carousel);
    }
}
