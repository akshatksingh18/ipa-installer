//! Does all the work behind the window on one thread: watches for the iPhone, renews apps in time,
//! tries again after failures and carries questions to the window.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use plume_core::auth::{TwoFactorAction, TwoFactorMethod, TwoFactorRequest};
use plume_utils::Device;
use tokio::runtime::Runtime;

use crate::copy::Copy;
use crate::github::{self, Download, Last};
use crate::host::{Host, Review, SharedHost, Step};
use crate::inbox::{self, Inbox, Ipa};
use crate::install::{self, Mode, Stop};
use crate::plan::InstalledApp;
use crate::renew::{self, Alerts, App, DAY, HOUR, Trouble};
use crate::store::Store;
use crate::view::{
    Alert, Answer, Ask, Busy, Change, Checked, Command, Event, Line, Message, Phone, Problem,
    Saved, State,
};
use crate::{apple, copy, crashes, local_hour, now, phone, plan, restore};

const LOOK_EVERY: Duration = Duration::from_secs(60);
/// A locked iPhone leaves the Wi-Fi and is back for only about half a minute at a time.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Seconds between looks at GitHub, and between those that opening the Files page causes.
const GITHUB_EVERY: i64 = 15 * 60;
const GITHUB_AGAIN: i64 = 60;
const GITHUB_WITHIN: i64 = 10 * 60;
const ANSWER_WITHIN: Duration = Duration::from_secs(10 * 60);
const RENEW_WITHIN: Duration = Duration::from_secs(20 * 60);
const COPY_WITHIN: Duration = Duration::from_secs(10 * 60);
const RESTORE_WITHIN: Duration = Duration::from_secs(40 * 60);
/// Seconds between visits to the iPhone, and after one that failed.
const VISIT_EVERY: i64 = 6 * HOUR;
const VISIT_AGAIN: i64 = 10 * 60;
const VISIT_WITHIN: Duration = Duration::from_secs(90);
const CHECK_WITHIN: Duration = Duration::from_secs(60);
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
                hurry: None,
                checking: None,
                checked: 0,
                visit_at: 0,
                visit_failed: String::new(),
                refused: HashMap::new(),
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
    /// Newer versions that failed to install, by file and build.
    tried: HashMap<UpdateKey, (Trouble, i64, String)>,
    /// Set by "Try now": the next look does not wait for the night. Holds the failed updates.
    hurry: Option<HashSet<UpdateKey>>,
    checking: Option<Checking>,
    /// When the last look at GitHub started.
    checked: i64,
    /// When to ask the iPhone again what is on it.
    visit_at: i64,
    /// Why the last visit failed, to log it once.
    visit_failed: String,
    /// Builds from GitHub that cannot be used, by source ID, with the reason.
    refused: HashMap<String, (u64, String)>,
}

/// The file and the build in it.
type UpdateKey = (PathBuf, String);

/// A look at GitHub on its own thread, so a slow download never holds up renewal.
struct Checking {
    since: i64,
    results: Receiver<Checkup>,
}

struct Checkup {
    source_id: String,
    repo: String,
    result: Result<Option<Download>>,
}

