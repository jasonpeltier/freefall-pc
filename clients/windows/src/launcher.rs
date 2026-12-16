//! Windows `open "name"` resolution and validation, OS-neutral so every
//! security rule is unit-tested on any OS.
//!
//! Mirrors `app/Sources/FreefallCore/OpenTarget.swift` and
//! `src/freefall/open_links.py`: only `http`, `https` and `mailto` URLs are
//! allowed (other schemes fail closed with `open_scheme_refused`); paths only
//! resolve to existing plain folders (never arbitrary files or scripts); apps
//! resolve from Start Menu shortcuts, Registry `App Paths`, or System32.

/// What a validated `open "..."` line resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// An existing directory to open in Explorer.
    Folder(String),
    /// An executable or Start Menu `.lnk` shortcut to launch.
    App(String),
    /// A validated `http://` or `https://` URL. When `browser` is `Some`,
    /// Private mode restricts opening to that shared browser executable.
    Link { url: String, browser: Option<String> },
    /// A validated `mailto:` draft (refused in Private mode).
    Mailto(String),
}

const KNOWN_BROWSERS: &[&str] = &[
    "chrome",
    "msedge",
    "firefox",
    "brave",
    "vivaldi",
    "opera",
    "arc",
    "waterfox",
    "zen",
    "floorp",
    "thorium",
    "librewolf",
    "chromium",
];

/// Normalize an app or executable name for comparison (`"Notepad.exe"` -> `"notepad"`).
pub fn normalize_app(name: &str) -> String {
    let trimmed = name.trim().to_ascii_lowercase();
    trimmed.strip_suffix(".exe").unwrap_or(&trimmed).to_string()
}

/// Whether `name` refers to a known web browser executable.
pub fn is_browser(name: &str) -> bool {
    KNOWN_BROWSERS.contains(&normalize_app(name).as_str())
}

/// Validate a URL if `name` has an explicit URI scheme (`scheme:...`).
/// Returns `Ok(None)` for plain app/folder names and Windows drive paths (`C:\...`).
/// A refused scheme never falls through to an app lookup.
pub fn parse_link(name: &str) -> Result<Option<(String, bool)>, &'static str> {
    let text = name.trim();
    // Windows drive path (`C:\...` or `C:/...`), not a URI scheme.
    if is_windows_drive_path(text) {
        return Ok(None);
    }
    let Some(colon) = text.find(':') else {
        return Ok(None);
    };
    let scheme_raw = &text[..colon];
    if !is_scheme(scheme_raw) {
        return Ok(None);
    }
    let scheme = scheme_raw.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
        return Err("open_scheme_refused");
    }
    if text.len() > 200 || text.contains('\\') || text.contains('"') || text.contains('<') || text.contains('>') {
        return Err("open_invalid_url");
    }
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("open_invalid_url");
    }
    if !valid_percent_encoding(text) {
        return Err("open_invalid_url");
    }
    if scheme == "mailto" {
        validate_mailto(&text[colon + 1..])?;
        Ok(Some((text.to_string(), true)))
    } else {
        validate_http(&text[colon + 1..])?;
        Ok(Some((text.to_string(), false)))
    }
}

fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn is_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn valid_percent_encoding(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() || !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                return false;
            }
            let hi = hex_val(bytes[i + 1]);
            let lo = hex_val(bytes[i + 2]);
            let byte = (hi << 4) | lo;
            // Disallow decoded ASCII control characters (0x00..0x1F, 0x7F).
            if byte < 0x20 || byte == 0x7F {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    true
}

