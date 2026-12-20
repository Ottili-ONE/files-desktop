//! The decision of a sync run, as a pure function: given what both sides looked like at the last sync (`base`) and what
//! they look like now (`local`, `remote`), say what to do. No disk, no network: every rule here has a unit test.
//!
//! The rules in one breath: a change on one side only is carried over; a change on both sides that ends in the same
//! bytes is no conflict; a change on both sides that differs keeps BOTH versions; a deletion never wins over a change
//! (the edited side is kept and comes back); a folder is only deleted when everything in it is deleted too.
use crate::ignore::{name_ok_on, Os};
use crate::model::*;
use std::collections::{BTreeSet, HashMap, HashSet};

pub struct Inputs<'a> {
    pub mode: Mode,
    pub os: Os,
    pub base: &'a HashMap<String, Base>,
    pub local: &'a HashMap<String, Local>,
    pub remote: &'a HashMap<String, Remote>,
    /// 0 = no limit.
    pub max_file_bytes: u64,
}

pub fn plan(i: &Inputs) -> Vec<Action> {
    let mut actions: Vec<Action> = Vec::new();
    let mut deleted_local: HashSet<String> = HashSet::new();
    let mut deleted_remote: HashSet<String> = HashSet::new();
    let mut handled: HashSet<String> = HashSet::new();

    let paths: BTreeSet<&String> = i.base.keys().chain(i.local.keys()).chain(i.remote.keys()).collect();

    // ---- moves: a file that vanished here and a new file with the same bytes appeared (never for empty files)
    if true {
        let mut gone: HashMap<&str, Vec<&String>> = HashMap::new();
        let mut fresh: HashMap<&str, Vec<&String>> = HashMap::new();
        for p in &paths {
            let (b, l, r) = (i.base.get(*p), i.local.get(*p), i.remote.get(*p));
            if let (Some(b), None, Some(r)) = (b, l, r) {
                if b.kind == Kind::File && r.kind == Kind::File && r.digest == b.remote_digest && b.size > 0 { gone.entry(b.local_digest.as_str()).or_default().push(p); }
            }
            if let (None, Some(l), None) = (b, l, r) {
                if l.kind == Kind::File && l.size > 0 && name_ok_on(i.os, file_name(p)) { fresh.entry(l.digest.as_str()).or_default().push(p); }
            }
        }
        for (digest, from) in &gone {
            if let (1, Some(to)) = (from.len(), fresh.get(digest)) {
                if to.len() == 1 && !matches!(i.mode, Mode::UploadOnly { keep_deleted: true }) {
                    let id = i.base[from[0]].remote_id.clone();
                    actions.push(Action::MoveRemote { from: from[0].clone(), to: to[0].clone(), id });
                    handled.insert(from[0].clone());
                    handled.insert(to[0].clone());
                }
            }
        }
    }

    // ---- files
    for p in &paths {
        if handled.contains(*p) { continue; }
        let (b, l, r) = (i.base.get(*p), i.local.get(*p), i.remote.get(*p));
        let is_dir = [b.map(|x| x.kind), l.map(|x| x.kind), r.map(|x| x.kind)].iter().flatten().any(|k| *k == Kind::Dir);
        if is_dir { continue; }
        if let Some(a) = plan_file(i, p, b, l, r, &mut deleted_local, &mut deleted_remote) { actions.push(a); }
    }

    // ---- folders, deepest first, so a parent sees what happened to its children
    let mut dirs: Vec<&String> = paths.iter().copied().filter(|p| {
        [i.base.get(*p).map(|x| x.kind), i.local.get(*p).map(|x| x.kind), i.remote.get(*p).map(|x| x.kind)].iter().flatten().any(|k| *k == Kind::Dir)
    }).collect();
    dirs.sort_by_key(|p| std::cmp::Reverse(depth(p)));
    for p in dirs {
        if let Some(a) = plan_dir(i, p, &mut deleted_local, &mut deleted_remote) { actions.push(a); }
    }

    order(actions)
}

fn kind_conflict(l: Option<&Local>, r: Option<&Remote>) -> bool {
    matches!((l, r), (Some(l), Some(r)) if l.kind != r.kind)
}

