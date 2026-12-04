"""A small GTK 3 window for the accessibility tests: a field, a button that
counts its clicks into a label, and a check box."""

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gtk  # noqa: E402

window = Gtk.Window(title="Counter")
window.set_default_size(320, 200)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
entry = Gtk.Entry()
entry.set_text("draft")
entry.get_accessible().set_name("Note")
count = Gtk.Button(label="Count")
label = Gtk.Label(label="clicks: 0")
agree = Gtk.CheckButton(label="Agree")
clicks = 0


def counted(_):
    global clicks
    clicks += 1
    label.set_text(f"clicks: {clicks}")


count.connect("clicked", counted)
for widget in (entry, count, label, agree):
    box.add(widget)
window.add(box)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
