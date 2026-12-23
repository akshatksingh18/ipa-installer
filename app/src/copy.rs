//! Saves a copy of an app's own data from the iPhone. It only reads: the iPhone allows it because
//! the app is signed for development. Run it with `worker::reading`.

use std::io::{Cursor, Write};

use anyhow::{Context, Result, bail};
use idevice::IdeviceError;
use plume_utils::Device;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use crate::phone;

/// Where iOS keeps what an app saves. Caches and temporary files can be made again.
const FOLDERS: [&str; 2] = ["/Documents", "/Library"];
const SKIPPED: &str = "/Library/Caches";
/// Larger files are downloads, such as songs, which would keep the iPhone busy for long.
const FILE_LIMIT: usize = 32 * 1024 * 1024;
const TOTAL_LIMIT: usize = 256 * 1024 * 1024;

#[derive(Debug, Default, PartialEq)]
pub struct Copied {
    pub files: usize,
    pub bytes: usize,
    /// Too large, or not readable while the iPhone is locked.
    pub left_out: usize,
}

impl Copied {
    pub fn text(&self) -> String {
        let files = |n| if n == 1 { "file" } else { "files" };
        let mut text = format!(
            "{} {}, {:.1} MB",
            self.files,
            files(self.files),
            self.bytes as f64 / 1_000_000.0
        );
        if self.left_out > 0 {
            text += &format!(
                ", without {} {} that were too large or locked",
                self.left_out,
                files(self.left_out)
            );
        }
        text
    }
}

/// The app's data as a zip file.
pub async fn copy(phone: &Device, id: &str) -> Result<(Vec<u8>, Copied)> {
    let mut afc = phone::app_files(phone, id).await?;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut copied = Copied::default();
    let mut folders: Vec<String> = FOLDERS.map(String::from).to_vec();
    while let Some(folder) = folders.pop() {
        let names = match afc.list_dir(folder.as_str()).await {
            Ok(names) => names,
            Err(IdeviceError::Afc(_)) => {
                copied.left_out += 1;
                continue;
            }
            Err(error) => return Err(error).context("The iPhone went quiet"),
        };
        for name in names {
            let path = format!("{folder}/{name}");
            if name == "." || name == ".." || path == SKIPPED {
                continue;
            }
            let info = match afc.get_file_info(path.as_str()).await {
                Ok(info) => info,
                Err(IdeviceError::Afc(_)) => {
                    copied.left_out += 1;
                    continue;
                }
                Err(error) => return Err(error).context("The iPhone went quiet"),
            };
            match info.st_ifmt.as_str() {
                "S_IFDIR" => folders.push(path),
                "S_IFREG" => {
                    let limit = FILE_LIMIT.min(TOTAL_LIMIT - copied.bytes);
                    let bytes = if info.size > limit {
                        None
                    } else {
                        phone::read_file(&mut afc, &path, limit).await?
                    };
                    let Some(bytes) = bytes else {
                        copied.left_out += 1;
                        continue;
                    };
                    zip.start_file(path.trim_start_matches('/'), SimpleFileOptions::default())?;
                    zip.write_all(&bytes)?;
                    copied.files += 1;
                    copied.bytes += bytes.len();
                }
                _ => {}
            }
        }
    }
    if copied.files == 0 {
        bail!("The iPhone showed no data to copy. Unlock it and try again");
    }
    Ok((zip.finish()?.into_inner(), copied))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_says_what_it_lacks() {
        let mut copied = Copied {
            files: 1,
            bytes: 1_250_000,
            left_out: 0,
        };
        assert_eq!(copied.text(), "1 file, 1.2 MB");
        copied.left_out = 2;
        assert!(copied.text().contains("without 2 files"));
    }
}
