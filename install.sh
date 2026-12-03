#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$ROOT/target/release/poe-craft"

if [[ ! -x "$BIN" ]]; then
  echo "Building release binary..."
  cargo build --release --manifest-path "$ROOT/Cargo.toml"
fi

mkdir -p "$HOME/.local/bin" \
         "$HOME/.local/share/applications" \
         "$HOME/.local/share/icons/hicolor/scalable/apps"

ln -sf "$BIN" "$HOME/.local/bin/poe-craft"
ln -sf "$BIN" "$HOME/.local/bin/poe-alt"
install -m 644 "$ROOT/assets/poe-craft.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/poe-craft.svg"
sed "s|/home/test|$HOME|g" "$ROOT/assets/poe-craft.desktop" > "$HOME/.local/share/applications/poe-craft.desktop"
chmod 644 "$HOME/.local/share/applications/poe-craft.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
fi

echo "Installed poe-craft:"
echo "  Binary:   $HOME/.local/bin/poe-craft -> $BIN"
echo "  Launcher: $HOME/.local/share/applications/poe-craft.desktop"
echo "  Icon:     $HOME/.local/share/icons/hicolor/scalable/apps/poe-craft.svg"
