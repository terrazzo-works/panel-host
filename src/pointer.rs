//! Screen-space pointer position.
//!
//! iced reports the cursor relative to a window. That is exactly the wrong input
//! while the app is moving that window itself: every `move_to` changes the local
//! coordinate under a stationary pointer, the next sample then looks like another
//! movement, and the window ends up fighting the pointer — visible on Windows as
//! a window that jitters while being dragged.
//!
//! So the manual move/resize reads the real pointer position instead. Windows
//! gives it in physical pixels; iced's window coordinates are logical, which is
//! why callers divide by the window's scale factor.

/// The pointer position in physical screen pixels, if the platform can tell us.
#[cfg(windows)]
pub fn screen_position() -> Option<iced::Point> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT { x: 0, y: 0 };

    // SAFETY: `point` is a valid, properly aligned POINT for the duration of the
    // call, and GetCursorPos only writes to it.
    let ok = unsafe { GetCursorPos(&mut point) };

    (ok != 0).then(|| iced::Point::new(point.x as f32, point.y as f32))
}

/// Platforms that keep the native move loop (`window::drag`) never call this.
#[cfg(not(windows))]
pub fn screen_position() -> Option<iced::Point> {
    None
}