fn plan_file(i: &Inputs, p: &str, b: Option<&Base>, l: Option<&Local>, r: Option<&Remote>, del_local: &mut HashSet<String>, del_remote: &mut HashSet<String>) -> Option<Action> {
    let path = p.to_string();
    let backup = matches!(i.mode, Mode::UploadOnly { .. });
    let keep_deleted = matches!(i.mode, Mode::UploadOnly { keep_deleted: true });
    if kind_conflict(l, r) { return Some(Action::Skip { path, reason: SkipReason::KindMismatch }); }
    if let Some(l) = l {
        if l.size == 0 && l.kind == Kind::File { return Some(Action::Skip { path, reason: SkipReason::Empty }); }
        if i.max_file_bytes > 0 && l.size > i.max_file_bytes { return Some(Action::Skip { path, reason: SkipReason::TooLarge }); }
    }
    let name_bad = !name_ok_on(i.os, file_name(p));

    let lc = |b: &Base, l: &Local| l.digest != b.local_digest;
    let rc = |b: &Base, r: &Remote| r.digest != b.remote_digest || r.version != b.remote_version;

    match (b, l, r) {
        (None, None, None) => None,
        // new on this computer
        (None, Some(_), None) => Some(Action::Upload { path, existing: None }),
        // new on the server
        (None, None, Some(r)) => {
            if backup { return None; }
            if name_bad { return Some(Action::Skip { path, reason: SkipReason::InvalidLocalName }); }
            Some(Action::Download { path, remote: r.clone() })
        }
        // both new
        (None, Some(l), Some(r)) => {
            if l.digest == r.digest { Some(Action::Adopt { path }) }
            else if backup { Some(Action::Upload { path, existing: Some((r.id.clone(), r.version)) }) }
            else { Some(Action::Conflict { path, remote: r.clone() }) }
        }
        // gone from both sides
        (Some(_), None, None) => Some(Action::Forget { path }),
        // deleted on this computer
        (Some(b), None, Some(r)) => {
            if backup {
                if keep_deleted { return Some(Action::Forget { path }); }
                del_remote.insert(path.clone());
                return Some(Action::DeleteRemote { path, id: r.id.clone(), kind: Kind::File });
            }
            if rc(b, r) { if name_bad { Some(Action::Skip { path, reason: SkipReason::InvalidLocalName }) } else { Some(Action::Download { path, remote: r.clone() }) } }
            else { del_remote.insert(path.clone()); Some(Action::DeleteRemote { path, id: r.id.clone(), kind: Kind::File }) }
        }
        // deleted on the server
        (Some(b), Some(l), None) => {
            if backup { return Some(Action::Upload { path, existing: None }); }
            if lc(b, l) { Some(Action::Upload { path, existing: None }) }
            else { del_local.insert(path.clone()); Some(Action::DeleteLocal { path, kind: Kind::File }) }
        }
        // present everywhere
        (Some(b), Some(l), Some(r)) => {
            let (lch, rch) = (lc(b, l), rc(b, r));
            match (lch, rch) {
                (false, false) => None,
                (true, false) => Some(Action::Upload { path, existing: Some((r.id.clone(), r.version)) }),
                (false, true) => {
                    if backup { Some(Action::Upload { path, existing: Some((r.id.clone(), r.version)) }) }
                    else if l.digest == r.digest { Some(Action::Adopt { path }) }
                    else if name_bad { Some(Action::Skip { path, reason: SkipReason::InvalidLocalName }) }
                    else { Some(Action::Download { path, remote: r.clone() }) }
                }
                (true, true) => {
                    if l.digest == r.digest { Some(Action::Adopt { path }) }
                    else if backup { Some(Action::Upload { path, existing: Some((r.id.clone(), r.version)) }) }
                    else { Some(Action::Conflict { path, remote: r.clone() }) }
                }
            }
        }
    }
}

