//! Turns the state of the sync worker into what the windows and the tray show. No window code here, so the
//! same functions feed the real windows and the design screenshots.
use crate::{ActivityRow, FileRow, PanelWindow};
use ottili_files_core::api::Quota;
use ottili_files_core::daemon::{FileNow, FileState, FileWork, Status};
use ottili_files_core::fmt;
use ottili_files_core::i18n::Lang;
use ottili_files_core::store::ActivityItem;
use slint::{ModelRc, SharedString, VecModel};

#[derive(Clone, Debug)]
pub struct Model {
    pub status: Status,
    pub held: usize,
    pub quota: Option<Quota>,
    pub activity: Vec<ActivityItem>,
    /// What is not done yet, and how many more there are than are named.
    pub files: Vec<FileNow>,
    pub more: usize,
    /// Set once a sync round has told us anything; before that the text says "not synced yet".
    pub last_sync: Option<i64>,
}

impl Default for Model {
    fn default() -> Self { Model { status: Status::Idle { last_sync: None }, held: 0, quota: None, activity: vec![], files: vec![], more: 0, last_sync: None } }
}

/// How the state looks: the colour of the dot and the words next to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Headline {
    /// ok | busy | warn | off
    pub state: &'static str,
    pub headline: String,
    pub subline: String,
    /// 0..1, or -1 when there is nothing to measure.
    pub progress: f32,
}

pub fn headline(status: &Status, lang: &Lang, now: i64) -> Headline {
    match status {
        Status::Idle { last_sync } => Headline {
            state: "ok",
            headline: lang.t("status_ok"),
            subline: match last_sync {
                Some(t) => lang.tf("status_last_sync", &[("time", &fmt::ago(lang, *t, now))]),
                None => lang.t("status_never"),
            },
            progress: -1.0,
        },
        Status::Syncing { done, total, current } => Headline {
            state: "busy",
            headline: if *total > 0 { lang.tf("status_syncing_n", &[("done", &(done + 1).min(*total).to_string()), ("total", &total.to_string())]) } else { lang.t("status_syncing") },
            subline: current.clone(),
            progress: if *total > 0 { *done as f32 / *total as f32 } else { -1.0 },
        },
        Status::Paused => Headline { state: "off", headline: lang.t("status_paused"), subline: lang.t("status_paused_sub"), progress: -1.0 },
        Status::Offline => Headline { state: "warn", headline: lang.t("status_offline"), subline: lang.t("status_offline_sub"), progress: -1.0 },
        Status::DiskFull => Headline { state: "warn", headline: lang.t("status_disk_full"), subline: lang.t("status_disk_full_sub"), progress: -1.0 },
        Status::SignedOut => Headline { state: "warn", headline: lang.t("status_signed_out"), subline: lang.t("err_session_ended"), progress: -1.0 },
        // The detail is the key of a text, or already a sentence; a sentence has no translation and stays.
        Status::Attention { detail } => Headline { state: "warn", headline: lang.t("status_attention"), subline: if detail.is_empty() { String::new() } else { lang.t(detail) }, progress: -1.0 },
    }
}

/// The account line of the settings window. Signed in, it shows this computer's name as the
/// server knows it, so a rename is visible right away; signed out, it must not claim a session
/// that is not there.
pub fn account_line(signed_in: bool, shown: &str, lang: &Lang) -> String {
    if signed_in { format!("{} · {}", lang.t("account_signed_in"), shown) } else { lang.t("account_signed_out") }
}

fn action_key(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "uploaded" => "act_uploaded",
        "downloaded" => "act_downloaded",
        "deleted-local" => "act_deleted_local",
        "deleted-remote" => "act_deleted_remote",
        "moved" => "act_moved",
        "conflict" => "act_conflict",
        "folder" => "act_folder",
        "error" => "act_error",
        "skipped" => "act_skipped",
        "held" => "act_held",
        "retry" => "act_retry",
        _ => return None,
    })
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

