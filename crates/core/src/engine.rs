//! One sync run of one folder pair: look at both sides, ask the planner what to do, do it, write down what happened.
//! This module is generic over `Backend` so the whole run can be tested without a network.
use crate::api::{self, Api, Listing, Overview, RemoteFile, RemoteFolder};
use crate::error::{Error, Result};
use crate::ignore::{conflict_name, name_ok_on, Ignore, Os};
use crate::model::*;
use crate::plan::{plan, Inputs};
use crate::remote;
use crate::scan::{self, local_path, mtime_ns};
use crate::store::Store;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// What the engine needs from the server. `Api` is the real one; tests bring their own.
pub trait Backend {
    fn overview(&self, space_id: &str) -> Result<Overview>;
    fn mkdir(&self, space_id: &str, parent: Option<&str>, name: &str) -> Result<RemoteFolder>;
    fn delete_folder(&self, id: &str) -> Result<()>;
    fn delete_file(&self, id: &str) -> Result<()>;
    fn rename_file(&self, id: &str, name: &str) -> Result<()>;
    fn move_file(&self, id: &str, folder: Option<&str>) -> Result<()>;
    #[allow(clippy::too_many_arguments)]
    fn upload(&self, local: &Path, name: &str, media_type: &str, space_id: &str, folder: Option<&str>, existing: Option<(&str, i64)>, on_bytes: &mut dyn FnMut(u64)) -> Result<RemoteFile>;
    fn download(&self, id: &str, dest: &Path, expected_digest: &str, on_bytes: &mut dyn FnMut(u64)) -> Result<String>;
}

impl Backend for Api {
    fn overview(&self, space_id: &str) -> Result<Overview> { Api::overview(self, Some(space_id)) }
    fn mkdir(&self, space_id: &str, parent: Option<&str>, name: &str) -> Result<RemoteFolder> { Api::mkdir(self, space_id, parent, name) }
    fn delete_folder(&self, id: &str) -> Result<()> { Api::delete_folder(self, id) }
    fn delete_file(&self, id: &str) -> Result<()> { Api::delete_file(self, id) }
    fn rename_file(&self, id: &str, name: &str) -> Result<()> { Api::rename_file(self, id, name) }
    fn move_file(&self, id: &str, folder: Option<&str>) -> Result<()> { Api::move_file(self, id, folder) }
    fn upload(&self, local: &Path, name: &str, media_type: &str, space_id: &str, folder: Option<&str>, existing: Option<(&str, i64)>, on_bytes: &mut dyn FnMut(u64)) -> Result<RemoteFile> {
        Api::upload(self, local, name, media_type, space_id, folder, existing, on_bytes)
    }
    fn download(&self, id: &str, dest: &Path, expected_digest: &str, on_bytes: &mut dyn FnMut(u64)) -> Result<String> { Api::download(self, id, dest, expected_digest, on_bytes) }
}

/// A local folder joined to a place on the server.
#[derive(Clone, Debug)]
pub struct Pair {
    pub id: String,
    pub label: String,
    pub root: PathBuf,
    pub space_id: String,
    /// Where in the space the folder lives ("" = the space itself), '/'-separated.
    pub remote_prefix: String,
    pub mode: Mode,
    /// Top-level folders (relative to the pair) that are left out of the picture on both sides: the backups live in the
    /// private space, and must not come back down as a second copy next to the originals.
    pub hidden: Vec<String>,
}

/// Lets the app stop a run and pause the engine from another thread.
#[derive(Default)]
pub struct Control { stop: AtomicBool }
impl Control {
    pub fn new() -> Control { Control::default() }
    pub fn stop(&self) { self.stop.store(true, Ordering::SeqCst) }
    pub fn reset(&self) { self.stop.store(false, Ordering::SeqCst) }
    pub fn stopped(&self) -> bool { self.stop.load(Ordering::SeqCst) }
}

