import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AppSettings,
  BootstrapPayload,
  DisplayView,
  MicView,
  RaceReport,
  SavedRoutine,
  SessionSnapshot,
  SpeechModelsStatus,
} from "./types";

type Tab = "agent" | "arena" | "settings" | "logs";

const PLANNER_PRESETS = [
  { label: "Demo (offline, no key)", value: "fake:demo" },
  { label: "OpenAI — GPT-6 Luna", value: "openai:gpt-6-luna" },
  { label: "Anthropic — Claude Haiku 5.5", value: "anthropic:claude-haiku-5-5" },
  { label: "Gemini 3.1 Flash Lite", value: "gemini:gemini-3.1-flash-lite" },
  { label: "Gemini Computer Use", value: "gemini-computer-use:gemini-3.5-flash-lite" },
  { label: "OpenRouter — Claude Haiku 5.5", value: "openrouter:anthropic/claude-haiku-5.5" },
  { label: "OpenRouter — Gemini 3.1 Flash Lite", value: "openrouter:google/gemini-3.1-flash-lite" },
  { label: "DeepSeek Flash", value: "deepseek:deepseek-flash" },
  { label: "Ollama (local)", value: "ollama:qwen2.5vl:7b" },
  { label: "ChatGPT Plan (Codex CLI)", value: "chatgpt:" },
];

const DECIDER_PRESETS = [
  { label: "Jev (TypeSafe API key)", value: "jev" },
  { label: "Jev via OpenRouter", value: "jev:openrouter:typesafe/jev-1.14" },
  { label: "Local (offline heuristics)", value: "local" },
  { label: "OpenAI Decisions (gpt-6-luna)", value: "openai:gpt-6-luna" },
];

const LIVE_PRESETS = [
  { label: "Gemini 4 Live (recommended)", value: "gemini-live:gemini-4-live" },
  { label: "Gemini 3.8 Live", value: "gemini-live:gemini-3.8-live" },
  { label: "Gemini 3.8 Live Extended Thinking", value: "gemini-live:gemini-3.8-live-extended-thinking" },
  { label: "OpenAI Realtime (gpt-realtime-2.1)", value: "openai-realtime:gpt-realtime-2.1" },
];

const VOICE_PRESETS = [
  { label: "Kore — Warm & clear (Gemini Neural)", value: "Kore" },
  { label: "Puck — Upbeat & friendly (Gemini Neural)", value: "Puck" },
  { label: "Aoede — Breezy & natural (Gemini Neural)", value: "Aoede" },
  { label: "Zephyr — Bright (Gemini Neural)", value: "Zephyr" },
  { label: "Charon — Calm & informative (Gemini Neural)", value: "Charon" },
  { label: "Fenrir — Warm & energetic (Gemini Neural)", value: "Fenrir" },
  { label: "Leda — Youthful (Gemini Neural)", value: "Leda" },
  { label: "Orus — Deep & steady (Gemini Neural)", value: "Orus" },
  { label: "Windows Offline (SAPI 5 — no internet)", value: "sapi" },
];

const STT_PRESETS = [
  { label: "OpenAI gpt-4o-mini-transcribe (cloud)", value: "openai:gpt-4o-mini-transcribe" },
  { label: "Deepgram Nova 3 (cloud)", value: "deepgram:nova-3" },
  { label: "On-device Parakeet v3 (offline CPU)", value: "parakeet:v3" },
  { label: "On-device Whisper Small (offline CPU)", value: "whisper:small" },
  { label: "Local Whisper Server (whisper-local)", value: "whisper-local" },
];

const ARENA_DEFAULTS = [
  "anthropic:claude-haiku-5-5",
  "gemini:gemini-3.1-flash-lite",
  "openai:gpt-6-luna",
  "openrouter:anthropic/claude-haiku-5.5",
  "fake:demo",
];

let state: BootstrapPayload | null = null;
let tab: Tab = "agent";
let taskDraft = "";
let driveModalOpen = false;
let onboardingStep = 0;
let raceSelected = new Set<string>(["fake:demo"]);
let raceCustom = "";
let raceTask = "find the search box on screen";
let raceDecider = "local";
let raceRunning = false;
let raceReport: RaceReport | null = null;
let raceError: string | null = null;
let newNoteApp = "";
let newNoteText = "";
let newMemoryFact = "";
let newRoutineName = "";
let newRoutineRequest = "";
let newRoutineTarget = "";
let candidateRoutineName = "";
let speechModels: SpeechModelsStatus | null = null;
let speechBusy = false;
let speechMsg: string | null = null;

