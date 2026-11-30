//! Panel model.
//!
//! Every panel is an independent desktop window: it is *mounted* (window open)
//! or not, remembers its own geometry/opacity, and selects the plugins it shows.
//! An empty selection means **no plugins**; it used to mean "every enabled
//! plugin", which made a freshly created panel dump the whole collection onto the
//! desktop (see [`PanelsConfig::version`] for how old configs are migrated).
//! A panel may rotate through its plugins instead of stacking them.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::manifest;

/// Serialized id of the kind used when nothing else is specified.
pub const DEFAULT_KIND: &str = "carousel";

/// 当前 `panels.json` 的 schema 版本，见 [`PanelsConfig::version`]。
pub const CURRENT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelSpec {
    /// Stable id: maps this panel to its desktop window.
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Which [`PanelKind`] renders this panel. Unknown ids fall back to the
    /// default kind at read time, so a temporarily missing kind never destroys
    /// the panel.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Plugin ids shown by this panel. Empty = no plugins (a panel starts empty
    /// and the user picks what goes on it).
    #[serde(default)]
    pub plugins: Vec<String>,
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
    /// Where the panel sits in the stacking order: above or below normal
    /// windows. A panel is something you *hang* on the desktop, so both
    /// extremes are useful.
    #[serde(default)]
    pub layer: PanelLayer,
    /// 面板窗口不显示标题行（和底部状态行）。编辑模式下仍会显示 —— 拖动要抓手。
    #[serde(default)]
    pub title_hidden: bool,
}

/// Vertical stacking of a panel window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PanelLayer {
    /// Above ordinary windows (default): always visible.
    #[default]
    Top,
    /// Below ordinary windows: a desk widget, revealed when you look at the
    /// desktop.
    Bottom,
}

impl PanelLayer {
    pub const ALL: [Self; 2] = [Self::Top, Self::Bottom];

    /// Stable, serialized id.
    pub fn id(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    /// Human label for the main window.
    pub fn label(self) -> &'static str {
        match self {
            Self::Top => "最上层",
            Self::Bottom => "最下层",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Top => "压在其他窗口之上",
            Self::Bottom => "沉到其他窗口之下，只显示在桌面上",
        }
    }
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

fn default_kind() -> String {
    DEFAULT_KIND.to_owned()
}

/// A panel **type**.
///
/// Adding a panel type means: implement this trait, add it to
/// [`Kinds::builtin`]. Nothing in the host, renderer or scheduler has to change —
/// they only ever talk to `dyn PanelKind`.
pub trait PanelKind: Send + Sync {
    /// Stable, serialized id (`carousel`).
    fn id(&self) -> &'static str;
    /// Human label for the management window.
    fn label(&self) -> &'static str;
    /// One line explaining what the type does.
    fn description(&self) -> &'static str;
    /// Whether the host should advance this panel's rotation cursor.
    fn rotates(&self) -> bool {
        false
    }
    /// Which of the panel's plugins are drawn right now.
    fn visible(&self, plugins: &[usize], cursor: usize) -> Vec<usize> {
        let _ = cursor;
        plugins.to_vec()
    }
}

/// One plugin at a time, advancing every `rotation_secs`.
pub struct Carousel;

impl PanelKind for Carousel {
    fn id(&self) -> &'static str {
        "carousel"
    }

    fn label(&self) -> &'static str {
        "轮播"
    }

    fn description(&self) -> &'static str {
        "按周期在选中的插件之间轮换"
    }

    fn rotates(&self) -> bool {
        true
    }

    fn visible(&self, plugins: &[usize], cursor: usize) -> Vec<usize> {
        match plugins.len() {
            0 => Vec::new(),
            1 => vec![plugins[0]],
            len => vec![plugins[cursor % len]],
        }
    }
}

/// Every selected plugin, stacked vertically.
pub struct Stack;

impl PanelKind for Stack {
    fn id(&self) -> &'static str {
        "stack"
    }

    fn label(&self) -> &'static str {
        "堆叠"
    }

    fn description(&self) -> &'static str {
        "把选中的插件纵向排列，不轮换"
    }
}

/// Registry of the available panel kinds.
///
/// This is the only place a new kind has to be registered.
pub struct Kinds {
    kinds: Vec<Box<dyn PanelKind>>,
}

impl Default for Kinds {
    fn default() -> Self {
        Self::builtin()
    }
}

impl Kinds {
    pub fn builtin() -> Self {
        Self {
            kinds: vec![Box::new(Carousel), Box::new(Stack)],
        }
    }

    pub fn all(&self) -> impl Iterator<Item = &dyn PanelKind> {
        self.kinds.iter().map(|kind| kind.as_ref())
    }

