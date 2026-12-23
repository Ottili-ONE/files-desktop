//! Puts the sync folder where people look for it: in the sidebar of the file manager, with the Ottili Files
//! picture on it, and the app in the launcher. Everything here is per user (no administrator rights) and
//! undone by [`unlink`]. Failures are returned, never fatal: the folder works without any of this.
//!
//! * Linux: a bookmark that Nautilus, Nemo, Thunar and Caja share, a `.directory` file (Dolphin) plus the
//!   `custom-icon` attribute (GNOME), and a launcher entry.
//! * Windows: a navigation-pane entry (like OneDrive's) written under `HKEY_CURRENT_USER` with `reg.exe`.
//! * macOS: Finder offers no supported way to add a sidebar favourite from a program, so nothing is added
//!   there; the folder is still opened from the app and from the Dock/menu bar icon.
use ottili_files_core::config::{Env, Paths};
use std::path::{Path, PathBuf};

pub fn display_name(env: Env) -> &'static str { if env.is_staging() { "Ottili Files (staging)" } else { "Ottili Files" } }

/// Whether this system has anything to add (so the settings page can say so honestly).
pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "windows"));

pub fn link(env: Env, paths: &Paths, root: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")] { linux::link(env, paths, root) }
    #[cfg(target_os = "windows")] { windows::link(env, paths, root) }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))] { let _ = (env, paths, root); Ok(()) }
}

pub fn unlink(env: Env, paths: &Paths, root: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")] { linux::unlink(env, paths, root) }
    #[cfg(target_os = "windows")] { windows::unlink(env, paths, root) }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))] { let _ = (env, paths, root); Ok(()) }
}

#[allow(dead_code)]
fn icon_file(paths: &Paths, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(&paths.data_dir).map_err(|e| e.to_string())?;
    let p = paths.data_dir.join(name);
    if std::fs::read(&p).map(|b| b != bytes).unwrap_or(true) { std::fs::write(&p, bytes).map_err(|e| e.to_string())?; }
    Ok(p)
}

