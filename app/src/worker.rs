//! Does all the work behind the window on one thread: watches for the iPhone, renews apps in time,
//! tries again after failures and carries questions to the window.

use std::collections::HashMap;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use plume_core::auth::{TwoFactorAction, TwoFactorMethod, TwoFactorRequest};
use tokio::runtime::Runtime;

use crate::host::{Host, Review, SharedHost, Step};
use crate::inbox::{self, Inbox, Ipa};
use crate::install::{self, Mode, Stop};
use crate::renew::{self, Alerts, App, DAY, Trouble};
use crate::store::Store;
use crate::view::{
    Alert, Answer, Ask, Busy, Change, Command, Event, Message, Phone, Problem, State,
};
use crate::{apple, now, phone};

const LOOK_EVERY: Duration = Duration::from_secs(60);
/// A locked iPhone leaves the Wi-Fi and is back for only about half a minute at a time.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
const ANSWER_WITHIN: Duration = Duration::from_secs(10 * 60);
const RENEW_WITHIN: Duration = Duration::from_secs(20 * 60);
const LOG_LIMIT: u64 = 256 * 1024;

type Publish = Box<dyn Fn(Event) + Send + Sync>;

/// Starts the worker thread. It ends after `Command::Quit`.
pub fn start(commands: Receiver<Command>, answers: Receiver<Answer>, publish: Publish) {
    std::thread::spawn(move || {
        let host = Arc::new(WindowHost {
            state: Mutex::default(),
            publish,
            answers: Mutex::new(answers),
            credentials: Mutex::default(),
            cancelled: AtomicBool::new(false),
            log: Mutex::default(),
        });
        match Store::open().and_then(|store| Ok((store, Runtime::new()?))) {
            Ok((store, runtime)) => Worker {
                store,
                runtime,
                host,
                failed: None,
                seen: now(),
                present: false,
                inbox: Inbox::default(),
                tried: HashMap::new(),
            }
            .run(&commands),
            Err(error) => host.finish(false, format!("{error:#}")),
        }
    });
}

struct Worker {
    store: Store,
    runtime: Runtime,
    host: Arc<WindowHost>,
    /// The last renewal failure and when it happened.
    failed: Option<(Trouble, i64)>,
    /// When the iPhone last answered, or when this started.
    seen: i64,
    present: bool,
    inbox: Inbox,
    /// Newer versions that were announced or failed to install, by file and build.
    tried: HashMap<(PathBuf, String), (Trouble, i64, String)>,
}

