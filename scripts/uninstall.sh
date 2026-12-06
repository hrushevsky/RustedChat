#!/usr/bin/env bash
# Removes what scripts/install.sh installed. Your chats, settings and config are
# kept; delete ~/.local/share/rustedchat and ~/.config/rustedchat yourself if you
# want them gone too.
set -euo pipefail

# llm-gui-rs is the app's old name; remove its launcher too if it is left over.
for name in rustedchat llm-gui-rs; do
  rm -f "$HOME/.local/bin/$name"
  rm -f "$HOME/.local/share/applications/$name.desktop"
  rm -f "$HOME/Desktop/$name.desktop"
  rm -f "$HOME/.local/share/icons/hicolor/scalable/apps/$name.svg"
  for size in 16 32 48 64 128 256 512; do
    rm -f "$HOME/.local/share/icons/hicolor/${size}x${size}/apps/$name.png"
  done
done
command -v update-desktop-database >/dev/null \
  && update-desktop-database "$HOME/.local/share/applications" || true
echo "Removed the launcher, the binary and the icons."
