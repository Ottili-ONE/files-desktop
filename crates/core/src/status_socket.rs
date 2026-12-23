//! The one local way to ask what a file is: a Unix socket that only the same user can open. The integrations of the
//! file managers ask here. It answers questions and does nothing else: no request changes a file or a setting.
//!
//! A request and its answer are one line of JSON each:
//! `{"paths":["/home/a/Ottili Files/x"]}` -> `{"files":[{"state":"synced","url":"https://…"}]}` and
//! `{"roots":true}` -> `{"roots":["/home/a/Ottili Files"]}`.
//! `state` is `synced`, `syncing`, `problem`, `excluded` or `none`.

use crate::config::{Env, Paths};
use crate::status::Board;
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// What one request may ask for.
const PATHS: usize = 500;
const LINE: u64 = 1 << 20;
const CONNECTIONS: usize = 16;

/// Where the socket of a profile is. Short, because a socket path may only have about a hundred bytes.
pub fn socket_path(env: Env, paths: &Paths) -> PathBuf {
    if std::env::var_os("OTTILI_FILES_HOME").is_none() {
        if let Some(home) = std::env::var_os("HOME") { return PathBuf::from(home).join(".ottili-files").join(format!("{}.sock", env.profile())); }
    }
    paths.data_dir.join("status.sock")
}

/// Runs until dropped; the socket is taken away then.
pub struct Server { path: PathBuf, stop: Arc<AtomicBool> }

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the thread that waits for the next caller.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn serve(path: &Path, board: Arc<Board>) -> io::Result<Server> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no folder for the socket"))?;
    std::fs::create_dir_all(dir)?;
    // The folder keeps others out also in the moment before the socket has its own rights.
    if dir.file_name().is_some_and(|name| name == ".ottili-files") { std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?; }
    if UnixStream::connect(path).is_ok() { return Err(io::Error::new(io::ErrorKind::AddrInUse, "another Ottili Files answers there")); }
    // What is left of a run that did not end cleanly. Never anything but a socket.
    if std::fs::symlink_metadata(path).is_ok_and(|meta| std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type())) { std::fs::remove_file(path)?; }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new().name("ottili-marks".into()).spawn(move || {
        for stream in listener.incoming() {
            if stopped.load(Ordering::SeqCst) { break; }
            let Ok(stream) = stream else { continue };
            if !same_user(&stream) || open.load(Ordering::SeqCst) >= CONNECTIONS { continue; }
            open.fetch_add(1, Ordering::SeqCst);
            let (board, counted) = (board.clone(), open.clone());
            let spawned = std::thread::Builder::new().name("ottili-mark".into()).spawn(move || {
                if let Err(e) = talk(stream, &board) { log::debug!("marks: {e}"); }
                counted.fetch_sub(1, Ordering::SeqCst);
            });
            if spawned.is_err() { open.fetch_sub(1, Ordering::SeqCst); }
        }
    })?;
    Ok(Server { path: path.to_path_buf(), stop })
}

fn same_user(stream: &UnixStream) -> bool {
    let fd = stream.as_raw_fd();
    // SAFETY: both calls only write into the values given to them, whose sizes are passed along.
    #[cfg(target_os = "linux")]
    unsafe {
        let mut who: libc::ucred = std::mem::zeroed();
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(who).cast(), &mut size) == 0 && who.uid == libc::geteuid()
    }
    #[cfg(not(target_os = "linux"))]
    unsafe {
        let (mut uid, mut gid) = (0, 0);
        libc::getpeereid(fd, &mut uid, &mut gid) == 0 && uid == libc::geteuid()
    }
}

fn talk(stream: UnixStream, board: &Board) -> io::Result<()> {
    // Integrations keep their line open; one that says nothing for long is let go.
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut answers = stream.try_clone()?;
    let mut lines = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        if (&mut lines).take(LINE).read_until(b'\n', &mut line)? == 0 { return Ok(()); }
        if line.last() != Some(&b'\n') { return Err(io::Error::other("a request is one line")); }
        let answer = answer(board, &line);
        answers.write_all(format!("{answer}\n").as_bytes())?;
    }
}

