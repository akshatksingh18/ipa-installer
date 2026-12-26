//! The one way an app reaches the iPhone, shared by every command, the window and renewal.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use idevice::IdeviceError;
use idevice::usbmuxd::errors::UsbmuxdError;
use plume_core::MachO;
use plume_utils::{Bundle, Device, Package, PlistInfoTrait, Signer, SignerMode, SignerOptions};

use crate::host::{Host, Review, SharedHost, Step, Unattended};
use crate::inbox::Ipa;
use crate::iphones::{MAIN, same};
use crate::plan::{InstalledApp, Outcome};
use crate::renew::{App, HOUR, Trouble};
use crate::store::Store;
use crate::{apple, inbox, phone, plan};

/// How long to wait for a locked iPhone to come back to the Wi-Fi. It can be away for two minutes.
const WAKE_WITHIN: Duration = Duration::from_secs(4 * 60);

/// A failure with a known cause, so renewal knows when to try again.
#[derive(Debug)]
pub enum Stop {
    Phone(String),
    SignIn(String),
    Network(String),
    /// The app was removed from the iPhone, so there is nothing to renew.
    Gone,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Phone(text) | Stop::SignIn(text) | Stop::Network(text) => f.write_str(text),
            Stop::Gone => f.write_str("The app is no longer on the iPhone"),
        }
    }
}

impl std::error::Error for Stop {}

pub fn stop(error: &anyhow::Error) -> Option<&Stop> {
    error.chain().find_map(|e| e.downcast_ref())
}

