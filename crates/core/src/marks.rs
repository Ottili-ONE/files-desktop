//! Puts the status marks into the file managers of Linux that take small Python extensions: Nautilus, Nemo and
//! Caja. Everything goes into the home folder of the person and is taken away again by [`uninstall`]. The
//! extension itself is `packaging/linux/ottili_files.py`; it asks the status socket and changes nothing.

use std::io;
use std::path::{Path, PathBuf};

const SCRIPT: &str = include_str!("../../../packaging/linux/ottili_files.py");
const FILE: &str = "ottili_files.py";
const EMBLEMS: [(&str, &str); 4] = [
    ("emblem-ottili-synced.svg", include_str!("../../../packaging/linux/emblems/synced.svg")),
    ("emblem-ottili-syncing.svg", include_str!("../../../packaging/linux/emblems/syncing.svg")),
    ("emblem-ottili-problem.svg", include_str!("../../../packaging/linux/emblems/problem.svg")),
    ("emblem-ottili-excluded.svg", include_str!("../../../packaging/linux/emblems/excluded.svg")),
];

/// A file manager the marks work in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Manager {
    pub name: &'static str,
    /// Its program.
    pub program: &'static str,
    /// What has to be installed on the system for it to run Python extensions.
    pub package: &'static str,
    module: &'static str,
    extensions: &'static str,
    loader: &'static str,
}

pub const MANAGERS: [Manager; 3] = [
    Manager { name: "Nautilus", program: "nautilus", package: "python3-nautilus", module: "Nautilus", extensions: "nautilus-python/extensions", loader: "libnautilus-python.so" },
    Manager { name: "Nemo", program: "nemo", package: "nemo-python", module: "Nemo", extensions: "nemo-python/extensions", loader: "libnemo-python.so" },
    Manager { name: "Caja", program: "caja", package: "python-caja", module: "Caja", extensions: "caja-python/extensions", loader: "libcaja-python.so" },
];

/// The words of the two menu entries.
pub struct Words<'a> { pub open: &'a str, pub copy: &'a str }

/// A Python string literal. JSON strings are read by Python the same way.
fn literal(text: &str) -> String { serde_json::Value::String(text.to_string()).to_string() }

fn script(manager: &Manager, socket: &Path, words: &Words) -> String {
    SCRIPT.replace("@MANAGER@", manager.module)
        .replace("@SOCKET@", &literal(&socket.to_string_lossy()))
        .replace("@OPEN@", &literal(words.open))
        .replace("@COPY@", &literal(words.copy))
}

fn write(path: PathBuf, text: &str) -> io::Result<()> {
    if std::fs::read_to_string(&path).is_ok_and(|old| old == text) { return Ok(()); }
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(path, text)
}

fn emblem_dir(data_home: &Path) -> PathBuf { data_home.join("icons/hicolor/scalable/emblems") }

/// Write the extension for every file manager, and the pictures of the marks. `data_home` is `~/.local/share`.
pub fn install(data_home: &Path, socket: &Path, words: &Words) -> io::Result<()> {
    for manager in &MANAGERS { write(data_home.join(manager.extensions).join(FILE), &script(manager, socket, words))?; }
    for (name, svg) in EMBLEMS { write(emblem_dir(data_home).join(name), svg)?; }
    Ok(())
}

pub fn uninstall(data_home: &Path) -> io::Result<()> {
    let gone = |path: PathBuf| match std::fs::remove_file(path) { Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e), _ => Ok(()) };
    for manager in &MANAGERS { gone(data_home.join(manager.extensions).join(FILE))?; }
    for (name, _) in EMBLEMS { gone(emblem_dir(data_home).join(name))?; }
    Ok(())
}

pub fn installed(data_home: &Path) -> bool { MANAGERS.iter().any(|m| data_home.join(m.extensions).join(FILE).is_file()) }

