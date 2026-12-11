#!/usr/bin/env python3
# M0 测试目标：GTK3 窗口，供 uinput / AT-SPI 操作与读回。
import json
import os
import sys
import time

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk, GLib  # noqa: E402

clicks = 0


def emit(**kw):
    kw.setdefault("ts_ms", int(time.time() * 1000))
    print(json.dumps(kw, ensure_ascii=False), flush=True)


def main():
    win = Gtk.Window(title="dendro-m0-target")
    win.set_default_size(420, 240)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
    win.add(box)

    label = Gtk.Label(label="clicks=0")
    label.set_name("counter")
    entry = Gtk.Entry()
    entry.set_name("entry")
    button = Gtk.Button(label="clickme")
    button.set_name("clickme")
    box.pack_start(label, False, False, 4)
    box.pack_start(entry, False, False, 4)
    box.pack_start(button, False, False, 4)

    def on_clicked(_btn):
        global clicks
        clicks += 1
        label.set_text(f"clicks={clicks}")
        emit(ev="clicked", n=clicks)

    def on_changed(e):
        emit(ev="entry_changed", text=e.get_text())

    button.connect("clicked", on_clicked)
    entry.connect("changed", on_changed)

    def on_destroy(*_a):
        Gtk.main_quit()

    def on_motion(_w, e):
        emit(ev="motion", x=e.x, y=e.y, sx=e.x_root, sy=e.y_root)
        return False

    def on_press(_w, e):
        emit(ev="press", x=e.x, y=e.y, sx=e.x_root, sy=e.y_root, button=e.button)
        return False

    def on_focus(_w, e):
        emit(ev="focus", focus=e.in_)
        return False

    win.add_events(
        Gdk.EventMask.POINTER_MOTION_MASK
        | Gdk.EventMask.BUTTON_PRESS_MASK
        | Gdk.EventMask.BUTTON_RELEASE_MASK
        | Gdk.EventMask.FOCUS_CHANGE_MASK
    )
    win.connect("motion-notify-event", on_motion)
    win.connect("button-press-event", on_press)
    win.connect("focus-in-event", on_focus)
    win.connect("focus-out-event", on_focus)

    def tick():
        w = win.get_window()
        if w:
            seat = win.get_display().get_default_seat()
            ptr = seat.get_pointer()
            res = w.get_device_position(ptr)
            if res is not None:
                emit(ev="ptr", x=int(res[0]), y=int(res[1]), mask=int(res[2]))
        return True

    GLib.timeout_add(300, tick)

    win.connect("destroy", on_destroy)
    win.show_all()
    if os.environ.get("DENDRO_FULLSCREEN") == "1":
        win.fullscreen()
    emit(ev="ready", title="dendro-m0-target")
    GLib.timeout_add(500, lambda: (emit(ev="alive"), True)[1])
    Gtk.main()


if __name__ == "__main__":
    sys.exit(main())
