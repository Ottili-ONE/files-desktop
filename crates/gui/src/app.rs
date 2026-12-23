//! The running app: creates the windows when they are needed, feeds them from the sync worker, and
//! reacts to the tray. No sync rules live here; everything goes through `ottili-files-core`.
use crate::icon::{self, Badge};
use crate::text::Shared;
use crate::tray::{self, Cmd, Tray};
use crate::{autostart, filemanager, bump_text, install_text, notify, shell, sys, view};
use crate::{BackupRow, DeviceRow, FolderRow, OnboardingWindow, PanelWindow, SettingsWindow, SuggestRow};
use ottili_files_core::api::{Api, Device};
use ottili_files_core::backup;
use ottili_files_core::choose;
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
use std::collections::BTreeSet;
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
    /// The spaces with their folders.
    Folders(Result<Vec<choose::Tree>, String>),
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
    trees: RefCell<Vec<choose::Tree>>,
    /// Why the list of folders is not there, if it could not be read.
    trees_failed: Cell<bool>,
    open_folders: RefCell<BTreeSet<String>>,
    /// When a failed file was last announced.
    said_failed: Cell<i64>,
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
        trees: RefCell::new(vec![]),
        trees_failed: Cell::new(false),
        open_folders: RefCell::new(BTreeSet::new()),
        said_failed: Cell::new(0),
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
    if settings.onboarded {
        app.link_shell(&settings.effective_sync_root(app.env));
        filemanager::refresh(app.env, &app.paths, &app.l());
    }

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
        let Some(st) = &self.store else { return };
        let mut m = self.model.borrow_mut();
        m.activity = st.recent(60).unwrap_or_default();
        m.conflicts_seen = st.kv_get("conflicts_seen").and_then(|v| v.parse().ok()).unwrap_or(0);
        m.backup_switched_off = st.kv_get("backup_switched_off").as_deref() == Some("1");
    }

    fn remember(&self, key: &str, value: &str) {
        if let Some(st) = &self.store { let _ = st.kv_set(key, value); }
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

    /// "Keep the files" on the question about many deletions.
    fn keep_files(&self) {
        if cfg!(unix) { self.send(Command::KeepFiles); return; }
        self.reset_memory();
    }

    /// Compare everything again, without deleting any file.
    fn reset_memory(&self) {
        if cfg!(unix) { self.send(Command::ResetMemory); return; }
        self.send(Command::Pause);
        if let Some(st) = &self.store { let _ = st.clear_all(); }
        self.send(Command::Reload);
        self.send(Command::Resume);
    }

    /// Show a file of the lists in the web app; the app itself if the server does not have it yet.
    fn web_file(&self, path: &str) {
        let url = self.daemon.borrow().as_ref().and_then(|d| d.board.lookup(&[PathBuf::from(path)]).pop().and_then(|i| i.url));
        sys::open_url(&url.unwrap_or_else(|| self.env.base_url()));
    }

    fn notice_action(self: &Rc<Self>, id: &str, first: bool) {
        match id {
            "quota" => { sys::open_url(&self.env.base_url()); }
            "folder" => self.show_settings_at(1),
            "backup-account" => {
                self.remember("backup_switched_off", "");
                if first { self.show_settings_at(2); }
            }
            _ => {
                let Some(number) = id.strip_prefix("conflict:") else { return };
                if first {
                    let m = self.model.borrow();
                    if let Some(a) = m.activity.iter().find(|a| a.id.to_string() == number) {
                        // The copy of this computer lies next to the file of the name.
                        sys::reveal(&view::local_of(&m.root, &a.path));
                    }
                }
                self.remember("conflicts_seen", number);
            }
        }
        self.load_activity();
        self.refresh();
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
                    if matches!(s, Status::DiskFull) && !matches!(m.status, Status::DiskFull) { say.push(lang.t("notify_disk_full")); }
                    if let Status::Attention { detail } = &s {
                        // A round ended with a real error: the person should hear about it, not only see it.
                        if !detail.is_empty() && !matches!(m.status, Status::Attention { .. }) { say.push(lang.t("notify_error")); }
                    }
                    m.status = s;
                }
                Update::Item { kind, path, ok, .. } => {
                    reload_activity = true;
                    // A backup file that did not go up is not part of any status: say it, but not for every round.
                    if !ok && kind == "error" && now_secs() - self.said_failed.get() > 3600 {
                        self.said_failed.set(now_secs());
                        say.push(lang.t("notify_error"));
                    }
                    if kind == "conflict" {
                        let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(path);
                        say.push(lang.tf("notify_conflict", &[("name", &name)]));
                    }
                }
                Update::Quota(q) => m.quota = Some(q),
                Update::BackupState => { backup_done = true; reload_activity = true; }
                Update::Files { files, more } => { m.files = files; m.more = more; }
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
        let settings = self.settings();
        {
            let mut m = self.model.borrow_mut();
            m.root = settings.effective_sync_root(self.env);
            m.paused_until = settings.paused_until;
        }
        if let Some(p) = self.panel.borrow().as_ref() { view::fill_panel(p, &self.model.borrow(), &lang, self.staging(), now_secs()); }
        if let Some(t) = self.tray.borrow().as_ref() { t.update(&self.tray_model()); }
    }

    fn tray_model(&self) -> tray::Model {
        let lang = self.l();
        let m = self.model.borrow();
        let h = view::headline(&m.status, m.paused_until, &lang, now_secs());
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
            Msg::Folders(res) => {
                self.trees_failed.set(res.is_err());
                if let Ok(trees) = res { *self.trees.borrow_mut() = trees; }
                if let Some(w) = self.settings_win.borrow().as_ref() { self.fill_folders(w); }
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
        filemanager::refresh(self.env, &self.paths, &self.l());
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
                self.suggestions.push(SuggestRow { name: lang.t(&format!("backup_name_{}", s.key)).into(), path: s.path.to_string_lossy().to_string().into(), checked: false, icon: s.key.into() });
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
                None => app.suggestions.push(SuggestRow { name: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| text.clone()).into(), path: text.into(), checked: true, icon: "folder".into() }),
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
                if r.checked && backup::check_source(&p, &root).is_ok() { picked.push(p); }
            }
        }
        let on = self.settings().autostart;
        self.edit(|s| {
            s.sync_root = Some(root.clone());
            for path in &picked { backup::add(&mut s.backups, path); }
            s.paused = false;
            s.onboarded = true;
        });
        autostart::set(self.env, on);
        self.link_shell(&root);
        filemanager::first_run(self.env, &self.paths, &self.l());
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
        w.set_pause_menu(false);
        self.refresh();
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
        w.on_open_settings({ let app = app.clone(); move || app.show_settings() });
        w.on_sign_in({ let app = app.clone(); move || app.sign_in() });
        w.on_quit({ let app = app.clone(); move || app.quit() });
        w.on_confirm_deletions({ let app = app.clone(); move || { app.send(Command::ConfirmDeletions); app.model.borrow_mut().held = 0; app.refresh(); } });
        w.on_keep_files({ let app = app.clone(); move || { app.keep_files(); app.model.borrow_mut().held = 0; app.refresh(); } });
        w.on_resume({ let app = app.clone(); move || app.send(Command::Resume) });
        w.on_pause_for({ let app = app.clone(); move |hours| app.send(if hours > 0 { Command::PauseFor(hours as u32) } else { Command::Pause }) });
        w.on_notice_action({ let app = app.clone(); move |id, first| app.notice_action(id.as_str(), first) });
        w.on_show_file(|path| sys::reveal(Path::new(path.as_str())));
        w.on_web_file({ let app = app.clone(); move |path| app.web_file(path.as_str()) });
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
    fn show_settings_at(self: &Rc<Self>, tab: i32) {
        self.show_settings();
        if let Some(w) = self.settings_win.borrow().as_ref() { w.set_tab(tab); }
    }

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
        let lang = self.l();
        std::thread::spawn(move || {
            if probe {
                // Offline or another refusal is not "unsupported": leave the question open and ask again later.
                if let Ok(supported) = api.device_rename_supported() { let _ = tx.send(Msg::RenameCapable(supported)); }
            }
            let _ = tx.send(Msg::Devices(api.devices().map_err(|e| e.to_string())));
            let _ = tx.send(Msg::Folders(folder_trees(&api, lang)));
        });
    }

    fn device_row(&self, d: Device) -> DeviceRow {
        let lang = self.l();
        let seen = chrono::DateTime::parse_from_rfc3339(&d.last_seen_at).map(|t| fmt::ago(&lang, t.timestamp(), now_secs())).unwrap_or_default();
        let (os, desktop) = match d.os.as_str() { "windows" => ("Windows", true), "macos" => ("macOS", false), "linux" => ("Linux", false), other => (other, false) };
        DeviceRow { id: d.id.into(), name: d.name.into(), os: os.into(), seen: seen.into(), current: d.current, desktop }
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

    fn fill_folders(&self, w: &SettingsWindow) {
        let s = self.settings();
        let trees = self.trees.borrow();
        let rows: Vec<FolderRow> = choose::lines(&trees, &self.open_folders.borrow(), &s.excluded_spaces, &s.excluded_folders).into_iter()
            .map(|l| FolderRow { id: l.id.into(), name: l.name.into(), depth: l.depth as i32, checked: l.checked, expandable: l.expandable, expanded: l.expanded })
            .collect();
        let note = if !rows.is_empty() { String::new() } else if self.trees_failed.get() { self.l().t("sync_folders_failed") } else { self.l().t("sync_loading") };
        w.set_folders_note(note.into());
        w.set_folders(ModelRc::new(VecModel::from(rows)));
    }

    /// The folders that can be saved: Desktop, Documents and Pictures of this computer, then what was added.
    fn backup_rows(&self, s: &Settings) -> Vec<BackupRow> {
        let lang = self.l();
        let now = now_secs();
        let names = backup::display_names(&s.backups);
        let kv = |what: &str, id: &str| self.store.as_ref().and_then(|st| st.kv_get(&format!("backup_{what}:backup:{id}"))).filter(|v| !v.is_empty());
        let row = |name: String, path: &Path, icon: &str, entry: Option<usize>, custom: bool| {
            let b = entry.map(|i| &s.backups[i]);
            let enabled = b.is_some_and(|b| b.enabled);
            let id = b.map(|b| b.id.clone()).unwrap_or_default();
            let ago = |v: String| v.parse::<i64>().ok().map(|at| fmt::ago(&lang, at, now));
            let (state, tone) = if !enabled {
                (if b.is_some() { lang.t("backup_state_off") } else { String::new() }, "off")
            } else if kv("running", &id).is_some() {
                (lang.t("backup_state_running"), "busy")
            } else if let Some(why) = kv("error", &id) {
                (lang.t(match why.as_str() { "folder_missing" => "backup_state_missing", "offline" => "err_offline", _ => "backup_state_error" }), "problem")
            } else if let Some(count) = kv("held", &id) {
                (lang.tf("backup_state_held", &[("count", &count)]), "ok")
            } else if let Some(checked) = kv("checked", &id).and_then(ago) {
                let saved = kv("last", &id).and_then(ago);
                (match saved {
                    Some(saved) => lang.tf("backup_state_ok_saved", &[("time", &checked), ("saved", &saved)]),
                    None => lang.tf("backup_state_ok", &[("time", &checked)]),
                }, "ok")
            } else {
                (lang.t("backup_state_waiting"), "busy")
            };
            BackupRow {
                id: id.into(), name: name.into(), path: path.to_string_lossy().into_owned().into(), icon: icon.into(), enabled,
                keep_deleted: b.is_none_or(|b| b.keep_deleted), state: state.into(), tone: tone.into(), custom,
            }
        };
        let standard = backup::suggestions();
        let mut rows: Vec<BackupRow> = standard.iter().map(|known| {
            let entry = s.backups.iter().position(|b| b.path == known.path && !b.removed);
            row(lang.t(&format!("backup_name_{}", known.key)), &known.path, known.key, entry, false)
        }).collect();
        for (i, b) in s.backups.iter().enumerate().filter(|(_, b)| !b.removed && !standard.iter().any(|k| k.path == b.path)) {
            rows.push(row(names[i].clone(), &b.path, "folder", Some(i), true));
        }
        rows
    }

    /// Switch the backup of one folder on or off, or add it.
    fn set_backup(&self, path: &Path, on: bool) {
        if on {
            let root = self.settings().effective_sync_root(self.env);
            if let Err(why) = backup::check_source(path, &root) {
                self.warn(&self.l().t(if why == "overlaps_sync_folder" { "backup_err_overlap" } else { "backup_err_invalid" }));
                return;
            }
            self.remember("backup_switched_off", "");
            self.edit(|s| backup::add(&mut s.backups, path));
        } else {
            self.edit(|s| backup::turn_off(&mut s.backups, path));
        }
    }

    fn fill_settings(&self, w: &SettingsWindow) {
        let lang = self.l();
        let s = self.settings();
        w.set_mark(self.mark.clone());
        w.set_staging(self.staging());
        let signed_in = self.token().is_some();
        w.set_signed_in(signed_in);
        w.set_rename_supported(self.rename_ok.get() == Some(true));
        // Signed in, the line shows this computer's name as the server knows it, so a rename is
        // visible right away; signed out, it says so instead of claiming a session (view::account_line).
        let shown = if signed_in {
            self.devices.borrow().iter().find(|d| d.current).map(|d| d.name.clone()).unwrap_or_else(|| s.device_name.clone())
        } else { s.device_name.clone() };
        w.set_account_line(view::account_line(signed_in, &shown, &lang).into());
        w.set_sync_folder(s.effective_sync_root(self.env).to_string_lossy().to_string().into());
        self.fill_folders(w);
        w.set_backups(ModelRc::new(VecModel::from(self.backup_rows(&s))));
        w.set_backup_where(lang.tf("backup_where", &[("path", &format!("{}/{}", backup::BACKUP_ROOT, s.device_name))]).into());
        let mut names: Vec<SharedString> = vec![lang.t("general_language_system").into()];
        names.extend(i18n::languages().into_iter().map(|(_, n)| SharedString::from(n)));
        w.set_languages(ModelRc::new(VecModel::from(names)));
        let idx = s.language.as_deref().and_then(|c| i18n::languages().iter().position(|(code, _)| *code == c)).map(|i| i as i32 + 1).unwrap_or(0);
        w.set_language_index(idx);
        w.set_autostart(autostart::is_on(self.env));
        w.set_notifications(s.notifications);
        let marks = filemanager::state(&lang);
        w.set_marks_supported(marks.supported);
        w.set_marks_on(marks.on);
        w.set_marks_note(marks.note.into());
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
        w.on_remove_start({ let weak = weak.clone(); move |id| {
            let Some(w) = weak.upgrade() else { return };
            w.set_removing_id(id);
        } });
        w.on_remove_cancel({ let weak = weak.clone(); move || {
            if let Some(w) = weak.upgrade() { w.set_removing_id("".into()); }
        } });
        w.on_remove_confirm({ let (app, weak) = (app.clone(), weak.clone()); move |id| {
            if let Some(w) = weak.upgrade() { w.set_removing_id("".into()); }
            // This computer's own row never offers Remove, and a stray call for it would sign this
            // computer out: it is ignored rather than obeyed.
            if app.devices.borrow().iter().any(|d| d.id == id.as_str() && d.current) { return; }
            let (Some(api), tx) = (app.api(), app.msg_tx.clone()) else { return };
            let id = id.to_string();
            std::thread::spawn(move || {
                let _ = api.revoke_device(&id);
                // The door's list is the truth afterwards: whatever happened to the request, the
                // window shows the computers that are really there.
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
        w.on_open_sync_folder({ let app = app.clone(); move || app.open_folder() });
        w.on_toggle_folder({ let (app, weak) = (app.clone(), weak.clone()); move |id, on| {
            let trees = app.trees.borrow().clone();
            app.edit(|s| choose::set(&trees, &mut s.excluded_spaces, &mut s.excluded_folders, id.as_str(), on));
            if let Some(w) = weak.upgrade() { app.fill_folders(&w); }
        } });
        w.on_expand_folder({ let (app, weak) = (app.clone(), weak.clone()); move |id| {
            { let mut open = app.open_folders.borrow_mut(); if !open.remove(id.as_str()) { open.insert(id.to_string()); } }
            if let Some(w) = weak.upgrade() { app.fill_folders(&w); }
        } });
        w.on_add_backup({ let (app, weak) = (app.clone(), weak.clone()); move || {
            let Some(path) = app.pick_folder() else { return };
            if app.settings().backups.iter().any(|x| x.path == path && x.enabled) { app.warn(&app.l().t("backup_err_twice")); return; }
            app.set_backup(&path, true);
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_set_backup({ let (app, weak) = (app.clone(), weak.clone()); move |path, on| {
            app.set_backup(Path::new(path.as_str()), on);
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_remove_backup({ let (app, weak) = (app.clone(), weak.clone()); move |id| {
            app.edit(|s| backup::remove(&mut s.backups, id.as_str()));
            if let Some(w) = weak.upgrade() { app.fill_settings(&w); }
        } });
        w.on_quit({ let app = app.clone(); move || app.quit() });
        w.on_marks_changed({ let (app, weak) = (app.clone(), weak.clone()); move |on| {
            filemanager::set(app.env, &app.paths, &app.l(), on);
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
        w.on_reset_memory({ let app = app.clone(); move || app.reset_memory() });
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
            // the old folder stays untouched; the new one is compared with the server from scratch. The engine of
            // Linux and macOS notices the new place itself.
            if cfg!(not(unix)) { if let Some(st) = &self.store { let _ = st.clear_all(); } }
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

/// Every space with its folders. The place the backups are stored in is not offered: it is never mirrored.
fn folder_trees(api: &Api, lang: Lang) -> Result<Vec<choose::Tree>, String> {
    let spaces = api.overview(None).map_err(|e| e.to_string())?.spaces;
    let names = service::space_folder_names(&spaces, &lang);
    spaces.into_iter().zip(names).map(|(space, name)| {
        // The older engine of Windows leaves out whole spaces only: offer nothing finer there, it would do nothing.
        let mut folders = if cfg!(unix) { api.overview(Some(&space.id)).map_err(|e| e.to_string())?.listing.folders } else { Vec::new() };
        if space.kind == "private" { folders.retain(|f| !(f.parent_id.is_none() && f.name == backup::BACKUP_ROOT)); }
        Ok(choose::Tree { id: space.id, name, folders })
    }).collect()
}

// ───────────────────────────── headless E2E driver ─────────────────────────────

/// Drives the real settings window — the same `App`, the same Slint callbacks, the same message
/// pump — headlessly against a live Files BFF, to prove the device flows (rename, remove) end to
/// end with a person's window rather than a CLI command. Only built with `--features e2e`; it
/// never enters a shipping binary.
///
/// A "flow" is one `scenario_*` function plus one line in [`scenarios`]; `OTTILI_E2E_SCENARIO`
/// picks one by name. The run is configured through the environment (see `run`); every check
/// appends one JSON line `{id, what, expect, actual, pass}` to `OTTILI_E2E_OUT` and to stdout —
/// the same shape the CLI E2E records, so one tool reads both.
#[cfg(feature = "e2e")]
pub mod e2e {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use slint::PlatformError;

    /// A windowing system that needs no display: windows exist, properties move, nothing draws.
    struct Headless;
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    /// The record of one run, in the shape of the CLI E2E's results file.
    struct Rec { file: Option<std::fs::File>, passed: usize, total: usize }

    fn jstr(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    impl Rec {
        fn new(path: Option<&str>) -> Rec {
            let file = path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
            Rec { file, passed: 0, total: 0 }
        }

        fn record(&mut self, id: &str, what: &str, expect: &str, actual: &str, pass: bool) {
            self.total += 1;
            if pass { self.passed += 1; }
            let line = format!(r#"{{"id":{},"what":{},"expect":{},"actual":{},"pass":{}}}"#, jstr(id), jstr(what), jstr(expect), jstr(actual), pass);
            println!("{line}");
            if let Some(f) = &mut self.file {
                use std::io::Write;
                let _ = writeln!(f, "{line}");
            }
            eprintln!("{} {id} — {what} (actual: {actual})", if pass { "PASS" } else { "FAIL" });
        }

        fn summary(&self) -> i32 {
            eprintln!("{}/{} checks passed", self.passed, self.total);
            if self.total > 0 && self.passed == self.total { 0 } else { 1 }
        }
    }

    /// Drains the app's message pump — the very pump its timer drives in a real run — until
    /// `cond` holds or the deadline passes. Returns whether `cond` ever held. Generic over the
    /// window so every flow (and any future one) drives its own window through the same pump.
    fn pump<W>(app: &Rc<App>, w: &W, secs: f64, cond: impl Fn(&W) -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs_f64(secs);
        loop {
            app.tick();
            if cond(w) { return true; }
            if std::time::Instant::now() >= deadline { return false; }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Lets the pump run for a while with nothing to wait for: gives background answers a
    /// chance to arrive before a check declares that nothing happened.
    fn settle<W>(app: &Rc<App>, w: &W, secs: f64) { pump(app, w, secs, |_| false); }

    fn rows(w: &SettingsWindow) -> Vec<DeviceRow> {
        let m = w.get_devices();
        (0..m.row_count()).filter_map(|i| m.row_data(i)).collect()
    }

    fn current_row(w: &SettingsWindow) -> Option<DeviceRow> { rows(w).into_iter().find(|r| r.current) }

    /// What the door holds right now, asked with the app's own token — the server's truth, not
    /// the window's idea of it. The refusal travels with the answer: an empty list from a healthy
    /// token and an empty list from a token the door refuses look the same in a bare Vec, and
    /// during the first remove-flow runs they meant completely different things.
    fn door_state(app: &App) -> (Vec<(String, String, bool)>, Option<String>) {
        let Some(api) = app.api() else { return (vec![], Some("this profile has no API".into())) };
        match api.devices() {
            Ok(ds) => (ds.into_iter().map(|d| (d.id, d.name, d.current)).collect(), None),
            Err(e) => (vec![], Some(e.to_string())),
        }
    }

    /// The refusal, for a check's `actual` line: nothing when the door answered, the reason when
    /// it did not.
    fn door_refusal(refused: &Option<String>) -> String {
        refused.as_ref().map(|why| format!(", door refused the app's own token: {why}")).unwrap_or_default()
    }

    /// Builds the app exactly like `run` does, minus the parts that need a desktop: no sync
    /// worker, no tray icon. The windows, the message pump and the door traffic are the real ones.
    fn build() -> Option<Rc<App>> {
        let env = Env::Prod;
        let paths = Paths::for_env(env).ok()?;
        let settings = Settings::load(&paths.settings_file());
        let lang: Shared = Rc::new(Cell::new(Lang::from_setting(&settings.language.clone().unwrap_or_default())));
        let (tray_tx, tray_rx) = channel();
        let (msg_tx, msg_rx) = channel();
        Some(Rc::new(App {
            env,
            lang,
            rev: Cell::new(1),
            mark: icon::image(128, Badge::None),
            daemon: RefCell::new(None),
            model: RefCell::new(view::Model::default()),
            store: Store::open(&paths.state_db()).ok(),
            paths,
            tray: RefCell::new(None),
            tray_tried: Cell::new(true), // no tray on a headless run: the window is the only way in
            tray_tx, tray_rx, msg_tx, msg_rx,
            panel: RefCell::new(None),
            settings_win: RefCell::new(None),
            onboarding: RefCell::new(None),
            login: RefCell::new(None),
            trees: RefCell::new(vec![]),
        trees_failed: Cell::new(false),
        open_folders: RefCell::new(BTreeSet::new()),
        said_failed: Cell::new(0),
            devices: RefCell::new(vec![]),
            rename_ok: Cell::new(None),
            suggestions: Rc::new(VecModel::default()),
            background: false,
            ticks: Cell::new(0),
        }))
    }

    /// The new door: everything a person can do with the rename line, done through the window.
    fn scenario_rename(app: &Rc<App>, w: &SettingsWindow, rec: &mut Rec) {
        let lang = app.l();
        let token = app.token().unwrap_or_default(); // kept to prove the door forgets it after sign-out

        // S1 — the door answers the capability probe and the feature appears.
        let asked = pump(app, w, 20.0, |w| w.get_rename_supported());
        rec.record("gui-S1", "the settings window learns the door can rename", "Rename offered after the probe",
            if asked { "Rename offered after the probe" } else { "the probe never said yes in 20s" }, asked);

        // S2 — the computer list arrives and marks this computer.
        let listed = pump(app, w, 20.0, |w| !rows(w).is_empty());
        let all = rows(w);
        rec.record("gui-S2", "the computer list arrives and marks this computer", "rows present, exactly one current",
            &format!("{} rows, current: {:?}", all.len(), current_row(w).map(|r| r.name.to_string())),
            listed && all.iter().filter(|r| r.current).count() == 1);
        let Some(cur) = current_row(w) else { return };
        let cur_id = cur.id.to_string();
        let cur_name = cur.name.to_string();
        let Some(other) = rows(w).into_iter().find(|r| !r.current) else {
            rec.record("gui-S2b", "a second computer to rename exists", "another row in the list", "only this computer", false);
            return;
        };
        let other_id = other.id.to_string();
        let other_name = other.name.to_string();

        // S3 — the account line names this computer as the server knows it.
        let line = w.get_account_line().to_string();
        let want = format!("{} · {}", lang.t("account_signed_in"), cur_name);
        rec.record("gui-S3", "the account line shows this computer's server-side name", &want, &line, line == want);

        // S4 — rename this computer through the window: prefill, type, save; list, line and door agree.
        w.invoke_rename_start(cur_id.clone().into());
        let opened = w.get_renaming_id().as_str() == cur_id.as_str() && w.get_rename_text().as_str() == cur_name.as_str();
        rec.record("gui-S4-open", "starting a rename opens the line prefilled with the current name", "line open, text prefilled",
            &format!("renaming_id={:?} text={:?}", w.get_renaming_id().to_string(), w.get_rename_text().to_string()), opened);
        w.set_rename_text("Renamed in GUI".into());
        w.invoke_rename_commit();
        let shown = pump(app, w, 20.0, |w| rows(w).iter().any(|r| r.id.as_str() == cur_id && r.name.as_str() == "Renamed in GUI"));
        let closed = w.get_renaming_id().to_string().is_empty();
        let (ds, refused) = door_state(app);
        let door = ds.into_iter().find(|(id, _, _)| *id == cur_id).map(|(_, n, _)| n);
        rec.record("gui-S4", "saving a new name reaches the door and the list", "list and door both say “Renamed in GUI”, line closed",
            &format!("list: {}, door: {:?}, closed: {}{}", shown, door, closed, door_refusal(&refused)), shown && closed && door.as_deref() == Some("Renamed in GUI"));
        let line = w.get_account_line().to_string();
        rec.record("gui-S4-line", "the account line follows the rename right away", "the new name on the line",
            &line, line == format!("{} · Renamed in GUI", lang.t("account_signed_in")));

        // S5 — rename ANOTHER computer of the same person through the same window.
        w.invoke_rename_start(other_id.clone().into());
        let pre = w.get_rename_text().as_str() == other_name.as_str();
        w.set_rename_text("GUI Renamed Twin".into());
        w.invoke_rename_commit();
        let shown = pump(app, w, 20.0, |w| rows(w).iter().any(|r| r.id.as_str() == other_id && r.name.as_str() == "GUI Renamed Twin"));
        let (ds, refused) = door_state(app);
        let door = ds.into_iter().find(|(id, _, _)| *id == other_id).map(|(_, n, _)| n);
        rec.record("gui-S5", "another computer of the same person can be renamed from this window", "list and door both say “GUI Renamed Twin”",
            &format!("prefill ok: {}, list: {}, door: {:?}{}", pre, shown, door, door_refusal(&refused)), pre && shown && door.as_deref() == Some("GUI Renamed Twin"));

        // S6 — an empty line is a quiet cancel: no request, no error, the line just closes.
        w.invoke_rename_start(other_id.clone().into());
        w.set_rename_text("   ".into());
        w.invoke_rename_commit();
        settle(app, w, 0.5);
        let closed = w.get_renaming_id().to_string().is_empty();
        let (ds, refused) = door_state(app);
        let door = ds.into_iter().find(|(id, _, _)| *id == other_id).map(|(_, n, _)| n);
        rec.record("gui-S6", "an empty line cancels quietly and changes nothing", "line closed, door name untouched",
            &format!("closed: {}, door: {:?}{}", closed, door, door_refusal(&refused)), closed && door.as_deref() == Some("GUI Renamed Twin"));

        // S7 — cancel closes the line without asking the door.
        w.invoke_rename_start(other_id.clone().into());
        w.invoke_rename_cancel();
        settle(app, w, 0.3);
        let closed = w.get_renaming_id().to_string().is_empty();
        rec.record("gui-S7", "cancel closes the rename line", "line closed", &format!("closed: {closed}"), closed);

        // S8 — a name the door's grammar refuses keeps the line open for a fix (422).
        w.invoke_rename_start(other_id.clone().into());
        w.set_rename_text("<>>".into());
        w.invoke_rename_commit();
        settle(app, w, 3.0);
        let open = w.get_renaming_id().as_str() == other_id.as_str();
        let (ds, refused) = door_state(app);
        let door = ds.into_iter().find(|(id, _, _)| *id == other_id).map(|(_, n, _)| n);
        w.invoke_rename_cancel();
        rec.record("gui-S8", "a refused name (422) keeps the line open and changes nothing", "line stays open, door name untouched",
            &format!("open: {}, door: {:?}{}", open, door, door_refusal(&refused)), open && door.as_deref() == Some("GUI Renamed Twin"));

        // S9 — signing out through the window ends the session honestly: the flag flips, the
        // token file goes, the door forgets the token, and the account line stops claiming a
        // session that is not there.
        w.invoke_sign_out();
        let out = pump(app, w, 10.0, |w| !w.get_signed_in());
        let token_gone = app.token().is_none();
        let refused = Api::new(&app.env.base_url(), &token).devices().is_err();
        let line = w.get_account_line().to_string();
        rec.record("gui-S9", "signing out through the window ends the session honestly", "flag off, token file gone, door refuses the old token, line says “Not signed in”",
            &format!("flag: {}, token file: {}, door refuses: {}, line: {:?}", out, token_gone, refused, line),
            out && token_gone && refused && line == lang.t("account_signed_out"));
    }

    /// The old door (no rename route): the probe says no, the feature stays hidden, and the rest
    /// of the window keeps working.
    fn scenario_old_door(app: &Rc<App>, w: &SettingsWindow, rec: &mut Rec) {
        let settled = pump(app, w, 20.0, |w| app.rename_ok.get().is_some() && !rows(w).is_empty());
        let ok = app.rename_ok.get();
        let offered = w.get_rename_supported();
        let n = rows(w).len();
        rec.record("gui-O1", "an old door (no rename route) keeps the feature hidden", "probe answered false, nothing offered",
            &format!("probe: {ok:?}, offered: {offered}, rows: {n}"), settled && ok == Some(false) && !offered && n > 0);
        // The probe changes nothing anywhere: the computer still carries its paired name.
        let cur = current_row(w);
        let want = app.settings().device_name.clone();
        rec.record("gui-O2", "the probe leaves the computer's name alone", "the paired name, untouched",
            &format!("{:?}", cur.as_ref().map(|r| r.name.to_string())), cur.as_ref().is_some_and(|r| r.name.as_str() == want));
    }

    /// The removal flow: a computer leaves the account through the window's own Remove button —
    /// the confirm line, the cancel, the door's list afterwards, and (when the runner hands over
    /// a peer token) the removed computer's own token being refused. Removal knows nothing about
    /// the rename probe, so the same flow runs against old and new doors alike.
    ///
    /// Optional environment, on top of the shared ones:
    /// - `OTTILI_E2E_PEER_NAME`: the name of the computer to remove (else any computer that is
    ///   not this one);
    /// - `OTTILI_E2E_PEER_TOKEN_FILE`: where that computer's own token lives, to prove the door
    ///   refuses it afterwards.
    fn scenario_remove(app: &Rc<App>, w: &SettingsWindow, rec: &mut Rec) {
        // R1 — precondition: this computer and at least one other.
        let listed = pump(app, w, 20.0, |w| rows(w).len() >= 2);
        let all = rows(w);
        rec.record("gui-R1", "the computer list holds this computer and another", "at least two rows, exactly one current",
            &format!("{} rows, current: {:?}", all.len(), current_row(w).map(|r| r.name.to_string())),
            listed && all.iter().filter(|r| r.current).count() == 1);
        if current_row(w).is_none() { return; }
        // The row to remove: the peer the runner named when it knows one, else any other.
        let peer_name = std::env::var("OTTILI_E2E_PEER_NAME").ok();
        let target = all.iter()
            .find(|r| !r.current && peer_name.as_deref().is_none_or(|n| r.name.as_str() == n))
            .or_else(|| all.iter().find(|r| !r.current));
        let Some(target) = target else {
            rec.record("gui-R1b", "a second computer to remove exists", "another row in the list", "only this computer", false);
            return;
        };
        let target_id = target.id.to_string();
        let has_id = |ds: &[(String, String, bool)]| ds.iter().any(|(id, _, _)| *id == target_id);

        // R2 — Remove opens the confirm line on that row; nothing has happened at the door yet.
        w.invoke_remove_start(target_id.clone().into());
        let opened = w.get_removing_id().as_str() == target_id.as_str();
        rec.record("gui-R2", "Remove opens a confirm line on the row", "confirm line open on that computer",
            &format!("removing_id={:?}", w.get_removing_id().to_string()), opened);

        // R3 — cancel closes the line and removes nothing.
        w.invoke_remove_cancel();
        settle(app, w, 0.3);
        let closed = w.get_removing_id().to_string().is_empty();
        let (ds, refused) = door_state(app);
        rec.record("gui-R3", "cancel closes the confirm line and removes nothing", "line closed, the door still lists the computer",
            &format!("closed: {}, door still has it: {}{}", closed, has_id(&ds), door_refusal(&refused)), closed && has_id(&ds));

        // R4 — confirm: the door forgets the computer, and the window's list follows.
        w.invoke_remove_start(target_id.clone().into());
        w.invoke_remove_confirm(target_id.clone().into());
        let gone = pump(app, w, 20.0, |w| !rows(w).iter().any(|r| r.id.as_str() == target_id));
        let (ds, refused) = door_state(app);
        rec.record("gui-R4", "confirming removes the computer from the door and the list", "the row is gone, the door no longer lists it",
            &format!("list updated: {}, door still has it: {}{}", gone, has_id(&ds), door_refusal(&refused)), gone && !has_id(&ds));

        // R5 — the removed computer's own token is refused: it must sign in again.
        if let Ok(path) = std::env::var("OTTILI_E2E_PEER_TOKEN_FILE") {
            if let Ok(token) = std::fs::read_to_string(&path) {
                let refused = Api::new(&app.env.base_url(), token.trim()).devices().is_err();
                rec.record("gui-R5", "the removed computer's own token is refused by the door", "the old token gets no answer",
                    &format!("refused: {refused}"), refused);
            }
        }

        // R6 — an id the door does not know is a quiet no-op: the list reloads, nothing else moves.
        let before = rows(w).len();
        w.invoke_remove_confirm("dev_does_not_exist".into());
        settle(app, w, 3.0);
        let after = rows(w).len();
        rec.record("gui-R6", "removing an unknown computer changes nothing visible", "the list stands as it was",
            &format!("rows before: {before}, after: {after}"), before == after && after > 0);
    }

    /// The settings that change what is on this computer, pressed as a person presses them: the backup switch of a
    /// folder, taking it off the list, and unticking a folder of the server.
    ///
    /// Needs `OTTILI_E2E_BACKUP_DIR` (a folder outside the sync folder) and a server with at least one folder.
    fn scenario_settings(app: &Rc<App>, w: &SettingsWindow, rec: &mut Rec) {
        let dir = std::env::var("OTTILI_E2E_BACKUP_DIR").unwrap_or_default();
        let entry = || app.settings().backups.into_iter().find(|b| b.path == Path::new(&dir));
        let row = |w: &SettingsWindow| { let m = w.get_backups(); (0..m.row_count()).filter_map(|i| m.row_data(i)).find(|r| r.path.as_str() == dir) };

        w.invoke_set_backup(dir.clone().into(), true);
        rec.record("gui-B1", "switching a folder on adds it to the backup", "on in the settings file and in the list",
            &format!("{:?}", entry().map(|b| (b.enabled, b.name))), entry().is_some_and(|b| b.enabled) && row(w).is_some_and(|r| r.enabled));
        w.invoke_set_backup(dir.clone().into(), false);
        rec.record("gui-B2", "switching it off keeps it on the list", "off, still shown",
            &format!("{:?}", entry().map(|b| (b.enabled, b.removed))), entry().is_some_and(|b| !b.enabled && !b.removed) && row(w).is_some_and(|r| !r.enabled));
        let id = entry().map(|b| b.id).unwrap_or_default();
        w.invoke_remove_backup(id.into());
        rec.record("gui-B3", "taking it off the list hides it and leaves the folder alone", "not shown, folder still there",
            &format!("shown: {}, folder there: {}", row(w).is_some(), Path::new(&dir).is_dir()), row(w).is_none() && Path::new(&dir).is_dir());

        let lines = |w: &SettingsWindow| { let m = w.get_folders(); (0..m.row_count()).filter_map(|i| m.row_data(i)).collect::<Vec<FolderRow>>() };
        let listed = pump(app, w, 20.0, |w| !lines(w).is_empty());
        rec.record("gui-F1", "the spaces of the server are listed", "at least one line", &format!("{}", lines(w).len()), listed);
        let Some(space) = lines(w).into_iter().find(|l| l.expandable) else { rec.record("gui-F2", "a space with a folder", "one", "none", false); return };
        w.invoke_expand_folder(space.id.clone());
        let Some(folder) = lines(w).into_iter().find(|l| l.depth == 1) else { rec.record("gui-F2", "opening a space shows its folders", "a folder", "none", false); return };
        rec.record("gui-F2", "opening a space shows its folders", "a folder, ticked", &format!("{} ticked: {}", folder.name, folder.checked), folder.checked);
        w.invoke_toggle_folder(folder.id.clone(), false);
        let excluded = app.settings().excluded_folders;
        let shown = lines(w).into_iter().find(|l| l.id == folder.id).map(|l| l.checked);
        rec.record("gui-F3", "unticking a folder is stored", "in excluded_folders, shown unticked", &format!("{excluded:?} {shown:?}"),
            excluded.iter().any(|x| x == folder.id.as_str()) && shown == Some(false));
        w.invoke_toggle_folder(folder.id.clone(), true);
        let excluded = app.settings().excluded_folders;
        rec.record("gui-F4", "ticking it again brings it back", "excluded_folders without it", &format!("{excluded:?}"), !excluded.iter().any(|x| x == folder.id.as_str()));
    }

    /// One flow: a name and the function that proves it through the settings window.
    type Flow = fn(&Rc<App>, &SettingsWindow, &mut Rec);

    /// The flows this driver knows how to prove. Adding a flow = one `scenario_*` function plus
    /// one line here; `OTTILI_E2E_SCENARIO` picks one by name.
    fn scenarios() -> Vec<(&'static str, Flow)> {
        vec![
            ("rename", scenario_rename),
            ("old-door", scenario_old_door),
            ("remove", scenario_remove),
            ("settings", scenario_settings),
        ]
    }

    /// Entry point of the `ottili-files-gui-e2e` binary. Environment:
    /// - `OTTILI_FILES_HOME` (required): the profile to drive; it should already hold a paired
    ///   token, or `OTTILI_E2E_TOKEN_FILE` names one to seed.
    /// - `OTTILI_FILES_URL` (required): the door under test.
    /// - `OTTILI_E2E_SCENARIO`: which flow to prove — see [`scenarios`] (`rename` is the default).
    /// - `OTTILI_E2E_OUT` (optional): where to append the JSONL record.
    /// - `OTTILI_E2E_PEER_NAME` / `OTTILI_E2E_PEER_TOKEN_FILE` (optional): for the `remove` flow.
    pub fn run() -> i32 {
        let scenario = std::env::var("OTTILI_E2E_SCENARIO").unwrap_or_else(|_| "rename".into());
        let token_file = std::env::var("OTTILI_E2E_TOKEN_FILE").ok();
        let out = std::env::var("OTTILI_E2E_OUT").ok();
        let mut rec = Rec::new(out.as_deref());
        if std::env::var("OTTILI_FILES_HOME").is_err() || std::env::var("OTTILI_FILES_URL").is_err() {
            rec.record("gui-env", "the run needs OTTILI_FILES_HOME and OTTILI_FILES_URL", "both set", "missing", false);
            return rec.summary();
        }
        let Some((_, flow)) = scenarios().into_iter().find(|(name, _)| *name == scenario) else {
            let known: Vec<&str> = scenarios().into_iter().map(|(name, _)| name).collect();
            rec.record("gui-scenario", "OTTILI_E2E_SCENARIO names a flow this driver knows", &known.join(", "), &scenario, false);
            return rec.summary();
        };
        slint::platform::set_platform(Box::new(Headless)).expect("headless platform");
        let Some(app) = build() else {
            rec.record("gui-build", "the app builds headlessly", "an app", "no data folder", false);
            return rec.summary();
        };
        // The token: seeded from a file when the store is empty (the E2E script pairs first, so
        // the store usually already holds one).
        if app.token().is_none() {
            let Some(tf) = token_file.filter(|p| !p.is_empty()) else {
                rec.record("gui-token", "a paired token is available", "a token in the store or OTTILI_E2E_TOKEN_FILE", "neither", false);
                return rec.summary();
            };
            let Ok(token) = std::fs::read_to_string(&tf) else {
                rec.record("gui-token", "the token file can be read", "the token", "unreadable", false);
                return rec.summary();
            };
            if TokenStore::new(app.env, &app.paths).set(token.trim()).is_err() {
                rec.record("gui-token", "the token can be seeded", "stored", "refused", false);
                return rec.summary();
            }
        }
        // The run drives the settings window, so the profile counts as set up; desktop extras
        // stay off — a headless window must not pop dialogs at nobody.
        app.edit(|s| { s.onboarded = true; s.notifications = false; });
        app.show_settings();
        let w = { let slot = app.settings_win.borrow(); slot.as_ref().expect("settings window").clone_strong() };
        flow(&app, &w, &mut rec);
        rec.summary()
    }
}
