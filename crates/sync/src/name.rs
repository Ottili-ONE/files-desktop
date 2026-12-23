//! Names: when two are the same for the server, what a disk accepts, and names for copies.

use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

pub type Name = Arc<str>;

/// Two names with the same key cannot be in one folder. The server compares them the same way: composed, in
/// lower case.
pub fn key(name: &str) -> Name {
    if name.is_ascii() {
        if name.bytes().any(|b| b.is_ascii_uppercase()) { name.to_ascii_lowercase().into() } else { name.into() }
    } else {
        name.nfc().collect::<String>().to_lowercase().into()
    }
}

/// Can the server take this name?
pub fn is_valid(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.chars().count() <= 256 && !name.chars().any(|c| c == '/' || c.is_control())
}

/// Files that belong to the system or to a program that is working. They stay where they are.
pub fn is_ignored(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with("~$") || lower.starts_with(".~lock.") || lower.starts_with(".ottili-files") || lower.ends_with(".part") || lower.ends_with(".crdownload") || lower.ends_with(".ottili-partial")
        || matches!(lower.as_str(), ".ds_store" | "thumbs.db" | "desktop.ini" | ".directory") || (lower.starts_with("._") && lower.len() > 2)
}

/// `report.txt` becomes `report (conflict copy, Laptop).txt`, and with `n` above 1 `… (conflict copy 2, Laptop)…`.
pub fn conflict(name: &str, word: &str, device: &str, n: u32) -> Name {
    let split = match name.rfind('.') { Some(at) if at > 0 && name.len() - at <= 17 && !name[at..].contains(' ') => at, _ => name.len() };
    let (base, end) = name.split_at(split);
    // A copy of a copy does not get a second bracket.
    let base = match base.rfind(&format!(" ({word}")) { Some(at) if base.ends_with(')') => &base[..at], _ => base };
    let tail = if n > 1 { format!(" ({word} {n}, {device}){end}") } else { format!(" ({word}, {device}){end}") };
    let room = 256usize.saturating_sub(tail.chars().count());
    let base: String = base.chars().take(room).collect();
    format!("{base}{tail}").into()
}

/// How names have to look on a disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Naming {
    /// Linux and macOS: everything but `/`.
    Unix,
    /// Windows forbids some characters, endings and old device names.
    Windows,
}

const FORBIDDEN: &str = "<>:\"\\|?*";

impl Naming {
    /// The name on this disk for a name of the server. What the disk cannot have is written as a look-alike in the
    /// range Windows itself uses for this (U+F000 and up), so that [`Naming::from_disk`] finds the way back.
    pub fn to_disk(self, name: &Name) -> Name {
        if self == Naming::Unix { return name.clone(); }
        let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0');
        let last = name.chars().count() - 1;
        let mapped: String = name.chars().enumerate().map(|(i, c)| {
            if FORBIDDEN.contains(c) || (i == last && (c == '.' || c == ' ')) || (device && i == 0) { char::from_u32(0xF000 + c as u32).unwrap_or(c) } else { c }
        }).collect();
        if mapped == **name { name.clone() } else { mapped.into() }
    }

    pub fn from_disk(self, name: &Name) -> Name {
        if self == Naming::Unix || !name.chars().any(|c| ('\u{F020}'..='\u{F07E}').contains(&c)) { return name.clone(); }
        name.chars().map(|c| if ('\u{F020}'..='\u{F07E}').contains(&c) { char::from_u32(c as u32 - 0xF000).unwrap_or(c) } else { c }).collect::<String>().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_name_for_the_server() {
        assert_eq!(key("Bericht.TXT"), key("bericht.txt"));
        assert_eq!(key("Mu\u{308}ller"), key("MÜLLER"));
        assert_ne!(key("a"), key("b"));
    }

    #[test]
    fn copies_keep_their_ending_and_do_not_pile_up() {
        let one = conflict("Plan.docx", "conflict copy", "Laptop", 1);
        assert_eq!(&*one, "Plan (conflict copy, Laptop).docx");
        assert_eq!(&*conflict(&one, "conflict copy", "Laptop", 2), "Plan (conflict copy 2, Laptop).docx");
        assert_eq!(&*conflict(".bashrc", "conflict copy", "L", 1), ".bashrc (conflict copy, L)");
        assert_eq!(conflict(&"x".repeat(256), "conflict copy", "Laptop", 1).chars().count(), 256);
    }

    #[test]
    fn there_and_back_on_windows() {
        for name in ["a:b?.txt", "CON", "com1.log", "Ende.", "Ende ", "ganz normal.txt", "NULL", "ä|ö"] {
            let name: Name = name.into();
            let disk = Naming::Windows.to_disk(&name);
            assert!(!disk.chars().any(|c| FORBIDDEN.contains(c)), "{disk}");
            assert!(!disk.ends_with('.') && !disk.ends_with(' '));
            assert_eq!(Naming::Windows.from_disk(&disk), name);
        }
        assert_eq!(&*Naming::Windows.to_disk(&"NULL".into()), "NULL");
        assert_ne!(&*Naming::Windows.to_disk(&"con.txt".into()), "con.txt");
    }
}
