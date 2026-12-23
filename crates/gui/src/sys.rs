//! Small helpers that talk to the operating system.
use std::path::Path;
use std::process::Command;

/// Show a folder or file in the system's file manager / default app.
pub fn open_path(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(path).spawn();
}

/// Open the file manager with this file or folder selected ("show in folder"). On a thread of its own: asking the
/// file manager can take a while, and the window must not wait for it.
pub fn reveal(path: &Path) {
    let path = path.to_path_buf();
    std::thread::spawn(move || reveal_now(&path));
}

fn reveal_now(path: &Path) {
    #[cfg(target_os = "macos")]
    { if path.exists() { let _ = Command::new("open").arg("-R").arg(path).spawn(); return; } }
    #[cfg(target_os = "windows")]
    { if path.exists() { let mut arg = std::ffi::OsString::from("/select,"); arg.push(path); let _ = Command::new("explorer").arg(arg).spawn(); return; } }
    #[cfg(target_os = "linux")]
    {
        if path.exists() {
            // The file managers of Linux answer to one name for this. Without one, the folder is opened.
            let uri = format!("array:string:file://{}", crate::shell::percent_encode_path(&path.to_string_lossy()));
            let shown = Command::new("dbus-send").args(["--session", "--print-reply", "--reply-timeout=5000", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
                .arg(uri).arg("string:").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
            if shown.is_ok_and(|s| s.success()) { return; }
        }
    }
    let mut at = path.parent();
    while let Some(dir) = at {
        if dir.is_dir() { open_file(dir); return; }
        at = dir.parent();
    }
}

/// Open a log or data file with whatever the system uses for it.
pub fn open_file(path: &Path) {
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(path).spawn();
}

/// True when a browser was started; false when the system said no, which the sign-in window
/// then has to say out loud instead of pretending.
pub fn open_url(url: &str) -> bool { webbrowser::open(url).is_ok() }

/// The name of this operating system, as the server shows it in the list of computers.
pub fn os_name() -> &'static str { std::env::consts::OS }
