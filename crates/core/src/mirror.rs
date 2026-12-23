//! The background worker where the new engine runs (Linux and macOS): the spaces are mirrored by
//! `ottili-files-client`, the backup folders still go up through the round of this crate.

use crate::config::Env;
use crate::daemon::{pause_is_over, say, set_paused, Command, FileNow, FileState, FileWork, Status, Update};
use crate::status::{BackupPlace, Board};
use crate::engine::{Control, Event};
use crate::error::Error;
use crate::i18n::Lang;
use crate::secrets::TokenStore;
use crate::service::{space_folder_names, Service};
use crate::store::now_secs;
use ottili_files_client::disk::OpenError;
use ottili_files_client::store::out_of_room;
pub use ottili_files_client::run::Phase;
use ottili_files_client::run::{Handle, Mirror, News, Options, Report, Why, Work};
use ottili_files_sync::Answer;
use std::path::Path;
use std::sync::Arc;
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
        excluded: svc.settings.excluded_spaces.iter().chain(&svc.settings.excluded_folders).cloned().collect(),
        // Backups are stored in the private space. They must not come down again as a second copy, and deleting
        // that copy would delete the backup.
        hidden: spaces.iter().filter(|space| space.kind == "private").map(|space| (space.id.clone(), crate::backup::BACKUP_ROOT.to_string())).collect(),
        space_names,
        upload_limit_kbps: svc.settings.upload_limit_kbps,
        download_limit_kbps: svc.settings.download_limit_kbps,
    })
}

/// The key of the text that says why a file did not go through.
fn why_key(why: &Why) -> &'static str {
    match why {
        Why::Full => "why_full",
        Why::Busy => "why_busy",
        Why::Changing => "why_changing",
        Why::Refused(reason) => match reason.as_str() {
            "quota_exceeded" => "why_quota",
            "too_large" | "file_too_large" => "why_too_large",
            "legal_hold" | "retention_active" => "why_locked",
            _ => "why_refused",
        },
        Why::BadName => "why_name",
        Why::ReadOnly => "why_read_only",
        Why::NotServed => "why_not_served",
    }
}

/// The unfinished files for the window, and how many more there are.
fn files(report: &Report) -> (Vec<FileNow>, usize) {
    let shown: Vec<FileNow> = report.open.iter().map(|one| FileNow {
        path: one.path.clone(),
        work: match one.work { Work::Upload => FileWork::Upload, Work::Download => FileWork::Download, Work::Check => FileWork::Check, Work::Change => FileWork::Change },
        state: match &one.phase { Phase::Waiting => FileState::Waiting, Phase::Running { done, total } => FileState::Running { done: *done, total: *total }, Phase::Failed(why) => FileState::Failed(why_key(why)) },
    }).collect();
    let listed = shown.iter().filter(|one| !matches!(one.state, FileState::Failed(_))).count();
    let more = (report.engine.waiting + report.engine.running).saturating_sub(listed);
    (shown, more)
}

/// What the window shows for a report of the mirror. `batch` is how much there was to do since it was last done.
fn status(report: &Report, batch: &mut usize, last_sync: &mut Option<i64>) -> (Status, usize) {
    let held = report.engine.asked.map_or(0, |asked| asked.trash + asked.remove + asked.overwrite);
    let left = report.engine.waiting + report.engine.running;
    *batch = if report.idle { 0 } else { (*batch).max(left) };
    let failed = report.open.iter().find_map(|one| match &one.phase { Phase::Failed(why) => Some(why), _ => None });
    let full = report.open.iter().any(|one| one.phase == Phase::Failed(Why::Full));
    let status = if report.signed_out { Status::SignedOut }
        else if report.paused { Status::Paused }
        else if report.folder_missing { Status::Attention { detail: "why_folder_missing".into() } }
        else if held > 0 { Status::Attention { detail: String::new() } }
        else if full { Status::DiskFull }
        else if report.engine.offline { Status::Offline }
        else if let (0, Some(why)) = (left, failed) { Status::Attention { detail: why_key(why).into() } }
        else if report.idle {
            *last_sync = Some(now_secs());
            Status::Idle { last_sync: *last_sync }
        } else {
            let current = report.open.iter().find(|one| matches!(one.phase, Phase::Running { .. })).map(|one| one.path.clone()).unwrap_or_default();
            let total = if left == 0 { 0 } else { *batch };
            Status::Syncing { done: total.saturating_sub(left), total, current }
        };
    (status, held)
}

