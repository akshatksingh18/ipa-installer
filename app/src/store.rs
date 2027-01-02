//! What the app remembers between runs. Every file is encrypted with Windows DPAPI, so only this
//! Windows user on this PC can read it.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::renew::Memory;

const ACCOUNT: &str = "account.bin";
const MEMORY: &str = "renewal.bin";
/// How many copies of an app's data are kept.
const COPIES: usize = 3;

/// A signed-in Apple account. Holds Apple's session token, never the password.
#[derive(Serialize, Deserialize, Clone)]
pub struct SavedAccount {
    pub email: String,
    pub adsid: String,
    pub token: String,
    pub team_id: String,
    pub identity_server: String,
}

pub struct Store {
    dir: PathBuf,
}

/// Said when this was started from inside another app that gives it a private copy of its data.
pub const WRONG_START: &str = "Started from inside another app, such as Claude, so the saved sign-in and apps can't be read. Nothing was changed. Start it from the Start menu or a terminal";

/// Whether Windows puts what is written in this folder somewhere else, as it does for programs that
/// some apps start. Only a new file shows it: files that were never changed there look normal.
fn is_private_copy(dir: &Path) -> bool {
    let name = format!("where-{}.tmp", std::process::id());
    let probe = dir.join(&name);
    if fs::write(&probe, "").is_err() {
        return false;
    }
    let real = (probe.canonicalize(), dir.canonicalize());
    fs::remove_file(&probe).ok();
    matches!(real, (Ok(probe), Ok(dir)) if probe != dir.join(&name))
}

impl Store {
    pub fn open() -> Result<Self> {
        if let Some(dir) = std::env::var_os("IPA_INSTALLER_DATA") {
            return Self::at(dir.into());
        }
        let dir = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
        let store = Self::at(PathBuf::from(dir).join("IpaInstaller"))?;
        if is_private_copy(&store.dir) {
            bail!(WRONG_START);
        }
        Ok(store)
    }

