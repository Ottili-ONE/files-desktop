//! The disk, as the engine sees it. Every command says what it expects to find, and does nothing if something else
//! is there. Nothing is deleted at once: what leaves the tree is kept in `.ottili-files/removed` for a day.

use ottili_files_sync::{Command, Content, Failure, Found, Kind, LocalId, Outcome, Print, Spot};
use ottili_files_sync::name::Name;
use sha2::{Digest as _, Sha256};
use std::ffi::CString;
use std::fs::{self, File, Metadata};
use std::io::{self, Read as _};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The folder of the client inside the mirrored folder. The engine never sees it.
pub const HOME: &str = ".ottili-files";
const KEEP_REMOVED: Duration = Duration::from_secs(24 * 3600);
/// Folders that only hold these are empty for the engine, and may be removed.
const LITTER: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

pub struct Disk {
    root: PathBuf,
    home: PathBuf,
    device: u64,
    /// Tells this folder apart from another one that shows up at the same place, such as an empty mount point.
    marker: String,
    kept: AtomicU64,
}

#[derive(Debug)]
pub enum OpenError {
    Io(io::Error),
    /// The folder is not the one that was mirrored before. Nothing may be concluded from what is missing in it.
    NotTheSameFolder,
}
impl From<io::Error> for OpenError { fn from(e: io::Error) -> Self { OpenError::Io(e) } }
impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { OpenError::Io(e) => e.fmt(f), OpenError::NotTheSameFolder => f.write_str("this is not the folder that was mirrored before") }
    }
}

fn nanos(at: io::Result<SystemTime>) -> u64 { at.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64) }

/// Which file this is, whatever its name. A file with several names (hard links) is a different file under each of
/// them: two names with one identity would look like a file that moves to and fro.
fn identify(dir: u64, name: &str, meta: &Metadata) -> LocalId {
    let born = nanos(meta.created());
    if meta.is_file() && meta.nlink() > 1 {
        let mut hash = Sha256::new();
        hash.update(dir.to_le_bytes());
        hash.update(name.as_bytes());
        return LocalId(meta.ino(), born ^ u64::from_le_bytes(hash.finalize()[..8].try_into().expect("eight bytes")));
    }
    LocalId(meta.ino(), born)
}

pub(crate) fn print_of(meta: &Metadata) -> Print {
    if meta.is_dir() { return Print::default(); }
    let at = |secs: i64, nanos: i64| i128::from(secs) * 1_000_000_000 + i128::from(nanos);
    Print { size: meta.len(), modified: at(meta.mtime(), meta.mtime_nsec()), changed: at(meta.ctime(), meta.ctime_nsec()) }
}

/// Renaming keeps the content and the time of modification, only the time of change moves.
fn same_content(a: &Metadata, b: &Metadata) -> bool { a.ino() == b.ino() && a.len() == b.len() && a.mtime() == b.mtime() && a.mtime_nsec() == b.mtime_nsec() }

fn c_path(path: &Path) -> io::Result<CString> { CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput)) }

#[cfg(target_os = "linux")]
fn rename_with(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are valid strings that live until the call returns.
    let result = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), flags) };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
#[cfg(target_os = "linux")]
const NEW: libc::c_uint = 1; // RENAME_NOREPLACE
#[cfg(target_os = "linux")]
const EXCHANGE: libc::c_uint = 2; // RENAME_EXCHANGE

#[cfg(target_os = "macos")]
fn rename_with(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are valid strings that live until the call returns.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
#[cfg(target_os = "macos")]
const NEW: libc::c_uint = libc::RENAME_EXCL;
#[cfg(target_os = "macos")]
const EXCHANGE: libc::c_uint = libc::RENAME_SWAP;

fn unsupported(e: &io::Error) -> bool { matches!(e.raw_os_error(), Some(code) if code == libc::EINVAL || code == libc::ENOSYS || code == libc::ENOTSUP) }

/// Move to a name nobody has.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match rename_with(from, to, NEW) {
        // Some file systems cannot say "only if free" in one step.
        Err(e) if unsupported(&e) => if fs::symlink_metadata(to).is_ok() { Err(io::ErrorKind::AlreadyExists.into()) } else { fs::rename(from, to) },
        other => other,
    }
}

