use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::UnixListener;

pub const CLI_USAGE: &str = "\
Usage: snipmath [OPTION]

Options:
      --snip            Capture a screen region using the default OCR mode
      --snip-formula    Capture a screen region in formula-only OCR mode
      --toggle          Show or hide the SnipMath window
      --ocr <PATH>      Run OCR directly on an image file
  -h, --help            Print this help message and exit

With no options, launches SnipMath or focuses the running instance.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum IpcCommand {
    Snip {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
    },
    Toggle,
    Show,
    Ocr {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Command(IpcCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl IpcResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcSendResult {
    Sent(IpcResponse),
    NotRunning,
}

/// Parse CLI arguments (excluding argv[0]) relative to `cwd`.
pub fn parse_cli_args<I, S>(args: I, cwd: &Path) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut iter = args.into_iter().map(Into::into);
    let Some(first) = iter.next() else {
        return Ok(CliAction::Command(IpcCommand::Show));
    };

    let first_str = first.to_string_lossy();
    let action = match first_str.as_ref() {
        "-h" | "--help" => return Ok(CliAction::Help),
        "--snip" => CliAction::Command(IpcCommand::Snip { mode: None }),
        "--snip-formula" => CliAction::Command(IpcCommand::Snip {
            mode: Some("formula".to_string()),
        }),
        "--toggle" => CliAction::Command(IpcCommand::Toggle),
        "--ocr" => {
            let Some(path_arg) = iter.next() else {
                return Err(
                    "Missing image path for --ocr.\nUsage: snipmath --ocr <PATH>".to_string(),
                );
            };
            if path_arg.is_empty() {
                return Err(
                    "Missing image path for --ocr.\nUsage: snipmath --ocr <PATH>".to_string(),
                );
            }
            let resolved = resolve_path(Path::new(&path_arg), cwd)?;
            CliAction::Command(IpcCommand::Ocr { path: resolved })
        }
        other if other.starts_with("--ocr=") => {
            let raw = &other["--ocr=".len()..];
            if raw.is_empty() {
                return Err(
                    "Missing image path for --ocr.\nUsage: snipmath --ocr <PATH>".to_string(),
                );
            }
            let resolved = resolve_path(Path::new(raw), cwd)?;
            CliAction::Command(IpcCommand::Ocr { path: resolved })
        }
        other => {
            return Err(format!("Unknown argument: {other}\n\n{CLI_USAGE}"));
        }
    };

    if let Some(extra) = iter.next() {
        return Err(format!(
            "Unexpected extra argument: {}\n\n{CLI_USAGE}",
            extra.to_string_lossy()
        ));
    }

    Ok(action)
}

fn resolve_path(path: &Path, cwd: &Path) -> Result<String, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let normalized = fs::canonicalize(&abs).unwrap_or(abs);
    normalized
        .into_os_string()
        .into_string()
        .map_err(|_| "Image path is not valid UTF-8.".to_string())
}

/// Validate command preconditions before forwarding over IPC or starting the app.
pub fn validate_command(cmd: &IpcCommand) -> Result<(), String> {
    if let IpcCommand::Ocr { path } = cmd {
        let p = Path::new(path);
        if !p.exists() {
            return Err(format!("Image file not found: {path}"));
        }
        if !p.is_file() {
            return Err(format!("Path is not a regular file: {path}"));
        }
    }
    Ok(())
}

fn current_uid() -> u32 {
    fs::metadata("/proc/self")
        .map(|m| m.uid())
        .ok()
        .or_else(|| {
            std::env::var("UID")
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
        })
        .unwrap_or(0)
}

pub fn socket_path_from(xdg_runtime_dir: Option<&OsStr>, uid: u32) -> PathBuf {
    if let Some(dir) = xdg_runtime_dir {
        if !dir.is_empty() && !dir.to_string_lossy().trim().is_empty() {
            return PathBuf::from(dir).join("snipmath.sock");
        }
    }
    PathBuf::from(format!("/tmp/snipmath-{uid}.sock"))
}

pub fn socket_path() -> PathBuf {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR");
    socket_path_from(xdg.as_deref(), current_uid())
}

fn is_socket_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

pub fn remove_stale_socket(path: &Path) {
    if is_socket_file(path) {
        let _ = fs::remove_file(path);
    }
}

/// Synchronously send a command to an already-running SnipMath instance.
/// Designed to run before initializing Tauri/WebKitGTK so hotkey invocation takes ~1 ms.
pub fn send_command(path: &Path, cmd: &IpcCommand) -> Result<IpcSendResult, String> {
    let mut stream = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            if err.kind() == ErrorKind::ConnectionRefused {
                remove_stale_socket(path);
            }
            return Ok(IpcSendResult::NotRunning);
        }
        Err(err) => {
            return Err(format!(
                "Failed connecting to SnipMath socket {}: {err}",
                path.display()
            ));
        }
    };

    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

    let mut payload =
        serde_json::to_string(cmd).map_err(|e| format!("Failed encoding IPC command: {e}"))?;
    payload.push('\n');

    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("Failed sending IPC command: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("Failed reading IPC acknowledgement: {e}"))?;
    if n == 0 {
        return Err("SnipMath instance closed IPC connection without acknowledgement.".to_string());
    }

    let resp: IpcResponse = serde_json::from_str(line.trim())
        .map_err(|e| format!("Invalid IPC acknowledgement: {e}"))?;
    Ok(IpcSendResult::Sent(resp))
}