    pub fn at(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir).with_context(|| format!("Could not create {}", dir.display()))?;
        Ok(Self { dir })
    }

    /// Folder for the Mac identity state that the engine keeps, one per identity server.
    pub fn identity_dir(&self, server: &str) -> Result<PathBuf> {
        let name: String = server
            .trim_start_matches("https://")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = self.dir.join("identity").join(name);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn account(&self) -> Result<Option<SavedAccount>> {
        self.read(ACCOUNT)
    }

    pub fn save_account(&self, account: &SavedAccount) -> Result<()> {
        self.write(ACCOUNT, account)
    }

    pub fn forget_account(&self) -> Result<bool> {
        let path = self.dir.join(ACCOUNT);
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }

    pub fn signing_key(&self, team_id: &str) -> Result<Option<String>> {
        self.read(&key_file(team_id))
    }

    pub fn save_signing_key(&self, team_id: &str, key_pem: &str) -> Result<()> {
        self.write(&key_file(team_id), &key_pem)
    }

    pub fn memory(&self) -> Result<Memory> {
        Ok(self.read(MEMORY)?.unwrap_or_default())
    }

    pub fn save_memory(&self, memory: &Memory) -> Result<()> {
        self.write(MEMORY, memory)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the last installed IPA of each app is kept, because renewing needs it again.
    pub fn ipa_dir(&self) -> Result<PathBuf> {
        let dir = self.dir.join("ipas");
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn ipa(&self, key: &str) -> Result<PathBuf> {
        Ok(self.ipa_dir()?.join(format!("{}.ipa", plain(key))))
    }

    /// The IPA that was installed before the last one.
    pub fn previous_ipa(&self, key: &str) -> Result<PathBuf> {
        let dir = self.dir.join("previous");
        fs::create_dir_all(&dir)?;
        Ok(dir.join(format!("{}.ipa", plain(key))))
    }

    /// Keeps the IPA for renewal. With `replaces`, the one kept so far becomes the previous one.
    pub fn save_ipa(&self, key: &str, from: &Path, replaces: bool) -> Result<()> {
        let to = self.ipa(key)?;
        if from.canonicalize().ok() == to.canonicalize().ok() {
            return Ok(());
        }
        let temp = to.with_extension("new");
        fs::copy(from, &temp).with_context(|| format!("Could not copy {}", from.display()))?;
        // After the copy, because `from` may be the previous one.
        if replaces && to.is_file() {
            fs::rename(&to, self.previous_ipa(key)?)?;
        }
        fs::rename(&temp, &to)?;
        Ok(())
    }

    pub fn crash_dir(&self) -> PathBuf {
        self.dir.join("crashes")
    }

    /// Crash reports of one iPhone. Two can name theirs the same.
    pub fn crash_dir_of(&self, mark: &str) -> PathBuf {
        self.crash_dir().join(plain(mark))
    }

    /// Keeps an encrypted copy of an app's data, and the ones before it up to `COPIES` in all.
    /// Keeps the newest ones, and `keep` as well.
    pub fn save_copy(&self, key: &str, at: i64, zip: &[u8], keep: Option<i64>) -> Result<()> {
        let dir = self.dir.join("copies");
        fs::create_dir_all(&dir)?;
        let temp = dir.join("copy.new");
        fs::write(&temp, protect(zip)?)?;
        fs::rename(&temp, dir.join(format!("{}@{at}.bin", plain(key))))?;
        let copies = self.copies(key);
        for (at, old) in copies.iter().rev().skip(COPIES) {
            if Some(*at) != keep {
                fs::remove_file(old).ok();
            }
        }
        Ok(())
    }

    /// The copies of an app's data and when they were made, newest last.
    fn copies(&self, key: &str) -> Vec<(i64, PathBuf)> {
        let start = format!("{}@", plain(key));
        let mut copies: Vec<_> = fs::read_dir(self.dir.join("copies"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let at = name.strip_prefix(&start)?.strip_suffix(".bin")?;
                Some((at.parse().ok()?, entry.path()))
            })
            .collect();
        copies.sort();
        copies
    }

    /// The newest copy of an app's data as a zip file, and when it was made.
    pub fn last_copy(&self, key: &str) -> Result<Option<(i64, Vec<u8>)>> {
        let Some((at, path)) = self.copies(key).pop() else {
            return Ok(None);
        };
        Ok(Some((at, self.copy(&path)?)))
    }

    /// One of the copies as a zip file.
    fn copy(&self, path: &Path) -> Result<Vec<u8>> {
        unprotect(&fs::read(path)?)
    }

    /// All copies of an app's data as zip files, newest first.
    pub fn all_copies(&self, key: &str) -> Result<Vec<(i64, Vec<u8>)>> {
        let copies = self.copies(key);
        let newest = copies.iter().rev();
        newest
            .map(|(at, path)| Ok((*at, self.copy(path)?)))
            .collect()
    }

    /// Lets only one window or command work with Apple and the iPhone at a time.
    pub fn lock(&self) -> Result<fs::File> {
        let file = fs::File::create(self.dir.join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                bail!("IPA Installer is already working on something. Try again when it is done")
            }
            Err(fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = self.dir.join(name);
        if !path.exists() {
            return Ok(None);
        }
        let plain = unprotect(&fs::read(&path)?)
            .with_context(|| format!("Could not unlock {}", path.display()))?;
        Ok(Some(serde_json::from_slice(&plain)?))
    }

    fn write<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        let sealed = protect(&serde_json::to_vec(value)?)?;
        // Write beside the target first, so a crash never leaves a half-written file.
        let temp = self.dir.join(format!("{name}.new"));
        fs::write(&temp, sealed)?;
        fs::rename(&temp, self.dir.join(name))?;
        Ok(())
    }
}

/// An app's key as a file name.
fn plain(key: &str) -> String {
    key.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '~' => c,
            _ => '_',
        })
        .collect()
}

fn key_file(team_id: &str) -> String {
    format!("signing-key-{team_id}.bin")
}

/// The key Impactor already uses on this PC for the same team, if there is one.
pub fn impactor_key(team_id: &str) -> Option<String> {
    let path = PathBuf::from(std::env::var_os("APPDATA")?)
        .join("PlumeImpactor")
        .join("keys")
        .join(team_id)
        .join("key.pem");
    fs::read_to_string(path).ok()
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, true)
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, false)
}

#[cfg(windows)]
fn dpapi(data: &[u8], seal: bool) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len())?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    // SAFETY: `input` points at `data` for the whole call and is only read. On success Windows
    // allocates `output`, which is copied once and then freed with LocalFree as documented.
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            bail!(
                "Windows encryption failed: {}",
                std::io::Error::last_os_error()
            );
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}

