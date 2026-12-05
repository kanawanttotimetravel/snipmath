mod capture;
mod config;
mod engine;
mod hardware;
mod installer;
#[cfg(target_os = "linux")]
mod ipc;
mod ocr;
mod onnx_ocr;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::Utc;
use config::{
    load_history, load_settings, save_history, save_settings, AppSettings, HistoryItem,
};
use engine::{EngineManager, EngineStatus};
use hardware::{
    all_model_presets, detect_hardware_profile, model_preset, HardwareProfile, ModelPreset,
};
use installer::{install_runtime, remove_runtime, runtime_info, RuntimeInstallInfo};
use ocr::run_ocr_request;
use serde::Serialize;
#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU32;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, LogicalPosition, Manager, RunEvent, State, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tokio::sync::Mutex as TokioMutex;

struct InstallerCancel(Arc<AtomicBool>);
struct PendingOverlayState(TokioMutex<Option<RegionOverlayPayload>>);
struct OverlayRestoreMain(AtomicBool);
struct PendingHudState(TokioMutex<Option<HudNotificationPayload>>);
#[cfg(target_os = "linux")]
struct NotificationReplaceId(AtomicU32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapturePhase {
    Capturing,
    Processing,
}

struct ActiveCapture {
    generation: u64,
    phase: CapturePhase,
    cancel_tx: tokio::sync::watch::Sender<bool>,
}

struct CaptureSessionInner {
    next_generation: u64,
    active: Option<ActiveCapture>,
}

struct CaptureSessionState {
    inner: std::sync::Mutex<CaptureSessionInner>,
}

impl CaptureSessionState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: std::sync::Mutex::new(CaptureSessionInner {
                next_generation: 0,
                active: None,
            }),
        })
    }

    /// Starts a new capture generation.
    /// - If a previous capture is still in `Capturing`, immediately cancels it and preempts with a new generation.
    /// - If OCR is actively running (`Processing`), returns `None` to avoid overlapping inference.
    fn begin_capture(self: &Arc<Self>) -> Option<CaptureLease> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = guard.active.as_ref() {
            if cur.phase == CapturePhase::Processing {
                return None;
            }
            let _ = cur.cancel_tx.send(true);
        }

        guard.next_generation = guard.next_generation.saturating_add(1);
        let generation = guard.next_generation;
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        guard.active = Some(ActiveCapture {
            generation,
            phase: CapturePhase::Capturing,
            cancel_tx,
        });

        Some(CaptureLease {
            state: Arc::clone(self),
            generation,
            cancel_rx,
            released: false,
        })
    }

    #[cfg(test)]
    fn active_snapshot(&self) -> Option<(u64, CapturePhase)> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.active.as_ref().map(|a| (a.generation, a.phase))
    }
}

struct CaptureLease {
    state: Arc<CaptureSessionState>,
    generation: u64,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    released: bool,
}

impl CaptureLease {
    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    #[allow(dead_code)]
    fn cancel_rx_mut(&mut self) -> &mut tokio::sync::watch::Receiver<bool> {
        &mut self.cancel_rx
    }

    fn is_current(&self) -> bool {
        let guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .active
            .as_ref()
            .map(|a| a.generation == self.generation)
            .unwrap_or(false)
    }

    #[allow(dead_code)]
    fn enter_processing(&self) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = guard.active.as_mut() {
            if cur.generation == self.generation {
                cur.phase = CapturePhase::Processing;
                return true;
            }
        }
        false
    }

    /// Releases this generation's active slot if (and only if) it is still the active generation.
    /// Returns `true` if this lease owned the active slot and cleared it.
    fn release(mut self) -> bool {
        self.release_inner()
    }

    fn release_inner(&mut self) -> bool {
        if self.released {
            return false;
        }
        self.released = true;
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        let is_owner = guard
            .active
            .as_ref()
            .map(|a| a.generation == self.generation)
            .unwrap_or(false);
        if is_owner {
            guard.active = None;
            true
        } else {
            false
        }
    }
}

