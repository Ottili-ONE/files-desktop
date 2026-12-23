//! The status marks of the file manager, as the settings see them: can they be shown here, are they on, and what
//! is missing. Linux: the extension of `ottili-files-core::marks`. macOS: the Finder extension inside the app
//! bundle, switched with the system's `pluginkit` (built by `packaging/macos`; never tried in a Finder).
use ottili_files_core::config::{Env, Paths};
use ottili_files_core::i18n::Lang;

pub struct Marks {
    /// Whether this system (and this installation) has something to switch on.
    pub supported: bool,
    pub on: bool,
    pub note: String,
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use ottili_files_core::{marks, status_socket};
    use std::path::PathBuf;

    fn data_home() -> Option<PathBuf> { directories::BaseDirs::new().map(|d| d.data_dir().to_path_buf()) }

    fn folders(list: &[&str]) -> Vec<PathBuf> { list.iter().map(PathBuf::from).collect() }

    fn install(env: Env, paths: &Paths, lang: &Lang) -> bool {
        let Some(home) = data_home() else { return false };
        let words = marks::Words { open: &lang.t("marks_menu_open"), copy: &lang.t("marks_menu_copy") };
        marks::install(&home, &status_socket::socket_path(env, paths), &words).inspect_err(|e| log::warn!("status marks: {e}")).is_ok()
    }

    pub fn state(lang: &Lang) -> Marks {
        let on = data_home().is_some_and(|home| marks::installed(&home));
        let ready = marks::ready(&folders(&["/usr/lib", "/usr/lib64", "/usr/local/lib"]));
        let present = marks::present(&folders(&["/usr/bin", "/usr/local/bin", "/bin"]));
        let note = if present.is_empty() && ready.is_empty() {
            lang.t("marks_note_none")
        } else if !on {
            lang.t("marks_note_off")
        } else if ready.is_empty() {
            lang.tf("marks_note_missing", &[("package", &present.iter().map(|m| m.package).collect::<Vec<_>>().join(", "))])
        } else {
            lang.tf("marks_note_ready", &[("manager", &ready.iter().map(|m| m.name).collect::<Vec<_>>().join(", "))])
        };
        Marks { supported: true, on, note }
    }

    pub fn set(env: Env, paths: &Paths, lang: &Lang, on: bool) {
        if on { install(env, paths, lang); }
        else if let Some(home) = data_home() { if let Err(e) = marks::uninstall(&home) { log::warn!("status marks: {e}"); } }
    }

    /// At start: an installed extension follows the app (new version, language, socket).
    pub fn refresh(env: Env, paths: &Paths, lang: &Lang) {
        if data_home().is_some_and(|home| marks::installed(&home)) { install(env, paths, lang); }
    }

    /// After the first run: the marks are on, as far as this system can show them.
    pub fn first_run(env: Env, paths: &Paths, lang: &Lang) { install(env, paths, lang); }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use std::process::Command;

    const EXTENSION: &str = "one.ottili.files.FinderSync";

    /// The extension is part of the app bundle; a program run from elsewhere has none.
    fn bundled() -> bool {
        std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.join("PlugIns/OttiliFilesFinder.appex"))).is_some_and(|p| p.is_dir())
    }

    fn choose(on: bool) {
        let _ = Command::new("pluginkit").args(["-e", if on { "use" } else { "ignore" }, "-i", EXTENSION]).status();
    }

    pub fn state(lang: &Lang) -> Marks {
        if !bundled() { return Marks { supported: false, on: false, note: String::new() }; }
        // `pluginkit -m` marks a chosen extension with a plus.
        let on = Command::new("pluginkit").args(["-m", "-i", EXTENSION]).output().is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim_start().starts_with('+'));
        Marks { supported: true, on, note: lang.t("marks_note_finder") }
    }

    pub fn set(_: Env, _: &Paths, _: &Lang, on: bool) { choose(on); }
    pub fn refresh(_: Env, _: &Paths, _: &Lang) {}
    pub fn first_run(_: Env, _: &Paths, _: &Lang) { if bundled() { choose(true); } }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod system {
    use super::*;
    pub fn state(_: &Lang) -> Marks { Marks { supported: false, on: false, note: String::new() } }
    pub fn set(_: Env, _: &Paths, _: &Lang, _: bool) {}
    pub fn refresh(_: Env, _: &Paths, _: &Lang) {}
    pub fn first_run(_: Env, _: &Paths, _: &Lang) {}
}

pub use system::{first_run, refresh, set, state};
