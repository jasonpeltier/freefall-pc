mod autostart;
mod brain_manager;
mod credentials;
mod session_runner;
mod settings;
mod wake_word;

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Serialize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, State, WindowEvent};

use brain_manager::{BrainSupervisor, SpeechModelsStatus};
use session_runner::{DisplayView, MicView, SessionCmd, SessionHandle, SessionSnapshot};
use settings::{AppSettings, SavedRoutine};

struct AppState {
    settings: Mutex<AppSettings>,
    brain: Mutex<BrainSupervisor>,
    session: SessionHandle,
}

#[derive(Serialize)]
struct BootstrapPayload {
    settings: AppSettings,
    keys: BTreeMap<String, String>,
    managed_keys: Vec<(String, String)>,
    app_notes: BTreeMap<String, Vec<String>>,
    memory: Vec<String>,
    routines: Vec<SavedRoutine>,
    running_apps: Vec<String>,
    displays: Vec<DisplayView>,
    microphones: Vec<MicView>,
    launch_at_login: bool,
    session: SessionSnapshot,
    brain_logs: Vec<String>,
}

#[derive(Serialize)]
struct DevicesPayload {
    running_apps: Vec<String>,
    displays: Vec<DisplayView>,
    microphones: Vec<MicView>,
}

fn reconnect(state: &AppState) -> Result<(), String> {
    let settings = state.settings.lock().map_err(|_| "settings lock")?.clone();
    let (ws_url, owner_proof) = {
        let mut brain = state.brain.lock().map_err(|_| "brain lock")?;
        brain.restart(&settings)?;
        (brain.ws_url(), brain.next_owner_proof())
    };
    state.session.send(SessionCmd::Connect {
        settings: Box::new(settings),
        ws_url,
        owner_proof,
    });
    Ok(())
}

#[tauri::command]
fn get_bootstrap(state: State<'_, AppState>) -> Result<BootstrapPayload, String> {
    let settings = state.settings.lock().map_err(|_| "settings lock")?.clone();
    let brain_logs = state
        .brain
        .lock()
        .map(|b| b.recent_logs())
        .unwrap_or_default();
    Ok(BootstrapPayload {
        settings,
        keys: credentials::key_status(),
        managed_keys: credentials::MANAGED_KEYS
            .iter()
            .map(|(k, label)| ((*k).to_string(), (*label).to_string()))
            .collect(),
        app_notes: settings::load_app_notes(),
        memory: settings::load_memory(),
        routines: settings::load_routines(),
        running_apps: session_runner::list_running_apps(),
        displays: session_runner::list_displays(),
        microphones: session_runner::list_microphones(),
        launch_at_login: autostart::is_enabled(),
        session: state.session.snapshot(),
        brain_logs,
    })
}

#[tauri::command]
fn list_running_apps() -> Vec<String> {
    session_runner::list_running_apps()
}

#[tauri::command]
fn list_devices() -> DevicesPayload {
    DevicesPayload {
        running_apps: session_runner::list_running_apps(),
        displays: session_runner::list_displays(),
        microphones: session_runner::list_microphones(),
    }
}

#[tauri::command]
fn save_memory(state: State<'_, AppState>, facts: Vec<String>) -> Result<Vec<String>, String> {
    settings::save_memory(&facts)?;
    let saved = settings::load_memory();
    let enabled = state
        .settings
        .lock()
        .map(|s| s.memory_enabled)
        .unwrap_or(true);
    let wire = settings::format_memory_wire(&saved, enabled);
    state.session.send(SessionCmd::SyncMemory(wire));
    Ok(saved)
}

#[tauri::command]
fn save_routines(
    state: State<'_, AppState>,
    routines: Vec<SavedRoutine>,
) -> Result<Vec<SavedRoutine>, String> {
    settings::save_routines(&routines)?;
    let saved = settings::load_routines();
    state
        .session
        .send(SessionCmd::SyncRoutines(settings::routines_wire(&saved)));
    Ok(saved)
}