#[cfg(not(windows))]
fn protect(_: &[u8]) -> Result<Vec<u8>> {
    bail!("Saving secrets is only supported on Windows")
}

#[cfg(not(windows))]
fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
    bail!("Saving secrets is only supported on Windows")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_normal_folder_is_no_private_copy() {
        let dir = std::env::temp_dir().join(format!("ipa-where-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(!is_private_copy(&dir));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn secrets_are_encrypted_on_disk_and_read_back() {
        let dir = std::env::temp_dir().join(format!("ipa-installer-test-{}", std::process::id()));
        let store = Store::at(dir.clone()).unwrap();
        let account = SavedAccount {
            email: "someone@example.com".into(),
            adsid: "id".into(),
            token: "very-secret-token".into(),
            team_id: "TEAM123456".into(),
            identity_server: "https://example.com".into(),
        };
        store.save_account(&account).unwrap();
        store.save_signing_key("TEAM123456", "secret-key").unwrap();

        let raw = fs::read(dir.join(ACCOUNT)).unwrap();
        assert!(!raw.windows(11).any(|w| w == b"very-secret"));
        assert_eq!(store.account().unwrap().unwrap().token, account.token);
        assert_eq!(
            store.signing_key("TEAM123456").unwrap().unwrap(),
            "secret-key"
        );
        assert!(store.signing_key("OTHERTEAM1").unwrap().is_none());

        assert!(store.memory().unwrap().apps.is_empty());
        let mut memory = store.memory().unwrap();
        memory.last_alert = Some(5);
        store.save_memory(&memory).unwrap();
        assert_eq!(store.memory().unwrap(), memory);

        for at in 1..=5 {
            store
                .save_copy("a.b", at, format!("health {at}").as_bytes(), None)
                .unwrap();
        }
        store.save_copy("a.bc", 9, b"other", None).unwrap();
        assert_eq!(store.copies("a.b").len(), COPIES);
        let (at, zip) = store.last_copy("a.b").unwrap().unwrap();
        assert_eq!((at, zip.as_slice()), (5, b"health 5".as_slice()));
        let raw = fs::read(&store.copies("a.b")[0].1).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"health"));
        // The copy that is being put back stays, although it is the oldest.
        store.save_copy("a.b", 6, b"health 6", Some(3)).unwrap();
        let all = store.all_copies("a.b").unwrap();
        assert_eq!(all.iter().map(|c| c.0).collect::<Vec<_>>(), [6, 5, 4, 3]);

        let (one, two) = (dir.join("1.ipa"), dir.join("2.ipa"));
        fs::write(&one, "one").unwrap();
        fs::write(&two, "two").unwrap();
        let kept = |path: PathBuf| fs::read_to_string(path).unwrap();
        store.save_ipa("a", &one, false).unwrap();
        store.save_ipa("a", &two, true).unwrap();
        assert_eq!(kept(store.ipa("a").unwrap()), "two");
        // Going back swaps the two.
        let previous = store.previous_ipa("a").unwrap();
        store.save_ipa("a", &previous, true).unwrap();
        assert_eq!(kept(store.ipa("a").unwrap()), "one");
        assert_eq!(kept(previous), "two");

        // The same app on another iPhone shares nothing with it.
        let other = crate::iphones::key("0123456789ab", "a.b");
        assert!(store.all_copies(&other).unwrap().is_empty());
        store.save_copy(&other, 7, b"spare", None).unwrap();
        assert_eq!(store.last_copy(&other).unwrap().unwrap().1, b"spare");
        assert_eq!(store.last_copy("a.b").unwrap().unwrap().0, 6);
        let other = crate::iphones::key("0123456789ab", "a");
        store.save_ipa(&other, &two, false).unwrap();
        assert_eq!(kept(store.ipa("a").unwrap()), "one");
        assert_eq!(kept(store.ipa(&other).unwrap()), "two");

        let lock = store.lock().unwrap();
        assert!(store.lock().is_err());
        drop(lock);
        assert!(store.lock().is_ok());

        assert!(store.forget_account().unwrap());
        assert!(store.account().unwrap().is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
