//! The device token. It lives in the operating system's vault (Keychain, Credential Manager, Secret Service) when there
//! is one; otherwise in a file only this user can read. It is never written to the settings, the log or the database.
use crate::config::{Env, Paths};
use crate::error::Result;

const SERVICE: &str = "Ottili Files";

/// Stand-in type for systems without a vault; never constructed.
#[cfg(not(any(windows, target_os = "macos")))]
pub struct Vault;
#[cfg(not(any(windows, target_os = "macos")))]
impl Vault {
    fn get_password(&self) -> std::result::Result<String, ()> { Err(()) }
    fn set_password(&self, _: &str) -> std::result::Result<(), ()> { Err(()) }
    fn delete_credential(&self) -> std::result::Result<(), ()> { Err(()) }
}

pub struct TokenStore { account: String, file: std::path::PathBuf }

impl TokenStore {
    pub fn new(env: Env, paths: &Paths) -> TokenStore { TokenStore { account: format!("device-token-{}", env.profile()), file: paths.token_file() } }

    /// Windows and macOS have a vault we can rely on. Linux has none that every desktop offers (and a
    /// missing one must never swallow the token silently), so there the token lives in a private file.
    #[cfg(any(windows, target_os = "macos"))]
    fn entry(&self) -> Option<keyring::Entry> { keyring::Entry::new(SERVICE, &self.account).ok() }
    #[cfg(not(any(windows, target_os = "macos")))]
    fn entry(&self) -> Option<Vault> { let _ = (SERVICE, &self.account); None }

    pub fn get(&self) -> Option<String> {
        if let Some(Ok(t)) = self.entry().map(|e| e.get_password()) { if !t.is_empty() { return Some(t); } }
        std::fs::read_to_string(&self.file).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn set(&self, token: &str) -> Result<()> {
        if let Some(e) = self.entry() {
            // Only trust the vault if it really gives the token back; some systems accept it and keep nothing.
            if e.set_password(token).is_ok() && e.get_password().ok().as_deref() == Some(token) {
                let _ = std::fs::remove_file(&self.file);
                return Ok(());
            }
        }
        write_private(&self.file, token)
    }

    pub fn clear(&self) {
        if let Some(e) = self.entry() { let _ = e.delete_credential(); }
        let _ = std::fs::remove_file(&self.file);
    }
}

pub fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
    let mut f = opts.open(path)?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_file_fallback_is_private_and_clearable() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths { config_dir: dir.path().into(), data_dir: dir.path().into() };
        let s = TokenStore { account: "test-no-vault".into(), file: p.token_file() };
        write_private(&s.file, "otf_abc").unwrap();
        #[cfg(unix)]
        { use std::os::unix::fs::PermissionsExt; assert_eq!(std::fs::metadata(&s.file).unwrap().permissions().mode() & 0o777, 0o600); }
        assert_eq!(s.get().as_deref(), Some("otf_abc"));
        s.clear();
        assert_eq!(s.get(), None);
    }
}