#[derive(Clone, Debug)]
pub enum Event {
    Started { pair: String },
    /// `done` of `total` actions finished; `current` is what is happening now.
    Progress { pair: String, done: usize, total: usize, current: String },
    Item { kind: String, path: String, ok: bool, detail: String },
    Finished { pair: String, report: Report },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub uploaded: usize, pub downloaded: usize, pub deleted: usize, pub moved: usize, pub conflicts: usize, pub skipped: usize, pub failed: usize,
    pub bytes_up: u64, pub bytes_down: u64,
    /// Deletions the engine did not carry out because they looked like a mistake (a drive that went missing, a bulk removal).
    pub held_deletions: usize,
    pub first_error: Option<String>,
}
impl Report {
    pub fn changed(&self) -> usize { self.uploaded + self.downloaded + self.deleted + self.moved + self.conflicts }
}

pub struct Ctx<'a> {
    pub backend: &'a dyn Backend,
    pub store: &'a Store,
    pub ignore: &'a Ignore,
    pub os: Os,
    pub device: &'a str,
    /// Where deleted files go when the system trash is not available.
    pub rescue_dir: &'a Path,
    pub max_file_bytes: u64,
    /// A file changed more recently than this is left for the next run.
    pub settle: Duration,
    pub control: &'a Control,
    pub up_kbps: u32,
    pub down_kbps: u32,
    /// Bulk deletions at or above this count AND half of everything known are held back.
    pub mass_delete_min: usize,
}

struct Throttle { kbps: u32, started: Instant, bytes: u64 }
impl Throttle {
    fn new(kbps: u32) -> Throttle { Throttle { kbps, started: Instant::now(), bytes: 0 } }
    fn take(&mut self, n: u64) {
        if self.kbps == 0 { return; }
        self.bytes += n;
        let due = Duration::from_secs_f64(self.bytes as f64 / (self.kbps as f64 * 1024.0));
        if let Some(wait) = due.checked_sub(self.started.elapsed()) { std::thread::sleep(wait.min(Duration::from_secs(2))); }
    }
}

fn stamp() -> String { chrono::Local::now().format("%Y-%m-%d %H-%M").to_string() }