impl Worker {
    fn run(mut self, commands: &Receiver<Command>) {
        *lock(&self.host.log) = Some(self.store.dir().join("log.txt"));
        self.refresh();
        loop {
            self.look();
            let settled = self.present && self.checking.is_none();
            let pause = if settled { LOOK_EVERY } else { LOOK_AGAIN };
            let command = match commands.recv_timeout(pause) {
                Ok(Command::Look) => {
                    if now() - self.checked > GITHUB_AGAIN {
                        self.checked = 0;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => continue,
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
                    self.hurry = Some(self.tried.drain().map(|(key, _)| key).collect());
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
                Command::Set(change) => self.set(change),
                Command::Forget(id) => self.forget(&id),
                Command::Copy(id) => self.copy(&id),
                Command::Back(id) => self.back(&id),
                Command::Restore(id) => self.restore(&id),
                Command::Check => self.check(),
            }
            self.refresh();
        }
    }

    fn set(&mut self, change: Change) {
        match change {
            Change::Builds { id, repo } => return self.link(id, &repo),
            // Look at waiting versions again under the new choice.
            Change::Updates { .. } => self.tried.clear(),
            _ => {}
        }
        self.memory(|memory| match change {
            Change::When(when) => memory.settings.when = when,
            Change::Hours(hours) => memory.settings.hours = hours,
            Change::Alerts(alerts) => memory.settings.alerts = alerts,
            Change::Tray(tray) => memory.settings.tray = tray,
            Change::Updates { id, on } => {
                memory.settings.ask_first.retain(|a| *a != id);
                if !on {
                    memory.settings.ask_first.push(id);
                }
            }
            Change::Builds { .. } => {}
        });
    }

    /// Remembers which GitHub repository builds an app, or that none does.
    fn link(&mut self, id: String, text: &str) {
        let repo = github::repository(text);
        if repo.is_none() && !text.trim().is_empty() {
            let text = "Write the GitHub repository as owner/name.";
            return self.host.finish(false, text.into());
        }
        self.refused.remove(&id);
        self.host.change(|state| {
            state.github.remove(&id);
        });
        self.memory(|memory| {
            // Another repository numbers its files differently.
            if let Some(last) = memory.fetched.get_mut(&id) {
                last.id = 0;
            }
            match repo {
                Some(repo) => memory.settings.builds.insert(id, repo),
                None => memory.settings.builds.remove(&id),
            };
        });
        self.checked = 0;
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
            state.history = memory.history;
            state.previous = memory.previous;
            state.copies = memory.copies;
            state.account = account;
            state.busy = None;
            state.ask = None;
        });
    }