impl Drop for CaptureLease {
    fn drop(&mut self) {
        self.release_inner();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SnipStatePayload {
    pub phase: String,
    pub generation: u64,
}

fn emit_snip_state(app: &AppHandle, phase: &str, generation: u64) {
    let _ = app.emit(
        "snip-state-changed",
        SnipStatePayload {
            phase: phase.to_string(),
            generation,
        },
    );
}

struct SnipSessionGuard {
    app: AppHandle,
    lease: Option<CaptureLease>,
}

impl SnipSessionGuard {
    fn new(app: &AppHandle, lease: CaptureLease) -> Self {
        let gen = lease.generation();
        emit_snip_state(app, "capturing", gen);
        Self {
            app: app.clone(),
            lease: Some(lease),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.lease.as_ref().map(|l| l.is_cancelled()).unwrap_or(true)
    }

    fn is_current(&self) -> bool {
        self.lease.as_ref().map(|l| l.is_current()).unwrap_or(false)
    }

    #[allow(dead_code)]
    fn cancel_rx_mut(&mut self) -> &mut tokio::sync::watch::Receiver<bool> {
        self.lease
            .as_mut()
            .expect("SnipSessionGuard lease present during active session")
            .cancel_rx_mut()
    }

    #[allow(dead_code)]
    fn enter_processing(&self) -> bool {
        let Some(lease) = self.lease.as_ref() else {
            return false;
        };
        if lease.enter_processing() {
            emit_snip_state(&self.app, "processing", lease.generation());
            true
        } else {
            false
        }
    }
}

impl Drop for SnipSessionGuard {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            let gen = lease.generation();
            if lease.release() {
                emit_snip_state(&self.app, "idle", gen);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlatformInfo {
    pub os: String,
    pub display_server: String,
    pub is_wayland: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HudNotificationPayload {
    pub title: String,
    pub detail: String,
    pub elapsed_ms: u64,
    pub is_error: bool,
    pub play_sound: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnipResultPayload {
    pub item: HistoryItem,
    pub image_b64: String,
    pub auto_copied: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegionOverlayPayload {
    pub snapshot: capture::ScreenSnapshot,
    pub mode: Option<String>,
}

fn is_wayland_linux() -> bool {
    #[cfg(target_os = "linux")]
    {
        capture::is_wayland()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn current_platform_info() -> PlatformInfo {
    #[cfg(target_os = "linux")]
    {
        let wayland = capture::is_wayland();
        PlatformInfo {
            os: "linux".to_string(),
            display_server: if wayland {
                "wayland".to_string()
            } else {
                "x11".to_string()
            },
            is_wayland: wayland,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        PlatformInfo {
            os: std::env::consts::OS.to_string(),
            display_server: "native".to_string(),
            is_wayland: false,
        }
    }
}

fn show_and_focus_main(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

#[tauri::command]
async fn get_platform_info() -> Result<PlatformInfo, String> {
    Ok(current_platform_info())
}

#[tauri::command]
async fn get_settings(app: AppHandle) -> Result<AppSettings, String> {
    Ok(load_settings(&app))
}

#[tauri::command]
async fn get_hardware_profile() -> Result<HardwareProfile, String> {
    tokio::task::spawn_blocking(detect_hardware_profile)
        .await
        .map_err(|e| format!("Hardware detection error: {e}"))
}

#[tauri::command]
async fn get_model_presets() -> Result<Vec<ModelPreset>, String> {
    Ok(all_model_presets())
}

#[tauri::command]
async fn update_settings(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    let prev = load_settings(&app);
    save_settings(&app, &settings)?;

    if prev.shortcut != settings.shortcut
        || prev.shortcut_formula != settings.shortcut_formula
        || prev.shortcut_toggle_window != settings.shortcut_toggle_window
    {
        register_all_shortcuts(&app, &settings)?;
    }

    if prev.always_on_top != settings.always_on_top {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.set_always_on_top(settings.always_on_top);
        }
    }

    if (prev.model_id != settings.model_id || prev.gpu_layers != settings.gpu_layers)
        && !settings.use_custom_endpoint
    {
        if engine.status(&app).await.running && runtime_info(&app).installed {
            let _ = engine.ensure_running(&app).await;
        }
    }
    Ok(settings)
}

#[tauri::command]
async fn pause_global_shortcuts(app: AppHandle) -> Result<(), String> {
    if is_wayland_linux() {
        return Ok(());
    }
    let _ = app.global_shortcut().unregister_all();
    Ok(())
}

#[tauri::command]
async fn resume_global_shortcuts(app: AppHandle) -> Result<(), String> {
    if is_wayland_linux() {
        return Ok(());
    }
    let settings = load_settings(&app);
    register_all_shortcuts(&app, &settings)
}

#[tauri::command]
async fn set_always_on_top(app: AppHandle, on_top: bool) -> Result<AppSettings, String> {
    let mut settings = load_settings(&app);
    settings.always_on_top = on_top;
    save_settings(&app, &settings)?;
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(on_top);
    }
    Ok(settings)
}

#[tauri::command]
async fn hide_window(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
    Ok(())
}

#[tauri::command]
async fn minimize_window(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.minimize();
    }
    Ok(())
}

#[tauri::command]
async fn get_pending_overlay(
    pending: State<'_, PendingOverlayState>,
) -> Result<Option<RegionOverlayPayload>, String> {
    Ok(pending.0.lock().await.clone())
}

#[tauri::command]
async fn close_overlay(
    app: AppHandle,
    pending: State<'_, PendingOverlayState>,
    restore_main: State<'_, OverlayRestoreMain>,
    cancelled: Option<bool>,
) -> Result<(), String> {
    *pending.0.lock().await = None;
    if let Some(win) = app.get_webview_window("overlay") {
        let _ = win.close();
    }
    if cancelled.unwrap_or(true) && restore_main.0.swap(false, Ordering::AcqRel) {
        show_and_focus_main(&app);
    }
    Ok(())
}

#[tauri::command]
async fn get_pending_hud(
    pending: State<'_, PendingHudState>,
) -> Result<Option<HudNotificationPayload>, String> {
    Ok(pending.0.lock().await.clone())
}

#[tauri::command]
async fn hide_hud(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("hud") {
        let _ = win.hide();
    }
    Ok(())
}

#[tauri::command]
async fn update_history_latex(
    app: AppHandle,
    id: String,
    latex: String,
) -> Result<Vec<HistoryItem>, String> {
    let mut items = load_history(&app);
    if let Some(item) = items.iter_mut().find(|i| i.id == id) {
        item.latex = latex;
    }
    save_history(&app, &items)?;
    Ok(items)
}

#[tauri::command]
async fn get_history(app: AppHandle) -> Result<Vec<HistoryItem>, String> {
    Ok(load_history(&app))
}

#[tauri::command]
async fn toggle_pin_history(app: AppHandle, id: String) -> Result<Vec<HistoryItem>, String> {
    let mut items = load_history(&app);
    if let Some(item) = items.iter_mut().find(|i| i.id == id) {
        item.pinned = !item.pinned;
    }
    save_history(&app, &items)?;
    Ok(items)
}

#[tauri::command]
async fn delete_history_item(app: AppHandle, id: String) -> Result<Vec<HistoryItem>, String> {
    let mut items = load_history(&app);
    items.retain(|i| i.id != id);
    save_history(&app, &items)?;
    Ok(items)
}

#[tauri::command]
async fn clear_history(app: AppHandle) -> Result<Vec<HistoryItem>, String> {
    let mut items = load_history(&app);
    items.retain(|i| i.pinned);
    save_history(&app, &items)?;
    Ok(items)
}

#[tauri::command]
async fn get_runtime_info(app: AppHandle) -> Result<RuntimeInstallInfo, String> {
    Ok(runtime_info(&app))
}

#[tauri::command]
async fn get_engine_status(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
) -> Result<EngineStatus, String> {
    Ok(engine.status(&app).await)
}

#[tauri::command]
async fn install_glm_runtime(
    app: AppHandle,
    cancel: State<'_, InstallerCancel>,
    engine: State<'_, Arc<EngineManager>>,
    model_id: Option<String>,
) -> Result<RuntimeInstallInfo, String> {
    let mut settings = load_settings(&app);
    let target_model = model_id.unwrap_or_else(|| settings.model_id.clone());
    if settings.model_id != target_model {
        settings.model_id = target_model.clone();
        let _ = save_settings(&app, &settings);
    }
    let info = install_runtime(&app, &target_model, cancel.0.clone()).await?;
    let _ = engine.ensure_running(&app).await;
    Ok(info)
}

#[tauri::command]
async fn cancel_install(cancel: State<'_, InstallerCancel>) -> Result<(), String> {
    cancel.0.store(true, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
async fn remove_glm_runtime(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
) -> Result<RuntimeInstallInfo, String> {
    engine.stop(&app).await;
    remove_runtime(&app)?;
    Ok(runtime_info(&app))
}

#[tauri::command]
async fn start_engine(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
) -> Result<EngineStatus, String> {
    engine.ensure_running(&app).await?;
    Ok(engine.status(&app).await)
}

#[tauri::command]
async fn stop_engine(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
) -> Result<EngineStatus, String> {
    engine.stop(&app).await;
    Ok(engine.status(&app).await)
}

#[tauri::command]
async fn ocr_image_base64(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
    image_b64: String,
    mode: Option<String>,
) -> Result<SnipResultPayload, String> {
    let clean_b64 = image_b64
        .split_once(",")
        .map(|(_, rhs)| rhs)
        .unwrap_or(&image_b64);
    let bytes = B64
        .decode(clean_b64)
        .map_err(|e| format!("Invalid base64 image: {e}"))?;
    process_ocr_bytes(&app, &engine, &bytes, mode).await
}

#[tauri::command]
async fn ocr_file_path(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
    path: String,
    mode: Option<String>,
) -> Result<SnipResultPayload, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("Failed reading file {path}: {e}"))?;
    process_ocr_bytes(&app, &engine, &bytes, mode).await
}

#[tauri::command]
async fn crop_and_ocr(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
    snapshot_b64: String,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    mode: Option<String>,
) -> Result<SnipResultPayload, String> {
    let should_restore = app
        .state::<OverlayRestoreMain>()
        .0
        .swap(false, Ordering::AcqRel);
    let bytes = match capture::crop_snapshot_b64(&snapshot_b64, x, y, width, height) {
        Ok(b) => b,
        Err(err) => {
            if should_restore {
                show_and_focus_main(&app);
            }
            return Err(err);
        }
    };
    let result = process_ocr_bytes(&app, &engine, &bytes, mode).await;
    if should_restore && (result.is_err() || !load_settings(&app).focus_on_snip) {
        show_and_focus_main(&app);
    }
    result
}

#[tauri::command]
async fn trigger_snip(
    app: AppHandle,
    engine: State<'_, Arc<EngineManager>>,
    mode: Option<String>,
) -> Result<Option<SnipResultPayload>, String> {
    perform_snip(&app, &engine, mode).await
}

async fn process_ocr_bytes(
    app: &AppHandle,
    engine: &EngineManager,
    bytes: &[u8],
    mode_override: Option<String>,
) -> Result<SnipResultPayload, String> {
    let settings = load_settings(app);
    let mode = mode_override.unwrap_or_else(|| settings.default_mode.clone());
    let preset = model_preset(&settings.model_id);

    let outcome = if !settings.use_custom_endpoint && preset.engine == "onnx" {
        onnx_ocr::run_onnx_formula_ocr(app, bytes, &settings).await?
    } else {
        let port = if settings.use_custom_endpoint {
            settings.port
        } else {
            engine.ensure_running(app).await?
        };
        let res = run_ocr_request(engine.client(), port, bytes, &mode, &settings).await?;
        if !settings.use_custom_endpoint {
            engine.touch().await;
        }
        res
    };

    let item = HistoryItem {
        id: uuid::Uuid::new_v4().to_string(),
        created_at: Utc::now().to_rfc3339(),
        mode: mode.clone(),
        raw_text: outcome.raw_text,
        latex: outcome.latex.clone(),
        elapsed_ms: outcome.elapsed_ms,
        pinned: false,
        thumbnail_b64: Some(outcome.thumbnail_b64),
    };

    let mut history = load_history(app);
    history.insert(0, item.clone());
    if history.len() > 200 {
        let mut pinned: Vec<HistoryItem> = history.iter().filter(|h| h.pinned).cloned().collect();
        let unpinned: Vec<HistoryItem> = history
            .into_iter()
            .filter(|h| !h.pinned)
            .take(150)
            .collect();
        pinned.extend(unpinned);
        history = pinned;
    }
    let _ = save_history(app, &history);

    let mut auto_copied = false;
    if settings.auto_copy && !item.latex.is_empty() {
        let text_to_copy = format_for_clipboard(&item.latex, &settings.default_copy_format);
        if app.clipboard().write_text(text_to_copy).is_ok() {
            auto_copied = true;
        }
    }

    let payload = SnipResultPayload {
        item: item.clone(),
        image_b64: outcome.image_b64,
        auto_copied,
    };
    let _ = app.emit("snip-complete", payload.clone());

    if settings.show_hud_toast {
        let first_line = item
            .latex
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("Captured")
            .to_string();
        let detail: String = if first_line.chars().count() > 36 {
            let truncated: String = first_line.chars().take(35).collect();
            format!("{truncated}…")
        } else {
            first_line
        };

        show_floating_hud(
            app,
            HudNotificationPayload {
                title: if auto_copied {
                    "Copied".to_string()
                } else {
                    "Scanned".to_string()
                },
                detail,
                elapsed_ms: item.elapsed_ms,
                is_error: false,
                play_sound: settings.play_sound,
            },
        )
        .await;
    }

    if settings.focus_on_snip {
        show_and_focus_main(app);
    }
    Ok(payload)
}

#[cfg(target_os = "linux")]
async fn show_wayland_notification(app: &AppHandle, payload: &HudNotificationPayload) {
    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(err) => {
            eprintln!("[snipmath] Desktop notification unavailable: {err}");
            return;
        }
    };

    let replace_state = app.state::<NotificationReplaceId>();
    let replaces_id = replace_state.0.load(Ordering::Relaxed);

    let summary = if payload.elapsed_ms > 0 {
        format!("SnipMath — {} ({}ms)", payload.title, payload.elapsed_ms)
    } else {
        format!("SnipMath — {}", payload.title)
    };

    let actions: Vec<&str> = Vec::new();
    let mut hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    let urgency: u8 = if payload.is_error { 2 } else { 1 };
    hints.insert("urgency", zbus::zvariant::Value::from(urgency));
    hints.insert("transient", zbus::zvariant::Value::from(true));

    let timeout_ms: i32 = if payload.is_error { 4500 } else { 3000 };

    match conn
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "SnipMath",
                replaces_id,
                "snipmath",
                summary.as_str(),
                payload.detail.as_str(),
                actions,
                hints,
                timeout_ms,
            ),
        )
        .await
    {
        Ok(reply) => {
            if let Ok(new_id) = reply.body().deserialize::<u32>() {
                replace_state.0.store(new_id, Ordering::Relaxed);
            }
        }
        Err(err) => {
            eprintln!("[snipmath] Desktop notification failed: {err}");
        }
    }
}

async fn show_floating_hud(app: &AppHandle, payload: HudNotificationPayload) {
    #[cfg(target_os = "linux")]
    if capture::is_wayland() {
        show_wayland_notification(app, &payload).await;
        return;
    }

    let pending = app.state::<PendingHudState>();
    *pending.0.lock().await = Some(payload.clone());

    let hud_w = 360.0_f64;
    let hud_h = 68.0_f64;

    let (screen_w, scale) = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| (m.size().width as f64, m.scale_factor()))
        .unwrap_or((1440.0, 1.0));
    let logical_w = screen_w / scale.max(1.0);
    let x = ((logical_w - hud_w) / 2.0).max(16.0);
    let y = if cfg!(target_os = "macos") { 36.0 } else { 14.0 };

    if let Some(win) = app.get_webview_window("hud") {
        let _ = win.set_position(LogicalPosition::new(x, y));
        let _ = win.set_ignore_cursor_events(true);
        let _ = win.show();
        let _ = app.emit_to("hud", "hud-notify", payload);
        return;
    }

    if let Ok(win) = WebviewWindowBuilder::new(
        app,
        "hud",
        WebviewUrl::App("index.html?hud=1".into()),
    )
    .title("SnipMath HUD")
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .resizable(false)
    .inner_size(hud_w, hud_h)
    .position(x, y)
    .build()
    {
        let _ = win.set_ignore_cursor_events(true);
        let _ = app.emit_to("hud", "hud-notify", payload);
    }
}

fn format_for_clipboard(bare: &str, format: &str) -> String {
    match format {
        "inline" => format!("${}$", bare.trim()),
        "block" => format!("$$\n{}\n$$", bare.trim()),
        "align" => format!("\\begin{{align*}}\n{}\n\\end{{align*}}", bare.trim()),
        _ => bare.to_string(),
    }
}

#[allow(unused_variables)]
async fn perform_snip(
    app: &AppHandle,
    engine: &EngineManager,
    mode: Option<String>,
) -> Result<Option<SnipResultPayload>, String> {
    let capture_state = app.state::<Arc<CaptureSessionState>>();
    let Some(lease) = capture_state.begin_capture() else {
        return Ok(None);
    };
    let mut guard = SnipSessionGuard::new(app, lease);

    #[cfg(target_os = "macos")]
    {
        let outcome = capture::capture_interactive_macos(guard.cancel_rx_mut()).await;
        if guard.is_cancelled() || !guard.is_current() {
            return Ok(None);
        }
        match outcome? {
            capture::CaptureOutcome::Captured(bytes) => {
                if !guard.enter_processing() {
                    return Ok(None);
                }
                let res = process_ocr_bytes(app, engine, &bytes, mode).await?;
                return Ok(Some(res));
            }
            capture::CaptureOutcome::Cancelled => return Ok(None),
        }
    }

    #[cfg(target_os = "linux")]
    if capture::is_wayland() {
        let outcome = capture::capture_interactive_wayland(Some(app), guard.cancel_rx_mut()).await;
        if guard.is_cancelled() || !guard.is_current() {
            return Ok(None);
        }
        match outcome? {
            capture::CaptureOutcome::Captured(bytes) => {
                if !guard.enter_processing() {
                    return Ok(None);
                }
                let res = process_ocr_bytes(app, engine, &bytes, mode).await?;
                return Ok(Some(res));
            }
            capture::CaptureOutcome::Cancelled => return Ok(None),
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        if guard.is_cancelled() || !guard.is_current() {
            return Ok(None);
        }

        let was_main_visible = app
            .get_webview_window("main")
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(false);

        if was_main_visible {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.hide();
            }
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            if guard.is_cancelled() || !guard.is_current() {
                return Ok(None);
            }
        }

        let snapshot_res = tokio::task::spawn_blocking(capture::capture_primary_screen_snapshot)
            .await
            .map_err(|e| format!("Screen capture task error: {e}"))
            .and_then(|res| res);

        if guard.is_cancelled() || !guard.is_current() {
            return Ok(None);
        }

        let snapshot = match snapshot_res {
            Ok(s) => s,
            Err(err) => {
                if was_main_visible {
                    show_and_focus_main(app);
                }
                return Err(err);
            }
        };

        let pending = app.state::<PendingOverlayState>();
        *pending.0.lock().await = Some(RegionOverlayPayload { snapshot, mode });
        app.state::<OverlayRestoreMain>()
            .0
            .store(was_main_visible, Ordering::Release);

        if let Some(existing) = app.get_webview_window("overlay") {
            let _ = existing.close();
        }

        let overlay = match WebviewWindowBuilder::new(
            app,
            "overlay",
            WebviewUrl::App("index.html?overlay=1".into()),
        )
        .title("SnipMath Capture")
        .fullscreen(true)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .build()
        {
            Ok(w) => w,
            Err(e) => {
                *pending.0.lock().await = None;
                if app
                    .state::<OverlayRestoreMain>()
                    .0
                    .swap(false, Ordering::AcqRel)
                    && !guard.is_cancelled()
                    && guard.is_current()
                {
                    show_and_focus_main(app);
                }
                return Err(format!("Failed opening capture overlay: {e}"));
            }
        };

        let _ = overlay.set_focus();
        Ok(None)
    }
}

#[cfg(target_os = "linux")]
fn dispatch_ipc_command(app: &AppHandle, cmd: ipc::IpcCommand) {
    match cmd {
        ipc::IpcCommand::Show => {
            show_and_focus_main(app);
        }
        ipc::IpcCommand::Toggle => {
            if let Some(win) = app.get_webview_window("main") {
                if win.is_visible().unwrap_or(false) {
                    let _ = win.hide();
                } else {
                    show_and_focus_main(app);
                }
            }
        }
        ipc::IpcCommand::Snip { mode } => {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let engine = handle.state::<Arc<EngineManager>>();
                if let Err(err) = perform_snip(&handle, &engine, mode).await {
                    let _ = handle.emit("snip-error", err.clone());
                    let settings = load_settings(&handle);
                    if settings.show_hud_toast {
                        show_floating_hud(
                            &handle,
                            HudNotificationPayload {
                                title: "Snip failed".to_string(),
                                detail: err,
                                elapsed_ms: 0,
                                is_error: true,
                                play_sound: settings.play_sound,
                            },
                        )
                        .await;
                    } else {
                        show_and_focus_main(&handle);
                    }
                }
            });
        }
        ipc::IpcCommand::Ocr { path } => {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let engine = handle.state::<Arc<EngineManager>>();
                let res = match std::fs::read(&path) {
                    Ok(bytes) => process_ocr_bytes(&handle, &engine, &bytes, None).await,
                    Err(e) => Err(format!("Failed reading file {path}: {e}")),
                };
                if let Err(err) = res {
                    let _ = handle.emit("snip-error", err.clone());
                    let settings = load_settings(&handle);
                    if settings.show_hud_toast {
                        show_floating_hud(
                            &handle,
                            HudNotificationPayload {
                                title: "OCR failed".to_string(),
                                detail: err,
                                elapsed_ms: 0,
                                is_error: true,
                                play_sound: settings.play_sound,
                            },
                        )
                        .await;
                    } else {
                        show_and_focus_main(&handle);
                    }
                }
            });
        }
    }
}

fn register_one_snip_shortcut(
    app: &AppHandle,
    shortcut_str: &str,
    mode: Option<&'static str>,
) -> Result<(), String> {
    if shortcut_str.trim().is_empty() {
        return Ok(());
    }
    app.global_shortcut()
        .on_shortcut(shortcut_str, move |app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                let handle = app.clone();
                let mode_owned = mode.map(String::from);
                tauri::async_runtime::spawn(async move {
                    let engine = handle.state::<Arc<EngineManager>>();
                    if let Err(err) = perform_snip(&handle, &engine, mode_owned).await {
                        let _ = handle.emit("snip-error", err);
                        show_and_focus_main(&handle);
                    }
                });
            }
        })
        .map_err(|e| format!("Failed registering shortcut '{shortcut_str}': {e}"))
}

