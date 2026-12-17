//! Small helper functions.

pub const MAX_NAME_LEN: usize = 32;

/// Invisible direction control characters. They can visually reverse text
/// (e.g. "invoicefdp.exe" with an invisible U+202E looks like "invoiceexe.pdf") – always remove them.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}')
}

/// Cleans a display name (removes control characters, limits the length).
pub fn clean_name(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .take(MAX_NAME_LEN)
        .collect();
    s.trim().to_string()
}

/// Cleans chat text (line breaks allowed, otherwise no control characters).
pub fn clean_text(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| (*c == '\n' || *c == '\t' || !c.is_control()) && !is_bidi_control(*c))
        .take(crate::proto::MAX_TEXT_LEN)
        .collect();
    s.trim().to_string()
}

/// Safe file name from someone else's suggestion: no path, no reserved
/// characters/names, no hidden direction characters, limited length.
pub fn clean_file_name(s: &str) -> String {
    let base = s.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c) && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .take(120)
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).trim_start_matches('.').to_string();
    if out.is_empty() {
        return tr!("Datei", "file").into();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.insert(0, '_');
    }
    out
}

/// File extension (lower case), e.g. "png".
pub fn file_ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Image formats shown in the chat.
pub fn is_image_name(name: &str) -> bool {
    matches!(file_ext(name).as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
}

/// Files that can run programs when opened.
pub fn is_risky_file(name: &str) -> bool {
    matches!(
        file_ext(name).as_str(),
        "exe" | "msi" | "msix" | "bat" | "cmd" | "com" | "scr" | "pif" | "ps1" | "psm1" | "vbs" | "vbe" | "js" | "jse" | "wsf"
            | "wsh" | "hta" | "lnk" | "url" | "reg" | "jar" | "cpl" | "dll" | "sh" | "run" | "appimage" | "desktop" | "iso"
            | "img" | "vhd" | "vhdx" | "docm" | "xlsm" | "pptm" | "chm"
    )
}

/// Human-readable size, e.g. "3.4 MB".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let s = if u == 0 { format!("{bytes} B") } else if v < 10.0 { format!("{v:.1} {}", UNITS[u]) } else { format!("{v:.0} {}", UNITS[u]) };
    if crate::i18n::is_en() {
        s
    } else {
        s.replace('.', ",")
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn clock_time() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// Initials from a name ("Max Mustermann" -> "MM").
pub fn initials(name: &str) -> String {
    let mut out = String::new();
    for w in name.split_whitespace().take(2) {
        if let Some(c) = w.chars().next() {
            out.extend(c.to_uppercase());
        }
    }
    if out.is_empty() {
        "?".into()
    } else {
        out
    }
}

/// Adds addresses (newest first), without duplicates, limited.
pub fn merge_addrs(list: &mut Vec<String>, new: impl IntoIterator<Item = String>) {
    for a in new {
        let a = a.trim().to_string();
        if a.is_empty() || a.len() > 100 {
            continue;
        }
        list.retain(|x| x != &a);
        list.insert(0, a);
    }
    list.truncate(12);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Max\u{0007}  "), "Max");
        assert_eq!(clean_name(&"x".repeat(100)).len(), MAX_NAME_LEN);
        assert_eq!(initials("max mustermann"), "MM");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(clean_file_name("..\\..\\Windows\\system32\\evil.dll"), "evil.dll");
        assert_eq!(clean_file_name("/etc/passwd"), "passwd");
        assert_eq!(clean_file_name("invoice\u{202E}fdp.exe"), "invoicefdp.exe");
        assert_eq!(clean_file_name("CON.txt"), "_CON.txt");
        assert_eq!(clean_file_name("a<b>:c?.txt. . "), "abc.txt");
        assert!(!clean_file_name("..").is_empty());
        assert!(is_risky_file("Setup.EXE"));
        assert!(!is_risky_file("photo.jpg"));
        assert!(is_image_name("x.JPEG"));
        assert_eq!(clean_name("Max\u{202E}nomiS"), "MaxnomiS");
    }

    #[test]
    fn addrs_merge() {
        let mut v = vec!["a:1".to_string(), "b:2".to_string()];
        merge_addrs(&mut v, vec!["b:2".to_string(), "c:3".to_string()]);
        assert_eq!(v, vec!["c:3", "b:2", "a:1"]);
    }
}
