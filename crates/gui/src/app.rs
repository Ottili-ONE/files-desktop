//! The running app: creates the windows when they are needed, feeds them from the sync worker, and
//! reacts to the tray. No sync rules live here; everything goes through `ottili-files-core`.
use crate::icon::{self, Badge};
use crate::text::Shared;
use crate::tray::{self, Cmd, Tray};
use crate::{autostart, bump_text, install_text, notify, shell, sys, view};
use crate::{BackupRow, DeviceRow, OnboardingWindow, PanelWindow, SettingsWindow, SpaceRow, SuggestRow};
use ottili_files_core::api::{Api, Device, Space};
use ottili_files_core::backup;
use ottili_files_core::config::{Env, Paths, Settings};
use ottili_files_core::daemon::{self, Command, Handle, Status, Update};
use ottili_files_core::error::Error;
use ottili_files_core::fmt;
use ottili_files_core::i18n::{self, Lang};
use ottili_files_core::secrets::TokenStore;
use ottili_files_core::service::{self, LoginFailure};
use ottili_files_core::store::{now_secs, Store};
use slint::{ComponentHandle, Model as _, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Options {
    pub env: Env,
    /// `--lang xx`: use this language for this run without saving it.
    pub lang: Option<String>,
    /// Started at sign-in: stay in the tray, no window.
    pub background: bool,
}

/// Ask the running app of this profile to show its window (a second start does this and exits).
pub fn request_show(paths: &Paths) { let _ = std::fs::write(show_file(paths), b"1"); }
fn show_file(paths: &Paths) -> PathBuf { paths.data_dir.join("show-request") }

/// What worker threads tell the windows.
enum Msg {
    Login(Result<(), LoginFailure>),
    Devices(Result<Vec<Device>, String>),
    Spaces(Result<Vec<Space>, String>),
    /// The door answered the rename capability probe: true when it knows the route.
    RenameCapable(bool),
    /// A rename finished: the name the server kept, or why it refused.
    Renamed(Result<String, Error>),
    SignedOut,
}

struct Login { cancel: Arc<AtomicBool>, url: Arc<Mutex<String>>, browser_failed: Arc<AtomicBool> }

struct App {
    env: Env,
    paths: Paths,
    lang: Shared,
    rev: Cell<i32>,
    mark: slint::Image,
    daemon: RefCell<Option<Handle>>,
    model: RefCell<view::Model>,
    store: Option<Store>,
    tray: RefCell<Option<Tray>>,
    tray_tried: Cell<bool>,
    tray_tx: Sender<Cmd>,
    tray_rx: Receiver<Cmd>,
    msg_tx: Sender<Msg>,
    msg_rx: Receiver<Msg>,
    panel: RefCell<Option<PanelWindow>>,
    settings_win: RefCell<Option<SettingsWindow>>,
    onboarding: RefCell<Option<OnboardingWindow>>,
    login: RefCell<Option<Login>>,
    spaces: RefCell<Vec<Space>>,
    /// The last device list from the server: the account line and the rename box read their names from it.
    devices: RefCell<Vec<Device>>,
    /// `None`: the door has not answered the rename probe yet (or could not be asked); the
    /// feature stays hidden until it says yes.
    rename_ok: Cell<Option<bool>>,
    suggestions: Rc<VecModel<SuggestRow>>,
    background: bool,
    ticks: Cell<u32>,
}

/// Runs until the person quits. Returns the exit code.
pub fn run(opts: Options) -> i32 {
    let Ok(paths) = Paths::for_env(opts.env) else { eprintln!("Ottili Files: no folder for its data"); return 1 };
    let mut settings = Settings::load(&paths.settings_file());
    if !settings.onboarded && !settings.paused {
        // Nothing may sync to a default folder before the person has chosen one.
        let base = settings.clone();
        settings.paused = true;
        let _ = ottili_files_core::config::save_merged(&paths.settings_file(), &base, &settings);
    }
    let code = opts.lang.clone().or_else(|| settings.language.clone()).unwrap_or_default();
    let lang: Shared = Rc::new(Cell::new(Lang::from_setting(&code)));

    let (tray_tx, tray_rx) = channel();
    let (msg_tx, msg_rx) = channel();
    let app = Rc::new(App {
        env: opts.env,
        lang,
        rev: Cell::new(1),
        mark: icon::image(128, Badge::None),
        daemon: RefCell::new(Some(daemon::spawn(opts.env))),
        model: RefCell::new(view::Model::default()),
        store: Store::open(&paths.state_db()).ok(),
        paths,
        tray: RefCell::new(None),
        tray_tried: Cell::new(false),
        tray_tx, tray_rx, msg_tx, msg_rx,
        panel: RefCell::new(None),
        settings_win: RefCell::new(None),
        onboarding: RefCell::new(None),
        login: RefCell::new(None),
        spaces: RefCell::new(vec![]),
        devices: RefCell::new(vec![]),
        rename_ok: Cell::new(None),
        suggestions: Rc::new(VecModel::default()),
        background: opts.background,
        ticks: Cell::new(0),
    });
    app.load_activity();

    // A settings file that could not be read means the run started from the defaults: say so once,
    // instead of letting every choice look reset without explanation. The broken file itself is
    // kept beside it as a .toml.bak copy, so nothing is lost.
    if !opts.background && ottili_files_core::config::settings_file_was_broken() { app.warn(&app.l().t("settings_broken")); }

    if !settings.onboarded { app.show_onboarding(false); } else if !app.background { app.show_panel(); }
    if settings.onboarded { app.link_shell(&settings.effective_sync_root(app.env)); }

    let timer = Timer::default();
    {
        let app = app.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(250), move || app.tick());
    }
    let result = slint::run_event_loop_until_quit();
    if let Some(d) = app.daemon.borrow_mut().take() { d.quit(); }
    match result { Ok(()) => 0, Err(_) => 1 }
}

