//! Puts a saved copy of an app's data back on the iPhone. Run it with `worker::reading`, with the
//! app closed and its present data saved first.
//!
//! The new files first go to a folder of their own and are read back. Only then are the app's
//! files replaced, one rename each, so a lost connection rarely comes at a bad moment.
//! Errors name no files, because they end up in the log.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use idevice::afc::AfcClient;
use plume_utils::Device;

use crate::copy::{self, Copy};
use crate::phone;
use crate::plan::InstalledApp;

/// In the caches, so that no copy includes it and iOS may clear it.
const STAGE: &str = "/Library/Caches/ipa-installer-restore";

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Files to write, and files the app made since.
    pub write: Vec<String>,
    pub remove: Vec<String>,
    /// Files that differ but stay, because the copy lacks them or a part of them.
    pub stay: usize,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.write.is_empty() && self.remove.is_empty()
    }
}

/// The database a file belongs to. SQLite spreads one over several files, and mixing old and new
/// ones damages it.
fn whole(path: &str) -> &str {
    ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|end| path.strip_suffix(end))
        .unwrap_or(path)
}

fn lacks_part(copy: &Copy, path: &str) -> bool {
    let base = whole(path);
    ["", "-wal", "-shm", "-journal"]
        .iter()
        .any(|end| copy.lacks(&format!("{base}{end}")))
}

/// What has to change to get from the present data to the copy. Fails when that would touch a file
/// that is not saved.
pub fn plan(copy: &Copy, present: &Copy) -> Result<Plan> {
    let mut plan = Plan::default();
    let paths: BTreeSet<&String> = copy.files.keys().chain(present.files.keys()).collect();
    for path in paths {
        let (old, new) = (present.files.get(path), copy.files.get(path));
        if old == new && !present.lacks(path) {
            continue;
        }
        if lacks_part(copy, path) {
            plan.stay += 1;
            continue;
        }
        if lacks_part(present, path) {
            bail!(
                "A file that would be replaced could not be saved first, because it is too large or locked. Unlock the iPhone and try again"
            );
        }
        match new {
            Some(_) => plan.write.push(path.clone()),
            None => plan.remove.push(path.clone()),
        }
    }
    Ok(plan)
}

/// Sends the new files to the folder of their own and reads them back. The app's data stays as it
/// is.
pub async fn stage(phone: &Device, app: &InstalledApp, copy: &Copy, plan: &Plan) -> Result<()> {
    let mut afc = phone::app_files(phone, &app.id).await?;
    phone::step(afc.remove_all(STAGE)).await?;
    phone::step(afc.mk_dir(STAGE))
        .await?
        .context("The iPhone does not allow new files in this app")?;
    for (index, path) in plan.write.iter().enumerate() {
        let bytes = &copy.files[path];
        let staged = format!("{STAGE}/{index}");
        let written = phone::write_file(&mut afc, &staged, bytes).await?;
        let back = phone::read_file(&mut afc, &staged, bytes.len()).await?;
        if !written || back.as_ref() != Some(bytes) {
            phone::step(afc.remove_all(STAGE)).await.ok();
            bail!("The iPhone did not take over a file correctly");
        }
    }
    Ok(())
}

/// Replaces the app's files by the staged ones. An error here can leave the data half replaced.
pub async fn apply(phone: &Device, app: &InstalledApp, present: &Copy, plan: &Plan) -> Result<()> {
    let mut afc = phone::app_files(phone, &app.id).await?;
    for path in &plan.remove {
        phone::step(afc.remove(path.as_str()))
            .await?
            .context("The iPhone did not remove a file")?;
    }
    for (index, path) in plan.write.iter().enumerate() {
        let is_new = !present.files.contains_key(path);
        if let (true, Some((folder, _))) = (is_new, path.rsplit_once('/')) {
            // Refused when it exists. A folder that is really missing stops the next step.
            phone::step(afc.mk_dir(folder)).await?;
        }
        replace(&mut afc, &format!("{STAGE}/{index}"), path).await?;
    }
    phone::step(afc.remove_all(STAGE)).await.ok();
    Ok(())
}

