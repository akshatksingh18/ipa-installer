//! Which iPhone is which. The first one is the main iPhone; its apps and files carry no mark, so
//! everything saved before a second iPhone was possible belongs to it. No I/O here.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::github;
use crate::host::Place;
use crate::inbox::Ipa;
use crate::plan::InstalledApp;
use crate::renew::{App, Memory};

/// The mark of the main iPhone.
pub const MAIN: &str = "";

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Iphone {
    pub mark: String,
    pub udid: String,
    pub name: String,
}

/// Names one app on one iPhone, in the memory and as a file name.
pub fn key(mark: &str, source_id: &str) -> String {
    if mark == MAIN {
        source_id.into()
    } else {
        format!("{mark}~{source_id}")
    }
}

/// Stands for an iPhone without showing its ID. The same for every way of writing the ID.
pub fn fingerprint(udid: &str) -> String {
    let mut print = github::sha256(format!("iphone {}", plain(udid)).as_bytes());
    print.truncate(12);
    print
}

/// Apple's software leaves out the dash in some places.
fn plain(udid: &str) -> String {
    udid.replace('-', "").to_ascii_uppercase()
}

pub fn same(a: &str, b: &str) -> bool {
    plain(a) == plain(b)
}

impl Memory {
    pub fn iphone(&self, mark: &str) -> Option<&Iphone> {
        self.iphones.iter().find(|p| p.mark == mark)
    }

    /// The mark of an iPhone that was met before.
    pub fn mark_of(&self, udid: &str) -> Option<&str> {
        let met = self.iphones.iter().find(|p| same(&p.udid, udid));
        met.map(|p| p.mark.as_str())
    }

    /// Whether this may be the iPhone with that mark. Until the main one is known, any iPhone that
    /// is not known as another one may be it.
    pub fn may_be(&self, udid: &str, mark: &str) -> bool {
        match self.mark_of(udid) {
            Some(known) => known == mark,
            None => mark == MAIN && self.iphone(MAIN).is_none(),
        }
    }

    /// Remembers an iPhone and its present name, and gives its mark.
    pub fn meet(&mut self, udid: &str, name: &str, main: bool) -> String {
        if let Some(met) = self.iphones.iter_mut().find(|p| same(&p.udid, udid)) {
            if !name.is_empty() {
                met.name = name.into();
            }
            return met.mark.clone();
        }
        let mark = if main && self.iphone(MAIN).is_none() {
            MAIN.into()
        } else {
            fingerprint(udid)
        };
        self.iphones.push(Iphone {
            mark: mark.clone(),
            udid: udid.into(),
            name: name.into(),
        });
        self.iphones.sort_by(|a, b| a.mark.cmp(&b.mark));
        mark
    }

    /// Whether nothing was ever kept, so that any iPhone can become the main one.
    pub fn is_new(&self) -> bool {
        self.apps.is_empty()
            && self.copies.is_empty()
            && self.previous.is_empty()
            && self.backups.is_empty()
    }

    /// Whether an iPhone carries what was installed on the main one. Each signing has its own
    /// expiry to the second, so one app that matches is proof.
    pub fn is_main(&self, installed: &[InstalledApp], expiries: &HashMap<String, i64>) -> bool {
        self.on(MAIN).any(|app| {
            installed.iter().any(|i| i.id == app.id) && expiries.get(&app.id) == Some(&app.expires)
        })
    }

    pub fn on<'a>(&'a self, mark: &'a str) -> impl Iterator<Item = &'a App> {
        self.apps.iter().filter(move |app| app.iphone == mark)
    }

    /// The iPhones that have apps to look after, the main one first.
    pub fn marks(&self) -> Vec<String> {
        let mut marks: Vec<String> = self.apps.iter().map(|app| app.iphone.clone()).collect();
        marks.sort();
        marks.dedup();
        if marks.is_empty() {
            marks.push(MAIN.into());
        }
        marks
    }

