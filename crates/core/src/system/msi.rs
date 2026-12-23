//! Windows Installer: is it working right now, and what its log says about
//! an installation made by winget.

use std::path::PathBuf;
use std::time::SystemTime;

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    OpenMutexW, ReleaseMutex, WaitForSingleObject, SYNCHRONIZATION_ACCESS_RIGHTS, SYNCHRONIZATION_SYNCHRONIZE,
};

/// Larger logs are not read (LibreOffice's is about 10 MB).
const MAX_LOG: u64 = 64 * 1024 * 1024;

/// Is Windows Installer in the middle of an installation? It then holds the
/// `_MSIExecute` mutex. `false` when that cannot be known.
pub fn busy() -> bool {
    const ACCESS: SYNCHRONIZATION_ACCESS_RIGHTS = SYNCHRONIZATION_SYNCHRONIZE;
    // SAFETY: plain FFI calls; the handle is checked by the wrapper, used
    // only here and closed once.
    unsafe {
        let Ok(mutex) = OpenMutexW(ACCESS, false, w!("Global\\_MSIExecute")) else {
            return false;
        };
        let state = WaitForSingleObject(mutex, 0);
        if state == WAIT_OBJECT_0 || state == WAIT_ABANDONED {
            let _ = ReleaseMutex(mutex);
        }
        let _ = CloseHandle(mutex);
        state == WAIT_TIMEOUT
    }
}

/// Where winget has the installers write their logs.
fn log_dir() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join(r"Packages\Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\LocalState\DiagOutputDir"))
}

/// The log written by the installer of winget package `id` after `since`.
pub fn winget_log(id: &str, since: SystemTime) -> Option<String> {
    let prefix = format!("{}.", id.to_lowercase());
    let newest = std::fs::read_dir(log_dir()?)
        .ok()?
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.starts_with(&prefix) && name.ends_with(".log")
        })
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified = meta.modified().ok()?;
            (modified >= since && meta.len() <= MAX_LOG).then(|| (modified, e.path()))
        })
        .max()?;
    std::fs::read(newest.1).ok().map(|bytes| decode(&bytes))
}

/// Windows Installer writes its logs in UTF-16 (with a byte order mark).
fn decode(bytes: &[u8]) -> String {
    match bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(rest) => {
            let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
            String::from_utf16_lossy(&units)
        }
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The installation ran for the current user only: its final properties hold
/// `MSIINSTALLPERUSER = 1` and no `ALLUSERS = 1`.
pub fn ran_for_one_user(log: &str) -> bool {
    let has = |property: &str| {
        log.lines().any(|line| {
            line.starts_with("Property(") && line.split_once("): ").is_some_and(|(_, value)| value.trim_end() == property)
        })
    };
    has("MSIINSTALLPERUSER = 1") && !has("ALLUSERS = 1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DesignCraft 0.23.0, installed for everyone, updated by winget 1.30.
    const REFUSED: &str = "=== Logging started: 23/12/2026  12:58:14 ===\r\n\
        Action start 12:58:14: LaunchConditions.\r\n\
        MSI (s) (E8:B8) [12:58:14:808]: Product: DesignCraft -- This app is already installed for everyone. \
        Choose Everyone to update it, or pass ALLUSERS=1 to msiexec.\r\n\
        Action ended 12:58:14: INSTALL. Return value 3.\r\n\
        Property(S): MSIINSTALLPERUSER = 1\r\n\
        Property(S): VirtualMemory = 16389\r\n";

    #[test]
    fn tells_who_the_installation_was_for() {
        assert!(ran_for_one_user(REFUSED));
        // Pandoc: for everyone. The name of another property does not count.
        assert!(!ran_for_one_user("Property(S): ALLUSERS = 1\r\nProperty(S): Privileged = 1\r\n"));
        assert!(!ran_for_one_user("Property(S): MSIINSTALLPERUSER = 1\r\nProperty(S): ALLUSERS = 1\r\n"));
        assert!(!ran_for_one_user("Property(S): SecureCustomProperties = ALLUSERSPROFILE;MSIINSTALLPERUSER = 1"));
        assert!(!ran_for_one_user(""));
    }

    #[test]
    fn reads_utf16_logs() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(REFUSED.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode(&bytes), REFUSED);
        assert_eq!(decode(b"plain"), "plain");
    }

    #[test]
    #[ignore = "reads the state of this PC"]
    fn windows_installer_state() {
        println!("busy: {}", busy());
    }
}
