//! Standalone native GUI & system tray launcher for `poe-craft`.

use std::env;

use poe_craft::app::{IpcRequest, default_control_socket, launch_or_control, send_ipc};
use poe_craft::gui::{GuiOptions, run_native_gui};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str);

    let mut profile = "default".to_string();
    let mut start_hidden = false;
    let mut check_window = true;
    let mut sound = true;
    let mut desktop_notify = true;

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
            _ => i += 1,
        }
    }

    let code = match cmd {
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
        Some("gui") => run_native_gui(GuiOptions {
            profile_name: profile,
            check_window,
            sound,
            desktop_notify,
            start_hidden,
            ..Default::default()
        }),
        Some(_) => launch_or_control(&profile, false),
    };
    std::process::exit(code);
}