pub fn trouble(error: &anyhow::Error) -> Trouble {
    match stop(error) {
        Some(Stop::Phone(_)) => Trouble::Phone,
        Some(Stop::SignIn(_)) => Trouble::SignIn,
        Some(Stop::Network(_)) => Trouble::Network,
        Some(Stop::Gone) | None => Trouble::Other,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    /// Someone is there to decide.
    Ask,
    /// Asks nothing. Anything a person should decide stops it instead.
    Update,
    /// Like `Update`, for a newer version of an app that is kept renewed.
    Newer,
    /// Like `Update`, and must also gain time over the expiry known before.
    Renew { expires: i64 },
}

/// Installs or updates an app on the iPhone with this mark, and keeps its IPA for renewal. `None`
/// when the person said no.
pub async fn install(
    store: &Store,
    host: &SharedHost,
    ipa: &Path,
    mark: &str,
    mode: Mode,
) -> Result<Option<App>> {
    let asks = mode == Mode::Ask;
    let host: SharedHost = if asks {
        host.clone()
    } else {
        Arc::new(Unattended(host.clone()))
    };
    let host = &host;

    host.step(Step::Phone);
    let (mut phone, apps) = find_phone(store, host.as_ref(), mark).await?;
    let package = Staged::open(ipa)?;
    host.say(&package.label());

    host.step(Step::Apple);
    let (session, account) = if asks {
        apple::sign_in(store, host.as_ref()).await?
    } else {
        apple::saved_sign_in(store, host.as_ref())
            .await?
            .ok_or_else(|| Stop::SignIn("Apple needs you to sign in again".into()))?
    };

    let id = plan::signed_id(&package.source_id, &account.team_id);
    let outcome = plan::outcome(&package.source_id, &id, &apps);
    if !asks {
        if mode != Mode::Update && outcome == Outcome::New {
            return Err(Stop::Gone.into());
        }
        if let Some(reason) = plan::unattended_stop(&outcome, &package.build) {
            bail!("Stopped before changing anything: {reason}");
        }
    }
    let memory = store.memory()?;
    let mut plan = review(&package, &outcome, &apps);
    plan.iphone = (memory.iphones.len() > 1).then(|| memory.iphone_name(mark));
    if !host.review(&plan)? {
        host.say("Nothing was changed.");
        return Ok(None);
    }

    host.step(Step::Sign);
    let certificate = if asks {
        apple::certificate(store, host.as_ref(), &session, &account.team_id).await?
    } else {
        apple::saved_certificate(store, &session, &account.team_id)
            .await?
            .ok_or_else(|| Stop::SignIn("The signing certificate needs a new sign-in".into()))?
    };
    let bundle = package.unpack()?;
    let wanted = entitlements(&bundle)?;
    let mut signer = Signer::new(
        Some(certificate),
        SignerOptions {
            mode: SignerMode::Pem,
            ..Default::default()
        },
    );
    let team = account.team_id.clone();
    signer.modify_bundle(&bundle, &Some(team.clone())).await?;
    session
        .qh_ensure_device(&team, &phone.name, &phone.udid)
        .await
        .context("Could not register the iPhone with Apple")?;
    signer
        .register_bundle(&bundle, &session, &team, false)
        .await
        .context("Could not register the app with Apple")?;

    let profile = signer
        .provisioning_files
        .iter()
        .find(|p| p.bundle_id().as_deref() == Some(id.as_str()))
        .context("Apple's permission file does not match this app")?;
    let expires = apple::seconds(profile.expiration_date());
    let last_day = apple::day(profile.expiration_date());
    if let Mode::Renew { expires: before } = mode
        && expires < before + HOUR
    {
        bail!("Apple did not give the app more time. Nothing was changed");
    }
    let mut missing = Vec::new();
    for capability in plan::capabilities(wanted.as_ref(), profile.entitlements()) {
        host.say(&format!(
            "{}: {}",
            capability.name,
            if capability.granted {
                "allowed"
            } else {
                "NOT allowed by Apple"
            }
        ));
        if !capability.granted {
            missing.push(capability.name);
        }
    }
    if !missing.is_empty()
        && !host.confirm(
            &format!(
                "Apple did not allow {}, so that part of the app will not work. Install anyway?",
                missing.join(" or ")
            ),
            false,
        )?
    {
        host.say("Nothing was installed.");
        return Ok(None);
    }
    signer.sign_bundle(&bundle).await?;
    host.say("Signed.");

    host.step(Step::Send);
    send(store, host, mark, &mut phone, bundle.bundle_dir()).await?;

    host.step(Step::Confirm);
    let now = match phone::installed_apps(&phone).await {
        Ok(now) => now,
        Err(_) => {
            let found = find_phone(store, host.as_ref(), mark).await?;
            phone = found.0;
            found.1
        }
    };
    let app = now
        .iter()
        .find(|a| a.id == id)
        .context("The iPhone accepted the app but does not list it")?;
    host.say(&format!(
        "{} {} (build {}) is on the iPhone. It stops opening after {last_day} unless it is renewed.",
        app.name, app.version, app.build
    ));
    if phone::developer_mode(&phone).await == Some(false) {
        host.say("Turn on Settings > Privacy & Security > Developer Mode before opening it.");
    }
    if asks {
        host.say(
            "If iOS says the developer is not trusted: Settings > General > VPN & Device Management.",
        );
    }

    let app = App {
        iphone: mark.into(),
        source_id: package.source_id.clone(),
        id,
        name: app.name.clone(),
        version: app.version.clone(),
        build: app.build.clone(),
        expires,
    };
    remember(store, ipa, &app).context("The app is installed, but could not be set up to renew")?;
    Ok(Some(app))
}

/// Keeps an app renewed that another tool installed, without installing it again.
pub async fn track(store: &Store, host: &dyn Host, ipa: &Path, mark: &str) -> Result<App> {
    let account = store
        .account()?
        .context("Sign in first with \"ipa-installer sign-in\"")?;
    let (phone, apps) = find_phone(store, host, mark).await?;
    let package = Staged::open(ipa)?;
    let id = plan::signed_id(&package.source_id, &account.team_id);
    let Outcome::Update(now) = plan::outcome(&package.source_id, &id, &apps) else {
        bail!(
            "{} is not on the iPhone under this Apple ID",
            package.label()
        );
    };
    if now.build != package.build {
        bail!(
            "This file is build {}, but the iPhone has build {}. Use the file that is installed",
            package.build,
            now.build
        );
    }
    let expires = *phone::expiries(&phone)
        .await?
        .get(&id)
        .context("The iPhone does not say when this app expires")?;
    let app = App {
        iphone: mark.into(),
        source_id: package.source_id.clone(),
        id,
        name: now.name,
        version: now.version,
        build: now.build,
        expires,
    };
    remember(store, ipa, &app)?;
    Ok(app)
}

fn remember(store: &Store, ipa: &Path, app: &App) -> Result<()> {
    let id = &app.key();
    let old = inbox::read(&store.ipa(id)?).filter(|old| old.build != app.build);
    store.save_ipa(id, ipa, old.is_some())?;
    let mut memory = store.memory()?;
    if let Some(old) = old {
        let label = format!("{} (build {})", old.version, old.build);
        memory.previous.insert(id.clone(), label);
    }
    if let Some(held) = memory.held.get(id)
        && !plan::is_newer(&app.build, held)
    {
        memory.held.remove(id);
    }
    memory.keep(app.clone());
    store.save_memory(&memory)
}

/// Finds the iPhone with this mark and lists its apps, giving a sleeping one time to come back.
/// Asks nothing and never takes another one.
pub async fn find_phone(
    store: &Store,
    host: &dyn Host,
    mark: &str,
) -> Result<(Device, Vec<InstalledApp>)> {
    let (phone, apps, _) = find(store, host, Some(mark), None).await?;
    Ok((phone, apps))
}

/// Lets the person pick when several iPhones are there or an app could go on another one, and gives the mark of the one to use. One
/// that is new here is remembered.
pub async fn pick_phone(store: &Store, host: &dyn Host, ipa: Option<&Path>) -> Result<String> {
    let ipa = ipa.and_then(inbox::read);
    Ok(find(store, host, None, ipa.as_ref()).await?.2)
}

async fn find(
    store: &Store,
    host: &dyn Host,
    wanted: Option<&str>,
    ipa: Option<&Ipa>,
) -> Result<(Device, Vec<InstalledApp>, String)> {
    let start = Instant::now();
    let mut told = false;
    let mut picked: Option<String> = None;
    loop {
        let memory = store.memory()?;
        let known = wanted.and_then(|mark| memory.iphone(mark));
        let udid = picked.as_deref().or(known.map(|p| p.udid.as_str()));
        let mut phones = phone::connected(udid)
            .await
            .map_err(|e| Stop::Phone(format!("{e:#}")))?;
        if let Some(mark) = wanted {
            phones.retain(|phone| memory.may_be(&phone.udid, mark));
        }
        if wanted.is_none() && picked.is_none() && !phones.is_empty() {
            let there: Vec<_> = phones
                .iter()
                .map(|p| (p.udid.clone(), p.name.clone(), phone::is_on_cable(p)))
                .collect();
            let (udids, places): (Vec<_>, Vec<_>) = memory.places(ipa, &there).into_iter().unzip();
            if places.len() > 1 {
                let app = ipa.map(|ipa| {
                    let name = ipa.name.as_deref().unwrap_or("this app");
                    format!("{name} {}", ipa.version)
                });
                let index = host.place(app.as_deref(), &places)?;
                phones.retain(|phone| same(&phone.udid, &udids[index]));
                picked = Some(udids[index].clone());
            }
        }

        // Only an iPhone on Wi-Fi is worth waiting for: a cable does not drop.
        let mut wait = phones.is_empty();
        let mark = wanted.or(picked.as_deref().and_then(|udid| memory.mark_of(udid)));
        let mut problem = match mark {
            Some(mark) if memory.iphones.len() > 1 => format!(
                "{} was not found. Unlock it on this Wi-Fi, or plug it in",
                memory.iphone_name(mark)
            ),
            _ => "No iPhone found. Unlock it on this Wi-Fi, or plug it in".to_string(),
        };
        for phone in phones {
            let cable = phone::is_on_cable(&phone);
            match phone::installed_apps(&phone).await {
                Ok(apps) => match identify(store, host, &phone, &apps, wanted).await? {
                    Some(mark) => {
                        let how = if cable { "cable" } else { "Wi-Fi" };
                        host.say(&format!("Connected by {how}."));
                        return Ok((phone, apps, mark));
                    }
                    None => {
                        problem = "This PC cannot tell yet which iPhone your apps are on. Click \"Renew all now\" and answer the question".into();
                    }
                },
                Err(error) => {
                    wait |= !cable;
                    problem = format!("{error:#}");
                }
            }
        }
        if !wait || start.elapsed() >= WAKE_WITHIN {
            return Err(Stop::Phone(problem).into());
        }
        if !told {
            host.say("Waiting for the iPhone. If it is locked, unlock it.");
            told = true;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Which iPhone this is. `None` when that would need a person and none was asked for.
async fn identify(
    store: &Store,
    host: &dyn Host,
    phone: &Device,
    apps: &[InstalledApp],
    wanted: Option<&str>,
) -> Result<Option<String>> {
    let memory = store.memory()?;
    let mut main = false;
    if memory.mark_of(&phone.udid).is_none() {
        if memory.iphone(MAIN).is_none() {
            let expiries = phone::expiries(phone).await.unwrap_or_default();
            main = memory.is_main(apps, &expiries);
            if !main && wanted.is_none() {
                main = memory.is_new()
                    || host.confirm(
                        &format!(
                            "Is {} the iPhone you have used with IPA Installer until now?",
                            phone.name
                        ),
                        false,
                    )?;
            }
        }
        if !main && wanted.is_some() {
            return Ok(None);
        }
    }
    // Read again: a question can wait for minutes.
    let mut memory = store.memory()?;
    let before = memory.iphones.clone();
    let mark = memory.meet(&phone.udid, &phone.name, main);
    if memory.iphones != before {
        store.save_memory(&memory)?;
    }
    Ok(Some(mark))
}

/// Sends the signed app, starting over when a sleeping iPhone drops the connection.
async fn send(
    store: &Store,
    host: &SharedHost,
    mark: &str,
    phone: &mut Device,
    app: &PathBuf,
) -> Result<()> {
    let limit = send_within(size(app));
    let mut tries = 1;
    loop {
        let (sender, app, progress) = (phone.clone(), app.clone(), host.clone());
        let sending = alone(limit, move || async move {
            sender
                .install_app(&app, move |percent| {
                    progress.percent(percent);
                    async {}
                })
                .await
        });
        let stopped = match sending.await? {
            Some(Ok(())) => return Ok(()),
            Some(Err(error)) if !dropped(&error) => return Err(explain_install(error)),
            Some(Err(error)) => explain_install(error),
            None => Stop::Phone("The iPhone went quiet while receiving the app".into()).into(),
        };
        if tries == 3 {
            return Err(stopped);
        }
        host.say("The iPhone went quiet. Sending the app again.");
        *phone = find_phone(store, host.as_ref(), mark).await?.0;
        tries += 1;
    }
}

/// Runs work that sends files to the iPhone, on a runtime with one thread; `None` when time is up. On
/// any other runtime the library waits without end to close a file on an iPhone that fell asleep, and
/// no time limit around it helps.
async fn alone<T: Send + 'static, F: Future<Output = T>>(
    limit: Duration,
    work: impl FnOnce() -> F + Send + 'static,
) -> Result<Option<T>> {
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(runtime.block_on(async { tokio::time::timeout(limit, work()).await.ok() }))
    })
    .await?
}

/// How long one try at sending may take. A sleeping iPhone can leave without the connection ending,
/// and then nothing else would stop the wait. Slow Wi-Fi still manages 256 KB a second.
fn send_within(bytes: u64) -> Duration {
    Duration::from_secs(2 * 60 + bytes / (256 * 1024))
}

fn size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return std::fs::metadata(path).map_or(0, |file| file.len());
    };
    entries.flatten().map(|entry| size(&entry.path())).sum()
}