pub fn failure(e: &io::Error) -> Failure {
    match (e.kind(), e.raw_os_error()) {
        (io::ErrorKind::NotFound, _) => Failure::Gone,
        (io::ErrorKind::AlreadyExists, _) => Failure::Taken,
        (_, Some(code)) if code == libc::ENOTEMPTY => Failure::NotEmpty,
        (_, Some(code)) if code == libc::ENOSPC || code == libc::EDQUOT => Failure::Full,
        (_, Some(code)) if code == libc::ENOTDIR || code == libc::ELOOP => Failure::Gone,
        _ => Failure::Busy,
    }
}

impl Disk {
    /// `marker` is what [`Disk::marker`] said the last time, or `None` if this folder is new to the client.
    pub fn open(root: &Path, marker: Option<&str>) -> Result<Disk, OpenError> {
        let home = root.join(HOME);
        let file = home.join("folder");
        let marker = match marker {
            Some(expected) => {
                if fs::read_to_string(&file).ok().as_deref() != Some(expected) { return Err(OpenError::NotTheSameFolder); }
                expected.to_string()
            }
            None => {
                fs::create_dir_all(&home)?;
                let new = hex::encode(rand::random::<[u8; 16]>());
                fs::write(&file, &new)?;
                new
            }
        };
        for one in ["stage", "aside", "removed"] { fs::create_dir_all(home.join(one))?; }
        // What was fetched before the client stopped belongs to nothing any more. What had only partly arrived can
        // be completed, for a day.
        for entry in fs::read_dir(home.join("stage"))? {
            let entry = entry?;
            let fresh = entry.file_name().to_string_lossy().starts_with("part-") && entry.metadata()?.modified()?.elapsed().is_ok_and(|age| age < KEEP_REMOVED);
            if !fresh { fs::remove_file(entry.path())?; }
        }
        let disk = Disk { device: fs::metadata(root)?.dev(), root: root.to_path_buf(), home, marker, kept: AtomicU64::new(0) };
        disk.forget_old()?;
        Ok(disk)
    }

    pub fn marker(&self) -> &str { &self.marker }
    pub fn root(&self) -> &Path { &self.root }
    pub fn stage_path(&self, stage: u64) -> PathBuf { self.home.join("stage").join(stage.to_string()) }
    pub fn root_id(&self) -> io::Result<LocalId> { let meta = fs::metadata(&self.root)?; Ok(LocalId(meta.ino(), nanos(meta.created()))) }

    /// Drop what was removed more than a day ago.
    pub fn forget_old(&self) -> io::Result<()> {
        let now = SystemTime::now();
        for entry in fs::read_dir(self.home.join("removed"))? {
            let entry = entry?;
            let at = entry.file_name().to_string_lossy().split('-').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            if now.duration_since(UNIX_EPOCH + Duration::from_secs(at)).is_ok_and(|age| age > KEEP_REMOVED) { fs::remove_file(entry.path())?; }
        }
        Ok(())
    }

    fn keep_place(&self) -> PathBuf {
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.home.join("removed").join(format!("{at}-{}-{}", self.kept.fetch_add(1, Ordering::Relaxed), rand::random::<u32>()))
    }

    fn aside_name(id: LocalId) -> String { format!("{}-{}", id.0, id.1) }
    fn aside_id(name: &str) -> Option<LocalId> { let (a, b) = name.split_once('-')?; Some(LocalId(a.parse().ok()?, b.parse().ok()?)) }

    /// A name that stays inside its folder. Names come from the server: they must not lead anywhere else.
    fn plain(name: &str) -> bool { !name.is_empty() && name != "." && name != ".." && name != HOME && !name.contains('/') && !name.contains('\0') }

