//! Turns the state of the sync worker into what the windows and the tray show. No window code here, so the
//! same functions feed the real windows and the design screenshots.
use crate::{FileRow, NoticeRow, PanelWindow};
use ottili_files_core::api::Quota;
use ottili_files_core::daemon::{FileNow, FileState, FileWork, Status};
use ottili_files_core::fmt;
use ottili_files_core::i18n::Lang;
use ottili_files_core::store::ActivityItem;
use slint::{ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};

/// How many lines the list of the window has at most.
const RECENT: usize = 20;
/// A conflict is pointed out for this long, unless it was seen before.
const CONFLICT_NEWS: i64 = 7 * 86400;

#[derive(Clone, Debug)]
pub struct Model {
    pub status: Status,
    pub held: usize,
    pub quota: Option<Quota>,
    pub activity: Vec<ActivityItem>,
    /// What is not done yet, and how many more there are than are named.
    pub files: Vec<FileNow>,
    pub more: usize,
    /// The mirrored folder.
    pub root: PathBuf,
    /// Unix seconds at which a pause ends by itself.
    pub paused_until: Option<i64>,
    /// Conflicts up to this activity id were seen.
    pub conflicts_seen: i64,
    /// Backups were switched off because another account signed in.
    pub backup_switched_off: bool,
}

impl Default for Model {
    fn default() -> Self {
        Model { status: Status::Idle { last_sync: None }, held: 0, quota: None, activity: vec![], files: vec![], more: 0, root: PathBuf::new(), paused_until: None, conflicts_seen: 0, backup_switched_off: false }
    }
}

/// How the state looks: its colour, its sign and the words next to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Headline {
    /// ok | busy | warn | off
    pub state: &'static str,
    /// ok | sync | pause | offline | user | alert | disk
    pub face: &'static str,
    pub headline: String,
    pub subline: String,
    /// 0..1, or -1 when there is nothing to measure.
    pub progress: f32,
}

fn said(state: &'static str, face: &'static str, headline: String, subline: String) -> Headline { Headline { state, face, headline, subline, progress: -1.0 } }

fn clock(at: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(at, 0).single().map(|t| t.format("%H:%M").to_string()).unwrap_or_default()
}

pub fn headline(status: &Status, paused_until: Option<i64>, lang: &Lang, now: i64) -> Headline {
    match status {
        Status::Idle { last_sync } => said("ok", "ok", lang.t("status_ok"), match last_sync {
            Some(t) => lang.tf("status_last_sync", &[("time", &fmt::ago(lang, *t, now))]),
            None => lang.t("status_never"),
        }),
        Status::Syncing { done, total, current } => Headline {
            progress: if *total > 0 { *done as f32 / *total as f32 } else { -1.0 },
            ..said("busy", "sync",
                if *total > 0 { lang.tf("status_syncing_n", &[("done", &(done + 1).min(*total).to_string()), ("total", &total.to_string())]) } else { lang.t("status_syncing") },
                split(current).0.to_string())
        },
        Status::Paused => said("off", "pause", lang.t("status_paused"), match paused_until {
            Some(until) => lang.tf("status_paused_until", &[("time", &clock(until))]),
            None => lang.t("status_paused_sub"),
        }),
        Status::Offline => said("warn", "offline", lang.t("status_offline"), lang.t("status_offline_sub")),
        Status::DiskFull => said("warn", "disk", lang.t("status_disk_full"), lang.t("status_disk_full_sub")),
        Status::SignedOut => said("warn", "user", lang.t("status_signed_out"), lang.t("err_session_ended")),
        // The detail is the key of a text, or already a sentence; a sentence has no translation and stays.
        // (What the card below says in full is not said twice.)
        Status::Attention { detail } => said("warn", "alert", lang.t("status_attention"), if detail.is_empty() || detail == "why_quota" { String::new() } else { lang.t(detail) }),
    }
}

/// The account line of the settings window. Signed in, it shows this computer's name as the
/// server knows it, so a rename is visible right away; signed out, it must not claim a session
/// that is not there.
pub fn account_line(signed_in: bool, shown: &str, lang: &Lang) -> String {
    if signed_in { format!("{} · {}", lang.t("account_signed_in"), shown) } else { lang.t("account_signed_out") }
}

