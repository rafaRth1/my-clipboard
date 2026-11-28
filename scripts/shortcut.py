#!/usr/bin/env python3
"""Add or remove the GNOME Super+V shortcut for Clipboard History.

usage: shortcut.py install COMMAND | uninstall COMMAND

install:   frees Super+V from the notification list toggle (keeping its other
           bindings) and adds, or updates, a custom shortcut running COMMAND.
uninstall: removes custom shortcuts running COMMAND and gives Super+V back to
           the notification list toggle.
Other custom shortcuts are never touched.
"""
import ast
import shlex
import subprocess
import sys

MEDIA_KEYS = "org.gnome.settings-daemon.plugins.media-keys"
SCHEMA = MEDIA_KEYS + ".custom-keybinding"
KEYS_PATH = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings"
TRAY = ("org.gnome.shell.keybindings", "toggle-message-tray")
NAME = "Clipboard History"
BINDING = "<Super>v"


def get(*args):
    out = subprocess.check_output(["gsettings", "get", *args], text=True).strip()
    if out.startswith("@as"):
        return []
    return ast.literal_eval(out)


def put(*args):
    subprocess.check_call(["gsettings", "set", *args])


def paths_running(command):
    return [p for p in get(MEDIA_KEYS, "custom-keybindings") if get(f"{SCHEMA}:{p}", "command") == command]


def install(command):
    tray = get(*TRAY)
    kept = [b for b in tray if b.lower() != BINDING.lower()]
    if kept != tray:
        put(*TRAY, str(kept))

    paths = get(MEDIA_KEYS, "custom-keybindings")
    ours = next(iter(paths_running(command)), None)
    if ours is None:
        n = 0
        while f"{KEYS_PATH}/custom{n}/" in paths:
            n += 1
        ours = f"{KEYS_PATH}/custom{n}/"
        put(MEDIA_KEYS, "custom-keybindings", str(paths + [ours]))
    for field, value in (("name", NAME), ("command", command), ("binding", BINDING)):
        put(f"{SCHEMA}:{ours}", field, value)
    print(f"    shortcut stored at {ours}")


def uninstall(command):
    ours = paths_running(command)
    for path in ours:
        subprocess.call(["gsettings", "reset-recursively", f"{SCHEMA}:{path}"])
    paths = get(MEDIA_KEYS, "custom-keybindings")
    put(MEDIA_KEYS, "custom-keybindings", str([p for p in paths if p not in ours]))

    tray = get(*TRAY)
    if not any(b.lower() == BINDING.lower() for b in tray):
        put(*TRAY, str([BINDING, *tray]))


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("install", "uninstall"):
        sys.exit(__doc__)
    # GNOME splits the command with shell rules, so quote the program path.
    {"install": install, "uninstall": uninstall}[sys.argv[1]](shlex.quote(sys.argv[2]))