    /// The path of a spot. Every step on the way has to be a real folder, not a link to one.
    pub fn resolve(&self, spot: &Spot) -> Option<PathBuf> {
        let mut at = match spot.aside { Some(id) => self.home.join("aside").join(Self::aside_name(id)), None => self.root.clone() };
        for name in &spot.path {
            if !Self::plain(name) || !fs::symlink_metadata(&at).ok()?.is_dir() { return None; }
            at.push(&**name);
        }
        Some(at)
    }

    /// What is at this path, and only if it is the one that is expected.
    fn there(&self, path: &Path, spot: &Spot, id: LocalId) -> Option<Metadata> {
        let meta = fs::symlink_metadata(path).ok()?;
        if meta.dev() != self.device || !(meta.is_file() || meta.is_dir()) { return None; }
        let found = if spot.path.is_empty() {
            match spot.aside { Some(aside) => aside, None => LocalId(meta.ino(), nanos(meta.created())) }
        } else {
            let dir = fs::symlink_metadata(path.parent()?).ok()?.ino();
            identify(dir, path.file_name()?.to_str()?, &meta)
        };
        (found == id).then_some(meta)
    }

    pub fn expect(&self, spot: &Spot, id: LocalId) -> Option<(PathBuf, Metadata)> {
        let path = self.resolve(spot)?;
        let meta = self.there(&path, spot, id)?;
        Some((path, meta))
    }

    /// Do one command about the disk. `None` if the command is about something else.
    pub fn run(&self, command: &Command) -> Option<Outcome> {
        let done = |result: Result<Outcome, Failure>| result.unwrap_or_else(Outcome::Failed);
        Some(match command {
            Command::List { dir, spot } => done(self.list(*dir, spot)),
            Command::ListAside => done(self.list_aside()),
            Command::Read { id, spot, print } => done(self.read(*id, spot, *print)),
            Command::MakeFolder { dir, spot, name } => done(self.make_folder(*dir, spot, name)),
            Command::Move { id, from, dir, to, name } => done(self.move_to(*id, from, *dir, to, name)),
            Command::PutAside { id, from } => done(self.put_aside(*id, from)),
            Command::Remove { id, kind, spot, print } => done(self.remove(*id, *kind, spot, *print)),
            Command::Put { stage, dir, spot, name, over } => done(self.put(*stage, *dir, spot, name, *over)),
            Command::Discard { stage } => { let _ = fs::remove_file(self.stage_path(*stage)); Outcome::Done }
            _ => return None,
        })
    }

    fn found(&self, path: &Path, dir_ino: u64, name: &str) -> Option<Found> {
        let meta = fs::symlink_metadata(path).ok()?;
        // Links and special files stay where they are, and so does what is on another disk.
        if meta.dev() != self.device || !(meta.is_file() || meta.is_dir()) { return None; }
        let kind = if meta.is_dir() { Kind::Folder } else { Kind::File };
        Some(Found { name: name.into(), id: identify(dir_ino, name, &meta), kind, print: print_of(&meta) })
    }

    fn list(&self, dir: LocalId, spot: &Spot) -> Result<Outcome, Failure> {
        let (path, meta) = self.expect(spot, dir).filter(|(_, meta)| meta.is_dir()).ok_or(Failure::Gone)?;
        let at_root = spot.aside.is_none() && spot.path.is_empty();
        if at_root && fs::read_to_string(self.home.join("folder")).ok().as_deref() != Some(&self.marker) { return Err(Failure::Gone); }
        let mut all = Vec::new();
        for entry in fs::read_dir(&path).map_err(|e| failure(&e))? {
            let entry = entry.map_err(|e| failure(&e))?;
            // A name that is not text cannot exist on the server. It is left alone.
            let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
            if at_root && name == HOME { continue; }
            all.extend(self.found(&entry.path(), meta.ino(), &name));
        }
        Ok(Outcome::Listed(all))
    }

