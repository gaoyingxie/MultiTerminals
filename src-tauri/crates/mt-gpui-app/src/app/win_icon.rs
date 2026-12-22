//! Applies the embedded icon (`RT_GROUP_ICON` ID 1) to a Win32 HWND via `WM_SETICON`.

pub(super) const APP_ICON_RESOURCE_ID: u16 = 1;

#[cfg(windows)]
pub(super) fn apply_window_icon(hwnd: isize) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, SendMessageW, SetClassLongPtrW, GCLP_HICON, GCLP_HICONSM,
        ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, SM_CXICON, SM_CXSMICON,
        SM_CYICON, SM_CYSMICON, WM_SETICON,
    };
    if hwnd == 0 { return; }
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        if module.is_null() { return; }
        let res = APP_ICON_RESOURCE_ID as usize as *const u16;
        let load = |cx: i32, cy: i32| {
            let flags = if cx > 0 && cy > 0 { LR_SHARED } else { LR_DEFAULTSIZE | LR_SHARED };
            LoadImageW(module, res, IMAGE_ICON, cx.max(0), cy.max(0), flags)
        };
        let hwnd = hwnd as HWND;
        for (cx, cy, kind, gclp) in [
            (SM_CXICON, SM_CYICON, ICON_BIG, GCLP_HICON),
            (SM_CXSMICON, SM_CYSMICON, ICON_SMALL, GCLP_HICONSM),
        ] {
            let icon = load(GetSystemMetrics(cx), GetSystemMetrics(cy));
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
                SetClassLongPtrW(hwnd, gclp, icon as isize);
            }
        }
    }
}

#[cfg(not(windows))]
pub(super) fn apply_window_icon(_hwnd: isize) {}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_resource_id_matches_build_rs_and_gpui() {
        // Must match `src-tauri/build.rs` (RT_GROUP_ICON ID 1) and
        // `gpui_platform_windows::platform::load_icon` (`PCWSTR(1 as _)`).
        assert_eq!(APP_ICON_RESOURCE_ID, 1);
    }

    #[test]
    fn zero_hwnd_is_a_safe_noop() {
        apply_window_icon(0);
    }
}
