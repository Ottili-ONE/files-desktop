//! The background worker where the new engine runs (Linux and macOS): the spaces are mirrored by
//! `ottili-files-client`, the backup folders still go up through the round of this crate.

use crate::config::{Env, Settings};
use crate::daemon::{say, Command, Status, Update};
use crate::engine::{Control, Event};
use crate::error::Error;
use crate::i18n::Lang;
use crate::secrets::TokenStore;
use crate::service::{space_folder_names, Service};
use crate::store::now_secs;
use ottili_files_client::run::{Handle, Mirror, News, Options, Report};
use ottili_files_sync::{Answer, Node, Problem};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(15);

/// What the client remembers about the mirrored folder. It belongs to one folder and one account: another folder
/// starts anew, and another account may not take this one over, or the files of one would go to the other.
fn state_path(dir: &Path, folder: &Path, account: &str, lang: &Lang) -> Result<std::path::PathBuf, Error> {
    let io = |e: std::io::Error| Error::other(e.to_string());
    let note = dir.join("belongs-to");
    let folder_text = folder.to_string_lossy();
    if let Ok(known) = std::fs::read_to_string(&note) {
        let (known_folder, known_account) = known.split_once('\n').unwrap_or((&known, ""));
        if known_folder != folder_text { std::fs::remove_dir_all(dir).map_err(io)?; }
        else if known_account != account {
            // Nothing in it that could go anywhere: the other account left no files.
            let empty = std::fs::read_dir(folder).map_or(true, |mut all| all.all(|one| one.is_ok_and(|one| one.file_name() == ".ottili-files")));
            if !empty { return Err(Error::other(lang.t("folder_of_another_account"))); }
            std::fs::remove_dir_all(dir).map_err(io)?;
            let _ = std::fs::remove_dir_all(folder.join(".ottili-files"));
        }
    }
    std::fs::create_dir_all(dir).map_err(io)?;
    std::fs::write(note, format!("{folder_text}\n{account}")).map_err(io)?;
    Ok(dir.join("state.db"))
}

pub(crate) fn options(svc: &Service, lang: &Lang) -> Result<Options, Error> {
    let spaces = svc.api.overview(None)?.spaces;
    let session = svc.api.session()?;
    let account = format!("{}/{}", session.company_id, session.subject_id);
    let space_names = spaces.iter().map(|space| space.id.clone()).zip(space_folder_names(&spaces, lang)).collect();
    Ok(Options {
        server: svc.api.base().to_string(),
        token: TokenStore::new(svc.env, &svc.paths).get().ok_or(Error::NotSignedIn)?,
        folder: svc.sync_root(),
        state: state_path(&svc.paths.data_dir.join("mirror"), &svc.sync_root(), &account, lang)?,
        device: svc.settings.device_name.clone(),
        conflict_word: lang.t("conflict_word"),
        excluded_spaces: svc.settings.excluded_spaces.clone(),
        space_names,
        upload_limit_kbps: svc.settings.upload_limit_kbps,
        download_limit_kbps: svc.settings.download_limit_kbps,
    })
}

fn detail(problem: &(Node, Problem)) -> String {
    match problem.1 { Problem::Name => "name_not_allowed", Problem::ReadOnly => "read_only", Problem::NotServed => "not_served" }.to_string()
}

/// What the window shows for a report of the mirror.
fn status(report: &Report, last_sync: &mut Option<i64>) -> (Status, usize) {
    let held = report.engine.asked.map_or(0, |asked| asked.trash + asked.remove + asked.overwrite);
    let status = if report.signed_out { Status::SignedOut }
        else if report.paused { Status::Paused }
        else if held > 0 { Status::Attention { detail: String::new() } }
        else if report.engine.offline { Status::Offline }
        else if report.idle {
            *last_sync = Some(now_secs());
            match report.engine.problems.first() { Some(problem) => Status::Attention { detail: detail(problem) }, None => Status::Idle { last_sync: *last_sync } }
        } else {
            let left = report.engine.waiting + report.engine.running;
            Status::Syncing { done: 0, total: left, current: String::new() }
        };
    (status, held)
}

/// Bring the mirrored folder up to date once. `done` hears of everything that was done on the way.
pub fn sync_once(svc: &Service, mut done: impl FnMut(&str, &str)) -> Result<Report, Error> {
    let lang = svc.lang();
    let mut mirror = Mirror::open(options(svc, &lang)?).map_err(|e| Error::other(e.to_string()))?;
    mirror.run(Some(Duration::from_secs(24 * 3600)), |news| if let News::Done { kind, path } = news {
        svc.store.log(kind, path, "", true).ok();
        done(kind, path);
    }).map_err(|e| Error::other(e.to_string()))
}

/// One mirror that runs on a thread of its own.
struct Running { handle: Handle, news: Receiver<News>, ended: Receiver<String> }

fn start(svc: &Service) -> Result<Running, Error> {
    let lang = svc.lang();
    let mut mirror = Mirror::open(options(svc, &lang)?).map_err(|e| Error::other(e.to_string()))?;
    let handle = mirror.handle();
    handle.pause(svc.settings.paused);
    let (tell, news) = channel();
    let (end, ended) = channel();
    std::thread::Builder::new().name("ottili-mirror".into()).spawn(move || {
        if let Err(e) = mirror.run(None, |one| { let _ = tell.send(one.clone()); }) { let _ = end.send(e.to_string()); }
    }).map_err(|e| Error::other(e.to_string()))?;
    Ok(Running { handle, news, ended })
}