async fn replace(afc: &mut AfcClient, staged: &str, path: &str) -> Result<()> {
    if phone::step(afc.rename(staged, path)).await?.is_some() {
        return Ok(());
    }
    // In case this iPhone does not rename over a file that is there.
    phone::step(afc.remove(path)).await?;
    phone::step(afc.rename(staged, path))
        .await?
        .context("The iPhone did not replace a file")
}

/// Reads the app's data once more and compares it with what was meant to be there.
pub async fn verify(phone: &Device, app: &InstalledApp, copy: &Copy, plan: &Plan) -> Result<()> {
    let found = copy::read(phone, app).await?;
    let wrong = differing(copy, &found, plan);
    if wrong > 0 {
        bail!("{wrong} files on the iPhone differ from the copy");
    }
    Ok(())
}

fn differing(copy: &Copy, found: &Copy, plan: &Plan) -> usize {
    let changed = plan.write.iter().chain(&plan.remove);
    changed
        .filter(|path| found.lacks(path) || found.files.get(*path) != copy.files.get(*path))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(files: &[(&str, &str)], left_out: &[&str]) -> Copy {
        let mut copy = Copy::default();
        for (path, text) in files {
            copy.files
                .insert(path.to_string(), text.as_bytes().to_vec());
        }
        copy.about.left_out = left_out.iter().map(|path| path.to_string()).collect();
        copy
    }

    #[test]
    fn only_differences_change() {
        let copy = data(&[("/Documents/a", "1"), ("/Documents/b", "1")], &[]);
        let present = data(&[("/Documents/a", "1"), ("/Documents/c", "1")], &[]);
        let made = plan(&copy, &present).unwrap();
        assert_eq!(made.write, ["/Documents/b"]);
        assert_eq!(made.remove, ["/Documents/c"]);
        assert_eq!(differing(&copy, &present, &made), 2);
        assert_eq!(differing(&copy, &copy, &made), 0);
        assert!(plan(&copy, &copy).unwrap().is_empty());
    }

    #[test]
    fn files_the_copy_lacks_stay() {
        let copy = data(&[("/Documents/a", "1")], &["/Documents/song", "/Library/X"]);
        let present = data(
            &[
                ("/Documents/a", "1"),
                ("/Documents/song", "2"),
                ("/Library/X/y", "2"),
            ],
            &[],
        );
        let made = plan(&copy, &present).unwrap();
        assert!(made.is_empty());
        assert_eq!(made.stay, 2);
    }

    #[test]
    fn a_database_is_never_mixed() {
        // The copy lacks the database itself, so its side file stays too.
        let copy = data(
            &[("/Documents/d.sqlite-wal", "1")],
            &["/Documents/d.sqlite"],
        );
        let present = data(&[("/Documents/d.sqlite-wal", "2")], &[]);
        assert!(plan(&copy, &present).unwrap().is_empty());
        // A leftover side file goes when the copy's database had none.
        let copy = data(&[("/Documents/d.sqlite", "1")], &[]);
        let made = plan(&copy, &present).unwrap();
        assert_eq!(made.write, ["/Documents/d.sqlite"]);
        assert_eq!(made.remove, ["/Documents/d.sqlite-wal"]);
    }

    #[test]
    fn nothing_unsaved_is_replaced() {
        let copy = data(&[("/Documents/d.sqlite", "1")], &[]);
        for locked in [
            "/Documents",
            "/Documents/d.sqlite",
            "/Documents/d.sqlite-wal",
        ] {
            assert!(plan(&copy, &data(&[], &[locked])).is_err(), "{locked}");
        }
        // Newer files that cannot be read and are not in the copy are left alone.
        let made = plan(&copy, &data(&[], &["/Library/locked"])).unwrap();
        assert_eq!(made.write.len(), 1);
    }
}