/// The name of a file and the folder it is in.
fn split(path: &str) -> (&str, &str) { path.rsplit_once('/').map_or((path, ""), |(folder, name)| (name, folder)) }

pub fn file_rows(files: &[FileNow], lang: &Lang) -> Vec<FileRow> {
    files.iter().map(|one| {
        let (name, folder) = split(&one.path);
        let work = match one.work { FileWork::Upload => "upload", FileWork::Download => "download", FileWork::Check => "check", FileWork::Change => "change" };
        let mut parts = vec![];
        let (mut progress, mut ok) = (-1.0, true);
        match &one.state {
            FileState::Waiting => parts.push(lang.t(&format!("file_wait_{work}"))),
            FileState::Running { done, total } => {
                parts.push(lang.t(&format!("file_run_{work}")));
                if *total > 0 {
                    parts.push(lang.tf("file_bytes", &[("done", &fmt::bytes(*done)), ("total", &fmt::bytes(*total))]));
                    progress = fmt::fraction(*done, *total);
                }
            }
            FileState::Failed(why) => { parts.push(lang.t(why)); ok = false; }
        }
        if !folder.is_empty() { parts.push(folder.to_string()); }
        FileRow { title: name.into(), detail: parts.join(" · ").into(), progress, ok }
    }).collect()
}

pub fn activity_rows(items: &[ActivityItem], lang: &Lang, now: i64) -> Vec<ActivityRow> {
    items.iter().map(|a| {
        let mut parts = vec![];
        if let Some(k) = action_key(&a.kind) { parts.push(lang.t(k)); }
        // Of a file both sides changed, the other name is where this computer's version is now.
        let why = if a.kind == "conflict" && !a.detail.is_empty() { lang.tf("act_conflict_copy", &[("name", &a.detail)]) } else { reason(&a.kind, &a.detail, lang) };
        if !why.is_empty() { parts.push(why); }
        parts.push(fmt::ago(lang, a.at, now));
        ActivityRow { title: SharedString::from(a.path.as_str()), detail: SharedString::from(parts.join(" · ")), ok: a.ok }
    }).collect()
}

