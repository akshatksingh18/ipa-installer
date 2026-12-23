//! Decisions made before anything is signed or installed. No I/O here, so it is all testable.

use plist::Dictionary;

/// Apps a free Apple account may keep on one phone.
pub const FREE_APP_LIMIT: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub version: String,
    pub build: String,
    /// The name of its main program, which its crash reports carry.
    pub program: String,
    /// Signed with a development certificate, so it counts towards the free limit.
    pub sideloaded: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The same signed app is there: iOS updates it and keeps its data.
    Update(InstalledApp),
    /// Not on the phone yet.
    New,
    /// Copies signed under another ID exist. iOS would install a second, empty app.
    SecondCopy(Vec<InstalledApp>),
}

/// The ID the app gets on the phone. Impactor uses the same rule, which is what lets this app
/// update one that Impactor installed.
pub fn signed_id(source_id: &str, team_id: &str) -> String {
    format!("{source_id}.{team_id}")
}

pub fn outcome(source_id: &str, signed_id: &str, installed: &[InstalledApp]) -> Outcome {
    if let Some(app) = installed.iter().find(|a| a.id == signed_id) {
        return Outcome::Update(app.clone());
    }
    let copies: Vec<_> = installed
        .iter()
        .filter(|a| is_copy(source_id, &a.id))
        .cloned()
        .collect();
    if copies.is_empty() {
        Outcome::New
    } else {
        Outcome::SecondCopy(copies)
    }
}

/// True for the source ID itself, or the source ID plus one all-capitals suffix, which is how
/// signing tools mark their copies. Lower-case suffixes are different apps.
fn is_copy(source_id: &str, id: &str) -> bool {
    if id == source_id {
        return true;
    }
    id.strip_prefix(source_id)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
}

pub fn free_slots_full(installed: &[InstalledApp]) -> bool {
    installed.iter().filter(|a| a.sideloaded).count() >= FREE_APP_LIMIT
}

/// Why an update must not go ahead without someone watching, or `None` when it may.
pub fn unattended_stop(outcome: &Outcome, new_build: &str) -> Option<&'static str> {
    let Outcome::Update(now) = outcome else {
        return Some("it would not update an app this tool can already update");
    };
    match (build_parts(&now.build), build_parts(new_build)) {
        (Some(old), Some(new)) if new >= old => None,
        (Some(_), Some(_)) => {
            Some("the iPhone has a newer build, and going back can break its data")
        }
        _ => Some("the builds cannot be compared"),
    }
}

/// Whether `new` is a later build than `old`. Builds that are not numbers cannot be compared.
pub fn is_newer(old: &str, new: &str) -> bool {
    matches!((build_parts(old), build_parts(new)), (Some(old), Some(new)) if new > old)
}

fn build_parts(build: &str) -> Option<Vec<u64>> {
    build.split('.').map(|part| part.parse().ok()).collect()
}

/// Capabilities worth stopping for: the app was built to use them and would quietly lose them.
const WATCHED: &[(&str, &str)] = &[
    ("com.apple.developer.healthkit", "Apple Health"),
    (
        "com.apple.developer.healthkit.background-delivery",
        "Apple Health in the background",
    ),
    (
        "com.apple.security.application-groups",
        "Shared data between the app and its widgets",
    ),
];

#[derive(Debug, PartialEq)]
pub struct Capability {
    pub name: &'static str,
    pub granted: bool,
}

pub fn capabilities(wanted: Option<&Dictionary>, granted: &Dictionary) -> Vec<Capability> {
    WATCHED
        .iter()
        .filter(|(key, _)| wanted.is_some_and(|w| is_on(w, key)))
        .map(|(key, name)| Capability {
            name,
            granted: is_on(granted, key),
        })
        .collect()
}

fn is_on(entitlements: &Dictionary, key: &str) -> bool {
    match entitlements.get(key) {
        Some(plist::Value::Boolean(on)) => *on,
        Some(plist::Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "com.example.fitness";

    fn app(id: &str, sideloaded: bool) -> InstalledApp {
        InstalledApp {
            id: id.into(),
            name: "App".into(),
            version: "1.0".into(),
            build: "1".into(),
            program: "App".into(),
            sideloaded,
        }
    }

    #[test]
    fn same_signed_id_is_an_update() {
        let id = signed_id(SOURCE, "TEAM123456");
        let apps = [app(&id, true)];
        assert_eq!(
            outcome(SOURCE, &id, &apps),
            Outcome::Update(apps[0].clone())
        );
    }

    #[test]
    fn copies_from_other_signers_are_reported() {
        let id = signed_id(SOURCE, "TEAM123456");
        let apps = [
            app(SOURCE, true),
            app("com.example.fitness.OTHERTEAM1", true),
        ];
        assert_eq!(
            outcome(SOURCE, &id, &apps),
            Outcome::SecondCopy(apps.to_vec())
        );
    }

    #[test]
    fn related_but_different_apps_do_not_count_as_copies() {
        let id = signed_id(SOURCE, "TEAM123456");
        let apps = [
            app("com.example.fitness.widgetcheck", true),
            app("com.example.fitnessPRO", true),
        ];
        assert_eq!(outcome(SOURCE, &id, &apps), Outcome::New);
    }

    #[test]
    fn only_sideloaded_apps_use_free_slots() {
        let mut apps = vec![app("a", true), app("b", true), app("store", false)];
        assert!(!free_slots_full(&apps));
        apps.push(app("c", true));
        assert!(free_slots_full(&apps));
    }

    #[test]
    fn unattended_only_updates_forwards() {
        let mut now = app("a", true);
        now.build = "9".into();
        let update = Outcome::Update(now);
        assert_eq!(unattended_stop(&update, "10"), None);
        assert_eq!(unattended_stop(&update, "9"), None);
        assert!(unattended_stop(&update, "8").is_some());
        assert!(unattended_stop(&update, "beta").is_some());
        assert!(unattended_stop(&Outcome::New, "10").is_some());
        assert!(unattended_stop(&Outcome::SecondCopy(vec![]), "10").is_some());
    }

    #[test]
    fn missing_health_access_is_reported() {
        let mut wanted = Dictionary::new();
        wanted.insert("com.apple.developer.healthkit".into(), true.into());
        wanted.insert("com.apple.developer.siri".into(), true.into());
        let found = capabilities(Some(&wanted), &Dictionary::new());
        assert_eq!(
            found,
            [Capability {
                name: "Apple Health",
                granted: false
            }]
        );
        assert!(capabilities(Some(&wanted), &wanted)[0].granted);
        assert!(capabilities(None, &wanted).is_empty());
    }

    #[test]
    fn an_empty_app_group_list_is_not_granted() {
        let key = "com.apple.security.application-groups";
        let mut wanted = Dictionary::new();
        wanted.insert(
            key.into(),
            plist::Value::Array(vec!["group.example".into()]),
        );
        let mut granted = Dictionary::new();
        granted.insert(key.into(), plist::Value::Array(vec![]));
        assert!(!capabilities(Some(&wanted), &granted)[0].granted);
    }
}