function esc(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function dotClass(snap: SessionSnapshot): string {
  if (!snap.connected) return snap.last_error ? "err" : "";
  if (snap.pending_confirm) return "warn";
  if (snap.live_on || snap.ptt_active || ["Listening", "Thinking", "Working"].includes(snap.status_label)) {
    return "busy";
  }
  return "ok";
}

function privacyPill(s: AppSettings, snap: SessionSnapshot): string {
  const scope = s.private_app
    ? `Private: ${s.private_app}`
    : s.display_id > 1
      ? `Display ${s.display_id}`
      : "Screen";
  const prov = snap.provider || s.provider;
  return `${scope} → ${prov}`;
}

async function refreshBootstrap() {
  state = await invoke<BootstrapPayload>("get_bootstrap");
  if (state.keys["TYPESAFE_API_KEY"] !== "missing" && raceDecider === "local") {
    raceDecider = "jev";
  }
  render();
}

async function updateSettings(patch: Partial<AppSettings>, restart = true) {
  if (!state) return;
  const next: AppSettings = { ...state.settings, ...patch };
  try {
    state.settings = await invoke<AppSettings>("save_settings", { next, restartSession: restart });
    state.session.last_error = null;
  } catch (err) {
    state.session.last_error = String(err);
  }
  render();
}

function renderAgentTab(): string {
  if (!state) return "";
  const { settings, session, running_apps, displays, routines } = state;
  const modes: { id: AppSettings["mode"]; label: string }[] = [
    { id: "dry-run", label: "Dry-run" },
    { id: "background", label: "Background" },
    { id: "drive", label: "Drive" },
    { id: "guide", label: "Guide" },
  ];

  const confirmHtml = session.pending_confirm
    ? `
    <div class="confirm-banner">
      <div class="confirm-title">Confirmation required (${Math.round(session.pending_confirm.countdown_s)}s)</div>
      <div class="feed-text">${esc(session.pending_confirm.summary)}</div>
      <div class="row">
        <button class="btn danger" id="btn-confirm-no">Cancel</button>
        <button class="btn primary" id="btn-confirm-yes">Approve Now</button>
      </div>
    </div>`
    : "";

  const errHtml = session.last_error ? `<div class="error-banner">${esc(session.last_error)}</div>` : "";

  const feedHtml = session.feed.length
    ? session.feed
        .slice()
        .reverse()
        .map((item) => {
          const cls =
            item.kind === "error" || item.ok === false
              ? "err"
              : item.kind === "say"
                ? "say"
                : item.ok === true
                  ? "ok"
                  : "";
          return `<div class="feed-item"><span class="badge ${cls}">${esc(item.kind)}</span><span class="feed-text">${esc(item.text)}</span></div>`;
        })
        .join("")
    : `<div class="brand-sub">Ask Freefall below, or hold <b>${settings.ptt_shortcut === "ctrl+shift+space" ? "Ctrl+Shift+Space" : "Ctrl+Space"}</b> to speak.</div>`;

  const displayList: DisplayView[] = displays.length
    ? displays
    : [{ id: 1, width: 1920, height: 1080, is_primary: true }];
  const currentScopeVal = settings.private_app ? `app:${settings.private_app}` : `display:${settings.display_id || 1}`;
  const appOptions = [
    ...displayList.map(
      (d) =>
        `<option value="display:${d.id}" ${currentScopeVal === `display:${d.id}` ? "selected" : ""}>Whole screen — Display ${d.id} (${d.width}×${d.height}${d.is_primary ? ", Primary" : ""})</option>`,
    ),
    ...running_apps.map(
      (app) =>
        `<option value="app:${esc(app)}" ${settings.private_app?.toLowerCase() === app.toLowerCase() ? "selected" : ""}>Private: ${esc(app)}</option>`,
    ),
  ].join("");

  const enabledRoutines = routines.filter((r) => r.enabled && r.name.trim());
  const routinesBar = enabledRoutines.length
    ? `<div class="row" style="flex-wrap:wrap;gap:4px">
        ${enabledRoutines
          .slice(0, 6)
          .map(
            (r) =>
              `<button class="btn btn-quick-routine" data-routine="${esc(r.name)}" style="padding:3px 8px;font-size:11px">▶ ${esc(r.name)}</button>`,
          )
          .join("")}
      </div>`
    : "";

  const candidateHtml = session.last_routine_candidate
    ? `<div class="card" style="padding:8px 10px;border-color:rgba(74,222,128,0.35)">
        <div class="row-between">
          <span class="brand-sub" style="color:var(--text)">Last task can be saved as a Routine</span>
          <button class="btn" id="btn-dismiss-cand" style="padding:2px 6px;font-size:11px">×</button>
        </div>
        <div class="row" style="margin-top:4px">
          <input id="cand-routine-name" class="input" placeholder="Routine name (e.g. morning check)" value="${esc(candidateRoutineName)}" />
          <button class="btn primary" id="btn-save-cand" style="white-space:nowrap">Save Routine</button>
        </div>
      </div>`
    : "";

  return `
    ${errHtml}
    ${confirmHtml}
    ${candidateHtml}
    <div class="card">
      <div class="row">
        <input id="ask-input" class="input" placeholder="Ask Freefall to do something..." value="${esc(taskDraft)}" />
        <button class="btn primary" id="btn-send">Send</button>
      </div>
      <div class="row-between">
        <span class="brand-sub">
          ${
            session.live_on
              ? session.live_muted
                ? `Paused · say "${esc(settings.wake_phrase)}" or ${settings.mute_shortcut === "ctrl+alt+m" ? "Ctrl+Alt+M" : "Ctrl+Shift+M"}`
                : `Live · say "${esc(settings.pause_phrase)}" or ${settings.mute_shortcut === "ctrl+alt+m" ? "Ctrl+Alt+M" : "Ctrl+Shift+M"} to pause`
              : session.ptt_active
                ? "Listening (release shortcut to send)..."
                : `Hold ${settings.ptt_shortcut === "ctrl+shift+space" ? "Ctrl+Shift+Space" : "Ctrl+Space"} to talk · Esc ×2 stops`
          }
        </span>
        <div class="row">
          ${session.draw_count > 0 ? `<button class="btn" id="btn-clear-draw">Clear (${session.draw_count})</button>` : ""}
          <button class="btn ${settings.speak_replies ? "live-on" : ""}" id="btn-toggle-voice" title="Toggle spoken agent replies (TTS / Live audio)">
            ${settings.speak_replies ? "🔊 Voice" : "🔇 Muted"}
          </button>
          ${
            session.live_on
              ? `<button class="btn ${session.live_muted ? "primary" : ""}" id="btn-live-mute">
                  ${session.live_muted ? "Resume Mic" : "Pause Mic"}
                </button>`
              : ""
          }
          <button class="btn ${session.live_on ? "live-on" : ""}" id="btn-live" ${session.voice_local ? "disabled" : ""}>
            ${session.live_on ? "Live: ON" : "Live"}
          </button>
          <button class="btn danger" id="btn-stop">Stop</button>
        </div>
      </div>
      <div class="mic-bar-wrap"><div class="mic-bar-fill" style="width:${Math.round(session.mic_level * 100)}%"></div></div>
    </div>

    <div class="card">
      <div class="row-between">
        <span class="card-title">Mode</span>
        <span class="brand-sub">${session.connected ? "Connected" : "Offline"}</span>
      </div>
      <div class="segmented">
        ${modes
          .map(
            (m) =>
              `<button class="seg-btn ${m.id} ${settings.mode === m.id ? "active" : ""}" data-mode="${m.id}">${m.label}</button>`,
          )
          .join("")}
      </div>
      <div class="row">
        <select id="scope-select" class="select">${appOptions}</select>
        <button class="btn" id="btn-refresh-apps" title="Refresh running apps, monitors, and microphones">↻</button>
        <button class="btn" id="btn-reconnect">${session.connected ? "Reconnect" : "Connect"}</button>
      </div>
      ${routinesBar}
    </div>

    <div class="card" style="flex:1">
      <div class="row-between">
        <span class="card-title">Activity</span>
        <span class="brand-sub">Decider: ${esc(session.decider)}</span>
      </div>
      <div class="feed">${feedHtml}</div>
    </div>
  `;
}

function renderArenaTab(): string {
  if (!state) return "";
  const checkboxes = ARENA_DEFAULTS.map(
    (p) => `
    <label class="checkbox-row">
      <input type="checkbox" class="arena-cb" value="${esc(p)}" ${raceSelected.has(p) ? "checked" : ""} />
      <span>${esc(p)}</span>
    </label>`,
  ).join("");

  const resultsHtml = raceReport
    ? `
    <div class="card">
      <div class="row-between">
        <span class="card-title">Scoreboard (${raceReport.frame_size[0]}×${raceReport.frame_size[1]} · ${raceReport.warm ? "Warm" : "Cold"})</span>
        <span class="badge win">${raceReport.winner ? `Winner: ${esc(raceReport.winner)}` : "No winner"}</span>
      </div>
      <table class="race-table">
        <thead><tr><th>#</th><th>Provider</th><th>Net</th><th>1st</th><th>Total</th><th>Plan</th></tr></thead>
        <tbody>
          ${raceReport.entries
            .map((e, i) => {
              const isWin = e.provider === raceReport?.winner;
              const cacheTag =
                e.cached_tokens && e.cached_tokens > 0
                  ? ` <span class="badge ok">cache ${e.cached_tokens}</span>`
                  : "";
              const status = e.error
                ? `<span class="badge err">ERR</span> ${esc(e.error)}`
                : `${isWin ? '<span class="badge win">WIN</span> ' : ""}${esc(e.commands.join(" ; ") || "empty")}${cacheTag}`;
              return `<tr>
                <td>${i + 1}</td>
                <td>${esc(e.provider)}</td>
                <td>${e.headers_ms != null ? `${Math.round(e.headers_ms)}ms` : "-"}</td>
                <td>${e.first_cmd_ms != null ? `${Math.round(e.first_cmd_ms)}ms` : "-"}</td>
                <td>${Math.round(e.total_ms)}ms</td>
                <td>${status}</td>
              </tr>`;
            })
            .join("")}
        </tbody>
      </table>
    </div>`
    : "";

  return `
    <div class="card">
      <div class="card-title">Concurrent Model Arena (Dry-run)</div>
      <div class="brand-sub">Captures one live screenshot and races selected models concurrently — clicks nothing.</div>
      <div class="kv-row">${checkboxes}</div>
      <div class="kv-row">
        <label class="kv-label">Extra comma-separated providers (optional)</label>
        <input id="arena-custom" class="input" placeholder="ollama:qwen2.5vl:7b, gemini-computer-use:gemini-3.5-flash-lite" value="${esc(raceCustom)}" />
      </div>
      <div class="kv-row">
        <label class="kv-label">Safety Decider</label>
        <input id="arena-decider" class="input" value="${esc(raceDecider)}" />
      </div>
      <div class="kv-row">
        <label class="kv-label">Task prompt</label>
        <input id="arena-task" class="input" value="${esc(raceTask)}" />
      </div>
      <button class="btn primary" id="btn-run-race" ${raceRunning ? "disabled" : ""}>
        ${raceRunning ? "Racing models on live screen..." : "Race Models Now"}
      </button>
      ${raceError ? `<div class="error-banner">${esc(raceError)}</div>` : ""}
    </div>
    ${resultsHtml}
  `;
}

function renderSettingsTab(): string {
  if (!state) return "";
  const { settings, keys, managed_keys, app_notes, memory, routines, microphones } = state;

  const vaultRows = managed_keys
    .map(([envName, label]) => {
      const st = keys[envName] || "missing";
      const badgeText = st === "vault" ? "Windows Vault" : st === "env" ? "Env Var" : "Not set";
      return `
      <div class="kv-row">
        <div class="row-between">
          <span class="kv-label">${esc(label)} (${esc(envName)})</span>
          <span class="badge ${st}">${badgeText}</span>
        </div>
        <div class="row">
          <input type="password" class="input key-input" data-key="${esc(envName)}" placeholder="Paste key to save in Windows Credential Manager" />
          <button class="btn btn-save-key" data-key="${esc(envName)}">Save</button>
          ${st === "vault" ? `<button class="btn danger btn-del-key" data-key="${esc(envName)}">Del</button>` : ""}
        </div>
      </div>`;
    })
    .join("");

  const noteEntries = Object.entries(app_notes)
    .flatMap(([app, list]) =>
      list.map(
        (text, idx) =>
          `<div class="feed-item"><span class="badge">${esc(app)}</span><span class="feed-text" style="flex:1">${esc(text)}</span><button class="btn danger btn-del-note" data-app="${esc(app)}" data-idx="${idx}" style="padding:2px 6px">×</button></div>`,
      ),
    )
    .join("");

  const memoryEntries = memory
    .map(
      (fact, idx) =>
        `<div class="feed-item"><span class="feed-text" style="flex:1">${esc(fact)}</span><button class="btn danger btn-del-mem" data-idx="${idx}" style="padding:2px 6px">×</button></div>`,
    )
    .join("");

  const routineEntries = routines
    .map(
      (r, idx) =>
        `<div class="feed-item">
          <input type="checkbox" class="chk-toggle-routine" data-idx="${idx}" ${r.enabled ? "checked" : ""} title="Enable routine" />
          <span class="badge ${r.enabled ? "ok" : ""}">${esc(r.name)}</span>
          <span class="feed-text" style="flex:1">${esc(String((r.plan as Record<string, unknown>)?.request || ""))}</span>
          <button class="btn btn-run-routine" data-name="${esc(r.name)}" style="padding:2px 6px;font-size:11px">Run</button>
          <button class="btn danger btn-del-routine" data-idx="${idx}" style="padding:2px 6px">×</button>
        </div>`,
    )
    .join("");

  const micOptions = [
    `<option value="" ${!settings.microphone_id ? "selected" : ""}>System default microphone</option>`,
    ...microphones.map(
      (m) =>
        `<option value="${esc(m.id)}" ${settings.microphone_id === m.id ? "selected" : ""}>${esc(m.name)}${m.is_default ? " (Default)" : ""}</option>`,
    ),
  ].join("");

  const speechRows = speechModels
    ? speechModels.models.length
      ? speechModels.models
          .map(
            (m) => `<div class="feed-item">
              <span class="badge ${m.status === "ready" ? "ok" : ""}">${esc(m.spec)}</span>
              <span class="feed-text" style="flex:1">${esc(m.status)}</span>
              ${
                m.status === "ready"
                  ? `<button class="btn danger btn-speech-act" data-act="remove" data-model="${esc(m.spec)}" ${speechBusy ? "disabled" : ""} style="padding:2px 6px;font-size:11px">Remove</button>`
                  : `<button class="btn btn-speech-act" data-act="install" data-model="${esc(m.spec)}" ${speechBusy || speechModels?.runtime_state !== "ready" ? "disabled" : ""} style="padding:2px 6px;font-size:11px">Install</button>`
              }
            </div>`,
          )
          .join("")
      : `<div class="brand-sub">${esc(speechModels.detail || `Runtime status: ${speechModels.runtime_state}`)}</div>`
    : `<div class="brand-sub">Click "Check Offline STT" to inspect local ONNX speech models (Parakeet v3, Whisper Small).</div>`;

  return `
    <div class="card">
      <div class="card-title">Models & Decider</div>
      <div class="kv-row">
        <label class="kv-label">Planner preset</label>
        <select id="set-provider-preset" class="select">
          <option value="">Custom...</option>
          ${PLANNER_PRESETS.map((p) => `<option value="${esc(p.value)}" ${settings.provider === p.value ? "selected" : ""}>${esc(p.label)}</option>`).join("")}
        </select>
      </div>
      <div class="kv-row">
        <label class="kv-label">Planner model (vendor:model)</label>
        <input id="set-provider" class="input" value="${esc(settings.provider)}" />
      </div>
      <div class="kv-row">
        <label class="kv-label">Decision model (Jev, OpenAI Decisions, or local)</label>
        <select id="set-decider-preset" class="select">
          <option value="">Custom...</option>
          ${DECIDER_PRESETS.map((d) => `<option value="${esc(d.value)}" ${settings.decider === d.value ? "selected" : ""}>${esc(d.label)}</option>`).join("")}
        </select>
        <input id="set-decider" class="input" value="${esc(settings.decider)}" />
      </div>
      <div class="kv-row">
        <label class="kv-label">Speech-to-text (--stt)</label>
        <select id="set-stt-preset" class="select">
          <option value="">Custom...</option>
          ${STT_PRESETS.map((s) => `<option value="${esc(s.value)}" ${settings.stt === s.value ? "selected" : ""}>${esc(s.label)}</option>`).join("")}
        </select>
        <input id="set-stt" class="input" value="${esc(settings.stt)}" />
      </div>
      <div class="kv-row">
        <label class="kv-label">Live mode provider</label>
        <select id="set-live-preset" class="select">
          <option value="">Custom...</option>
          ${LIVE_PRESETS.map((l) => `<option value="${esc(l.value)}" ${settings.live_provider === l.value ? "selected" : ""}>${esc(l.label)}</option>`).join("")}
        </select>
        <input id="set-live-provider" class="input" value="${esc(settings.live_provider)}" />
      </div>
      <div class="kv-row">
        <label class="kv-label">Capture resolution (smaller = faster TTFT &amp; lower cost)</label>
        <select id="set-capture-width" class="select">
          <option value="960" ${settings.capture_max_width === 960 ? "selected" : ""}>Fast (960 px — ~44% fewer vision tokens)</option>
          <option value="1024" ${settings.capture_max_width === 1024 ? "selected" : ""}>Balanced (1024 px — recommended)</option>
          <option value="1280" ${settings.capture_max_width === 1280 ? "selected" : ""}>Sharp (1280 px)</option>
          <option value="1920" ${settings.capture_max_width === 1920 ? "selected" : ""}>Native (1920 px — slowest)</option>
        </select>
      </div>
      <div class="kv-row">
        <label class="kv-label">Gemini vision detail (mediaResolution)</label>
        <select id="set-media-res" class="select">
          <option value="low" ${settings.media_resolution === "low" ? "selected" : ""}>Low (fastest Gemini TTFT)</option>
          <option value="medium" ${settings.media_resolution === "medium" ? "selected" : ""}>Medium (balanced, recommended)</option>
          <option value="high" ${settings.media_resolution === "high" ? "selected" : ""}>High (tiny text)</option>
          <option value="" ${settings.media_resolution === "" ? "selected" : ""}>Model default</option>
        </select>
      </div>
      <button class="btn primary" id="btn-save-models">Save & Restart Brain</button>
    </div>

    <div class="card">
      <div class="card-title">Windows Credential Manager Vault</div>
      <div class="brand-sub">Keys are stored encrypted per-user in Windows Credential Manager and handed only to the local brain process.</div>
      ${vaultRows}
    </div>

    <div class="card">
      <div class="card-title">Voice, Safety & Privacy</div>
      <div class="row-between">
        <label class="checkbox-row">
          <input type="checkbox" id="chk-speak" ${settings.speak_replies ? "checked" : ""} />
          <span>Speak agent replies aloud (Gemini Neural Voice)</span>
        </label>
        <button class="btn" id="btn-test-voice" style="padding:3px 8px;font-size:11px">Test Voice</button>
      </div>
      <div class="kv-row">
        <label class="kv-label">Agent voice (Live mode + spoken replies)</label>
        <select id="set-voice" class="select">
          ${VOICE_PRESETS.map((v) => `<option value="${esc(v.value)}" ${settings.tts_voice === v.value ? "selected" : ""}>${esc(v.label)}</option>`).join("")}
        </select>
      </div>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-echo-guard" ${settings.echo_guard_enabled ? "checked" : ""} />
        <span>Speaker echo guard (mute mic while Freefall speaks so it never hears itself)</span>
      </label>
      <div class="kv-row">
        <label class="kv-label">Microphone (WASAPI capture device)</label>
        <div class="row">
          <select id="set-mic" class="select">${micOptions}</select>
          <button class="btn" id="btn-refresh-mics" title="Refresh audio devices">↻</button>
        </div>
      </div>
      <div class="kv-row">
        <label class="kv-label">Push-to-talk shortcut</label>
        <select id="set-ptt" class="select">
          <option value="ctrl+space" ${settings.ptt_shortcut === "ctrl+space" ? "selected" : ""}>Ctrl + Space</option>
          <option value="ctrl+shift+space" ${settings.ptt_shortcut === "ctrl+shift+space" ? "selected" : ""}>Ctrl + Shift + Space</option>
        </select>
      </div>
      <div class="kv-row">
        <label class="kv-label">Global show/hide Freefall shortcut</label>
        <select id="set-open-shortcut" class="select">
          <option value="ctrl+shift+f" ${settings.open_shortcut === "ctrl+shift+f" ? "selected" : ""}>Ctrl + Shift + F (recommended)</option>
          <option value="ctrl+alt+f" ${settings.open_shortcut === "ctrl+alt+f" ? "selected" : ""}>Ctrl + Alt + F</option>
          <option value="alt+space" ${settings.open_shortcut === "alt+space" ? "selected" : ""}>Alt + Space</option>
          <option value="off" ${settings.open_shortcut === "off" ? "selected" : ""}>Off</option>
        </select>
      </div>
      <div class="kv-row">
        <label class="kv-label">Global Pause / Resume Live listening shortcut</label>
        <select id="set-mute-shortcut" class="select">
          <option value="ctrl+shift+m" ${settings.mute_shortcut === "ctrl+shift+m" ? "selected" : ""}>Ctrl + Shift + M (recommended)</option>
          <option value="ctrl+alt+m" ${settings.mute_shortcut === "ctrl+alt+m" ? "selected" : ""}>Ctrl + Alt + M</option>
          <option value="off" ${settings.mute_shortcut === "off" ? "selected" : ""}>Off</option>
        </select>
      </div>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-wake-word" ${settings.wake_word_enabled ? "checked" : ""} />
        <span>Offline wake word while Live is paused (stays 100% on-device)</span>
      </label>
      <div class="row">
        <div class="kv-row" style="flex:1">
          <label class="kv-label">Wake phrase</label>
          <input id="set-wake-phrase" class="input" value="${esc(settings.wake_phrase)}" placeholder="hey freefall" />
        </div>
        <div class="kv-row" style="flex:1">
          <label class="kv-label">Pause phrase</label>
          <input id="set-pause-phrase" class="input" value="${esc(settings.pause_phrase)}" placeholder="freefall pause" />
        </div>
      </div>
      <div class="row">
        <button class="btn" id="btn-save-phrases">Save Voice Phrases</button>
      </div>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-floating-hud" ${settings.floating_hud_enabled ? "checked" : ""} />
        <span>Show always-on-top floating HUD pill above full-screen apps</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-drive" ${settings.drive_allowed ? "checked" : ""} />
        <span>Allow Drive mode (real mouse & keyboard via SendInput)</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-confirm" ${settings.confirmations ? "checked" : ""} />
        <span>Ask before sends, deletes, payments, and credentials</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-notes" ${settings.app_notes_enabled ? "checked" : ""} />
        <span>Send per-app notes for the active/target app</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-memory" ${settings.memory_enabled ? "checked" : ""} />
        <span>Send saved Memory facts to the model (memory.set)</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-overlay" ${settings.overlay_enabled ? "checked" : ""} />
        <span>Transparent click-through overlay (Guide drawing + companion cursor)</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-draw-visible" ${settings.draw_visible_to_model ? "checked" : ""} />
        <span>Let the model see its own Guide drawings (draw.visible)</span>
      </label>
      <label class="checkbox-row">
        <input type="checkbox" id="chk-autostart" ${state.launch_at_login ? "checked" : ""} />
        <span>Start Freefall when I sign in to Windows</span>
      </label>
      <div class="row">
        <button class="btn" id="btn-demo-overlay">Preview Overlay</button>
        <button class="btn" id="btn-replay-onboarding">Replay Onboarding Wizard</button>
      </div>
    </div>

    <div class="card">
      <div class="row-between">
        <span class="card-title">On-Device Offline Speech (ONNX STT)</span>
        <button class="btn" id="btn-check-stt" ${speechBusy ? "disabled" : ""}>${speechBusy ? "Working..." : "Check Offline STT"}</button>
      </div>
      ${speechMsg ? `<div class="brand-sub" style="color:var(--text)">${esc(speechMsg)}</div>` : ""}
      <div class="feed">${speechRows}</div>
    </div>

    <div class="card">
      <div class="card-title">Memory (~/.freefall/memory.json)</div>
      <div class="brand-sub">Persistent preferences and context sent to the brain when Memory is enabled.</div>
      <div class="row">
        <input id="mem-input" class="input" placeholder="e.g. Prefer dark mode, work email is in Outlook" value="${esc(newMemoryFact)}" />
        <button class="btn" id="btn-add-mem">Add</button>
      </div>
      <div class="feed">${memoryEntries || '<div class="brand-sub">No saved memory facts yet.</div>'}</div>
    </div>

    <div class="card">
      <div class="card-title">Routines (~/.freefall/routines.json)</div>
      <div class="brand-sub">Say "run &lt;name&gt;" or click Run to replay a saved routine.</div>
      <div class="row">
        <input id="rt-name" class="input" placeholder="Name (e.g. inbox)" value="${esc(newRoutineName)}" style="max-width:120px" />
        <input id="rt-req" class="input" placeholder="Task (e.g. open Outlook and check unread)" value="${esc(newRoutineRequest)}" />
      </div>
      <div class="row">
        <input id="rt-target" class="input" placeholder="Target app or Screen (optional)" value="${esc(newRoutineTarget)}" />
        <button class="btn" id="btn-add-routine">Save Routine</button>
      </div>
      <div class="feed">${routineEntries || '<div class="brand-sub">No saved routines yet.</div>'}</div>
    </div>

    <div class="card">
      <div class="card-title">Per-App Notes (~/.freefall/app-notes.json)</div>
      <div class="row">
        <input id="note-app" class="input" placeholder="App (e.g. Outlook)" value="${esc(newNoteApp)}" style="max-width:130px" />
        <input id="note-text" class="input" placeholder="Rule for this app..." value="${esc(newNoteText)}" />
        <button class="btn" id="btn-add-note">Add</button>
      </div>
      <div class="feed">${noteEntries || '<div class="brand-sub">No per-app notes yet.</div>'}</div>
    </div>
  `;
}

function renderLogsTab(): string {
  if (!state) return "";
  return `
    <div class="card" style="flex:1">
      <div class="row-between">
        <span class="card-title">Brain Process Logs</span>
        <button class="btn" id="btn-refresh-logs">Refresh</button>
      </div>
      <div class="log-box">${esc(state.brain_logs.join("\n") || "No brain logs yet.")}</div>
    </div>
  `;
}

function renderModals(): string {
  if (!state) return "";
  if (driveModalOpen) {
    return `
      <div class="modal-backdrop">
        <div class="modal">
          <div style="font-size:15px;font-weight:700;color:#fcd34d">Allow Drive mode?</div>
          <div style="font-size:12.5px;color:var(--muted)">
            Drive mode moves your real Windows mouse and sends real keyboard input via <code>SendInput</code>.
            Moving your mouse or typing immediately takes back control, and pressing <b>Esc twice</b> stops everything.
            Note: Windows blocks hooks while an Administrator window has focus.
          </div>
          <div class="row" style="justify-content:flex-end">
            <button class="btn" id="btn-drive-cancel">Keep Dry-run</button>
            <button class="btn primary" id="btn-drive-approve">Allow Drive Mode</button>
          </div>
        </div>
      </div>
    `;
  }

  if (!state.settings.onboarding_done) {
    const steps = [
      `
        <div style="font-size:16px;font-weight:700">Welcome to Freefall for Windows</div>
        <div style="font-size:12.5px;color:var(--muted)">
          Talk or type, and Freefall plans clicks and keys on your PC. It starts in <b>Dry-run</b> mode (clicks nothing)
          and enforces safety confirmations before sending, deleting, or paying.
        </div>
        <div class="error-banner" style="background:rgba(255,106,53,0.1);border-color:rgba(255,106,53,0.35);color:var(--text)">
          <b>What leaves your PC:</b> When connected with a cloud model, Freefall sends screen frames, push-to-talk audio,
          and target-app accessibility text to the provider you choose. Use <b>Demo</b> or <b>Ollama</b> to keep everything offline.
        </div>
        <div class="row" style="justify-content:flex-end">
          <button class="btn primary" id="ob-next">Accept & Continue</button>
        </div>
      `,
      `
        <div style="font-size:16px;font-weight:700">Pick your model & decider</div>
        <div class="kv-row">
          <label class="kv-label">Planner model (Demo needs no key)</label>
          <select id="ob-provider" class="select">
            ${PLANNER_PRESETS.map((p) => `<option value="${esc(p.value)}" ${state?.settings.provider === p.value ? "selected" : ""}>${esc(p.label)}</option>`).join("")}
          </select>
        </div>
        <div class="kv-row">
          <label class="kv-label">Decision model (you can use your Jev account here)</label>
          <select id="ob-decider" class="select">
            ${DECIDER_PRESETS.map((d) => `<option value="${esc(d.value)}" ${state?.settings.decider === d.value ? "selected" : ""}>${esc(d.label)}</option>`).join("")}
          </select>
        </div>
        <div class="row-between">
          <button class="btn" id="ob-back">Back</button>
          <button class="btn primary" id="ob-finish">Start in Dry-run</button>
        </div>
      `,
    ];
    return `<div class="modal-backdrop"><div class="modal">${steps[onboardingStep] || steps[0]}</div></div>`;
  }
  return "";
}

function render() {
  const root = document.getElementById("app");
  if (!root || !state) return;
  const prevContentScroll = root.querySelector<HTMLElement>(".content")?.scrollTop ?? 0;
  const prevFeedScroll = root.querySelector<HTMLElement>(".feed")?.scrollTop ?? 0;
  const active = document.activeElement as HTMLInputElement | HTMLTextAreaElement | null;
  const activeId = active?.id || null;
  const selStart = active && "selectionStart" in active ? active.selectionStart : null;
  const selEnd = active && "selectionEnd" in active ? active.selectionEnd : null;

  const { settings, session } = state;
  const body =
    tab === "agent"
      ? renderAgentTab()
      : tab === "arena"
        ? renderArenaTab()
        : tab === "settings"
          ? renderSettingsTab()
          : renderLogsTab();

  root.innerHTML = `
    <header class="topbar">
      <div class="brand">
        <div class="brand-mark">F</div>
        <div>
          <div class="brand-title">Freefall</div>
          <div class="brand-sub" id="topbar-sub">${esc(session.status_label)} · ${esc(session.mode)}</div>
        </div>
      </div>
      <div class="row" style="gap:6px">
        <button class="btn ${settings.always_on_top ? "live-on" : ""}" id="btn-pin-window" title="Keep Freefall window pinned above other apps" style="padding:4px 8px;font-size:11px">
          ${settings.always_on_top ? "📌 Pinned" : "📌 Pin"}
        </button>
        <div class="status-pill" title="${esc(privacyPill(settings, session))}">
          <span class="dot ${dotClass(session)}" id="topbar-dot"></span>
          <span id="topbar-pill-text">${esc(privacyPill(settings, session))}</span>
        </div>
      </div>
    </header>
    <nav class="tabs">
      <button class="tab-btn ${tab === "agent" ? "active" : ""}" data-tab="agent">Agent</button>
      <button class="tab-btn ${tab === "arena" ? "active" : ""}" data-tab="arena">Model Arena</button>
      <button class="tab-btn ${tab === "settings" ? "active" : ""}" data-tab="settings">Settings</button>
      <button class="tab-btn ${tab === "logs" ? "active" : ""}" data-tab="logs">Logs</button>
    </nav>
    <main class="content">${body}</main>
    ${renderModals()}
  `;

  bindEvents();

  const contentEl = root.querySelector<HTMLElement>(".content");
  if (contentEl && prevContentScroll > 0) contentEl.scrollTop = prevContentScroll;
  const feedEl = root.querySelector<HTMLElement>(".feed");
  if (feedEl && prevFeedScroll > 0) feedEl.scrollTop = prevFeedScroll;
  if (activeId) {
    const nextActive = document.getElementById(activeId) as HTMLInputElement | HTMLTextAreaElement | null;
    if (nextActive) {
      nextActive.focus({ preventScroll: true });
      if (selStart !== null && selEnd !== null && "setSelectionRange" in nextActive) {
        try {
          nextActive.setSelectionRange(selStart, selEnd);
        } catch {
          // ignore non-text inputs
        }
      }
    }
  }
}

function bindEvents() {
  document.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((btn) => {
    btn.onclick = async () => {
      tab = btn.dataset.tab as Tab;
      if (tab === "logs" && state) {
        state.brain_logs = await invoke<string[]>("get_brain_logs");
      }
      render();
    };
  });

  // Agent tab
  const askInput = document.getElementById("ask-input") as HTMLInputElement | null;
  if (askInput) {
    askInput.oninput = () => {
      taskDraft = askInput.value;
    };
    askInput.onkeydown = (e) => {
      if (e.key === "Enter" && taskDraft.trim()) {
        document.getElementById("btn-send")?.click();
      }
    };
  }
  const sendBtn = document.getElementById("btn-send");
  if (sendBtn) {
    sendBtn.onclick = async () => {
      if (!taskDraft.trim()) return;
      const text = taskDraft.trim();
      taskDraft = "";
      render();
      try {
        await invoke("send_task", { text });
      } catch (err) {
        if (state) state.session.last_error = String(err);
        render();
      }
    };
  }
  const stopBtn = document.getElementById("btn-stop");
  if (stopBtn) stopBtn.onclick = () => invoke("stop_now");
  const clearDrawBtn = document.getElementById("btn-clear-draw");
  if (clearDrawBtn) clearDrawBtn.onclick = () => invoke("clear_drawings");
  const liveBtn = document.getElementById("btn-live");
  if (liveBtn && state) {
    liveBtn.onclick = () => invoke("toggle_live", { on: !state!.session.live_on });
  }
  const liveMuteBtn = document.getElementById("btn-live-mute");
  if (liveMuteBtn && state) {
    liveMuteBtn.onclick = () => invoke("toggle_live_mute", { muted: !state!.session.live_muted });
  }
  const voiceToggleBtn = document.getElementById("btn-toggle-voice");
  if (voiceToggleBtn && state) {
    voiceToggleBtn.onclick = () => updateSettings({ speak_replies: !state!.settings.speak_replies }, true);
  }
  const pinBtn = document.getElementById("btn-pin-window");
  if (pinBtn && state) {
    pinBtn.onclick = async () => {
      if (!state) return;
      const next = !state.settings.always_on_top;
      state.settings.always_on_top = await invoke<boolean>("set_always_on_top", { pinned: next });
      render();
    };
  }
  const reconnectBtn = document.getElementById("btn-reconnect");
  if (reconnectBtn) {
    reconnectBtn.onclick = async () => {
      try {
        await invoke("connect_session");
      } catch (err) {
        if (state) state.session.last_error = String(err);
        render();
      }
    };
  }
  const refreshAppsBtn = document.getElementById("btn-refresh-apps");
  if (refreshAppsBtn) {
    refreshAppsBtn.onclick = async () => {
      if (!state) return;
      const dev = await invoke<{ running_apps: string[]; displays: DisplayView[]; microphones: MicView[] }>("list_devices");
      state.running_apps = dev.running_apps;
      state.displays = dev.displays;
      state.microphones = dev.microphones;
      render();
    };
  }
  const scopeSelect = document.getElementById("scope-select") as HTMLSelectElement | null;
  if (scopeSelect) {
    scopeSelect.onchange = () => {
      const val = scopeSelect.value.trim();
      if (val.startsWith("display:")) {
        const display_id = Math.max(1, Number(val.slice("display:".length)) || 1);
        updateSettings({ private_app: null, display_id }, true);
      } else if (val.startsWith("app:")) {
        const app = val.slice("app:".length).trim();
        updateSettings({ private_app: app || null }, true);
      } else {
        updateSettings({ private_app: val || null }, true);
      }
    };
  }
  document.querySelectorAll<HTMLButtonElement>(".btn-quick-routine").forEach((btn) => {
    btn.onclick = async () => {
      const name = btn.dataset.routine;
      if (!name) return;
      try {
        await invoke("run_routine", { name });
      } catch (err) {
        if (state) state.session.last_error = String(err);
        render();
      }
    };
  });
  const candInput = document.getElementById("cand-routine-name") as HTMLInputElement | null;
  if (candInput) candInput.oninput = () => (candidateRoutineName = candInput.value);
  const dismissCand = document.getElementById("btn-dismiss-cand");
  if (dismissCand) {
    dismissCand.onclick = () => {
      if (state) state.session.last_routine_candidate = null;
      candidateRoutineName = "";
      render();
    };
  }
  const saveCand = document.getElementById("btn-save-cand");
  if (saveCand) {
    saveCand.onclick = async () => {
      if (!state || !state.session.last_routine_candidate) return;
      const name = candidateRoutineName.trim() || String(state.session.last_routine_candidate.request || "routine").slice(0, 32);
      const next: SavedRoutine[] = [
        ...state.routines.filter((r) => r.name.toLowerCase() !== name.toLowerCase()),
        { name, enabled: true, plan: state.session.last_routine_candidate },
      ];
      state.routines = await invoke<SavedRoutine[]>("save_routines", { routines: next });
      state.session.last_routine_candidate = null;
      candidateRoutineName = "";
      render();
    };
  }
  document.querySelectorAll<HTMLButtonElement>("[data-mode]").forEach((btn) => {
    btn.onclick = () => {
      if (!state) return;
      const nextMode = btn.dataset.mode as AppSettings["mode"];
      if (nextMode === "drive" && !state.settings.drive_allowed) {
        driveModalOpen = true;
        render();
        return;
      }
      updateSettings({ mode: nextMode }, true);
    };
  });
  const cYes = document.getElementById("btn-confirm-yes");
  const cNo = document.getElementById("btn-confirm-no");
  if (cYes && state?.session.pending_confirm) {
    const id = state.session.pending_confirm.confirm_id;
    cYes.onclick = () => invoke("reply_confirm", { confirmId: id, approved: true });
  }
  if (cNo && state?.session.pending_confirm) {
    const id = state.session.pending_confirm.confirm_id;
    cNo.onclick = () => invoke("reply_confirm", { confirmId: id, approved: false });
  }

  // Arena tab
  document.querySelectorAll<HTMLInputElement>(".arena-cb").forEach((cb) => {
    cb.onchange = () => {
      if (cb.checked) raceSelected.add(cb.value);
      else raceSelected.delete(cb.value);
    };
  });
  const aCustom = document.getElementById("arena-custom") as HTMLInputElement | null;
  if (aCustom) aCustom.oninput = () => (raceCustom = aCustom.value);
  const aDecider = document.getElementById("arena-decider") as HTMLInputElement | null;
  if (aDecider) aDecider.oninput = () => (raceDecider = aDecider.value);
  const aTask = document.getElementById("arena-task") as HTMLInputElement | null;
  if (aTask) aTask.oninput = () => (raceTask = aTask.value);
  const runRaceBtn = document.getElementById("btn-run-race");
  if (runRaceBtn) {
    runRaceBtn.onclick = async () => {
      const extra = raceCustom
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const providers = Array.from(new Set([...raceSelected, ...extra]));
      raceRunning = true;
      raceError = null;
      render();
      try {
        raceReport = await invoke<RaceReport>("run_model_race", {
          providers,
          decider: raceDecider.trim() || "local",
          task: raceTask.trim(),
          timeoutS: 30.0,
        });
      } catch (err) {
        raceError = String(err);
      } finally {
        raceRunning = false;
        render();
      }
    };
  }

  // Settings tab
  const provPreset = document.getElementById("set-provider-preset") as HTMLSelectElement | null;
  const provInput = document.getElementById("set-provider") as HTMLInputElement | null;
  if (provPreset && provInput) {
    provPreset.onchange = () => {
      if (provPreset.value) provInput.value = provPreset.value;
    };
  }
  const decPreset = document.getElementById("set-decider-preset") as HTMLSelectElement | null;
  const decInput = document.getElementById("set-decider") as HTMLInputElement | null;
  if (decPreset && decInput) {
    decPreset.onchange = () => {
      if (decPreset.value) decInput.value = decPreset.value;
    };
  }
  const livePreset = document.getElementById("set-live-preset") as HTMLSelectElement | null;
  const liveInput = document.getElementById("set-live-provider") as HTMLInputElement | null;
  if (livePreset && liveInput) {
    livePreset.onchange = () => {
      if (livePreset.value) liveInput.value = livePreset.value;
    };
  }
  const sttPreset = document.getElementById("set-stt-preset") as HTMLSelectElement | null;
  const sttInput = document.getElementById("set-stt") as HTMLInputElement | null;
  if (sttPreset && sttInput) {
    sttPreset.onchange = () => {
      if (sttPreset.value) sttInput.value = sttPreset.value;
    };
  }
  const saveModelsBtn = document.getElementById("btn-save-models");
  if (saveModelsBtn) {
    saveModelsBtn.onclick = () => {
      const provider = (document.getElementById("set-provider") as HTMLInputElement).value.trim();
      const decider = (document.getElementById("set-decider") as HTMLInputElement).value.trim();
      const stt = (document.getElementById("set-stt") as HTMLInputElement).value.trim();
      const live_provider = (document.getElementById("set-live-provider") as HTMLInputElement).value.trim();
      const capture_max_width = Number((document.getElementById("set-capture-width") as HTMLSelectElement).value) || 1024;
      const media_resolution = (document.getElementById("set-media-res") as HTMLSelectElement)
        .value as AppSettings["media_resolution"];
      updateSettings({ provider, decider, stt, live_provider, capture_max_width, media_resolution }, true);
    };
  }
  document.querySelectorAll<HTMLButtonElement>(".btn-save-key").forEach((btn) => {
    btn.onclick = async () => {
      if (!state) return;
      const envName = btn.dataset.key!;
      const inp = document.querySelector<HTMLInputElement>(`.key-input[data-key="${envName}"]`);
      if (!inp || !inp.value.trim()) return;
      state.keys = await invoke("save_api_key", { envName, secret: inp.value.trim() });
      inp.value = "";
      render();
    };
  });
  document.querySelectorAll<HTMLButtonElement>(".btn-del-key").forEach((btn) => {
    btn.onclick = async () => {
      if (!state) return;
      const envName = btn.dataset.key!;
      state.keys = await invoke("delete_api_key", { envName });
      render();
    };
  });
  const chkSpeak = document.getElementById("chk-speak") as HTMLInputElement | null;
  if (chkSpeak) chkSpeak.onchange = () => updateSettings({ speak_replies: chkSpeak.checked }, true);
  const setVoice = document.getElementById("set-voice") as HTMLSelectElement | null;
  if (setVoice) setVoice.onchange = () => updateSettings({ tts_voice: setVoice.value }, true);
  const chkEcho = document.getElementById("chk-echo-guard") as HTMLInputElement | null;
  if (chkEcho) chkEcho.onchange = () => updateSettings({ echo_guard_enabled: chkEcho.checked }, true);
  const testVoiceBtn = document.getElementById("btn-test-voice");
  if (testVoiceBtn) testVoiceBtn.onclick = () => invoke("test_voice");
  const setMuteSc = document.getElementById("set-mute-shortcut") as HTMLSelectElement | null;
  if (setMuteSc) {
    setMuteSc.onchange = () =>
      updateSettings({ mute_shortcut: setMuteSc.value as AppSettings["mute_shortcut"] }, true);
  }
  const chkWake = document.getElementById("chk-wake-word") as HTMLInputElement | null;
  if (chkWake) chkWake.onchange = () => updateSettings({ wake_word_enabled: chkWake.checked }, true);
  const savePhrasesBtn = document.getElementById("btn-save-phrases");
  if (savePhrasesBtn) {
    savePhrasesBtn.onclick = () => {
      const wake_phrase = (document.getElementById("set-wake-phrase") as HTMLInputElement).value.trim() || "hey freefall";
      const pause_phrase = (document.getElementById("set-pause-phrase") as HTMLInputElement).value.trim() || "freefall pause";
      updateSettings({ wake_phrase, pause_phrase }, true);
    };
  }
  const chkHud = document.getElementById("chk-floating-hud") as HTMLInputElement | null;
  if (chkHud) chkHud.onchange = () => updateSettings({ floating_hud_enabled: chkHud.checked }, true);
  const setMic = document.getElementById("set-mic") as HTMLSelectElement | null;
  if (setMic) setMic.onchange = () => updateSettings({ microphone_id: setMic.value || null }, true);
  const refreshMicsBtn = document.getElementById("btn-refresh-mics");
  if (refreshMicsBtn) {
    refreshMicsBtn.onclick = async () => {
      if (!state) return;
      const dev = await invoke<{ running_apps: string[]; displays: DisplayView[]; microphones: MicView[] }>("list_devices");
      state.running_apps = dev.running_apps;
      state.displays = dev.displays;
      state.microphones = dev.microphones;
      render();
    };
  }
  const setPtt = document.getElementById("set-ptt") as HTMLSelectElement | null;
  if (setPtt) setPtt.onchange = () => updateSettings({ ptt_shortcut: setPtt.value as AppSettings["ptt_shortcut"] }, true);
  const setOpenSc = document.getElementById("set-open-shortcut") as HTMLSelectElement | null;
  if (setOpenSc) {
    setOpenSc.onchange = () =>
      updateSettings({ open_shortcut: setOpenSc.value as AppSettings["open_shortcut"] }, true);
  }
  const chkDrive = document.getElementById("chk-drive") as HTMLInputElement | null;
  if (chkDrive) {
    chkDrive.onchange = () => {
      if (chkDrive.checked) {
        chkDrive.checked = false;
        driveModalOpen = true;
        render();
      } else {
        const mode = state?.settings.mode === "drive" ? "dry-run" : state?.settings.mode || "dry-run";
        updateSettings({ drive_allowed: false, mode }, true);
      }
    };
  }
  const chkConfirm = document.getElementById("chk-confirm") as HTMLInputElement | null;
  if (chkConfirm) chkConfirm.onchange = () => updateSettings({ confirmations: chkConfirm.checked }, true);
  const chkNotes = document.getElementById("chk-notes") as HTMLInputElement | null;
  if (chkNotes) chkNotes.onchange = () => updateSettings({ app_notes_enabled: chkNotes.checked }, true);
  const chkMemory = document.getElementById("chk-memory") as HTMLInputElement | null;
  if (chkMemory) chkMemory.onchange = () => updateSettings({ memory_enabled: chkMemory.checked }, false);
  const chkOverlay = document.getElementById("chk-overlay") as HTMLInputElement | null;
  if (chkOverlay) chkOverlay.onchange = () => updateSettings({ overlay_enabled: chkOverlay.checked }, true);
  const chkDrawVisible = document.getElementById("chk-draw-visible") as HTMLInputElement | null;
  if (chkDrawVisible) chkDrawVisible.onchange = () => updateSettings({ draw_visible_to_model: chkDrawVisible.checked }, true);
  const chkAutostart = document.getElementById("chk-autostart") as HTMLInputElement | null;
  if (chkAutostart) {
    chkAutostart.onchange = async () => {
      if (!state) return;
      try {
        state.launch_at_login = await invoke<boolean>("set_launch_at_login", { enabled: chkAutostart.checked });
      } catch (err) {
        state.session.last_error = String(err);
      }
      render();
    };
  }
  const demoOverlayBtn = document.getElementById("btn-demo-overlay");
  if (demoOverlayBtn) demoOverlayBtn.onclick = () => invoke("demo_overlay");
  const replayOb = document.getElementById("btn-replay-onboarding");
  if (replayOb) {
    replayOb.onclick = () => {
      onboardingStep = 0;
      updateSettings({ onboarding_done: false }, false);
    };
  }
  const checkSttBtn = document.getElementById("btn-check-stt");
  if (checkSttBtn) {
    checkSttBtn.onclick = async () => {
      speechBusy = true;
      speechMsg = null;
      render();
      try {
        speechModels = await invoke<SpeechModelsStatus>("get_speech_models");
      } catch (err) {
        speechMsg = String(err);
      } finally {
        speechBusy = false;
        render();
      }
    };
  }
  document.querySelectorAll<HTMLButtonElement>(".btn-speech-act").forEach((btn) => {
    btn.onclick = async () => {
      const action = btn.dataset.act!;
      const model = btn.dataset.model!;
      speechBusy = true;
      speechMsg = `${action === "install" ? "Downloading" : "Removing"} ${model}...`;
      render();
      try {
        const res = await invoke<string>("manage_speech_model", { action, model });
        speechMsg = `${model}: ${res}`;
        speechModels = await invoke<SpeechModelsStatus>("get_speech_models");
      } catch (err) {
        speechMsg = String(err);
      } finally {
        speechBusy = false;
        render();
      }
    };
  });
  const memInput = document.getElementById("mem-input") as HTMLInputElement | null;
  if (memInput) memInput.oninput = () => (newMemoryFact = memInput.value);
  const addMemBtn = document.getElementById("btn-add-mem");
  if (addMemBtn) {
    addMemBtn.onclick = async () => {
      if (!state || !newMemoryFact.trim()) return;
      const next = [...state.memory, newMemoryFact.trim()];
      state.memory = await invoke<string[]>("save_memory", { facts: next });
      newMemoryFact = "";
      render();
    };
  }
  document.querySelectorAll<HTMLButtonElement>(".btn-del-mem").forEach((btn) => {
    btn.onclick = async () => {
      if (!state) return;
      const idx = Number(btn.dataset.idx);
      const next = [...state.memory];
      next.splice(idx, 1);
      state.memory = await invoke<string[]>("save_memory", { facts: next });
      render();
    };
  });
  const rtName = document.getElementById("rt-name") as HTMLInputElement | null;
  if (rtName) rtName.oninput = () => (newRoutineName = rtName.value);
  const rtReq = document.getElementById("rt-req") as HTMLInputElement | null;
  if (rtReq) rtReq.oninput = () => (newRoutineRequest = rtReq.value);
  const rtTarget = document.getElementById("rt-target") as HTMLInputElement | null;
  if (rtTarget) rtTarget.oninput = () => (newRoutineTarget = rtTarget.value);
  const addRoutineBtn = document.getElementById("btn-add-routine");
  if (addRoutineBtn) {
    addRoutineBtn.onclick = async () => {
      if (!state || !newRoutineName.trim() || !newRoutineRequest.trim()) return;
      const name = newRoutineName.trim();
      const plan = {
        request: newRoutineRequest.trim(),
        target: newRoutineTarget.trim() || "Screen",
        steps: [{ action: "plan" }],
      };
      const next: SavedRoutine[] = [
        ...state.routines.filter((r) => r.name.toLowerCase() !== name.toLowerCase()),
        { name, enabled: true, plan },
      ];
      state.routines = await invoke<SavedRoutine[]>("save_routines", { routines: next });
      newRoutineName = "";
      newRoutineRequest = "";
      newRoutineTarget = "";
      render();
    };
  }
  document.querySelectorAll<HTMLInputElement>(".chk-toggle-routine").forEach((chk) => {
    chk.onchange = async () => {
      if (!state) return;
      const idx = Number(chk.dataset.idx);
      const next = state.routines.map((r, i) => (i === idx ? { ...r, enabled: chk.checked } : r));
      state.routines = await invoke<SavedRoutine[]>("save_routines", { routines: next });
      render();
    };
  });
  document.querySelectorAll<HTMLButtonElement>(".btn-run-routine").forEach((btn) => {
    btn.onclick = async () => {
      const name = btn.dataset.name;
      if (!name) return;
      tab = "agent";
      render();
      try {
        await invoke("run_routine", { name });
      } catch (err) {
        if (state) state.session.last_error = String(err);
        render();
      }
    };
  });
  document.querySelectorAll<HTMLButtonElement>(".btn-del-routine").forEach((btn) => {
    btn.onclick = async () => {
      if (!state) return;
      const idx = Number(btn.dataset.idx);
      const next = [...state.routines];
      next.splice(idx, 1);
      state.routines = await invoke<SavedRoutine[]>("save_routines", { routines: next });
      render();
    };
  });
  const nApp = document.getElementById("note-app") as HTMLInputElement | null;
  if (nApp) nApp.oninput = () => (newNoteApp = nApp.value);
  const nText = document.getElementById("note-text") as HTMLInputElement | null;
  if (nText) nText.oninput = () => (newNoteText = nText.value);
  const addNoteBtn = document.getElementById("btn-add-note");
  if (addNoteBtn) {
    addNoteBtn.onclick = async () => {
      if (!state || !newNoteApp.trim() || !newNoteText.trim()) return;
      const app = newNoteApp.trim();
      const next = { ...state.app_notes, [app]: [...(state.app_notes[app] || []), newNoteText.trim()] };
      state.app_notes = await invoke("save_app_notes", { notes: next });
      newNoteText = "";
      render();
    };
  }
  document.querySelectorAll<HTMLButtonElement>(".btn-del-note").forEach((btn) => {
    btn.onclick = async () => {
      if (!state) return;
      const app = btn.dataset.app!;
      const idx = Number(btn.dataset.idx);
      const list = [...(state.app_notes[app] || [])];
      list.splice(idx, 1);
      const next = { ...state.app_notes };
      if (list.length) next[app] = list;
      else delete next[app];
      state.app_notes = await invoke("save_app_notes", { notes: next });
      render();
    };
  });

  // Logs tab
  const refreshLogs = document.getElementById("btn-refresh-logs");
  if (refreshLogs) {
    refreshLogs.onclick = async () => {
      if (!state) return;
      state.brain_logs = await invoke<string[]>("get_brain_logs");
      render();
    };
  }

  // Modals
  const dCancel = document.getElementById("btn-drive-cancel");
  if (dCancel) {
    dCancel.onclick = () => {
      driveModalOpen = false;
      render();
    };
  }
  const dApprove = document.getElementById("btn-drive-approve");
  if (dApprove) {
    dApprove.onclick = () => {
      driveModalOpen = false;
      updateSettings({ drive_allowed: true, mode: "drive" }, true);
    };
  }
  const obNext = document.getElementById("ob-next");
  if (obNext) {
    obNext.onclick = () => {
      onboardingStep = 1;
      render();
    };
  }
  const obBack = document.getElementById("ob-back");
  if (obBack) {
    obBack.onclick = () => {
      onboardingStep = 0;
      render();
    };
  }
  const obFinish = document.getElementById("ob-finish");
  if (obFinish) {
    obFinish.onclick = () => {
      const provider = (document.getElementById("ob-provider") as HTMLSelectElement).value;
      const decider = (document.getElementById("ob-decider") as HTMLSelectElement).value;
      updateSettings(
        {
          provider,
          decider,
          disclosure_accepted: true,
          onboarding_done: true,
          mode: "dry-run",
        },
        true,
      );
    };
  }
}

function onlyMicLevelChanged(a: SessionSnapshot, b: SessionSnapshot): boolean {
  return (
    a.connected === b.connected &&
    a.status_label === b.status_label &&
    a.mode === b.mode &&
    a.provider === b.provider &&
    a.decider === b.decider &&
    a.private_app === b.private_app &&
    a.live_on === b.live_on &&
    a.live_muted === b.live_muted &&
    a.ptt_active === b.ptt_active &&
    a.voice_local === b.voice_local &&
    a.draw_count === b.draw_count &&
    a.last_error === b.last_error &&
    a.feed.length === b.feed.length &&
    a.pending_confirm?.confirm_id === b.pending_confirm?.confirm_id &&
    Boolean(a.last_routine_candidate) === Boolean(b.last_routine_candidate) &&
    (a.feed.length === 0 || a.feed[a.feed.length - 1].text === b.feed[b.feed.length - 1].text)
  );
}

function patchTopbarAndMic(settings: AppSettings, session: SessionSnapshot) {
  const sub = document.getElementById("topbar-sub");
  if (sub) sub.textContent = `${session.status_label} · ${session.mode}`;
  const dot = document.getElementById("topbar-dot");
  if (dot) dot.className = `dot ${dotClass(session)}`;
  const pill = document.getElementById("topbar-pill-text");
  if (pill) pill.textContent = privacyPill(settings, session);
  const micBar = document.querySelector<HTMLElement>(".mic-bar-fill");
  if (micBar) micBar.style.width = `${Math.round(session.mic_level * 100)}%`;
}

async function boot() {
  await listen<SessionSnapshot>("freefall:state", (ev) => {
    if (!state) return;
    const prev = state.session;
    state.session = ev.payload;
    // Fast-path: never rebuild DOM while scrolling Settings/Arena/Logs or when only mic_level changed.
    if (tab !== "agent" || onlyMicLevelChanged(prev, ev.payload)) {
      patchTopbarAndMic(state.settings, ev.payload);
      return;
    }
    render();
  });
  await refreshBootstrap();
}

boot();