    /// Runs one job.
    fn job<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        guarded(|| self.runtime.block_on(work))
    }

    /// Tells the person and adds it to the history.
    fn done(&self, ok: bool, text: String) {
        self.memory(|memory| memory.note(now(), ok, text.clone()));
        self.host.finish(ok, text);
    }

    /// Shows the files in Downloads\IPAs and what happens to each.
    fn list(&mut self) {
        let found = inbox::folder()
            .map(|dir| self.inbox.look(&dir))
            .unwrap_or_default();
        let memory = self.memory(|memory| memory.clone());
        let failure = |ipa: &Ipa| {
            // Without the iPhone or a network it simply waits.
            match self.tried.get(&(ipa.path.clone(), ipa.build.clone())) {
                Some((Trouble::SignIn | Trouble::Other, _, text)) => Some(text.clone()),
                _ => None,
            }
        };
        let open = memory.settings.hours.open(local_hour());
        let due = memory.due_at(now(), local_hour());
        let waits = |app: &App| !open && !due.contains(app);
        let ask_first = &memory.settings.ask_first;
        let files = inbox::list(
            &memory.apps,
            ask_first,
            &memory.held,
            &found,
            failure,
            waits,
        );
        self.host.change(|state| state.files = files);
    }

    /// Starts a look at GitHub when it is time, and puts what an earlier one found in
    /// Downloads\IPAs, where it is handled like any other file.
    fn fetch(&mut self) {
        let mut found = Vec::new();
        if let Some(checking) = &self.checking {
            let done = loop {
                match checking.results.try_recv() {
                    Ok(checkup) => found.push(checkup),
                    Err(TryRecvError::Empty) => break now() - checking.since > GITHUB_WITHIN,
                    Err(TryRecvError::Disconnected) => break true,
                }
            };
            if done {
                self.checking = None;
            }
        }
        for checkup in found {
            self.take(checkup);
        }

        // A clock that was set back must not stop the looks.
        let recent = (0..GITHUB_EVERY).contains(&(now() - self.checked));
        if self.checking.is_some() || recent {
            return;
        }
        self.checked = now();
        let memory = self.memory(|memory| memory.clone());
        let mut wanted = Vec::new();
        for app in &memory.apps {
            if let Some(repo) = memory.settings.builds.get(&app.source_id) {
                let refused = self.refused.get(&app.source_id).map(|(id, _)| *id);
                let last = memory.fetched.get(&app.source_id).map(|last| last.id);
                wanted.push((app.source_id.clone(), repo.clone(), refused.or(last)));
            }
        }
        if wanted.is_empty() {
            return;
        }
        let (send, results) = channel();
        std::thread::spawn(move || {
            for (source_id, repo, known) in wanted {
                let result = github::newest(&repo, known);
                let checkup = Checkup {
                    source_id,
                    repo,
                    result,
                };
                if send.send(checkup).is_err() {
                    return;
                }
            }
        });
        self.checking = Some(Checking {
            since: now(),
            results,
        });
    }

    fn take(&mut self, checkup: Checkup) {
        let id = checkup.source_id;
        let memory = self.memory(|memory| memory.clone());
        let app = memory.apps.iter().find(|app| app.source_id == id);
        // The app or its repository may have changed in the meantime.
        let (Some(app), true) = (app, memory.settings.builds.get(&id) == Some(&checkup.repo))
        else {
            return;
        };
        let problem = match checkup.result {
            Ok(None) => self.refused.get(&id).map(|(_, text)| text.clone()),
            Ok(Some(download)) => match self.store_build(app, &download, memory.fetched.get(&id)) {
                Ok(()) => {
                    self.refused.remove(&id);
                    None
                }
                Err(error) => {
                    let text = format!("{error:#}");
                    self.refused.insert(id.clone(), (download.id, text.clone()));
                    Some(text)
                }
            },
            Err(error) => Some(format!("{error:#}")),
        };
        let mut before = None;
        self.host.change(|state| {
            let checked = Checked {
                at: now(),
                problem: problem.clone(),
            };
            before = state.github.insert(id, checked);
        });
        if let Some(problem) = problem
            && before.and_then(|b| b.problem).as_ref() != Some(&problem)
        {
            self.host.say(&format!(
                "No new build of {} from GitHub: {problem}",
                app.name
            ));
        }
    }

    fn store_build(&self, app: &App, download: &Download, before: Option<&Last>) -> Result<()> {
        let dir = inbox::place().context("The Downloads folder was not found")?;
        let placed = github::place(&dir, app, download)?;
        let last = if placed.is_some() {
            self.host
                .say(&format!("Downloaded {} from GitHub.", download.file));
            if let Some(before) = before.filter(|b| b.file.as_ref() != Some(&download.file)) {
                github::clear(&dir, before);
            }
            Last {
                id: download.id,
                file: Some(download.file.clone()),
                sha256: github::sha256(&download.bytes),
            }
        } else {
            Last {
                id: download.id,
                ..before.cloned().unwrap_or_default()
            }
        };
        self.memory(|memory| memory.fetched.insert(app.source_id.clone(), last));
        Ok(())
    }

    fn look(&mut self) {
        self.fetch();
        self.list();
        let hurry = self.hurry.take();
        let due_now = |memory: &renew::Memory| match hurry {
            Some(_) => memory.due(now()),
            None => memory.due_at(now(), local_hour()),
        };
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
        let hurried = hurry.as_ref();
        let memory = if self.update(&memory, &due_now(&memory), hurried) {
            self.refresh();
            self.list();
            self.memory(|memory| memory.clone())
        } else {
            memory
        };

        if memory.due(now()).is_empty() && self.failed.take().is_some() {
            self.host.change(|state| state.problem = None);
        }
        let due = due_now(&memory);
        if due.is_empty() {
            return self.visit();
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
                    due_now(memory)
                });
                self.renew(due);
            }
            Err(error) => self.fail(&error, &due),
        }
        self.refresh();
    }

    /// Installs newer versions found in Downloads\IPAs. A failure never holds up renewal, which
    /// keeps using the version that is installed. True when it did something.
    fn update(
        &mut self,
        memory: &renew::Memory,
        due: &[App],
        hurried: Option<&HashSet<UpdateKey>>,
    ) -> bool {
        let Some(dir) = inbox::folder() else {
            return false;
        };
        let ipas = self.inbox.look(&dir).ipas;
        let mut worked = false;
        for (app, ipa) in inbox::updates(&memory.apps, &ipas, &memory.held) {
            let key = (ipa.path.clone(), ipa.build.clone());
            let tried = self.tried.get(&key).cloned();
            if memory.settings.ask_first.contains(&app.source_id) {
                if memory.announced.get(&app.source_id) != Some(&ipa.build) {
                    let build = ipa.build.clone();
                    self.memory(|memory| memory.announced.insert(app.source_id.clone(), build));
                    let alert = ready_alert(&app, &ipa);
                    self.host
                        .finish(true, format!("{}. {}", alert.title, alert.text));
                    (self.host.publish)(Event::Alert(alert));
                }
                continue;
            }
            // An app that is due gets the new version instead of the old one again.
            let open = memory.settings.hours.open(local_hour())
                || due.contains(&app)
                || hurried.is_some_and(|keys| keys.contains(&key));
            let wait = tried.as_ref().is_some_and(|(trouble, at, _)| {
                (*at..renew::next_try(*trouble, *at)).contains(&now())
            });
            if !open || wait || !self.present || self.store.account().ok().flatten().is_none() {
                continue;
            }
            worked = true;
            self.host
                .begin(format!("Updating {} to {}", app.name, ipa.version), None);
            match self.unattended(&ipa.path, Mode::Newer) {
                Ok(now) => {
                    self.tried.remove(&key);
                    let title = format!("{} updated to {}", now.name, now.version);
                    self.done(true, format!("{title} (build {}).", now.build));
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
                        self.done(false, text);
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
        self.done(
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
                Ok(()) => {
                    let text = format!("{} renewed for 7 more days.", app.name);
                    self.memory(|memory| memory.note(now(), true, text));
                    done.push(app.name.clone());
                }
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
            let names: Vec<String> = apps.iter().map(|app| app.name.clone()).collect();
            memory.note(
                at,
                false,
                format!("{} not renewed: {text}.", self::names(&names)),
            );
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
            .backed_up(&ipa)
            .and_then(|()| self.store.lock())
            .and_then(|_lock| self.job(install::install(&self.store, &host, &ipa, Mode::Ask)));
        match result {
            Ok(Some(app)) => {
                self.failed = None;
                self.host.change(|state| state.problem = None);
                self.done(true, format!("{} {} is installed.", app.name, app.version));
            }
            Ok(None) => {}
            Err(error) => self.report(&error),
        }
    }

    fn app(&self, id: &str) -> Option<App> {
        self.memory(|memory| memory.apps.iter().find(|app| app.id == id).cloned())
    }

    /// Copies an app's data to this PC and says what the copy holds.
    fn copy_data(&self, app: &App) -> Result<String> {
        self.host
            .begin(format!("Saving the data of {}", app.name), None);
        save_data(&self.store, self.host.as_ref(), app)
    }

    fn copy(&self, id: &str) {
        let Some(app) = self.app(id) else { return };
        match self.copy_data(&app) {
            Ok(text) => self.host.finish(
                true,
                format!("The data of {} is saved on this PC: {text}.", app.name),
            ),
            Err(error) => self.report(&error),
        }
    }

    /// Puts a copy of an app's data back that the person picks.
    fn restore(&self, id: &str) {
        let Some(app) = self.app(id) else { return };
        match self.put_back(&app) {
            Ok(text) => self.done(true, text),
            Err(error) => self.report(&error),
        }
    }

    fn put_back(&self, app: &App) -> Result<String> {
        self.host.begin("Reading the saved copies".into(), None);
        let mut copies: Vec<(i64, Copy)> = self
            .store
            .all_copies(&app.source_id)?
            .into_iter()
            .filter_map(|(at, zip)| Some((at, Copy::unpack(&zip).ok()?)))
            .collect();
        if copies.is_empty() {
            bail!("No saved copy can be put back. Copies made before this was possible cannot");
        }
        let ask = Ask::Restore {
            name: app.name.clone(),
            copies: copies
                .iter()
                .map(|(at, copy)| Saved {
                    at: *at,
                    version: copy.about.version.clone(),
                    open: copy.about.open,
                    text: copy.text(),
                })
                .collect(),
        };
        let (at, copy) = match self.host.ask(ask)? {
            Answer::Pick(index) if index < copies.len() => copies.swap_remove(index),
            _ => bail!("Nothing was chosen"),
        };
        drop(copies);

        let host = self.host.as_ref();
        let _lock = self.store.lock()?;
        host.begin(format!("Saving the present data of {}", app.name), None);
        reading(RESTORE_WITHIN, async {
            let (phone, apps) = install::find_phone(host).await?;
            let there = on_phone(&apps, app)?;
            if plan::is_newer(&there.build, &copy.about.build) {
                bail!(
                    "This copy is from the newer version {}. Update {} first",
                    copy.about.version,
                    app.name
                );
            }
            closed(host, &phone, there).await?;
            let present = copy::read(&phone, there).await?;
            let plan = restore::plan(&copy, &present)?;
            if plan.is_empty() {
                return Ok(format!(
                    "{} already has the data of this copy. Nothing was changed.",
                    app.name
                ));
            }
            keep(&self.store, host, app, &present, Some(at))?;

            host.begin(format!("Sending the copy of {}", app.name), None);
            restore::stage(&phone, there, &copy, &plan).await?;
            closed(host, &phone, there).await?;
            host.begin(format!("Putting the data of {} back", app.name), None);
            let result = async {
                restore::apply(&phone, there, &present, &plan).await?;
                restore::verify(&phone, there, &copy, &plan).await
            };
            if let Err(error) = result.await {
                let text = format!(
                    "The data of {} may be only partly put back: {error:#}. Keep the app closed and put a copy back again. The data from before is the newest copy.",
                    app.name
                );
                self.memory(|memory| memory.note(now(), false, text.clone()));
                bail!(text);
            }
            let mut text = format!(
                "The saved data of {} is back: {} files replaced, {} newer ones removed.",
                app.name,
                plan.write.len(),
                plan.remove.len()
            );
            if plan.stay > 0 {
                text += &format!(" {} files the copy lacks stayed as they were.", plan.stay);
            }
            Ok(text)
        })
    }

    /// Installs the version before the current one, after a copy of the data.
    fn back(&mut self, id: &str) {
        let Some(app) = self.app(id) else { return };
        let result = self.back_to(&app);
        match result {
            Ok(Some(now)) => {
                self.memory(|memory| {
                    let held = &mut memory.held;
                    held.insert(app.source_id.clone(), app.build.clone());
                });
                self.done(
                    true,
                    format!(
                        "{} went back to {}. Only versions after {} install by themselves.",
                        now.name, now.version, app.version
                    ),
                );
            }
            Ok(None) => {}
            Err(error) => self.report(&error),
        }
    }

    fn back_to(&self, app: &App) -> Result<Option<App>> {
        let ipa = self.store.previous_ipa(&app.source_id)?;
        if !ipa.is_file() {
            bail!("The previous version is no longer on this PC");
        }
        if let Err(error) = self.copy_data(app) {
            let question = format!(
                "The data of {} could not be saved first: {error:#}. Go back anyway?",
                app.name
            );
            if !self.host.confirm(&question, false)? {
                return Ok(None);
            }
        }
        self.host.begin("Checking the app".into(), None);
        let _lock = self.store.lock()?;
        let host: SharedHost = self.host.clone();
        self.job(install::install(&self.store, &host, &ipa, Mode::Ask))
    }

    /// Asks the iPhone now and then what is on it: another tool may have changed or renewed an
    /// app, and there may be new crash reports.
    fn visit(&mut self) {
        let wait = (0..VISIT_EVERY).contains(&(self.visit_at - now()));
        let before = self.memory(|memory| memory.apps.clone());
        if wait || !self.present || before.is_empty() {
            return;
        }
        let Ok(_lock) = self.store.lock() else { return };
        self.visit_at = now() + VISIT_AGAIN;
        let result = reading(VISIT_WITHIN, async {
            let phones = phone::connected().await?;
            let phone = phones.first().context("The iPhone is not there")?;
            let mut apps = phone::installed_apps(phone).await?;
            apps.retain(|app| before.iter().any(|b| b.id == app.id));
            let expiries = phone::expiries(phone).await?;
            let crashes = crashes::collect(phone, &apps, &self.store.crash_dir()).await;
            Ok((apps, expiries, crashes))
        });
        // The iPhone often falls asleep, and the next visit comes soon, so only the log says so.
        let (installed, expiries, crashes) = match result {
            Ok(found) => found,
            Err(error) => {
                let text = format!("Could not look at the iPhone: {error:#}");
                if self.visit_failed != text {
                    self.host.say(&text);
                    self.visit_failed = text;
                }
                return;
            }
        };
        self.visit_failed.clear();
        self.host.say("Looked at the apps on the iPhone.");
        self.visit_at = now() + VISIT_EVERY - 1;
        let apps = self.memory(|memory| {
            for app in &mut memory.apps {
                if let Some(now) = installed.iter().find(|i| i.id == app.id) {
                    app.version = now.version.clone();
                    app.build = now.build.clone();
                }
                if let Some(expires) = expiries.get(&app.id) {
                    app.expires = *expires;
                }
            }
            memory.apps.clone()
        });
        match crashes {
            Ok(crashes) => self.crashed(&apps, &crashes),
            Err(error) => self.host.say(&format!("No crash reports: {error:#}")),
        }
        self.refresh();
    }

    fn crashed(&self, apps: &[App], crashes: &[crashes::Crash]) {
        for app in apps {
            let of_app: Vec<_> = crashes.iter().filter(|c| c.id == app.id).collect();
            if of_app.is_empty() {
                continue;
            }
            let reports = match of_app.len() {
                1 => "1 crash report".into(),
                count => format!("{count} crash reports"),
            };
            if of_app.iter().any(|crash| crash.build == app.build) {
                let title = format!("{} {} crashed", app.name, app.version);
                self.done(false, format!("{title}. Saved {reports}."));
                (self.host.publish)(Event::Alert(Alert {
                    title,
                    text: format!("Saved {reports}. Settings opens them."),
                    button: Some("Open"),
                }));
            } else {
                let text = format!("Saved {reports} of earlier versions of {}.", app.name);
                self.host.say(&text);
                self.memory(|memory| memory.note(now(), true, text));
            }
        }
    }

    /// Tests everything renewal needs, without changing anything.
    fn check(&mut self) {
        self.host.change(|state| state.check = None);
        self.host.begin("Checking everything".into(), None);
        let mut lines = Vec::new();
        let mut add = |title: &str, result: Result<String>| {
            let line = Line {
                ok: result.is_ok(),
                title: title.into(),
                text: result.unwrap_or_else(|error| format!("{error:#}")),
            };
            self.host.say(&format!("{title}: {}", line.text));
            lines.push(line);
        };
        let memory = self.memory(|memory| memory.clone());

        let phone = reading(CHECK_WITHIN, async {
            let phones = phone::connected().await?;
            let phone = phones.first().context(
                "Not there now. Unlock it on this Wi-Fi, or plug it in, and check again",
            )?;
            let apps = phone::installed_apps(phone).await?;
            if phone::developer_mode(phone).await == Some(false) {
                bail!("Turn on Settings > Privacy & Security > Developer Mode on the iPhone");
            }
            let used = apps.iter().filter(|app| app.sideloaded).count();
            Ok(format!(
                "Answers. It has {used} of the {} apps a free Apple ID allows",
                plan::FREE_APP_LIMIT
            ))
        });
        add("iPhone", phone);

        let account = match self.store.account() {
            Ok(Some(_)) => Ok("Saved on this PC".into()),
            Ok(None) => Err(anyhow!("Sign in on the Settings page")),
            Err(error) => Err(error),
        };
        add("Apple sign-in", account);
        let host = self.host.as_ref();
        let apple = self.job(async {
            tokio::time::timeout(CHECK_WITHIN, apple::check_sign_in(&self.store, host))
                .await
                .context("No answer")??;
            Ok("They answer and accept this PC".into())
        });
        add("Apple's servers", apple);

        for app in &memory.apps {
            let file = self
                .store
                .ipa(&app.source_id)
                .map(|path| inbox::read(&path));
            let result = match file {
                Ok(Some(ipa)) if ipa.build == app.build => {
                    let left = renew::left_text(app.expires, now());
                    Ok(format!("Ready to renew, {left}"))
                }
                Ok(Some(ipa)) => Err(anyhow!(
                    "The iPhone has build {}, but the saved file is build {}. Choose its IPA again",
                    app.build,
                    ipa.build
                )),
                _ => Err(anyhow!("The saved file is missing. Choose its IPA again")),
            };
            add(&app.name, result);
            if let Some(repo) = memory.settings.builds.get(&app.source_id) {
                let github = github::reachable(repo).map(|()| "Can be read".into());
                add(&format!("{} on GitHub", app.name), github);
            }
        }
        self.host.change(|state| state.check = Some(lines));
    }

    /// Asks about a backup before an app is updated that is only announced.
    fn backed_up(&self, ipa: &Path) -> Result<()> {
        let memory = self.memory(|memory| memory.clone());
        let Some(id) = inbox::read(ipa).map(|ipa| ipa.source_id) else {
            return Ok(());
        };
        let app = memory.apps.into_iter().find(|app| app.source_id == id);
        let Some(app) = app.filter(|_| memory.settings.ask_first.contains(&id)) else {
            return Ok(());
        };
        let result = self.copy_data(&app);
        let ask = Ask::Backup {
            name: app.name,
            last: memory.backups.get(&id).copied(),
            copied: result.is_ok(),
            text: result.unwrap_or_else(|error| format!("{error:#}")),
        };
        if self.host.ask(ask)? != Answer::Yes {
            bail!("No backup yet");
        }
        self.memory(|memory| memory.backups.insert(id, now()));
        self.host.begin("Checking the app".into(), None);
        Ok(())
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
            let id = memory.apps.remove(index).source_id;
            memory.previous.remove(&id);
            memory.held.remove(&id);
            memory.announced.remove(&id);
            Some(id)
        });
        let Some(id) = source else { return };
        let ipas = [self.store.ipa(&id), self.store.previous_ipa(&id)];
        for ipa in ipas.into_iter().flatten() {
            std::fs::remove_file(ipa).ok();
        }
    }
}

/// Engine code can panic on an unexpected reply; that must not end renewal.
fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(anyhow!("Apple or the iPhone sent an unexpected reply")))
}

