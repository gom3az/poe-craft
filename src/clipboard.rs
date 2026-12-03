//! Cross-platform native clipboard helper (via `arboard`: Win32, Wayland data-control,
//! X11, macOS) with sentinel-based copy polling and optional Linux CLI fallback.

use std::env;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn which(bin: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardBackend {
    Native,
    #[cfg(target_os = "linux")]
    WaylandCli,
    #[cfg(target_os = "linux")]
    XclipCli,
}

impl ClipboardBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            ClipboardBackend::Native => "native (arboard)",
            #[cfg(target_os = "linux")]
            ClipboardBackend::WaylandCli => "wayland (wl-clipboard fallback)",
            #[cfg(target_os = "linux")]
            ClipboardBackend::XclipCli => "xclip (fallback)",
        }
    }
}

pub trait ClipboardLike {
    fn copy_with_sentinel(
        &self,
        emit_copy: &dyn Fn(),
        timeout_ms: u64,
        poll_ms: u64,
        pre_copy_settle_ms: u64,
    ) -> Option<String>;
}

pub struct Clipboard {
    backend: ClipboardBackend,
    native: Option<Mutex<arboard::Clipboard>>,
    seq: AtomicU64,
}

impl Clipboard {
    pub fn detect() -> Result<Self, String> {
        if let Ok(cb) = arboard::Clipboard::new() {
            return Ok(Self {
                backend: ClipboardBackend::Native,
                native: Some(Mutex::new(cb)),
                seq: AtomicU64::new(0),
            });
        }
        #[cfg(target_os = "linux")]
        {
            if which("wl-paste").is_some() && which("wl-copy").is_some() {
                return Ok(Self {
                    backend: ClipboardBackend::WaylandCli,
                    native: None,
                    seq: AtomicU64::new(0),
                });
            }
            if which("xclip").is_some() {
                return Ok(Self {
                    backend: ClipboardBackend::XclipCli,
                    native: None,
                    seq: AtomicU64::new(0),
                });
            }
        }
        Err("Failed to initialize system clipboard.".into())
    }

    pub fn backend(&self) -> ClipboardBackend {
        self.backend
    }

    pub fn set_text(&self, text: &str) {
        match self.backend {
            ClipboardBackend::Native => {
                if let Some(ref m) = self.native
                    && let Ok(mut cb) = m.lock()
                {
                    let _ = cb.set_text(text.to_string());
                }
            }
            #[cfg(target_os = "linux")]
            ClipboardBackend::WaylandCli => {
                let _ = std::process::Command::new("wl-copy")
                    .args(["--", text])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            #[cfg(target_os = "linux")]
            ClipboardBackend::XclipCli => {
                use std::io::Write;
                if let Ok(mut child) = std::process::Command::new("xclip")
                    .args(["-selection", "clipboard", "-in"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(text.as_bytes());
                    }
                    let _ = child.wait();
                }
            }
        }
    }

    pub fn get_text(&self) -> String {
        match self.backend {
            ClipboardBackend::Native => {
                if let Some(ref m) = self.native
                    && let Ok(mut cb) = m.lock()
                {
                    return cb.get_text().unwrap_or_default();
                }
                String::new()
            }
            #[cfg(target_os = "linux")]
            ClipboardBackend::WaylandCli => std::process::Command::new("wl-paste")
                .arg("--no-newline")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default(),
            #[cfg(target_os = "linux")]
            ClipboardBackend::XclipCli => std::process::Command::new("xclip")
                .args(["-selection", "clipboard", "-out"])
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default(),
        }
    }
}

impl ClipboardLike for Clipboard {
    fn copy_with_sentinel(
        &self,
        emit_copy: &dyn Fn(),
        timeout_ms: u64,
        poll_ms: u64,
        pre_copy_settle_ms: u64,
    ) -> Option<String> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let sentinel = format!("__poe_alt_wait_{seq}_{nanos}__");
        self.set_text(&sentinel);
        if pre_copy_settle_ms > 0 {
            thread::sleep(Duration::from_millis(pre_copy_settle_ms));
        }

        emit_copy();

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let poll_dur = Duration::from_millis(poll_ms.max(5));
        while Instant::now() < deadline {
            let text = self.get_text();
            if !text.is_empty() && text != sentinel {
                return Some(text);
            }
            thread::sleep(poll_dur);
        }
        None
    }
}