    fn list_aside(&self) -> Result<Outcome, Failure> {
        let mut all = Vec::new();
        for entry in fs::read_dir(self.home.join("aside")).map_err(|e| failure(&e))? {
            let entry = entry.map_err(|e| failure(&e))?;
            let Some(id) = entry.file_name().to_str().and_then(Self::aside_id) else { continue };
            let meta = fs::symlink_metadata(entry.path()).map_err(|e| failure(&e))?;
            let kind = if meta.is_dir() { Kind::Folder } else { Kind::File };
            all.push(Found { name: entry.file_name().to_string_lossy().into(), id, kind, print: print_of(&meta) });
        }
        Ok(Outcome::Listed(all))
    }

    /// Open a file that looks like `print`, not following a link.
    pub fn open_unchanged(&self, id: LocalId, spot: &Spot, print: Print) -> Result<File, Failure> {
        let (path, _) = self.expect(spot, id).ok_or(Failure::Gone)?;
        let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path).map_err(|e| failure(&e))?;
        if print_of(&file.metadata().map_err(|e| failure(&e))?) != print { return Err(Failure::Changed); }
        Ok(file)
    }

    fn read(&self, id: LocalId, spot: &Spot, print: Print) -> Result<Outcome, Failure> {
        let mut file = self.open_unchanged(id, spot, print)?;
        let mut hash = Sha256::new();
        let mut part = vec![0; 256 * 1024];
        let mut size = 0;
        loop {
            let n = file.read(&mut part).map_err(|e| failure(&e))?;
            if n == 0 { break; }
            hash.update(&part[..n]);
            size += n as u64;
        }
        if size != print.size || print_of(&file.metadata().map_err(|e| failure(&e))?) != print { return Err(Failure::Changed); }
        // Clocks of disks are coarse: a change in the same moment as the last one would not show.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
        let grain: i128 = if print.changed % 1_000_000_000 == 0 { 3_000_000_000 } else { 50_000_000 };
        Ok(Outcome::Content { print, content: Content { digest: hash.finalize().into(), size }, settled: now - print.changed >= grain })
    }

    fn placed(&self, spot: &Spot, name: &Name) -> Result<Outcome, Failure> {
        let dir = self.resolve(spot).ok_or(Failure::Gone)?;
        let dir_ino = fs::symlink_metadata(&dir).map_err(|e| failure(&e))?.ino();
        let found = self.found(&dir.join(&**name), dir_ino, name).ok_or(Failure::Gone)?;
        Ok(Outcome::Placed { id: found.id, print: found.print })
    }

    fn folder(&self, dir: LocalId, spot: &Spot) -> Result<PathBuf, Failure> {
        self.expect(spot, dir).filter(|(_, meta)| meta.is_dir()).map(|(path, _)| path).ok_or(Failure::Gone)
    }

    fn make_folder(&self, dir: LocalId, spot: &Spot, name: &Name) -> Result<Outcome, Failure> {
        let parent = self.folder(dir, spot)?;
        if !Self::plain(name) { return Err(Failure::Gone); }
        fs::create_dir(parent.join(&**name)).map_err(|e| failure(&e))?;
        self.placed(spot, name)
    }

    fn move_to(&self, id: LocalId, from: &Spot, dir: LocalId, to: &Spot, name: &Name) -> Result<Outcome, Failure> {
        let (source, meta) = self.expect(from, id).ok_or(Failure::Gone)?;
        let parent = self.folder(dir, to)?;
        if !Self::plain(name) || (meta.is_dir() && parent.starts_with(&source)) { return Err(Failure::Gone); }
        let target = parent.join(&**name);
        if target == source { return Ok(Outcome::Done); }
        match rename_new(&source, &target) {
            // On a disk that does not tell `a` from `A`, the name is taken by the file itself.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&target).is_ok_and(|other| other.ino() == meta.ino()) =>
                fs::rename(&source, &target).map_err(|e| failure(&e))?,
            other => other.map_err(|e| failure(&e))?,
        }
        Ok(Outcome::Done)
    }

    fn put_aside(&self, id: LocalId, from: &Spot) -> Result<Outcome, Failure> {
        let (source, _) = self.expect(from, id).ok_or(Failure::Gone)?;
        rename_new(&source, &self.home.join("aside").join(Self::aside_name(id))).map_err(|e| failure(&e))?;
        Ok(Outcome::Done)
    }

    fn remove(&self, id: LocalId, kind: Kind, spot: &Spot, print: Print) -> Result<Outcome, Failure> {
        let (path, meta) = self.expect(spot, id).filter(|(_, meta)| meta.is_dir() == (kind == Kind::Folder)).ok_or(Failure::Gone)?;
        if kind == Kind::Folder {
            let entries: Vec<_> = fs::read_dir(&path).map_err(|e| failure(&e))?.collect::<io::Result<_>>().map_err(|e| failure(&e))?;
            if entries.iter().all(|e| e.file_name().to_str().is_some_and(|n| LITTER.contains(&n) || n.starts_with("._"))) {
                for entry in entries { fs::remove_file(entry.path()).map_err(|e| failure(&e))?; }
            }
            fs::remove_dir(&path).map_err(|e| failure(&e))?;
        } else {
            if print_of(&meta) != print { return Err(Failure::Changed); }
            let keep = self.keep_place();
            fs::rename(&path, &keep).map_err(|e| failure(&e))?;
            // Someone may have written to it between the look and the move.
            if !fs::symlink_metadata(&keep).is_ok_and(|now| same_content(&now, &meta)) {
                rename_new(&keep, &path).map_err(|e| failure(&e))?;
                return Err(Failure::Changed);
            }
        }
        Ok(Outcome::Done)
    }

    fn put(&self, stage: u64, dir: LocalId, spot: &Spot, name: &Name, over: Option<(LocalId, Print)>) -> Result<Outcome, Failure> {
        let parent = self.folder(dir, spot)?;
        if !Self::plain(name) { return Err(Failure::Gone); }
        let staged = self.stage_path(stage);
        let target = parent.join(&**name);
        // Not the present: a change made in the same moment has to show.
        let past = SystemTime::now() - Duration::from_secs(60);
        fs::OpenOptions::new().write(true).open(&staged).and_then(|f| f.set_modified(past)).map_err(|e| failure(&e))?;
        let Some((id, print)) = over else {
            rename_new(&staged, &target).map_err(|e| failure(&e))?;
            return self.placed(spot, name);
        };
        let mut file_spot = spot.clone();
        file_spot.path.push(name.clone());
        let (_, meta) = self.expect(&file_spot, id).ok_or(Failure::Changed)?;
        if print_of(&meta) != print { return Err(Failure::Changed); }
        fs::set_permissions(&staged, meta.permissions()).map_err(|e| failure(&e))?;
        match rename_with(&staged, &target, EXCHANGE) {
            Ok(()) => {
                // What was there is now where the new one was. It must still be what it was.
                if !fs::symlink_metadata(&staged).is_ok_and(|now| same_content(&now, &meta)) {
                    rename_with(&staged, &target, EXCHANGE).map_err(|e| failure(&e))?;
                    return Err(Failure::Changed);
                }
                fs::rename(&staged, self.keep_place()).map_err(|e| failure(&e))?;
            }
            Err(e) if unsupported(&e) => {
                fs::hard_link(&target, self.keep_place()).map_err(|e| failure(&e))?;
                fs::rename(&staged, &target).map_err(|e| failure(&e))?;
            }
            Err(e) => return Err(failure(&e)),
        }
        self.placed(spot, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new() -> (tempfile::TempDir, Disk) { let dir = tempfile::tempdir().unwrap(); let disk = Disk::open(dir.path(), None).unwrap(); (dir, disk) }
    fn top() -> Spot { Spot::default() }
    fn listed(disk: &Disk, spot: &Spot, id: LocalId) -> Vec<Found> {
        match disk.list(id, spot) { Ok(Outcome::Listed(all)) => all, other => panic!("{other:?}") }
    }
    fn one(disk: &Disk, name: &str) -> Found { listed(disk, &top(), disk.root_id().unwrap()).into_iter().find(|f| &*f.name == name).unwrap() }
    fn at(name: &str) -> Spot { Spot { aside: None, path: vec![name.into()] } }
    fn stage(disk: &Disk, n: u64, text: &str) -> u64 { fs::write(disk.stage_path(n), text).unwrap(); n }

    #[test]
    fn a_file_that_changed_is_neither_replaced_nor_removed() {
        let (dir, disk) = new();
        fs::write(dir.path().join("a"), "one").unwrap();
        let seen = one(&disk, "a");
        fs::write(dir.path().join("a"), "somebody wrote here").unwrap();
        let root = disk.root_id().unwrap();
        assert_eq!(disk.put(stage(&disk, 1, "from the server"), root, &top(), &"a".into(), Some((seen.id, seen.print))), Err(Failure::Changed));
        assert_eq!(disk.remove(seen.id, Kind::File, &at("a"), seen.print), Err(Failure::Changed));
        assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "somebody wrote here");
    }

    #[test]
    fn what_is_replaced_or_removed_is_kept_for_a_while() {
        let (dir, disk) = new();
        fs::write(dir.path().join("a"), "one").unwrap();
        let seen = one(&disk, "a");
        let root = disk.root_id().unwrap();
        assert!(matches!(disk.put(stage(&disk, 1, "two"), root, &top(), &"a".into(), Some((seen.id, seen.print))), Ok(Outcome::Placed { .. })));
        assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "two");
        let seen = one(&disk, "a");
        assert_eq!(disk.remove(seen.id, Kind::File, &at("a"), seen.print), Ok(Outcome::Done));
        let mut kept: Vec<String> = fs::read_dir(dir.path().join(HOME).join("removed")).unwrap().map(|e| fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        kept.sort();
        assert_eq!(kept, ["one", "two"]);
    }

    #[test]
    fn a_new_file_does_not_replace_one_that_appeared() {
        let (dir, disk) = new();
        let root = disk.root_id().unwrap();
        fs::write(dir.path().join("a"), "mine").unwrap();
        assert_eq!(disk.put(stage(&disk, 1, "theirs"), root, &top(), &"a".into(), None), Err(Failure::Taken));
        assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "mine");
    }

    #[test]
    fn a_name_from_the_server_does_not_lead_out_of_the_folder() {
        let (_dir, disk) = new();
        let root = disk.root_id().unwrap();
        for name in ["..", "a/b", HOME, ""] {
            assert!(disk.make_folder(root, &top(), &name.into()).is_err(), "{name}");
            assert!(disk.resolve(&at(name)).is_none(), "{name}");
        }
    }

    #[test]
    fn links_to_elsewhere_are_not_followed_and_hard_links_are_two_files() {
        let (dir, disk) = new();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("way")).unwrap();
        fs::write(dir.path().join("a"), "one").unwrap();
        fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        let all = listed(&disk, &top(), disk.root_id().unwrap());
        assert_eq!(all.len(), 2);
        assert_ne!(all[0].id, all[1].id);
        assert!(disk.resolve(&Spot { aside: None, path: vec!["way".into(), "secret".into()] }).is_none());
    }

    #[test]
    fn another_folder_at_the_same_place_is_noticed() {
        let (dir, disk) = new();
        let marker = disk.marker().to_string();
        fs::remove_dir_all(dir.path().join(HOME)).unwrap();
        assert_eq!(disk.list(disk.root_id().unwrap(), &top()), Err(Failure::Gone));
        assert!(matches!(Disk::open(dir.path(), Some(&marker)), Err(OpenError::NotTheSameFolder)));
    }
}
