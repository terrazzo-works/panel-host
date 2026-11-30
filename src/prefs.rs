//! Host-level preferences: autostart and silent (minimized) start.
//!
//! These describe **the host process**, not a plugin, so they live next to
//! `panels.json` in the config directory instead of in a plugin settings file.
//!
//! Autostart is a freedesktop Desktop Entry in `$XDG_CONFIG_HOME/autostart`, the
//! place every Linux desktop session manager reads. Removing the file is the
//! whole "off" path — no service manager state to reconcile.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::manifest;

/// Desktop entry file name; stable, so re-enabling overwrites instead of piling up.
const ENTRY_NAME: &str = "terrazzo-panel.desktop";

/// How the host picks its palette. `System` defers to the desktop's own
/// light/dark preference (iced resolves it per frame).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

/// 更新通道。
///
/// 这个项目同时发两种 tag：`vX.Y.Z`（稳定 / 补丁）和 `vX.Y.Z-preview.N`（预览）。
/// 稳定通道只认前者，预览通道两者都要（谁新用谁）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    /// 默认预览：到现在为止只有预览版发布过，选稳定通道会一直显示「已是最新」。
    #[default]
    Preview,
}

impl UpdateChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "稳定版",
            Self::Preview => "预览版",
        }
    }

    /// 这个通道是否接受预发布版本。
    pub fn allows_prerelease(self) -> bool {
        matches!(self, Self::Preview)
    }
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "白天",
            Self::Dark => "夜晚",
            Self::System => "跟随系统",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct HostPrefs {
    /// Install the Desktop Entry so the host starts with the session.
    #[serde(default)]
    pub autostart: bool,
    /// Start with the main window minimized; only the mounted panels show up.
    #[serde(default)]
    pub start_minimized: bool,
    /// The window manager's ✕ minimizes the main window to the taskbar instead
    /// of quitting: panels keep hanging on the desktop and the process stays
    /// alive, so a workspace survives an accidental close.
    #[serde(default)]
    pub close_minimizes: bool,
    /// Light / dark / follow the system. Applies to every window: the main
    /// window and every desktop panel.
    #[serde(default)]
    pub theme: ThemeMode,
    /// Which release channel 检查更新 looks at.
    #[serde(default)]
    pub update_channel: UpdateChannel,
}

pub fn path() -> PathBuf {
    manifest::config_dir().join("host.json")
}

pub fn load() -> HostPrefs {
    let mut prefs = fs::read_to_string(path())
        .ok()
        .and_then(|raw| serde_json::from_str::<HostPrefs>(&raw).ok())
        .unwrap_or_default();
    // The desktop entry is the source of truth: the user may have deleted it by
    // hand, and the main window must not claim autostart is on if it is gone.
    prefs.autostart = autostart_installed();
    prefs
}

pub fn save(prefs: &HostPrefs) -> Result<()> {
    let path = path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, serde_json::to_string_pretty(prefs)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// `$XDG_CONFIG_HOME/autostart/terrazzo-panel.desktop`, or `None` when the
/// environment has neither `XDG_CONFIG_HOME` nor `HOME`.
pub fn autostart_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("autostart").join(ENTRY_NAME))
}

pub fn autostart_installed() -> bool {
    autostart_path().is_some_and(|path| path.is_file())
}

/// The Desktop Entry body. `exec` is the absolute path of the host binary.
pub fn desktop_entry(exec: &str) -> String {
    // The Exec key is a single argument list; spaces need quoting.
    let command = if exec.contains(char::is_whitespace) {
        format!("\"{exec}\"")
    } else {
        exec.to_owned()
    };

    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Terrazzo Panel\n\
         Comment=桌面面板：把插件挂到桌面上\n\
         Exec={command}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Installs or removes the Desktop Entry. Enabling captures the *current*
/// executable path, so a moved binary needs a re-toggle.
pub fn set_autostart(enabled: bool) -> Result<()> {
    let path = autostart_path().context("no XDG_CONFIG_HOME or HOME to install autostart into")?;

    if !enabled {
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            info!(path = %path.display(), "autostart entry removed");
        }
        return Ok(());
    }

    let exec = std::env::current_exe().context("locating the host binary")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, desktop_entry(&exec.display().to_string()))
        .with_context(|| format!("writing {}", path.display()))?;
    info!(path = %path.display(), "autostart entry installed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_is_a_valid_autostart_stanza() {
        let entry = desktop_entry("/usr/bin/terrazzo-panel");
        assert!(entry.starts_with("[Desktop Entry]"));
        assert!(entry.contains("Type=Application"));
        assert!(entry.contains("Exec=/usr/bin/terrazzo-panel"));
        assert!(entry.contains("Terminal=false"));
        assert!(entry.ends_with('\n'));
    }

    #[test]
    fn paths_with_spaces_are_quoted() {
        let entry = desktop_entry("/home/me/My Apps/panel-host");
        assert!(entry.contains("Exec=\"/home/me/My Apps/panel-host\""));
    }

    #[test]
    fn autostart_path_follows_xdg() {
        // Avoid mutating the process environment: only assert the shape.
        if let Some(path) = autostart_path() {
            assert!(path.ends_with("autostart/terrazzo-panel.desktop"));
        }
    }

    #[test]
    fn prefs_roundtrip_through_json() {
        let prefs = HostPrefs {
            autostart: true,
            start_minimized: true,
            close_minimizes: true,
            theme: ThemeMode::Light,
            update_channel: UpdateChannel::Stable,
        };
        let raw = serde_json::to_string(&prefs).unwrap();
        let parsed: HostPrefs = serde_json::from_str(&raw).unwrap();
        assert!(parsed.autostart);
        assert!(parsed.start_minimized);
        assert!(parsed.close_minimizes);
        assert_eq!(parsed.theme, ThemeMode::Light);
        assert_eq!(parsed.update_channel, UpdateChannel::Stable);

        // Missing fields must default to "off" so an older host.json still loads.
        let parsed: HostPrefs = serde_json::from_str("{}").unwrap();
        assert!(!parsed.autostart);
        assert!(!parsed.start_minimized);
        assert!(!parsed.close_minimizes);
        assert_eq!(parsed.theme, ThemeMode::System);
        assert_eq!(parsed.update_channel, UpdateChannel::Preview);
    }
}
