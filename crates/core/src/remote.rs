//! Turns the server's flat lists (files with a folder id, folders with a parent id) into paths, the way the planner reads them.
use crate::api::{Listing, RemoteFile};
use crate::ignore::Os;
use crate::model::*;
use std::collections::{HashMap, HashSet};

pub struct RemoteTree {
    /// Paths relative to the pair's remote prefix.
    pub entries: HashMap<String, Remote>,
    /// Folder id by FULL path in the space (needed to create things below them).
    pub folder_ids: HashMap<String, String>,
    pub file_names: HashMap<String, RemoteFile>,
    /// Things left out because they cannot be shown as a path (same name twice, name that escapes a folder).
    pub ignored: usize,
}

fn safe_name(n: &str) -> bool { !(n.is_empty() || n == "." || n == ".." || n.contains('/') || n.contains('\0')) }

pub fn build(listing: &Listing, prefix: &str, os: Os) -> RemoteTree {
    let mut ignored = 0;
    // folders: resolve each one's full path through its parents (cycles and orphans are left out)
    let by_id: HashMap<&str, &crate::api::RemoteFolder> = listing.folders.iter().map(|f| (f.id.as_str(), f)).collect();
    let mut full: HashMap<String, String> = HashMap::new();
    let mut folder_ids: HashMap<String, String> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut ids: Vec<&str> = by_id.keys().copied().collect();
    ids.sort();
    fn path_of<'a>(id: &'a str, by_id: &HashMap<&'a str, &'a crate::api::RemoteFolder>, memo: &mut HashMap<String, String>, depth: usize) -> Option<String> {
        if let Some(p) = memo.get(id) { return Some(p.clone()); }
        if depth > 64 { return None; }
        let f = by_id.get(id)?;
        if !safe_name(&f.name) { return None; }
        let p = match f.parent_id.as_deref() { None => f.name.clone(), Some(pid) => join(&path_of(pid, by_id, memo, depth + 1)?, &f.name) };
        memo.insert(id.to_string(), p.clone());
        Some(p)
    }
    let mut dir_entries: Vec<(String, Remote)> = vec![];
    for id in ids {
        match path_of(id, &by_id, &mut full, 0) {
            Some(p) => {
                let key = if os.case_insensitive() { p.to_lowercase() } else { p.clone() };
                if !taken.insert(key) { ignored += 1; continue; }
                folder_ids.insert(p.clone(), id.to_string());
                dir_entries.push((p, Remote { kind: Kind::Dir, id: id.to_string(), version: 0, digest: String::new(), size: 0 }));
            }
            None => ignored += 1,
        }
    }
    let mut file_entries: Vec<(String, Remote, RemoteFile)> = vec![];
    let mut files: Vec<&RemoteFile> = listing.files.iter().collect();
    files.sort_by(|a, b| a.id.cmp(&b.id));
    for f in files {
        if !safe_name(&f.name) { ignored += 1; continue; }
        let dir = match f.folder_id.as_deref() { None => String::new(), Some(fid) => match full.get(fid) { Some(p) => p.clone(), None => { ignored += 1; continue } } };
        let p = join(&dir, &f.name);
        let key = if os.case_insensitive() { p.to_lowercase() } else { p.clone() };
        if !taken.insert(key) { ignored += 1; continue; }
        file_entries.push((p, Remote { kind: Kind::File, id: f.id.clone(), version: f.version, digest: f.digest.clone(), size: f.size }, f.clone()));
    }
    // cut to the prefix
    let strip = |p: &str| -> Option<String> {
        if prefix.is_empty() { return Some(p.to_string()); }
        p.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')).map(str::to_string)
    };
    let mut entries = HashMap::new();
    let mut file_names = HashMap::new();
    for (p, r) in dir_entries { if let Some(s) = strip(&p) { entries.insert(s, r); } }
    for (p, r, f) in file_entries { if let Some(s) = strip(&p) { file_names.insert(s.clone(), f); entries.insert(s, r); } }
    RemoteTree { entries, folder_ids, file_names, ignored }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::RemoteFolder;
    fn file(id: &str, name: &str, folder: Option<&str>) -> RemoteFile { RemoteFile { id: id.into(), name: name.into(), folder_id: folder.map(str::to_string), version: 1, digest: "sha256:aa".into(), size: 1, media_type: "text/plain".into() } }
    fn folder(id: &str, name: &str, parent: Option<&str>) -> RemoteFolder { RemoteFolder { id: id.into(), name: name.into(), parent_id: parent.map(str::to_string) } }
    fn listing(files: Vec<RemoteFile>, folders: Vec<RemoteFolder>) -> Listing { Listing { space_id: "s".into(), files, folders } }

    #[test]
    fn paths_are_built_through_the_folder_tree() {
        let t = build(&listing(vec![file("f1", "c.txt", Some("b")), file("f2", "top.txt", None)], vec![folder("a", "A", None), folder("b", "B", Some("a"))]), "", Os::Linux);
        let mut k: Vec<_> = t.entries.keys().cloned().collect(); k.sort();
        assert_eq!(k, ["A", "A/B", "A/B/c.txt", "top.txt"]);
        assert_eq!(t.folder_ids["A/B"], "b");
    }
    #[test]
    fn a_prefix_selects_one_folder_and_cuts_it_off() {
        let t = build(&listing(vec![file("f1", "c.txt", Some("b")), file("f2", "other.txt", None)], vec![folder("a", "Backups", None), folder("b", "Desktop", Some("a"))]), "Backups", Os::Linux);
        let mut k: Vec<_> = t.entries.keys().cloned().collect(); k.sort();
        assert_eq!(k, ["Desktop", "Desktop/c.txt"]);
    }
    #[test]
    fn names_that_could_escape_a_folder_and_duplicates_are_dropped() {
        let t = build(&listing(vec![file("f1", "..", None), file("f2", "a.txt", None), file("f3", "a.txt", None), file("f4", "x/y", None)], vec![]), "", Os::Linux);
        assert_eq!(t.entries.len(), 1);
        assert_eq!(t.ignored, 3);
    }
    #[test]
    fn case_only_differences_collide_on_windows_and_mac_but_not_on_linux() {
        let l = listing(vec![file("f1", "A.txt", None), file("f2", "a.txt", None)], vec![]);
        assert_eq!(build(&l, "", Os::Windows).entries.len(), 1);
        assert_eq!(build(&l, "", Os::Linux).entries.len(), 2);
    }
    #[test]
    fn orphans_and_cycles_do_not_hang_or_appear() {
        let t = build(&listing(vec![file("f1", "x.txt", Some("zz"))], vec![folder("a", "A", Some("b")), folder("b", "B", Some("a"))]), "", Os::Linux);
        assert!(t.entries.is_empty());
    }
}
