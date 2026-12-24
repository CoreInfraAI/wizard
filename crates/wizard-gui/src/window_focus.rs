//! Moves keyboard focus to an application window.

use tauri::WebviewWindow;

/// Brings a visible window to the foreground.
pub(crate) fn focus_window(window: &WebviewWindow) -> tauri::Result<()> {
    platform::focus_window(window)
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code, reason = "Win32 foreground window calls")]
mod platform {
    use tauri::WebviewWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;

    /// Avoids `WebviewWindow::set_focus`: when Windows refuses the focus change, tao injects
    /// an Alt key press that looks like Right Alt and triggers the user's global hotkeys.
    pub(super) fn focus_window(window: &WebviewWindow) -> tauri::Result<()> {
        // This waits for the event loop, so earlier show and unminimize calls are already done.
        let hwnd = window.hwnd()?;
        // SAFETY: SetForegroundWindow accepts any handle value and fails for a closed window.
        if unsafe { SetForegroundWindow(hwnd.0) } == 0 {
            // Windows flashes the taskbar button instead.
            log::debug!("Windows did not allow {} to take focus", window.label());
        }
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use tauri::WebviewWindow;

    pub(super) fn focus_window(window: &WebviewWindow) -> tauri::Result<()> {
        window.set_focus()
    }
}