fn hex_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn validate_mailto(rest: &str) -> Result<(), &'static str> {
    if rest.starts_with("//") || rest.contains('#') {
        return Err("open_invalid_url");
    }
    let (addr, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let Some((local, domain)) = addr.split_once('@') else {
        return Err("open_invalid_url");
    };
    if local.is_empty()
        || domain.is_empty()
        || local
            .chars()
            .any(|c| matches!(c, '@' | '/' | ':' | ',' | ';' | '?' | '&' | '%'))
        || !domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        || !domain.contains('.')
    {
        return Err("open_invalid_url");
    }
    if let Some(q) = query
        && !q.is_empty()
    {
        for field in q.split('&') {
            let Some((k, _)) = field.split_once('=') else {
                return Err("open_invalid_url");
            };
            if !matches!(k.to_ascii_lowercase().as_str(), "subject" | "body") {
                return Err("open_invalid_url");
            }
        }
    }
    Ok(())
}

fn validate_http(rest: &str) -> Result<(), &'static str> {
    let Some(after_slashes) = rest.strip_prefix("//") else {
        return Err("open_invalid_url");
    };
    let authority = after_slashes.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains('%') || authority.ends_with(':') {
        return Err("open_invalid_url");
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return Err("open_invalid_url");
        };
        if ipv6.is_empty() {
            return Err("open_invalid_url");
        }
        let port = match tail {
            "" => None,
            t => t.strip_prefix(':').map(Some).ok_or("open_invalid_url")?,
        };
        (ipv6, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err("open_invalid_url");
    }
    if let Some(p) = port {
        let num: u16 = p.parse().map_err(|_| "open_invalid_url")?;
        if num == 0 {
            return Err("open_invalid_url");
        }
    }
    Ok(())
}

/// Spoken folder name -> subdirectory under the user's home folder (`""` = home itself).
pub fn well_known_folder(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "home" | "home folder" => Some(""),
        "desktop" => Some("Desktop"),
        "documents" => Some("Documents"),
        "downloads" => Some("Downloads"),
        "pictures" => Some("Pictures"),
        "music" => Some("Music"),
        "videos" | "movies" => Some("Videos"),
        "public" => Some("Public"),
        _ => None,
    }
}

/// Injected filesystem/registry view so resolution is pure and unit-tested on any OS.
pub trait EnvView {
    fn home(&self) -> Option<String>;
    fn is_dir(&self, path: &str) -> bool;
    /// Start Menu `.lnk` entries as `(display_stem, full_path)`.
    fn start_menu_shortcuts(&self) -> Vec<(String, String)>;
    /// Registry `App Paths\<exe>` lookup -> executable path.
    fn app_path(&self, exe: &str) -> Option<String>;
    /// `%SystemRoot%\System32\<exe>` if it exists.
    fn system_exe(&self, exe: &str) -> Option<String>;
    /// Executable path of the bound target process (Private mode).
    fn private_target_exe(&self) -> Option<String>;
}

/// Resolve `name` under the current Private-mode scope (if any).
pub fn resolve(name: &str, private_target: Option<&str>, env: &dyn EnvView) -> Result<OpenTarget, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("open_not_found".into());
    }
    if let Some((url, is_mailto)) = parse_link(trimmed).map_err(str::to_string)? {
        if is_mailto {
            if private_target.is_some() {
                return Err("off_target_app".into());
            }
            return Ok(OpenTarget::Mailto(url));
        }
        let browser = match private_target {
            None => None,
            Some(target) => {
                if !is_browser(target) {
                    return Err("off_target_app".into());
                }
                let exe = env
                    .private_target_exe()
                    .or_else(|| resolve_app(target, env))
                    .ok_or_else(|| "off_target_app".to_string())?;
                Some(exe)
            }
        };
        return Ok(OpenTarget::Link { url, browser });
    }

    // Explicit Windows folder path or `~` / `~\...`
    if is_windows_drive_path(trimmed) || trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        if private_target.is_some() {
            return Err("off_target_app".into());
        }
        let path = if trimmed == "~" {
            env.home().ok_or("open_not_found")?
        } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
            let home = env.home().ok_or("open_not_found")?;
            join_win(&home, &rest.replace('/', "\\"))
        } else {
            trimmed.replace('/', "\\")
        };
        return if env.is_dir(&path) {
            Ok(OpenTarget::Folder(path))
        } else {
            Err("open_not_found".into())
        };
    }

    // Well-known folder name ("Downloads", "Desktop", ...)
    if let Some(sub) = well_known_folder(trimmed) {
        if private_target.is_some() {
            return Err("off_target_app".into());
        }
        if let Some(home) = env.home() {
            let path = if sub.is_empty() { home } else { join_win(&home, sub) };
            if env.is_dir(&path) {
                return Ok(OpenTarget::Folder(path));
            }
        }
    }

    // Reject path traversal or slash-separated strings for app names.
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err("open_not_found".into());
    }

    if let Some(target) = private_target
        && normalize_app(trimmed) != normalize_app(target)
    {
        return Err("off_target_app".into());
    }

    if let Some(app) = resolve_app(trimmed, env) {
        return Ok(OpenTarget::App(app));
    }
    Err("open_not_found".into())
}