fn plan_dir(i: &Inputs, p: &str, del_local: &mut HashSet<String>, del_remote: &mut HashSet<String>) -> Option<Action> {
    let path = p.to_string();
    let (b, l, r) = (i.base.get(p), i.local.get(p), i.remote.get(p));
    let backup = matches!(i.mode, Mode::UploadOnly { .. });
    let keep_deleted = matches!(i.mode, Mode::UploadOnly { keep_deleted: true });
    if kind_conflict(l, r) { return Some(Action::Skip { path, reason: SkipReason::KindMismatch }); }
    let prefix = format!("{p}/");
    let all_local_deleted = || i.local.keys().filter(|k| k.starts_with(&prefix)).all(|k| del_local.contains(k));
    let all_remote_deleted = || i.remote.keys().filter(|k| k.starts_with(&prefix)).all(|k| del_remote.contains(k));
    let name_bad = !name_ok_on(i.os, file_name(p));

    match (b, l, r) {
        (_, Some(_), Some(_)) => if b.is_none() { Some(Action::Adopt { path }) } else { None },
        (None, Some(_), None) => Some(Action::MkdirRemote { path }),
        (None, None, Some(_)) => if backup { None } else if name_bad { Some(Action::Skip { path, reason: SkipReason::InvalidLocalName }) } else { Some(Action::MkdirLocal { path }) },
        (None, None, None) => None,
        (Some(_), None, None) => Some(Action::Forget { path }),
        // the folder was removed on the server
        (Some(_), Some(_), None) => {
            if backup { return Some(Action::MkdirRemote { path }); }
            if all_local_deleted() { del_local.insert(path.clone()); Some(Action::DeleteLocal { path, kind: Kind::Dir }) } else { Some(Action::MkdirRemote { path }) }
        }
        // the folder was removed on this computer
        (Some(_), None, Some(r)) => {
            if backup {
                if keep_deleted { return Some(Action::Forget { path }); }
                return if all_remote_deleted() { del_remote.insert(path.clone()); Some(Action::DeleteRemote { path, id: r.id.clone(), kind: Kind::Dir }) } else { Some(Action::Forget { path }) };
            }
            if all_remote_deleted() { del_remote.insert(path.clone()); Some(Action::DeleteRemote { path, id: r.id.clone(), kind: Kind::Dir }) }
            else if name_bad { Some(Action::Skip { path, reason: SkipReason::InvalidLocalName }) }
            else { Some(Action::MkdirLocal { path }) }
        }
    }
}