// ───────────────────────────── state and helpers ─────────────────────────────

impl App {
    fn l(&self) -> Lang { self.lang.get() }
    fn staging(&self) -> bool { self.env.is_staging() }
    fn settings(&self) -> Settings { Settings::load(&self.paths.settings_file()) }
    fn token(&self) -> Option<String> { TokenStore::new(self.env, &self.paths).get() }
    fn api(&self) -> Option<Api> { self.token().map(|t| Api::new(&self.env.base_url(), &t)) }
    fn send(&self, c: Command) { if let Some(d) = self.daemon.borrow().as_ref() { d.send(c); } }

    /// Change settings on disk and make the worker pick them up right away. The write merges on
    /// top of the file as it is now, so a change made by the CLI or the daemon in the meantime
    /// is kept instead of overwritten.
    fn edit(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings();
        let base = s.clone();
        f(&mut s);
        let _ = ottili_files_core::config::save_merged(&self.paths.settings_file(), &base, &s);
        self.send(Command::Reload);
    }

    fn load_activity(&self) {
        if let Some(st) = &self.store { self.model.borrow_mut().activity = st.recent(30).unwrap_or_default(); }
    }

    /// The name a backup folder goes by, the same way the sync engine labels it.
    fn backup_name(&self, pair: &str) -> String {
        backup::pair_name(&self.settings().backups, pair)
    }

    fn warn(&self, text: &str) {
        let _ = rfd::MessageDialog::new().set_level(rfd::MessageLevel::Warning).set_title(self.l().t("app_name")).set_description(text).set_buttons(rfd::MessageButtons::Ok).show();
    }

    fn quit(&self) {
        if let Some(l) = self.login.borrow().as_ref() { l.cancel.store(true, Ordering::SeqCst); }
        slint::quit_event_loop().ok();
    }

    fn forget_memory(&self) {
        self.send(Command::Pause);
        if let Some(st) = &self.store { let _ = st.clear_all(); }
        self.send(Command::Reload);
        self.send(Command::Resume);
    }

    // ───────────────────────────── the periodic tick ─────────────────────────────

    fn tick(self: &Rc<Self>) {
        let n = self.ticks.get().wrapping_add(1);
        self.ticks.set(n);
        if !self.tray_tried.get() { self.tray_tried.set(true); self.start_tray(); }

        let mut changed = false;
        let mut reload_activity = false;
        let mut backup_done = false;
        let updates: Vec<Update> = self.daemon.borrow().as_ref().map(|d| d.updates.try_iter().collect()).unwrap_or_default();
        let lang = self.l();
        let mut say: Vec<String> = vec![]; // fully composed notification bodies
        for u in updates {
            let mut m = self.model.borrow_mut();
            match u {
                Update::Status(s) => {
                    if matches!(s, Status::Idle { .. } | Status::Attention { .. }) { reload_activity = true; }
                    if matches!(s, Status::SignedOut) && !matches!(m.status, Status::SignedOut) { say.push(lang.t("notify_signed_out")); }
                    if let Status::Attention { detail } = &s {
                        // A round ended with a real error: the person should hear about it, not only see it.
                        if !detail.is_empty() && !matches!(m.status, Status::Attention { .. }) { say.push(lang.t("notify_error")); }
                    }
                    m.status = s;
                }
                Update::Item { kind, path, .. } => {
                    reload_activity = true;
                    if kind == "conflict" {
                        let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(path);
                        say.push(lang.tf("notify_conflict", &[("name", &name)]));
                    }
                }
                Update::Quota(q) => m.quota = Some(q),
                Update::Held(h) => {
                    if h > 0 && m.held == 0 { say.push(lang.t("notify_held")); }
                    m.held = h;
                }
                Update::BackupDone { pair, .. } => {
                    backup_done = true;
                    say.push(lang.tf("notify_backup_done", &[("name", &self.backup_name(&pair))]));
                }
            }
            changed = true;
        }
        if !say.is_empty() && self.settings().notifications {
            let title = lang.t("notify_title");
            for body in &say { notify::show(&title, body); }
        }
        if reload_activity { self.load_activity(); }
        // The settings list shows when each folder last backed up; keep it current while open.
        if backup_done { if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_settings(w); } }

