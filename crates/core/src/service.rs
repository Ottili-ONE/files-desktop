//! Everything one profile needs to sync: its settings, local state, and a signed-in API client.
//! The GUI, the tray and the command line all go through this, so they behave the same.
use crate::api::{Api, Overview, Quota, Space};
use crate::backup;
use crate::config::{Env, Paths, Settings};
use crate::engine::{self, Control, Ctx, Event, Pair, Report};
use crate::error::{Error, Result};
use crate::i18n::Lang;
use crate::ignore::{Ignore, Os};
use crate::model::Mode;
use crate::secrets::TokenStore;
use crate::store::Store;
use std::path::PathBuf;
use std::time::Duration;

pub struct Service {
    pub env: Env,
    pub paths: Paths,
    pub settings: Settings,
    pub store: Store,
    pub api: Api,
}

/// What a whole round (all folders) did.
#[derive(Debug, Default)]
pub struct Summary {
    pub report: Report,
    pub errors: Vec<(String, Error)>,
    pub quota: Option<Quota>,
    pub folders: usize,
}

impl Service {
    pub fn open(env: Env) -> Result<Service> {
        let paths = Paths::for_env(env)?;
        let token = TokenStore::new(env, &paths).get().ok_or(Error::NotSignedIn)?;
        Service::with_token(env, paths, &token)
    }

    pub fn with_token(env: Env, paths: Paths, token: &str) -> Result<Service> {
        let settings = Settings::load(&paths.settings_file());
        let store = Store::open(&paths.state_db())?;
        let api = Api::new(&env.base_url(), token);
        Ok(Service { env, paths, settings, store, api })
    }

    pub fn lang(&self) -> Lang { Lang::from_setting(self.settings.language.as_deref().unwrap_or("")) }
    pub fn sync_root(&self) -> PathBuf { self.settings.effective_sync_root(self.env) }

    /// The folders to keep in sync for the spaces this person can see, plus the backups.
    pub fn pairs(&self, overview: &Overview) -> Vec<Pair> {
        let lang = self.lang();
        let root = self.sync_root();
        let names = space_folder_names(&overview.spaces, &lang);
        let mut pairs = vec![];
        for (space, folder) in overview.spaces.iter().zip(names) {
            if self.settings.excluded_spaces.contains(&space.id) { continue; }
            pairs.push(Pair { id: space.id.clone(), label: folder.clone(), root: root.join(&folder), space_id: space.id.clone(), remote_prefix: String::new(), mode: Mode::TwoWay,
                hidden: if space.kind == "private" { vec![backup::BACKUP_ROOT.to_string()] } else { vec![] } });
        }
        if let Some(private) = overview.spaces.iter().find(|s| s.kind == "private") {
            let enabled: Vec<_> = self.settings.backups.iter().filter(|b| b.enabled).cloned().collect();
            let names = backup::display_names(&enabled);
            for (b, name) in enabled.iter().zip(names) {
                pairs.push(Pair {
                    id: format!("backup:{}", b.id), label: name.clone(), root: b.path.clone(), space_id: private.id.clone(),
                    remote_prefix: backup::remote_prefix(&self.settings.device_name, &name), mode: Mode::UploadOnly { keep_deleted: b.keep_deleted }, hidden: vec![],
                });
            }
        }
        pairs
    }

    /// One full round over every folder. Stops early (returning what it has) on sign-out or no connection.
    pub fn sync_once(&self, control: &Control, confirm_deletions: bool, emit: &mut dyn FnMut(Event)) -> Result<Summary> {
        self.sync_pairs(control, confirm_deletions, false, emit)
    }

    /// Only the backup folders. The spaces are mirrored by `ottili-files-client` where it exists.
    pub fn back_up(&self, control: &Control, emit: &mut dyn FnMut(Event)) -> Result<Summary> {
        self.sync_pairs(control, false, true, emit)
    }

    fn sync_pairs(&self, control: &Control, confirm_deletions: bool, backups_only: bool, emit: &mut dyn FnMut(Event)) -> Result<Summary> {
        let overview = self.api.overview(None)?;
        let mut pairs = self.pairs(&overview);
        if backups_only { pairs.retain(|pair| pair.id.starts_with("backup:")); }
        let ignore = Ignore::new(&self.settings.ignore);
        let rescue = self.paths.data_dir.join("rescued");
        let ctx = Ctx {
            backend: &self.api, store: &self.store, ignore: &ignore, os: Os::current(), device: &self.settings.device_name, rescue_dir: &rescue,
            max_file_bytes: self.settings.max_file_mb * 1024 * 1024, settle: Duration::from_secs(3), control,
            up_kbps: self.settings.upload_limit_kbps, down_kbps: self.settings.download_limit_kbps,
            mass_delete_min: if confirm_deletions { usize::MAX } else { 25 },
        };
        let mut summary = Summary { quota: overview.quota.clone(), folders: pairs.len(), ..Default::default() };
        for pair in &pairs {
            if control.stopped() { break; }
            match engine::run_pair(&ctx, pair, emit) {
                Ok(r) => add(&mut summary.report, &r),
                Err(e) if matches!(e, Error::SessionEnded | Error::NotSignedIn) => return Err(e),
                Err(e) if e.is_transient() => return Err(e),
                Err(e) => summary.errors.push((pair.label.clone(), e)),
            }
        }
        Ok(summary)
    }
}

