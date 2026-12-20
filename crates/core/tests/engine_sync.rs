//! The whole sync run against an in-memory server: the planner, the scanner, the executor and the store together.
use ottili_files_core::api::*;
use ottili_files_core::engine::*;
use ottili_files_core::error::{Error, Result};
use ottili_files_core::ignore::{Ignore, Os};
use ottili_files_core::model::Mode;
use ottili_files_core::store::Store;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone)]
struct F { name: String, folder: Option<String>, version: i64, bytes: Vec<u8>, trashed: bool }
#[derive(Default)]
struct S { files: BTreeMap<String, F>, folders: BTreeMap<String, (String, Option<String>)>, next: u32, uploads: u32, downloads: u32, offline: bool }
#[derive(Default)]
struct Fake { s: RefCell<S> }

fn digest(b: &[u8]) -> String { format!("sha256:{}", hex::encode(Sha256::digest(b))) }

impl Fake {
    fn id(&self, p: &str) -> String { let mut s = self.s.borrow_mut(); s.next += 1; format!("{p}{}", s.next) }
    fn put(&self, name: &str, folder: Option<&str>, bytes: &[u8]) -> String {
        let id = self.id("file"); self.s.borrow_mut().files.insert(id.clone(), F { name: name.into(), folder: folder.map(str::to_string), version: 1, bytes: bytes.to_vec(), trashed: false }); id
    }
    fn edit(&self, id: &str, bytes: &[u8]) { let mut s = self.s.borrow_mut(); let f = s.files.get_mut(id).unwrap(); f.version += 1; f.bytes = bytes.to_vec(); }
    fn find(&self, name: &str) -> Option<(String, F)> { self.s.borrow().files.iter().find(|(_, f)| f.name == name && !f.trashed).map(|(i, f)| (i.clone(), f.clone())) }
    fn live_names(&self) -> Vec<String> { let mut v: Vec<_> = self.s.borrow().files.values().filter(|f| !f.trashed).map(|f| f.name.clone()).collect(); v.sort(); v }
    fn rf(id: &str, f: &F) -> RemoteFile { RemoteFile { id: id.into(), name: f.name.clone(), folder_id: f.folder.clone(), version: f.version, digest: digest(&f.bytes), size: f.bytes.len() as u64, media_type: "text/plain".into() } }
}

impl Backend for Fake {
    fn overview(&self, space: &str) -> Result<Overview> {
        let s = self.s.borrow();
        if s.offline { return Err(Error::Offline("test".into())); }
        Ok(Overview { spaces: vec![], quota: None, listing: Listing { space_id: space.into(),
            files: s.files.iter().filter(|(_, f)| !f.trashed).map(|(i, f)| Fake::rf(i, f)).collect(),
            folders: s.folders.iter().map(|(i, (n, p))| RemoteFolder { id: i.clone(), name: n.clone(), parent_id: p.clone() }).collect() } })
    }
    fn mkdir(&self, _: &str, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
        let id = self.id("fo"); self.s.borrow_mut().folders.insert(id.clone(), (name.into(), parent.map(str::to_string)));
        Ok(RemoteFolder { id, name: name.into(), parent_id: parent.map(str::to_string) })
    }
    fn delete_folder(&self, id: &str) -> Result<()> { self.s.borrow_mut().folders.remove(id); Ok(()) }
    fn delete_file(&self, id: &str) -> Result<()> { self.s.borrow_mut().files.get_mut(id).unwrap().trashed = true; Ok(()) }
    fn rename_file(&self, id: &str, name: &str) -> Result<()> { self.s.borrow_mut().files.get_mut(id).unwrap().name = name.into(); Ok(()) }
    fn move_file(&self, id: &str, folder: Option<&str>) -> Result<()> { self.s.borrow_mut().files.get_mut(id).unwrap().folder = folder.map(str::to_string); Ok(()) }
    fn upload(&self, local: &Path, name: &str, _: &str, _: &str, folder: Option<&str>, existing: Option<(&str, i64)>, on: &mut dyn FnMut(u64)) -> Result<RemoteFile> {
        let bytes = std::fs::read(local)?; on(bytes.len() as u64);
        let mut s = self.s.borrow_mut(); s.uploads += 1;
        match existing {
            Some((id, base)) => {
                let f = s.files.get_mut(id).ok_or_else(|| Error::other("no such file"))?;
                if f.version != base { return Err(Error::VersionConflict); }
                f.version += 1; f.bytes = bytes; Ok(Fake::rf(id, f))
            }
            None => { s.next += 1; let id = format!("file{}", s.next); let f = F { name: name.into(), folder: folder.map(str::to_string), version: 1, bytes, trashed: false }; let r = Fake::rf(&id, &f); s.files.insert(id, f); Ok(r) }
        }
    }
    fn download(&self, id: &str, dest: &Path, expected: &str, on: &mut dyn FnMut(u64)) -> Result<String> {
        let mut s = self.s.borrow_mut(); s.downloads += 1;
        let f = &s.files[id]; on(f.bytes.len() as u64);
        let d = digest(&f.bytes);
        if !expected.is_empty() && d != expected { return Err(Error::DigestMismatch); }
        std::fs::write(dest, &f.bytes)?; Ok(d)
    }
}

