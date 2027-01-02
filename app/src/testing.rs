//! Whether iphone-control is testing an iPhone right now. It keeps one lock file for each iPhone,
//! locked for as long as it controls that iPhone; Windows lets go of it however the program ends.

use std::path::{Path, PathBuf};

use crate::iphones::same;

/// Whether the iPhone with this ID is being tested. Does not touch the iPhone.
pub fn is_tested(udid: &str) -> bool {
    lock_file(&folder(), udid).is_some_and(|file| held(&file))
}

fn folder() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").unwrap_or_default();
    Path::new(&home).join(".local/share/iphone-control/devices")
}

fn lock_file(dir: &Path, udid: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .find(|path| {
            let name = path.file_stem().and_then(|name| name.to_str());
            path.extension().is_some_and(|end| end == "lock")
                && name.is_some_and(|name| same(name, udid))
        })
}

/// Whether another program holds the lock. Tries a shared lock for an instant, as iphone-control
/// itself does to find out.
#[cfg(windows)]
fn held(file: &Path) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, GetLastError};
    let Ok(file) = std::fs::File::open(file) else {
        return false;
    };
    // Closing the file gives the lock back.
    // SAFETY: only reads the error of the call before.
    !lock(&file, false) && unsafe { GetLastError() } == ERROR_LOCK_VIOLATION
}

#[cfg(not(windows))]
fn held(_: &Path) -> bool {
    false
}

/// Locks the one byte that iphone-control locks, far past the end of the file.
#[cfg(windows)]
fn lock(file: &std::fs::File, alone: bool) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let mut place = OVERLAPPED::default();
    place.Anonymous.Anonymous.OffsetHigh = 0x7fff_ffff;
    let alone = if alone { LOCKFILE_EXCLUSIVE_LOCK } else { 0 };
    let flags = LOCKFILE_FAIL_IMMEDIATELY | alone;
    // SAFETY: the file is open and `place` outlives the call, which does not wait.
    unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut place) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_iphone_is_tested_while_its_lock_is_held() {
        let dir = std::env::temp_dir().join(format!("ipa-testing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("00001111-000A.lock");
        std::fs::write(&path, "{}").unwrap();

        assert_eq!(lock_file(&dir, "00001111000a"), Some(path.clone()));
        assert_eq!(lock_file(&dir, "00002222-000B"), None);
        assert!(!held(&path));
        #[cfg(windows)]
        {
            let tester = std::fs::File::open(&path).unwrap();
            assert!(lock(&tester, true));
            assert!(held(&path));
            drop(tester);
            assert!(!held(&path));
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