fn answer(board: &Board, line: &[u8]) -> Value {
    let Ok(asked) = serde_json::from_slice::<Value>(line) else { return json!({ "error": "not json" }) };
    if asked.get("roots").is_some() {
        let (open, copy) = board.words();
        return json!({ "roots": board.roots().iter().filter_map(|p| p.to_str()).collect::<Vec<_>>(), "words": { "open": open, "copy": copy } });
    }
    let Some(paths) = asked.get("paths").and_then(Value::as_array) else { return json!({ "error": "unknown request" }) };
    let paths: Vec<PathBuf> = paths.iter().take(PATHS).map(|p| PathBuf::from(p.as_str().unwrap_or(""))).collect();
    let files: Vec<Value> = board.lookup(&paths).into_iter().map(|info| json!({ "state": info.mark.word(), "url": info.url })).collect();
    json!({ "files": files })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::{Base, Kind};
    use crate::status::BackupPlace;
    use crate::store::Store;

    fn ask(stream: &mut BufReader<UnixStream>, question: Value) -> Value {
        stream.get_mut().write_all(format!("{question}\n").as_bytes()).unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// A board that looks after one folder with a saved and an unsaved file.
    pub(crate) fn board(dir: &Path) -> (Arc<Board>, PathBuf) {
        let folder = dir.join("Docs");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("saved.txt"), "one").unwrap();
        std::fs::write(folder.join("new.txt"), "two").unwrap();
        let store = Store::open(&dir.join("state.db")).unwrap();
        let meta = std::fs::metadata(folder.join("saved.txt")).unwrap();
        store.put("backup:b", "saved.txt", &Base { kind: Kind::File, remote_id: "fil_1".into(), remote_version: 1, remote_digest: String::new(), local_digest: String::new(), size: 3, mtime_ns: crate::scan::mtime_ns(&meta) }).unwrap();
        let board = Board::new();
        board.looking_after(None, PathBuf::new(), "https://files.example".into(), dir.join("state.db"), vec![BackupPlace { pair: "backup:b".into(), path: folder.clone() }], vec![]);
        (board, folder)
    }

    #[test]
    fn the_same_user_can_ask_and_nobody_else_can_open_it() {
        let dir = tempfile::tempdir().unwrap();
        let (board, folder) = board(dir.path());
        let at = dir.path().join("s.sock");
        let server = serve(&at, board.clone()).unwrap();
        assert_eq!(std::fs::metadata(&at).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(serve(&at, board.clone()).is_err(), "a second one does not take it away");

        let mut line = BufReader::new(UnixStream::connect(&at).unwrap());
        board.say("Open".into(), "Copy".into());
        assert_eq!(ask(&mut line, json!({ "roots": true })), json!({ "roots": [folder], "words": { "open": "Open", "copy": "Copy" } }));
        let files = ask(&mut line, json!({ "paths": [folder.join("saved.txt"), folder.join("new.txt"), "/etc/hostname", 7] }));
        assert_eq!(files, json!({ "files": [
            { "state": "synced", "url": "https://files.example/files?file=fil_1" },
            { "state": "syncing", "url": null },
            { "state": "none", "url": null },
            { "state": "none", "url": null },
        ] }));
        // What it cannot do it says, and the line stays usable.
        assert_eq!(ask(&mut line, json!({ "delete": "x" })), json!({ "error": "unknown request" }));
        board.clear();
        assert_eq!(ask(&mut line, json!({ "roots": true }))["roots"], json!([]), "after signing out nothing is told");

        drop(server);
        assert!(!at.exists());
    }

    #[test]
    fn a_socket_left_over_is_replaced_and_a_file_of_a_person_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("s.sock");
        drop(UnixListener::bind(&at).unwrap());
        assert!(at.exists());
        drop(serve(&at, Board::new()).unwrap());
        std::fs::write(&at, "mine").unwrap();
        assert!(serve(&at, Board::new()).is_err());
        assert_eq!(std::fs::read_to_string(&at).unwrap(), "mine");
    }
}
