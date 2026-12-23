//! The background worker: watches the folders, polls the server for changes, runs sync rounds,
//! and reports what is going on through a channel the tray / window / CLI can show.
use crate::api::Quota;
use crate::config::{Env, Paths, Settings};
use crate::engine::{Control, Event};
use crate::error::Error;
use crate::secrets::TokenStore;
use crate::service::Service;
use crate::status::Board;
use crate::store::now_secs;
use notify::{RecursiveMode, Watcher};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    SyncNow,
    Pause,
    /// Pause and go on by itself after this many hours.
    PauseFor(u32),
    Resume,
    /// The person agreed to carry out deletions that were held back.
    ConfirmDeletions,
    /// The person wants to keep what would have been deleted.
    KeepFiles,
    /// Forget what was synced and compare everything again. No file is deleted.
    ResetMemory,
    /// Settings or sign-in changed on disk: start over with them.
    Reload,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle { last_sync: Option<i64> },
    Syncing { done: usize, total: usize, current: String },
    Paused,
    Offline,
    SignedOut,
    /// Something the person should look at (`detail` is a short message or the key of one, may be empty).
    Attention { detail: String },
    /// This computer has no room for what should be stored on it.
    DiskFull,
}

/// A file or folder that is not done yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileNow { pub path: String, pub work: FileWork, pub state: FileState }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileWork { Upload, Download, Check, Change }

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    Waiting,
    /// Bytes moved and in all; both 0 where there is nothing to count.
    Running { done: u64, total: u64 },
    /// Why not, as the key of a text.
    Failed(&'static str),
}

#[derive(Clone, Debug)]
pub enum Update {
    Status(Status),
    /// One finished action, for the activity list and notifications.
    Item { kind: String, path: String, ok: bool, detail: String },
    Quota(Quota),
    /// Deletions waiting for the person's OK (0 = none).
    Held(usize),
    /// A backup folder finished uploading something (`pair` is its pair id, `at` the time).
    BackupDone { pair: String, at: i64 },
    /// Something about the backup folders changed: one started, ended or was switched off.
    BackupState,
    /// What is not done yet: the first of them by name, and how many more there are.
    Files { files: Vec<FileNow>, more: usize },
}

pub struct Handle {
    tx: Sender<Command>,
    /// What each file is, for the window and the file manager.
    pub board: Arc<Board>,
    pub updates: Receiver<Update>,
    join: Option<std::thread::JoinHandle<()>>,
    /// Answers the file manager for as long as the worker runs.
    #[cfg(unix)]
    _marks: Option<crate::status_socket::Server>,
}

impl Handle {
    pub fn send(&self, c: Command) { let _ = self.tx.send(c); }
    pub fn sender(&self) -> Sender<Command> { self.tx.clone() }
    pub fn quit(mut self) {
        let _ = self.tx.send(Command::Quit);
        if let Some(j) = self.join.take() { let _ = j.join(); }
    }
}

/// Only one client per profile may run.
pub struct InstanceLock { _file: std::fs::File }
impl InstanceLock {
    pub fn acquire(paths: &Paths) -> Option<InstanceLock> {
        use fs2::FileExt;
        let f = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(paths.lock_file()).ok()?;
        f.try_lock_exclusive().ok()?;
        Some(InstanceLock { _file: f })
    }
}

