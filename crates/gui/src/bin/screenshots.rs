//! Draws every screen of the app into PNG files, without a display, for design review.
//! `ottili-files-screenshots <out-dir> [language] [font-dir]`
use ottili_files_core::api::Quota;
use ottili_files_core::daemon::{FileNow, FileState, FileWork, Status};
use ottili_files_core::i18n::Lang;
use ottili_files_core::store::ActivityItem;
use ottili_files_gui::icon::{self, Badge};
use ottili_files_gui::view::{self, Model};
use ottili_files_gui::{bump_text, install_text, BackupRow, DeviceRow, FolderRow, OnboardingWindow, PanelWindow, SettingsWindow, SuggestRow};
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
                Ok(bytes) => {
                    // The same family for every weight: it is what "the font of the system" means here.
                    let ids: Vec<_> = c.register_fonts(fontique::Blob::new(std::sync::Arc::new(bytes)), None).into_iter().map(|(id, _)| id).collect();
                    for family in [fontique::GenericFamily::SansSerif, fontique::GenericFamily::SystemUi] { c.append_generic_families(family, ids.iter().copied()); }
                    true
                }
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
    let de = lang.code() == "de";
    let say = |german: &'static str, english: &'static str| if de { german } else { english };

    // ------------------------------------------------------------------------------------------- first run
    let onboarding = |name: &str, set: &dyn Fn(&OnboardingWindow)| {
        let w = OnboardingWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        w.set_folder("/home/anna/Ottili Files".into());
        w.set_backup_hint(lang.tf("backup_where", &[("path", "Computer backups/Anna's laptop")]).into());
        w.set_suggestions(ModelRc::new(VecModel::from(vec![
            SuggestRow { name: lang.t("backup_name_desktop").into(), path: "/home/anna/Desktop".into(), checked: true, icon: "desktop".into() },
            SuggestRow { name: lang.t("backup_name_documents").into(), path: "/home/anna/Documents".into(), checked: true, icon: "documents".into() },
            SuggestRow { name: lang.t("backup_name_pictures").into(), path: "/home/anna/Pictures".into(), checked: false, icon: "pictures".into() },
        ])));
        set(&w);
        shoot(&w, 520, 640, &out.join(format!("onboarding-{name}.png")));
    };
    for step in 0..=4 {
        onboarding(&step.to_string(), &|w| {
            w.set_step(step);
            if step == 1 {
                w.set_signin(1);
                w.set_signin_url("https://files.ottili.one/desktop/authorize?client_id=ottili-files&state=9b2f".into());
            }
        });
    }
    onboarding("1-failed-staging", &|w| { w.set_staging(true); w.set_step(1); w.set_signin(2); w.set_signin_error(lang.t("signin_timeout").into()); });
    onboarding("2-error", &|w| { w.set_step(2); w.set_folder("Ottili".into()); w.set_folder_error(lang.t("folder_err_invalid").into()); });

    // ------------------------------------------------------------------------------------------- the panel
    let activity = vec![
        item("uploaded", "Privat/Berichte/Quartalsbericht Q4.pdf", "", true, 20),
        item("downloaded", "Ottili GmbH/Verträge/Liefervertrag mit der Bäckerei Müller und Söhne 2027.docx", "", true, 95),
        item("moved", "Privat/Fotos/Sommerfest.jpg", "", true, 700),
        item("skipped", "Privat/Videos/Urlaub.mov", "too_large", true, 3600),
        item("deleted-local", "Ottili GmbH/Alt/Entwurf.pptx", "", true, 5400),
        item("uploaded", "Privat/Budget.xlsx", "", true, 7200),
        item("folder", "Privat/Projekte", "", true, 90000),
    ];
    let conflict = ActivityItem { id: 7, ..item("conflict", "Privat/Notizen/Ideen.txt", say("Ideen (Konfliktkopie, Annas Laptop).txt", "Ideas (conflict copy, Anna's laptop).txt"), true, 600) };
    let with_conflict: Vec<ActivityItem> = std::iter::once(conflict).chain(activity.clone()).collect();
    let quota = Quota { used_bytes: 1_300_000_000, soft_limit_bytes: 0, hard_limit_bytes: 5_000_000_000, max_file_bytes: 0, state: "ok".into() };
    let full_quota = Quota { used_bytes: 5_000_000_000, ..quota.clone() };
    let now_file = |path: &str, work, state| FileNow { path: path.into(), work, state };
    let files = vec![
        now_file("Privat/Berichte/Quartalsbericht Q4.pdf", FileWork::Upload, FileState::Running { done: 18_400_000, total: 41_000_000 }),
        now_file("Ottili GmbH/Verträge/Angebot.docx", FileWork::Download, FileState::Waiting),
        now_file("Privat/Archiv/Scans.zip", FileWork::Upload, FileState::Waiting),
    ];
    let base = Model { root: "/home/anna/Ottili Files".into(), quota: Some(quota.clone()), activity: activity.clone(), ..Model::default() };
    let idle = Status::Idle { last_sync: Some(now - 300) };
    let states: Vec<(&str, Model)> = vec![
        ("ok", Model { status: idle.clone(), ..base.clone() }),
        ("syncing", Model { status: Status::Syncing { done: 3, total: 12, current: "Privat/Berichte/Quartalsbericht Q4.pdf".into() }, files: files.clone(), more: 9, ..base.clone() }),
        ("paused", Model { status: Status::Paused, paused_until: Some(now + 7200), ..base.clone() }),
        ("offline", Model { status: Status::Offline, ..base.clone() }),
        ("signed-out", Model { status: Status::SignedOut, ..base.clone() }),
        ("disk-full", Model { status: Status::DiskFull, files: vec![now_file("Ottili GmbH/Video/Messe.mp4", FileWork::Download, FileState::Failed("why_full"))], ..base.clone() }),
        ("held", Model { status: Status::Attention { detail: String::new() }, held: 214, ..base.clone() }),
        ("conflict", Model { status: idle.clone(), activity: with_conflict, ..base.clone() }),
        ("errors", Model { status: Status::Attention { detail: "why_busy".into() }, files: vec![
            now_file("Privat/Buchhaltung/Umsatz 2026.xlsx", FileWork::Upload, FileState::Failed("why_busy")),
            now_file("Ottili GmbH/Recht/Mietvertrag.pdf", FileWork::Upload, FileState::Failed("why_read_only")),
        ], ..base.clone() }),
        ("quota", Model { status: Status::Attention { detail: "why_quota".into() }, quota: Some(full_quota), files: vec![now_file("Privat/Archiv/Scans.zip", FileWork::Upload, FileState::Failed("why_quota"))], ..base.clone() }),
        ("folder-missing", Model { status: Status::Attention { detail: "why_folder_missing".into() }, activity: vec![], quota: None, ..base.clone() }),
        ("backup-account", Model { status: idle.clone(), backup_switched_off: true, ..base.clone() }),
        ("empty", Model { status: Status::Idle { last_sync: None }, activity: vec![], ..base.clone() }),
    ];
    let panel = |name: &str, m: &Model, set: &dyn Fn(&PanelWindow)| {
        let w = PanelWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        view::fill_panel(&w, m, &lang, false, now);
        set(&w);
        shoot(&w, 380, 620, &out.join(format!("panel-{name}.png")));
    };
    for (name, m) in &states { panel(name, m, &|_| {}); }
    panel("pause-menu", &states[0].1, &|w| w.set_pause_menu(true));
    panel("hover", &states[0].1, &|w| w.set_hover_row(1));
    panel("staging", &states[0].1, &|w| w.set_staging(true));

    // ------------------------------------------------------------------------------------------- settings
    let settings = |name: &str, tab: i32, set: &dyn Fn(&SettingsWindow)| {
        let w = SettingsWindow::new().unwrap();
        install_text!(w, shared); bump_text!(w, 1);
        w.set_mark(mark.clone());
        w.set_tab(tab);
        w.set_signed_in(true);
        w.set_rename_supported(true);
        w.set_account_line(format!("{} · Anna's laptop", lang.t("account_signed_in")).into());
        let device = |id: &str, name: &str, os: &str, seen: String, current: bool, desktop: bool| DeviceRow { id: id.into(), name: name.into(), os: os.into(), seen: seen.into(), current, desktop };
        w.set_devices(ModelRc::new(VecModel::from(vec![
            device("1", "Anna's laptop", "Linux", lang.t("time_just_now"), true, false),
            device("2", "Büro-PC", "Windows", lang.tf("time_days", &[("n", "2")]), false, true),
            device("3", "MacBook Air", "macOS", lang.tf("time_hours", &[("n", "5")]), false, false),
        ])));
        w.set_sync_folder("/home/anna/Ottili Files".into());
        let folder = |id: &str, name: &str, depth: i32, checked: bool, expandable: bool, expanded: bool| FolderRow { id: id.into(), name: name.into(), depth, checked, expandable, expanded };
        w.set_folders(ModelRc::new(VecModel::from(vec![
            folder("p", &lang.t("sync_space_private"), 0, true, true, true),
            folder("p1", say("Berichte", "Reports"), 1, true, false, false),
            folder("p2", say("Fotos", "Photos"), 1, false, true, false),
            folder("p3", say("Projekte", "Projects"), 1, true, true, true),
            folder("p31", "Website", 2, true, false, false),
            folder("c", "Ottili GmbH", 0, true, true, false),
            folder("t", "Marketing", 0, false, true, false),
        ])));
        let backup = |id: &str, name: String, path: &str, icon: &str, enabled: bool, keep: bool, state: String, tone: &str, custom: bool| BackupRow {
            id: id.into(), name: name.into(), path: path.into(), icon: icon.into(), enabled, keep_deleted: keep, state: state.into(), tone: tone.into(), custom };
        let ago = lang.tf("time_minutes", &[("n", "3")]);
        w.set_backups(ModelRc::new(VecModel::from(vec![
            backup("a", lang.t("backup_name_desktop"), "/home/anna/Desktop", "desktop", true, true, lang.t("backup_state_running"), "busy", false),
            backup("b", lang.t("backup_name_documents"), "/home/anna/Documents", "documents", true, true, lang.tf("backup_state_ok_saved", &[("time", &ago), ("saved", &lang.tf("time_hours", &[("n", "2")]))]), "ok", false),
            backup("", lang.t("backup_name_pictures"), "/home/anna/Pictures", "pictures", false, true, String::new(), "off", false),
            backup("d", "Kanzlei Scans".into(), "/mnt/scanner/Kanzlei Scans", "folder", true, false, lang.t("backup_state_missing"), "problem", true),
        ])));
        w.set_backup_where(lang.tf("backup_where", &[("path", "Computer backups/Anna's laptop")]).into());
        let mut names: Vec<slint::SharedString> = vec![lang.t("general_language_system").into()];
        names.extend(ottili_files_core::i18n::languages().into_iter().map(|(_, n)| slint::SharedString::from(n)));
        w.set_languages(ModelRc::new(VecModel::from(names)));
        w.set_autostart(true); w.set_notifications(true);
        w.set_marks_supported(true); w.set_marks_on(true); w.set_marks_note(lang.tf("marks_note_ready", &[("manager", "Nautilus")]).into());
        w.set_server("https://files.ottili.one".into());
        w.set_version(lang.tf("advanced_version", &[("version", env!("CARGO_PKG_VERSION"))]).into());
        set(&w);
        shoot(&w, 800, if tab == 2 || tab == 3 { 760 } else { 620 }, &out.join(format!("settings-{name}.png")));
    };
    for tab in 0..=4 { settings(&tab.to_string(), tab, &|_| {}); }
    settings("0-rename", 0, &|w| { w.set_renaming_id("2".into()); w.set_rename_text("Büro-PC".into()); });
    settings("0-remove", 0, &|w| w.set_removing_id("2".into()));
    settings("0-signed-out", 0, &|w| { w.set_signed_in(false); w.set_account_line(lang.t("account_signed_out").into()); w.set_devices(ModelRc::new(VecModel::from(Vec::<DeviceRow>::new()))); });
    settings("1-loading", 1, &|w| { w.set_folders(ModelRc::new(VecModel::from(Vec::<FolderRow>::new()))); w.set_folders_note(lang.t("sync_loading").into()); });
    settings("2-window", 2, &|_| {});
    settings("3-language", 3, &|w| w.set_language_open(true));
    println!("{}", out.display());
}
