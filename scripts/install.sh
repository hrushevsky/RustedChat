#!/usr/bin/env bash
# Installs rustedchat for the current user together with an application-menu
# entry, an icon and (if ~/Desktop exists) a desktop shortcut.
#
# From a source checkout (scripts/install.sh) it builds the release binary
# first; from an unpacked release archive (./install.sh next to the rustedchat
# binary) it installs that binary as it is. Re-run it after updating; it is
# idempotent.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
if [ -x "$HERE/rustedchat" ] && [ -d "$HERE/assets" ]; then
  # A release archive: binary, assets and this script side by side.
  cd "$HERE"
  BUILT="rustedchat"
else
  cd "$HERE/.."
  export PATH="$HOME/.cargo/bin:$PATH"
  if ! command -v cargo >/dev/null; then
    echo "cargo was not found. Install Rust from https://rustup.rs and run this again." >&2
    exit 1
  fi
  cargo build --release --locked
  BUILT="target/release/rustedchat"
fi

BIN_DIR="$HOME/.local/bin"
APPS_DIR="$HOME/.local/share/applications"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"
DESKTOP_FILE="rustedchat.desktop"

# The app used to be called llm-gui-rs: take its launcher, binary and icons away
# so the menu does not show both. Its chats and settings move to the new
# folders the first time RustedChat starts.
OLD_NAME="llm-gui-rs"
rm -f "$BIN_DIR/$OLD_NAME" "$APPS_DIR/$OLD_NAME.desktop" \
  "$HOME/Desktop/$OLD_NAME.desktop" "$ICON_DIR/$OLD_NAME.svg"
for size in 16 32 48 64 128 256 512; do
  rm -f "$HOME/.local/share/icons/hicolor/${size}x${size}/apps/$OLD_NAME.png"
done

install -Dm755 "$BUILT" "$BIN_DIR/rustedchat"
install -Dm644 assets/rustedchat.svg "$ICON_DIR/rustedchat.svg"
for size in 16 32 48 64 128 256 512; do
  install -Dm644 "assets/icon-$size.png" \
    "$HOME/.local/share/icons/hicolor/${size}x${size}/apps/rustedchat.png"
done

# A bare executable cannot carry an icon on Linux; GNOME Files (and others that
# use GIO) show one given as file metadata. Re-installing the file resets it.
if command -v gio >/dev/null; then
  for f in "$BIN_DIR/rustedchat" target/release/rustedchat target/debug/rustedchat; do
    [ -f "$f" ] && gio set "$f" metadata::custom-icon \
      "file://$HOME/.local/share/icons/hicolor/256x256/apps/rustedchat.png" 2>/dev/null || true
  done
fi

mkdir -p "$APPS_DIR"
cat > "$APPS_DIR/$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=RustedChat
GenericName=Coding agent
Comment=Chat with local and cloud LLMs and let them work on a project folder
Exec=$BIN_DIR/rustedchat
Icon=rustedchat
Terminal=false
Categories=Development;
StartupWMClass=rustedchat
StartupNotify=true
EOF

command -v desktop-file-validate >/dev/null && desktop-file-validate "$APPS_DIR/$DESKTOP_FILE"
command -v update-desktop-database >/dev/null && update-desktop-database "$APPS_DIR" || true
command -v gtk-update-icon-cache >/dev/null \
  && gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true

if [ -d "$HOME/Desktop" ]; then
  cp "$APPS_DIR/$DESKTOP_FILE" "$HOME/Desktop/$DESKTOP_FILE"
  chmod +x "$HOME/Desktop/$DESKTOP_FILE"
  # GNOME asks "Allow Launching" for untrusted desktop files; mark it trusted.
  command -v gio >/dev/null && gio set "$HOME/Desktop/$DESKTOP_FILE" metadata::trusted true || true
fi

echo "Installed: $BIN_DIR/rustedchat"
echo "Menu entry: $APPS_DIR/$DESKTOP_FILE"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "Note: $BIN_DIR is not on your PATH; start the app from the menu or add it." ;;
esac
