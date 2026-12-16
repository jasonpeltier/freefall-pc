# Freefall for Windows

Freefall for Windows provides full feature parity with the macOS app on Windows 10/11 (x64):

- **Native Desktop App (`desktop/`)**: Tauri v2 system-tray popover with onboarding, mode switcher (**Dry-run**, **Background**, **Drive**, **Guide**), multi-monitor display & Private-mode per-app picker, WASAPI microphone selector, global show/hide shortcut (`Ctrl+Shift+F`, `Ctrl+Alt+F`, `Alt+Space`), Windows Credential Manager key vault (OpenRouter, Anthropic, Gemini, OpenAI, DeepSeek, Jev / TypeSafe), **Memory** (`~/.freefall/memory.json` → `memory.set`), **Routines** (`~/.freefall/routines.json` → `routines.set`, 1-click save & replay), Per-App Notes, On-Device Offline STT manager, interactive confirmation banners, Drive consent gate, Launch-at-Login (`HKCU\...\Run`), configurable capture resolution (`960`/`1024`/`1280`/`1920` px) + Gemini `mediaResolution`, and a warm concurrent dry-run **Model Arena**.
- **Capture & Privacy (`clients/windows/`)**: `Windows.Graphics.Capture` (multi-monitor full-screen or per-window Private mode), UI Automation element tables and background actions (never reading password values), `SendInput` Drive mode tagged with `EVENT_TAG`, and `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hooks (`Esc ×2` hard stop, `Esc ×1` silence + clear drawings).
- **Voice & Live Mode**: Native WASAPI 16 kHz mic capture (selectable device) & 24 kHz speaker playback, Windows SAPI 5 offline TTS, optional on-device ONNX STT (`parakeet:v3`, `whisper:small`, `whisper-local`), global `Ctrl+Space` / `Ctrl+Shift+Space` push-to-talk, and bidirectional Live mode (`gemini-live:gemini-4-live`, `gemini-live:gemini-3.8-live`, `openai-realtime:gpt-realtime-2.1`).
- **Interactive Transparent Overlay**: Borderless topmost Direct2D + DirectWrite layered window (`WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`), `SetWindowDisplayAffinity` (`draw.visible`), 7-state animated companion cursor, full `x-draw` Guide drawing primitives, clickable Approve/Cancel confirmation pill (anti-self-click `EVENT_TAG` guard), hover `×` dismiss & clipboard `Copy` on cards, 30 fps `HWND` window-tracking (`draw.event` `moved`), and UIA `IsPassword` collision guard (`draw_secure_field`).
- **Windows Security**: Native Win32 owner-only DACLs (`src/freefall/_win32.py`) on data, task, telemetry, and Codex CLI paths, plus per-launch `FREEFALL_OWNER_TOKEN` mutual HMAC-SHA256 authentication between the desktop app and local brain.

---

## Building & Running from Source (Windows)

### Prerequisites
- Python 3.12 or 3.13
- Rust toolchain (`rustup` / `cargo`)
- Node.js 20+ (`npm`)
- Microsoft Edge WebView2 Runtime (pre-installed on Windows 11)

### 1. Set up the Python brain
```powershell
cd C:\path\to\freefall-pc
python -m venv .venv
.\.venv\Scripts\python.exe -m pip install -e ".[dev]"
```

### 2. Build the release desktop app (`freefall-desktop.exe`)
```powershell
cd C:\path\to\freefall-pc\desktop
npm install
npm run build
cargo build --locked --release --manifest-path src-tauri\Cargo.toml
Start-Process .\src-tauri\target\release\freefall-desktop.exe
```

### 3. Headless CLI & Model Race
```powershell
cd C:\path\to\freefall-pc
.\.venv\Scripts\freefall.exe race --providers "gemini:gemini-3.1-flash-lite,anthropic:claude-haiku-5-5,openai:gpt-6-luna" --decider local --text "find the search box on screen"
```

---

## Building the Windows Installer (`.msi`)

`clients/windows/packaging/build-msi.ps1` builds a per-machine x64 MSI installer (`Freefall-<version>-x64.msi`) bundling:
- `bin\freefall-desktop.exe` (Start Menu **Freefall**)
- `bin\freefall-windows.exe` & `freefall.cmd` (Start Menu **Freefall CLI** + machine `PATH`)
- Signed python.org embeddable Python 3.13 + hash-locked `freefall` brain (`scripts/brain-lock-windows.txt`)

### Prerequisites for MSI builds
- Python 3.13 matching `$PythonVersion` in `build-msi.ps1`
- .NET SDK 8+ (`winget install Microsoft.DotNet.SDK.8`) for WiX Toolset 5
- Node.js + Rust toolchain

### Build command
```powershell
cd C:\path\to\freefall-pc
powershell -ExecutionPolicy Bypass -File clients\windows\packaging\build-msi.ps1 -HostPython py313
```

Pass `-SkipDesktop` to build the headless CLI-only MSI without Node/Tauri.

### Optional Authenticode Code Signing
Windows SmartScreen and Smart App Control trust signed binaries immediately. To sign `freefall-windows.exe`, `freefall-desktop.exe`, and the final `.msi` during the build using an installed certificate (from Windows Certificate Store + Windows SDK `signtool.exe`):

```powershell
cd C:\path\to\freefall-pc
powershell -ExecutionPolicy Bypass -File clients\windows\packaging\build-msi.ps1 `
  -HostPython py313 `
  -SignCertThumbprint "<YOUR_CERT_SHA1_THUMBPRINT>" `
  -TimestampUrl "http://timestamp.digicert.com"
```

### Verifying the MSI (in a clean test VM / CI runner, elevated)
```powershell
cd C:\path\to\freefall-pc
powershell -ExecutionPolicy Bypass -File clients\windows\packaging\check-msi.ps1 `
  -Msi clients\windows\packaging\out\Freefall-0.2.0-x64.msi
```
