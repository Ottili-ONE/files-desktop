# Ottili Files — desktop app

Ottili Files for Windows, macOS and Linux. It keeps a folder on your computer in sync with your
[Ottili Files](https://files.ottili.one) spaces, backs up folders such as Documents, Desktop and
Pictures into your private space, and sits in the tray (menu bar on macOS) and in the file manager's sidebar.

This repository holds the **client only**. What a person may see, share or store is decided by the server; the app
contains no business logic and talks to the public Ottili Files API.

Languages: English, Deutsch, Français, Español, Italiano, Nederlands, Português, Polski.

## Try it

Download the build for your system from the latest release, unpack it and start `ottili-files-app`
(`ottili-files-app.exe` on Windows). The first start walks you through sign-in (in your browser), the folder
to sync and, optionally, folders to back up.

```
ottili-files-app --staging     use the staging server (files.staging.ottili.one), with its own folder and sign-in
ottili-files-app --background  start without opening the status window
ottili-files-app --lang de     force a language
```

`ottili-files` is the same engine as a command line tool (`login`, `status`, `sync`, `run`, `backup …`).

Builds are not signed yet: Windows SmartScreen and macOS Gatekeeper will warn. On macOS use right-click → Open.

## What it does

- Two-way sync of one folder with the spaces you choose; conflicts keep both versions (a "conflicted copy").
- Safety: a large batch of deletions is held until you confirm; deletions go to the system trash; downloads are
  written to a temporary file first.
- Backup of whole computer folders into `Computer backups/<this computer>/` in your private space. Backups only
  upload; you can choose to keep files in the backup after you delete them here.
- Sign-in by pairing this computer through the browser (PKCE on a loopback address). The device token lives in the
  system keychain (Windows, macOS) or in a private file (Linux). A device can be removed from the settings.
- Tray icon with status, start at sign-in, desktop notifications for "signed out" and "many files removed".
- File manager: a sidebar entry with the Ottili Files picture on Windows (like OneDrive) and Linux
  (Nautilus, Nemo, Thunar, Dolphin). macOS has no supported way to add a sidebar favourite from a program.

## Known limits (version 0.1)

- No on-demand placeholders ("files on demand"): everything you sync is stored on the computer.
- Empty files cannot be stored by the server yet and are skipped.
- Windows and macOS builds are checked by automated builds and tests, but the interface has had less hands-on
  testing there than on Linux. Please report what you see.
- Not signed or notarised.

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

## Licence

GPL-3.0-only, see `LICENSE`. The interface uses [Slint](https://slint.dev) under its GPL-3.0 option.