fn resolve_app(name: &str, env: &dyn EnvView) -> Option<String> {
    let want = normalize_app(name);
    let exe_name = format!("{want}.exe");

    // 1. Exact case-insensitive match in Start Menu shortcuts.
    let mut matches: Vec<String> = env
        .start_menu_shortcuts()
        .into_iter()
        .filter(|(stem, _)| normalize_app(stem) == want)
        .map(|(_, path)| path)
        .collect();
    matches.sort();
    matches.dedup();
    if matches.len() == 1 {
        return matches.into_iter().next();
    }

    // 2. Registry App Paths (`HKCU`/`HKLM\...\App Paths\<name>.exe`).
    if let Some(path) = env.app_path(&exe_name) {
        return Some(path);
    }

    // 3. Standard System32 executable (`notepad.exe`, `calc.exe`, ...).
    env.system_exe(&exe_name)
}

fn join_win(base: &str, sub: &str) -> String {
    let base = base.trim_end_matches(['\\', '/']);
    let sub = sub.trim_start_matches(['\\', '/']);
    if sub.is_empty() {
        base.to_string()
    } else {
        format!("{base}\\{sub}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    struct FakeEnv {
        home: Option<String>,
        dirs: HashSet<String>,
        shortcuts: Vec<(String, String)>,
        app_paths: HashMap<String, String>,
        system_exes: HashMap<String, String>,
        target_exe: Option<String>,
    }

    impl Default for FakeEnv {
        fn default() -> Self {
            FakeEnv {
                home: Some(r"C:\FixtureHome".into()),
                dirs: [
                    r"C:\FixtureHome",
                    r"C:\FixtureHome\Downloads",
                    r"C:\FixtureHome\Desktop",
                    r"C:\FixtureHome\Videos",
                    r"C:\Work",
                ]
                .into_iter()
                .map(str::to_string)
                .collect(),
                shortcuts: vec![
                    (
                        "Visual Studio Code".into(),
                        r"C:\FixtureHome\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Visual Studio Code\Visual Studio Code.lnk".into(),
                    ),
                    (
                        "Google Chrome".into(),
                        r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Google Chrome.lnk".into(),
                    ),
                ],
                app_paths: HashMap::from([("chrome.exe".into(), r"C:\Program Files\Google\Chrome\Application\chrome.exe".into())]),
                system_exes: HashMap::from([("notepad.exe".into(), r"C:\Windows\System32\notepad.exe".into())]),
                target_exe: None,
            }
        }
    }

    impl EnvView for FakeEnv {
        fn home(&self) -> Option<String> {
            self.home.clone()
        }
        fn is_dir(&self, path: &str) -> bool {
            self.dirs.iter().any(|d| d.eq_ignore_ascii_case(path))
        }
        fn start_menu_shortcuts(&self) -> Vec<(String, String)> {
            self.shortcuts.clone()
        }
        fn app_path(&self, exe: &str) -> Option<String> {
            self.app_paths.get(&exe.to_ascii_lowercase()).cloned()
        }
        fn system_exe(&self, exe: &str) -> Option<String> {
            self.system_exes.get(&exe.to_ascii_lowercase()).cloned()
        }
        fn private_target_exe(&self) -> Option<String> {
            self.target_exe.clone()
        }
    }

    #[test]
    fn links_allow_only_safe_http_https_and_mailto() {
        assert_eq!(
            parse_link("https://example.com/path?a=1"),
            Ok(Some(("https://example.com/path?a=1".into(), false)))
        );
        assert_eq!(
            parse_link("mailto:hello@example.com?subject=Hi&body=There"),
            Ok(Some(("mailto:hello@example.com?subject=Hi&body=There".into(), true)))
        );
        assert_eq!(parse_link("C:\\FixtureHome\\Downloads"), Ok(None));
        for refused in [
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "ms-msdt:/id",
            "ftp://x.com",
        ] {
            assert_eq!(parse_link(refused), Err("open_scheme_refused"), "{refused}");
        }
        for invalid in [
            "https://user:pass@example.com",
            "https://example.com:0",
            "https://example.com/bad space",
            "https://example.com/%0d%0a",
            "https://example.com\\evil",
            "mailto://hello@example.com",
            "mailto:hello@example.com?attach=C:/secret",
            "mailto:hello@example.com#frag",
        ] {
            assert_eq!(parse_link(invalid), Err("open_invalid_url"), "{invalid}");
        }
    }

    #[test]
    fn resolves_folders_apps_and_links() {
        let env = FakeEnv::default();
        assert_eq!(
            resolve("Downloads", None, &env),
            Ok(OpenTarget::Folder(r"C:\FixtureHome\Downloads".into()))
        );
        assert_eq!(
            resolve("~/Desktop", None, &env),
            Ok(OpenTarget::Folder(r"C:\FixtureHome\Desktop".into()))
        );
        assert_eq!(
            resolve(r"C:\Work", None, &env),
            Ok(OpenTarget::Folder(r"C:\Work".into()))
        );
        assert_eq!(resolve(r"C:\Work\script.bat", None, &env), Err("open_not_found".into()));
        assert_eq!(
            resolve("Visual Studio Code", None, &env),
            Ok(OpenTarget::App(
                r"C:\FixtureHome\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Visual Studio Code\Visual Studio Code.lnk".into()
            ))
        );
        assert_eq!(
            resolve("chrome", None, &env),
            Ok(OpenTarget::App(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()
            ))
        );
        assert_eq!(
            resolve("Notepad", None, &env),
            Ok(OpenTarget::App(r"C:\Windows\System32\notepad.exe".into()))
        );
        assert_eq!(
            resolve("https://example.com", None, &env),
            Ok(OpenTarget::Link {
                url: "https://example.com".into(),
                browser: None
            })
        );
    }

    #[test]
    fn private_mode_restricts_apps_links_folders_and_mail() {
        let env = FakeEnv {
            target_exe: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
            ..Default::default()
        };
        assert_eq!(resolve("Downloads", Some("chrome"), &env), Err("off_target_app".into()));
        assert_eq!(resolve("Notepad", Some("chrome"), &env), Err("off_target_app".into()));
        assert_eq!(
            resolve("mailto:a@example.com", Some("chrome"), &env),
            Err("off_target_app".into())
        );
        assert_eq!(
            resolve("https://example.com", Some("chrome"), &env),
            Ok(OpenTarget::Link {
                url: "https://example.com".into(),
                browser: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into())
            })
        );
        assert_eq!(
            resolve("https://example.com", Some("notepad"), &env),
            Err("off_target_app".into())
        );
        assert_eq!(
            resolve("notepad.exe", Some("notepad"), &env),
            Ok(OpenTarget::App(r"C:\Windows\System32\notepad.exe".into()))
        );
    }
}
