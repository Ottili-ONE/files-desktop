//! What a file or folder of this computer is in Ottili Files, for the marks next to it. One place answers this for
//! the window and for the file manager. It only looks: nothing here changes a file, a setting or the server.
//!
//! The daemon keeps the [`Board`] up to date. While it does not mirror (signed out, not started), nothing is ours
//! and nothing is said about any file.

use crate::ignore::Ignore;
use crate::model::Kind;
use crate::scan::mtime_ns;
use crate::store::Store;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mark {
    /// The same here and in Ottili Files.
    Synced,
    /// On its way.
    Syncing,
    /// It did not work. The window says why.
    Problem,
    /// Never sent anywhere (a temporary or system file, or a name the person listed).
    Excluded,
    /// Not in a folder Ottili Files looks after.
    None,
}

impl Mark {
    /// The word the integrations get.
    pub fn word(self) -> &'static str {
        match self { Mark::Synced => "synced", Mark::Syncing => "syncing", Mark::Problem => "problem", Mark::Excluded => "excluded", Mark::None => "none" }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub mark: Mark,
    /// Where the web app shows it. Only for what the server already has.
    pub url: Option<String>,
}

const NOTHING: Info = Info { mark: Mark::None, url: None };

#[derive(Clone, Debug)]
pub struct BackupPlace {
    /// `backup:<folder id>`, as the state database calls it.
    pub pair: String,
    pub path: PathBuf,
}

/// To ask the running mirror. Windows mirrors with the older engine, which cannot be asked.
#[cfg(unix)]
pub type Mirror = ottili_files_client::run::Handle;
#[cfg(not(unix))]
#[derive(Clone)]
pub struct Mirror;

#[derive(Default)]
struct Shared {
    /// Somebody is signed in and the folders are looked after.
    active: bool,
    web: String,
    root: PathBuf,
    mirror: Option<Mirror>,
    backups: Vec<BackupPlace>,
    state_db: PathBuf,
    ignore: Vec<String>,
    /// The two menu entries of a file manager, in the language of the app.
    words: (String, String),
}

#[derive(Default)]
pub struct Board(Mutex<Shared>);

/// Where the web app of Ottili Files shows an entry.
pub fn web_url(web: &str, id: &str, parent: Option<&str>, folder: bool) -> String {
    let web = web.trim_end_matches('/');
    let space = |id: &str| id.starts_with("spc_");
    if space(id) { return format!("{web}/files?space={id}"); }
    if folder { return format!("{web}/files?folder={id}"); }
    match parent {
        Some(p) if space(p) => format!("{web}/files?space={p}&file={id}"),
        Some(p) => format!("{web}/files?folder={p}&file={id}"),
        None => format!("{web}/files?file={id}"),
    }
}

/// `path` below `root`, if it is there and does not climb out again.
fn below(path: &Path, root: &Path) -> Option<PathBuf> {
    if root.as_os_str().is_empty() { return None; }
    let rest = path.strip_prefix(root).ok()?;
    rest.components().all(|part| matches!(part, Component::Normal(_))).then(|| rest.to_path_buf())
}

impl Board {
    pub fn new() -> Arc<Board> { Arc::new(Board::default()) }
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> { self.0.lock().unwrap_or_else(|p| p.into_inner()) }

    /// The folders that have marks: the mirrored one first, then the ones that are backed up.
    pub fn roots(&self) -> Vec<PathBuf> {
        let shared = self.shared();
        if !shared.active { return vec![]; }
        let mut all = vec![];
        if !shared.root.as_os_str().is_empty() { all.push(shared.root.clone()); }
        all.extend(shared.backups.iter().map(|b| b.path.clone()));
        all
    }

    /// These folders are looked after from now on. `root` is the mirrored one as the file manager knows it, and
    /// `mirror` the one that knows about its files.
    pub fn looking_after(&self, mirror: Option<Mirror>, root: PathBuf, web: String, state_db: PathBuf, backups: Vec<BackupPlace>, ignore: Vec<String>) {
        let words = std::mem::take(&mut self.shared().words);
        *self.shared() = Shared { active: true, web, root, mirror, backups, state_db, ignore, words };
    }

    /// The words of the menu entries: open in the web app, copy the link.
    pub fn say(&self, open: String, copy: String) { self.shared().words = (open, copy); }
    pub fn words(&self) -> (String, String) { self.shared().words.clone() }

    /// Nothing is mirrored any more.
    pub fn clear(&self) { *self.shared() = Shared::default(); }

    pub fn lookup(&self, paths: &[PathBuf]) -> Vec<Info> {
        // Nothing is held while the mirror is asked.
        let (active, web, root, mirror, backups, state_db, ignore) = {
            let s = self.shared();
            (s.active, s.web.clone(), s.root.clone(), s.mirror.clone(), s.backups.clone(), s.state_db.clone(), s.ignore.clone())
        };
        let mut all = vec![NOTHING; paths.len()];
        if !active { return all; }
        if let Some(mirror) = mirror { mirrored(&mirror, &web, &root, paths, &mut all); }

        let mut store = None;
        let ignore = Ignore::new(&ignore);
        for (i, path) in paths.iter().enumerate() {
            if all[i].mark != Mark::None { continue; }
            let Some((place, rest)) = backups.iter().find_map(|b| below(path, &b.path).map(|rest| (b, rest))) else { continue };
            if store.is_none() { store = Store::open(&state_db).ok(); }
            let Some(store) = store.as_ref() else { continue };
            all[i] = backed_up(store, &ignore, &web, &place.pair, path, &rest);
        }
        all
    }
}

