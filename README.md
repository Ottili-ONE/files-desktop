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

| Status panel | Sign-in (the address stays visible if no browser opens) | Settings |
| --- | --- | --- |
| ![The status panel](docs/screenshots/panel-ok.png) | ![Signing in](docs/screenshots/onboarding-1.png) | ![Sync settings](docs/screenshots/settings-1.png) |

Every screen can be drawn without a display, in any of the eight languages:
`cargo run -p ottili-files-gui --features headless --bin ottili-files-screenshots -- <dir> [lang]`.
The CI runs this on Windows, macOS and Linux, so what you see is what ships.

## What it does

- Two-way sync of one folder with the spaces you choose; conflicts keep both versions (a "conflict copy").
- Safety: a large batch of deletions or replacements is held until you confirm; a file is never shown half written;
  what is replaced or removed is kept for a day in `.ottili-files/removed` inside the folder. On Windows deletions
  go to the system trash.
- A folder that holds the files of one account is not taken over by another one.
- Backup of whole computer folders into `Computer backups/<this computer>/` in your private space. Backups only
  upload; you can choose to keep files in the backup after you delete them here. The settings show when each
  folder last backed up, and a desktop notification says when a backup finished.
- Sign-in by pairing this computer through the browser (PKCE on a loopback address). The device token lives in the
  system keychain (Windows, macOS) or in a private file (Linux). A device can be renamed or removed from the settings
  (or with `ottili-files device rename <name>`), when the server supports it; removing asks first — the row says what
  it means and waits for an explicit yes. If no
  browser opens, the pairing address is shown in the window so you can type it into any browser.
- Tray icon with status, start at sign-in, desktop notifications for "signed out", "many files removed",
  "a file was changed in two places" and "some files could not be synced". The panel shows when the server is
  not reachable, even while nothing is syncing.
- A support log (`client.log`) in the data folder, written from the first line on, including panics.
- A settings file that cannot be read never fails silently: the app says so, starts from its usual defaults, and
  keeps a recovery copy (`settings.toml.bak`) next to the broken file.
- File manager: a sidebar entry with the Ottili Files picture on Windows (like OneDrive) and Linux
  (Nautilus, Nemo, Thunar, Dolphin). macOS has no supported way to add a sidebar favourite from a program.

## Known limits (version 0.2)

- Renaming this computer does not move its backup folder: backups stay under `Computer backups/<old name>/` on the
  server until that folder is created again under the new name.
- No on-demand placeholders ("files on demand"): everything you sync is stored on the computer.
- Windows still uses the engine of version 0.2; the new engine runs on Linux and macOS. The macOS build has not
  been run yet.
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
- **Both versions of a file are kept.** When a file changed here and there at the same time, the older local
  version is renamed to `… (conflict copy <computer> <time>)` and the server version stays. Nothing is lost.
- **Many files were removed?** Large batches of deletions are held back until you confirm them in the window.
  Deletions that go through land in the system trash, not the void.
- **Where is my data?** Settings → Advanced → Open data folder (state database, log file, token). The sync
  folder itself is where you put it during setup; change it in Settings → Sync.
- **Something looks wrong?** Settings → Advanced → Reset sync memory makes the next run compare everything
  again. It forgets what was synced; it never deletes files.
- **Windows SmartScreen / macOS Gatekeeper warn.** The builds are not signed yet (see above). Right-click → Open
  on macOS; More info → Run anyway on Windows.

## Licence

GPL-3.0-only, see `LICENSE`. The interface uses [Slint](https://slint.dev) under its GPL-3.0 option.