        // Keep the pairing address visible while sign-in is pending: when no browser opened on
        // its own, the person can still type it into any browser.
        if let (Some(w), Some(l)) = (self.onboarding.borrow().as_ref(), self.login.borrow().as_ref()) {
            let url = l.url.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if !url.is_empty() && &*w.get_signin_url() != url.as_str() { w.set_signin_url(url.into()); }
            // The system said no to the browser: say so, instead of letting "waiting in the browser" stand alone.
            if l.browser_failed.load(Ordering::SeqCst) && w.get_signin_browser() { w.set_signin_browser(false); }
        }

        while let Ok(c) = self.tray_rx.try_recv() { self.on_tray(c); }
        while let Ok(m) = self.msg_rx.try_recv() { self.on_msg(m); }

        if show_file(&self.paths).exists() {
            let _ = std::fs::remove_file(show_file(&self.paths));
            if self.settings().onboarded { self.show_panel(); } else { self.show_onboarding(false); }
        }
        // "5 min ago" must keep moving even when nothing else happens
        if changed || n.is_multiple_of(40) { self.refresh(); }
    }

    fn refresh(&self) {
        let lang = self.l();
        if let Some(p) = self.panel.borrow().as_ref() { view::fill_panel(p, &self.model.borrow(), &lang, self.staging(), now_secs()); }
        if let Some(t) = self.tray.borrow().as_ref() { t.update(&self.tray_model()); }
    }

    fn tray_model(&self) -> tray::Model {
        let lang = self.l();
        let m = self.model.borrow();
        let h = view::headline(&m.status, &lang, now_secs());
        tray::Model {
            status: h.headline,
            paused: m.status == Status::Paused,
            signed_out: m.status == Status::SignedOut,
            badge: match (&m.status, h.state) { (Status::Paused, _) => Badge::Paused, (_, "warn") | (Status::SignedOut, _) => Badge::Attention, _ => Badge::None },
            labels: tray::Labels {
                open: lang.t("app_name"), open_folder: lang.t("action_open_folder"), open_web: lang.t("action_open_web"),
                pause: lang.t("action_pause"), resume: lang.t("action_resume"), sync_now: lang.t("action_sync_now"),
                sign_in: lang.t("action_sign_in"), settings: lang.t("action_settings"), quit: lang.t("action_quit"),
            },
        }
    }

    fn start_tray(self: &Rc<Self>) {
        let t = Tray::start(self.tray_tx.clone(), &self.tray_model());
        let missing = t.is_none();
        *self.tray.borrow_mut() = t;
        // No tray on this desktop: the window is the only way in, so keep it on screen.
        if missing && self.settings().onboarded { self.show_panel(); }
    }

    fn on_tray(self: &Rc<Self>, c: Cmd) {
        match c {
            Cmd::Open => self.show_panel(),
            Cmd::OpenFolder => self.open_folder(),
            Cmd::OpenWeb => { sys::open_url(&self.env.base_url()); }
            Cmd::TogglePause => self.toggle_pause(),
            Cmd::SyncNow => self.send(Command::SyncNow),
            Cmd::SignIn => self.sign_in(),
            Cmd::Settings => self.show_settings(),
            Cmd::Quit => self.quit(),
        }
    }

    fn on_msg(self: &Rc<Self>, m: Msg) {
        match m {
            Msg::Login(res) => self.login_finished(res),
            Msg::Devices(res) => {
                let devices = res.unwrap_or_default();
                *self.devices.borrow_mut() = devices.clone();
                if let Some(w) = self.settings_win.borrow().as_ref() {
                    let rows = devices.into_iter().map(|d| self.device_row(d)).collect::<Vec<_>>();
                    w.set_devices(ModelRc::new(VecModel::from(rows)));
                    self.fill_settings(w); // the account line shows this computer's name as the server knows it
                }
            }
            Msg::Spaces(res) => {
                *self.spaces.borrow_mut() = res.unwrap_or_default();
                if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_spaces(w); }
            }
            Msg::RenameCapable(ok) => {
                self.rename_ok.set(Some(ok));
                if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_settings(w); }
            }
            Msg::Renamed(res) => match res {
                Ok(_name) => { self.stop_renaming(); self.reload_devices(); }
                Err(e) => match &e {
                    // The computer is gone (removed somewhere else): show the list as it is now.
                    Error::Api { status: 404, code, .. } if code == "device_not_found" => { self.stop_renaming(); self.reload_devices(); }
                    // The door does not know the route after all: hide the feature, quietly.
                    Error::Api { status: 404 | 405, .. } => {
                        self.rename_ok.set(Some(false));
                        self.stop_renaming();
                        if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_settings(w); }
                    }
                    // A name the door's grammar refuses: keep the line open so it can be fixed.
                    Error::Api { status: 422, .. } => self.warn(&self.l().t("err_device_name_invalid")),
                    other => self.warn(&other.describe(&self.l())),
                },
            },
            Msg::SignedOut => {
                if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_settings(w); }
                self.model.borrow_mut().status = Status::SignedOut;
                self.refresh();
            }
        }
    }

    fn open_folder(&self) { sys::open_path(&self.settings().effective_sync_root(self.env)); }

    fn toggle_pause(&self) {
        let paused = self.model.borrow().status == Status::Paused || self.settings().paused;
        self.send(if paused { Command::Resume } else { Command::Pause });
    }

    /// Sign in again from the panel or tray (the first-run flow is the same window, without the folder steps).
    fn sign_in(self: &Rc<Self>) { self.show_onboarding(true); }

    fn pick_folder(&self) -> Option<PathBuf> { rfd::FileDialog::new().pick_folder() }

    fn set_language(self: &Rc<Self>, code: Option<&str>) {
        self.edit(|s| s.language = code.map(str::to_string));
        self.lang.set(Lang::from_setting(code.unwrap_or("")));
        self.rev.set(self.rev.get() + 1);
        let rev = self.rev.get();
        if let Some(w) = self.panel.borrow().as_ref() { bump_text!(w, rev); }
        if let Some(w) = self.onboarding.borrow().as_ref() { bump_text!(w, rev); }
        if let Some(w) = self.settings_win.borrow().as_ref() { bump_text!(w, rev); self.fill_settings(w); }
        self.refresh();
    }
}