pub fn run_pair(ctx: &Ctx, pair: &Pair, emit: &mut dyn FnMut(Event)) -> Result<Report> {
    emit(Event::Started { pair: pair.id.clone() });
    let mut base = ctx.store.base(&pair.id)?;
    // A folder that was there and now is not (unplugged drive, moved away) must never be read as "everything was deleted".
    if !pair.root.is_dir() {
        if base.is_empty() && matches!(pair.mode, Mode::TwoWay) { std::fs::create_dir_all(&pair.root)?; }
        else { return Err(Error::other(format!("the folder {} is not there", pair.root.display()))); }
    }
    let overview = ctx.backend.overview(&pair.space_id)?;
    let tree = remote::build(&overview.listing, &pair.remote_prefix, ctx.os);
    let scanned = scan::scan(&pair.root, ctx.ignore, ctx.os, &base, ctx.settle, &|| ctx.control.stopped())?;
    let mut remote_map = tree.entries.clone();
    let local_map = scanned.entries.clone();
    for h in &pair.hidden {
        let below = format!("{h}/");
        remote_map.retain(|k, _| k != h && !k.starts_with(&below));
        base.retain(|k, _| k != h && !k.starts_with(&below));
    }
    let local_map: HashMap<String, Local> = local_map.into_iter().filter(|(k, _)| !pair.hidden.iter().any(|h| k == h || k.starts_with(&format!("{h}/")))).collect();
    // Anything unsettled or unreadable is left out of the picture on every side, so it can neither be uploaded nor "deleted".
    for u in &scanned.unstable {
        let below = format!("{u}/");
        base.retain(|k, _| k != u && !k.starts_with(&below));
        remote_map.retain(|k, _| k != u && !k.starts_with(&below));
    }
    let local_map: HashMap<String, Local> = local_map.into_iter().filter(|(k, _)| !scanned.unstable.iter().any(|u| k == u || k.starts_with(&format!("{u}/")))).collect();

    let mut report = Report::default();
    for (p, why) in &scanned.skipped { report.skipped += 1; emit(Event::Item { kind: "skipped".into(), path: p.clone(), ok: true, detail: why.code().into() }); }

    let mut actions = plan(&Inputs { mode: pair.mode, os: ctx.os, base: &base, local: &local_map, remote: &remote_map, max_file_bytes: ctx.max_file_bytes });

    // mass-deletion guard
    let deletes = actions.iter().filter(|a| matches!(a, Action::DeleteRemote { .. } | Action::DeleteLocal { .. })).count();
    if deletes >= ctx.mass_delete_min && deletes * 2 >= base.len().max(1) {
        actions.retain(|a| !matches!(a, Action::DeleteRemote { .. } | Action::DeleteLocal { .. }));
        report.held_deletions = deletes;
        emit(Event::Item { kind: "held".into(), path: pair.label.clone(), ok: false, detail: format!("{deletes} deletions held back") });
    }

    // A backup lies anywhere on this computer: the activity list names its files with the whole way, so that they
    // can be shown where they are.
    let shown = |rel: &str| match pair.mode { Mode::UploadOnly { .. } => local_path(&pair.root, rel).to_string_lossy().into_owned(), Mode::TwoWay => rel.to_string() };
    let total = actions.iter().filter(|a| a.is_visible()).count();
    let mut ex = Exec { ctx, pair, tree: &tree, local: &local_map, remote: &remote_map, folder_ids: tree.folder_ids.clone(), up: Throttle::new(ctx.up_kbps), down: Throttle::new(ctx.down_kbps) };
    let mut done = 0usize;
    for a in &actions {
        if ctx.control.stopped() { break; }
        if a.is_visible() { emit(Event::Progress { pair: pair.id.clone(), done, total, current: a.path().to_string() }); }
        match ex.apply(a, &mut report) {
            Ok(Some((kind, detail))) => { ctx.store.log(&kind, &shown(a.path()), &detail, true).ok(); emit(Event::Item { kind, path: shown(a.path()), ok: true, detail }); }
            Ok(None) => {}
            Err(e) if e.is_fatal_for_run() => { return Err(e); }
            Err(e) => {
                report.failed += 1;
                if report.first_error.is_none() { report.first_error = Some(e.to_string()); }
                ctx.store.log("error", &shown(a.path()), &e.to_string(), false).ok();
                emit(Event::Item { kind: "error".into(), path: shown(a.path()), ok: false, detail: e.code() });
            }
        }
        if a.is_visible() { done += 1; }
    }
    emit(Event::Finished { pair: pair.id.clone(), report: report.clone() });
    Ok(report)
}

struct Exec<'a> {
    ctx: &'a Ctx<'a>, pair: &'a Pair, tree: &'a remote::RemoteTree,
    local: &'a HashMap<String, Local>, remote: &'a HashMap<String, Remote>,
    folder_ids: HashMap<String, String>, up: Throttle, down: Throttle,
}

type Done = Option<(String, String)>;

impl<'a> Exec<'a> {
    fn full(&self, rel: &str) -> String { join(&self.pair.remote_prefix, rel) }
    fn lp(&self, rel: &str) -> PathBuf { local_path(&self.pair.root, rel) }
    fn pid(&self) -> &str { &self.pair.id }

    /// The id of the folder at this FULL path, creating it (and its parents) when needed. `None` = the top of the space.
    fn ensure_full(&mut self, full: &str) -> Result<Option<String>> {
        if full.is_empty() { return Ok(None); }
        if let Some(id) = self.folder_ids.get(full) { return Ok(Some(id.clone())); }
        let parent = self.ensure_full(parent(full))?;
        let made = self.ctx.backend.mkdir(&self.pair.space_id, parent.as_deref(), file_name(full))?;
        self.folder_ids.insert(full.to_string(), made.id.clone());
        Ok(Some(made.id))
    }

    #[allow(clippy::too_many_arguments)] // the whole remembered state of one file, as the store keeps it
    fn remember_file(&self, rel: &str, remote_id: &str, version: i64, remote_digest: &str, local_digest: &str, size: u64, mtime: i64) -> Result<()> {
        self.ctx.store.put(self.pid(), rel, &Base { kind: Kind::File, remote_id: remote_id.into(), remote_version: version, remote_digest: remote_digest.into(), local_digest: local_digest.into(), size, mtime_ns: mtime })
    }
    fn remember_dir(&self, rel: &str, id: &str) -> Result<()> {
        self.ctx.store.put(self.pid(), rel, &Base { kind: Kind::Dir, remote_id: id.into(), remote_version: 0, remote_digest: String::new(), local_digest: String::new(), size: 0, mtime_ns: 0 })
    }

