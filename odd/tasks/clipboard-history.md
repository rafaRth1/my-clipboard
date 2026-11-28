# Feature: clipboard-history

Objective: low-RAM clipboard history for GNOME Wayland, written in Rust, opened with Super+V.
Branch: `feat/clipboard-history` · Delivery: `ask-on-risk` · Test runner: `cargo test`

## Specs

- **S1** Background service: "que este funcionando en segundo plano". A daemon records every clipboard change (text and images) into a local history.
- **S2** Shortcut: "cuando presione en mi teclado windows + v" the history window opens. Pressing Super+V again while open closes it.
- **S3** Interface: "Que sea asi la interfaz" (mockup: dark window; left sidebar with All / Text / Code / Links / Images / Pinned and counts, Settings, "Stored locally"; search bar "Search clipboard... (Ctrl+F)" with a Pause button; item list with kind icon, title, "Kind · time ago", star to pin; preview pane with kind badge, time, content, char count, Pin and Copy buttons).
- **S4** UI toolkit: Slint ("Si vamos con slint").
- **S5** Priority: "lo que me interesa es el menos consumo de ram". The UI process lives only while the window is open; the daemon stays small.
- **S6** Copy: choosing an entry (Copy button or Enter) puts it on the clipboard and closes the window. Assumption: no automatic paste (Wayland blocks key injection).
- **S7** Pause: while paused, the daemon records nothing.

## Tasks

| ID | Specs | Route | Status | Evidence |
|----|-------|-------|--------|----------|
| T1 | S1 S7 | inline | done (uncommitted) | core RED 18 fail → GREEN 20/20; clipd 5/5; live capture from Wayland GTK4 and X11 copies, 4K PNG via INCR |
| T2 | S3 S4 S5 S6 S7 | inline | done (uncommitted) | format RED 5 fail → GREEN; headless window test (no RED, written after code); screenshots match mockup |
| T3 | S2 | inline | done (uncommitted) | shortcut.py install×2/uninstall on isolated keyfile backend: idempotent, other shortcuts kept, Super+V restored; install.sh not run on the real session |
| T4 | S5 | inline | done | release RSS: clipd 4.2 MB idle / 6.4 MB after 4K image; clip-ui ~35 MB (≈24 MB shared libs/fonts, ≈5 MB anon) |

T1 daemon (XFixes watch over XWayland, SQLite store, dedupe, kind detection, limit). T2 Slint UI. T3 install script (rebind Super+V, autostart). T4 RAM measurement.
Route evidence: no Writer trigger (units depend on the shared store module); parent writes inline.

## Log

- **L1** (2026-11-28) Original request: "Puedes crearme una aplicacoin de clipboard pero con rust, actualmente linux tiene aplicaciones de clipbord? y si hay que de diferencia hay con esta que podemos crear en rust? aparte de que puede ir mas rapido, lo que me interesa es el menos consumo de ram"
- **L2** "Mi idea era crear un aplicaicon clipboard history, osea que este funcionando en segundo plano y cuando presione en mi teclado windows + v e, habra una interfaz de esta manera ... Que sea asi la interfaz" (mockup image).
- **L3** "Si vamos con slint, no te olvides usar por favor gentle IA"
- **L4** Env: GNOME Shell 50.1 Wayland, DISPLAY=:0, xclip installed and reads the clipboard from the background. `<Super>v` is bound to `toggle-message-tray` with `<Super>m`. Decision: daemon is an X11 client over XWayland (x11rb + XFixes); Copy uses `xclip` (it forks and keeps serving the selection after the UI exits).
- **L5** Wayland capture works when the copying window has focus (first GTK probe without focus was not recorded: deduced, not proven). Large PNGs arrive via INCR; busy polling made them time out, fixed with poll(2) on the X socket.
- **L6** XTEST-driven key tests on the real desktop were unreliable (Mutter moves focus between calls); keyboard behaviour is covered by the Slint testing backend instead.
- **L7** Checks: `cargo test --workspace` 32 passed; `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt` applied. Risk: item 5 (installer adds a systemd user service and edits GNOME keybindings), item 2 (history may hold secrets: dir 0700, password-manager copies skipped). `gentle-ai review assess` → unassessable while files are untracked; native review waits for work-unit commits (user commits only on request).
- **L8** Independent verifier: S1–S7 PASS (S3 structural, S2/S6 not tried live). Blocker B1: clipd accepted any SelectionNotify for its window and reused one property, so a late reply or an aborted INCR could store wrong bytes (deduced from code, not reproduced). No blocker in items 2 and 5.
- **L9** Correction batch: `is_reply` checks selection, target and property (RED 5 fail → GREEN); abandoned transfers delete their property and rotate among CLIPD_DATA0..3. Minor notes fixed: data dir forced to 0700 (RED → GREEN), StartLimitIntervalSec=0 and RestartSec=3, quoted paths (unit, desktop entry, shortcut via shlex), `--purge` uses the store's XDG rule, per-uid socket fallback, README notes on password managers and XWayland. Not fixed: FNV-64 dedupe collisions (negligible accidentally); uninstall always restores Super+V to the tray.
- **L10** Recheck: `cargo test --workspace` 38 passed; clippy 0 warnings; shortcut.py install×2/uninstall in isolated keyfile backend OK with quoted command; live clipd run stored text + 4K PNG + 3 rapid copies in order. Slow-owner scenario of B1 not reproduced (needs a fake X owner).
- **L11** Next: user approval for work-unit commits (then `gentle-ai review assess` per commit) and for running ./install.sh on the real session.
