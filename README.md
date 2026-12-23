# Ottili Files — desktop app

Ottili Files for Windows, macOS and Linux. It keeps a folder on your computer in sync with your
[Ottili Files](https://files.ottili.one) spaces, backs up folders such as Documents, Desktop and
Pictures into your private space, and sits in the tray (menu bar on macOS) and in the file manager's sidebar.

This repository holds the **client only**. What a person may see, share or store is decided by the server; the app
contains no business logic and talks to the public Ottili Files API.

Languages: English, Deutsch, Français, Español, Italiano, Nederlands, Português, Polski.
What changed in each version: [CHANGELOG.md](CHANGELOG.md).

## Try it

Download the build for your system from the latest release:

- **Linux:** `ottili-files_<ver>_amd64.deb` (Debian/Ubuntu; `sudo apt install ./…deb`) or the
  `ottili-files-linux-….tar.gz` tarball (`sudo tar -xzf … -C /`), then start `ottili-files-app`.
- **Windows:** `OttiliFiles-Setup-<ver>-x64.exe` (per-user, no admin rights needed) or the portable zip.
- **macOS:** `OttiliFiles-<ver>-macos-arm64.dmg`, drag to Applications.

The first start walks you through sign-in (in your browser), the folder to sync and, optionally,
folders to back up.

```
ottili-files-app --staging     use the staging server (files.staging.ottili.one), with its own folder and sign-in
ottili-files-app --background  start without opening the status window
ottili-files-app --lang de     force a language
ottili-files-app --version     print the version
```

`ottili-files` is the same engine as a command line tool (`login`, `status`, `sync`, `run`, `backup …`).

Builds are not signed yet: Windows SmartScreen and macOS Gatekeeper will warn. On macOS use right-click → Open.

## Screenshots

| Status window | Folder backup | Choose folders |
| --- | --- | --- |
| ![The status window while files sync](docs/screenshots/panel-syncing.png) | ![Backup switches](docs/screenshots/settings-2.png) | ![Choosing folders](docs/screenshots/settings-1.png) |

Every screen and state can be drawn without a display, in any of the eight languages:
`cargo run -p ottili-files-gui --features headless --bin ottili-files-screenshots -- <dir> [lang]`.

## What it does

### Sync

- Two-way sync of one folder with your spaces; a file changed in two places is kept twice (a "conflict copy").
- **Choose folders** (Settings > Sync): an unticked folder stays in Ottili Files and leaves this computer only once
  everything in it has been uploaded. Nothing on the server is touched.
- Safety: a large batch of deletions or replacements is held until you decide; a file is never shown half written;
  what is replaced or removed is kept for a day in `.ottili-files/removed` inside the folder.
- A folder that holds the files of one account is not taken over by another one.
- **Pause** for 2, 8 or 24 hours, or until you resume.

### The window

- Says what is going on (up to date, syncing, paused, offline, signed out, disk full, something to look at), what
  is being transferred and what happened last, with the space used.
- Asks only when it has to: many deletions, a conflict, files that did not go through, full storage, a missing
  folder.
- Each file has "show in folder" and "open in browser" (point at it).

### Status marks in the file manager

| Mark | Meaning |
| --- | --- |
| green check | the same here and in Ottili Files |
| violet arrows | on its way, or not looked at yet |
| red sign | it did not work or cannot work; the window says why |
| grey dash | never synced (temporary and system files, names you listed) |

A right click offers "Open in Ottili Files" and "Copy link".

- **Linux: Nautilus, Nemo, Caja.** Switch it on under Settings > General (on by default after the first run). The app
  writes a small extension into your home folder; the system needs the Python bridge of the file manager
  (`python3-nautilus`, `nemo-python` or `python-caja`), and the file manager has to be restarted. Thunar and
  Dolphin have no marks. The extension is tested against the running app with a stand-in for the file manager; how
  a real file manager draws the marks has not been checked.
- **macOS: a Finder extension** (`packaging/macos/finder`). It compiles and is signed on the build server.
  **Not verified: it has never been loaded into a Finder**, so nobody has seen its marks or its menu. If it does not
  build, the app is packaged without it.
- **Windows:** no marks yet.

The marks come from the running app over a Unix socket that only your own user can open
(`~/.ottili-files/prod.sock`); it answers questions and changes nothing (`crates/core/src/status_socket.rs`).

### Folder backup

- One switch each for Desktop, Documents and Pictures (where your system says they are), and "Add folder".
- Copies go one way, into `Computer backups/<this computer>/` in your private space. **Files on this computer are
  never changed or deleted by a backup.** Changes made on the web do not come back. What you delete here stays in
  the backup, unless you untick that for the folder.
- Each folder shows its state and when it was last checked. A folder that cannot be found deletes nothing.
- Switching a folder off keeps what was saved. When another account signs in, all backups are switched off until
  switched on again.

### Also

- Sign-in by pairing this computer through the browser (PKCE on a loopback address). The device token lives in the
  system keychain (Windows, macOS) or in a private file (Linux). A device can be renamed or removed from the settings
  (or with `ottili-files device rename <name>`), when the server supports it.
- Tray icon, start at sign-in, notifications for "signed out", "many files removed", "changed in two places",
  "could not be synced", "disk full" and finished backups.
- A support log (`client.log`) in the data folder. A settings file that cannot be read is said so, nothing is synced with its choices missing, and a copy of it
  is kept (`settings.toml.bak`).
- A sidebar entry with the Ottili Files picture on Windows and Linux (Nautilus, Nemo, Thunar, Dolphin).

## Known limits (version 0.2)

- Renaming this computer does not move its backup folder: backups stay under `Computer backups/<old name>/` on the
  server until that folder is created again under the new name.
- **No "files on demand"** (placeholders that download when opened): everything you sync is stored on the computer.
  It needs macOS File Provider or Windows Cloud Files and is not built. Use "choose folders" to save space.
- Windows still uses the engine of version 0.2; the new engine runs on Linux and macOS. On Windows, "choose
  folders" only covers whole spaces, and pausing and backups run on the old engine. On macOS the app builds and
  passes its tests on the build server; nobody has used it on a Mac yet.
- Large files are transferred whole: only the parts that did not arrive are sent again, not only the changed ones.
- Links (symbolic) are left alone and not mirrored. A file with several names (hard links) is mirrored once per name.
- Windows and macOS builds are checked by automated builds and tests, but the interface has had less hands-on
  testing there than on Linux. Please report what you see.
- Not signed or notarised.

## How syncing works

The engine (`crates/sync`) keeps three trees: what the server has, what the disk has and what both agreed on last.
Every decision follows from comparing them; there is no list of pending jobs that a crash could leave wrong. It does
no input or output itself, so `crates/sim` runs it against a model disk and server with crashes and a bad network
(`cargo run --release -p ottili-files-sim -- 0 1000000`), and `crates/client` connects it to the real disk, a SQLite
store and the server. Every mistake the simulator found is a test in `crates/sim/tests/found.rs`.

## Click test on a Mac (not yet run by anyone)

1. `cargo build --release -p ottili-files-gui`, start `target/release/ottili-files-app` and sign in.
2. Create a file in the folder; it appears in Ottili Files on the web within a few seconds. Change it on the web; the
   change arrives in the folder.
3. Turn off Wi-Fi, change the file on the Mac and on the web, turn Wi-Fi on again: both versions are there, one as
   "conflict copy".
4. Delete more than 50 files at once: the app asks before anything is deleted on the server.

## Build

Rust 1.93 or newer.

```
cargo build --release -p ottili-files-gui -p ottili-files-cli
cargo test --workspace
```

On Linux the build needs `libdbus-1-dev`, `libxkbcommon-dev` and a few X11/Wayland headers (see `.github/workflows/ci.yml`).
If an older dependency does not support your Rust version, use `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback`.

Layout: `crates/core` (sync engine, API client, no UI), `crates/cli` (command line), `crates/gui` (Slint interface,
tray, file manager integration). `cargo run -p ottili-files-gui --features headless --bin ottili-files-screenshots -- <dir> [lang]`
draws every screen into PNG files.

Releasing (artifacts, checklist, dry runs): see [RELEASE.md](RELEASE.md).

## Troubleshooting

- **The browser did not open during sign-in.** The window shows the pairing address — type it into any browser.
- **"Needs your attention".** Open Ottili Files: the window names the file and the reason. The recent-activity
  list keeps the last 30 events. Most common causes: the server is unreachable (it retries by itself), or a name
  cannot be used on this computer (the file is left out, nothing is lost).
- **"No connection".** Shown while the server cannot be reached, even when nothing is syncing. Syncing resumes
  by itself; nothing is deleted while offline.
- **Both versions of a file are kept.** When a file changed here and there at the same time, the local
  version is renamed to `… (conflict copy, <computer>)` and the server version stays. Nothing is lost.
- **Many files were removed?** Large batches of deletions are held back until you decide in the window.
  What is removed from the folder is kept for a day in `.ottili-files/removed`; in Ottili Files it is in the trash.
- **Where is my data?** Settings → Advanced → Open data folder (state database, log file, token). The sync
  folder itself is where you put it during setup; change it in Settings → Sync.
- **Something looks wrong?** Settings → Advanced → Reset sync memory makes the next run compare everything
  again. It forgets what was synced; it never deletes files.
- **Windows SmartScreen / macOS Gatekeeper warn.** The builds are not signed yet (see above). Right-click → Open
  on macOS; More info → Run anyway on Windows.

## Licence

GPL-3.0-only, see `LICENSE`. The interface uses [Slint](https://slint.dev) under its GPL-3.0 option.
