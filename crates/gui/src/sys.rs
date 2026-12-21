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