impl Worker {
    fn run(mut self, commands: &Receiver<Command>) {
        *lock(&self.host.log) = Some(self.store.dir().join("log.txt"));
        self.refresh();
        loop {
            self.look();
            let pause = if self.present { LOOK_EVERY } else { LOOK_AGAIN };
            let command = match commands.recv_timeout(pause) {
                Ok(Command::Look) | Err(RecvTimeoutError::Timeout) => continue,
                Ok(command) => command,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            self.host.change(|state| state.message = None);
            self.host.cancelled.store(false, Ordering::Relaxed);
            match command {
                Command::Quit => {
                    (self.host.publish)(Event::Quit);
                    return;
                }
                Command::Dismiss | Command::Look => {}
                Command::Retry => {
                    self.failed = None;
                    self.tried.clear();
                }
                Command::RenewAll => {
                    let apps = self.memory(|memory| memory.apps.clone());
                    self.renew(apps);
                }
                Command::Install(ipa) => self.install(ipa),
                Command::SignIn { email, password } => self.sign_in(email, password),
                Command::SignOut => {
                    if let Err(error) = self.store.forget_account() {
                        self.host.finish(false, format!("{error:#}"));
                    }
                }
                Command::Set(change) => {
                    // Look at waiting versions again under the new choice.
                    self.tried.clear();
                    self.memory(|memory| match change {
                        Change::When(when) => memory.settings.when = when,
                        Change::Alerts(alerts) => memory.settings.alerts = alerts,
                        Change::Tray(tray) => memory.settings.tray = tray,
                        Change::Updates { id, on } => {
                            memory.settings.ask_first.retain(|a| *a != id);
                            if !on {
                                memory.settings.ask_first.push(id);
                            }
                        }
                    })
                }
                Command::Forget(id) => self.forget(&id),
            }
            self.refresh();
        }
    }

    /// Reads the saved memory, lets `edit` change it, and saves it when it did.
    fn memory<T>(&self, edit: impl FnOnce(&mut renew::Memory) -> T) -> T {
        let mut memory = self.store.memory().unwrap_or_else(|error| {
            self.host
                .say(&format!("Saved apps not readable: {error:#}"));
            Default::default()
        });
        let before = memory.clone();
        let result = edit(&mut memory);
        if memory != before
            && let Err(error) = self.store.save_memory(&memory)
        {
            self.host
                .finish(false, format!("Could not save: {error:#}"));
        }
        result
    }

    fn refresh(&self) {
        let memory = self.memory(|memory| memory.clone());
        let account = self.store.account().ok().flatten().map(|a| a.email);
        self.host.change(|state| {
            state.lead_days = memory.settings.when.lead_days();
            state.apps = memory.apps;
            state.settings = memory.settings;
            state.account = account;
            state.busy = None;
            state.ask = None;
        });
    }

    /// Runs one job. Engine code can panic on an unexpected reply; that must not end renewal.
    fn job<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        std::panic::catch_unwind(AssertUnwindSafe(|| self.runtime.block_on(work)))
            .unwrap_or_else(|_| Err(anyhow!("Apple or the iPhone sent an unexpected reply")))
    }

    /// Shows the files in Downloads\IPAs and what happens to each.
    fn list(&mut self) {
        let found = inbox::folder()
            .map(|dir| self.inbox.look(&dir))
            .unwrap_or_default();
        let memory = self.memory(|memory| memory.clone());
        let files = inbox::list(&memory.apps, &memory.settings.ask_first, &found, |ipa| {
            // Without the iPhone or a network it simply waits.
            match self.tried.get(&(ipa.path.clone(), ipa.build.clone())) {
                Some((Trouble::SignIn | Trouble::Other, _, text)) => Some(text.clone()),
                _ => None,
            }
        });
        self.host.change(|state| state.files = files);
    }

    fn look(&mut self) {
        self.list();
        let seen = self.runtime.block_on(phone::presence());
        // Sent every time: the days left change by themselves, and a command in a terminal may have
        // added an app.
        let memory = self.memory(|memory| memory.clone());
        let mut before = seen;
        self.present = seen != "none";
        if self.present {
            self.seen = now();
        }
        self.host.change(|state| {
            before = std::mem::replace(&mut state.phone, seen);
            if seen != "none" {
                state.seen = Some(now());
            }
            state.apps = memory.apps.clone();
        });

        // An update also starts a new seven days, so it goes before renewal.
        let memory = if self.update(&memory) {
            self.refresh();
            self.list();
            self.memory(|memory| memory.clone())
        } else {
            memory
        };

        let due = memory.due(now());
        if due.is_empty() {
            if self.failed.take().is_some() {
                self.host.change(|state| state.problem = None);
            }
            return;
        }
        let wait = self.failed.is_some_and(|(trouble, at)| {
            let phone_is_back = trouble == Trouble::Phone && before == "none" && seen != "none";
            now() < renew::next_try(trouble, at) && now() >= at && !phone_is_back
        });
        if wait || (!self.present && renew::asleep(self.seen, now())) {
            return;
        }
        // Another tool may have renewed an app already; the iPhone knows.
        let known = match seen {
            "none" => Err(Stop::Phone("Your iPhone can't be found".into()).into()),
            _ => self.job(async {
                let (phone, _) = install::find_phone(self.host.as_ref()).await?;
                Ok(phone::expiries(&phone).await.unwrap_or_default())
            }),
        };
        match known {
            Ok(known) => {
                let due = self.memory(|memory| {
                    for app in &mut memory.apps {
                        if let Some(expires) = known.get(&app.id) {
                            app.expires = *expires;
                        }
                    }
                    memory.due(now())
                });
                self.renew(due);
            }
            Err(error) => self.fail(&error, &due),
        }
        self.refresh();
    }