    /// Resolves `id`, falling back to the first registered kind.
    pub fn get(&self, id: &str) -> &dyn PanelKind {
        self.kinds
            .iter()
            .find(|kind| kind.id() == id)
            .map(|kind| kind.as_ref())
            .unwrap_or_else(|| self.kinds[0].as_ref())
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;

    #[test]
    fn carousel_shows_one_plugin_at_a_time() {
        let kind = Carousel;
        let plugins = [3, 7, 9];
        assert_eq!(kind.visible(&plugins, 0), vec![3]);
        assert_eq!(kind.visible(&plugins, 4), vec![7]);
        assert!(kind.rotates());
    }

    #[test]
    fn stack_shows_everything_and_never_rotates() {
        let kind = Stack;
        let plugins = [3, 7, 9];
        assert_eq!(kind.visible(&plugins, 2), vec![3, 7, 9]);
        assert!(!kind.rotates());
    }

    #[test]
    fn unknown_kind_falls_back_to_the_default() {
        let kinds = Kinds::builtin();
        assert_eq!(kinds.get("carousel").id(), DEFAULT_KIND);
        assert_eq!(kinds.get("does-not-exist").id(), DEFAULT_KIND);
        assert_eq!(kinds.get("stack").id(), "stack");
        assert_eq!(kinds.all().count(), 2);
    }
}

impl PanelSpec {
    /// Below this the panel becomes unreadable; the slider stops here too.
    pub const MIN_OPACITY: f32 = 0.25;

    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind: default_kind(),
            plugins: Vec::new(),
            mounted: true,
            width: default_width(),
            height: default_height(),
            x: None,
            y: None,
            opacity: default_opacity(),
            layer: PanelLayer::default(),
            title_hidden: false,
        }
    }

    fn sanitised(mut self) -> Self {
        if self.name.trim().is_empty() {
            self.name = "面板".to_owned();
        }
        if self.kind.trim().is_empty() {
            self.kind = default_kind();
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
    /// Schema version of the file on disk.
    ///
    /// `0` is "written before plugins became an explicit selection", where an
    /// empty `plugins` list meant "show every enabled plugin". [`crate::App`]
    /// expands those once at boot and writes `1` back; new panels therefore start
    /// empty, which is what a user expects when they add one.
    #[serde(default)]
    pub version: u32,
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
            // 新文件直接就是当前版本：没有旧语义要迁移。
            version: CURRENT_VERSION,
            rotation_secs: default_rotation_secs(),
            // No default panel: every panel is something the user added and
            // mounted. On first start the app opens the main window only.
            panels: Vec::new(),
        }
    }
}