#[tauri::command]
fn run_routine(state: State<'_, AppState>, name: String) -> Result<(), String> {
    if !state.session.snapshot().connected {
        reconnect(&state)?;
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    state.session.send(SessionCmd::RunRoutine(name));
    Ok(())
}

#[tauri::command]
async fn get_speech_models() -> Result<SpeechModelsStatus, String> {
    tauri::async_runtime::spawn_blocking(brain_manager::speech_model_status)
        .await
        .map_err(|e| format!("speech-model status failed: {e}"))
}

#[tauri::command]
async fn manage_speech_model(action: String, model: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        brain_manager::manage_speech_model(&action, &model)
    })
    .await
    .map_err(|e| format!("speech-model task failed: {e}"))?
}

#[tauri::command]
fn save_settings(
    state: State<'_, AppState>,
    next: AppSettings,
    restart_session: bool,
) -> Result<AppSettings, String> {
    settings::save_settings(&next)?;
    {
        let mut cur = state.settings.lock().map_err(|_| "settings lock")?;
        *cur = next.clone();
    }
    if restart_session {
        reconnect(&state)?;
    } else {
        let wire = settings::format_memory_wire(&settings::load_memory(), next.memory_enabled);
        state.session.send(SessionCmd::SyncMemory(wire));
    }
    Ok(next)
}

#[tauri::command]
fn save_api_key(
    state: State<'_, AppState>,
    env_name: String,
    secret: String,
) -> Result<BTreeMap<String, String>, String> {
    credentials::set_key(&env_name, &secret)?;
    // Restart the managed brain so the newly saved key takes effect immediately.
    let _ = reconnect(&state);
    Ok(credentials::key_status())
}

#[tauri::command]
fn delete_api_key(
    state: State<'_, AppState>,
    env_name: String,
) -> Result<BTreeMap<String, String>, String> {
    credentials::delete_key(&env_name)?;
    let _ = reconnect(&state);
    Ok(credentials::key_status())
}

#[tauri::command]
fn save_app_notes(
    notes: BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    settings::save_app_notes(&notes)?;
    Ok(notes)
}

#[tauri::command]
fn connect_session(state: State<'_, AppState>) -> Result<(), String> {
    reconnect(&state)
}

#[tauri::command]
fn disconnect_session(state: State<'_, AppState>) -> Result<(), String> {
    state.session.send(SessionCmd::Disconnect);
    Ok(())
}

#[tauri::command]
fn send_task(state: State<'_, AppState>, text: String) -> Result<(), String> {
    if !state.session.snapshot().connected {
        reconnect(&state)?;
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    state.session.send(SessionCmd::SendText(text));
    Ok(())
}

#[tauri::command]
fn reply_confirm(
    state: State<'_, AppState>,
    confirm_id: String,
    approved: bool,
) -> Result<(), String> {
    state.session.send(SessionCmd::Confirm {
        confirm_id,
        approved,
    });
    Ok(())
}

#[tauri::command]
fn toggle_live(state: State<'_, AppState>, on: bool) -> Result<(), String> {
    state.session.send(SessionCmd::SetLive(on));
    Ok(())
}

#[tauri::command]
fn toggle_live_mute(state: State<'_, AppState>, muted: bool) -> Result<(), String> {
    state.session.send(SessionCmd::SetLiveMuted(muted));
    Ok(())
}

#[tauri::command]
fn test_voice(state: State<'_, AppState>) -> Result<(), String> {
    state.session.send(SessionCmd::TestVoice);
    Ok(())
}

#[tauri::command]
fn set_always_on_top(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    pinned: bool,
) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("main") {
        win.set_always_on_top(pinned)
            .map_err(|e| format!("set_always_on_top: {e}"))?;
    }
    if let Ok(mut cur) = state.settings.lock() {
        cur.always_on_top = pinned;
        let _ = settings::save_settings(&cur);
    }
    Ok(pinned)
}

