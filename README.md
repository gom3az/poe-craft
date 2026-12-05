# poe-craft

Cross-platform native Rust Path of Exile multi-currency & declarative JSON craft-plan auto-crafter with a built-in native GUI (`eframe`/`egui`), integrated system tray, and PoEDB-structured Visual Craft Plan Builder.

Zero runtime CLI dependencies — no `kitty`, no `wl-clipboard`/`xclip`, no `curl`, no `notify-send`, no Python, no Electron, and no GTK.

## Supported Platforms

| OS / Display | Window / Cursor / Hotkeys | Tray | Clipboard | Notifications |
|---|---|---|---|---|
| **Linux — Hyprland** | Direct Hyprland Unix socket IPC + `/dev/uinput` | `zbus` StatusNotifierItem + DBusMenu | Native `arboard` | D-Bus `org.freedesktop.Notifications` |
| **Linux — X11** (i3, bspwm, Xfce, GNOME/KDE X11) | Pure-Rust `x11rb` (`XTest` + `WarpPointer` + `GrabKey`) | `zbus` StatusNotifierItem + DBusMenu | Native `arboard` | D-Bus `org.freedesktop.Notifications` |
| **Linux — Generic Wayland** (KDE, GNOME, Sway) | `/dev/uinput` `EV_ABS` absolute pointer + evdev | `zbus` StatusNotifierItem + DBusMenu | Native `arboard` | D-Bus `org.freedesktop.Notifications` |
| **Windows 10 / 11** (`.exe`) | Win32 `SendInput`, `SetCursorPos`, `RegisterHotKey` | Native Win32 `tray-icon` | Native `arboard` | Win32 beep / tray status |

## Highlights

- **Single-Process Native GUI + Integrated Tray**: Opens directly as a native GPU-accelerated floating window (`640×360` normal, `380×46` slim mini-bar, `860×540` Visual Craft Plan Builder) with dynamic Material 3 theming on Linux (`~/.config/themes/current/`) and built-in dark theme everywhere else.
- **Minimize to Tray**: Clicking `─`, pressing `Esc`, or hitting `Super + P` parks the window cleanly in the tray (or Hyprland hidden special workspace) while keeping your active tab, recipe/preset, roll counter, and `F7` hotkey alive. Left-click the tray icon to toggle; right-click for `Show/Hide`, `Start/Pause`, or `Quit`.
- **PoEDB Visual Craft Plan Builder**: Bundled RePoE GGPK database (70 item profiles, 1,052 base names, 2,219 mod groups, 4,609 tiers), `F9` live item scanning, `OR`/`AND` + multi-group (`A`/`B`/`C`) boolean logic, edit support (`✎`) for all recipes, and one-click `↻ Sync DB` via native Rust TLS (`ureq`).
- **Interactive Crafting Guides (`Guides` tab)**: Built-in step-by-step Path of Exile crafting walkthroughs (Tailwind+Onslaught Boots, +2 Amulet, Fractured Phys Weapon, Suppression Armour, 35% Cluster Jewels, Mageblood Flasks, plus Eldritch & Metamod/ilvl references) with persistent step checkboxes, custom user guide editor (`guides.json`), and one-click `→ Builder` / `→ Quick Roll` handoff.
- **Bench & Harvest**: Manual-only. Open the crafting bench / Horticrafting Station yourself and complete the step in-game; the workflow waits for manual confirmation/verification when needed. No automated bench clicks or station navigation.
- **Multi-Currency & Declarative Craft Plans**: `Alt`, `Chaos`, `Alch+Scour`, `Chrom`, `Fuse` (6L-safe), `Jewel` (6S-safe), plus full multi-step JSON craft plans (`~/.config/poe-alt/recipes.json` on Linux, `%APPDATA%\poe-craft\recipes.json` on Windows).

## Install (Linux)

```bash
cargo build --release
./install.sh
```

Installs:
- `~/.local/bin/poe-craft` (and `poe-alt` alias)
- `~/.local/share/applications/poe-craft.desktop`
- `~/.local/share/icons/hicolor/scalable/apps/poe-craft.svg`

## Launching

```bash
poe-craft                 # Launch native GUI + tray (or focus existing window)
poe-craft toggle          # Toggle window show/hide (for desktop hotkey bindings)
poe-craft hide            # Minimize window to tray
poe-craft quit            # Cleanly quit app + tray
poe-craft check-update    # Check GitHub Releases for a newer version
poe-craft update          # Download + install update (Windows), then relaunch
poe-craft --no-updates    # Disable automatic startup update checks
```

## Bench/Harvest

- **Manual by design:** bench and Harvest are always user-triggered. The app does not click the bench, station, or world.
- **Workflow behavior:** bench/Harvest steps pause and wait for you to complete the action in-game, then continue after verification/manual confirmation.
