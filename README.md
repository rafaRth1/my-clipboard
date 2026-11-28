# Clipboard History

A low-memory clipboard history for GNOME on Wayland, written in Rust.
Press **Super+V** to search and reuse everything you copied: text, code, links and images.

![Clipboard History window: sidebar with categories, history list and code preview](docs/screenshot.png)

## How it works

| Process  | Role | Lifetime | Memory (measured, release) |
|----------|------|----------|----------------------------|
| `clipd`  | Records every clipboard change into a local SQLite database and shows the top bar icon | Always running (systemd user service) | ~4 MB idle, ~6 MB after a 4K image |
| `clip-ui`| The history window (Slint, software renderer) | Only while the window is open | ~35 MB RSS, of which ~24 MB are shared libraries and fonts |

- GNOME does not let Wayland apps watch the clipboard, but Mutter mirrors it to XWayland.
  `clipd` is a tiny X11 client that gets XFixes notifications, so it sleeps while idle.
- Copying from the window hands the entry to `xclip`, which keeps serving it. The window stays
  open and shows "Copied to clipboard"; close it with Esc, the close button, or Super+V again.
- The top bar icon (needs the AppIndicator extension, enabled by default on Ubuntu) opens the
  history on click; its menu has Open history, Pause recording and Quit.
- Copies marked by password managers with `x-kde-passwordManagerHint` (for example KeePassXC)
  are never recorded. Bitwarden and 1Password do not set this hint, so their copies are recorded.
- `clipd` stays connected to XWayland, which keeps XWayland running (about 130 MB on GNOME).
  If another X11 app already keeps it running, the extra cost is zero.
- History lives in `~/.local/share/clipboard-history/` (directory mode `0700`).
  It keeps 300 unpinned items, of which at most 30 images. Pinned items are never removed.

## Install

Requirements: Rust (cargo), `xclip`, GNOME.

```bash
./install.sh
```

This builds release binaries, installs them to `~/.local/bin`, enables `clipd.service`,
and binds Super+V (removing it from the notification list toggle, which keeps Super+M).

Uninstall (history is kept unless `--purge`):

```bash
./uninstall.sh
```

## Keyboard

| Key | Action |
|-----|--------|
| Type | Search |
| ↑ / ↓, PgUp / PgDn | Move selection |
| Enter, double-click | Copy (the window stays open) |
| Delete (search empty) | Delete entry |
| Ctrl+F | Focus search |
| Esc | Close |

## Development

```bash
cargo test --workspace
CLIPD_DEBUG=1 cargo run -p clipd     # log clipboard events
cargo run -p clip-ui
```

Layout: `crates/clip-core` (classification + store), `crates/clipd` (daemon), `crates/clip-ui` (window).

## Known limitations

- No automatic paste after choosing an entry: Wayland does not allow injecting key presses.
- Wayland does not let apps position themselves, so GNOME decides where the window opens.
- The frameless window cannot be dragged yet.
- Code previews are monospace without syntax colors.