    /// How an iPhone is connected, from what is there now by ID.
    pub fn how(&self, there: &[(String, &'static str)], mark: &str) -> &'static str {
        let found = there.iter().find(|(udid, _)| self.may_be(udid, mark));
        found.map_or("none", |(_, how)| how)
    }

    /// The iPhones to choose from, by ID: those that are there, then the known ones that are away. An
    /// iPhone that is away must be shown, or the app would go on the other one without a word.
    /// `there` holds ID, name and whether it is on a cable. Without an app only those there count.
    pub fn places(
        &self,
        ipa: Option<&Ipa>,
        there: &[(String, String, bool)],
    ) -> Vec<(String, Place)> {
        let place = |mark: Option<&str>, name: String, how: &str| {
            let app = ipa.and_then(|ipa| self.on(mark?).find(|app| app.source_id == ipa.source_id));
            let (what, button) = match (ipa, app) {
                (None, _) => (String::new(), "Use this one"),
                (_, Some(app)) => (
                    format!(" Has {} (build {}).", app.version, app.build),
                    "Update here",
                ),
                (_, None) => (" Not installed from here yet.".into(), "Install here"),
            };
            let text = format!("{how}.{what}");
            Place { name, text, button }
        };
        let mut places: Vec<(String, Place)> = there
            .iter()
            .map(|(udid, name, cable)| {
                let mark = self.mark_of(udid);
                let name = mark.map_or(name.clone(), |mark| self.iphone_name(mark));
                let how = if *cable { "On cable" } else { "On Wi-Fi" };
                (udid.clone(), place(mark, name, how))
            })
            .collect();
        if ipa.is_some() {
            for known in &self.iphones {
                if there.iter().all(|(udid, ..)| !same(udid, &known.udid)) {
                    let name = self.iphone_name(&known.mark);
                    let how = "Not found now. Unlock it if you pick it";
                    places.push((known.udid.clone(), place(Some(&known.mark), name, how)));
                }
            }
        }
        places
    }

    /// What to call an iPhone. Two with the same name are told apart.
    pub fn iphone_name(&self, mark: &str) -> String {
        let name = |p: &Iphone| match p.name.as_str() {
            "" => "iPhone".to_string(),
            name => name.to_string(),
        };
        let Some(own) = self.iphone(mark).map(name) else {
            return if mark == MAIN {
                "iPhone"
            } else {
                "Other iPhone"
            }
            .into();
        };
        let twice = self.iphones.iter().filter(|p| name(p) == own).count() > 1;
        match (twice, mark) {
            (false, _) => own,
            (true, MAIN) => format!("{own} (main)"),
            (true, _) => format!("{own} ({})", &mark[..4.min(mark.len())]),
        }
    }

    /// "your iPhone" while there is only one.
    pub fn place(&self, mark: &str) -> String {
        if self.marks().len() > 1 {
            self.iphone_name(mark)
        } else {
            "your iPhone".into()
        }
    }

    /// An app's name, with its iPhone when there are several.
    pub fn title(&self, app: &App) -> String {
        if self.marks().len() > 1 {
            format!("{} on {}", app.name, self.iphone_name(&app.iphone))
        } else {
            app.name.clone()
        }
    }

    /// The same with a version, which goes before the iPhone.
    pub fn title_at(&self, app: &App, version: &str) -> String {
        let app = App {
            name: format!("{} {version}", app.name),
            ..app.clone()
        };
        self.title(&app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "00001111-000A";
    const SPARE: &str = "00002222-000B";

    fn app(mark: &str, build: &str, expires: i64) -> App {
        App {
            iphone: mark.into(),
            source_id: "a".into(),
            id: "a.TEAM123456".into(),
            name: "App".into(),
            version: "1.0".into(),
            build: build.into(),
            expires,
        }
    }

    #[test]
    fn an_iphone_that_is_away_is_still_offered() {
        let ipa = Ipa {
            path: "a.ipa".into(),
            source_id: "a".into(),
            name: None,
            version: "2.0".into(),
            build: "9".into(),
        };
        let mut memory = Memory::default();
        memory.meet(FIRST, "My iPhone", true);
        memory.apps.push(app(MAIN, "8", 0));
        let main = (FIRST.to_string(), "My iPhone".to_string(), false);
        let spare = (SPARE.to_string(), "Spare".to_string(), true);

        // Alone there and alone known: nothing to ask.
        assert_eq!(memory.places(Some(&ipa), &[main]).len(), 1);

        // Only a new spare is there.
        let places = memory.places(Some(&ipa), std::slice::from_ref(&spare));
        assert_eq!(places.len(), 2);
        assert_eq!((&*places[0].0, places[0].1.button), (SPARE, "Install here"));
        assert_eq!((&*places[1].0, places[1].1.button), (FIRST, "Update here"));
        assert!(places[1].1.text.starts_with("Not found now"));

        assert_eq!(memory.places(None, &[spare]).len(), 1);
    }

    fn installed(id: &str) -> InstalledApp {
        InstalledApp {
            id: id.into(),
            name: "App".into(),
            version: "1.0".into(),
            build: "1".into(),
            program: "App".into(),
            sideloaded: true,
        }
    }

    /// The memory of a version that knew one iPhone.
    fn old() -> Memory {
        serde_json::from_str(
            r#"{"apps":[{"source_id":"a","id":"a.TEAM123456","name":"App","version":"1.0","build":"1","expires":700}],
                "copies":{"a":5},"previous":{"a":"0.9 (build 0)"},"held":{"a":"3"},"backups":{"a":4}}"#,
        )
        .unwrap()
    }

    fn both() -> (Memory, String) {
        let mut memory = old();
        assert_eq!(memory.meet(FIRST, "Mine", true), MAIN);
        let spare = memory.meet(SPARE, "Spare", false);
        memory.keep(app(&spare, "2", 900));
        (memory, spare)
    }

    #[test]
    fn what_was_saved_before_stays_with_the_main_iphone() {
        let (memory, spare) = both();
        let main: Vec<_> = memory.on(MAIN).collect();
        assert_eq!(main.len(), 1);
        assert_eq!((main[0].key().as_str(), main[0].expires), ("a", 700));
        assert_eq!(memory.copies.get(&main[0].key()), Some(&5));
        let other = memory.on(&spare).next().unwrap().key();
        assert_ne!(other, "a");
        assert!(!memory.copies.contains_key(&other));
        assert!(!memory.previous.contains_key(&other));
        assert!(!memory.held.contains_key(&other));
    }

    #[test]
    fn the_same_app_is_kept_once_per_iphone() {
        let (mut memory, spare) = both();
        memory.keep(app(&spare, "3", 950));
        assert_eq!(memory.apps.len(), 2);
        assert_eq!(memory.on(MAIN).next().unwrap().build, "1");
        assert_eq!(memory.on(&spare).next().unwrap().build, "3");
    }

    #[test]
    fn only_a_matching_expiry_proves_the_main_iphone() {
        let memory = old();
        let there = [installed("a.TEAM123456")];
        let expires = |at| HashMap::from([("a.TEAM123456".to_string(), at)]);
        assert!(memory.is_main(&there, &expires(700)));
        assert!(!memory.is_main(&there, &expires(701)));
        assert!(!memory.is_main(&there, &HashMap::new()));
        // A permission file can outlive its app.
        assert!(!memory.is_main(&[], &expires(700)));
        assert!(!memory.is_new() && Memory::default().is_new());
    }

    #[test]
    fn with_only_the_spare_there_the_main_iphone_is_away() {
        let (memory, spare) = both();
        let there = [(SPARE.to_string(), "cable")];
        assert_eq!(memory.how(&there, MAIN), "none");
        assert_eq!(memory.how(&there, &spare), "cable");
        assert!(!memory.may_be(SPARE, MAIN) && !memory.may_be(FIRST, &spare));
    }

    #[test]
    fn with_only_the_main_iphone_there_the_spare_is_away() {
        let (memory, spare) = both();
        // Listed without the dash.
        let there = [("00001111000a".to_string(), "wifi")];
        assert_eq!(memory.how(&there, MAIN), "wifi");
        assert_eq!(memory.how(&there, &spare), "none");
    }

    #[test]
    fn a_stranger_never_counts_once_the_main_iphone_is_known() {
        let (memory, spare) = both();
        assert!(!memory.may_be("00003333-000C", MAIN));
        assert!(!memory.may_be("00003333-000C", &spare));
        // Before that it may be the main one, which the install flow then has to prove.
        assert!(old().may_be("00003333-000C", MAIN));
        assert!(!old().may_be("00003333-000C", &spare));
    }

    #[test]
    fn the_first_other_iphone_does_not_become_the_main_one() {
        let mut memory = old();
        let spare = memory.meet(SPARE, "Spare", false);
        assert_ne!(spare, MAIN);
        assert!(!memory.may_be(SPARE, MAIN));
        assert_eq!(memory.meet(FIRST, "Mine", true), MAIN);
        // Met again, each keeps its place whatever is claimed.
        assert_eq!(memory.meet(SPARE, "New name", true), spare);
        assert_eq!(memory.iphones.len(), 2);
        assert_eq!(memory.iphone_name(&spare), "New name");
    }

    #[test]
    fn iphones_are_named_only_when_there_are_several() {
        let memory = old();
        assert_eq!(memory.title(&memory.apps[0]), "App");
        assert_eq!(memory.place(MAIN), "your iPhone");
        let (mut memory, spare) = both();
        assert_eq!(memory.title(&app(&spare, "2", 0)), "App on Spare");
        let title = memory.title_at(&app(&spare, "2", 0), "2.0");
        assert_eq!(title, "App 2.0 on Spare");
        memory.meet(SPARE, "Mine", false);
        assert_eq!(memory.iphone_name(MAIN), "Mine (main)");
        assert_ne!(memory.iphone_name(&spare), memory.iphone_name(MAIN));
    }
}
