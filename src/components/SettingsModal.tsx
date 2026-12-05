import { useState } from "react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Check, Copy, Download, RotateCcw, X } from "lucide-react";
import { COPY_FORMAT_OPTIONS } from "../lib/formats";
import { isMacOs } from "../lib/shortcuts";
import { ShortcutRecorder } from "./ShortcutRecorder";
import type {
  AppSettings,
  CopyFormat,
  EngineStatus,
  HardwareProfile,
  InAppShortcuts,
  InstallProgressEvent,
  ModelPreset,
  RuntimeInstallInfo,
} from "../types";

interface SettingsModalProps {
  settings: AppSettings;
  status: EngineStatus;
  runtimeInfo: RuntimeInstallInfo | null;
  hardware: HardwareProfile | null;
  presets: ModelPreset[];
  isWayland?: boolean;
  installing: boolean;
  installProgress: InstallProgressEvent | null;
  onClose: () => void;
  onSave: (next: AppSettings) => void;
  onInstall: (modelId?: string) => void;
  onCancelInstall: () => void;
  onStartEngine: () => void;
  onStopEngine: () => void;
  onRemoveRuntime: () => void;
}

const DEFAULT_IN_APP: InAppShortcuts = {
  palette: "Mod+K",
  new_note: "Mod+N",
  pin: "Mod+P",
  prev_note: "Mod+[",
  next_note: "Mod+]",
  copy_and_hide: "Mod+Enter",
};

const WAYLAND_COMMANDS = [
  { label: "Snip screen", command: "snipmath --snip" },
  { label: "Snip LaTeX only", command: "snipmath --snip-formula" },
  { label: "Toggle window", command: "snipmath --toggle" },
] as const;

