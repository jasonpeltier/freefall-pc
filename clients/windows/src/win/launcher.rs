//! Real Windows `open` backend: resolves Start Menu `.lnk` shortcuts,
//! Registry `App Paths`, and System32 executables, and launches via
//! `ShellExecuteW` (or directly into the bound browser in Private mode).

use std::path::{Path, PathBuf};
use std::process::Command;

use freefall_client_core::backend::Launcher;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, SW_SHOWNORMAL};
use windows::core::PCWSTR;

use crate::launcher::{self, EnvView, OpenTarget};
use crate::win::probe;

pub struct WinLauncher {
    target: Option<TargetBinding>,
}

impl WinLauncher {
    pub fn new(target: Option<TargetBinding>) -> Self {
        WinLauncher { target }
    }
}

struct RealEnv {
    target: Option<TargetBinding>,
}

impl EnvView for RealEnv {
    fn home(&self) -> Option<String> {
        std::env::var("USERPROFILE").ok().filter(|s| !s.is_empty())
    }

    fn is_dir(&self, path: &str) -> bool {
        Path::new(path).is_dir()
    }

    fn start_menu_shortcuts(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (var, suffix) in [
            ("APPDATA", r"Microsoft\Windows\Start Menu\Programs"),
            ("PROGRAMDATA", r"Microsoft\Windows\Start Menu\Programs"),
        ] {
            if let Ok(base) = std::env::var(var) {
                let root = PathBuf::from(base).join(suffix);
                collect_lnk(&root, 0, &mut out);
            }
        }
        out
    }

    fn app_path(&self, exe: &str) -> Option<String> {
        let subkey = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(val) = read_reg_sz(root, &subkey) {
                let cleaned = val.trim().trim_matches('"').to_string();
                if Path::new(&cleaned).is_file() {
                    return Some(cleaned);
                }
            }
        }
        None
    }

    fn system_exe(&self, exe: &str) -> Option<String> {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let candidate = PathBuf::from(sys_root).join("System32").join(exe);
        candidate.is_file().then(|| candidate.to_string_lossy().into_owned())
    }

    fn private_target_exe(&self) -> Option<String> {
        self.target.and_then(|t| probe::image_path(t.pid))
    }
}

fn collect_lnk(dir: &Path, depth: usize, out: &mut Vec<(String, String)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_lnk(&path, depth + 1, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            out.push((stem.to_string(), path.to_string_lossy().into_owned()));
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_reg_sz(root: windows::Win32::System::Registry::HKEY, subkey: &str) -> Option<String> {
    let subkey_w = wide(subkey);
    let mut bytes: u32 = 0;
    // SAFETY: queries buffer size for a default REG_SZ value.
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status.0 != 0 || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut actual = bytes;
    // SAFETY: `buf` is at least `actual` bytes.
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut actual),
        )
    };
    if status.0 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn shell_open(target: &str, activate: bool) -> Result<(), String> {
    let verb = wide("open");
    let file = wide(target);
    let show = if activate { SW_SHOWNORMAL } else { SW_SHOWNOACTIVATE };
    // SAFETY: null-terminated UTF-16 strings outlive the call; returns an
    // HINSTANCE > 32 on success per ShellExecuteW documentation.
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            show,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err(format!("open_failed: ShellExecuteW returned {}", res.0 as isize));
    }
    Ok(())
}

impl Launcher for WinLauncher {
    fn open(&mut self, target: &str, mode: Mode, private_target: Option<&str>) -> Result<&'static str, String> {
        if mode.posts_nothing() {
            return Err("bad_command: open cannot run in dry-run or guide".into());
        }
        let env = RealEnv { target: self.target };
        let resolved = launcher::resolve(target, private_target, &env)?;
        let activate = mode == Mode::Drive;
        match resolved {
            OpenTarget::Folder(path) | OpenTarget::App(path) | OpenTarget::Mailto(path) => {
                shell_open(&path, activate)?;
            }
            OpenTarget::Link { url, browser: None } => {
                shell_open(&url, activate)?;
            }
            OpenTarget::Link {
                url,
                browser: Some(exe),
            } => {
                Command::new(&exe)
                    .arg(&url)
                    .spawn()
                    .map_err(|e| format!("open_failed: {e}"))?;
            }
        }
        Ok("noop")
    }
}
