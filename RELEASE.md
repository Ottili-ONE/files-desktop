# Releasing Ottili Files

Everything below happens from this repository. The program code and the packaging scripts always come
from the same tagged commit; nothing is assembled from two sources.

## What a release contains

| Artifact | Built by | Notes |
| --- | --- | --- |
| `ottili-files_<ver>_<arch>.deb` | `packaging/linux/build-linux.sh` | Debian/Ubuntu package; installs the app, the CLI, the sidebar/desktop entry and the icons |
| `ottili-files-linux-<arch>.tar.gz` | `packaging/linux/build-linux.sh` | The same tree without a package manager: `sudo tar -xzf … -C /` |
| `OttiliFiles-Setup-<ver>-x64.exe` | `packaging/windows/installer.nsi` | Per-user NSIS installer (no admin rights); Start menu + desktop shortcut, entry in "Apps & features" |
| `ottili-files-windows-x86_64.zip` | CI | The two binaries, portable |
| `OttiliFiles-<ver>-macos-<arm64>.dmg` | `packaging/macos/build-dmg.sh` | `.app` bundle (ad-hoc signed) in a disk image |
| `SHA256SUMS.txt` | CI | Hashes of everything above |

Builds are **not signed**: Windows SmartScreen and macOS Gatekeeper will warn
(right-click → Open on macOS). Signing and notarisation are open work, not part of this checklist.

## Checklist

1. **Green baseline.** `main` (or the release branch) passes CI on all three operating systems,
   including the headless screenshot smoke test. `tq cargo test --workspace --features ottili-files-gui/headless`
   passes locally.
2. **Bump the version.** One line: `version` under `[workspace.package]` in `Cargo.toml`.
   The app shows this same version in Settings → Advanced and in `ottili-files --version`.
   Regenerate `Cargo.lock` (`cargo update -w`). The version line lives on Settings → Advanced and
   in `ottili-files --version`; the committed `docs/screenshots/` set is a stable subset without
   that tab, so a version bump alone changes no screenshot (re-render all 20 with
   `ottili-files-screenshots` to confirm the rest is byte-stable).
3. **Write the CHANGELOG entry.** `CHANGELOG.md` is kept per version, newest first; the entry
   prepared for the upcoming version gets its real date when the tag is made.
4. **Commit and push;** wait for CI green on the commit.
5. **Tag and draft the release** (owner's action): tag the commit `vX.Y.Z` and create a GitHub
   release for it as a **draft** (title, e.g. "Ottili Files desktop app 0.2.0"). The release must
   exist before the workflow runs — the workflow never creates or deletes releases.
6. **Run the release workflow** (Actions → Release → Run workflow):
   - `tag`: the tag from step 5 (e.g. `v0.2.0`).
   - `upload`: leave on.
   The workflow builds Linux, Windows and macOS in parallel and attaches every artifact,
   then writes `SHA256SUMS.txt`. Re-running it for the same tag replaces the artifacts (`--clobber`).
7. **Verify the artifacts** on each operating system before publishing the release:
   - Linux: install the `.deb` (`sudo apt install ./ottili-files_*.deb`), check the app starts,
     the sidebar entry appears, `ottili-files --version` prints the version; remove it again.
   - Windows: run the installer as a normal user, check the shortcuts, the "Apps & features" entry,
     first-run sign-in, then uninstall and confirm the folder is gone but the settings in the home
     folder survive (a reinstall must pick them up).
   - macOS: open the `.dmg`, drag to Applications, start once (Gatekeeper: right-click → Open).
8. **Publish the release** (owner's action) and note the known limits below in the release notes.
9. **Smoke against the real server** with one signed-in computer per platform: create a file in the
   sync folder, see it arrive; change it on the web, see it arrive back. Read-only use of
   `files.staging.ottili.one` is fine for this; never run destructive tests against it.

## Test runs

A dry run that builds everything without touching a release: Actions → Release → Run workflow with
`upload` off and `source_ref` set to the branch to test.

## Known limits (state these in the release notes until they are fixed)

- Builds are unsigned (SmartScreen / Gatekeeper warnings).
- No automatic update check: people update by downloading the new release, as in "Try it" in the README.
- The Windows installer script is exercised by the release workflow itself; its first release run is
  the verification. The Linux `.deb`/tarball script and the macOS `.dmg` script are verified
  locally on the release commit before the tag (v0.1.0 shipped a tarball, not a `.deb`; the
  workflow is the first run that builds every artifact from one tagged commit).
- No AppImage/Flatpak yet: the `.deb` and the tarball cover Debian/Ubuntu and everything else.
- Empty files cannot be stored by the server yet and are skipped.