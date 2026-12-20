//! Looks at the folder on this computer and says what is in it. Reads, never writes.
use crate::error::{Error, Result};
use crate::ignore::{Ignore, Os};
use crate::model::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub struct Scan {
    pub entries: HashMap<String, Local>,
    /// Paths that are not safe to sync right now (still being written, or named in a way this run cannot handle).
    pub unstable: HashSet<String>,
    pub skipped: Vec<(String, SkipReason)>,
}

pub fn local_path(root: &Path, rel: &str) -> PathBuf { rel.split('/').filter(|c| !c.is_empty()).fold(root.to_path_buf(), |a, c| a.join(c)) }

pub fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as i64).unwrap_or(0)
}

pub fn digest_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop { let n = f.read(&mut buf)?; if n == 0 { break; } h.update(&buf[..n]); }
    Ok(format!("sha256:{}", hex::encode(h.finalize())))
}

/// `settle`: a file changed more recently than this is left for the next run (it is probably still being saved).
pub fn scan(root: &Path, ignore: &Ignore, os: Os, base: &HashMap<String, Base>, settle: Duration, stop: &dyn Fn() -> bool) -> Result<Scan> {
    if !root.is_dir() { return Err(Error::other(format!("the folder {} is not there", root.display()))); }
    let mut out = Scan { entries: HashMap::new(), unstable: HashSet::new(), skipped: vec![] };
    let now = SystemTime::now();
    let mut seen_lower: HashSet<String> = HashSet::new();
    let mut it = walkdir::WalkDir::new(root).follow_links(false).min_depth(1).sort_by_file_name().into_iter();
    while let Some(entry) = it.next() {
        if stop() { return Err(Error::other("stopped")); }
        let entry = match entry { Ok(e) => e, Err(e) => {
            // A folder we may not read must not look "deleted": mark it and everything below as unstable.
            if let Some(p) = e.path().and_then(|p| p.strip_prefix(root).ok()).and_then(|p| p.to_str()) { out.unstable.insert(p.replace('\\', "/")); }
            continue
        } };
        let Some(rel) = entry.path().strip_prefix(root).ok().and_then(|p| p.to_str()).map(|p| p.replace('\\', "/")) else {
            out.skipped.push((entry.path().to_string_lossy().to_string(), SkipReason::NotUtf8)); if entry.file_type().is_dir() { it.skip_current_dir(); } continue
        };
        if ignore.is_ignored(&rel) { if entry.file_type().is_dir() { it.skip_current_dir(); } continue; }
        let ft = entry.file_type();
        if ft.is_symlink() || !(ft.is_file() || ft.is_dir()) { continue; }
        if os.case_insensitive() && !seen_lower.insert(rel.to_lowercase()) { out.skipped.push((rel, SkipReason::InvalidLocalName)); continue; }
        let meta = match entry.metadata() { Ok(m) => m, Err(_) => { out.unstable.insert(rel); continue } };
        if ft.is_dir() { out.entries.insert(rel, Local { kind: Kind::Dir, size: 0, mtime_ns: 0, digest: String::new() }); continue; }
        let m = mtime_ns(&meta);
        let recent = meta.modified().ok().and_then(|t| now.duration_since(t).ok()).map(|d| d < settle).unwrap_or(false);
        if recent { out.unstable.insert(rel); continue; }
        let digest = match base.get(&rel) {
            Some(b) if b.kind == Kind::File && b.size == meta.len() && b.mtime_ns == m && !b.local_digest.is_empty() => b.local_digest.clone(),
            _ => match digest_file(entry.path()) { Ok(d) => d, Err(_) => { out.unstable.insert(rel); continue } },
        };
        out.entries.insert(rel, Local { kind: Kind::File, size: meta.len(), mtime_ns: m, digest });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn no_stop() -> bool { false }
    #[test]
    fn files_folders_and_digests_are_found_and_junk_is_left_out() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("a/b")).unwrap();
        std::fs::write(d.path().join("a/b/c.txt"), "hello").unwrap();
        std::fs::write(d.path().join(".DS_Store"), "x").unwrap();
        std::fs::write(d.path().join("a/x.crdownload"), "x").unwrap();
        let s = scan(d.path(), &Ignore::new(&[]), Os::Linux, &HashMap::new(), Duration::ZERO, &no_stop).unwrap();
        let mut keys: Vec<_> = s.entries.keys().cloned().collect(); keys.sort();
        assert_eq!(keys, ["a", "a/b", "a/b/c.txt"]);
        assert_eq!(s.entries["a/b/c.txt"].digest, "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
        assert_eq!(s.entries["a"].kind, Kind::Dir);
    }
    #[test]
    fn a_file_that_was_just_written_is_left_for_the_next_run_not_reported_as_missing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("new.txt"), "hi").unwrap();
        let s = scan(d.path(), &Ignore::new(&[]), Os::Linux, &HashMap::new(), Duration::from_secs(60), &no_stop).unwrap();
        assert!(s.entries.is_empty());
        assert!(s.unstable.contains("new.txt"));
    }
    #[test]
    fn an_unchanged_file_reuses_its_known_digest_without_reading_it() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.txt");
        std::fs::write(&p, "hello").unwrap();
        let meta = std::fs::metadata(&p).unwrap();
        let mut base = HashMap::new();
        base.insert("f.txt".to_string(), Base { kind: Kind::File, remote_id: "x".into(), remote_version: 1, remote_digest: "sha256:r".into(), local_digest: "sha256:remembered".into(), size: 5, mtime_ns: mtime_ns(&meta) });
        let s = scan(d.path(), &Ignore::new(&[]), Os::Linux, &base, Duration::ZERO, &no_stop).unwrap();
        assert_eq!(s.entries["f.txt"].digest, "sha256:remembered");
    }
    #[test]
    fn a_missing_root_is_an_error_never_an_empty_folder() {
        let d = tempfile::tempdir().unwrap();
        assert!(scan(&d.path().join("gone"), &Ignore::new(&[]), Os::Linux, &HashMap::new(), Duration::ZERO, &no_stop).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("real.txt"), "x").unwrap();
        std::os::unix::fs::symlink(d.path().join("real.txt"), d.path().join("link.txt")).unwrap();
        let s = scan(d.path(), &Ignore::new(&[]), Os::Linux, &HashMap::new(), Duration::ZERO, &no_stop).unwrap();
        assert!(s.entries.contains_key("real.txt") && !s.entries.contains_key("link.txt"));
    }
}