// ───────────────────────────── sign in ─────────────────────────────

impl App {
    fn start_login(self: &Rc<Self>) {
        if let Some(old) = self.login.borrow_mut().take() { old.cancel.store(true, Ordering::SeqCst); }
        let cancel = Arc::new(AtomicBool::new(false));
        let url = Arc::new(Mutex::new(String::new()));
        let browser_failed = Arc::new(AtomicBool::new(false));
        *self.login.borrow_mut() = Some(Login { cancel: cancel.clone(), url: url.clone(), browser_failed: browser_failed.clone() });
        if let Some(w) = self.onboarding.borrow().as_ref() { w.set_signin(1); w.set_signin_error("".into()); w.set_signin_browser(true); }
        let (env, paths, lang, tx) = (self.env, self.paths.clone(), self.l(), self.msg_tx.clone());
        let device = self.settings().device_name;
        std::thread::spawn(move || {
            let failed = browser_failed.clone();
            let open = move |u: &str| { *url.lock().unwrap() = u.to_string(); if !sys::open_url(u) { failed.store(true, Ordering::SeqCst); } };
            let res = service::login(env, &paths, &device, &lang, Duration::from_secs(600), &|| cancel.load(Ordering::SeqCst), &open);
            let _ = tx.send(Msg::Login(res.map(|_| ())));
        });
    }

    fn login_finished(self: &Rc<Self>, res: Result<(), LoginFailure>) {
        *self.login.borrow_mut() = None;
        let lang = self.l();
        match res {
            Ok(()) => {
                self.send(Command::Reload);
                let onboarded = self.settings().onboarded;
                if let Some(w) = self.onboarding.borrow().as_ref() {
                    w.set_signin(0);
                    if !onboarded { w.set_step(2); self.prefill_folder(w); }
                }
                if onboarded {
                    if let Some(w) = self.onboarding.borrow().as_ref() { let _ = w.hide(); }
                    if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_settings(w); self.load_remote(); }
                }
            }
            Err(LoginFailure::Cancelled) => { if let Some(w) = self.onboarding.borrow().as_ref() { w.set_signin(0); } }
            Err(f) => {
                let key = match f { LoginFailure::Denied => "signin_denied", LoginFailure::TimedOut => "signin_timeout", _ => "signin_failed" };
                if let Some(w) = self.onboarding.borrow().as_ref() { w.set_signin(2); w.set_signin_error(lang.t(key).into()); }
            }
        }
    }
}

// ───────────────────────────── first run ─────────────────────────────

impl App {
    /// `reauth`: the person was set up before and only needs to sign in again.
    fn show_onboarding(self: &Rc<Self>, reauth: bool) {
        let w = {
            let mut slot = self.onboarding.borrow_mut();
            if slot.is_none() { *slot = Some(self.make_onboarding()); }
            slot.as_ref().unwrap().clone_strong()
        };
        w.set_staging(self.staging());
        if reauth {
            w.set_step(1);
            let _ = w.show();
            if self.login.borrow().is_none() { self.start_login(); }
            return;
        }
        let signed_in = self.token().is_some();
        if w.get_step() == 0 && signed_in { w.set_step(2); }
        if w.get_folder().is_empty() { self.prefill_folder(&w); }
        self.fill_suggestions(&w);
        let _ = w.show();
    }

    fn prefill_folder(&self, w: &OnboardingWindow) {
        let root = self.settings().effective_sync_root(self.env);
        w.set_folder(root.to_string_lossy().to_string().into());
        w.set_folder_error("".into());
    }

    fn root_error(&self, text: &str) -> Option<String> {
        let t = text.trim();
        let p = Path::new(t);
        let usable = !t.is_empty() && p.is_absolute() && !p.is_file() && p.ancestors().any(|a| a.is_dir());
        if usable { None } else { Some(self.l().t("folder_err_invalid")) }
    }

