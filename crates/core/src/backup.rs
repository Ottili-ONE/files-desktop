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
    BackupFolder { id: id_for(path), path: path.to_path_buf(), ..Default::default() }
}

/// Back up this folder: switch it on again if it was on the list before (same place in the backup, same memory),
/// or add it under a name no other entry has.
pub fn add(folders: &mut Vec<BackupFolder>, path: &Path) {
    match folders.iter_mut().find(|b| b.path == path) {
        Some(b) => { b.enabled = true; b.removed = false; }
        None => folders.push(folder_for(path)),
    }
    assign_names(folders);
}

/// Stop backing up this folder. What is in the backup stays there, and nothing on this computer is touched.
pub fn turn_off(folders: &mut [BackupFolder], path: &Path) {
    // The names are fixed first: what the others are called must not depend on this one being on.
    assign_names(folders);
    for b in folders.iter_mut().filter(|b| b.path == path) { b.enabled = false; }
}

/// Take a folder off the list.
pub fn remove(folders: &mut [BackupFolder], id: &str) {
    assign_names(folders);
    for b in folders.iter_mut().filter(|b| b.id == id) { b.enabled = false; b.removed = true; }
}

fn own_name(path: &Path) -> String { clean_part(&path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Folder".into())) }

/// Give every entry that has no name yet one that no other entry has. The folders that are on get theirs first, in
/// their order: that is what earlier versions called them. Says whether anything changed.
pub fn assign_names(folders: &mut [BackupFolder]) -> bool {
    let mut changed = false;
    for enabled_first in [true, false] {
        for i in 0..folders.len() {
            if !folders[i].name.is_empty() || folders[i].enabled != enabled_first { continue; }
            let base = own_name(&folders[i].path);
            let mut name = base.clone();
            let mut n = 2;
            while folders.iter().any(|f| f.name.eq_ignore_ascii_case(&name)) { name = format!("{base} ({n})"); n += 1; }
            folders[i].name = name;
            changed = true;
        }
    }
    changed
}

/// A name that is safe as one path part on every system.
pub fn clean_part(name: &str) -> String {
    let s: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') || c.is_control() { '-' } else { c }).collect();
    let s = s.trim().trim_matches('.').trim().to_string();
    if s.is_empty() { "Folder".into() } else { s }
}

/// The names the folders have in the backup, in their order.
pub fn display_names(folders: &[BackupFolder]) -> Vec<String> {
    let mut all = folders.to_vec();
    assign_names(&mut all);
    all.into_iter().map(|f| f.name).collect()
}

pub fn remote_prefix(device: &str, folder_name: &str) -> String {
    format!("{}/{}/{}", BACKUP_ROOT, clean_part(device), clean_part(folder_name))
}

/// The name a backup pair (`backup:<folder id>`) goes by; an unknown one is shown as it is.
pub fn pair_name(folders: &[BackupFolder], pair: &str) -> String {
    let id = pair.strip_prefix("backup:").unwrap_or(pair);
    folders.iter().position(|b| b.id == id).map(|i| display_names(folders)[i].clone()).unwrap_or_else(|| id.to_string())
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
    fn a_name_in_the_backup_is_kept_whatever_happens_to_the_other_folders() {
        let mut all = vec![];
        add(&mut all, Path::new("/home/a/Documents"));
        add(&mut all, Path::new("/mnt/x/Documents"));
        turn_off(&mut all, Path::new("/home/a/Documents"));
        assert_eq!((all[0].enabled, all[1].name.as_str()), (false, "Documents (2)"), "the second one stays where it was");
        remove(&mut all, &id_for(Path::new("/home/a/Documents")));
        add(&mut all, Path::new("/srv/Documents"));
        assert_eq!(all[2].name, "Documents (3)", "the name of a removed folder is not given away");
        add(&mut all, Path::new("/home/a/Documents"));
        assert_eq!((all.len(), all[0].enabled, all[0].removed, all[0].name.as_str()), (3, true, false, "Documents"), "the same folder comes back to its own place");
    }

    #[test]
    fn settings_of_an_earlier_version_keep_the_names_they_had() {
        // Before names were stored, only the folders that were on were numbered.
        let mut off = folder_for(Path::new("/a/Documents"));
        off.enabled = false;
        let mut all = vec![off, folder_for(Path::new("/b/Documents"))];
        assert!(assign_names(&mut all));
        assert_eq!((all[1].name.as_str(), all[0].name.as_str()), ("Documents", "Documents (2)"));
        assert!(!assign_names(&mut all));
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
        assert_eq!(pair_name(&all, &format!("backup:{}", docs.id)), "Documents");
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
