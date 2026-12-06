# OTA updates for poe-craft (GitHub Releases)

## Status
- Shipped (v0.3.6+). Repo: `gom3az/poe-craft` (public).
- Platforms: Windows x64 + Linux x64 standalone release binaries.
- Self-update works when the current executable location is writable; otherwise the app reports manual update.

## Reference (EE2)
Modeled on `Kvan7/Exiled-Exchange-2` (`electron-updater`):
- GitHub Releases as source of truth + published update metadata.
- Startup check + periodic checks (16h), manual check, explicit restart-to-apply.
- `--no-updates` disables auto checks.

poe-craft differences: native Rust updater (no `electron-updater`/NSIS), JSON manifest (`latest.json`) instead of `latest*.yml`, no delta/blockmap (full archive download), no runtime code-signing verification (Windows Authenticode is a CI/release-signing follow-up).

## How it works

### Release publishing (`.github/workflows/release.yml`)
On tag `v*` (or manual dispatch), CI:
1. Verifies `Cargo.toml` version matches tag.
2. Runs `cargo test --locked --lib` (+ Linux integration tests) and builds release binaries.
3. Optionally signs the Windows binary (Authenticode) when `WINDOWS_CERTIFICATE_*` secrets are set.
4. Packages assets:
   - `poe-craft-windows-x86_64.zip` (contains `poe-craft.exe`)
   - `poe-craft-linux-x86_64.tar.gz` (contains `poe-craft`)
5. Generates `SHA256SUMS.txt` and `latest.json`.
6. Publishes a GitHub Release with assets + checksums + manifest.

### Manifest (`latest.json`)
```json
{
  "version": "0.3.11",
  "tag": "v0.3.11",
  "pub_date": "2026-12-06T00:00:00Z",
  "notes_url": "https://github.com/gom3az/poe-craft/releases/tag/v0.3.11",
  "platforms": {
    "windows-x86_64": {
      "url": "https://github.com/gom3az/poe-craft/releases/download/v0.3.11/poe-craft-windows-x86_64.zip",
      "sha256": "<hex>",
      "name": "poe-craft-windows-x86_64.zip"
    },
    "linux-x86_64": {
      "url": "https://github.com/gom3az/poe-craft/releases/download/v0.3.11/poe-craft-linux-x86_64.tar.gz",
      "sha256": "<hex>",
      "name": "poe-craft-linux-x86_64.tar.gz"
    }
  }
}
```

`sha256` is the SHA-256 of the archive asset (as published).

### Updater core (`src/updater.rs`)
- `check_for_update()` fetches `latest.json` (HTTPS, GitHub Releases), compares semver, selects the platform asset.
- Install path (self-update): download archive → verify archive SHA-256 → extract platform binary (`poe-craft.exe` from zip / `poe-craft` from tar.gz) → validate payload (non-empty, sane size, ELF/MZ magic) → stage and replace.
- Replacement is rename-aside: current exe moved to `.old`/`.old.exe`, new exe moved into place, stale `.old` cleaned on startup.
- Safety: HTTPS-only GitHub URLs, SHA-256 required before replace, extraction/size/magic checks before install, no privilege elevation. If install location is not writable, updater reports manual update.
- Private-repo fallback exists: when direct download returns 404 and `GITHUB_TOKEN`/`GH_TOKEN` is set, updater uses the GitHub API asset endpoint. (Not needed for the public repo.)

### App wiring
- CLI (`src/main.rs`): `--no-updates`, `check-update`, `update` (download/install/relaunch), `--version`.
- GUI (`src/gui/mod.rs`): startup check after config load, periodic recheck every 16h (while running), non-blocking status/footer actions, manual “Check for updates”, “Download & Restart” / “Open Release”.
- Config (`src/config.rs`): `auto_check_updates` (default `true`).
- Version/build label (`src/version.rs`, `build.rs`): shows `v<version> (<git-sha>)` in GUI footer and CLI `--version`.

## Known caveats
- **v0.3.9–v0.3.10 self-update bug (fixed in v0.3.11):** those builds could install the downloaded release archive as the executable (missing extraction). Affected users must update manually once by downloading the release archive and replacing the binary. If a self-update already broke the install, restore the `.old` / `.old.exe` backup next to the executable.
- **Windows code signing:** workflow supports optional Authenticode signing via secrets (`WINDOWS_CERTIFICATE_BASE64`, `WINDOWS_CERTIFICATE_PASSWORD`, optional `WINDOWS_CERTIFICATE_SHA1`); no cert is configured by default. Unsigned binaries may trigger SmartScreen/Defender warnings.
- **No delta updates:** v1 downloads the full platform archive.

## Manual release checklist
1. Bump `Cargo.toml` version.
2. Run `cargo test --locked --lib` (and integration tests on Linux).
3. Commit, tag `vX.Y.Z`, push `main` and tag.
4. Confirm Release workflow publishes assets + `SHA256SUMS.txt` + `latest.json`.
5. Verify with an older writable install: `poe-craft check-update` / GUI update flow.