impl PanelsConfig {
    /// Keeps the config usable no matter what is on disk.
    pub fn sanitised(mut self) -> Self {
        self.rotation_secs = self.rotation_secs.clamp(3, 3600);

        // An empty list is a valid state: the user simply has no panels yet.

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

    /// Creates a panel of `kind_id` and returns its id.
    pub fn create(&mut self, kind_id: &str, name: impl Into<String>) -> String {
        let id = self.next_id();
        let mut panel = PanelSpec::new(id.clone(), name);
        panel.kind = kind_id.to_owned();
        self.panels.push(panel);
        id
    }

    /// v0 → v1：旧文件里「不选插件」意味着「显示全部已启用插件」，现在意味着
    /// 「一个都不选」。把老配置里的空选择按旧语义展开成显式列表，再把版本号写上去。
    ///
    /// 返回被展开的面板数量（0 表示已经是新语义，什么也没动）。新建的面板不经过
    /// 这里，所以它们从空开始。
    pub fn migrate_empty_selection(&mut self, all: &[String]) -> usize {
        if self.version >= CURRENT_VERSION {
            return 0;
        }

        let mut expanded = 0;
        for panel in &mut self.panels {
            if panel.plugins.is_empty() {
                panel.plugins = all.to_vec();
                expanded += 1;
            }
        }

        self.version = CURRENT_VERSION;
        expanded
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
    fn default_has_no_panels() {
        // Panels are things the user adds; the app starts with the main window
        // only, never with a pre-made panel.
        let config = PanelsConfig::default();
        assert!(config.panels.is_empty());
    }

    #[test]
    fn layer_defaults_to_top_and_roundtrips() {
        let panel = PanelSpec::new("panel-1", "x");
        assert_eq!(panel.layer, PanelLayer::Top);

        let raw = serde_json::to_string(&panel).unwrap();
        let parsed: PanelSpec = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.layer, PanelLayer::Top);

        let mut bottom = panel;
        bottom.layer = PanelLayer::Bottom;
        let raw = serde_json::to_string(&bottom).unwrap();
        assert!(raw.contains("\"bottom\""), "serialized as a readable id");
        assert_eq!(
            serde_json::from_str::<PanelSpec>(&raw).unwrap().layer,
            PanelLayer::Bottom
        );
        assert_eq!(PanelLayer::ALL.len(), 2);
    }

    #[test]
    fn sanitise_repairs_hostile_input() {
        let config = PanelsConfig {
            version: CURRENT_VERSION,
            rotation_secs: 0,
            panels: vec![
                PanelSpec {
                    id: String::new(),
                    name: "  ".into(),
                    kind: String::new(),
                    plugins: vec!["a".into(), "a".into(), "b".into()],
                    mounted: true,
                    width: 1.0,
                    height: 99_999.0,
                    x: None,
                    y: None,
                    opacity: 0.0,
                    layer: PanelLayer::Bottom,
                    title_hidden: true,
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
        assert_eq!(config.panels[0].layer, PanelLayer::Bottom);
    }

    #[test]
    fn sanitise_keeps_an_empty_panel_list() {
        let config = PanelsConfig {
            version: CURRENT_VERSION,
            rotation_secs: 30,
            panels: Vec::new(),
        }
        .sanitised();

        assert!(config.panels.is_empty());
    }

    #[test]
    fn plugin_selection_toggles_both_ways() {
        let mut config = PanelsConfig::default();
        config.panels.push(PanelSpec::new("panel-1", "x"));
        config.toggle_plugin(0, "works.terrazzo.gotify-inbox");
        assert_eq!(
            config.panels[0].plugins,
            vec!["works.terrazzo.gotify-inbox"]
        );
        config.toggle_plugin(0, "works.terrazzo.gotify-inbox");
        assert!(config.panels[0].plugins.is_empty());
    }

    /// 旧文件（没有 version 字段）里「不选插件」= 全部；迁移要把这一点固化成
    /// 显式列表，之后新建的面板才是真的从空开始。
    #[test]
    fn an_old_config_expands_empty_selections_once() {
        let all = vec!["a".to_owned(), "b".to_owned()];

        let mut old: PanelsConfig = serde_json::from_str(
            r#"{"rotation_secs":15,"panels":[{"id":"panel-1","name":"x","plugins":[]},{"id":"panel-2","name":"y","plugins":["b"]}]}"#,
        )
        .unwrap();
        assert_eq!(old.version, 0, "a file without `version` is v0");

        assert_eq!(
            old.migrate_empty_selection(&all),
            1,
            "only the empty panel expands"
        );
        assert_eq!(old.version, CURRENT_VERSION);
        assert_eq!(old.panels[0].plugins, all);
        assert_eq!(
            old.panels[1].plugins,
            vec!["b".to_owned()],
            "explicit selection is untouched"
        );

        // 再跑一次不能把「用户主动清空」的面板又填满。
        old.panels[1].plugins.clear();
        assert_eq!(old.migrate_empty_selection(&all), 0);
        assert!(old.panels[1].plugins.is_empty());
    }

    #[test]
    fn new_panels_start_without_plugins_and_with_a_visible_title() {
        let mut config = PanelsConfig::default();
        config.create(DEFAULT_KIND, "panel");

        assert_eq!(
            config.version, CURRENT_VERSION,
            "a fresh file needs no migration"
        );
        assert!(config.panels[0].plugins.is_empty(), "创建时不预选任何插件");
        assert!(!config.panels[0].title_hidden);
    }

    #[test]
    fn next_id_avoids_collisions() {
        let mut config = PanelsConfig::default();
        assert_eq!(config.next_id(), "panel-1");
        config.panels.push(PanelSpec::new("panel-1", "x"));
        assert_eq!(config.next_id(), "panel-2");
        config.panels.push(PanelSpec::new("panel-2", "y"));
        assert_eq!(config.next_id(), "panel-3");
    }

    #[test]
    fn config_roundtrips_through_json() {
        let config = PanelsConfig {
            version: CURRENT_VERSION,
            rotation_secs: 42,
            panels: vec![
                PanelSpec {
                    x: Some(10.0),
                    y: Some(20.0),
                    opacity: 0.5,
                    layer: PanelLayer::Bottom,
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
        assert_eq!(parsed.panels[0].x, Some(10.0));
        assert_eq!(parsed.panels[0].layer, PanelLayer::Bottom);
        assert_eq!(parsed.panels[1].id, "panel-2");
        assert_eq!(parsed.panels[1].layer, PanelLayer::Top);
    }
}
