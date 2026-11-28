#!/usr/bin/env bash
# Build and install Clipboard History for the current user (GNOME).
#
#   - binaries        -> ~/.local/bin/clipd, ~/.local/bin/clip-ui
#   - daemon          -> systemd user service "clipd.service" (starts with the session)
#   - desktop entry   -> ~/.local/share/applications/clipboard-history.desktop
#   - shortcut        -> Super+V opens the window (removed from the notification
#                        list toggle, which keeps Super+M)
#
# Requires: cargo, xclip. Undo with ./uninstall.sh
set -euo pipefail

cd "$(dirname "$0")"
BIN_DIR="$HOME/.local/bin"
UNIT_DIR="$HOME/.config/systemd/user"
APP_DIR="$HOME/.local/share/applications"

command -v xclip >/dev/null || { echo "xclip is required: sudo apt install xclip" >&2; exit 1; }

echo "==> Building release binaries"
cargo build --release

echo "==> Installing binaries to $BIN_DIR"
install -Dm755 target/release/clipd "$BIN_DIR/clipd"
install -Dm755 target/release/clip-ui "$BIN_DIR/clip-ui"

echo "==> Installing systemd user service"
mkdir -p "$UNIT_DIR"
cat > "$UNIT_DIR/clipd.service" <<EOF
[Unit]
Description=Clipboard History daemon
PartOf=graphical-session.target
After=graphical-session.target
# Keep retrying if XWayland is not ready yet at login.
StartLimitIntervalSec=0

[Service]
ExecStart="$BIN_DIR/clipd"
Restart=on-failure
RestartSec=3

[Install]
WantedBy=graphical-session.target
EOF
systemctl --user daemon-reload
systemctl --user enable clipd.service
systemctl --user restart clipd.service

echo "==> Installing desktop entry"
mkdir -p "$APP_DIR"
cat > "$APP_DIR/clipboard-history.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Clipboard History
Comment=Everything you copy, instantly searchable
Exec="$BIN_DIR/clip-ui"
Icon=edit-paste
Terminal=false
Categories=Utility;
StartupWMClass=clipboard-history
EOF

echo "==> Binding Super+V"
python3 scripts/shortcut.py install "$BIN_DIR/clip-ui"

echo "Done. Copy something, then press Super+V."
