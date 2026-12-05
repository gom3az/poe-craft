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

## Updates (OTA)

- **Source:** GitHub Releases (`gom3az/poe-craft`) + `latest.json` manifest asset (EE2-style update metadata pattern).
- **Startup/periodic check:** GUI checks on startup and every 16 hours (when enabled).
- **Disable:** pass `--no-updates`, or set `"auto_check_updates": false` in the presets config (`~/.config/poe-alt/presets.json` on Linux, `%APPDATA%\poe-craft\presets.json` on Windows).
- **Manual:** `poe-craft check-update` prints status; `poe-craft update` downloads/verifies SHA-256 and installs on Windows, then relaunches.
- **Windows install:** replaces the running exe safely (rename-aside `.old`) and relaunches; user data in `%APPDATA%\poe-craft` is never touched.
- **Linux:** update check is notify/manual by default (no auto self-replace for local/symlink installs).
- **Security:** updates are HTTPS-downloaded and SHA-256 verified against `latest.json`. Windows code signing is required for smooth SmartScreen/Defender trust (see below).

## Releases (maintainers)

- Bump `Cargo.toml` version, commit, then tag `vX.Y.Z` and push the tag.
- The release workflow runs tests, packages assets, generates `SHA256SUMS.txt` + `latest.json`, and publishes the GitHub Release.
- `Cargo.toml` version must match the tag.

## Windows code signing (maintainers)

The release workflow signs `poe-craft.exe` on Windows when signing secrets are configured (skips cleanly when not set).

GitHub Actions secrets:
- `WINDOWS_CERTIFICATE_BASE64` - base64-encoded `.pfx` code-signing certificate
- `WINDOWS_CERTIFICATE_PASSWORD` - PFX password (optional if cert has none)
- `WINDOWS_CERTIFICATE_SHA1` - cert thumbprint (optional)

The workflow uses Windows SDK `signtool` with SHA-256 + DigiCert timestamp. For production trust, use an OV/EV code-signing cert or a managed service (Azure Trusted Signing / SignPath) and adapt the workflow step accordingly.

