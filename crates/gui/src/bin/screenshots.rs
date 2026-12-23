//! Draws every screen of the app into PNG files, without a display, for design review.
//! `ottili-files-screenshots <out-dir> [language] [font-dir]`
use ottili_files_core::api::Quota;
use ottili_files_core::daemon::{FileNow, FileState, FileWork, Status};
use ottili_files_core::i18n::Lang;
use ottili_files_core::store::ActivityItem;
use ottili_files_gui::icon::{self, Badge};
use ottili_files_gui::view::{self, Model};
use ottili_files_gui::{bump_text, install_text, BackupRow, DeviceRow, OnboardingWindow, PanelWindow, SettingsWindow, SpaceRow, SuggestRow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, PlatformError, Rgb8Pixel, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

thread_local! { static LAST: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) }; }

struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST.with(|l| *l.borrow_mut() = Some(w.clone()));
        Ok(w)
    }
}

fn shoot<C: ComponentHandle>(c: &C, w: u32, h: u32, out: &Path) {
    let win = LAST.with(|l| l.borrow().clone()).expect("window");
    win.set_size(PhysicalSize::new(w, h));
    c.show().unwrap();
    slint::platform::update_timers_and_animations();
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    win.draw_if_needed(|r| { r.render(&mut buf, w as usize); });
    let mut bytes = Vec::with_capacity(buf.len() * 3);
    for p in &buf { bytes.extend_from_slice(&[p.r, p.g, p.b]); }
    let file = std::fs::File::create(out).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&bytes).unwrap();
    c.hide().unwrap();
}

fn item(kind: &str, path: &str, detail: &str, ok: bool, ago: i64) -> ActivityItem {
    ActivityItem { id: 0, at: 1_000_000 - ago, kind: kind.into(), path: path.into(), detail: detail.into(), ok }
}

