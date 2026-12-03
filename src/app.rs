//! Cross-platform single-instance IPC & app launcher (Unix socket on Linux,
//! localhost TCP port file on Windows/macOS) — zero `kitty` or external daemon required.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::tray::CraftTrayStatus;

#[cfg(unix)]
pub fn default_control_socket() -> PathBuf {
    if let Ok(rt) = env::var("XDG_RUNTIME_DIR")
        && !rt.trim().is_empty()
    {
        return PathBuf::from(rt.trim()).join("poe-craft.sock");
    }
    #[cfg(target_os = "linux")]
    let uid = unsafe { libc::getuid() };
    #[cfg(not(target_os = "linux"))]
    let uid = 0u32;
    PathBuf::from(format!("/tmp/poe-craft-{uid}.sock"))
}

#[cfg(not(unix))]
pub fn default_control_socket() -> PathBuf {
    crate::config::default_config_dir().join("ipc.port")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HudStatusUpdate {
    pub pid: Option<u32>,
    pub status: CraftTrayStatus,
    pub summary: String,
    pub rolls: usize,
    #[serde(default)]
    pub closed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Show,
    Hide,
    Toggle,
    TriggerF7,
    ResizeHud {
        width: i32,
        height: i32,
        x: i32,
        y: i32,
    },
    Quit,
    Status(HudStatusUpdate),
    Ping,
}

/// Send an IPC command to a running single-instance `poe-craft` GUI.
pub fn send_ipc(endpoint: &Path, req: &IpcRequest) -> Result<bool, String> {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let mut stream = match UnixStream::connect(endpoint) {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
        let mut payload =
            serde_json::to_string(req).map_err(|e| format!("IPC encode error: {e}"))?;
        payload.push('\n');
        if stream.write_all(payload.as_bytes()).is_err() {
            return Ok(false);
        }
        let _ = stream.flush();
        let mut reply = String::new();
        let mut reader = BufReader::new(stream);
        let _ = reader.read_line(&mut reply);
        Ok(reply.trim() == "ok" || !reply.trim().is_empty())
    }

    #[cfg(not(unix))]
    {
        use std::net::TcpStream;
        let Ok(port_s) = fs::read_to_string(endpoint) else {
            return Ok(false);
        };
        let Ok(port) = port_s.trim().parse::<u16>() else {
            return Ok(false);
        };
        let mut stream = match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
        let mut payload =
            serde_json::to_string(req).map_err(|e| format!("IPC encode error: {e}"))?;
        payload.push('\n');
        if stream.write_all(payload.as_bytes()).is_err() {
            return Ok(false);
        }
        let _ = stream.flush();
        let mut reply = String::new();
        let mut reader = BufReader::new(stream);
        let _ = reader.read_line(&mut reply);
        Ok(reply.trim() == "ok" || !reply.trim().is_empty())
    }
}

pub fn send_ipc_best_effort(endpoint: &Path, req: &IpcRequest) {
    let _ = send_ipc(endpoint, req);
}

pub fn cleanup_ipc_endpoint() {
    let ep = default_control_socket();
    let _ = fs::remove_file(ep);
}

/// Start a background single-instance IPC listener feeding incoming requests to `on_request`.
pub fn start_single_instance_listener<F>(stop: Arc<AtomicBool>, on_request: F)
where
    F: Fn(IpcRequest) + Send + 'static,
{
    let ep = default_control_socket();

    #[cfg(unix)]
    {
        use std::os::unix::net::UnixListener;
        let _ = fs::remove_file(&ep);
        let Ok(listener) = UnixListener::bind(&ep) else {
            return;
        };
        let _ = listener.set_nonblocking(true);
        let _ = thread::Builder::new()
            .name("poe-craft-ipc".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                            let mut line = String::new();
                            let mut reader = BufReader::new(&stream);
                            if reader.read_line(&mut line).is_ok()
                                && let Ok(req) = serde_json::from_str::<IpcRequest>(line.trim())
                            {
                                let is_quit = matches!(req, IpcRequest::Quit);
                                if !matches!(req, IpcRequest::Ping) {
                                    on_request(req);
                                }
                                let _ = stream.write_all(b"ok\n");
                                if is_quit {
                                    break;
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(30));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                let _ = fs::remove_file(&ep);
            });
    }

    #[cfg(not(unix))]
    {
        use std::net::TcpListener;
        let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else {
            return;
        };
        let Ok(addr) = listener.local_addr() else {
            return;
        };
        if let Some(parent) = ep.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&ep, addr.port().to_string());
        let _ = listener.set_nonblocking(true);
        let _ = thread::Builder::new()
            .name("poe-craft-ipc".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                            let mut line = String::new();
                            let mut reader = BufReader::new(&stream);
                            if reader.read_line(&mut line).is_ok()
                                && let Ok(req) = serde_json::from_str::<IpcRequest>(line.trim())
                            {
                                let is_quit = matches!(req, IpcRequest::Quit);
                                if !matches!(req, IpcRequest::Ping) {
                                    on_request(req);
                                }
                                let _ = stream.write_all(b"ok\n");
                                if is_quit {
                                    break;
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(30));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                let _ = fs::remove_file(&ep);
            });
    }
}

/// Spawn the standalone native GUI process detached from the calling shell/hotkey.
pub fn spawn_detached_gui(profile: &str, start_hidden: bool) -> Result<(), String> {
    let exe = env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(String::from))
        .unwrap_or_else(|| "poe-craft".into());

    let mut gui_args = vec!["gui".to_string()];
    if profile != "default" {
        gui_args.push("--profile".into());
        gui_args.push(profile.into());
    }
    if start_hidden {
        gui_args.push("--hidden".into());
    }

    #[cfg(target_os = "linux")]
    {
        if crate::clipboard::which("setsid").is_some() {
            let mut args = vec!["-f".to_string(), exe];
            args.extend(gui_args);
            Command::new("setsid")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| format!("Failed to launch poe-craft GUI: {e}"))?;
            return Ok(());
        }
    }

    Command::new(&exe)
        .args(&gui_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch poe-craft GUI: {e}"))?;
    Ok(())
}

/// Launch/focus or toggle the single-instance native GUI app.
pub fn launch_or_control(profile: &str, toggle: bool) -> i32 {
    let ep = default_control_socket();
    let req = if toggle {
        IpcRequest::Toggle
    } else {
        IpcRequest::Show
    };
    if matches!(send_ipc(&ep, &req), Ok(true)) {
        return 0;
    }
    match spawn_detached_gui(profile, false) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("poe-craft: {e}");
            1
        }
    }
}