/// Bind the Unix domain socket listener with `0o600` permissions, removing any stale socket.
pub fn bind_listener(path: &Path) -> Result<UnixListener, String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating socket directory {}: {e}", parent.display()))?;
        }
    }

    if path.exists() || fs::symlink_metadata(path).is_ok() {
        match UnixStream::connect(path) {
            Ok(_) => {
                return Err(format!(
                    "Another SnipMath instance is already listening on {}",
                    path.display()
                ));
            }
            Err(err) if matches!(err.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => {
                remove_stale_socket(path);
            }
            Err(err) => {
                return Err(format!(
                    "Existing path {} cannot be replaced safely: {err}",
                    path.display()
                ));
            }
        }
    }

    let std_listener = StdUnixListener::bind(path)
        .map_err(|e| format!("Failed binding IPC socket {}: {e}", path.display()))?;

    let _ = fs::set_permissions(path, Permissions::from_mode(0o600));

    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("Failed configuring IPC socket nonblocking mode: {e}"))?;

    UnixListener::from_std(std_listener)
        .map_err(|e| format!("Failed registering IPC socket with Tokio: {e}"))
}

/// Serve incoming IPC commands on `listener`, invoking `handler` for each parsed command.
pub async fn serve_listener<F>(listener: UnixListener, handler: F)
where
    F: Fn(IpcCommand) -> IpcResponse + Send + Sync + 'static,
{
    let handler = std::sync::Arc::new(handler);
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("[snipmath] IPC accept error: {err}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };

        let handler = handler.clone();
        tokio::spawn(async move {
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = TokioBufReader::new(read_half);
            let mut line = String::new();

            let read_res = tokio::time::timeout(Duration::from_secs(2), async {
                let mut total = 0usize;
                loop {
                    let mut buf = Vec::new();
                    let n = reader.read_until(b'\n', &mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    total += n;
                    if total > 64 * 1024 {
                        return Err(std::io::Error::new(
                            ErrorKind::InvalidData,
                            "IPC message exceeds 64 KiB limit",
                        ));
                    }
                    let chunk = String::from_utf8(buf).map_err(|_| {
                        std::io::Error::new(ErrorKind::InvalidData, "IPC message is not UTF-8")
                    })?;
                    line.push_str(&chunk);
                    if line.ends_with('\n') {
                        break;
                    }
                }
                Ok::<(), std::io::Error>(())
            })
            .await;

            let resp = match read_res {
                Ok(Ok(())) => match serde_json::from_str::<IpcCommand>(line.trim()) {
                    Ok(cmd) => handler(cmd),
                    Err(e) => IpcResponse::err(format!("Invalid IPC command: {e}")),
                },
                Ok(Err(e)) => IpcResponse::err(format!("IPC read error: {e}")),
                Err(_) => IpcResponse::err("IPC read timed out"),
            };

            if let Ok(mut encoded) = serde_json::to_string(&resp) {
                encoded.push('\n');
                let _ = write_half.write_all(encoded.as_bytes()).await;
                let _ = write_half.flush().await;
            }
        });
    }
}

pub fn cleanup_socket(path: &Path) {
    remove_stale_socket(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn parse_no_args_returns_show() {
        let cwd = Path::new("/home/user/work");
        let res = parse_cli_args(Vec::<&str>::new(), cwd).unwrap();
        assert_eq!(res, CliAction::Command(IpcCommand::Show));
    }

    #[test]
    fn parse_help_flags() {
        let cwd = Path::new("/tmp");
        assert_eq!(parse_cli_args(["-h"], cwd).unwrap(), CliAction::Help);
        assert_eq!(parse_cli_args(["--help"], cwd).unwrap(), CliAction::Help);
    }

    #[test]
    fn parse_snip_and_toggle_flags() {
        let cwd = Path::new("/tmp");
        assert_eq!(
            parse_cli_args(["--snip"], cwd).unwrap(),
            CliAction::Command(IpcCommand::Snip { mode: None })
        );
        assert_eq!(
            parse_cli_args(["--snip-formula"], cwd).unwrap(),
            CliAction::Command(IpcCommand::Snip {
                mode: Some("formula".to_string())
            })
        );
        assert_eq!(
            parse_cli_args(["--toggle"], cwd).unwrap(),
            CliAction::Command(IpcCommand::Toggle)
        );
    }

    #[test]
    fn parse_ocr_resolves_relative_path_against_cwd() {
        let cwd = Path::new("/tmp/snipmath-test-cwd");
        let res = parse_cli_args(["--ocr", "shots/eq.png"], cwd).unwrap();
        assert_eq!(
            res,
            CliAction::Command(IpcCommand::Ocr {
                path: "/tmp/snipmath-test-cwd/shots/eq.png".to_string()
            })
        );

        let res_eq = parse_cli_args(["--ocr=formula.png"], cwd).unwrap();
        assert_eq!(
            res_eq,
            CliAction::Command(IpcCommand::Ocr {
                path: "/tmp/snipmath-test-cwd/formula.png".to_string()
            })
        );
    }

    #[test]
    fn parse_ocr_missing_path_fails_cleanly() {
        let cwd = Path::new("/tmp");
        assert!(parse_cli_args(["--ocr"], cwd).is_err());
        assert!(parse_cli_args(["--ocr="], cwd).is_err());
    }

    #[test]
    fn parse_unknown_or_extra_args_fail() {
        let cwd = Path::new("/tmp");
        assert!(parse_cli_args(["--bogus"], cwd).is_err());
        assert!(parse_cli_args(["--snip", "--toggle"], cwd).is_err());
    }

    #[test]
    fn socket_path_prefers_xdg_runtime_dir_and_falls_back_to_tmp_uid() {
        assert_eq!(
            socket_path_from(Some(OsStr::new("/run/user/1000")), 1000),
            PathBuf::from("/run/user/1000/snipmath.sock")
        );
        assert_eq!(
            socket_path_from(Some(OsStr::new("")), 1000),
            PathBuf::from("/tmp/snipmath-1000.sock")
        );
        assert_eq!(
            socket_path_from(None, 4242),
            PathBuf::from("/tmp/snipmath-4242.sock")
        );
    }

    #[tokio::test]
    async fn unix_socket_round_trip_and_stale_socket_recovery() {
        let dir = std::env::temp_dir().join(format!("snipmath-ipc-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("snipmath.sock");

        // 1. Missing socket reports NotRunning.
        assert_eq!(
            send_command(&sock, &IpcCommand::Show).unwrap(),
            IpcSendResult::NotRunning
        );

        // 2. Stale socket (bound then dropped without unlink) is cleaned up cleanly.
        {
            let _stale = StdUnixListener::bind(&sock).unwrap();
        }
        assert!(sock.exists());
        assert_eq!(
            send_command(&sock, &IpcCommand::Toggle).unwrap(),
            IpcSendResult::NotRunning
        );
        assert!(!sock.exists());

        // 3. Stale socket is also replaced by bind_listener and permissions set to 0o600.
        {
            let _stale = StdUnixListener::bind(&sock).unwrap();
        }
        let listener = bind_listener(&sock).unwrap();
        let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let (tx, rx) = mpsc::channel();
        let server = tokio::spawn(serve_listener(listener, move |cmd| {
            let _ = tx.send(cmd);
            IpcResponse::ok()
        }));

        let sent_cmd = IpcCommand::Snip {
            mode: Some("formula".to_string()),
        };
        let sock_clone = sock.clone();
        let sent_clone = sent_cmd.clone();
        let client_res = tokio::task::spawn_blocking(move || send_command(&sock_clone, &sent_clone))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(client_res, IpcSendResult::Sent(IpcResponse::ok()));

        let received = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received, sent_cmd);

        server.abort();
        cleanup_socket(&sock);
        assert!(!sock.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
