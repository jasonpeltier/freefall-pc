//! Managed Python brain supervisor + concurrent `freefall race` runner.
//!
//! Spawns `python -m freefall serve` on loopback with a fresh per-launch
//! `FREEFALL_OWNER_TOKEN` and API keys loaded from Windows Credential Manager.
//! Computes mutual HMAC-SHA256 owner proofs matching `src/freefall/server/__init__.py`.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;

use crate::credentials;
use crate::settings::AppSettings;

type HmacSha256 = Hmac<Sha256>;

const OWNER_APP_ROLE: &[u8] = b"freefall owner app\n";
const OWNER_BRAIN_ROLE: &[u8] = b"freefall owner brain\n";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Compute hex HMAC-SHA256 matching `freefall.server.owner_proof`.
pub fn owner_proof(token: &str, is_brain: bool, nonce: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(token.as_bytes()).expect("HMAC accepts any key size");
    mac.update(if is_brain {
        OWNER_BRAIN_ROLE
    } else {
        OWNER_APP_ROLE
    });
    mac.update(nonce.as_bytes());
    hex(&mac.finalize().into_bytes())
}

pub fn random_hex(bytes: usize) -> String {
    let mut rng = rand::rng();
    let mut buf = vec![0u8; bytes];
    rng.fill(buf.as_mut_slice());
    hex(&buf)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Locate a Python interpreter that has `freefall` installed.
pub fn find_python() -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Ok(py) = std::env::var("FREEFALL_PYTHON")
        && PathBuf::from(&py).is_file()
    {
        return Ok((PathBuf::from(py), None));
    }
    // 1. Walk up from current exe or cwd looking for `.venv\Scripts\python.exe` or bundled `brain\python\python.exe`.
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut p = exe.parent().map(PathBuf::from);
        for _ in 0..6 {
            if let Some(dir) = p {
                roots.push(dir.clone());
                p = dir.parent().map(PathBuf::from);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut p = Some(cwd);
        for _ in 0..4 {
            if let Some(dir) = p {
                roots.push(dir.clone());
                p = dir.parent().map(PathBuf::from);
            }
        }
    }
    for root in roots {
        let bundled = root.join("brain").join("python").join("python.exe");
        if bundled.is_file() {
            return Ok((bundled, Some(root)));
        }
        let venv = root.join(".venv").join("Scripts").join("python.exe");
        if venv.is_file() {
            return Ok((venv, Some(root)));
        }
    }
    Err("Could not find Freefall's Python brain (.venv\\Scripts\\python.exe or brain\\python\\python.exe). Set FREEFALL_PYTHON if installed elsewhere.".into())
}

pub struct BrainSupervisor {
    child: Option<Child>,
    owner_token: Option<String>,
    pub port: u16,
    logs: Arc<Mutex<VecDeque<String>>>,
}

impl BrainSupervisor {
    pub fn new() -> Self {
        BrainSupervisor {
            child: None,
            owner_token: None,
            port: 8765,
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(200))),
        }
    }

    pub fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{}/v1/session", self.port)
    }

    /// Generate a fresh `(nonce, app_proof, expected_brain_proof)` if this app owns the brain.
    pub fn next_owner_proof(&self) -> Option<(String, String, String)> {
        let token = self.owner_token.as_ref()?;
        let nonce = random_hex(24); // 48 alphanumeric hex chars (matches ^[A-Za-z0-9]{32,128}$)
        let app = owner_proof(token, false, &nonce);
        let brain = owner_proof(token, true, &nonce);
        Some((nonce, app, brain))
    }

    pub fn recent_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn is_listening(&self) -> bool {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            drop(c.stdin.take());
            let _ = c.kill();
            let _ = c.wait();
        }
        self.owner_token = None;
    }

    /// Start (or restart) the managed local brain using the current settings and Credential Manager keys.
    pub fn restart(&mut self, settings: &AppSettings) -> Result<(), String> {
        self.stop();
        self.port = settings.brain_port;
        if !settings.auto_start_brain {
            return Ok(());
        }
        // If the configured port is already occupied by another program, pick a free loopback port
        // so our managed brain always launches cleanly with Credential Manager keys & owner token.
        if TcpListener::bind(("127.0.0.1", self.port)).is_err() {
            let fallback = TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| format!("failed to allocate loopback port: {e}"))?
                .local_addr()
                .map_err(|e| format!("failed to read loopback port: {e}"))?
                .port();
            self.push_log(format!(
                "Port {} is in use by another program; starting Freefall brain on 127.0.0.1:{}",
                self.port, fallback
            ));
            self.port = fallback;
        }
        let (python, repo_root) = find_python()?;
        let token = random_hex(32); // 64 hex chars (>= 32 required by server/__init__.py)

        let mut cmd = Command::new(&python);
        if python
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("brain\\python\\python.exe")
        {
            // Installed MSI embeddable Python runs isolated (-I) so host PYTHONPATH cannot hijack it.
            cmd.arg("-I");
        }
        cmd.args([
            "-m",
            "freefall",
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &self.port.to_string(),
            "--provider",
            &settings.provider,
            "--decider",
            &settings.decider,
            "--stt",
            &settings.stt,
        ]);
        if let Some(root) = &repo_root {
            cmd.current_dir(root);
        }
        cmd.env("FREEFALL_OWNER_TOKEN", &token);
        cmd.env("FREEFALL_EXIT_WITH_APP", "1");
        cmd.env(
            "FREEFALL_MAX_EDGE",
            settings.capture_max_width.clamp(320, 1920).to_string(),
        );
        if !settings.media_resolution.trim().is_empty() {
            cmd.env(
                "FREEFALL_MEDIA_RESOLUTION",
                settings.media_resolution.trim(),
            );
        }
        if !settings.tts_voice.trim().is_empty() {
            cmd.env("FREEFALL_TTS_VOICE", settings.tts_voice.trim());
        }
        cmd.env("PYTHONUNBUFFERED", "1");
        cmd.env(
            "FREEFALL_APP_KEYS",
            credentials::MANAGED_KEYS
                .iter()
                .map(|(k, _)| *k)
                .collect::<Vec<_>>()
                .join(","),
        );
        let secrets = credentials::brain_env_keys();
        let secret_values: Vec<String> = secrets.iter().map(|(_, v)| v.clone()).collect();
        for (k, v) in secrets {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to start brain: {e}"))?;

        if let Some(stdout) = child.stdout.take() {
            spawn_log_reader(stdout, self.logs.clone(), secret_values.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_log_reader(stderr, self.logs.clone(), secret_values);
        }

        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.is_listening() {
                self.child = Some(child);
                self.owner_token = Some(token);
                self.push_log(format!(
                    "Brain listening on 127.0.0.1:{} (provider={}, decider={})",
                    self.port, settings.provider, settings.decider
                ));
                return Ok(());
            }
            if let Ok(Some(status)) = child.try_wait() {
                let tail = self
                    .recent_logs()
                    .into_iter()
                    .rev()
                    .take(6)
                    .collect::<Vec<_>>();
                return Err(format!(
                    "Brain exited early ({status}): {}",
                    tail.join(" | ")
                ));
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        let _ = child.kill();
        Err("Brain did not start listening within 20 seconds".into())
    }

    fn push_log(&self, line: String) {
        if let Ok(mut q) = self.logs.lock() {
            while q.len() >= 150 {
                q.pop_front();
            }
            q.push_back(line);
        }
    }
}

impl Drop for BrainSupervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_log_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    logs: Arc<Mutex<VecDeque<String>>>,
    secrets: Vec<String>,
) {
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            let mut clean = line;
            for s in &secrets {
                if s.len() >= 8 && clean.contains(s.as_str()) {
                    clean = clean.replace(s.as_str(), "[REDACTED]");
                }
            }
            if let Ok(mut q) = logs.lock() {
                while q.len() >= 150 {
                    q.pop_front();
                }
                q.push_back(clean);
            }
        }
    });
}

