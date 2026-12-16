//! Per-user Windows Launch-at-Login via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! The Windows Registry is the single source of truth (mirroring `SMAppService` on macOS).

#[cfg(windows)]
mod imp {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
        RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::w;

    const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const VALUE_NAME: windows::core::PCWSTR = w!("Freefall");

    pub fn is_enabled() -> bool {
        // SAFETY: read-only HKCU Run key query.
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                Some(0),
                KEY_QUERY_VALUE,
                &mut hkey,
            )
            .is_err()
            {
                return false;
            }
            let mut size = 0u32;
            let exists = RegQueryValueExW(hkey, VALUE_NAME, None, None, None, Some(&mut size))
                .is_ok()
                && size > 2;
            let _ = RegCloseKey(hkey);
            exists
        }
    }

    pub fn set_enabled(enable: bool) -> Result<bool, String> {
        // SAFETY: updates only the current user's HKCU Run\Freefall value.
        unsafe {
            let mut hkey = HKEY::default();
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            )
            .ok()
            .map_err(|e| format!("open Run key: {e}"))?;

            let res = if enable {
                let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
                let quoted = format!("\"{}\"", exe.display());
                let wide: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
                RegSetValueExW(hkey, VALUE_NAME, Some(0), REG_SZ, Some(bytes))
                    .ok()
                    .map_err(|e| format!("set Run value: {e}"))
            } else {
                // Ignore ERROR_FILE_NOT_FOUND when already absent.
                let _ = RegDeleteValueW(hkey, VALUE_NAME);
                Ok(())
            };
            let _ = RegCloseKey(hkey);
            res?;
            Ok(enable)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }
    pub fn set_enabled(_enable: bool) -> Result<bool, String> {
        Err("launch-at-login is only supported on Windows".into())
    }
}

pub fn is_enabled() -> bool {
    imp::is_enabled()
}

pub fn set_enabled(enable: bool) -> Result<bool, String> {
    imp::set_enabled(enable)
}
