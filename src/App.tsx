import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { AlertCircle, Check } from "lucide-react";
import { CommandPalette } from "./components/CommandPalette";
import { HeaderBar } from "./components/HeaderBar";
import { MathWorkspace } from "./components/MathWorkspace";
import { OnboardingView } from "./components/OnboardingView";
import { RegionCropper } from "./components/RegionCropper";
import { SettingsModal } from "./components/SettingsModal";
import { formatOutput } from "./lib/formats";
import { isMacOs, matchesShortcut } from "./lib/shortcuts";
import { playCopyTick, playOcrSuccessChime } from "./lib/sound";
import type {
  AppSettings,
  CopyFormat,
  EngineStatus,
  HardwareProfile,
  HistoryItem,
  InstallProgressEvent,
  ModelPreset,
  PlatformInfo,
  RegionOverlayPayload,
  RuntimeInstallInfo,
  SnipResultPayload,
  SnipStatePayload,
} from "./types";

const DEFAULT_SETTINGS: AppSettings = {
  default_mode: "markdown",
  default_copy_format: "bare",
  model_id: "glm-ocr-q8",
  use_custom_endpoint: false,
  custom_endpoint_url: "http://127.0.0.1:11434/v1/chat/completions",
  custom_model_name: "glm-ocr",
  custom_api_key: "",
  strip_math_delimiters: true,
  auto_copy: true,
  focus_on_snip: true,
  always_on_top: true,
  close_to_tray: true,
  show_hud_toast: true,
  play_sound: true,
  onboarding_completed: false,
  window_opacity: 1.0,
  gpu_layers: 99,
  idle_unload_secs: 180,
  max_image_side: 960,
  port: 47835,
  shortcut: isMacOs() ? "CommandOrControl+Alt+Shift+E" : "CommandOrControl+Alt+M",
  shortcut_formula: "",
  shortcut_toggle_window: "",
  in_app_shortcuts: {
    palette: "Mod+K",
    new_note: "Mod+N",
    pin: "Mod+P",
    prev_note: "Mod+[",
    next_note: "Mod+]",
    copy_and_hide: "Mod+Enter",
  },
  theme: "dark",
};