fn is_font(p: &Path) -> bool {
    matches!(p.extension().map(|x| x.to_string_lossy().to_lowercase()), Some(e) if e == "ttf" || e == "otf")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = PathBuf::from(args.first().map(String::as_str).unwrap_or("screenshots"));
    let lang = Lang::from_setting(args.get(1).map(String::as_str).unwrap_or("en"));
    let font_dir = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("/usr/share/fonts/truetype/lato"));
    std::fs::create_dir_all(&out).unwrap();
    slint::platform::set_platform(Box::new(Headless)).unwrap();

    // The machine that draws these has no font service; give Slint the same family everywhere.
    // Prefer the Lato files the design uses, then any font in the given directory, then the
    // system font folders — so this also works on a CI machine without Lato installed.
    {
        use slint::fontique_011::{fontique, shared_collection};
        let mut c = shared_collection();
        let mut register = |p: &Path| {
            match std::fs::read(p) {
                Ok(bytes) => { c.register_fonts(fontique::Blob::new(std::sync::Arc::new(bytes)), None); true }
                Err(_) => false,
            }
        };
        let mut found = 0;
        for name in ["Lato-Regular.ttf", "Lato-Bold.ttf", "Lato-Medium.ttf", "Lato-Semibold.ttf"] {
            if register(&font_dir.join(name)) { found += 1; }
        }
        if found == 0 {
            if let Ok(entries) = std::fs::read_dir(&font_dir) {
                let mut files: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path())
                    .filter(|p| is_font(p))
                    .collect();
                files.sort();
                for p in files.into_iter().take(4) { if register(&p) { found += 1; } }
            }
        }
        if found == 0 {
            'roots: for root in ["/usr/share/fonts", "/System/Library/Fonts", "/Library/Fonts", "C:\\Windows\\Fonts"] {
                let mut stack = vec![PathBuf::from(root)];
                while let Some(dir) = stack.pop() {
                    let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                    for e in entries.filter_map(|e| e.ok()) {
                        let p = e.path();
                        if p.is_dir() { stack.push(p); }
                        else if is_font(&p) && register(&p) {
                            found += 1;
                            if found >= 2 { break 'roots; }
                        }
                    }
                }
            }
        }
    }

    let shared = Rc::new(Cell::new(lang));
    let mark = icon::image(128, Badge::None);
    let now = 1_000_000;

    // first run — the sign-in screen (step 1) holds the only animated widget in the app,
    // the indeterminate ProgressIndicator, and its phase follows the wall clock, so
    // onboarding-1.png is not byte-stable between runs. Every other screen is.
    for step in 0..=4 {
        let w = OnboardingWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        w.set_step(step);
        w.set_folder("/home/anna/Ottili Files".into());
        w.set_backup_hint(lang.tf("backup_where", &[("path", "Computer backups/Anna's laptop")]).into());
        w.set_suggestions(ModelRc::new(VecModel::from(vec![
            SuggestRow { name: lang.t("backup_name_desktop").into(), path: "/home/anna/Desktop".into(), checked: true },
            SuggestRow { name: lang.t("backup_name_documents").into(), path: "/home/anna/Documents".into(), checked: true },
            SuggestRow { name: lang.t("backup_name_pictures").into(), path: "/home/anna/Pictures".into(), checked: false },
        ])));
        if step == 1 {
            w.set_signin(1);
            w.set_signin_url("https://files.ottili.one/desktop/authorize?client_id=ottili-files&state=9b2f".into());
        }
        shoot(&w, 520, 600, &out.join(format!("onboarding-{step}.png")));
    }
    {
        let w = OnboardingWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone()); w.set_staging(true); w.set_step(1); w.set_signin(2);
        w.set_signin_error(lang.t("signin_timeout").into());
        shoot(&w, 520, 600, &out.join("onboarding-1-failed-staging.png"));
    }

    // the panel in its states
    let activity = vec![
        item("uploaded", "Private/Reports/Quarterly report.pdf", "", true, 20),
        item("downloaded", "Ottili GmbH/Contracts/Supplier contract 2027.docx", "", true, 95),
        item("conflict", "Private/Notes/Ideas.txt", "Ideas (conflict copy, Anna's laptop).txt", true, 600),
        item("skipped", "Private/Video/Holiday.mov", "too_large", true, 3600),
        item("error", "Private/Budget.xlsx", "offline", false, 7200),
    ];
    let quota = Quota { used_bytes: 1_300_000_000, soft_limit_bytes: 0, hard_limit_bytes: 5_000_000_000, max_file_bytes: 0, state: "ok".into() };
    let now_file = |path: &str, work, state| FileNow { path: path.into(), work, state };
    let files = vec![
        now_file("Private/Reports/Quarterly report.pdf", FileWork::Upload, FileState::Running { done: 18_400_000, total: 41_000_000 }),
        now_file("Ottili GmbH/Contracts/Offer.docx", FileWork::Download, FileState::Waiting),
        now_file("Private/Archive/Scans.zip", FileWork::Upload, FileState::Failed("why_quota")),
    ];
    let states: Vec<(&str, Model)> = vec![
        ("disk-full", Model { status: Status::DiskFull, files: vec![now_file("Ottili GmbH/Video/Trade fair.mp4", FileWork::Download, FileState::Failed("why_full"))], activity: activity.clone(), ..Model::default() }),
        ("ok", Model { status: Status::Idle { last_sync: Some(now - 300) }, quota: Some(quota.clone()), activity: activity.clone(), ..Model::default() }),
        ("syncing", Model { status: Status::Syncing { done: 3, total: 12, current: "Private/Reports/Quarterly report.pdf".into() }, quota: Some(quota.clone()), activity: activity.clone(), files: files.clone(), more: 9, ..Model::default() }),
        ("paused", Model { status: Status::Paused, quota: Some(quota.clone()), activity: activity.clone(), ..Model::default() }),
        ("offline", Model { status: Status::Offline, quota: Some(quota.clone()), activity: activity.clone(), ..Model::default() }),
        ("signed-out", Model { status: Status::SignedOut, activity: vec![], ..Model::default() }),
        ("held", Model { status: Status::Attention { detail: String::new() }, held: 214, quota: Some(quota.clone()), activity: activity.clone(), ..Model::default() }),
        ("empty", Model { status: Status::Idle { last_sync: None }, ..Model::default() }),
    ];
    for (name, m) in &states {
        let w = PanelWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        view::fill_panel(&w, m, &lang, false, now);
        shoot(&w, 380, 580, &out.join(format!("panel-{name}.png")));
    }
    {
        let w = PanelWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        view::fill_panel(&w, &states[0].1, &lang, true, now);
        shoot(&w, 380, 580, &out.join("panel-ok-staging.png"));
    }

    // settings
    for tab in 0..=4 {
        let w = SettingsWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        w.set_tab(tab);
        w.set_signed_in(true);
        w.set_account_line(format!("{} · Anna's laptop", lang.t("account_signed_in")).into());
        w.set_devices(ModelRc::new(VecModel::from(vec![
            DeviceRow { id: "1".into(), name: "Anna's laptop".into(), os: "linux".into(), seen: lang.t("time_just_now").into(), current: true },
            DeviceRow { id: "2".into(), name: "Office PC".into(), os: "windows".into(), seen: lang.tf("time_days", &[("n", "2")]).into(), current: false },
            DeviceRow { id: "3".into(), name: "MacBook Air".into(), os: "macos".into(), seen: lang.tf("time_hours", &[("n", "5")]).into(), current: false },
        ])));
        w.set_sync_folder("/home/anna/Ottili Files".into());
        w.set_spaces(ModelRc::new(VecModel::from(vec![
            SpaceRow { id: "p".into(), name: lang.t("sync_space_private").into(), included: true },
            SpaceRow { id: "c".into(), name: "Ottili GmbH".into(), included: true },
            SpaceRow { id: "t".into(), name: "Marketing".into(), included: false },
        ])));
        let last = lang.tf("backup_last", &[("time", &lang.t("time_just_now"))]);
        w.set_backups(ModelRc::new(VecModel::from(vec![
            BackupRow { id: "a".into(), name: lang.t("backup_name_documents").into(), path: "/home/anna/Documents".into(), enabled: true, keep_deleted: true, last: last.into() },
            BackupRow { id: "b".into(), name: lang.t("backup_name_pictures").into(), path: "/home/anna/Pictures".into(), enabled: true, keep_deleted: false, last: "".into() },
        ])));
        w.set_backup_where(lang.tf("backup_where", &[("path", "Computer backups/Anna's laptop")]).into());
        let mut names: Vec<slint::SharedString> = vec![lang.t("general_language_system").into()];
        names.extend(ottili_files_core::i18n::languages().into_iter().map(|(_, n)| slint::SharedString::from(n)));
        w.set_languages(ModelRc::new(VecModel::from(names)));
        w.set_autostart(true); w.set_notifications(true);
        w.set_server("https://files.ottili.one".into());
        w.set_version(lang.tf("advanced_version", &[("version", env!("CARGO_PKG_VERSION"))]).into());
        shoot(&w, 760, 580, &out.join(format!("settings-{tab}.png")));
    }
    {
        let w = SettingsWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone()); w.set_tab(1);
        w.set_backups(ModelRc::new(VecModel::from(Vec::<BackupRow>::new())));
        w.set_tab(2);
        shoot(&w, 760, 580, &out.join("settings-backup-empty.png"));
    }
    println!("{}", out.display());
}
