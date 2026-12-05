use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::ImageFormat;
use serde::Serialize;
use std::io::Cursor;

#[cfg(target_os = "linux")]
use futures_util::StreamExt;
#[cfg(target_os = "linux")]
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::ffi::OsString;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStringExt;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Stdio;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use tauri_plugin_clipboard_manager::ClipboardExt;
#[cfg(target_os = "linux")]
use tokio::io::{AsyncBufReadExt, BufReader};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize)]
pub struct ScreenSnapshot {
    pub image_b64: String,
    pub width: u32,
    pub height: u32,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    Captured(Vec<u8>),
    Cancelled,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    loop {
        if cancel_rx.changed().await.is_err() {
            // Sender dropped; treat as cancelled so we never hang indefinitely.
            return;
        }
        if *cancel_rx.borrow() {
            return;
        }
    }
}

#[cfg(target_os = "linux")]
pub fn is_wayland_from_env(val: Option<&str>) -> bool {
    val.map(|s| !s.trim().is_empty()).unwrap_or(false)
}

#[cfg(target_os = "linux")]
pub fn is_wayland() -> bool {
    let val = std::env::var("WAYLAND_DISPLAY").ok();
    is_wayland_from_env(val.as_deref())
}

#[cfg(target_os = "linux")]
pub fn decode_file_uri(uri: &str) -> Result<PathBuf, String> {
    let rest = uri
        .strip_prefix("file://")
        .ok_or_else(|| format!("Unsupported screenshot URI scheme: {uri}"))?;

    // Strip optional query or fragment components before percent-decoding.
    let without_qf = rest
        .split_once('#')
        .map(|(head, _)| head)
        .unwrap_or(rest);
    let without_qf = without_qf
        .split_once('?')
        .map(|(head, _)| head)
        .unwrap_or(without_qf);

    let encoded_path = if without_qf.starts_with('/') {
        without_qf
    } else if without_qf.starts_with("localhost/") {
        &without_qf["localhost".len()..]
    } else {
        return Err(format!("Unsupported non-local file URI host: {uri}"));
    };

    let bytes = encoded_path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("Truncated percent-encoding in URI: {uri}"));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| format!("Invalid percent-encoding in URI: {uri}"))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| format!("Invalid percent-encoding in URI: {uri}"))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    if out.is_empty() {
        return Err(format!("Empty file path in URI: {uri}"));
    }
    Ok(PathBuf::from(OsString::from_vec(out)))
}