/// The name of a file and the folder it is in.
pub fn split(path: &str) -> (&str, &str) { path.rsplit_once(['/', '\\']).map_or((path, ""), |(folder, name)| (name, folder)) }

/// Which sign a file has.
pub fn kind_of(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "pages" => "document",
        "pdf" => "pdf",
        "xls" | "xlsx" | "ods" | "csv" | "numbers" => "sheet",
        "ppt" | "pptx" | "odp" | "key" => "slides",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "svg" | "bmp" | "tif" | "tiff" => "image",
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" => "video",
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" => "audio",
        "zip" | "tar" | "gz" | "7z" | "rar" | "xz" => "archive",
        "rs" | "js" | "mjs" | "ts" | "py" | "java" | "c" | "cpp" | "h" | "html" | "css" | "json" | "toml" | "yaml" | "yml" | "sh" => "code",
        _ => "other",
    }
}

/// Where a path of the lists is on this computer. Backups name theirs in full, the mirror from its folder.
pub fn local_of(root: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    // A path with a root of its own wins over ours (on Windows one without a drive letter keeps ours).
    if p.has_root() || p.is_absolute() { return root.join(p); }
    // Piece by piece, so that the result has this system's separator throughout: Explorer wants that.
    let mut at = root.to_path_buf();
    at.extend(path.split('/').filter(|part| !part.is_empty()));
    at
}

fn row(name: &str, detail: Vec<String>, kind: &str, mark: &str, root: &Path, path: &str) -> FileRow {
    let detail = detail.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
    let local = local_of(root, path);
    FileRow {
        name: name.into(), detail: detail.into(), kind: kind.into(), mark: mark.into(), progress: -1.0, ok: true,
        path: local.to_string_lossy().into_owned().into(), openable: mark != "gone",
    }
}

pub fn file_rows(files: &[FileNow], root: &Path, lang: &Lang) -> Vec<FileRow> {
    files.iter().map(|one| {
        let (name, folder) = split(&one.path);
        let work = match one.work { FileWork::Upload => "upload", FileWork::Download => "download", FileWork::Check => "check", FileWork::Change => "change" };
        let kind = if local_of(root, &one.path).is_dir() { "folder" } else { kind_of(name) };
        let mut parts = vec![];
        let (mut progress, mut ok, mut mark) = (-1.0, true, "wait");
        match &one.state {
            FileState::Waiting => parts.push(lang.t(&format!("file_wait_{work}"))),
            FileState::Running { done, total } => {
                mark = "busy";
                parts.push(lang.t(&format!("file_run_{work}")));
                if *total > 0 {
                    parts.push(lang.tf("file_bytes", &[("done", &fmt::size(lang, *done)), ("total", &fmt::size(lang, *total))]));
                    progress = fmt::fraction(*done, *total);
                }
            }
            FileState::Failed(why) => { mark = "error"; parts.push(lang.t(why)); ok = false; }
        }
        // Why something failed matters more than where it is.
        if ok { parts.push(split(folder).0.to_string()); }
        FileRow { progress, ok, ..row(name, parts, kind, mark, root, &one.path) }
    }).collect()
}

/// The short reason behind a skipped file or an error, in words; empty when we have none worth showing.
fn reason(kind: &str, detail: &str, lang: &Lang) -> String {
    match kind {
        "skipped" => { let key = format!("skip_{detail}"); let t = lang.t(&key); if t == key { String::new() } else { t } }
        // Errors arrive either as the short code the engine emitted ("http_500") or as the full
        // message the store kept ("the server refused (500 …)"). Codes are for logs, not for
        // people: translate the known ones, hide the bare ones, and show real sentences.
        "error" => {
            let known = match detail {
                "session_ended" | "not_signed_in" => Some("err_session_ended"),
                "offline" => Some("err_offline"),
                "digest_mismatch" => Some("err_digest"),
                _ => None,
            };
            if let Some(key) = known { return lang.t(key); }
            let detail = detail.trim();
            let reads_like_a_message = detail.chars().any(|c| c.is_whitespace() || c == '(' || c == ':');
            if detail.is_empty() || !reads_like_a_message { return String::new(); }
            const LIMIT: usize = 110;
            if detail.chars().count() <= LIMIT { return detail.to_string(); }
            let head: String = detail.chars().take(LIMIT).collect();
            format!("{head}…")
        }
        _ => String::new(),
    }
}