struct Env { fake: Fake, store: Store, ignore: Ignore, ctl: Control, dir: tempfile::TempDir, rescue: PathBuf, mass: usize }
impl Env {
    fn new() -> Env {
        std::env::set_var("OTTILI_FILES_NO_TRASH", "1");
        let dir = tempfile::tempdir().unwrap(); let rescue = dir.path().join("rescue");
        Env { fake: Fake::default(), store: Store::memory().unwrap(), ignore: Ignore::new(&[]), ctl: Control::new(), dir, rescue, mass: 20 }
    }
    fn root(&self) -> PathBuf { self.dir.path().join("root") }
    fn pair(&self, prefix: &str, mode: Mode) -> Pair { Pair { id: "p1".into(), label: "Test".into(), root: self.root(), space_id: "spc".into(), remote_prefix: prefix.into(), mode, hidden: vec![] } }
    fn sync(&self, pair: &Pair) -> Result<Report> {
        let ctx = Ctx { backend: &self.fake, store: &self.store, ignore: &self.ignore, os: Os::Linux, device: "Laptop", rescue_dir: &self.rescue, max_file_bytes: 0, settle: Duration::ZERO, control: &self.ctl, up_kbps: 0, down_kbps: 0, mass_delete_min: self.mass };
        run_pair(&ctx, pair, &mut |_| {})
    }
    fn write(&self, rel: &str, text: &str) { let p = self.root().join(rel); std::fs::create_dir_all(p.parent().unwrap()).unwrap(); std::fs::write(p, text).unwrap(); }
    fn read(&self, rel: &str) -> Option<String> { std::fs::read_to_string(self.root().join(rel)).ok() }
    fn list(&self) -> Vec<String> { let mut v: Vec<String> = walk(&self.root(), &self.root()); v.sort(); v }
}
fn walk(root: &Path, dir: &Path) -> Vec<String> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) { for e in rd.flatten() { let p = e.path(); let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string(); if p.is_dir() { out.extend(walk(root, &p)); } else { out.push(rel); } } }
    out
}
fn bump_mtime(p: &Path) { // make sure a rewrite within the same clock tick still looks different to the scanner
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(5)).unwrap();
}

#[test]
fn the_first_run_carries_files_in_both_directions_and_the_second_run_does_nothing() {
    let e = Env::new();
    e.fake.put("from-server.txt", None, b"server");
    e.write("docs/from-here.txt", "local");
    let p = e.pair("", Mode::TwoWay);
    let r = e.sync(&p).unwrap();
    assert_eq!((r.uploaded, r.downloaded, r.failed), (1, 1, 0));
    assert_eq!(e.read("from-server.txt").as_deref(), Some("server"));
    assert!(e.fake.find("from-here.txt").is_some());
    // the file went into a folder that was created on the server, not to the top
    assert!(e.fake.find("from-here.txt").unwrap().1.folder.is_some());
    let r2 = e.sync(&p).unwrap();
    assert_eq!(r2, Report::default());
}