#[cfg(target_os = "linux")]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&candidate) {
                if meta.permissions().mode() & 0o111 != 0 {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandBackendKind {
    Niri,
    Portal,
    SlurpGrim,
}

#[cfg(target_os = "linux")]
pub fn wayland_backend_order(
    niri_socket: Option<&str>,
    has_niri_bin: bool,
) -> [WaylandBackendKind; 3] {
    let niri_ready = niri_socket
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
        && has_niri_bin;
    if niri_ready {
        [
            WaylandBackendKind::Niri,
            WaylandBackendKind::Portal,
            WaylandBackendKind::SlurpGrim,
        ]
    } else {
        [
            WaylandBackendKind::Portal,
            WaylandBackendKind::SlurpGrim,
            WaylandBackendKind::Niri,
        ]
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NiriScreenshotTarget {
    Disk(Option<PathBuf>),
    ClipboardOnly,
    Unknown,
}

#[cfg(target_os = "linux")]
pub fn parse_niri_screenshot_event(line: &str) -> Option<NiriScreenshotTarget> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let event = val.as_object()?.get("ScreenshotCaptured")?;
    let Some(obj) = event.as_object() else {
        return Some(NiriScreenshotTarget::Unknown);
    };

    if let Some(path_val) = obj.get("path") {
        if let Some(path_str) = path_val.as_str() {
            if !path_str.trim().is_empty() {
                return Some(NiriScreenshotTarget::Disk(Some(PathBuf::from(path_str))));
            }
        }
        if path_val.is_null() {
            if obj.get("write_to_disk").and_then(|v| v.as_bool()) == Some(true) {
                return Some(NiriScreenshotTarget::Disk(None));
            }
            return Some(NiriScreenshotTarget::ClipboardOnly);
        }
    }

    if let Some(write_to_disk) = obj.get("write_to_disk").and_then(|v| v.as_bool()) {
        return Some(if write_to_disk {
            NiriScreenshotTarget::Disk(None)
        } else {
            NiriScreenshotTarget::ClipboardOnly
        });
    }

    Some(NiriScreenshotTarget::Unknown)
}

#[cfg(target_os = "linux")]
enum WaylandBackendOutcome {
    Captured(Vec<u8>),
    Cancelled,
    Unavailable(String),
    Failed(String),
}

#[cfg(target_os = "linux")]
async fn capture_via_portal(cancel_rx: &mut watch::Receiver<bool>) -> WaylandBackendOutcome {
    if *cancel_rx.borrow() {
        return WaylandBackendOutcome::Cancelled;
    }

    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => return WaylandBackendOutcome::Unavailable(format!("D-Bus session unavailable: {e}")),
    };

    let Some(unique_name) = conn.unique_name() else {
        return WaylandBackendOutcome::Unavailable(
            "D-Bus connection has no unique name".to_string(),
        );
    };

    let sender_segment = unique_name
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let handle_token = format!("snipmath_{}", uuid::Uuid::new_v4().simple());
    let expected_path = format!("/org/freedesktop/portal/desktop/request/{sender_segment}/{handle_token}");

    let rule = match zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.portal.Request")
        .and_then(|b| b.member("Response"))
        .and_then(|b| b.path(expected_path.as_str()))
    {
        Ok(b) => b.build(),
        Err(e) => {
            return WaylandBackendOutcome::Unavailable(format!(
                "Failed building portal match rule: {e}"
            ))
        }
    };

    let mut stream = match zbus::MessageStream::for_match_rule(rule, &conn, Some(4)).await {
        Ok(s) => s,
        Err(e) => {
            return WaylandBackendOutcome::Unavailable(format!(
                "Failed subscribing to portal Response signal: {e}"
            ))
        }
    };

    let mut options: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    options.insert(
        "handle_token",
        zbus::zvariant::Value::from(handle_token.as_str()),
    );
    options.insert("interactive", zbus::zvariant::Value::from(true));

    let reply = match conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Screenshot"),
            "Screenshot",
            &("", options),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return WaylandBackendOutcome::Unavailable(format!(
                "xdg-desktop-portal Screenshot call failed: {e}"
            ))
        }
    };

    if let Ok(actual_path) = reply.body().deserialize::<zbus::zvariant::OwnedObjectPath>() {
        if actual_path.as_str() != expected_path {
            if let Ok(alt_rule) = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.portal.Request")
                .and_then(|b| b.member("Response"))
                .and_then(|b| b.path(actual_path.as_str()))
            {
                if let Ok(alt_stream) =
                    zbus::MessageStream::for_match_rule(alt_rule.build(), &conn, Some(4)).await
                {
                    stream = alt_stream;
                }
            }
        }
    }

    let msg_opt = tokio::select! {
        _ = wait_cancelled(cancel_rx) => {
            return WaylandBackendOutcome::Cancelled;
        }
        res = tokio::time::timeout(Duration::from_secs(180), stream.next()) => res,
    };

    let msg = match msg_opt {
        Ok(Some(Ok(m))) => m,
        Ok(Some(Err(e))) => {
            return WaylandBackendOutcome::Unavailable(format!("Portal response stream error: {e}"))
        }
        Ok(None) => {
            return WaylandBackendOutcome::Unavailable(
                "Portal response stream closed unexpectedly".to_string(),
            )
        }
        Err(_) => return WaylandBackendOutcome::Cancelled,
    };

    let (response_code, mut results): (u32, HashMap<String, zbus::zvariant::OwnedValue>) =
        match msg.body().deserialize() {
            Ok(parsed) => parsed,
            Err(e) => {
                return WaylandBackendOutcome::Unavailable(format!(
                    "Failed decoding portal Response payload: {e}"
                ))
            }
        };

    match response_code {
        0 => {
            let uri = match results
                .remove("uri")
                .and_then(|v| String::try_from(v).ok())
            {
                Some(u) => u,
                None => {
                    return WaylandBackendOutcome::Unavailable(
                        "Portal screenshot response did not include a URI".to_string(),
                    )
                }
            };
            let path = match decode_file_uri(&uri) {
                Ok(p) => p,
                Err(e) => return WaylandBackendOutcome::Unavailable(e),
            };
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => WaylandBackendOutcome::Captured(bytes),
                Ok(_) => WaylandBackendOutcome::Unavailable(format!(
                    "Portal screenshot file was empty: {}",
                    path.display()
                )),
                Err(e) => WaylandBackendOutcome::Unavailable(format!(
                    "Failed reading portal screenshot {}: {e}",
                    path.display()
                )),
            }
        }
        1 => WaylandBackendOutcome::Cancelled,
        other => WaylandBackendOutcome::Unavailable(format!(
            "Portal screenshot failed with response code {other}"
        )),
    }
}