fn set_paused(svc: &mut Service, paused: bool) {
    svc.settings = Settings::load(&svc.paths.settings_file());
    let base = svc.settings.clone();
    svc.settings.paused = paused;
    let _ = crate::config::save_merged(&svc.paths.settings_file(), &base, &svc.settings);
}

/// Upload what is new in the backup folders.
fn back_up(svc: &Service, out: &Sender<Update>) {
    if !svc.settings.backups.iter().any(|b| b.enabled) { return; }
    let mut emit = |e: Event| match e {
        Event::Item { kind, path, ok, detail } => { let _ = out.send(Update::Item { kind, path, ok, detail }); }
        Event::Finished { pair, report } if report.changed() > 0 => {
            let at = now_secs();
            if svc.store.kv_set(&format!("backup_last:{pair}"), &at.to_string()).is_ok() { let _ = out.send(Update::BackupDone { pair, at }); }
        }
        _ => {}
    };
    if let Err(e) = svc.back_up(&Control::new(), &mut emit) { log::warn!("backup: {e}"); }
}

pub(crate) fn run(env: Env, commands: Receiver<Command>, out: Sender<Update>) {
    let mut svc: Option<Service> = None;
    let mut running: Option<Running> = None;
    let mut retry_at = Instant::now();
    let mut backup_at = Instant::now();
    let mut last_sync = None;
    let mut held = 0;
    loop {
        if running.is_none() && Instant::now() >= retry_at {
            retry_at = Instant::now() + RETRY;
            match Service::open(env) {
                Ok(opened) => {
                    match start(&opened) {
                        Ok(one) => running = Some(one),
                        Err(Error::NotSignedIn | Error::SessionEnded) => { TokenStore::new(env, &opened.paths).clear(); say(&out, Status::SignedOut); }
                        Err(e) if e.is_transient() => say(&out, Status::Offline),
                        Err(e) => { log::warn!("the folder cannot be mirrored: {e}"); say(&out, Status::Attention { detail: e.to_string() }); }
                    }
                    svc = Some(opened);
                }
                Err(_) => say(&out, Status::SignedOut),
            }
        }

        let mut stop = false;
        match commands.recv_timeout(Duration::from_millis(250)) {
            Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Command::Reload) => { stop = true; retry_at = Instant::now(); }
            Ok(Command::SyncNow) => { retry_at = Instant::now(); backup_at = Instant::now(); if let Some(r) = &running { r.handle.scan(); } }
            Ok(Command::Pause) => { if let Some(s) = svc.as_mut() { set_paused(s, true); }
                if let Some(r) = &running { r.handle.pause(true); } say(&out, Status::Paused); }
            Ok(Command::Resume) => { if let Some(s) = svc.as_mut() { set_paused(s, false); }
                if let Some(r) = &running { r.handle.pause(false); } }
            Ok(Command::ConfirmDeletions) => { if let Some(r) = &running { r.handle.answer(Answer::GoOn); } }
            Ok(Command::KeepFiles) => { if let Some(r) = &running { r.handle.answer(Answer::PutBack); } }
            Err(RecvTimeoutError::Timeout) => {}
        }

        if let (Some(r), Some(s)) = (&running, &svc) {
            loop {
                match r.news.try_recv() {
                    Ok(News::State(report)) => {
                        let (now, waiting) = status(&report, &mut last_sync);
                        if report.idle { s.store.kv_set("last_sync", &now_secs().to_string()).ok(); }
                        if waiting != held { held = waiting; let _ = out.send(Update::Held(held)); }
                        if report.signed_out { TokenStore::new(env, &s.paths).clear(); stop = true; }
                        say(&out, now);
                    }
                    Ok(News::Done { kind, path }) => {
                        let name = Path::new(&path).to_string_lossy().to_string();
                        s.store.log(kind, &name, "", true).ok();
                        let _ = out.send(Update::Item { kind: kind.to_string(), path: name, ok: true, detail: String::new() });
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => { stop = true; break; }
                }
            }
            if let Ok(e) = r.ended.try_recv() { say(&out, Status::Attention { detail: e }); stop = true; }
            if !stop && !s.settings.paused && Instant::now() >= backup_at {
                backup_at = Instant::now() + Duration::from_secs(s.settings.poll_seconds.max(60));
                back_up(s, &out);
            }
        }
        if stop { if let Some(r) = running.take() { r.handle.quit(); } }
    }
    if let Some(r) = running { r.handle.quit(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_one_account_is_not_taken_over_by_another() {
        let dir = tempfile::tempdir().unwrap();
        let (state, folder) = (dir.path().join("mirror"), dir.path().join("Files"));
        std::fs::create_dir_all(folder.join(".ottili-files")).unwrap();
        let lang = Lang::from_setting("en");
        state_path(&state, &folder, "co_1/usr_1", &lang).unwrap();
        // Nothing in it yet: another account may have it.
        state_path(&state, &folder, "co_2/usr_2", &lang).unwrap();
        std::fs::write(folder.join("salary.txt"), "secret").unwrap();
        assert!(state_path(&state, &folder, "co_1/usr_1", &lang).is_err());
        state_path(&state, &folder, "co_2/usr_2", &lang).unwrap();
        // Another folder starts anew.
        state_path(&state, &dir.path().join("Other"), "co_1/usr_1", &lang).unwrap();
    }
}
