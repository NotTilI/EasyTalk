//! Ein Konto pro PC.
//!
//! * Die Daten liegen rechnerweit (Windows: `%ProgramData%\EasyTalk`), nicht pro
//!   Benutzerkonto. Es gibt also genau eine Identität pro PC.
//! * Es läuft immer nur eine Instanz (Sperrdatei). Ein zweiter Start holt das
//!   vorhandene Fenster nach vorne.
//! * Der private Schlüssel wird an den PC gebunden verschlüsselt (Windows: DPAPI
//!   im Maschinen-Kontext, Linux: Schlüssel aus `/etc/machine-id`). Eine kopierte
//!   `identity.json` ist auf einem anderen PC wertlos.

use std::fs::File;
use std::path::{Path, PathBuf};

/// Datenverzeichnis. `profile` gibt es nur in Debug-Builds (zum Testen mehrerer
/// Instanzen auf einem Rechner).
pub fn data_dir(profile: Option<&str>) -> PathBuf {
    let base = base_dir();
    match profile {
        Some(p) => {
            let safe: String = p.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
            base.join("profiles").join(if safe.is_empty() { "default".into() } else { safe })
        }
        None => base,
    }
}

#[cfg(windows)]
fn base_dir() -> PathBuf {
    let pd = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    pd.join("EasyTalk")
}

#[cfg(not(windows))]
fn base_dir() -> PathBuf {
    // Ohne Installer/Root-Rechte gibt es unter Linux keinen rechnerweit
    // beschreibbaren Ort – hier liegt das Konto im Benutzerverzeichnis.
    directories::ProjectDirs::from("", "", "EasyTalk")
        .map(|d| d.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("easytalk-data"))
}

/// Legt das Datenverzeichnis an. Unter Windows bekommt es Rechte für alle
/// angemeldeten Benutzer des PCs (es ist das Konto des PCs).
pub fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        if let Some(parent) = dir.parent() {
            if !parent.exists() {
                ensure_dir(parent)?;
            }
        }
        if win::create_shared_dir(dir) || dir.exists() {
            return Ok(());
        }
    }
    std::fs::create_dir_all(dir)
}

/// Frühere Versionen speicherten pro Benutzer (`%APPDATA%\EasyTalk\data`).
/// Vorhandene Daten werden einmalig übernommen; der alte, unverschlüsselte
/// Schlüssel wird danach gelöscht.
pub fn migrate_legacy(dir: &Path) {
    #[cfg(windows)]
    {
        if dir.join("identity.json").exists() || dir != base_dir() {
            return;
        }
        let Some(old) = directories::ProjectDirs::from("", "", "EasyTalk").map(|d| d.data_dir().to_path_buf()) else { return };
        if !old.join("identity.json").exists() {
            return;
        }
        for f in ["config.json", "avatar.png", "identity.json"] {
            let _ = std::fs::copy(old.join(f), dir.join(f));
        }
        if dir.join("identity.json").exists() {
            let _ = std::fs::remove_file(old.join("identity.json"));
        }
    }
    #[cfg(not(windows))]
    let _ = dir;
}

/// Hält die Sperre, solange der Wert lebt. `None` = EasyTalk läuft bereits.
pub fn single_instance(dir: &Path) -> Option<File> {
    #[cfg(windows)]
    let path = dir.join("instance.lock");
    #[cfg(not(windows))]
    let path = {
        // rechnerweit, damit auch ein zweiter Benutzer keine zweite Instanz startet
        let tag: String = dir.to_string_lossy().bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)).to_string();
        let shared = std::env::temp_dir().join("easytalk.lock");
        if dir == base_dir() {
            shared
        } else {
            std::env::temp_dir().join(format!("easytalk-{tag}.lock"))
        }
    };
    let file = open_lock_file(&path)?;
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(std::fs::TryLockError::WouldBlock) => None,
        // Sperren nicht unterstützt (z. B. exotisches Dateisystem) – trotzdem starten
        Err(std::fs::TryLockError::Error(_)) => Some(file),
    }
}

fn open_lock_file(path: &Path) -> Option<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o666);
    }
    opts.open(path).or_else(|_| File::open(path)).ok()
}

