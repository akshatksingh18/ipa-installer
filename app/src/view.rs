//! What the window and the background worker say to each other.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::host::{Place, Review, Step};
use crate::renew::{Alerts, App, Hours, Past, Settings, Trouble, When};

/// Everything the window draws. Sent whole after each change.
#[derive(Serialize, Debug, Clone, Default)]
pub struct State {
    pub apps: Vec<App>,
    pub settings: Settings,
    pub lead_days: i64,
    /// The iPhones that have apps here, the main one first.
    pub iphones: Vec<Handset>,
    /// How the best connected of them is: "cable", "wifi" or "none".
    pub phone: &'static str,
    /// When one of them last answered, in seconds since 1970.
    pub seen: Option<i64>,
    pub account: Option<String>,
    pub busy: Option<Busy>,
    pub ask: Option<Ask>,
    /// The first of the iPhones' problems.
    pub problem: Option<Problem>,
    pub message: Option<Message>,
    /// The IPA files in Downloads\IPAs, the ones that need something first.
    pub files: Vec<File>,
    /// How the last look at GitHub went, by source ID.
    pub github: BTreeMap<String, Checked>,
    /// Newest last.
    pub history: Vec<Past>,
    /// The version each app can go back to, by the app's key.
    pub previous: BTreeMap<String, String>,
    /// When each app's data was last copied to this PC, by the app's key.
    pub copies: BTreeMap<String, i64>,
    /// The result of the last check of everything.
    pub check: Option<Vec<Line>>,
}

/// One iPhone and how it is doing.
#[derive(Serialize, Debug, Clone)]
pub struct Handset {
    pub mark: String,
    pub name: String,
    /// "cable", "wifi" or "none".
    pub how: &'static str,
    /// Being tested with iphone-control, so it is left alone.
    pub tested: bool,
    pub seen: Option<i64>,
    pub problem: Option<Problem>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Line {
    pub ok: bool,
    pub title: String,
    pub text: String,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Checked {
    pub at: i64,
    pub problem: Option<String>,
}

/// One IPA file and what happens to it.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct File {
    pub file: String,
    /// The mark of the iPhone this is about, when its app is kept there.
    pub iphone: Option<String>,
    pub app: Option<String>,
    pub version: String,
    pub status: FileStatus,
    /// Why it was not installed.
    pub note: Option<String>,
}

/// In the order the page lists them.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Failed,
    /// A newer version of an app that is only announced.
    Ask,
    /// A newer version that installs by itself.
    Waiting,
    /// The same, once it is night.
    Night,
    /// Of an app that is not kept renewed.
    New,
    Installed,
    /// A person went back from this build.
    Held,
    /// Newer than the iPhone's, but another file goes first.
    Spare,
    Older,
    /// Its build cannot be compared with the iPhone's.
    Unclear,
    Unreadable,
}

#[derive(Serialize, Debug, Clone)]
pub struct Busy {
    pub title: String,
    pub step: Option<Step>,
    pub percent: i32,
    pub next: Option<String>,
}

/// Why renewal is not getting through. Cleared by the next success.
#[derive(Serialize, Debug, Clone)]
pub struct Problem {
    pub kind: Trouble,
    pub text: String,
}

/// The result of something the person started.
#[derive(Serialize, Debug, Clone)]
pub struct Message {
    pub ok: bool,
    pub text: String,
}

#[derive(Serialize, Debug, Clone)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Ask {
    Review {
        review: Review,
    },
    Confirm {
        question: String,
    },
    /// Before updating an app that is only announced.
    Backup {
        name: String,
        /// When the person last said yes.
        last: Option<i64>,
        /// Whether its data was copied to this PC just now, and how that went.
        copied: bool,
        text: String,
    },
    /// Which copy of an app's data to put back.
    Restore {
        name: String,
        copies: Vec<Saved>,
    },
    /// Where an app goes, or which iPhone is meant.
    Place {
        app: Option<String>,
        places: Vec<Place>,
    },
    Choose {
        question: String,
        items: Vec<String>,
    },
    Code {
        sms: bool,
        phones: Vec<Phone>,
    },
}

#[derive(Serialize, Debug, Clone)]
pub struct Saved {
    pub at: i64,
    pub version: String,
    pub text: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct Phone {
    pub id: u32,
    pub digits: String,
}

pub enum Command {
    RenewAll,
    Retry,
    /// Look at the iPhone and the folder now.
    Look,
    /// Install a file, on the iPhone with this mark when one is given.
    Install(PathBuf, Option<String>),
    SignIn {
        email: String,
        password: String,
    },
    SignOut,
    Set(Change),
    /// Stop renewing an app, by its key. It stays on the iPhone.
    Forget(String),
    /// Copy an app's data to this PC, by the app's key.
    Copy(String),
    /// Put a copy of an app's data back on the iPhone.
    Restore(String),
    /// Go back to the version before.
    Back(String),
    Check,
    Dismiss,
    Quit,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "key", content = "value", rename_all = "lowercase")]
pub enum Change {
    When(When),
    Hours(Hours),
    Alerts(Alerts),
    Tray(bool),
    /// Whether newer versions of an app install by themselves, by the app's key.
    Updates {
        id: String,
        on: bool,
    },
    /// The GitHub repository that builds an app, by source ID. Empty for none.
    Builds {
        id: String,
        repo: String,
    },
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum Answer {
    Yes,
    No,
    Pick(usize),
    Code(String),
    Sms(u32),
    Cancel,
}

pub enum Event {
    State(Box<State>),
    Alert(Alert),
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub title: String,
    pub text: String,
    /// Label of the button, when there is something to do.
    pub button: Option<&'static str>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_and_the_app_agree_on_words() {
        let change = |text| serde_json::from_str::<Change>(text).unwrap();
        assert_eq!(
            change(r#"{"key":"when","value":"daily"}"#),
            Change::When(When::Daily)
        );
        assert_eq!(
            change(r#"{"key":"tray","value":false}"#),
            Change::Tray(false)
        );
        assert_eq!(
            change(r#"{"key":"updates","value":{"id":"a","on":false}}"#),
            Change::Updates {
                id: "a".into(),
                on: false
            }
        );
        assert_eq!(
            change(r#"{"key":"hours","value":"night"}"#),
            Change::Hours(Hours::Night)
        );
        assert_eq!(
            change(r#"{"key":"builds","value":{"id":"a","repo":"me/app"}}"#),
            Change::Builds {
                id: "a".into(),
                repo: "me/app".into()
            }
        );
        let answer = |text| serde_json::from_str::<Answer>(text).unwrap();
        assert_eq!(answer(r#"{"kind":"yes"}"#), Answer::Yes);
        assert_eq!(
            answer(r#"{"kind":"code","value":"123456"}"#),
            Answer::Code("123456".into())
        );
        assert_eq!(answer(r#"{"kind":"sms","value":2}"#), Answer::Sms(2));
    }
}
