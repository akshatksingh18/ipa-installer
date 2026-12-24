//! Copies of an app's own data: reads them from the iPhone, and packs them as a zip file. The
//! iPhone allows it because the app is signed for development. Run it with `worker::reading`.
//! `restore.rs` puts a copy back.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result, bail};
use plume_utils::Device;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::plan::InstalledApp;
use crate::{iphones, phone};

/// Where iOS keeps what an app saves.
const FOLDERS: [&str; 2] = ["/Documents", "/Library"];
/// Caches can be made again, and SplashBoard holds the system's own pictures of the app.
const SKIPPED: [&str; 2] = ["/Library/Caches", "/Library/SplashBoard"];
/// Larger files are downloads, such as songs, which would keep the iPhone busy for long.
const FILE_LIMIT: usize = 32 * 1024 * 1024;
const TOTAL_LIMIT: usize = 256 * 1024 * 1024;
/// The entry in the zip file that says what the copy is.
const ABOUT: &str = ".ipa-installer.json";

/// What a copy says about itself. Copies made before this existed cannot be put back, because
/// nobody knows which files they lack.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub version: String,
    pub build: String,
    /// Files that were too large, and files and folders the iPhone did not open.
    pub left_out: BTreeSet<String>,
    /// The fingerprint of the iPhone it comes from. Copies made when there was only one lack it.
    #[serde(default)]
    pub iphone: Option<String>,
}

