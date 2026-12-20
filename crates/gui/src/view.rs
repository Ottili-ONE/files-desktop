//! Turns the state of the sync worker into what the windows and the tray show. No window code here, so the
//! same functions feed the real windows and the design screenshots.
use crate::{ActivityRow, PanelWindow};
use ottili_files_core::api::Quota;
use ottili_files_core::daemon::Status;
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
    /// Set once a sync round has told us anything; before that the text says "not synced yet".
    pub last_sync: Option<i64>,
}

impl Default for Model {
    fn default() -> Self { Model { status: Status::Idle { last_sync: None }, held: 0, quota: None, activity: vec![], last_sync: None } }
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
        Status::Paused => Headline { state: "off", headline: lang.t("status_paused"), subline: String::new(), progress: -1.0 },
        Status::Offline => Headline { state: "warn", headline: lang.t("status_offline"), subline: String::new(), progress: -1.0 },
        Status::SignedOut => Headline { state: "warn", headline: lang.t("status_signed_out"), subline: lang.t("err_session_ended"), progress: -1.0 },
        Status::Attention { detail } => Headline { state: "warn", headline: lang.t("status_attention"), subline: detail.clone(), progress: -1.0 },
    }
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
        _ => return None,
    })
}

/// The short reason behind a skipped file or an error, in words; empty when we have none worth showing.
fn reason(kind: &str, detail: &str, lang: &Lang) -> String {
    match kind {
        "skipped" => { let key = format!("skip_{detail}"); let t = lang.t(&key); if t == key { String::new() } else { t } }
        "error" => match detail {
            "session_ended" => lang.t("err_session_ended"),
            "offline" => lang.t("err_offline"),
            "digest_mismatch" => lang.t("err_digest"),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

pub fn activity_rows(items: &[ActivityItem], lang: &Lang, now: i64) -> Vec<ActivityRow> {
    items.iter().map(|a| {
        let mut parts = vec![];
        if let Some(k) = action_key(&a.kind) { parts.push(lang.t(k)); }
        let why = reason(&a.kind, &a.detail, lang);
        if !why.is_empty() { parts.push(why); }
        parts.push(fmt::ago(lang, a.at, now));
        ActivityRow { title: SharedString::from(a.path.as_str()), detail: SharedString::from(parts.join(" · ")), ok: a.ok }
    }).collect()
}

pub fn quota_text(q: &Quota, lang: &Lang) -> Option<(String, f32)> {
    let limit = if q.hard_limit_bytes > 0 { q.hard_limit_bytes } else { q.soft_limit_bytes };
    if limit == 0 { return None; }
    Some((lang.tf("quota_used", &[("used", &fmt::bytes(q.used_bytes)), ("total", &fmt::bytes(limit))]), fmt::fraction(q.used_bytes, limit)))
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
    match m.quota.as_ref().and_then(|q| quota_text(q, lang)) {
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
    fn activity_rows_use_words_not_codes() {
        let items = vec![
            ActivityItem { id: 2, at: 990, kind: "skipped".into(), path: "x.bin".into(), detail: "too_large".into(), ok: true },
            ActivityItem { id: 1, at: 100, kind: "error".into(), path: "y.txt".into(), detail: "http_500".into(), ok: false },
        ];
        let rows = activity_rows(&items, &en(), 1000);
        assert_eq!(rows[0].detail.as_str(), "Left out · larger than your limit · just now");
        assert_eq!(rows[1].detail.as_str(), "Could not sync · 15 min ago");
        assert!(!rows[1].ok);
    }

    #[test]
    fn quota_prefers_the_hard_limit_and_hides_without_any() {
        let q = |hard, soft| Quota { used_bytes: 500_000_000, soft_limit_bytes: soft, hard_limit_bytes: hard, max_file_bytes: 0, state: String::new() };
        let (text, f) = quota_text(&q(2_000_000_000, 1_000_000_000), &en()).unwrap();
        assert_eq!(text, "500 MB of 2.0 GB used");
        assert!((f - 0.25).abs() < 1e-6);
        assert!(quota_text(&q(0, 0), &en()).is_none());
    }
}
