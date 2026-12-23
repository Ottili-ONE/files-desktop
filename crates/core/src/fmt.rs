//! Small human-readable formats shared by the window, the tray and the command line.
use crate::api::Quota;
use crate::i18n::Lang;

/// `1536` → `1.5 KB`. Decimal units like the file managers of macOS and most Linux desktops.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 { v /= 1000.0; i += 1; }
    if i == 0 { format!("{n} B") } else if v >= 100.0 { format!("{:.0} {}", v, UNITS[i]) } else { format!("{:.1} {}", v, UNITS[i]) }
}

/// [`bytes`] the way the language writes it: most of Europe puts a comma before the decimals.
pub fn size(lang: &Lang, n: u64) -> String {
    let text = bytes(n);
    if lang.code() == "en" { text } else { text.replace('.', ",") }
}

/// "just now", "5 min ago", "3 h ago", "2 d ago" in the person's language.
pub fn ago(lang: &Lang, then: i64, now: i64) -> String {
    let d = (now - then).max(0);
    match d {
        0..=44 => lang.t("time_just_now"),
        45..=3599 => lang.tf("time_minutes", &[("n", &((d + 30) / 60).max(1).to_string())]),
        3600..=86399 => lang.tf("time_hours", &[("n", &(d / 3600).to_string())]),
        _ => lang.tf("time_days", &[("n", &(d / 86400).to_string())]),
    }
}

/// Share of the quota that is used, 0.0 – 1.0 (0 when there is no limit).
pub fn fraction(used: u64, limit: u64) -> f32 {
    if limit == 0 { 0.0 } else { (used as f64 / limit as f64).clamp(0.0, 1.0) as f32 }
}

/// The quota line the window and the command line show: the hard limit wins when both are set;
/// `None` when there is no limit at all and there is nothing to show.
pub fn quota_line(q: &Quota, lang: &Lang) -> Option<(String, f32)> {
    let limit = if q.hard_limit_bytes > 0 { q.hard_limit_bytes } else { q.soft_limit_bytes };
    if limit == 0 { return None; }
    Some((lang.tf("quota_used", &[("used", &size(lang, q.used_bytes)), ("total", &size(lang, limit))]), fraction(q.used_bytes, limit)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes_read_naturally() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(250_000_000), "250 MB");
        assert_eq!(bytes(5_368_709_120), "5.4 GB");
        assert_eq!(size(&Lang::from_setting("de"), 1536), "1,5 KB");
    }
    #[test]
    fn time_reads_naturally() {
        let en = Lang::from_setting("en");
        assert_eq!(ago(&en, 100, 110), "just now");
        assert_eq!(ago(&en, 0, 300), "5 min ago");
        assert_eq!(ago(&en, 0, 7300), "2 h ago");
        assert_eq!(ago(&en, 0, 3 * 86400 + 5), "3 d ago");
    }
    #[test]
    fn fraction_is_safe() {
        assert_eq!(fraction(5, 0), 0.0);
        assert_eq!(fraction(50, 100), 0.5);
        assert_eq!(fraction(500, 100), 1.0);
    }
    #[test]
    fn quota_prefers_the_hard_limit_and_hides_without_any() {
        let en = Lang::from_setting("en");
        let q = |hard, soft| Quota { used_bytes: 500_000_000, soft_limit_bytes: soft, hard_limit_bytes: hard, max_file_bytes: 0, state: String::new() };
        let (text, f) = quota_line(&q(2_000_000_000, 1_000_000_000), &en).unwrap();
        assert_eq!(text, "500 MB of 2.0 GB used");
        assert!((f - 0.25).abs() < 1e-6);
        assert!(quota_line(&q(0, 0), &en).is_none());
    }
}