fn register_all_shortcuts(app: &AppHandle, settings: &AppSettings) -> Result<(), String> {
    if is_wayland_linux() {
        return Ok(());
    }

    let gs = app.global_shortcut();
    let _ = gs.unregister_all();

    register_one_snip_shortcut(app, &settings.shortcut, None)?;
    register_one_snip_shortcut(app, &settings.shortcut_formula, Some("formula"))?;

    if !settings.shortcut_toggle_window.trim().is_empty() {
        gs.on_shortcut(
            settings.shortcut_toggle_window.as_str(),
            |app, _shortcut, event| {
                if event.state == ShortcutState::Pressed {
                    if let Some(win) = app.get_webview_window("main") {
                        let visible = win.is_visible().unwrap_or(false);
                        if visible {
                            let _ = win.hide();
                        } else {
                            show_and_focus_main(app);
                        }
                    }
                }
            },
        )
        .map_err(|e| {
            format!(
                "Failed registering shortcut '{}': {e}",
                settings.shortcut_toggle_window
            )
        })?;
    }

    Ok(())
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let snip_item = MenuItem::with_id(app, "snip", "Snip Math Region", true, None::<&str>)?;
    let show_item = MenuItem::with_id(app, "show", "Open SnipMath", true, None::<&str>)?;
    let stop_item = MenuItem::with_id(app, "stop_engine", "Unload Model", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit SnipMath", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&snip_item, &show_item, &stop_item, &quit_item])?;

    let tray_bytes = include_bytes!("../icons/tray-icon.png");
    let icon = tauri::image::Image::from_bytes(tray_bytes)?;

    #[allow(unused_mut)]
    let mut builder = TrayIconBuilder::with_id("main")
        .icon(icon)
        .tooltip("SnipMath — Local Math OCR")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "snip" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let engine = handle.state::<Arc<EngineManager>>();
                    if let Err(err) = perform_snip(&handle, &engine, None).await {
                        let _ = handle.emit("snip-error", err);
                    }
                });
            }
            "show" => {
                show_and_focus_main(app);
            }
            "stop_engine" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let engine = handle.state::<Arc<EngineManager>>();
                    engine.stop(&handle).await;
                });
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        });

    #[cfg(target_os = "macos")]
    {
        builder = builder.icon_as_template(true);
    }

    builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "linux")]
    let (linux_startup_cmd, linux_socket_path) = {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
        let action = match ipc::parse_cli_args(std::env::args_os().skip(1), &cwd) {
            Ok(a) => a,
            Err(err) => {
                eprintln!("{err}");
                std::process::exit(2);
            }
        };
        match action {
            ipc::CliAction::Help => {
                println!("{}", ipc::CLI_USAGE);
                std::process::exit(0);
            }
            ipc::CliAction::Command(cmd) => {
                if let Err(err) = ipc::validate_command(&cmd) {
                    eprintln!("[snipmath] {err}");
                    std::process::exit(1);
                }
                let sock_path = ipc::socket_path();
                match ipc::send_command(&sock_path, &cmd) {
                    Ok(ipc::IpcSendResult::Sent(resp)) => {
                        if resp.ok {
                            std::process::exit(0);
                        } else {
                            eprintln!(
                                "[snipmath] {}",
                                resp.error.unwrap_or_else(|| "Command failed".to_string())
                            );
                            std::process::exit(1);
                        }
                    }
                    Ok(ipc::IpcSendResult::NotRunning) => (cmd, sock_path),
                    Err(err) => {
                        eprintln!("[snipmath] IPC error: {err}");
                        std::process::exit(1);
                    }
                }
            }
        }
    };

    #[cfg(target_os = "linux")]
    let ipc_bound = Arc::new(AtomicBool::new(false));
    #[cfg(target_os = "linux")]
    let ipc_bound_for_setup = ipc_bound.clone();
    #[cfg(target_os = "linux")]
    let ipc_socket_for_setup = linux_socket_path.clone();
    #[cfg(target_os = "linux")]
    let ipc_socket_for_exit = linux_socket_path;

    let engine = Arc::new(EngineManager::new());
    let engine_for_exit = engine.clone();
    let engine_for_watchdog = engine.clone();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init());

    let builder = if !is_wayland_linux() {
        builder.plugin(tauri_plugin_global_shortcut::Builder::new().build())
    } else {
        builder
    };

    #[cfg(target_os = "linux")]
    let builder = builder.manage(NotificationReplaceId(AtomicU32::new(0)));

    let app = builder
        .manage(engine)
        .manage(InstallerCancel(Arc::new(AtomicBool::new(false))))
        .manage(PendingOverlayState(TokioMutex::new(None)))
        .manage(OverlayRestoreMain(AtomicBool::new(false)))
        .manage(PendingHudState(TokioMutex::new(None)))
        .manage(CaptureSessionState::new())
        .invoke_handler(tauri::generate_handler![
            get_platform_info,
            get_settings,
            get_hardware_profile,
            get_model_presets,
            update_settings,
            pause_global_shortcuts,
            resume_global_shortcuts,
            set_always_on_top,
            hide_window,
            minimize_window,
            get_pending_overlay,
            close_overlay,
            get_pending_hud,
            hide_hud,
            update_history_latex,
            get_history,
            toggle_pin_history,
            delete_history_item,
            clear_history,
            get_runtime_info,
            get_engine_status,
            install_glm_runtime,
            cancel_install,
            remove_glm_runtime,
            start_engine,
            stop_engine,
            ocr_image_base64,
            ocr_file_path,
            crop_and_ocr,
            trigger_snip,
        ])
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    let settings = load_settings(window.app_handle());
                    if settings.close_to_tray {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let _ = setup_tray(&handle);

            let settings = load_settings(&handle);
            if let Some(win) = handle.get_webview_window("main") {
                let _ = win.set_always_on_top(settings.always_on_top);
            }
            if !is_wayland_linux() {
                if let Err(err) = register_all_shortcuts(&handle, &settings) {
                    eprintln!("[snipmath] Shortcut warning: {err}");
                }
            }

            #[cfg(target_os = "linux")]
            {
                let sock_path = ipc_socket_for_setup.clone();
                match tauri::async_runtime::block_on(async { ipc::bind_listener(&sock_path) }) {
                    Ok(listener) => {
                        ipc_bound_for_setup.store(true, Ordering::Release);
                        let ipc_handle = handle.clone();
                        tauri::async_runtime::spawn(ipc::serve_listener(listener, move |cmd| {
                            dispatch_ipc_command(&ipc_handle, cmd);
                            ipc::IpcResponse::ok()
                        }));
                    }
                    Err(err) => {
                        eprintln!("[snipmath] IPC listener warning: {err}");
                    }
                }

                match linux_startup_cmd {
                    ipc::IpcCommand::Show | ipc::IpcCommand::Toggle => {}
                    ipc::IpcCommand::Snip { mode } => {
                        if capture::is_wayland() {
                            if let Some(win) = handle.get_webview_window("main") {
                                let _ = win.hide();
                            }
                        }
                        dispatch_ipc_command(&handle, ipc::IpcCommand::Snip { mode });
                    }
                    ipc::IpcCommand::Ocr { path } => {
                        dispatch_ipc_command(&handle, ipc::IpcCommand::Ocr { path });
                    }
                }
            }

            let prewarm_handle = handle.clone();
            let prewarm_engine = engine_for_watchdog.clone();
            tauri::async_runtime::spawn(async move {
                if !load_settings(&prewarm_handle).use_custom_endpoint
                    && runtime_info(&prewarm_handle).installed
                {
                    let _ = prewarm_engine.ensure_running(&prewarm_handle).await;
                }
            });

            let watchdog_handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    engine_for_watchdog.check_idle(&watchdog_handle).await;
                }
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building SnipMath");

    app.run(move |app_handle, event| {
        if let RunEvent::Exit = event {
            #[cfg(target_os = "linux")]
            if ipc_bound.swap(false, Ordering::AcqRel) {
                ipc::cleanup_socket(&ipc_socket_for_exit);
            }
            tauri::async_runtime::block_on(engine_for_exit.stop(app_handle));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_session_preempts_old_generation_without_clobbering_new_on_drop() {
        let state = CaptureSessionState::new();

        let lease1 = state.begin_capture().expect("first capture starts");
        assert_eq!(lease1.generation(), 1);
        assert!(!lease1.is_cancelled());
        assert!(lease1.is_current());
        assert_eq!(state.active_snapshot(), Some((1, CapturePhase::Capturing)));

        // Starting a second capture while first is still Capturing cancels lease1 and starts gen 2.
        let lease2 = state.begin_capture().expect("second capture preempts first");
        assert_eq!(lease2.generation(), 2);
        assert!(lease1.is_cancelled());
        assert!(!lease1.is_current());
        assert!(!lease2.is_cancelled());
        assert!(lease2.is_current());
        assert_eq!(state.active_snapshot(), Some((2, CapturePhase::Capturing)));

        // Preempted lease1 cannot enter Processing.
        assert!(!lease1.enter_processing());
        assert_eq!(state.active_snapshot(), Some((2, CapturePhase::Capturing)));

        // Dropping/releasing lease1 must NOT clear lease2's active state.
        assert!(!lease1.release());
        assert_eq!(state.active_snapshot(), Some((2, CapturePhase::Capturing)));
        assert!(lease2.is_current());

        // Transitioning lease2 to Processing blocks overlapping captures.
        assert!(lease2.enter_processing());
        assert_eq!(state.active_snapshot(), Some((2, CapturePhase::Processing)));
        assert!(state.begin_capture().is_none());

        // Dropping lease2 clears active state and allows a new capture.
        drop(lease2);
        assert_eq!(state.active_snapshot(), None);

        let lease3 = state.begin_capture().expect("third capture starts after idle");
        assert_eq!(lease3.generation(), 3);
        assert!(lease3.release());
        assert_eq!(state.active_snapshot(), None);
    }
}