    /// Installs newer versions found in Downloads\IPAs. A failure never holds up renewal, which
    /// keeps using the version that is installed. True when it did something.
    fn update(&mut self, memory: &renew::Memory) -> bool {
        let Some(dir) = inbox::folder() else {
            return false;
        };
        let ipas = self.inbox.look(&dir).ipas;
        let mut worked = false;
        for (app, ipa) in inbox::updates(&memory.apps, &ipas) {
            let key = (ipa.path.clone(), ipa.build.clone());
            let tried = self.tried.get(&key).cloned();
            if memory.settings.ask_first.contains(&app.source_id) {
                if tried.is_none() {
                    self.tried
                        .insert(key, (Trouble::Other, now(), String::new()));
                    let alert = ready_alert(&app, &ipa);
                    self.host
                        .finish(true, format!("{}. {}", alert.title, alert.text));
                    (self.host.publish)(Event::Alert(alert));
                }
                continue;
            }
            let wait = tried.as_ref().is_some_and(|(trouble, at, _)| {
                (*at..renew::next_try(*trouble, *at)).contains(&now())
            });
            if wait || !self.present || self.store.account().ok().flatten().is_none() {
                continue;
            }
            worked = true;
            self.host
                .begin(format!("Updating {} to {}", app.name, ipa.version), None);
            match self.unattended(&ipa.path, Mode::Newer) {
                Ok(now) => {
                    self.tried.remove(&key);
                    let title = format!("{} updated to {}", now.name, now.version);
                    self.host.finish(true, format!("{title}."));
                    (self.host.publish)(Event::Alert(Alert {
                        title,
                        text: format!("Build {} is on your iPhone. Its data was kept.", now.build),
                        button: None,
                    }));
                }
                Err(error) if matches!(install::stop(&error), Some(Stop::Gone)) => {
                    self.gone(&app);
                }
                Err(error) => {
                    let kind = install::trouble(&error);
                    self.tried.insert(key, (kind, now(), format!("{error:#}")));
                    let text = format!("{} was not updated: {error:#}", app.name);
                    self.host.say(&text);
                    // A missing iPhone or network passes by itself, so only the log says so.
                    let told = tried.is_some_and(|(before, ..)| before == kind);
                    if !told && matches!(kind, Trouble::SignIn | Trouble::Other) {
                        self.host.finish(false, text);
                        (self.host.publish)(Event::Alert(Alert {
                            title: format!("{} was not updated", app.name),
                            text: format!("The version on your iPhone still works. {error:#}"),
                            button: Some("Open"),
                        }));
                    }
                }
            }
        }
        worked
    }

    /// Stops renewing an app that was removed from the iPhone.
    fn gone(&self, app: &App) {
        self.forget(&app.id);
        self.host.finish(
            false,
            format!(
                "{} is no longer on your iPhone, so it won't be renewed any more.",
                app.name
            ),
        );
    }