    fn fill_suggestions(&self, w: &OnboardingWindow) {
        if self.suggestions.row_count() == 0 {
            let lang = self.l();
            for s in backup::suggestions() {
                self.suggestions.push(SuggestRow { name: lang.t(&format!("backup_name_{}", s.key)).into(), path: s.path.to_string_lossy().to_string().into(), checked: false });
            }
        }
        w.set_suggestions(ModelRc::from(self.suggestions.clone()));
        self.backup_hint(w, None);
    }

    fn backup_hint(&self, w: &OnboardingWindow, error: Option<String>) {
        let text = error.unwrap_or_else(|| self.l().tf("backup_where", &[("path", &format!("{}/{}", backup::BACKUP_ROOT, self.settings().device_name))]));
        w.set_backup_hint(text.into());
    }

    fn make_onboarding(self: &Rc<Self>) -> OnboardingWindow {
        let w = OnboardingWindow::new().expect("window");
        install_text!(w, self.lang);
        bump_text!(w, self.rev.get());
        w.set_mark(self.mark.clone());
        let app = self.clone();
        let weak = w.as_weak();
        w.on_start_signin({ let app = app.clone(); move || app.start_login() });
        w.on_cancel_signin({ let app = app.clone(); move || { if let Some(l) = app.login.borrow().as_ref() { l.cancel.store(true, Ordering::SeqCst); } } });
        w.on_reopen_browser({ let app = app.clone(); move || { if let Some(l) = app.login.borrow().as_ref() { sys::open_url(&l.url.lock().unwrap()); } } });
        w.on_choose_folder({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let (Some(w), Some(picked)) = (weak.upgrade(), app.pick_folder()) else { return };
            // a folder that already holds things gets its own sub-folder, so nothing of it is mixed up with Ottili Files
            let chosen = if picked.read_dir().map(|mut d| d.next().is_some()).unwrap_or(false) { picked.join(Settings::default_sync_root(app.env).file_name().unwrap_or_default()) } else { picked };
            let text = chosen.to_string_lossy().to_string();
            w.set_folder_error(app.root_error(&text).unwrap_or_default().into());
            w.set_folder(text.into());
        } });
        w.on_folder_edited({ let (app, weak) = (app.clone(), weak.clone()); move |t| {
            if let Some(w) = weak.upgrade() { w.set_folder_error(app.root_error(t.as_str()).unwrap_or_default().into()); }
        } });
        w.on_toggle_suggestion({ let app = app.clone(); move |i, v| {
            if let Some(mut row) = app.suggestions.row_data(i as usize) { row.checked = v; app.suggestions.set_row_data(i as usize, row); }
        } });
        w.on_add_backup_folder({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let (Some(w), Some(path)) = (weak.upgrade(), app.pick_folder()) else { return };
            let root = PathBuf::from(w.get_folder().to_string());
            let lang = app.l();
            if let Err(why) = backup::check_source(&path, &root) {
                let key = if why == "overlaps_sync_folder" { "backup_err_overlap" } else { "backup_err_invalid" };
                app.backup_hint(&w, Some(lang.t(key)));
                return;
            }
            let text = path.to_string_lossy().to_string();
            let known = (0..app.suggestions.row_count()).find(|i| app.suggestions.row_data(*i).map(|r| r.path.as_str() == text).unwrap_or(false));
            match known {
                Some(i) => { if let Some(mut r) = app.suggestions.row_data(i) { r.checked = true; app.suggestions.set_row_data(i, r); } }
                None => app.suggestions.push(SuggestRow { name: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| text.clone()).into(), path: text.into(), checked: true }),
            }
            app.backup_hint(&w, None);
        } });
        w.on_skip_backup({ let app = app.clone(); move || {
            for i in 0..app.suggestions.row_count() { if let Some(mut r) = app.suggestions.row_data(i) { r.checked = false; app.suggestions.set_row_data(i, r); } }
        } });
        w.on_to_step({ let (app, weak) = (app.clone(), weak.clone()); move |n| {
            let Some(w) = weak.upgrade() else { return };
            if n == 2 && w.get_folder().is_empty() { app.prefill_folder(&w); }
            w.set_step(n);
        } });
        w.on_finish({ let (app, weak) = (app.clone(), weak.clone()); move |open| {
            let Some(w) = weak.upgrade() else { return };
            app.finish_setup(&w, open);
        } });
        w.window().on_close_requested({ let app = app.clone(); move || {
            // closing the first-run window before it is finished ends the app; nothing has been set up yet
            if !app.settings().onboarded { app.quit(); }
            slint::CloseRequestResponse::HideWindow
        } });
        w
    }

    fn finish_setup(self: &Rc<Self>, w: &OnboardingWindow, open: bool) {
        let root = PathBuf::from(w.get_folder().to_string());
        if self.root_error(&root.to_string_lossy()).is_some() || std::fs::create_dir_all(&root).is_err() {
            w.set_step(2);
            w.set_folder_error(self.l().t("folder_err_invalid").into());
            return;
        }
        let mut picked = vec![];
        for i in 0..self.suggestions.row_count() {
            if let Some(r) = self.suggestions.row_data(i) {
                let p = PathBuf::from(r.path.to_string());
                if r.checked && backup::check_source(&p, &root).is_ok() { picked.push(backup::folder_for(&p)); }
            }
        }
        let on = self.settings().autostart;
        self.edit(|s| {
            s.sync_root = Some(root.clone());
            for b in picked { if !s.backups.iter().any(|x| x.id == b.id) { s.backups.push(b); } }
            s.paused = false;
            s.onboarded = true;
        });
        autostart::set(self.env, on);
        self.link_shell(&root);
        let _ = w.hide();
        if open { sys::open_path(&root); }
        if self.tray.borrow().is_none() { self.show_panel(); }
    }
}