/// Whether the iPhone left, as a sleeping one does. It then drops the connection, or Apple's service
/// no longer knows the iPhone ("bad device") or cannot reach it.
fn dropped(error: &plume_utils::Error) -> bool {
    matches!(
        error,
        plume_utils::Error::Idevice(
            IdeviceError::Socket(_)
                | IdeviceError::Usbmuxd(UsbmuxdError::BadDevice | UsbmuxdError::ConnectionRefused)
        )
    )
}

fn review(package: &Staged, outcome: &Outcome, apps: &[InstalledApp]) -> Review {
    let mut warnings = Vec::new();
    let mut now = None;
    match outcome {
        Outcome::Update(app) => {
            now = Some(format!("{} (build {})", app.version, app.build));
            if let Some(reason) = plan::unattended_stop(outcome, &package.build) {
                warnings.push(format!("Not a normal update: {reason}."));
            }
        }
        Outcome::New if plan::free_slots_full(apps) => warnings.push(format!(
            "This iPhone already has {} sideloaded apps, so Apple will probably refuse with a free account.",
            plan::FREE_APP_LIMIT
        )),
        Outcome::New => {}
        Outcome::SecondCopy(copies) => {
            let copies: Vec<_> = copies.iter().map(|c| c.id.as_str()).collect();
            warnings.push(format!(
                "A copy signed another way is already on the iPhone ({}). This would add a second, empty app. The existing one and its data stay.",
                copies.join(", ")
            ));
        }
    }
    Review {
        iphone: None,
        name: package.name.clone(),
        new: format!("{} (build {})", package.version, package.build),
        now,
        warnings,
    }
}