export function SettingsModal({
  settings,
  status,
  runtimeInfo,
  hardware,
  presets,
  isWayland = false,
  installing,
  installProgress,
  onClose,
  onSave,
  onInstall,
  onCancelInstall,
  onStartEngine,
  onStopEngine,
  onRemoveRuntime,
}: SettingsModalProps) {
  const [copiedCmd, setCopiedCmd] = useState<string | null>(null);

  const handleCopyCommand = async (cmd: string) => {
    try {
      await writeText(cmd);
    } catch {
      await navigator.clipboard?.writeText(cmd);
    }
    setCopiedCmd(cmd);
    window.setTimeout(() => {
      setCopiedCmd((cur) => (cur === cmd ? null : cur));
    }, 1500);
  };

  const update = <K extends keyof AppSettings>(key: K, val: AppSettings[K]) => {
    onSave({ ...settings, [key]: val });
  };

  const updateInApp = <K extends keyof InAppShortcuts>(
    key: K,
    val: string
  ) => {
    onSave({
      ...settings,
      in_app_shortcuts: { ...settings.in_app_shortcuts, [key]: val },
    });
  };

  const resetAllShortcuts = () => {
    onSave({
      ...settings,
      shortcut: isMacOs()
        ? "CommandOrControl+Alt+Shift+E"
        : "CommandOrControl+Alt+M",
      shortcut_formula: "",
      shortcut_toggle_window: "",
      in_app_shortcuts: { ...DEFAULT_IN_APP },
    });
  };

  const activePreset =
    presets.find((p) => p.id === settings.model_id) ?? presets[0];
  const installedIds = runtimeInfo?.installed_models ?? [];
  const activeInstalled = installedIds.includes(settings.model_id);
  const canRecommend =
    hardware && settings.model_id !== hardware.recommended_model_id;
  const isLlamaModel = (activePreset?.engine ?? "llama") === "llama";

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-card" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h2>Settings</h2>
          <button className="wash-disc" onClick={onClose} aria-label="Close">
            <X size={14} />
          </button>
        </div>

        {hardware && (
          <div className="hw-tip-box">
            <div>
              <div className="hw-tip-title">
                {hardware.recommended_backend} · {hardware.ram_gb} GB ·{" "}
                {hardware.gpu_name}
              </div>
              <div className="hw-tip-sub">{hardware.recommendation_tip}</div>
            </div>
            {canRecommend && (
              <button
                className="wash-pill"
                style={{ flexShrink: 0 }}
                onClick={() => update("model_id", hardware.recommended_model_id)}
              >
                Use recommended
              </button>
            )}
          </div>
        )}

        <div className="settings-group">
          <div className="settings-group-title">Local OCR Model</div>
          <div className="settings-card-group">
            {presets.map((p) => {
              const isSelected = settings.model_id === p.id;
              const isInstalled = installedIds.includes(p.id);
              const isRecommended = hardware?.recommended_model_id === p.id;
              return (
                <div
                  key={p.id}
                  className={`settings-row model-tier-row ${isSelected ? "selected" : ""}`}
                  onClick={() => {
                    if (!installing && settings.model_id !== p.id) {
                      update("model_id", p.id);
                    }
                  }}
                >
                  <div style={{ minWidth: 0, flex: 1 }}>
                    <div className="model-tier-head">
                      <span className="settings-row-title">{p.name}</span>
                      <span className="tier-badge">{p.tier_badge}</span>
                      {isRecommended && (
                        <span className="tier-badge recommended">
                          Recommended
                        </span>
                      )}
                      <span className="tier-size">{p.size_label}</span>
                    </div>
                    <div className="settings-row-sub">{p.description}</div>
                  </div>

                  <div
                    style={{ display: "flex", alignItems: "center", gap: 6 }}
                    onClick={(e) => e.stopPropagation()}
                  >
                    {isInstalled ? (
                      <span className="tier-installed" title="Downloaded">
                        <Check size={12} color="var(--green)" />
                      </span>
                    ) : (
                      <button
                        className="wash-pill"
                        style={{ height: 24, padding: "0 9px", fontSize: 11 }}
                        disabled={installing}
                        onClick={() => onInstall(p.id)}
                      >
                        <Download size={11} />
                        <span>Download</span>
                      </button>
                    )}
                  </div>
                </div>
              );
            })}

            {installing && installProgress && (
              <div style={{ padding: "10px 12px", borderBottom: "1px solid var(--hairline)" }}>
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    fontSize: 11,
                    marginBottom: 6,
                    color: "var(--ink-2)",
                  }}
                >
                  <span>{installProgress.step}</span>
                  <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <span style={{ fontFamily: "var(--mono)" }}>
                      {installProgress.detail}
                    </span>
                    <button
                      className="mini-icon-btn"
                      onClick={onCancelInstall}
                      title="Cancel download"
                    >
                      <X size={11} />
                    </button>
                  </div>
                </div>
                <div className="progress-track">
                  <div
                    className="progress-fill"
                    style={{
                      width: `${Math.round(installProgress.progress * 100)}%`,
                    }}
                  />
                </div>
              </div>
            )}

            <div className="settings-row">
              <div>
                <div className="settings-row-title">
                  {activeInstalled
                    ? status.running
                      ? isLlamaModel
                        ? "Warm & ready"
                        : "ONNX ready"
                      : `Standby · ${runtimeInfo?.model_size_mb ?? 0} MB`
                    : "Not downloaded"}
                </div>
                <div className="settings-row-sub">{status.backend}</div>
              </div>

              <div style={{ display: "flex", gap: 6 }}>
                {isLlamaModel && activeInstalled && !status.running && (
                  <button className="wash-pill" onClick={onStartEngine}>
                    Start
                  </button>
                )}
                {isLlamaModel && activeInstalled && status.running && (
                  <button className="wash-pill" onClick={onStopEngine}>
                    Unload
                  </button>
                )}
                {installedIds.length > 0 && !installing && (
                  <button className="wash-pill" onClick={onRemoveRuntime}>
                    Remove all
                  </button>
                )}
              </div>
            </div>

            {isLlamaModel && (
              <>
                <div className="settings-row">
                  <div className="settings-row-title">GPU offload layers</div>
                  <select
                    className="select-input"
                    value={settings.gpu_layers}
                    onChange={(e) => update("gpu_layers", Number(e.target.value))}
                  >
                    <option value={99}>All GPU (99)</option>
                    <option value={20}>Balanced (20)</option>
                    <option value={0}>CPU only (0)</option>
                  </select>
                </div>

                <div className="settings-row">
                  <div className="settings-row-title">Idle unload</div>
                  <select
                    className="select-input"
                    value={settings.idle_unload_secs}
                    onChange={(e) =>
                      update("idle_unload_secs", Number(e.target.value))
                    }
                  >
                    <option value={60}>1 min</option>
                    <option value={180}>3 min</option>
                    <option value={600}>10 min</option>
                    <option value={0}>Never</option>
                  </select>
                </div>
              </>
            )}

            <div className="settings-row">
              <div>
                <div className="settings-row-title">Max image side</div>
                <div className="settings-row-sub">
                  Smaller side speeds up HiDPI snips.
                </div>
              </div>
              <select
                className="select-input"
                value={settings.max_image_side}
                onChange={(e) => update("max_image_side", Number(e.target.value))}
              >
                <option value={768}>768 px (Fastest)</option>
                <option value={960}>960 px (Balanced)</option>
                <option value={1280}>1280 px (Dense text)</option>
              </select>
            </div>
          </div>
        </div>

        <div className="settings-group">
          <div className="settings-group-header">
            <div className="settings-group-title" style={{ margin: 0 }}>
              Global Hotkeys & Shortcuts
            </div>
            <button
              className="mini-text-btn"
              onClick={resetAllShortcuts}
              title="Reset shortcuts to defaults"
            >
              <RotateCcw size={10} />
              <span>Reset</span>
            </button>
          </div>
          <div className="settings-card-group">
            {isWayland ? (
              <div className="wayland-hotkeys-note">
                <div className="settings-row-title">
                  Wayland global shortcuts
                </div>
                <div className="settings-row-sub">
                  Wayland compositors manage global hotkeys in your WM/DE
                  config. Bind these CLI commands directly:
                </div>
                <div className="wayland-cmd-list">
                  {WAYLAND_COMMANDS.map((item) => {
                    const isCopied = copiedCmd === item.command;
                    return (
                      <div key={item.command} className="wayland-cmd-row">
                        <span className="wayland-cmd-label">{item.label}</span>
                        <div className="wayland-cmd-actions">
                          <code className="wayland-cmd-code">
                            {item.command}
                          </code>
                          <button
                            type="button"
                            className="wash-pill wayland-copy-btn"
                            onClick={() => void handleCopyCommand(item.command)}
                            title={`Copy "${item.command}"`}
                          >
                            {isCopied ? (
                              <>
                                <Check size={11} color="var(--green)" />
                                <span>Copied</span>
                              </>
                            ) : (
                              <>
                                <Copy size={11} />
                                <span>Copy</span>
                              </>
                            )}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ) : (
              <>
                <div className="settings-row">
                  <div className="settings-row-title">Snip screen</div>
                  <ShortcutRecorder
                    value={settings.shortcut}
                    isGlobal
                    onChange={(v) => update("shortcut", v)}
                  />
                </div>
                <div className="settings-row">
                  <div className="settings-row-title">Snip LaTeX only</div>
                  <ShortcutRecorder
                    value={settings.shortcut_formula}
                    isGlobal
                    allowClear
                    onChange={(v) => update("shortcut_formula", v)}
                  />
                </div>
                <div className="settings-row">
                  <div className="settings-row-title">Toggle window</div>
                  <ShortcutRecorder
                    value={settings.shortcut_toggle_window}
                    isGlobal
                    allowClear
                    onChange={(v) => update("shortcut_toggle_window", v)}
                  />
                </div>
              </>
            )}
            <div className="settings-row">
              <div className="settings-row-title">Command palette</div>
              <ShortcutRecorder
                value={settings.in_app_shortcuts.palette}
                onChange={(v) => updateInApp("palette", v)}
              />
            </div>
            <div className="settings-row">
              <div className="settings-row-title">Copy & hide</div>
              <ShortcutRecorder
                value={settings.in_app_shortcuts.copy_and_hide}
                onChange={(v) => updateInApp("copy_and_hide", v)}
              />
            </div>
            <div className="settings-row">
              <div className="settings-row-title">New scratchpad</div>
              <ShortcutRecorder
                value={settings.in_app_shortcuts.new_note}
                onChange={(v) => updateInApp("new_note", v)}
              />
            </div>
            <div className="settings-row">
              <div className="settings-row-title">Float on top</div>
              <ShortcutRecorder
                value={settings.in_app_shortcuts.pin}
                onChange={(v) => updateInApp("pin", v)}
              />
            </div>
            <div className="settings-row">
              <div className="settings-row-title">Older / newer note</div>
              <div style={{ display: "flex", gap: 6 }}>
                <ShortcutRecorder
                  value={settings.in_app_shortcuts.prev_note}
                  onChange={(v) => updateInApp("prev_note", v)}
                />
                <ShortcutRecorder
                  value={settings.in_app_shortcuts.next_note}
                  onChange={(v) => updateInApp("next_note", v)}
                />
              </div>
            </div>
          </div>
        </div>

        <div className="settings-group">
          <div className="settings-group-title">Capture & Interactions</div>
          <div className="settings-card-group">
            <div className="settings-row">
              <div>
                <div className="settings-row-title">Floating HUD notification</div>
                <div className="settings-row-sub">
                  {isWayland
                    ? "Desktop notifications via freedesktop.org on Wayland."
                    : "Top-center pill feedback on macOS, Windows & Linux."}
                </div>
              </div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.show_hud_toast}
                  onChange={(e) => update("show_hud_toast", e.target.checked)}
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            <div className="settings-row">
              <div className="settings-row-title">Sound chime & copy tick</div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.play_sound}
                  onChange={(e) => update("play_sound", e.target.checked)}
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            <div className="settings-row">
              <div className="settings-row-title">Minimize to tray on close</div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.close_to_tray}
                  onChange={(e) => update("close_to_tray", e.target.checked)}
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            <div className="settings-row">
              <div className="settings-row-title">
                Window opacity ({Math.round(settings.window_opacity * 100)}%)
              </div>
              <input
                type="range"
                min={0.75}
                max={1}
                step={0.05}
                value={settings.window_opacity}
                onChange={(e) =>
                  update("window_opacity", Number(e.target.value))
                }
                style={{ width: 110, accentColor: "var(--ink-1)" }}
              />
            </div>

            <div className="settings-row">
              <div className="settings-row-title">Strip $ / $$</div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.strip_math_delimiters}
                  onChange={(e) =>
                    update("strip_math_delimiters", e.target.checked)
                  }
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            <div className="settings-row">
              <div className="settings-row-title">Auto-copy after snip</div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.auto_copy}
                  onChange={(e) => update("auto_copy", e.target.checked)}
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            <div className="settings-row">
              <div>
                <div className="settings-row-title">Show window after snip</div>
                <div className="settings-row-sub">
                  Turn off for silent background snip-to-copy.
                </div>
              </div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.focus_on_snip}
                  onChange={(e) => update("focus_on_snip", e.target.checked)}
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            <div className="settings-row">
              <div className="settings-row-title">Default OCR mode</div>
              <select
                className="select-input"
                value={settings.default_mode}
                onChange={(e) =>
                  update(
                    "default_mode",
                    e.target.value as AppSettings["default_mode"]
                  )
                }
              >
                <option value="markdown">Markdown + Math</option>
                <option value="formula">Formula only</option>
                <option value="table">Table</option>
              </select>
            </div>

            <div className="settings-row">
              <div className="settings-row-title">Copy format</div>
              <select
                className="select-input"
                value={settings.default_copy_format}
                onChange={(e) =>
                  update("default_copy_format", e.target.value as CopyFormat)
                }
              >
                {COPY_FORMAT_OPTIONS.map((opt) => (
                  <option key={opt.id} value={opt.id}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
          </div>
        </div>

        <div className="settings-group">
          <div className="settings-group-title">
            Custom Endpoint (Ollama / OpenAI API)
          </div>
          <div className="settings-card-group">
            <div className="settings-row">
              <div>
                <div className="settings-row-title">Use external endpoint</div>
                <div className="settings-row-sub">
                  Skip local engine and query Ollama or remote vision API.
                </div>
              </div>
              <label className="apple-switch">
                <input
                  type="checkbox"
                  checked={settings.use_custom_endpoint}
                  onChange={(e) =>
                    update("use_custom_endpoint", e.target.checked)
                  }
                />
                <span className="apple-switch-track" />
              </label>
            </div>

            {settings.use_custom_endpoint && (
              <>
                <div className="settings-row">
                  <div className="settings-row-title">Endpoint URL</div>
                  <input
                    className="text-input"
                    style={{ width: 220, fontFamily: "var(--mono)", fontSize: 11 }}
                    value={settings.custom_endpoint_url}
                    onChange={(e) =>
                      update("custom_endpoint_url", e.target.value)
                    }
                  />
                </div>
                <div className="settings-row">
                  <div className="settings-row-title">Model name</div>
                  <input
                    className="text-input"
                    style={{ width: 160, fontFamily: "var(--mono)", fontSize: 11 }}
                    value={settings.custom_model_name}
                    onChange={(e) =>
                      update("custom_model_name", e.target.value)
                    }
                  />
                </div>
                <div className="settings-row">
                  <div className="settings-row-title">API key</div>
                  <input
                    type="password"
                    className="text-input"
                    placeholder="Optional"
                    style={{ width: 160, fontFamily: "var(--mono)", fontSize: 11 }}
                    value={settings.custom_api_key}
                    onChange={(e) => update("custom_api_key", e.target.value)}
                  />
                </div>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