export function App() {
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [mode, setMode] = useState<"markdown" | "formula" | "table">("markdown");
  const [history, setHistory] = useState<HistoryItem[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [latex, setLatex] = useState("");
  const [imageB64, setImageB64] = useState<string | null>(null);
  const [elapsedMs, setElapsedMs] = useState<number | null>(null);
  const [ocrBusy, setOcrBusy] = useState(false);
  const [capturing, setCapturing] = useState(false);

  const [status, setStatus] = useState<EngineStatus>({
    running: false,
    installed: false,
    active_model_id: "glm-ocr-q8",
    port: 47835,
    backend: "Local",
  });
  const [runtimeInfo, setRuntimeInfo] = useState<RuntimeInstallInfo | null>(null);
  const [hardware, setHardware] = useState<HardwareProfile | null>(null);
  const [platformInfo, setPlatformInfo] = useState<PlatformInfo | null>(null);
  const [presets, setPresets] = useState<ModelPreset[]>([]);
  const [installing, setInstalling] = useState(false);
  const [installProgress, setInstallProgress] =
    useState<InstallProgressEvent | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [cropperPayload, setCropperPayload] =
    useState<RegionOverlayPayload | null>(null);
  const [justScanned, setJustScanned] = useState(false);
  const [hud, setHud] = useState<{ text: string; isError?: boolean } | null>(null);
  const scanTimer = useRef<number | null>(null);
  const hudTimer = useRef<number | null>(null);
  const editSaveTimer = useRef<number | null>(null);
  const settingsRef = useRef<AppSettings>(DEFAULT_SETTINGS);
  const isWaylandRef = useRef<boolean>(false);
  const snipRequestSeqRef = useRef<number>(0);
  const backendGenRef = useRef<number>(0);
  const backendPhaseRef = useRef<"idle" | "capturing" | "processing">("idle");

  useEffect(() => {
    settingsRef.current = settings;
  }, [settings]);

  useEffect(() => {
    isWaylandRef.current = platformInfo?.is_wayland ?? false;
  }, [platformInfo]);

  const showHud = useCallback((text: string, isError = false) => {
    setHud({ text, isError });
    if (hudTimer.current) window.clearTimeout(hudTimer.current);
    hudTimer.current = window.setTimeout(() => setHud(null), 1600);
  }, []);

  const refreshState = useCallback(async () => {
    const [
      loadedSettings,
      loadedHistory,
      engStatus,
      rtInfo,
      hw,
      modelList,
      platInfo,
    ] = await Promise.all([
      invoke<AppSettings>("get_settings"),
      invoke<HistoryItem[]>("get_history"),
      invoke<EngineStatus>("get_engine_status"),
      invoke<RuntimeInstallInfo>("get_runtime_info"),
      invoke<HardwareProfile>("get_hardware_profile"),
      invoke<ModelPreset[]>("get_model_presets"),
      invoke<PlatformInfo>("get_platform_info"),
    ]);
    setSettings(loadedSettings);
    setMode(loadedSettings.default_mode);
    setHistory(loadedHistory);
    setStatus(engStatus);
    setRuntimeInfo(rtInfo);
    setHardware(hw);
    setPresets(modelList);
    setPlatformInfo(platInfo);
  }, []);

  useEffect(() => {
    void refreshState();
  }, [refreshState]);

  useEffect(() => {
    const apply = (dark: boolean) => {
      document.documentElement.setAttribute(
        "data-theme",
        dark ? "dark" : "light"
      );
    };

    if (settings.theme === "dark") {
      apply(true);
      return;
    }
    if (settings.theme === "light") {
      apply(false);
      return;
    }

    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    apply(mq.matches);
    const handler = (e: MediaQueryListEvent) => apply(e.matches);
    mq.addEventListener("change", handler);
    return () => mq.removeEventListener("change", handler);
  }, [settings.theme]);

  useEffect(() => {
    const unlistenFns: (() => void)[] = [];

    void listen<SnipResultPayload>("snip-complete", (ev) => {
      const { item, image_b64, auto_copied } = ev.payload;
      setLatex(item.latex);
      setImageB64(image_b64);
      setElapsedMs(item.elapsed_ms);
      setSelectedId(item.id);
      setHistory((prev) => [item, ...prev.filter((p) => p.id !== item.id)]);
      setJustScanned(true);
      if (scanTimer.current) window.clearTimeout(scanTimer.current);
      scanTimer.current = window.setTimeout(() => setJustScanned(false), 600);
      if (auto_copied) {
        showHud(`Copied · ${item.elapsed_ms}ms`);
      }
      // If floating HUD toast is disabled (or on Wayland where desktop notifications replace HUD),
      // play the chime directly from the main window.
      const cur = settingsRef.current;
      if ((!cur.show_hud_toast || isWaylandRef.current) && cur.play_sound) {
        playOcrSuccessChime();
      }
      void invoke<EngineStatus>("get_engine_status").then(setStatus);
    }).then((fn) => unlistenFns.push(fn));

    void listen<string>("snip-error", (ev) => {
      showHud(ev.payload, true);
    }).then((fn) => unlistenFns.push(fn));

    void listen<SnipStatePayload>("snip-state-changed", (ev) => {
      const { phase, generation } = ev.payload;
      if (generation < backendGenRef.current) {
        return;
      }
      backendGenRef.current = generation;
      backendPhaseRef.current = phase;
      if (phase === "capturing") {
        setCapturing(true);
        setOcrBusy(false);
      } else if (phase === "processing") {
        setCapturing(false);
        setOcrBusy(true);
      } else {
        setCapturing(false);
        setOcrBusy(false);
      }
    }).then((fn) => unlistenFns.push(fn));

    void listen<InstallProgressEvent>("install-progress", (ev) => {
      setInstallProgress(ev.payload);
    }).then((fn) => unlistenFns.push(fn));

    void listen("engine-status-changed", () => {
      void invoke<EngineStatus>("get_engine_status").then(setStatus);
    }).then((fn) => unlistenFns.push(fn));

    void listen<RegionOverlayPayload>("open-region-cropper", (ev) => {
      setCropperPayload(ev.payload);
    }).then((fn) => unlistenFns.push(fn));

    return () => {
      unlistenFns.forEach((fn) => fn());
    };
  }, [showHud]);

  const handleOcrDataUrl = useCallback(
    async (dataUrl: string) => {
      setOcrBusy(true);
      try {
        await invoke<SnipResultPayload>("ocr_image_base64", {
          imageB64: dataUrl,
          mode,
        });
      } catch (err) {
        showHud(String(err), true);
      } finally {
        setOcrBusy(false);
      }
    },
    [mode, showHud]
  );

  const handleRescan = useCallback(() => {
    if (!imageB64 || ocrBusy) return;
    const dataUrl = imageB64.startsWith("data:")
      ? imageB64
      : `data:image/png;base64,${imageB64}`;
    void handleOcrDataUrl(dataUrl);
  }, [ocrBusy, handleOcrDataUrl, imageB64]);

  const handleSelectHistory = useCallback((item: HistoryItem) => {
    setSelectedId(item.id);
    setLatex(item.latex);
    setElapsedMs(item.elapsed_ms);
    setImageB64(item.thumbnail_b64 ?? null);
  }, []);

  const handleNewNote = useCallback(() => {
    setSelectedId(null);
    setLatex("");
    setImageB64(null);
    setElapsedMs(null);
  }, []);

  const currentIndex = selectedId
    ? history.findIndex((h) => h.id === selectedId)
    : -1;

  const handleStepNote = useCallback(
    (delta: -1 | 1) => {
      if (history.length === 0) return;
      const nextIdx =
        currentIndex === -1
          ? 0
          : Math.max(0, Math.min(history.length - 1, currentIndex + delta));
      handleSelectHistory(history[nextIdx]);
    },
    [currentIndex, handleSelectHistory, history]
  );

  const handleCopyFormat = useCallback(
    async (_fmt: CopyFormat, formattedText: string) => {
      try {
        await writeText(formattedText);
        if (settingsRef.current.play_sound) playCopyTick();
        showHud("Copied");
      } catch (err) {
        showHud(String(err), true);
      }
    },
    [showHud]
  );

  const handleCopySvg = useCallback(
    async (svgString: string) => {
      try {
        await writeText(svgString);
        if (settingsRef.current.play_sound) playCopyTick();
        showHud("SVG copied");
      } catch (err) {
        showHud(String(err), true);
      }
    },
    [showHud]
  );

  const handleToggleAlwaysOnTop = useCallback(async () => {
    const next = !settings.always_on_top;
    setSettings((s) => ({ ...s, always_on_top: next }));
    try {
      const updated = await invoke<AppSettings>("set_always_on_top", {
        onTop: next,
      });
      setSettings(updated);
      showHud(next ? "Floating on top" : "Unpinned");
    } catch (err) {
      showHud(String(err), true);
    }
  }, [settings.always_on_top, showHud]);

  // Customizable Antinote-like keyboard ergonomics + Clipboard paste
  useEffect(() => {
    const onPaste = (e: ClipboardEvent) => {
      const items = e.clipboardData?.items;
      if (!items) return;
      for (const item of items) {
        if (item.type.startsWith("image/")) {
          const blob = item.getAsFile();
          if (!blob) continue;
          const reader = new FileReader();
          reader.onload = () => {
            if (typeof reader.result === "string") {
              void handleOcrDataUrl(reader.result);
            }
          };
          reader.readAsDataURL(blob);
          e.preventDefault();
          break;
        }
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      // Let ShortcutRecorder handle keys when settings modal is open
      if (settingsOpen) {
        if (e.key === "Escape") {
          setSettingsOpen(false);
        }
        return;
      }

      const sc = settings.in_app_shortcuts;
      if (matchesShortcut(e, sc.palette)) {
        e.preventDefault();
        setPaletteOpen((p) => !p);
        return;
      }
      if (matchesShortcut(e, sc.new_note)) {
        e.preventDefault();
        handleNewNote();
        return;
      }
      if (matchesShortcut(e, sc.pin)) {
        e.preventDefault();
        void handleToggleAlwaysOnTop();
        return;
      }
      if (matchesShortcut(e, sc.prev_note)) {
        e.preventDefault();
        handleStepNote(1);
        return;
      }
      if (matchesShortcut(e, sc.next_note)) {
        e.preventDefault();
        handleStepNote(-1);
        return;
      }
      if (matchesShortcut(e, sc.copy_and_hide) && latex.trim()) {
        e.preventDefault();
        const fmt = settings.default_copy_format;
        void handleCopyFormat(fmt, formatOutput(latex, fmt)).then(() =>
          invoke("hide_window")
        );
        return;
      }

      const mod = e.metaKey || e.ctrlKey;
      if (mod && ["1", "2", "3", "4"].includes(e.key) && latex.trim()) {
        e.preventDefault();
        const map: Record<string, CopyFormat> = {
          "1": "bare",
          "2": "inline",
          "3": "block",
          "4": "typst",
        };
        const fmt = map[e.key];
        void handleCopyFormat(fmt, formatOutput(latex, fmt));
        return;
      }

      if (e.key === "Escape") {
        if (paletteOpen) {
          setPaletteOpen(false);
        } else if (!cropperPayload) {
          void invoke("hide_window");
        }
      }
    };

    window.addEventListener("paste", onPaste);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("paste", onPaste);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [
    cropperPayload,
    handleCopyFormat,
    handleNewNote,
    handleOcrDataUrl,
    handleStepNote,
    handleToggleAlwaysOnTop,
    latex,
    paletteOpen,
    settings.default_copy_format,
    settings.in_app_shortcuts,
    settingsOpen,
  ]);

  const handleSnip = async () => {
    if (ocrBusy) return;
    const reqSeq = ++snipRequestSeqRef.current;
    setCapturing(true);
    try {
      await invoke<SnipResultPayload | null>("trigger_snip", { mode });
    } catch (err) {
      if (snipRequestSeqRef.current === reqSeq) {
        showHud(String(err), true);
      }
    } finally {
      if (
        snipRequestSeqRef.current === reqSeq &&
        backendPhaseRef.current === "idle"
      ) {
        setCapturing(false);
        setOcrBusy(false);
      }
    }
  };

  const handleSaveSettings = async (next: AppSettings) => {
    setSettings(next);
    try {
      const saved = await invoke<AppSettings>("update_settings", {
        settings: next,
      });
      setSettings(saved);
      const [rtInfo, engStatus] = await Promise.all([
        invoke<RuntimeInstallInfo>("get_runtime_info"),
        invoke<EngineStatus>("get_engine_status"),
      ]);
      setRuntimeInfo(rtInfo);
      setStatus(engStatus);
    } catch (err) {
      showHud(String(err), true);
    }
  };

  const handleInstallRuntime = async (modelId?: string) => {
    const targetModel = modelId ?? settings.model_id;
    setInstalling(true);
    setInstallProgress({
      step: "Downloading",
      progress: 0.02,
      detail: "Starting",
    });
    try {
      const info = await invoke<RuntimeInstallInfo>("install_glm_runtime", {
        modelId: targetModel,
      });
      setRuntimeInfo(info);
      setStatus(await invoke<EngineStatus>("get_engine_status"));
      if (!settings.onboarding_completed || settings.model_id !== targetModel) {
        const updated = await invoke<AppSettings>("update_settings", {
          settings: {
            ...settings,
            model_id: targetModel,
            onboarding_completed: true,
          },
        });
        setSettings(updated);
      }
      showHud("Model ready");
    } catch (err) {
      showHud(String(err), true);
    } finally {
      setInstalling(false);
    }
  };

  const handleLatexEdit = (nextLatex: string) => {
    setLatex(nextLatex);
    if (!selectedId) return;
    setHistory((prev) =>
      prev.map((h) => (h.id === selectedId ? { ...h, latex: nextLatex } : h))
    );
    if (editSaveTimer.current) window.clearTimeout(editSaveTimer.current);
    const idToSave = selectedId;
    editSaveTimer.current = window.setTimeout(() => {
      void invoke("update_history_latex", { id: idToSave, latex: nextLatex });
    }, 350);
  };

  const handleToggleTheme = () => {
    const order: AppSettings["theme"][] = ["dark", "light", "system"];
    const nextTheme = order[(order.indexOf(settings.theme) + 1) % order.length];
    void handleSaveSettings({ ...settings, theme: nextTheme });
  };

  const activePreset =
    presets.find((p) => p.id === settings.model_id) ?? presets[0];
  const hudVisible = ocrBusy || capturing || Boolean(hud);

  return (
    <div className="app-shell" style={{ opacity: settings.window_opacity }}>
      <div className={`hud-strip ${hudVisible ? "visible" : ""}`}>
        {ocrBusy ? (
          <span>Scanning…</span>
        ) : capturing ? (
          <span>Select region…</span>
        ) : hud?.isError ? (
          <>
            <AlertCircle size={12} color="var(--red)" />
            <span>{hud.text}</span>
          </>
        ) : hud ? (
          <>
            <Check size={12} color="var(--green)" />
            <span>{hud.text}</span>
          </>
        ) : null}
      </div>

      <HeaderBar
        mode={mode}
        activeModelName={activePreset?.name}
        status={
          settings.use_custom_endpoint
            ? { ...status, installed: true, running: true }
            : status
        }
        busy={ocrBusy}
        shortcut={settings.shortcut}
        theme={settings.theme}
        alwaysOnTop={settings.always_on_top}
        onModeChange={setMode}
        onToggleAlwaysOnTop={() => void handleToggleAlwaysOnTop()}
        onOpenPalette={() => setPaletteOpen(true)}
        onSnip={() => void handleSnip()}
        onToggleTheme={handleToggleTheme}
        onOpenSettings={() => setSettingsOpen(true)}
      />

      {runtimeInfo &&
      !runtimeInfo.installed &&
      !settings.onboarding_completed &&
      !settings.use_custom_endpoint ? (
        <OnboardingView
          settings={settings}
          hardware={hardware}
          presets={presets}
          installing={installing}
          installProgress={installProgress}
          onUpdateSettings={(next) => void handleSaveSettings(next)}
          onInstall={(id) => void handleInstallRuntime(id)}
          onCancelInstall={() => void invoke("cancel_install")}
          onUseExternalApi={() => {
            void handleSaveSettings({
              ...settings,
              onboarding_completed: true,
              use_custom_endpoint: true,
            });
            setSettingsOpen(true);
          }}
        />
      ) : (
        <MathWorkspace
          mode={mode}
          shortcut={settings.shortcut}
          activePreset={activePreset}
          latex={latex}
          imageB64={imageB64}
          elapsedMs={elapsedMs}
          busy={ocrBusy}
          justScanned={justScanned}
          runtimeInfo={
            settings.use_custom_endpoint && runtimeInfo
              ? { ...runtimeInfo, installed: true }
              : runtimeInfo
          }
          installing={installing}
          installProgress={installProgress}
          noteIndex={currentIndex}
          totalNotes={history.length}
          onStepNote={handleStepNote}
          onNewNote={handleNewNote}
          onLatexChange={handleLatexEdit}
          onCopyFormat={(f, txt) => void handleCopyFormat(f, txt)}
          onCopySvg={(svg) => void handleCopySvg(svg)}
          onRescan={handleRescan}
          onSnip={() => void handleSnip()}
          onInstallRuntime={() => void handleInstallRuntime()}
          onDropImageDataUrl={(url) => void handleOcrDataUrl(url)}
        />
      )}

      {paletteOpen && (
        <CommandPalette
          items={history}
          mode={mode}
          onToggleTableMode={() =>
            setMode((m) => (m === "table" ? "markdown" : "table"))
          }
          onClose={() => setPaletteOpen(false)}
          onSelect={handleSelectHistory}
          onTogglePin={(id) =>
            void invoke<HistoryItem[]>("toggle_pin_history", { id }).then(
              setHistory
            )
          }
          onDelete={(id) =>
            void invoke<HistoryItem[]>("delete_history_item", { id }).then(
              setHistory
            )
          }
          onClearUnpinned={() =>
            void invoke<HistoryItem[]>("clear_history").then(setHistory)
          }
          onNewNote={handleNewNote}
          onSnip={() => void handleSnip()}
        />
      )}

      {settingsOpen && (
        <SettingsModal
          settings={settings}
          status={status}
          runtimeInfo={runtimeInfo}
          hardware={hardware}
          presets={presets}
          isWayland={platformInfo?.is_wayland ?? false}
          installing={installing}
          installProgress={installProgress}
          onClose={() => setSettingsOpen(false)}
          onSave={(next) => void handleSaveSettings(next)}
          onInstall={(id) => void handleInstallRuntime(id)}
          onCancelInstall={() => void invoke("cancel_install")}
          onStartEngine={() =>
            void invoke<EngineStatus>("start_engine")
              .then(setStatus)
              .catch((e) => showHud(String(e), true))
          }
          onStopEngine={() =>
            void invoke<EngineStatus>("stop_engine").then(setStatus)
          }
          onRemoveRuntime={() =>
            void invoke<RuntimeInstallInfo>("remove_glm_runtime").then(
              async (info) => {
                setRuntimeInfo(info);
                setStatus(await invoke<EngineStatus>("get_engine_status"));
                showHud("Removed");
              }
            )
          }
        />
      )}

      {cropperPayload && (
        <RegionCropper
          snapshot={cropperPayload.snapshot}
          onCancel={() => setCropperPayload(null)}
          onConfirm={(rect) => {
            const payload = cropperPayload;
            setCropperPayload(null);
            setOcrBusy(true);
            void invoke<SnipResultPayload>("crop_and_ocr", {
              snapshotB64: payload.snapshot.image_b64,
              x: rect.x,
              y: rect.y,
              width: rect.width,
              height: rect.height,
              mode: payload.mode ?? mode,
            })
              .catch((e) => showHud(String(e), true))
              .finally(() => setOcrBusy(false));
          }}
        />
      )}
    </div>
  );
}
export default App;
