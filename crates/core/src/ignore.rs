//! What is never synced (temporary and system files), and which names an operating system cannot hold.
use globset::{Glob, GlobSet, GlobSetBuilder};

const BUILT_IN: &[&str] = &[
    ".DS_Store", "._*", "Thumbs.db", "desktop.ini", "ehthumbs.db", ".Spotlight-V100", ".Trashes", ".fseventsd", ".TemporaryItems",
    "$RECYCLE.BIN", "System Volume Information", "~$*", ".~lock.*#", "*.crdownload", "*.part", "*.partial", "*.ottili-partial", ".nfs*", ".directory",
];

pub struct Ignore { set: GlobSet }

impl Ignore {
    pub fn new(extra: &[String]) -> Ignore {
        let mut b = GlobSetBuilder::new();
        for p in BUILT_IN.iter().copied().map(String::from).chain(extra.iter().cloned()) {
            let p = p.trim();
            if p.is_empty() || p.starts_with('#') { continue; }
            if let Ok(g) = Glob::new(p) { b.add(g); }
        }
        Ignore { set: b.build().unwrap_or_else(|_| GlobSetBuilder::new().build().unwrap()) }
    }
    /// A path is ignored when any of its parts matches (so ignoring a folder name ignores everything inside it).
    pub fn is_ignored(&self, rel_path: &str) -> bool { rel_path.split('/').any(|part| self.set.is_match(part)) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os { Windows, MacOs, Linux }
impl Os {
    pub fn current() -> Os { if cfg!(windows) { Os::Windows } else if cfg!(target_os = "macos") { Os::MacOs } else { Os::Linux } }
    pub fn api_name(self) -> &'static str { match self { Os::Windows => "windows", Os::MacOs => "macos", Os::Linux => "linux" } }
    pub fn case_insensitive(self) -> bool { self != Os::Linux }
}

/// Can a file or folder of this name be created on `os`? (Servers allow names Windows does not.)
pub fn name_ok_on(os: Os, name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') { return false; }
    if os == Os::Windows {
        if name.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*') || (c as u32) < 32) { return false; }
        if name.ends_with('.') || name.ends_with(' ') { return false; }
        let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"];
        if RESERVED.contains(&stem.as_str()) { return false; }
    }
    if os == Os::MacOs && name.contains(':') { return false; }
    true
}

/// Name of the copy that keeps a local version when both sides changed: `report (conflict copy Laptop 2026-12-20 20-41).docx`.
pub fn conflict_name(name: &str, device: &str, stamp: &str) -> String {
    let device: String = device.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_')).collect();
    let tag = format!(" (conflict copy {} {})", device.trim(), stamp);
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 12 => format!("{}{}{}", &name[..i], tag, &name[i..]),
        _ => format!("{name}{tag}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_and_temp_files_are_left_out_anywhere_in_the_path() {
        let i = Ignore::new(&["*.log".into(), "build".into()]);
        for p in [".DS_Store", "a/Thumbs.db", "a/b/~$Budget.xlsx", ".~lock.x.odt#", "x.crdownload", "run.log", "proj/build/out.o", "$RECYCLE.BIN/x"] { assert!(i.is_ignored(p), "{p}"); }
        for p in ["Budget.xlsx", "a/b.txt", "builder/x", "notes.log.txt"] { assert!(!i.is_ignored(p), "{p}"); }
    }
    #[test]
    fn windows_names() {
        for n in ["a:b", "what?", "CON", "con.txt", "x.", "x ", "a|b", "NUL.tar.gz"] { assert!(!name_ok_on(Os::Windows, n), "{n}"); }
        for n in ["a b.txt", "Report 2026.pdf", "ümlaut.txt", "CONSOLE.txt", ".hidden"] { assert!(name_ok_on(Os::Windows, n), "{n}"); }
        assert!(name_ok_on(Os::Linux, "a:b?"));
        assert!(!name_ok_on(Os::MacOs, "a:b"));
        assert!(!name_ok_on(Os::Linux, ".."));
    }
    #[test]
    fn conflict_copies_keep_the_extension() {
        assert_eq!(conflict_name("report.docx", "Anna's PC", "2026-12-20 20-41"), "report (conflict copy Annas PC 2026-12-20 20-41).docx");
        assert_eq!(conflict_name("Makefile", "PC", "t"), "Makefile (conflict copy PC t)");
        assert_eq!(conflict_name(".env", "PC", "t"), ".env (conflict copy PC t)");
    }
}
