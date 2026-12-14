//! A title bar styled to match our Matte Charcoal (`#101114`) LivingPrism
//! theme by default.
//!
//! `LARP_DARK_TITLE`: unset or `1` is dark (`#101114`), `auto` follows the
//! Windows dark/light system theme, `0` leaves the window alone.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Dark,
    Off,
}

impl Mode {
    fn parse(text: Option<&str>) -> Mode {
        match text.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("0") | Some("off") | Some("false") => Mode::Off,
            Some("auto") => Mode::Auto,
            _ => Mode::Dark,
        }
    }
}

fn wants_dark(mode: Mode, apps_use_light_theme: Option<u32>) -> Option<bool> {
    match mode {
        Mode::Off => None,
        Mode::Dark => Some(true),
        Mode::Auto => Some(apps_use_light_theme == Some(0)),
    }
}

#[cfg(windows)]
pub(crate) use imp::{apply, apply_for_setting};

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    use windows_sys::core::w;

    fn apps_use_light_theme() -> Option<u32> {
        let mut value = 0u32;
        let mut size = 4u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(value).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(value)
    }

    pub(crate) fn apply(hwnd: HWND) {
        let setting = std::env::var("LARP_DARK_TITLE")
            .or_else(|_| std::env::var("DARNER_DARK_TITLE"))
            .ok();
        let Some(dark) = wants_dark(Mode::parse(setting.as_deref()), apps_use_light_theme()) else {
            return;
        };
        let value = i32::from(dark);
        let ok = unsafe {
            let set = |attribute: u32| {
                DwmSetWindowAttribute(hwnd, attribute, std::ptr::addr_of!(value).cast(), 4) >= 0
            };
            let applied = set(DWMWA_USE_IMMERSIVE_DARK_MODE as u32) || set(19);
            if dark {
                // Windows 11 22000+: exact Matte Charcoal (#101114) caption + warm-white text.
                // COLORREF is 0x00BBGGRR; gracefully ignored on older Windows builds.
                const DWMWA_CAPTION_COLOR: u32 = 35;
                const DWMWA_TEXT_COLOR: u32 = 36;
                let caption_bgr: u32 = 0x0014_1110;
                let text_bgr: u32 = 0x00F8_F4F2;
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, std::ptr::addr_of!(caption_bgr).cast(), 4);
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, std::ptr::addr_of!(text_bgr).cast(), 4);
            }
            applied
        };
        if !ok {
            return;
        }
        unsafe {
            wm::SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                wm::SWP_FRAMECHANGED
                    | wm::SWP_NOMOVE
                    | wm::SWP_NOSIZE
                    | wm::SWP_NOZORDER
                    | wm::SWP_NOACTIVATE,
            );
        }
        tracing::debug!(dark, "title bar theme applied");
    }

    pub(crate) fn apply_for_setting(hwnd: HWND, lparam: LPARAM) {
        if lparam == 0 {
            return;
        }
        let ptr = lparam as *const u16;
        let mut len = 0usize;
        unsafe {
            while len < 64 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            if slice.iter().copied().eq("ImmersiveColorSet".encode_utf16()) {
                apply(hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_titlebar_defaults_on_with_auto_and_off_overrides() {
        assert_eq!(Mode::parse(None), Mode::Dark);
        assert_eq!(Mode::parse(Some("")), Mode::Dark);
        assert_eq!(Mode::parse(Some("1")), Mode::Dark);
        assert_eq!(Mode::parse(Some("auto")), Mode::Auto);
        assert_eq!(Mode::parse(Some("AUTO")), Mode::Auto);
        assert_eq!(Mode::parse(Some("0")), Mode::Off);
        assert_eq!(Mode::parse(Some("off")), Mode::Off);
        assert_eq!(wants_dark(Mode::Dark, Some(1)), Some(true));
        assert_eq!(wants_dark(Mode::Auto, Some(1)), Some(false));
        assert_eq!(wants_dark(Mode::Auto, Some(0)), Some(true));
        assert_eq!(wants_dark(Mode::Off, Some(0)), None);
    }
}
