//! Ottili Files, the desktop app.
#![cfg_attr(windows, windows_subsystem = "windows")]
use ottili_files_core::config::{Env, Paths};
use ottili_files_core::daemon::InstanceLock;
use ottili_files_gui::app;

const HELP: &str = "Ottili Files\n\nUsage: ottili-files-app [options]\n\n  --staging       use the test server (files.staging.ottili.one)\n  --lang <code>   show the app in this language for this run (en, de, fr, es, it, nl, pt, pl)\n  --background    start in the tray without opening a window\n  --version       print the version\n  --help          print this text\n";

fn main() {
    let mut staging = false;
    let mut background = false;
    let mut lang = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--staging" => staging = true,
            "--background" => background = true,
            "--lang" => lang = args.next(),
            "--version" | "-V" => { println!("{}", env!("CARGO_PKG_VERSION")); return; }
            "--help" | "-h" => { print!("{HELP}"); return; }
            other => { eprintln!("Unknown option: {other}\n\n{HELP}"); std::process::exit(2); }
        }
    }
    let env = if staging { Env::Staging } else { Env::Prod };
    let Ok(paths) = Paths::for_env(env) else { eprintln!("Ottili Files: no folder for its data"); std::process::exit(1) };
    // A support log in the data folder, from the very first line on.
    let log_path = ottili_files_core::logging::start(&paths);
    log::info!("ottili-files-app {} starting ({} profile), log: {}", env!("CARGO_PKG_VERSION"), env.profile(), log_path.display());
    // One app per profile: a second start asks the first one to show its window and ends.
    let Some(_lock) = InstanceLock::acquire(&paths) else { app::request_show(&paths); return };
    std::process::exit(app::run(app::Options { env, lang, background }));
}
