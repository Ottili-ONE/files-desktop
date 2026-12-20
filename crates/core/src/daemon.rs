//! The background worker: watches the folders, polls the server for changes, runs sync rounds,
//! and reports what is going on through a channel the tray / window / CLI can show.
use crate::api::Quota;
use crate::config::{Env, Paths, Settings};
use crate::engine::{Control, Event};
use crate::error::Error;
use crate::secrets::TokenStore;
use crate::service::Service;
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
    Resume,
    /// The person agreed to carry out deletions that were held back.
    ConfirmDeletions,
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
    /// Something the person should look at (`detail` is a short message, may be empty).
    Attention { detail: String },
}

#[derive(Clone, Debug)]
pub enum Update {
    Status(Status),
    /// One finished action, for the activity list and notifications.
    Item { kind: String, path: String, ok: bool, detail: String },
    Quota(Quota),
    /// Deletions waiting for the person's OK (0 = none).
    Held(usize),
}

pub struct Handle {
    tx: Sender<Command>,
    pub updates: Receiver<Update>,
    join: Option<std::thread::JoinHandle<()>>,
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
    let join = std::thread::Builder::new().name("ottili-sync".into()).spawn(move || run(env, rx, utx)).expect("thread");
    Handle { tx, updates: urx, join: Some(join) }
}

fn say(u: &Sender<Update>, s: Status) { let _ = u.send(Update::Status(s)); }

fn run(env: Env, cmds: Receiver<Command>, out: Sender<Update>) {
    let control = Arc::new(Control::new());
    let dirty = Arc::new(AtomicI64::new(0)); // unix millis of the last local change we have not synced yet
    let mut last_sync: Option<i64>;
    let mut backoff = 0u32;
    let mut force = true; // first round right away
    let mut confirm = false;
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
            Ok(Command::Pause) => { set_paused(&mut svc, true); say(&out, Status::Paused); continue; }
            Ok(Command::Resume) => { set_paused(&mut svc, false); force = true; }
            Ok(Command::Reload) => { svc = None; watch_key.clear(); continue; }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let Some(s) = svc.as_ref() else { continue };
        if s.settings.paused { say(&out, Status::Paused); continue; }

        let local_changed = {
            let t = dirty.load(Ordering::SeqCst);
            t != 0 && now_millis() - t >= 2000 // quiet for two seconds
        };
        let due = force || local_changed || remote_changed(s);
        if !due { continue; }

        let before = s.api.change_head().ok();
        dirty.store(0, Ordering::SeqCst);
        control.reset();
        say(&out, Status::Syncing { done: 0, total: 0, current: String::new() });
        let mut emit = |e: Event| match e {
            Event::Progress { done, total, current, .. } => say(&out, Status::Syncing { done, total, current }),
            Event::Item { kind, path, ok, detail } => { let _ = out.send(Update::Item { kind, path, ok, detail }); }
            _ => {}
        };
        let res = s.sync_once(&control, confirm, &mut emit);
        confirm = false;
        force = false;
        match res {
            Ok(sum) => {
                backoff = 0;
                last_sync = Some(now_secs());
                if let Some(h) = before { s.store.kv_set("change_head", &h.to_string()).ok(); }
                s.store.kv_set("last_sync", &now_secs().to_string()).ok();
                if let Some(q) = sum.quota { let _ = out.send(Update::Quota(q)); }
                let _ = out.send(Update::Held(sum.report.held_deletions));
                if sum.report.failed > 0 || !sum.errors.is_empty() {
                    let detail = sum.report.first_error.clone().or_else(|| sum.errors.first().map(|(_, e)| e.to_string())).unwrap_or_default();
                    say(&out, Status::Attention { detail });
                } else if sum.report.held_deletions > 0 {
                    say(&out, Status::Attention { detail: String::new() });
                } else {
                    say(&out, Status::Idle { last_sync });
                }
            }
            Err(Error::SessionEnded) | Err(Error::NotSignedIn) => {
                TokenStore::new(env, &s.paths).clear();
                svc = None;
                say(&out, Status::SignedOut);
            }
            Err(e) if e.is_transient() => { backoff += 1; say(&out, Status::Offline); }
            Err(e) => { backoff += 1; say(&out, Status::Attention { detail: e.to_string() }); }
        }
    }
    drop(watcher);
}

fn now_millis() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }

fn set_paused(svc: &mut Option<Service>, paused: bool) {
    if let Some(s) = svc.as_mut() {
        s.settings.paused = paused;
        let _ = s.settings.save(&s.paths.settings_file());
    }
}

fn remote_changed(s: &Service) -> bool {
    match s.api.change_head() {
        Ok(h) => s.store.kv_get("change_head").and_then(|v| v.parse::<u64>().ok()) != Some(h),
        Err(_) => false,
    }
}

fn watch_key_of(s: &Service) -> String {
    let mut k = s.sync_root().to_string_lossy().to_string();
    for b in s.settings.backups.iter().filter(|b| b.enabled) { k.push('|'); k.push_str(&b.path.to_string_lossy()); }
    k
}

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
