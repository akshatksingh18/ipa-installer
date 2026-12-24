//! When to renew, when to try again and when to alert. No I/O here, so it is all testable.
//! Times are seconds since 1970.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::github::Last;
use crate::iphones::{self, Iphone};

pub const HOUR: i64 = 60 * 60;
pub const DAY: i64 = 24 * HOUR;
/// The hours that count as night. The page shows them too.
const NIGHT: Range<u32> = 1..6;
/// An app with this little left no longer waits for the night.
const URGENT: i64 = 2 * DAY;
/// How many entries the history keeps. The page says so too.
const HISTORY: usize = 60;

/// An app this tool keeps renewed.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct App {
    /// The mark of its iPhone. Empty for the main one.
    #[serde(default)]
    pub iphone: String,
    /// The ID inside the IPA, before signing. The same on every iPhone.
    pub source_id: String,
    /// The ID on the iPhone.
    pub id: String,
    pub name: String,
    pub version: String,
    pub build: String,
    pub expires: i64,
}

impl App {
    /// Names this app on this iPhone. Also names its saved files.
    pub fn key(&self) -> String {
        iphones::key(&self.iphone, &self.source_id)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum When {
    #[default]
    Three,
    Daily,
}

impl When {
    /// Days left at which an app is renewed.
    pub fn lead_days(self) -> i64 {
        match self {
            When::Three => 3,
            When::Daily => 6,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Alerts {
    #[default]
    Needed,
    Every,
}

/// When apps may be updated and renewed by themselves: both close the app on the iPhone.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Hours {
    #[default]
    Any,
    Night,
}

impl Hours {
    pub fn open(self, hour: u32) -> bool {
        self == Hours::Any || NIGHT.contains(&hour)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub when: When,
    pub hours: Hours,
    pub alerts: Alerts,
    pub tray: bool,
    /// Keys of apps whose newer versions are only announced, not installed.
    pub ask_first: Vec<String>,
    /// The GitHub repository (`owner/name`) that builds each app, by source ID.
    pub builds: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            when: When::default(),
            hours: Hours::default(),
            alerts: Alerts::default(),
            tray: true,
            ask_first: Vec::new(),
            builds: BTreeMap::new(),
        }
    }
}

/// Something this app did or could not do, for the History page.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Past {
    pub at: i64,
    pub ok: bool,
    pub text: String,
}

/// Everything the window remembers between runs, besides the sign-in.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Memory {
    pub apps: Vec<App>,
    /// The iPhones that were used, the main one first.
    pub iphones: Vec<Iphone>,
    pub settings: Settings,
    /// When a missing sign-in was last alerted, which concerns every iPhone.
    pub last_alert: Option<i64>,
    /// When another problem was last alerted, by the iPhone's mark.
    pub alerts: BTreeMap<String, i64>,
    /// When the person last said an app was backed up, by key.
    pub backups: BTreeMap<String, i64>,
    /// The last build taken from GitHub, by source ID.
    pub fetched: BTreeMap<String, Last>,
    /// Newest last.
    pub history: Vec<Past>,
    /// The version before the one on the iPhone, whose IPA is kept, by key.
    pub previous: BTreeMap<String, String>,
    /// The build a person went back from, by key. Only later ones install by themselves.
    pub held: BTreeMap<String, String>,
    /// The build that was last announced, by key.
    pub announced: BTreeMap<String, String>,
    /// When an app's data was last copied to this PC, by key.
    pub copies: BTreeMap<String, i64>,
}

impl Memory {
    /// Adds the app, or replaces what was known about it.
    pub fn keep(&mut self, app: App) {
        self.apps
            .retain(|a| (&a.iphone, &a.id) != (&app.iphone, &app.id));
        self.apps.push(app);
        self.apps
            .sort_by_key(|a| (a.name.to_lowercase(), a.iphone.clone()));
    }

    /// Adds to the history. A failure that repeats within a day counts once.
    pub fn note(&mut self, at: i64, ok: bool, text: String) {
        let again = |past: &Past| past.text == text && !past.ok && at - past.at < DAY;
        if !ok && self.history.iter().any(again) {
            return;
        }
        self.history.push(Past { at, ok, text });
        let extra = self.history.len().saturating_sub(HISTORY);
        self.history.drain(..extra);
    }

