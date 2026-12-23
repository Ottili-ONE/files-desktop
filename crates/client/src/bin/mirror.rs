//! `mirror <server> <folder> <state.db> <name> [--once]`: one mirrored folder in the foreground. The token of the
//! computer comes from `OTTILI_FILES_TOKEN`; a server for development needs none. What is asked on the way
//! (the emergency brake) is answered with `go-on` or `put-back` on the standard input.

#[cfg(unix)]
fn main() {
    use ottili_files_client::run::{Mirror, Options};
    use ottili_files_sync::Answer;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, folder, state, device] = [0, 1, 2, 3].map(|at| args.get(at).cloned().unwrap_or_default());
    if device.is_empty() { eprintln!("mirror <server> <folder> <state.db> <name> [--once]"); std::process::exit(2); }
    let once = args.iter().any(|a| a == "--once").then(|| std::time::Duration::from_secs(std::env::var("OTTILI_FILES_LIMIT").ok().and_then(|s| s.parse().ok()).unwrap_or(600)));
    let options = Options {
        server, folder: folder.into(), state: state.into(), device, token: std::env::var("OTTILI_FILES_TOKEN").unwrap_or_default(),
        conflict_word: "conflict copy".into(), excluded: std::env::var("OTTILI_FILES_SKIP").map(|s| s.split(',').map(str::to_string).collect()).unwrap_or_default(), hidden: vec![],
        space_names: Default::default(), upload_limit_kbps: 0, download_limit_kbps: 0,
    };
    let mut mirror = match Mirror::open(options) { Ok(mirror) => mirror, Err(e) => { eprintln!("{e}"); std::process::exit(1); } };
    let handle = mirror.handle();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            match line.trim() { "go-on" => handle.answer(Answer::GoOn), "put-back" => handle.answer(Answer::PutBack), "scan" => handle.scan(), "quit" => handle.quit(), _ => {} }
        }
    });
    let talk = std::env::var_os("TALK").is_some();
    if talk { let _ = log::set_logger(&Talk); log::set_max_level(log::LevelFilter::Debug); }
    match mirror.run(once, |news| if talk { eprintln!("{news:?}"); }) {
        Ok(report) => {
            println!("files {} problems {:?} asked {:?} idle {}", report.files, report.engine.problems, report.engine.asked, report.idle);
            if !report.idle { for line in mirror.explain() { println!("  {line}"); } }
        }
        Err(e) => { eprintln!("{e}"); std::process::exit(1); }
    }
}
#[cfg(unix)]
struct Talk;
#[cfg(unix)]
impl log::Log for Talk {
    fn enabled(&self, meta: &log::Metadata) -> bool { meta.target().starts_with("ottili") }
    fn log(&self, record: &log::Record) { if self.enabled(record.metadata()) { eprintln!("{}: {}", record.level(), record.args()); } }
    fn flush(&self) {}
}
#[cfg(not(unix))]
fn main() {}
