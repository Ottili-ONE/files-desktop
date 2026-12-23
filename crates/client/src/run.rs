//! One mirrored folder: the engine, the disk, what survives, the server, and the loop between them. The engine
//! decides; this only does what it asks and tells it what came of it.

use crate::disk::{Disk, OpenError};
use crate::server::{take_refusal, Server};
use crate::store::{Result, Store};
use notify::{RecursiveMode, Watcher as _};
use ottili_files_sync::name::Naming;
use ottili_files_sync::{Answer, Command, Config, Engine, Event, Failure, Job, LocalId, OpenState, Outcome, Problem, RemoteId, Spot, Status};
pub use ottili_files_sync::{Looked, PathState, Work};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// A full look at the disk now and then, in case the system did not tell about a change.
const FULL_PASS: Duration = Duration::from_secs(30 * 60);
const GATHER: Duration = Duration::from_millis(300);
/// How many unfinished files a report names. The others are only counted.
const SHOWN: usize = 100;
/// People are not told more often than this, unless something important changed.
const TELL_EVERY: Duration = Duration::from_millis(200);

#[derive(Clone, Debug)]
pub struct Options {
    /// The address of Ottili Files.
    pub server: String,
    /// The token of this computer. Empty only against a server for development.
    pub token: String,
    /// The folder that mirrors the spaces.
    pub folder: PathBuf,
    /// Where what has to survive is kept. Not inside `folder`.
    pub state: PathBuf,
    /// How a person calls this computer. Part of the name of a copy.
    pub device: String,
    pub conflict_word: String,
    /// Spaces and folders that are not mirrored here, by id. What was taken out leaves this computer once the
    /// server has all of it; nothing on the server is touched.
    pub excluded: Vec<String>,
    /// Folders that are never mirrored, by the folder they are in and their name: (parent id, name).
    pub hidden: Vec<(String, String)>,
    /// What a space is called on this computer, by its id. One that is not listed keeps the server's name.
    pub space_names: BTreeMap<String, String>,
    pub upload_limit_kbps: u32,
    pub download_limit_kbps: u32,
}

/// What the mirror is doing, for people.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Report {
    pub engine: Status,
    pub paused: bool,
    pub signed_out: bool,
    /// Nothing is left to do, as far as is known.
    pub idle: bool,
    pub files: usize,
    /// What is not done yet, file by file: what is being done, what did not work, what waits.
    pub open: Vec<FileState>,
    /// The mirrored folder is not where it was: unplugged, unmounted or moved away.
    pub folder_missing: bool,
}