/// Runs the unpack, rename and sign steps on a temporary copy, without an identity.
pub async fn test_sign(ipa: &Path) -> Result<()> {
    let package = Staged::open(ipa)?;
    println!("{}", package.label());
    let bundle = package.unpack()?;
    let id = plan::signed_id(&package.source_id, "TESTTEAM00");
    let mut signer = Signer::new(
        None,
        SignerOptions {
            mode: SignerMode::Adhoc,
            custom_identifier: Some(id.clone()),
            ..Default::default()
        },
    );
    signer.modify_bundle(&bundle, &None).await?;
    let wanted = entitlements(&bundle)?.unwrap_or_default();
    signer.sign_bundle(&bundle).await?;

    if bundle.get_bundle_identifier().as_deref() != Some(id.as_str()) {
        bail!("The app ID was not changed");
    }
    if !bundle
        .bundle_dir()
        .join("_CodeSignature/CodeResources")
        .exists()
    {
        bail!("The signature is missing");
    }
    let wanted: Vec<_> = wanted.keys().map(String::as_str).collect();
    println!("Asks for: {}", wanted.join(", "));
    println!("Test signing works. The copy was deleted.");
    Ok(())
}

fn explain_install(error: plume_utils::Error) -> anyhow::Error {
    if dropped(&error) {
        return Stop::Phone(format!(
            "The iPhone went quiet while receiving the app ({error})"
        ))
        .into();
    }
    let text = error.to_string();
    let error = anyhow!(error);
    if text.contains("maximum number") || text.contains("MaximumNumber") {
        error.context(
            "The iPhone already has the most apps a free Apple ID allows. Remove one first",
        )
    } else {
        error.context("The iPhone refused the app. Anything already installed was left as it was")
    }
}