/// The file managers this system has.
pub fn present(bin_dirs: &[PathBuf]) -> Vec<Manager> {
    MANAGERS.iter().filter(|m| bin_dirs.iter().any(|dir| dir.join(m.program).is_file())).copied().collect()
}

/// Those that can load the extension: the Python bridge of the file manager is installed. `lib_dirs` are folders
/// such as `/usr/lib`, whose sub folders per architecture are looked through as well.
pub fn ready(lib_dirs: &[PathBuf]) -> Vec<Manager> {
    let found = |m: &Manager| {
        lib_dirs.iter().any(|lib| {
            let below = std::fs::read_dir(lib).into_iter().flatten().filter_map(Result::ok).map(|e| e.path());
            std::iter::once(lib.clone()).chain(below).any(|base| {
                std::fs::read_dir(base.join(m.program)).into_iter().flatten().filter_map(Result::ok)
                    .any(|e| e.file_name().to_string_lossy().starts_with("extensions") && e.path().join(m.loader).is_file())
            })
        })
    };
    MANAGERS.iter().filter(|m| found(m)).copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDS: Words = Words { open: "In Ottili Files öffnen", copy: "Link \"kopieren\"" };

    #[test]
    fn installing_writes_into_the_home_folder_and_removing_takes_it_all_away() {
        let home = tempfile::tempdir().unwrap();
        let other = home.path().join("nautilus-python/extensions/theirs.py");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "# not ours").unwrap();
        assert!(!installed(home.path()));
        install(home.path(), Path::new("/run/x \"y\"/s.sock"), &WORDS).unwrap();
        install(home.path(), Path::new("/run/x \"y\"/s.sock"), &WORDS).unwrap();
        assert!(installed(home.path()));
        let nemo = std::fs::read_to_string(home.path().join("nemo-python/extensions/ottili_files.py")).unwrap();
        assert!(nemo.contains("from gi.repository import Nemo as FileManager") && nemo.contains(r#"SOCKET = "/run/x \"y\"/s.sock""#) && !nemo.contains("@OPEN@"));
        assert!(home.path().join("icons/hicolor/scalable/emblems/emblem-ottili-synced.svg").is_file());
        uninstall(home.path()).unwrap();
        uninstall(home.path()).unwrap();
        assert!(!installed(home.path()));
        assert!(other.is_file());
    }

    #[test]
    fn a_file_manager_is_ready_only_with_its_python_bridge() {
        let system = tempfile::tempdir().unwrap();
        let (bin, lib) = (system.path().join("bin"), system.path().join("lib"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("nautilus"), "").unwrap();
        assert_eq!(present(std::slice::from_ref(&bin)).iter().map(|m| m.name).collect::<Vec<_>>(), ["Nautilus"]);
        assert!(ready(std::slice::from_ref(&lib)).is_empty());
        let loader = lib.join("x86_64-linux-gnu/nautilus/extensions-4");
        std::fs::create_dir_all(&loader).unwrap();
        std::fs::write(loader.join("libnautilus-python.so"), "").unwrap();
        assert_eq!(ready(std::slice::from_ref(&lib))[0].name, "Nautilus");
    }

    /// The installed extension itself, run by Python against the real socket. The file manager is a stand-in: no
    /// desktop here. What it cannot show is how the file manager draws the marks.
    #[cfg(unix)]
    #[test]
    fn the_extension_gets_marks_and_links_from_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let (board, folder) = crate::status_socket::tests::board(dir.path());
        let socket = dir.path().join("s.sock");
        let _server = crate::status_socket::serve(&socket, board).unwrap();
        let home = dir.path().join("share");
        install(&home, &socket, &WORDS).unwrap();
        let out = std::process::Command::new("python3")
            .arg("-B")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/linux/test_extension.py"))
            .arg(home.join("nautilus-python/extensions/ottili_files.py"))
            .arg(&folder)
            .output()
            .expect("python3 is needed for this test");
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
}
