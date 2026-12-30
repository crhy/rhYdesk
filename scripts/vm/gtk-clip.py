#!/usr/bin/env python3
"""The GTK program the rk12 reinstall gate drives on both machines.

    rk12-gtk-clip DIR

Opens a GTK3 window with two entries - one a password field, one plain - and a
clipboard the gate reads and writes over files in DIR. Commands arrive one per
line on DIR/commands.txt; each answer is one line appended to DIR/result.txt:

    password        the password entry's text, as the widget holds it
    focus           which entry has focus: password or plain
    clear           empty the password entry
    set TEXT        put TEXT on the clipboard
    get             the clipboard's text

The window is what a person would use: the gate types into it through a remote
session (so Shift really reaches the host), Shift+Tab moves focus through it,
and its clipboard carries the copy in both directions. Prints "ready" once the
window is shown and the command loop runs.
"""
import os
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gdk, Gtk  # noqa: E402


def main() -> int:
    if len(sys.argv) != 2:
        print(f"usage: {sys.argv[0]} DIR", file=sys.stderr)
        return 2
    directory = sys.argv[1]
    os.makedirs(directory, exist_ok=True)
    result_path = os.path.join(directory, "result.txt")
    cmd_path = os.path.join(directory, "commands.txt")
    if not os.path.exists(cmd_path):
        open(cmd_path, "a", encoding="utf-8").close()

    window = Gtk.Window(title="rk12 GTK fields")
    window.set_default_size(480, 160)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
    box.set_margin_top(12)
    box.set_margin_start(12)
    box.set_margin_end(12)
    box.pack_start(Gtk.Label(label="Password field:", xalign=0.0), False, False, 0)
    password = Gtk.Entry()
    password.set_visibility(False)
    box.pack_start(password, False, False, 0)
    box.pack_start(Gtk.Label(label="Plain field:", xalign=0.0), False, False, 0)
    plain = Gtk.Entry()
    box.pack_start(plain, False, False, 0)
    window.add(box)
    window.show_all()

    clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)

    def answer(text: str) -> None:
        with open(result_path, "a", encoding="utf-8") as handle:
            handle.write(text.replace("\n", " ") + "\n")

    def handle(command: str) -> None:
        command = command.strip()
        if not command:
            return
        print(f"cmd: {command}", flush=True)
        if command == "password":
            answer(f"password={password.get_text()}")
        elif command == "plain":
            answer(f"plain={plain.get_text()}")
        elif command == "focus":
            focused = window.get_focus()
            if focused is password:
                answer("focus=password")
            elif focused is plain:
                answer("focus=plain")
            else:
                answer("focus=none")
        elif command == "focuspassword":
            password.grab_focus()
            answer("focusset=password")
        elif command == "focusplain":
            plain.grab_focus()
            answer("focusset=plain")
        elif command == "clear":
            password.set_text("")
            answer("clear=ok")
        elif command.startswith("setpw "):
            password.set_text(command[6:])
            answer("setpw=ok")
        elif command.startswith("setplain "):
            plain.set_text(command[9:])
            answer("setplain=ok")
        elif command == "clearplain":
            plain.set_text("")
            answer("clearplain=ok")
        elif command.startswith("set "):
            clipboard.set_text(command[4:], -1)
            answer("set=ok")
        elif command == "get":
            # wait_for_text, not the .text property: this PyGObject has no
            # Clipboard.text attribute (the gate's copy check died on it).
            text = clipboard.wait_for_text()
            answer(f"clip={text if text is not None else ''}")
        else:
            answer(f"unknown={command}")

    # Every line is handled once and then dropped: re-handling the old lines put
    # an earlier focusplain back over the focus Shift+Tab had just moved.
    def poll_commands():
        try:
            with open(cmd_path, "r+", encoding="utf-8", errors="replace") as handle_file:
                data = handle_file.read()
                handle_file.seek(0)
                handle_file.truncate()
            for line in data.splitlines():
                try:
                    handle(line)
                except Exception as exc:  # one bad command must not stop the rest
                    answer(f"error={type(exc).__name__}:{exc}")
        except OSError:
            pass
        return True

    GLib.timeout_add(200, poll_commands)

    answer("startup=ok")
    print("ready", flush=True)
    Gtk.main()
    return 0


if __name__ == "__main__":
    sys.exit(main())