/// An app's data. The paths start with a slash, as on the iPhone.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Copy {
    pub about: About,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Copy {
    pub fn text(&self) -> String {
        let files = |n| if n == 1 { "file" } else { "files" };
        let bytes: usize = self.files.values().map(Vec::len).sum();
        let count = self.files.len();
        let mut text = format!(
            "{count} {}, {:.1} MB",
            files(count),
            bytes as f64 / 1_000_000.0
        );
        let left_out = self.about.left_out.len();
        if left_out > 0 {
            text += &format!(
                ", without {left_out} {} that were too large or locked",
                files(left_out)
            );
        }
        text
    }

    /// Whether it comes from this iPhone. One without a fingerprint is from the main iPhone.
    pub fn is_from(&self, udid: &str, mark: &str) -> bool {
        match &self.about.iphone {
            Some(from) => *from == iphones::fingerprint(udid),
            None => mark == iphones::MAIN,
        }
    }

    /// Whether the app may have had this file without the copy holding it.
    pub fn lacks(&self, path: &str) -> bool {
        self.about.left_out.iter().any(|left| {
            path.strip_prefix(left.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (path, bytes) in &self.files {
            zip.start_file(path.trim_start_matches('/'), SimpleFileOptions::default())?;
            zip.write_all(bytes)?;
        }
        zip.start_file(ABOUT, SimpleFileOptions::default())?;
        zip.write_all(&serde_json::to_vec(&self.about)?)?;
        Ok(zip.finish()?.into_inner())
    }

    pub fn unpack(zip: &[u8]) -> Result<Self> {
        let mut zip = ZipArchive::new(Cursor::new(zip))?;
        let about = zip
            .by_name(ABOUT)
            .context("This copy is from before copies could be put back")?;
        let mut copy = Self {
            about: serde_json::from_reader(about)?,
            files: BTreeMap::new(),
        };
        for index in 0..zip.len() {
            let mut file = zip.by_index(index)?;
            let path = format!("/{}", file.name()?);
            if path[1..] == *ABOUT {
                continue;
            }
            if !is_data(&path) {
                bail!("The copy holds a file that does not belong to the app's data");
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            copy.files.insert(path, bytes);
        }
        Ok(copy)
    }
}

/// Whether a path is a file in one of the copied folders.
fn is_data(path: &str) -> bool {
    let inside = |folder: &str| {
        path.strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    FOLDERS.iter().any(|folder| inside(folder))
        && !SKIPPED.iter().any(|folder| inside(folder))
        && path
            .split('/')
            .skip(1)
            .all(|part| !matches!(part, "" | "." | ".."))
}

/// Reads the app's data from the iPhone.
pub async fn read(phone: &Device, app: &InstalledApp) -> Result<Copy> {
    let mut afc = phone::app_files(phone, &app.id).await?;
    let mut copy = Copy {
        about: About {
            version: app.version.clone(),
            build: app.build.clone(),
            left_out: BTreeSet::new(),
            iphone: Some(iphones::fingerprint(&phone.udid)),
        },
        files: BTreeMap::new(),
    };
    let mut total = 0;
    let mut folders: Vec<String> = FOLDERS.map(String::from).to_vec();
    while let Some(folder) = folders.pop() {
        let Some(names) = phone::step(afc.list_dir(folder.as_str())).await? else {
            copy.about.left_out.insert(folder);
            continue;
        };
        for name in names {
            let path = format!("{folder}/{name}");
            if name == "." || name == ".." || SKIPPED.contains(&path.as_str()) {
                continue;
            }
            let Some(info) = phone::step(afc.get_file_info(path.as_str())).await? else {
                copy.about.left_out.insert(path);
                continue;
            };
            match info.st_ifmt.as_str() {
                "S_IFDIR" => folders.push(path),
                "S_IFREG" => {
                    let limit = FILE_LIMIT.min(TOTAL_LIMIT - total);
                    let bytes = if info.size > limit {
                        None
                    } else {
                        phone::read_file(&mut afc, &path, limit).await?
                    };
                    match bytes {
                        Some(bytes) => {
                            total += bytes.len();
                            copy.files.insert(path, bytes);
                        }
                        None => {
                            copy.about.left_out.insert(path);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if copy.files.is_empty() {
        bail!("The iPhone showed no data to copy. Unlock it and try again");
    }
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_says_what_it_lacks() {
        let mut copy = Copy::default();
        copy.files.insert("/Documents/a".into(), vec![0; 1_250_000]);
        assert_eq!(copy.text(), "1 file, 1.2 MB");
        copy.about.left_out = ["/Documents/big".into(), "/Library/Locked".into()].into();
        assert!(copy.text().contains("without 2 files"));
        assert!(copy.lacks("/Documents/big"));
        assert!(copy.lacks("/Library/Locked/inside"));
        assert!(!copy.lacks("/Documents/bigger"));
    }

    #[test]
    fn a_copy_belongs_to_the_iphone_it_came_from() {
        let mut copy = Copy::default();
        // From before there could be a second iPhone.
        assert!(copy.is_from("1-A", iphones::MAIN));
        assert!(!copy.is_from("2-B", "0123456789ab"));
        copy.about.iphone = Some(iphones::fingerprint("1-A"));
        assert!(copy.is_from("1a", iphones::MAIN));
        assert!(!copy.is_from("2-B", iphones::MAIN));
        let old: About =
            serde_json::from_str(r#"{"version":"1","build":"1","left_out":[]}"#).unwrap();
        assert_eq!(old.iphone, None);
    }

    #[test]
    fn a_copy_survives_packing() {
        let mut copy = Copy::default();
        copy.about.build = "7".into();
        copy.about.left_out.insert("/Documents/big".into());
        copy.files
            .insert("/Library/Preferences/a b.plist".into(), b"one".to_vec());
        copy.files.insert("/Documents/empty".into(), Vec::new());
        assert_eq!(Copy::unpack(&copy.pack().unwrap()).unwrap(), copy);
    }

    #[test]
    fn only_the_apps_data_is_unpacked() {
        for path in [
            "/Documents",
            "/Documents/../x",
            "/Documents//x",
            "/Library/Caches/x",
            "/tmp/x",
            "/Documentsx/y",
        ] {
            assert!(!is_data(path), "{path}");
        }
        assert!(is_data("/Library/Cachesx/y"));

        let mut old = ZipWriter::new(Cursor::new(Vec::new()));
        old.start_file("Documents/a", SimpleFileOptions::default())
            .unwrap();
        let old = old.finish().unwrap().into_inner();
        assert!(Copy::unpack(&old).is_err());
    }
}