#[tauri::command]
fn stop_now(state: State<'_, AppState>) -> Result<(), String> {
    state.session.send(SessionCmd::StopNow);
    Ok(())
}

#[tauri::command]
fn clear_drawings(state: State<'_, AppState>) -> Result<(), String> {
    state.session.send(SessionCmd::ClearDrawings);
    Ok(())
}

#[tauri::command]
fn demo_overlay(state: State<'_, AppState>) -> Result<(), String> {
    state.session.send(SessionCmd::DemoOverlay);
    Ok(())
}

#[tauri::command]
fn set_launch_at_login(enabled: bool) -> Result<bool, String> {
    autostart::set_enabled(enabled)
}

#[tauri::command]
fn get_brain_logs(state: State<'_, AppState>) -> Vec<String> {
    state
        .brain
        .lock()
        .map(|b| b.recent_logs())
        .unwrap_or_default()
}

#[tauri::command]
async fn run_model_race(
    state: State<'_, AppState>,
    providers: Vec<String>,
    decider: String,
    task: String,
    timeout_s: f64,
) -> Result<serde_json::Value, String> {
    let (brain_port, max_edge, media_res) = {
        let port = state
            .brain
            .lock()
            .ok()
            .and_then(|b| b.is_listening().then_some(b.port));
        let (edge, res) = state
            .settings
            .lock()
            .map(|s| (s.capture_max_width, s.media_resolution.clone()))
            .unwrap_or((1024, "medium".into()));
        (port, edge, res)
    };
    tauri::async_runtime::spawn_blocking(move || {
        brain_manager::run_race(
            brain_port, &providers, &decider, &task, timeout_s, max_edge, &media_res,
        )
    })
    .await
    .map_err(|e| format!("race task failed: {e}"))?
}

pub(crate) fn toggle_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
        } else {
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
        }
    }
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let loaded = settings::load_settings();
            if loaded.always_on_top
                && let Some(win) = app.get_webview_window("main")
            {
                let _ = win.set_always_on_top(true);
            }
            let session = SessionHandle::spawn(app.handle().clone());
            let state = AppState {
                settings: Mutex::new(loaded.clone()),
                brain: Mutex::new(BrainSupervisor::new()),
                session,
            };
            if loaded.onboarding_done && loaded.auto_start_brain {
                let _ = reconnect(&state);
            }
            app.manage(state);

            // System tray with Show/Hide, Stop (Esc x2), and Quit.
            let show_item =
                MenuItem::with_id(app, "show", "Show / Hide Freefall", true, None::<&str>)?;
            let stop_item =
                MenuItem::with_id(app, "stop", "Stop Agent (Esc ×2)", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit Freefall", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &stop_item, &quit_item])?;

            let mut tray = TrayIconBuilder::with_id("freefall-tray")
                .menu(&menu)
                .tooltip("Freefall for Windows")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => toggle_main_window(app),
                    "stop" => {
                        if let Some(st) = app.try_state::<AppState>() {
                            st.session.send(SessionCmd::StopNow);
                        }
                    }
                    "quit" => {
                        if let Some(st) = app.try_state::<AppState>() {
                            st.session.send(SessionCmd::Shutdown);
                            if let Ok(mut b) = st.brain.lock() {
                                b.stop();
                            }
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            let _ = tray.build(app)?;

            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the popover hides to the system tray (keep running in background).
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap,
            list_running_apps,
            list_devices,
            save_settings,
            save_api_key,
            delete_api_key,
            save_app_notes,
            save_memory,
            save_routines,
            run_routine,
            get_speech_models,
            manage_speech_model,
            connect_session,
            disconnect_session,
            send_task,
            reply_confirm,
            toggle_live,
            toggle_live_mute,
            test_voice,
            set_always_on_top,
            stop_now,
            clear_drawings,
            demo_overlay,
            set_launch_at_login,
            get_brain_logs,
            run_model_race,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Freefall desktop app");
}