/// The last things that happened, each file once.
pub fn activity_rows(items: &[ActivityItem], root: &Path, lang: &Lang, now: i64) -> Vec<FileRow> {
    let mut seen = std::collections::HashSet::new();
    items.iter().filter(|a| seen.insert(a.path.clone())).take(RECENT).map(|a| {
        let (name, folder) = split(&a.path);
        let (key, mark) = match a.kind.as_str() {
            "uploaded" => ("act_uploaded", "ok"),
            "downloaded" => ("act_downloaded", "ok"),
            "deleted-local" => ("act_deleted_local", "gone"),
            "deleted-remote" => ("act_deleted_remote", "gone"),
            "moved" => ("act_moved", "ok"),
            "conflict" => ("act_conflict", "conflict"),
            "folder" => ("act_folder", "ok"),
            "error" => ("act_error", "error"),
            "skipped" => ("act_skipped", "gone"),
            "held" => ("act_held", "conflict"),
            "retry" => ("act_retry", "wait"),
            _ => ("", ""),
        };
        let kind = if a.kind == "folder" { "folder" } else { kind_of(name) };
        let mut parts = vec![if key.is_empty() { String::new() } else { lang.t(key) }];
        parts.push(reason(&a.kind, &a.detail, lang));
        if a.ok && a.kind != "conflict" { parts.push(split(folder).0.to_string()); }
        parts.push(fmt::ago(lang, a.at, now));
        let mut out = row(name, parts, kind, mark, root, &a.path);
        out.ok = a.ok;
        // A skipped or failed file is still where it was.
        if a.kind == "skipped" { out.openable = true; }
        out
    }).collect()
}

fn notice(id: &str, tone: &str, title: String, body: String, primary: String, secondary: String) -> NoticeRow {
    NoticeRow { id: id.into(), tone: tone.into(), title: title.into(), body: body.into(), primary: primary.into(), secondary: secondary.into() }
}

/// What a person has to look at, the most pressing first.
pub fn notices(m: &Model, lang: &Lang, now: i64) -> Vec<NoticeRow> {
    if m.status == Status::SignedOut { return vec![]; }
    let mut all = vec![];
    if m.held > 0 {
        all.push(notice("held", "warn", lang.tf("status_held", &[("count", &m.held.to_string())]), lang.t("held_body"), lang.t("action_keep_files"), lang.t("action_confirm_deletions")));
    }
    if matches!(&m.status, Status::Attention { detail } if detail == "why_folder_missing" || detail == "why_folder_changed") {
        all.push(notice("folder", "danger", lang.t("folder_notice_title"), lang.t("folder_notice_body"), lang.t("action_settings"), String::new()));
    }
    let failed: Vec<&'static str> = m.files.iter().filter_map(|f| match f.state { FileState::Failed(why) => Some(why), _ => None }).collect();
    if failed.contains(&"why_quota") {
        all.push(notice("quota", "danger", lang.t("why_quota"), lang.t("quota_body"), lang.t("action_manage_space"), String::new()));
    }
    let others = failed.iter().filter(|why| **why != "why_quota").count();
    if others > 0 {
        let title = if others == 1 { lang.t("errors_one") } else { lang.tf("errors_many", &[("count", &others.to_string())]) };
        all.push(notice("errors", "danger", title, lang.t("errors_body"), String::new(), String::new()));
    }
    if m.backup_switched_off {
        all.push(notice("backup-account", "warn", lang.t("backup_off_title"), lang.t("backup_off_body"), lang.t("action_view_backup"), lang.t("action_dismiss")));
    }
    if let Some(c) = m.activity.iter().find(|a| a.kind == "conflict" && a.id > m.conflicts_seen && now - a.at < CONFLICT_NEWS) {
        let (name, _) = split(&c.path);
        let body = if c.detail.is_empty() { String::new() } else { lang.tf("conflict_body", &[("name", &c.detail)]) };
        all.push(notice(&format!("conflict:{}", c.id), "info", lang.tf("notify_conflict", &[("name", name)]), body, lang.t("action_show_in_folder"), lang.t("action_dismiss")));
    }
    all.truncate(2);
    all
}