/// Holt das Fenster der bereits laufenden Instanz nach vorne.
/// Gibt `false` zurück, wenn es nicht gefunden wurde.
pub fn focus_existing_window() -> bool {
    #[cfg(windows)]
    {
        win::focus_window("EasyTalk")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

// ---------------------------------------------------------------- Bindung an den PC

/// Kennung des Verfahrens, mit dem der Schlüssel gebunden ist.
#[cfg(windows)]
pub const BINDING: &str = "dpapi-machine";
#[cfg(not(windows))]
pub const BINDING: &str = "machine-id";

const ENTROPY: &[u8] = b"EasyTalk identity v2";

/// Verschlüsselt den privaten Schlüssel so, dass ihn nur dieser PC entschlüsseln kann.
pub fn seal(secret: &[u8]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        win::protect(secret)
    }
    #[cfg(not(windows))]
    {
        use chacha20poly1305::aead::{Aead, KeyInit};
        let cipher = chacha20poly1305::ChaCha20Poly1305::new(&machine_key().into());
        let nonce: [u8; 12] = rand::random();
        let mut out = nonce.to_vec();
        out.extend(cipher.encrypt(&nonce.into(), chacha20poly1305::aead::Payload { msg: secret, aad: ENTROPY }).ok()?);
        Some(out)
    }
}

pub fn unseal(sealed: &[u8]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        win::unprotect(sealed)
    }
    #[cfg(not(windows))]
    {
        use chacha20poly1305::aead::{Aead, KeyInit};
        if sealed.len() < 12 {
            return None;
        }
        let cipher = chacha20poly1305::ChaCha20Poly1305::new(&machine_key().into());
        let nonce: [u8; 12] = sealed[..12].try_into().ok()?;
        cipher.decrypt(&nonce.into(), chacha20poly1305::aead::Payload { msg: &sealed[12..], aad: ENTROPY }).ok()
    }
}

#[cfg(not(windows))]
fn machine_key() -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let id = ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let mut h = Sha256::new();
    h.update(ENTROPY);
    h.update(id.trim().as_bytes());
    h.finalize().into()
}

#[cfg(windows)]
mod win {
    use super::ENTROPY;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
    }

    fn take_blob(b: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = unsafe { std::slice::from_raw_parts(b.pbData, b.cbData as usize) }.to_vec();
        unsafe { LocalFree(b.pbData as HLOCAL) };
        v
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe {
            CryptProtectData(&input, null(), &entropy, null(), null(), CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        (ok != 0).then(|| take_blob(out))
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe { CryptUnprotectData(&input, null_mut(), &entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
        (ok != 0).then(|| take_blob(out))
    }

    /// Ordner, in dem alle angemeldeten Benutzer (AU), SYSTEM und Administratoren
    /// volle Rechte haben – vererbt an alle Dateien darin.
    pub fn create_shared_dir(dir: &Path) -> bool {
        let sddl = wide(std::ffi::OsStr::new("D:(A;OICI;FA;;;AU)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) };
        if ok == 0 {
            return false;
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let path = wide(dir.as_os_str());
        let created = unsafe { CreateDirectoryW(path.as_ptr(), &sa) } != 0;
        unsafe { LocalFree(sd as HLOCAL) };
        created
    }

    pub fn focus_window(title: &str) -> bool {
        // winit registriert seine Fenster unter der Klasse "Window Class"
        let class = wide(std::ffi::OsStr::new("Window Class"));
        let title = wide(std::ffi::OsStr::new(title));
        unsafe {
            let hwnd = FindWindowW(class.as_ptr(), title.as_ptr());
            if hwnd.is_null() {
                return false;
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn seal_roundtrip_and_tamper() {
        let secret = [7u8; 32];
        let sealed = super::seal(&secret).expect("versiegeln");
        assert_ne!(&sealed[..], &secret[..]);
        assert_eq!(super::unseal(&sealed).as_deref(), Some(&secret[..]));
        let mut bad = sealed.clone();
        let n = bad.len();
        bad[n / 2] ^= 0x55;
        assert!(super::unseal(&bad).is_none(), "manipulierte Daten dürfen nicht entschlüsselt werden");
    }
}
