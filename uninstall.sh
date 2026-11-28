#!/usr/bin/env bash
# Remove what install.sh added. The history database is kept unless --purge
# is given: ~/.local/share/clipboard-history
set -euo pipefail

cd "$(dirname "$0")"

BIN_DIR="$HOME/.local/bin"
# Same rule as the store: XDG_DATA_HOME counts only when it is absolute.
DATA_ROOT="${XDG_DATA_HOME:-}"
[[ "$DATA_ROOT" == /* ]] || DATA_ROOT="$HOME/.local/share"
DATA_DIR="$DATA_ROOT/clipboard-history"

echo "==> Stopping the daemon"
systemctl --user disable --now clipd.service 2>/dev/null || true
rm -f "$HOME/.config/systemd/user/clipd.service"
systemctl --user daemon-reload

echo "==> Removing the Super+V shortcut"
python3 scripts/shortcut.py uninstall "$BIN_DIR/clip-ui"

echo "==> Removing files"
rm -f "$BIN_DIR/clipd" "$BIN_DIR/clip-ui" "$HOME/.local/share/applications/clipboard-history.desktop"

if [[ "${1:-}" == "--purge" ]]; then
    echo "==> Deleting history in $DATA_DIR"
    rm -rf "$DATA_DIR"
fi
echo "Done."
