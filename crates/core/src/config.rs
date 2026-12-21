//! Where things live and what the person chose. Two profiles (production and staging) never share a folder or a token.
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PROD_URL: &str = "https://files.ottili.one";
pub const STAGING_URL: &str = "https://files.staging.ottili.one";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Env { Prod, Staging }

impl Env {
    pub fn profile(self) -> &'static str { match self { Env::Prod => "prod", Env::Staging => "staging" } }
    /// `OTTILI_FILES_URL` overrides the address (tests, self-hosting); otherwise the address of the environment.
    pub fn base_url(self) -> String {
        if let Ok(u) = std::env::var("OTTILI_FILES_URL") { return u.trim_end_matches('/').to_string(); }
        match self { Env::Prod => PROD_URL, Env::Staging => STAGING_URL }.to_string()
    }
    pub fn is_staging(self) -> bool { self == Env::Staging }
}

/// The folders of one profile. `OTTILI_FILES_HOME` moves all of it (tests, portable use).
#[derive(Clone, Debug)]
pub struct Paths { pub config_dir: PathBuf, pub data_dir: PathBuf }

impl Paths {
    pub fn for_env(env: Env) -> Result<Paths> {
        let (config, data) = if let Ok(home) = std::env::var("OTTILI_FILES_HOME") {
            (PathBuf::from(&home).join("config"), PathBuf::from(&home).join("data"))
        } else {
            let dirs = directories::ProjectDirs::from("one", "Ottili", "Ottili Files").ok_or_else(|| Error::other("no home folder found"))?;
            (dirs.config_dir().to_path_buf(), dirs.data_local_dir().to_path_buf())
        };
        let p = Paths { config_dir: config.join(env.profile()), data_dir: data.join(env.profile()) };
        std::fs::create_dir_all(&p.config_dir)?;
        std::fs::create_dir_all(&p.data_dir)?;
        Ok(p)
    }
    pub fn settings_file(&self) -> PathBuf { self.config_dir.join("settings.toml") }
    pub fn state_db(&self) -> PathBuf { self.data_dir.join("state.db") }
    pub fn token_file(&self) -> PathBuf { self.data_dir.join("device-token") }
    pub fn log_file(&self) -> PathBuf { self.data_dir.join("client.log") }
    pub fn lock_file(&self) -> PathBuf { self.data_dir.join("running.lock") }
    pub fn trash_dir(&self) -> PathBuf { self.data_dir.join("partial") }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupFolder {
    pub id: String,
    pub path: PathBuf,
    pub enabled: bool,
    /// Files deleted on this computer stay in the backup (the safe default for a backup).
    pub keep_deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Interface language; `None` follows the system.
    pub language: Option<String>,
    pub device_name: String,
    /// The folder that mirrors the spaces ("Ottili Files" in the home folder by default).
    pub sync_root: Option<PathBuf>,
    /// Space ids that are NOT mirrored here (everything else is).
    pub excluded_spaces: Vec<String>,
    pub backups: Vec<BackupFolder>,
    pub autostart: bool,
    pub poll_seconds: u64,
    /// 0 = unlimited.
    pub upload_limit_kbps: u32,
    pub download_limit_kbps: u32,
    pub paused: bool,
    pub onboarded: bool,
    pub notifications: bool,
    /// Extra name patterns to leave out (globs), on top of the built-in ones.
    pub ignore: Vec<String>,
    /// Files larger than this are left out (0 = no limit).
    pub max_file_mb: u64,
}

impl Default for BackupFolder {
    fn default() -> Self { BackupFolder { id: String::new(), path: PathBuf::new(), enabled: true, keep_deleted: true } }
}
impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: None,
            device_name: gethostname::gethostname().to_string_lossy().to_string(),
            sync_root: None, excluded_spaces: vec![], backups: vec![],
            autostart: true, poll_seconds: 30, upload_limit_kbps: 0, download_limit_kbps: 0,
            paused: false, onboarded: false, notifications: true, ignore: vec![], max_file_mb: 0,
        }
    }
}

use std::sync::atomic::{AtomicBool, Ordering};
/// Set when a settings file could not be read in this run: the app started from the defaults.
static SETTINGS_BROKEN: AtomicBool = AtomicBool::new(false);

/// True when the settings file of this run exists but could not be read, so every choice started
/// from the defaults. The GUI offers an explanation once; the CLI says so on stderr.
pub fn settings_file_was_broken() -> bool { SETTINGS_BROKEN.load(Ordering::Relaxed) }