/// Folders before the things in them, transfers in the middle, deletions last (files before their folders).
fn order(mut a: Vec<Action>) -> Vec<Action> {
    fn phase(x: &Action) -> (u8, i64) {
        match x {
            Action::MkdirLocal { path } | Action::MkdirRemote { path } => (0, depth(path) as i64),
            Action::MoveRemote { .. } => (1, 0),
            Action::DeleteLocal { path, kind } | Action::DeleteRemote { path, kind, .. } => (if *kind == Kind::File { 3 } else { 4 }, -(depth(path) as i64)),
            _ => (2, 0),
        }
    }
    a.sort_by(|x, y| phase(x).cmp(&phase(y)).then_with(|| x.path().cmp(y.path())));
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "sha256:aa"; const B: &str = "sha256:bb"; const C: &str = "sha256:cc";
    fn base(d_local: &str, d_remote: &str, v: i64) -> Base { Base { kind: Kind::File, remote_id: "fi".into(), remote_version: v, remote_digest: d_remote.into(), local_digest: d_local.into(), size: 5, mtime_ns: 1 } }
    fn loc(d: &str) -> Local { Local { kind: Kind::File, size: 5, mtime_ns: 2, digest: d.into() } }
    fn rem(d: &str, v: i64) -> Remote { Remote { kind: Kind::File, id: "fi".into(), version: v, digest: d.into(), size: 5 } }
    fn dbase() -> Base { Base { kind: Kind::Dir, remote_id: "fo".into(), remote_version: 0, remote_digest: String::new(), local_digest: String::new(), size: 0, mtime_ns: 0 } }
    fn dloc() -> Local { Local { kind: Kind::Dir, size: 0, mtime_ns: 0, digest: String::new() } }
    fn drem() -> Remote { Remote { kind: Kind::Dir, id: "fo".into(), version: 0, digest: String::new(), size: 0 } }

    fn run(mode: Mode, b: &[(&str, Base)], l: &[(&str, Local)], r: &[(&str, Remote)]) -> Vec<Action> {
        let b: HashMap<String, Base> = b.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let l: HashMap<String, Local> = l.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let r: HashMap<String, Remote> = r.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        plan(&Inputs { mode, os: Os::Linux, base: &b, local: &l, remote: &r, max_file_bytes: 0 })
    }
    fn two(b: &[(&str, Base)], l: &[(&str, Local)], r: &[(&str, Remote)]) -> Vec<Action> { run(Mode::TwoWay, b, l, r) }
    fn kinds(a: &[Action]) -> Vec<String> {
        a.iter().map(|x| match x {
            Action::MkdirLocal { path } => format!("mkdir-local {path}"), Action::MkdirRemote { path } => format!("mkdir-remote {path}"),
            Action::Download { path, .. } => format!("download {path}"),
            Action::Upload { path, existing: None } => format!("upload {path}"), Action::Upload { path, existing: Some((_, v)) } => format!("upload {path} over v{v}"),
            Action::DeleteLocal { path, .. } => format!("delete-local {path}"), Action::DeleteRemote { path, .. } => format!("delete-remote {path}"),
            Action::MoveRemote { from, to, .. } => format!("move {from} -> {to}"), Action::Conflict { path, .. } => format!("conflict {path}"),
            Action::Adopt { path } => format!("adopt {path}"), Action::Forget { path } => format!("forget {path}"), Action::Skip { path, reason } => format!("skip {path} {}", reason.code()),
        }).collect()
    }

    #[test]
    fn nothing_changed_means_nothing_to_do() {
        assert!(two(&[("a", base(A, A, 1))], &[("a", loc(A))], &[("a", rem(A, 1))]).is_empty());
    }
    #[test]
    fn new_files_go_to_the_other_side() {
        assert_eq!(kinds(&two(&[], &[("a", loc(A))], &[])), ["upload a"]);
        assert_eq!(kinds(&two(&[], &[], &[("a", rem(A, 1))])), ["download a"]);
    }
    #[test]
    fn a_change_on_one_side_is_carried_over() {
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[("a", loc(B))], &[("a", rem(A, 1))])), ["upload a over v1"]);
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[("a", loc(A))], &[("a", rem(B, 2))])), ["download a"]);
    }
    #[test]
    fn the_same_change_on_both_sides_is_no_conflict() {
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[("a", loc(B))], &[("a", rem(B, 2))])), ["adopt a"]);
        assert_eq!(kinds(&two(&[], &[("a", loc(B))], &[("a", rem(B, 1))])), ["adopt a"]);
    }
    #[test]
    fn different_changes_on_both_sides_keep_both() {
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[("a", loc(B))], &[("a", rem(C, 2))])), ["conflict a"]);
        assert_eq!(kinds(&two(&[], &[("a", loc(B))], &[("a", rem(C, 1))])), ["conflict a"]);
    }
    #[test]
    fn a_deletion_never_beats_a_change() {
        // deleted here, edited there: the edit comes back
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[], &[("a", rem(B, 2))])), ["download a"]);
        // deleted there, edited here: the edit is sent again
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[("a", loc(B))], &[])), ["upload a"]);
    }
    #[test]
    fn an_unchanged_file_follows_a_deletion() {
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[], &[("a", rem(A, 1))])), ["delete-remote a"]);
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[("a", loc(A))], &[])), ["delete-local a"]);
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[], &[])), ["forget a"]);
    }
    #[test]
    fn a_new_version_with_the_same_bytes_counts_as_changed_on_the_server() {
        // the server's version moved (same bytes re-uploaded) and the file was deleted here: do not delete the newer version
        assert_eq!(kinds(&two(&[("a", base(A, A, 1))], &[], &[("a", rem(A, 2))])), ["download a"]);
    }
    #[test]
    fn a_rename_is_a_move_not_an_upload() {
        let a = two(&[("old.txt", base(A, A, 1))], &[("new.txt", loc(A))], &[("old.txt", rem(A, 1))]);
        assert_eq!(kinds(&a), ["move old.txt -> new.txt"]);
        // two identical new files: not clear which one is the move, so no move
        let a = two(&[("old.txt", base(A, A, 1))], &[("n1.txt", loc(A)), ("n2.txt", loc(A))], &[("old.txt", rem(A, 1))]);
        assert!(!kinds(&a).iter().any(|k| k.starts_with("move")));
    }
    #[test]
    fn empty_files_and_too_large_files_are_skipped_with_a_reason() {
        let mut e = loc(A); e.size = 0;
        assert_eq!(kinds(&two(&[], &[("e", e)], &[])), ["skip e empty"]);
        let mut big = loc(A); big.size = 11 * 1024 * 1024;
        let b = HashMap::new(); let mut l = HashMap::new(); l.insert("big".to_string(), big); let r = HashMap::new();
        let a = plan(&Inputs { mode: Mode::TwoWay, os: Os::Linux, base: &b, local: &l, remote: &r, max_file_bytes: 10 * 1024 * 1024 });
        assert_eq!(kinds(&a), ["skip big too_large"]);
    }
    #[test]
    fn a_name_this_system_cannot_hold_is_skipped_not_failed() {
        let r: HashMap<String, Remote> = [("what?.txt".to_string(), rem(A, 1))].into();
        let a = plan(&Inputs { mode: Mode::TwoWay, os: Os::Windows, base: &HashMap::new(), local: &HashMap::new(), remote: &r, max_file_bytes: 0 });
        assert_eq!(kinds(&a), ["skip what?.txt invalid_name"]);
    }
    #[test]
    fn a_file_and_a_folder_with_the_same_name_are_left_alone() {
        assert_eq!(kinds(&two(&[], &[("x", loc(A))], &[("x", drem())])), ["skip x kind_mismatch"]);
    }

    #[test]
    fn folders_are_made_before_their_files_and_deleted_after() {
        let a = two(&[], &[("d", dloc()), ("d/f", loc(A))], &[]);
        assert_eq!(kinds(&a), ["mkdir-remote d", "upload d/f"]);
        let a = two(&[("d", dbase()), ("d/f", base(A, A, 1))], &[], &[("d", drem()), ("d/f", rem(A, 1))]);
        assert_eq!(kinds(&a), ["delete-remote d/f", "delete-remote d"]);
    }
    #[test]
    fn a_folder_with_something_new_inside_is_not_deleted() {
        // deleted on the server, but a new file was added here meanwhile: keep the folder, the file goes up again
        let a = two(&[("d", dbase())], &[("d", dloc()), ("d/new", loc(A))], &[]);
        assert_eq!(kinds(&a), ["mkdir-remote d", "upload d/new"]);
        // deleted here, but a new file arrived on the server meanwhile: the folder comes back with it
        let a = two(&[("d", dbase())], &[], &[("d", drem()), ("d/new", rem(A, 1))]);
        assert_eq!(kinds(&a), ["mkdir-local d", "download d/new"]);
    }
    #[test]
    fn nested_folders_deleted_on_the_server_are_removed_here_deepest_first() {
        let a = two(&[("d", dbase()), ("d/e", dbase()), ("d/e/f", base(A, A, 1))], &[("d", dloc()), ("d/e", dloc()), ("d/e/f", loc(A))], &[]);
        assert_eq!(kinds(&a), ["delete-local d/e/f", "delete-local d/e", "delete-local d"]);
    }

    #[test]
    fn a_backup_never_downloads_and_ignores_what_only_the_server_has() {
        let m = Mode::UploadOnly { keep_deleted: true };
        assert!(run(m, &[], &[], &[("only-remote", rem(A, 1))]).is_empty());
        assert!(run(m, &[], &[], &[("d", drem())]).is_empty());
    }
    #[test]
    fn a_backup_keeps_deleted_files_when_asked_and_removes_them_otherwise() {
        let b = [("a", base(A, A, 1))]; let r = [("a", rem(A, 1))];
        assert_eq!(kinds(&run(Mode::UploadOnly { keep_deleted: true }, &b, &[], &r)), ["forget a"]);
        assert_eq!(kinds(&run(Mode::UploadOnly { keep_deleted: false }, &b, &[], &r)), ["delete-remote a"]);
    }
    #[test]
    fn a_backup_restores_what_was_changed_or_removed_on_the_server() {
        let m = Mode::UploadOnly { keep_deleted: true };
        // someone edited the backup copy: the computer's file is the truth and goes up again as a new version
        assert_eq!(kinds(&run(m, &[("a", base(A, A, 1))], &[("a", loc(A))], &[("a", rem(B, 2))])), ["upload a over v2"]);
        // someone removed it from the backup
        assert_eq!(kinds(&run(m, &[("a", base(A, A, 1))], &[("a", loc(A))], &[])), ["upload a"]);
        // edited here: new version
        assert_eq!(kinds(&run(m, &[("a", base(A, A, 1))], &[("a", loc(B))], &[("a", rem(A, 1))])), ["upload a over v1"]);
        // both differ: the computer wins, no conflict copy
        assert_eq!(kinds(&run(m, &[], &[("a", loc(B))], &[("a", rem(C, 3))])), ["upload a over v3"]);
    }
    #[test]
    fn a_backup_does_not_turn_a_rename_into_a_server_move_when_deleted_files_are_kept() {
        let m = Mode::UploadOnly { keep_deleted: true };
        let a = run(m, &[("old", base(A, A, 1))], &[("new", loc(A))], &[("old", rem(A, 1))]);
        assert_eq!(kinds(&a), ["upload new", "forget old"]);
    }
}
