//! Native Windows Credential Manager storage for model API keys.
//!
//! Keys are stored per-user under `Freefall/env/<ENV_NAME>` (`CRED_TYPE_GENERIC`,
//! `CRED_PERSIST_LOCAL_MACHINE`), never written to disk files or logs, and never
//! returned to the webview UI (only boolean presence is exposed).

use std::collections::BTreeMap;

/// Allowed API key environment variable names managed by the app.
pub const MANAGED_KEYS: &[(&str, &str)] = &[
    ("OPENROUTER_API_KEY", "OpenRouter"),
    ("ANTHROPIC_API_KEY", "Anthropic (Claude)"),
    ("GEMINI_API_KEY", "Google Gemini"),
    ("OPENAI_API_KEY", "OpenAI"),
    ("DEEPSEEK_API_KEY", "DeepSeek"),
    ("TYPESAFE_API_KEY", "Jev (TypeSafe)"),
];

pub fn is_managed(env_name: &str) -> bool {
    MANAGED_KEYS.iter().any(|(k, _)| *k == env_name)
}

fn target_name(env_name: &str) -> String {
    format!("Freefall/env/{env_name}")
}

#[cfg(windows)]
mod win_cred {
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
        CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn write(target: &str, secret: &str) -> Result<(), String> {
        let mut target_w = wide(target);
        let mut user_w = wide("Freefall");
        let mut blob = secret.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_w.as_mut_ptr()),
            Comment: PWSTR::null(),
            LastWritten: Default::default(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR(user_w.as_mut_ptr()),
        };
        // SAFETY: all buffers live across the synchronous CredWriteW call.
        unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("Credential Manager write failed: {e}"))
    }

    pub fn read(target: &str) -> Option<String> {
        let target_w = wide(target);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: CredReadW allocates `ptr` which we free with CredFree.
        unsafe {
            if CredReadW(
                PCWSTR(target_w.as_ptr()),
                CRED_TYPE_GENERIC,
                Some(0),
                &mut ptr,
            )
            .is_err()
                || ptr.is_null()
            {
                return None;
            }
            let cred = &*ptr;
            let val = if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
                let bytes = std::slice::from_raw_parts(
                    cred.CredentialBlob,
                    cred.CredentialBlobSize as usize,
                );
                String::from_utf8(bytes.to_vec()).ok()
            } else {
                None
            };
            CredFree(ptr.cast());
            val.filter(|s| !s.trim().is_empty())
        }
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let target_w = wide(target);
        // SAFETY: null-terminated UTF-16 string.
        let res = unsafe { CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, Some(0)) };
        match res {
            Ok(()) => Ok(()),
            // ERROR_NOT_FOUND (1168 / 0x80070490): deleting an absent key is a no-op.
            Err(e) if e.code().0 as u32 == 0x80070490 => Ok(()),
            Err(e) => Err(format!("Credential Manager delete failed: {e}")),
        }
    }
}

#[cfg(not(windows))]
mod win_cred {
    pub fn write(_target: &str, _secret: &str) -> Result<(), String> {
        Err("Windows Credential Manager is only available on Windows".into())
    }
    pub fn read(_target: &str) -> Option<String> {
        None
    }
    pub fn delete(_target: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Store a key in Windows Credential Manager (never persisted to files).
pub fn set_key(env_name: &str, secret: &str) -> Result<(), String> {
    if !is_managed(env_name) {
        return Err(format!("unsupported key name: {env_name}"));
    }
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return delete_key(env_name);
    }
    win_cred::write(&target_name(env_name), trimmed)
}

/// Remove a key from Windows Credential Manager.
pub fn delete_key(env_name: &str) -> Result<(), String> {
    if !is_managed(env_name) {
        return Err(format!("unsupported key name: {env_name}"));
    }
    win_cred::delete(&target_name(env_name))
}

/// Read a key from Credential Manager, falling back to the current process env.
/// Internal to Rust — never expose raw values to the frontend.
pub fn get_key(env_name: &str) -> Option<String> {
    if !is_managed(env_name) {
        return None;
    }
    win_cred::read(&target_name(env_name)).or_else(|| {
        std::env::var(env_name)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    })
}

/// Presence map (`env_name -> "vault" | "env" | "missing"`) safe to show in the UI.
pub fn key_status() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (env_name, _) in MANAGED_KEYS {
        let state = if win_cred::read(&target_name(env_name)).is_some() {
            "vault"
        } else if std::env::var(env_name)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            "env"
        } else {
            "missing"
        };
        map.insert((*env_name).to_string(), state.to_string());
    }
    map
}

/// Collect all available managed keys to pass strictly to the child brain process.
pub fn brain_env_keys() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (env_name, _) in MANAGED_KEYS {
        if let Some(val) = get_key(env_name) {
            out.push(((*env_name).to_string(), val));
        }
    }
    out
}
