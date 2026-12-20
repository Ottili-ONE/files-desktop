//! The words the sync engine speaks. Plain data: no I/O here, so the planner can be tested without a disk or a server.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind { File, Dir }
impl Kind {
    pub fn as_str(self) -> &'static str { match self { Kind::File => "file", Kind::Dir => "dir" } }
    pub fn parse(s: &str) -> Kind { if s == "dir" { Kind::Dir } else { Kind::File } }
}

/// What both sides looked like after the last successful sync of a path: the common ancestor of a three-way merge.
#[derive(Clone, Debug, PartialEq)]
pub struct Base {
    pub kind: Kind,
    pub remote_id: String,
    pub remote_version: i64,
    /// `sha256:<hex>` as the server states it.
    pub remote_digest: String,
    /// `sha256:<hex>` of the local bytes at that time.
    pub local_digest: String,
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub kind: Kind,
    pub size: u64,
    pub mtime_ns: i64,
    /// `sha256:<hex>`; empty for folders.
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    pub kind: Kind,
    pub id: String,
    pub version: i64,
    pub digest: String,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The folder mirrors the space in both directions.
    TwoWay,
    /// A backup: the computer is the truth. Nothing is ever downloaded or deleted on this computer.
    /// `keep_deleted`: a file deleted here stays in the backup.
    UploadOnly { keep_deleted: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// A folder on one side and a file on the other.
    KindMismatch,
    /// The name cannot exist on this operating system (or collides in a case-insensitive folder).
    InvalidLocalName,
    /// The server does not store empty files.
    Empty,
    /// Over the size limit the person set.
    TooLarge,
    /// The path is not valid UTF-8.
    NotUtf8,
    /// Two things on the server have the same name in the same folder.
    DuplicateRemote,
}
impl SkipReason {
    pub fn code(self) -> &'static str {
        match self {
            SkipReason::KindMismatch => "kind_mismatch", SkipReason::InvalidLocalName => "invalid_name", SkipReason::Empty => "empty",
            SkipReason::TooLarge => "too_large", SkipReason::NotUtf8 => "not_utf8", SkipReason::DuplicateRemote => "duplicate_remote",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    MkdirLocal { path: String },
    MkdirRemote { path: String },
    Download { path: String, remote: Remote },
    /// `existing`: the file already is on the server; this becomes a new version, guarded by `base_version`.
    Upload { path: String, existing: Option<(String, i64)> },
    DeleteLocal { path: String, kind: Kind },
    DeleteRemote { path: String, id: String, kind: Kind },
    /// A file moved or renamed on this computer: move it on the server instead of sending the bytes again.
    MoveRemote { from: String, to: String, id: String },
    /// Both sides changed the same file differently: keep both (the server's stays, ours becomes a "conflict copy").
    Conflict { path: String, remote: Remote },
    /// Both sides already agree: only write down that they do.
    Adopt { path: String },
    Forget { path: String },
    Skip { path: String, reason: SkipReason },
}

impl Action {
    pub fn path(&self) -> &str {
        match self {
            Action::MkdirLocal { path } | Action::MkdirRemote { path } | Action::Download { path, .. } | Action::Upload { path, .. }
            | Action::DeleteLocal { path, .. } | Action::DeleteRemote { path, .. } | Action::Conflict { path, .. }
            | Action::Adopt { path } | Action::Forget { path } | Action::Skip { path, .. } => path,
            Action::MoveRemote { to, .. } => to,
        }
    }
    /// Whether this changes bytes or names anywhere (what the person would call "a change").
    pub fn is_visible(&self) -> bool { !matches!(self, Action::Adopt { .. } | Action::Forget { .. }) }
}

pub fn depth(path: &str) -> usize { path.matches('/').count() }
pub fn parent(path: &str) -> &str { path.rfind('/').map(|i| &path[..i]).unwrap_or("") }
pub fn file_name(path: &str) -> &str { path.rsplit('/').next().unwrap_or(path) }
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else if name.is_empty() { dir.to_string() } else { format!("{dir}/{name}") }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn joining_nothing_to_a_folder_gives_the_folder_itself() {
        // A file at the top of a backup folder has the parent "": its folder is the prefix, not "prefix/" (which would name a folder "").
        assert_eq!(join("Computer backups/pc/docs", ""), "Computer backups/pc/docs");
        assert_eq!(file_name(&join("Computer backups/pc/docs", "")), "docs");
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("x", "a"), "x/a");
    }
}
