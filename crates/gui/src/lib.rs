//! The Ottili Files desktop app: windows, tray icon and first-run setup. All sync logic lives in `ottili-files-core`.
slint::include_modules!();

pub mod app;
pub mod autostart;
pub mod icon;
pub mod sys;
pub mod text;
pub mod tray;
pub mod view;
