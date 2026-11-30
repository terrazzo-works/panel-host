//! 系统栏图标：关闭主界面时收进右下角，而不是留在任务栏。
//!
//! `tray-icon` 在 Windows/macOS 走原生实现，在 Linux/BSD 走 KSNI（纯 Rust 的
//! StatusNotifierItem，不需要 GTK），所以交叉编译不需要额外的系统库。
//!
//! 图标本身是画出来的：项目里没有美术资源，32×32 的绿点足够在托盘里认出来，
//! 也不用把一个二进制文件塞进仓库。

use anyhow::{Context, Result};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// 用户在托盘上做的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 左键单击：把主界面叫回来。
    Show,
}

/// Keeps the icon alive; dropping it removes the icon from the tray.
pub struct Tray {
    _icon: TrayIcon,
}

/// Creates the tray icon.
///
/// Called from the UI thread once the event loop is running: Windows needs a
/// message loop on the creating thread and macOS needs the main thread, and both
/// are satisfied there.
pub fn install(tooltip: &str) -> Result<Tray> {
    let icon = TrayIconBuilder::new()
        .with_tooltip(tooltip)
        .with_icon(app_icon())
        .build()
        .context("creating the tray icon")?;

    Ok(Tray { _icon: icon })
}

/// Drains pending events. Polled from the app tick so no extra thread (and no
/// extra channel into the update loop) is needed.
pub fn drain() -> Vec<Action> {
    let mut actions = Vec::new();

    while let Ok(event) = TrayIconEvent::receiver().try_recv() {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            actions.push(Action::Show);
        }
    }

    actions
}

fn app_icon() -> Icon {
    const SIZE: u32 = 32;

    Icon::from_rgba(icon_pixels(SIZE), SIZE, SIZE).expect("a 32×32 RGBA icon is always valid")
}

/// Draws the icon: a soft green disc with a dark core, so it reads as a dot and
/// not as a generic green blob next to every other tray icon.
fn icon_pixels(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let center = (size as f32 - 1.0) / 2.0;
    let radius = center - 0.5;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = (dx * dx + dy * dy).sqrt();

            // Soft edge, and a dark core so the dot does not read as a generic
            // green blob next to every other tray icon.
            let alpha = ((radius - distance).clamp(0.0, 1.0) * 255.0) as u8;
            let (r, g, b) = if distance < radius * 0.45 {
                (0x10, 0x19, 0x24)
            } else {
                (0x59, 0xdb, 0x8c)
            };

            let index = ((y * size + x) * 4) as usize;
            rgba[index] = r;
            rgba[index + 1] = g;
            rgba[index + 2] = b;
            rgba[index + 3] = alpha;
        }
    }

    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_transparent_at_the_corners_and_opaque_in_the_middle() {
        let size = 32;
        let rgba = icon_pixels(size);
        assert_eq!(rgba.len() as u32, size * size * 4);

        let corner = rgba[3];
        let middle = rgba[(((size / 2) * size) + size / 2) as usize * 4 + 3];
        assert_eq!(corner, 0, "corner must be fully transparent");
        assert_eq!(middle, 255, "centre must be fully opaque");
    }
}
