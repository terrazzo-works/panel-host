//! 面板窗口的"不是应用窗口"属性：不进任务栏，也不进 Alt+Tab。
//!
//! iced 没有为这些提示留出口，所以拿到原生窗口句柄之后自己动手：
//!
//! * Windows：`WS_EX_TOOLWINDOW`（顺手清掉 `WS_EX_APPWINDOW`）。任务栏按钮和
//!   Alt+Tab 列表都只看扩展样式，这一位正好是"工具窗口"的语义。
//! * X11：`_NET_WM_WINDOW_TYPE_UTILITY` 加上显式的 `_NET_WM_STATE_SKIP_TASKBAR`
//!   / `_NET_WM_STATE_SKIP_PAGER`。不指望 WM 从类型推断 —— KWin、Mutter、
//!   Openbox、Xfwm 的推断规则各不相同。
//! * Wayland：**做不到**。`xdg_toplevel` 没有 skip-taskbar 之类的请求，winit 的
//!   Wayland 后端连 `set_window_level` 都是空函数，所以面板照样会出现在任务栏和
//!   Alt+Tab 里（“最上层/最下层”也一并无效）。真要做到只能把面板做成
//!   wlr-layer-shell surface，那是另一套窗口实现，winit 不支持。
//!   想要这个行为的用户可以用 [`select_backend`] 切到 X11（XWayland）。
//! * macOS：⌘Tab 列的是应用而不是窗口，无需处理。

use iced::window;
use iced::window::raw_window_handle::RawWindowHandle;
use iced::Task;

use crate::Message;

/// 在 event loop 创建**之前**选后端。
///
/// `TERRAZZO_X11=1`（或 `TERRAZZO_BACKEND=x11`）并且有 `DISPLAY` 时，把
/// `WAYLAND_DISPLAY` 摘掉：winit 自己就是按这个变量选后端的，看不到它就会走
/// X11（一般是 XWayland）。没有 `DISPLAY` 就什么也不做，免得把窗口弄没。
pub fn select_backend() {
    if !cfg!(target_os = "linux") {
        return;
    }

    if !x11_requested(
        std::env::var("TERRAZZO_X11").ok().as_deref(),
        std::env::var("TERRAZZO_BACKEND").ok().as_deref(),
    ) {
        return;
    }

    if std::env::var_os("DISPLAY").is_some() {
        std::env::remove_var("WAYLAND_DISPLAY");
        tracing::info!("TERRAZZO_X11 要求 X11：已忽略 WAYLAND_DISPLAY，面板才能离开任务栏/Alt+Tab");
    } else {
        tracing::warn!("TERRAZZO_X11 要求 X11，但 DISPLAY 没设置，只能继续用 Wayland");
    }
}

/// 环境变量到“要不要 X11”的换算（单独拆出来，便于测试）。
fn x11_requested(x11: Option<&str>, backend: Option<&str>) -> bool {
    let truthy = |value: &str| !matches!(value.trim(), "" | "0" | "false" | "no");

    x11.is_some_and(truthy) || backend.is_some_and(|value| value.trim().eq_ignore_ascii_case("x11"))
}

/// Marks `id` as desktop furniture instead of an application window.
///
/// Runs on the UI thread once the window exists (call it after the `open` task
/// resolves), so the handle is always the real one.
pub fn off_taskbar(id: window::Id) -> Task<Message> {
    window::run(id, move |window| {
        let Ok(handle) = window.window_handle() else {
            tracing::debug!(?id, "no native handle, taskbar hints skipped");
            return;
        };

        match handle.as_raw() {
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xlib(raw) => x11::apply(raw.window as u32),
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xcb(raw) => x11::apply(raw.window.get()),
            #[cfg(windows)]
            RawWindowHandle::Win32(raw) => win32::apply(raw.hwnd.get()),
            RawWindowHandle::Wayland(_) => {
                tracing::info!(
                    ?id,
                    "Wayland 无法让窗口离开任务栏/Alt+Tab；需要的话用 TERRAZZO_X11=1 跑在 X11 上"
                );
            }
            _ => {}
        }
    })
    .discard()
}

#[cfg(target_os = "linux")]
mod x11 {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, PropMode, Window,
    };
    // 便利方法（change_property32）在 x11rb 的 wrapper trait 上，不在 xproto 里。
    use x11rb::wrapper::ConnectionExt as _;

    /// `_NET_WM_STATE_ADD`.
    const STATE_ADD: u32 = 1;
    /// `_NET_WM_STATE` 的来源标记：1 = 应用自己的请求（2 是分页器）。
    const SOURCE_APPLICATION: u32 = 1;

    pub(super) fn apply(window: Window) {
        match try_apply(window) {
            Ok(()) => tracing::debug!(window, "panel marked as a utility window"),
            Err(err) => tracing::debug!(window, %err, "could not set the taskbar hints"),
        }
    }

    fn try_apply(window: Window) -> Result<(), Box<dyn std::error::Error>> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;

        // 窗口类型先设：UTILITY 在主流 WM 里都不进任务栏，又不像 DOCK 那样会被
        // 当成贴在屏幕边缘的面板条。
        let wm_type = atom(&conn, b"_NET_WM_WINDOW_TYPE")?;
        let utility = atom(&conn, b"_NET_WM_WINDOW_TYPE_UTILITY")?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            wm_type,
            AtomEnum::ATOM,
            &[utility],
        )?;

        // 状态位再显式加一遍，别指望 WM 从类型推断出来。
        let state = atom(&conn, b"_NET_WM_STATE")?;
        let skip_taskbar = atom(&conn, b"_NET_WM_STATE_SKIP_TASKBAR")?;
        let skip_pager = atom(&conn, b"_NET_WM_STATE_SKIP_PAGER")?;

        let event = ClientMessageEvent::new(
            32,
            window,
            state,
            [STATE_ADD, skip_taskbar, skip_pager, SOURCE_APPLICATION, 0],
        );

        conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?;
        conn.flush()?;

        Ok(())
    }

    fn atom(
        conn: &impl x11rb::connection::RequestConnection,
        name: &[u8],
    ) -> Result<u32, Box<dyn std::error::Error>> {
        Ok(conn.intern_atom(false, name)?.reply()?.atom)
    }
}

#[cfg(windows)]
mod win32 {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };

    pub(super) fn apply(hwnd: isize) {
        let hwnd = hwnd as HWND;

        // SAFETY: 句柄来自刚打开的窗口，调用发生在 UI 线程（`window::run` 把闭包
        // 排到窗口线程上），和 winit 自己改样式是同一个线程。
        unsafe {
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            // TOOLWINDOW 会把窗口从任务栏和 Alt+Tab 里一起摘掉；APPWINDOW 是它的
            // 反面，一并清掉，免得别处设过。
            let ex_style = (ex_style | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_x11_switch_understands_the_useful_spellings() {
        assert!(x11_requested(Some("1"), None));
        assert!(x11_requested(Some("true"), None));
        assert!(x11_requested(None, Some("x11")));
        assert!(x11_requested(None, Some("X11")));

        assert!(!x11_requested(None, None));
        assert!(!x11_requested(Some("0"), None));
        assert!(!x11_requested(Some(""), None));
        assert!(!x11_requested(None, Some("wayland")));
    }
}