pub fn spawn(env: Env) -> Handle {
    let (tx, rx) = channel::<Command>();
    let (utx, urx) = channel::<Update>();
    let board = Board::new();
    #[cfg(unix)]
    let marks = board.clone();
    let join = std::thread::Builder::new().name("ottili-sync".into()).spawn(move || {
        #[cfg(unix)]
        crate::mirror::run(env, rx, utx, marks);
        #[cfg(not(unix))]
        run(env, rx, utx);
    }).expect("thread");
    #[cfg(unix)]
    let server = Paths::for_env(env).ok().and_then(|paths| {
        let at = crate::status_socket::socket_path(env, &paths);
        crate::status_socket::serve(&at, board.clone()).map_err(|e| log::warn!("no status marks in the file manager: {e}")).ok()
    });
    Handle { tx, board, updates: urx, join: Some(join), #[cfg(unix)] _marks: server }
}

pub(crate) fn say(u: &Sender<Update>, s: Status) { let _ = u.send(Update::Status(s)); }

#[cfg_attr(unix, allow(dead_code))]
fn run(env: Env, cmds: Receiver<Command>, out: Sender<Update>) {
    let control = Arc::new(Control::new());
    let dirty = Arc::new(AtomicI64::new(0)); // unix millis of the last local change we have not synced yet
    let mut last_sync: Option<i64> = None;
    let mut backoff = 0u32;
    let mut force = true; // first round right away
    let mut confirm = false;
    let mut offline = false; // we already told the person "no connection"; only tell them again when it changes
    let mut watcher: Option<notify::RecommendedWatcher> = None;
    let mut watch_key = String::new();
    let mut svc: Option<Service> = None;

    loop {
        // (re)open the profile when needed
        if svc.is_none() {
            match Service::open(env) {
                Ok(s) => { svc = Some(s); force = true; }
                Err(_) => say(&out, Status::SignedOut),
            }
        }
        if let Some(s) = svc.as_mut() {
            // pick up settings changes made by the window
            s.settings = Settings::load(&s.paths.settings_file());
            let key = watch_key_of(s);
            if key != watch_key { watcher = make_watcher(s, dirty.clone()); watch_key = key; }
        }

        let poll = svc.as_ref().map(|s| s.settings.poll_seconds.max(5)).unwrap_or(30);
        let wait = if backoff > 0 { Duration::from_secs((poll << backoff.min(4)).min(300)) } else { Duration::from_secs(poll.min(5)) };

        match cmds.recv_timeout(wait) {
            Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Command::SyncNow) => { force = true; backoff = 0; }
            Ok(Command::ConfirmDeletions) => { force = true; confirm = true; }
            Ok(Command::KeepFiles) => { force = true; }
            Ok(Command::ResetMemory) => { if let Some(s) = svc.as_ref() { if let Err(e) = s.store.clear_all() { log::warn!("reset: {e}"); } } svc = None; watch_key.clear(); continue; }
            Ok(Command::Pause) => { if let Some(s) = svc.as_mut() { set_paused(s, true, None); } say(&out, Status::Paused); continue; }
            Ok(Command::PauseFor(hours)) => { if let Some(s) = svc.as_mut() { set_paused(s, true, Some(now_secs() + i64::from(hours) * 3600)); } say(&out, Status::Paused); continue; }
            Ok(Command::Resume) => { if let Some(s) = svc.as_mut() { set_paused(s, false, None); } force = true; }
            Ok(Command::Reload) => { svc = None; watch_key.clear(); continue; }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if let Some(s) = svc.as_mut() { if pause_is_over(&s.settings, now_secs()) { set_paused(s, false, None); force = true; } }
        let Some(s) = svc.as_ref() else { continue };
        if s.settings.paused { say(&out, Status::Paused); continue; }

        // The poll doubles as the connection check: ask the server where its change feed stands,
        // starting from the cursor of the last round. "No connection" then shows up even when
        // nothing local changed and no sync round is due.
        let since = stored_head(&s.store);
        let head = match s.api.change_head(since) {
            Ok(h) => {
                if offline {
                    offline = false;
                    log::info!("the server is reachable again");
                    // Clear the "no connection" warning even when no sync round is due.
                    say(&out, Status::Idle { last_sync });
                }
                Some(h)
            }
            Err(e) if e.is_transient() => {
                if !offline {
                    offline = true;
                    log::warn!("the server is not reachable: {e}");
                    say(&out, Status::Offline);
                }
                None
            }
            Err(Error::SessionEnded) | Err(Error::NotSignedIn) => {
                log::warn!("the server ended this computer's session");
                TokenStore::new(env, &s.paths).clear();
                svc = None;
                say(&out, Status::SignedOut);
                continue;
            }
            Err(e) => { log::warn!("change feed error: {e}"); None }
        };

        let local_changed = {
            let t = dirty.load(Ordering::SeqCst);
            t != 0 && now_millis() - t >= 2000 // quiet for two seconds
        };
        let remote_changed = head.is_some_and(|h| h != since);
        let due = force || local_changed || remote_changed;
        if !due { continue; }

        dirty.store(0, Ordering::SeqCst);
        control.reset();
        log::info!("sync round started ({} local, {} remote changes)", if local_changed { 1 } else { 0 }, if remote_changed { 1 } else { 0 });
        say(&out, Status::Syncing { done: 0, total: 0, current: String::new() });
        let mut emit = |e: Event| match e {
            Event::Progress { done, total, current, .. } => say(&out, Status::Syncing { done, total, current }),
            Event::Item { kind, path, ok, detail } => { let _ = out.send(Update::Item { kind, path, ok, detail }); }
            Event::Finished { pair, report } if pair.starts_with("backup:") => {
                let at = now_secs();
                if note_backup(&s.store, &pair, &report, at) { let _ = out.send(Update::BackupDone { pair, at }); }
            }
            _ => {}
        };
        let res = s.sync_once(&control, confirm, &mut emit);
        confirm = false;
        force = false;
        match res {
            Ok(sum) => {
                backoff = 0;
                offline = false;
                last_sync = Some(now_secs());
                // Remember where the feed stood before the round. Changes that arrived while it
                // ran stay newer than this and are picked up by the next poll.
                if let Some(h) = head { s.store.kv_set("change_head", &h.to_string()).ok(); }
                s.store.kv_set("last_sync", &now_secs().to_string()).ok();
                if let Some(q) = sum.quota { let _ = out.send(Update::Quota(q)); }
                let _ = out.send(Update::Held(sum.report.held_deletions));
                let r = &sum.report;
                log::info!("round finished: {} uploaded, {} downloaded, {} removed, {} conflicts, {} held, {} failed",
                    r.uploaded, r.downloaded, r.deleted, r.conflicts, r.held_deletions, r.failed);
                if r.failed > 0 || !sum.errors.is_empty() {
                    let detail = r.first_error.clone().or_else(|| sum.errors.first().map(|(_, e)| e.to_string())).unwrap_or_default();
                    log::warn!("round finished with errors: {detail}");
                    say(&out, Status::Attention { detail });
                } else if r.held_deletions > 0 {
                    say(&out, Status::Attention { detail: String::new() });
                } else {
                    say(&out, Status::Idle { last_sync });
                }
            }
            Err(Error::SessionEnded) | Err(Error::NotSignedIn) => {
                log::warn!("signed out: the session is gone");
                TokenStore::new(env, &s.paths).clear();
                svc = None;
                say(&out, Status::SignedOut);
            }
            Err(e) if e.is_transient() => {
                backoff += 1;
                if !offline { offline = true; log::warn!("sync failed, the server is not reachable: {e}"); }
                say(&out, Status::Offline);
            }
            Err(e) => { backoff += 1; log::warn!("sync failed: {e}"); say(&out, Status::Attention { detail: e.to_string() }); }
        }
    }
    drop(watcher);
}

/// The change-feed cursor stored with the last round (0 = never synced).
#[cfg_attr(unix, allow(dead_code))]
fn stored_head(store: &crate::store::Store) -> u64 {
    store.kv_get("change_head").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
}

/// Remember when a backup folder last really moved something. Only a round that changed files
/// counts, so an idle check does not make an old backup look fresh. Returns whether to announce.
#[cfg_attr(unix, allow(dead_code))]
fn note_backup(store: &crate::store::Store, pair: &str, report: &crate::engine::Report, at: i64) -> bool {
    if report.changed() == 0 { return false; }
    store.kv_set(&format!("backup_last:{pair}"), &at.to_string()).is_ok()
}

#[cfg_attr(unix, allow(dead_code))]
fn now_millis() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }

