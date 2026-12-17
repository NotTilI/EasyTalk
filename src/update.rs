//! Updates: Beim Start wird auf GitHub nach einem neueren Release gesucht. Auf
//! Wunsch wird die neue Version heruntergeladen, per SHA-256 geprüft, gegen die
//! laufende Datei getauscht und neu gestartet.
//!
//! Das ist die einzige Verbindung zu einem Server – sie lässt sich in den
//! erweiterten Einstellungen abschalten. Es werden keine Nutzerdaten gesendet.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Größter erlaubter Download.
const MAX_DOWNLOAD: u64 = 300 * 1024 * 1024;

/// Name der Programmdatei im Release (so benennt sie der Build-Workflow).
#[cfg(windows)]
pub const ASSET: &str = "EasyTalk-windows-x64.exe";
#[cfg(not(windows))]
pub const ASSET: &str = "EasyTalk-linux-x64";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub notes: String,
    url: String,
    sha_url: String,
    pub size: u64,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// Aktuelle Version. In Debug-Builds zum Testen per `EASYTALK_FAKE_VERSION` änderbar.
pub fn current_version() -> String {
    if cfg!(debug_assertions) {
        if let Ok(v) = std::env::var("EASYTALK_FAKE_VERSION") {
            return v;
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// "owner/name" aus dem `repository`-Eintrag in Cargo.toml.
fn repo() -> Option<String> {
    let r = env!("CARGO_PKG_REPOSITORY");
    let s = r.strip_prefix("https://github.com/")?.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() != 2 || parts[0] == "OWNER" || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(s.to_string())
}

/// "v1.2.3" / "1.2" -> (1, 2, 3)
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().unwrap_or("0").parse().ok()?;
    let c = it.next().unwrap_or("0").parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((a, b, c))
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .user_agent(&format!("EasyTalk-Updater/{}", env!("CARGO_PKG_VERSION")))
        .build()
}

/// Nur Dateien aus den Releases genau dieses Repos.
fn is_release_url(repo: &str, url: &str) -> bool {
    url.starts_with(&format!("https://github.com/{repo}/releases/download/"))
}

/// Gibt es eine neuere Version? (blockiert – im Hintergrund aufrufen)
pub fn check() -> Result<Option<Release>, String> {
    let Some(repo) = repo() else { return Ok(None) };
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let rel: GhRelease = match agent().get(&url).set("Accept", "application/vnd.github+json").call() {
        Ok(r) => r.into_json().map_err(|e| e.to_string())?,
        // noch kein Release veröffentlicht
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let (Some(new), Some(cur)) = (parse_version(&rel.tag_name), parse_version(&current_version())) else { return Ok(None) };
    if new <= cur {
        return Ok(None);
    }
    let asset = rel.assets.iter().find(|a| a.name == ASSET);
    let sha = rel.assets.iter().find(|a| a.name == format!("{ASSET}.sha256"));
    let (Some(asset), Some(sha)) = (asset, sha) else { return Ok(None) };
    if !is_release_url(&repo, &asset.browser_download_url) || !is_release_url(&repo, &sha.browser_download_url) {
        return Ok(None);
    }
    Ok(Some(Release {
        version: format!("{}.{}.{}", new.0, new.1, new.2),
        notes: plain_notes(&rel.body.unwrap_or_default()),
        url: asset.browser_download_url.clone(),
        sha_url: sha.browser_download_url.clone(),
        size: asset.size,
    }))
}

/// Release-Notizen ohne Markdown-Zeichen (für die Anzeige als einfacher Text).
fn plain_notes(md: &str) -> String {
    let lines: Vec<String> = md
        .lines()
        .map(|l| {
            let l = l.trim_end();
            let l = l.trim_start_matches('#').trim_start();
            let l = match l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
                Some(rest) => format!("• {rest}"),
                None => l.to_string(),
            };
            l.replace("**", "").replace("__", "").replace('`', "")
        })
        .collect();
    let text = lines.join("\n");
    let text: String = text.chars().take(1200).collect();
    text.trim().to_string()
}

fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let hex = text.split_whitespace().next()?;
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Lädt die neue Version, prüft sie und ersetzt die laufende Programmdatei.
/// Gibt den Pfad der (neuen) Programmdatei zurück.
pub fn install(rel: &Release, progress: &AtomicU64) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let failed = |e: &dyn std::fmt::Display| trf!("Update fehlgeschlagen: {e}", "Update failed: {e}");
    if rel.size == 0 || rel.size > MAX_DOWNLOAD {
        return Err(failed(&"size"));
    }
    let sha_text = agent().get(&rel.sha_url).call().map_err(|e| failed(&e))?.into_string().map_err(|e| failed(&e))?;
    let expected = parse_sha256(&sha_text).ok_or_else(|| failed(&tr!("Prüfsumme ungültig", "invalid checksum")))?;

    let new = sibling(&exe, ".new");
    let result = (|| -> Result<(), String> {
        let resp = agent().get(&rel.url).call().map_err(|e| failed(&e))?;
        let mut reader = resp.into_reader().take(MAX_DOWNLOAD + 1);
        let mut file = std::fs::File::create(&new).map_err(|e| no_write_access(&e))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| failed(&e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| failed(&e))?;
            total += n as u64;
            progress.store(total, Ordering::Relaxed);
        }
        file.sync_all().map_err(|e| failed(&e))?;
        let digest: [u8; 32] = hasher.finalize().into();
        if total != rel.size || digest != expected {
            return Err(failed(&tr!("Download beschädigt (Prüfsumme stimmt nicht)", "download corrupted (checksum mismatch)")));
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755));
    }
    // Die laufende Datei darf umbenannt (aber unter Windows nicht überschrieben) werden.
    let old = sibling(&exe, ".old");
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(no_write_access(&e));
    }
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&new);
        return Err(failed(&e));
    }
    Ok(exe)
}

fn no_write_access(e: &std::io::Error) -> String {
    trf!(
        "Update nicht möglich: Der Ordner von EasyTalk ist schreibgeschützt ({e}). Lade die neue Version manuell von GitHub herunter.",
        "Update not possible: the EasyTalk folder is write-protected ({e}). Download the new version manually from GitHub."
    )
}

/// Reste eines früheren Updates entfernen.
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(sibling(&exe, ".old"));
        let _ = std::fs::remove_file(sibling(&exe, ".new"));
    }
}

/// Startet die neue Version (sie wartet, bis diese Instanz beendet ist).
pub fn restart(exe: &Path) -> std::io::Result<()> {
    std::process::Command::new(exe).arg("--after-update").spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.10"), Some((1, 10, 0)));
        assert_eq!(parse_version("v2.0.0-beta.1"), Some((2, 0, 0)));
        assert!(parse_version("v1.2.3.4").is_none());
        assert!(parse_version("neu").is_none());
        assert!(parse_version("v1.10.0") > parse_version("v1.9.9"));
    }

    #[test]
    fn notes_are_plain_text() {
        let md = "### Features\n- **Bold** and `code`\n* item";
        assert_eq!(plain_notes(md), "Features\n• Bold and code\n• item");
    }

    #[test]
    fn checksum_and_urls() {
        let h = "ab".repeat(32);
        assert_eq!(parse_sha256(&format!("{h}  EasyTalk.exe\n")), Some([0xab; 32]));
        assert!(parse_sha256("zz").is_none());
        assert!(is_release_url("a/b", "https://github.com/a/b/releases/download/v1/x"));
        assert!(!is_release_url("a/b", "https://evil.example/a/b/releases/download/v1/x"));
        assert!(!is_release_url("a/b", "https://github.com/a/bb/releases/download/v1/x"));
    }
}
