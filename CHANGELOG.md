# Changelog

Notable changes to the Ottili Files desktop app, newest version first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the app adheres to
[semantic versioning](https://semver.org/spec/v2.0.0.html). Releases are tagged by the project
owner; [RELEASE.md](RELEASE.md) is the checklist that gets one out the door.

## [0.3.0] — 2026-12-23

The desktop wave: a new window and settings, a new sync engine for Linux and macOS, status marks in the file
manager, choosing folders and folder backup.

### Added

- New window, settings and first run.
- A new sync engine for Linux and macOS (stage 4). The window says what happens to each file. It needs the new
  server side, which is **not yet on files.ottili.one** (the default server) and **not yet deployed to
  files.staging.ottili.one** either. Sync on Linux and macOS against the current servers is therefore not verified
  with this build.
- Status marks in Nautilus, Nemo and Caja (Linux) and a Finder extension for macOS. Neither has been checked in a
  real file manager: the Linux marks depend on the file manager's Python bridge, the macOS extension has never been
  loaded into a Finder.
- Choose which folders are on this computer.
- Folder backup: one switch each for Desktop, Documents and Pictures, state per folder, its own thread; switched
  off when another account signs in. Backups no longer come down again into the sync folder.
- Pause for 2, 8 or 24 hours. "Show in folder" and "open in browser" per file.

### Known limits

- Builds are **not signed**: Windows SmartScreen and macOS Gatekeeper will warn (on macOS: right-click, Open).
- Windows still uses the older sync engine and has no file marks.
- The macOS Finder extension has never been loaded in a real Finder; the Linux marks have only been tested against
  a stand-in for the file manager.
- The window has never been run on a real desktop by the people who built it; the screens are tested headless only.
- No automatic update check: download the new release to update.
- Rename is label-only (the remote backup folder keeps its old name); no files-on-demand placeholders; empty files
  are skipped by the server.

### Trying the staging server

The default server is files.ottili.one. To use the test server, start the app with `--staging`. It has its own
sign-in, its own sync folder (`Ottili Files (staging)`) and its own settings:

    ottili-files-app --staging          # the window
    ottili-files --staging login        # the command line tool, then e.g. ottili-files --staging status

Staging does not have the new server side yet either, so the new sync engine has nothing to talk to there today.

## [0.2.0] — prepared 2026-12-21, tagging pending (owner's call)

The trust wave: the app tells you what it is doing and what happened, it asks before it takes
something away, and the release machinery (packages, workflow, checks) is in place.

### Added

- **Sync health you can see.** The window, the tray and the CLI show the same facts: syncing or
  idle, when the last sync was, quota used, and how many files a held deletion batch contains.
  The panel says so when the server is not reachable, even while nothing is syncing
  (29c387a, 7ea8e44).
- **Desktop notifications** for sign-out, sync errors, conflicted files, held deletions and
  finished backups — with the reason, in your language (29c387a, 5f58a20).
- **A support log** (`client.log`, 2 MB rotation, UTC) written from the first line on, including
  panics, in the app, the daemon and the CLI (29c387a).
- **Sign-in that admits what happened.** When no browser opens, the pairing address stays visible
  so you can type it into any browser; the window says when the browser did not open, when the
  sign-in was refused or ran out of time (29c387a, a1f36f0).
- **Rename a computer** from the settings or with `ottili-files device rename <name>`, behind a
  capability probe that leaves older servers untouched; a refused name keeps the line open, and a
  computer that vanished says the sign-in ended (27a2b4d, f8518ce, b042341).
- **Removing a computer asks first.** The Remove row now shows what removal means and waits for
  an explicit "Yes, remove"; this computer's own row never offers it (this wave).
- **Per-folder "last backup" time** in the settings and in `ottili-files backup list`, plus a
  notification when a backup finished (5f58a20, f6978d5).
- **CLI parity and honesty**: `ottili-files version`, localized errors shared with the window,
  and output that survives a closed pipe (`ottili-files run | head`) without panicking
  (7ea8e44, f6978d5, 9018447, c1817f6).
- **Headless GUI E2E harness**: the real settings window driven through its own callbacks against
  a live door — the rename flow, the remove flow and old-server behaviour are proven end to end,
  recorded as JSONL next to the CLI E2E's (dbb9fd6, this wave). Test tooling; never in a
  shipping build.
- **Release machinery**: Linux `.deb` + tarball, per-user Windows NSIS installer, macOS `.dmg`,
  one release workflow that builds every artifact for a tag, `SHA256SUMS.txt`, and a checklist
  (0fed5b9). Clippy is a hard gate on all three operating systems (9ad6f48, 7669ecc).
- **First-run safety**: nothing syncs to a default folder before you have chosen one (29c387a).
- macOS: `.app` bundle with Dock icon and `.dmg` (1b6e4e0).

### Changed

- **Settings saves merge** on top of the file as it is now, so the app, the daemon and the CLI no
  longer undo each other's changes when two of them write at once (e0c8059).
- The account line names this computer **as the server knows it** (a rename shows up right away),
  and says "Not signed in" after signing out instead of claiming a session (f8518ce, dbb9fd6).
- A corrupt settings file no longer resets every choice silently: one warning in the log, the
  usual defaults, and a `settings.toml.bak` recovery copy beside it (9018447, 4739ce8, a1f36f0).
- One quota rule and one backup-pair naming rule live in the core, shared by window and CLI
  (9018447, a7e7cb7, this wave finished the cleanup).

### Fixed

- Instant crash on macOS: one copy of the menu library (d25b966).
- `ottili-files run` no longer panics when its stdout closes (c1817f6).
- Renaming a computer that is already gone says the sign-in ended, not "this server cannot
  rename computers yet" (b042341).

### Known limits

The same list as the README's "Known limits", stated in every release until they are fixed:
unsigned builds (SmartScreen/Gatekeeper warnings), no automatic update check, rename is
label-only (the remote backup folder keeps its old name), no files-on-demand placeholders, empty
files are skipped by the server, and Windows/macOS interfaces have had less hands-on testing.

## [0.1.0] — 2026-12-20 (test pre-release)

- The first Ottili Files desktop app: two-way sync of chosen folders with the spaces you pick,
  backup of computer folders into your private space, tray icon, file-manager sidebar entry,
  first-run pairing through the browser (PKCE), eight languages, and the command line tool
  `ottili-files` (b7b1928).

[0.3.0]: https://github.com/Ottili-ONE/files-desktop/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/Ottili-ONE/files-desktop/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Ottili-ONE/files-desktop/releases/tag/v0.1.0