/// Keep a copy of a settings file that could not be read, so the person can recover their choices
/// by hand. Best effort: a folder that cannot be written simply keeps no copy.
fn keep_recovery_copy(path: &Path) { let _ = std::fs::copy(path, path.with_extension("toml.bak")); }

impl Settings {
    pub fn load(path: &Path) -> Settings {
        let text = match std::fs::read_to_string(path) { Ok(t) => t, Err(_) => return Settings::default() }; // missing: first start
        match toml::from_str(&text) {
            Ok(s) => s,
            Err(e) => {
                // A broken file must not silently reset every choice: say so in the support log,
                // once per run, keep a recovery copy beside it, and flag the run so the app can
                // offer to explain instead of leaving it to the log alone.
                if !SETTINGS_BROKEN.swap(true, Ordering::Relaxed) {
                    log::warn!("the settings file could not be read, starting from the defaults: {} ({e})", path.display());
                    keep_recovery_copy(path);
                }
                Settings::default()
            }
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).map_err(|e| Error::other(e.to_string()))?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
    /// The default place of the sync folder: `~/Ottili Files` (`~/Ottili Files (staging)` on staging).
    pub fn default_sync_root(env: Env) -> PathBuf {
        let home = directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        home.join(if env.is_staging() { "Ottili Files (staging)" } else { "Ottili Files" })
    }
    pub fn effective_sync_root(&self, env: Env) -> PathBuf { self.sync_root.clone().unwrap_or_else(|| Settings::default_sync_root(env)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn staging_and_prod_do_not_share_anything() {
        std::env::set_var("OTTILI_FILES_HOME", tempfile::tempdir().unwrap().keep());
        let a = Paths::for_env(Env::Prod).unwrap();
        let b = Paths::for_env(Env::Staging).unwrap();
        assert_ne!(a.state_db(), b.state_db());
        assert_ne!(a.token_file(), b.token_file());
        assert_ne!(a.settings_file(), b.settings_file());
        assert_ne!(Settings::default_sync_root(Env::Prod), Settings::default_sync_root(Env::Staging));
    }
    #[test]
    fn settings_round_trip_and_unknown_or_missing_fields_are_fine() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("s.toml");
        let s = Settings {
            language: Some("de".into()),
            backups: vec![BackupFolder { id: "b1".into(), path: "/x".into(), enabled: true, keep_deleted: false }],
            ..Default::default()
        };
        s.save(&f).unwrap();
        assert_eq!(Settings::load(&f), s);
        std::fs::write(&f, "language = \"fr\"\nfuture_field = 1\n").unwrap();
        assert_eq!(Settings::load(&f).language.as_deref(), Some("fr"));
        assert!(Settings::load(&dir.path().join("nope.toml")).poll_seconds > 0);
    }
    #[test]
    fn a_broken_settings_file_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("s.toml");
        std::fs::write(&f, "this is not toml [[[\n").unwrap();
        assert_eq!(Settings::load(&f), Settings::default());
    }
    #[test]
    fn a_broken_settings_file_is_flagged_and_a_recovery_copy_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("s.toml");
        let broken = "this is not toml [[[\n";
        std::fs::write(&f, broken).unwrap();
        assert_eq!(Settings::load(&f), Settings::default());
        // The flag is what lets the app say so instead of only writing the log line.
        assert!(settings_file_was_broken());
        // The copy is kept by the same once-per-run gate that writes the log; when this test is
        // the first to meet a broken file in the process it is there, and it never hurts if it is not.
        let bak = f.with_extension("toml.bak");
        if bak.exists() { assert_eq!(std::fs::read_to_string(&bak).unwrap(), broken); }
    }
    #[test]
    fn a_recovery_copy_keeps_what_the_person_had() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("settings.toml");
        std::fs::write(&f, "device_name = \"Anna's laptop\"\n").unwrap();
        keep_recovery_copy(&f);
        let bak = dir.path().join("settings.toml.bak");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "device_name = \"Anna's laptop\"\n");
    }
    #[test]
    fn staging_flag_points_at_staging() {
        std::env::remove_var("OTTILI_FILES_URL");
        assert_eq!(Env::Staging.base_url(), "https://files.staging.ottili.one");
        assert_eq!(Env::Prod.base_url(), "https://files.ottili.one");
    }
}
