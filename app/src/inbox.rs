//! Finds newer versions of the apps kept renewed in Downloads\IPAs, where finished builds are put.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use zip::ZipArchive;

use crate::install::is_ipa;
use crate::plan::is_newer;
use crate::renew::App;
use crate::view::{File, FileStatus};

/// Far more than any app's main settings file needs.
const PLIST_LIMIT: u64 = 4 * 1024 * 1024;

/// An IPA and what it says about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Ipa {
    pub path: PathBuf,
    pub source_id: String,
    pub name: Option<String>,
    pub version: String,
    pub build: String,
}

/// Where the folder belongs.
pub fn place() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Downloads").join("IPAs"))
}

/// The folder, when it exists.
pub fn folder() -> Option<PathBuf> {
    place().filter(|dir| dir.is_dir())
}

/// What the folder holds, in the order of the file names.
#[derive(Debug, Default)]
pub struct Found {
    pub ipas: Vec<Ipa>,
    /// Damaged, or still being copied.
    pub unreadable: Vec<PathBuf>,
}

/// Remembers the files it has read, because it looks every few seconds.
#[derive(Default)]
pub struct Inbox {
    read: HashMap<PathBuf, (Option<SystemTime>, u64, Ipa)>,
}

impl Inbox {
    pub fn look(&mut self, dir: &Path) -> Found {
        let mut found = Found::default();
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
            match ipa {
                Some(ipa) => {
                    found.ipas.push(ipa.clone());
                    self.read.insert(path, (changed, size, ipa));
                }
                None => found.unreadable.push(path),
            }
        }
        found.ipas.sort_by(|a, b| a.path.cmp(&b.path));
        found.unreadable.sort();
        found
    }
}

pub fn read(path: &Path) -> Option<Ipa> {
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
        name: text("CFBundleDisplayName").or_else(|| text("CFBundleName")),
        version: text("CFBundleShortVersionString").unwrap_or_default(),
        build: text("CFBundleVersion")?,
    })
}

/// `Payload/<name>.app/Info.plist`, not the one of a widget or framework inside the app.
fn is_main_plist(name: &str) -> bool {
    name.starts_with("Payload/") && name.ends_with("/Info.plist") && name.matches('/').count() == 2
}

/// Builds a person went back from, by the app's key.
pub type Held = BTreeMap<String, String>;

/// The newest version of each app that is ahead of the one on the iPhone and of a held one.
pub fn updates(apps: &[App], ipas: &[Ipa], held: &Held) -> Vec<(App, Ipa)> {
    apps.iter()
        .filter_map(|app| {
            let newest = ipas
                .iter()
                .filter(|ipa| ipa.source_id == app.source_id && is_newer(&app.build, &ipa.build))
                .filter(|ipa| !is_held(app, ipa, held))
                .reduce(|a, b| if is_newer(&a.build, &b.build) { b } else { a })?;
            Some((app.clone(), newest.clone()))
        })
        .collect()
}

fn is_held(app: &App, ipa: &Ipa, held: &Held) -> bool {
    held.get(&app.key())
        .is_some_and(|build| !is_newer(build, &ipa.build))
}