/// One file or folder that is not done yet.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileState { pub path: String, pub work: Work, pub phase: Phase }

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Phase {
    Waiting,
    /// `done` of `total` bytes. Both are 0 where there is nothing to count.
    Running { done: u64, total: u64 },
    Failed(Why),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Why {
    /// No room on the disk of this computer.
    Full,
    /// Another program has it, or this computer does not allow it.
    Busy,
    /// It changes all the time.
    Changing,
    /// The server said no, with its word for why (may be empty).
    Refused(String),
    BadName,
    ReadOnly,
    NotServed,
}

/// What the mirror has to tell.
#[derive(Clone, PartialEq, Debug)]
pub enum News {
    State(Report),
    /// Something was done: `uploaded`, `downloaded`, `deleted-local`, `deleted-remote`, `moved`, `conflict` or `folder`.
    /// Of a `conflict`, `path` is the file both sides changed and `other` the name under which the version of this
    /// computer was kept.
    Done { kind: &'static str, path: String, other: Option<String> },
}

enum Message {
    /// With the word of the server, if it said no.
    Done(u64, Outcome, Option<String>),
    Noticed(Vec<PathBuf>),
    NoticesLost,
    Answer(Answer),
    /// What these paths are, for marks. Only looks.
    Look(Vec<PathBuf>, Sender<Vec<Looked>>),
    Pause(bool),
    Scan,
    Quit,
}

/// To speak to a mirror that runs.
#[derive(Clone)]
pub struct Handle(Sender<Message>);
impl Handle {
    pub fn pause(&self, paused: bool) { let _ = self.0.send(Message::Pause(paused)); }
    pub fn scan(&self) { let _ = self.0.send(Message::Scan); }
    /// The answer to "should very many files really be deleted or replaced?".
    pub fn answer(&self, answer: Answer) { let _ = self.0.send(Message::Answer(answer)); }
    pub fn quit(&self) { let _ = self.0.send(Message::Quit); }

    /// What each of these paths is. They go from the top of the mirrored folder. `None` if the mirror does not
    /// answer in time, or runs no more.
    pub fn look_up(&self, paths: Vec<PathBuf>, patience: Duration) -> Option<Vec<Looked>> {
        let (tell, told) = channel();
        self.0.send(Message::Look(paths, tell)).ok()?;
        told.recv_timeout(patience).ok()
    }
}

struct Deed { kind: &'static str, path: String, other: Option<String> }

pub struct Mirror {
    engine: Engine,
    disk: Arc<Disk>,
    server: Arc<Server>,
    store: Store,
    disk_jobs: Sender<(u64, Command)>,
    messages: (Sender<Message>, Receiver<Message>),
    began: Instant,
    paused: bool,
    stages: u64,
    /// What each job on the way will have done, if it works out.
    doing: BTreeMap<u64, Deed>,
    /// Bytes moved so far and in all, of each transfer on the way.
    moving: BTreeMap<u64, (Arc<AtomicU64>, u64)>,
    /// What the server said when it refused a file.
    refusals: BTreeMap<String, String>,
    conflict_word: String,
    excluded: BTreeSet<RemoteId>,
    hidden: Vec<(RemoteId, String)>,
    _watcher: Option<notify::RecommendedWatcher>,
}

impl Mirror {
    pub fn open(options: Options) -> Result<Mirror> {
        if let Some(parent) = options.state.parent() { std::fs::create_dir_all(parent)?; }
        let mut store = Store::open(&options.state)?;
        let marker = store.get("marker")?;
        if marker.is_none() { std::fs::create_dir_all(&options.folder)?; }
        let folder = std::fs::canonicalize(&options.folder).map_err(|_| OpenError::NotTheSameFolder.to_string())?;
        if std::fs::canonicalize(options.state.parent().unwrap_or(Path::new("."))).is_ok_and(|state| state.starts_with(&folder)) {
            return Err("what the client remembers cannot lie inside the mirrored folder".into());
        }
        let disk = Disk::open(&folder, marker.as_deref()).map_err(|e| e.to_string())?;
        let root = disk.root_id()?;
        let root_text = format!("{}-{}", root.0, root.1);
        match store.get("root")? {
            Some(known) if known != root_text => return Err(OpenError::NotTheSameFolder.to_string().into()),
            Some(_) => {}
            None => { store.set("root", &root_text)?; store.set("marker", disk.marker())?; }
        }
        let key = match store.get("key")? {
            Some(key) => key,
            None => { let key = format!("pc{}", hex::encode(rand::random::<[u8; 6]>())); store.set("key", &key)?; key }
        };
        let state = store.load(root)?;
        store.compact(&state)?;
        let config = Config {
            key: key.into(), device: options.device.as_str().into(), conflict_word: options.conflict_word.as_str().into(), naming: Naming::Unix,
            folds: cfg!(target_os = "macos"), notices: true, quiet: 3000, uploads: 3, downloads: 3, brake_files: 50, brake_share: 30, first_retry: 2000, last_retry: 300_000,
        };
        let engine = Engine::new(config, state);
        let excluded: BTreeSet<RemoteId> = options.excluded.iter().map(|id| RemoteId(id.as_str().into())).collect();
        let hidden: Vec<(RemoteId, String)> = options.hidden.iter().map(|(parent, name)| (RemoteId(parent.as_str().into()), name.clone())).collect();

        let mut server = Server::new(&options.server, &options.token, &store.get("view")?.unwrap_or_default())?;
        server.space_names = options.space_names.clone();
        server.up_limit.store(u64::from(options.upload_limit_kbps) * 1024, Ordering::Relaxed);
        server.down_limit.store(u64::from(options.download_limit_kbps) * 1024, Ordering::Relaxed);

        let messages = channel();
        let disk = Arc::new(disk);
        let (disk_jobs, jobs) = channel::<(u64, Command)>();
        let (worker, done) = (disk.clone(), messages.0.clone());
        std::thread::Builder::new().name("ottili-disk".into()).spawn(move || {
            for (token, command) in jobs {
                if let Some(outcome) = worker.run(&command) { if done.send(Message::Done(token, outcome, None)).is_err() { break; } }
            }
        })?;
        let watcher = watch(&folder, messages.0.clone()).map_err(|e| log::warn!("changes are not watched, the folder is read now and then: {e}")).ok();
        let mut mirror = Mirror { excluded, hidden, engine, disk, server: Arc::new(server), store, disk_jobs, messages, began: Instant::now(), paused: false, stages: 0, doing: BTreeMap::new(), moving: BTreeMap::new(), refusals: BTreeMap::new(), conflict_word: options.conflict_word.clone(), _watcher: watcher };
        mirror.choose_folders();
        Ok(mirror)
    }

    /// Tell the engine what this computer should not have. A folder that is named is found once the server's tree
    /// was read; it is told before the engine is asked what to do about it.
    fn choose_folders(&mut self) {
        let remote = &self.engine.state().remote;
        let mut wanted = self.excluded.clone();
        wanted.extend(self.hidden.iter().filter_map(|(parent, name)| remote.named(parent, name).cloned()));
        let skipped = &self.engine.state().skipped;
        let add: Vec<RemoteId> = wanted.difference(skipped).cloned().collect();
        // Only with the whole tree at hand is it certain that something is not one of the named folders.
        let back: Vec<RemoteId> = if remote.is_whole() { skipped.difference(&wanted).cloned().collect() } else { vec![] };
        for id in add { let now = self.now(); self.engine.handle(Event::Skip(id, true), now); }
        for id in back { let now = self.now(); self.engine.handle(Event::Skip(id, false), now); }
    }

    pub fn handle(&self) -> Handle { Handle(self.messages.0.clone()) }

    /// What is not in agreement and why nothing happens about it, for a report.
    pub fn explain(&self) -> Vec<String> { self.engine.explain() }

    fn now(&self) -> u64 { self.began.elapsed().as_millis() as u64 }

    fn report(&self) -> Report {
        Report {
            engine: self.engine.status(), paused: self.paused, signed_out: self.server.signed_out.load(Ordering::Relaxed),
            idle: self.engine.is_idle(), files: self.engine.state().agreed.len().saturating_sub(1),
            open: self.engine.open_work(SHOWN).into_iter().map(|one| self.file_state(one)).collect(),
            folder_missing: !self.disk.root().join(crate::disk::HOME).join("folder").is_file(),
        }
    }

    fn file_state(&self, one: ottili_files_sync::Open) -> FileState {
        let phase = match one.state {
            OpenState::Waiting => Phase::Waiting,
            OpenState::Running(token) => {
                let (done, total) = self.moving.get(&token).map_or((0, 0), |(done, total)| (done.load(Ordering::Relaxed).min(*total), *total));
                Phase::Running { done, total }
            }
            OpenState::Failed(failure) => Phase::Failed(match failure {
                Failure::Full => Why::Full,
                Failure::Busy => Why::Busy,
                Failure::Refused => Why::Refused(self.refusals.get(&one.path).cloned().unwrap_or_default()),
                _ => Why::Changing,
            }),
            OpenState::Stuck(Problem::Name) => Phase::Failed(Why::BadName),
            OpenState::Stuck(Problem::ReadOnly) => Phase::Failed(Why::ReadOnly),
            OpenState::Stuck(Problem::NotServed) => Phase::Failed(Why::NotServed),
        };
        FileState { path: one.path, work: one.work, phase }
    }

    fn spawn(&self, token: u64, work: impl FnOnce() -> Outcome + Send + 'static) {
        let done = self.messages.0.clone();
        std::thread::spawn(move || {
            let outcome = work();
            let _ = done.send(Message::Done(token, outcome, take_refusal()));
        });
    }

    fn what(&self, command: &Command) -> Option<Deed> {
        let path = |spot: &Spot, name: Option<&str>| spot.path.iter().map(|n| &**n).chain(name).collect::<Vec<_>>().join("/");
        let known = |id: &RemoteId| self.engine.remote_path(id).unwrap_or_default();
        let plain = |kind, path| Some(Deed { kind, path, other: None });
        // A new name with the word for copies in it, which the old one did not have, is a copy the engine made
        // because both sides changed the same file.
        let mark = format!("({}", self.conflict_word);
        let renamed = |old: String, new: String, name: &str| {
            if name.contains(&mark) && !old.rsplit('/').next().is_some_and(|last| last.contains(&mark)) { Some(Deed { kind: "conflict", path: old, other: Some(name.to_string()) }) }
            else { plain("moved", new) }
        };
        match command {
            Command::MakeFolder { spot, name, .. } => plain("folder", path(spot, Some(name))),
            Command::Move { from, to, name, .. } => renamed(path(from, None), path(to, Some(name)), name),
            Command::Remove { spot, .. } => plain("deleted-local", path(spot, None)),
            Command::Put { spot, name, .. } => plain("downloaded", path(spot, Some(name))),
            Command::Upload { spot, .. } => plain("uploaded", path(spot, None)),
            Command::CreateFolder { parent, name, .. } => plain("folder", format!("{}/{name}", known(parent))),
            Command::MoveThere { id, parent, name, .. } => renamed(known(id), format!("{}/{name}", known(parent)), name),
            Command::Trash { id, .. } => plain("deleted-remote", known(id)),
            _ => None,
        }
    }

    fn start(&mut self, Job { token, command }: Job) -> Result<()> {
        if let Some(what) = self.what(&command) { self.doing.insert(token, what); }
        let moved = Arc::new(AtomicU64::new(0));
        match &command {
            Command::Fetch { content, .. } | Command::Upload { content, .. } => { self.moving.insert(token, (moved.clone(), content.size)); }
            _ => {}
        }
        let (server, disk) = (self.server.clone(), self.disk.clone());
        match command {
            // Stored before anything else happens. If that fails, nothing else may happen.
            Command::Save(records) => { self.store.save(&records)?; self.store.compact(self.engine.state())?; }
            Command::Fetch { id, version, content, .. } => {
                self.stages += 1;
                let stage = self.stages;
                let into = disk.stage_path(stage);
                // The disk commands do not say which file a fetch is for.
                if let Some(path) = self.engine.remote_path(&id) { self.doing.insert(token, Deed { kind: "fetched", path, other: None }); }
                self.spawn(token, move || match server.fetch(&id, version, content, &into, &moved) {
                    Ok(()) => Outcome::Staged(stage),
                    Err(failure) => { log::debug!("not fetched {}: {failure:?}", id.0); let _ = std::fs::remove_file(&into); Outcome::Failed(failure) }
                });
            }
            Command::ReadLog { after, wait } => self.spawn(token, move || server.read_log(after, wait)),
            Command::ReadAll => self.spawn(token, move || server.read_all()),
            Command::ReadBelow { id } => self.spawn(token, move || server.read_below(&id)),
            Command::WhatBecameOf { keys } => self.spawn(token, move || server.became(&keys)),
            Command::CreateFolder { key, parent, name } => self.spawn(token, move || server.create_folder(&key, &parent, &name)),
            Command::MoveThere { key, id, parent, name, change } => self.spawn(token, move || server.move_there(&key, &id, &parent, &name, change)),
            Command::Trash { key, id, as_of } => self.spawn(token, move || server.trash(&key, &id, as_of)),
            Command::Upload { key, from, spot, print, content, goal } => self.spawn(token, move || match disk.open_unchanged(from, &spot, print) {
                Ok(file) => server.upload(&key, &goal, content, file, &moved),
                Err(failure) => Outcome::Failed(failure),
            }),
            disk_command => self.disk_jobs.send((token, disk_command))?,
        }
        Ok(())
    }

    /// What a path below the mirrored folder is. A file that changed on the disk since the engine saw it is on
    /// its way, even if the engine has not heard of the change yet.
    fn look_up(&self, path: &Path) -> Looked {
        let names: Option<Vec<&str>> = path.components().map(|part| part.as_os_str().to_str()).collect();
        let unknown = Looked { state: PathState::Pending, id: None, parent: None, folder: false, print: None };
        let Some(names) = names else { return unknown };
        if names.first() == Some(&crate::disk::HOME) { return Looked { state: PathState::Excluded, ..unknown }; }
        let mut looked = self.engine.look_up(&names);
        if looked.state == PathState::Synced {
            if let Some(print) = looked.print {
                if !std::fs::symlink_metadata(self.disk.root().join(path)).is_ok_and(|meta| crate::disk::print_of(&meta) == print) { looked.state = PathState::Pending; }
            }
        }
        looked
    }

    fn folders(&self, paths: &[PathBuf]) -> Vec<LocalId> {
        let mut all = BTreeSet::new();
        for path in paths {
            let Ok(inside) = path.strip_prefix(self.disk.root()) else { continue };
            if inside.starts_with(crate::disk::HOME) { continue; }
            let Some(dir) = path.parent().filter(|dir| dir.starts_with(self.disk.root())) else { continue };
            let Ok(meta) = std::fs::symlink_metadata(dir) else { continue };
            let born = meta.created().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
            all.insert(LocalId(meta.ino(), born));
        }
        all.into_iter().collect()
    }

    /// Run until told to quit, or, with `once`, until there is nothing left to do.
    pub fn run(&mut self, once: Option<Duration>, mut tell: impl FnMut(&News)) -> Result<Report> {
        let mut told = Report::default();
        let mut full_pass = Instant::now();
        let mut quiet_since: Option<Instant> = None;
        let mut told_at = Instant::now();
        let mut view = self.server.view();
        let started = Instant::now();
        loop {
            self.choose_folders();
            if !self.paused {
                // Never more than this in one go, so that answers are heard.
                for _ in 0..64 { let Some(job) = self.engine.next(self.now()) else { break }; self.start(job)?; }
            }
            let now_view = self.server.view();
            if now_view != view { self.store.set("view", &now_view)?; view = now_view; }
            let report = self.report();
            let urgent = (report.idle, report.paused, report.signed_out, report.folder_missing, report.engine.offline, report.engine.asked) != (told.idle, told.paused, told.signed_out, told.folder_missing, told.engine.offline, told.engine.asked);
            if report != told && (urgent || told_at.elapsed() >= TELL_EVERY) { tell(&News::State(report.clone())); told = report.clone(); told_at = Instant::now(); }
            if let Some(limit) = once {
                // A moment without anything to do: the disk tells a little late.
                let quiet = report.idle && !report.engine.reading_server && !report.engine.reading_disk;
                quiet_since = if quiet { quiet_since.or_else(|| Some(Instant::now())) } else { None };
                if quiet_since.is_some_and(|at| at.elapsed() > Duration::from_secs(2)) || report.engine.asked.is_some() || report.signed_out { return Ok(report); }
                if started.elapsed() > limit { return Ok(report); }
            }
            if full_pass.elapsed() > FULL_PASS { full_pass = Instant::now(); self.engine.handle(Event::NoticesLost, self.now()); let _ = self.disk.forget_old(); }

            // While bytes move, look often enough to show how far they are; and never sit on news that was held back.
            let longest = if once.is_some() { 200 } else if !self.moving.is_empty() || report != told { 250 } else { 1000 };
            let wait = self.engine.wake_at().map_or(1000, |at| at.saturating_sub(self.now())).clamp(10, longest);
            let mut next = match self.messages.1.recv_timeout(Duration::from_millis(wait)) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(report),
            };
            let mut paths = Vec::new();
            while let Some(message) = next.take() {
                match message {
                    Message::Done(token, outcome, refusal) => {
                        self.moving.remove(&token);
                        if let Some(Deed { kind, path, other }) = self.doing.remove(&token) {
                            if matches!(outcome, Outcome::Failed(_)) {
                                if let Some(reason) = refusal { self.refusals.insert(path, reason); }
                            } else if kind != "fetched" {
                                self.refusals.remove(&path);
                                tell(&News::Done { kind, path, other });
                            }
                        }
                        self.engine.handle(Event::Done(token, outcome), self.now());
                    }
                    Message::Noticed(more) => {
                        paths.extend(more);
                        // A program that saves tells several times in a row.
                        std::thread::sleep(GATHER / 10);
                    }
                    Message::NoticesLost | Message::Scan => self.engine.handle(Event::NoticesLost, self.now()),
                    Message::Answer(answer) => self.engine.handle(Event::Answered(answer), self.now()),
                    Message::Pause(paused) => self.paused = paused,
                    Message::Look(paths, tell) => { let _ = tell.send(paths.iter().map(|path| self.look_up(path)).collect()); }
                    Message::Quit => return Ok(self.report()),
                }
                if paths.len() < 4096 { next = self.messages.1.try_recv().ok(); }
            }
            if !paths.is_empty() {
                let folders = self.folders(&paths);
                if !folders.is_empty() { self.engine.handle(Event::Noticed(folders), self.now()); }
            }
        }
    }
}

fn watch(folder: &Path, tell: Sender<Message>) -> notify::Result<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let message = match result {
            Ok(event) if event.need_rescan() => Message::NoticesLost,
            // Reading is not a change.
            Ok(event) if matches!(event.kind, notify::EventKind::Access(_)) => return,
            Ok(event) => Message::Noticed(event.paths),
            Err(_) => Message::NoticesLost,
        };
        let _ = tell.send(message);
    })?;
    watcher.watch(folder, RecursiveMode::Recursive)?;
    Ok(watcher)
}