    fn apply(&mut self, a: &Action, rep: &mut Report) -> Result<Done> {
        match a {
            Action::MkdirLocal { path } => {
                std::fs::create_dir_all(self.lp(path))?;
                let id = self.remote.get(path).map(|r| r.id.clone()).unwrap_or_default();
                self.remember_dir(path, &id)?;
                Ok(Some(("folder".into(), String::new())))
            }
            Action::MkdirRemote { path } => {
                let id = self.ensure_full(&self.full(path))?.unwrap_or_default();
                self.remember_dir(path, &id)?;
                Ok(Some(("folder".into(), String::new())))
            }
            Action::Adopt { path } => {
                match (self.local.get(path), self.remote.get(path)) {
                    (Some(l), Some(r)) if l.kind == Kind::File => self.remember_file(path, &r.id, r.version, &r.digest, &l.digest, l.size, l.mtime_ns)?,
                    (Some(_), Some(r)) => self.remember_dir(path, &r.id)?,
                    _ => {}
                }
                Ok(None)
            }
            Action::Forget { path } => { self.ctx.store.remove(self.pid(), path)?; Ok(None) }
            Action::Skip { path, reason } => {
                rep.skipped += 1;
                // Said once, not in every round.
                let key = format!("skipped:{}:{path}", self.pid());
                if self.ctx.store.kv_get(&key).as_deref() != Some(reason.code()) {
                    let shown = match self.pair.mode { Mode::UploadOnly { .. } => self.lp(path).to_string_lossy().into_owned(), Mode::TwoWay => path.clone() };
                    self.ctx.store.log("skipped", &shown, reason.code(), true).ok();
                    self.ctx.store.kv_set(&key, reason.code()).ok();
                }
                Ok(None)
            }
            Action::Upload { path, existing } => self.upload(path, existing.as_ref(), rep),
            Action::Download { path, remote } => self.download(path, remote, rep).map(Some),
            Action::Conflict { path, remote } => {
                let from = self.lp(path);
                let name = conflict_name(file_name(path), self.ctx.device, &stamp());
                let mut to = from.with_file_name(&name);
                let mut n = 2;
                while to.exists() { to = from.with_file_name(format!("{} {}", name, n)); n += 1; }
                std::fs::rename(&from, &to)?;
                self.ctx.store.remove(self.pid(), path)?;
                let res = self.download(path, remote, rep);
                if res.is_err() { let _ = std::fs::rename(&to, &from); return res.map(Some); }
                rep.conflicts += 1; rep.downloaded -= 1;
                Ok(Some(("conflict".into(), to.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default())))
            }
            Action::MoveRemote { from, to, id } => {
                let dest_full = self.full(to);
                let new_parent = self.ensure_full(parent(&dest_full))?;
                if file_name(from) != file_name(to) { self.ctx.backend.rename_file(id, file_name(to))?; }
                if parent(from) != parent(to) { self.ctx.backend.move_file(id, new_parent.as_deref())?; }
                let old = self.ctx.store.base(self.pid())?.remove(from);
                self.ctx.store.remove(self.pid(), from)?;
                if let (Some(old), Some(l)) = (old, self.local.get(to)) { self.remember_file(to, id, old.remote_version, &old.remote_digest, &l.digest, l.size, l.mtime_ns)?; }
                rep.moved += 1;
                Ok(Some(("moved".into(), from.clone())))
            }
            Action::DeleteRemote { path, id, kind } => {
                match kind { Kind::File => self.ctx.backend.delete_file(id)?, Kind::Dir => self.ctx.backend.delete_folder(id)? }
                self.ctx.store.remove(self.pid(), path)?;
                rep.deleted += 1;
                Ok(Some(("deleted-remote".into(), String::new())))
            }
            Action::DeleteLocal { path, kind } => {
                let p = self.lp(path);
                if p.exists() {
                    if *kind == Kind::Dir && std::fs::read_dir(&p).map(|mut d| d.next().is_some()).unwrap_or(false) {
                        // something appeared in there after the scan: keep it, the next run will see it
                        return Ok(None);
                    }
                    self.to_trash(&p, path)?;
                }
                self.ctx.store.remove(self.pid(), path)?;
                rep.deleted += 1;
                Ok(Some(("deleted-local".into(), String::new())))
            }
        }
    }

