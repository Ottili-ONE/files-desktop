# Ottili Files: status marks and two menu entries in the file manager. Written by the Ottili Files app, which
# replaces this file when it changes; switch it off in the app under Settings > General.
# It only asks the running app what a file is. It changes nothing.
import json
import socket
import time
from collections import OrderedDict

from gi.repository import Gio, GLib, GObject
from gi.repository import @MANAGER@ as FileManager

SOCKET = @SOCKET@
OPEN_TEXT = @OPEN@
COPY_TEXT = @COPY@
EMBLEMS = {"synced": "ottili-synced", "syncing": "ottili-syncing", "problem": "ottili-problem", "excluded": "ottili-excluded"}
# How many files on screen are watched for a change of their mark.
WATCHED = 3000
BATCH = 500


def ask(question):
    """One question to the app. None if it does not answer: then there are no marks, never wrong ones."""
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as line:
            line.settimeout(0.5)
            line.connect(SOCKET)
            line.sendall((json.dumps(question) + "\n").encode("utf-8", "surrogateescape"))
            answer = b""
            while not answer.endswith(b"\n"):
                part = line.recv(65536)
                if not part:
                    return None
                answer += part
        return json.loads(answer)
    except (OSError, ValueError):
        return None


def states(paths):
    answer = ask({"paths": paths})
    files = (answer or {}).get("files")
    if not isinstance(files, list) or len(files) != len(paths):
        return [{"state": "none", "url": None}] * len(paths)
    return files


def path_of(item):
    if item.get_uri_scheme() != "file":
        return None
    location = item.get_location()
    path = location.get_path() if location is not None else None
    # A name that is not text cannot be asked about.
    try:
        path and path.encode("utf-8")
    except UnicodeEncodeError:
        return None
    return path


class Roots:
    """The folders that have marks. Files elsewhere are not asked about."""

    def __init__(self):
        self.all = []
        self.until = 0.0

    def holds(self, path):
        if time.monotonic() >= self.until:
            answer = ask({"roots": True})
            self.all = [r.rstrip("/") for r in (answer or {}).get("roots", [])]
            self.until = time.monotonic() + 10
        return any(path == root or path.startswith(root + "/") for root in self.all)


class OttiliFiles(GObject.GObject, FileManager.InfoProvider, FileManager.MenuProvider):
    def __init__(self):
        super().__init__()
        self.roots = Roots()
        self.shown = OrderedDict()
        GLib.timeout_add_seconds(3, self.refresh)

    def update_file_info(self, item):
        path = path_of(item)
        if path is None or not self.roots.holds(path):
            return
        state = states([path])[0]["state"]
        if state in EMBLEMS:
            item.add_emblem(EMBLEMS[state])
        self.shown[path] = (item, state)
        self.shown.move_to_end(path)
        while len(self.shown) > WATCHED:
            self.shown.popitem(last=False)

    def refresh(self):
        """A mark that changed is drawn again."""
        paths = list(self.shown)
        for start in range(0, len(paths), BATCH):
            part = paths[start:start + BATCH]
            for path, now in zip(part, states(part)):
                item, before = self.shown.get(path, (None, None))
                if item is not None and now["state"] != before:
                    del self.shown[path]
                    item.invalidate_extension_info()
        return True

    def get_file_items(self, *args):
        files = args[-1]
        if len(files) != 1:
            return []
        path = path_of(files[0])
        if path is None or not self.roots.holds(path):
            return []
        url = states([path])[0]["url"]
        if not url:
            return []
        open_item = FileManager.MenuItem(name="OttiliFiles::open", label=OPEN_TEXT)
        open_item.connect("activate", lambda *_: Gio.AppInfo.launch_default_for_uri(url, None))
        copy_item = FileManager.MenuItem(name="OttiliFiles::copy", label=COPY_TEXT)
        copy_item.connect("activate", lambda *_: copy_text(url))
        return [open_item, copy_item]

    def get_background_items(self, *args):
        return []


def copy_text(text):
    from gi.repository import Gdk

    display = Gdk.Display.get_default()
    if hasattr(display, "get_clipboard"):
        display.get_clipboard().set(text)
    else:
        from gi.repository import Gtk

        clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
        clipboard.set_text(text, -1)
        clipboard.store()