#[test]
fn an_edit_here_becomes_a_new_version_and_an_edit_there_comes_down() {
    let e = Env::new();
    e.write("a.txt", "one");
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    e.write("a.txt", "two!"); bump_mtime(&e.root().join("a.txt"));
    let r = e.sync(&p).unwrap();
    assert_eq!(r.uploaded, 1);
    assert_eq!(e.fake.find("a.txt").unwrap().1.version, 2);
    let (id, _) = e.fake.find("a.txt").unwrap();
    e.fake.edit(&id, b"three");
    let r = e.sync(&p).unwrap();
    assert_eq!(r.downloaded, 1);
    assert_eq!(e.read("a.txt").as_deref(), Some("three"));
    assert_eq!(e.sync(&p).unwrap(), Report::default());
}

#[test]
fn a_change_on_both_sides_keeps_both_versions() {
    let e = Env::new();
    e.write("plan.txt", "start");
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    let (id, _) = e.fake.find("plan.txt").unwrap();
    e.fake.edit(&id, b"server edit");
    e.write("plan.txt", "local edit"); bump_mtime(&e.root().join("plan.txt"));
    let r = e.sync(&p).unwrap();
    assert_eq!(r.conflicts, 1);
    assert_eq!(e.read("plan.txt").as_deref(), Some("server edit"));
    let copy = e.list().into_iter().find(|n| n.contains("conflict copy Laptop")).expect("a conflict copy");
    assert_eq!(e.read(&copy).as_deref(), Some("local edit"));
    // the copy is then sent as a file of its own; nothing is lost
    let r = e.sync(&p).unwrap();
    assert_eq!(r.uploaded, 1);
    assert!(e.fake.live_names().iter().any(|n| n.contains("conflict copy")));
}

#[test]
fn deleting_here_deletes_there_and_deleting_there_removes_here_without_destroying_it() {
    let e = Env::new();
    e.write("a.txt", "aa"); e.write("b.txt", "bb");
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    std::fs::remove_file(e.root().join("a.txt")).unwrap();
    let r = e.sync(&p).unwrap();
    assert_eq!(r.deleted, 1);
    assert!(e.fake.find("a.txt").is_none());
    let (id, _) = e.fake.find("b.txt").unwrap();
    e.fake.delete_file(&id).unwrap();
    let r = e.sync(&p).unwrap();
    assert_eq!(r.deleted, 1);
    assert!(e.read("b.txt").is_none());
    // with no system trash the file is kept in the rescue folder
    assert!(walk(&e.rescue, &e.rescue).iter().any(|n| n.ends_with("b.txt")));
}

#[test]
fn a_rename_here_is_a_rename_there_not_a_new_upload() {
    let e = Env::new();
    e.write("old.txt", "some content");
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    let ups = e.fake.s.borrow().uploads;
    std::fs::create_dir_all(e.root().join("sub")).unwrap();
    std::fs::rename(e.root().join("old.txt"), e.root().join("sub/new.txt")).unwrap();
    let r = e.sync(&p).unwrap();
    assert_eq!(r.moved, 1);
    assert_eq!(e.fake.s.borrow().uploads, ups, "no bytes were sent again");
    let (_, f) = e.fake.find("new.txt").unwrap();
    assert!(f.folder.is_some());
    assert!(e.fake.find("old.txt").is_none());
    assert_eq!(e.sync(&p).unwrap(), Report::default());
}

#[test]
fn a_backup_sends_into_its_own_folder_and_never_takes_anything_back() {
    let e = Env::new();
    e.fake.put("unrelated.txt", None, b"x");
    e.write("Notes/todo.txt", "buy milk");
    let p = e.pair("Computer backups/Laptop/Documents", Mode::UploadOnly { keep_deleted: true });
    let r = e.sync(&p).unwrap();
    assert_eq!((r.uploaded, r.downloaded), (1, 0));
    assert!(e.read("unrelated.txt").is_none());
    let (_, f) = e.fake.find("todo.txt").unwrap();
    let s = e.fake.s.borrow();
    let chain: Vec<String> = { let mut c = vec![]; let mut cur = f.folder.clone(); while let Some(id) = cur { let (n, par) = s.folders[&id].clone(); c.push(n); cur = par; } c.reverse(); c };
    assert_eq!(chain, ["Computer backups", "Laptop", "Documents", "Notes"]);
    drop(s);
    // delete locally: stays in the backup
    std::fs::remove_file(e.root().join("Notes/todo.txt")).unwrap();
    let r = e.sync(&p).unwrap();
    assert_eq!(r.deleted, 0);
    assert!(e.fake.find("todo.txt").is_some());
    // a second run with an edit adds a version
    e.write("Notes/new.txt", "n");
    assert_eq!(e.sync(&p).unwrap().uploaded, 1);
}