fn entitlements(bundle: &Bundle) -> Result<Option<plist::Dictionary>> {
    let name = bundle
        .get_executable()
        .context("The app has no main program")?;
    Ok(MachO::new(bundle.bundle_dir().join(name))?
        .entitlements()
        .clone())
}

pub fn is_ipa(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ipa"))
}

/// An IPA copied to a temporary folder, which is deleted when this is dropped.
struct Staged {
    package: Option<Package>,
    name: String,
    source_id: String,
    version: String,
    build: String,
}

impl Staged {
    fn open(ipa: &Path) -> Result<Self> {
        if !ipa.is_file() {
            bail!("There is no file at {}", ipa.display());
        }
        let package = Package::new(ipa.to_path_buf())
            .with_context(|| format!("{} is not a readable IPA", ipa.display()))?;
        Ok(Self {
            name: package.get_name().unwrap_or_else(|| "App".into()),
            source_id: package
                .get_bundle_identifier()
                .context("The app has no bundle ID")?,
            version: package.get_version().unwrap_or_default(),
            build: package.get_build_version().unwrap_or_default(),
            package: Some(package),
        })
    }

    fn label(&self) -> String {
        format!("{} {} (build {})", self.name, self.version, self.build)
    }

    fn unpack(&self) -> Result<Bundle> {
        let package = self
            .package
            .as_ref()
            .context("The app was already removed")?;
        Ok(package.get_package_bundle()?)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(package) = self.package.take() {
            package.remove_package_stage();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cause_survives_added_context() {
        let error = anyhow::Error::from(Stop::Phone("gone".into())).context("Renewing App");
        assert_eq!(trouble(&error), Trouble::Phone);
        assert!(matches!(stop(&error), Some(Stop::Phone(_))));
        assert_eq!(trouble(&anyhow!("anything else")), Trouble::Other);
    }

    #[test]
    fn an_iphone_that_left_did_not_refuse_the_app() {
        for left in [UsbmuxdError::BadDevice, UsbmuxdError::ConnectionRefused] {
            let error = explain_install(IdeviceError::from(left).into());
            assert_eq!(trouble(&error), Trouble::Phone);
        }
        let error = explain_install(IdeviceError::from(UsbmuxdError::BadCommand).into());
        assert_eq!(trouble(&error), Trouble::Other);
    }

    #[test]
    fn sending_runs_on_one_thread_and_ends_in_time() {
        use tokio::runtime::{Handle, Runtime, RuntimeFlavor};
        let runtime = Runtime::new().unwrap();
        let minute = Duration::from_secs(60);
        let one = alone(minute, || async {
            Handle::current().runtime_flavor() == RuntimeFlavor::CurrentThread
        });
        assert_eq!(runtime.block_on(one).unwrap(), Some(true));
        let stuck = alone(Duration::from_millis(20), std::future::pending::<()>);
        assert_eq!(runtime.block_on(stuck).unwrap(), None);
    }

    #[test]
    fn a_large_app_gets_more_time() {
        assert_eq!(send_within(0), Duration::from_secs(120));
        assert_eq!(send_within(100 * 1024 * 1024), Duration::from_secs(520));
    }
}