// ───────────────────────────── the panel ─────────────────────────────

impl App {
    fn show_panel(self: &Rc<Self>) {
        if !self.settings().onboarded { self.show_onboarding(false); return; }
        let w = {
            let mut slot = self.panel.borrow_mut();
            if slot.is_none() { *slot = Some(self.make_panel()); }
            slot.as_ref().unwrap().clone_strong()
        };
        view::fill_panel(&w, &self.model.borrow(), &self.l(), self.staging(), now_secs());
        let _ = w.show();
    }

    fn make_panel(self: &Rc<Self>) -> PanelWindow {
        let w = PanelWindow::new().expect("window");
        install_text!(w, self.lang);
        bump_text!(w, self.rev.get());
        w.set_mark(self.mark.clone());
        let app = self.clone();
        w.on_open_folder({ let app = app.clone(); move || app.open_folder() });
        w.on_open_web({ let app = app.clone(); move || { sys::open_url(&app.env.base_url()); } });
        w.on_sync_now({ let app = app.clone(); move || app.send(Command::SyncNow) });
        w.on_toggle_pause({ let app = app.clone(); move || app.toggle_pause() });
        w.on_open_settings({ let app = app.clone(); move || app.show_settings() });
        w.on_sign_in({ let app = app.clone(); move || app.sign_in() });
        w.on_quit({ let app = app.clone(); move || app.quit() });
        w.on_confirm_deletions({ let app = app.clone(); move || { app.send(Command::ConfirmDeletions); app.model.borrow_mut().held = 0; app.refresh(); } });
        w.on_keep_files({ let app = app.clone(); move || { app.forget_memory(); app.model.borrow_mut().held = 0; app.refresh(); } });
        w.window().on_close_requested({ let app = app.clone(); move || {
            // with no tray icon there would be no way back to the window, so closing it ends the app
            if app.tray.borrow().is_none() { app.quit(); }
            slint::CloseRequestResponse::HideWindow
        } });
        w
    }
}

// ───────────────────────────── settings ─────────────────────────────

impl App {
    fn show_settings(self: &Rc<Self>) {
        if !self.settings().onboarded { self.show_onboarding(false); return; }
        let w = {
            let mut slot = self.settings_win.borrow_mut();
            if slot.is_none() { *slot = Some(self.make_settings()); }
            slot.as_ref().unwrap().clone_strong()
        };
        self.fill_settings(&w);
        self.load_remote();
        let _ = w.show();
    }

    /// Computers and spaces come from the server, so they load in the background. The rename
    /// capability is asked once per run: a door that does not know the route is answered with a
    /// plain 404, and the feature stays hidden for the whole run.
    fn load_remote(&self) {
        let Some(api) = self.api() else { return };
        let probe = self.rename_ok.get().is_none();
        let tx = self.msg_tx.clone();
        std::thread::spawn(move || {
            if probe {
                // Offline or another refusal is not "unsupported": leave the question open and ask again later.
                if let Ok(supported) = api.device_rename_supported() { let _ = tx.send(Msg::RenameCapable(supported)); }
            }
            let _ = tx.send(Msg::Devices(api.devices().map_err(|e| e.to_string())));
            let _ = tx.send(Msg::Spaces(api.overview(None).map(|o| o.spaces).map_err(|e| e.to_string())));
        });
    }

    fn device_row(&self, d: Device) -> DeviceRow {
        let lang = self.l();
        let seen = chrono::DateTime::parse_from_rfc3339(&d.last_seen_at).map(|t| fmt::ago(&lang, t.timestamp(), now_secs())).unwrap_or_default();
        DeviceRow { id: d.id.into(), name: d.name.into(), os: d.os.into(), seen: seen.into(), current: d.current }
    }

    /// Close the rename line, wherever it is.
    fn stop_renaming(&self) {
        if let Some(w) = self.settings_win.borrow().as_ref() { w.set_renaming_id("".into()); }
    }