pub fn fill_panel(w: &PanelWindow, m: &Model, lang: &Lang, staging: bool, now: i64) {
    let h = headline(&m.status, m.paused_until, lang, now);
    let signed_out = m.status == Status::SignedOut;
    w.set_staging(staging);
    w.set_state(h.state.into());
    w.set_face(h.face.into());
    w.set_headline(h.headline.into());
    w.set_subline(h.subline.into());
    w.set_progress(h.progress);
    w.set_paused(m.status == Status::Paused);
    w.set_signed_out(signed_out);
    w.set_held(m.held as i32);
    w.set_notices(ModelRc::new(VecModel::from(notices(m, lang, now))));
    // Signed out, nothing is on its way, and the names are nobody's business.
    let (files, activity) = if signed_out { (vec![], vec![]) } else { (file_rows(&m.files, &m.root, lang), activity_rows(&m.activity, &m.root, lang, now)) };
    w.set_files(ModelRc::new(VecModel::from(files)));
    w.set_activity(ModelRc::new(VecModel::from(activity)));
    w.set_files_more(if m.more > 0 && !signed_out { lang.tf("files_more", &[("count", &m.more.to_string())]).into() } else { SharedString::new() });
    match m.quota.as_ref().filter(|_| !signed_out).and_then(|q| fmt::quota_line(q, lang)) {
        Some((text, fraction)) => { w.set_has_quota(true); w.set_quota_text(text.into()); w.set_quota_fraction(fraction); }
        None => w.set_has_quota(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn en() -> Lang { Lang::from_setting("en") }
    fn head(status: Status, now: i64) -> Headline { headline(&status, None, &en(), now) }

    #[test]
    fn idle_says_when_it_last_synced() {
        let h = head(Status::Idle { last_sync: Some(1000) }, 1000 + 300);
        assert_eq!((h.state, h.headline.as_str(), h.subline.as_str()), ("ok", "Everything is up to date", "Last synced 5 min ago"));
        assert_eq!(head(Status::Idle { last_sync: None }, 0).subline, "Not synced yet");
    }

    #[test]
    fn syncing_counts_from_one_and_shows_a_bar_only_with_a_total() {
        let h = head(Status::Syncing { done: 2, total: 10, current: "a/b.txt".into() }, 0);
        assert_eq!((h.headline.as_str(), h.subline.as_str()), ("Syncing 3 of 10", "b.txt"));
        assert!((h.progress - 0.2).abs() < 1e-6);
        assert_eq!(head(Status::Syncing { done: 0, total: 0, current: String::new() }, 0).progress, -1.0);
    }

    #[test]
    fn problems_use_the_warning_colour_and_pause_is_neutral() {
        assert_eq!(head(Status::Offline, 0).state, "warn");
        assert_eq!(head(Status::SignedOut, 0).state, "warn");
        assert_eq!(head(Status::Paused, 0).state, "off");
        assert!(headline(&Status::Paused, Some(0), &en(), 0).subline.contains("by itself"));
    }

    #[test]
    fn unfinished_files_say_what_happens_to_them_and_why_not() {
        let now = |work, state| FileNow { path: "Private/Reports/plan.pdf".into(), work, state };
        let rows = file_rows(&[
            now(FileWork::Upload, FileState::Running { done: 1_000_000, total: 4_000_000 }),
            now(FileWork::Download, FileState::Waiting),
            now(FileWork::Upload, FileState::Failed("why_quota")),
        ], Path::new("/home/a/Files"), &en());
        assert_eq!((rows[0].name.as_str(), rows[0].detail.as_str(), rows[0].kind.as_str(), rows[0].mark.as_str()), ("plan.pdf", "Uploading · 1.0 MB of 4.0 MB · Reports", "pdf", "busy"));
        assert!((rows[0].progress - 0.25).abs() < 1e-6 && rows[0].ok);
        let inside = ["Private", "Reports", "plan.pdf"].join(std::path::MAIN_SEPARATOR_STR);
        assert!(rows[0].path.ends_with(&inside) && rows[0].path.starts_with("/home/a/Files"), "one kind of separator: {}", rows[0].path);
        assert_eq!((rows[1].detail.as_str(), rows[1].progress), ("Waiting to download · Reports", -1.0));
        assert_eq!((rows[2].detail.as_str(), rows[2].ok, rows[2].mark.as_str()), ("Your Ottili Files storage is full", false, "error"));
    }

    fn item(id: i64, kind: &str, path: &str, detail: &str, ok: bool, at: i64) -> ActivityItem { ActivityItem { id, at, kind: kind.into(), path: path.into(), detail: detail.into(), ok } }

    #[test]
    fn a_conflict_is_pointed_out_until_it_was_seen() {
        let mut m = Model { activity: vec![item(7, "conflict", "Private/a.txt", "a (conflict copy, Laptop).txt", true, 1000)], ..Model::default() };
        let all = notices(&m, &en(), 1000);
        assert_eq!(all[0].title.as_str(), "“a.txt” was changed in two places. Both versions are kept.");
        assert_eq!(all[0].body.as_str(), "Your version is now called “a (conflict copy, Laptop).txt” and lies in the same folder.");
        m.conflicts_seen = 7;
        assert!(notices(&m, &en(), 1000).is_empty());
    }

    #[test]
    fn nothing_of_the_account_is_shown_when_signed_out() {
        let m = Model { status: Status::SignedOut, held: 9, activity: vec![item(1, "conflict", "x", "y", true, 0)], ..Model::default() };
        assert!(notices(&m, &en(), 0).is_empty());
    }

    #[test]
    fn activity_rows_use_words_not_codes_and_name_each_file_once() {
        let items = vec![
            item(5, "skipped", "Private/x.bin", "too_large", true, 990),
            item(4, "error", "y.txt", "http_500", false, 100),
            item(3, "error", "z.txt", "the server refused (413 ): file too large", false, 950),
            item(2, "retry", "w.txt", "changed on the server meanwhile", true, 990),
            item(1, "uploaded", "y.txt", "", true, 50),
        ];
        let rows = activity_rows(&items, Path::new("/r"), &en(), 1000);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].detail.as_str(), "Left out · larger than your limit · Private · just now");
        assert_eq!(rows[1].detail.as_str(), "Could not sync · 15 min ago");
        assert!(!rows[1].ok);
        // A real sentence from the store is worth showing.
        assert_eq!(rows[2].detail.as_str(), "Could not sync · the server refused (413 ): file too large · 1 min ago");
        // A version conflict is not a failure: the run will plan the file again.
        assert_eq!(rows[3].detail.as_str(), "Will try again · just now");
    }

    #[test]
    fn a_backup_path_stays_where_it_is() {
        assert_eq!(local_of(Path::new("/r"), "/home/a/Documents/x"), PathBuf::from("/home/a/Documents/x"));
        assert_eq!(local_of(Path::new("/r"), "Private/x"), PathBuf::from("/r/Private/x"));
    }

    #[test]
    fn the_account_line_never_claims_a_session_that_is_not_there() {
        // Signed in: the name the server knows, so a rename shows up right away.
        assert_eq!(account_line(true, "Anna's Laptop", &en()), "Signed in · Anna's Laptop");
        // Signed out: an honest line, with no claim of a session and no leftover name.
        let out = account_line(false, "Anna's Laptop", &en());
        assert_eq!(out, "Not signed in");
        assert!(!out.contains("Signed in"));
        assert!(!out.contains("Anna's Laptop"));
    }
}
