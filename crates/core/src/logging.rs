//! A tiny file logger, so "Open log file" in the settings points at a real log and the app
//! can help with support without carrying a whole logging framework. Writes next to the
//! settings file, rotates at [`MAX_BYTES`], keeps one old file. Deliberately dependency-free.
use log::{LevelFilter, Metadata, Record};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

/// Rotate the log file once it grows past this size; the old content moves to `<name>.1`.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

static LOGGER: OnceLock<FileLogger> = OnceLock::new();

/// Install the file logger at `<data dir>/client.log`. Safe to call more than once; only the
/// first call does anything. Returns the path the logger writes to.
pub fn start(paths: &crate::config::Paths) -> PathBuf {
    let path = paths.log_file();
    if LOGGER.get().is_some() {
        return path;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = OpenOptions::new().append(true).create(true).open(&path).ok();
    let logger = FileLogger { inner: Mutex::new(Inner { file, path: path.clone() }) };
    if LOGGER.set(logger).is_ok() {
        if let Some(logger) = LOGGER.get() {
            let _ = log::set_logger(logger);
            log::set_max_level(LevelFilter::Info);
        }
    }
    install_panic_hook();
    path
}

/// A panic on a GUI thread is otherwise invisible (the Windows subsystem hides the terminal):
/// write it into the log first, then let the default hook do its thing.
fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        prev(info);
    }));
}

struct Inner {
    file: Option<File>,
    path: PathBuf,
}

struct FileLogger {
    inner: Mutex<Inner>,
}

impl FileLogger {
    /// Open the log file again after a rotation. A broken disk must never take the app down.
    fn reopen(inner: &mut Inner) {
        inner.file = OpenOptions::new().append(true).create(true).open(&inner.path).ok();
    }

    fn write(&self, line: &str) {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let big = inner.file.as_ref().and_then(|f| f.metadata().map(|m| m.len()).ok());
        if big.unwrap_or(0) > MAX_BYTES {
            drop(inner.file.take());
            let mut old = inner.path.as_os_str().to_os_string();
            old.push(".1");
            let _ = std::fs::rename(&inner.path, PathBuf::from(old));
            Self::reopen(&mut inner);
        }
        if let Some(file) = inner.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= LevelFilter::Info
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!("[{}] {:<5} {}\n", timestamp(), record.level(), record.args());
        self.write(&line);
    }

    fn flush(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(file) = inner.file.as_mut() {
                let _ = file.flush();
            }
        }
    }
}

/// `2026-12-21 01:23:45` in UTC, from seconds since the epoch. No timezone database is
/// pulled in for a support log; one consistent clock is enough to follow a sync round.
fn timestamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", tod / 3600, (tod % 3600) / 60, tod % 60)
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_readable_utc() {
        let (y, m, d) = civil_from_days(0);
        assert_eq!((y, m, d), (1970, 1, 1));
        let s = timestamp();
        assert_eq!(s.len(), 20, "{s}");
        assert!(s.ends_with('Z'));
    }

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(18_993), (2022, 1, 1));
        assert_eq!(civil_from_days(19_358), (2023, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1)); // leap year
        assert_eq!(civil_from_days(20_808), (2026, 12, 21));
        assert_eq!(civil_from_days(20_819), (2027, 1, 1));
    }
}