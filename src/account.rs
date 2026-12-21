//! One account per PC.
//!
//! * The data is stored machine-wide (Windows: `%ProgramData%\EasyTalk`), not per
//!   user account. So there is exactly one identity per PC.
//! * Only one instance runs at a time (lock file). Starting it again brings the
//!   existing window to the front.
//! * The private key is encrypted and bound to the PC (Windows: DPAPI
//!   in machine scope, Linux: key derived from `/etc/machine-id`). A copied
//!   `identity.json` is worthless on another PC.

use std::fs::File;
use std::path::{Path, PathBuf};

/// Data directory. `profile` only exists in debug builds (for testing several
/// instances on one machine).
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
    // Without an installer/root rights there is no machine-wide writable place
    // on Linux – here the account lives in the user's home directory.
    directories::ProjectDirs::from("", "", "EasyTalk")
        .map(|d| d.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("easytalk-data"))
}

/// Creates the data directory. On Windows it gets permissions for all
/// signed-in users of the PC (it is the PC's account).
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

/// Earlier versions stored data per user (`%APPDATA%\EasyTalk\data`).
/// Existing data is taken over once; the old, unencrypted
/// key is deleted afterwards.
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

/// Holds the lock as long as the value lives. `None` = EasyTalk is already running.
pub fn single_instance(dir: &Path) -> Option<File> {
    #[cfg(windows)]
    let path = dir.join("instance.lock");
    #[cfg(not(windows))]
    let path = {
        // machine-wide, so a second user can't start a second instance either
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
        // locking not supported (e.g. exotic file system) – start anyway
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

/// Brings the window of the already running instance to the front.
/// Returns `false` if it was not found.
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

// ---------------------------------------------------------------- binding to the PC

/// Identifier of the method the key is bound with.
#[cfg(windows)]
pub const BINDING: &str = "dpapi-machine";
#[cfg(not(windows))]
pub const BINDING: &str = "machine-id";

const ENTROPY: &[u8] = b"EasyTalk identity v2";

/// Encrypts the private key so that only this PC can decrypt it.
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW};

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

    /// Folder in which all signed-in users (AU), SYSTEM and administrators
    /// have full access – inherited by all files in it.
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
        // winit registers its windows under the class "Window Class"
        let class = wide(std::ffi::OsStr::new("Window Class"));
        let title = wide(std::ffi::OsStr::new(title));
        unsafe {
            let hwnd = FindWindowW(class.as_ptr(), title.as_ptr());
            if hwnd.is_null() {
                return false;
            }
            // running in the background (window closed to the tray)
            if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOW);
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
        let sealed = super::seal(&secret).expect("seal");
        assert_ne!(&sealed[..], &secret[..]);
        assert_eq!(super::unseal(&sealed).as_deref(), Some(&secret[..]));
        let mut bad = sealed.clone();
        let n = bad.len();
        bad[n / 2] ^= 0x55;
        assert!(super::unseal(&bad).is_none(), "tampered data must not be decrypted");
    }
}
