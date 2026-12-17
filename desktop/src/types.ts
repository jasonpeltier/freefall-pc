export interface AppSettings {
  onboarding_done: boolean;
  disclosure_accepted: boolean;
  provider: string;
  decider: string;
  stt: string;
  live_provider: string;
  mode: "dry-run" | "background" | "drive" | "guide";
  drive_allowed: boolean;
  confirmations: boolean;
  speak_replies: boolean;
  tts_voice: string;
  echo_guard_enabled: boolean;
  ptt_shortcut: "ctrl+space" | "ctrl+shift+space";
  open_shortcut: "ctrl+shift+f" | "ctrl+alt+f" | "alt+space" | "off";
  mute_shortcut: "ctrl+shift+m" | "ctrl+alt+m" | "off";
  wake_word_enabled: boolean;
  wake_phrase: string;
  pause_phrase: string;
  floating_hud_enabled: boolean;
  always_on_top: boolean;
  display_id: number;
  microphone_id: string | null;
  private_app: string | null;
  app_notes_enabled: boolean;
  memory_enabled: boolean;
  overlay_enabled: boolean;
  draw_visible_to_model: boolean;
  capture_max_width: number;
  media_resolution: "" | "low" | "medium" | "high";
  auto_start_brain: boolean;
  brain_port: number;
}

export interface DisplayView {
  id: number;
  width: number;
  height: number;
  is_primary: boolean;
}

export interface MicView {
  id: string;
  name: string;
  is_default: boolean;
}

export interface SavedRoutine {
  name: string;
  enabled: boolean;
  plan: Record<string, unknown>;
}

export interface SpeechModelEntry {
  spec: string;
  status: string;
}

export interface SpeechModelsStatus {
  runtime_state: string;
  detail: string | null;
  models: SpeechModelEntry[];
}

export interface PendingConfirmView {
  confirm_id: string;
  summary: string;
  countdown_s: number;
}

export interface FeedItem {
  kind: string;
  text: string;
  ok: boolean | null;
}

export interface SessionSnapshot {
  connected: boolean;
  status_label: string;
  mode: string;
  provider: string;
  decider: string;
  private_app: string | null;
  live_on: boolean;
  live_muted: boolean;
  ptt_active: boolean;
  mic_level: number;
  voice_local: boolean;
  draw_count: number;
  pending_confirm: PendingConfirmView | null;
  last_routine_candidate: Record<string, unknown> | null;
  feed: FeedItem[];
  last_error: string | null;
}

export interface BootstrapPayload {
  settings: AppSettings;
  keys: Record<string, "vault" | "env" | "missing">;
  managed_keys: [string, string][];
  app_notes: Record<string, string[]>;
  memory: string[];
  routines: SavedRoutine[];
  running_apps: string[];
  displays: DisplayView[];
  microphones: MicView[];
  launch_at_login: boolean;
  session: SessionSnapshot;
  brain_logs: string[];
}

export interface RaceEntry {
  provider: string;
  ok: boolean;
  headers_ms: number | null;
  first_cmd_ms: number | null;
  stream_ms: number | null;
  total_ms: number;
  commands: string[];
  verdicts: { cmd: string; action: string; reason: string }[];
  rejected: string[];
  input_tokens: number | null;
  output_tokens: number | null;
  cached_tokens: number | null;
  error: string | null;
}

export interface RaceReport {
  task: string;
  platform: string;
  frame_size: [number, number];
  winner: string | null;
  warm?: boolean;
  entries: RaceEntry[];
}