    fn renew(&mut self, apps: Vec<App>) {
        let mut done = Vec::new();
        let mut failure = None;
        for (index, app) in apps.iter().enumerate() {
            self.host.begin(
                format!("Renewing {}", app.name),
                apps.get(index + 1).map(|next| next.name.clone()),
            );
            match self.renew_one(app) {
                Ok(()) => done.push(app.name.clone()),
                Err(error) => {
                    self.host
                        .say(&format!("{} was not renewed: {error:#}", app.name));
                    if matches!(install::stop(&error), Some(Stop::Gone)) {
                        self.gone(app);
                        continue;
                    }
                    let only_this_app = install::trouble(&error) == Trouble::Other;
                    failure = Some(error);
                    if !only_this_app {
                        break;
                    }
                }
            }
        }

        if let Some(error) = failure {
            let left: Vec<App> = apps
                .into_iter()
                .filter(|a| !done.contains(&a.name))
                .collect();
            self.fail(&error, &left);
            return;
        }
        self.failed = None;
        self.host.change(|state| state.problem = None);
        let every = self.memory(|memory| {
            memory.last_alert = None;
            memory.settings.alerts == Alerts::Every
        });
        if every && !done.is_empty() {
            (self.host.publish)(Event::Alert(Alert {
                title: format!("{} renewed", names(&done)),
                text: "Good for 7 more days.".into(),
                button: None,
            }));
        }
    }

    fn renew_one(&self, app: &App) -> Result<()> {
        let ipa = self.store.ipa(&app.source_id)?;
        if !ipa.is_file() {
            bail!("The saved IPA is missing. Choose its IPA again");
        }
        let mode = Mode::Renew {
            expires: app.expires,
        };
        self.unattended(&ipa, mode)?;
        Ok(())
    }

    /// Installs over the same app with nobody there to ask.
    fn unattended(&self, ipa: &Path, mode: Mode) -> Result<App> {
        // Held by a command in a terminal: as harmless as a missing iPhone, so try again soon.
        let _lock = self
            .store
            .lock()
            .map_err(|e| Stop::Network(e.to_string()))?;
        let host: SharedHost = self.host.clone();
        self.job(async {
            tokio::time::timeout(
                RENEW_WITHIN,
                install::install(&self.store, &host, ipa, mode),
            )
            .await
            .map_err(|_| Stop::Phone("The iPhone went quiet for too long".into()))?
        })?
        .context("Nothing was installed")
    }

    /// Shows the problem, and alerts when it is time to.
    fn fail(&mut self, error: &anyhow::Error, apps: &[App]) {
        let kind = install::trouble(error);
        let at = now();
        self.failed = Some((kind, at));
        let text = format!("{error:#}");
        self.host.change(|state| {
            state.problem = Some(Problem {
                kind,
                text: text.clone(),
            })
        });

        let soonest = apps.iter().map(|a| a.expires).min();
        let alert = self.memory(|memory| {
            let alert = renew::should_alert(kind, soonest, memory.last_alert, at);
            if alert {
                memory.last_alert = Some(at);
            }
            alert
        });
        if let (true, Some(soonest)) = (alert, soonest) {
            (self.host.publish)(Event::Alert(problem_alert(kind, &text, apps, soonest, at)));
        }
    }

    fn install(&mut self, ipa: PathBuf) {
        self.host.begin("Checking the app".into(), None);
        let host: SharedHost = self.host.clone();
        let result = self
            .store
            .lock()
            .and_then(|_lock| self.job(install::install(&self.store, &host, &ipa, Mode::Ask)));
        match result {
            Ok(Some(app)) => {
                self.failed = None;
                self.host.change(|state| state.problem = None);
                self.host
                    .finish(true, format!("{} is installed.", app.name));
            }
            Ok(None) => {}
            Err(error) => self.report(&error),
        }
    }

    fn sign_in(&mut self, email: String, password: String) {
        self.host.begin("Signing in to Apple".into(), None);
        *lock(&self.host.credentials) = Some((email, password));
        let result = self.store.lock().and_then(|_lock| {
            self.job(async {
                let host = self.host.as_ref();
                let (session, account) = apple::sign_in(&self.store, host).await?;
                apple::certificate(&self.store, host, &session, &account.team_id).await?;
                Ok(())
            })
        });
        lock(&self.host.credentials).take();
        match result {
            Ok(()) => {
                self.failed = None;
                self.host.change(|state| state.problem = None);
                self.host.finish(true, "Signed in to Apple.".into());
            }
            Err(error) => self.report(&error),
        }
    }

