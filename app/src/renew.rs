//! When to renew, when to try again and when to alert. No I/O here, so it is all testable.
//! Times are seconds since 1970.

use serde::{Deserialize, Serialize};

pub const HOUR: i64 = 60 * 60;
pub const DAY: i64 = 24 * HOUR;

/// An app this tool keeps renewed.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct App {
    /// The ID inside the IPA, before signing. Also names the saved IPA.
    pub source_id: String,
    /// The ID on the iPhone.
    pub id: String,
    pub name: String,
    pub version: String,
    pub build: String,
    pub expires: i64,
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

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub when: When,
    pub alerts: Alerts,
    pub tray: bool,
    /// Source IDs of apps whose newer versions are only announced, not installed.
    pub ask_first: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            when: When::default(),
            alerts: Alerts::default(),
            tray: true,
            ask_first: Vec::new(),
        }
    }
}

/// Everything the window remembers between runs, besides the sign-in.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Memory {
    pub apps: Vec<App>,
    pub settings: Settings,
    pub last_alert: Option<i64>,
}

impl Memory {
    /// Adds the app, or replaces what was known about it.
    pub fn keep(&mut self, app: App) {
        self.apps.retain(|a| a.id != app.id);
        self.apps.push(app);
        self.apps.sort_by_key(|a| a.name.to_lowercase());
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
    fn keeping_an_app_again_replaces_it() {
        let mut m = memory(vec![app("a", DAY), app("b", DAY)]);
        m.keep(app("a", 7 * DAY));
        assert_eq!(m.apps.len(), 2);
        assert_eq!(m.soonest(), Some(NOW + DAY));
        assert_eq!(m.apps[0].expires, NOW + 7 * DAY);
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
        let m: Memory = serde_json::from_str(r#"{"settings":{"tray":false}}"#).unwrap();
        assert!(!m.settings.tray && m.settings.ask_first.is_empty());
    }
}
