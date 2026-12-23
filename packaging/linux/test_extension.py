# Runs the installed file manager extension against a running status socket, with stand-ins for the file manager.
# Used by the tests of `crates/core/src/marks.rs`: test_extension.py <installed extension> <backed up folder>
import importlib.util
import os
import sys
import types

script, folder = sys.argv[1], sys.argv[2]
timers, opened = [], []


class Base:
    pass


class Object:
    def __init__(self):
        pass


class MenuItem:
    def __init__(self, name, label):
        self.name, self.label = name, label

    def connect(self, _signal, action):
        self.activate = action


repository = types.ModuleType("gi.repository")
repository.GObject = types.SimpleNamespace(GObject=Object)
repository.GLib = types.SimpleNamespace(timeout_add_seconds=lambda _seconds, action: timers.append(action))
repository.Gio = types.SimpleNamespace(AppInfo=types.SimpleNamespace(launch_default_for_uri=lambda url, _: opened.append(url)))
repository.Nautilus = types.SimpleNamespace(InfoProvider=Base, MenuProvider=type("MenuProvider", (), {}), MenuItem=MenuItem)
sys.modules["gi"] = types.ModuleType("gi")
sys.modules["gi.repository"] = repository

spec = importlib.util.spec_from_file_location("ottili_files", script)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class File:
    def __init__(self, path, scheme="file"):
        self.path, self.scheme, self.emblems, self.invalidated = path, scheme, [], 0

    def get_uri_scheme(self):
        return self.scheme

    def get_location(self):
        return types.SimpleNamespace(get_path=lambda: self.path)

    def add_emblem(self, name):
        self.emblems.append(name)

    def invalidate_extension_info(self):
        self.invalidated += 1


extension = module.OttiliFiles()
saved, new, outside, remote = File(os.path.join(folder, "saved.txt")), File(os.path.join(folder, "new.txt")), File("/etc/hostname"), File(folder, "sftp")
for item in (saved, new, outside, remote):
    extension.update_file_info(item)
assert saved.emblems == ["ottili-synced"], saved.emblems
assert new.emblems == ["ottili-syncing"], new.emblems
assert outside.emblems == [] and remote.emblems == []

entries = extension.get_file_items([saved])
assert [e.label for e in entries] == ["In Ottili Files öffnen", 'Link "kopieren"'], [e.label for e in entries]
entries[0].activate(None)
assert opened == ["https://files.example/files?file=fil_1"], opened
assert extension.get_file_items([new]) == [], "nothing to open for what the server does not have"
assert extension.get_file_items(None, [saved, new]) == []

assert timers and timers[0]() is True
assert saved.invalidated == 0
with open(saved.path, "a") as out:
    out.write(" changed")
timers[0]()
assert saved.invalidated == 1, "a mark that changed is asked for again"

# Without the app there are no marks, and nothing breaks.
module.SOCKET = os.path.join(folder, "no.sock")
fresh = module.OttiliFiles()
item = File(saved.path)
fresh.update_file_info(item)
assert item.emblems == []
print("ok")