    /// Ask the server for the computer list again, after a rename or a removal changed it.
    fn reload_devices(&self) {
        let Some(api) = self.api() else { return };
        let tx = self.msg_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Devices(api.devices().map_err(|e| e.to_string())));
        });
    }

    fn fill_spaces(&self, w: &SettingsWindow) {
        let s = self.settings();
        let spaces = self.spaces.borrow();
        let names = service::space_folder_names(&spaces, &self.l());
        let rows: Vec<SpaceRow> = spaces.iter().zip(names).map(|(sp, name)| SpaceRow { id: sp.id.clone().into(), name: name.into(), included: !s.excluded_spaces.contains(&sp.id) }).collect();
        w.set_spaces(ModelRc::new(VecModel::from(rows)));
    }

    fn fill_settings(&self, w: &SettingsWindow) {
        let lang = self.l();
        let s = self.settings();
        w.set_mark(self.mark.clone());
        w.set_staging(self.staging());
        let signed_in = self.token().is_some();
        w.set_signed_in(signed_in);
        w.set_rename_supported(self.rename_ok.get() == Some(true));
        // The account line shows this computer's name as the server knows it, so a rename is visible right away.
        let shown = if signed_in {
            self.devices.borrow().iter().find(|d| d.current).map(|d| d.name.clone()).unwrap_or_else(|| s.device_name.clone())
        } else { s.device_name.clone() };
        w.set_account_line(format!("{} · {}", lang.t("account_signed_in"), shown).into());
        w.set_sync_folder(s.effective_sync_root(self.env).to_string_lossy().to_string().into());
        self.fill_spaces(w);
        let names = backup::display_names(&s.backups);
        let now = now_secs();
        let last_of = |id: &str| self.store.as_ref()
            .and_then(|st| st.kv_get(&format!("backup_last:backup:{id}")))
            .and_then(|v| v.parse::<i64>().ok())
            .map(|at| lang.tf("backup_last", &[("time", &fmt::ago(&lang, at, now))]))
            .unwrap_or_default();
        let rows: Vec<BackupRow> = s.backups.iter().zip(names).map(|(b, name)| BackupRow {
            id: b.id.clone().into(), name: name.into(), path: b.path.to_string_lossy().to_string().into(), enabled: b.enabled, keep_deleted: b.keep_deleted, last: last_of(&b.id).into(),
        }).collect();
        w.set_backups(ModelRc::new(VecModel::from(rows)));
        w.set_backup_where(lang.tf("backup_where", &[("path", &format!("{}/{}", backup::BACKUP_ROOT, s.device_name))]).into());
        let mut names: Vec<SharedString> = vec![lang.t("general_language_system").into()];
        names.extend(i18n::languages().into_iter().map(|(_, n)| SharedString::from(n)));
        w.set_languages(ModelRc::new(VecModel::from(names)));
        let idx = s.language.as_deref().and_then(|c| i18n::languages().iter().position(|(code, _)| *code == c)).map(|i| i as i32 + 1).unwrap_or(0);
        w.set_language_index(idx);
        w.set_autostart(autostart::is_on(self.env));
        w.set_notifications(s.notifications);
        let limit = |n: u64| if n == 0 { String::new() } else { n.to_string() };
        w.set_upload_limit(limit(s.upload_limit_kbps as u64).into());
        w.set_download_limit(limit(s.download_limit_kbps as u64).into());
        w.set_max_file(limit(s.max_file_mb).into());
        w.set_server(self.env.base_url().into());
        w.set_version(lang.tf("advanced_version", &[("version", env!("CARGO_PKG_VERSION"))]).into());
        w.set_ignore_text(s.ignore.join(", ").into());
    }

    fn make_settings(self: &Rc<Self>) -> SettingsWindow {
        let w = SettingsWindow::new().expect("window");
        install_text!(w, self.lang);
        bump_text!(w, self.rev.get());
        let app = self.clone();
        let weak = w.as_weak();

        w.on_sign_out({ let app = app.clone(); move || {
            let (api, env, paths, tx) = (app.api(), app.env, app.paths.clone(), app.msg_tx.clone());
            std::thread::spawn(move || {
                if let Some(a) = api { let _ = a.sign_out(); }
                TokenStore::new(env, &paths).clear();
                let _ = tx.send(Msg::SignedOut);
            });
            app.send(Command::Reload);
        } });
        w.on_sign_in({ let app = app.clone(); move || app.sign_in() });
        w.on_remove_device({ let app = app.clone(); move |id| {
            let (Some(api), tx) = (app.api(), app.msg_tx.clone()) else { return };
            let id = id.to_string();
            std::thread::spawn(move || {
                let _ = api.revoke_device(&id);
                let _ = tx.send(Msg::Devices(api.devices().map_err(|e| e.to_string())));
            });
        } });
        w.on_rename_start({ let (app, weak) = (app.clone(), weak.clone()); move |id| {
            let Some(w) = weak.upgrade() else { return };
            let name = app.devices.borrow().iter().find(|d| d.id == id.as_str()).map(|d| d.name.clone()).unwrap_or_default();
            w.set_rename_text(name.into());
            w.set_renaming_id(id);
        } });
        w.on_rename_cancel({ let (app, weak) = (app.clone(), weak.clone()); move || {
            if let Some(w) = weak.upgrade() { w.set_renaming_id("".into()); }
            let _ = app;
        } });
        w.on_rename_commit({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let (Some(api), Some(w), tx) = (app.api(), weak.upgrade(), app.msg_tx.clone()) else { return };
            let id = w.get_renaming_id().to_string();
            if id.is_empty() { return; }
            let name = w.get_rename_text().trim().to_string();
            if name.is_empty() { w.set_renaming_id("".into()); return; } // an empty line is a quiet cancel
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Renamed(api.rename_device(&id, &name).map(|_| name)));
            });
        } });
        w.on_move_folder({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let Some(picked) = app.pick_folder() else { return };
            let target = if picked.read_dir().map(|mut d| d.next().is_some()).unwrap_or(false) { picked.join(Settings::default_sync_root(app.env).file_name().unwrap_or_default()) } else { picked };
            app.move_root(target);
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_toggle_space({ let (app, weak) = (app.clone(), weak.clone()); move |i, included| {
            let Some(id) = app.spaces.borrow().get(i as usize).map(|s| s.id.clone()) else { return };
            app.edit(|s| { s.excluded_spaces.retain(|x| *x != id); if !included { s.excluded_spaces.push(id.clone()); } });
            if let Some(w) = weak.upgrade() { app.fill_spaces(&w); }
        } });
        w.on_add_backup({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let Some(path) = app.pick_folder() else { return };
            let lang = app.l();
            let s = app.settings();
            if let Err(why) = backup::check_source(&path, &s.effective_sync_root(app.env)) {
                app.warn(&lang.t(if why == "overlaps_sync_folder" { "backup_err_overlap" } else { "backup_err_invalid" }));
                return;
            }
            let b = backup::folder_for(&path);
            if s.backups.iter().any(|x| x.id == b.id) { app.warn(&lang.t("backup_err_twice")); return; }
            app.edit(|s| s.backups.push(b));
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_remove_backup({ let (app, weak) = (app.clone(), weak.clone()); move |id| {
            app.edit(|s| s.backups.retain(|b| b.id != id.as_str()));
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_toggle_backup_keep({ let (app, weak) = (app.clone(), weak.clone()); move |id, keep| {
            app.edit(|s| { if let Some(b) = s.backups.iter_mut().find(|b| b.id == id.as_str()) { b.keep_deleted = keep; } });
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_language_changed({ let app = app.clone(); move |i| {
            let code = if i <= 0 { None } else { i18n::languages().get(i as usize - 1).map(|(c, _)| *c) };
            app.set_language(code);
        } });
        w.on_autostart_changed({ let app = app.clone(); move |on| {
            let ok = autostart::set(app.env, on);
            app.edit(|s| s.autostart = if ok { on } else { s.autostart });
        } });
        w.on_notifications_changed({ let app = app.clone(); move |on| app.edit(|s| s.notifications = on) });
        w.on_limits_changed({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let Some(w) = weak.upgrade() else { return };
            let num = |s: SharedString| s.trim().parse::<u64>().unwrap_or(0);
            let (up, down, max) = (num(w.get_upload_limit()), num(w.get_download_limit()), num(w.get_max_file()));
            app.edit(|s| { s.upload_limit_kbps = up.min(u32::MAX as u64) as u32; s.download_limit_kbps = down.min(u32::MAX as u64) as u32; s.max_file_mb = max; });
        } });
        w.on_ignore_changed({ let app = app.clone(); move |t| {
            let list: Vec<String> = t.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
            app.edit(|s| s.ignore = list);
        } });
        w.on_open_log({ let app = app.clone(); move || sys::open_file(&app.paths.log_file()) });
        w.on_open_data({ let app = app.clone(); move || sys::open_path(&app.paths.data_dir) });
        w.on_reset_memory({ let app = app.clone(); move || app.forget_memory() });
        w.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);
        w
    }

    /// Move the sync folder. The folder itself moves along when it can; otherwise the new place is filled again from the server.
    fn move_root(&self, new: PathBuf) {
        let lang = self.l();
        if self.root_error(&new.to_string_lossy()).is_some() { self.warn(&lang.t("folder_err_invalid")); return; }
        let old = self.settings().effective_sync_root(self.env);
        if old == new { return; }
        self.send(Command::Pause);
        let moved = old.is_dir() && !new.exists() && new.parent().map(|p| p.is_dir()).unwrap_or(false) && std::fs::rename(&old, &new).is_ok();
        if !moved {
            if std::fs::create_dir_all(&new).is_err() { self.warn(&lang.t("folder_err_invalid")); self.send(Command::Resume); return; }
            // the old folder stays untouched; the new one is compared with the server from scratch
            if let Some(st) = &self.store { let _ = st.clear_all(); }
        }
        let _ = shell::unlink(self.env, &self.paths, &old);
        self.edit(|s| { s.sync_root = Some(new.clone()); s.paused = false; });
        self.link_shell(&new);
    }

    /// Sidebar entry and folder picture; best effort, the folder works without them.
    fn link_shell(&self, root: &Path) {
        if let Err(e) = shell::link(self.env, &self.paths, root) { eprintln!("Ottili Files: file manager integration: {e}"); }
    }
}