pub(crate) fn set_paused(s: &mut Service, paused: bool, until: Option<i64>) {
    // The loop's copy can be seconds old (the poller waits between rounds): reload before
    // writing, and merge, so a pause can never undo what the window or the CLI changed since.
    s.settings = Settings::load(&s.paths.settings_file());
    let base = s.settings.clone();
    s.settings.paused = paused;
    s.settings.paused_until = until;
    let _ = crate::config::save_merged(&s.paths.settings_file(), &base, &s.settings);
}

/// Was the pause for a time that has passed?
pub(crate) fn pause_is_over(settings: &Settings, now: i64) -> bool { settings.paused && settings.paused_until.is_some_and(|until| now >= until) }

#[cfg_attr(unix, allow(dead_code))]
fn watch_key_of(s: &Service) -> String {
    let mut k = s.sync_root().to_string_lossy().to_string();
    for b in s.settings.backups.iter().filter(|b| b.enabled) { k.push('|'); k.push_str(&b.path.to_string_lossy()); }
    k
}

#[cfg_attr(unix, allow(dead_code))]
fn make_watcher(s: &Service, dirty: Arc<AtomicI64>) -> Option<notify::RecommendedWatcher> {
    let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            // our own temporary download files must not trigger another round
            if ev.paths.iter().all(|p| p.file_name().map(|n| n.to_string_lossy().ends_with(".ottili-partial")).unwrap_or(false)) { return; }
            dirty.store(now_millis(), Ordering::SeqCst);
        }
    }).ok()?;
    let root = s.sync_root();
    let _ = std::fs::create_dir_all(&root);
    let mut add = |p: &Path| { let _ = w.watch(p, RecursiveMode::Recursive); };
    add(&root);
    for b in s.settings.backups.iter().filter(|b| b.enabled) { add(&b.path); }
    Some(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_backup_that_moved_something_counts_as_the_last_backup() {
        let t = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&t.path().join("state.db")).unwrap();
        let idle = crate::engine::Report::default();
        assert!(!note_backup(&store, "backup:bk_1", &idle, 100));
        assert_eq!(store.kv_get("backup_last:backup:bk_1"), None);
        let moved = crate::engine::Report { uploaded: 3, ..Default::default() };
        assert!(note_backup(&store, "backup:bk_1", &moved, 200));
        assert_eq!(store.kv_get("backup_last:backup:bk_1").as_deref(), Some("200"));
        // a later idle round must not overwrite the time of the last real backup
        assert!(!note_backup(&store, "backup:bk_1", &idle, 300));
        assert_eq!(store.kv_get("backup_last:backup:bk_1").as_deref(), Some("200"));
    }

    #[test]
    fn a_pause_for_some_hours_ends_by_itself_and_an_open_one_does_not() {
        let mut settings = Settings { paused: true, paused_until: Some(1000), ..Settings::default() };
        assert!(!pause_is_over(&settings, 999));
        assert!(pause_is_over(&settings, 1000));
        settings.paused_until = None;
        assert!(!pause_is_over(&settings, i64::MAX));
        settings.paused = false;
        settings.paused_until = Some(1);
        assert!(!pause_is_over(&settings, 5));
    }

    #[test]
    fn a_second_instance_cannot_take_the_lock() {
        let t = tempfile::tempdir().unwrap();
        let paths = Paths { config_dir: t.path().join("c"), data_dir: t.path().to_path_buf() };
        let first = InstanceLock::acquire(&paths);
        assert!(first.is_some());
        assert!(InstanceLock::acquire(&paths).is_none());
        drop(first);
        assert!(InstanceLock::acquire(&paths).is_some());
    }
}