#[cfg(target_os = "linux")]
async fn capture_via_slurp_grim(cancel_rx: &mut watch::Receiver<bool>) -> WaylandBackendOutcome {
    if *cancel_rx.borrow() {
        return WaylandBackendOutcome::Cancelled;
    }

    let (Some(slurp), Some(grim)) = (find_in_path("slurp"), find_in_path("grim")) else {
        return WaylandBackendOutcome::Unavailable("slurp/grim not installed".to_string());
    };

    let slurp_child = match tokio::process::Command::new(slurp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            return WaylandBackendOutcome::Unavailable(format!("Failed launching slurp: {e}"))
        }
    };

    let slurp_out = tokio::select! {
        _ = wait_cancelled(cancel_rx) => {
            return WaylandBackendOutcome::Cancelled;
        }
        res = slurp_child.wait_with_output() => match res {
            Ok(out) => out,
            Err(e) => {
                return WaylandBackendOutcome::Unavailable(format!("Failed waiting for slurp: {e}"))
            }
        }
    };

    if !slurp_out.status.success() {
        return WaylandBackendOutcome::Cancelled;
    }

    let geometry = String::from_utf8_lossy(&slurp_out.stdout).trim().to_string();
    if geometry.is_empty() {
        return WaylandBackendOutcome::Cancelled;
    }

    let grim_out = match tokio::process::Command::new(grim)
        .arg("-g")
        .arg(&geometry)
        .arg("-")
        .kill_on_drop(true)
        .output()
        .await
    {
        Ok(out) => out,
        Err(e) => {
            return WaylandBackendOutcome::Unavailable(format!("Failed launching grim: {e}"))
        }
    };

    if !grim_out.status.success() || grim_out.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&grim_out.stderr);
        return WaylandBackendOutcome::Unavailable(format!(
            "grim capture failed: {}",
            stderr.trim()
        ));
    }

    WaylandBackendOutcome::Captured(grim_out.stdout)
}

#[cfg(target_os = "linux")]
fn png_looks_complete(bytes: &[u8]) -> bool {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    const IEND_CHUNK: &[u8; 12] = b"\x00\x00\x00\x00IEND\xaeB`\x82";
    bytes.len() >= PNG_SIG.len() + IEND_CHUNK.len()
        && bytes.starts_with(PNG_SIG)
        && bytes.ends_with(IEND_CHUNK)
}

#[cfg(target_os = "linux")]
enum FileWaitOutcome {
    Ready(Vec<u8>),
    Cancelled,
    NotReady,
}