fn add(sum: &mut Report, r: &Report) {
    sum.uploaded += r.uploaded; sum.downloaded += r.downloaded; sum.deleted += r.deleted; sum.moved += r.moved;
    sum.conflicts += r.conflicts; sum.skipped += r.skipped; sum.failed += r.failed; sum.bytes_up += r.bytes_up; sum.bytes_down += r.bytes_down;
    sum.held_deletions += r.held_deletions;
    if sum.first_error.is_none() { sum.first_error = r.first_error.clone(); }
}

/// One local folder name per space: "Private" for the private one, the space's own name otherwise, unique and path-safe.
pub fn space_folder_names(spaces: &[Space], lang: &Lang) -> Vec<String> {
    let mut used: Vec<String> = vec![];
    let mut out = vec![];
    for s in spaces {
        let base = match s.kind.as_str() {
            "private" => lang.t("sync_space_private"),
            _ if !s.name.trim().is_empty() => s.name.clone(),
            "company" => lang.t("sync_space_company"),
            _ => lang.t("sync_space_other"),
        };
        let base = backup::clean_part(&base);
        let mut name = base.clone();
        let mut n = 2;
        while used.iter().any(|u| u.eq_ignore_ascii_case(&name)) { name = format!("{base} ({n})"); n += 1; }
        used.push(name.clone());
        out.push(name);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Listing;

    fn space(id: &str, kind: &str, name: &str) -> Space { Space { id: id.into(), kind: kind.into(), name: name.into(), role: "owner".into() } }

    #[test]
    fn spaces_get_clear_unique_folder_names() {
        let en = Lang::from_setting("en");
        let names = space_folder_names(&[space("a", "private", "x"), space("b", "company", "Ottili"), space("c", "company", ""), space("d", "team", "Ottili")], &en);
        assert_eq!(names, vec!["Private", "Ottili", "Company", "Ottili (2)"]);
        let de = Lang::from_setting("de");
        assert_eq!(space_folder_names(&[space("a", "private", "")], &de), vec!["Privat"]);
    }

    #[test]
    fn pairs_cover_spaces_and_backups_and_honour_exclusions() {
        let t = tempfile::tempdir().unwrap();
        let paths = Paths { config_dir: t.path().join("c"), data_dir: t.path().join("d") };
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let mut svc = Service::with_token(Env::Staging, paths, "otf_x").unwrap();
        svc.settings.language = Some("en".into());
        svc.settings.sync_root = Some(t.path().join("Files"));
        svc.settings.device_name = "Laptop".into();
        svc.settings.backups = vec![backup::folder_for(&t.path().join("Documents"))];
        let ov = Overview { spaces: vec![space("p", "private", ""), space("c", "company", "Acme")], listing: Listing::default(), quota: None };
        let pairs = svc.pairs(&ov);
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs[0].root, t.path().join("Files").join("Private"));
        assert_eq!(pairs[2].space_id, "p");
        assert_eq!(pairs[2].remote_prefix, "Computer backups/Laptop/Documents");
        assert!(matches!(pairs[2].mode, Mode::UploadOnly { keep_deleted: true }));
        svc.settings.excluded_spaces = vec!["c".into()];
        assert_eq!(svc.pairs(&ov).len(), 2);
    }
}

/// Why signing in ended without a token.
#[derive(Debug, PartialEq, Eq)]
pub enum LoginFailure { Cancelled, Denied, TimedOut, Failed }

/// Sign this computer in: open the browser, wait for the person, store the token.
/// `open` shows the address to the person (normally by opening the browser); it also receives the address
/// so a window can offer "open the page again". Returns the device id.
pub fn login(env: Env, paths: &Paths, device_name: &str, lang: &Lang, timeout: Duration, cancelled: &dyn Fn() -> bool, open: &dyn Fn(&str)) -> std::result::Result<String, LoginFailure> {
    let pairing = crate::pairing::Pairing::start(&env.base_url(), device_name)
        .map_err(|e| { log::warn!("sign-in could not start: {e}"); LoginFailure::Failed })?;
    open(&pairing.authorize_url());
    let page = |ok: bool| crate::pairing::result_page(lang, ok);
    match pairing.wait(timeout, cancelled, &page) {
        Ok((token, device_id)) => {
            TokenStore::new(env, paths).set(&token)
                .map_err(|e| { log::warn!("the device token could not be stored: {e}"); LoginFailure::Failed })?;
            Ok(device_id)
        }
        Err(Error::Other(m)) if m == "cancelled" => Err(LoginFailure::Cancelled),
        Err(Error::Other(m)) if m == "denied" => Err(LoginFailure::Denied),
        Err(Error::Other(m)) if m == "timeout" => Err(LoginFailure::TimedOut),
        // The window can only say "did not work"; the support log keeps what actually happened.
        Err(e) => { log::warn!("sign-in did not complete: {e}"); Err(LoginFailure::Failed) }
    }
}