    fn report(&self, error: &anyhow::Error) {
        self.host.say(&format!("Stopped: {error:#}"));
        if !self.host.cancelled.load(Ordering::Relaxed) {
            self.host.finish(false, format!("{error:#}"));
        }
    }

    fn forget(&self, id: &str) {
        let source = self.memory(|memory| {
            let index = memory.apps.iter().position(|a| a.id == id)?;
            Some(memory.apps.remove(index).source_id)
        });
        if let Some(ipa) = source.and_then(|s| self.store.ipa(&s).ok()) {
            std::fs::remove_file(ipa).ok();
        }
    }
}

fn names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

fn ready_alert(app: &App, ipa: &Ipa) -> Alert {
    Alert {
        title: format!("{} {} is ready", app.name, ipa.version),
        text: "Back up the app if you need to, then install it on the Files page.".into(),
        button: Some("Open"),
    }
}

fn problem_alert(kind: Trouble, error: &str, apps: &[App], soonest: i64, at: i64) -> Alert {
    let apps: Vec<String> = apps.iter().map(|a| a.name.clone()).collect();
    let left = renew::left_text(soonest, at);
    let title = format!("{}: {left}", names(&apps));
    match kind {
        Trouble::Phone => Alert {
            title,
            text: "Your iPhone can't be found. Unlock it on this Wi-Fi, or plug it in.".into(),
            button: Some("Try now"),
        },
        Trouble::SignIn => Alert {
            title: "Sign in to Apple again".into(),
            text: if soonest - at > DAY {
                format!(
                    "Renewal is paused. {} still works, with {left}.",
                    names(&apps)
                )
            } else {
                format!("Renewal is paused. {title}.")
            },
            button: Some("Sign in"),
        },
        Trouble::Network | Trouble::Other => Alert {
            title,
            text: format!("Renewal isn't working yet. {error}"),
            button: Some("Open"),
        },
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Carries progress and questions to the window.
struct WindowHost {
    state: Mutex<State>,
    publish: Publish,
    answers: Mutex<Receiver<Answer>>,
    credentials: Mutex<Option<(String, String)>>,
    cancelled: AtomicBool,
    log: Mutex<Option<PathBuf>>,
}

impl WindowHost {
    fn change(&self, edit: impl FnOnce(&mut State)) {
        let state = {
            let mut state = lock(&self.state);
            edit(&mut state);
            state.clone()
        };
        (self.publish)(Event::State(Box::new(state)));
    }

    fn begin(&self, title: String, next: Option<String>) {
        self.say(&title);
        self.change(|state| {
            state.busy = Some(Busy {
                title,
                step: None,
                percent: 0,
                next,
            });
        });
    }

    fn finish(&self, ok: bool, text: String) {
        self.say(&text);
        self.change(|state| state.message = Some(Message { ok, text }));
    }

    fn ask(&self, ask: Ask) -> Result<Answer> {
        let answers = lock(&self.answers);
        while answers.try_recv().is_ok() {}
        self.change(|state| state.ask = Some(ask));
        let answer = answers.recv_timeout(ANSWER_WITHIN);
        self.change(|state| state.ask = None);
        match answer {
            Ok(Answer::Cancel) => {
                self.cancelled.store(true, Ordering::Relaxed);
                bail!("Cancelled")
            }
            Ok(answer) => Ok(answer),
            Err(_) => bail!("Stopped after waiting 10 minutes for an answer"),
        }
    }
}

impl Host for WindowHost {
    fn say(&self, line: &str) {
        let Some(path) = lock(&self.log).clone() else {
            return;
        };
        if path.metadata().is_ok_and(|m| m.len() > LOG_LIMIT) {
            std::fs::rename(&path, path.with_extension("old.txt")).ok();
        }
        let time = plist::Date::from(std::time::SystemTime::now()).to_xml_format();
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            writeln!(file, "{time} {line}").ok();
        }
    }

    fn step(&self, step: Step) {
        self.change(|state| {
            if let Some(busy) = &mut state.busy {
                busy.step = Some(step);
                busy.percent = 0;
            }
        });
    }

    fn percent(&self, percent: i32) {
        self.change(|state| {
            if let Some(busy) = &mut state.busy {
                busy.percent = percent;
            }
        });
    }

    fn review(&self, review: &Review) -> Result<bool> {
        let review = review.clone();
        Ok(self.ask(Ask::Review { review })? == Answer::Yes)
    }

    fn confirm(&self, question: &str, _: bool) -> Result<bool> {
        let question = question.to_string();
        Ok(self.ask(Ask::Confirm { question })? == Answer::Yes)
    }

    fn choose(&self, question: &str, items: &[String]) -> Result<usize> {
        let ask = Ask::Choose {
            question: question.to_string(),
            items: items.to_vec(),
        };
        match self.ask(ask)? {
            Answer::Pick(index) if index < items.len() => Ok(index),
            _ => bail!("Nothing was chosen"),
        }
    }

    fn credentials(&self) -> Result<(String, String)> {
        lock(&self.credentials)
            .take()
            .ok_or_else(|| Stop::SignIn("Sign in to Apple first".into()).into())
    }

    fn code(&self, request: &TwoFactorRequest) -> Result<TwoFactorAction> {
        let phones = &request.trusted_phone_numbers;
        let ask = Ask::Code {
            sms: matches!(request.method, TwoFactorMethod::Sms),
            phones: phones
                .iter()
                .map(|p| Phone {
                    id: p.id,
                    digits: p.last_two_digits.to_string(),
                })
                .collect(),
        };
        match self.ask(ask)? {
            Answer::Code(code) => Ok(TwoFactorAction::SubmitCode(code.trim().to_string())),
            Answer::Sms(id) if phones.iter().any(|p| p.id == id) => {
                Ok(TwoFactorAction::SendSms(id))
            }
            _ => bail!("No code was entered"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> App {
        App {
            source_id: "a".into(),
            id: "a.T".into(),
            name: name.into(),
            version: "1".into(),
            build: "1".into(),
            expires: 2 * DAY,
        }
    }

    #[test]
    fn alerts_name_the_apps_and_what_to_do() {
        let apps = [app("One"), app("Two")];
        let alert = problem_alert(Trouble::Phone, "", &apps, 2 * DAY, 0);
        assert_eq!(alert.title, "One and Two: 2 days left");
        assert_eq!(alert.button, Some("Try now"));
        let alert = problem_alert(Trouble::Other, "Apple said no", &apps[..1], 0, 0);
        assert_eq!(alert.title, "One: expired");
        assert!(alert.text.contains("Apple said no"));
    }

    fn host(answers: Receiver<Answer>) -> WindowHost {
        WindowHost {
            state: Mutex::default(),
            publish: Box::new(|_| {}),
            answers: Mutex::new(answers),
            credentials: Mutex::default(),
            cancelled: AtomicBool::new(false),
            log: Mutex::default(),
        }
    }

    #[test]
    fn an_old_answer_never_answers_a_new_question() {
        let (send, receive) = std::sync::mpsc::channel();
        let host = host(receive);
        send.send(Answer::Yes).unwrap();
        // Dropped with nothing new sent, so asking ends at once instead of using the stale Yes.
        drop(send);
        assert!(host.confirm("Continue?", true).is_err());
    }

    #[test]
    fn a_password_is_used_once() {
        let (_send, receive) = std::sync::mpsc::channel();
        let host = host(receive);
        *lock(&host.credentials) = Some(("a".into(), "b".into()));
        assert!(host.credentials().is_ok());
        assert!(host.credentials().is_err());
    }
}