#[allow(dead_code)]
pub(crate) fn percent_encode_path(p: &str) -> String {
    let mut out = String::new();
    for b in p.bytes() {
        match b { b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char), _ => out.push_str(&format!("%{b:02X}")) }
    }
    out
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::icon;

    fn home() -> Result<PathBuf, String> { std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| "no home folder".to_string()) }
    fn config_home() -> Result<PathBuf, String> { Ok(std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(home()?.join(".config"))) }
    fn data_home() -> Result<PathBuf, String> { Ok(std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(home()?.join(".local/share"))) }
    fn uri(root: &Path) -> String { format!("file://{}", percent_encode_path(&root.to_string_lossy())) }

    pub fn link(env: Env, paths: &Paths, root: &Path) -> Result<(), String> {
        let name = display_name(env);
        let icon = icon_file(paths, "mark-256.png", icon::png_file(256))?;
        let mut first_error = None;
        let mut note = |r: Result<(), String>| if let Err(e) = r { first_error.get_or_insert(e); };
        note(bookmark(&uri(root), name, true));
        note(std::fs::write(root.join(".directory"), format!("[Desktop Entry]\nIcon={}\n", icon.display())).map_err(|e| e.to_string()));
        // GNOME Files reads this attribute; when `gio` is missing the bookmark and `.directory` still work.
        let _ = std::process::Command::new("gio").args(["set", "-t", "string"]).arg(root).arg("metadata::custom-icon").arg(format!("file://{}", percent_encode_path(&icon.to_string_lossy()))).output();
        note(launcher(env, name, &icon, true));
        first_error.map_or(Ok(()), Err)
    }

    pub fn unlink(env: Env, _paths: &Paths, root: &Path) -> Result<(), String> {
        let _ = std::fs::remove_file(root.join(".directory"));
        let _ = std::process::Command::new("gio").args(["set", "-t", "unset"]).arg(root).arg("metadata::custom-icon").output();
        let a = bookmark(&uri(root), display_name(env), false);
        let b = launcher(env, display_name(env), Path::new(""), false);
        a.and(b)
    }

    /// Adds or removes one line of the shared bookmark list. Lines we did not write are never touched.
    fn bookmark(uri: &str, name: &str, add: bool) -> Result<(), String> {
        let file = config_home()?.join("gtk-3.0/bookmarks");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let ours = |l: &str| l == uri || l.starts_with(&format!("{uri} "));
        let has = text.lines().any(ours);
        if add == has { return Ok(()); }
        let mut lines: Vec<&str> = text.lines().filter(|l| !ours(l)).collect();
        let line = format!("{uri} {name}");
        if add { lines.push(&line); }
        if let Some(dir) = file.parent() { std::fs::create_dir_all(dir).map_err(|e| e.to_string())?; }
        std::fs::write(&file, lines.join("\n") + "\n").map_err(|e| e.to_string())
    }

    fn launcher(env: Env, name: &str, icon: &Path, add: bool) -> Result<(), String> {
        let file = data_home()?.join("applications").join(if env.is_staging() { "ottili-files-staging.desktop" } else { "ottili-files.desktop" });
        if !add { return match std::fs::remove_file(&file) { Ok(()) => Ok(()), Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), Err(e) => Err(e.to_string()) }; }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut exec = format!("\"{}\"", exe.display());
        if env.is_staging() { exec.push_str(" --staging"); }
        let body = format!("[Desktop Entry]\nType=Application\nName={name}\nComment=Your files, on this computer and everywhere else\nExec={exec}\nIcon={}\nCategories=Network;FileTransfer;\nTerminal=false\nStartupNotify=false\n", icon.display());
        std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&file, body).map_err(|e| e.to_string())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn paths_become_valid_uris() {
            assert_eq!(uri(Path::new("/home/anna/Ottili Files")), "file:///home/anna/Ottili%20Files");
            assert_eq!(uri(Path::new("/home/anna/Über")), "file:///home/anna/%C3%9Cber");
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use crate::icon;
    use std::process::Command;

    fn guid(env: Env) -> &'static str { if env.is_staging() { "{6A3F0E52-5D1B-4C7E-9B0A-2F4D6C81E7A4}" } else { "{B1C4D7E9-3A52-4F68-8D0B-5E9A21C7F3D6}" } }

    fn reg(args: &[&str]) -> Result<(), String> {
        let out = Command::new("reg").args(args).output().map_err(|e| e.to_string())?;
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
    }

    pub fn link(env: Env, paths: &Paths, root: &Path) -> Result<(), String> {
        let name = display_name(env);
        let ico = icon_file(paths, "ottili-files.ico", &icon::ico_file())?;
        let g = guid(env);
        let key = format!(r"HKCU\Software\Classes\CLSID\{g}");
        let ico = ico.to_string_lossy().to_string();
        let root = root.to_string_lossy().to_string();
        let sub = |s: &str| format!(r"{key}\{s}");
        for args in [
            vec!["add", &key, "/ve", "/d", name, "/f"],
            vec!["add", &key, "/v", "System.IsPinnedToNameSpaceTree", "/t", "REG_DWORD", "/d", "1", "/f"],
            vec!["add", &key, "/v", "SortOrderIndex", "/t", "REG_DWORD", "/d", "66", "/f"],
        ] { reg(&args)?; }
        let default_icon = sub("DefaultIcon"); let inproc = sub("InProcServer32"); let shell_folder = sub("ShellFolder");
        let instance = sub("Instance"); let bag = sub(r"Instance\InitPropertyBag");
        for args in [
            vec!["add", &default_icon, "/ve", "/d", &ico, "/f"],
            vec!["add", &inproc, "/ve", "/t", "REG_EXPAND_SZ", "/d", r"%systemroot%\system32\shell32.dll", "/f"],
            vec!["add", &shell_folder, "/v", "FolderValueFlags", "/t", "REG_DWORD", "/d", "40", "/f"],
            vec!["add", &shell_folder, "/v", "Attributes", "/t", "REG_DWORD", "/d", "4034920525", "/f"],
            vec!["add", &instance, "/v", "CLSID", "/d", "{0E5AAE11-A475-4c5b-AB00-C66DE400274E}", "/f"],
            vec!["add", &bag, "/v", "Attributes", "/t", "REG_DWORD", "/d", "17", "/f"],
            vec!["add", &bag, "/v", "TargetFolderPath", "/d", &root, "/f"],
        ] { reg(&args)?; }
        let ns = format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace\{g}");
        let hide = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel";
        reg(&["add", &ns, "/ve", "/d", name, "/f"])?;
        reg(&["add", hide, "/v", g, "/t", "REG_DWORD", "/d", "1", "/f"])
    }

    pub fn unlink(env: Env, _paths: &Paths, _root: &Path) -> Result<(), String> {
        let g = guid(env);
        let a = reg(&["delete", &format!(r"HKCU\Software\Classes\CLSID\{g}"), "/f"]);
        let b = reg(&["delete", &format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace\{g}"), "/f"]);
        let _ = reg(&["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel", "/v", g, "/f"]);
        a.and(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icon;
    #[test]
    fn the_ico_wraps_the_png_and_points_at_it() {
        let ico = icon::ico_file();
        let png = icon::png_file(256);
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize, png.len());
        assert_eq!(u32::from_le_bytes(ico[18..22].try_into().unwrap()), 22);
        assert_eq!(&ico[22..], png);
    }
    #[test]
    fn unusual_characters_are_escaped() { assert_eq!(percent_encode_path("/a b/ü#"), "/a%20b/%C3%BC%23"); }
}