fn home_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Try running `race` inside the already-running brain over its authenticated
/// loopback control socket (`~/.freefall/control-<port>.json`), reusing warm
/// pooled TLS connections and Anthropic prompt cache with zero Python startup.
fn try_warm_race(
    brain_port: u16,
    providers: &[String],
    decider: &str,
    task: &str,
    timeout_s: f64,
    max_edge: u32,
    media_resolution: &str,
) -> Option<Result<serde_json::Value, String>> {
    let ctrl_path = home_dir()
        .join(".freefall")
        .join(format!("control-{brain_port}.json"));
    let raw = std::fs::read_to_string(&ctrl_path).ok()?;
    let info: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let ctrl_port = info.get("port")?.as_u64()? as u16;
    let token = info.get("token")?.as_str()?;

    let addr = SocketAddr::from(([127, 0, 0, 1], ctrl_port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    let read_wait = Duration::from_secs_f64((timeout_s + 10.0).clamp(15.0, 130.0));
    let _ = stream.set_read_timeout(Some(read_wait));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = serde_json::json!({
        "token": token,
        "action": "race",
        "providers": providers,
        "decider": decider,
        "task": task,
        "timeout_s": timeout_s,
        "max_edge": max_edge.clamp(320, 1920),
        "media_resolution": media_resolution,
    });
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    stream.flush().ok()?;

    let mut resp_line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut resp_line).ok()?;
    if resp_line.trim().is_empty() {
        return None;
    }
    let resp: serde_json::Value = serde_json::from_str(&resp_line).ok()?;
    if let Some(val) = resp.get("value") {
        return Some(Ok(val.clone()));
    }
    if let Some(err) = resp.get("error").and_then(|e| e.as_str()) {
        return Some(Err(format!("warm race failed: {err}")));
    }
    None
}

/// Run a concurrent model race — warm via the running brain when available,
/// falling back to `python -m freefall race --json`.
pub fn run_race(
    brain_port: Option<u16>,
    providers: &[String],
    decider: &str,
    task: &str,
    timeout_s: f64,
    max_edge: u32,
    media_resolution: &str,
) -> Result<serde_json::Value, String> {
    if providers.is_empty() {
        return Err("Select at least one provider to race".into());
    }
    if task.trim().is_empty() {
        return Err("Enter a task prompt to race".into());
    }
    if let Some(port) = brain_port
        && let Some(res) = try_warm_race(
            port,
            providers,
            decider,
            task,
            timeout_s,
            max_edge,
            media_resolution,
        )
    {
        return res;
    }
    let (python, repo_root) = find_python()?;
    let mut cmd = Command::new(&python);
    let edge_str = max_edge.clamp(320, 1920).to_string();
    cmd.args([
        "-m",
        "freefall",
        "race",
        "--providers",
        &providers.join(","),
        "--decider",
        decider,
        "--text",
        task,
        "--max-edge",
        &edge_str,
        "--timeout",
        &format!("{timeout_s:.1}"),
        "--json",
    ]);
    if !media_resolution.trim().is_empty() {
        cmd.args(["--media-resolution", media_resolution.trim()]);
    }
    if let Some(root) = &repo_root {
        cmd.current_dir(root);
    }
    for (k, v) in credentials::brain_env_keys() {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run race: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stdout.trim().is_empty() {
        return Err(format!("race failed: {}", stderr.trim()));
    }
    serde_json::from_str(&stdout).map_err(|e| format!("bad race JSON ({e}): {}", stderr.trim()))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SpeechModelEntry {
    pub spec: String,
    pub status: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SpeechModelsStatus {
    pub runtime_state: String,
    pub detail: Option<String>,
    pub models: Vec<SpeechModelEntry>,
}

/// Inspect on-device ONNX speech-to-text models via `python -m freefall speech-model status`.
pub fn speech_model_status() -> SpeechModelsStatus {
    let Ok((python, repo_root)) = find_python() else {
        return SpeechModelsStatus {
            runtime_state: "unavailable".into(),
            detail: Some("Python brain not found".into()),
            models: Vec::new(),
        };
    };
    let mut cmd = Command::new(&python);
    cmd.args(["-m", "freefall", "speech-model", "status"]);
    if let Some(root) = &repo_root {
        cmd.current_dir(root);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(out) = cmd.output() else {
        return SpeechModelsStatus {
            runtime_state: "unavailable".into(),
            detail: Some("Failed to query speech models".into()),
            models: Vec::new(),
        };
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let mut runtime_state = "ready".to_string();
    let mut models = Vec::new();
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if matches!(line, "unavailable" | "needs-runtime") {
            runtime_state = line.to_string();
        } else if let Some((spec, status)) = line.split_once(' ') {
            models.push(SpeechModelEntry {
                spec: spec.trim().to_string(),
                status: status.trim().to_string(),
            });
        }
    }
    SpeechModelsStatus {
        runtime_state,
        detail: (!stderr.is_empty()).then_some(stderr),
        models,
    }
}

/// Install or remove an on-device ONNX speech-to-text model (`parakeet:v3`, `whisper:small`, ...).
pub fn manage_speech_model(action: &str, model: &str) -> Result<String, String> {
    if !matches!(action, "install" | "remove") {
        return Err(format!("invalid speech-model action: {action}"));
    }
    let (python, repo_root) = find_python()?;
    let mut cmd = Command::new(&python);
    cmd.args(["-m", "freefall", "speech-model", action, model]);
    if let Some(root) = &repo_root {
        cmd.current_dir(root);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run speech-model {action}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        return Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("speech-model {action} failed")
        });
    }
    Ok(stdout.lines().last().unwrap_or("ok").to_string())
}

/// Minimal standard Base64 decoder (zero extra crate dependencies).
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

/// Stream Gemini 3.8 Neural TTS 24 kHz PCM16 audio chunks from the running brain's
/// authenticated control socket. Returns `true` when neural audio was streamed (or
/// intentionally interrupted by `generation != epoch`), `false` to fall back to SAPI 5.
pub fn stream_neural_tts(
    brain_port: u16,
    voice: &str,
    text: &str,
    epoch: u64,
    generation: &std::sync::atomic::AtomicU64,
    on_pcm: &mut dyn FnMut(&[u8]),
) -> bool {
    use std::sync::atomic::Ordering;

    if voice.eq_ignore_ascii_case("sapi") || text.trim().is_empty() {
        return false;
    }
    let ctrl_path = home_dir()
        .join(".freefall")
        .join(format!("control-{brain_port}.json"));
    let Ok(raw) = std::fs::read_to_string(&ctrl_path) else {
        return false;
    };
    let Ok(info) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(ctrl_port) = info.get("port").and_then(|v| v.as_u64()).map(|p| p as u16) else {
        return false;
    };
    let Some(token) = info.get("token").and_then(|v| v.as_str()) else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], ctrl_port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = serde_json::json!({
        "token": token,
        "action": "tts",
        "text": text,
        "voice": voice,
        "style": "natural, warm, and concise",
    });
    let Ok(mut line) = serde_json::to_string(&req) else {
        return false;
    };
    line.push('\n');
    if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }

    let mut played_any = false;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    loop {
        if generation.load(Ordering::SeqCst) != epoch {
            return true;
        }
        resp_line.clear();
        match reader.read_line(&mut resp_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(resp_line.trim()) else {
            continue;
        };
        if let Some(b64) = val.get("pcm_b64").and_then(|v| v.as_str())
            && let Some(pcm) = decode_base64(b64)
            && !pcm.is_empty()
        {
            played_any = true;
            on_pcm(&pcm);
        } else if val.get("done").and_then(|v| v.as_bool()) == Some(true)
            || val.get("error").is_some()
        {
            break;
        }
    }
    played_any
}
