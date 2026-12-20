//! The icon next to the clock (menu bar on macOS). One small interface, two implementations:
//! Linux speaks the StatusNotifierItem protocol (`ksni`), Windows and macOS use `tray-icon`.
use crate::icon::Badge;
use std::sync::mpsc::Sender;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd { Open, OpenFolder, OpenWeb, TogglePause, SyncNow, SignIn, Settings, Quit }

#[derive(Clone, Debug, Default)]
pub struct Labels {
    pub open: String, pub open_folder: String, pub open_web: String, pub pause: String, pub resume: String,
    pub sync_now: String, pub sign_in: String, pub settings: String, pub quit: String,
}

#[derive(Clone, Debug)]
pub struct Model {
    /// The first line of the menu and the tooltip: what is going on.
    pub status: String,
    pub paused: bool,
    pub signed_out: bool,
    pub badge: Badge,
    pub labels: Labels,
}

pub struct Tray(imp::Tray);

impl Tray {
    /// `None` when this system shows no tray (then the app keeps its window on screen instead).
    pub fn start(tx: Sender<Cmd>, model: &Model) -> Option<Tray> { imp::Tray::start(tx, model).map(Tray) }
    pub fn update(&self, model: &Model) { self.0.update(model) }
}

/// What a menu entry does, by position; shared so both implementations stay in step.
fn entries(m: &Model) -> Vec<(Cmd, String, bool)> {
    let mut v = vec![(Cmd::Open, m.labels.open.clone(), true), (Cmd::OpenFolder, m.labels.open_folder.clone(), true), (Cmd::OpenWeb, m.labels.open_web.clone(), true)];
    if m.signed_out {
        v.push((Cmd::SignIn, m.labels.sign_in.clone(), true));
    } else {
        v.push((Cmd::TogglePause, if m.paused { m.labels.resume.clone() } else { m.labels.pause.clone() }, true));
        v.push((Cmd::SyncNow, m.labels.sync_now.clone(), !m.paused));
    }
    v.push((Cmd::Settings, m.labels.settings.clone(), true));
    v.push((Cmd::Quit, m.labels.quit.clone(), true));
    v
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use ksni::blocking::TrayMethods;

    struct Item { tx: Sender<Cmd>, m: Model }

    impl ksni::Tray for Item {
        fn id(&self) -> String { "one.ottili.files".into() }
        fn title(&self) -> String { self.m.status.clone() }
        fn category(&self) -> ksni::Category { ksni::Category::ApplicationStatus }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            [22, 32, 48, 64].iter().map(|s| ksni::Icon { width: *s as i32, height: *s as i32, data: crate::icon::argb(*s, self.m.badge) }).collect()
        }
        fn tool_tip(&self) -> ksni::ToolTip { ksni::ToolTip { title: self.m.status.clone(), ..Default::default() } }
        fn activate(&mut self, _x: i32, _y: i32) { let _ = self.tx.send(Cmd::Open); }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::*;
            // a first line that only tells the state
            let mut out: Vec<ksni::MenuItem<Self>> = vec![
                StandardItem { label: escape(&self.m.status), enabled: false, ..Default::default() }.into(),
                MenuItem::Separator,
            ];
            for (cmd, label, enabled) in entries(&self.m) {
                if cmd == Cmd::Settings { out.push(MenuItem::Separator); }
                out.push(StandardItem { label: escape(&label), enabled, activate: Box::new(move |t: &mut Item| { let _ = t.tx.send(cmd); }), ..Default::default() }.into());
            }
            out
        }
    }

    /// In this menu protocol an underscore marks a keyboard shortcut letter.
    fn escape(s: &str) -> String { s.replace('_', "__") }

    pub struct Tray(ksni::blocking::Handle<Item>);

    impl Tray {
        pub fn start(tx: Sender<Cmd>, model: &Model) -> Option<Tray> {
            Item { tx, m: model.clone() }.spawn().ok().map(Tray)
        }
        pub fn update(&self, model: &Model) { let m = model.clone(); self.0.update(move |t| t.m = m); }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use super::*;
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub struct Tray {
        icon: TrayIcon,
        menu: Menu,
        ids: Arc<Mutex<Vec<(MenuId, Cmd)>>>,
        badge: Cell<Badge>,
    }

    fn icon_for(badge: Badge) -> Option<Icon> {
        // 32 px: sharp on dense screens, scaled down by the system elsewhere
        Icon::from_rgba(crate::icon::rgba(32, badge), 32, 32).ok()
    }

    impl Tray {
        pub fn start(tx: Sender<Cmd>, model: &Model) -> Option<Tray> {
            let menu = Menu::new();
            let icon = TrayIconBuilder::new()
                .with_menu(Box::new(menu.clone()))
                .with_menu_on_left_click(false)
                .with_tooltip(&model.status)
                .with_icon(icon_for(model.badge)?)
                .build()
                .ok()?;
            let ids: Arc<Mutex<Vec<(MenuId, Cmd)>>> = Default::default();
            // Clicks arrive on process-wide channels; a small thread turns them into our commands.
            let shared = ids.clone();
            std::thread::spawn(move || loop {
                if let Ok(e) = MenuEvent::receiver().recv_timeout(std::time::Duration::from_millis(100)) {
                    let cmd = shared.lock().unwrap().iter().find(|(id, _)| *id == e.id).map(|(_, c)| *c);
                    if let Some(c) = cmd { if tx.send(c).is_err() { return; } }
                }
                while let Ok(e) = TrayIconEvent::receiver().try_recv() {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        if tx.send(Cmd::Open).is_err() { return; }
                    }
                }
            });
            let t = Tray { icon, menu, ids, badge: Cell::new(model.badge) };
            t.rebuild(model);
            Some(t)
        }

        fn rebuild(&self, m: &Model) {
            while self.menu.remove_at(0).is_some() {}
            let _ = self.menu.append(&MenuItem::new(&m.status, false, None));
            let _ = self.menu.append(&PredefinedMenuItem::separator());
            let mut ids = vec![];
            for (cmd, label, enabled) in entries(m) {
                if cmd == Cmd::Settings { let _ = self.menu.append(&PredefinedMenuItem::separator()); }
                let item = MenuItem::new(&label, enabled, None);
                ids.push((item.id().clone(), cmd));
                let _ = self.menu.append(&item);
            }
            *self.ids.lock().unwrap() = ids;
        }

        pub fn update(&self, model: &Model) {
            self.rebuild(model);
            let _ = self.icon.set_tooltip(Some(&model.status));
            if self.badge.get() != model.badge {
                self.badge.set(model.badge);
                if let Some(i) = icon_for(model.badge) { let _ = self.icon.set_icon(Some(i)); }
            }
        }
    }
}