/// Every file with its app and what happens to it, once for each iPhone that has the app. `failure` says why an update did not install,
/// and `waits` whether an app is left alone until the night.
pub fn list(
    apps: &[App],
    ask_first: &[String],
    held: &Held,
    found: &Found,
    failure: impl Fn(&App, &Ipa) -> Option<String>,
    waits: impl Fn(&App) -> bool,
) -> Vec<File> {
    let next = updates(apps, &found.ipas, held);
    let mut files: Vec<File> = found
        .ipas
        .iter()
        .flat_map(|ipa| {
            let mut on: Vec<Option<&App>> = apps
                .iter()
                .filter(|app| app.source_id == ipa.source_id)
                .map(Some)
                .collect();
            if on.is_empty() {
                on.push(None);
            }
            on.into_iter().map(move |app| (ipa, app))
        })
        .map(|(ipa, app)| {
            let mut note = None;
            let status = match app {
                None => FileStatus::New,
                Some(app) if app.build == ipa.build => FileStatus::Installed,
                Some(app)
                    if next
                        .iter()
                        .any(|(a, first)| a.iphone == app.iphone && first.path == ipa.path) =>
                {
                    if ask_first.contains(&app.key()) {
                        FileStatus::Ask
                    } else {
                        note = failure(app, ipa);
                        match note {
                            Some(_) => FileStatus::Failed,
                            None if waits(app) => FileStatus::Night,
                            None => FileStatus::Waiting,
                        }
                    }
                }
                Some(app) if is_newer(&app.build, &ipa.build) => {
                    if is_held(app, ipa, held) {
                        FileStatus::Held
                    } else {
                        FileStatus::Spare
                    }
                }
                Some(app) if is_newer(&ipa.build, &app.build) => FileStatus::Older,
                Some(_) => FileStatus::Unclear,
            };
            File {
                file: file_name(&ipa.path),
                iphone: app.map(|app| app.iphone.clone()),
                app: app.map(|app| app.name.clone()).or(ipa.name.clone()),
                version: ipa.version.clone(),
                status,
                note,
            }
        })
        .chain(found.unreadable.iter().map(|path| File {
            file: file_name(path),
            iphone: None,
            app: None,
            version: String::new(),
            status: FileStatus::Unreadable,
            note: None,
        }))
        .collect();
    files.sort_by_key(|file| file.status);
    files
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Makes a small IPA of the app `a` for tests.
#[cfg(test)]
pub fn write_ipa(path: &Path, build: &str) {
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
        std::io::Write::write_all(&mut zip, &plist(id)).unwrap();
    }
    zip.finish().unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ipa(source_id: &str, build: &str) -> Ipa {
        Ipa {
            path: format!("{source_id}-{build}.ipa").into(),
            source_id: source_id.into(),
            name: Some("From the file".into()),
            version: "1.0".into(),
            build: build.into(),
        }
    }

    fn app(source_id: &str, build: &str) -> App {
        App {
            iphone: String::new(),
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
        let found = updates(&[app("a", "9"), app("b", "5")], &files, &Held::new());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.build, "11");
    }

    #[test]
    fn a_build_someone_went_back_from_waits_for_a_later_one() {
        let held = Held::from([("a".into(), "10".into())]);
        let mut ipas = vec![ipa("a", "9"), ipa("a", "10")];
        let apps = [app("a", "9")];
        assert!(updates(&apps, &ipas, &held).is_empty());
        let found = Found {
            ipas: ipas.clone(),
            unreadable: Vec::new(),
        };
        let files = list(&apps, &[], &held, &found, |_, _| None, |_| false);
        assert_eq!(files[1].status, FileStatus::Held);
        ipas.push(ipa("a", "11"));
        assert_eq!(updates(&apps, &ipas, &held)[0].1.build, "11");
    }

    #[test]
    fn each_iphone_gets_its_own_answer_for_a_file() {
        let spare = App {
            iphone: "spare".into(),
            ..app("a", "11")
        };
        let apps = [app("a", "9"), spare.clone()];
        let ipas = vec![ipa("a", "10"), ipa("a", "11")];
        let next = updates(&apps, &ipas, &Held::new());
        assert_eq!(next.len(), 1);
        assert_eq!((next[0].0.iphone.as_str(), &*next[0].1.build), ("", "11"));

        // Going back on the spare holds nothing up on the main iPhone.
        let apps = [
            app("a", "9"),
            App {
                build: "9".into(),
                ..spare
            },
        ];
        let held = Held::from([(apps[1].key(), "11".into())]);
        let next = updates(&apps, &ipas, &held);
        assert_eq!(next.len(), 1);
        assert!(next[0].0.iphone.is_empty());

        let found = Found {
            ipas,
            unreadable: Vec::new(),
        };
        let ask_first = [apps[0].key()];
        let files = list(&apps, &ask_first, &held, &found, |_, _| None, |_| false);
        let of = |mark: &str, file: &str| {
            let one = files
                .iter()
                .find(|f| f.iphone.as_deref() == Some(mark) && f.file == file);
            one.unwrap().status
        };
        assert_eq!(files.len(), 4);
        assert_eq!(of("", "a-11.ipa"), FileStatus::Ask);
        assert_eq!(of("spare", "a-11.ipa"), FileStatus::Held);
        assert_eq!(of("spare", "a-10.ipa"), FileStatus::Held);
    }

    #[test]
    fn other_apps_and_unclear_builds_are_left_alone() {
        let files = [ipa("new", "2"), ipa("a", "beta"), ipa("a", "8")];
        assert!(updates(&[app("a", "9")], &files, &Held::new()).is_empty());
    }

    #[test]
    fn every_file_says_its_app_and_what_happens_to_it() {
        let found = Found {
            ipas: vec![
                ipa("a", "8"),
                ipa("a", "9"),
                ipa("a", "10"),
                ipa("a", "11"),
                ipa("a", "beta"),
                ipa("asks", "2"),
                ipa("fails", "2"),
                ipa("other", "1"),
                ipa("sleeps", "2"),
            ],
            unreadable: vec!["C.ipa".into()],
        };
        let apps = [
            app("a", "9"),
            app("asks", "1"),
            app("fails", "1"),
            app("sleeps", "1"),
        ];
        let failure =
            |_: &App, ipa: &Ipa| (ipa.source_id == "fails").then(|| "Apple said no".into());
        let files = list(
            &apps,
            &["asks".into()],
            &Held::new(),
            &found,
            failure,
            |app| app.source_id == "sleeps",
        );
        let seen: Vec<_> = files.iter().map(|f| (f.status, f.file.as_str())).collect();
        assert_eq!(
            seen,
            [
                (FileStatus::Failed, "fails-2.ipa"),
                (FileStatus::Ask, "asks-2.ipa"),
                (FileStatus::Waiting, "a-11.ipa"),
                (FileStatus::Night, "sleeps-2.ipa"),
                (FileStatus::New, "other-1.ipa"),
                (FileStatus::Installed, "a-9.ipa"),
                (FileStatus::Spare, "a-10.ipa"),
                (FileStatus::Older, "a-8.ipa"),
                (FileStatus::Unclear, "a-beta.ipa"),
                (FileStatus::Unreadable, "C.ipa"),
            ]
        );
        assert_eq!(files[0].note.as_deref(), Some("Apple said no"));
        assert_eq!(files[0].app.as_deref(), Some("App"));
        assert_eq!(files[4].app.as_deref(), Some("From the file"));
    }

    #[test]
    fn reads_new_changed_and_half_copied_files() {
        let dir = std::env::temp_dir().join(format!("ipa-installer-inbox-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("A.ipa");
        let mut inbox = Inbox::default();
        assert!(inbox.look(&dir).ipas.is_empty());

        write_ipa(&path, "10");
        let whole = std::fs::read(&path).unwrap();
        // Windows gives a copy its full size at the start and fills it in afterwards.
        let mut half = whole.clone();
        half[whole.len() / 2..].fill(0);
        std::fs::write(&path, half).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let found = inbox.look(&dir);
        assert!(found.ipas.is_empty());
        assert_eq!(found.unreadable, [path.as_path()]);

        std::fs::write(&path, whole).unwrap();
        let found = inbox.look(&dir).ipas;
        assert_eq!(found.len(), 1);
        assert_eq!((&*found[0].source_id, &*found[0].build), ("a", "10"));

        write_ipa(&path, "1000");
        assert_eq!(inbox.look(&dir).ipas[0].build, "1000");
        std::fs::remove_file(&path).unwrap();
        assert!(inbox.look(&dir).ipas.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
