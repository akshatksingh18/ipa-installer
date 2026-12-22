//! What the app remembers between runs. Every file is encrypted with Windows DPAPI, so only this
//! Windows user on this PC can read it.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::renew::Memory;

const ACCOUNT: &str = "account.bin";
const MEMORY: &str = "renewal.bin";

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

impl Store {
    pub fn open() -> Result<Self> {
        let dir = match std::env::var_os("IPA_INSTALLER_DATA") {
            Some(dir) => PathBuf::from(dir),
            None => {
                PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
                    .join("IpaInstaller")
            }
        };
        Self::at(dir)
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

    pub fn ipa(&self, source_id: &str) -> Result<PathBuf> {
        let name: String = source_id
            .chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' => c,
                _ => '_',
            })
            .collect();
        Ok(self.ipa_dir()?.join(format!("{name}.ipa")))
    }

    pub fn save_ipa(&self, source_id: &str, from: &Path) -> Result<()> {
        let to = self.ipa(source_id)?;
        if from.canonicalize().ok() == to.canonicalize().ok() {
            return Ok(());
        }
        let temp = to.with_extension("new");
        fs::copy(from, &temp).with_context(|| format!("Could not copy {}", from.display()))?;
        fs::rename(&temp, &to)?;
        Ok(())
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

        let lock = store.lock().unwrap();
        assert!(store.lock().is_err());
        drop(lock);
        assert!(store.lock().is_ok());

        assert!(store.forget_account().unwrap());
        assert!(store.account().unwrap().is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