/// Fill in what the mirror knows about those paths that are in its folder.
#[cfg(unix)]
fn mirrored(mirror: &Mirror, web: &str, root: &Path, paths: &[PathBuf], all: &mut [Info]) {
    use ottili_files_client::run::PathState;
    let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let inside: Vec<(usize, PathBuf)> = paths.iter().enumerate()
        .filter_map(|(i, p)| below(p, root).or_else(|| below(p, &real)).map(|rest| (i, rest)))
        .collect();
    if inside.is_empty() { return; }
    let Some(found) = mirror.look_up(inside.iter().map(|(_, rest)| rest.clone()).collect(), std::time::Duration::from_secs(2)) else { return };
    for ((i, _), looked) in inside.iter().zip(found) {
        let mark = match looked.state { PathState::Synced => Mark::Synced, PathState::Pending => Mark::Syncing, PathState::Problem => Mark::Problem, PathState::Excluded => Mark::Excluded };
        let url = looked.id.as_ref().map(|id| web_url(web, &id.0, looked.parent.as_ref().map(|p| &*p.0), looked.folder));
        all[*i] = Info { mark, url };
    }
}

#[cfg(not(unix))]
fn mirrored(_: &Mirror, _: &str, _: &Path, _: &[PathBuf], _: &mut [Info]) {}

/// A file of a backed up folder is saved if it still looks as it did when it was last sent.
fn backed_up(store: &Store, ignore: &Ignore, web: &str, pair: &str, path: &Path, rest: &Path) -> Info {
    let Some(rel) = rest.to_str() else { return Info { mark: Mark::Syncing, url: None } };
    if !rel.is_empty() && ignore.is_ignored(rel) { return Info { mark: Mark::Excluded, url: None }; }
    let Ok(meta) = std::fs::symlink_metadata(path) else { return NOTHING };
    if rel.is_empty() {
        let mark = if store.has_entries(pair) { Mark::Synced } else { Mark::Syncing };
        return Info { mark, url: None };
    }
    let Some(base) = store.entry(pair, rel) else { return Info { mark: Mark::Syncing, url: None } };
    let same = match base.kind {
        Kind::Dir => meta.is_dir(),
        Kind::File => meta.is_file() && meta.len() == base.size && mtime_ns(&meta) == base.mtime_ns,
    };
    let url = (!base.remote_id.is_empty()).then(|| web_url(web, &base.remote_id, None, base.kind == Kind::Dir));
    Info { mark: if same { Mark::Synced } else { Mark::Syncing }, url }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Base;

    #[test]
    fn links_open_the_file_where_it_is_in_the_web_app() {
        assert_eq!(web_url("https://f/", "spc_1", None, true), "https://f/files?space=spc_1");
        assert_eq!(web_url("https://f", "fld_1", Some("spc_1"), true), "https://f/files?folder=fld_1");
        assert_eq!(web_url("https://f", "fil_1", Some("spc_1"), false), "https://f/files?space=spc_1&file=fil_1");
        assert_eq!(web_url("https://f", "fil_1", Some("fld_2"), false), "https://f/files?folder=fld_2&file=fil_1");
    }

    #[test]
    fn a_path_cannot_climb_out_of_its_folder() {
        assert_eq!(below(Path::new("/a/b/c"), Path::new("/a/b")), Some(PathBuf::from("c")));
        assert_eq!(below(Path::new("/a/b"), Path::new("/a/b")), Some(PathBuf::new()));
        assert_eq!(below(Path::new("/a/b/../x"), Path::new("/a/b")), None);
        assert_eq!(below(Path::new("/a/bc"), Path::new("/a/b")), None);
        assert_eq!(below(Path::new("/a"), Path::new("")), None);
    }

    #[test]
    fn a_backed_up_file_is_saved_until_it_changes_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plan.txt");
        std::fs::write(&file, "one").unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        let store = Store::memory().unwrap();
        let ignore = Ignore::new(&["*.tmp".into()]);
        let look = |path: &Path, rel: &str| backed_up(&store, &ignore, "https://f", "backup:bk", path, Path::new(rel));

        assert_eq!(look(&file, "plan.txt").mark, Mark::Syncing, "never sent");
        store.put("backup:bk", "plan.txt", &Base { kind: Kind::File, remote_id: "fil_9".into(), remote_version: 1, remote_digest: "sha256:a".into(), local_digest: "sha256:a".into(), size: meta.len(), mtime_ns: mtime_ns(&meta) }).unwrap();
        assert_eq!(look(&file, "plan.txt"), Info { mark: Mark::Synced, url: Some("https://f/files?file=fil_9".into()) });
        std::fs::write(&file, "two, longer").unwrap();
        assert_eq!(look(&file, "plan.txt").mark, Mark::Syncing);
        assert_eq!(look(dir.path(), "").mark, Mark::Synced);
        assert_eq!(look(&dir.path().join("x.tmp"), "x.tmp").mark, Mark::Excluded);
        assert_eq!(look(&dir.path().join("gone.txt"), "gone.txt").mark, Mark::None);
    }

    #[test]
    fn while_nobody_is_signed_in_nothing_is_said_about_any_file() {
        let board = Board::new();
        assert_eq!(board.lookup(&[PathBuf::from("/etc/hostname")]), vec![NOTHING]);
        assert!(board.roots().is_empty());
    }
}
