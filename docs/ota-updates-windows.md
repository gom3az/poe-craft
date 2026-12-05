# Plan: Windows-first OTA updates for poe-craft (modeled on Exiled-Exchange-2)

## Context / reference
- Requested: use relevant OTA approach from `Kvan7/Exiled-Exchange-2` for this project.
- EE2 reference (Electron/electron-builder):
  - Publish via GitHub Releases (`publish: github`, CI `electron-builder -p onTagOrDraft`).
  - Emits update metadata (`latest.yml` / `latest-linux.yml` / `latest-mac.yml` + `.blockmap`).
  - Runtime `electron-updater` (`main/src/AppUpdater.ts`): startup check + 16h interval; manual check; `quitAndInstall` on user action; `--no-updates` disables auto-download; portable/mac not auto-installed the same way; state machine broadcast to UI.
  - Official distribution = GitHub Releases/download page.

## Goal / scope
- **Phase 1 (ship first):** Windows x64 self-update from GitHub Releases (check, notify, download, verify, replace, relaunch). 
- **Linux:** check + notify/open-release only (no auto self-replace by default) because current Linux install is a symlink to a local build (`install.sh`) and release packaging is not yet a managed install.
- Mirror EE2 where it fits: GitHub Releases source, published update metadata, startup + periodic check, manual check action, `--no-updates` opt-out, explicit state machine, explicit restart-to-apply step.

## Decisions (defaults)
- **Source of truth:** GitHub Releases + a `latest.json` manifest asset (JSON equivalent of EE2 `latest.yml`).
- **Updater impl:** `self_update` crate (GitHub backend) for Windows replace/relaunch semantics; thin wrapper for manifest/state. (Alternative: manual `ureq` + rename-aside; `ureq` is already a dep, but `self_update` handles Windows exe replacement edge cases. Final choice at implementation.)
- **Windows install mode:** portable per-user exe (matches current artifact). Replace in place; no MSI/MSIX in phase 1.
- **Security minimum:** HTTPS + SHA-256 verification against manifest. Code signing tracked as follow-up (required for good SmartScreen/Defender UX, not a blocker for mechanism).

---

## Phase A — Release publishing + manifest (CI)
**Files:** `.github/workflows/release.yml` (optionally `scripts/make-manifest.*`)

1. Keep existing build/test matrix (ubuntu/windows, `cargo test --locked`, `cargo build --release --locked`).
2. On tag `v*` (and manual dispatch with version input), package assets:
   - `poe-craft-windows-x86_64.zip` containing `poe-craft.exe` (+ LICENSE/README optional).
   - `poe-craft-linux-x86_64.tar.gz` (or raw binary) for parity.
3. Generate `SHA256SUMS.txt`.
4. Generate `latest.json` (version from tag/`Cargo.toml`, per-platform url + sha256 + size, notes/ref):
   ```json
   {
     "version": "0.3.2",
     "tag": "v0.3.2",
     "pub_date": "2026-...",
     "notes_url": "https://github.com/<owner>/<repo>/releases/tag/v0.3.2",
     "platforms": {
       "windows-x86_64": { "url": "https://github.com/<owner>/<repo>/releases/download/v0.3.2/poe-craft-windows-x86_64.zip", "sha256": "<hex>", "name": "poe-craft-windows-x86_64.zip" },
       "linux-x86_64":   { "url": "...", "sha256": "<hex>", "name": "..." }
     }
   }
   ```
5. Publish a GitHub Release and upload assets + `latest.json` + `SHA256SUMS.txt` (e.g. `softprops/action-gh-release`), not just workflow artifacts.
6. Ensure version source is single: `Cargo.toml` version == tag (add a CI check).

**Acceptance:** tagging `v0.3.2` produces a Release containing binaries, `latest.json`, checksums; `latest.json` is fetchable over HTTPS.

## Phase B — Updater core (Rust)
**Files:** `Cargo.toml`, new `src/updater.rs`, `src/lib.rs` (module export)

1. Add dep (`self_update` minimal features; or `semver`). Reuse `ureq` already present.
2. Implement:
   - `UpdateState` enum (EE2-shaped): `Idle | Checking | UpToDate { checked_at } | Available { version, url, sha256, notes_url, can_auto_install } | Downloading { version } | ReadyToRestart { version } | Error { message, checked_at } | Disabled { reason }`.
   - `check_for_update(current_version) -> UpdateState` (fetch `latest.json`, semver compare, select platform key `windows_x86_64` / `linux-x86_64`).
   - `download_and_install(update)` (Windows only): download to temp, verify sha256, replace exe (rename running exe to `.old`, move new into place), return “ready to restart”. Clean stale `.old` on startup.
   - `support()` -> reason (`supported` on Windows writable install; `manual-only` / `not-writable` / `disabled-by-flag` otherwise).