    /// Whether to show an alert now, which then counts as shown. A missing sign-in is alerted once
    /// for all iPhones, anything else for each.
    pub fn should_alert(
        &mut self,
        mark: &str,
        trouble: Trouble,
        soonest: Option<i64>,
        now: i64,
    ) -> bool {
        let last = match trouble {
            Trouble::SignIn => self.last_alert,
            _ => self.alerts.get(mark).copied(),
        };
        let alert = should_alert(trouble, soonest, last, now);
        if alert && trouble == Trouble::SignIn {
            self.last_alert = Some(now);
        } else if alert {
            self.alerts.insert(mark.into(), now);
        }
        alert
    }

    pub fn soonest(&self) -> Option<i64> {
        self.apps.iter().map(|a| a.expires).min()
    }

    /// Apps to renew now, the one that expires first at the front.
    pub fn due(&self, now: i64) -> Vec<App> {
        let lead = self.settings.when.lead_days() * DAY;
        let mut due: Vec<App> = self
            .apps
            .iter()
            .filter(|a| a.expires - now <= lead)
            .cloned()
            .collect();
        due.sort_by_key(|a| a.expires);
        due
    }

    /// The due apps that may be renewed at this hour.
    pub fn due_at(&self, now: i64, hour: u32) -> Vec<App> {
        let mut due = self.due(now);
        if !self.settings.hours.open(hour) {
            due.retain(|a| a.expires - now <= URGENT);
        }
        due
    }
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Trouble {
    /// The iPhone is not reachable. Trying again costs nothing.
    Phone,
    /// Only a person can sign in again.
    SignIn,
    /// No way to Apple right now, such as just after the PC wakes.
    Network,
    /// Apple or the iPhone said no.
    Other,
}

/// When to try again after a failure.
pub fn next_try(trouble: Trouble, failed_at: i64) -> i64 {
    match trouble {
        Trouble::Phone => failed_at + 10 * 60,
        Trouble::Network => failed_at + 30 * 60,
        // Each try signs in to Apple, so keep these rare.
        Trouble::Other => failed_at + 3 * HOUR,
        // Usually needs a person, but Apple may also have had a bad moment.
        Trouble::SignIn => failed_at + 12 * HOUR,
    }
}

/// Whether an iPhone that does not answer is probably just asleep, which is no problem yet.
pub fn asleep(seen: i64, now: i64) -> bool {
    (0..HOUR).contains(&(now - seen))
}

/// Whether to show a Windows alert. The first day of retries is silent: it usually fixes itself.
pub fn should_alert(
    trouble: Trouble,
    soonest: Option<i64>,
    last_alert: Option<i64>,
    now: i64,
) -> bool {
    let Some(soonest) = soonest else {
        return false;
    };
    let urgent = trouble == Trouble::SignIn || soonest - now <= 2 * DAY;
    urgent && last_alert.is_none_or(|last| now - last >= 20 * HOUR || now < last)
}

/// Rounded up while the app works, so an app in its last hours still says "1 day left".
pub fn days_left(expires: i64, now: i64) -> i64 {
    let left = expires - now;
    if left <= 0 { 0 } else { (left + DAY - 1) / DAY }
}

pub fn left_text(expires: i64, now: i64) -> String {
    match days_left(expires, now) {
        0 => "expired".into(),
        1 => "1 day left".into(),
        days => format!("{days} days left"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn app(name: &str, left: i64) -> App {
        App {
            iphone: String::new(),
            source_id: format!("com.example.{name}"),
            id: format!("com.example.{name}.TEAM123456"),
            name: name.into(),
            version: "1.0".into(),
            build: "1".into(),
            expires: NOW + left,
        }
    }

    fn memory(apps: Vec<App>) -> Memory {
        Memory {
            apps,
            ..Default::default()
        }
    }

    #[test]
    fn renews_at_three_days_left_and_the_most_urgent_first() {
        let m = memory(vec![
            app("later", 3 * DAY + 1),
            app("soon", 3 * DAY),
            app("expired", -DAY),
        ]);
        let names: Vec<_> = m.due(NOW).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["expired", "soon"]);
    }

    #[test]
    fn daily_renewal_waits_a_day_after_each_renewal() {
        let mut m = memory(vec![app("a", 7 * DAY)]);
        m.settings.when = When::Daily;
        assert!(m.due(NOW).is_empty());
        assert_eq!(m.due(NOW + DAY).len(), 1);
    }

    #[test]
    fn at_night_only_an_urgent_app_does_not_wait() {
        let mut m = memory(vec![app("soon", 2 * DAY), app("due", 3 * DAY)]);
        assert_eq!(m.due_at(NOW, 14).len(), 2);
        m.settings.hours = Hours::Night;
        let names: Vec<_> = m.due_at(NOW, 14).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["soon"]);
        assert_eq!(m.due_at(NOW, 1).len(), 2);
        assert_eq!(m.due_at(NOW, 5).len(), 2);
        assert_eq!(m.due_at(NOW, 6).len(), 1);
    }

    #[test]
    fn keeping_an_app_again_replaces_it() {
        let mut m = memory(vec![app("a", DAY), app("b", DAY)]);
        m.keep(app("a", 7 * DAY));
        assert_eq!(m.apps.len(), 2);
        assert_eq!(m.soonest(), Some(NOW + DAY));
        assert_eq!(m.apps[0].expires, NOW + 7 * DAY);
    }

    #[test]
    fn the_history_stays_short_and_does_not_repeat_failures() {
        let mut m = Memory::default();
        m.note(NOW, false, "No".into());
        m.note(NOW + HOUR, false, "No".into());
        assert_eq!(m.history.len(), 1);
        m.note(NOW + DAY, false, "No".into());
        assert_eq!(m.history.len(), 2);
        for _ in 0..100 {
            m.note(NOW + DAY, true, "Renewed".into());
        }
        assert_eq!(m.history.len(), HISTORY);
        assert!(m.history[0].ok);
    }

    #[test]
    fn a_missing_phone_is_retried_often_and_apple_rarely() {
        assert_eq!(next_try(Trouble::Phone, NOW), NOW + 600);
        assert_eq!(next_try(Trouble::Other, NOW), NOW + 3 * HOUR);
        assert_eq!(next_try(Trouble::SignIn, NOW), NOW + 12 * HOUR);
    }

    #[test]
    fn a_quiet_iphone_is_missing_after_an_hour() {
        assert!(asleep(NOW, NOW));
        assert!(asleep(NOW - HOUR + 1, NOW));
        assert!(!asleep(NOW - HOUR, NOW));
        assert!(!asleep(NOW + DAY, NOW));
    }

    #[test]
    fn alerts_only_when_it_matters_and_once_a_day() {
        let alert = |trouble, left, last| should_alert(trouble, Some(NOW + left), last, NOW);
        assert!(!alert(Trouble::Phone, 3 * DAY, None));
        assert!(alert(Trouble::Phone, 2 * DAY, None));
        assert!(alert(Trouble::Other, -DAY, None));
        assert!(alert(Trouble::SignIn, 3 * DAY, None));
        assert!(!alert(Trouble::SignIn, 3 * DAY, Some(NOW - HOUR)));
        assert!(alert(Trouble::Phone, DAY, Some(NOW - 20 * HOUR)));
        assert!(!should_alert(Trouble::SignIn, None, None, NOW));
    }

    #[test]
    fn one_iphones_alert_does_not_silence_the_other() {
        let mut m = Memory::default();
        let soon = Some(NOW + DAY);
        assert!(m.should_alert("", Trouble::Phone, soon, NOW));
        assert!(!m.should_alert("", Trouble::Phone, soon, NOW + HOUR));
        assert!(m.should_alert("spare", Trouble::Phone, soon, NOW + HOUR));
        // Signing in fixes both, so one alert is enough.
        assert!(m.should_alert("", Trouble::SignIn, soon, NOW));
        assert!(!m.should_alert("spare", Trouble::SignIn, soon, NOW));
    }

    #[test]
    fn a_clock_set_back_does_not_silence_alerts() {
        assert!(should_alert(
            Trouble::Phone,
            Some(NOW + DAY),
            Some(NOW + 9 * DAY),
            NOW
        ));
    }

    #[test]
    fn days_left_round_up_until_expiry() {
        assert_eq!(days_left(NOW + 7 * DAY, NOW), 7);
        assert_eq!(left_text(NOW + 60, NOW), "1 day left");
        assert_eq!(left_text(NOW, NOW), "expired");
    }

    #[test]
    fn memory_from_an_older_version_still_loads() {
        let m: Memory = serde_json::from_str(r#"{"apps":[]}"#).unwrap();
        assert!(m.settings.tray);
        assert_eq!(m.settings.when, When::Three);
        assert_eq!(m.settings.hours, Hours::Any);
        assert!(m.settings.builds.is_empty() && m.backups.is_empty());
        let m: Memory = serde_json::from_str(r#"{"settings":{"tray":false}}"#).unwrap();
        assert!(!m.settings.tray && m.settings.ask_first.is_empty());
    }
}