    fn to_trash(&self, p: &Path, rel: &str) -> Result<()> {
        if std::env::var_os("OTTILI_FILES_NO_TRASH").is_none() && trash::delete(p).is_ok() { return Ok(()); }
        // No system trash (headless box, odd mount): keep the file where the person can still find it.
        let dest = self.ctx.rescue_dir.join(stamp().replace(' ', "_")).join(rel.replace('/', "__"));
        if let Some(d) = dest.parent() { std::fs::create_dir_all(d)?; }
        std::fs::rename(p, &dest).or_else(|_| { std::fs::copy(p, &dest)?; std::fs::remove_file(p) })?;
        Ok(())
    }

    fn upload(&mut self, path: &str, existing: Option<&(String, i64)>, rep: &mut Report) -> Result<Done> {
        let l = self.local.get(path).ok_or_else(|| Error::other("the file is gone"))?.clone();
        let src = self.lp(path);
        // the file may have changed since the scan: then this round is skipped and the next one sees the new state
        let meta = std::fs::metadata(&src)?;
        if meta.len() != l.size || mtime_ns(&meta) != l.mtime_ns { return Ok(None); }
        let parent_id = self.ensure_full(&self.full(parent(path)))?;
        let name = file_name(path);
        let mut sent = 0u64;
        let up = &mut self.up;
        let res = self.ctx.backend.upload(&src, name, api::media_type_for(name), &self.pair.space_id, parent_id.as_deref(), existing.map(|(i, v)| (i.as_str(), *v)), &mut |n| { sent += n; up.take(n); });
        match res {
            Ok(f) => {
                self.remember_file(path, &f.id, f.version, &f.digest, &l.digest, l.size, l.mtime_ns)?;
                rep.uploaded += 1; rep.bytes_up += l.size;
                Ok(Some(("uploaded".into(), String::new())))
            }
            // The server moved on while we were looking: do nothing now, the next run plans it again with fresh data.
            Err(Error::VersionConflict) => { rep.skipped += 1; self.ctx.store.log("retry", path, "changed on the server meanwhile", true).ok(); Ok(None) }
            Err(Error::Api { status: 422, ref code, .. }) if code == "empty_file" => { rep.skipped += 1; Ok(None) }
            Err(e) => Err(e),
        }
    }

    fn download(&mut self, path: &str, r: &Remote, rep: &mut Report) -> Result<(String, String)> {
        let dest = self.lp(path);
        if !name_ok_on(self.ctx.os, file_name(path)) { return Err(Error::other("this name cannot exist on this computer")); }
        // never write over something that changed here since the scan
        if let (Some(l), Ok(meta)) = (self.local.get(path), std::fs::metadata(&dest)) {
            if meta.len() != l.size || mtime_ns(&meta) != l.mtime_ns { return Err(Error::other("the local file changed meanwhile")); }
        }
        if let Some(dir) = dest.parent() { std::fs::create_dir_all(dir)?; }
        let tmp = dest.with_file_name(format!(".{}.ottili-partial", file_name(path)));
        let down = &mut self.down;
        let digest = self.ctx.backend.download(&r.id, &tmp, &r.digest, &mut |n| down.take(n)).inspect_err(|_| { let _ = std::fs::remove_file(&tmp); })?;
        std::fs::rename(&tmp, &dest).map_err(|e| { let _ = std::fs::remove_file(&tmp); Error::Io(e) })?;
        let meta = std::fs::metadata(&dest)?;
        self.remember_file(path, &r.id, r.version, &r.digest, &digest, meta.len(), mtime_ns(&meta))?;
        rep.downloaded += 1; rep.bytes_down += meta.len();
        let _ = self.tree;
        Ok(("downloaded".into(), String::new()))
    }
}

pub fn listing_of(overview: &Overview) -> &Listing { &overview.listing }