#[cfg(target_os = "linux")]
async fn wait_for_png_file(
    path: &Path,
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> FileWaitOutcome {
    let deadline = Instant::now() + timeout;
    let mut last_size: Option<u64> = None;
    let mut stable_ticks = 0u8;

    loop {
        if *cancel_rx.borrow() {
            return FileWaitOutcome::Cancelled;
        }
        if let Ok(meta) = std::fs::metadata(path) {
            let size = meta.len();
            if size > 0 {
                if let Ok(bytes) = std::fs::read(path) {
                    if png_looks_complete(&bytes) {
                        return FileWaitOutcome::Ready(bytes);
                    }
                    if last_size == Some(size) {
                        stable_ticks += 1;
                        if stable_ticks >= 3 {
                            return FileWaitOutcome::Ready(bytes);
                        }
                    } else {
                        last_size = Some(size);
                        stable_ticks = 0;
                    }
                }
            }
        }
        if Instant::now() >= deadline {
            return FileWaitOutcome::NotReady;
        }
        let sleep_dur = Duration::from_millis(40).min(deadline.saturating_duration_since(Instant::now()));
        tokio::select! {
            _ = wait_cancelled(cancel_rx) => return FileWaitOutcome::Cancelled,
            _ = tokio::time::sleep(sleep_dur) => {}
        }
    }
}

#[cfg(target_os = "linux")]
enum ClipboardReadOutcome {
    Captured(Vec<u8>),
    Cancelled,
    Failed(String),
}

#[cfg(target_os = "linux")]
async fn read_wayland_clipboard_png(
    app: Option<&tauri::AppHandle>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> ClipboardReadOutcome {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut errors = Vec::new();

    if let Some(wl_paste) = find_in_path("wl-paste") {
        for attempt in 0..3 {
            if *cancel_rx.borrow() {
                return ClipboardReadOutcome::Cancelled;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                errors.push("wl-paste timed out".to_string());
                break;
            }

            let child = match tokio::process::Command::new(&wl_paste)
                .args(["--no-newline", "--type", "image/png"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    errors.push(format!("wl-paste spawn failed: {e}"));
                    break;
                }
            };

            let out_res = tokio::select! {
                _ = wait_cancelled(cancel_rx) => return ClipboardReadOutcome::Cancelled,
                res = tokio::time::timeout(remaining, child.wait_with_output()) => res,
            };

            match out_res {
                Ok(Ok(out)) if out.status.success() && !out.stdout.is_empty() => {
                    return ClipboardReadOutcome::Captured(out.stdout);
                }
                Ok(Ok(out)) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    if attempt == 2 {
                        errors.push(if stderr.is_empty() {
                            format!("wl-paste exited with {}", out.status)
                        } else {
                            format!("wl-paste: {stderr}")
                        });
                    }
                }
                Ok(Err(e)) => {
                    errors.push(format!("wl-paste error: {e}"));
                    break;
                }
                Err(_) => {
                    errors.push("wl-paste timed out".to_string());
                    break;
                }
            }

            let delay = Duration::from_millis(80).min(deadline.saturating_duration_since(Instant::now()));
            if !delay.is_zero() {
                tokio::select! {
                    _ = wait_cancelled(cancel_rx) => return ClipboardReadOutcome::Cancelled,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    } else {
        errors.push("wl-paste not installed".to_string());
    }

    if let Some(app_handle) = app {
        for attempt in 0..4 {
            if *cancel_rx.borrow() {
                return ClipboardReadOutcome::Cancelled;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                errors.push("built-in clipboard read timed out".to_string());
                break;
            }

            let handle_clone = app_handle.clone();
            let task = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
                let img = handle_clone
                    .clipboard()
                    .read_image()
                    .map_err(|e| format!("{e}"))?;
                let width = img.width();
                let height = img.height();
                let rgba = img.rgba().to_vec();
                let rgba_img = image::RgbaImage::from_raw(width, height, rgba)
                    .ok_or_else(|| "Invalid RGBA image dimensions".to_string())?;
                let mut buf = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(rgba_img)
                    .write_to(&mut buf, ImageFormat::Png)
                    .map_err(|e| format!("PNG encode failed: {e}"))?;
                Ok(buf.into_inner())
            });

            let res = tokio::select! {
                _ = wait_cancelled(cancel_rx) => return ClipboardReadOutcome::Cancelled,
                r = tokio::time::timeout(remaining, task) => r,
            };

            match res {
                Ok(Ok(Ok(bytes))) if !bytes.is_empty() => {
                    return ClipboardReadOutcome::Captured(bytes);
                }
                Ok(Ok(Ok(_))) => {
                    if attempt == 3 {
                        errors.push("clipboard image was empty".to_string());
                    }
                }
                Ok(Ok(Err(e))) => {
                    if attempt == 3 {
                        errors.push(format!("clipboard manager: {e}"));
                    }
                }
                Ok(Err(e)) => {
                    errors.push(format!("clipboard worker failed: {e}"));
                    break;
                }
                Err(_) => {
                    errors.push("built-in clipboard read timed out".to_string());
                    break;
                }
            }

            let delay = Duration::from_millis(80).min(deadline.saturating_duration_since(Instant::now()));
            if !delay.is_zero() {
                tokio::select! {
                    _ = wait_cancelled(cancel_rx) => return ClipboardReadOutcome::Cancelled,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }

    ClipboardReadOutcome::Failed(format!(
        "Screenshot copied to clipboard, but failed reading PNG from Wayland clipboard ({}). Install wl-clipboard (wl-paste) or press Enter/Space to save.",
        errors.join("; ")
    ))
}

#[cfg(target_os = "linux")]
async fn capture_via_niri(
    app: Option<&tauri::AppHandle>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> WaylandBackendOutcome {
    if *cancel_rx.borrow() {
        return WaylandBackendOutcome::Cancelled;
    }

    let niri_socket_set = std::env::var_os("NIRI_SOCKET")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !niri_socket_set {
        return WaylandBackendOutcome::Unavailable("NIRI_SOCKET is not set".to_string());
    }
    let Some(niri) = find_in_path("niri") else {
        return WaylandBackendOutcome::Unavailable("niri binary not found in PATH".to_string());
    };

    let tmp_base = std::env::temp_dir();
    let abs_tmp_dir = if tmp_base.is_absolute() {
        tmp_base
    } else {
        PathBuf::from("/tmp")
    };
    let tmp_path = abs_tmp_dir.join(format!("snipmath-niri-{}.png", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_file(&tmp_path);

    // Subscribe to niri's JSON event-stream BEFORE triggering screenshot so we never miss ScreenshotCaptured.
    let mut event_child = tokio::process::Command::new(&niri)
        .args(["msg", "--json", "event-stream"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok();

    let mut event_lines = event_child
        .as_mut()
        .and_then(|c| c.stdout.take())
        .map(|stdout| BufReader::new(stdout).lines());

    // Wait briefly for the initial state snapshot line so the IPC subscription is established.
    if let Some(lines) = event_lines.as_mut() {
        let ready = tokio::select! {
            _ = wait_cancelled(cancel_rx) => {
                drop(event_child);
                return WaylandBackendOutcome::Cancelled;
            }
            res = tokio::time::timeout(Duration::from_millis(150), lines.next_line()) => res,
        };
        if matches!(ready, Ok(Ok(None)) | Ok(Err(_))) {
            event_lines = None;
        }
    }

    let action_child = match tokio::process::Command::new(&niri)
        .args(["msg", "action", "screenshot", "--show-pointer", "false", "--path"])
        .arg(&tmp_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            drop(event_child);
            return WaylandBackendOutcome::Unavailable(format!(
                "Failed invoking niri screenshot action: {e}"
            ));
        }
    };

    let out = tokio::select! {
        _ = wait_cancelled(cancel_rx) => {
            drop(event_child);
            let _ = std::fs::remove_file(&tmp_path);
            return WaylandBackendOutcome::Cancelled;
        }
        res = tokio::time::timeout(Duration::from_secs(5), action_child.wait_with_output()) => match res {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                drop(event_child);
                let _ = std::fs::remove_file(&tmp_path);
                return WaylandBackendOutcome::Unavailable(format!(
                    "Failed waiting for niri screenshot action: {e}"
                ));
            }
            Err(_) => {
                drop(event_child);
                let _ = std::fs::remove_file(&tmp_path);
                return WaylandBackendOutcome::Unavailable(
                    "Timed out invoking niri screenshot action".to_string(),
                );
            }
        }
    };

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        drop(event_child);
        let _ = std::fs::remove_file(&tmp_path);
        return WaylandBackendOutcome::Unavailable(format!(
            "niri screenshot command failed: {}",
            stderr.trim()
        ));
    }

    // Wait up to 20 seconds for either disk write, ScreenshotCaptured event, or preemption cancellation.
    let timeout = tokio::time::sleep(Duration::from_secs(20));
    tokio::pin!(timeout);
    let mut poll_tick = tokio::time::interval(Duration::from_millis(100));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let captured_event: Option<NiriScreenshotTarget> = loop {
        tokio::select! {
            _ = wait_cancelled(cancel_rx) => {
                drop(event_child);
                let _ = std::fs::remove_file(&tmp_path);
                return WaylandBackendOutcome::Cancelled;
            }
            _ = &mut timeout => {
                drop(event_child);
                let _ = std::fs::remove_file(&tmp_path);
                return WaylandBackendOutcome::Cancelled;
            }
            _ = poll_tick.tick() => {
                if let Ok(bytes) = std::fs::read(&tmp_path) {
                    if png_looks_complete(&bytes) {
                        drop(event_child);
                        let _ = std::fs::remove_file(&tmp_path);
                        return WaylandBackendOutcome::Captured(bytes);
                    }
                }
            }
            line_res = async {
                match event_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => {
                match line_res {
                    Ok(Some(line)) => {
                        if let Some(target) = parse_niri_screenshot_event(&line) {
                            break Some(target);
                        }
                    }
                    Ok(None) | Err(_) => {
                        event_lines = None;
                    }
                }
            }
        }
    };

    // We received ScreenshotCaptured; stop streaming events immediately.
    drop(event_lines);
    drop(event_child);

    let Some(target) = captured_event else {
        let _ = std::fs::remove_file(&tmp_path);
        return WaylandBackendOutcome::Cancelled;
    };

    match target {
        NiriScreenshotTarget::Disk(reported_path) => {
            let read_path = reported_path.as_deref().unwrap_or(tmp_path.as_path());
            let outcome = wait_for_png_file(read_path, Duration::from_millis(2500), cancel_rx).await;
            let _ = std::fs::remove_file(&tmp_path);
            match outcome {
                FileWaitOutcome::Ready(bytes) => WaylandBackendOutcome::Captured(bytes),
                FileWaitOutcome::Cancelled => WaylandBackendOutcome::Cancelled,
                FileWaitOutcome::NotReady => {
                    // Fallback to clipboard in case disk file was not written.
                    match read_wayland_clipboard_png(app, cancel_rx).await {
                        ClipboardReadOutcome::Captured(bytes) => WaylandBackendOutcome::Captured(bytes),
                        ClipboardReadOutcome::Cancelled => WaylandBackendOutcome::Cancelled,
                        ClipboardReadOutcome::Failed(err) => WaylandBackendOutcome::Failed(err),
                    }
                }
            }
        }
        NiriScreenshotTarget::ClipboardOnly => {
            let _ = std::fs::remove_file(&tmp_path);
            match read_wayland_clipboard_png(app, cancel_rx).await {
                ClipboardReadOutcome::Captured(bytes) => WaylandBackendOutcome::Captured(bytes),
                ClipboardReadOutcome::Cancelled => WaylandBackendOutcome::Cancelled,
                ClipboardReadOutcome::Failed(err) => WaylandBackendOutcome::Failed(err),
            }
        }
        NiriScreenshotTarget::Unknown => {
            // Check tmp_path briefly (~400ms); if it doesn't appear, treat as clipboard-only (Ctrl+C).
            match wait_for_png_file(&tmp_path, Duration::from_millis(400), cancel_rx).await {
                FileWaitOutcome::Ready(bytes) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    WaylandBackendOutcome::Captured(bytes)
                }
                FileWaitOutcome::Cancelled => {
                    let _ = std::fs::remove_file(&tmp_path);
                    WaylandBackendOutcome::Cancelled
                }
                FileWaitOutcome::NotReady => {
                    if tmp_path.exists() {
                        let outcome =
                            wait_for_png_file(&tmp_path, Duration::from_millis(2500), cancel_rx)
                                .await;
                        let _ = std::fs::remove_file(&tmp_path);
                        match outcome {
                            FileWaitOutcome::Ready(bytes) => {
                                return WaylandBackendOutcome::Captured(bytes);
                            }
                            FileWaitOutcome::Cancelled => {
                                return WaylandBackendOutcome::Cancelled;
                            }
                            FileWaitOutcome::NotReady => {}
                        }
                    }
                    let _ = std::fs::remove_file(&tmp_path);
                    match read_wayland_clipboard_png(app, cancel_rx).await {
                        ClipboardReadOutcome::Captured(bytes) => {
                            WaylandBackendOutcome::Captured(bytes)
                        }
                        ClipboardReadOutcome::Cancelled => WaylandBackendOutcome::Cancelled,
                        ClipboardReadOutcome::Failed(err) => WaylandBackendOutcome::Failed(err),
                    }
                }
            }
        }
    }
}

/// Layered interactive capture on Linux Wayland:
/// - On `niri` (`NIRI_SOCKET` set & `niri` on PATH): `niri` -> `xdg-desktop-portal` -> `slurp`+`grim`
/// - On other Wayland compositors (GNOME, KDE, Hyprland, Sway, etc.): `xdg-desktop-portal` -> `slurp`+`grim` -> `niri`
#[cfg(target_os = "linux")]
pub async fn capture_interactive_wayland(
    app: Option<&tauri::AppHandle>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<CaptureOutcome, String> {
    let niri_socket = std::env::var("NIRI_SOCKET").ok();
    let order = wayland_backend_order(niri_socket.as_deref(), find_in_path("niri").is_some());
    let mut errors = Vec::new();

    for backend in order {
        if *cancel_rx.borrow() {
            return Ok(CaptureOutcome::Cancelled);
        }

        let (label, outcome) = match backend {
            WaylandBackendKind::Niri => ("niri", capture_via_niri(app, cancel_rx).await),
            WaylandBackendKind::Portal => ("portal", capture_via_portal(cancel_rx).await),
            WaylandBackendKind::SlurpGrim => {
                ("slurp+grim", capture_via_slurp_grim(cancel_rx).await)
            }
        };

        match outcome {
            WaylandBackendOutcome::Captured(bytes) => return Ok(CaptureOutcome::Captured(bytes)),
            WaylandBackendOutcome::Cancelled => return Ok(CaptureOutcome::Cancelled),
            WaylandBackendOutcome::Failed(err) => return Err(err),
            WaylandBackendOutcome::Unavailable(reason) => {
                eprintln!("[snipmath] Wayland {label} capture unavailable ({reason}), trying fallbacks");
                errors.push(format!("{label}: {reason}"));
            }
        }
    }

    Err(format!(
        "Wayland screen capture unavailable (install xdg-desktop-portal screenshot backend or slurp+grim). Details: {}",
        errors.join("; ")
    ))
}

#[cfg(target_os = "macos")]
pub async fn capture_interactive_macos(
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<CaptureOutcome, String> {
    if *cancel_rx.borrow() {
        return Ok(CaptureOutcome::Cancelled);
    }

    let tmp = std::env::temp_dir().join(format!("snipmath-{}.png", uuid::Uuid::new_v4()));
    let mut child = tokio::process::Command::new("/usr/sbin/screencapture")
        .arg("-i")
        .arg("-x")
        .arg("-t")
        .arg("png")
        .arg(&tmp)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed launching screencapture: {e}"))?;

    let status = tokio::select! {
        _ = wait_cancelled(cancel_rx) => {
            drop(child);
            let _ = std::fs::remove_file(&tmp);
            return Ok(CaptureOutcome::Cancelled);
        }
        res = child.wait() => res.map_err(|e| format!("Failed waiting for screencapture: {e}"))?,
    };

    if !status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        return Ok(CaptureOutcome::Cancelled);
    }

    let bytes = std::fs::read(&tmp).map_err(|e| format!("Failed reading capture: {e}"))?;
    let _ = std::fs::remove_file(&tmp);
    Ok(CaptureOutcome::Captured(bytes))
}

#[allow(dead_code)]
pub fn capture_primary_screen_snapshot() -> Result<ScreenSnapshot, String> {
    let monitors = xcap::Monitor::all().map_err(|e| format!("Monitor enumeration failed: {e}"))?;
    let mut fallback = None;
    let mut primary = None;
    for m in monitors {
        if m.is_primary().unwrap_or(false) {
            primary = Some(m);
            break;
        }
        if fallback.is_none() {
            fallback = Some(m);
        }
    }
    let monitor = primary
        .or(fallback)
        .ok_or_else(|| "No monitor found.".to_string())?;

    let rgba = monitor
        .capture_image()
        .map_err(|e| format!("Screen capture failed: {e}"))?;
    let width = rgba.width();
    let height = rgba.height();

    let dyn_img = image::DynamicImage::ImageRgba8(rgba);
    let mut buf = Cursor::new(Vec::new());
    dyn_img
        .write_to(&mut buf, ImageFormat::Png)
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    Ok(ScreenSnapshot {
        image_b64: B64.encode(buf.into_inner()),
        width,
        height,
    })
}

pub fn crop_snapshot_b64(
    image_b64: &str,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let bytes = B64
        .decode(image_b64)
        .map_err(|e| format!("Invalid snapshot base64: {e}"))?;
    let img =
        image::load_from_memory(&bytes).map_err(|e| format!("Invalid snapshot image: {e}"))?;

    let clamped_x = x.min(img.width().saturating_sub(1));
    let clamped_y = y.min(img.height().saturating_sub(1));
    let clamped_w = width.max(4).min(img.width().saturating_sub(clamped_x));
    let clamped_h = height.max(4).min(img.height().saturating_sub(clamped_y));

    let cropped = img.crop_imm(clamped_x, clamped_y, clamped_w, clamped_h);
    let mut buf = Cursor::new(Vec::new());
    cropped
        .write_to(&mut buf, ImageFormat::Png)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(buf.into_inner())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn wayland_detection_handles_missing_and_blank_values() {
        assert!(is_wayland_from_env(Some("wayland-1")));
        assert!(is_wayland_from_env(Some("wayland-0")));
        assert!(!is_wayland_from_env(Some("")));
        assert!(!is_wayland_from_env(Some("   ")));
        assert!(!is_wayland_from_env(None));
    }

    #[test]
    fn decode_file_uri_handles_spaces_utf8_and_localhost() {
        assert_eq!(
            decode_file_uri("file:///home/kana/Pictures/Screenshot%20from%202026-12-05.png")
                .unwrap(),
            Path::new("/home/kana/Pictures/Screenshot from 2026-12-05.png")
        );
        assert_eq!(
            decode_file_uri("file://localhost/tmp/test%2B1.png").unwrap(),
            Path::new("/tmp/test+1.png")
        );
        // UTF-8 percent-encoded "π.png" (%CF%80)
        assert_eq!(
            decode_file_uri("file:///tmp/%CF%80.png").unwrap(),
            Path::new("/tmp/π.png")
        );
        assert_eq!(
            decode_file_uri("file:///tmp/shot.png?foo=1#bar").unwrap(),
            Path::new("/tmp/shot.png")
        );
    }

    #[test]
    fn decode_file_uri_rejects_invalid_inputs() {
        assert!(decode_file_uri("https://example.com/a.png").is_err());
        assert!(decode_file_uri("file://remote-host/tmp/a.png").is_err());
        assert!(decode_file_uri("file:///tmp/bad%2").is_err());
        assert!(decode_file_uri("file:///tmp/bad%ZZ.png").is_err());
    }

    #[test]
    fn png_completeness_check_detects_header_and_iend() {
        let mut valid = Vec::new();
        valid.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        valid.extend_from_slice(b"\x00\x00\x00\x00IEND\xaeB`\x82");
        assert!(png_looks_complete(&valid));
        assert!(!png_looks_complete(b"\x89PNG\r\n\x1a\npartial"));
        assert!(!png_looks_complete(b"not a png"));
    }

    #[test]
    fn parse_niri_screenshot_event_handles_all_schema_variants() {
        assert_eq!(
            parse_niri_screenshot_event(r#"{"ScreenshotCaptured":{"path":"/tmp/snipmath-niri-1.png"}}"#),
            Some(NiriScreenshotTarget::Disk(Some(PathBuf::from(
                "/tmp/snipmath-niri-1.png"
            ))))
        );
        assert_eq!(
            parse_niri_screenshot_event(r#"{"ScreenshotCaptured":{"path":null}}"#),
            Some(NiriScreenshotTarget::ClipboardOnly)
        );
        assert_eq!(
            parse_niri_screenshot_event(r#"{"ScreenshotCaptured":{"write_to_disk":true}}"#),
            Some(NiriScreenshotTarget::Disk(None))
        );
        assert_eq!(
            parse_niri_screenshot_event(r#"{"ScreenshotCaptured":{"write_to_disk":false}}"#),
            Some(NiriScreenshotTarget::ClipboardOnly)
        );
        assert_eq!(
            parse_niri_screenshot_event(
                r#"{"ScreenshotCaptured":{"write_to_disk":true,"path":"/tmp/shot.png"}}"#
            ),
            Some(NiriScreenshotTarget::Disk(Some(PathBuf::from(
                "/tmp/shot.png"
            ))))
        );
        assert_eq!(
            parse_niri_screenshot_event(r#"{"ScreenshotCaptured":{}}"#),
            Some(NiriScreenshotTarget::Unknown)
        );
        assert_eq!(
            parse_niri_screenshot_event(r#"{"ScreenshotCaptured":null}"#),
            Some(NiriScreenshotTarget::Unknown)
        );
    }

    #[test]
    fn parse_niri_screenshot_event_ignores_unrelated_and_malformed_lines() {
        assert_eq!(
            parse_niri_screenshot_event(r#"{"WorkspacesChanged":{"workspaces":[]}}"#),
            None
        );
        assert_eq!(
            parse_niri_screenshot_event(r#"{"OverviewOpenedOrClosed":{"is_open":false}}"#),
            None
        );
        assert_eq!(parse_niri_screenshot_event(""), None);
        assert_eq!(parse_niri_screenshot_event("   "), None);
        assert_eq!(parse_niri_screenshot_event("{not valid json"), None);
        assert_eq!(parse_niri_screenshot_event("42"), None);
    }

    #[test]
    fn wayland_backend_order_prioritizes_niri_only_when_socket_and_binary_present() {
        assert_eq!(
            wayland_backend_order(Some("/run/user/1000/niri.wayland-1.sock"), true),
            [
                WaylandBackendKind::Niri,
                WaylandBackendKind::Portal,
                WaylandBackendKind::SlurpGrim,
            ]
        );
        assert_eq!(
            wayland_backend_order(None, true),
            [
                WaylandBackendKind::Portal,
                WaylandBackendKind::SlurpGrim,
                WaylandBackendKind::Niri,
            ]
        );
        assert_eq!(
            wayland_backend_order(Some("   "), true),
            [
                WaylandBackendKind::Portal,
                WaylandBackendKind::SlurpGrim,
                WaylandBackendKind::Niri,
            ]
        );
        assert_eq!(
            wayland_backend_order(Some("/run/user/1000/niri.wayland-1.sock"), false),
            [
                WaylandBackendKind::Portal,
                WaylandBackendKind::SlurpGrim,
                WaylandBackendKind::Niri,
            ]
        );
    }
}
