//! Backing up folders of this computer (Desktop, Documents, Pictures, or any other) into the private space.
//!
//! A backup is a one-way copy: it never downloads, and by default it keeps files in the backup after
//! they are deleted on this computer. It lives at `Computer backups/<computer>/<folder>` in the private space.
use crate::config::BackupFolder;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const BACKUP_ROOT: &str = "Computer backups";

/// A folder the person is likely to want to back up, found on this computer.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// Stable key (`desktop`, `documents`, `pictures`) that maps to a translated name.
    pub key: &'static str,
    pub path: PathBuf,
}

pub fn suggestions() -> Vec<Suggestion> {
    let Some(dirs) = directories::UserDirs::new() else { return vec![] };
    let mut out = vec![];
    let candidates: [(&'static str, Option<&Path>); 3] = [
        ("desktop", dirs.desktop_dir()),
        ("documents", dirs.document_dir()),
        ("pictures", dirs.picture_dir()),
    ];
    for (key, dir) in candidates {
        if let Some(d) = dir {
            if d.is_dir() { out.push(Suggestion { key, path: d.to_path_buf() }); }
        }
    }
    out
}

pub fn id_for(path: &Path) -> String {
    let digest = Sha256::digest(path.to_string_lossy().as_bytes());
    format!("bk_{}", &hex::encode(digest)[..12])
}

pub fn folder_for(path: &Path) -> BackupFolder {
    BackupFolder { id: id_for(path), path: path.to_path_buf(), enabled: true, keep_deleted: true }
}

/// A name that is safe as one path part on every system.
pub fn clean_part(name: &str) -> String {
    let s: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') || c.is_control() { '-' } else { c }).collect();
    let s = s.trim().trim_matches('.').trim().to_string();
    if s.is_empty() { "Folder".into() } else { s }
}

/// The name a backed-up folder gets online: its own name (`Documents`), made unique among the others.
pub fn display_names(folders: &[BackupFolder]) -> Vec<String> {
    let mut used: Vec<String> = vec![];
    let mut out = vec![];
    for f in folders {
        let base = clean_part(&f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Folder".into()));
        let mut name = base.clone();
        let mut n = 2;
        while used.iter().any(|u| u.eq_ignore_ascii_case(&name)) { name = format!("{base} ({n})"); n += 1; }
        used.push(name.clone());
        out.push(name);
    }
    out
}

pub fn remote_prefix(device: &str, folder_name: &str) -> String {
    format!("{}/{}/{}", BACKUP_ROOT, clean_part(device), clean_part(folder_name))
}

/// The name a backup pair goes by — the same label the sync engine gives it (`backup:<folder id>`).
/// Enabled folders are numbered among themselves, as the engine does; a folder that is no longer
/// enabled falls back to its own name, and an unknown id to the id itself.
pub fn pair_name(folders: &[BackupFolder], pair: &str) -> String {
    let id = pair.strip_prefix("backup:").unwrap_or(pair);
    let enabled: Vec<BackupFolder> = folders.iter().filter(|b| b.enabled).cloned().collect();
    let names = display_names(&enabled);
    if let Some(i) = enabled.iter().position(|b| b.id == id) { return names[i].clone(); }
    folders.iter().find(|b| b.id == id)
        .and_then(|b| b.path.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| id.to_string())
}

/// Why a folder cannot be a backup source (checked when it is added).
pub fn check_source(path: &Path, sync_root: &Path) -> Result<(), &'static str> {
    if !path.is_dir() { return Err("not_a_folder"); }
    let (p, r) = (path.canonicalize().unwrap_or_else(|_| path.to_path_buf()), sync_root.canonicalize().unwrap_or_else(|_| sync_root.to_path_buf()));
    if p.starts_with(&r) || r.starts_with(&p) { return Err("overlaps_sync_folder"); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_safe() {
        let a = folder_for(Path::new("/home/a/Documents"));
        let b = folder_for(Path::new("/mnt/x/Documents"));
        assert_eq!(display_names(&[a, b]), vec!["Documents", "Documents (2)"]);
        assert_eq!(clean_part("a/b:c"), "a-b-c");
        assert_eq!(clean_part("..."), "Folder");
    }

    #[test]
    fn prefix_has_the_documented_shape() {
        assert_eq!(remote_prefix("My Laptop", "Notes"), "Computer backups/My Laptop/Notes");
        assert_eq!(remote_prefix("a/b", "c"), "Computer backups/a-b/c");
    }

    #[test]
    fn a_pair_is_named_the_way_the_engine_labels_it() {
        let docs = folder_for(Path::new("/home/a/Documents"));
        let mut pics = folder_for(Path::new("/home/a/Pictures"));
        pics.enabled = false;
        let all = vec![docs.clone(), pics.clone()];
        // numbering counts only the enabled folders, as service::pairs does
        assert_eq!(pair_name(&all, &format!("backup:{}", docs.id)), "Documents");
        // a disabled folder falls back to its own file name
        assert_eq!(pair_name(&all, &format!("backup:{}", pics.id)), "Pictures");
        // an unknown id is shown as it is
        assert_eq!(pair_name(&[], "backup:bk_nope"), "bk_nope");
    }

    #[test]
    fn id_is_stable() {
        assert_eq!(id_for(Path::new("/x")), id_for(Path::new("/x")));
        assert_ne!(id_for(Path::new("/x")), id_for(Path::new("/y")));
    }

    #[test]
    fn a_backup_cannot_overlap_the_sync_folder() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("Ottili Files");
        std::fs::create_dir_all(root.join("Private")).unwrap();
        assert_eq!(check_source(&root.join("Private"), &root), Err("overlaps_sync_folder"));
        assert_eq!(check_source(t.path(), &root), Err("overlaps_sync_folder"));
        let other = t.path().join("Docs");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(check_source(&other, &root), Ok(()));
        assert_eq!(check_source(&t.path().join("nope"), &root), Err("not_a_folder"));
    }
}
