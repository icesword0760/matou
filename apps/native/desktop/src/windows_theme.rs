use gpui::WindowBackgroundAppearance;

use crate::skin_engine::{ResolvedSkin, SidebarBackdrop};

pub fn sidebar_background(skin: &ResolvedSkin) -> WindowBackgroundAppearance {
    if skin.is_custom && skin.sidebar_backdrop == SidebarBackdrop::Vibrant {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

#[cfg(target_os = "windows")]
use std::ffi::c_void;

#[cfg(target_os = "windows")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(target_os = "windows")]
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        window: *mut c_void,
        attribute: u32,
        value: *const c_void,
        size: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
fn hwnd(window: &gpui::Window) -> Option<*mut c_void> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return None;
    };
    Some(handle.hwnd.get() as *mut c_void)
}

#[cfg(target_os = "windows")]
pub fn is_window_visible(window: &gpui::Window) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

    // Inactive windows still paint. Hidden and minimized windows should release their frames.
    hwnd(window).is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 })
}

#[cfg(target_os = "windows")]
pub fn apply_window_skin_chrome(window: &gpui::Window, dark: bool) {
    let Some(hwnd) = hwnd(window) else {
        return;
    };
    let enabled = i32::from(dark);
    let value = (&enabled as *const i32).cast();
    let size = size_of_val(&enabled) as u32;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY: u32 = 19;
    // The borrowed handle and BOOL remain valid for both synchronous calls.
    unsafe {
        if DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, value, size) < 0 {
            DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY, value, size);
        }
    }
}

#[cfg(target_os = "windows")]
pub fn set_dark(window: &gpui::Window, dark: bool) {
    apply_window_skin_chrome(window, dark);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

    #[test]
    fn only_custom_vibrant_skin_uses_windows_acrylic() {
        for theme in [AppTheme::Light, AppTheme::Dark] {
            let mut skin = resolve_builtin_skin(theme, 0);
            let skin = Arc::get_mut(&mut skin).unwrap();
            assert_eq!(sidebar_background(skin), WindowBackgroundAppearance::Opaque);
            skin.sidebar_backdrop = SidebarBackdrop::Vibrant;
            assert_eq!(sidebar_background(skin), WindowBackgroundAppearance::Opaque);
            skin.is_custom = true;
            assert_eq!(
                sidebar_background(skin),
                WindowBackgroundAppearance::Blurred
            );
            skin.sidebar_backdrop = SidebarBackdrop::Solid;
            assert_eq!(sidebar_background(skin), WindowBackgroundAppearance::Opaque);
        }
    }
}