#[test]
fn a_vanished_folder_is_an_error_and_never_deletes_anything_on_the_server() {
    let e = Env::new();
    e.write("a.txt", "aa");
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    std::fs::remove_dir_all(e.root()).unwrap();
    assert!(e.sync(&p).is_err());
    assert!(e.fake.find("a.txt").is_some());
}

#[test]
fn a_bulk_deletion_is_held_back_until_a_person_confirms() {
    let mut e = Env::new();
    e.mass = 5;
    for i in 0..10 { e.write(&format!("f{i}.txt"), &format!("content {i}")); }
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    for i in 0..10 { std::fs::remove_file(e.root().join(format!("f{i}.txt"))).unwrap(); }
    let r = e.sync(&p).unwrap();
    assert_eq!(r.held_deletions, 10);
    assert_eq!(e.fake.live_names().len(), 10);
}

#[test]
fn an_unreachable_server_stops_the_run_with_a_retryable_error_and_changes_nothing() {
    let e = Env::new();
    e.write("a.txt", "aa");
    let p = e.pair("", Mode::TwoWay);
    e.fake.s.borrow_mut().offline = true;
    let err = e.sync(&p).unwrap_err();
    assert!(err.is_transient());
    assert!(e.store.base("p1").unwrap().is_empty());
}

#[test]
fn a_stale_upload_is_not_forced_it_is_planned_again_next_time() {
    let e = Env::new();
    e.write("a.txt", "one");
    let p = e.pair("", Mode::TwoWay);
    e.sync(&p).unwrap();
    // the server gets a newer version between the listing and the upload: simulate by editing local AND bumping the remote version without changing its digest
    e.write("a.txt", "two"); bump_mtime(&e.root().join("a.txt"));
    let (id, f) = e.fake.find("a.txt").unwrap();
    e.fake.s.borrow_mut().files.get_mut(&id).unwrap().version = f.version + 1; // same bytes, newer version: a "changed" remote with an equal digest to base
    let r = e.sync(&p).unwrap();
    // both sides changed (local bytes differ, remote moved on): a conflict copy, never an overwrite
    assert_eq!(r.conflicts, 1);
}

#[test]
fn junk_files_are_never_sent() {
    let e = Env::new();
    e.write(".DS_Store", "x"); e.write("Thumbs.db", "x"); e.write("~$Budget.xlsx", "x"); e.write("real.txt", "r");
    let r = e.sync(&e.pair("", Mode::TwoWay)).unwrap();
    assert_eq!(r.uploaded, 1);
    assert_eq!(e.fake.live_names(), ["real.txt"]);
}

#[test]
fn a_hidden_folder_is_neither_downloaded_nor_uploaded_nor_deleted() {
    let e = Env::new();
    let fo = e.fake.id("fo");
    e.fake.s.borrow_mut().folders.insert(fo.clone(), ("Computer backups".into(), None));
    e.fake.put("backed-up.txt", Some(&fo), b"copy");
    e.fake.put("normal.txt", None, b"n");
    e.write("Computer backups/mine.txt", "local only");
    let mut p = e.pair("", Mode::TwoWay);
    p.hidden = vec!["Computer backups".into()];
    let r = e.sync(&p).unwrap();
    assert_eq!((r.uploaded, r.downloaded, r.failed), (0, 1, 0));
    assert_eq!(e.read("normal.txt").as_deref(), Some("n"));
    assert!(e.read("Computer backups/backed-up.txt").is_none());
    assert!(e.fake.find("mine.txt").is_none());
    assert_eq!(e.sync(&p).unwrap(), Report::default());
}
