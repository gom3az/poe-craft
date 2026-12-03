//! Cross-platform desktop notifications and audio chimes for hit / stop events.
//! Uses native D-Bus (`org.freedesktop.Notifications` via `zbus`) on Linux and
//! Win32 `MessageBeep` on Windows — zero required external CLI binaries.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::io::Write;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
use crate::clipboard::which;

pub const DEFAULT_HIT_SOUND: &str = "/usr/share/sounds/freedesktop/stereo/complete.oga";
pub const DEFAULT_STOP_SOUND: &str = "/usr/share/sounds/freedesktop/stereo/bell.oga";

pub trait NotifierLike {
    fn notify_hit(&self, rolls: usize, elapsed_s: f64, matched_lines: &[String]);
    fn notify_stop(&self, reason: &str, rolls: usize);
}

fn play_sound(hit: bool) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MB_ICONASTERISK, MB_ICONEXCLAMATION, MessageBeep,
        };
        unsafe {
            MessageBeep(if hit {
                MB_ICONASTERISK
            } else {
                MB_ICONEXCLAMATION
            });
        }
        return;
    }

    #[cfg(target_os = "linux")]
    {
        let path = if hit {
            DEFAULT_HIT_SOUND
        } else {
            DEFAULT_STOP_SOUND
        };
        if Path::new(path).exists() {
            for player in ["pw-play", "paplay"] {
                if let Some(bin) = which(player)
                    && Command::new(bin)
                        .arg(path)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .is_ok()
                {
                    return;
                }
            }
        }
        let _ = std::io::stdout().write_all(b"\x07");
        let _ = std::io::stdout().flush();
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = hit;
        let _ = std::io::stdout().write_all(b"\x07");
        let _ = std::io::stdout().flush();
    }
}

fn send_notification(title: &str, body: &str, critical: bool) {
    #[cfg(target_os = "linux")]
    {
        let title_s = title.to_string();
        let body_s = body.to_string();
        std::thread::spawn(move || {
            if let Ok(conn) = zbus::blocking::Connection::session()
                && let Ok(proxy) = zbus::blocking::Proxy::new(
                    &conn,
                    "org.freedesktop.Notifications",
                    "/org/freedesktop/Notifications",
                    "org.freedesktop.Notifications",
                )
            {
                let mut hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
                let urgency: u8 = if critical { 2 } else { 1 };
                hints.insert("urgency", zbus::zvariant::Value::from(urgency));
                let actions: Vec<&str> = Vec::new();
                let timeout_ms: i32 = if critical { 6000 } else { 4000 };
                let res: zbus::Result<u32> = proxy.call(
                    "Notify",
                    &(
                        "poe-craft",
                        0u32,
                        "poe-craft",
                        title_s.as_str(),
                        body_s.as_str(),
                        actions,
                        hints,
                        timeout_ms,
                    ),
                );
                if res.is_ok() {
                    return;
                }
            }
            if let Some(bin) = which("notify-send") {
                let urg = if critical { "critical" } else { "normal" };
                let _ = Command::new(bin)
                    .args([
                        "-u",
                        urg,
                        "-a",
                        "poe-craft",
                        "-i",
                        "poe-craft",
                        &title_s,
                        &body_s,
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        });
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (title, body, critical);
    }
}

#[derive(Debug, Clone)]
pub struct Notifier {
    pub sound: bool,
    pub desktop: bool,
}

impl Notifier {
    pub fn new(sound: bool, desktop: bool) -> Self {
        Self { sound, desktop }
    }
}

impl NotifierLike for Notifier {
    fn notify_hit(&self, rolls: usize, elapsed_s: f64, matched_lines: &[String]) {
        let plural = if rolls == 1 { "" } else { "s" };
        let summary = format!("PoE Craft Hit! ({rolls} roll{plural}, {elapsed_s:.1}s)");
        let body = if matched_lines.is_empty() {
            "Target matched".to_string()
        } else {
            matched_lines
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        };
        if self.desktop {
            send_notification(&summary, &body, true);
        }
        if self.sound {
            play_sound(true);
        }
    }

    fn notify_stop(&self, reason: &str, rolls: usize) {
        let summary = format!("PoE Craft Stopped ({rolls} rolls)");
        if self.desktop {
            send_notification(&summary, reason, false);
        }
        if self.sound {
            play_sound(false);
        }
    }
}