3. All network/file work off the UI thread; expose progress/state via channel/`Arc<Mutex<_>>` (fits existing GUI poll model).
4. No changes to `%APPDATA%\poe-craft` / `~/.config/poe-alt` data.

**Acceptance:** unit tests for version compare, manifest parse, sha256 verify, platform selection; Windows manual run can detect a newer release.

## Phase C — CLI / process wiring
**Files:** `src/main.rs`, `src/app.rs`

1. Args/commands (mirror EE2 `--no-updates`): `--no-updates`, `check-update`, `update` (download+install+relaunch), keep existing `show/toggle/hide/quit/gui`.
2. `GuiOptions` gains `auto_updates: bool` (default true).
3. Startup: if auto-updates enabled, spawn background check (once). Also clean leftover `*.old.exe` on Windows startup.
4. Install flow:
   - on “restart to update”: request running instance quit via existing IPC (`send_ipc(Quit)` / local quit), wait briefly for release, spawn updated binary (pass `--hidden` when appropriate), exit.
   - reuse single-instance control socket (`default_control_socket`) rather than adding a second mechanism.
5. Linux: `check-update` reports availability; `update` prints “manual update required / open releases” (no self-replace by default).

**Acceptance:** `poe-craft --no-updates` skips checks; `poe-craft check-update` exits with clear status; update path relaunches cleanly without orphaning tray/hotkeys.

## Phase D — GUI / tray surfacing
**Files:** `src/gui/mod.rs`, `src/tray.rs` (and small view wiring)

1. Show updater state in status area (non-intrusive): “Update vX.Y.Z available” / “Up to date” / error.
2. Actions:
   - “Check for updates” (menu/button).
   - When available (Windows): “Download & restart to update”. Linux: “Open release page”.
3. Startup check runs after config load (EE2 `checkAtStartup` timing) so it respects `--no-updates`/config.
4. Periodic recheck every 16h while running (EE2 interval), skipped when disabled or already downloading.
5. Do not block crafting/hotkeys/UI; failures are surfaced but non-fatal.

**Acceptance:** state transitions visible; manual check works; no UI freeze; tray/menu still works during check/download.

## Phase E — Config & safety hardening
**Files:** `src/config.rs`, `README.md`

1. Persist `auto_check_updates: bool` (default true) in existing config.
2. Document flags/behavior in `README.md` (Windows auto-update supported; Linux notify/manual; `--no-updates`).
3. Safety:
   - SHA-256 mandatory before replace; refuse on mismatch.
   - HTTPS only; GitHub Releases URL allowlist.
   - Keep backup (`.old`) for one version rollback; restore on failed post-update launch (best-effort).
   - Never elevate; if binary not writable, fall back to “notify/manual”.
4. Follow-up (separate): Windows Authenticode signing in CI (SignPath/Azure Trusted Signing) + signed manifest trust.

**Acceptance:** corrupted download is rejected; config persists; disabling works via flag and config.

## Test / verification
- `cargo test --locked` (existing) + new unit tests for manifest/semver/hash/rename logic (mocked).
- Manual: run against a test GitHub Release (draft/pre-release) with a bumped version; confirm check → download → verify → replace → relaunch on Windows; confirm Linux reports notify-only; confirm `--no-updates` and config-off skip network.
- Confirm tray/hotkey/single-instance behavior after relaunch (IPC quit path).

## Rollout order
1. Land Phase A (release + `latest.json`) — no app behavior change.
2. Land B+C+D behind notify/manual-install (safe).
3. Enable Windows one-click install/restart.
4. Add signing (CI) before broad “auto” expectation.

## Key EE2 ideas reused vs differences
- **Reused:** GitHub Releases-backed metadata, startup+16h checks, `--no-updates`, manual check + explicit restart/install action, clear state machine, portable-build caution.
- **Different:** native Rust self-replace (rename-aside) instead of electron-updater/NSIS; JSON manifest instead of `latest*.yml`; no blockmap delta in v1 (full download). Code signing must be added explicitly (Electron apps often inherit this via packaging pipeline; here it’s our responsibility).
