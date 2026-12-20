//! "Start Ottili Files when I sign in to this computer", the same way on every system
//! (registry run key on Windows, login item on macOS, autostart entry on Linux).
use auto_launch::AutoLaunchBuilder;
use ottili_files_core::config::Env;

fn launcher(env: Env) -> Option<auto_launch::AutoLaunch> {
    let exe = std::env::current_exe().ok()?;
    let name = if env.is_staging() { "Ottili Files (staging)" } else { "Ottili Files" };
    let mut args = vec!["--background"];
    if env.is_staging() { args.push("--staging"); }
    AutoLaunchBuilder::new().set_app_name(name).set_app_path(&exe.to_string_lossy()).set_args(&args).build().ok()
}

/// Turn the start-at-sign-in entry on or off. Returns whether it ended up as asked.
pub fn set(env: Env, on: bool) -> bool {
    let Some(l) = launcher(env) else { return false };
    let res = if on { l.enable() } else { l.disable() };
    res.is_ok() || l.is_enabled().map(|now| now == on).unwrap_or(false)
}

pub fn is_on(env: Env) -> bool { launcher(env).and_then(|l| l.is_enabled().ok()).unwrap_or(false) }
