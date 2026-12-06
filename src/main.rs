//! Standalone native GUI & system tray launcher for `poe-craft`.

use std::env;
use std::process::{Command, Stdio};
use std::time::Duration;

use poe_craft::app::{IpcRequest, default_control_socket, launch_or_control, send_ipc};
use poe_craft::gui::{GuiOptions, run_native_gui};
use poe_craft::updater::{self, UpdateState};

const REPO_OWNER: &str = "gom3az";
const REPO_NAME: &str = "poe-craft";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str);

    let mut profile = "default".to_string();
    let mut start_hidden = false;
    let mut check_window = true;
    let mut sound = true;
    let mut desktop_notify = true;
    let mut auto_updates = true;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" if i + 1 < args.len() => {
                profile = args[i + 1].clone();
                i += 2;
            }
            "--hidden" => {
                start_hidden = true;
                i += 1;
            }
            "--no-window-check" => {
                check_window = false;
                i += 1;
            }
            "--no-sound" => {
                sound = false;
                i += 1;
            }
            "--no-notify" => {
                desktop_notify = false;
                i += 1;
            }
            "--no-updates" => {
                auto_updates = false;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let _ = updater::cleanup_stale_old_exe();

    let code = match cmd {
        Some("--version") | Some("-V") | Some("version") => {
            println!("{}", poe_craft::version::build_label());
            0
        }
        None | Some("show") => launch_or_control(&profile, false),
        Some("toggle") => launch_or_control(&profile, true),
        Some("hide") => {
            let sock = default_control_socket();
            let _ = send_ipc(&sock, &IpcRequest::Hide);
            0
        }
        Some("quit") => {
            let sock = default_control_socket();
            let _ = send_ipc(&sock, &IpcRequest::Quit);
            0
        }
        Some("check-update") => run_check_update(),
        Some("update") => run_update(),
        Some("gui") => run_native_gui(GuiOptions {
            profile_name: profile,
            check_window,
            sound,
            desktop_notify,
            start_hidden,
            auto_updates,
            ..Default::default()
        }),
        Some(_) => launch_or_control(&profile, false),
    };
    std::process::exit(code);
}

fn run_check_update() -> i32 {
    let current = env!("CARGO_PKG_VERSION");
    println!("Current version: {current}");
    match updater::check_for_update(current, REPO_OWNER, REPO_NAME) {
        UpdateState::UpToDate { .. } => {
            println!("Up to date.");
            0
        }
        UpdateState::Available {
            version,
            notes_url,
            can_auto_install,
            manual_reason,
            ..
        } => {
            println!("Update available: v{version}");
            println!("Release notes: {notes_url}");
            if can_auto_install {
                println!("Run `poe-craft update` to download and install.");
            } else if let Some(reason) = manual_reason {
                println!("Manual update required: {reason}");
            }
            0
        }
        UpdateState::Error { message, .. } => {
            eprintln!("Update check failed: {message}");
            1
        }
        UpdateState::Disabled { reason } => {
            println!("Updates disabled: {reason}");
            0
        }
        other => {
            println!("Update status: {other:?}");
            0
        }
    }
}

fn run_update() -> i32 {
    let current = env!("CARGO_PKG_VERSION");
    println!("Current version: {current}");
    match updater::check_for_update(current, REPO_OWNER, REPO_NAME) {
        UpdateState::Available {
            version,
            url,
            sha256,
            can_auto_install,
            manual_reason,
            notes_url,
            ..
        } => {
            if !can_auto_install {
                println!("Automatic install not available: {}", manual_reason.unwrap_or_else(|| "unsupported".into()));
                println!("Download manually: {notes_url}");
                return 1;
            }
            println!("Downloading v{version}...");
            match updater::download_and_install(&version, &url, &sha256) {
                Ok(UpdateState::ReadyToRestart { new_exe_path, .. }) => {
                    println!("Installed to {}. Restarting...", new_exe_path.display());
                    let sock = default_control_socket();
                    let _ = send_ipc(&sock, &IpcRequest::Quit);
                    std::thread::sleep(Duration::from_millis(700));
                    match Command::new(&new_exe_path)
                        .arg("show")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(_) => 0,
                        Err(e) => {
                            eprintln!("Updated but failed to relaunch: {e}");
                            1
                        }
                    }
                }
                Ok(other) => {
                    eprintln!("Unexpected install state: {other:?}");
                    1
                }
                Err(e) => {
                    eprintln!("Update failed: {e}");
                    1
                }
            }
        }
        UpdateState::UpToDate { .. } => {
            println!("Already up to date.");
            0
        }
        UpdateState::Error { message, .. } => {
            eprintln!("Update check failed: {message}");
            1
        }
        other => {
            println!("No update to install: {other:?}");
            0
        }
    }
}
