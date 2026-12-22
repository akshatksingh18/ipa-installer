//! Finds newer versions of the apps kept renewed in Downloads\IPAs, where finished builds are put.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use zip::ZipArchive;

use crate::install::is_ipa;
use crate::plan::is_newer;
use crate::renew::App;

/// Far more than any app's main settings file needs.
const PLIST_LIMIT: u64 = 4 * 1024 * 1024;

/// An IPA and what it says about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Ipa {
    pub path: PathBuf,
    pub source_id: String,
    pub version: String,
    pub build: String,
}

/// The folder, when it exists.
pub fn folder() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Downloads").join("IPAs"))
        .filter(|dir| dir.is_dir())
}

/// Remembers the files it has read, because it looks every few seconds.
#[derive(Default)]
pub struct Inbox {
    read: HashMap<PathBuf, (Option<SystemTime>, u64, Ipa)>,
}

impl Inbox {
    /// Every readable IPA in the folder. One that is still being copied is not readable yet.
    pub fn look(&mut self, dir: &Path) -> Vec<Ipa> {
        let mut before = std::mem::take(&mut self.read);
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(meta) = path
                .metadata()
                .ok()
                .filter(|m| m.is_file() && is_ipa(&path))
            else {
                continue;
            };
            let (changed, size) = (meta.modified().ok(), meta.len());
            let ipa = match before.remove(&path) {
                Some((c, s, ipa)) if (c, s) == (changed, size) => Some(ipa),
                _ => read(&path),
            };
            if let Some(ipa) = ipa {
                self.read.insert(path, (changed, size, ipa));
            }
        }
        self.read.values().map(|(_, _, ipa)| ipa.clone()).collect()
    }
}

fn read(path: &Path) -> Option<Ipa> {
    let mut archive = ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let index = (0..archive.len()).find(|&i| {
        archive
            .by_index(i)
            .ok()
            .and_then(|entry| Some(is_main_plist(&entry.name().ok()?)))
            .unwrap_or(false)
    })?;
    let mut bytes = Vec::new();
    let entry = archive.by_index(index).ok()?;
    entry.take(PLIST_LIMIT).read_to_end(&mut bytes).ok()?;
    let info: plist::Dictionary = plist::from_bytes(&bytes).ok()?;
    let text = |key: &str| Some(info.get(key)?.as_string()?.to_string());
    Some(Ipa {
        path: path.to_path_buf(),
        source_id: text("CFBundleIdentifier")?,
        version: text("CFBundleShortVersionString").unwrap_or_default(),
        build: text("CFBundleVersion")?,
    })
}

/// `Payload/<name>.app/Info.plist`, not the one of a widget or framework inside the app.
fn is_main_plist(name: &str) -> bool {
    name.starts_with("Payload/") && name.ends_with("/Info.plist") && name.matches('/').count() == 2
}

/// The newest version of each app that is ahead of the one on the iPhone.
pub fn updates(apps: &[App], ipas: &[Ipa]) -> Vec<(App, Ipa)> {
    apps.iter()
        .filter_map(|app| {
            let newest = ipas
                .iter()
                .filter(|ipa| ipa.source_id == app.source_id && is_newer(&app.build, &ipa.build))
                .reduce(|a, b| if is_newer(&a.build, &b.build) { b } else { a })?;
            Some((app.clone(), newest.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn ipa(source_id: &str, build: &str) -> Ipa {
        Ipa {
            path: format!("{source_id}-{build}.ipa").into(),
            source_id: source_id.into(),
            version: "1.0".into(),
            build: build.into(),
        }
    }

    fn app(source_id: &str, build: &str) -> App {
        App {
            source_id: source_id.into(),
            id: format!("{source_id}.TEAM123456"),
            name: "App".into(),
            version: "1.0".into(),
            build: build.into(),
            expires: 0,
        }
    }

    #[test]
    fn only_the_newest_build_ahead_of_the_iphone_is_taken() {
        let files = [ipa("a", "9"), ipa("a", "11"), ipa("a", "10"), ipa("b", "5")];
        let found = updates(&[app("a", "9"), app("b", "5")], &files);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.build, "11");
    }

    #[test]
    fn other_apps_and_unclear_builds_are_left_alone() {
        let files = [ipa("new", "2"), ipa("a", "beta"), ipa("a", "8")];
        assert!(updates(&[app("a", "9")], &files).is_empty());
    }

    fn write_ipa(path: &Path, build: &str) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let plist = |id: &str| {
            let mut info = plist::Dictionary::new();
            info.insert("CFBundleIdentifier".into(), id.into());
            info.insert("CFBundleShortVersionString".into(), "2.0".into());
            info.insert("CFBundleVersion".into(), build.into());
            let mut bytes = Vec::new();
            plist::Value::Dictionary(info)
                .to_writer_xml(&mut bytes)
                .unwrap();
            bytes
        };
        for (name, id) in [
            ("Payload/A.app/PlugIns/W.appex/Info.plist", "a.widget"),
            ("Payload/A.app/Info.plist", "a"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&plist(id)).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn reads_new_changed_and_half_copied_files() {
        let dir = std::env::temp_dir().join(format!("ipa-installer-inbox-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("A.ipa");
        let mut inbox = Inbox::default();
        assert!(inbox.look(&dir).is_empty());

        write_ipa(&path, "10");
        let whole = std::fs::read(&path).unwrap();
        // Windows gives a copy its full size at the start and fills it in afterwards.
        let mut half = whole.clone();
        half[whole.len() / 2..].fill(0);
        std::fs::write(&path, half).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        assert!(inbox.look(&dir).is_empty());

        std::fs::write(&path, whole).unwrap();
        let found = inbox.look(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!((&*found[0].source_id, &*found[0].build), ("a", "10"));

        write_ipa(&path, "1000");
        assert_eq!(inbox.look(&dir)[0].build, "1000");
        std::fs::remove_file(&path).unwrap();
        assert!(inbox.look(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
