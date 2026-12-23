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

/// A line of output that cannot panic: when the reader of stdout went away (a pipe to `head`,
/// a pager that exited, a closed terminal), a long `run` stays a quiet worker instead of dying
/// mid-round on a broken pipe. Rust sets SIGPIPE to `SIG_IGN`, so a plain `println!` after the
/// pipe closes panics in the write call — this absorbs the error and keeps going. Exit codes
/// are unaffected. The match (not `let _ =`) keeps the body an expression, so `out!` also works
/// in match arms and closures.
macro_rules! out {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        match writeln!(std::io::stdout(), $($arg)*) {
            Ok(_) => {}
            Err(_) => {}
        }
    }};
}

/// Like `out!` but without the trailing newline — for text that brings its own.
macro_rules! out_raw {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        match write!(std::io::stdout(), $($arg)*) {
            Ok(_) => {}
            Err(_) => {}
        }
    }};
}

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
  device rename <name>  Give this computer a new name
  open-web            Open Ottili Files in the browser
  version             Print the version

Options:
  --staging           Use the test server (separate sign-in and folder)
  --lang <code>       en, de, fr, es, it, nl, pt, pl (default: your computer's language)
  --version, -V       Print the version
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
    // The settings file could not be read: the run uses the defaults, and a copy of the broken
    // file was kept beside it. Say so, so a reset choice is never a mystery.
    if ottili_files_core::config::settings_file_was_broken() { eprintln!("{}", lang.t("settings_broken")); }
    let fail = |e: Error| { eprintln!("{}", lang.tf("cli_error", &[("message", &e.describe(&lang))])); };
    let cmd: Vec<&str> = args.iter().map(String::as_str).collect();
    // With the choices unreadable nothing is synced: the defaults name another folder and forget what was unticked.
    if ottili_files_core::config::settings_file_was_broken() && matches!(cmd.as_slice(), ["run"] | ["sync"]) {
        eprintln!("{}", lang.t("cli_settings_broken_stop"));
        return Err(());
    }
    match cmd.as_slice() {
        [] | ["help"] | ["--help"] | ["-h"] => { out_raw!("{HELP}"); Ok(()) }
        ["version"] | ["--version"] | ["-V"] => { out!("{}", env!("CARGO_PKG_VERSION")); Ok(()) }
        ["login"] => {
            let open = |url: &str| {
                out!("{}\n  {url}", lang.t("cli_open_browser"));
                let _ = webbrowser::open(url);
            };
            match service::login(env, &paths, &settings.device_name, &lang, Duration::from_secs(300), &|| false, &open) {
                Ok(_) => { out!("{}", lang.t("cli_login_ok")); Ok(()) }
                Err(f) => { eprintln!("{}", lang.t(match f { LoginFailure::Denied => "signin_denied", LoginFailure::TimedOut => "signin_timeout", _ => "signin_failed" })); Err(()) }
            }
        }
        ["logout"] => {
            if let Ok(s) = Service::open(env) { let _ = s.api.sign_out(); }
            TokenStore::new(env, &paths).clear();
            out!("{}", lang.t("cli_logout_ok"));
            Ok(())
        }
        ["status"] => {
            let svc = open(env, &lang)?;
            out!("{}", lang.t("cli_status_title"));
            match svc.api.session() {
                Ok(s) => out!("{}", lang.tf("cli_signed_in_as", &[("name", &s.device_name), ("server", &env.base_url())])),
                Err(e) => { fail(e); return Err(()); }
            }
            out!("{}: {}", lang.t("sync_folder"), svc.sync_root().display());
            if let Some(t) = svc.store.kv_get("last_sync").and_then(|v| v.parse().ok()) { out!("{}", lang.tf("status_last_sync", &[("time", &fmt::ago(&lang, t, now_secs()))])); } else { out!("{}", lang.t("status_never")); }
            if let Ok(ov) = svc.api.overview(None) { if let Some(q) = ov.quota {
                // The same rule as the window lives in core, so both faces can never drift apart.
                if let Some((text, _)) = fmt::quota_line(&q, &lang) { out!("{text}"); }
            } }
            for b in svc.settings.backups.iter().filter(|b| !b.removed) {
                let last = svc.store.kv_get(&format!("backup_last:backup:{}", b.id))
                    .and_then(|v| v.parse::<i64>().ok())
                    .map(|at| format!("  · {}", lang.tf("backup_last", &[("time", &fmt::ago(&lang, at, now_secs()))])))
                    .unwrap_or_default();
                out!("  {} {}{}", if b.enabled { "•" } else { "◦" }, b.path.display(), last);
            }
            out!("\n{}", lang.t("activity_title"));
            for a in svc.store.recent(8).unwrap_or_default() { out!("  {}  {}  {}", fmt::ago(&lang, a.at, now_secs()), a.kind, a.path); }
            Ok(())
        }
        #[cfg(unix)]
        ["sync"] => {
            let svc = open(env, &lang)?;
            let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
            let report = ottili_files_core::mirror::sync_once(&svc, |kind, path| { *counts.entry(kind.to_string()).or_default() += 1; out!("  ✓ {kind} {path}"); }).map_err(&fail)?;
            let count = |kinds: &[&str]| kinds.iter().filter_map(|k| counts.get(*k)).sum::<usize>().to_string();
            let held = report.engine.asked.map_or(0, |asked| asked.trash + asked.remove + asked.overwrite);
            if held > 0 { out!("{}", lang.tf("status_held", &[("count", &held.to_string())])); }
            out!("{}", lang.tf("cli_sync_done", &[("up", &count(&["uploaded"])), ("down", &count(&["downloaded"])), ("del", &count(&["deleted-local", "deleted-remote"])), ("conflicts", &count(&["conflict"])), ("failed", &report.open.iter().filter(|one| matches!(one.phase, ottili_files_core::mirror::Phase::Failed(_))).count().to_string())]));
            let failed = match svc.back_up(&Control::new(), &mut |e| if let Event::Item { kind, path, ok, .. } = e { out!("  {} {kind} {path}", if ok { "✓" } else { "✗" }); }) {
                Ok(sum) => sum.report.failed + sum.errors.len(),
                Err(e) => { fail(e); return Err(()); }
            };
            svc.store.kv_set("last_sync", &now_secs().to_string()).ok();
            if report.signed_out || failed > 0 || !report.engine.problems.is_empty() { Err(()) } else { Ok(()) }
        }
        #[cfg(not(unix))]
        ["sync"] => {
            let svc = open(env, &lang)?;
            let control = Control::new();
            let mut emit = |e: Event| match e {
                Event::Item { kind, path, ok, detail } => out!("  {} {} {}{}", if ok { "✓" } else { "✗" }, kind, path, if detail.is_empty() || ok { String::new() } else { format!(" ({detail})") }),
                Event::Progress { .. } | Event::Started { .. } | Event::Finished { .. } => {}
            };
            match svc.sync_once(&control, false, &mut emit) {
                Ok(sum) => {
                    let r = &sum.report;
                    out!("{}", lang.tf("cli_sync_done", &[("up", &r.uploaded.to_string()), ("down", &r.downloaded.to_string()), ("del", &r.deleted.to_string()), ("conflicts", &r.conflicts.to_string()), ("failed", &(r.failed + sum.errors.len()).to_string())]));
                    for (label, e) in &sum.errors { eprintln!("  {label}: {}", e.describe(&lang)); }
                    if r.held_deletions > 0 { out!("{}", lang.tf("status_held", &[("count", &r.held_deletions.to_string())])); }
                    svc.store.kv_set("last_sync", &now_secs().to_string()).ok();
                    if r.failed + sum.errors.len() > 0 { Err(()) } else { Ok(()) }
                }
                Err(e) => { fail(e); Err(()) }
            }
        }
        ["run"] => {
            let _lock = InstanceLock::acquire(&paths).ok_or_else(|| eprintln!("Ottili Files is already running."))?;
            let handle = daemon::spawn(env);
            out!("{}", lang.t("status_syncing"));
            while let Ok(u) = handle.updates.recv() {
                match u {
                    Update::Status(Status::Idle { .. }) => out!("{}", lang.t("status_ok")),
                    Update::Status(Status::Offline) => out!("{}", lang.t("status_offline")),
                    Update::Status(Status::SignedOut) => { out!("{}", lang.t("cli_not_signed_in")); handle.send(Command::Quit); break; }
                    Update::Status(Status::Attention { detail }) => out!("{} {}", lang.t("status_attention"), if detail.is_empty() { String::new() } else { lang.t(&detail) }),
                    Update::Status(Status::DiskFull) => out!("{}", lang.t("status_disk_full")),
                    Update::Item { kind, path, ok, .. } => out!("  {} {kind} {path}", if ok { "✓" } else { "✗" }),
                    Update::BackupDone { pair, .. } => out!("  ✓ {}", lang.tf("notify_backup_done", &[("name", &backup::pair_name(&settings.backups, &pair))])),
                    _ => {}
                }
            }
            Ok(())
        }
        ["link", folder] => {
            let base = settings.clone();
            settings.sync_root = Some(absolute(folder));
            ottili_files_core::config::save_merged(&paths.settings_file(), &base, &settings).map_err(fail)?;
            out!("{}", lang.tf("cli_folder_linked", &[("path", &absolute(folder).display().to_string())]));
            Ok(())
        }
        ["backup", "list"] => {
            if settings.backups.iter().all(|b| b.removed) { out!("{}", lang.t("backup_empty")); }
            let store = Store::open(&paths.state_db()).ok();
            let now = now_secs();
            for b in settings.backups.iter().filter(|b| !b.removed) {
                let last = store.as_ref()
                    .and_then(|st| st.kv_get(&format!("backup_last:backup:{}", b.id)))
                    .and_then(|v| v.parse::<i64>().ok())
                    .map(|at| format!("  · {}", lang.tf("backup_last", &[("time", &fmt::ago(&lang, at, now))])))
                    .unwrap_or_default();
                out!("{} {}{}", if b.enabled { "•" } else { "◦" }, b.path.display(), last);
            }
            Ok(())
        }
        ["backup", "suggest"] => {
            for s in backup::suggestions() { out!("{}  {}", lang.t(&format!("backup_name_{}", s.key)), s.path.display()); }
            Ok(())
        }
        ["backup", "add", folder] => {
            let path = absolute(folder);
            let root = settings.effective_sync_root(env);
            if let Err(why) = backup::check_source(&path, &root) { eprintln!("{}", lang.tf("cli_error", &[("message", why)])); return Err(()); }
            let base = settings.clone();
            backup::add(&mut settings.backups, &path);
            ottili_files_core::config::save_merged(&paths.settings_file(), &base, &settings).map_err(fail)?;
            out!("{}", lang.tf("cli_backup_added", &[("path", &path.display().to_string())]));
            Ok(())
        }
        ["backup", "remove", folder] => {
            let path = absolute(folder);
            let base = settings.clone();
            let found: Vec<String> = settings.backups.iter().filter(|b| b.path == path).map(|b| b.id.clone()).collect();
            for id in found { backup::remove(&mut settings.backups, &id); }
            ottili_files_core::config::save_merged(&paths.settings_file(), &base, &settings).map_err(fail)?;
            out!("{}", lang.tf("cli_backup_removed", &[("path", &path.display().to_string())]));
            Ok(())
        }
        ["device", "rename", name] => {
            let svc = open(env, &lang)?;
            let session = match svc.api.session() { Ok(s) => s, Err(e) => { fail(e); return Err(()); } };
            match svc.api.rename_device(&session.device_id, name.trim()) {
                // The name the server kept is the truth, so it is what gets shown back.
                Ok(kept) => { out!("{}", lang.tf("cli_device_renamed", &[("name", &kept)])); Ok(()) }
                // This computer was removed while we asked: its token died with it.
                Err(Error::Api { status: 404, code, .. }) if code == "device_not_found" => { eprintln!("{}", lang.t("err_session_ended")); Err(()) }
                // A door that does not know the route simply cannot rename computers yet.
                Err(Error::Api { status: 404 | 405, .. }) => { eprintln!("{}", lang.t("cli_rename_unsupported")); Err(()) }
                // A name the door's grammar refuses (empty, too long): keep the words honest.
                Err(Error::Api { status: 422, .. }) => { eprintln!("{}", lang.t("err_device_name_invalid")); Err(()) }
                Err(e) => { fail(e); Err(()) }
            }
        }
        ["open-web"] => { let _ = webbrowser::open(&env.base_url()); Ok(()) }
        _ => { eprint!("{HELP}"); Err(()) }
    }
}

fn open(env: Env, lang: &Lang) -> Result<Service, ()> {
    Service::open(env).map_err(|e| eprintln!("{}", match e { Error::NotSignedIn => lang.t("cli_not_signed_in"), other => other.describe(lang) }))
}

fn absolute(p: &str) -> PathBuf {
    let path = PathBuf::from(p);
    if path.is_absolute() { path } else { std::env::current_dir().map(|d| d.join(&path)).unwrap_or(path) }
}
