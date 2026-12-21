//! `ottili-files`: the command-line face of Ottili Files. The desktop app uses the same core.
use ottili_files_core::backup;
use ottili_files_core::config::{Env, Paths, Settings};
use ottili_files_core::daemon::{self, Command, InstanceLock, Status, Update};
use ottili_files_core::engine::{Control, Event};
use ottili_files_core::error::Error;
use ottili_files_core::fmt;
use ottili_files_core::i18n::Lang;
use ottili_files_core::secrets::TokenStore;
use ottili_files_core::service::{self, LoginFailure, Service};
use ottili_files_core::store::{now_secs, Store};
use std::path::PathBuf;
use std::time::Duration;

const HELP: &str = "ottili-files [--staging] [--lang <code>] <command>

Commands:
  login               Connect this computer (opens your browser)
  logout              Disconnect this computer
  status              Show who is signed in and the state of the folders
  sync                Sync everything once and exit
  run                 Keep syncing in the foreground
  link <folder>       Choose the folder that mirrors your spaces
  backup list         Show the folders that are backed up
  backup suggest      Show Desktop, Documents and Pictures if they exist
  backup add <folder> Start backing up a folder into your private space
  backup remove <folder>
  open-web            Open Ottili Files in the browser

Options:
  --staging           Use the test server (separate sign-in and folder)
  --lang <code>       en, de, fr, es, it, nl, pt, pl (default: your computer's language)
";

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let staging = take_flag(&mut args, "--staging");
    let lang_arg = take_value(&mut args, "--lang");
    let env = if staging { Env::Staging } else { Env::Prod };
    let code = match run(env, lang_arg, args) { Ok(()) => 0, Err(()) => 1 };
    std::process::exit(code);
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}
fn take_value(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    args.remove(i);
    if i < args.len() { Some(args.remove(i)) } else { None }
}