/// Why the mirror stopped or could not start, as a status.
fn trouble(error: &(dyn std::error::Error + Send + Sync + 'static)) -> Status {
    if out_of_room(error) { return Status::DiskFull; }
    let text = error.to_string();
    if text == OpenError::NotTheSameFolder.to_string() { return Status::Attention { detail: "why_folder_changed".into() }; }
    Status::Attention { detail: text }
}

/// Bring the mirrored folder up to date once. `done` hears of everything that was done on the way.
pub fn sync_once(svc: &Service, mut done: impl FnMut(&str, &str)) -> Result<Report, Error> {
    let lang = svc.lang();
    let mut mirror = Mirror::open(options(svc, &lang)?).map_err(|e| Error::other(e.to_string()))?;
    mirror.run(Some(Duration::from_secs(24 * 3600)), |news| if let News::Done { kind, path, other } = news {
        svc.store.log(kind, path, other.as_deref().unwrap_or(""), true).ok();
        done(kind, path);
    }).map_err(|e| Error::other(e.to_string()))
}

/// One mirror that runs on a thread of its own.
struct Running { handle: Handle, news: Receiver<News>, ended: Receiver<Status>, thread: std::thread::JoinHandle<()> }

/// Why there is no mirror: the server or the sign-in, or this computer.
enum NotStarted { Service(Error), Here(Status, String) }

fn start(svc: &Service) -> Result<Running, NotStarted> {
    let lang = svc.lang();
    let options = options(svc, &lang).map_err(NotStarted::Service)?;
    let mut mirror = Mirror::open(options).map_err(|e| NotStarted::Here(trouble(e.as_ref()), e.to_string()))?;
    let handle = mirror.handle();
    handle.pause(svc.settings.paused);
    let (tell, news) = channel();
    let (end, ended) = channel();
    let thread = std::thread::Builder::new().name("ottili-mirror".into()).spawn(move || {
        if let Err(e) = mirror.run(None, |one| { let _ = tell.send(one.clone()); }) { log::warn!("mirroring stopped: {e}"); let _ = end.send(trouble(e.as_ref())); }
    }).map_err(|e| NotStarted::Service(Error::other(e.to_string())))?;
    Ok(Running { handle, news, ended, thread })
}

/// The backup runs on a thread of its own, so that a long upload does not hold up pausing, news or the mirror.
struct Backup { control: Arc<Control>, thread: std::thread::JoinHandle<()> }

fn start_backup(env: Env, out: Sender<Update>) -> Option<Backup> {
    let control = Arc::new(Control::new());
    let stop = control.clone();
    let thread = std::thread::Builder::new().name("ottili-backup".into()).spawn(move || back_up(env, &stop, &out)).ok()?;
    Some(Backup { control, thread })
}

/// Upload what is new in the backup folders.
fn back_up(env: Env, control: &Control, out: &Sender<Update>) {
    let svc = match Service::open(env) { Ok(svc) => svc, Err(e) => { log::warn!("backup: {e}"); return; } };
    if !svc.settings.backups.iter().any(|b| b.enabled) { return; }
    let mut emit = |e: Event| match e {
        Event::Started { .. } => { let _ = out.send(Update::BackupState); }
        Event::Item { kind, path, ok, detail } => { let _ = out.send(Update::Item { kind, path, ok, detail }); }
        Event::Finished { pair, report } => {
            let at = now_secs();
            if report.changed() > 0 && svc.store.kv_set(&format!("backup_last:{pair}"), &at.to_string()).is_ok() { let _ = out.send(Update::BackupDone { pair, at }); }
        }
        _ => {}
    };
    if let Err(e) = svc.back_up(control, &mut emit) { log::warn!("backup: {e}"); }
    let _ = out.send(Update::BackupState);
}

/// Tell the board what is looked after from now on.
fn mark(board: &Board, svc: &Service, handle: Handle) {
    let backups = svc.settings.backups.iter().filter(|b| b.enabled).map(|b| BackupPlace { pair: format!("backup:{}", b.id), path: b.path.clone() }).collect();
    let lang = svc.lang();
    board.say(lang.t("marks_menu_open"), lang.t("marks_menu_copy"));
    board.looking_after(Some(handle), svc.sync_root(), svc.api.base().to_string(), svc.paths.state_db(), backups, svc.settings.ignore.clone());
}

pub(crate) fn run(env: Env, commands: Receiver<Command>, out: Sender<Update>, board: Arc<Board>) {
    let mut svc: Option<Service> = None;
    let mut running: Option<Running> = None;
    let mut backup: Option<Backup> = None;
    let mut retry_at = Instant::now();
    let mut backup_at = Instant::now();
    let mut last_sync = None;
    let mut held = 0;
    let mut batch = 0;
    let mut open = (Vec::new(), 0);
    loop {
        if running.is_none() && Instant::now() >= retry_at {
            retry_at = Instant::now() + RETRY;
            match Service::open(env) {
                Ok(mut opened) => {
                    // Before anything goes up: is this still the account the backup folders were chosen for?
                    let account = opened.api.session().map(|s| format!("{}/{}", s.company_id, s.subject_id));
                    let guarded = match &account { Ok(account) => opened.guard_backup_account(account).map(|switched| { if switched { let _ = out.send(Update::BackupState); } }), Err(_) => Ok(()) };
                    match guarded.map(|()| start(&opened)) {
                        Ok(Ok(one)) => { mark(&board, &opened, one.handle.clone()); running = Some(one); }
                        Ok(Err(NotStarted::Service(Error::NotSignedIn | Error::SessionEnded))) => { TokenStore::new(env, &opened.paths).clear(); say(&out, Status::SignedOut); }
                        Ok(Err(NotStarted::Service(e))) if e.is_transient() => say(&out, Status::Offline),
                        Ok(Err(NotStarted::Service(e))) => { log::warn!("the folder cannot be mirrored: {e}"); say(&out, Status::Attention { detail: e.to_string() }); }
                        Ok(Err(NotStarted::Here(status, why))) => { log::warn!("the folder cannot be mirrored: {why}"); say(&out, status); }
                        Err(e) => { log::warn!("the folder cannot be mirrored: {e}"); say(&out, Status::Attention { detail: e.to_string() }); }
                    }
                    svc = Some(opened);
                }
                Err(_) => say(&out, Status::SignedOut),
            }
        }

        let mut stop = false;
        let mut forget = false;
        let pause = |svc: &mut Option<Service>, running: &Option<Running>, backup: &Option<Backup>, until: Option<i64>| {
            if let Some(s) = svc.as_mut() { set_paused(s, true, until); }
            if let Some(r) = running { r.handle.pause(true); }
            if let Some(b) = backup { b.control.stop(); }
        };
        match commands.recv_timeout(Duration::from_millis(250)) {
            Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Command::Reload) => { stop = true; retry_at = Instant::now(); backup_at = Instant::now(); }
            Ok(Command::SyncNow) => { retry_at = Instant::now(); backup_at = Instant::now(); if let Some(r) = &running { r.handle.scan(); } }
            Ok(Command::Pause) => { pause(&mut svc, &running, &backup, None); say(&out, Status::Paused); }
            Ok(Command::PauseFor(hours)) => { pause(&mut svc, &running, &backup, Some(now_secs() + i64::from(hours) * 3600)); say(&out, Status::Paused); }
            Ok(Command::Resume) => { if let Some(s) = svc.as_mut() { set_paused(s, false, None); } backup_at = Instant::now(); if let Some(r) = &running { r.handle.pause(false); } }
            Ok(Command::ConfirmDeletions) => { if let Some(r) = &running { r.handle.answer(Answer::GoOn); } }
            Ok(Command::KeepFiles) => { if let Some(r) = &running { r.handle.answer(Answer::PutBack); } }
            Ok(Command::ResetMemory) => { stop = true; forget = true; retry_at = Instant::now(); }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if let Some(s) = svc.as_mut() {
            if pause_is_over(&s.settings, now_secs()) {
                set_paused(s, false, None);
                backup_at = Instant::now();
                if let Some(r) = &running { r.handle.pause(false); }
            }
        }

        if let (Some(r), Some(s)) = (&running, &svc) {
            loop {
                match r.news.try_recv() {
                    Ok(News::State(report)) => {
                        let (now, waiting) = status(&report, &mut batch, &mut last_sync);
                        let unfinished = files(&report);
                        if unfinished != open { open = unfinished; let _ = out.send(Update::Files { files: open.0.clone(), more: open.1 }); }
                        if report.idle { s.store.kv_set("last_sync", &now_secs().to_string()).ok(); }
                        if waiting != held { held = waiting; let _ = out.send(Update::Held(held)); }
                        if report.signed_out { TokenStore::new(env, &s.paths).clear(); stop = true; }
                        say(&out, now);
                    }
                    Ok(News::Done { kind, path, other }) => {
                        let detail = other.unwrap_or_default();
                        s.store.log(kind, &path, &detail, true).ok();
                        let _ = out.send(Update::Item { kind: kind.to_string(), path, ok: true, detail });
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => { stop = true; break; }
                }
            }
            if let Ok(status) = r.ended.try_recv() { say(&out, status); stop = true; }
            if !stop && !s.settings.paused && Instant::now() >= backup_at && backup.as_ref().is_none_or(|b| b.thread.is_finished()) {
                backup_at = Instant::now() + Duration::from_secs(s.settings.poll_seconds.max(60));
                backup = start_backup(env, out.clone());
            }
        }
        if stop {
            board.clear();
            // What was chosen may have changed: the run that is on stops after the file it is at.
            if let Some(b) = &backup { b.control.stop(); }
            if let Some(r) = running.take() {
                r.handle.quit();
                // What it remembers may only be taken away once it has stopped writing it.
                if forget { let _ = r.thread.join(); }
            }
            if forget {
                if let Some(s) = &svc {
                    if let Err(e) = std::fs::remove_dir_all(s.paths.data_dir.join("mirror")) { log::warn!("reset: {e}"); }
                }
            }
            // What it was doing is not being done any more.
            (batch, held) = (0, 0);
            if !open.0.is_empty() || open.1 > 0 { open = (Vec::new(), 0); let _ = out.send(Update::Files { files: vec![], more: 0 }); }
            let _ = out.send(Update::Held(0));
        }
    }
    board.clear();
    if let Some(b) = &backup { b.control.stop(); }
    if let Some(r) = running { r.handle.quit(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(open: Vec<ottili_files_client::run::FileState>, waiting: usize, running: usize, idle: bool) -> Report {
        Report { engine: ottili_files_sync::Status { waiting, running, ..Default::default() }, idle, open, ..Default::default() }
    }
    fn file(path: &str, phase: Phase) -> ottili_files_client::run::FileState { ottili_files_client::run::FileState { path: path.into(), work: Work::Upload, phase } }

    #[test]
    fn the_status_counts_up_as_files_get_done_and_starts_over_afterwards() {
        let (mut batch, mut last) = (0, None);
        let running = vec![file("a", Phase::Running { done: 1, total: 2 })];
        assert_eq!(status(&report(running.clone(), 9, 1, false), &mut batch, &mut last).0, Status::Syncing { done: 0, total: 10, current: "a".into() });
        assert_eq!(status(&report(running, 6, 1, false), &mut batch, &mut last).0, Status::Syncing { done: 3, total: 10, current: "a".into() });
        assert!(matches!(status(&report(vec![], 0, 0, true), &mut batch, &mut last).0, Status::Idle { last_sync: Some(_) }));
        assert_eq!(batch, 0);
    }

    #[test]
    fn a_full_disk_and_a_file_that_is_left_over_are_said_so() {
        let (mut batch, mut last) = (0, None);
        let full = report(vec![file("a", Phase::Failed(Why::Full))], 3, 1, false);
        assert_eq!(status(&full, &mut batch, &mut last).0, Status::DiskFull);
        let refused = report(vec![file("a", Phase::Failed(Why::Refused("quota_exceeded".into())))], 0, 0, false);
        assert_eq!(status(&refused, &mut batch, &mut last).0, Status::Attention { detail: "why_quota".into() });
        assert_eq!(files(&refused), (vec![FileNow { path: "a".into(), work: FileWork::Upload, state: FileState::Failed("why_quota") }], 0));
        let gone = Report { folder_missing: true, ..report(vec![], 0, 0, false) };
        assert_eq!(status(&gone, &mut batch, &mut last).0, Status::Attention { detail: "why_folder_missing".into() });
    }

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
