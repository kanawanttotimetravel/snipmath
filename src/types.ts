export interface InAppShortcuts {
  palette: string;
  new_note: string;
  pin: string;
  prev_note: string;
  next_note: string;
  copy_and_hide: string;
}

export interface AppSettings {
  default_mode: "markdown" | "formula" | "table";
  default_copy_format: CopyFormat;
  model_id: string;
  use_custom_endpoint: boolean;
  custom_endpoint_url: string;
  custom_model_name: string;
  custom_api_key: string;
  strip_math_delimiters: boolean;
  auto_copy: boolean;
  focus_on_snip: boolean;
  always_on_top: boolean;
  close_to_tray: boolean;
  show_hud_toast: boolean;
  play_sound: boolean;
  onboarding_completed: boolean;
  window_opacity: number;
  gpu_layers: number;
  idle_unload_secs: number;
  max_image_side: number;
  port: number;
  shortcut: string;
  shortcut_formula: string;
  shortcut_toggle_window: string;
  in_app_shortcuts: InAppShortcuts;
  theme: "system" | "light" | "dark";
}

export type CopyFormat = "bare" | "inline" | "block" | "align" | "markdown" | "typst";

export interface HardwareProfile {
  os: string;
  arch: string;
  ram_gb: number;
  gpu_name: string;
  gpu_vendor: string;
  recommended_backend: string;
  recommended_model_id: string;
  recommendation_tip: string;
}

export interface ModelPreset {
  id: string;
  name: string;
  engine: "llama" | "onnx";
  tier_badge: string;
  size_label: string;
  description: string;
  repo: string;
  model_file: string;
  model_url: string;
  aux_file: string;
  aux_url: string;
  aux_fallback_url?: string | null;
  uses_raw_template: boolean;
  best_for: string;
}

export interface HistoryItem {
  id: string;
  created_at: string;
  mode: string;
  raw_text: string;
  latex: string;
  elapsed_ms: number;
  pinned: boolean;
  thumbnail_b64?: string | null;
}

export interface EngineStatus {
  running: boolean;
  installed: boolean;
  active_model_id: string;
  port: number;
  backend: string;
  idle_seconds_remaining?: number | null;
}

export interface RuntimeInstallInfo {
  installed: boolean;
  active_model_id: string;
  installed_models: string[];
  backend_label: string;
  server_path: string;
  model_path: string;
  mmproj_path: string;
  model_size_mb: number;
}

export interface InstallProgressEvent {
  step: string;
  progress: number;
  detail: string;
}

export interface SnipResultPayload {
  item: HistoryItem;
  image_b64: string;
  auto_copied: boolean;
}

export interface ScreenSnapshot {
  image_b64: string;
  width: number;
  height: number;
}

export interface RegionOverlayPayload {
  snapshot: ScreenSnapshot;
  mode?: string | null;
}

export interface PlatformInfo {
  os: string;
  display_server: string;
  is_wayland: boolean;
}

export interface SnipStatePayload {
  phase: "idle" | "capturing" | "processing";
  generation: number;
}