fn run(env: Env, lang_arg: Option<String>, args: Vec<String>) -> Result<(), ()> {
    let paths = Paths::for_env(env).map_err(|e| eprintln!("{e}"))?;
    ottili_files_core::logging::start(&paths);
    log::info!("ottili-files {} ({} profile)", env!("CARGO_PKG_VERSION"), env.profile());
    let mut settings = Settings::load(&paths.settings_file());
    let lang = Lang::from_setting(lang_arg.as_deref().or(settings.language.as_deref()).unwrap_or(""));
    let fail = |e: Error| { eprintln!("{}", lang.tf("cli_error", &[("message", &describe(&lang, &e))])); };
    let cmd: Vec<&str> = args.iter().map(String::as_str).collect();
    match cmd.as_slice() {
        [] | ["help"] | ["--help"] | ["-h"] => { print!("{HELP}"); Ok(()) }
        ["login"] => {
            let open = |url: &str| {
                println!("{}\n  {url}", lang.t("cli_open_browser"));
                let _ = webbrowser::open(url);
            };
            match service::login(env, &paths, &settings.device_name, &lang, Duration::from_secs(300), &|| false, &open) {
                Ok(_) => { println!("{}", lang.t("cli_login_ok")); Ok(()) }
                Err(f) => { eprintln!("{}", lang.t(match f { LoginFailure::Denied => "signin_denied", LoginFailure::TimedOut => "signin_timeout", _ => "signin_failed" })); Err(()) }
            }
        }
        ["logout"] => {
            if let Ok(s) = Service::open(env) { let _ = s.api.sign_out(); }
            TokenStore::new(env, &paths).clear();
            println!("{}", lang.t("cli_logout_ok"));
            Ok(())
        }
        ["status"] => {
            let svc = open(env, &lang)?;
            println!("{}", lang.t("cli_status_title"));
            match svc.api.session() {
                Ok(s) => println!("{}", lang.tf("cli_signed_in_as", &[("name", &s.device_name), ("server", &env.base_url())])),
                Err(e) => { fail(e); return Err(()); }
            }
            println!("{}: {}", lang.t("sync_folder"), svc.sync_root().display());
            if let Some(t) = svc.store.kv_get("last_sync").and_then(|v| v.parse().ok()) { println!("{}", lang.tf("status_last_sync", &[("time", &fmt::ago(&lang, t, now_secs()))])); } else { println!("{}", lang.t("status_never")); }
            if let Ok(ov) = svc.api.overview(None) { if let Some(q) = ov.quota {
                // Same rule as the window: the hard limit wins when both are set; no limit, no line.
                let limit = if q.hard_limit_bytes > 0 { q.hard_limit_bytes } else { q.soft_limit_bytes };
                if limit > 0 { println!("{}", lang.tf("quota_used", &[("used", &fmt::bytes(q.used_bytes)), ("total", &fmt::bytes(limit))])); }
            } }
            for b in &svc.settings.backups {
                let last = svc.store.kv_get(&format!("backup_last:backup:{}", b.id))
                    .and_then(|v| v.parse::<i64>().ok())
                    .map(|at| format!("  · {}", lang.tf("backup_last", &[("time", &fmt::ago(&lang, at, now_secs()))])))
                    .unwrap_or_default();
                println!("  {} {}{}", if b.enabled { "•" } else { "◦" }, b.path.display(), last);
            }
            println!("\n{}", lang.t("activity_title"));
            for a in svc.store.recent(8).unwrap_or_default() { println!("  {}  {}  {}", fmt::ago(&lang, a.at, now_secs()), a.kind, a.path); }
            Ok(())
        }
        ["sync"] => {
            let svc = open(env, &lang)?;
            let control = Control::new();
            let mut emit = |e: Event| match e {
                Event::Item { kind, path, ok, detail } => println!("  {} {} {}{}", if ok { "✓" } else { "✗" }, kind, path, if detail.is_empty() || ok { String::new() } else { format!(" ({detail})") }),
                Event::Progress { .. } | Event::Started { .. } | Event::Finished { .. } => {}
            };
            match svc.sync_once(&control, false, &mut emit) {
                Ok(sum) => {
                    let r = &sum.report;
                    println!("{}", lang.tf("cli_sync_done", &[("up", &r.uploaded.to_string()), ("down", &r.downloaded.to_string()), ("del", &r.deleted.to_string()), ("conflicts", &r.conflicts.to_string()), ("failed", &(r.failed + sum.errors.len()).to_string())]));
                    for (label, e) in &sum.errors { eprintln!("  {label}: {}", describe(&lang, e)); }
                    if r.held_deletions > 0 { println!("{}", lang.tf("status_held", &[("count", &r.held_deletions.to_string())])); }
                    svc.store.kv_set("last_sync", &now_secs().to_string()).ok();
                    if r.failed + sum.errors.len() > 0 { Err(()) } else { Ok(()) }
                }
                Err(e) => { fail(e); Err(()) }
            }
        }
        ["run"] => {
            let _lock = InstanceLock::acquire(&paths).ok_or_else(|| eprintln!("Ottili Files is already running."))?;
            let handle = daemon::spawn(env);
            println!("{}", lang.t("status_syncing"));
            while let Ok(u) = handle.updates.recv() {
                match u {
                    Update::Status(Status::Idle { .. }) => println!("{}", lang.t("status_ok")),
                    Update::Status(Status::Offline) => println!("{}", lang.t("status_offline")),
                    Update::Status(Status::SignedOut) => { println!("{}", lang.t("cli_not_signed_in")); handle.send(Command::Quit); break; }
                    Update::Status(Status::Attention { detail }) => println!("{} {detail}", lang.t("status_attention")),
                    Update::Item { kind, path, ok, .. } => println!("  {} {kind} {path}", if ok { "✓" } else { "✗" }),
                    Update::BackupDone { pair, .. } => println!("  ✓ {}", lang.tf("notify_backup_done", &[("name", &backup_folder_name(&settings, &pair))])),
                    _ => {}
                }
            }
            Ok(())
        }
        ["link", folder] => {
            settings.sync_root = Some(absolute(folder));
            settings.save(&paths.settings_file()).map_err(fail)?;
            println!("{}", lang.tf("cli_folder_linked", &[("path", &absolute(folder).display().to_string())]));
            Ok(())
        }
        ["backup", "list"] => {
            if settings.backups.is_empty() { println!("{}", lang.t("backup_empty")); }
            let store = Store::open(&paths.state_db()).ok();
            let now = now_secs();
            for b in &settings.backups {
                let last = store.as_ref()
                    .and_then(|st| st.kv_get(&format!("backup_last:backup:{}", b.id)))
                    .and_then(|v| v.parse::<i64>().ok())
                    .map(|at| format!("  · {}", lang.tf("backup_last", &[("time", &fmt::ago(&lang, at, now))])))
                    .unwrap_or_default();
                println!("{} {}{}", if b.enabled { "•" } else { "◦" }, b.path.display(), last);
            }
            Ok(())
        }
        ["backup", "suggest"] => {
            for s in backup::suggestions() { println!("{}  {}", lang.t(&format!("backup_name_{}", s.key)), s.path.display()); }
            Ok(())
        }
        ["backup", "add", folder] => {
            let path = absolute(folder);
            let root = settings.effective_sync_root(env);
            if let Err(why) = backup::check_source(&path, &root) { eprintln!("{}", lang.tf("cli_error", &[("message", why)])); return Err(()); }
            if !settings.backups.iter().any(|b| b.path == path) { settings.backups.push(backup::folder_for(&path)); }
            settings.save(&paths.settings_file()).map_err(fail)?;
            println!("{}", lang.tf("cli_backup_added", &[("path", &path.display().to_string())]));
            Ok(())
        }
        ["backup", "remove", folder] => {
            let path = absolute(folder);
            settings.backups.retain(|b| b.path != path);
            settings.save(&paths.settings_file()).map_err(fail)?;
            println!("{}", lang.tf("cli_backup_removed", &[("path", &path.display().to_string())]));
            Ok(())
        }
        ["open-web"] => { let _ = webbrowser::open(&env.base_url()); Ok(()) }
        _ => { eprint!("{HELP}"); Err(()) }
    }
}

fn open(env: Env, lang: &Lang) -> Result<Service, ()> {
    Service::open(env).map_err(|e| eprintln!("{}", match e { Error::NotSignedIn => lang.t("cli_not_signed_in"), other => describe(lang, &other) }))
}

fn absolute(p: &str) -> PathBuf {
    let path = PathBuf::from(p);
    if path.is_absolute() { path } else { std::env::current_dir().map(|d| d.join(&path)).unwrap_or(path) }
}

/// The name a backup folder goes by, the same way the sync engine labels it.
fn backup_folder_name(settings: &Settings, pair: &str) -> String {
    let id = pair.strip_prefix("backup:").unwrap_or(pair);
    let enabled: Vec<_> = settings.backups.iter().filter(|b| b.enabled).cloned().collect();
    let names = backup::display_names(&enabled);
    if let Some(i) = enabled.iter().position(|b| b.id == id) { return names[i].clone(); }
    settings.backups.iter().find(|b| b.id == id)
        .and_then(|b| b.path.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| id.to_string())
}

fn describe(lang: &Lang, e: &Error) -> String {
    match e {
        Error::NotSignedIn => lang.t("err_not_signed_in"),
        Error::SessionEnded => lang.t("err_session_ended"),
        Error::Offline(_) => lang.t("err_offline"),
        Error::DigestMismatch => lang.t("err_digest"),
        other => format!("{other}"),
    }
}
