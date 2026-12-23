//! One mirrored folder: the engine, the disk, what survives, the server, and the loop between them. The engine
//! decides; this only does what it asks and tells it what came of it.

use crate::disk::{Disk, OpenError};
use crate::server::Server;
use crate::store::{Result, Store};
use notify::{RecursiveMode, Watcher as _};
use ottili_files_sync::name::Naming;
use ottili_files_sync::{Answer, Command, Config, Engine, Event, Job, LocalId, Outcome, RemoteId, Spot, Status};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// A full look at the disk now and then, in case the system did not tell about a change.
const FULL_PASS: Duration = Duration::from_secs(30 * 60);
const GATHER: Duration = Duration::from_millis(300);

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
    /// Spaces that are not mirrored here.
    pub excluded_spaces: Vec<String>,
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
}

/// What the mirror has to tell.
#[derive(Clone, PartialEq, Debug)]
pub enum News {
    State(Report),
    /// Something was done: `uploaded`, `downloaded`, `deleted-local`, `deleted-remote`, `moved`, `conflict` or `folder`.
    Done { kind: &'static str, path: String },
}

enum Message {
    Done(u64, Outcome),
    Noticed(Vec<PathBuf>),
    NoticesLost,
    Answer(Answer),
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
}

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
    doing: BTreeMap<u64, (&'static str, String)>,
    conflict_word: String,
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
        let skipped = state.skipped.clone();
        let mut engine = Engine::new(config, state);
        let wanted: BTreeSet<RemoteId> = options.excluded_spaces.iter().map(|id| RemoteId(id.as_str().into())).collect();
        for id in wanted.difference(&skipped) { engine.handle(Event::Skip(id.clone(), true), 0); }
        for id in skipped.difference(&wanted).filter(|id| id.0.starts_with("spc_")) { engine.handle(Event::Skip(id.clone(), false), 0); }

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
                if let Some(outcome) = worker.run(&command) { if done.send(Message::Done(token, outcome)).is_err() { break; } }
            }
        })?;
        let watcher = watch(&folder, messages.0.clone()).map_err(|e| log::warn!("changes are not watched, the folder is read now and then: {e}")).ok();
        Ok(Mirror { engine, disk, server: Arc::new(server), store, disk_jobs, messages, began: Instant::now(), paused: false, stages: 0, doing: BTreeMap::new(), conflict_word: options.conflict_word.clone(), _watcher: watcher })
    }

    pub fn handle(&self) -> Handle { Handle(self.messages.0.clone()) }

    /// What is not in agreement and why nothing happens about it, for a report.
    pub fn explain(&self) -> Vec<String> { self.engine.explain() }

    fn now(&self) -> u64 { self.began.elapsed().as_millis() as u64 }

    fn report(&self) -> Report {
        Report {
            engine: self.engine.status(), paused: self.paused, signed_out: self.server.signed_out.load(Ordering::Relaxed),
            idle: self.engine.is_idle(), files: self.engine.state().agreed.len().saturating_sub(1),
        }
    }

    fn spawn(&self, token: u64, work: impl FnOnce() -> Outcome + Send + 'static) {
        let done = self.messages.0.clone();
        std::thread::spawn(move || { let _ = done.send(Message::Done(token, work())); });
    }

    fn what(&self, command: &Command) -> Option<(&'static str, String)> {
        let path = |spot: &Spot, name: Option<&str>| spot.path.iter().map(|n| &**n).chain(name).collect::<Vec<_>>().join("/");
        let named = |id: &RemoteId| self.engine.state().remote.get(id).map_or_else(String::new, |node| node.name.to_string());
        Some(match command {
            Command::MakeFolder { spot, name, .. } => ("folder", path(spot, Some(name))),
            Command::Move { to, name, .. } => (if name.contains(&self.conflict_word) { "conflict" } else { "moved" }, path(to, Some(name))),
            Command::Remove { spot, .. } => ("deleted-local", path(spot, None)),
            Command::Put { spot, name, .. } => ("downloaded", path(spot, Some(name))),
            Command::Upload { spot, .. } => ("uploaded", path(spot, None)),
            Command::CreateFolder { name, .. } => ("folder", name.to_string()),
            Command::MoveThere { name, .. } => ("moved", name.to_string()),
            Command::Trash { id, .. } => ("deleted-remote", named(id)),
            _ => return None,
        })
    }

    fn start(&mut self, Job { token, command }: Job) -> Result<()> {
        if let Some(what) = self.what(&command) { self.doing.insert(token, what); }
        let (server, disk) = (self.server.clone(), self.disk.clone());
        match command {
            // Stored before anything else happens. If that fails, nothing else may happen.
            Command::Save(records) => { self.store.save(&records)?; self.store.compact(self.engine.state())?; }
            Command::Fetch { id, version, content, .. } => {
                self.stages += 1;
                let stage = self.stages;
                let into = disk.stage_path(stage);
                self.spawn(token, move || match server.fetch(&id, version, content, &into) {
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
                Ok(file) => server.upload(&key, &goal, content, file),
                Err(failure) => Outcome::Failed(failure),
            }),
            disk_command => self.disk_jobs.send((token, disk_command))?,
        }
        Ok(())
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
        let mut view = self.server.view();
        let started = Instant::now();
        loop {
            if !self.paused {
                // Never more than this in one go, so that answers are heard.
                for _ in 0..64 { let Some(job) = self.engine.next(self.now()) else { break }; self.start(job)?; }
            }
            let now_view = self.server.view();
            if now_view != view { self.store.set("view", &now_view)?; view = now_view; }
            let report = self.report();
            if report != told { tell(&News::State(report.clone())); told = report.clone(); }
            if let Some(limit) = once {
                // A moment without anything to do: the disk tells a little late.
                let quiet = report.idle && !report.engine.reading_server && !report.engine.reading_disk;
                quiet_since = if quiet { quiet_since.or_else(|| Some(Instant::now())) } else { None };
                if quiet_since.is_some_and(|at| at.elapsed() > Duration::from_secs(2)) || report.engine.asked.is_some() || report.signed_out { return Ok(report); }
                if started.elapsed() > limit { return Ok(report); }
            }
            if full_pass.elapsed() > FULL_PASS { full_pass = Instant::now(); self.engine.handle(Event::NoticesLost, self.now()); let _ = self.disk.forget_old(); }

            let wait = self.engine.wake_at().map_or(1000, |at| at.saturating_sub(self.now())).clamp(10, if once.is_some() { 200 } else { 1000 });
            let mut next = match self.messages.1.recv_timeout(Duration::from_millis(wait)) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(report),
            };
            let mut paths = Vec::new();
            while let Some(message) = next.take() {
                match message {
                    Message::Done(token, outcome) => {
                        if let Some((kind, path)) = self.doing.remove(&token) {
                            if !matches!(outcome, Outcome::Failed(_)) { tell(&News::Done { kind, path }); }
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