/// Runs work that reads files on the iPhone. It needs a runtime with one thread: on any other, the
/// library waits without end for an iPhone that fell asleep while a file was open.
fn reading<T>(within: Duration, work: impl Future<Output = Result<T>>) -> Result<T> {
    guarded(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            tokio::time::timeout(within, work)
                .await
                .map_err(|_| Stop::Phone("The iPhone went quiet".into()))?
        })
    })
}

/// Copies an app's data to this PC and says what the copy holds. Not for async code.
pub fn save_data(store: &Store, host: &dyn Host, app: &App) -> Result<String> {
    let _lock = store.lock()?;
    let copy = reading(COPY_WITHIN, async {
        let (phone, apps) = install::find_phone(host).await?;
        copy::read(&phone, on_phone(&apps, app)?).await
    })?;
    keep(store, host, app, &copy, None)
}

/// Saves a copy on this PC. The one from `also` is not thrown away for it.
fn keep(
    store: &Store,
    host: &dyn Host,
    app: &App,
    copy: &Copy,
    also: Option<i64>,
) -> Result<String> {
    let at = now();
    store.save_copy(&app.source_id, at, &copy.pack()?, also)?;
    let text = copy.text();
    host.say(&format!("Saved the data of {}: {text}.", app.name));
    let mut memory = store.memory()?;
    memory.copies.insert(app.source_id.clone(), at);
    let past = format!("Saved the data of {} on this PC ({text}).", app.name);
    memory.note(at, true, past);
    store.save_memory(&memory)?;
    Ok(text)
}