pub fn fill_panel(w: &PanelWindow, m: &Model, lang: &Lang, staging: bool, now: i64) {
    let h = headline(&m.status, lang, now);
    w.set_staging(staging);
    w.set_state(h.state.into());
    w.set_headline(h.headline.into());
    w.set_subline(h.subline.into());
    w.set_progress(h.progress);
    w.set_paused(m.status == Status::Paused);
    w.set_signed_out(m.status == Status::SignedOut);
    w.set_held(m.held as i32);
    w.set_held_text(lang.tf("status_held", &[("count", &m.held.to_string())]).into());
    w.set_activity(ModelRc::new(VecModel::from(activity_rows(&m.activity, lang, now))));
    // Signed out, nothing is on its way, and the names are nobody's business.
    let signed_out = m.status == Status::SignedOut;
    w.set_files(ModelRc::new(VecModel::from(if signed_out { vec![] } else { file_rows(&m.files, lang) })));
    w.set_files_more(if m.more > 0 && !signed_out { lang.tf("files_more", &[("count", &m.more.to_string())]).into() } else { "".into() });
    match m.quota.as_ref().and_then(|q| fmt::quota_line(q, lang)) {
        Some((text, fraction)) => { w.set_has_quota(true); w.set_quota_text(text.into()); w.set_quota_fraction(fraction); }
        None => w.set_has_quota(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn en() -> Lang { Lang::from_setting("en") }

    #[test]
    fn idle_says_when_it_last_synced() {
        let h = headline(&Status::Idle { last_sync: Some(1000) }, &en(), 1000 + 300);
        assert_eq!((h.state, h.headline.as_str(), h.subline.as_str()), ("ok", "Everything is up to date", "Last synced 5 min ago"));
        assert_eq!(headline(&Status::Idle { last_sync: None }, &en(), 0).subline, "Not synced yet");
    }

    #[test]
    fn syncing_counts_from_one_and_shows_a_bar_only_with_a_total() {
        let h = headline(&Status::Syncing { done: 2, total: 10, current: "a/b.txt".into() }, &en(), 0);
        assert_eq!((h.headline.as_str(), h.subline.as_str()), ("Syncing 3 of 10", "a/b.txt"));
        assert!((h.progress - 0.2).abs() < 1e-6);
        assert_eq!(headline(&Status::Syncing { done: 0, total: 0, current: String::new() }, &en(), 0).progress, -1.0);
    }

    #[test]
    fn problems_use_the_warning_colour_and_pause_is_neutral() {
        assert_eq!(headline(&Status::Offline, &en(), 0).state, "warn");
        assert_eq!(headline(&Status::SignedOut, &en(), 0).state, "warn");
        assert_eq!(headline(&Status::Paused, &en(), 0).state, "off");
    }

    #[test]
    fn unfinished_files_say_what_happens_to_them_and_why_not() {
        let now = |work, state| FileNow { path: "Private/Reports/plan.pdf".into(), work, state };
        let rows = file_rows(&[
            now(FileWork::Upload, FileState::Running { done: 1_000_000, total: 4_000_000 }),
            now(FileWork::Download, FileState::Waiting),
            now(FileWork::Upload, FileState::Failed("why_quota")),
        ], &en());
        assert_eq!((rows[0].title.as_str(), rows[0].detail.as_str()), ("plan.pdf", "Uploading · 1.0 MB of 4.0 MB · Private/Reports"));
        assert!((rows[0].progress - 0.25).abs() < 1e-6 && rows[0].ok);
        assert_eq!((rows[1].detail.as_str(), rows[1].progress), ("Waiting to download · Private/Reports", -1.0));
        assert_eq!(rows[2].detail.as_str(), "Your Ottili Files storage is full · Private/Reports");
        assert!(!rows[2].ok);
    }

    #[test]
    fn a_conflict_names_both_files() {
        let item = ActivityItem { id: 1, at: 1000, kind: "conflict".into(), path: "Private/a.txt".into(), detail: "a (conflict copy, Laptop).txt".into(), ok: true };
        let rows = activity_rows(&[item], &en(), 1000);
        assert_eq!(rows[0].title.as_str(), "Private/a.txt");
        assert_eq!(rows[0].detail.as_str(), "Both changed, kept both · your version is now “a (conflict copy, Laptop).txt” · just now");
    }

    #[test]
    fn activity_rows_use_words_not_codes() {
        let items = vec![
            ActivityItem { id: 4, at: 990, kind: "skipped".into(), path: "x.bin".into(), detail: "too_large".into(), ok: true },
            ActivityItem { id: 3, at: 100, kind: "error".into(), path: "y.txt".into(), detail: "http_500".into(), ok: false },
            ActivityItem { id: 2, at: 950, kind: "error".into(), path: "z.txt".into(), detail: "the server refused (413 ): file too large".into(), ok: false },
            ActivityItem { id: 1, at: 990, kind: "retry".into(), path: "w.txt".into(), detail: "changed on the server meanwhile".into(), ok: true },
        ];
        let rows = activity_rows(&items, &en(), 1000);
        assert_eq!(rows[0].detail.as_str(), "Left out · larger than your limit · just now");
        assert_eq!(rows[1].detail.as_str(), "Could not sync · 15 min ago");
        assert!(!rows[1].ok);
        // A real sentence from the store is worth showing, truncated to one line.
        assert_eq!(rows[2].detail.as_str(), "Could not sync · the server refused (413 ): file too large · 1 min ago");
        // A version conflict is not a failure: the run will plan the file again.
        assert_eq!(rows[3].detail.as_str(), "Will try again · just now");
    }

    // The quota rule itself is `core::fmt::quota_line`, tested there; the window only calls it.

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