fn on_phone<'a>(apps: &'a [InstalledApp], app: &App) -> Result<&'a InstalledApp> {
    apps.iter()
        .find(|there| there.id == app.id)
        .with_context(|| format!("{} is not on this iPhone", app.name))
}

/// An open app would write over the files, or read half of them.
async fn closed(host: &dyn Host, phone: &Device, app: &InstalledApp) -> Result<()> {
    let open = phone::is_open(phone, app).await.map_err(|error| {
        host.say(&format!("No list of open apps: {error:#}"));
        anyhow!(
            "The iPhone did not say whether {} is closed. Nothing was changed",
            app.name
        )
    })?;
    if open {
        bail!(
            "{} is open on the iPhone. Close it in the app switcher by swiping it up, then try again. Nothing was changed",
            app.name
        );
    }
    Ok(())
}

/// Copies new crash reports of the kept apps to this PC. Not for async code.
pub fn save_crashes(store: &Store, host: &dyn Host) -> Result<Vec<crashes::Crash>> {
    let _lock = store.lock()?;
    let kept = store.memory()?.apps;
    reading(COPY_WITHIN, async {
        let (phone, mut apps) = install::find_phone(host).await?;
        apps.retain(|app| kept.iter().any(|k| k.id == app.id));
        crashes::collect(&phone, &apps, &store.crash_dir()).await
    })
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
